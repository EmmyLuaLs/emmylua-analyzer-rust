//! # call_non_callable — calling a non-function type
//!
//! Every resolved union member must be callable. An intersection needs one
//! callable member.

use emmylua_parser::{LuaAstNode, LuaCallExpr, LuaLocalStat};

use crate::DiagnosticCode;
use crate::LuaType;
use crate::semantic_db::def::TypeDefKind;
use crate::semantic_model::SemanticModel;
use crate::semantic_model::type_eval::with_expanded_alias;

use super::{CheckContext, Checker};
use crate::semantic_model::render::humanize_type;

pub struct CallNonCallableChecker;

impl Checker for CallNonCallableChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::CallNonCallable];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
        let Some(tree) = semantic_model.syntax_tree() else {
            return;
        };
        let root = tree.get_red_root();
        for call_expr in root.descendants().filter_map(LuaCallExpr::cast) {
            check_call(context, semantic_model, &call_expr);
        }
    }
}

fn check_call(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    call_expr: &LuaCallExpr,
) {
    let Some(prefix_expr) = call_expr.get_prefix_expr() else {
        return;
    };
    let callee_ty = match &prefix_expr {
        emmylua_parser::LuaExpr::NameExpr(name_expr) => semantic_model
            .resolve_name(name_expr.get_position())
            .map(|decl| {
                // M0 compatibility: calls in local initializer expressions are checked against the declared target type (preserving legacy
                // `integer|fun()` still reporting union after assignment); calls in ordinary statements use flow
                // reads, allowing `i = function() end` followed by `i()`.
                if call_expr
                    .syntax()
                    .ancestors()
                    .any(|node| LuaLocalStat::cast(node).is_some())
                {
                    semantic_model.type_of_decl_assign_target_at(&decl, name_expr.get_position())
                } else {
                    semantic_model.type_of_decl_at(&decl, name_expr.get_position())
                }
            })
            .unwrap_or_else(|| semantic_model.type_of_expr(prefix_expr.get_syntax_id())),
        _ => semantic_model.type_of_expr(prefix_expr.get_syntax_id()),
    };
    if callability(semantic_model, &callee_ty) != Some(false) {
        return;
    }
    context.add_diagnostic(
        DiagnosticCode::CallNonCallable,
        prefix_expr.get_range(),
        t!(
            "Cannot call expression of type `%{name}`.",
            name = humanize_type(semantic_model, &callee_ty)
        ),
    );
}

/// Return `None` when alias expansion stops or when every member of a
/// non-empty union or intersection is unresolved.
fn callability(model: &SemanticModel, ty: &LuaType) -> Option<bool> {
    Some(match ty {
        LuaType::Function
        | LuaType::DocFunction(_)
        | LuaType::Signature(_)
        | LuaType::Any
        | LuaType::Unknown
        | LuaType::Nil
        | LuaType::SelfInfer
        | LuaType::Global => true,
        LuaType::TableConst(_) => !model.callable_functions_cached(ty).is_empty(),
        // `---@module "name"`: callable when the module exports a callable value.
        LuaType::ModuleRef(file_id) => model
            .module_export_type_of(*file_id)
            .is_some_and(|ty| is_callable(model, &ty)),
        // Generic parameters: pass when the constraint is a callable type.
        LuaType::TplRef(tpl) => match tpl.get_constraint() {
            Some(constraint) => return callability(model, constraint),
            None => false,
        },
        LuaType::Union(union) => {
            let mut resolved = union.iter().filter_map(|member| callability(model, member));
            let first = resolved.next()?;
            return Some(first && resolved.all(|callable| callable));
        }
        LuaType::Intersection(intersection) => {
            let members = intersection.get_types();
            if members.is_empty() {
                return Some(false);
            }

            let mut resolved = members
                .iter()
                .filter_map(|member| callability(model, member));
            let first = resolved.next()?;
            return Some(first || resolved.any(|callable| callable));
        }
        LuaType::Generic(generic) => match model.type_def_of(&generic.get_base_type_id()) {
            Some(def) if def.kind == TypeDefKind::Alias => return alias_callability(model, ty),
            _ => false,
        },
        // Named types: check after alias expansion; otherwise callable if it has `---@operator call`.
        // Unresolved types are handled by analyze_error, so call-non-callable is not reported here.
        LuaType::Ref(id) | LuaType::Def(id) => {
            let Some(def) = model.type_def_of(id) else {
                return Some(true);
            };
            if def.kind == TypeDefKind::Alias {
                return alias_callability(model, ty);
            }
            let Some(facts) = model.file_facts_of(def.file_id) else {
                return Some(false);
            };
            facts.operator_of(&def.id, "call").is_some()
        }
        _ => false,
    })
}

fn alias_callability(model: &SemanticModel, ty: &LuaType) -> Option<bool> {
    with_expanded_alias(model, ty, |target| callability(model, target)).flatten()
}
