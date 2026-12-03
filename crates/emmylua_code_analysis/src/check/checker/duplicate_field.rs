//! # duplicate_field — duplicate member definitions in types / objects
//!
//! M0: group this file's members by owner; duplicate `@field` on a TypeDef -> `DuplicateDocField`;
//! duplicate runtime members on a Decl (same name defined multiple times) -> `DuplicateSetField`.

use std::collections::HashMap;

use emmylua_parser::{
    LuaAssignStat, LuaAstNode, LuaClosureExpr, LuaSyntaxId, LuaSyntaxNode, LuaVarExpr,
};
use smol_str::SmolStr;

use crate::DiagnosticCode;
use crate::FileId;
use crate::semantic_db::def::{Member, SemanticId, TypeDefKind};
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
        if let Some(tree) = semantic_model.syntax_tree() {
            let root = tree.get_red_root();
            check_cross_file_member_assign(context, semantic_model, &root);
        }
        check_cross_file_fields(context, semantic_model, facts);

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
                for (domain, dupes) in groups {
                    let name = domain.map_or_else(
                        || key.to_path(),
                        |ty| format!("[{}]", humanize_type(semantic_model, &ty)),
                    );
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
                    for member in dupes {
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

/// Same-named class fields from different files must agree: a workspace `(partial)` class may add
/// members but not redeclare an existing one with another type.
fn check_cross_file_fields(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    facts: &crate::semantic_db::facts::FileFacts,
) {
    let current_file = facts.file_id;
    let mut by_owner: HashMap<SemanticId, HashMap<SmolStr, Vec<&Member>>> = HashMap::new();
    for member in &facts.members {
        if member.index_key_syntax.is_some()
            || !matches!(member.owner, SemanticId::TypeDef(_))
            || !facts
                .type_def_by_id(&member.owner)
                .is_some_and(|def| def.kind == TypeDefKind::Class)
        {
            continue;
        }
        let Some(name) = member.key.name() else {
            continue;
        };
        by_owner
            .entry(member.owner.clone())
            .or_default()
            .entry(SmolStr::new(name))
            .or_default()
            .push(member);
    }
    for (owner, by_name) in by_owner {
        let all_members = semantic_model.members_of_owner(&owner);
        for (name, members) in by_name {
            // Same-file duplicate declarations stay with the per-file grouping above.
            if members.len() != 1 {
                continue;
            }
            let Some(local_type) = field_type(semantic_model, &members[0].id) else {
                continue;
            };
            let Some(range) = members[0].id.member_key_range() else {
                continue;
            };
            let conflict = all_members.iter().any(|other| {
                other.file_id != current_file
                    && other.name == name
                    && field_type(semantic_model, &other.id)
                        .is_some_and(|other_type| other_type != local_type)
            });
            if conflict {
                context.add_diagnostic(
                    DiagnosticCode::DuplicateDocField,
                    range,
                    t!("Duplicate field `%{name}`.", name = name),
                );
            }
        }
    }
}

/// Resolved type of a field for conflict comparison; function overloads and
/// unknown/any (no reliable type yet) are not conflicts.
fn field_type(semantic_model: &SemanticModel<'_>, member: &SemanticId) -> Option<LuaType> {
    let ty = semantic_model.type_of_member(member)?;
    let ty = expand_alias_head(semantic_model, &ty)?;
    match ty {
        LuaType::Unknown | LuaType::Any | LuaType::Function => None,
        LuaType::DocFunction(_) | LuaType::Signature(_) => None,
        ty => Some(ty),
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
