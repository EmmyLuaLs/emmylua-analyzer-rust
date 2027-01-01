use crate::semantic_model::flow::flow_metrics;
use crate::{DiagnosticCode, LuaMemberKey, LuaType, VirtualWorkspace};
use emmylua_parser::{LuaAstNode, LuaIndexExpr};

#[test]
fn flag_overloads_check_both_operand_orders_and_nested_fields() {
    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"
            ---@enum (flags) Mode
            Bits = { Read = 1, Write = 4 }
            ---@enum (flags) Low
            Low = { Read = 1 }
            ---@type Mode
            current = 0
            ---@type Low
            allowed = 0
            ---@overload fun(x: integer): string
            ---@param x Mode
            ---@return boolean
            function choose(x) return true end
            ---@overload fun(x: {mode: Mode}): string
            ---@param x any
            ---@return boolean
            function nested(x) return false end
        "#,
    );
    for (a, b) in [("current", "allowed"), ("allowed", "current")] {
        let narrow = ws.ty("Low");
        let wide = ws.ty("Mode");
        assert_eq!(ws.expr_ty(&format!("{a} & {b}")), narrow);
        assert_eq!(ws.expr_ty(&format!("{a} | {b}")), wide);
    }
    for op in ["|", "~", "&"] {
        for (a, b) in [("Low.Read", "current"), ("current", "Low.Read")] {
            let call = format!("choose({a} {op} {b})");
            assert_eq!(ws.expr_ty(&call), LuaType::Boolean, "{call}");
        }
    }
    for (expr, ty) in [
        ("1", LuaType::String),
        ("5", LuaType::String),
        ("2", LuaType::Boolean),
        ("'bad'", LuaType::Boolean),
    ] {
        let call = format!("nested({{mode = {expr}}})");
        assert_eq!(ws.expr_ty(&call), ty, "{call}");
    }
}

#[test]
fn flag_reads_do_not_retrace_prior_statements() {
    for (other, expected) in [("{}", 1), ("Bits", 4)] {
        let mut ws = VirtualWorkspace::new();
        let source = format!(
            "---@enum (flags) Mode\nlocal Bits = {{ Read = 1, Write = 4 }}\n\
             local other = {other}\nother.Read = 4\nlocal value = 0\n{}",
            "value = Bits.Read\n".repeat(64) + "if value == 0 then print(value) end"
        );
        let file = ws.def(&source);
        let model = ws.analysis.semantic_model(file);
        flow_metrics::reset();
        let mut reads = 0;
        for expr in model.chunk().unwrap().descendants::<LuaIndexExpr>().skip(1) {
            let ty = model.type_of_expr_at(expr.get_syntax_id(), expr.get_position());
            assert_eq!(ty.as_integer_const(), Some(expected));
            reads += 1;
        }
        assert_eq!(reads, 64);
        // Walking back to the initial write at every read would take over 2000 steps.
        let steps = flow_metrics::trace_steps();
        assert!(steps <= reads * 4, "{other}: {steps} steps");
    }
}

#[test]
fn flags_only_apply_to_value_enums() {
    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"
            ---@class (flags) Widget
            ---@field label string
            local Widget = {}
            ---@type Widget
            widget = {}
            ---@enum (flags, key) Names
            local Keys = { Read = 1, Write = 4 }
        "#,
    );
    assert_eq!(ws.expr_ty("widget.label"), LuaType::String);
    let keys = ws.ty("Names");
    let read = ws.expr_ty("'Read'");
    let file = ws.def("---@type Names\nlocal name = 'Read'");
    let model = ws.analysis.semantic_model(file);
    assert!(model.flag_enum(&keys).is_none());
    assert!(model.type_check(&read, &keys));
    assert!(!model.type_check(&LuaType::IntegerConst(1), &keys));
}

#[test]
fn flag_metadata_const_is_local_in_luajit() {
    use crate::Emmyrc;
    use crate::config::EmmyrcLuaVersion;

    let mut config = Emmyrc::default();
    config.runtime.version = EmmyrcLuaVersion::LuaJIT;
    let mut ws = VirtualWorkspace::new_with_config(config);
    ws.def("---@meta\n---@enum (flags) Mask\nconst Mask = { A = 1 }");
    let ty = ws.ty("Mask");
    let file = ws.def("---@type Mask\nlocal value = 1");
    let model = ws.analysis.semantic_model(file);
    assert!(model.flag_enum(&ty).unwrap().runtime_name.is_none());
    assert_eq!(ws.expr_ty("Mask"), LuaType::Unknown);
}

#[test]
fn flags_metadata_is_not_a_global_table() {
    let mut ws = VirtualWorkspace::new();
    ws.def("---@meta\n---@enum (flags) Mask\nlocal Mask = { A = 1, B = 2 }");
    let ty = ws.ty("Mask");
    let file = ws.def("---@type Mask\nlocal value = 1");
    let model = ws.analysis.semantic_model(file);
    let flags = model.flag_enum(&ty).unwrap();
    assert_eq!(
        flags.describe_at(&model, 0.into(), 3).as_deref(),
        Some("A | B")
    );
    assert!(flags.runtime_name.is_none());
    assert!(model.member_infos(&ty).is_empty());
    assert_eq!(ws.expr_ty("Mask"), LuaType::Unknown);
    assert!(!ws.has_no_diagnostic(DiagnosticCode::UndefinedGlobal, "local x = Mask.A"));
    assert!(ws.has_no_diagnostic(
        DiagnosticCode::UndefinedGlobal,
        "---@type Mask\nlocal x = 1"
    ));
}

#[test]
fn flags_dotted_runtime_enum_preserves_type_and_value() {
    let mut ws = VirtualWorkspace::new();
    ws.def("---@meta\nEnums = {}\n---@enum (flags) Segments\nEnums.Segments = { A = 1, B = 2 }");
    let ty = ws.ty("Segments");
    let LuaType::Ref(id) = &ty else {
        panic!("expected a named flag type")
    };
    assert_eq!(
        ws.expr_ty("Enums.Segments.A | Enums.Segments.B"),
        LuaType::FlagConst(id.clone(), 3)
    );
    let file = ws.def("local x = Enums.Segments.A | Enums.Segments.B");
    let model = ws.analysis.semantic_model(file);
    let flags = model.flag_enum(&ty).unwrap();
    assert_eq!(flags.runtime_name.as_deref(), Some("Enums.Segments"));
    let value = model
        .file_facts()
        .unwrap()
        .decl_named("x")
        .unwrap()
        .value_expr_syntax
        .unwrap();
    assert_eq!(model.flag_value(value), Some(3));
}

#[test]
fn flags_preserve_their_enum_through_bitwise_operators() {
    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"
            ---@enum (flags) Segment
            Seg = { A = 1, C = 1 << 2, Both = 5 }
            ---@type Segment
            current = 0
        "#,
    );
    let expected = ws.ty("Segment");
    let table = ws.expr_ty("Seg");
    let current = ws.expr_ty("current");
    let file = ws.def("return Seg.A");
    let model = ws.analysis.semantic_model(file);
    let flags = model.flag_enum(&expected).expect("flag metadata");
    assert_eq!(flags.mask, 5);
    assert_eq!(
        flags.describe_at(&model, 0.into(), 5).as_deref(),
        Some("Seg.A | Seg.C")
    );
    let key = LuaMemberKey::from("A");
    assert_eq!(model.member_type(&expected, &key), None);
    let member = model.member_type(&table, &key);
    let flag = |value| LuaType::FlagConst(flags.id.clone(), value);
    assert_eq!(
        member,
        Some(flag(1)),
        "table={table:?}, current={current:?}"
    );

    for (expr, value) in [
        ("Seg.A", 1),
        ("Seg.C", 4),
        ("Seg.A | Seg.C", 5),
        ("Seg.A ~ 4", 5),
        ("1 | Seg.C", 5),
    ] {
        assert_eq!(ws.expr_ty(expr), flag(value), "{expr}");
    }
    assert_eq!(ws.expr_ty("current & Seg.A"), expected);
    assert_eq!(ws.expr_ty("current & ~Seg.A"), expected);
    assert_eq!(ws.expr_ty("~current"), LuaType::Integer);
    // Plain integer expressions keep their existing inference.
    assert_eq!(ws.expr_ty("1 | 4"), LuaType::Unknown);
}

#[test]
fn flags_rank_literal_then_enum_then_numeric_overloads() {
    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"
            ---@enum (flags) Mode
            Bits = { Read = 1, Write = 4 }
            ---@type Mode
            current = 0
            ---@alias Also Mode
            ---@type Also
            other = 0
            ---@alias Permissions Also
            ---@overload fun(xs: integer[]): string
            ---@param xs any
            ---@return boolean
            function encode(xs) return false end
            ---@overload fun(xs: Permissions[]): string
            ---@param xs any
            ---@return boolean
            function flags(xs) return false end
            ---@param m Permissions
            function invert(m) return ~m end
            ---@param m Permissions
            function negate(m) return -m end
            ---@param m Mode
            function bump(m) return m + 1 end
            ---@overload fun(x: Permissions): boolean
            ---@param x integer
            ---@return integer
            function by_alias(x) return x end
            ---@overload fun(x: 1): string
            ---@overload fun(x: Mode): boolean
            ---@param x integer
            ---@return integer
            function choose(x) return x end
            ---@overload fun(x: integer): string
            ---@param x string
            ---@return integer
            function convert(x) return 1 end
            ---@overload fun(o: {mode: 1}): string
            ---@param o any
            ---@return boolean
            function nested(o) return false end
        "#,
    );
    for (expr, expected) in [
        ("choose(Bits.Read)", LuaType::String),
        ("choose(Bits.Write)", LuaType::Boolean),
        ("choose(current)", LuaType::Boolean),
        ("choose(other)", LuaType::Boolean),
        ("by_alias(current)", LuaType::Boolean),
        ("by_alias(other)", LuaType::Boolean),
        ("choose(8)", LuaType::Integer),
        ("encode({Bits.Read, Bits.Write})", LuaType::String),
        ("encode({current, current})", LuaType::String),
        ("encode({Bits.Read, true})", LuaType::Boolean),
        ("flags({1, 4})", LuaType::String),
        ("flags({Bits.Read, 4})", LuaType::String),
        ("flags({1, 8})", LuaType::Boolean),
        ("flags({Bits.Read, [0] = 8})", LuaType::Boolean),
        ("flags({Bits.Read, label = 4})", LuaType::Boolean),
        ("choose(invert(other))", LuaType::Integer),
        ("choose(negate(other))", LuaType::Integer),
        ("bump(current)", LuaType::Integer),
        ("convert(Bits.Read)", LuaType::String),
        ("convert(current | 4)", LuaType::String),
        ("nested({mode = Bits.Read})", LuaType::String),
        ("nested({mode = Bits.Write})", LuaType::Boolean),
    ] {
        assert_eq!(ws.expr_ty(expr), expected, "{expr}");
    }
}

#[test]
fn flag_overloads_require_all_possible_values_to_match() {
    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"
            ---@enum (flags) Mode
            Bits = { Read = 1, Write = 4 }
            ---@alias Alias Mode
            ---@alias Maybe Mode?
            ---@type Alias
            current = 0
            ---@type Mode?
            optional = nil
            ---@type Maybe
            maybe = nil
            ---@type 1 | 8 | nil
            bad = 8
            ---@type 1 | 4
            good = 1
            ---@type boolean
            condition = true

            ---@overload fun(x: Mode?): string
            ---@param x any
            ---@return boolean
            function nullable(x) return false end
            ---@overload fun(x: Mode|string): string
            ---@param x any
            ---@return boolean
            function pick(x) return false end
            ---@overload fun(x: integer): string
            ---@param x any
            ---@return boolean
            function numeric(x) return false end
            ---@overload fun(x: 0|1|4|5): string
            ---@param x any
            ---@return boolean
            function cover(x) return false end
            ---@overload fun(x: integer): string
            ---@param x Mode
            ---@return boolean
            function choose(x) return false end
        "#,
    );

    for (expr, expected) in [
        ("nullable(current)", LuaType::String),
        ("nullable(bad)", LuaType::Boolean),
        ("pick(good)", LuaType::String),
        (
            "pick(condition and Bits.Read or Bits.Write)",
            LuaType::String,
        ),
        ("pick(Bits)", LuaType::Boolean),
        ("numeric(optional)", LuaType::Boolean),
        ("numeric(maybe)", LuaType::Boolean),
        ("numeric(Bits)", LuaType::Boolean),
        ("numeric(Bits.Read)", LuaType::String),
        ("numeric(1 >> current)", LuaType::String),
        ("current + 1", LuaType::Integer),
        ("cover(current | 4)", LuaType::String),
        ("choose(-(current | 4))", LuaType::String),
    ] {
        assert_eq!(ws.expr_ty(expr), expected, "{expr}");
    }
}
