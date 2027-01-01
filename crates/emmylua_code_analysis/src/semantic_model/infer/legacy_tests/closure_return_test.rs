#[cfg(test)]
mod test {
    use crate::{DiagnosticCode, VirtualWorkspace};

    fn assert_inferred_return_without_nil(code: &str) {
        let mut ws = VirtualWorkspace::new();

        ws.def(code);

        let ty = ws.expr_ty("result");
        let expected = ws.ty("integer");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_flow() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
        --- @return string[] stdout
        --- @return string? stderr
        local function foo() end

        --- @param _a string[]
        local function bar(_a) end

        local a = {}

        a = foo()

        b = a
        "#,
        );
        let ty = ws.expr_ty("b");
        let expected = ws.ty("string[]");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_issue_265() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ReturnTypeMismatch,
            r#"
        local function bar()
            return ''
        end

        --- @return integer
        function foo()
            return bar() --[[@as integer]]
        end

        "#,
        ));
    }

    #[test]
    fn test_issue_464() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::ReturnTypeMismatch,
            r#"
                ---@class D31
                ---@field func? fun(a:number, b:string):number

                ---@type D31
                local f = {
                    func = function(a, b)
                        return "a"
                    end,
                }
        "#,
        ));

        assert!(ws.has_no_diagnostic_in_namespace(
            DiagnosticCode::ReturnTypeMismatch,
            r#"
                ---@class D31
                ---@field func? fun(a:number, b:string):number

                ---@type D31
                local f = {
                    func = function(a, b)
                        return a
                    end,
                }
        "#,
        ));
    }

    #[test]
    fn test_inferred_return_preserves_never() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        ---@return { y: number } & { y: string }
        local function impossible() end

        local function f()
            return impossible().y
        end

        result = f()
        "#,
        );

        assert_eq!(ws.expr_ty("result"), ws.ty("never"));
    }

    #[test]
    fn test_member_doc_return_preserves_never() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        ---@return { y: number } & { y: string }
        local function impossible() end

        ---@class ClosureTest
        ---@field e fun(): never
        ---@field e fun(): never
        local Test

        function Test.e()
            return impossible().y
        end

        result = Test.e()
        "#,
        );

        assert_eq!(ws.expr_ty("result"), ws.ty("never"));
    }

    #[test]
    fn test_inferred_return_from_truthy_loops() {
        for code in [
            r#"
        local function f()
            while true do
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            while (true) do
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            while 1 == 1 do
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            while 1 do
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            while {} do
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            repeat
                return 1
            until true
        end

        result = f()
        "#,
            r#"
        local function f()
            repeat
                return 1
            until 1 == 1
        end

        result = f()
        "#,
            r#"
        local function f()
            repeat
                return 1
            until "done"
        end

        result = f()
        "#,
            r#"
        local function f()
            repeat
                return 1
            until function() end
        end

        result = f()
        "#,
            r#"
        local function f(a)
            repeat
                if a then
                    return 1
                end
            until true

            return 2
        end

        result = f()
        "#,
        ] {
            assert_inferred_return_without_nil(code);
        }
    }

    #[test]
    fn test_inferred_return_from_truthy_ifs() {
        for code in [
            r#"
        local function f()
            if 1 == 1 then
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            if 1 then
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            if {} then
                return 1
            end
        end

        result = f()
        "#,
            r#"
        local function f()
            if "done" then
                return 1
            end
        end

        result = f()
        "#,
        ] {
            assert_inferred_return_without_nil(code);
        }
    }

    #[test]
    fn test_inferred_return_from_infinite_repeat_does_not_assume_nil() {
        assert_inferred_return_without_nil(
            r#"
        local function f(a)
            repeat
                if a then
                    return 1
                end
            until false
        end

        result = f()
        "#,
        );
    }

    #[test]
    fn test_inferred_return_from_truthy_while_with_break_before_return() {
        assert_inferred_return_without_nil(
            r#"
        local function f(done)
            while true do
                if done then
                    break
                end
            end

            return 1
        end

        result = f()
        "#,
        );
    }

    #[test]
    fn test_inferred_return_from_infinite_repeat_with_break_before_return() {
        assert_inferred_return_without_nil(
            r#"
        local function f(done)
            repeat
                if done then
                    break
                end
            until false

            return 1
        end

        result = f()
        "#,
        );
    }

    #[test]
    fn test_return_flow_keeps_local_while_call_condition_dynamic() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        local should_enter_loop = function()
            return true
        end

        local function f()
            while should_enter_loop() do
                return 1
            end

            return ""
        end

        result = f()
        "#,
        );

        let ty = ws.expr_ty("result");
        let expected = ws.ty("integer|string");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_return_flow_keeps_global_if_call_condition_dynamic() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        function should_take_branch()
            return true
        end

        local function f()
            if should_take_branch() then
                return 1
            else
                return ""
            end
        end

        result = f()
        "#,
        );

        let ty = ws.expr_ty("result");
        let expected = ws.ty("integer|string");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_inferred_return_rows_keep_missing_slots_and_final_calls() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            local function tail() return 'text' end
            ---@param flag boolean
            local function choose(flag)
                if flag then return 1 end
                return 1, tail()
            end
            first, second = choose(true)
            "#,
        );

        assert_eq!(ws.expr_ty("first"), ws.ty("integer"));
        assert_eq!(ws.expr_ty("second"), ws.ty("string|nil"));
    }

    /// `a and b` gives the falsy part of `a` or `b`, `a or b` the truthy part of `a` or `b`. With
    /// an operand of unknown type the result is not known from the other operand alone.
    #[test]
    fn test_inferred_return_of_a_logical_expression() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@type boolean
            local flag
            ---@type string?
            local name

            local function pick(z) return flag and z or 's' end
            local function call(z) return flag and z() or 's' end
            local function guard(z) return flag and z end
            local function named(z) return name and z or 1 end
            local function call_left(z) return z() or 1 end
            local function known() return flag and 1 or 's' end
            local function falsy() return flag and 1 end
            local function truthy() return flag or 's' end
            local function compared(a) return a == 1 and 1 or nil end

            r_pick = pick({})
            r_call = call({})
            r_guard = guard({})
            r_named = named({})
            r_call_left = call_left({})
            r_known = known()
            r_falsy = falsy()
            r_truthy = truthy()
            r_compared = compared(1)
            "#,
        );
        let got: Vec<String> = [
            "r_pick",
            "r_call",
            "r_guard",
            "r_named",
            "r_call_left",
            "r_known",
            "r_falsy",
            "r_truthy",
            "r_compared",
        ]
        .iter()
        .map(|name| {
            let ty = ws.expr_ty(name);
            format!("{name}: {}", ws.humanize_type(ty))
        })
        .collect();
        assert_eq!(
            got,
            [
                "r_pick: unknown",
                "r_call: unknown",
                "r_guard: (false|unknown)",
                "r_named: unknown",
                "r_call_left: unknown",
                "r_known: (string|integer)",
                "r_falsy: (false|integer)",
                "r_truthy: (true|string)",
                "r_compared: integer?",
            ]
        );
    }
}
