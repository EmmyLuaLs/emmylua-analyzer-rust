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

    /// `x or nil` with an unknown `x` may give `x` or nil: a test of it is not impossible, and a use
    /// must check it.
    #[test]
    fn test_unknown_or_nil_may_be_either() {
        for body in [
            "local v = flag and z.q or nil\n if v then print(v) end",
            "local v = z.f() or nil\n if v then print(v) end",
            "if z.f() or nil then print(1) end",
        ] {
            let source = format!("local function f(flag, z)\n {body}\nend\nreturn f");
            let mut ws = VirtualWorkspace::new();
            assert!(
                ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf, &source),
                "{source}"
            );
        }
        // The nil a use must check is still there.
        for body in [
            "local v = z.f() or nil\n return v.x",
            "local v = z.f() or maybe()\n return v.x",
            "local v = z.f() and maybe() or nil\n return v.x",
            "return (z.f() or nil).x",
        ] {
            let source = format!(
                "---@return table?\nlocal function maybe() end\n\
                 local function f(z)\n {body}\nend\nreturn f"
            );
            let mut ws = VirtualWorkspace::new();
            assert!(
                !ws.has_no_diagnostic(DiagnosticCode::NeedCheckNil, &source),
                "{source}"
            );
        }
    }

    /// `a and b` with an unknown `a` may give either operand, so the condition is not impossible.
    #[test]
    fn test_unknown_and_operand_is_not_nil() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
            local function f(z)
                local x = z and 1
                if x then print(x) end
                local y = z.ready and z.value
                if y then print(y) end
            end
            return f
            "#
        ));
    }
}
