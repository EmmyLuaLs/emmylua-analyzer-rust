//! Check enum literals in conditions and unsupported bits in flag expressions.

use emmylua_parser::{
    BinaryOperator, LuaAst, LuaAstNode, LuaBinaryExpr, LuaExpr, LuaLiteralToken, LuaParenExpr,
    LuaSyntaxId, LuaUnaryExpr, UnaryOperator,
};
use hashbrown::HashMap;
use rowan::WalkEvent;

use crate::semantic_db::def::TypeDefKind;
use crate::semantic_model::flags::checked_operator;
use crate::semantic_model::infer::vm::binary_type;
use crate::{DiagnosticCode, FlagEnum, LuaType, SemanticModel};

use super::{CheckContext, Checker};

pub struct EnumValueMismatchChecker;

/// Keep the enum contract even when an outer filter removes invalid bits.
/// Until that filter is reached, an XOR can cancel these bits without
/// introducing another invalid operand.
struct Operand {
    ty: LuaType,
    pending: i64,
}

fn pending_bits(op: BinaryOperator, left: i64, right: i64) -> i64 {
    match op {
        BinaryOperator::OpBAnd => left & right,
        BinaryOperator::OpBXor => left ^ right,
        BinaryOperator::OpBOr => left | right,
        _ => 0,
    }
}

impl Checker for EnumValueMismatchChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::EnumValueMismatch];

    fn check(context: &mut CheckContext<'_>, model: &SemanticModel<'_>) {
        let Some(chunk) = model.chunk() else {
            return;
        };
        // Visit children first so a chain like `a | b | c` only infers `a | b` once.
        let mut results = HashMap::new();
        let mut filters = HashMap::new();
        for event in chunk.walk_descendants::<LuaExpr>() {
            let binary = match event {
                WalkEvent::Leave(LuaExpr::BinaryExpr(binary)) => {
                    if binary.get_op_token().is_some_and(|token| {
                        matches!(
                            token.get_op(),
                            BinaryOperator::OpBOr
                                | BinaryOperator::OpBXor
                                | BinaryOperator::OpBAnd
                                | BinaryOperator::OpShl
                                | BinaryOperator::OpShr
                        )
                    }) {
                        check_constant_mask(context, model, LuaExpr::BinaryExpr(binary.clone()));
                    }
                    binary
                }
                WalkEvent::Leave(LuaExpr::UnaryExpr(unary)) => {
                    check_complement(context, model, unary, &mut filters);
                    continue;
                }
                _ => continue,
            };
            let Some(op) = checked_operator(&binary) else {
                continue;
            };
            let Some((left, right)) = binary.get_exprs() else {
                continue;
            };
            // Ordinary enums compare literal text against the declared enum.
            // Flow narrowing and Lua's first-return adjustment below are for flags.
            if matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe)
                && matches!(
                    binary.get_parent::<LuaAst>(),
                    Some(LuaAst::LuaIfStat(_) | LuaAst::LuaElseIfClauseStat(_))
                )
            {
                for (value, other) in [(&right, &left), (&left, &right)] {
                    if matches!(value, LuaExpr::LiteralExpr(_)) {
                        let ty = model.type_of_expr(other.get_syntax_id());
                        check_enum_literal(context, model, value, &ty);
                    }
                }
            }
            let mut operand = |expr: &LuaExpr| {
                results
                    .remove(&expr.get_syntax_id())
                    .unwrap_or_else(|| Operand {
                        ty: match expr {
                            LuaExpr::IndexExpr(_) => {
                                model.type_of_expr_at(expr.get_syntax_id(), expr.get_position())
                            }
                            _ => model.type_of_expr_node(expr),
                        }
                        .get_result_slot_type(0)
                        .unwrap_or(LuaType::Nil),
                        pending: 0,
                    })
            };
            let lhs = operand(&left);
            let rhs = operand(&right);
            let from_left =
                check_flag_pair(context, model, &lhs, &right, &rhs.ty, op, &mut filters);
            let from_right =
                check_flag_pair(context, model, &rhs, &left, &lhs.ty, op, &mut filters);
            let mut outer = LuaExpr::BinaryExpr(binary);
            while let Some(paren) = outer.get_parent::<LuaParenExpr>() {
                outer = LuaExpr::ParenExpr(paren);
            }
            if let Some(parent) = outer.get_parent::<LuaBinaryExpr>()
                && checked_operator(&parent).is_some()
            {
                // Keep checking subsequent operands, but do not diagnose the
                // same unsupported bit again on the whole subexpression.
                let result = from_left.or(from_right).unwrap_or_else(|| Operand {
                    ty: binary_type(model, op, &lhs.ty, &rhs.ty, None),
                    pending: pending_bits(op, lhs.pending, rhs.pending),
                });
                results.insert(outer.get_syntax_id(), result);
            }
        }
    }
}

/// `use(1 | 8)` has no named flag operand. Check the complete constant only
/// when a surrounding annotation supplies a mask. Nested operands may be
/// cleared by an outer operator, so their values alone are inconclusive.
fn check_constant_mask(
    context: &mut CheckContext<'_>,
    model: &SemanticModel<'_>,
    mut expr: LuaExpr,
) {
    while let Some(paren) = expr.get_parent::<LuaParenExpr>() {
        expr = LuaExpr::ParenExpr(paren);
    }
    if matches!(
        expr.get_parent::<LuaAst>(),
        Some(LuaAst::LuaBinaryExpr(_) | LuaAst::LuaUnaryExpr(_))
    ) {
        return;
    }
    if let Some(value) = model.constant_integer(&expr)
        && let Some(flags) = model.flags_for_literal(&expr)
    {
        check_bits(context, &flags, &expr, value);
    }
}

/// Track what happens to bits introduced by one operand. AND can
/// remove a bit permanently, while two XORs of the same bit cancel.
#[derive(Clone, Copy, Default)]
struct MaskFilter {
    cleared: i64,
    toggled: i64,
}

impl MaskFilter {
    fn include(&mut self, model: &SemanticModel, op: BinaryOperator, other: Option<&LuaType>) {
        match (op, other.and_then(LuaType::as_integral_value)) {
            (BinaryOperator::OpBOr, _) => {}
            (BinaryOperator::OpBAnd, Some(n)) => self.cleared |= !n,
            (BinaryOperator::OpBXor, Some(n)) => self.toggled ^= n,
            // XOR with a typed flag can only toggle bits in its mask.
            (BinaryOperator::OpBXor, None) => {
                self.cleared |= other
                    .and_then(|ty| model.display_flag_enum(ty))
                    .map_or(-1, |flags| flags.mask);
            }
            _ => self.cleared = -1, // An unknown filter might remove every bit.
        }
    }

    fn remaining(self, bits: i64) -> i64 {
        bits & !self.cleared & !self.toggled
    }
}

/// `(m | 2) & 5` removes bit 2, whereas `(m | 2) & 7` retains it.
/// Cache the outer filters so a chain with many bad operands stays linear.
fn filtered_bits(
    model: &SemanticModel,
    operand: &LuaExpr,
    filters: &mut HashMap<LuaSyntaxId, MaskFilter>,
    bits: i64,
) -> i64 {
    let Some(inner) = operand.get_parent::<LuaBinaryExpr>() else {
        return bits;
    };
    let mut expr = LuaExpr::BinaryExpr(inner);
    let mut path = Vec::new();
    let mut filter = MaskFilter::default();
    loop {
        let id = expr.get_syntax_id();
        if let Some(cached) = filters.get(&id) {
            filter = *cached;
            break;
        }
        while let Some(paren) = expr.get_parent::<LuaParenExpr>() {
            expr = LuaExpr::ParenExpr(paren);
        }
        let Some(parent) = expr.get_parent::<LuaBinaryExpr>() else {
            break;
        };
        let Some(op) = checked_operator(&parent) else {
            break;
        };
        let other = match op {
            BinaryOperator::OpBOr => None,
            BinaryOperator::OpBAnd | BinaryOperator::OpBXor => {
                model.expected_literal_type(&expr, 0)
            }
            _ => break,
        };
        path.push((id, op, other));
        expr = LuaExpr::BinaryExpr(parent);
    }
    for (id, op, other) in path.into_iter().rev() {
        filter.include(model, op, other.as_ref());
        filters.insert(id, filter);
    }
    filter.remaining(bits)
}

fn check_complement(
    context: &mut CheckContext<'_>,
    model: &SemanticModel<'_>,
    unary: LuaUnaryExpr,
    filters: &mut HashMap<LuaSyntaxId, MaskFilter>,
) {
    if unary
        .get_op_token()
        .is_none_or(|token| token.get_op() != UnaryOperator::OpBNot)
    {
        return;
    }
    check_constant_mask(context, model, LuaExpr::UnaryExpr(unary.clone()));
    let Some(inner) = unary.get_expr() else {
        return;
    };
    let Some(ty) = model.type_of_expr_node(&inner).get_result_slot_type(0) else {
        return;
    };
    if ty.as_integral_value().is_some() {
        return; // Constant complements already participate in ordinary type checks.
    }
    let Some(source) = model.display_flag_enum(&ty) else {
        return;
    };
    // Every bit outside the input mask is set by the complement. OR
    // preserves these bits, while XOR can clear the ones it toggles.
    let mut filter = MaskFilter::default();
    let mut expr = LuaExpr::UnaryExpr(unary);
    loop {
        while let Some(paren) = expr.get_parent::<LuaParenExpr>() {
            expr = LuaExpr::ParenExpr(paren);
        }
        let parent = expr.get_parent::<LuaBinaryExpr>();
        let op = parent.as_ref().and_then(checked_operator);
        if parent.is_some() && op.is_none() {
            return;
        }
        let Some(expected) = model.expected_literal_type(&expr, 0) else {
            return;
        };
        if op != Some(BinaryOperator::OpBAnd)
            && let Some(target) = model.display_flag_enum(&expected)
        {
            check_bits(
                context,
                &target,
                &expr,
                filtered_bits(model, &expr, filters, filter.remaining(!source.mask)),
            );
            return;
        }
        let (Some(parent), Some(op)) = (parent, op) else {
            return;
        };
        filter.include(model, op, Some(&expected));
        expr = LuaExpr::BinaryExpr(parent);
    }
}

fn check_flag_pair(
    context: &mut CheckContext<'_>,
    model: &SemanticModel<'_>,
    source: &Operand,
    expr: &LuaExpr,
    actual: &LuaType,
    op: BinaryOperator,
    filters: &mut HashMap<LuaSyntaxId, MaskFilter>,
) -> Option<Operand> {
    let enum_type = &source.ty;
    let comparison = matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe);
    let flags = model.display_flag_enum(enum_type)?;
    let actual = &model.mask_operand(expr, actual.clone());
    if let Some(value) = actual.as_integral_value() {
        if comparison {
            check_bits(context, &flags, expr, value);
            return None;
        }
        let outside = value & !flags.mask;
        if outside != 0
            && model.flag_enum(actual).is_some()
            && model.bitwise_flag_mask(op, enum_type, actual).is_some()
        {
            return None;
        }
        let mut pending = pending_bits(op, source.pending, outside);
        if pending == 0 && source.pending == 0 {
            return None;
        }
        // An AND never introduces bits. A bit canceled by XOR also no
        // longer belongs to the current operand.
        if op != BinaryOperator::OpBAnd && pending & outside != 0 {
            let bits = filtered_bits(model, expr, filters, pending & outside);
            check_bits(context, &flags, expr, bits);
            pending &= !bits;
        }
        return Some(Operand {
            ty: LuaType::Ref(flags.id.clone()),
            pending,
        });
    }
    let flag_table = matches!(actual, LuaType::TableConst(table)
        if model.table_enum_def(table.file_id, table.value).is_some_and(|def| def.flags.enum_flags));
    if (actual.is_boolean()
        || flag_table
        || matches!(
            actual,
            LuaType::StringConst(_) | LuaType::FloatConst(_) | LuaType::Nil
        ))
        && (!comparison || !model.type_check(actual, enum_type))
    {
        context.add_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            expr.get_range(),
            t!(
                "Expected an integer mask for %{name}, got %{value}",
                name = flags.name.as_str(),
                value = expr.syntax().text().to_string()
            ),
        );
    }
    None
}

fn check_bits(context: &mut CheckContext<'_>, flags: &FlagEnum, expr: &LuaExpr, value: i64) {
    if !flags.contains(value) {
        context.add_diagnostic(
            DiagnosticCode::EnumValueMismatch,
            expr.get_range(),
            t!(
                "Value sets bits %{bits} outside the %{name} mask %{mask}",
                bits = format!("{:#x}", value & !flags.mask),
                name = flags.name.as_str(),
                mask = format!("{:#x}", flags.mask)
            ),
        );
    }
}

fn check_enum_literal(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    value_expr: &LuaExpr,
    enum_type: &LuaType,
) {
    let (LuaType::Ref(id) | LuaType::Def(id)) = enum_type else {
        return;
    };
    let Some(def) = semantic_model.type_def_of(id) else {
        return;
    };
    if def.kind != TypeDefKind::Enum || def.flags.enum_flags {
        return;
    }
    // Constant literal text.
    let Some(value_text) = literal_text(value_expr) else {
        return;
    };
    // Enum value text set: `@field` (owner=TypeDef) plus runtime table fields (`local Status = {...}`, owner=Decl).
    let tree = semantic_model.syntax_tree().expect("tree");
    let root = tree.get_red_root();
    let mut member_refs = semantic_model.members_of_owner(&def.id).as_slice().to_vec();
    if let Some(facts) = semantic_model.file_facts_of(def.file_id)
        && let Some(decl) = facts.decl_named(def.name.as_str())
    {
        member_refs.extend(semantic_model.members_of_owner(&decl.id).iter().cloned());
    }
    let enum_value_texts: Vec<String> = member_refs
        .iter()
        .filter_map(|member_ref| {
            let facts = semantic_model.file_facts_of(member_ref.file_id)?;
            let member = facts.member_by_id(&member_ref.id)?;
            let value_syntax = member.value_syntax?;
            let node = value_syntax.to_node_from_root(&root)?;
            // Runtime member: LuaExpr literal; `@field`: doc type literal node.
            if let Some(text) = LuaExpr::cast(node.clone()).and_then(|expr| literal_text(&expr)) {
                return Some(text);
            }
            let raw = node.text().to_string();
            Some(raw.trim_matches(['"', '\'']).to_string())
        })
        .collect();
    if enum_value_texts.iter().any(|text| text == &value_text) {
        return;
    }
    context.add_diagnostic(
        DiagnosticCode::EnumValueMismatch,
        value_expr.get_range(),
        t!(
            "Value '%{value}' does not match any enum value. Expected one of: %{enum_values}",
            value = value_text,
            enum_values = enum_value_texts.join(", ")
        ),
    );
}

/// Text of a literal expression (number / string / boolean).
fn literal_text(expr: &LuaExpr) -> Option<String> {
    let LuaExpr::LiteralExpr(lit) = expr else {
        return None;
    };
    match lit.get_literal()? {
        LuaLiteralToken::Number(number) => Some(format!("{}", number.get_number_value())),
        LuaLiteralToken::String(str) => Some(str.get_value()),
        LuaLiteralToken::Bool(bool) => Some(bool.is_true().to_string()),
        LuaLiteralToken::Nil(_) => Some("nil".to_string()),
        _ => None,
    }
}
