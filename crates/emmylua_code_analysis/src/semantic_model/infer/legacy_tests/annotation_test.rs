#[cfg(test)]
mod test {
    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn test_issue_223() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.has_no_diagnostic(
            DiagnosticCode::ReturnTypeMismatch,
            r#"
        --- @return integer
        function foo()
            local a
            return a --[[@as integer]]
        end
        "#,
        );
    }

    // workaround for table
    #[test]
    fn test_issue_234() {
        use crate::LuaType;

        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        let gg_file = ws.def(
            r#"
        GG = {} --- @type table

        GG.f = {}

        function GG.fun() end

        function GG.f.fun() end
        "#,
        );

        let ty = ws.expr_ty("GG.fun");
        // Assert the structural identity instead of a hardcoded `FileId` literal:
        // that literal breaks whenever the bundled std-lib file count changes.
        let LuaType::Signature(signature_id) = ty else {
            panic!("expected the `GG.fun` signature, got {ty:?}");
        };
        assert_eq!(
            signature_id.get_file_id(),
            gg_file,
            "`GG.fun` must resolve to the closure declared in the same file"
        );
        // Byte offset of `function GG.fun() end` in the snippet above (kept at 8-space indent).
        assert_eq!(u32::from(signature_id.get_position()), 76);
    }

    #[test]
    fn test_issue_493() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        local async = {}
        --- @async
        --- @generic T, R
        --- @param argc integer
        --- @param func fun(...:T..., cb: fun(...:R...))
        --- @param ... T...
        --- @return R...
        function async.await(argc, func, ...)
            error('not implemented')
        end

        --- @param func async fun()
        function async.run(func)
            error('not implemented')
        end

        --- @alias FsStat {path: string, type:string, size:integer}

        --- @param path string
        --- @param callback fun(stat: FsStat)
        local function fs_stat(path, callback)
            error('not implemented')
        end

        async.run(function ()
            stat = async.await(2, fs_stat, 'a.lua')
        end)

        "#,
        );

        let ty = ws.expr_ty("stat");
        let expected = ws.ty("FsStat");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_issue_497() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        --- @generic T, R
        --- @param argc integer
        --- @param func fun(...:T..., cb: fun(...:R...))
        --- @return async fun(...:T...):R...
        local function wrap(argc, func) end

        --- @param a string
        --- @param b string
        --- @param callback fun(out: string)
        local function system(a, b, callback) end

        local wrapped = wrap(3, system)
        -- type is 'async fun(a: string, b: string): unknown'

        d = wrapped("a", "b")
        "#,
        );

        let ty = ws.expr_ty("d");
        let expected = ws.ty("string");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_generic_type_inference() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::TypeNotFound,
            r#"
            ---@class AnonymousObserver<T>: Observer<T>
        "#,
        ));
    }

    #[test]
    fn test_class_super_cycle_filters_query_supers() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CircleDocClass,
            r#"
            ---@class ClassCycleA: ClassCycleB
            ---@class ClassCycleB: ClassCycleA
            "#,
        ));
    }

    #[test]
    fn test_generic_class_super_cycle_reports_diagnostic() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::CircleDocClass,
            r#"
            ---@class GenericCycleA<T>: GenericCycleB<T>
            ---@class GenericCycleB<T>: GenericCycleA<T>
            "#,
        ));
    }

    #[test]
    fn test_pure_alias_cycle_collapses_to_any() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
            ---@alias AliasCycleA AliasCycleB
            ---@alias AliasCycleB AliasCycleA
            ---@type AliasCycleA
            AliasValue = nil
            "#,
        );

        assert_eq!(ws.expr_ty("AliasValue.field"), ws.ty("any"));
    }

    #[test]
    fn test_generic_type_extends() {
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
            ---@class State
            ---@field a string

            ---@class StateMachine<T: State>
            ---@field aaa T
            ---@field new fun(self: self): self
            StateMachine = meta("StateMachine")

            ---@return self
            function StateMachine:abc()
            end


            ---@return self
            function StateMachine:__init()
            end
            "#,
        );
        {
            ws.def(
                r#"
            A = StateMachine:new()
            "#,
            );
            let ty = ws.expr_ty("A");
            let expected = ws.ty("StateMachine<State>");
            assert_eq!(ty, expected);
        }
        {
            ws.def(
                r#"
            B = StateMachine:abc()
            "#,
            );
            let ty = ws.expr_ty("B");
            let expected = ws.ty("StateMachine<State>");
            assert_eq!(ty, expected);
        }
        {
            ws.def(
                r#"
            ---@class DefaultBox<T = string>
            local DefaultBox = {}

            ---@return self
            function DefaultBox:clone()
            end

            DefaultBoxResult = DefaultBox:clone()
            "#,
            );
            let ty = ws.expr_ty("DefaultBoxResult");
            let expected = ws.ty("DefaultBox<string>");
            assert_eq!(ty, expected);
        }
        {
            ws.def(
                r#"
            ---@class UnknownBox<T>
            local UnknownBox = {}

            ---@return self
            function UnknownBox:clone()
            end

            UnknownBoxResult = UnknownBox:clone()
            "#,
            );
            let ty = ws.expr_ty("UnknownBoxResult");
            assert_eq!(ws.humanize_type(ty), "UnknownBox<unknown>");
        }
    }

    #[test]
    fn test_merge_right_mapped_type() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        ---@generic T: table, U: table
        ---@param a T
        ---@param b U
        ---@return Merge<T, U>
        local function extend(a, b) end

        ---@type { x: number, y: number }
        local a = { x = 1, y = 2 }

        ---@type { y: string, z: boolean }
        local b = { y = "hello", z = true }

        c = extend(a, b)
        "#,
        );

        let ty = ws.expr_ty("c.y");
        let expected = ws.ty("string");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_extend_with_policy_overwrite() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        ---@overload fun<T: table, U: table>(a: T, b: U, policy: "never"): T & U
        ---@overload fun<T: table, U: table>(a: T, b: U, policy: "right"): Merge<T, U>
        ---@overload fun<T: table, U: table>(a: T, b: U, policy: "left"): Merge<U, T>
        ---@generic T: table, U: table
        ---@param a T
        ---@param b U
        ---@param policy "never" | "left" | "right"
        ---@return (T & U) | Merge<T, U> | Merge<U, T>
        local function extend(a, b, policy) end

        ---@type { x: number, y: number }
        local a = { x = 1, y = 2 }

        ---@type { y: string, z: boolean }
        local b = { y = "hello", z = true }

        c_never = extend(a, b, "never")
        c_right = extend(a, b, "right")
        c_left = extend(a, b, "left")
        "#,
        );

        let never_ty = ws.expr_ty("c_never.y");
        let never_expected = ws.ty("never");
        assert_eq!(never_ty, never_expected);

        let right_ty = ws.expr_ty("c_right.y");
        let right_expected = ws.ty("string");
        assert_eq!(right_ty, right_expected);

        let left_ty = ws.expr_ty("c_left.y");
        let left_expected = ws.ty("number");
        assert_eq!(left_ty, left_expected);
    }

    #[test]
    fn test_intersection_conflict_yields_never() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
        ---@return { y: number } & { y: string }
        local function foo() end

        c = foo()
        "#,
        );

        let ty = ws.expr_ty("c.y");
        let expected = ws.ty("never");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_type_return_usage() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::AnnotationUsageError,
            r#"
            ---@type string
            return ""
        "#,
        ));
    }

    #[test]
    fn test_union_parameter_call_inference() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@alias Mode 'a' | 'b'

            ---@param x? string | integer
            ---@return integer
            function opt_union(x) return 1 end

            ---@param x string | integer
            ---@return integer
            function req_union(x) return 1 end

            ---@param x? Mode
            ---@return integer
            function opt_alias(x) return 1 end

            OPT0 = opt_union()
            OPT1 = opt_union("a")
            OPT2 = opt_union(1)
            REQ1 = req_union("a")
            REQ2 = req_union(1)
            ALIAS0 = opt_alias()
            ALIAS1 = opt_alias("a")
            "#,
        );

        let expected = ws.ty("integer");
        for name in ["OPT0", "OPT1", "OPT2", "REQ1", "REQ2", "ALIAS0", "ALIAS1"] {
            assert_eq!(ws.expr_ty(name), expected, "{name} must infer integer");
        }

        // Union parameters still reject values outside the union.
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@param x? string | integer
            function takes_union(x) end
            takes_union(true)
            "#,
        ));
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
            ---@alias Mode2 'a' | 'b'
            ---@param x? Mode2
            function takes_mode(x) end
            takes_mode("c")
            "#,
        ));
    }

    #[test]
    fn test_table_argument_not_accepted_for_primitive_union_param() {
        let mut ws = VirtualWorkspace::new();
        let source = r#"
            ---@param x? number
            ---@return string
            function needs_number(x) return "" end
            RESULT = needs_number({})
        "#;
        ws.def(source);

        let ty = ws.expr_ty("RESULT");
        assert_eq!(ws.humanize_type(ty), "unknown");
        assert!(!ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, source,));
    }

    #[test]
    fn test_optional_union_parameter_keeps_generic_binding() {
        let mut ws = VirtualWorkspace::new();

        ws.def(
            r#"
            ---@generic T
            ---@param x T | nil
            ---@return T | nil
            local function pass(x) return x end

            GENERIC0 = pass(1)
            GENERIC1 = pass("a")
            GENERIC_NIL = pass(nil)
            "#,
        );

        assert_eq!(ws.expr_ty("GENERIC0"), ws.ty("integer?"));
        assert_eq!(ws.expr_ty("GENERIC1"), ws.ty("string?"));
        // The plain `T` member binds to the actual `nil`; this predates the
        // union-matching change and keeps `T | nil` calls precise instead of
        // dropping the resolved slot.
        let generic_nil = ws.expr_ty("GENERIC_NIL");
        assert!(
            generic_nil.is_nullable(),
            "T | nil call must stay nullable: {generic_nil:?}"
        );
        assert!(
            !generic_nil.is_unknown(),
            "T | nil call must resolve: {generic_nil:?}"
        );
    }
}
