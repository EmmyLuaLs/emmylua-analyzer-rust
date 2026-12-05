//! Shared traversal and syntax matching for guarded array reads.

use std::collections::HashSet;

use emmylua_parser::{BinaryOperator, LuaAstNode, LuaExpr, LuaIndexExpr, UnaryOperator};
use rowan::TextSize;

use crate::LuaType;
use crate::semantic_db::flow::{FlowAntecedent, FlowId, FlowNodeKind, FlowTree, LuaClosureId};

use super::{SemanticModel, flow_condition_expr, literal_type};

/// What an assignment met on the way back from a read means for that path.
pub(super) enum AssignStep<A> {
    /// The assignment leaves the read alone: keep walking.
    Continue,
    /// The assignment writes the read's value, which settles the path like a guard and proves `A`.
    Established(A),
}

/// What the incoming paths proved, each path once, in walk order: by a guard, or by an
/// establishing assignment.
pub(super) struct PathProofs<G, A> {
    pub(super) guards: Vec<G>,
    pub(super) assigned: Vec<A>,
}

/// Each incoming path must reach a guard (or an establishing assignment) in the same function
/// before a loop, goto boundary, or entry point. `guard` says what a condition proves on its
/// branch (`None`: it is no guard); callers decide which assignments are safe.
pub(super) fn guarded_on_all_paths<G, A>(
    model: &SemanticModel,
    index: &LuaIndexExpr,
    offset: TextSize,
    mut guard: impl FnMut(LuaExpr, bool) -> Option<G>,
    mut check_assignment: impl FnMut(&FlowTree, FlowId) -> Option<AssignStep<A>>,
) -> Option<PathProofs<G, A>> {
    let mut proofs = PathProofs {
        guards: Vec::new(),
        assigned: Vec::new(),
    };
    let tree = model.flow_tree()?;
    let closure = LuaClosureId::from_node(index.syntax());
    let mut pending = vec![tree.get_flow_id_at(offset)?];
    let mut visited = HashSet::new();
    while let Some(current) = pending.pop() {
        if !visited.insert(current) {
            continue;
        }
        let node = tree.get_flow_node(current)?;
        match &node.kind {
            FlowNodeKind::Assignment(ptr) if !ptr.get_syntax_id().get_range().contains(offset) => {
                if let AssignStep::Established(proof) = check_assignment(&tree, current)? {
                    proofs.assigned.push(proof);
                    continue;
                }
            }
            FlowNodeKind::TrueCondition(ptr) | FlowNodeKind::FalseCondition(ptr) => {
                let cond = flow_condition_expr(model, ptr)?;
                if LuaClosureId::from_node(cond.syntax()) != closure {
                    return None;
                }
                if let Some(proof) =
                    guard(cond, matches!(node.kind, FlowNodeKind::TrueCondition(_)))
                {
                    proofs.guards.push(proof);
                    continue;
                }
            }
            FlowNodeKind::Start | FlowNodeKind::LoopLabel | FlowNodeKind::NamedLabel(_) => {
                return None;
            }
            FlowNodeKind::Unreachable => continue,
            _ => {}
        }
        match node.antecedent.as_ref()? {
            FlowAntecedent::Single(next) => pending.push(*next),
            FlowAntecedent::Multiple(multi) => pending.extend(tree.get_multi_antecedents(*multi)?),
        }
    }
    Some(proofs)
}

pub(super) fn unparenthesized(mut expr: LuaExpr) -> Option<LuaExpr> {
    while let LuaExpr::ParenExpr(paren) = expr {
        expr = paren.get_expr()?;
    }
    Some(expr)
}

/// Remove outer parentheses and negations, preserving the selected branch.
pub(super) fn normalize_condition(mut cond: LuaExpr, mut truthy: bool) -> Option<(LuaExpr, bool)> {
    loop {
        cond = unparenthesized(cond)?;
        if let LuaExpr::UnaryExpr(unary) = &cond
            && unary.get_op_token()?.get_op() == UnaryOperator::OpNot
        {
            cond = unary.get_expr()?;
            truthy = !truthy;
        } else {
            return Some((cond, truthy));
        }
    }
}

/// Put the literal on the right and reverse relational operators as needed.
/// Callers control whether parentheses around operands are accepted.
pub(super) fn literal_comparison(
    left: LuaExpr,
    right: LuaExpr,
    op: BinaryOperator,
) -> Option<(LuaExpr, LuaType, BinaryOperator)> {
    match (left, right) {
        (value, LuaExpr::LiteralExpr(lit)) => Some((value, literal_type(&lit)?, op)),
        (LuaExpr::LiteralExpr(lit), value) => {
            let reversed = match op {
                BinaryOperator::OpLt => BinaryOperator::OpGt,
                BinaryOperator::OpLe => BinaryOperator::OpGe,
                BinaryOperator::OpGt => BinaryOperator::OpLt,
                BinaryOperator::OpGe => BinaryOperator::OpLe,
                other => other,
            };
            Some((value, literal_type(&lit)?, reversed))
        }
        _ => None,
    }
}
