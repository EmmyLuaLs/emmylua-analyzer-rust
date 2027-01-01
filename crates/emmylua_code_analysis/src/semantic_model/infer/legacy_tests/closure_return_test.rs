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
        let expected = [
            ("r_pick", "unknown"),
            ("r_call", "unknown"),
            ("r_guard", "(false|unknown)"),
            ("r_named", "unknown"),
            ("r_call_left", "unknown"),
            ("r_known", "(string|integer)"),
            ("r_falsy", "(false|integer)"),
            ("r_truthy", "(true|string)"),
            ("r_compared", "integer?"),
        ];
        let got = expected.map(|(name, _)| {
            let ty = ws.expr_ty(name);
            (name, ws.humanize_type(ty))
        });
        assert_eq!(got, expected.map(|(name, ty)| (name, ty.to_string())));
    }

    /// A value that the expression itself is computed from adds nothing to it: a counter in a field
    /// has the type of its other operands. That of a local may be unknown, but it is not nil.
    #[test]
    fn test_logical_self_reference_converges() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            local S = {}
            local count, idx, buf
            local function next_id() count = count and count + 1 or 1 return count end
            local function step() idx = idx and idx < 3 and idx + 1 or 1 return idx end
            local function get_buf() buf = buf and buf.valid and buf or {} return buf end
            local function bump() S.n = S.n and S.n + 1 or 1 return S.n end
            local function depth(n) return n.p and depth(n.p) + 1 or 0 end

            r_next_id = next_id()
            r_step = step()
            r_get_buf = get_buf()
            r_bump = bump()
            r_depth = depth({})
            "#,
        );
        let expected = [("r_bump", "integer"), ("r_depth", "integer")];
        let got = expected.map(|(name, _)| {
            let ty = ws.expr_ty(name);
            (name, ws.humanize_type(ty))
        });
        assert_eq!(got, expected.map(|(name, ty)| (name, ty.to_string())));
        for name in ["r_next_id", "r_step", "r_get_buf"] {
            let ty = ws.expr_ty(name);
            assert!(!ty.is_nullable(), "{name}: {ty:?}");
        }
    }

    /// What the index-time typer cannot tell, the VM infers, also for a function with docs that
    /// declare no return, or of another file.
    #[test]
    fn test_logical_return_of_a_documented_or_foreign_function() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "obj.lua",
            "---@class mod.Obj\n---@field title fun(self: mod.Obj): string?",
        );
        ws.def_file(
            "mod.lua",
            r#"
            local M = {}
            ---@param o mod.Obj
            function M.title(o) return o:title() or 'x' end
            ---@return integer?
            local function size() end
            function M.size() return size() or 0 end
            local Spec = {}
            Spec.__index = Spec
            function Spec.new(o)
                local self = setmetatable({}, Spec)
                self.plugins = {}
                return self
            end
            M.Spec = Spec
            function M.defaults(v, default) return type(v) == "nil" and default or v end
            return M
            "#,
        );
        ws.def(
            r#"
            local M = require("mod")
            ---@param o mod.Obj
            local function title(o) return o:title() or 'x' end
            ---@type mod.Obj
            local obj
            r_title = title(obj)
            r_foreign_title = M.title(obj)
            r_foreign_size = M.size()
            r_foreign_field = M.Spec.new(obj).plugins
            r_foreign_default = M.defaults(obj.width, 1)
            "#,
        );
        // Only an `and`/`or` result is asked of the VM: of a constructor it would make a plain table,
        // whose fields read as nil. And `unknown?` is no answer.
        for name in ["r_foreign_field", "r_foreign_default"] {
            let ty = ws.expr_ty(name);
            assert!(!ty.is_nullable(), "{name}: {ty:?}");
        }
        for (name, expected) in [
            ("r_title", "string"),
            ("r_foreign_title", "string"),
            ("r_foreign_size", "integer"),
        ] {
            let ty = ws.expr_ty(name);
            assert_eq!(ws.humanize_type(ty), expected, "{name}");
        }
    }
}
