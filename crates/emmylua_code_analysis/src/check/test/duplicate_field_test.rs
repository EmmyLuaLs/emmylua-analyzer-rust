#[cfg(test)]
mod test {
    use crate::{
        DiagnosticCode, VirtualWorkspace,
        check::test::{check_source, count_by_code},
    };

    #[test]
    fn test_cross_file_same_field_same_type_ok() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            "---@class CrossSame\n---@field name string\nlocal CrossSame = {}",
        );
        let main = ws.def_file(
            "b.lua",
            "---@class (partial) CrossSame\n---@field name string\nlocal patch = {}",
        );
        let config = std::sync::Arc::new(crate::CheckConfig::new(&ws.get_emmyrc()));
        let diagnostics = crate::check::check_file(&ws.analysis.semantic_model(main), config);
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateDocField),
            0,
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_cross_file_conflicting_field_types() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            "---@class CrossConflict\n---@field name string\nlocal CrossConflict = {}",
        );
        let main = ws.def_file(
            "b.lua",
            "---@class (partial) CrossConflict\n---@field name number\nlocal patch = {}",
        );
        let config = std::sync::Arc::new(crate::CheckConfig::new(&ws.get_emmyrc()));
        let diagnostics = crate::check::check_file(&ws.analysis.semantic_model(main), config);
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateDocField),
            1,
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_cross_file_partial_class_adds_new_field_ok() {
        use std::str::FromStr;

        use lsp_types::Uri;

        use crate::{CheckConfig, Emmyrc, SemanticDatabase, SemanticModel, WorkspaceFolder};

        let emmyrc = std::sync::Arc::new(Emmyrc::default());
        let mut db = SemanticDatabase::new();
        db.update_config(emmyrc.clone());
        db.add_library_workspace(&WorkspaceFolder::new(
            std::path::PathBuf::from("C:/libs/engine"),
            true,
        ));
        let lib_uri = Uri::from_str("file:///C:/libs/engine/foo.lua").unwrap();
        db.set_file_content(
            &lib_uri,
            Some(
                "---@class Engine\n---@field position number\nlocal Engine = {}"
                    .to_string(),
            ),
        );
        let main_uri = Uri::from_str("file:///C:/project/patch.lua").unwrap();
        let main = db.set_file_content(
            &main_uri,
            Some(
                "---@class (partial) Engine\n---@field velocity number\nlocal patch = {}"
                    .to_string(),
            ),
        );
        let model = SemanticModel::new(&db, main);
        let diagnostics =
            crate::check::check_file(&model, std::sync::Arc::new(CheckConfig::new(&emmyrc)));
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateDocField),
            0,
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_cross_file_function_fields_are_overloads() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            "---@class CrossFn\n---@field run fun(x: string)\nlocal CrossFn = {}",
        );
        let main = ws.def_file(
            "b.lua",
            "---@class (partial) CrossFn\n---@field run fun(x: number)\nlocal patch = {}",
        );
        let config = std::sync::Arc::new(crate::CheckConfig::new(&ws.get_emmyrc()));
        let diagnostics = crate::check::check_file(&ws.analysis.semantic_model(main), config);
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateDocField),
            0,
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_index_signature_duplicates_use_key_domains() {
        for (fields, count) in [
            (
                "---@field [integer] string\n---@field [string] boolean\n---@field integer boolean",
                0,
            ),
            ("---@field [integer] string\n---@field [integer] boolean", 2),
            (
                "---@field [integer | boolean] string\n---@field [string | boolean] number",
                0,
            ),
        ] {
            let diagnostics = check_source(&format!("---@class Record\n{fields}"));
            assert_eq!(
                count_by_code(&diagnostics, DiagnosticCode::DuplicateDocField),
                count,
                "{fields}: {diagnostics:?}"
            );
        }
    }

    #[test]
    fn test_duplicate_field() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::DuplicateDocField,
            r#"
            ---@class Test
            ---@field name string
            ---@field name string
            local Test = {}

            Test.name = 1
            "#
        ));

        assert!(ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::DuplicateDocField,
            r#"
            ---@class Test
            ---@field name string
            ---@field age number
            local Test = {}
            "#
        ));

        assert!(!ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::DuplicateDocField,
            r#"
            ---@class Test
            ---@field name string
            ---@field name number
            local Test = {}
            "#
        ));

        assert!(ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::DuplicateDocField,
            r#"
            ---@class Test1
            ---@field name string

            ---@class Test2
            ---@field name string
            "#
        ));
    }

    #[test]
    fn test_duplicate_function_1() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::DuplicateDocField,
            r#"
            ---@class Test
            ---@field a fun()
            local Test = {}

            function Test.a()
            end
            "#
        ));

        for (first, second, overloads) in [
            (
                "fun(value: string): string",
                "fun(value: integer): integer",
                true,
            ),
            ("Callback<string>", "Callback<integer>", true),
            (
                "Identity<Callback<string>>",
                "Identity<Callback<integer>>",
                true,
            ),
            ("Choose<string>", "Choose<'fixed'>", true),
            ("Identity<string>", "Identity<integer>", false),
            ("Callback<string>", "Identity<integer>", false),
        ] {
            assert_eq!(
                ws.has_no_diagnostic_in_namespace(
                    DiagnosticCode::DuplicateDocField,
                    &format!(
                        r#"
                    ---@alias Callback<T> fun(value: T): T
                    ---@alias Identity<T> T
                    ---@alias Choose<T> T extends string and Callback<T> or integer
                    ---@class Test
                    ---@field a {first}
                    ---@field a {second}
                    local Test = {{}}

                    function Test.a()
                    end
                    "#
                    )
                ),
                overloads,
                "field types: {first}, {second}"
            );
        }

        assert!(!ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::DuplicateSetField,
            r#"
            ---@class Test
            ---@field a fun()
            local Test = {}

            function Test.a()
            end

            function Test.a()
            end
            "#
        ));
    }

    #[test]
    fn test_duplicate_function_2() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "1.lua",
            r#"
                ---@class D31.A
                local A = {}

                ---@param ... any
                ---@return any, any, any, any
                function A:execute(...)
                end

                return A
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::DuplicateSetField,
            r#"
            local A = require("1")

            A.execute = function(trg, ...)
            end
        "#
        ));
    }

    #[test]
    fn test_duplicate_function_3() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::DuplicateSetField,
            r#"
                ---@class D31.A
                local A = {}
                A.a = function() end

                function A:init()
                    self.a = function()
                    end
                end
        "#
        ));
    }

    #[test]
    fn test_duplicate_function_4() {
        let mut ws = VirtualWorkspace::new();
        // Assigning to `.member` from a parameter is not reported.
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::DuplicateSetField,
            r#"
                ---@class D31.A
                local A = {}
                A.a = function() end

                ---@param a fun()
                function A:init(a)
                    self.a = a
                end
        "#
        ));
    }

    #[test]
    fn test_return_self() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::DuplicateSetField,
            r#"
                ---@class test
                local A

                ---@return self
                function A.new()
                end

                function A:stop()
                end

                local a = A.new()

                a.stop = function()

                end
        "#
        ));
    }

    #[test]
    fn test_self_field_write_does_not_mask_direct_duplicates() {
        let diagnostics = check_source(
            r#"
                local M = {}
                function M:init()
                    self.run = function() end
                end
                function M.run() end
                M.run = function() end
        "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateSetField),
            2,
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_repeated_self_field_writes_are_reported() {
        let diagnostics = check_source(
            r#"
                local M = {}
                function M:init()
                    self.run = function() end
                    self.run = function() end
                end
        "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateSetField),
            2,
            "{diagnostics:?}"
        );
    }

    #[test]
    fn test_cross_method_self_field_writes_are_not_duplicates() {
        let diagnostics = check_source(
            r#"
                local M = {}
                function M:init()
                    self.run = function() end
                end
                function M:reset()
                    self.run = function() end
                end
        "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateSetField),
            0,
            "{diagnostics:?}"
        );
    }
}
