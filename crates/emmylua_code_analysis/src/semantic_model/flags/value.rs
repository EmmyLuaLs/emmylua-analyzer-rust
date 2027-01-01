//! Evaluate flag constants and recover known values for hover.
use super::FlagEnum;
use crate::semantic_db::flow::FlowEffect;
use crate::semantic_db::types::{checked_integer_arithmetic, exact_integer};
use crate::semantic_model::prelude::*;
use emmylua_parser::{
    BinaryOperator, LuaAstToken, LuaSyntaxToken, UnaryOperator, float_token_value, int_token_value,
};

impl SemanticModel<'_> {
    /// Prefer the value at the reference over the declaration initializer.
    /// After a conditional or unknown write, avoid reporting stale flag states.
    pub fn flags_for_decl(
        &self,
        decl: &Decl,
        ty: &LuaType,
        token: Option<&LuaSyntaxToken>,
    ) -> Option<(Rc<FlagEnum>, i64)> {
        let offset = token.map(|t| t.text_range().start());
        let flags = match ty {
            LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) => {
                let target = self
                    .type_of_decl_assign_target_at(&decl.id, offset.unwrap_or(decl.name_offset()));
                self.display_flag_enum(&target)?
            }
            _ => self.display_flag_enum(ty)?,
        };
        // The LHS is evaluated before the new value is in the flow graph.
        // Show the assigned result, even when that means losing a known value.
        if let Some(expr) = token.and_then(|t| t.parent()).and_then(LuaExpr::cast)
            && let Some((rhs, slot)) = Self::assignment_rhs(&expr)
        {
            let value = if slot == 0 {
                self.flag_value(rhs.get_syntax_id())?
            } else {
                self.type_of_expr_at(rhs.get_syntax_id(), rhs.get_position())
                    .get_result_slot_type(slot)?
                    .as_integer_const()?
            };
            return Some((flags, value));
        }
        // A flow refinement overrides the initializer. For an inferred declaration
        // evaluate the original expression at its own position, including member writes.
        let value = ty
            .as_integer_const()
            .filter(|_| self.type_of_decl(&decl.id).as_ref() != Some(ty));
        let mut syntax = decl.value_expr_syntax;
        // A caller in another file has no point in this CFG. It can rely
        // on a global initializer only if there are no other assignments.
        if offset.is_none()
            && let Some(tree) = self.flow_tree()
            && tree.decl_assignment_flows(&decl.id).any(|id| {
                tree.get_flow_node(id)
                    .and_then(|node| node.kind.assignment_syntax())
                    != decl.owner_syntax
            })
        {
            return None;
        }
        if let Some(offset) = offset
            && !decl.name_range.contains(offset)
            && let Some(tree) = self.flow_tree()
            && tree.has_decl_assignment(&decl.id)
        {
            // A captured local may be reassigned before its closure is called.
            let closure = self.enclosing_closure_at(offset);
            if closure != self.enclosing_closure_at(decl.name_offset()) {
                return None;
            }
            if tree.decl_assignment_flows(&decl.id).any(|id| {
                tree.get_flow_node(id)
                    .and_then(|node| node.kind.assignment_syntax())
                    .is_some_and(|syntax| {
                        self.enclosing_closure_at(syntax.get_range().start()) != closure
                    })
            }) {
                return None;
            }
            let latest = tree.latest_decl_assignment(&decl.id, offset);
            // Only use a textual assignment when it reaches the read on every
            // path. A returning branch can skip it, and loops can revisit a
            // later assignment before reaching this read again.
            let read = tree.get_flow_id_at(offset)?;
            let init = tree.decl_position_flow(decl.owner_syntax?.get_range().start())?;
            let assigned = |id| {
                tree.get_flow_effects(id)
                    .iter()
                    .find_map(|effect| match effect {
                        FlowEffect::AssignDecl {
                            decl: target,
                            value_syntax,
                        } if target == &decl.id => Some(*value_syntax),
                        _ => None,
                    })
            };
            if tree.has_reaching_write(read, init, |id| assigned(id).is_some()) {
                let (_, flow) = latest?;
                if tree.has_reaching_write(read, flow, |id| id == init || assigned(id).is_some()) {
                    return None;
                }
                syntax = assigned(flow);
            }
        }
        Some((flags, value.or_else(|| self.flag_value(syntax?))?))
    }

    /// Resolve a constant only when paired with a flag. Ordinary bitwise
    /// expressions keep the analyzer's existing inference.
    pub(crate) fn mask_operand(&self, expr: &LuaExpr, ty: LuaType) -> LuaType {
        if !matches!(ty, LuaType::FlagConst(..))
            && matches!(
                expr,
                LuaExpr::UnaryExpr(_) | LuaExpr::BinaryExpr(_) | LuaExpr::ParenExpr(_)
            )
            && let Some(n) = integer_expr(expr, None, 0, true)
        {
            return LuaType::IntegerConst(n);
        }
        ty
    }

    /// A mask editor needs an exact value, including for a negative literal.
    pub fn constant_integer(&self, expr: &LuaExpr) -> Option<i64> {
        integer_expr(expr, None, 0, false)
    }

    pub(super) fn constant_member_key(&self, expr: LuaExpr) -> Option<LuaMemberKey> {
        let expr = flow::unparenthesized(expr)?;
        if let LuaExpr::LiteralExpr(ref literal) = expr
            && let Some(LuaLiteralToken::String(token)) = literal.get_literal()
        {
            return Some(LuaMemberKey::Name(token.get_value().into()));
        }
        integer_expr(&expr, None, 0, true).map(LuaMemberKey::Integer)
    }

    /// A hover can use values proven at the read. Building the enum itself
    /// stays syntax-only so it never depends on the type being inferred.
    pub fn flag_value(&self, syntax: LuaSyntaxId) -> Option<i64> {
        let tree = self.syntax_tree()?;
        let expr = LuaExpr::cast(syntax.to_node_from_root(&tree.get_red_root())?)?;
        integer_expr(&expr, Some(self), 0, false)
    }
}

/// Lua accepts integral floats in a bitwise operand or a table key. The
/// stored flag value itself must be an integer.
fn integer_expr(
    expr: &LuaExpr,
    model: Option<&SemanticModel>,
    depth: usize,
    coerce: bool,
) -> Option<i64> {
    if depth >= 64 {
        return None;
    }
    let eval = |expr: &LuaExpr, coerce| integer_expr(expr, model, depth + 1, coerce);
    match expr {
        LuaExpr::LiteralExpr(literal) => {
            let LuaLiteralToken::Number(token) = literal.get_literal()? else {
                return None;
            };
            // Recovery may produce an integer token for part of an invalid literal.
            if token.syntax().next_token().is_some_and(|next| {
                next.text()
                    .starts_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
            }) {
                return None;
            }
            if coerce && token.is_float() {
                return exact_integer(float_token_value(token.syntax()).ok()?);
            }
            if !token.is_int() {
                return None;
            }
            match int_token_value(token.syntax()).ok()? {
                NumberResult::Int(n) => Some(n),
                NumberResult::Uint(n) => Some(n as i64),
                _ => None,
            }
        }
        LuaExpr::ParenExpr(paren) => eval(&paren.get_expr()?, coerce),
        LuaExpr::UnaryExpr(unary) => {
            let expr = unary.get_expr()?;
            match unary.get_op_token()?.get_op() {
                UnaryOperator::OpUnm => Some(eval(&expr, coerce)?.wrapping_neg()),
                UnaryOperator::OpBNot => Some(!eval(&expr, true)?),
                _ => None,
            }
        }
        LuaExpr::BinaryExpr(binary) => {
            use BinaryOperator::*;
            let (left, right) = binary.get_exprs()?;
            let op = binary.get_op_token()?.get_op();
            let integral = coerce || matches!(op, OpBOr | OpBAnd | OpBXor | OpShl | OpShr);
            let (a, b) = (eval(&left, integral)?, eval(&right, integral)?);
            match op {
                OpAdd => Some(a.wrapping_add(b)),
                OpSub => Some(a.wrapping_sub(b)),
                OpMul => Some(a.wrapping_mul(b)),
                OpDiv if coerce => checked_integer_arithmetic(op, a, b),
                // Lua floor division rounds towards negative infinity.
                OpIDiv | OpMod if b != 0 => {
                    let q = a.wrapping_div(b);
                    let r = a.wrapping_rem(b);
                    let adjust = r != 0 && (r < 0) != (b < 0);
                    Some(if op == OpIDiv {
                        q - i64::from(adjust)
                    } else if adjust {
                        r + b
                    } else {
                        r
                    })
                }
                _ => bitwise(op, a, b),
            }
        }
        LuaExpr::IndexExpr(_) | LuaExpr::NameExpr(_) => {
            let model = model?;
            let at = expr.get_position();
            let ty = model.type_of_expr_at(expr.get_syntax_id(), at);
            if let Some(n) = ty.as_integer_const() {
                return Some(n);
            }
            // For `mask = mask | Bits.Read` the declared type hides its initializer.
            let LuaExpr::NameExpr(name) = expr else {
                return None;
            };
            let (id, init) = flow::local_initializer_expr(model, name)?;
            let decl = model.file_facts()?.decl_by_id(&id)?;
            if !decl.kind.is_local() || model.flag_binding_changed(decl, init.get_range().end(), at)
            {
                return None;
            }
            integer_expr(&init, None, depth + 1, coerce)
        }
        _ => None,
    }
}

pub(crate) fn bitwise(op: BinaryOperator, a: i64, b: i64) -> Option<i64> {
    use BinaryOperator::*;
    match op {
        OpBOr => Some(a | b),
        OpBAnd => Some(a & b),
        OpBXor => Some(a ^ b),
        OpShl | OpShr if b.unsigned_abs() >= 64 => Some(0),
        OpShl | OpShr if (op == OpShl) == (b >= 0) => Some(a << b.unsigned_abs()),
        OpShl | OpShr => Some(((a as u64) >> b.unsigned_abs()) as i64),
        _ => None,
    }
}
