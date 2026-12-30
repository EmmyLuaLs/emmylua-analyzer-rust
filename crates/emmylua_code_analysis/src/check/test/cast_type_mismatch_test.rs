#[cfg(test)]
mod tests {
    use crate::DiagnosticCode;
    use crate::VirtualWorkspace;
    use lsp_types::NumberOrString;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn test_valid_cast() {
        let mut ws = VirtualWorkspace::new();
        let code = r#"
---@cast a number
---@cast a.field string
---@cast A.b.c.d boolean
---@cast -?
        "#;

        assert!(ws.has_no_diagnostic(DiagnosticCode::CastTypeMismatch, code));
    }

    #[test]
    fn test_invalid_cast() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@type string|boolean
            A = "1"
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@cast A number
            "#
        ));
    }

    #[test]
    fn test_valid_cast_from_union_to_member() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type string|number|boolean
            local value

            ---@cast value string
            "#
        ));
    }

    #[test]
    fn test_invalid_cast_to_non_member() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type string|boolean
            local value

            ---@cast value table
            "#
        ));
    }

    #[test]
    fn test_cast_with_nil() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type string?
            local value

            ---@cast value string
            "#
        ));
    }

    #[test]
    fn test_cast_nil_to_any_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def("---@class Widget");
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            local value

            ---@cast value Widget
            "#,
        ));
    }

    #[test]
    fn test_cast_same_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type string
            local value

            ---@cast value string
            "#
        ));
    }

    #[test]
    fn test_cast_multiple_operations() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type string|boolean
            local value

            ---@cast value +number, -boolean
            "#
        ));
    }

    #[test]
    fn test_cast_class_types() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Animal
            ---@class Dog : Animal
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type Animal
            local pet

            ---@cast pet Dog
            "#
        ));
    }

    #[test]
    fn test_cast_invalid_class_types() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Animal
            ---@class Car
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type Animal
            local pet

            ---@cast pet Car
            "#
        ));
    }

    #[test]
    fn test_cast_1() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Animal.Dog
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@type any
            local pet

            ---@cast pet Animal.Dog
            "#
        ));
    }

    #[test]
    fn test_cast_alias_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
                ---@alias KV.SupportType
                ---| boolean
                ---| integer
                ---| number
                ---| string


                ---@param value KV.SupportType
                ---@return any
                ---@return string
                local function get_py_value_and_type(value)
                    local tp = type(value)
                    if tp == 'number' then
                        ---@cast value number
                        return value, math.type(value)
                    end
                    return value, tp
                end
            "#
        ));
    }

    #[test]
    fn test_cast_alias_2() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
                ---@alias KeyAlias
                ---| "a" # 2010001
                ---| "b" # 2010002

                ---@type string
                local key

                ---@cast key KeyAlias
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
                ---@alias IdAlias
                ---| 2010001
                ---| 2010002

                ---@type string
                local key

                ---@cast key IdAlias
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
                ---@alias IdAndKeyAlias IdAlias|KeyAlias

                ---@type string
                local key

                ---@cast key IdAndKeyAlias
            "#
        ));
    }

    #[test]
    fn test_issue_565() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
                local a --- @type table?
                --- @cast a [integer,integer]?
            "#
        ));
    }

    #[test]
    fn test_generic_constraint_cast_to_incompatible_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@class Animal
            ---@field name string

            ---@generic T: Animal
            ---@param animal T
            local function checkAnimal(animal)
                ---@cast animal string
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@class Animal
            ---@field name string

            ---@generic T: Animal
            ---@param animal T
            local function checkAnimal(animal)
                ---@cast animal Animal
            end
        "#
        ));
    }

    #[test]
    fn test_cast_unresolved_module_export_name_not_reported() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.enable_check(DiagnosticCode::CastTypeMismatch);
        let file_id = ws.def_file(
            "fiber.lua",
            r#"
            local fiber = require('fiber')

            ---@class fiber
            ---@field create fun()

            local fiber_api = fiber
            ---@cast fiber_api fiber
            return fiber_api
            "#,
        );
        let diagnostics = ws
            .analysis
            .diagnose_file(file_id, CancellationToken::new())
            .unwrap_or_default();
        let code = Some(NumberOrString::String(
            DiagnosticCode::CastTypeMismatch.get_name().to_string(),
        ));
        assert!(
            diagnostics.iter().all(|diagnostic| diagnostic.code != code),
            "unexpected cast type mismatch: {diagnostics:?}"
        );
    }

    #[test]
    fn test_cast_optional_unresolved_named_type_not_reported() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@class Foo
            ---@type Missing?
            local x
            ---@cast x Foo
            "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@class Foo
            ---@type Foo
            local x
            ---@cast x Missing?
            "#
        ));
    }

    #[test]
    fn test_cast_generic_param_constraint_still_reports_mismatch() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@generic T: string
            ---@param x number
            local function f(x)
                ---@cast x T
            end
            "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            r#"
            ---@generic T
            ---@param x number
            local function f(x)
                ---@cast x T
            end
            "#
        ));
    }
}
