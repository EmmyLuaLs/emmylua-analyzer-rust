#[cfg(test)]
mod test {
    use crate::check;
    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn test_vararg_unknown_and_boolean_conditions_are_not_constant() {
        let diagnostics = check::test::check_source(
            r#"
            local function unknown(...)
                if ... then print('present') end
                assert(...)
            end
            ---@param ... boolean
            local function boolean(...)
                if ... then print('true') end
                assert(...)
            end
            unknown(false)
            boolean(false)
        "#,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn test_member_access_on_unbound_generic_is_not_impossible() {
        let diagnostics = check::test::check_source(
            r#"
            ---@class Holder<T>
            ---@field item T
            ---@field cb? fun(self: T)

            ---@class Obj
            ---@field on_init? fun(self: Obj)

            ---@generic T
            ---@param h Holder<T>
            ---@param obj T
            local function use(h, obj)
                if h.item.on_init then print(1) end
                if obj.on_init then print(2) end
                if h.cb then print(3) end
            end

            local unknown_value ---@type unknown
            if unknown_value.on_init then print(4) end
        "#,
        );
        assert!(
            diagnostics
                .iter()
                .all(|d| d.code != DiagnosticCode::UnnecessaryIf),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn test_vararg_false_conditions_still_report_impossible_branches() {
        let diagnostics = check::test::check_source(
            r#"
            ---@param ... false
            local function always_false(...)
                if ... then print('unreachable') end
                assert(...)
            end
            always_false(false)
        "#,
        );
        let messages: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect();
        assert_eq!(
            messages,
            vec![
                (
                    DiagnosticCode::UnnecessaryAssert,
                    "Impossible assert: this expression is always falsy; prefer `error()`"
                ),
                (
                    DiagnosticCode::UnnecessaryIf,
                    "Impossible `if` statement: this condition is always falsy"
                ),
            ]
        );
    }

    #[test]
    fn test_issue_392() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf,
        r#"
        local a = false ---@type boolean|nil
        if a == nil or a then -- Unnecessary `if` statement: this condition is always truthy [unnecessary-if]
            print('a is not false')
        end
        "#
        ));
    }

            "#
        ));
    }

    /// A local written inside a loop with unknown bounds still reads as its
    /// pre-loop value, so the condition is not constant.
    #[test]
    fn test_loop_write_after_unknown_bounds_loop() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
        ---@param t integer[]
        local function has_zero(t, n)
            local flag = true
            for i = 2, n do
                if t[i] == 0 then
                    flag = false
                    break
                end
            end
            if flag then
                return false
            end
            return true
        end
        "#
        ));
    }

    /// The diagnostic still fires when the loop never assigns the local.
    #[test]
    fn test_loop_without_write_still_reports() {
        let diagnostics = check::test::check_source(
            r#"
        local function f(t, n)
            local flag = true
            for i = 2, n do
                if t[i] == 0 then
                    break
                end
            end
            if flag then
                return false
            end
            return true
        end
        "#,
        );
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == DiagnosticCode::UnnecessaryIf),
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn test_issue_396() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf,
        r#"
        local a = false ---@type 'a'|'b'
        if a ~= 'a' then -- Unnecessary `if` statement: this condition is always truthy [unnecessary-if]
        end
        "#
        ));
    }
}
