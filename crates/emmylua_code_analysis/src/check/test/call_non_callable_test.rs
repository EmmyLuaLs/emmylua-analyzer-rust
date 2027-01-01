#[cfg(test)]
mod test {
    use crate::check;
    use crate::{DiagnosticCode, VirtualWorkspace};
    use lsp_types::NumberOrString;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn test_vararg_first_function_is_callable() {
        let diagnostics = check::test::check_source(
            r#"
            ---@param ... fun(value: integer): integer
            local function apply(...)
                return (...)(1)
            end
            print(apply(function(value) return value end))
        "#,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn test_vararg_first_function_checks_arguments() {
        let diagnostics = check::test::check_source(
            r#"
            ---@param ... fun(value: integer): integer
            local function apply(...)
                return (...)('bad')
            end
            print(apply(function(value) return value end))
        "#,
        );
        assert_eq!(
            check::test::count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
            1
        );
        assert_eq!(
            check::test::count_by_code(&diagnostics, DiagnosticCode::CallNonCallable),
            0
        );
    }

    #[test]
    fn test_vararg_first_number_is_not_callable() {
        let diagnostics = check::test::check_source(
            r#"
            ---@param ... integer
            local function apply(...)
                return (...)(1)
            end
            print(apply(2))
        "#,
        );
        assert_eq!(
            check::test::count_by_code(&diagnostics, DiagnosticCode::CallNonCallable),
            1
        );
    }

    #[test]
    fn test_callable_table_accepts_valid_arguments() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            local command = setmetatable({}, {
                ---@param arg string
                __call = function(_, arg) print(arg) end,
            })
            command('hello')
            local api = { cmd = command }
            api.cmd('hello')
            "#,
        );
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn test_callable_table_preserves_invalid_call_diagnostics() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let file_id = ws.def(
            r#"
            local command = setmetatable({}, {
                ---@param arg string
                __call = function(_, arg) print(arg) end,
            })
            command(42)
            local plain = {}
            plain()
            local without_call = setmetatable({}, {})
            without_call()
            "#,
        );
        let mut diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        diagnostics.sort_by_key(|diagnostic| diagnostic.range.start);
        let codes: Vec<_> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.clone())
            .collect();
        assert_eq!(
            codes,
            vec![
                Some(NumberOrString::String("param-type-mismatch".into())),
                Some(NumberOrString::String("call-non-callable".into())),
                Some(NumberOrString::String("call-non-callable".into())),
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn test_callable_table_member_assignment_across_files() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "api.lua",
            r#"
            local api = {}
            api.cmd = setmetatable({}, {
                ---@param arg string
                __call = function(_, arg) print(arg) end,
            })
            api.plain = {}
            return api
            "#,
        );
        let file_id = ws.def(
            r#"
            local api = require('api')
            api.cmd('hello')
            api.cmd(42)
            api.plain()
            "#,
        );
        let mut diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        diagnostics.sort_by_key(|diagnostic| diagnostic.range.start);
        let codes: Vec<_> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.clone())
            .collect();
        assert_eq!(
            codes,
            vec![
                Some(NumberOrString::String("param-type-mismatch".into())),
                Some(NumberOrString::String("call-non-callable".into())),
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn test_call_non_callable() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                local i = 1
                i()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                local s = "hi"
                s()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                local b = true
                b()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ---@type thread
                local t
                t()
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                local function f() end
                f()
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ---@type function
                local f
                f()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ---@type function|integer
                local f
                f()
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                local f ---@type { field: string } & fun()
                f()
            "#
        ));

        // nil is covered by need-check-nil instead of call-non-callable
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ---@type function|nil
                local f
                f()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                (1)()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ("hi")()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                (true)()
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                (function() end)()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                local i --- @type integer|fun():string
                _ = i()
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ---@class Callable
                ---@operator call: string
                ---@type Callable
                local c
                c()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                local c = {}
                c()
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ---@class NonCallable
                ---@type NonCallable
                local c = {}
                c()
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
                ---@type any
                local c
                c()
            "#
        ));
    }

    #[test]
    fn test_call_non_callable_fallback_from_initializer() {
        let mut ws = VirtualWorkspace::new();
        ws.enable_check(DiagnosticCode::CallNonCallable);
        let file_id = ws.def("local i = 1\n i()\n");

        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap();
        let code = Some(NumberOrString::String(
            DiagnosticCode::CallNonCallable.get_name().to_string(),
        ));
        assert!(diagnostics.iter().any(|diag| diag.code == code));
    }

    #[test]
    fn test_no_call_non_callable_on_class_overload() {
        let mut ws = VirtualWorkspace::new();
        // `---@overload` on a class makes both the class table and its instances callable.
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@class Point
            ---@field x integer
            ---@overload fun(x: integer): Point
            local Point = {}
            local p = Point(1)
            "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@class Logger
            ---@overload fun(msg: string)
            ---@type Logger
            local log
            log('hi')
            "#
        ));
    }

    #[test]
    fn test_no_call_non_callable_on_generic_class_instance() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@class Box<T>
            ---@operator call(T): T
            ---@type Box<integer>
            local b
            b(1)
            "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@class Set<T>
            ---@overload fun(v: T): boolean
            ---@type Set<string>
            local s
            s('a')
            "#
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@class Plain<T>
            ---@type Plain<string>
            local p
            p('a')
            "#
        ));
    }

    #[test]
    fn test_call_non_callable_on_generic_alias_instance() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@alias Cb<T> fun(v: T)
            ---@type Cb<string>
            local c
            c('a')
            "#
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@alias Num<T> integer
            ---@type Num<string>
            local n
            n('a')
            "#
        ));
        // An unresolved base is left to the undefined-type diagnostic, as for a plain name.
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@type MissingBase<string>
            local m
            m('a')
            "#
        ));
    }

    #[test]
    fn test_no_call_non_callable_on_undefined_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            local a --- @type NotDefined
            a()
            "#
        ));
    }

    #[test]
    fn test_no_call_non_callable_on_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            ---@alias FunAlias function
            local a --- @type FunAlias
            a()
            "#
        ));
    }

    #[test]
    fn test_recursive_callable_alias_checks_every_alternative() {
        let source = r#"
            ---@alias RecursiveCallback<T> (fun(): T) | RecursiveCallback<T>
            ---@alias MixedCallback<T> RecursiveCallback<T> | integer
            ---@param callback RecursiveCallback<string>
            ---@param mixed MixedCallback<string>
            local function invoke(callback, mixed)
                callback()
                mixed()
            end
            return invoke
        "#;

        let diagnostics = check::test::check_source(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, DiagnosticCode::CallNonCallable);
        assert_eq!(
            usize::from(diagnostics[0].range.start()),
            source.find("mixed()").unwrap()
        );
    }

    #[test]
    fn test_recursive_intersection_requires_a_callable_member() {
        let source = r#"
            ---@alias RecursiveNumber<T> integer & RecursiveNumber<T>
            ---@alias RecursiveFunction<T> (fun(): T) & RecursiveFunction<T>
            ---@param value RecursiveNumber<string>
            ---@param callback RecursiveFunction<string>
            local function invoke(value, callback)
                value()
                callback()
            end
            return invoke
        "#;

        let diagnostics = check::test::check_source(source);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, DiagnosticCode::CallNonCallable);
        assert_eq!(
            usize::from(diagnostics[0].range.start()),
            source.find("value()").unwrap()
        );
    }

    #[test]
    fn test_no_call_non_callable_for_generic_function_param_in_a_lua() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CallNonCallable,
            r#"
            --- @generic F: function
            --- @param fn F
            --- @return F
            function once(fn)
              return function(...)
                return fn(...)
              end
            end
            "#,
        ));
    }
}
