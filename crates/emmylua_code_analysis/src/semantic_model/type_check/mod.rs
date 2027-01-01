//! # type_check — `LuaType` type compatibility checks (standalone directory)
//!
//! Ported from the old `semantic::type_check` (isomorphic recursive descent + `TypeCheckFailReason`),
//! but resolving the type environment only through `semantic_model::SemanticModel` (semantic):
//! - **Boolean first**: `is_compatible(source, target) -> bool` (zero reason overhead);
//! - **Detail interface**: `check_type(...) -> TypeCheckResult` (includes failure reason strings);
//! - Comparisons use a dependency graph and an explicit work queue;
//! - Parts still missing from semantic (alias origin, enum field unions, call operators) fall back to nominal checks.

mod assign;
mod comparison;
mod complex_type;
mod context;
mod fail_reason;
mod func_type;
mod generic_type;
#[cfg(test)]
mod legacy_tests;
mod ref_type;
mod simple_type;
mod sub_type;
#[cfg(test)]
mod test;

use comparison::Target;

pub(crate) use complex_type::integer_index_applies;
pub use context::TypeCheckContext;
pub use fail_reason::TypeCheckFailReason;
pub(crate) use func_type::function_param_pairs;
pub(crate) use simple_type::table_index_accepts;

use crate::semantic_model::SemanticModel;
use crate::semantic_model::type_eval::{expand_alias_branches, expand_alias_head};
use crate::{
    GenericTplId, InFiled, LuaMemberKey, LuaObjectType, LuaType, SemanticId, TypeDef, TypeDefKind,
};
use std::collections::HashSet;

pub type TypeCheckResult = Result<(), TypeCheckFailReason>;

/// A definite mismatch rejects a required check even if another is unresolved.
#[derive(Default)]
pub(super) struct RequiredChecks {
    unresolved: Option<TypeCheckFailReason>,
}

impl RequiredChecks {
    pub(super) fn require(&mut self, result: TypeCheckResult) -> TypeCheckResult {
        match result {
            Err(err) if err.is_unresolved() => {
                self.unresolved = Some(err);
                Ok(())
            }
            result => result,
        }
    }

    pub(super) fn finish(self) -> TypeCheckResult {
        if let Some(err) = self.unresolved {
            Err(err)
        } else {
            Ok(())
        }
    }
}

pub(super) fn check_all(results: impl IntoIterator<Item = TypeCheckResult>) -> TypeCheckResult {
    let mut checks = RequiredChecks::default();
    for result in results {
        checks.require(result)?;
    }
    checks.finish()
}

/// Boolean compatibility: whether `source` is assignable to `target`.
pub fn is_compatible(model: &SemanticModel, source: &LuaType, target: &LuaType) -> bool {
    // Route through SemanticModel's local cache so repeated compatibility checks
    // on the same type pair in one file diagnosis do not re-run the full checker.
    model.type_check(source, target)
}

pub(crate) fn check_type(
    model: &SemanticModel,
    source: &LuaType,
    target: &LuaType,
) -> TypeCheckResult {
    let mut context = TypeCheckContext::new(model, false);
    check_general_type_compact(&mut context, source, target)
}

/// A complete alternative proves a match even if another is unresolved.
/// Without a match, an unresolved alternative prevents a definite rejection.
fn check_alternatives(
    mut failure: TypeCheckFailReason,
    checks: impl IntoIterator<Item = TypeCheckResult>,
) -> TypeCheckResult {
    for result in checks {
        match result {
            Ok(()) => return Ok(()),
            Err(err) if err.is_type_not_match() => {
                if matches!(err, TypeCheckFailReason::TypeNotMatchAtField(_))
                    && matches!(failure, TypeCheckFailReason::TypeNotMatchWithReason(_))
                {
                    failure = err;
                }
            }
            Err(err) if err.is_unresolved() => failure = err,
            Err(err) => return Err(err),
        }
    }
    Err(failure)
}

/// Detailed compatibility: returns a reason on failure (detail mode includes human-readable strings).
pub fn check_type_detail(
    model: &SemanticModel,
    source: &LuaType,
    target: &LuaType,
) -> TypeCheckResult {
    let mut context = TypeCheckContext::new(model, true);
    check_general_type_compact(&mut context, source, target)
}

/// Check an expression without using later writes to validate its constructors.
pub(crate) fn check_type_at(
    model: &SemanticModel,
    source: &LuaType,
    target: &LuaType,
    range: rowan::TextRange,
    detail: bool,
) -> TypeCheckResult {
    let mut context = TypeCheckContext::new(model, detail);
    context.source_range = Some(InFiled::new(model.file_id(), range));
    check_general_type_compact(&mut context, source, target)
}

/// Strict subtype check: for cases requiring precise union/object subtype relationships.
pub fn check_type_subtype(
    model: &SemanticModel,
    source: &LuaType,
    target: &LuaType,
) -> TypeCheckResult {
    let mut context = TypeCheckContext::new(model, false);
    context.strict_subtype = true;
    check_general_type_compact(&mut context, source, target)
}

fn check_general_type_compact(
    context: &mut TypeCheckContext,
    source: &LuaType,
    compact_type: &LuaType,
) -> TypeCheckResult {
    comparison::check(context, source, compact_type)
}

fn check_comparison(
    context: &mut TypeCheckContext,
    source: &LuaType,
    compact_type: &LuaType,
) -> TypeCheckResult {
    if source == compact_type {
        return Ok(());
    }

    if is_like_any(compact_type) {
        return Ok(());
    }

    // `self` parameter accepts receiver instances (class/table/object).
    if matches!(compact_type, LuaType::SelfInfer) {
        if matches!(
            source,
            LuaType::SelfInfer
                | LuaType::Ref(_)
                | LuaType::Def(_)
                | LuaType::Generic(_)
                | LuaType::Table
                | LuaType::TableConst(_)
                | LuaType::TableGeneric(_)
                | LuaType::Object(_)
                | LuaType::Intersection(_)
        ) {
            return Ok(());
        }
        return Err(TypeCheckFailReason::TypeNotMatch);
    }

    // Resolve outer computations before comparing their data constructors.
    for (is_source, ty) in [(false, compact_type), (true, source)] {
        let comparison_alias = comparison::alias_for_comparison(context, ty);
        let expanded = context
            .require_complete(|| {
                expand_alias_head(context.model, comparison_alias.as_ref().unwrap_or(ty))
            })?
            .ok_or(TypeCheckFailReason::Unresolved)?;
        if expanded == *ty {
            continue;
        }
        return if is_source {
            check_general_type_compact(context, &expanded, compact_type)
        } else {
            check_general_type_compact(context, source, &expanded)
        };
    }
    check_general_type_compact_inner(context, source, compact_type)
}

fn check_general_type_compact_inner(
    context: &mut TypeCheckContext,
    source: &LuaType,
    compact_type: &LuaType,
) -> TypeCheckResult {
    // A flag constant behaves like its exact integer in comparisons. Its
    // declaration only determines how to propagate the enum through operators.
    if let LuaType::FlagConst(_, value) = source {
        return check_general_type_compact(context, &LuaType::IntegerConst(*value), compact_type);
    }
    if let LuaType::FlagConst(_, value) = compact_type {
        return check_general_type_compact(context, source, &LuaType::IntegerConst(*value));
    }
    for (is_source, ty) in [(true, source), (false, compact_type)] {
        let (LuaType::Ref(id) | LuaType::Def(id)) = ty else {
            continue;
        };
        let Some(def) = context.type_def_of(id) else {
            continue;
        };
        let other = if is_source { compact_type } else { source };
        if def.kind != TypeDefKind::Enum {
            continue;
        }
        if matches!(other, LuaType::Table | LuaType::TableConst(_)) {
            if def.flags.enum_flags && context.model.flag_enum(ty).is_some() {
                return Err(context.mismatch(source, compact_type));
            }
            continue;
        }
        // A flags enum includes zero and every submask, not just the named
        // members. Keep it intact while distributing over either union.
        if def.flags.enum_flags
            && let Some(flags) = context.model.flag_enum(ty)
        {
            if is_source {
                match other {
                    LuaType::Integer | LuaType::Number => return Ok(()),
                    LuaType::IntegerConst(n) | LuaType::DocIntegerConst(n) => {
                        return if flags.mask == 0 && *n == 0 {
                            Ok(())
                        } else {
                            Err(context.mismatch(source, compact_type))
                        };
                    }
                    LuaType::Union(_)
                        if flag_mask_covered_by_union(context.model, flags.mask, other) =>
                    {
                        return Ok(());
                    }
                    _ => continue,
                }
            }
            let bits = match source {
                LuaType::IntegerConst(n) | LuaType::DocIntegerConst(n) => Some(*n),
                LuaType::Union(_) | LuaType::Variadic(_) => continue,
                _ => context.model.flag_enum(source).map(|from| from.mask),
            };
            if let Some(bits) = bits {
                return if flags.contains(bits) {
                    Ok(())
                } else {
                    Err(context.mismatch(source, compact_type))
                };
            }
        }
        if let Some(values) = context.require_complete(|| enum_value_type(context.model, &def))? {
            return if is_source {
                check_general_type_compact(context, &values, compact_type)
            } else {
                check_general_type_compact(context, source, &values)
            };
        }
    }

    // Check both boolean values before selecting a target union member.
    if matches!(source, LuaType::Boolean) {
        return simple_type::check_simple_type_compact(context, source, compact_type);
    }

    if let LuaType::Union(union) = source {
        return check_all(
            union
                .iter()
                .map(|member| check_general_type_compact(context, member, compact_type)),
        );
    }
    // Reduce a result sequence before selecting a scalar target union member.
    // Its first value can itself be a union (for example, `integer?`).
    if matches!(source, LuaType::Variadic(_)) && !compact_type.contain_multi_return() {
        return simple_type::check_variadic_type_compact(context, source, compact_type);
    }
    if let LuaType::Union(union) = compact_type {
        return check_alternatives(
            context.mismatch(source, compact_type),
            union
                .iter()
                .map(|member| check_general_type_compact(context, source, member)),
        );
    }

    if matches!(compact_type, LuaType::Variadic(_))
        && !matches!(
            source,
            LuaType::Any
                | LuaType::Unknown
                | LuaType::Never
                | LuaType::TplRef(_)
                | LuaType::ModuleRef(_)
        )
    {
        return simple_type::check_variadic_type_compact(context, source, compact_type);
    }

    // Values use the same rules in assignments, arguments, and results.
    match (source, compact_type) {
        (
            LuaType::Integer | LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_),
            LuaType::Number,
        ) => return Ok(()),
        (
            LuaType::Number | LuaType::FloatConst(_),
            LuaType::Integer | LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_),
        ) => return Err(context.mismatch(source, compact_type)),
        _ => {}
    }
    // Assigning a table literal to a named class requires nominal relationship.
    if let (LuaType::TableConst(table), LuaType::Ref(target_id) | LuaType::Def(target_id)) =
        (source, compact_type)
    {
        let source_def = table_associated_type_def(context.model, table);
        let target_def = context.model.resolve_type_def(target_id.get_name());
        if let (Some(source_def), Some(target_def)) = (source_def, target_def)
            && !defs_related_ctx(context.model, &source_def, &target_def, &mut Vec::new())
        {
            return Err(context.mismatch(source, compact_type));
        }
    }
    if assign::check_special(context, source, compact_type)?.is_some() {
        return Ok(());
    }

    // `compact` is an intersection: source satisfies all components.
    if let LuaType::Intersection(compact_intersection) = compact_type {
        if matches!(source, LuaType::TableConst(_)) {
            return check_all(
                compact_intersection
                    .get_types()
                    .iter()
                    .map(|component| check_general_type_compact(context, source, component)),
            );
        }
        if !matches!(source, LuaType::Intersection(_)) {
            return check_alternatives(
                context.mismatch(source, compact_type),
                compact_intersection
                    .get_types()
                    .iter()
                    .map(|component| check_general_type_compact(context, source, component)),
            );
        }
    }

    match source {
        LuaType::Unknown | LuaType::Any => Ok(()),
        LuaType::TplRef(tpl) => {
            if let Some(source_constraint) = tpl.get_constraint() {
                return check_general_type_compact(context, source_constraint, compact_type);
            }
            simple_type::check_simple_type_compact(context, source, compact_type)
        }
        LuaType::Nil
        | LuaType::Table
        | LuaType::Userdata
        | LuaType::Function
        | LuaType::Thread
        | LuaType::Boolean
        | LuaType::String
        | LuaType::Integer
        | LuaType::Number
        | LuaType::Io
        | LuaType::Global
        | LuaType::BooleanConst(_)
        | LuaType::StringConst(_)
        | LuaType::IntegerConst(_)
        | LuaType::FloatConst(_)
        | LuaType::TableConst(_)
        | LuaType::DocStringConst(_)
        | LuaType::DocIntegerConst(_)
        | LuaType::DocBooleanConst(_)
        | LuaType::StrTplRef(_)
        | LuaType::Namespace(_)
        | LuaType::Variadic(_)
        | LuaType::Language(_) => {
            simple_type::check_simple_type_compact(context, source, compact_type)
        }

        LuaType::Ref(type_decl_id) => {
            ref_type::check_ref_type_compact(context, type_decl_id, compact_type)
        }
        LuaType::Def(type_decl_id) => {
            ref_type::check_ref_type_compact(context, type_decl_id, compact_type)
        }

        LuaType::DocFunction(doc_func) => {
            func_type::check_doc_func_type_compact(context, doc_func, compact_type)
        }
        LuaType::Signature(sig_id) => {
            func_type::check_sig_type_compact(context, sig_id, compact_type)
        }

        LuaType::Array(_)
        | LuaType::Tuple(_)
        | LuaType::Object(_)
        | LuaType::Union(_)
        | LuaType::Intersection(_)
        | LuaType::TableGeneric(_)
        | LuaType::Call(_)
        | LuaType::MultiLineUnion(_) => {
            check_union_intersection_source(context, source, compact_type)
        }

        LuaType::Generic(generic) => {
            generic_type::check_generic_type_compact(context, generic, compact_type)
        }

        LuaType::Instance(instantiate) => {
            check_general_type_compact(context, instantiate.get_base(), compact_type)
        }
        LuaType::TypeGuard(_) => {
            if compact_type.is_boolean() {
                return Ok(());
            }
            Err(context.mismatch(source, compact_type))
        }
        // `never` is the bottom type: no value can inhabit it, so it is compatible
        // with every target (the same way `unknown`/`any` accept every source).
        LuaType::Never => Ok(()),
        LuaType::ModuleRef(_) => Ok(()),
        _ => Err(context.mismatch(source, compact_type)),
    }
}

/// Branch for when `source` is a Union/Intersection/complex type.
fn check_union_intersection_source(
    context: &mut TypeCheckContext,
    source: &LuaType,
    compact_type: &LuaType,
) -> TypeCheckResult {
    match source {
        LuaType::Intersection(intersection) => {
            if let LuaType::Object(object) = compact_type
                && !object.get_fields().is_empty()
            {
                return check_all(object.get_fields().iter().map(|(key, expected)| {
                    let field = LuaType::Object(std::rc::Rc::new(LuaObjectType::new_with_fields(
                        [(key.clone(), expected.clone())].into(),
                        object.get_index_access().to_vec(),
                    )));
                    let supplied = check_alternatives(
                        context.mismatch(source, &field),
                        intersection.get_types().iter().map(|member| {
                            check_all([
                                comparison::check_target(
                                    context,
                                    member,
                                    Target::FieldPresent(key.clone()),
                                ),
                                check_general_type_compact(context, member, &field),
                            ])
                        }),
                    );
                    let failure = match supplied {
                        Ok(()) => return Ok(()),
                        Err(err) => err,
                    };
                    // Absence can match an optional field only when no
                    // component supplies that field.
                    let absent = check_all([
                        comparison::check_target(context, source, Target::FieldAbsent(key.clone())),
                        check_alternatives(
                            context.mismatch(source, &field),
                            intersection
                                .get_types()
                                .iter()
                                .map(|member| check_general_type_compact(context, member, &field)),
                        ),
                    ]);
                    check_alternatives(failure, [absent])
                }));
            }
            check_alternatives(
                context.mismatch(source, compact_type),
                intersection
                    .get_types()
                    .iter()
                    .map(|member| check_general_type_compact(context, member, compact_type)),
            )
        }
        _ => complex_type::check_complex_type_compact(context, source, compact_type),
    }
}

fn check_field_presence(
    context: &mut TypeCheckContext,
    source: &LuaType,
    key: &LuaMemberKey,
    present: bool,
) -> TypeCheckResult {
    let target = if present {
        Target::FieldPresent(key.clone())
    } else {
        Target::FieldAbsent(key.clone())
    };
    let expanded = context
        .require_complete(|| expand_alias_head(context.model, source))?
        .ok_or(TypeCheckFailReason::Unresolved)?;
    if expanded != *source {
        return comparison::check_target(context, &expanded, target);
    }
    let members: Vec<_> = match source {
        LuaType::Union(union) => union.iter().collect(),
        LuaType::Intersection(intersection) => intersection.get_types().iter().collect(),
        _ => {
            let exists = context.require_complete(|| {
                complex_type::field_type(source, key).is_some()
                    || context.model.member_type(source, key).is_some()
            })?;
            return if exists == present {
                Ok(())
            } else {
                Err(TypeCheckFailReason::TypeNotMatch)
            };
        }
    };
    let checks = members
        .into_iter()
        .map(|member| comparison::check_target(context, member, target.clone()));
    if present {
        check_alternatives(TypeCheckFailReason::TypeNotMatch, checks)
    } else {
        check_all(checks)
    }
}

fn table_associated_type_def(
    model: &SemanticModel,
    table: &InFiled<rowan::TextRange>,
) -> Option<TypeDef> {
    let facts = model.file_facts_of(table.file_id)?;
    let decl = facts.decl_by_value_range(table.value)?;
    // An explicit value annotation supplies the contract, even when the same
    // comment block contains class definitions used by that annotation.
    if decl.doc_type_syntax.is_some() {
        return None;
    }
    facts
        .type_defs_by_owner_syntax(decl.owner_syntax?)
        .last()
        .cloned()
}

fn defs_related_ctx(
    model: &SemanticModel,
    left: &TypeDef,
    right: &TypeDef,
    visited: &mut Vec<SemanticId>,
) -> bool {
    def_extends_ctx(model, left, right, visited)
        || def_extends_ctx(model, right, left, &mut Vec::new())
}

fn def_extends_ctx(
    model: &SemanticModel,
    source: &TypeDef,
    target: &TypeDef,
    visited: &mut Vec<SemanticId>,
) -> bool {
    if source.id == target.id {
        return true;
    }
    if visited.contains(&source.id) {
        return false;
    }
    visited.push(source.id.clone());
    for super_def in model.base_type_defs(&source.type_decl_id()) {
        if def_extends_ctx(model, &super_def, target, visited) {
            return true;
        }
    }
    false
}

/// A target flag mask covers all its submasks. Only explicit literals
/// require checking smaller values individually, so even a 64-bit mask
/// visits at most 64 children per literal instead of 2^64 combinations.
fn flag_mask_covered_by_union(model: &SemanticModel, mask: i64, target: &LuaType) -> bool {
    let Some(LuaType::Union(union)) = expand_alias_branches(model, target) else {
        return false;
    };
    let mut masks = Vec::new();
    let mut literals = HashSet::new();
    for ty in union.iter() {
        if let Some(n) = ty.as_integer_const() {
            literals.insert(n);
        } else if let Some(flags) = model.flag_enum(ty) {
            masks.push(flags);
        } else if let LuaType::Ref(id) | LuaType::Def(id) = ty
            && let Some(def) = model.type_def_of(id)
            && def.kind == TypeDefKind::Enum
            && let Some(values) = enum_value_type(model, &def)
        {
            match values {
                LuaType::Union(values) => {
                    literals.extend(values.iter().filter_map(LuaType::as_integer_const))
                }
                value => literals.extend(value.as_integer_const()),
            }
        }
    }
    let mut pending = vec![mask];
    let mut seen = HashSet::new();
    while let Some(n) = pending.pop() {
        if !seen.insert(n) || masks.iter().any(|mask| mask.contains(n)) {
            continue;
        }
        if !literals.contains(&n) {
            return false;
        }
        let mut bits = n;
        while bits != 0 {
            let bit = 1_i64 << bits.trailing_zeros();
            pending.push(n ^ bit);
            bits ^= bit;
        }
    }
    true
}

fn enum_value_type(model: &SemanticModel, def: &TypeDef) -> Option<LuaType> {
    if def.flags.enum_flags
        && let Some(flags) = model.flag_enum(&model.type_def_ref(def))
    {
        return Some(LuaType::union(
            flags
                .members
                .iter()
                .map(|entry| LuaType::IntegerConst(entry.value)),
        ));
    }
    let owner = model.enum_table_owner(def)?;
    let mut values = Vec::new();
    for member_ref in model.members_of_owner(&owner).iter() {
        let facts = model.file_facts_of(member_ref.file_id)?;
        let member = facts.member_by_id(&member_ref.id)?;
        if def.flags.enum_key {
            values.extend(member.key.to_index_type());
            continue;
        }
        let syntax = member.value_syntax?;
        let tree = model.syntax_tree_of(member_ref.file_id)?;
        let node = syntax.to_node_from_root(&tree.get_red_root())?;
        // Preserve literal values while sharing recursion state across file views.
        let value = if let Some(value) = eval_enum_integer_expr(node.text().to_string()) {
            LuaType::IntegerConst(value)
        } else {
            model.model_for(member_ref.file_id).type_of_expr(syntax)
        };
        values.push(value);
    }
    (!values.is_empty()).then(|| LuaType::from_vec(values))
}

fn eval_enum_integer_expr(text: String) -> Option<i64> {
    let text = text.trim();
    if let Ok(value) = text.parse::<i64>() {
        return Some(value);
    }
    if let Some((left, right)) = text.split_once("<<") {
        let left = left.trim().parse::<i64>().ok()?;
        let right = right.trim().parse::<u32>().ok()?;
        return left.checked_shl(right);
    }
    None
}

fn is_like_any(ty: &LuaType) -> bool {
    match ty {
        LuaType::Any | LuaType::Unknown => true,
        LuaType::TplRef(tpl) => {
            tpl.get_constraint().is_none()
                && !matches!(tpl.get_tpl_id(), GenericTplId::ClassType { .. })
        }
        _ => false,
    }
}
