//! # duplicate_field — duplicate member definitions in types / objects
//!
//! M0: group this file's members by owner; duplicate `@field` on a TypeDef -> `DuplicateDocField`;
//! duplicate runtime members on a Decl (same name defined multiple times) -> `DuplicateSetField`.

use std::collections::HashMap;

use emmylua_parser::{
    LuaAssignStat, LuaAstNode, LuaClosureExpr, LuaIfStat, LuaIndexExpr, LuaSyntaxId, LuaSyntaxKind,
    LuaSyntaxNode, LuaVarExpr,
};

use crate::DiagnosticCode;
use crate::FileId;
use crate::semantic_db::def::{AccessPath, Member, MemberSource, SemanticId};
use crate::semantic_model::SemanticModel;
use crate::semantic_model::render::humanize_type;
use crate::semantic_model::type_eval::expand_alias_branches;
use crate::semantic_model::type_eval::expand_alias_head;
use crate::{LuaMemberKey, LuaType};

use super::{CheckContext, Checker};

pub struct DuplicateFieldChecker;

impl Checker for DuplicateFieldChecker {
    const CODES: &[DiagnosticCode] = &[
        DiagnosticCode::DuplicateDocField,
        DiagnosticCode::DuplicateSetField,
    ];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
        let Some(facts) = semantic_model.file_facts() else {
            return;
        };
        let Some(tree) = semantic_model.syntax_tree() else {
            return;
        };
        let root = tree.get_red_root();
        check_cross_file_member_assign(context, semantic_model, &root);

        let mut by_owner: HashMap<
            (&SemanticId, &[LuaMemberKey], Option<LuaSyntaxId>),
            Vec<&Member>,
        > = HashMap::new();
        for member in &facts.members {
            let (owner, path) = match facts.member_receiver(member) {
                Some(receiver) if receiver.is_exact() => (&receiver.root, receiver.keys.as_slice()),
                Some(_) => continue,
                None => (&member.owner, &[][..]),
            };
            by_owner
                .entry((owner, path, member.implicit_self))
                .or_default()
                .push(member);
        }
        for ((owner, _, _), members) in by_owner {
            let mut by_key: HashMap<LuaMemberKey, Vec<(Option<LuaType>, Vec<&Member>)>> =
                HashMap::new();
            for member in members {
                let domain = if let Some(syntax) = member.index_key_syntax {
                    let generics = facts
                        .type_def_by_id(&member.owner)
                        .map(|def| def.generic_params.as_slice())
                        .unwrap_or_default();
                    let key =
                        semantic_model.doc_type_lua_in(semantic_model.file_id(), syntax, generics);
                    let Some(key) = expand_alias_branches(semantic_model, &key) else {
                        continue;
                    };
                    Some(key)
                } else {
                    None
                };
                let groups = by_key.entry(member.key.clone()).or_default();
                if let Some((_, members)) = groups.iter_mut().find(|(key, _)| key == &domain) {
                    members.push(member);
                } else {
                    groups.push((domain, vec![member]));
                }
            }
            let is_type_def = matches!(owner, SemanticId::TypeDef(_));
            for (key, groups) in by_key {
                for (domain, mut dupes) in groups {
                    let name = domain.map_or_else(
                        || key.to_path(),
                        |ty| format!("[{}]", humanize_type(semantic_model, &ty)),
                    );
                    // `t.f = wrap(t.f)` reuses the previous value instead of defining a new one.
                    if !is_type_def {
                        dupes.retain(|member| {
                            !is_self_wrapping_assignment(semantic_model, member, &root)
                        });
                    }
                    if dupes.len() <= 1 {
                        continue;
                    }
                    let all_function = dupes
                        .iter()
                        .all(|member| is_function_like(semantic_model, member));
                    // `@field a fun()` may be declared repeatedly (function overloads);
                    // ordinary repeated non-function field writes are also intentional
                    // (for example a global config table assigning the same key twice).
                    if is_type_def && all_function {
                        continue;
                    }
                    if !is_type_def && !all_function {
                        continue;
                    }
                    let code = if is_type_def {
                        DiagnosticCode::DuplicateDocField
                    } else {
                        DiagnosticCode::DuplicateSetField
                    };
                    let conflicting = conflicting_members(&dupes, &root);
                    for (index, member) in dupes.iter().enumerate() {
                        if !conflicting[index] {
                            continue;
                        }
                        if let Some(range) = member.id.member_key_range() {
                            context.add_diagnostic(
                                code,
                                range,
                                t!("Duplicate field `%{name}`.", name = name),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// `local A = require("mod"); A.execute = function() end`:
/// the assignment target resolves to an existing method member in the module file -> cross-file duplicate definition DuplicateSetField.
fn check_cross_file_member_assign(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    root: &LuaSyntaxNode,
) {
    let current_file = semantic_model.file_id();
    for assign_stat in root.descendants().filter_map(LuaAssignStat::cast) {
        let (vars, exprs) = assign_stat.get_var_and_expr_list();
        for (index, var) in vars.iter().enumerate() {
            let LuaVarExpr::IndexExpr(index_expr) = var else {
                continue;
            };
            let Some(prefix) = index_expr.get_prefix_expr() else {
                continue;
            };
            let Some(resolved) = semantic_model.resolve_member(index_expr) else {
                continue;
            };
            // The target must be a require'd module export (cross-file definition).
            let module_file = required_module_file(semantic_model, &prefix)
                .or_else(|| resolved.file_id.filter(|file| *file != current_file));
            let Some(module_file) = module_file else {
                continue;
            };
            if module_file == current_file {
                continue;
            }
            // The module file already has a same-named runtime function member -> this assignment is a duplicate implementation.
            let Some(module_facts) = semantic_model.file_facts_of(module_file) else {
                continue;
            };
            let same_path = resolved.receiver.as_ref().is_some_and(|receiver| {
                semantic_model
                    .members_of_receiver_key(receiver, &resolved.key)
                    .iter()
                    .any(|member| {
                        member.file_id == module_file
                            && module_facts
                                .member_by_id(&member.id)
                                .is_some_and(|member| member.value_syntax.is_some())
                    })
            });
            let original_definition = resolved.file_id == Some(module_file)
                && resolved
                    .member_id
                    .as_ref()
                    .and_then(|id| module_facts.member_by_id(id))
                    .is_some_and(|member| member.value_syntax.is_some());
            if !same_path && !original_definition {
                continue;
            }
            // Only function/closure right-hand sides count as "reimplementing an existing method"; plain field writes are not reported.
            let Some(rhs) = exprs.get(index) else {
                continue;
            };
            let rhs_ty = semantic_model.type_of_expr(rhs.get_syntax_id());
            if !matches!(
                rhs_ty,
                LuaType::DocFunction(_) | LuaType::Signature(_) | LuaType::Function
            ) {
                continue;
            }
            // `A.f = A.f` / `A.f = wrap(A.f)` keeps the existing implementation instead of replacing it.
            let assignment_node = index_expr.syntax();
            if let Some(receiver) = resolved.receiver.as_ref()
                && reads_same_member(
                    semantic_model,
                    rhs.get_syntax_id(),
                    receiver,
                    &resolved.key,
                    assignment_node,
                    root,
                )
            {
                continue;
            }
            let Some(key_range) = index_expr.get_index_key().and_then(|key| key.get_range()) else {
                continue;
            };
            context.add_diagnostic(
                DiagnosticCode::DuplicateSetField,
                key_range,
                t!("Duplicate field `%{name}`.", name = resolved.name),
            );
        }
    }
}

/// require local variable -> module file (`local A = require("mod")`).
fn required_module_file(
    semantic_model: &SemanticModel<'_>,
    prefix: &emmylua_parser::LuaExpr,
) -> Option<FileId> {
    let emmylua_parser::LuaExpr::NameExpr(name_expr) = prefix else {
        return None;
    };
    let decl = semantic_model.resolve_name(name_expr.get_position())?;
    let facts = semantic_model.file_facts()?;
    let decl = facts.decl_by_id(&decl)?;
    let call_syntax = decl.value_expr_syntax?;
    let tree = semantic_model.syntax_tree()?;
    let node = call_syntax.to_node_from_root(&tree.get_red_root())?;
    let call = emmylua_parser::LuaCallExpr::cast(node)?;
    let arg = call.get_args_list()?.get_args().next()?;
    let ty = semantic_model.type_of_expr(arg.get_syntax_id());
    let module_name = match ty {
        LuaType::StringConst(s) | LuaType::DocStringConst(s) => s.as_ref().to_string(),
        _ => return None,
    };
    semantic_model.module_file_of(&module_name)
}

/// `a.b = a.b`, `a.b = wrap(a.b)`: the assignment reads the current value of the
/// very same field, so it wraps/reuses it instead of defining a new duplicate.
fn is_self_wrapping_assignment(
    semantic_model: &SemanticModel<'_>,
    member: &Member,
    root: &LuaSyntaxNode,
) -> bool {
    let MemberSource::Runtime { .. } = member.source else {
        return false;
    };
    let (Some(value_syntax), Some(assignment_node)) =
        (member.value_syntax, member_assignment_syntax(member, root))
    else {
        return false;
    };
    let Some(facts) = semantic_model.file_facts() else {
        return false;
    };
    let Some(receiver) = facts.member_receiver(member) else {
        return false;
    };
    reads_same_member(
        semantic_model,
        value_syntax,
        receiver,
        &member.key,
        &assignment_node,
        root,
    )
}

/// Whether the expression reads `receiver.key` from the same function body.
fn reads_same_member(
    semantic_model: &SemanticModel<'_>,
    value_syntax: LuaSyntaxId,
    receiver: &AccessPath,
    key: &LuaMemberKey,
    assignment_node: &LuaSyntaxNode,
    root: &LuaSyntaxNode,
) -> bool {
    let Some(value_node) = value_syntax.to_node_from_root(root) else {
        return false;
    };
    let assignment_closure = enclosing_closure(assignment_node);
    value_node
        .descendants()
        .filter_map(LuaIndexExpr::cast)
        .any(|index_expr| {
            // A reference inside a nested closure is evaluated later, not as part of this assignment.
            if enclosing_closure(index_expr.syntax()) != assignment_closure {
                return false;
            }
            let Some(resolved) = semantic_model.resolve_member(&index_expr) else {
                return false;
            };
            let Some(rhs_receiver) = resolved.receiver.as_ref() else {
                return false;
            };
            rhs_receiver.root == receiver.root
                && rhs_receiver.keys.as_slice() == receiver.keys.as_slice()
                && resolved.key == *key
        })
}

fn member_assignment_syntax(member: &Member, root: &LuaSyntaxNode) -> Option<LuaSyntaxNode> {
    let MemberSource::Runtime { access } = member.source else {
        return None;
    };
    access.to_node_from_root(root)
}

fn enclosing_closure(node: &LuaSyntaxNode) -> Option<LuaSyntaxNode> {
    node.ancestors()
        .find_map(|ancestor| LuaClosureExpr::cast(ancestor).map(|closure| closure.syntax().clone()))
}

/// Marks members that conflict with at least one other member. Assignments in
/// different branches of the same `if` execute exclusively and do not conflict.
fn conflicting_members(dupes: &[&Member], root: &LuaSyntaxNode) -> Vec<bool> {
    let nodes: Vec<Option<LuaSyntaxNode>> = dupes
        .iter()
        .map(|member| member_assignment_syntax(member, root))
        .collect();
    let mut conflicting = vec![false; dupes.len()];
    for i in 0..dupes.len() {
        for j in (i + 1)..dupes.len() {
            let mutually_exclusive = match (&nodes[i], &nodes[j]) {
                (Some(a), Some(b)) => in_exclusive_if_branches(a, b),
                _ => false,
            };
            if !mutually_exclusive {
                conflicting[i] = true;
                conflicting[j] = true;
            }
        }
    }
    conflicting
}

/// Whether two nodes can never execute in the same run because they belong to
/// different branches of the same `if` statement.
fn in_exclusive_if_branches(a: &LuaSyntaxNode, b: &LuaSyntaxNode) -> bool {
    let b_range = b.text_range();
    let Some(lca) = a
        .ancestors()
        .find(|ancestor| ancestor.text_range().contains_range(b_range))
    else {
        return false;
    };
    let Some(if_stat) = LuaIfStat::cast(lca) else {
        return false;
    };
    let if_syntax = if_stat.syntax().clone();
    let branch_of = |node: &LuaSyntaxNode| {
        node.ancestors()
            .find(|ancestor| ancestor.parent().as_ref() == Some(&if_syntax))
    };
    let (Some(branch_a), Some(branch_b)) = (branch_of(a), branch_of(b)) else {
        return false;
    };
    let is_branch = |node: &LuaSyntaxNode| {
        let kind: LuaSyntaxKind = node.kind().into();
        matches!(
            kind,
            LuaSyntaxKind::Block | LuaSyntaxKind::ElseIfClauseStat | LuaSyntaxKind::ElseClauseStat
        )
    };
    is_branch(&branch_a) && is_branch(&branch_b) && branch_a != branch_b
}

/// Whether a member resolves to a function or has a closure value.
fn is_function_like(semantic_model: &SemanticModel<'_>, member: &Member) -> bool {
    if let Some(value_syntax) = member.value_syntax
        && let Some(tree) = semantic_model.syntax_tree()
        && let Some(node) = value_syntax.to_node_from_root(&tree.get_red_root())
        && LuaClosureExpr::cast(node).is_some()
    {
        return true;
    }
    semantic_model
        .type_of_member(&member.id)
        .and_then(|ty| expand_alias_head(semantic_model, &ty))
        .is_some_and(|ty| {
            matches!(
                ty,
                LuaType::DocFunction(_) | LuaType::Signature(_) | LuaType::Function
            )
        })
}
