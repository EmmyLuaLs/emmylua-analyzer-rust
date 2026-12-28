#[cfg(test)]
mod test {

    use crate::{DiagnosticCode, Emmyrc, EmmyrcLuaVersion, VirtualWorkspace};

    fn workspace_for_version(version: EmmyrcLuaVersion) -> VirtualWorkspace {
        let mut config = Emmyrc::default();
        config.runtime.version = version;
        VirtualWorkspace::new_with_config(config)
    }

    #[test]
    fn test_table() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        table.concat({'', ''}, ' ')
        "#
        ));
    }

    #[test]
    fn test_sub_string() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::MissingParameter,
            r#"
        local t = ("m2"):sub(1)
        "#
        ));
    }

    #[test]
    fn test_class_default_constructor() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"

            ---@generic T
            ---@[constructor("__init")]
            ---@param name `T`
            ---@return T
            function meta(name)
            end
        "#,
        );

        ws.def(
            r#"
        ---@class MyClass
        local M = meta("MyClass")

        function M:__init()
        end

        A = M()
        "#,
        );

        let ty = ws.expr_ty("A");
        let expected = ws.ty("MyClass");
        assert_eq!(ws.humanize_type(ty), ws.humanize_type(expected));
    }

    #[test]
    fn test_issue_770() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::RedundantParameter,
            r#"
        local table = {1,2}
        if next(table, 2) == '2' then
            print('ok')
        end
        "#
        ));
    }
    #[test]
    fn test_overloads_through_module_table_field_alias() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                ---@class future
                ---@field result fun(self: future): any

                ---@class async_opts
                ---@field is_async true Request asynchronously.

                ---@class call_opts
                ---@field timeout? number Timeout.

                ---@overload fun(f: string, args: any[]|nil,
                ---    opts: async_opts): future
                ---@overload fun(f: string, args: any[]|nil,
                ---    opts: call_opts): integer
                ---@param f string Function name.
                ---@param args? any[] Function arguments.
                ---@param opts? call_opts Call options.
                ---@return any... result Return values or a future.
                local function call(f, args, opts) end

                return { call = call }
            "#,
        );
        let future = ws.ty("future");
        assert_eq!(
            ws.expr_ty("require('m').call('x', nil, {is_async = true})"),
            future
        );
        assert_eq!(
            ws.expr_ty("require('m').call('x', nil, {timeout = 1})"),
            ws.ty("integer")
        );
    }

    #[test]
    fn test_overload_specificity_ignores_declaration_order() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                ---@class future

                ---@class async_opts
                ---@field is_async true

                ---@class call_opts
                ---@field timeout? number

                ---@overload fun(opts: call_opts): integer
                ---@overload fun(opts: async_opts): future
                ---@param opts? call_opts
                local function call(opts) end

                return { call = call }
            "#,
        );
        assert_eq!(
            ws.expr_ty("require('m').call({is_async = true})"),
            ws.ty("future")
        );
    }

    #[test]
    fn test_overloads_through_runtime_member_alias_forms() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                ---@class future

                ---@class async_opts
                ---@field is_async true

                ---@class call_opts
                ---@field timeout? number

                ---@overload fun(opts: async_opts): future
                ---@overload fun(opts: call_opts): integer
                ---@param opts? call_opts
                ---@return any...
                local function call(opts) end

                local alias = call
                local holder = {}
                holder.fn = call

                local M = {}
                M.by_name = call
                M.by_alias = alias
                M.by_paren = (call)
                M.by_index = holder.fn
                return M
            "#,
        );
        let future = ws.ty("future");
        for member in ["by_name", "by_alias", "by_paren", "by_index"] {
            assert_eq!(
                ws.expr_ty(&format!("require('m').{member}({{is_async = true}})")),
                future,
                "member {member} lost overload candidates"
            );
        }
    }

    #[test]
    fn test_overload_specificity_penalizes_missing_required_fields() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                ---@class future

                ---@class full_opts
                ---@field x integer
                ---@field y integer

                ---@class partial_opts
                ---@field x integer

                ---@overload fun(opts: full_opts): integer
                ---@overload fun(opts: partial_opts): future
                ---@param opts? partial_opts
                local function call(opts) end

                return { call = call }
            "#,
        );
        assert_eq!(ws.expr_ty("require('m').call({x = 1})"), ws.ty("future"));
    }

    #[test]
    fn test_overload_specificity_does_not_reward_mismatched_field_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                ---@class future

                ---@class wrong_opts
                ---@field is_async number

                ---@class async_opts
                ---@field is_async true

                ---@overload fun(opts: wrong_opts): integer
                ---@overload fun(opts: async_opts): future
                ---@param opts? async_opts
                local function call(opts) end

                return { call = call }
            "#,
        );
        assert_eq!(
            ws.expr_ty("require('m').call({is_async = true})"),
            ws.ty("future")
        );
    }

    #[test]
    fn test_overload_alias_respects_declared_member_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                ---@class async_opts
                ---@field is_async true

                ---@class call_opts
                ---@field timeout? number

                ---@overload fun(opts: async_opts): integer
                ---@param opts? call_opts
                ---@return boolean
                local function call(opts) end

                local M = {}
                ---@type fun(opts: call_opts?): boolean
                M.call = call
                return M
            "#,
        );
        assert_eq!(
            ws.expr_ty("require('m').call({timeout = 1})"),
            ws.ty("boolean")
        );
    }

    #[test]
    fn test_overloads_through_cross_file_table_field_alias() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "f.lua",
            r#"
                ---@class future

                ---@class async_opts
                ---@field is_async true

                ---@class call_opts
                ---@field timeout? number

                ---@overload fun(opts: async_opts): future
                ---@overload fun(opts: call_opts): integer
                ---@param opts? call_opts
                local function call(opts) end

                return { fn = call }
            "#,
        );
        ws.def_file(
            "m.lua",
            r#"
                local f = require('f')
                return { call = f.fn, direct = require('f').fn }
            "#,
        );
        let future = ws.ty("future");
        assert_eq!(ws.expr_ty("require('m').call({is_async = true})"), future);
        assert_eq!(ws.expr_ty("require('m').direct({is_async = true})"), future);
    }

    #[test]
    fn test_overloads_through_parenthesized_closures_and_alias_forms() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                ---@class future

                ---@class async_opts
                ---@field is_async true

                ---@class call_opts
                ---@field timeout? number

                ---@overload fun(opts: async_opts): future
                ---@overload fun(opts: call_opts): integer
                ---@param opts? call_opts
                ---@return any...
                local function call(opts) end

                local holder = {}
                holder.fn = call

                local M = {}
                M.by_double_paren = ((call))
                M.by_paren_prefix = (holder).fn
                M.by_index_key = holder["fn"]

                ---@overload fun(opts: async_opts): future
                ---@overload fun(opts: call_opts): integer
                ---@param opts? call_opts
                ---@return any...
                M.by_paren_closure = (function(opts) end)

                ---@overload fun(opts: async_opts): future
                ---@overload fun(opts: call_opts): integer
                ---@param opts? call_opts
                ---@return any...
                local paren_fn = (function(opts) end)
                M.by_local_paren_closure = paren_fn
                return M
            "#,
        );
        let future = ws.ty("future");
        for member in [
            "by_double_paren",
            "by_paren_prefix",
            "by_index_key",
            "by_paren_closure",
            "by_local_paren_closure",
        ] {
            assert_eq!(
                ws.expr_ty(&format!("require('m').{member}({{is_async = true}})")),
                future,
                "member {member} lost overload candidates"
            );
        }
    }

    #[test]
    fn test_overload_alias_respects_target_version() {
        let source = r#"
            ---@class future

            ---@class async_opts
            ---@field is_async true

            ---@class call_opts
            ---@field timeout? number

            ---@version 5.1
            ---@overload fun(opts: async_opts): future
            ---@overload fun(opts: call_opts): integer
            ---@param opts? call_opts
            ---@return boolean
            local function call(opts) end

            local M = {}
            M.call = call
            return M
        "#;
        let mut visible = workspace_for_version(EmmyrcLuaVersion::Lua51);
        visible.def_file("m.lua", source);
        assert_eq!(
            visible.expr_ty("require('m').call({is_async = true})"),
            visible.ty("future")
        );

        let mut hidden = workspace_for_version(EmmyrcLuaVersion::Lua54);
        hidden.def_file("m.lua", source);
        assert_ne!(
            hidden.expr_ty("require('m').call({is_async = true})"),
            hidden.ty("future"),
            "alias must not project overloads of a version-hidden target"
        );
    }

    #[test]
    fn test_overload_alias_cycle_does_not_recurse() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "m.lua",
            r#"
                local M = {}
                M.f = M.f
                return M
            "#,
        );
        // Calling the aliased member exercises signature projection (not just value
        // type inference), which is where the alias cycle guard lives.
        let _ = ws.expr_ty("require('m').f()");
    }

    #[test]
    fn test_overload_alias_cross_file_cycle_does_not_recurse() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            r#"
                local b = require('b')
                local M = {}
                M.f = b.g
                return M
            "#,
        );
        ws.def_file(
            "b.lua",
            r#"
                local a = require('a')
                local M = {}
                M.g = a.f
                return M
            "#,
        );
        let _ = ws.expr_ty("require('a').f()");
    }
}
