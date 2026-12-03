#[cfg(test)]
mod tests {
    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn test_enum_value_mismatch_string() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
                ---@enum Status
                local Status = {
                    PENDING = "pending",
                    COMPLETED = "completed",
                    FAILED = "failed"
                }

                ---@type Status
                local status

                if status == "invalid" then
                end
                "#,
        ));
    }

    #[test]
    fn test_enum_value_mismatch_number() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
                ---@enum ErrorCode
                local ErrorCode = {
                    SUCCESS = 0,
                    NOT_FOUND = 404,
                    SERVER_ERROR = 500
                }

                ---@type ErrorCode
                local code

                if code == 999 then
                end
                "#,
        ));
    }

    #[test]
    fn test_enum_value_mismatch_elseif() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
            ---@enum State
            local State = {
                ACTIVE = "active",
                INACTIVE = "inactive"
            }

            ---@type State
            local state

            if state == "active" then
            elseif state == "unknown" then
            end
            "#,
        ));
    }

    #[test]
    fn test_enum_value_mismatch_reverse_order() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
            ---@enum Color
            local Color = {
                RED = "red",
                GREEN = "green",
                BLUE = "blue"
            }

            ---@type Color
            local color

            if "purple" == color then
            end
            "#,
        ));
    }

    #[test]
    fn test_enum_value_valid_cases() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
                ---@enum Status
                local Status = {
                    PENDING = "pending",
                    COMPLETED = "completed"
                }

                ---@type Status
                local status

                if status == "pending" then
                elseif status == "completed" then
                end
                "#,
        ));
    }

    #[test]
    fn test_enum_value_valid_exact_matches() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
                ---@enum Numbers
                local Numbers = {
                    ONE = 1,
                    TWO = 2,
                    THREE = 3
                }

                ---@type Numbers
                local num = Numbers.ONE

                if num == 1 then
                end

                if num == 2 then
                end
            "#,
        ));
    }

    #[test]
    fn test_enum_key_comparison_uses_member_keys() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
                ---@enum (key) Mode
                local Mode = {
                    FIXED = "FIXED",
                    SCALED = "SCALED",
                    [2] = "DOUBLE",
                }

                ---@type Mode
                local mode

                if mode == "FIXED" then
                elseif mode == "SCALED" then
                elseif mode == 2 then
                end
                "#,
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
                ---@enum (key) Mode
                local Mode = {
                    FIXED = "FIXED",
                    SCALED = "SCALED",
                }

                ---@type Mode
                local mode

                if mode == "NOPE" then
                end
                "#,
        ));

        // `(key)` enums reject member value constants.
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
                ---@enum (key) Mode
                local Mode = {
                    FIXED = 0,
                    SCALED = 1,
                }

                ---@type Mode
                local mode

                if mode == 0 then
                end
                "#,
        ));
    }

    #[test]
    fn test_enum_key_positional_table_values() {
        let mut ws = VirtualWorkspace::new();

        // Positional fields have implicit integer keys 1..N: a `(key)` enum
        // compares against those keys, not the stored string values.
        let _ = ws.def_file(
            "const.lua",
            r#"
            local M = {}

            ---@enum (key) M.Position
            M.Position = { "A", "B" }

            return M
            "#,
        );

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
            ---@type M.Position
            local pos

            if pos == 1 then
            elseif pos == 2 then
            end
            "#,
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
            ---@type M.Position
            local pos

            if pos == 3 then
            end
            "#,
        ));
    }

    #[test]
    fn test_enum_member_assignment_pattern() {
        let mut ws = VirtualWorkspace::new();

        // `---@enum X` above `M.X = {...}`: the value table lives under the
        // member identity, not the TypeDef/Decl owner.
        let _ = ws.def_file(
            "const.lua",
            r#"
            local M = {}

            ---@enum (key) y3.Const.UnitAttrType
            M.UnitAttrType = {
                ["基础"] = "ATTR_BASE",
                ["增益"] = "ATTR_BONUS",
            }

            ---@enum y3.Const.RoleStatus
            M.RoleStatus = {
                ["PLAYING"] = 1,
                ["NONE"] = 2,
            }

            return M
            "#,
        );

        let _ = ws.def_file(
            "use.lua",
            r#"
            local const = require("const")

            ---@param attr_type? y3.Const.UnitAttrType
            local function f(attr_type)
                if attr_type == "基础" then
                elseif attr_type == "增益" then
                elseif attr_type == nil then
                end
            end

            ---@param state y3.Const.RoleStatus
            local function g(state)
                if state == 1 then
                end
            end
            "#,
        );

        // Keys and nil comparisons pass; member value literals do not.
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
            local const = require("const")

            ---@param attr_type? y3.Const.UnitAttrType
            local function f(attr_type)
                if attr_type == "基础" then
                elseif attr_type == "增益" then
                elseif attr_type == nil then
                end
            end
            "#,
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
            local const = require("const")

            ---@param state y3.Const.RoleStatus
            local function g(state)
                if state == 1 then
                end
            end
            "#,
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            r#"
            local const = require("const")

            ---@param state y3.Const.RoleStatus
            local function g(state)
                if state == "NOPE" then
                end
            end
            "#,
        ));
    }
}
