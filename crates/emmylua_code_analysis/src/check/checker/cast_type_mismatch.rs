//! # cast_type_mismatch — cast target and expression type incompatible for `---@cast key -|+ type`
//!
//! A cast may widen or narrow a type. Use precise subtype checks in both directions
//! so broad value compatibility cannot accept an unrelated literal alternative.

use emmylua_parser::{LuaAstNode, LuaDocTagCast};

use crate::DiagnosticCode;
use crate::LuaType;
use crate::semantic_model::SemanticModel;

use super::{CheckContext, Checker, is_generic_param_ref, is_unresolved_named_type};
use crate::semantic_model::render::humanize_type;

pub struct CastTypeMismatchChecker;

impl Checker for CastTypeMismatchChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::CastTypeMismatch];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
        let Some(tree) = semantic_model.syntax_tree() else {
            return;
        };
        let root = tree.get_red_root();
        for cast_tag in root.descendants().filter_map(LuaDocTagCast::cast) {
            check_cast_tag(context, semantic_model, &cast_tag);
        }
    }
}

fn cast_generic_constraint(semantic_model: &SemanticModel<'_>, ty: &LuaType) -> Option<LuaType> {
    match ty {
        LuaType::TplRef(tpl) => tpl.get_constraint().cloned(),
        LuaType::Ref(id) | LuaType::Def(id) => {
            // Resolved type names (Animal) are not generic parameters.
            if semantic_model.type_def_of(id).is_some() {
                return None;
            }
            let name = id.get_name();
            for (_signature, param) in semantic_model.file_facts()?.generic_param_constraints(name)
            {
                let Some(constraint) = param.constraint else {
                    continue;
                };
                let constraint_ty = semantic_model.doc_type_lua(constraint);
                if !matches!(constraint_ty, LuaType::Unknown) {
                    return Some(constraint_ty);
                }
            }
            None
        }
        _ => None,
    }
}

fn check_cast_tag(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    cast_tag: &LuaDocTagCast,
) {
    let Some(key_expr) = cast_tag.get_key_expr() else {
        return;
    };
    let origin_type = semantic_model.type_of_expr(key_expr.get_syntax_id());
    // Generic parameters participate via their constraint: `---@cast animal Animal` is valid for `T: Animal`.
    let origin_constraint = cast_generic_constraint(semantic_model, &origin_type);
    let origin_unconstrained_generic =
        origin_constraint.is_none() && is_generic_param_ref(semantic_model, &origin_type);
    let check_origin = origin_constraint.unwrap_or_else(|| origin_type.clone());
    for op_type in cast_tag.get_op_types() {
        // Casts with operators are not checked.
        if op_type.get_op().is_some() {
            continue;
        }
        let Some(target_doc_type) = op_type.get_type() else {
            continue;
        };
        let target_type = semantic_model.doc_type_lua(target_doc_type.get_syntax_id());
        let target_constraint = cast_generic_constraint(semantic_model, &target_type);
        let target_unconstrained_generic =
            target_constraint.is_none() && is_generic_param_ref(semantic_model, &target_type);
        let check_target = target_constraint.unwrap_or_else(|| target_type.clone());
        if is_unresolved_named_type(semantic_model, &check_origin)
            || is_unresolved_named_type(semantic_model, &check_target)
            || origin_unconstrained_generic
            || target_unconstrained_generic
        {
            continue;
        }
        // A nil value may be narrowed to any target type with `---@cast`.
        if matches!(check_origin, LuaType::Nil) {
            continue;
        }
        if semantic_model.type_check_subtype(&check_origin, &check_target)
            || semantic_model.type_check_subtype(&check_target, &check_origin)
            || cast_broad_compatible(&check_origin, &check_target)
        {
            continue;
        }
        context.add_diagnostic(
            DiagnosticCode::CastTypeMismatch,
            op_type.get_range(),
            t!(
                "Cannot cast `%{original}` to `%{target}`. %{reason}",
                original = humanize_type(semantic_model, &origin_type),
                target = humanize_type(semantic_model, &target_type),
                reason = ""
            ),
        );
    }
}

/// `table` is a supertype of tuple/array/object: casts between `---@type table?` and `[integer, integer]?`
/// do not report (legacy Unknown fallback also allowed them).
fn cast_broad_compatible(origin: &LuaType, target: &LuaType) -> bool {
    fn strip_union(ty: &LuaType) -> Option<LuaType> {
        match ty {
            LuaType::Union(union) => {
                let types = union.into_vec();
                types.iter().find(|ty| !matches!(ty, LuaType::Nil)).cloned()
            }
            other => Some(other.clone()),
        }
    }
    matches!(
        (strip_union(origin), strip_union(target)),
        (Some(LuaType::Table), Some(LuaType::Tuple(_)))
            | (Some(LuaType::Tuple(_)), Some(LuaType::Table))
    )
}
