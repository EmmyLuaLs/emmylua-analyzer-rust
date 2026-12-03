//! # unnecessary_if —— if conditions that are always truthy / always falsy

use std::collections::HashSet;

use emmylua_parser::{LuaAstNode, LuaExpr, LuaIfStat};

use crate::{DiagnosticCode, LuaType};
use crate::semantic_model::SemanticModel;

use super::{CheckContext, Checker};

pub struct UnnecessaryIfChecker;

impl Checker for UnnecessaryIfChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::UnnecessaryIf];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
        let Some(tree) = semantic_model.syntax_tree() else {
            return;
        };
        let root = tree.get_red_root();
        for if_statement in root.descendants().filter_map(LuaIfStat::cast) {
            if let Some(condition) = if_statement.get_condition_expr() {
                check_condition(context, semantic_model, &condition);
            }
            for clause in if_statement.get_else_if_clause_list() {
                if let Some(condition) = clause.get_condition_expr() {
                    check_condition(context, semantic_model, &condition);
                }
            }
        }
    }
}

fn check_condition(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    condition: &LuaExpr,
) {
    let expr_type = semantic_model.type_of_expr(condition.get_syntax_id());
    let always_truthy = expr_type.is_always_truthy();
    if !always_truthy && !expr_type.is_always_falsy() {
        return;
    }
    if loop_write_reaches(semantic_model, condition)
        || upvalue_written_in_function(semantic_model, condition, &expr_type)
    {
        return;
    }
    if always_truthy {
        context.add_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            condition.get_range(),
            t!("Unnecessary `if` statement: this condition is always truthy"),
        );
    } else {
        context.add_diagnostic(
            DiagnosticCode::UnnecessaryIf,
            condition.get_range(),
            t!("Impossible `if` statement: this condition is always falsy"),
        );
    }
}

/// An upvalue read inside a function also sees writes made by earlier calls of
/// that function. The backward trace only models the current call, so a local
/// written after the read can still read as its constant initializer and get
/// flagged. Skip the verdict when such a write makes the read non-constant; a
/// later write of the same constant leaves it constant.
fn upvalue_written_in_function(
    model: &SemanticModel<'_>,
    condition: &LuaExpr,
    read_type: &LuaType,
) -> bool {
    let LuaExpr::NameExpr(name_expr) = condition else {
        return false;
    };
    let Some(decl) = model.resolve_name(name_expr.get_position()) else {
        return false;
    };
    let Some(tree) = model.flow_tree() else {
        return false;
    };
    // `None` for a read owned by the same closure: locals and parameters are
    // re-created on every call, so their writes cannot reach a later call.
    let Some(read_closure) =
        crate::semantic_model::flow::upvalue_read_closure(model, &decl, condition.get_position())
    else {
        return false;
    };
    // Only writes after the read: a write before it is already in the traced
    // type, and suppressing those would hide genuine constant conditions.
    crate::semantic_model::flow::later_write_breaks_constant(
        model,
        &tree,
        &decl,
        read_type,
        condition.get_range().end(),
        read_closure.get_range(),
    )
}

/// Value inference ignores loop-carried paths, so a local written inside a loop
/// still reads as its pre-loop value. Skip the hint when such a write reaches the
/// condition, otherwise an unknown-bound loop reports a false always-truthy check.
fn loop_write_reaches(model: &SemanticModel<'_>, condition: &LuaExpr) -> bool {
    let LuaExpr::NameExpr(name_expr) = condition else {
        return false;
    };
    let Some(decl) = model.resolve_name(name_expr.get_position()) else {
        return false;
    };
    let Some(tree) = model.flow_tree() else {
        return false;
    };
    let Some(owner_syntax) = model
        .file_facts()
        .and_then(|facts| facts.decl_by_id(&decl))
        .and_then(|decl_info| decl_info.owner_syntax)
    else {
        return false;
    };
    let Some(read) = tree.get_flow_id_at(condition.get_position()) else {
        return false;
    };
    let Some(initializer) = tree.decl_position_flow(owner_syntax.get_range().start()) else {
        return false;
    };
    let writes: HashSet<_> = tree.decl_assignment_flows(&decl).collect();
    !writes.is_empty() && tree.has_reaching_write(read, initializer, |flow| writes.contains(&flow))
}
