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

    /// #888: an upvalue read must include writes that follow the closure definition.
    #[test]
    fn test_issue_888() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
        local mytable = {}
        local bar = nil
        function foo()
          if bar then
            table.insert(mytable, 'hello')
          end
        end

        bar = true
        foo()
        "#
        ));
    }

    #[test]
    fn repro_issue_1319() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "def.lua",
            r#"
            G = {}

            --- @type table<string, string?>
            G.envA = setmetatable({}, {
              __index = function(_, k)
                local v = os.getenv(k)
                if v == nil then return nil end
                return v
              end,
            })

            --- @type table<string, string?>
            G.envD = setmetatable({}, { __index = function(_, k) return 'always' end })
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
            if G.envA.X then print 'A' end
            if G.envD.X then print 'D' end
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

    /// A local declared outside the function and written inside it keeps the
    /// written value for later calls, so the guarded read is not constant.
    #[test]
    fn test_upvalue_written_later_in_same_function_is_not_constant() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
        local armed = false
        local function arm()
            if armed then return end
            armed = true
        end

        arm()
        arm()
        "#
        ));
    }

    /// Same shape when the local lives in an enclosing function instead of the
    /// chunk: the nested function still persists its writes between calls.
    #[test]
    fn test_local_in_enclosing_function_written_later_is_not_constant() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
        local function acquire()
            local fired = false
            local function fire()
                if fired then return end
                fired = true
            end
            fire()
            fire()
        end
        "#
        ));
    }

    /// A later write of the same constant leaves the guarded read constant.
    #[test]
    fn test_upvalue_rewritten_with_same_constant_still_reports() {
        let diagnostics = check::test::check_source(
            r#"
        local armed = false
        local function check()
            if armed then return end
            armed = false
        end
        check()
        check()
        "#,
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| d.code == DiagnosticCode::UnnecessaryIf)
                .count(),
            1,
            "{diagnostics:#?}"
        );
    }

    /// A later write of a different constant makes the read non-constant.
    #[test]
    fn test_upvalue_rewritten_with_different_constant_is_not_constant() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
        local armed = false
        local function check()
            if armed then return end
            armed = true
        end
        check()
        check()
        "#
        ));
    }

    /// A non-constant later write also makes the read non-constant.
    #[test]
    fn test_upvalue_rewritten_with_non_constant_is_not_constant() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            r#"
        ---@param flag boolean
        local function acquire(flag)
            local armed = false
            local function check()
                if armed then return end
                armed = flag
            end
            check()
            check()
        end
        "#
        ));
    }

    #[test]
    fn test_unwritten_top_level_local_still_reports() {
        let diagnostics = check::test::check_source(
            r#"
        local x = false
        if x then
            print('never')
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

    /// Literal conditions stay constant regardless of the guard above.
    #[test]
    fn test_literal_constant_conditions_still_report() {
        let diagnostics = check::test::check_source(
            r#"
        if false then
            print('never')
        end
        if true then
            print('always')
        end
        "#,
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| d.code == DiagnosticCode::UnnecessaryIf)
                .count(),
            2,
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
