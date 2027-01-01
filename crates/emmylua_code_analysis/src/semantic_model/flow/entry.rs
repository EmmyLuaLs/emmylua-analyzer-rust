//! Whether a value was read through an index signature with nothing on the way proving the entry.
//!
//! `t[k]` on a `table<K, V>` has the type `V`: a use may trust the declared value type, so no nil is
//! reported there. The type does not say the table has an entry for `k`, though, so it can't make a
//! truthiness test redundant. Only the checkers of redundant conditions ask this.

use emmylua_parser::{BinaryOperator, LuaAstNode, LuaExpr, LuaIndexExpr, LuaIndexKey};

use crate::semantic_db::def::SemanticId;
use crate::semantic_db::facts::member_key_from_index_key;
use crate::semantic_db::flow::FlowEffect;
use crate::semantic_model::member::{index_signature_for_key, index_signature_type};
use crate::semantic_model::type_eval::member_key_from_literal;
use crate::{LuaMemberKey, LuaType};

use super::guards::unparenthesized;
use super::{
    ExprCastMode, SemanticModel, apply_expr_casts_to_node, guarded_index_type,
    numeric_for_loop_index, type_of_decl_contract_at,
};

/// Whether `expr`, which its type calls truthy, may still be nil because an entry is missing.
/// Coarse for a local: one write that may lack its entry counts for every read of the local, unless
/// a guard after the last write rules the nil out.
pub(crate) fn may_lack_entry(model: &SemanticModel, expr: &LuaExpr) -> bool {
    value_may_lack_entry(model, expr, &mut Vec::new())
}

fn value_may_lack_entry(
    model: &SemanticModel,
    expr: &LuaExpr,
    locals: &mut Vec<SemanticId>,
) -> bool {
    match unparenthesized(expr.clone()) {
        Some(LuaExpr::IndexExpr(index)) => index_may_lack_entry(model, &index).unwrap_or(false),
        Some(LuaExpr::NameExpr(name)) => {
            let offset = name.get_position();
            let Some(decl) = model.resolve_name(offset) else {
                return false;
            };
            // Each local is asked about once: `a = b` and `b = a` in a loop ask about each other.
            if locals.contains(&decl) {
                return false;
            }
            locals.push(decl.clone());
            holds_entry_read(model, &decl, locals).unwrap_or(false)
                && type_of_decl_contract_at(
                    model,
                    &decl,
                    offset,
                    LuaType::optional(model.type_of_expr_at(name.get_syntax_id(), offset)),
                )
                .is_nullable()
        }
        Some(LuaExpr::BinaryExpr(binary)) => {
            let (Some(op), Some((left, right))) = (binary.get_op_token(), binary.get_exprs())
            else {
                return false;
            };
            match op.get_op() {
                BinaryOperator::OpAnd => {
                    value_may_lack_entry(model, &left, locals)
                        || value_may_lack_entry(model, &right, locals)
                }
                // The left side's nil gives way to the right side.
                BinaryOperator::OpOr => value_may_lack_entry(model, &right, locals),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Whether some write of the undeclared local `decl`, its initializer included, may lack its entry.
/// A declared type (`local v = t[k] ---@type V`) is the author's word that the value is there.
fn holds_entry_read(
    model: &SemanticModel,
    decl: &SemanticId,
    locals: &mut Vec<SemanticId>,
) -> Option<bool> {
    let facts = model.file_facts()?;
    let info = facts.decl_by_id(decl)?;
    if info.doc_type_syntax.is_some() {
        return Some(false);
    }
    let tree = model.flow_tree()?;
    let root = model.syntax_tree()?.get_red_root();
    let written = tree
        .decl_assignment_flows(decl)
        .flat_map(|flow_id| tree.get_flow_effects(flow_id))
        .filter_map(|effect| match effect {
            FlowEffect::AssignDecl {
                decl: assigned,
                value_syntax,
            } if assigned == decl => Some(*value_syntax),
            _ => None,
        });
    Some(
        info.value_expr_syntax
            .into_iter()
            .chain(written)
            .filter_map(|syntax| LuaExpr::cast(syntax.to_node_from_root(&root)?))
            .any(|value| value_may_lack_entry(model, &value, locals)),
    )
}

fn index_may_lack_entry(model: &SemanticModel, index: &LuaIndexExpr) -> Option<bool> {
    let offset = index.get_position();
    let prefix = index.get_prefix_expr()?;
    let prefix_type = model.type_of_expr_at(prefix.get_syntax_id(), offset);
    let value = match index.get_index_key()? {
        LuaIndexKey::Expr(key) => {
            let key_type = model.type_of_expr_at(key.get_syntax_id(), key.get_position());
            let value = match member_key_from_literal(&key_type) {
                Some(key) => signature_value(model, &prefix_type, &key)?,
                None => index_signature_type(model, &prefix_type, &key_type)?,
            };
            // `for i = 1, #t do t[i]`: within the border, as the read's own type assumes.
            if let LuaExpr::NameExpr(table) = &prefix
                && let Some(decl) = model.resolve_name(table.get_position())
                && numeric_for_loop_index(model, &key, &decl)
            {
                return Some(false);
            }
            value
        }
        key => signature_value(model, &prefix_type, &member_key_from_index_key(&key)?)?,
    };
    let value = LuaType::optional(value);
    let value = apply_expr_casts_to_node(model, index.syntax(), value, ExprCastMode::All);
    // A cast may drop the nil, and so may a guard, but only with proof on every path.
    Some(
        value.is_nullable()
            && guarded_index_type(model, index, offset, &value).is_none_or(|ty| ty.is_nullable()),
    )
}

/// What an index signature gives for a literal key. A named member wins over the signature.
fn signature_value(
    model: &SemanticModel,
    prefix_type: &LuaType,
    key: &LuaMemberKey,
) -> Option<LuaType> {
    if model.member_info(prefix_type, key).is_some() {
        return None;
    }
    index_signature_for_key(model, prefix_type, key)
}
