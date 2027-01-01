//! # flow — flow-sensitive type queries (consumes FlowTree)
//!
//! M0: flow-aware declaration/member type queries:
//! From the CFG node of the statement at `offset`, backtrack along antecedents;
//! take the RHS type of the target's most recent assignment, or the declared initial type.
//! At branch merges, take the union. Guards and `---@cast +T` on the backtracked path are
//! collected into a path state (PathState). After hitting a base type, apply them in
//! "far → near" order: casts widen first, guards then narrow (the most recent replacement guard wins).
//!
//! Supports:
//! - Narrowing via `type(x) == 'string'` / `x == literal` / `x ~= nil` / bare `x` / `not x`;
//! - `---@cast x +string` adds string to x's path type;
//! - Flow type for member assignment `t.x = v` / `self.x = v` (FlowEffect::AssignMember).

use super::infer;
use crate::DeclKind;
use crate::semantic_db;
mod array;
#[cfg(test)]
mod callable_tests;
mod entry;
mod guards;
mod metatable;
mod receiver;

pub(crate) use entry::may_lack_entry;
pub(crate) use metatable::metatable_type_at;

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::rc::Rc;

use emmylua_parser::{
    BinaryOperator, LuaAssignStat, LuaAstNode, LuaCallExprStat, LuaComment, LuaExpr, LuaIndexExpr,
    LuaLiteralToken, LuaSyntaxKind, UnaryOperator,
};
use rowan::TextSize;

use ExprCastMode::{All, AsOnly};

use crate::semantic_db::def::{Member, MemberSource, MemberUse, SemanticId, Signature};
use crate::semantic_db::facts::FileFacts;
use crate::semantic_db::flow::{
    FlowAntecedent, FlowEffect, FlowId, FlowNode, FlowNodeKind, FlowTree, LuaClosureId,
};
use crate::{
    FileId, GenericTplId, LuaArrayLen, LuaArrayType, LuaFunctionType, LuaMemberKey, LuaTupleStatus,
    LuaTupleType, LuaType, TypeDef, TypeDefKind, VariadicType,
};

use super::SemanticModel;
use super::cache::{self, DeclTracePurpose};
use super::member::find_self_return_cast_member;
use crate::semantic_model::infer::infer_call_with_bindings;
use crate::semantic_model::infer::unify::substitute;
use crate::semantic_model::infer::vm::{binary_type, unary_type, widen_const};
use crate::signature::LuaSignatureId;
pub(super) use guards::unparenthesized;
use guards::{AssignStep, guarded_on_all_paths, literal_comparison, normalize_condition};
pub(super) use receiver::LocalTableFlow;
use receiver::{member_type_after_receiver_assignment, receiver_assignment_keeps_value};

/// Maximum nesting of branch-merge expansion while backtracking flow types.
///
/// `walk_decl` and `walk_member` recurse once per merge that cannot be skipped
/// as pure. Long chains of `if` guards would otherwise consume one large stack
/// frame per guard and overflow the default thread stack. The nesting depth is
/// carried explicitly as `walk_depth` through the trace helpers (no global or
/// thread-local state, so independent queries and re-entrant calls stay
/// isolated). When the budget is exhausted the walk falls back to the
/// declaration/member base type with the narrowings collected so far instead of
/// recursing further; the existing memo still keeps the total work polynomial.
const MAX_FLOW_WALK_DEPTH: usize = 64;

/// Backtracking mode: point queries (within a path) versus branch-merge contributions (unreachable branches do not merge).
#[derive(Clone, Copy, PartialEq, Eq)]
enum TraceMode {
    Point,
    MergeBranch,
}

/// Start position of the syntax node a declaration is attached to.
///
/// `None` for synthetic/foreign declarations, which must use the full trace.
fn decl_owner_syntax_start(model: &SemanticModel, decl: &SemanticId) -> Option<TextSize> {
    let SemanticId::Decl(key) = decl else {
        return None;
    };
    if key.file_id != model.file_id() {
        return None;
    }
    model
        .file_facts_of(key.file_id)?
        .decl_by_id(decl)?
        .owner_syntax
        .map(|syntax| syntax.get_range().start())
}

/// Flow-sensitive type of `decl` at `offset` (assignment-aware + condition narrowing; `Unknown` falls back to the declared type).
///
/// When `offset` lies on the assignment flow node for `x = value`, **this assignment does not participate in the target type** —
/// the query answers "what x was before the assignment" (`---@cast x +T` / narrowing still applies).
pub fn type_of_decl_at(model: &SemanticModel, decl: &SemanticId, offset: TextSize) -> LuaType {
    type_of_decl_read_at(model, decl, offset, &DeclTracePurpose::ReadValue)
}

pub(super) fn type_of_decl_contract_at(
    model: &SemanticModel,
    decl: &SemanticId,
    offset: TextSize,
    contract: LuaType,
) -> LuaType {
    type_of_decl_read_at(
        model,
        decl,
        offset,
        &DeclTracePurpose::ReadContract(contract),
    )
}

fn type_of_decl_read_at(
    model: &SemanticModel,
    decl: &SemanticId,
    offset: TextSize,
    purpose: &DeclTracePurpose,
) -> LuaType {
    let fallback = || match purpose {
        DeclTracePurpose::ReadContract(contract) => contract.clone(),
        _ => model.type_of_decl(decl).unwrap_or(LuaType::Unknown),
    };
    let Some(tree) = model.flow_tree() else {
        return fallback();
    };
    let Some(flow_id) = tree.get_flow_id_at(offset) else {
        return fallback();
    };
    // No assignment to this decl and no narrowing/merge event after declaration:
    // the flow value is exactly the declared value. This keeps straight-line
    // initialization sections from walking O(offset) CFG nodes for every read.
    if let Some(decl_start) = decl_owner_syntax_start(model, decl)
        && tree.latest_decl_assignment(decl, offset).is_none()
        && (!tree.has_flow_event_between(decl_start, offset, true)
            || (tree.is_straight_line_prefix(offset)
                && model.file_facts().is_some_and(|facts| {
                    facts
                        .decl_by_id(decl)
                        .and_then(|info| info.owner_syntax)
                        .and_then(|owner| facts.type_def_by_owner_syntax(owner))
                        .is_some_and(|def| def.flags.enum_flags)
                })))
    {
        #[cfg(test)]
        flow_metrics::record_fast_decl_hit();
        return fallback();
    }
    let mut visited = HashSet::new();
    let mut path = PathState::default();
    let start = skip_own_decl_assign(decl, &tree, flow_id, offset);
    trace_decl(
        model,
        decl,
        &tree,
        start,
        purpose,
        TraceMode::Point,
        &mut visited,
        &mut path,
        0,
    )
    .unwrap_or_else(fallback)
}

/// Flow-sensitive type of `decl` at a concrete CFG start node.
#[allow(dead_code)] // Public flow API; retained for external/advanced callers.
pub fn type_of_decl_at_flow_id(model: &SemanticModel, decl: &SemanticId, start: FlowId) -> LuaType {
    let fallback = || model.type_of_decl(decl).unwrap_or(LuaType::Unknown);
    let Some(tree) = model.flow_tree() else {
        return fallback();
    };
    let mut visited = HashSet::new();
    let mut path = PathState::default();
    trace_decl(
        model,
        decl,
        &tree,
        start,
        &DeclTracePurpose::ReadValue,
        TraceMode::Point,
        &mut visited,
        &mut path,
        0,
    )
    .unwrap_or_else(fallback)
}

/// Flow-sensitive type of `member` at a concrete CFG start node.
#[allow(dead_code)] // Public flow API; retained for external/advanced callers.
pub fn type_of_member_at_flow_id(
    model: &SemanticModel,
    member: &SemanticId,
    start: FlowId,
) -> LuaType {
    let fallback = || flow_member_value_type(model, member).unwrap_or(LuaType::Unknown);
    let Some(tree) = model.flow_tree() else {
        return fallback();
    };
    evaluate_member_trace(model, || {
        let mut visited = HashSet::new();
        let mut path = PathState::default();
        trace_member(
            model,
            member,
            None,
            &tree,
            start,
            &mut visited,
            &mut path,
            0,
        )
        .map(|ty| ty.unwrap_or_else(fallback))
    })
}

/// Target type for assignment checks: apply `---@cast x +T` and exclude this assignment, but **do not apply branch narrowing** —
/// the declared type is the assignment target's contract, so inside an `x == 1` branch `x = "a"` is still accepted as declared `string|number`.
pub fn type_of_decl_assign_target_at(
    model: &SemanticModel,
    decl: &SemanticId,
    offset: TextSize,
) -> LuaType {
    type_of_decl_assign_contract_at(model, decl, offset, None)
}

fn type_of_decl_assign_contract_at(
    model: &SemanticModel,
    decl: &SemanticId,
    offset: TextSize,
    contract: Option<LuaType>,
) -> LuaType {
    let fallback = || {
        contract
            .clone()
            .unwrap_or_else(|| model.type_of_decl(decl).unwrap_or(LuaType::Unknown))
    };
    let Some(tree) = model.flow_tree() else {
        return fallback();
    };
    // Assignment targets ignore assignments and branch guards and only apply casts.
    // Without any cast the declared type is the exact answer, so the whole
    // `t.x = value` hot path becomes O(1) instead of an O(offset) CFG walk.
    if !tree.has_tag_cast() {
        #[cfg(test)]
        flow_metrics::record_fast_target_hit();
        return fallback();
    }
    let Some(flow_id) = tree.get_flow_id_at(offset) else {
        return fallback();
    };
    let mut visited = HashSet::new();
    let mut path = PathState::default();
    let start = skip_own_decl_assign(decl, &tree, flow_id, offset);
    trace_decl(
        model,
        decl,
        &tree,
        start,
        &DeclTracePurpose::AssignTarget(contract.clone()),
        TraceMode::Point,
        &mut visited,
        &mut path,
        0,
    )
    .unwrap_or_else(fallback)
}

/// Return only original signatures that reach this read. The value path supplies
/// replacement and added signatures. This never changes general LuaType inference.
pub(super) fn original_decl_signatures_at(
    model: &SemanticModel,
    decl: &SemanticId,
    original: emmylua_parser::LuaSyntaxId,
    offset: TextSize,
    signatures: Vec<LuaFunctionType>,
) -> Vec<LuaFunctionType> {
    let Some(tree) = model.flow_tree() else {
        return signatures;
    };
    let Some(start) = tree.get_flow_id_at(offset) else {
        return signatures;
    };
    let seed = cache::OriginalSignatures {
        closure: original,
        signatures: Rc::new(signatures),
    };
    let purpose = DeclTracePurpose::OriginalSignatures(seed.clone());
    #[cfg(test)]
    let work_before = flow_metrics::trace_steps() + flow_metrics::branch_scan_steps();
    let result = trace_decl(
        model,
        decl,
        &tree,
        skip_own_decl_assign(decl, &tree, start, offset),
        &purpose,
        TraceMode::Point,
        &mut HashSet::new(),
        &mut PathState::default(),
        0,
    );
    #[cfg(test)]
    flow_metrics::record_original_trace_work(
        flow_metrics::trace_steps() + flow_metrics::branch_scan_steps() - work_before,
    );
    // None is unfinished; Unknown is a complete empty set. Do not restore the
    // seed after a replacement or removal has eliminated all original signatures.
    match result {
        Some(ty) => {
            // Type keys stay unchanged; their OnceCell fields only cache stable hashes.
            #[allow(clippy::mutable_key_type)]
            let survivors: HashSet<_> = match ty {
                LuaType::Union(union) => union.into_vec(),
                ty => vec![ty],
            }
            .into_iter()
            .collect();
            seed.signatures
                .iter()
                .filter(|fun| survivors.contains(&LuaType::DocFunction(Rc::new((*fun).clone()))))
                .cloned()
                .collect()
        }
        None => {
            model.cache.borrow().mark_incomplete();
            seed.signatures.as_ref().clone()
        }
    }
}

fn is_decl_self_assignment(
    model: &SemanticModel,
    decl: &SemanticId,
    value: emmylua_parser::LuaSyntaxId,
) -> bool {
    let Some(value) = model
        .syntax_tree()
        .and_then(|tree| value.to_node_from_root(&tree.get_red_root()))
        .and_then(LuaExpr::cast)
    else {
        return false;
    };
    let Some(LuaExpr::NameExpr(name)) = unparenthesized(value.clone()) else {
        return false;
    };
    is_unasserted_self_assignment(model, decl, &value, &name)
}

fn is_unasserted_self_assignment(
    model: &SemanticModel,
    decl: &SemanticId,
    value: &LuaExpr,
    name: &emmylua_parser::LuaNameExpr,
) -> bool {
    if model.resolve_name(name.get_position()).as_ref() != Some(decl) {
        return false;
    }
    let Some(tree) = model.flow_tree().filter(|tree| tree.has_tag_cast()) else {
        return true;
    };
    let Some(chunk) = model.chunk() else {
        return true;
    };
    // An assertion on the assigned value replaces its exposed type. An assertion
    // on another value in the same assignment must not affect this declaration.
    !expr_cast_flows(model, name.syntax(), &tree)
        .iter()
        .any(|flow| {
            tree.get_flow_effects(*flow).iter().any(|effect| {
                let FlowEffect::AsCast(ptr) = effect else {
                    return false;
                };
                ptr.to_node(&chunk).is_some_and(|tag| {
                    tag.get_type().is_some()
                        && inline_cast_target(&tag).is_some_and(|target| {
                            value.get_range().contains_range(target.get_range())
                        })
                })
            })
        })
}

fn unchanged_call_returns_never(
    model: &SemanticModel,
    tree: &FlowTree,
    call_ptr: &emmylua_parser::LuaAstPtr<LuaCallExprStat>,
) -> bool {
    if !call_stat_returns_never(model, call_ptr) {
        return false;
    }
    let Some(call) = model
        .chunk()
        .and_then(|chunk| call_ptr.to_node(&chunk))
        .and_then(|stat| stat.get_call_expr())
    else {
        return false;
    };
    unchanged_local_call_return_type(model, tree, &call).is_some_and(|ty| ty.is_never())
}

/// Original return metadata is only a proof for an unchanged, non-overloaded local function.
fn unchanged_local_call_return_type(
    model: &SemanticModel,
    tree: &FlowTree,
    call: &emmylua_parser::LuaCallExpr,
) -> Option<LuaType> {
    let revision = model.cache.borrow().revision();
    let Some(callee @ LuaExpr::NameExpr(_)) = call.get_prefix_expr() else {
        return None;
    };
    let owner = model.resolve_name(callee.get_position())?;
    let SemanticId::Decl(key) = &owner else {
        return None;
    };
    if key.file_id != model.file_id() {
        return None;
    }
    let facts = model.file_facts()?;
    let decl = facts.decl_by_id(&owner)?;
    if !matches!(decl.kind, DeclKind::Local { .. }) {
        return None;
    }
    let original = decl.value_expr_syntax?;
    let signature = facts.signature_by_closure(original)?;
    if signature
        .docs
        .as_ref()
        .is_some_and(|docs| !docs.overloads.is_empty())
    {
        return None;
    }
    let key = (model.file_id(), owner.clone());
    let cached = model.cache.borrow().callable_local_flow.get(&key).copied();
    let local_flow = cached.unwrap_or_else(|| {
        let stable = tree.decl_assignment_flows(&owner).all(|flow| {
            #[cfg(test)]
            flow_metrics::record_callable_stability_check();
            tree.get_flow_effects(flow).iter().all(|effect| {
                !matches!(effect, FlowEffect::AssignDecl { decl, value_syntax }
                    if decl == &owner && *value_syntax != original
                        && !is_decl_self_assignment(model, &owner, *value_syntax))
            })
        });
        let local_flow = if !stable {
            cache::LocalCallableFlow::Reassigned
        } else if tree.has_tag_cast()
            && model.chunk().is_some_and(|chunk| {
                chunk
                    .descendants::<emmylua_parser::LuaDocTagCast>()
                    .any(|cast| {
                        #[cfg(test)]
                        flow_metrics::record_callable_stability_check();
                        cast_targets_decl(model, &owner, &cast)
                    })
            })
        {
            cache::LocalCallableFlow::Cast
        } else {
            cache::LocalCallableFlow::Unchanged
        };
        model
            .cache
            .borrow_mut()
            .callable_local_flow
            .insert(key, local_flow);
        local_flow
    });
    let ty = match local_flow {
        cache::LocalCallableFlow::Reassigned => return None,
        // With no replacement writes or named casts, use the declaration value
        // and any inline assertion. Avoid rescanning condition history per call.
        cache::LocalCallableFlow::Unchanged => apply_expr_casts(
            model,
            callee.get_syntax_id(),
            model.type_of_decl(&owner)?,
            AsOnly,
        ),
        cache::LocalCallableFlow::Cast => model.type_of_expr(callee.get_syntax_id()),
    };
    let candidates = infer::vm::expand_callable_types_in_model(model, &ty);
    if !model.cache.borrow().is_complete(revision) || candidates.is_empty() {
        return None;
    }
    let ret = LuaType::from_vec(
        candidates
            .iter()
            .map(|candidate| {
                let ret = candidate.get_ret();
                if ret.is_never() {
                    LuaType::Never
                } else {
                    ret.get_result_slot_type(0).unwrap_or(LuaType::Nil)
                }
            })
            .collect(),
    );
    // Call arguments are not bound here. An unresolved generic can still be false or nil.
    (!ret.contain_tpl()).then_some(ret)
}

/// Use literal truthiness or checked current local returns as reachability proof.
/// Original signature metadata alone may refer to a replaced function.
fn original_condition_unreachable(
    model: &SemanticModel,
    tree: &FlowTree,
    cond: LuaExpr,
    truthy: bool,
) -> bool {
    normalize_condition(cond, truthy).is_some_and(|(cond, truthy)| {
        let ty = match cond {
            LuaExpr::LiteralExpr(literal) => literal_type(&literal),
            LuaExpr::CallExpr(call) => unchanged_local_call_return_type(model, tree, &call),
            _ => None,
        };
        ty.is_some_and(|ty| {
            ty.is_never()
                || if truthy {
                    ty.is_always_falsy()
                } else {
                    ty.is_always_truthy()
                }
        })
    })
}

/// Skip this assignment only when `offset` is inside the `x = value` assignment statement and that node assigns `decl`.
/// Reads in later statements use the previous assignment node as the flow start, so they must not skip it.
pub(crate) fn skip_own_decl_assign(
    decl: &SemanticId,
    tree: &FlowTree,
    flow_id: FlowId,
    offset: TextSize,
) -> FlowId {
    let Some(node) = tree.get_flow_node(flow_id) else {
        return flow_id;
    };
    let FlowNodeKind::Assignment(assign_ptr) = &node.kind else {
        return flow_id;
    };
    if !assign_ptr.get_syntax_id().get_range().contains(offset) {
        return flow_id;
    }
    let has_own = tree.get_flow_effects(flow_id).iter().any(|effect| {
        matches!(effect, FlowEffect::AssignDecl { decl: assigned, .. } if assigned == decl)
    });
    if has_own && let Some(next) = first_antecedent(tree, node.antecedent.as_ref()) {
        return next;
    }
    flow_id
}

/// Flow declaration type for a table-literal field: use `type_of_expr_at` at the field definition position,
/// so `pair.left` retains the branch narrowing that `left` had when the table was constructed.
fn flow_member_value_type(model: &SemanticModel, member: &SemanticId) -> Option<LuaType> {
    let member_file = match member {
        SemanticId::Member(key) => key.file_id,
        _ => model.file_id(),
    };
    let facts = model.file_facts_of(member_file)?;
    let def = facts.member_by_id(member)?;
    if !matches!(def.owner, SemanticId::Member(_)) {
        return model
            .type_of_member(member)
            .map(|ty| apply_field_nullable(model, member, ty));
    }
    let value_syntax = def.value_syntax?;
    let Some(tree) = model.syntax_tree_of(member_file) else {
        return model
            .type_of_member(member)
            .map(|ty| apply_field_nullable(model, member, ty));
    };
    let Some(node) = value_syntax.to_node_from_root(&tree.get_red_root()) else {
        return model
            .type_of_member(member)
            .map(|ty| apply_field_nullable(model, member, ty));
    };
    if emmylua_parser::LuaClosureExpr::cast(node.clone()).is_some() {
        return model
            .type_of_member(member)
            .map(|ty| apply_field_nullable(model, member, ty));
    }
    // Enable flow only when the field value is a name reference: numeric/string literals keep their base-type projection,
    // avoiding `M.y = 1` being changed from Number back to IntegerConst(1).
    let is_name_ref = LuaExpr::cast(node).is_some_and(|expr| matches!(expr, LuaExpr::NameExpr(_)));
    if !is_name_ref {
        return model
            .type_of_member(member)
            .map(|ty| apply_field_nullable(model, member, ty));
    }
    let ty = model.type_of_expr_at(value_syntax, value_syntax.get_range().start());
    if matches!(ty, LuaType::Unknown) {
        model
            .type_of_member(member)
            .map(|ty| apply_field_nullable(model, member, ty))
    } else {
        Some(apply_field_nullable(model, member, ty))
    }
}

/// Nullable members declared with `---@field x? T` should also carry nil in flow queries.
fn apply_field_nullable(model: &SemanticModel, member: &SemanticId, ty: LuaType) -> LuaType {
    let member_file = match member {
        SemanticId::Member(key) => key.file_id,
        _ => model.file_id(),
    };
    if let Some(facts) = model.file_facts_of(member_file)
        && let Some(def) = facts.member_by_id(member)
        && def.is_nullable
        && !ty.is_nullable()
    {
        return merge_types(ty, LuaType::Nil);
    }
    ty
}

/// Target type for a member write: its writes and casts, without guards. A guard narrows reads,
/// so inside `t.x == 1`, `t.x = "a"` is still held to what `t.x` may hold, not to `1`.
pub fn type_of_member_assign_target_at(
    model: &SemanticModel,
    member: &SemanticId,
    offset: TextSize,
) -> LuaType {
    evaluate_member_trace(model, || member_type_at(model, member, offset, true, None))
}

/// Flow-sensitive type of the member at `offset` (member assignment flow + `---@cast t.x +T` widening).
/// Same as `type_of_decl_at`: exclude this assignment when `offset` lies on `t.x = value`.
pub fn type_of_member_at(model: &SemanticModel, member: &SemanticId, offset: TextSize) -> LuaType {
    evaluate_member_trace(model, || member_type_at(model, member, offset, false, None))
}

/// The expression evaluator must compute this RHS before the member trace can finish.
pub(super) struct DeferredMemberRead(pub(super) LuaExpr);

type MemberTrace = Result<Option<LuaType>, DeferredMemberRead>;

fn evaluate_member_trace(
    model: &SemanticModel,
    trace: impl Fn() -> Result<LuaType, DeferredMemberRead>,
) -> LuaType {
    let _query = cache::QueryCacheScope::new(&model.cache);
    loop {
        match trace() {
            Ok(value) => return value,
            Err(DeferredMemberRead(expr)) => {
                model.type_of_member_rhs(expr);
            }
        }
    }
}

fn member_type_at(
    model: &SemanticModel,
    member: &SemanticId,
    offset: TextSize,
    ignore_guards: bool,
    access: Option<&LuaIndexExpr>,
) -> Result<LuaType, DeferredMemberRead> {
    let fallback = || flow_member_value_type(model, member).unwrap_or(LuaType::Unknown);
    let Some(tree) = model.flow_tree() else {
        return Ok(fallback());
    };
    let Some(flow_id) = tree.get_flow_id_at(offset) else {
        return Ok(fallback());
    };
    let start = skip_own_member_assign(member, &tree, flow_id, offset);
    let usage = access.and_then(|index| model.member_use(index.get_syntax_id()));
    let facts = model.file_facts();

    // Consecutive field copies often start on the write they need. Walking that
    // node avoids scanning all earlier writes to the same field at each copy.
    let start_writes_member = tree.get_flow_effects(start).iter().any(|effect| {
        let FlowEffect::AssignMember {
            member: written,
            key,
            ..
        } = effect
        else {
            return false;
        };
        written == member
            || usage.zip(facts).is_some_and(|(usage, facts)| {
                usage.key == *key
                    && usage
                        .access_path
                        .as_ref()
                        .is_some_and(|path| path.is_exact())
                    && facts.member_by_id(written).is_some_and(|candidate| {
                        runtime_member_matches_use(facts, candidate, usage)
                    })
            })
    });

    // Start directly at the latest assignment of this member when no flow event
    // (condition/cast/merge) sits between it and the query. This turns repeated
    // `M.x` reads in long straight-line files from O(offset) into O(1).
    if start == flow_id && !tree.has_complex_control() && !start_writes_member {
        let latest = usage
            .and_then(|usage| {
                let receiver = usage.receiver.as_ref()?;
                let facts = facts?;
                facts
                    .members_of_receiver_key(receiver, &usage.key)
                    .filter(|candidate| runtime_member_matches_use(facts, candidate, usage))
                    .filter_map(|candidate| tree.latest_member_assignment(&candidate.id, offset))
                    .max_by_key(|(position, _)| *position)
            })
            .or_else(|| tree.latest_member_assignment(member, offset));
        // A write to the receiver can invalidate its fields without assigning a member ID.
        let receiver_assignment = usage
            .and_then(|usage| usage.access_path.as_ref())
            .and_then(|path| tree.latest_decl_assignment(&path.root, offset));
        let latest = latest
            .into_iter()
            .chain(receiver_assignment)
            .max_by_key(|(position, _)| *position);

        // The position index can find the assignment containing this read.
        // In that case use the CFG, where the RHS is bound before the writes.
        if let Some((assign_pos, assign_flow)) = latest
            && let Some(syntax) = tree
                .get_flow_node(assign_flow)
                .and_then(|node| node.kind.assignment_syntax())
            && !syntax.get_range().contains(offset)
            && !tree.has_flow_event_between(assign_pos, offset, false)
            && access.is_none_or(|access| {
                model
                    .syntax_tree()
                    .and_then(|tree| syntax.to_node_from_root(&tree.get_red_root()))
                    .is_some_and(|node| {
                        LuaClosureId::from_node(&node) == LuaClosureId::from_node(access.syntax())
                    })
            })
        {
            let mut visited = HashSet::new();
            let mut path = PathState {
                ignore_guards,
                ..PathState::default()
            };
            if let Some(ty) = trace_member(
                model,
                member,
                access,
                &tree,
                assign_flow,
                &mut visited,
                &mut path,
                0,
            )? {
                #[cfg(test)]
                flow_metrics::record_fast_member_hit();
                return Ok(ty);
            }
        } else if latest.is_none() && !tree.has_condition() && !tree.has_tag_cast() {
            return Ok(fallback());
        }
    }
    let mut visited = HashSet::new();
    let mut path = PathState {
        ignore_guards,
        ..PathState::default()
    };
    Ok(trace_member(
        model,
        member,
        access,
        &tree,
        start,
        &mut visited,
        &mut path,
        0,
    )?
    .unwrap_or_else(fallback))
}

fn runtime_member_matches_use(facts: &FileFacts, member: &Member, usage: &MemberUse) -> bool {
    let MemberSource::Runtime { access } = member.source else {
        return false;
    };
    facts
        .member_use(access)
        .is_some_and(|written| written.access_path == usage.access_path)
}

/// Skip this assignment only when `offset` is inside the `t.x = value` assignment and that node assigns this member.
pub(crate) fn skip_own_member_assign(
    member: &SemanticId,
    tree: &FlowTree,
    flow_id: FlowId,
    offset: TextSize,
) -> FlowId {
    let Some(node) = tree.get_flow_node(flow_id) else {
        return flow_id;
    };
    let FlowNodeKind::Assignment(assign_ptr) = &node.kind else {
        return flow_id;
    };
    if !assign_ptr.get_syntax_id().get_range().contains(offset) {
        return flow_id;
    }
    let has_own = tree.get_flow_effects(flow_id).iter().any(|effect| {
        matches!(effect, FlowEffect::AssignMember { member: assigned, .. } if assigned == member)
    });
    if has_own && let Some(next) = first_antecedent(tree, node.antecedent.as_ref()) {
        return next;
    }
    flow_id
}

/// Take one branch from the antecedent as the start for skipping this assignment (walk expands merge points).
fn first_antecedent(tree: &FlowTree, antecedent: Option<&FlowAntecedent>) -> Option<FlowId> {
    match antecedent {
        Some(FlowAntecedent::Single(next)) => Some(*next),
        Some(FlowAntecedent::Multiple(multi_id)) => {
            tree.get_multi_antecedents(*multi_id)?.first().copied()
        }
        None => None,
    }
}

/// Flow type of `decl` **before the flow node at `offset`**: used when checking `x = value` to get the pre-assignment target type
/// (apply `---@cast x +T` / branch narrowing first, then validate the RHS of this assignment).
pub fn type_of_decl_before_at(
    model: &SemanticModel,
    decl: &SemanticId,
    offset: TextSize,
) -> LuaType {
    let fallback = || model.type_of_decl(decl).unwrap_or(LuaType::Unknown);
    let Some(tree) = model.flow_tree() else {
        return fallback();
    };
    let Some(flow_id) = tree.get_flow_id_at(offset) else {
        return fallback();
    };
    let Some(node) = tree.get_flow_node(flow_id) else {
        return fallback();
    };
    let mut visited = HashSet::new();
    let mut path = PathState::default();
    walk_decl(
        model,
        decl,
        &tree,
        node.antecedent.as_ref(),
        &DeclTracePurpose::ReadValue,
        TraceMode::Point,
        &mut visited,
        &mut path,
        0,
    )
    .unwrap_or_else(fallback)
}

/// Flow type of the member **before the flow node at `offset`** (for assignment checks: apply `---@cast t.x +T` first).
pub fn type_of_member_before_at(
    model: &SemanticModel,
    member: &SemanticId,
    offset: TextSize,
) -> LuaType {
    let fallback = || flow_member_value_type(model, member).unwrap_or(LuaType::Unknown);
    let Some(tree) = model.flow_tree() else {
        return fallback();
    };
    let Some(flow_id) = tree.get_flow_id_at(offset) else {
        return fallback();
    };
    let Some(node) = tree.get_flow_node(flow_id) else {
        return fallback();
    };
    evaluate_member_trace(model, || {
        let mut visited = HashSet::new();
        let mut path = PathState::default();
        walk_member(
            model,
            member,
            None,
            &tree,
            node.antecedent.as_ref(),
            &mut visited,
            &mut path,
            0,
        )
        .map(|ty| ty.unwrap_or_else(fallback))
    })
}

/// Evaluate one flow expression after its operands and prefix are cached.
pub(super) fn type_of_expr_at_node(
    model: &SemanticModel,
    expr: &LuaExpr,
    offset: TextSize,
    casts: ExprCastMode,
) -> Result<LuaType, DeferredMemberRead> {
    let apply_casts = |base| apply_expr_casts_to_node(model, expr.syntax(), base, casts);
    let operand_type = |operand: &LuaExpr| {
        let syntax = operand.get_syntax_id();
        let ty = match casts {
            All => model.type_of_expr_at(syntax, operand.get_position()),
            AsOnly => model
                .cached_member_rhs_type(syntax)
                .unwrap_or(LuaType::Unknown),
        };
        ty.get_result_slot_type(0).unwrap_or(LuaType::Nil)
    };
    let ty = match expr {
        LuaExpr::NameExpr(name_expr) => {
            if let Some(decl) = model.resolve_name(name_expr.get_position()) {
                return Ok(apply_casts(model.type_of_decl_at(&decl, offset)));
            }
            apply_casts(model.type_of_expr_node(expr))
        }
        LuaExpr::IndexExpr(index_expr) => {
            if let Some(ty) = array::last_element_type(model, index_expr, offset) {
                return Ok(apply_casts(ty));
            }
            if let Some(field) = model.flag_field(index_expr, offset) {
                let Some(write) = field.write else {
                    return Ok(apply_casts(field.ty));
                };
                let value = if let Some(tree) = model.flow_tree()
                    && tree.is_straight_line_prefix(offset)
                    && let Some((_, start)) = tree.latest_member_assignment(&write, offset)
                {
                    trace_member(
                        model,
                        &field.member,
                        Some(index_expr),
                        &tree,
                        skip_own_member_assign(&write, &tree, start, offset),
                        &mut HashSet::new(),
                        &mut PathState::default(),
                        0,
                    )?
                    .unwrap_or_else(|| field.ty.clone())
                } else {
                    member_type_at(model, &field.member, offset, false, Some(index_expr))?
                };
                return Ok(apply_casts(assigned_flag_type(model, value, &field.ty)));
            }
            if let Some(resolved) = model.resolve_member(index_expr)
                && let Some(member_id) = resolved.member_id.clone().or_else(|| {
                    let prefix = index_expr.get_prefix_expr()?;
                    let prefix_ty = model.type_of_expr_at(prefix.get_syntax_id(), offset);
                    if matches!(prefix_ty, LuaType::Union(_)) {
                        return None;
                    }
                    let key = member_key_from_index_expr(model, index_expr)?;
                    model
                        .member_infos_with_key(&prefix_ty, &key)
                        .into_iter()
                        .find_map(|info| info.id)
                })
            {
                let mut member_ty = if let Some(flow_tree) = model.flow_tree()
                    && (flow_tree.has_condition() || flow_tree.has_complex_control())
                    && let Some(flow_id) = flow_tree.get_flow_id_at(offset)
                {
                    let traced = trace_member(
                        model,
                        &member_id,
                        Some(index_expr),
                        &flow_tree,
                        skip_own_member_assign(&member_id, &flow_tree, flow_id, offset),
                        &mut HashSet::new(),
                        &mut PathState::default(),
                        0,
                    )?;
                    match traced {
                        Some(ty) => ty,
                        None => member_type_at(model, &member_id, offset, false, None)?,
                    }
                } else {
                    member_type_at(model, &member_id, offset, false, Some(index_expr))?
                }
                .get_result_slot_type(0)
                .unwrap_or(LuaType::Nil);
                if member_ty.is_never() {
                    return Ok(apply_casts(member_ty));
                }
                // Old semantics use `LuaType::Signature` to represent the closure member's definition site;
                // flow-sensitive member values also keep that identity, matching the VM's member access path.
                if matches!(member_ty, LuaType::Function)
                    && let Some(member_file) = match &member_id {
                        SemanticId::Member(key) => Some(key.file_id),
                        _ => None,
                    }
                    && let Some(facts) = model.file_facts_of(member_file)
                    && let Some(member_def) = facts.member_by_id(&member_id)
                    && let Some(value_syntax) = member_def.value_syntax
                    && let Some(tree) = model.syntax_tree_of(member_file)
                    && let Some(node) = value_syntax.to_node_from_root(&tree.get_red_root())
                    && let Some(closure) = emmylua_parser::LuaClosureExpr::cast(node)
                {
                    member_ty =
                        LuaType::Signature(LuaSignatureId::from_closure(member_file, &closure));
                }
                let resolved_is_runtime = model
                    .file_facts_of(match &member_id {
                        SemanticId::Member(key) => key.file_id,
                        _ => model.file_id(),
                    })
                    .is_some_and(|facts| {
                        facts
                            .member_by_id(&member_id)
                            .is_some_and(|member| !matches!(member.source, MemberSource::DocField))
                    });
                // Runtime member assignment flow on local variables (including method `self`) takes precedence over class declaration fields;
                // if `resolve_member` already selected a specific runtime member (chosen by annotation/position among same-name assignments),
                // don't re-select the first same-name member, avoiding an annotated member falling back to an earlier assignment.
                // For declared named/generic types (`local bar: foo<{a:string}> = { a = "test" }`),
                // even when `resolve_member` lands on a table field, use the declared type's member as authoritative.
                if resolved_is_runtime
                    && let Some(key) = member_key_from_index_expr(model, index_expr)
                    && let Some(prefix) = index_expr.get_prefix_expr()
                    && let LuaExpr::NameExpr(_) = &prefix
                {
                    let prefix_ty = model.type_of_expr_at(prefix.get_syntax_id(), offset);
                    if member_ty.as_integer_const().is_some() {
                        let declared = match &prefix_ty {
                            LuaType::TableConst(_) => model.member_type(&prefix_ty, &key),
                            LuaType::Any | LuaType::Table | LuaType::Unknown => None,
                            _ => model.declared_index_type(index_expr),
                        };
                        if let Some(ty) = declared {
                            member_ty = assigned_flag_type(model, member_ty, &ty);
                        }
                    }
                    if matches!(
                        &prefix_ty,
                        LuaType::Ref(_) | LuaType::Def(_) | LuaType::Generic(_)
                    ) && let Some(prefix_member_ty) = model.member_type(&prefix_ty, &key)
                        && !matches!(prefix_member_ty, LuaType::Unknown)
                    {
                        let ty = if prefix_member_ty.is_nullable()
                            && !member_ty.is_nullable()
                            && member_type_more_specific(model, &member_ty, &prefix_member_ty)
                        {
                            remove_type(prefix_member_ty, &LuaType::Nil)
                        } else {
                            prefix_member_ty
                        };
                        return Ok(apply_casts(ty));
                    }
                }
                // Computed-key fields in table literals (`[key] = 1`) keep literal values in type queries:
                // when a dynamic index resolves to a table initializer field, return that member type directly (including literals).
                if resolved_is_runtime
                    && let Some(prefix) = index_expr.get_prefix_expr()
                    && let Some(emmylua_parser::LuaIndexKey::Expr(_)) = index_expr.get_index_key()
                    && let Some(member_file) = match &member_id {
                        SemanticId::Member(key) => Some(key.file_id),
                        _ => None,
                    }
                    && let Some(member_facts) = model.file_facts_of(member_file)
                    && let Some(member_def) = member_facts.member_by_id(&member_id)
                    && model.is_initializer_table_field(member_def)
                {
                    let prefix_ty = model.type_of_expr_at(prefix.get_syntax_id(), offset);
                    if let Some(value_syntax) = member_def.value_syntax {
                        let expr_ty = model.type_of_expr(value_syntax);
                        match expr_ty {
                            // Dynamic access to a computed key `[key] = 1` can return `integer`;
                            // named fields still keep `number` through the existing projection.
                            LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) => {
                                return Ok(apply_casts(LuaType::Integer));
                            }
                            LuaType::StringConst(_) | LuaType::DocStringConst(_) => {
                                return Ok(apply_casts(expr_ty));
                            }
                            _ => {}
                        }
                    }
                    if let Some(ty) = model.member_type(&prefix_ty, &member_def.key) {
                        return Ok(apply_casts(ty));
                    }
                }
                if !resolved_is_runtime
                    && let Some(receiver) = &resolved.receiver
                    && let Some(access_path) = model
                        .member_use(index_expr.get_syntax_id())
                        .and_then(|usage| usage.access_path.as_ref())
                    && let Some(facts) = model.file_facts()
                    && let Some(runtime_member) = model
                        .members_of_receiver_key(receiver, &resolved.key)
                        .iter()
                        .find(|candidate| {
                            let Some(member) = facts.member_by_id(&candidate.id) else {
                                return false;
                            };
                            let MemberSource::Runtime { access } = member.source else {
                                return false;
                            };
                            facts.member_use(access).is_some_and(|usage| {
                                usage.access_path.as_ref() == Some(access_path)
                            })
                        })
                    && runtime_member
                        .id
                        .member_key_range()
                        .is_none_or(|range| range.start() <= offset)
                {
                    // The runtime member shares this access path, so guards on the path must narrow it too.
                    let runtime_ty =
                        member_type_at(model, &runtime_member.id, offset, false, Some(index_expr))?;
                    if !matches!(runtime_ty, LuaType::Unknown) {
                        return Ok(apply_casts(runtime_ty));
                    }
                }
                // If the prefix was narrowed to a more specific instance/object type on the same flow path,
                // prefer the member type projected from that type (e.g. after `a = make()`, `a.a` uses the object field).
                if let Some(key) = member_key_from_index_expr(model, index_expr)
                    && let Some(prefix) = index_expr.get_prefix_expr()
                {
                    let prefix_ty = model.type_of_expr_at(prefix.get_syntax_id(), offset);
                    if let Some(prefix_member_ty) = model.member_type(&prefix_ty, &key)
                        && !matches!(prefix_member_ty, LuaType::Unknown | LuaType::Any)
                        && (member_type_more_specific(model, &prefix_member_ty, &member_ty)
                            || matches!(&prefix_ty, LuaType::Generic(_)))
                    {
                        return Ok(apply_casts(prefix_member_ty));
                    }
                }
                let member_ty =
                    guarded_index_type(model, index_expr, offset, &member_ty).unwrap_or(member_ty);
                return Ok(apply_casts(member_ty));
            }
            // Inside a `#d == n` branch, `d[1]` no longer carries nil when the array length is known.
            if let Some(known_ty) = array_index_with_known_len(model, index_expr, offset) {
                return Ok(apply_casts(known_ty));
            }
            let ty = model.type_of_expr_node(expr);
            let ty = guarded_index_type(model, index_expr, offset, &ty).unwrap_or(ty);
            apply_casts(ty)
        }
        LuaExpr::ParenExpr(paren) => {
            let ty = paren
                .get_expr()
                .map(|inner| operand_type(&inner))
                .unwrap_or(LuaType::Nil);
            apply_casts(ty)
        }
        LuaExpr::UnaryExpr(unary) if casts == AsOnly => {
            let Some(op) = unary.get_op_token() else {
                return Ok(apply_casts(model.type_of_expr_node(expr)));
            };
            if op.get_op() == UnaryOperator::OpNot {
                return Ok(apply_casts(LuaType::Boolean));
            }
            let Some(inner) = unary.get_expr() else {
                return Ok(apply_casts(model.type_of_expr_node(expr)));
            };
            let ty = operand_type(&inner);
            apply_casts(unary_type(model, op.get_op(), &ty))
        }
        LuaExpr::CallExpr(_) | LuaExpr::TableExpr(_) | LuaExpr::LiteralExpr(_) => {
            apply_casts(model.type_of_expr_node(expr))
        }
        LuaExpr::ClosureExpr(closure_expr) => {
            // Anonymous closure keeps its actual signature on the flow path, avoiding the assigned function value degrading to bare `Function`.
            let base = model
                .type_of_signature(closure_expr.get_syntax_id())
                .map(|fun| LuaType::DocFunction(Rc::new(fun)))
                .unwrap_or_else(|| model.type_of_expr_node(expr));
            apply_casts(base)
        }
        LuaExpr::BinaryExpr(binary_expr) => {
            let Some(op_token) = binary_expr.get_op_token() else {
                return Ok(apply_casts(model.type_of_expr_node(expr)));
            };
            let Some((left_expr, right_expr)) = binary_expr.get_exprs() else {
                return Ok(apply_casts(model.type_of_expr_node(expr)));
            };
            // Preserve the legacy semantics that "array table literals in short-circuit expressions are tuple":
            // only when the right side is a sequential array table and the left side is a logical short-circuit, replace the right table type with tuple.
            if matches!(
                op_token.get_op(),
                BinaryOperator::OpAnd | BinaryOperator::OpOr
            ) && let Some(tuple_ty) = array_table_literal_tuple_type(model, &right_expr)
            {
                let left_ty = operand_type(&left_expr);
                let result = logical_binary_type(model, op_token.get_op(), left_ty, tuple_ty);
                return Ok(apply_casts(result));
            }
            // General binary expressions: subexpressions first use flow-sensitive types (member/variable branch narrowing),
            // then merge with the same VM operator rules, ensuring `right.value + 1` uses the narrow type of `right.value` in the branch.
            let left_ty = operand_type(&left_expr);
            let right_ty = operand_type(&right_expr);
            // If either operand in an arithmetic expression fails to infer (unresolved global/field), treat it as an "inference error":
            // don't return the VM's fallback number; let the assignment layer keep the variable's previously known type.
            if matches!(
                op_token.get_op(),
                BinaryOperator::OpAdd
                    | BinaryOperator::OpSub
                    | BinaryOperator::OpMul
                    | BinaryOperator::OpDiv
                    | BinaryOperator::OpIDiv
                    | BinaryOperator::OpMod
                    | BinaryOperator::OpPow
            ) && (matches!(&left_ty, LuaType::Unknown | LuaType::Any)
                || matches!(&right_ty, LuaType::Unknown | LuaType::Any))
            {
                return Ok(apply_casts(LuaType::Unknown));
            }
            let result = binary_type(
                model,
                op_token.get_op(),
                &left_ty,
                &right_ty,
                Some((left_expr.get_syntax_id(), right_expr.get_syntax_id())),
            );
            apply_casts(result)
        }
        _ => apply_casts(model.type_of_expr_node(expr)),
    };
    Ok(ty)
}

/// A declaration and literal keys identify an access independently of member declarations.
/// Dynamic keys are wildcards for writes; alone they cannot establish a guard (see `IndexTarget`).
fn index_access_path(
    model: &SemanticModel,
    expr: &LuaExpr,
) -> Option<(SemanticId, Vec<LuaMemberKey>)> {
    let mut expr = expr.clone();
    loop {
        match expr {
            LuaExpr::NameExpr(name) => {
                return Some((model.resolve_name(name.get_position())?, Vec::new()));
            }
            LuaExpr::ParenExpr(paren) => expr = paren.get_expr()?,
            LuaExpr::IndexExpr(index) => {
                let member_use = model.member_use(index.get_syntax_id())?;
                let path = member_use.access_path.as_ref()?;
                let root = match &path.root {
                    SemanticId::Name(_) => {
                        model.resolve_name(member_use.root_syntax?.get_range().start())?
                    }
                    root => root.clone(),
                };
                return Some((root, path.keys.clone()));
            }
            _ => return None,
        }
    }
}

/// What a dynamic key reads: the access path of a name or field (`t[k]`, `t[o.k]`), or the length of
/// one (`t[#t]`).
#[derive(Clone, PartialEq, Eq)]
struct DynamicKey {
    path: (SemanticId, Vec<LuaMemberKey>),
    len: bool,
}

impl DynamicKey {
    fn of(model: &SemanticModel, key: &LuaExpr) -> Option<Self> {
        let (inner, len) = match key {
            LuaExpr::UnaryExpr(unary) if unary.get_op_token()?.get_op() == UnaryOperator::OpLen => {
                (unary.get_expr()?, true)
            }
            LuaExpr::ParenExpr(paren) => return Self::of(model, &paren.get_expr()?),
            _ => (key.clone(), false),
        };
        if !matches!(inner, LuaExpr::NameExpr(_) | LuaExpr::IndexExpr(_)) {
            return None;
        }
        let path = index_access_path(model, &inner)?;
        (!path.1.iter().any(LuaMemberKey::is_none)).then_some(Self { path, len })
    }

    /// A write to the path changes the key; for a length, so does a write anywhere below it.
    fn changed_by(&self, written: &(SemanticId, Vec<LuaMemberKey>)) -> bool {
        let (owner, keys) = &self.path;
        &written.0 == owner
            && (self.len || written.1.len() <= keys.len())
            && written
                .1
                .iter()
                .zip(keys)
                .all(|(written, key)| written.is_none() || written == key)
    }
}

/// The dynamic keys of an access, outermost access first: `toks[k].sub[j]` gives `[k, j]`. None
/// when one is not a `DynamicKey`. Literal keys are skipped, so each `None` key in the access path
/// lines up with one of these (`toks[k] and toks[k].line`).
fn dynamic_keys(model: &SemanticModel, expr: &LuaExpr) -> Option<Vec<DynamicKey>> {
    let mut expr = expr.clone();
    let mut keys = Vec::new();
    loop {
        match expr {
            LuaExpr::NameExpr(_) => {
                keys.reverse();
                return Some(keys);
            }
            LuaExpr::ParenExpr(paren) => expr = paren.get_expr()?,
            LuaExpr::IndexExpr(index) => {
                if let emmylua_parser::LuaIndexKey::Expr(key) = index.get_index_key()? {
                    keys.push(DynamicKey::of(model, &key)?);
                }
                expr = index.get_prefix_expr()?;
            }
            _ => return None,
        }
    }
}

/// One key of an `IndexTarget`: written as a literal, or dynamic (`t[k]`) and identified by what it
/// reads.
#[derive(Clone, PartialEq, Eq)]
enum TargetKey {
    Member(LuaMemberKey),
    Dynamic(DynamicKey),
}

/// The unknown key a dynamic key is in an access path (`index_access_path`).
static UNKNOWN_KEY: LuaMemberKey = LuaMemberKey::None;

impl TargetKey {
    /// The key as an access path has it: a dynamic key is the unknown key.
    fn as_path_key(&self) -> &LuaMemberKey {
        match self {
            TargetKey::Member(member) => member,
            TargetKey::Dynamic(_) => &UNKNOWN_KEY,
        }
    }
}

/// An access identified by its owner and its keys, outermost access first.
#[derive(Clone, PartialEq, Eq)]
struct IndexTarget {
    owner: SemanticId,
    keys: Vec<TargetKey>,
}

impl IndexTarget {
    fn of_path((owner, keys): (SemanticId, Vec<LuaMemberKey>)) -> Self {
        Self {
            owner,
            keys: keys.into_iter().map(TargetKey::Member).collect(),
        }
    }

    /// The access as written: its path, each unknown key the `DynamicKey` it reads
    /// (`toks[k].sub[j]`). None when a dynamic key is not a `DynamicKey`; no alias is expanded.
    fn written(model: &SemanticModel, expr: &LuaExpr) -> Option<Self> {
        let (owner, path) = index_access_path(model, expr)?;
        let mut dynamic = dynamic_keys(model, expr)?.into_iter();
        let keys = path
            .into_iter()
            .map(|key| match key {
                LuaMemberKey::None => dynamic.next().map(TargetKey::Dynamic),
                key => Some(TargetKey::Member(key)),
            })
            .collect::<Option<Vec<_>>>()?;
        dynamic.next().is_none().then_some(Self { owner, keys })
    }

    fn is_dynamic(&self) -> bool {
        self.keys
            .iter()
            .any(|key| matches!(key, TargetKey::Dynamic(_)))
    }

    /// Whether `path` (`index_access_path`) names this access, a dynamic key as its unknown key.
    fn is_path(&self, (owner, keys): &(SemanticId, Vec<LuaMemberKey>)) -> bool {
        owner == &self.owner
            && keys.len() == self.keys.len()
            && keys
                .iter()
                .zip(&self.keys)
                .all(|(key, target)| key == target.as_path_key())
    }

    /// Whether a write to `written` may change this access: a write to the access or one of its
    /// owners (a dynamic key matches any key), or to what one of its dynamic keys reads.
    fn changed_by(&self, written: &(SemanticId, Vec<LuaMemberKey>)) -> bool {
        path_write_affects(
            written,
            &self.owner,
            self.keys.iter().map(TargetKey::as_path_key),
        ) || self.keys.iter().any(|key| match key {
            TargetKey::Dynamic(dynamic) => dynamic.changed_by(written),
            TargetKey::Member(_) => false,
        })
    }
}

/// The access's target. With dynamic keys the access is only matched as written (no alias
/// expansion).
fn index_target(model: &SemanticModel, access: &LuaExpr) -> Option<IndexTarget> {
    let path = stable_access_path(model, access).or_else(|| index_access_path(model, access))?;
    if !path.1.iter().any(LuaMemberKey::is_none) {
        return Some(IndexTarget::of_path(path));
    }
    IndexTarget::written(model, access)
}

/// Whether `expr` reads the same access as `target` (see `index_target`). Without the guarded
/// `access` (a field guard on a receiver, `LocalTableFlow`), local aliases are not followed.
fn reads_index_target(
    model: &SemanticModel,
    target: &IndexTarget,
    access: Option<&LuaExpr>,
    expr: &LuaExpr,
) -> bool {
    if !target.is_dynamic() {
        return access
            .and_then(|access| stable_access_path_at(model, expr, access))
            .or_else(|| index_access_path(model, expr))
            .is_some_and(|path| target.is_path(&path));
    }
    // The path first (no dynamic key built), so a read of another access stops early.
    index_access_path(model, expr).is_some_and(|path| target.is_path(&path))
        && IndexTarget::written(model, expr).as_ref() == Some(target)
}

/// Require a guard on every incoming path, with no intervening direct write (to the access, or to
/// what one of its dynamic keys reads). A write to the access itself (`t[k] = t[k] or {}`) settles
/// its path with the assigned value. The result is the union of what each path proves.
fn guarded_index_type(
    model: &SemanticModel,
    index: &LuaIndexExpr,
    offset: TextSize,
    ty: &LuaType,
) -> Option<LuaType> {
    // TODO(#600): Replace this walk with shared flow queries for access paths.
    // Array elements can lack the member IDs required by the current flow engine.
    let ty = if ty.is_unknown() {
        // A self-referential element assignment can hide its pre-assignment type.
        let prefix = index.get_prefix_expr()?;
        let LuaType::Array(array) = model.type_of_expr(prefix.get_syntax_id()) else {
            return None;
        };
        array.get_base().clone()
    } else if ty.is_nullable() {
        ty.clone()
    } else {
        return None;
    };
    let access = LuaExpr::IndexExpr(index.clone());
    let target = index_target(model, &access)?;
    let proofs = guarded_on_all_paths(
        model,
        index,
        offset,
        |cond, truthy| narrow_index_condition(model, &target, Some(&access), cond, truthy),
        |tree, current| {
            let assign = flow_assign_stat(model, tree, current)?;
            let (vars, values) = assign.get_var_and_expr_list();
            let mut value = None;
            for (i, var) in vars.into_iter().enumerate() {
                let expr = LuaExpr::cast(var.syntax().clone())?;
                // Literal-key writes are the member flow's (with `---@type` fallbacks); this
                // settles only accesses through dynamic keys.
                if target.is_dynamic() && reads_index_target(model, &target, Some(&access), &expr) {
                    // Without its own value (`t[k], x = f()`) the write's type is not tracked.
                    value = Some(values.get(i)?.clone());
                    continue;
                }
                if let Some(written) =
                    stable_access_path(model, &expr).or_else(|| index_access_path(model, &expr))
                    && target.changed_by(&written)
                {
                    return None;
                }
            }
            let Some(value) = value else {
                return Some(AssignStep::Continue);
            };
            let value_ty = model.type_of_expr(value.get_syntax_id());
            if value_ty.is_unknown() {
                return None;
            }
            Some(AssignStep::Established(value_ty))
        },
    )?;
    // A nil check on any path keeps `false`; truthiness on every guarded path removes it.
    let narrowing = if proofs
        .guards
        .iter()
        .any(|guard| matches!(guard, Narrowing::NotNil))
    {
        Narrowing::NotNil
    } else {
        Narrowing::Truthy
    };
    (!proofs.guards.is_empty())
        .then(|| apply_narrowing(model, ty, &narrowing))
        .into_iter()
        .chain(proofs.assigned)
        .reduce(merge_types)
}

/// Match truthiness and direct nil comparisons without treating a non-nil boolean as a guard.
fn narrow_index_condition(
    model: &SemanticModel,
    target: &IndexTarget,
    access: Option<&LuaExpr>,
    cond: LuaExpr,
    branch_is_true: bool,
) -> Option<Narrowing> {
    let matches_target = |expr: &LuaExpr| reads_index_target(model, target, access, expr);
    let (cond, branch_is_true) = normalize_condition(cond, branch_is_true)?;
    if let LuaExpr::BinaryExpr(binary) = &cond {
        let (left, right) = binary.get_exprs()?;
        let (value, literal, op) = literal_comparison(
            unparenthesized(left)?,
            unparenthesized(right)?,
            binary.get_op_token()?.get_op(),
        )?;
        if !matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe) {
            return None;
        }
        let keep_matching = branch_is_true == (op == BinaryOperator::OpEq);
        let value = match literal {
            LuaType::Nil if !keep_matching => value,
            LuaType::StringConst(name) | LuaType::DocStringConst(name) => {
                let primitive = primitive_type_from_name(name.as_str())?;
                if keep_matching == primitive.is_nil() {
                    return None;
                }
                let LuaExpr::CallExpr(call) = value else {
                    return None;
                };
                model.resolves_to_builtin(call.get_prefix_expr()?, "type")?;
                call.get_args_list()?.get_args().next()?
            }
            _ => return None,
        };
        return matches_target(&value).then_some(Narrowing::NotNil);
    }
    (branch_is_true && matches_target(&cond)).then_some(Narrowing::Truthy)
}

/// Infer the VM type, then apply the selected inline casts.
/// New initializer and assignment reads use `AsOnly` to preserve named-cast scope.
pub(crate) fn type_of_expr_with_cast(
    model: &SemanticModel,
    expr_syntax: emmylua_parser::LuaSyntaxId,
    mode: ExprCastMode,
) -> LuaType {
    apply_expr_casts(model, expr_syntax, model.type_of_expr(expr_syntax), mode)
}

/// Simple array table literal → `LuaType::Tuple` (legacy `{ 'a' }` stays tuple in short-circuit expressions).
fn array_table_literal_tuple_type(model: &SemanticModel, expr: &LuaExpr) -> Option<LuaType> {
    let LuaExpr::TableExpr(table_expr) = expr else {
        return None;
    };
    let fields: Vec<_> = table_expr.get_fields().collect();
    if fields.is_empty() {
        return None;
    }
    let mut types = Vec::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        if !field.is_value_field() {
            return None;
        }
        match field.get_field_key()? {
            emmylua_parser::LuaIndexKey::Idx(idx) if idx == index + 1 => {}
            _ => return None,
        }
        types.push(model.type_of_expr(field.get_value_expr()?.get_syntax_id()));
    }
    Some(LuaType::Tuple(Rc::new(LuaTupleType::new(
        types,
        LuaTupleStatus::InferResolve,
    ))))
}

/// Short-circuit binary expression type (same semantics as VM `binary_type`, used for tuple-table replacement scenarios).
fn logical_binary_type(
    _model: &SemanticModel,
    op: BinaryOperator,
    left: LuaType,
    right: LuaType,
) -> LuaType {
    match op {
        BinaryOperator::OpAnd => {
            if matches!(left, LuaType::Unknown) {
                LuaType::Nil
            } else if left.is_always_falsy() {
                left
            } else if left.is_always_truthy() {
                right
            } else {
                let mut types = logical_falsy_components(&left);
                types.push(right);
                LuaType::from_vec(types)
            }
        }
        BinaryOperator::OpOr => {
            if left.is_always_truthy() {
                left
            } else if left.is_always_falsy() {
                right
            } else {
                let mut types = logical_truthy_components(&left);
                types.push(right);
                LuaType::from_vec(types)
            }
        }
        _ => right,
    }
}

fn logical_falsy_components(ty: &LuaType) -> Vec<LuaType> {
    match ty {
        LuaType::Union(union) => union
            .into_vec()
            .into_iter()
            .flat_map(|ty| logical_falsy_components(&ty))
            .collect(),
        LuaType::Boolean => vec![LuaType::BooleanConst(false)],
        LuaType::BooleanConst(is_true) => {
            if *is_true {
                Vec::new()
            } else {
                vec![ty.clone()]
            }
        }
        LuaType::DocBooleanConst(is_true) => {
            if *is_true {
                Vec::new()
            } else {
                vec![ty.clone()]
            }
        }
        LuaType::Nil => vec![ty.clone()],
        LuaType::Unknown | LuaType::Any => vec![ty.clone()],
        _ => Vec::new(),
    }
}

fn logical_truthy_components(ty: &LuaType) -> Vec<LuaType> {
    match ty {
        LuaType::Union(union) => union
            .into_vec()
            .into_iter()
            .flat_map(|ty| logical_truthy_components(&ty))
            .collect(),
        LuaType::Boolean => vec![LuaType::BooleanConst(true)],
        LuaType::BooleanConst(is_true) => {
            if *is_true {
                vec![ty.clone()]
            } else {
                Vec::new()
            }
        }
        LuaType::DocBooleanConst(is_true) => {
            if *is_true {
                vec![ty.clone()]
            } else {
                Vec::new()
            }
        }
        LuaType::Nil => Vec::new(),
        LuaType::Unknown | LuaType::Any => vec![ty.clone()],
        other => vec![other.clone()],
    }
}

fn array_index_in_known_range(index: i64, len: &LuaArrayLen) -> bool {
    match len {
        LuaArrayLen::Min(min) => index > 0 && index <= *min,
        // An upper bound permits an empty array.
        LuaArrayLen::Max(_) | LuaArrayLen::None => false,
    }
}

/// If the index is an integer constant and the prefix array already has a known length bound on the flow path, return the in-bounds element type.
/// Also recognizes loop variable indexes like `for i = 1, #arr do arr[i]`.
fn array_index_with_known_len(
    model: &SemanticModel,
    index_expr: &LuaIndexExpr,
    offset: TextSize,
) -> Option<LuaType> {
    let prefix = index_expr.get_prefix_expr()?;
    let LuaExpr::NameExpr(name_expr) = prefix else {
        return None;
    };
    let decl = model.resolve_name(name_expr.get_position())?;
    let decl_ty = model.type_of_decl_at(&decl, offset);
    let components: Vec<LuaType> = match decl_ty {
        LuaType::Union(union) => union.into_vec(),
        other => vec![other],
    };

    let index_key = index_expr.get_index_key()?;
    match index_key {
        emmylua_parser::LuaIndexKey::Expr(key_expr) => {
            // Inside a numeric for loop body, `i` is guaranteed to be in `1..#arr`.
            if numeric_for_loop_index(model, &key_expr, &decl) {
                for component in &components {
                    if let LuaType::Array(array) = component {
                        return Some(array.get_base().clone());
                    }
                }
            }
            None
        }
        emmylua_parser::LuaIndexKey::Integer(num) => {
            let index = match num.get_number_value() {
                emmylua_parser::NumberResult::Int(i) => i,
                emmylua_parser::NumberResult::Uint(i) => i as i64,
                _ => return None,
            };
            for component in &components {
                if let LuaType::Array(array) = component
                    && array_index_in_known_range(index, array.get_len())
                {
                    return Some(array.get_base().clone());
                }
            }
            None
        }
        emmylua_parser::LuaIndexKey::Idx(i) => {
            let index = i as i64;
            for component in &components {
                if let LuaType::Array(array) = component
                    && array_index_in_known_range(index, array.get_len())
                {
                    return Some(array.get_base().clone());
                }
            }
            None
        }
        _ => None,
    }
}

/// Returns whether a dynamic index expression is a numeric for-loop variable bounded by `#prefix`.
fn numeric_for_loop_index(
    model: &SemanticModel,
    key_expr: &LuaExpr,
    prefix_decl: &SemanticId,
) -> bool {
    let LuaExpr::NameExpr(name_expr) = key_expr else {
        return false;
    };
    let Some(tree) = model.syntax_tree() else {
        return false;
    };
    let root = tree.get_red_root();
    let Some(node) = name_expr.get_syntax_id().to_node_from_root(&root) else {
        return false;
    };
    let Some(for_stat) = node.ancestors().find_map(emmylua_parser::LuaForStat::cast) else {
        return false;
    };
    let Some(var_token) = for_stat.get_var_name() else {
        return false;
    };
    if var_token.get_name_text() != name_expr.get_name_text().as_deref().unwrap_or_default() {
        return false;
    }
    let iter_exprs: Vec<LuaExpr> = for_stat.get_iter_expr().collect();
    if iter_exprs.len() < 2 {
        return false;
    }
    iter_exprs.iter().any(|expr| {
        expr.descendants::<emmylua_parser::LuaUnaryExpr>()
            .any(|unary| {
                unary
                    .get_op_token()
                    .is_some_and(|op| op.get_op() == UnaryOperator::OpLen)
                    && unary
                        .get_expr()
                        .and_then(|inner| match inner {
                            LuaExpr::NameExpr(n) => model.resolve_name(n.get_position()),
                            _ => None,
                        })
                        .as_ref()
                        == Some(prefix_decl)
            })
    })
}

/// Convert a condition pointer back to an expression (for branch reachability checks).
fn flow_condition_expr(
    model: &SemanticModel,
    cond_ptr: &emmylua_parser::LuaAstPtr<LuaExpr>,
) -> Option<LuaExpr> {
    let chunk = model.chunk()?;
    LuaExpr::cast(cond_ptr.to_node(&chunk)?.syntax().clone())
}

/// Whether a `CallExprStat` is a call statement returning `never`.
/// Used to remove branches that cannot continue when backtracking at branch merges.
fn call_stat_returns_never(
    model: &SemanticModel,
    call_stat_ptr: &emmylua_parser::LuaAstPtr<LuaCallExprStat>,
) -> bool {
    let Some(chunk) = model.chunk() else {
        return false;
    };
    let Some(call_stat) = call_stat_ptr.to_node(&chunk) else {
        return false;
    };
    let Some(call_expr) = call_stat.get_call_expr() else {
        return false;
    };
    // Prefer signature projection; do not fall back to the VM when there is no signature. For many ordinary calls in large linear fragments,
    // VM evaluation repeatedly recurses into member reads in table arguments, causing nested flow backtracks.
    if let Some(ty) = call_signature_return(model, &call_expr) {
        return ty.is_never();
    }
    false
}

/// Whether a condition branch is unreachable: the call returns `never`, or a `false`/`true` constant makes one side unreachable.
fn condition_branch_unreachable(
    model: &SemanticModel,
    cond: &LuaExpr,
    branch_is_true: bool,
) -> bool {
    let ty = match cond {
        LuaExpr::LiteralExpr(lit) => literal_type(lit),
        LuaExpr::ParenExpr(paren) => {
            return paren
                .get_expr()
                .is_some_and(|inner| condition_branch_unreachable(model, &inner, branch_is_true));
        }
        LuaExpr::UnaryExpr(unary) => {
            let Some(op) = unary.get_op_token() else {
                return false;
            };
            if op.get_op() != UnaryOperator::OpNot {
                return false;
            }
            return unary
                .get_expr()
                .is_some_and(|inner| condition_branch_unreachable(model, &inner, !branch_is_true));
        }
        LuaExpr::CallExpr(call) => {
            // Prefer signature projection. Do not fall back to the VM without a signature: VM evaluation of ordinary calls (e.g. `enabled(...)`)
            // repeatedly triggers function-body/argument inference, causing nested backtracking on large linear CFGs.
            call_signature_return(model, call)
        }
        _ => None,
    };
    ty.is_some_and(|ty| {
        ty.is_never()
            || if branch_is_true {
                ty.is_always_falsy()
            } else {
                ty.is_always_truthy()
            }
    })
}

/// Whether the path before an assignment node is reachable (used to drop assignments in unreachable branches).
/// Note: this only checks control-flow reachability; it does not treat "the variable type itself is never" as unreachable.
fn assignment_antecedent_reachable(
    model: &SemanticModel,
    tree: &FlowTree,
    flow_id: FlowId,
) -> bool {
    let key = (model.file_id(), flow_id);
    {
        let cache = model.cache.borrow();
        if let Some(entry) = cache.assignment_reachable.get(&key) {
            return entry.get(&cache).copied().unwrap_or(true);
        }
    }
    let Some(node) = tree.get_flow_node(flow_id) else {
        return true;
    };
    let _query = cache::QueryCacheScope::new(&model.cache);
    model
        .cache
        .borrow_mut()
        .assignment_reachable
        .insert(key, cache::CacheEntry::InProgress);
    let revision = model.cache.borrow().revision();
    let reachable =
        branch_path_reachable(model, tree, node.antecedent.as_ref(), (), |_, _, _| None);
    let mut cache = model.cache.borrow_mut();
    let entry = cache::CacheEntry::finish(reachable, cache.is_complete(revision));
    cache.assignment_reachable.insert(key, entry);
    reachable
}

/// Search reachable antecedents. A query can supply an answer for a path and stop following it.
/// Uses an explicit work stack to avoid deep CFG chains consuming the native call stack.
fn branch_path_reachable<S: Clone + Eq + std::hash::Hash>(
    model: &SemanticModel,
    tree: &FlowTree,
    start: Option<&FlowAntecedent>,
    state: S,
    mut path_result: impl FnMut(&FlowNode, Option<(LuaExpr, bool)>, &mut S) -> Option<bool>,
) -> bool {
    let mut visited = HashSet::new();
    let mut stack = vec![(start.cloned(), state)];
    while let Some((antecedent, mut state)) = stack.pop() {
        match antecedent {
            None => return true,
            Some(FlowAntecedent::Single(flow_id)) => {
                if !visited.insert((flow_id, state.clone())) {
                    if tree.is_in_cycle(flow_id) {
                        // A loop path may reach the assignment on another iteration.
                        return true;
                    }
                    continue;
                }
                let Some(node) = tree.get_flow_node(flow_id) else {
                    return false;
                };
                let condition = match &node.kind {
                    FlowNodeKind::Unreachable
                    | FlowNodeKind::Return
                    | FlowNodeKind::Break
                    | FlowNodeKind::Continue => continue,
                    FlowNodeKind::TrueCondition(ptr) | FlowNodeKind::FalseCondition(ptr) => {
                        let truthy = matches!(node.kind, FlowNodeKind::TrueCondition(_));
                        let cond = flow_condition_expr(model, ptr);
                        if cond
                            .as_ref()
                            .is_some_and(|cond| condition_branch_unreachable(model, cond, truthy))
                        {
                            continue;
                        }
                        cond.map(|cond| (cond, truthy))
                    }
                    FlowNodeKind::CallExprStat(call_stat_ptr) => {
                        if call_stat_returns_never(model, call_stat_ptr) {
                            continue;
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(result) = path_result(node, condition, &mut state) {
                    if result {
                        return true;
                    }
                    continue;
                }
                match &node.antecedent {
                    None => return true,
                    Some(next) => stack.push((Some(next.clone()), state)),
                }
            }
            Some(FlowAntecedent::Multiple(multi_id)) => {
                let Some(branches) = tree.get_multi_antecedents(multi_id) else {
                    return false;
                };
                for branch in branches {
                    stack.push((Some(FlowAntecedent::Single(*branch)), state.clone()));
                }
            }
        }
    }
    false
}

/// Select which cast effects an expression query can apply.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ExprCastMode {
    All,
    AsOnly,
}

/// Apply inline casts bound to this expression (e.g. `A:get(1) --[[@cast -?]]`).
/// `+T` widens, `-T` (including `-?`) removes, and no operator replaces.
pub(super) fn apply_expr_casts(
    model: &SemanticModel,
    expr_syntax: emmylua_parser::LuaSyntaxId,
    base: LuaType,
    mode: ExprCastMode,
) -> LuaType {
    let Some(tree) = model.flow_tree() else {
        return base;
    };
    if !tree.has_tag_cast() {
        return base;
    }
    let Some(node) = model
        .syntax_tree()
        .and_then(|syntax_tree| expr_syntax.to_node_from_root(&syntax_tree.get_red_root()))
    else {
        return base;
    };
    apply_expr_casts_to_node(model, &node, base, mode)
}

fn inline_cast_target(tag: &impl LuaAstNode) -> Option<LuaExpr> {
    let owner = tag.get_parent::<LuaComment>()?.get_owner()?;
    // Statement comments cast the last value, never its operands or later reads.
    LuaExpr::cast(owner.syntax().clone()).or_else(|| owner.children::<LuaExpr>().last())
}

fn expr_cast_flows(
    model: &SemanticModel,
    node: &emmylua_parser::LuaSyntaxNode,
    tree: &FlowTree,
) -> Rc<Vec<FlowId>> {
    // Cache each ancestor path once. A cast elsewhere in the file must not make
    // every operand of `1 + 1 + ...` walk back to the syntax root.
    let mut path = Vec::new();
    let mut flow_ids = Rc::new(Vec::new());
    for ancestor in node.ancestors() {
        let syntax = emmylua_parser::LuaSyntaxId::from_node(&ancestor);
        if let Some(cached) = model
            .cache
            .borrow()
            .expr_cast_flows
            .get(&(model.file_id(), syntax))
        {
            flow_ids = cached.clone();
            break;
        }
        path.push(syntax);
    }
    for syntax in path.into_iter().rev() {
        if let Some(flow_id) = tree.get_flow_id(syntax)
            && tree
                .get_flow_effects(flow_id)
                .iter()
                .any(|effect| matches!(effect, FlowEffect::TagCast(_) | FlowEffect::AsCast(_)))
            && flow_ids.first() != Some(&flow_id)
        {
            let mut ids = vec![flow_id];
            ids.extend(flow_ids.iter().copied().filter(|id| *id != flow_id));
            flow_ids = Rc::new(ids);
        }
        model
            .cache
            .borrow_mut()
            .expr_cast_flows
            .insert((model.file_id(), syntax), flow_ids.clone());
    }
    flow_ids
}

fn apply_expr_casts_to_node(
    model: &SemanticModel,
    node: &emmylua_parser::LuaSyntaxNode,
    base: LuaType,
    mode: ExprCastMode,
) -> LuaType {
    let Some(tree) = model.flow_tree().filter(|tree| tree.has_tag_cast()) else {
        return base;
    };
    let expr_syntax = emmylua_parser::LuaSyntaxId::from_node(node);
    let mut ty = base;
    for &flow_id in expr_cast_flows(model, node, &tree).iter() {
        for effect in tree.get_flow_effects(flow_id) {
            match effect {
                FlowEffect::TagCast(cast_ptr) if matches!(mode, All) => {
                    let Some(chunk) = model.chunk() else {
                        continue;
                    };
                    let Some(cast) = cast_ptr.to_node(&chunk) else {
                        continue;
                    };
                    // Declaration/member tracing handles named casts with a unique target.
                    // Ambiguous union members have no member ID; retain their immediate
                    // cast only for the exact owner/path, never an enclosing expression.
                    let matches_target = match cast.get_key_expr() {
                        Some(target) => ambiguous_cast_target_matches(model, &target, expr_syntax),
                        None => inline_cast_target(&cast)
                            .is_some_and(|target| target.get_syntax_id() == expr_syntax),
                    };
                    if !matches_target {
                        continue;
                    }
                    for op_type in cast.get_op_types() {
                        let Some(doc_type) = op_type.get_type() else {
                            // `-?`: ? is not a DocType node, only the subtraction operator → remove nil.
                            if op_type
                                .get_op()
                                .is_some_and(|op| op.get_op() == BinaryOperator::OpSub)
                            {
                                ty = remove_type(ty, &LuaType::Nil);
                            }
                            continue;
                        };
                        let target = if doc_type.get_text().trim() == "?" {
                            LuaType::Nil
                        } else {
                            model.doc_type_lua(doc_type.get_syntax_id())
                        };
                        match op_type.get_op().map(|op| op.get_op()) {
                            None => ty = target,
                            Some(BinaryOperator::OpAdd) => ty = merge_types(ty, target),
                            Some(BinaryOperator::OpSub) => ty = remove_type(ty, &target),
                            _ => {}
                        }
                    }
                }
                FlowEffect::AsCast(as_ptr) => {
                    let Some(chunk) = model.chunk() else {
                        continue;
                    };
                    let Some(as_tag) = as_ptr.to_node(&chunk) else {
                        continue;
                    };
                    if inline_cast_target(&as_tag)
                        .is_none_or(|expr| expr.get_syntax_id() != expr_syntax)
                    {
                        continue;
                    }
                    if let Some(doc_type) = as_tag.get_type() {
                        ty = model.doc_type_lua(doc_type.get_syntax_id());
                    }
                }
                _ => {}
            }
        }
    }
    ty
}

fn ambiguous_cast_target_matches(
    model: &SemanticModel,
    target: &LuaExpr,
    expr_syntax: emmylua_parser::LuaSyntaxId,
) -> bool {
    let Some(tree) = model.syntax_tree() else {
        return false;
    };
    let Some(node) = expr_syntax.to_node_from_root(&tree.get_red_root()) else {
        return false;
    };
    let Some(LuaExpr::IndexExpr(index)) = LuaExpr::cast(node) else {
        return false;
    };
    model
        .resolve_member(&index)
        .is_none_or(|member| member.member_id.is_none())
        && same_member_access(model, target, &LuaExpr::IndexExpr(index))
}

fn member_access_matches(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    index: &LuaIndexExpr,
) -> bool {
    if let Some(access) = access {
        same_member_access(
            model,
            &LuaExpr::IndexExpr(access.clone()),
            &LuaExpr::IndexExpr(index.clone()),
        )
    } else {
        model
            .resolve_member(index)
            .and_then(|resolved| resolved.member_id)
            .as_ref()
            == Some(member)
    }
}

fn same_member_access(model: &SemanticModel, left: &LuaExpr, right: &LuaExpr) -> bool {
    let (Some(left_path), Some(right_path)) = (
        index_access_path(model, left),
        index_access_path(model, right),
    ) else {
        return false;
    };
    if left_path == right_path {
        return !left_path.1.iter().any(LuaMemberKey::is_none);
    }
    let query = if left.get_position() >= right.get_position() {
        left
    } else {
        right
    };
    stable_access_path_at(model, left, query)
        .zip(stable_access_path_at(model, right, query))
        .is_some_and(|(left, right)| left == right && !left.1.iter().any(LuaMemberKey::is_none))
}

#[derive(PartialEq)]
enum MemberWrite {
    Exact,
    Invalidates,
    Unrelated,
}

fn member_write_match(
    model: &SemanticModel,
    tree: &FlowTree,
    flow_id: FlowId,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    assigned: Option<&SemanticId>,
) -> MemberWrite {
    if assigned == Some(member) {
        return MemberWrite::Exact;
    }
    let Some(access) = access else {
        return MemberWrite::Unrelated;
    };
    let key_range = assigned.and_then(SemanticId::member_key_range);
    let Some(assign) = flow_assign_stat(model, tree, flow_id) else {
        return MemberWrite::Unrelated;
    };
    let target = LuaExpr::IndexExpr(access.clone());
    let Some(target_path) = index_access_path(model, &target) else {
        return MemberWrite::Unrelated;
    };
    let (vars, values) = assign.get_var_and_expr_list();
    for (slot, var) in vars.into_iter().enumerate() {
        let Some(written) = LuaExpr::cast(var.syntax().clone()) else {
            continue;
        };
        if key_range.is_some_and(|range| !written.get_range().contains_range(range)) {
            continue;
        }
        let Some(written_path) = index_access_path(model, &written) else {
            continue;
        };
        let written_decl = written_path.1.is_empty().then(|| written_path.0.clone());
        let paths = if path_write_affects(&written_path, &target_path.0, &target_path.1) {
            Some((written_path, target_path.clone()))
        } else {
            stable_access_path(model, &written)
                .zip(stable_access_path(model, &target))
                .filter(|(written, target)| path_write_affects(written, &target.0, &target.1))
        };
        if let Some(((_, written_keys), (_, keys))) = paths {
            if let Some(decl) = written_decl
                && let Some(value) = values.get(slot)
                && receiver_assignment_keeps_value(model, &decl, value)
            {
                continue;
            }
            return if assigned.is_some()
                && written_keys == keys
                && !written_keys.iter().any(LuaMemberKey::is_none)
            {
                MemberWrite::Exact
            } else {
                MemberWrite::Invalidates
            };
        }
    }
    MemberWrite::Unrelated
}

/// Whether a write to `written` may change the access `owner` + `keys`: a write to it or to one of
/// its owners. An unknown key (`LuaMemberKey::None`) on either side matches any key.
fn path_write_affects<'a, K>(
    written: &(SemanticId, Vec<LuaMemberKey>),
    owner: &SemanticId,
    keys: K,
) -> bool
where
    K: IntoIterator<Item = &'a LuaMemberKey>,
    K::IntoIter: ExactSizeIterator,
{
    let keys = keys.into_iter();
    &written.0 == owner
        && written.1.len() <= keys.len()
        && written
            .1
            .iter()
            .zip(keys)
            .all(|(written, key)| written.is_none() || key.is_none() || written == key)
}

/// Expand initializer aliases without inferring types. Each captured member path
/// must still identify the same object at this occurrence.
pub(super) fn stable_access_path(
    model: &SemanticModel,
    expr: &LuaExpr,
) -> Option<(SemanticId, Vec<LuaMemberKey>)> {
    stable_access_path_at(model, expr, expr)
}

fn stable_access_path_at(
    model: &SemanticModel,
    expr: &LuaExpr,
    query: &LuaExpr,
) -> Option<(SemanticId, Vec<LuaMemberKey>)> {
    let context = AliasContext::new(model, query)?;
    let (path, captures) = local_alias_path(model, expr, context)?;
    if captures.is_empty() {
        return Some(path);
    }
    let tree = model.flow_tree()?;
    let all_writes = context.all_writes
        || captures
            .iter()
            .any(|(_, _, closure)| *closure != context.closure);
    let (start, end) = if all_writes {
        (TextSize::default(), TextSize::from(u32::MAX))
    } else {
        (captures.iter().map(|(_, at, _)| *at).min()?, context.at)
    };
    for (range, flow_id) in tree.assignments_between(start, end) {
        let affects_capture = |(_, captured_at, captured_closure): &AliasCapture| {
            context.all_writes
                || *captured_closure != context.closure
                || (*captured_at <= range.start() && range.end() <= context.at)
        };
        if !captures.iter().any(affects_capture) {
            continue;
        }
        let assign = flow_assign_stat(model, tree, flow_id)?;
        for var in assign.get_var_and_expr_list().0 {
            let written = LuaExpr::cast(var.syntax().clone())?;
            let raw = index_access_path(model, &written)?;
            // Keep possible writes through initializer aliases even when an
            // earlier member write may have detached their captured paths.
            let written = local_alias_path(model, &written, AliasContext::new(model, &written)?)
                .map(|(path, _)| path);
            // An unresolved receiver, including a reassigned alias in its
            // initializer chain, can still refer to a captured owner.
            if written.is_none() && !raw.1.is_empty() {
                return None;
            }
            let written = written.unwrap_or(raw);
            if captures
                .iter()
                .filter(|capture| affects_capture(capture))
                .any(|(tail_len, _, _)| {
                    path_write_affects(&written, &path.0, &path.1[..path.1.len() - tail_len])
                })
            {
                return None;
            }
        }
    }
    Some(path)
}

type AliasCapture = (usize, TextSize, LuaClosureId);

#[derive(Clone, Copy)]
struct AliasContext {
    at: TextSize,
    closure: LuaClosureId,
    all_writes: bool,
}

impl AliasContext {
    fn new(model: &SemanticModel, expr: &LuaExpr) -> Option<Self> {
        use emmylua_parser::LuaSyntaxKind;

        let tree = model.flow_tree()?;
        let at = expr.get_position();
        // Some loop bodies are not linked to a CFG loop label. A lexical loop
        // still permits a later assignment to run before the next read.
        let in_loop = expr
            .syntax()
            .ancestors()
            .map(|node| LuaSyntaxKind::from(node.kind()))
            .take_while(|kind| *kind != LuaSyntaxKind::ClosureExpr)
            .any(|kind| {
                matches!(
                    kind,
                    LuaSyntaxKind::WhileStat
                        | LuaSyntaxKind::RepeatStat
                        | LuaSyntaxKind::ForStat
                        | LuaSyntaxKind::ForRangeStat
                )
            });
        Some(Self {
            at,
            closure: LuaClosureId::from_node(expr.syntax()),
            all_writes: in_loop || tree.is_loop_reachable(tree.get_flow_id_at(at)?),
        })
    }
}

fn local_alias_path(
    model: &SemanticModel,
    expr: &LuaExpr,
    context: AliasContext,
) -> Option<((SemanticId, Vec<LuaMemberKey>), Vec<AliasCapture>)> {
    let (mut decl, mut keys) = index_access_path(model, expr)?;
    let facts = model.file_facts()?;
    let flow = model.flow_tree()?;
    let root = model.syntax_tree()?.get_red_root();
    let mut all_writes = context.all_writes;
    let mut visited = HashSet::new();
    let mut captures = Vec::new();
    while visited.insert(decl.clone()) {
        let info = facts.decl_by_id(&decl)?;
        if let Some(owner) = info
            .owner_syntax
            .and_then(|syntax| syntax.to_node_from_root(&root))
        {
            all_writes |= LuaClosureId::from_node(&owner) != context.closure;
        }
        if !matches!(
            info.kind,
            DeclKind::Local { is_iter: false, .. } | DeclKind::Param
        ) || flow.latest_decl_assignment(&decl, context.at).is_some()
            || (all_writes && flow.has_decl_assignment(&decl))
            || info.multi_return_index.is_some_and(|index| index > 0)
        {
            return None;
        }
        let Some(syntax) = info.value_expr_syntax else {
            break;
        };
        let initializer = LuaExpr::cast(syntax.to_node_from_root(&root)?)?;
        let initializer_closure = LuaClosureId::from_node(initializer.syntax());
        all_writes |= initializer_closure != context.closure;
        if all_writes && flow.has_decl_assignment(&decl) {
            return None;
        }
        let Some((owner, mut prefix)) = index_access_path(model, &initializer) else {
            break;
        };
        if prefix.iter().any(LuaMemberKey::is_none) {
            return None;
        }
        if !prefix.is_empty() {
            captures.push((
                keys.len(),
                initializer.get_range().end(),
                initializer_closure,
            ));
        }
        prefix.extend(keys);
        keys = prefix;
        decl = owner;
    }
    Some(((decl, keys), captures))
}

/// `---@cast` path operation: widen / remove / replace.
#[derive(Clone)]
enum CastOp {
    Add(LuaType),
    Remove(LuaType),
    Replace(LuaType),
}

/// Guards and cast operations collected along the backtracking path.
#[derive(Clone, Default)]
struct PathState {
    /// Most recent guard first.
    narrowings: Vec<Narrowing>,
    /// Most recent cast operation first.
    casts: Vec<CastOp>,
    /// A member write's target: guards on the way are not collected.
    ignore_guards: bool,
}

/// Checks from an antecedent toward the declaration whether a narrowing node already exists.
/// Used for `self` return_cast: only allow it if the receiver was first narrowed by another condition/`@cast`.
/// Uses an explicit work stack; Multiple requires all branches to satisfy the condition.
fn antecedent_has_narrowing(tree: &FlowTree, start: Option<FlowAntecedent>) -> bool {
    let mut stack: Vec<(Option<FlowAntecedent>, HashSet<FlowId>)> = vec![(start, HashSet::new())];
    while let Some((antecedent, mut visited)) = stack.pop() {
        match antecedent {
            None => return false,
            Some(FlowAntecedent::Single(flow_id)) => {
                if !visited.insert(flow_id) {
                    return false;
                }
                let Some(node) = tree.get_flow_node(flow_id) else {
                    return false;
                };
                match &node.kind {
                    FlowNodeKind::TrueCondition(_)
                    | FlowNodeKind::FalseCondition(_)
                    | FlowNodeKind::TagCast(_)
                    | FlowNodeKind::AsCast(_) => {
                        // This path already hit a narrowing/cast, so the condition is satisfied.
                    }
                    FlowNodeKind::DeclPosition(_)
                    | FlowNodeKind::Start
                    | FlowNodeKind::Unreachable => return false,
                    _ => {
                        if let Some(next) = node.antecedent.clone() {
                            stack.push((Some(next), visited));
                        } else {
                            return false;
                        }
                    }
                }
            }
            Some(FlowAntecedent::Multiple(multi_id)) => {
                let Some(branches) = tree.get_multi_antecedents(multi_id) else {
                    return false;
                };
                for branch in branches {
                    stack.push((Some(FlowAntecedent::Single(*branch)), HashSet::new()));
                }
            }
        }
    }
    true
}

/// Declaration assignment frame on the explicit stack: continue backtracking the antecedent first to get the "pre-assignment type", then compute the assignment result.
struct DeclAssignmentFrame {
    /// Current assignment flow node id.
    flow_id: FlowId,
    assign_pos: TextSize,
    value_syntax: emmylua_parser::LuaSyntaxId,
    /// Path state after the assignment (closer to the query on the backtracking path).
    assign_path: PathState,
    base_before: LuaType,
}

/// Deferred flow effects and cache writes, applied while unwinding the trace.
enum DeclTraceFrame {
    Assignment(DeclAssignmentFrame),
    /// Evaluate the common predecessor before expanding a loop-free join.
    Branch(FlowAntecedent),
    /// Filter original signatures before saving the result for this node.
    FilterSignatures(Vec<CastOp>),
    Memo {
        key: cache::TraceStateKey,
        revision: u64,
    },
}

/// A write changes the value, but a valid integer still belongs to the declared
/// flag enum. Leave invalid values intact so diagnostics can report their bits.
fn assigned_flag_type(model: &SemanticModel, value: LuaType, declared: &LuaType) -> LuaType {
    if value.as_integer_const().is_none() && !matches!(value, LuaType::Union(_)) {
        return value;
    }
    let Some(flags) = model.display_flag_enum(declared) else {
        return value;
    };
    let tag = |ty: LuaType| match ty.as_integer_const() {
        Some(n) if flags.contains(n) => LuaType::FlagConst(flags.id.clone(), n),
        _ => ty,
    };
    match value {
        LuaType::Union(union) => LuaType::union(union.iter().cloned().map(tag)),
        ty => tag(ty),
    }
}

/// Evaluate one assignment after its predecessor type is known. Both linear
/// frames and assignments at joins use the same coercion and reachability rules.
fn apply_decl_assignment(
    model: &SemanticModel,
    decl: &SemanticId,
    tree: &FlowTree,
    frame: DeclAssignmentFrame,
    narrowed_before: LuaType,
    mode: TraceMode,
) -> ControlFlow<LuaType, LuaType> {
    let value_ty = assigned_value_type(
        model,
        tree,
        decl,
        frame.flow_id,
        frame.assign_pos,
        frame.value_syntax,
        &narrowed_before,
    );
    let value_ty = coerce_table_assign_to_narrowed(
        model,
        decl,
        value_ty,
        &narrowed_before,
        &frame.base_before,
    );
    let value_ty =
        if value_ty.is_unknown() && !matches!(narrowed_before, LuaType::Unknown | LuaType::Any) {
            widen_const_type(narrowed_before.clone())
        } else {
            value_ty
        };
    let value_ty = assigned_flag_type(model, value_ty, &frame.base_before);
    let assign_result = finalize(model, value_ty, &frame.assign_path);
    // When branch-merge backtracking reaches an assignment node, the assignment may itself be in an unreachable branch
    // (e.g. `if always_false() then x = 1 end`). In that case the assignment does not participate in merging;
    // but the "assignable" fact about the variable should still be kept, so widen the previous literal to its base type,
    // avoiding retaining a precise literal that only belongs to the discarded branch after the merge.
    if mode == TraceMode::MergeBranch
        && !assignment_antecedent_reachable(model, tree, frame.flow_id)
    {
        if narrowed_before.is_never() {
            return ControlFlow::Break(LuaType::Never);
        }
        ControlFlow::Continue(widen_const_type(narrowed_before))
    } else {
        ControlFlow::Continue(assign_result)
    }
}

/// Apply deferred flow effects before saving each node's result.
fn finish_decl_frames(
    model: &SemanticModel,
    decl: &SemanticId,
    tree: &FlowTree,
    mut result: Option<LuaType>,
    mut frames: Vec<DeclTraceFrame>,
    purpose: &DeclTracePurpose,
    mode: TraceMode,
    walk_depth: usize,
) -> Option<LuaType> {
    while let Some(frame) = frames.pop() {
        match frame {
            DeclTraceFrame::Branch(antecedent) => {
                result = walk_decl(
                    model,
                    decl,
                    tree,
                    Some(&antecedent),
                    purpose,
                    TraceMode::MergeBranch,
                    &mut HashSet::new(),
                    &mut PathState::default(),
                    walk_depth,
                );
            }
            DeclTraceFrame::FilterSignatures(casts) => {
                if let Some(ty) = &mut result {
                    for op in casts.iter().rev() {
                        if ty.is_never() {
                            break;
                        }
                        match op {
                            CastOp::Replace(_) => *ty = LuaType::Unknown,
                            CastOp::Remove(removed) => *ty = remove_type(ty.clone(), removed),
                            CastOp::Add(_) => {}
                        }
                    }
                }
            }
            DeclTraceFrame::Memo { key, revision } => {
                let mut cache = model.cache.borrow_mut();
                let entry = cache::CacheEntry::finish(result.clone(), cache.is_complete(revision));
                cache.trace_state.insert(key, entry);
            }
            DeclTraceFrame::Assignment(frame) => {
                let narrowed_before = result.take()?;
                match apply_decl_assignment(model, decl, tree, frame, narrowed_before, mode) {
                    ControlFlow::Break(ty) => return Some(ty),
                    ControlFlow::Continue(ty) => result = Some(ty),
                }
            }
        }
    }
    result
}

fn decl_trace_key(
    model: &SemanticModel,
    decl: &SemanticId,
    flow: FlowId,
    purpose: &DeclTracePurpose,
    mode: TraceMode,
    path: &PathState,
) -> cache::TraceStateKey {
    let correlations = path
        .narrowings
        .iter()
        .find_map(|narrowing| {
            if let Narrowing::Correlated(constraints) = narrowing {
                Some(constraints.clone())
            } else {
                None
            }
        })
        .unwrap_or_default();
    cache::TraceStateKey {
        file_id: model.file_id(),
        subject: cache::TraceSubject::Decl {
            decl: decl.clone(),
            purpose: purpose.clone(),
            merge_branch: mode == TraceMode::MergeBranch,
            correlations,
        },
        flow_id: flow.0,
    }
}

fn decl_trace_base(
    model: &SemanticModel,
    decl: &SemanticId,
    purpose: &DeclTracePurpose,
    path: &PathState,
) -> Option<LuaType> {
    match purpose {
        DeclTracePurpose::ReadValue | DeclTracePurpose::AssignTarget(None) => {
            model.type_of_decl(decl).map(|ty| finalize(model, ty, path))
        }
        DeclTracePurpose::ReadContract(contract)
        | DeclTracePurpose::AssignTarget(Some(contract)) => {
            Some(finalize(model, contract.clone(), path))
        }
        DeclTracePurpose::OriginalSignatures(seed) => Some(LuaType::from_vec(
            seed.signatures
                .iter()
                .cloned()
                .map(|fun| LuaType::DocFunction(Rc::new(fun)))
                .collect(),
        )),
    }
}

/// Backtrack along the CFG for a declaration value, assignment target, or original signatures.
fn trace_decl(
    model: &SemanticModel,
    decl: &SemanticId,
    tree: &FlowTree,
    flow_id: FlowId,
    purpose: &DeclTracePurpose,
    mode: TraceMode,
    visited: &mut HashSet<FlowId>,
    path: &mut PathState,
    walk_depth: usize,
) -> Option<LuaType> {
    // Only nodes on a cycle depend on the visited path. Cache the other states
    // so repeated branches do not walk the same history exponentially often.
    if tree.is_in_cycle(flow_id) {
        return trace_decl_uncached(
            model, decl, tree, flow_id, purpose, mode, visited, path, walk_depth,
        );
    }
    // Ordinary guards apply to the cached value. Correlations must pass through
    // assignments, which can invalidate them, so retain them in the cache key.
    if path
        .narrowings
        .iter()
        .any(|narrowing| !matches!(narrowing, Narrowing::Correlated(_)))
        || !path.casts.is_empty()
    {
        let mut correlated_path = path.clone();
        correlated_path
            .narrowings
            .retain(|narrowing| matches!(narrowing, Narrowing::Correlated(_)));
        correlated_path.casts.clear();
        let state = trace_decl(
            model,
            decl,
            tree,
            flow_id,
            purpose,
            mode,
            visited,
            &mut correlated_path,
            walk_depth,
        )?;
        return Some(finalize(model, state, &path.for_origin(None)));
    }
    let key = decl_trace_key(model, decl, flow_id, purpose, mode, path);
    {
        let cache = model.cache.borrow();
        if let Some(entry) = cache.trace_state.get(&key) {
            return entry.get(&cache).cloned().flatten();
        }
    }
    let _query = cache::QueryCacheScope::new(&model.cache);
    model
        .cache
        .borrow_mut()
        .trace_state
        .insert(key.clone(), cache::CacheEntry::InProgress);
    let revision = model.cache.borrow().revision();
    let result = trace_decl_uncached(
        model, decl, tree, flow_id, purpose, mode, visited, path, walk_depth,
    );
    let mut cache = model.cache.borrow_mut();
    let entry = cache::CacheEntry::finish(result.clone(), cache.is_complete(revision));
    cache.trace_state.insert(key, entry);
    result
}

fn trace_decl_uncached(
    model: &SemanticModel,
    decl: &SemanticId,
    tree: &FlowTree,
    flow_id: FlowId,
    purpose: &DeclTracePurpose,
    mut mode: TraceMode,
    visited: &mut HashSet<FlowId>,
    path: &mut PathState,
    walk_depth: usize,
) -> Option<LuaType> {
    #[cfg(test)]
    flow_metrics::record_trace_decl_entry();
    let root_mode = mode;
    let mut current = flow_id;
    let mut frames = Vec::new();
    // Set when the walk skipped a merge whose branches leave `decl` alone (below), and
    // consumed on the very next iteration, where the walk lands on the merge's predecessor.
    let mut just_skipped_merge = false;
    let result = 'trace: loop {
        // A value read that lands here after skipping a merge, or that reaches a write of
        // `decl`, uses and fills the memo, as `trace_decl` does at its start: the memo holds
        // the state for an empty incoming path, and the guards collected so far narrow it.
        // Without this, each read of a long chain of such merges or writes walks back
        // through all of them. At a write, the memo frame sits under the write's own frame,
        // so it saves the state after the write.
        let landed = std::mem::take(&mut just_skipped_merge);
        if matches!(purpose, DeclTracePurpose::ReadValue)
            && (landed
                || tree.get_flow_effects(current).iter().any(
                    |effect| matches!(effect, FlowEffect::AssignDecl { decl: d, .. } if d == decl),
                ))
            && mode == root_mode
            && current != flow_id
            && !tree.is_in_cycle(current)
            && !path
                .narrowings
                .iter()
                .any(|narrowing| matches!(narrowing, Narrowing::Correlated { .. }))
        {
            let key = decl_trace_key(model, decl, current, purpose, mode, path);
            // An entry still in progress belongs to an outer query: walk on, and leave it alone.
            let (memo, absent) = {
                let cache = model.cache.borrow();
                match cache.trace_state.get(&key) {
                    None => (None, true),
                    Some(cache::CacheEntry::InProgress) => (None, false),
                    Some(entry) => (entry.get(&cache).cloned(), false),
                }
            };
            if let Some(state) = memo {
                break 'trace state.map(|state| finalize(model, state, path));
            }
            // Only an empty path may fill it: entries hold the empty-path state, as in
            // `trace_decl`, and `finalize` applies the path's guards and casts on lookup.
            if absent && path.narrowings.is_empty() && path.casts.is_empty() {
                frames.push(DeclTraceFrame::Memo {
                    key,
                    revision: model.cache.borrow().revision(),
                });
            }
        }
        // trace_decl owns the starting node's cache entry. Save intermediate
        // nodes here; casts use separate frames even when caching is disabled.
        if matches!(purpose, DeclTracePurpose::OriginalSignatures(_))
            && current != flow_id
            && !tree.is_in_cycle(current)
        {
            let key = decl_trace_key(model, decl, current, purpose, mode, path);
            {
                let cache = model.cache.borrow();
                if let Some(entry) = cache.trace_state.get(&key) {
                    let result = entry.get(&cache).cloned().flatten();
                    drop(cache);
                    break 'trace result;
                }
            }
            frames.push(DeclTraceFrame::Memo {
                key,
                revision: model.cache.borrow().revision(),
            });
        }
        #[cfg(test)]
        flow_metrics::record_trace_step();
        if !visited.insert(current) {
            break 'trace None;
        }
        let Some(node) = tree.get_flow_node(current) else {
            break 'trace None;
        };
        if let DeclTracePurpose::ReadContract(contract) = purpose
            && let Some(assignment) = node.kind.assignment_syntax()
            && tree.get_flow_effects(current).iter().any(|effect| {
                matches!(effect, FlowEffect::AssignDecl { decl: assigned, value_syntax }
                    if assigned == decl && !is_decl_self_assignment(model, decl, *value_syntax))
            })
        {
            // A write invalidates earlier guards. Keep the declared contract and
            // casts, then apply only the guards collected after this write.
            if mode == TraceMode::MergeBranch
                && !assignment_antecedent_reachable(model, tree, current)
            {
                break 'trace Some(LuaType::Never);
            }
            let base = type_of_decl_assign_contract_at(
                model,
                decl,
                assignment.get_range().start(),
                Some(contract.clone()),
            );
            let reference = tree
                .get_decl_multi_return_ref_on_flow(decl, assignment.get_range().start(), current)
                .and_then(|at| at.reference.as_ref());
            break 'trace Some(finalize(model, base, &path.for_origin(reference)));
        }
        if let DeclTracePurpose::OriginalSignatures(seed) = purpose {
            for effect in tree.get_flow_effects(current) {
                if let FlowEffect::AssignDecl {
                    decl: assigned,
                    value_syntax,
                } = effect
                    && assigned == decl
                {
                    if *value_syntax == seed.closure {
                        break 'trace decl_trace_base(model, decl, purpose, path);
                    }
                    if !is_decl_self_assignment(model, decl, *value_syntax) {
                        break 'trace Some(LuaType::Unknown);
                    }
                }
            }
        }
        match &node.kind {
            FlowNodeKind::Assignment(assign_ptr) => {
                // Value reads apply assignment effects; assignment targets ignore them.
                if matches!(purpose, DeclTracePurpose::ReadValue) {
                    let assign_pos = assign_ptr.get_syntax_id().get_range().start();
                    for effect in tree.get_flow_effects(current) {
                        if let FlowEffect::AssignDecl {
                            decl: assigned_decl,
                            value_syntax,
                        } = effect
                            && assigned_decl == decl
                        {
                            // Assignment hit: the assignment becomes the new base value, but guards after it (closer to the query on the backtrack path) are kept.
                            // A return-row guard applies only to the call that produced this value.
                            let reference = tree
                                .get_decl_multi_return_ref_on_flow(decl, assign_pos, current)
                                .and_then(|at| at.reference.as_ref());
                            let assign_path = path.for_origin(reference);
                            let base_before = model.type_of_decl(decl).unwrap_or(LuaType::Unknown);
                            let frame = DeclAssignmentFrame {
                                flow_id: current,
                                assign_pos,
                                value_syntax: *value_syntax,
                                assign_path,
                                base_before,
                            };
                            // Defer linear assignments on the explicit stack.
                            if let Some(FlowAntecedent::Single(next)) = node.antecedent.as_ref() {
                                frames.push(DeclTraceFrame::Assignment(frame));
                                *path = PathState::default();
                                // The assignment's "before state" is always backtracked in Point mode; MergeBranch semantics only affect
                                // the merge result when expanding assignment frames.
                                mode = TraceMode::Point;
                                current = *next;
                                continue;
                            }
                            // Multiple/None predecessor: keep the old recursive walk implementation (branch-merge paths are already expanded per branch).
                            let mut before_visited = visited.clone();
                            let mut before_path = PathState::default();
                            let narrowed_before = walk_decl(
                                model,
                                decl,
                                tree,
                                node.antecedent.as_ref(),
                                &DeclTracePurpose::ReadValue,
                                TraceMode::Point,
                                &mut before_visited,
                                &mut before_path,
                                walk_depth,
                            )
                            .unwrap_or_else(|| finalize(model, frame.base_before.clone(), path));
                            let (ControlFlow::Break(result) | ControlFlow::Continue(result)) =
                                apply_decl_assignment(
                                    model,
                                    decl,
                                    tree,
                                    frame,
                                    narrowed_before,
                                    mode,
                                );
                            // This terminal assignment already supplies the query result.
                            frames.clear();
                            break 'trace Some(result);
                        }
                    }
                }
            }
            FlowNodeKind::CallExprStat(call_stat_ptr) => {
                if match purpose {
                    DeclTracePurpose::ReadValue
                    | DeclTracePurpose::ReadContract(_)
                    | DeclTracePurpose::AssignTarget(_) => {
                        mode == TraceMode::MergeBranch
                            && call_stat_returns_never(model, call_stat_ptr)
                    }
                    DeclTracePurpose::OriginalSignatures(_) => {
                        unchanged_call_returns_never(model, tree, call_stat_ptr)
                    }
                } {
                    if !matches!(purpose, DeclTracePurpose::OriginalSignatures(_)) {
                        frames.clear();
                    }
                    break 'trace Some(LuaType::Never);
                }
            }
            FlowNodeKind::DeclPosition(pos) => {
                // Target decl's declaration statement position → initial type; if assignment frames were pushed, expand them in order.
                if let Some(facts) = model.file_facts()
                    && let Some(d) = facts.decl_by_id(decl)
                    && d.owner_syntax.map(|s| s.get_range().start()) == Some(*pos)
                {
                    let reference = tree
                        .get_decl_multi_return_ref_on_flow(decl, *pos, current)
                        .and_then(|at| at.reference.as_ref());
                    let initial_path = path.for_origin(reference);
                    break 'trace Some(
                        decl_trace_base(model, decl, purpose, &initial_path)
                            .unwrap_or(LuaType::Unknown),
                    );
                }
            }
            FlowNodeKind::TrueCondition(cond_ptr) | FlowNodeKind::FalseCondition(cond_ptr) => {
                let truthy = matches!(node.kind, FlowNodeKind::TrueCondition(_));
                if let Some(cond) = flow_condition_expr(model, cond_ptr)
                    && match purpose {
                        DeclTracePurpose::ReadValue
                        | DeclTracePurpose::ReadContract(_)
                        | DeclTracePurpose::AssignTarget(_) => {
                            mode == TraceMode::MergeBranch
                                && condition_branch_unreachable(model, &cond, truthy)
                        }
                        DeclTracePurpose::OriginalSignatures(_) => {
                            original_condition_unreachable(model, tree, cond, truthy)
                        }
                    }
                {
                    if !matches!(purpose, DeclTracePurpose::OriginalSignatures(_)) {
                        frames.clear();
                    }
                    break 'trace Some(LuaType::Never);
                }
                let narrow = if truthy {
                    narrow_condition
                } else {
                    narrow_condition_false
                };
                if matches!(
                    purpose,
                    DeclTracePurpose::ReadValue | DeclTracePurpose::ReadContract(_)
                ) && let Some(narrowing) = narrow(
                    model,
                    tree,
                    decl,
                    cond_ptr,
                    current,
                    antecedent_has_narrowing(tree, node.antecedent.clone()),
                ) {
                    path.push_narrowing(narrowing);
                }
            }
            FlowNodeKind::TagCast(cast_ptr) => match purpose {
                DeclTracePurpose::ReadValue
                | DeclTracePurpose::ReadContract(_)
                | DeclTracePurpose::AssignTarget(_) => {
                    collect_decl_cast(model, decl, cast_ptr, path)
                }
                DeclTracePurpose::OriginalSignatures(_) => {
                    let mut transfer = PathState::default();
                    collect_decl_cast(model, decl, cast_ptr, &mut transfer);
                    if !transfer.casts.is_empty() {
                        frames.push(DeclTraceFrame::FilterSignatures(transfer.casts));
                    }
                }
            },
            // Backtracked to the start (e.g. function parameters with no DeclPosition node): use the declaration type as the base and apply path guards/casts.
            FlowNodeKind::Start | FlowNodeKind::Unreachable => {
                if matches!(node.kind, FlowNodeKind::Unreachable)
                    && (mode == TraceMode::MergeBranch
                        || matches!(purpose, DeclTracePurpose::OriginalSignatures(_)))
                {
                    if !matches!(purpose, DeclTracePurpose::OriginalSignatures(_)) {
                        frames.clear();
                    }
                    break 'trace Some(LuaType::Never);
                } else {
                    let base =
                        decl_trace_base(model, decl, purpose, path).unwrap_or(LuaType::Unknown);
                    break 'trace Some(base);
                }
            }
            _ => {}
        }

        match &node.antecedent {
            None => {
                let base = decl_trace_base(model, decl, purpose, path).unwrap_or(LuaType::Unknown);
                break 'trace Some(base);
            }
            Some(FlowAntecedent::Single(next)) => {
                current = *next;
                continue;
            }
            Some(FlowAntecedent::Multiple(multi_id)) => {
                // If all branches before the merge point are pure linear fragments, jump directly to the common predecessor and continue backtracking,
                // avoiding recursive per-branch expansion across many consecutive if/conditions.
                if let Some(branches) = tree.get_multi_antecedents(*multi_id)
                    && let Some(common) = local_merge_common(tree, branches)
                {
                    if branches.iter().all(|branch| {
                        decl_branch_is_pure(model, tree, decl, purpose, *branch, common)
                    }) {
                        current = common;
                        just_skipped_merge = true;
                        continue;
                    }
                    if matches!(purpose, DeclTracePurpose::OriginalSignatures(_))
                        && !tree.is_in_cycle(current)
                    {
                        // Cache the shared history first. Branch expansion on
                        // unwind then stops there instead of nesting each join.
                        frames.push(DeclTraceFrame::Branch(FlowAntecedent::Multiple(*multi_id)));
                        current = common;
                        mode = TraceMode::MergeBranch;
                        continue;
                    }
                }
                if frames.is_empty() || matches!(purpose, DeclTracePurpose::OriginalSignatures(_)) {
                    break 'trace walk_decl(
                        model,
                        decl,
                        tree,
                        node.antecedent.as_ref(),
                        purpose,
                        mode,
                        visited,
                        path,
                        walk_depth,
                    );
                }
                // When there are already assignment frames on the explicit stack, first use walk_decl to compute the merged "pre-assignment state",
                // then let finish_decl_frames expand those frames.
                let before = walk_decl(
                    model,
                    decl,
                    tree,
                    node.antecedent.as_ref(),
                    purpose,
                    mode,
                    visited,
                    path,
                    walk_depth,
                )
                .unwrap_or_else(|| {
                    finalize(
                        model,
                        model.type_of_decl(decl).unwrap_or(LuaType::Unknown),
                        path,
                    )
                });
                break 'trace Some(before);
            }
        }
    };
    finish_decl_frames(
        model, decl, tree, result, frames, purpose, root_mode, walk_depth,
    )
}

/// The `---@type` annotation type on a member declaration/assignment statement (used for assignment fallback).
fn member_annotation_type(model: &SemanticModel, member: &SemanticId) -> Option<LuaType> {
    let member_file = match member {
        SemanticId::Member(key) => key.file_id,
        _ => model.file_id(),
    };
    let facts = model.file_facts_of(member_file)?;
    let member_def = facts.member_by_id(member)?;
    let syntax = member_def.doc_type_syntax?;
    Some(model.doc_type_lua_in(member_file, syntax, &[]))
}

/// Backtrack along the CFG for the member's most recent assignment type.
fn trace_member(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    tree: &FlowTree,
    flow_id: FlowId,
    visited: &mut HashSet<FlowId>,
    path: &mut PathState,
    walk_depth: usize,
) -> MemberTrace {
    if tree.is_in_cycle(flow_id)
        || path
            .narrowings
            .iter()
            .any(|narrowing| matches!(narrowing, Narrowing::Correlated(_)))
    {
        return trace_member_uncached(
            model, member, access, tree, flow_id, visited, path, walk_depth,
        );
    }
    // The memo holds the state for an empty path, and what the path collected applies to
    // that state. Walking on with it visits both sides of every earlier guard on this
    // member, 2^n routes.
    if !path.narrowings.is_empty() || !path.casts.is_empty() {
        let state = trace_member(
            model,
            member,
            access,
            tree,
            flow_id,
            visited,
            &mut PathState {
                ignore_guards: path.ignore_guards,
                ..PathState::default()
            },
            walk_depth,
        )?;
        return Ok(state.map(|ty| finalize(model, ty, path)));
    }
    let key = cache::TraceStateKey {
        file_id: model.file_id(),
        subject: cache::TraceSubject::Member {
            member: member.clone(),
            access: access.map(|access| access.get_syntax_id()),
            ignore_guards: path.ignore_guards,
        },
        flow_id: flow_id.0,
    };
    {
        let cache = model.cache.borrow();
        if let Some(entry) = cache.trace_state.get(&key) {
            return Ok(entry.get(&cache).cloned().flatten());
        }
    }
    let _query = cache::QueryCacheScope::new(&model.cache);
    model
        .cache
        .borrow_mut()
        .trace_state
        .insert(key.clone(), cache::CacheEntry::InProgress);
    let revision = model.cache.borrow().revision();
    let result = trace_member_uncached(
        model, member, access, tree, flow_id, visited, path, walk_depth,
    );
    let mut cache = model.cache.borrow_mut();
    match &result {
        Ok(ty) => {
            let entry = cache::CacheEntry::finish(ty.clone(), cache.is_complete(revision));
            cache.trace_state.insert(key, entry);
        }
        Err(_) => {
            // This is a suspended trace, not a recursive read of its own result.
            cache.trace_state.remove(&key);
        }
    }
    result
}

fn member_assignment_value(
    model: &SemanticModel,
    syntax: emmylua_parser::LuaSyntaxId,
) -> Result<LuaType, DeferredMemberRead> {
    Ok(field_rhs_flow_type(model, syntax)?
        .unwrap_or_else(|| type_of_expr_with_cast(model, syntax, AsOnly)))
}

fn field_rhs_flow_type(model: &SemanticModel, syntax: emmylua_parser::LuaSyntaxId) -> MemberTrace {
    // Evaluate field reads and their operators at the RHS position.
    if matches!(
        syntax.get_kind(),
        LuaSyntaxKind::IndexExpr
            | LuaSyntaxKind::ParenExpr
            | LuaSyntaxKind::BinaryExpr
            | LuaSyntaxKind::UnaryExpr
    ) {
        if let Some(ty) = model.cached_member_rhs_type(syntax) {
            return Ok(Some(ty));
        }
        if let Some(expr) = model
            .syntax_tree()
            .and_then(|tree| syntax.to_node_from_root(&tree.get_red_root()))
            .and_then(LuaExpr::cast)
            && rhs_reads_field(expr.clone())
        {
            return Err(DeferredMemberRead(expr));
        }
    }
    Ok(None)
}

fn rhs_reads_field(expr: LuaExpr) -> bool {
    let mut operands = vec![expr];
    while let Some(operand) = operands.pop() {
        match operand {
            LuaExpr::IndexExpr(_) => return true,
            LuaExpr::ParenExpr(paren) => operands.extend(paren.get_expr()),
            LuaExpr::UnaryExpr(unary) => operands.extend(unary.get_expr()),
            LuaExpr::BinaryExpr(binary) => {
                if let Some((left, right)) = binary.get_exprs() {
                    operands.push(right);
                    operands.push(left);
                }
            }
            _ => {}
        }
    }
    false
}

// Keep assignment evaluation out of the recursive branch walk's stack frame.
fn trace_member_assignment(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    tree: &FlowTree,
    node: &FlowNode,
    path: &PathState,
) -> Result<ControlFlow<Option<LuaType>>, DeferredMemberRead> {
    let effects = tree.get_flow_effects(node.id);
    // Field targets in this statement still refer to the old receiver.
    if let Some(ty) = member_type_after_receiver_assignment(model, access, tree, node.id, effects)?
    {
        return Ok(ControlFlow::Break(Some(finalize(model, ty, path))));
    }
    for effect in effects {
        if let FlowEffect::AssignMember {
            member: assigned_member,
            value_syntax,
            result_slot,
            ..
        } = effect
        {
            match member_write_match(model, tree, node.id, member, access, Some(assigned_member)) {
                MemberWrite::Unrelated => continue,
                MemberWrite::Invalidates => {
                    // Replacing an owner or writing through a dynamic key removes
                    // earlier guards, but preserves guards after this assignment.
                    return Ok(ControlFlow::Break(
                        flow_member_value_type(model, member).map(|ty| finalize(model, ty, path)),
                    ));
                }
                MemberWrite::Exact => {}
            }
            // The write replaces earlier guards, but guards collected between the query
            // and this assignment are later than the write and still narrow its value.
            let mut value_ty = member_assignment_value(model, *value_syntax)?
                .get_result_slot_type(*result_slot)
                .unwrap_or(LuaType::Nil);
            if let Some(annotation) = member_annotation_type(model, member) {
                if model.type_check(&value_ty, &annotation) {
                    value_ty = widen_const_type(value_ty);
                } else {
                    value_ty = annotation;
                }
            }
            return Ok(ControlFlow::Break(Some(finalize(model, value_ty, path))));
        }
    }
    // A dynamic-key write can lack a member ID and still replace
    // the guarded value or one of its owners.
    if member_write_match(model, tree, node.id, member, access, None) == MemberWrite::Invalidates {
        return Ok(ControlFlow::Break(
            flow_member_value_type(model, member).map(|ty| finalize(model, ty, path)),
        ));
    }
    Ok(ControlFlow::Continue(()))
}

fn trace_member_uncached(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    tree: &FlowTree,
    flow_id: FlowId,
    visited: &mut HashSet<FlowId>,
    path: &mut PathState,
    walk_depth: usize,
) -> MemberTrace {
    let mut current = flow_id;
    loop {
        #[cfg(test)]
        flow_metrics::record_trace_step();
        if !visited.insert(current) {
            return Ok(None);
        }
        let Some(node) = tree.get_flow_node(current) else {
            return Ok(None);
        };
        match &node.kind {
            FlowNodeKind::Assignment(_) => {
                if let ControlFlow::Break(ty) =
                    trace_member_assignment(model, member, access, tree, node, path)?
                {
                    return Ok(ty);
                }
            }
            FlowNodeKind::TagCast(cast_ptr) => {
                collect_member_cast(model, member, access, cast_ptr, path);
            }
            FlowNodeKind::TrueCondition(cond_ptr) => {
                if !path.ignore_guards
                    && let Some(narrowing) =
                        narrow_member_condition(model, member, access, cond_ptr, true)
                {
                    path.push_narrowing(narrowing);
                }
            }
            FlowNodeKind::FalseCondition(cond_ptr) => {
                if !path.ignore_guards
                    && let Some(narrowing) =
                        narrow_member_condition(model, member, access, cond_ptr, false)
                {
                    path.push_narrowing(narrowing);
                }
            }
            FlowNodeKind::Start | FlowNodeKind::Unreachable => {
                return Ok(
                    flow_member_value_type(model, member).map(|ty| finalize(model, ty, path))
                );
            }
            _ => {}
        }

        match &node.antecedent {
            None => {
                return Ok(
                    flow_member_value_type(model, member).map(|ty| finalize(model, ty, path))
                );
            }
            Some(FlowAntecedent::Single(next)) => {
                current = *next;
                continue;
            }
            Some(FlowAntecedent::Multiple(multi_id)) => {
                // Consistent with `walk_member`'s branch optimization: when all branches are pure linear fragments for the current member,
                // jump directly to the common predecessor and continue backtracking, avoiding equal-depth recursion from consecutive ifs.
                if let Some(branches) = tree.get_multi_antecedents(*multi_id)
                    && let Some(common) = local_merge_common(tree, branches)
                    && branches.iter().all(|branch| {
                        member_branch_is_pure(model, tree, member, access, *branch, common)
                    })
                {
                    current = common;
                    continue;
                }
                return walk_member(
                    model,
                    member,
                    access,
                    tree,
                    node.antecedent.as_ref(),
                    visited,
                    path,
                    walk_depth,
                );
            }
        }
    }
}

/// Narrowing kinds.
#[derive(Clone, Debug)]
enum Narrowing {
    /// A type guard supplies the replacement type directly.
    Replace(LuaType),
    /// A literal equality must also be possible for the current flag mask.
    EqualLiteral(LuaType),
    /// Removal: remove the specified component from the base type (false branch of `== literal`).
    Remove(LuaType),
    /// Truthy check: remove false and nil.
    Truthy,
    /// Falsy check: keep only false / nil (`not x` is true).
    Falsy,
    /// Not nil: remove nil.
    NotNil,
    /// return_overload correlated narrowing: the `ok` branch narrows `result` from the same call source to the matching row.
    Correlated(Vec<cache::TraceCorrelation>),
    /// Base-type guards like `type(x) == 'table'`: filter union components by the actual primitive type.
    FilterPrimitive {
        primitive: LuaType,
        keep_matching: bool,
    },
    /// Member discriminants like `x.kind == 'A'`: filter union components by member type.
    MemberDiscriminant {
        key: LuaMemberKey,
        literal: LuaType,
        keep_matching: bool,
    },
    /// Dynamic member truthiness checks like `obj[key]`: filter union components by whether the member is truthy.
    MemberTruthy {
        key: LuaMemberKey,
        keep_matching: bool,
    },
    /// Array-length guards like `#arr == n`: narrow the array length on the path to a known upper bound.
    ArrayLen(i64),
    /// Guards like `#arr >= n` / `#arr > n`: narrow the array length on the path to a known lower bound.
    ArrayMinLen(i64),
}

/// After hitting a base type, apply the path state: first apply guard narrowing in "far → near" order,
/// then apply `---@cast +T` widening last — casts are cumulative widening on the declaration and narrowing cannot erase them.
fn finalize(model: &SemanticModel, mut base: LuaType, path: &PathState) -> LuaType {
    for narrowing in path.narrowings.iter().rev() {
        if base.is_never() {
            return base;
        }
        base = apply_narrowing(model, base, narrowing);
    }
    for cast in path.casts.iter().rev() {
        match cast {
            CastOp::Add(ty) => base = merge_types(base, ty.clone()),
            CastOp::Remove(ty) => base = remove_type(base, ty),
            CastOp::Replace(ty) => base = ty.clone(),
        }
    }
    base
}

/// Apply narrowing: replacement returns directly; removal removes components.
fn apply_narrowing(model: &SemanticModel, mut ty: LuaType, narrowing: &Narrowing) -> LuaType {
    match narrowing {
        Narrowing::EqualLiteral(literal) => {
            let Some(flags) = model.display_flag_enum(&ty) else {
                return literal.clone();
            };
            // Narrow only to a known valid value. Otherwise a bad comparison
            // could add a non-flag literal to the type when branches rejoin.
            if let Some(n) = literal.as_integer_const()
                && flags.contains(n)
            {
                LuaType::FlagConst(flags.id.clone(), n)
            } else if literal.is_nil() && model.type_check(literal, &ty) {
                LuaType::Nil
            } else {
                ty
            }
        }
        Narrowing::Replace(replacement) => replacement.clone(),
        Narrowing::Remove(removed) => {
            let out = remove_type(ty.clone(), removed);
            // `local x = 0; if x ~= 0 then`: when removing that constant from the only integer constant,
            // don't get never; instead widen x to the integer type.
            if out.is_unknown()
                && matches!(ty, LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_))
            {
                return LuaType::Integer;
            }
            out
        }
        Narrowing::FilterPrimitive {
            primitive,
            keep_matching,
        } => filter_type_by_primitive(model, ty, primitive, *keep_matching),
        Narrowing::MemberDiscriminant {
            key,
            literal,
            keep_matching,
        } => filter_type_by_member_discriminant(model, ty, key, literal, *keep_matching),
        Narrowing::MemberTruthy { key, keep_matching } => {
            filter_type_by_member_truthiness(model, ty, key, *keep_matching)
        }
        Narrowing::ArrayLen(max) => {
            if let LuaType::Array(array) = &mut ty {
                let base = array.get_base().clone();
                ty = LuaType::Array(Rc::new(LuaArrayType::new(base, LuaArrayLen::Max(*max))));
            }
            ty
        }
        Narrowing::ArrayMinLen(min) => {
            if let LuaType::Array(array) = &mut ty {
                let base = array.get_base().clone();
                ty = LuaType::Array(Rc::new(LuaArrayType::new(base, LuaArrayLen::Min(*min))));
            }
            ty
        }
        Narrowing::Truthy => remove_falsy(ty),
        Narrowing::Falsy => remove_truthy(ty),
        Narrowing::NotNil => remove_type(ty, &LuaType::Nil),
        Narrowing::Correlated(constraints) => {
            let rows: Vec<_> = constraints
                .iter()
                .flat_map(|constraint| constraint.rows.iter().map(|(_, ty)| ty.clone()))
                .collect();
            if rows.is_empty() {
                LuaType::Never
            } else {
                let matching = LuaType::from_vec(rows);
                let narrowed = narrow_intersect_types(ty.clone(), matching);
                let candidates = if constraints.len() == 1 {
                    constraints[0].candidates.clone()
                } else {
                    LuaType::from_vec(
                        constraints
                            .iter()
                            .map(|constraint| constraint.candidates.clone())
                            .collect(),
                    )
                };
                merge_types(narrowed, remove_type(ty, &candidates))
            }
        }
    }
}

fn cast_targets_decl(
    model: &SemanticModel,
    decl: &SemanticId,
    cast: &emmylua_parser::LuaDocTagCast,
) -> bool {
    matches!(cast.get_key_expr(), Some(LuaExpr::NameExpr(name))
        if model.resolve_name(name.get_position()).as_ref() == Some(decl))
}

/// Path operation of one `---@cast` operand: `T` replaces, `+T` widens, `-T` narrows,
/// and the bare `?` operand adds (`+?`) or removes (`-?`) nil.
fn cast_op_from_op_type(
    model: &SemanticModel,
    op_type: &emmylua_parser::LuaDocOpType,
) -> Option<CastOp> {
    let op = op_type.get_op().map(|op| op.get_op());
    let Some(doc_type) = op_type.get_type() else {
        if !op_type.is_nullable() {
            return None;
        }
        return match op {
            Some(BinaryOperator::OpAdd) => Some(CastOp::Add(LuaType::Nil)),
            Some(BinaryOperator::OpSub) => Some(CastOp::Remove(LuaType::Nil)),
            _ => None,
        };
    };
    let ty = if doc_type.get_text().trim() == "?" {
        LuaType::Nil
    } else {
        model.doc_type_lua(doc_type.get_syntax_id())
    };
    if matches!(ty, LuaType::Unknown) {
        return None;
    }
    match op {
        None => Some(CastOp::Replace(ty)),
        Some(BinaryOperator::OpAdd) => Some(CastOp::Add(ty)),
        Some(BinaryOperator::OpSub) => Some(CastOp::Remove(ty)),
        _ => None,
    }
}

/// Collect named casts that target this declaration.
fn collect_decl_cast(
    model: &SemanticModel,
    decl: &SemanticId,
    cast_ptr: &emmylua_parser::LuaAstPtr<emmylua_parser::LuaDocTagCast>,
    path: &mut PathState,
) {
    let Some(chunk) = model.chunk() else {
        return;
    };
    let Some(cast) = cast_ptr.to_node(&chunk) else {
        return;
    };
    if !cast_targets_decl(model, decl, &cast) {
        return;
    }
    path.casts.extend(
        cast.get_op_types()
            .filter_map(|op_type| cast_op_from_op_type(model, &op_type)),
    );
}

/// `---@cast t.x +T`: after matching the accessed member, add T to the path type.
fn collect_member_cast(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    cast_ptr: &emmylua_parser::LuaAstPtr<emmylua_parser::LuaDocTagCast>,
    path: &mut PathState,
) {
    let Some(chunk) = model.chunk() else {
        return;
    };
    let Some(cast) = cast_ptr.to_node(&chunk) else {
        return;
    };
    let Some(LuaExpr::IndexExpr(index_expr)) = cast.get_key_expr() else {
        return;
    };
    if !member_access_matches(model, member, access, &index_expr) {
        return;
    }
    path.casts.extend(
        cast.get_op_types()
            .filter_map(|op_type| cast_op_from_op_type(model, &op_type)),
    );
}

/// RHS type of an assignment: if decl is a multi-return slot on this assignment, take the matching return type by `return_index`;
/// otherwise fall back to ordinary expression inference.
fn assigned_value_type(
    model: &SemanticModel,
    tree: &FlowTree,
    decl: &SemanticId,
    flow_id: FlowId,
    assign_pos: TextSize,
    value_syntax: emmylua_parser::LuaSyntaxId,
    target_ty: &LuaType,
) -> LuaType {
    let Some(multi_ref) = tree.get_decl_multi_return_ref_on_flow(decl, assign_pos, flow_id) else {
        return assigned_value_type_with_self_widening(
            model,
            decl,
            value_syntax,
            target_ty,
            model.type_of_expr_at(value_syntax, assign_pos),
        );
    };
    let Some(reference) = &multi_ref.reference else {
        // Non-multi-return source (ordinary assignment): still use `type_of_expr_at` so inline `--[[@as T]]` applies.
        // In `x, y = 1`, y is a missing RHS slot and should get nil instead of reusing the last value.
        if let Some(assign) = flow_assign_stat(model, tree, flow_id)
            && let (vars, values) = assign.get_var_and_expr_list()
            && let Some(index) = assignment_target_index(model, &vars, decl)
            && index >= values.len()
        {
            return LuaType::Nil;
        }
        return assigned_value_type_with_self_widening(
            model,
            decl,
            value_syntax,
            target_ty,
            model.type_of_expr_at(value_syntax, assign_pos),
        );
    };
    let Some(chunk) = model.chunk() else {
        return assigned_value_type_with_self_widening(
            model,
            decl,
            value_syntax,
            target_ty,
            model.type_of_expr(value_syntax),
        );
    };
    let Some(call) = reference.call_expr.to_node(&chunk) else {
        return assigned_value_type_with_self_widening(
            model,
            decl,
            value_syntax,
            target_ty,
            model.type_of_expr(value_syntax),
        );
    };
    type_of_expr_with_cast(model, call.get_syntax_id(), AsOnly)
        .get_result_slot_type(reference.return_index)
        .unwrap_or_else(|| {
            if reference.return_index > 0 {
                // When a finite-return call is assigned to multiple variables, slots beyond the return count are nil.
                LuaType::Nil
            } else {
                assigned_value_type_with_self_widening(
                    model,
                    decl,
                    value_syntax,
                    target_ty,
                    model.type_of_expr_at(value_syntax, assign_pos),
                )
            }
        })
}

/// Self-referential arithmetic assignments (`x = x + 1` / `x = x - 1`) should keep the base type even when constant-folded:
/// in loops/runtime the value is not a fixed literal.
fn assigned_value_type_with_self_widening(
    model: &SemanticModel,
    decl: &SemanticId,
    value_syntax: emmylua_parser::LuaSyntaxId,
    target_ty: &LuaType,
    value_ty: LuaType,
) -> LuaType {
    let value_ty = widen_consts_to_target(model, value_ty, target_ty);
    if is_self_dependent_expr(model, value_syntax, decl) && is_const_like(&value_ty) {
        widen_const_type(value_ty)
    } else {
        value_ty
    }
}

fn is_self_dependent_expr(
    model: &SemanticModel,
    value_syntax: emmylua_parser::LuaSyntaxId,
    decl: &SemanticId,
) -> bool {
    let Some(tree) = model.syntax_tree() else {
        return false;
    };
    let Some(node) = value_syntax.to_node_from_root(&tree.get_red_root()) else {
        return false;
    };
    let Some(expr) = LuaExpr::cast(node) else {
        return false;
    };
    let references_decl = |expr: &LuaExpr| -> bool {
        expr.descendants::<emmylua_parser::LuaNameExpr>()
            .any(|name| model.resolve_name(name.get_position()).as_ref() == Some(decl))
    };
    match expr {
        LuaExpr::ParenExpr(paren) => paren
            .get_expr()
            .is_some_and(|inner| references_decl(&inner)),
        LuaExpr::BinaryExpr(_) | LuaExpr::UnaryExpr(_) => references_decl(&expr),
        _ => false,
    }
}

fn is_const_like(ty: &LuaType) -> bool {
    matches!(
        ty,
        LuaType::IntegerConst(_)
            | LuaType::DocIntegerConst(_)
            | LuaType::FlagConst(..)
            | LuaType::FloatConst(_)
            | LuaType::StringConst(_)
            | LuaType::DocStringConst(_)
            | LuaType::BooleanConst(_)
            | LuaType::DocBooleanConst(_)
    )
}

/// Look up a field type from a table literal (`model.member_type` does not always preserve literal fields for TableConst).
fn table_member_type(model: &SemanticModel, ty: &LuaType, key: &LuaMemberKey) -> Option<LuaType> {
    let LuaType::TableConst(table) = ty else {
        return model.member_type(ty, key);
    };
    let owner = SemanticId::member(table.file_id, table.value);
    let member_ref = model
        .members_of_owner(&owner)
        .iter()
        .find(|member| match key {
            LuaMemberKey::Name(name) => member.name.as_str() == name.as_str(),
            _ => false,
        })
        .cloned()?;
    let facts = model.file_facts_of(member_ref.file_id)?;
    let member = facts.member_by_id(&member_ref.id)?;
    let syntax = member.value_syntax?;
    // Prefer the original literal constant, avoiding `"bar"` being projected to broad `string` and losing discriminant conflict detection.
    if let Some(tree) = model.syntax_tree_of(member_ref.file_id)
        && let Some(node) = syntax.to_node_from_root(&tree.get_red_root())
        && let Some(LuaExpr::LiteralExpr(lit)) = LuaExpr::cast(node)
        && let Some(lit_ty) = literal_type(&lit)
    {
        return Some(lit_ty);
    }
    model
        .type_of_member(&member_ref.id)
        .or_else(|| Some(model.type_of_expr(syntax)))
}

/// Table-literal assignments preserve branch narrowing:
/// if `x` was narrowed to `Foo` in a branch, then `x = { kind = "foo" }` should remain `Foo`;
/// if the literal's discriminant field conflicts with `Foo` (`{ kind = "bar" }`), drop the narrowing and return to the declared union.
fn flow_assign_stat(
    model: &SemanticModel,
    tree: &FlowTree,
    flow_id: FlowId,
) -> Option<LuaAssignStat> {
    let node = tree.get_flow_node(flow_id)?;
    let FlowNodeKind::Assignment(assign_ptr) = &node.kind else {
        return None;
    };
    let chunk = model.chunk()?;
    LuaAssignStat::cast(assign_ptr.to_node(&chunk)?.syntax().clone())
}

fn assignment_target_index(
    model: &SemanticModel,
    vars: &[emmylua_parser::LuaVarExpr],
    decl: &SemanticId,
) -> Option<usize> {
    vars.iter().enumerate().find_map(|(index, var)| {
        let emmylua_parser::LuaVarExpr::NameExpr(name_expr) = var else {
            return None;
        };
        if model.resolve_name(name_expr.get_position()).as_ref() == Some(decl) {
            Some(index)
        } else {
            None
        }
    })
}

fn is_empty_table_literal(model: &SemanticModel, ty: &LuaType) -> bool {
    let LuaType::TableConst(table) = ty else {
        return false;
    };
    model
        .members_of_owner(&SemanticId::member(table.file_id, table.value))
        .is_empty()
}

fn class_has_required_named_field(model: &SemanticModel, def: &TypeDef) -> bool {
    fn collect(model: &SemanticModel, def: &TypeDef, visited: &mut Vec<SemanticId>) -> bool {
        if visited.contains(&def.id) {
            return false;
        }
        visited.push(def.id.clone());
        for member_ref in model.members_of_owner(&def.id).iter() {
            let Some(facts) = model.file_facts_of(member_ref.file_id) else {
                continue;
            };
            let Some(member) = facts.member_by_id(&member_ref.id) else {
                continue;
            };
            if member.index_key_syntax.is_none() && !member.is_nullable {
                return true;
            }
        }
        for super_def in model.base_type_defs(&def.type_decl_id()) {
            if collect(model, &super_def, visited) {
                return true;
            }
        }
        false
    }
    collect(model, def, &mut Vec::new())
}

fn empty_table_compatible_with(model: &SemanticModel, ty: &LuaType) -> bool {
    match ty {
        LuaType::Union(union) => union
            .into_vec()
            .iter()
            .all(|component| empty_table_compatible_with(model, component)),
        LuaType::Ref(id) | LuaType::Def(id) => {
            let Some(def) = model.type_def_of(id) else {
                return false;
            };
            match def.kind {
                TypeDefKind::Alias => model
                    .alias_target(&def)
                    .map(|target| empty_table_compatible_with(model, &target))
                    .unwrap_or(false),
                TypeDefKind::Class => !class_has_required_named_field(model, &def),
                TypeDefKind::Enum => false,
            }
        }
        LuaType::Object(object) => object
            .get_fields()
            .values()
            .all(|field_ty| field_ty.is_nullable()),
        LuaType::Table
        | LuaType::TableConst(_)
        | LuaType::TableGeneric(_)
        | LuaType::Array(_)
        | LuaType::Tuple(_)
        | LuaType::Generic(_) => true,
        _ => false,
    }
}

/// When an empty table literal is used as an "initialization/fallback" assignment, preserve the variable's declared table shape (e.g. `table<K,V>`)
/// rather than degrading to broad `table`. Used only when the variable is not a named class narrowing (Ref/Def), to avoid affecting
/// existing branch-narrowing preservation like `x = {}; x.kind = ...`.
fn empty_table_fallback_type(
    model: &SemanticModel,
    decl: &SemanticId,
    narrowed_before: &LuaType,
    base_before: &LuaType,
) -> Option<LuaType> {
    let mut candidates = vec![narrowed_before.clone()];
    if narrowed_before != base_before {
        candidates.push(base_before.clone());
    }
    // An unannotated local `local playerCache = archiveCache[0]` may have no declared base type in semantic;
    // in that case use the table shape inferred from the declared initializer as the empty-table fallback shape.
    if let Some(facts) = model.file_facts()
        && let Some(decl_info) = facts.decl_by_id(decl)
        && let Some(value_syntax) = decl_info.value_expr_syntax
    {
        let init_ty = model.type_of_expr(value_syntax);
        if !matches!(init_ty, LuaType::Unknown | LuaType::Any) {
            candidates.push(init_ty);
        } else if let Some(index_ty) = index_expr_type_from_initializer(model, value_syntax) {
            candidates.push(index_ty);
        }
    }
    for candidate in candidates {
        let components: Vec<LuaType> = match candidate {
            LuaType::Union(union) => union.into_vec(),
            other => vec![other],
        };
        for component in components {
            if matches!(
                component,
                LuaType::Nil | LuaType::BooleanConst(false) | LuaType::DocBooleanConst(false)
            ) {
                continue;
            }
            if empty_table_compatible_with(model, &component) {
                return Some(component);
            }
        }
    }
    None
}

/// Compute x's declared shape directly from the initializer `local x = prefix[key]`.
/// semantic's `type_of_expr` often returns Unknown for unannotated locals, but generic table indexes can still be resolved
/// through the prefix declaration type and member key.
fn index_expr_type_from_initializer(
    model: &SemanticModel,
    value_syntax: emmylua_parser::LuaSyntaxId,
) -> Option<LuaType> {
    let tree = model.syntax_tree()?;
    let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
    let LuaExpr::IndexExpr(index_expr) = LuaExpr::cast(node)? else {
        return None;
    };
    let prefix = index_expr.get_prefix_expr()?;
    let LuaExpr::NameExpr(name_expr) = prefix else {
        return None;
    };
    let prefix_decl = model.resolve_name(name_expr.get_position())?;
    let prefix_ty = model.type_of_decl(&prefix_decl).unwrap_or(LuaType::Unknown);
    if matches!(prefix_ty, LuaType::Unknown | LuaType::Any) {
        return None;
    }
    let key = match index_expr.get_index_key()? {
        emmylua_parser::LuaIndexKey::Name(name) => LuaMemberKey::Name(name.get_name_text().into()),
        emmylua_parser::LuaIndexKey::String(str) => LuaMemberKey::Name(str.get_value().into()),
        emmylua_parser::LuaIndexKey::Integer(num) => match num.get_number_value() {
            emmylua_parser::NumberResult::Int(i) => LuaMemberKey::Integer(i),
            emmylua_parser::NumberResult::Uint(i) => LuaMemberKey::Integer(i as i64),
            _ => return None,
        },
        emmylua_parser::LuaIndexKey::Idx(i) => LuaMemberKey::Integer(i as i64),
        _ => return None,
    };
    if let Some(ty) = model.member_type(&prefix_ty, &key) {
        return Some(ty);
    }
    // semantic's member query does not handle `table<K,V>` generic indexing; use the built-in generic table semantics to take V here.
    match &prefix_ty {
        LuaType::Generic(generic) if generic.get_base_type_id().get_name() == "table" => {
            let params = generic.get_params();
            if params.len() == 2 {
                return Some(params[1].clone());
            }
            None
        }
        LuaType::TableGeneric(params) if params.len() == 2 => Some(params[1].clone()),
        _ => None,
    }
}

fn coerce_table_assign_to_narrowed(
    model: &SemanticModel,
    decl: &SemanticId,
    value_ty: LuaType,
    narrowed_before: &LuaType,
    base_before: &LuaType,
) -> LuaType {
    if is_empty_table_literal(model, &value_ty)
        && !matches!(narrowed_before, LuaType::Ref(_) | LuaType::Def(_))
        && let Some(table_ty) = empty_table_fallback_type(model, decl, narrowed_before, base_before)
    {
        return table_ty;
    }
    if narrowed_before == base_before {
        // Non-branch narrowing (e.g. assigning an object return directly after `---@type A`) keeps the original assignment type semantics;
        // the member query layer continues to merge declared fields; do not override here.
        return value_ty;
    }
    if !matches!(value_ty, LuaType::TableConst(_) | LuaType::Object(_))
        || !matches!(narrowed_before, LuaType::Ref(_) | LuaType::Def(_))
    {
        return value_ty;
    }
    for field in ["kind", "type"] {
        let key = LuaMemberKey::Name(field.into());
        if let (Some(lit), Some(nar)) = (
            table_member_type(model, &value_ty, &key),
            model.member_type(narrowed_before, &key),
        ) && !types_may_overlap(lit, nar)
        {
            return base_before.clone();
        }
    }
    narrowed_before.clone()
}

/// Resolve the closure signature of the callee in a call. Follows local function alias chains (`local pred = is_string`)
/// until the actual closure definition, so type guards don't lose the signature on alias calls.
fn resolve_callable_closure(
    model: &SemanticModel,
    mut decl: SemanticId,
) -> Option<(FileId, emmylua_parser::LuaSyntaxId)> {
    let mut visited = HashSet::new();
    loop {
        let SemanticId::Decl(decl_key) = &decl else {
            return None;
        };
        let file_id = decl_key.file_id;
        let facts = model.file_facts_of(file_id)?;
        let decl_info = facts.decl_by_id(&decl)?;
        let value_syntax = decl_info.value_expr_syntax?;
        let tree = model.syntax_tree_of(file_id)?;
        let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
        if emmylua_parser::LuaClosureExpr::cast(node.clone()).is_some() {
            return Some((file_id, value_syntax));
        }
        let LuaExpr::NameExpr(name_expr) = LuaExpr::cast(node)? else {
            return None;
        };
        let next_decl = model.resolve_name(name_expr.get_position())?;
        if !visited.insert(next_decl.clone()) {
            return None;
        }
        decl = next_decl;
    }
}

/// Callee expression -> the closure that defines it, for plain (`f()`), field
/// (`M.f()`) and method (`M:f()`) calls.
fn resolve_callee_closure(
    model: &SemanticModel,
    callee: &LuaExpr,
) -> Option<(FileId, emmylua_parser::LuaSyntaxId)> {
    match callee {
        LuaExpr::NameExpr(name_expr) => {
            let decl = model.resolve_name(name_expr.get_position())?;
            resolve_callable_closure(model, decl)
        }
        LuaExpr::IndexExpr(index_expr) => {
            let resolved = model.resolve_member(index_expr)?;
            let file_id = resolved.file_id?;
            let facts = model.file_facts_of(file_id)?;
            let member = facts.member_by_id(&resolved.member_id?)?;
            let value_syntax = member.value_syntax?;
            let tree = model.syntax_tree_of(file_id)?;
            let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
            emmylua_parser::LuaClosureExpr::cast(node)?;
            Some((file_id, value_syntax))
        }
        _ => None,
    }
}

/// Original signature at the call site (already followed through alias chains).
fn call_signature(
    model: &SemanticModel,
    call: &emmylua_parser::LuaCallExpr,
) -> Option<(FileId, emmylua_parser::LuaSyntaxId, Signature)> {
    let LuaExpr::NameExpr(callee_name) = call.get_prefix_expr()? else {
        return None;
    };
    let decl = model.resolve_name(callee_name.get_position())?;
    let (file_id, closure_syntax) = resolve_callable_closure(model, decl)?;
    let facts = model.file_facts_of(file_id)?;
    let signature = facts.signature_by_closure(closure_syntax)?.clone();
    Some((file_id, closure_syntax, signature))
}

/// Signature return type for a conditional call guard (cross-file: the decl key carries its own file_id).
fn call_signature_return(
    model: &SemanticModel,
    call: &emmylua_parser::LuaCallExpr,
) -> Option<LuaType> {
    let Some((file_id, closure_syntax, signature)) = call_signature(model, call) else {
        let LuaExpr::NameExpr(callee) = call.get_prefix_expr()? else {
            return None;
        };
        let decl = model.resolve_name(callee.get_position())?;
        let ty = model.type_of_decl(&decl)?;
        let candidates = infer::vm::expand_callable_types_in_model(model, &ty);
        return (!candidates.is_empty()).then(|| {
            LuaType::from_vec(
                candidates
                    .iter()
                    .map(|fun| {
                        fun.get_ret()
                            .get_result_slot_type(0)
                            .unwrap_or(LuaType::Nil)
                    })
                    .collect(),
            )
        });
    };
    let shell = model.analysis().signature_return(file_id, closure_syntax)?;
    let generic_names: Vec<smol_str::SmolStr> = signature
        .docs
        .as_ref()
        .map(|docs| docs.generic_params.iter().map(|p| p.name.clone()).collect())
        .unwrap_or_default();
    Some(
        model
            .analysis()
            .type_shell_lua_in(file_id, &shell, &generic_names),
    )
}

/// An unreferenced local function cannot perform its captured writes.
fn is_unreferenced_local_function(model: &SemanticModel, closure: LuaClosureId) -> bool {
    model
        .file_facts()
        .and_then(|facts| facts.decl_by_value_range(closure.get_range()))
        .is_some_and(|decl| {
            matches!(decl.kind, DeclKind::Local { .. })
                && model.decl_references(&decl.id).is_empty()
        })
}

/// Correlated return_overload narrowing: the condition references a discriminant variable from the same multi-return call source.
fn correlated_narrowing_for_condition(
    model: &SemanticModel,
    tree: &FlowTree,
    target_decl: &SemanticId,
    cond: &LuaExpr,
    is_true_branch: bool,
    flow_id: FlowId,
) -> Option<Narrowing> {
    let revision = model.cache.borrow().revision();
    let (disc_decl, disc_narrowing) =
        discriminant_from_condition(model, tree, target_decl, cond, is_true_branch)?;
    let condition_position = cond.get_position();
    let key = (
        model.file_id(),
        target_decl.clone(),
        cond.get_syntax_id(),
        is_true_branch,
        flow_id,
    );
    if let Some(constraints) = model.cache.borrow().correlated_narrowing.get(&key) {
        return Some(Narrowing::Correlated(constraints.clone()));
    }
    // Calls do not carry captured-variable writes in this flow tree. Such a
    // write can break the connection between a returned flag and its result.
    let closure = LuaClosureId::from_node(cond.syntax());
    if [&disc_decl, target_decl].into_iter().any(|decl| {
        tree.decl_assignment_flows(decl).any(|flow| {
            let Some(node) = tree
                .get_flow_node(flow)
                .and_then(|node| node.kind.assignment_syntax())
                .and_then(|syntax| syntax.to_node_from_root(&model.syntax_tree()?.get_red_root()))
            else {
                return true;
            };
            let writer = LuaClosureId::from_node(&node);
            if writer == closure || is_unreferenced_local_function(model, writer) {
                return false;
            }
            tree.get_flow_effects(flow).iter().any(|effect| {
                matches!(effect, FlowEffect::AssignDecl { decl: assigned, value_syntax }
                    if assigned == decl && !is_decl_self_assignment(model, decl, *value_syntax))
            })
        })
    }) {
        return None;
    }
    let (disc_refs, other_origins) =
        tree.get_decl_multi_return_ref_summary_at(&disc_decl, condition_position, flow_id);
    // A replaced guard cannot describe an unchanged result. A joint write is
    // safe only when for_origin also removes the guard from that result.
    if other_origins.iter().any(|origin| {
        if !tree.get_flow_effects(*origin).iter().any(|effect| {
            matches!(effect, FlowEffect::AssignDecl { decl, value_syntax }
                if decl == target_decl && !is_decl_self_assignment(model, decl, *value_syntax))
        }) {
            return true;
        }
        tree.get_decl_multi_return_ref_on_flow(target_decl, condition_position, *origin)
            .is_none_or(|at| {
                at.reference.as_ref().is_some_and(|target| {
                    disc_refs.iter().any(|disc| {
                        disc.call_expr.get_syntax_id() == target.call_expr.get_syntax_id()
                    })
                })
            })
    }) {
        return None;
    }
    let (target_refs, _) =
        tree.get_decl_multi_return_ref_summary_at(target_decl, condition_position, flow_id);
    // Only do correlated narrowing when both sides' multi-return call sources match exactly; if either side mixes in other call sources, give up.
    // Non-multi-return sources (ordinary assignments) do not join the call-source set and are kept as uncorrelated types by the apply stage.
    let disc_call_ids: HashSet<_> = disc_refs
        .iter()
        .map(|r| r.call_expr.get_syntax_id())
        .collect();
    let target_call_ids: HashSet<_> = target_refs
        .iter()
        .map(|r| r.call_expr.get_syntax_id())
        .collect();
    let shared_call_ids: HashSet<_> = disc_call_ids
        .intersection(&target_call_ids)
        .cloned()
        .collect();
    // Correlated narrowing is unreliable when the discriminant variable mixes in other call sources; extra call sources on the target variable are kept as uncorrelated.
    if disc_call_ids.len() != shared_call_ids.len() {
        return None;
    }

    let mut constraints = Vec::new();

    for disc_ref in &disc_refs {
        let Some(rows) = return_overload_rows_for_call(model, &disc_ref.call_expr) else {
            continue;
        };
        #[cfg(test)]
        flow_metrics::record_correlated_row_work(rows.rows.len() as u64);
        let disc_call_id = disc_ref.call_expr.get_syntax_id();
        // The discriminant variable's base type is the union of discriminant slots across all return_overload rows of that call.
        let disc_base = rows
            .raw_slot_unions
            .get(disc_ref.return_index)
            .cloned()
            .unwrap_or(LuaType::Nil);
        let disc_narrowed = apply_narrowing(model, disc_base, &disc_narrowing);
        for target_ref in &target_refs {
            if target_ref.call_expr.get_syntax_id() != disc_call_id {
                continue;
            }
            let mut matching_rows = Vec::new();
            for (row_index, row) in rows.rows.iter().enumerate() {
                let disc_slot = row
                    .get(disc_ref.return_index)
                    .cloned()
                    .unwrap_or(LuaType::Nil);
                let target_slot = row
                    .get(target_ref.return_index)
                    .cloned()
                    .unwrap_or(LuaType::Nil);
                // For a variable return slot like `R...` assigned to a single variable, use the base slot type.
                let target_slot = target_slot.get_result_slot_type(0).unwrap_or(LuaType::Nil);
                if types_may_overlap(disc_slot.clone(), disc_narrowed.clone()) {
                    matching_rows.push((row_index, target_slot));
                }
            }
            let constraint = cache::TraceCorrelation {
                call: disc_call_id,
                return_index: target_ref.return_index,
                rows: matching_rows,
                candidates: rows
                    .value_slot_unions
                    .get(target_ref.return_index)
                    .cloned()
                    .unwrap_or(LuaType::Nil),
            };
            if !constraints.contains(&constraint) {
                constraints.push(constraint);
            }
        }
    }

    if constraints
        .iter()
        .all(|constraint| constraint.rows.is_empty())
    {
        None
    } else {
        model.cache.publish_if_complete(revision, |cache| {
            cache.correlated_narrowing.insert(key, constraints.clone());
        });
        Some(Narrowing::Correlated(constraints))
    }
}

/// Find from the condition a discriminant variable that shares the multi-return source with the target, and give the branch's narrowing for that discriminant variable.
fn discriminant_from_condition(
    model: &SemanticModel,
    tree: &FlowTree,
    target_decl: &SemanticId,
    cond: &LuaExpr,
    is_true_branch: bool,
) -> Option<(SemanticId, Narrowing)> {
    if let Some(disc_decl) = find_discriminant_decl(model, tree, target_decl, cond) {
        let narrowing = if is_true_branch {
            direct_narrow_condition(model, &disc_decl, cond, false)
        } else {
            direct_narrow_condition_false(model, &disc_decl, cond, false)
        }?;
        return Some((disc_decl, narrowing));
    }
    if let Some(result) =
        boolean_alias_discriminant_from_condition(model, tree, target_decl, cond, is_true_branch)
    {
        return Some(result);
    }
    saved_type_result_comparison(model, tree, cond, is_true_branch, |tested| {
        tested != target_decl && tree.has_shared_multi_return_refs(tested, target_decl)
    })
}

/// Find in a condition expression the discriminant variable that shares a multi-return source with the target.
fn find_discriminant_decl(
    model: &SemanticModel,
    tree: &FlowTree,
    target_decl: &SemanticId,
    cond: &LuaExpr,
) -> Option<SemanticId> {
    fn check_expr(
        model: &SemanticModel,
        tree: &FlowTree,
        target_decl: &SemanticId,
        expr: &LuaExpr,
    ) -> Option<SemanticId> {
        match expr {
            LuaExpr::NameExpr(name_expr) => {
                if let Some(decl) = model.resolve_name(name_expr.get_position())
                    && decl != *target_decl
                    && tree.has_shared_multi_return_refs(&decl, target_decl)
                {
                    Some(decl)
                } else {
                    None
                }
            }
            LuaExpr::CallExpr(call) => {
                if let Some(args) = call.get_args_list() {
                    for arg in args.get_args() {
                        if let Some(decl) = check_expr(model, tree, target_decl, &arg) {
                            return Some(decl);
                        }
                    }
                }
                None
            }
            LuaExpr::ParenExpr(paren) => paren
                .get_expr()
                .and_then(|inner| check_expr(model, tree, target_decl, &inner)),
            _ => None,
        }
    }

    match cond {
        LuaExpr::NameExpr(_) => check_expr(model, tree, target_decl, cond),
        LuaExpr::UnaryExpr(unary) => unary
            .get_expr()
            .and_then(|inner| check_expr(model, tree, target_decl, &inner)),
        LuaExpr::BinaryExpr(binary) => {
            if let Some((left, right)) = binary.get_exprs() {
                if let Some(decl) = check_expr(model, tree, target_decl, &left) {
                    return Some(decl);
                }
                if let Some(decl) = check_expr(model, tree, target_decl, &right) {
                    return Some(decl);
                }
            }
            None
        }
        LuaExpr::CallExpr(_) => check_expr(model, tree, target_decl, cond),
        _ => None,
    }
}

/// Collect all name declarations appearing in a condition expression.
fn collect_condition_name_decls(model: &SemanticModel, expr: &LuaExpr, out: &mut Vec<SemanticId>) {
    match expr {
        LuaExpr::NameExpr(name) => {
            if let Some(decl) = model.resolve_name(name.get_position())
                && !out.contains(&decl)
            {
                out.push(decl);
            }
        }
        LuaExpr::UnaryExpr(unary) => {
            if let Some(inner) = unary.get_expr() {
                collect_condition_name_decls(model, &inner, out);
            }
        }
        LuaExpr::BinaryExpr(binary) => {
            if let Some((left, right)) = binary.get_exprs() {
                collect_condition_name_decls(model, &left, out);
                collect_condition_name_decls(model, &right, out);
            }
        }
        LuaExpr::CallExpr(call) => {
            if let Some(args) = call.get_args_list() {
                for arg in args.get_args() {
                    collect_condition_name_decls(model, &arg, out);
                }
            }
        }
        _ => {}
    }
}

/// Boolean alias like `local failed = ok == false`: `if failed` is equivalent to narrowing `ok` in its true/false branch.
/// Handles only aliases that compare a boolean literal with a discriminant variable sharing a multi-return source.
fn boolean_alias_discriminant_from_condition(
    model: &SemanticModel,
    tree: &FlowTree,
    target_decl: &SemanticId,
    cond: &LuaExpr,
    is_true_branch: bool,
) -> Option<(SemanticId, Narrowing)> {
    let LuaExpr::NameExpr(name_expr) = cond else {
        return None;
    };
    let alias_decl = model.resolve_name(name_expr.get_position())?;
    if alias_decl == *target_decl || tree.has_shared_multi_return_refs(&alias_decl, target_decl) {
        return None;
    }
    let facts = model.file_facts()?;
    let decl_info = facts.decl_by_id(&alias_decl)?;
    let value_syntax = decl_info.value_expr_syntax?;
    let syntax_tree = model.syntax_tree()?;
    let node = value_syntax.to_node_from_root(&syntax_tree.get_red_root())?;
    let LuaExpr::BinaryExpr(binary) = LuaExpr::cast(node)? else {
        return None;
    };
    let op = binary.get_op_token()?.get_op();
    if !matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe) {
        return None;
    }
    let (left, right) = binary.get_exprs()?;
    let (name_expr, bool_expr) = match (&left, &right) {
        (LuaExpr::NameExpr(name), LuaExpr::LiteralExpr(lit))
            if matches!(lit.get_literal(), Some(LuaLiteralToken::Bool(_))) =>
        {
            (name, lit)
        }
        (LuaExpr::LiteralExpr(lit), LuaExpr::NameExpr(name))
            if matches!(lit.get_literal(), Some(LuaLiteralToken::Bool(_))) =>
        {
            (name, lit)
        }
        _ => return None,
    };
    let LuaLiteralToken::Bool(bool_token) = bool_expr.get_literal()? else {
        return None;
    };
    let disc_decl = model.resolve_name(name_expr.get_position())?;
    if !tree.has_shared_multi_return_refs(&disc_decl, target_decl) {
        return None;
    }
    let bool_val = bool_token.is_true();
    // Alias's own truthiness → the true/false state the discriminant variable should be in.
    let alias_true = is_true_branch;
    let disc_should_be_true = match (op, bool_val, alias_true) {
        (BinaryOperator::OpEq, false, true) => false,
        (BinaryOperator::OpEq, true, true) => true,
        (BinaryOperator::OpNe, false, true) => true,
        (BinaryOperator::OpNe, true, true) => false,
        (BinaryOperator::OpEq, false, false) => true,
        (BinaryOperator::OpEq, true, false) => false,
        (BinaryOperator::OpNe, false, false) => false,
        (BinaryOperator::OpNe, true, false) => true,
        _ => return None,
    };
    let narrowing = if disc_should_be_true {
        Narrowing::Truthy
    } else {
        Narrowing::Falsy
    };
    Some((disc_decl, narrowing))
}

/// Widen RHS literal constants to their base type only when the target variable already has a "primitive union" type.
/// For example, `result: integer|string` assigned `1 | "override"` widens to `integer|string`;
/// unannotated variables or enum/literal types keep the original literal.
fn widen_consts_to_target(model: &SemanticModel, ty: LuaType, target: &LuaType) -> LuaType {
    if matches!(target, LuaType::Unknown | LuaType::Any) {
        return ty;
    }
    let is_primitive = |t: &LuaType| -> bool {
        matches!(
            t,
            LuaType::Integer | LuaType::Number | LuaType::String | LuaType::Boolean
        )
    };
    let target_components = match target {
        LuaType::Union(union) => union.into_vec(),
        other => vec![other.clone()],
    };
    let non_nil_components: Vec<_> = target_components
        .iter()
        .filter(|component| **component != LuaType::Nil)
        .cloned()
        .collect();
    let target_is_primitive_union =
        !non_nil_components.is_empty() && non_nil_components.iter().all(is_primitive);
    if !target_is_primitive_union {
        return ty;
    }
    // In a nullable primitive union (e.g. `string?`), widen literals only when the assignment is compatible with that non-nil primitive;
    // incompatible assignments (`string?` variable assigned `1`) keep the exact literal (which would otherwise drop nil).
    if target_components.contains(&LuaType::Nil) {
        let non_nil_target = LuaType::from_vec(non_nil_components);
        if !model.type_check(&ty, &non_nil_target) {
            return ty;
        }
    }
    widen_const_type(ty)
}

/// After generic binding substitution, widen literal constants to their base type (`1` → `integer`).
fn widen_const_type(ty: LuaType) -> LuaType {
    match ty {
        LuaType::FlagConst(id, _) => LuaType::Ref(id),
        LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) => LuaType::Integer,
        LuaType::FloatConst(_) => LuaType::Number,
        LuaType::StringConst(_) | LuaType::DocStringConst(_) => LuaType::String,
        LuaType::Union(union) => LuaType::union(union.iter().cloned().map(widen_const_type)),
        LuaType::Variadic(variadic) => {
            let widened = match variadic.as_ref() {
                VariadicType::Base(base) => VariadicType::Base(widen_const_type(base.clone())),
                VariadicType::Repeat(base) => VariadicType::Repeat(widen_const_type(base.clone())),
                VariadicType::Multi(types) => {
                    VariadicType::Multi(types.iter().map(|t| widen_const_type(t.clone())).collect())
                }
            };
            LuaType::Variadic(Rc::new(widened))
        }
        _ => ty,
    }
}

/// Instantiated rows and their column unions, shared by all guards for a call.
pub(super) struct ReturnOverloadRows {
    rows: Vec<Vec<LuaType>>,
    raw_slot_unions: Vec<LuaType>,
    /// A variadic return assigned to one variable contributes its first value.
    value_slot_unions: Vec<LuaType>,
}

fn return_overload_rows_for_call(
    model: &SemanticModel,
    call_ptr: &emmylua_parser::LuaAstPtr<emmylua_parser::LuaCallExpr>,
) -> Option<Rc<ReturnOverloadRows>> {
    let key = (model.file_id(), call_ptr.get_syntax_id());
    {
        let cache = model.cache.borrow();
        if let Some(entry) = cache.return_overload_rows.get(&key) {
            return entry.get(&cache).cloned().flatten();
        }
    }
    let _query = cache::QueryCacheScope::new(&model.cache);
    let revision = model.cache.borrow().revision();
    model
        .cache
        .borrow_mut()
        .return_overload_rows
        .insert(key, cache::CacheEntry::InProgress);
    let result = return_overload_rows_for_call_uncached(model, call_ptr).map(|rows| {
        let mut columns: Vec<Vec<LuaType>> = Vec::new();
        for (row_index, row) in rows.iter().enumerate() {
            columns.resize_with(columns.len().max(row.len()), Vec::new);
            for (column, slot) in columns.iter_mut().zip(row) {
                // Fill a gap before the next value to preserve union member order.
                if column.len() < row_index {
                    column.push(LuaType::Nil);
                }
                column.push(slot.clone());
            }
        }
        let mut raw_slot_unions = Vec::with_capacity(columns.len());
        let mut value_slot_unions = Vec::with_capacity(columns.len());
        for mut slots in columns {
            if slots.len() < rows.len() {
                slots.push(LuaType::Nil);
            }
            value_slot_unions.push(LuaType::from_vec(
                slots
                    .iter()
                    .map(|slot| slot.get_result_slot_type(0).unwrap_or(LuaType::Nil))
                    .collect(),
            ));
            raw_slot_unions.push(LuaType::from_vec(slots));
        }
        Rc::new(ReturnOverloadRows {
            rows,
            raw_slot_unions,
            value_slot_unions,
        })
    });
    let mut cache = model.cache.borrow_mut();
    let entry = cache::CacheEntry::finish(result.clone(), cache.is_complete(revision));
    cache.return_overload_rows.insert(key, entry);
    result
}

fn return_overload_rows_for_call_uncached(
    model: &SemanticModel,
    call_ptr: &emmylua_parser::LuaAstPtr<emmylua_parser::LuaCallExpr>,
) -> Option<Vec<Vec<LuaType>>> {
    let chunk = model.chunk()?;
    let call = call_ptr.to_node(&chunk)?;
    let (file_id, closure_syntax) = resolve_callee_closure(model, &call.get_prefix_expr()?)?;
    let facts = model.file_facts_of(file_id)?;
    let signature = facts.signature_by_closure(closure_syntax)?;
    let docs = signature.docs.as_ref()?;
    if docs.return_overload_rows.is_empty() {
        return None;
    }

    let mut rows: Vec<Vec<LuaType>> = Vec::new();
    let mut index = 0;
    for &len in &docs.return_overload_rows {
        let end = (index + len).min(docs.return_overloads.len());
        rows.push(
            docs.return_overloads[index..end]
                .iter()
                .map(|(_, syntax)| model.doc_type_lua_in(file_id, *syntax, &docs.generic_params))
                .collect(),
        );
        index = end;
    }

    // Generic rows: infer bindings from call-site arguments and substitute them to get instantiated return_overload rows.
    #[cfg(test)]
    flow_metrics::record_return_rows_built(rows.len() as u64);
    if rows.iter().any(|row| row.iter().any(|ty| ty.contain_tpl()))
        && let Some((_, bindings)) = infer_call_with_bindings(model, call.get_syntax_id())
    {
        let instantiated = rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|raw_ty| {
                        if raw_ty.contain_tpl() {
                            widen_const_type(substitute(raw_ty, &bindings))
                        } else {
                            raw_ty.clone()
                        }
                    })
                    .collect()
            })
            .collect();
        return Some(instantiated);
    }

    Some(rows)
}

/// Member discriminant condition: `x.kind == 'A'` / `'A' == x.kind`.
fn member_discriminant_from_binary(
    model: &SemanticModel,
    left: &LuaExpr,
    right: &LuaExpr,
) -> Option<(SemanticId, LuaMemberKey, LuaType)> {
    let (index_expr, lit_expr) = match (left, right) {
        (LuaExpr::IndexExpr(index), lit @ LuaExpr::LiteralExpr(_)) => (index, lit),
        (lit @ LuaExpr::LiteralExpr(_), LuaExpr::IndexExpr(index)) => (index, lit),
        _ => return None,
    };
    let key = match index_expr.get_index_key()? {
        emmylua_parser::LuaIndexKey::Name(name) => LuaMemberKey::Name(name.get_name_text().into()),
        emmylua_parser::LuaIndexKey::String(str) => LuaMemberKey::Name(str.get_value().into()),
        emmylua_parser::LuaIndexKey::Expr(key_expr) => {
            // Dynamic key `obj[key]`: if the key is narrowed to a single string constant on the flow path, discriminate by that field.
            LuaMemberKey::Name(dynamic_key_string_literal(
                model,
                &key_expr,
                key_expr.get_range().start(),
            )?)
        }
        _ => return None,
    };
    let LuaExpr::LiteralExpr(lit_expr) = lit_expr else {
        return None;
    };
    let literal = literal_type(lit_expr)?;
    let prefix = index_expr.get_prefix_expr()?;
    let LuaExpr::NameExpr(name_expr) = prefix else {
        return None;
    };
    let decl = model.resolve_name(name_expr.get_position())?;
    Some((decl, key, literal))
}

/// Resolve a member key from an index expression; dynamic keys allow a key expression narrowed to a single string constant on the flow path.
fn member_key_from_index_expr(
    model: &SemanticModel,
    index_expr: &LuaIndexExpr,
) -> Option<LuaMemberKey> {
    match index_expr.get_index_key()? {
        emmylua_parser::LuaIndexKey::Name(name) => {
            Some(LuaMemberKey::Name(name.get_name_text().into()))
        }
        emmylua_parser::LuaIndexKey::String(str) => {
            Some(LuaMemberKey::Name(str.get_value().into()))
        }
        emmylua_parser::LuaIndexKey::Expr(key_expr) => {
            dynamic_key_string_literal(model, &key_expr, key_expr.get_range().start())
                .map(LuaMemberKey::Name)
        }
        _ => None,
    }
}

/// Resolve a dynamic key value: first take the string constant from the flow type; if the key itself is a table-literal index like `keys[slot]`,
/// look up the literal string value from the table-literal member directly.
fn dynamic_key_string_literal(
    model: &SemanticModel,
    key_expr: &LuaExpr,
    offset: TextSize,
) -> Option<smol_str::SmolStr> {
    if let LuaExpr::NameExpr(_) = key_expr {
        let key_ty = model.type_of_expr_at(key_expr.get_syntax_id(), offset);
        if let LuaType::StringConst(s) | LuaType::DocStringConst(s) = key_ty {
            return Some(s.as_str().into());
        }
    }
    if let LuaExpr::IndexExpr(inner_index) = key_expr {
        return table_literal_index_string(model, &inner_index, offset);
    }
    None
}

/// `keys[slot]`: when keys is a table literal and slot is narrowed to an integer constant, take that field's string literal directly.
fn table_literal_index_string(
    model: &SemanticModel,
    index_expr: &LuaIndexExpr,
    offset: TextSize,
) -> Option<smol_str::SmolStr> {
    let inner_key = match index_expr.get_index_key()? {
        emmylua_parser::LuaIndexKey::Expr(expr) => expr,
        _ => return None,
    };
    let LuaExpr::NameExpr(idx_name) = inner_key else {
        return None;
    };
    let idx_decl = model.resolve_name(idx_name.get_position())?;
    let idx_ty = model.type_of_decl_at(&idx_decl, offset);
    let int_key = match idx_ty {
        LuaType::IntegerConst(i) | LuaType::DocIntegerConst(i) => i,
        _ => return None,
    };
    let prefix = index_expr.get_prefix_expr()?;
    let LuaExpr::NameExpr(prefix_name) = prefix else {
        return None;
    };
    let prefix_decl = model.resolve_name(prefix_name.get_position())?;
    let prefix_ty = model.type_of_decl_at(&prefix_decl, offset);
    let LuaType::TableConst(table) = prefix_ty else {
        return None;
    };
    let owner = SemanticId::member(table.file_id, table.value);
    let members = model.members_of_owner(&owner);
    let member = members.into_iter().find(|member| {
        model
            .file_facts_of(member.file_id)
            .and_then(|facts| facts.member_by_id(&member.id))
            .is_some_and(|m| m.key == LuaMemberKey::Integer(int_key))
    })?;
    let member_file = member.file_id;
    let facts = model.file_facts_of(member_file)?;
    let member_def = facts.member_by_id(&member.id)?;
    let value_syntax = member_def.value_syntax?;
    let tree = model.syntax_tree_of(member_file)?;
    let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
    let literal = emmylua_parser::LuaLiteralExpr::cast(node)?;
    match literal.get_literal()? {
        LuaLiteralToken::String(str_token) => Some(str_token.get_value().into()),
        _ => None,
    }
}

/// Array-length guards like `#arr == n` / `#arr <= n` / `#arr >= n`:
/// narrow the array length on the path to a known upper bound (`Max`) or lower bound (`Min`).
fn array_len_condition(
    model: &SemanticModel,
    decl: &SemanticId,
    cond: &LuaExpr,
    branch_is_true: bool,
) -> Option<Narrowing> {
    let (cond, branch_is_true) = normalize_condition(cond.clone(), branch_is_true)?;
    let LuaExpr::BinaryExpr(binary) = cond else {
        return None;
    };
    let op = binary.get_op_token()?.get_op();
    let (left, right) = binary.get_exprs()?;
    let (value, literal, op) = literal_comparison(left, right, op)?;
    let LuaExpr::UnaryExpr(unary_expr) = value else {
        return None;
    };
    if unary_expr.get_op_token()?.get_op() != UnaryOperator::OpLen {
        return None;
    }
    let LuaExpr::NameExpr(name_expr) = unary_expr.get_expr()? else {
        return None;
    };
    if model.resolve_name(name_expr.get_position()).as_ref() != Some(decl) {
        return None;
    }
    let bound = match literal {
        LuaType::IntegerConst(i) | LuaType::DocIntegerConst(i) => i,
        _ => return None,
    };

    match op {
        BinaryOperator::OpEq if branch_is_true => Some(Narrowing::ArrayMinLen(bound)),
        BinaryOperator::OpLe if branch_is_true => Some(Narrowing::ArrayLen(bound)),
        BinaryOperator::OpLe => match bound.checked_add(1) {
            Some(next) => Some(Narrowing::ArrayMinLen(next)),
            // `#arr <= i64::MAX` is always true, so the opposite branch is unreachable: use Never to represent the impossible path.
            None => Some(Narrowing::Replace(LuaType::Never)),
        },
        BinaryOperator::OpLt if branch_is_true => bound.checked_sub(1).map(Narrowing::ArrayLen),
        BinaryOperator::OpLt => Some(Narrowing::ArrayMinLen(bound)),
        BinaryOperator::OpGe if branch_is_true => Some(Narrowing::ArrayMinLen(bound)),
        BinaryOperator::OpGe => bound.checked_sub(1).map(Narrowing::ArrayLen),
        BinaryOperator::OpGt if branch_is_true => bound.checked_add(1).map(Narrowing::ArrayMinLen),
        BinaryOperator::OpGt => Some(Narrowing::ArrayLen(bound)),
        _ => None,
    }
}

/// Get a local variable's initializer expression (one level only, does not follow alias chains).
pub(super) fn local_initializer_expr(
    model: &SemanticModel,
    name_expr: &emmylua_parser::LuaNameExpr,
) -> Option<(SemanticId, LuaExpr)> {
    let cond_decl = model.resolve_name(name_expr.get_position())?;
    let SemanticId::Decl(decl_key) = &cond_decl else {
        return None;
    };
    let facts = model.file_facts_of(decl_key.file_id)?;
    let info = facts.decl_by_id(&cond_decl)?;
    let value_syntax = info.value_expr_syntax?;
    let tree = model.syntax_tree_of(decl_key.file_id)?;
    let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
    Some((cond_decl, LuaExpr::cast(node)?))
}

fn type_name_comparison(
    left: &LuaExpr,
    right: &LuaExpr,
    op: BinaryOperator,
    branch_is_true: bool,
) -> Option<(LuaExpr, Narrowing)> {
    if !matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe) {
        return None;
    }
    let (value, literal, _) = literal_comparison(
        unparenthesized(left.clone())?,
        unparenthesized(right.clone())?,
        op,
    )?;
    let LuaType::StringConst(name) = literal else {
        return None;
    };
    let primitive = primitive_type_from_name(name.as_str())?;
    let keep_matching = branch_is_true == (op == BinaryOperator::OpEq);
    Some((
        value,
        Narrowing::FilterPrimitive {
            primitive,
            keep_matching,
        },
    ))
}

fn builtin_type_test_decl(model: &SemanticModel, expr: LuaExpr) -> Option<SemanticId> {
    let LuaExpr::CallExpr(call) = unparenthesized(expr)? else {
        return None;
    };
    let LuaExpr::NameExpr(argument) = unparenthesized(call.get_args_list()?.get_args().next()?)?
    else {
        return None;
    };
    model.resolves_to_builtin(call.get_prefix_expr()?, "type")?;
    model.resolve_name(argument.get_position())
}

fn direct_type_comparison(
    model: &SemanticModel,
    left: &LuaExpr,
    right: &LuaExpr,
    op: BinaryOperator,
    branch_is_true: bool,
) -> Option<(SemanticId, Narrowing)> {
    let (call, narrowing) = type_name_comparison(left, right, op, branch_is_true)?;
    Some((builtin_type_test_decl(model, call)?, narrowing))
}

/// Match comparisons of a saved type result, including correlated return guards.
fn saved_type_result_comparison(
    model: &SemanticModel,
    tree: &FlowTree,
    condition: &LuaExpr,
    branch_is_true: bool,
    can_narrow: impl FnOnce(&SemanticId) -> bool,
) -> Option<(SemanticId, Narrowing)> {
    let LuaExpr::BinaryExpr(binary) = condition else {
        return None;
    };
    let (left, right) = binary.get_exprs()?;
    let op = binary.get_op_token()?.get_op();
    let (LuaExpr::NameExpr(kind), narrowing) =
        type_name_comparison(&left, &right, op, branch_is_true)?
    else {
        return None;
    };
    let (saved, initializer) = local_initializer_expr(model, &kind)?;
    let tested = builtin_type_test_decl(model, initializer.clone())?;
    if !can_narrow(&tested) {
        return None;
    }
    check_saved_guard(model, tree, &saved, &tested, &initializer, condition, &kind)?;
    Some((tested, narrowing))
}

/// The saved result must still describe the value tested by its initializer.
fn check_saved_guard(
    model: &SemanticModel,
    tree: &FlowTree,
    saved: &SemanticId,
    tested: &SemanticId,
    initializer: &LuaExpr,
    condition: &LuaExpr,
    read: &emmylua_parser::LuaNameExpr,
) -> Option<()> {
    let facts = model.file_facts()?;
    let saved_info = facts.decl_by_id(saved)?;
    if !saved_info.kind.is_local() || saved_info.multi_return_index.unwrap_or(0) != 0 {
        return None;
    }
    let global = matches!(facts.decl_by_id(tested)?.kind, DeclKind::Global);
    if !global && !tree.has_decl_assignment(saved) && !tree.has_decl_assignment(tested) {
        return Some(());
    }

    let owner = saved_info.owner_syntax?;
    let initialization = tree.decl_position_flow(owner.get_range().start())?;
    let condition_flow = tree.get_flow_id_at(read.get_position())?;
    let root = model.syntax_tree()?.get_red_root();
    if global {
        // The graph can miss environment writes and loop bodies. For a global,
        // prove that the snapshot is the last RHS and the next statement tests it.
        let stat = emmylua_parser::LuaLocalStat::cast(owner.to_node_from_root(&root)?)?;
        let last_value = stat.get_value_exprs().last()?;
        let next = stat
            .syntax()
            .siblings(rowan::Direction::Next)
            .skip(1)
            .find_map(emmylua_parser::LuaStat::cast)?;
        let emmylua_parser::LuaStat::IfStat(next_if) = next else {
            return None;
        };
        return (condition_flow == initialization
            && last_value.get_syntax_id() == initializer.get_syntax_id()
            && next_if.get_condition_expr()?.get_syntax_id() == condition.get_syntax_id())
        .then_some(());
    }

    let closure = LuaClosureId::from_node(read.syntax());
    if LuaClosureId::from_node(initializer.syntax()) != closure {
        return None;
    }

    let mut writes = HashSet::new();
    for flow in [saved, tested]
        .into_iter()
        .flat_map(|decl| tree.decl_assignment_flows(decl))
    {
        let write = tree.get_flow_node(flow)?.kind.assignment_syntax()?;
        let node = write.to_node_from_root(&root)?;
        let writer = LuaClosureId::from_node(&node);
        if writer == closure {
            writes.insert(flow);
        } else if !is_unreferenced_local_function(model, writer) {
            // Calls can perform captured writes outside their source order.
            return None;
        }
    }

    // Stop at the declaration that computes the snapshot. Earlier writes,
    // including writes from prior iterations, are part of the saved result.
    (writes.is_empty()
        || !tree.has_reaching_write(condition_flow, initialization, |flow| {
            writes.contains(&flow)
        }))
    .then_some(())
}

/// One-level inheritance for boolean local variable guards: after `local h = type(ret) == 'string'`,
/// `if h then` can narrow `ret` by h's initializer expression; after `local e = type(ret)`,
/// `if e == 'string'` can also reduce back to `type(ret) == 'string'`.
/// Does not recurse through alias chains.
fn alias_condition_narrowing(
    model: &SemanticModel,
    tree: &FlowTree,
    decl: &SemanticId,
    cond: &LuaExpr,
    branch_is_true: bool,
    has_prior_narrowing: bool,
) -> Option<Narrowing> {
    if let Some((_, narrowing)) =
        saved_type_result_comparison(model, tree, cond, branch_is_true, |tested| tested == decl)
    {
        return Some(narrowing);
    }

    let LuaExpr::NameExpr(name_expr) = cond else {
        return None;
    };
    let (saved, expr) = local_initializer_expr(model, name_expr)?;
    // One level is enough: alias chains like `ok = h` are not inherited, preventing infinite recursion/over-narrowing.
    if matches!(expr, LuaExpr::NameExpr(_)) {
        return None;
    }
    let narrowing = if branch_is_true {
        direct_narrow_condition(model, decl, &expr, has_prior_narrowing)
    } else {
        direct_narrow_condition_false(model, decl, &expr, has_prior_narrowing)
    }?;
    if matches!(narrowing, Narrowing::FilterPrimitive { .. }) {
        check_saved_guard(model, tree, &saved, decl, &expr, cond, name_expr)?;
    }
    Some(narrowing)
}

/// True-branch narrowing: `type(x) == 'string'` → string; `x == nil` → nil;
/// bare `x` / `x ~= nil` → truthy.
fn narrow_condition(
    model: &SemanticModel,
    tree: &FlowTree,
    decl: &SemanticId,
    cond_ptr: &emmylua_parser::LuaAstPtr<LuaExpr>,
    flow_id: FlowId,
    has_prior_narrowing: bool,
) -> Option<Narrowing> {
    let chunk = model.chunk()?;
    let cond = LuaExpr::cast(cond_ptr.to_node(&chunk)?.syntax().clone())?;
    if let Some(narrowing) = direct_narrow_condition(model, decl, &cond, has_prior_narrowing) {
        return Some(narrowing);
    }
    if let Some(narrowing) = array_len_condition(model, decl, &cond, true) {
        return Some(narrowing);
    }
    if let Some(narrowing) =
        alias_condition_narrowing(model, tree, decl, &cond, true, has_prior_narrowing)
    {
        return Some(narrowing);
    }
    correlated_narrowing_for_condition(model, tree, decl, &cond, true, flow_id)
}

/// Condition narrowing of a member expression itself: the true/false branches of `t.x == "foo"` narrow `t.x`.
/// Negations and parentheses are transparent to the guard they contain.
fn narrow_member_condition(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    cond_ptr: &emmylua_parser::LuaAstPtr<LuaExpr>,
    branch_is_true: bool,
) -> Option<Narrowing> {
    let chunk = model.chunk()?;
    let cond = LuaExpr::cast(cond_ptr.to_node(&chunk)?.syntax().clone())?;
    let (cond, branch_is_true) = normalize_condition(cond, branch_is_true)?;
    if let LuaExpr::CallExpr(call) = &cond {
        if let Some((arg, guard_ty)) = type_guard_call_target(model, call)
            && let LuaExpr::IndexExpr(index_expr) = &arg
            && member_access_matches(model, member, access, index_expr)
        {
            return Some(Narrowing::Replace(guard_ty));
        }
        // Guards like `rawget(t, "x")` / `utils.get(t, "x")` that fetch a member by key and test truthiness:
        // the true branch means that member is non-nil/non-false.
        if let Some(narrowing) = rawget_member_narrowing(model, member, call, branch_is_true) {
            return Some(narrowing);
        }
    }
    if branch_is_true {
        if let LuaExpr::IndexExpr(index_expr) = &cond
            && member_access_matches(model, member, access, index_expr)
        {
            return Some(Narrowing::Truthy);
        }
        if let Some(narrowing) = alias_member_condition_narrowing(model, member, access, &cond) {
            return Some(narrowing);
        }
    } else if let LuaExpr::IndexExpr(index_expr) = &cond
        && member_access_matches(model, member, access, index_expr)
    {
        // A falsy member keeps only the falsy components on this path, so `if not t.x then` holds nil.
        return Some(Narrowing::Falsy);
    }
    direct_narrow_member_condition(model, member, access, &cond, branch_is_true)
}

/// One-level inheritance for boolean alias guards: after `local ok = t.x ~= nil`, `if ok` can narrow `t.x`.
/// Alias chains are not recursive (`ok = has_x` is not inherited), preserving wide semantics.
fn alias_member_condition_narrowing(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    cond: &LuaExpr,
) -> Option<Narrowing> {
    let LuaExpr::NameExpr(name_expr) = cond else {
        return None;
    };
    let (_, expr) = local_initializer_expr(model, name_expr)?;
    if matches!(expr, LuaExpr::NameExpr(_)) {
        return None;
    }
    direct_narrow_member_condition(model, member, access, &expr, true)
}

/// Whether a call is a rawget-like member truthiness guard: arguments are instance name + string key, and the key matches the current member.
fn rawget_member_narrowing(
    model: &SemanticModel,
    member: &SemanticId,
    call: &emmylua_parser::LuaCallExpr,
    branch_is_true: bool,
) -> Option<Narrowing> {
    if !branch_is_true {
        return None;
    }
    let args: Vec<LuaExpr> = call.get_args_list()?.get_args().collect();
    if args.len() < 2 {
        return None;
    }
    let LuaExpr::NameExpr(receiver) = &args[0] else {
        return None;
    };
    let receiver_decl = model.resolve_name(receiver.get_position())?;
    let key_name = match &args[1] {
        LuaExpr::LiteralExpr(lit) => match lit.get_literal()? {
            LuaLiteralToken::String(str) => str.get_value(),
            _ => return None,
        },
        _ => return None,
    };
    let member_file = match member {
        SemanticId::Member(key) => key.file_id,
        _ => model.file_id(),
    };
    let facts = model.file_facts_of(member_file)?;
    let member_def = facts.member_by_id(member)?;
    if member_def.key.name() != Some(key_name.as_str()) {
        return None;
    }
    let receiver_ty = model
        .type_of_decl(&receiver_decl)
        .unwrap_or(LuaType::Unknown);
    if matches!(receiver_ty, LuaType::Unknown | LuaType::Any) {
        return None;
    }
    // The receiver type must resolve that member (named type/generic instance), preventing unrelated calls from being misapplied to the current member.
    let key = LuaMemberKey::Name(key_name.into());
    model.member_type(&receiver_ty, &key)?;
    Some(Narrowing::NotNil)
}

fn direct_narrow_member_condition(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    cond: &LuaExpr,
    branch_is_true: bool,
) -> Option<Narrowing> {
    let LuaExpr::BinaryExpr(binary) = cond else {
        return None;
    };
    let op = binary.get_op_token()?.get_op();
    if !matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe) {
        return None;
    }
    let (left, right) = binary.get_exprs()?;
    let (index_expr, lit_expr) = match (left, right) {
        (LuaExpr::IndexExpr(index), LuaExpr::LiteralExpr(lit)) => (index, lit),
        (LuaExpr::LiteralExpr(lit), LuaExpr::IndexExpr(index)) => (index, lit),
        _ => return None,
    };
    if !member_access_matches(model, member, access, &index_expr) {
        return None;
    }
    let lit_ty = literal_type(&lit_expr)?;
    let keep_matching = if branch_is_true {
        op == BinaryOperator::OpEq
    } else {
        op != BinaryOperator::OpEq
    };
    Some(if keep_matching {
        Narrowing::EqualLiteral(lit_ty)
    } else {
        Narrowing::Remove(lit_ty)
    })
}

/// Whether the self return_cast receiver is a conditional expression like `a and b or c`.
/// Conditional expressions must be narrowed first before self return_cast is safe; a plain `local m = {}` can be used directly.
fn is_conditional_receiver(model: &SemanticModel, arg: &LuaExpr) -> bool {
    let LuaExpr::NameExpr(name_expr) = arg else {
        return false;
    };
    let Some(decl) = model.resolve_name(name_expr.get_position()) else {
        return false;
    };
    let SemanticId::Decl(decl_key) = &decl else {
        return false;
    };
    let Some(facts) = model.file_facts_of(decl_key.file_id) else {
        return false;
    };
    let Some(decl_info) = facts.decl_by_id(&decl) else {
        return false;
    };
    let Some(value_syntax) = decl_info.value_expr_syntax else {
        return false;
    };
    let Some(tree) = model.syntax_tree_of(decl_key.file_id) else {
        return false;
    };
    let Some(node) = value_syntax.to_node_from_root(&tree.get_red_root()) else {
        return false;
    };
    let Some(expr) = LuaExpr::cast(node) else {
        return false;
    };
    matches!(
        expr,
        LuaExpr::BinaryExpr(binary)
            if matches!(
                binary.get_op_token().map(|token| token.get_op()),
                Some(BinaryOperator::OpAnd | BinaryOperator::OpOr)
            )
    )
}

/// Follow local aliases / reexports to the declaration that actually owns the function body.
///
/// `return_cast` is attached to the function's signature (`---@return_cast` doc on the
/// closure/member). If the callee is a local alias such as `local is = test.is_callable`,
/// resolving the name alone only yields the local declaration, whose value is the `IndexExpr`,
/// not the closure. Trace initializer expressions until we find the original closure/member.
fn resolve_return_cast_origin(model: &SemanticModel, start: SemanticId) -> Option<SemanticId> {
    let mut current = start;
    let mut seen = HashSet::new();
    for _ in 0..16 {
        if !seen.insert(current.clone()) {
            return None;
        }
        let (file_id, value_syntax) = match &current {
            SemanticId::Decl(key) => {
                let decl = model.file_facts_of(key.file_id)?.decl_by_id(&current)?;
                (key.file_id, decl.value_expr_syntax?)
            }
            SemanticId::Member(key) => {
                let member = model.file_facts_of(key.file_id)?.member_by_id(&current)?;
                (key.file_id, member.value_syntax?)
            }
            _ => return Some(current),
        };
        let tree = model.syntax_tree_of(file_id)?;
        let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
        let expr = LuaExpr::cast(node)?;
        match expr {
            LuaExpr::ClosureExpr(_) => return Some(current),
            LuaExpr::NameExpr(name) => {
                let alias_model = model.model_for(file_id);
                current = alias_model.resolve_name(name.get_position())?;
            }
            LuaExpr::IndexExpr(index) => {
                let alias_model = model.model_for(file_id);
                current = alias_model
                    .resolve_member(&index)
                    .and_then(|r| r.member_id)?;
            }
            // A directly-invoked function expression or an unknown initializer cannot point to a
            // `---@return_cast` signature; keep the current id anyway so the existing lookup can
            // report no cast instead of silently treating the initializer as a closure.
            _ => return Some(current),
        }
    }
    None
}

/// Parse `---@return_cast name Type else Fallback` at the call site.
///
/// Results are cached per call syntax in the short-lived `SemanticModel`. Most calls
/// do not have a `return_cast`, so caching the negative result avoids repeatedly
/// resolving callees / scanning signatures for the same call during flow backtracking.
fn return_cast_for_call(
    model: &SemanticModel,
    call: &emmylua_parser::LuaCallExpr,
) -> Option<(LuaExpr, LuaType, Option<LuaType>, bool)> {
    let key = (model.file_id(), call.get_syntax_id());
    if let Some(cached) = model.cache.borrow().return_cast.get(&key) {
        return cached.clone();
    }
    let revision = model.cache.borrow().revision();
    let result = return_cast_for_call_uncached(model, call);
    model.cache.publish_if_complete(revision, |cache| {
        cache.return_cast.insert(key, result.clone());
    });
    result
}

fn return_cast_for_call_uncached(
    model: &SemanticModel,
    call: &emmylua_parser::LuaCallExpr,
) -> Option<(LuaExpr, LuaType, Option<LuaType>, bool)> {
    let prefix = call.get_prefix_expr()?;
    let callee_decl = match &prefix {
        LuaExpr::NameExpr(name) => model.resolve_name(name.get_position())?,
        LuaExpr::IndexExpr(index) => {
            let name = match index.get_index_key()? {
                emmylua_parser::LuaIndexKey::Name(n) => n.get_name_text().to_string(),
                emmylua_parser::LuaIndexKey::String(s) => s.get_value().to_string(),
                _ => return None,
            };
            model
                .resolve_member(index)
                .and_then(|r| r.member_id)
                .or_else(|| find_self_return_cast_member(model, &name))?
        }
        _ => return None,
    };
    let callee_decl = resolve_return_cast_origin(model, callee_decl)?;
    let (callee_file, closure_syntax) = match &callee_decl {
        SemanticId::Decl(key) => {
            let facts = model.file_facts_of(key.file_id)?;
            let decl = facts.decl_by_id(&callee_decl)?;
            (key.file_id, decl.value_expr_syntax?)
        }
        SemanticId::Member(key) => {
            let facts = model.file_facts_of(key.file_id)?;
            let member = facts.member_by_id(&callee_decl)?;
            (key.file_id, member.value_syntax?)
        }
        _ => return None,
    };
    let facts = model.file_facts_of(callee_file)?;
    let signature = facts
        .signatures
        .iter()
        .find(|signature| signature.closure_syntax == closure_syntax)?;
    let docs = signature.docs.as_ref()?;
    let return_cast = docs.return_cast.as_ref()?;
    // In a colon call `obj:m(x)`, self is the implicit receiver and is not in the args list;
    // `---@return_cast self ...` directly refers to the receiver.
    let is_self_cast = return_cast.name == "self" && call.is_colon_call();
    let param_index = if is_self_cast {
        0
    } else {
        signature
            .param_names
            .iter()
            .position(|name| name == &return_cast.name)?
    };
    let args: Vec<LuaExpr> = call.get_args_list()?.get_args().collect();
    let arg = if is_self_cast {
        // In `obj:m()`, self is the receiver, not the whole `obj:m` IndexExpr.
        match &prefix {
            LuaExpr::IndexExpr(index) => index.get_prefix_expr()?,
            other => other.clone(),
        }
    } else {
        args.get(param_index)?.clone()
    };
    let generics = docs.generic_params.as_slice();
    let cast_ty = model.doc_type_lua_in(callee_file, return_cast.cast, generics);
    let fallback_ty = return_cast
        .fallback
        .map(|syntax| model.doc_type_lua_in(callee_file, syntax, generics));
    Some((arg, cast_ty, fallback_ty, is_self_cast))
}

/// return_cast narrowing in boolean comparisons like `call == false` / `call ~= true`.
fn return_cast_bool_binary(
    model: &SemanticModel,
    left: &LuaExpr,
    right: &LuaExpr,
    op: BinaryOperator,
    branch_is_true: bool,
) -> Option<(LuaExpr, LuaType, bool)> {
    let (call, lit) = if let LuaExpr::CallExpr(call) = left {
        (call, right)
    } else if let LuaExpr::CallExpr(call) = right {
        (call, left)
    } else {
        return None;
    };
    let literal_bool = match lit {
        LuaExpr::LiteralExpr(l) => match l.get_literal() {
            Some(LuaLiteralToken::Bool(bool_token)) => Some(bool_token.is_true()),
            _ => None,
        },
        _ => None,
    };
    let literal_is_true = literal_bool?;
    let call_result_true = match op {
        BinaryOperator::OpEq => literal_is_true,
        BinaryOperator::OpNe => !literal_is_true,
        _ => return None,
    };
    let branch_call_true = if branch_is_true {
        call_result_true
    } else {
        !call_result_true
    };
    let (arg, cast_ty, fallback_ty, is_self) = return_cast_for_call(model, call)?;
    let ty = if branch_call_true {
        cast_ty
    } else {
        fallback_ty?
    };
    Some((arg, ty, is_self))
}

/// Boolean comparisons like `typeguard(x) == false` / `typeguard(x) ~= true`: when the comparison result
/// indicates the call itself is true, return the corresponding TypeGuard narrowing.
fn type_guard_bool_binary(
    model: &SemanticModel,
    left: &LuaExpr,
    right: &LuaExpr,
    op: BinaryOperator,
    branch_is_true: bool,
) -> Option<(LuaExpr, LuaType)> {
    let (call, lit) = if let LuaExpr::CallExpr(call) = left {
        (call, right)
    } else if let LuaExpr::CallExpr(call) = right {
        (call, left)
    } else {
        return None;
    };
    let literal_is_true = match lit {
        LuaExpr::LiteralExpr(l) => match l.get_literal() {
            Some(LuaLiteralToken::Bool(bool_token)) => bool_token.is_true(),
            _ => return None,
        },
        _ => return None,
    };
    let call_result_true = match op {
        BinaryOperator::OpEq => literal_is_true,
        BinaryOperator::OpNe => !literal_is_true,
        _ => return None,
    };
    let branch_call_true = if branch_is_true {
        call_result_true
    } else {
        !call_result_true
    };
    if !branch_call_true {
        return None;
    }
    type_guard_call_target(model, call)
}

/// Resolve the true-branch narrowing target from a call annotated `---@return TypeGuard<T>`.
/// Returns (guarded argument expression, narrowed type).
///
/// Deliberately does not fall back to `model.type_of_expr(call)`: type guards are themselves within flow backtracking,
/// so VM call-type inference would query the guarded variable's flow type again, causing nested backtracking across many guards.
/// Instead, project TypeGuard directly from the signature and lightly bind it to the argument corresponding to the generic parameter.
fn type_guard_call_target(
    model: &SemanticModel,
    call: &emmylua_parser::LuaCallExpr,
) -> Option<(LuaExpr, LuaType)> {
    // Prefer signature projection (does not trigger VM flow backtracking), ensuring consecutive guards don't accumulate backtracking from call-type evaluation.
    if let Some((file_id, _closure_syntax, signature)) = call_signature(model, call)
        && let Some(return_ty) = call_signature_return(model, call)
        && let Some(guard_ty) = match return_ty {
            LuaType::TypeGuard(inner) => Some((*inner).clone()),
            LuaType::Generic(generic) if generic.get_base_type_id().get_name() == "TypeGuard" => {
                generic.get_params().first().cloned()
            }
            _ => None,
        }
    {
        let guard_ty = resolve_type_guard_generic(model, file_id, call, &signature, guard_ty);
        let guard_ty = normalize_builtin_type(guard_ty);
        if !matches!(guard_ty, LuaType::Unknown | LuaType::Any) && !guard_ty.contain_tpl() {
            let arg = call.get_args_list()?.get_args().next()?;
            return Some((arg, guard_ty));
        }
    }
    // Fall back to VM binding when signature projection is insufficient (aliases through assignment chains, parameter function types, conditional generic aliases, etc.).
    let vm_ty = model.type_of_expr(call.get_syntax_id());
    let return_ty = if matches!(vm_ty, LuaType::Unknown) {
        call_signature_return(model, call).unwrap_or(vm_ty)
    } else {
        vm_ty
    };
    let guard_ty = match return_ty {
        LuaType::TypeGuard(inner) => Some((*inner).clone()),
        LuaType::Generic(generic) if generic.get_base_type_id().get_name() == "TypeGuard" => {
            generic.get_params().first().cloned()
        }
        _ => None,
    }?;
    let guard_ty = normalize_builtin_type(guard_ty);
    let arg = call.get_args_list()?.get_args().next()?;
    Some((arg, guard_ty))
}

/// If TypeGuard contains a function-level generic (`---@return TypeGuard<T>`), substitute the argument type corresponding to `T` in the signature.
/// Only reads literal / declaration types, so it does not trigger flow backtracking.
fn resolve_type_guard_generic(
    model: &SemanticModel,
    file_id: FileId,
    call: &emmylua_parser::LuaCallExpr,
    signature: &Signature,
    guard_ty: LuaType,
) -> LuaType {
    let (generic_index, generic_name, keep_literal) = match &guard_ty {
        LuaType::TplRef(tpl) => (
            match tpl.get_tpl_id() {
                GenericTplId::Type(idx) | GenericTplId::Func(idx) => idx as usize,
                _ => return guard_ty,
            },
            tpl.get_name().to_string(),
            tpl.is_const() || tpl.get_constraint().is_some(),
        ),
        LuaType::StrTplRef(str_tpl) => {
            let index = match str_tpl.get_tpl_id() {
                GenericTplId::Type(idx) | GenericTplId::Func(idx) => idx as usize,
                _ => return guard_ty,
            };
            (index, str_tpl.get_name().to_string(), false)
        }
        _ => return guard_ty,
    };
    let Some(docs) = signature.docs.as_ref() else {
        return guard_ty;
    };
    let Some(generic_param) = docs.generic_params.get(generic_index) else {
        return guard_ty;
    };
    // Find the parameter that uses this generic (`---@param type \`T\``), then substitute with the corresponding call-site argument.
    let generic_name = if generic_name.is_empty() {
        generic_param.name.as_str()
    } else {
        generic_name.as_str()
    };
    let Some(param_index) =
        signature
            .param_names
            .iter()
            .enumerate()
            .find_map(|(index, param_name)| {
                docs.param_types
                    .iter()
                    .find(|(name, _)| name == param_name)
                    .and_then(|(_, syntax)| {
                        let param_ty =
                            model.doc_type_lua_in(file_id, *syntax, &docs.generic_params);
                        // Type projection maps the same `T` to the same TplRef / StrTplRef.
                        let same_tpl = matches!(
                            &param_ty,
                            LuaType::TplRef(other) if other.get_name() == generic_name
                        ) || matches!(
                            &param_ty,
                            LuaType::StrTplRef(other) if other.get_name() == generic_name
                        ) || param_ty == guard_ty;
                        same_tpl.then_some(index)
                    })
            })
    else {
        return guard_ty;
    };
    let Some(arg) = call
        .get_args_list()
        .and_then(|list| list.get_args().nth(param_index))
    else {
        return guard_ty;
    };
    let arg_ty = match &arg {
        LuaExpr::NameExpr(name_expr) => model
            .resolve_name(name_expr.get_position())
            .and_then(|decl| model.type_of_decl(&decl))
            .unwrap_or_else(|| model.type_of_expr(arg.get_syntax_id())),
        _ => model.type_of_expr(arg.get_syntax_id()),
    };
    if keep_literal {
        arg_ty
    } else {
        widen_const(&arg_ty)
    }
}

/// Whether a call condition may relate to `decl`: an argument names that declaration, or the receiver of a colon call.
/// Used before call-style guard analysis to quickly skip unrelated ordinary calls like `enabled(...)`/`hi(...)`,
/// avoiding repeated VM call inference on large linear CFGs.
fn call_may_narrow_decl(
    model: &SemanticModel,
    call: &emmylua_parser::LuaCallExpr,
    decl: &SemanticId,
) -> bool {
    if call.is_colon_call()
        && let Some(prefix) = call.get_prefix_expr()
    {
        let receiver_matches = match &prefix {
            LuaExpr::NameExpr(name) => {
                model.resolve_name(name.get_position()).as_ref() == Some(decl)
            }
            LuaExpr::IndexExpr(index) => index.get_prefix_expr().is_some_and(|prefix| {
                matches!(&prefix, LuaExpr::NameExpr(name)
                    if model.resolve_name(name.get_position()).as_ref() == Some(decl))
            }),
            _ => false,
        };
        if receiver_matches {
            return true;
        }
    }
    call.get_args_list().is_some_and(|args| {
        args.get_args().any(|arg| {
            matches!(&arg, LuaExpr::NameExpr(name)
                if model.resolve_name(name.get_position()).as_ref() == Some(decl))
        })
    })
}

fn direct_narrow_condition(
    model: &SemanticModel,
    decl: &SemanticId,
    cond: &LuaExpr,
    has_prior_narrowing: bool,
) -> Option<Narrowing> {
    match cond {
        // Call guard `typeguard(x)` / `---@return TypeGuard<T>`: the true branch narrows the argument to T.
        LuaExpr::CallExpr(call) => {
            if !call_may_narrow_decl(model, call, decl) {
                return None;
            }
            // `---@return_cast name Type else Fallback`: narrow the corresponding argument on the true branch.
            if let Some((arg, cast_ty, _, is_self)) = return_cast_for_call(model, call) {
                if (!is_self || has_prior_narrowing || !is_conditional_receiver(model, &arg))
                    && let LuaExpr::NameExpr(arg_name) = &arg
                    && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
                {
                    return Some(Narrowing::Replace(cast_ty));
                }
            }
            // Only resolve TypeGuard when the guard call's argument really points to the current decl.
            // Otherwise ordinary conditions like `enabled(...)` fall back to VM call-type inference,
            // triggering repeated/nested flow backtracking for every unrelated condition on large linear fragments.
            let call_targets_decl = call
                .get_args_list()
                .and_then(|list| list.get_args().next())
                .is_some_and(|arg| {
                    matches!(&arg, LuaExpr::NameExpr(arg_name)
                        if model.resolve_name(arg_name.get_position()).as_ref() == Some(decl))
                });
            if call_targets_decl
                && let Some((arg, guard_ty)) = type_guard_call_target(model, call)
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(guard_ty));
            }
            None
        }
        LuaExpr::BinaryExpr(binary) => {
            let op = binary.get_op_token()?.get_op();
            let (left, right) = binary.get_exprs()?;
            // If the right result is always falsy, `a or b` can only be true when a is true.
            if op == BinaryOperator::OpOr && condition_branch_unreachable(model, &right, true) {
                return direct_narrow_condition(model, decl, &left, has_prior_narrowing);
            }
            // `x.kind == 'A'`: member discriminant narrowing.
            if matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe)
                && let Some((disc_decl, key, literal)) =
                    member_discriminant_from_binary(model, &left, &right)
                && &disc_decl == decl
            {
                return Some(Narrowing::MemberDiscriminant {
                    key,
                    literal,
                    keep_matching: op == BinaryOperator::OpEq,
                });
            }
            // `isX(v) == false` / `isX(v) ~= true` true branch → return_cast false branch.
            if let Some((arg, ty, is_self)) =
                return_cast_bool_binary(model, &left, &right, op, false)
                && (!is_self || has_prior_narrowing || !is_conditional_receiver(model, &arg))
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(ty));
            }
            // `typeguard(x) == true` / `typeguard(x) ~= false` true branch → TypeGuard true branch.
            if let Some((arg, guard_ty)) = type_guard_bool_binary(model, &left, &right, op, true)
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(guard_ty));
            }
            if let Some((tested, narrowing)) =
                direct_type_comparison(model, &left, &right, op, true)
                && &tested == decl
            {
                return Some(narrowing);
            }
            // `x == nil` → nil; `x ~= nil` → truthy (remove nil).
            if let LuaExpr::NameExpr(name_expr) = &left
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                && matches!(&right, LuaExpr::LiteralExpr(lit) if matches!(lit.get_literal(), Some(LuaLiteralToken::Nil(_))))
            {
                return Some(if op == BinaryOperator::OpEq {
                    Narrowing::EqualLiteral(LuaType::Nil)
                } else {
                    Narrowing::NotNil
                });
            }
            // `nil == x` / `nil ~= x`: symmetric handling for right-hand operand.
            if let LuaExpr::NameExpr(name_expr) = &right
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                && matches!(&left, LuaExpr::LiteralExpr(lit) if matches!(lit.get_literal(), Some(LuaLiteralToken::Nil(_))))
            {
                return Some(if op == BinaryOperator::OpEq {
                    Narrowing::EqualLiteral(LuaType::Nil)
                } else {
                    Narrowing::NotNil
                });
            }
            // `x == 1` / `x == "a"` / `x == true` → replace with the literal type on the true branch.
            if let LuaExpr::NameExpr(name_expr) = &left
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                && let LuaExpr::LiteralExpr(lit) = &right
                && let Some(lit_ty) = literal_type(lit)
            {
                return Some(if op == BinaryOperator::OpEq {
                    Narrowing::EqualLiteral(lit_ty)
                } else if op == BinaryOperator::OpNe {
                    Narrowing::Remove(lit_ty)
                } else {
                    return None;
                });
            }
            // Symmetric forms: `1 == x` / `"a" == x` / `true == x`.
            if let LuaExpr::NameExpr(name_expr) = &right
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                && let LuaExpr::LiteralExpr(lit) = &left
                && let Some(lit_ty) = literal_type(lit)
            {
                return Some(if op == BinaryOperator::OpEq {
                    Narrowing::EqualLiteral(lit_ty)
                } else if op == BinaryOperator::OpNe {
                    Narrowing::Remove(lit_ty)
                } else {
                    return None;
                });
            }
            // `x == y` / `x ~= y`: the true branch narrows the target variable to the other variable's current type.
            if matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe) {
                let other_expr = if let LuaExpr::NameExpr(name_expr) = &left
                    && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                {
                    Some(&right)
                } else if let LuaExpr::NameExpr(name_expr) = &right
                    && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                {
                    Some(&left)
                } else {
                    None
                };
                if let Some(other_expr) = other_expr {
                    let other_ty = match other_expr {
                        LuaExpr::NameExpr(other_name) => {
                            model.type_of_expr(other_name.get_syntax_id())
                        }
                        LuaExpr::IndexExpr(other_index) => model.type_of_expr_at(
                            other_index.get_syntax_id(),
                            other_index.get_range().start(),
                        ),
                        _ => return None,
                    };
                    if !matches!(other_ty, LuaType::Unknown) {
                        if op == BinaryOperator::OpEq {
                            // When the target is a known non-nullable type (e.g. method `self`), equality with another nullable value
                            // cannot equal nil, so keep only the non-nil components.
                            let decl_base = model.type_of_decl(decl).unwrap_or(LuaType::Unknown);
                            if other_ty.is_nullable() && !decl_base.is_nullable() {
                                return Some(Narrowing::Replace(remove_type(
                                    other_ty,
                                    &LuaType::Nil,
                                )));
                            }
                            if other_ty.as_integer_const().is_some() {
                                return Some(Narrowing::EqualLiteral(other_ty));
                            }
                            return Some(Narrowing::Replace(other_ty));
                        }
                        // `x ~= y` true only tells us x is not equal to some concrete value; when y is a wide type you cannot
                        // simply remove that wide type from x's type (two different strings can also be unequal).
                        if is_singleton_value_type(&other_ty) {
                            return Some(Narrowing::Remove(other_ty));
                        }
                    }
                }
            }
            None
        }
        // `not x` true → x is falsy; `#x` true (numeric for upper bound) → x is non-falsy.
        // `not isX(v)` true → return_cast's false branch (fallback).
        LuaExpr::UnaryExpr(unary) => {
            let op = unary.get_op_token()?.get_op();
            let inner = unary.get_expr()?;
            if op == UnaryOperator::OpNot
                && let LuaExpr::CallExpr(call) = &inner
                && let Some((arg, _, fallback_ty, is_self)) = return_cast_for_call(model, call)
                && (!is_self || has_prior_narrowing || !is_conditional_receiver(model, &arg))
                && let Some(fallback_ty) = fallback_ty
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(fallback_ty));
            }
            if op == UnaryOperator::OpNot
                && let LuaExpr::IndexExpr(index_expr) = &inner
            {
                let LuaExpr::NameExpr(name_expr) = index_expr.get_prefix_expr()? else {
                    return None;
                };
                if model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                    && let Some(key) = member_key_from_index_expr(model, index_expr)
                {
                    return Some(Narrowing::MemberTruthy {
                        key,
                        keep_matching: false,
                    });
                }
            }
            let LuaExpr::NameExpr(name_expr) = inner else {
                return None;
            };
            if model.resolve_name(name_expr.get_position()).as_ref() != Some(decl) {
                return None;
            }
            match op {
                UnaryOperator::OpNot => Some(Narrowing::Falsy),
                UnaryOperator::OpLen => Some(Narrowing::Truthy),
                _ => None,
            }
        }
        // Bare `x`: true branch → x truthy.
        LuaExpr::NameExpr(name_expr) => {
            if model.resolve_name(name_expr.get_position()).as_ref() == Some(decl) {
                Some(Narrowing::Truthy)
            } else {
                None
            }
        }
        // Dynamic member truthiness: `obj[key]` true branch → filter union by member truthiness.
        LuaExpr::IndexExpr(index_expr) => {
            let LuaExpr::NameExpr(name_expr) = index_expr.get_prefix_expr()? else {
                return None;
            };
            if model.resolve_name(name_expr.get_position()).as_ref() != Some(decl) {
                return None;
            }
            let key = member_key_from_index_expr(model, &index_expr)?;
            Some(Narrowing::MemberTruthy {
                key,
                keep_matching: true,
            })
        }
        _ => None,
    }
}

/// False-branch narrowing: `x == nil` false → remove nil; `not x` false → x true → truthy.
fn narrow_condition_false(
    model: &SemanticModel,
    tree: &FlowTree,
    decl: &SemanticId,
    cond_ptr: &emmylua_parser::LuaAstPtr<LuaExpr>,
    flow_id: FlowId,
    has_prior_narrowing: bool,
) -> Option<Narrowing> {
    let chunk = model.chunk()?;
    let cond = LuaExpr::cast(cond_ptr.to_node(&chunk)?.syntax().clone())?;
    if let Some(narrowing) = direct_narrow_condition_false(model, decl, &cond, has_prior_narrowing)
    {
        return Some(narrowing);
    }
    if let Some(narrowing) = array_len_condition(model, decl, &cond, false) {
        return Some(narrowing);
    }
    if let Some(narrowing) =
        alias_condition_narrowing(model, tree, decl, &cond, false, has_prior_narrowing)
    {
        return Some(narrowing);
    }
    correlated_narrowing_for_condition(model, tree, decl, &cond, false, flow_id)
}

fn direct_narrow_condition_false(
    model: &SemanticModel,
    decl: &SemanticId,
    cond: &LuaExpr,
    has_prior_narrowing: bool,
) -> Option<Narrowing> {
    match cond {
        // `x == nil` false → remove nil.
        LuaExpr::BinaryExpr(binary) => {
            let op = binary.get_op_token()?.get_op();
            let (left, right) = binary.get_exprs()?;
            // If the right result is always truthy, `a and b` can only be false when a is false.
            if op == BinaryOperator::OpAnd && condition_branch_unreachable(model, &right, false) {
                return direct_narrow_condition_false(model, decl, &left, has_prior_narrowing);
            }
            // `x.kind == 'A'` false: keep components different from the literal.
            if matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe)
                && let Some((disc_decl, key, literal)) =
                    member_discriminant_from_binary(model, &left, &right)
                && &disc_decl == decl
            {
                return Some(Narrowing::MemberDiscriminant {
                    key,
                    literal,
                    keep_matching: op != BinaryOperator::OpEq,
                });
            }
            // `isX(v) == false` / `isX(v) ~= true` false branch → return_cast true branch.
            if let Some((arg, ty, is_self)) =
                return_cast_bool_binary(model, &left, &right, op, false)
                && (!is_self || has_prior_narrowing || !is_conditional_receiver(model, &arg))
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(ty));
            }
            // `typeguard(x) == false` / `typeguard(x) ~= true` false branch → TypeGuard true branch.
            if let Some((arg, guard_ty)) = type_guard_bool_binary(model, &left, &right, op, false)
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(guard_ty));
            }
            if let Some((tested, narrowing)) =
                direct_type_comparison(model, &left, &right, op, false)
                && &tested == decl
            {
                return Some(narrowing);
            }
            if let LuaExpr::NameExpr(name_expr) = &left
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
            {
                if matches!(&right, LuaExpr::LiteralExpr(lit) if matches!(lit.get_literal(), Some(LuaLiteralToken::Nil(_))))
                {
                    return Some(match op {
                        BinaryOperator::OpEq => Narrowing::NotNil,
                        BinaryOperator::OpNe => Narrowing::EqualLiteral(LuaType::Nil),
                        _ => return None,
                    });
                }
                if let LuaExpr::LiteralExpr(lit) = &right
                    && let Some(lit_ty) = literal_type(lit)
                {
                    return Some(match op {
                        BinaryOperator::OpEq => Narrowing::Remove(lit_ty),
                        BinaryOperator::OpNe => Narrowing::EqualLiteral(lit_ty),
                        _ => return None,
                    });
                }
            }
            // Symmetric handling for `nil == x` / `nil ~= x` false branches.
            if let LuaExpr::NameExpr(name_expr) = &right
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                && matches!(&left, LuaExpr::LiteralExpr(lit) if matches!(lit.get_literal(), Some(LuaLiteralToken::Nil(_))))
            {
                return Some(match op {
                    BinaryOperator::OpEq => Narrowing::NotNil,
                    BinaryOperator::OpNe => Narrowing::EqualLiteral(LuaType::Nil),
                    _ => return None,
                });
            }
            // Symmetric forms: false branches of `1 == x` / `"a" == x`.
            if let LuaExpr::NameExpr(name_expr) = &right
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                && let LuaExpr::LiteralExpr(lit) = &left
                && let Some(lit_ty) = literal_type(lit)
            {
                return Some(match op {
                    BinaryOperator::OpEq => Narrowing::Remove(lit_ty),
                    BinaryOperator::OpNe => Narrowing::EqualLiteral(lit_ty),
                    _ => return None,
                });
            }
            // `x == y` / `x ~= y` false branch: narrow the target variable by reversing the other variable's current type.
            if matches!(op, BinaryOperator::OpEq | BinaryOperator::OpNe) {
                let other_expr = if let LuaExpr::NameExpr(name_expr) = &left
                    && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                {
                    Some(&right)
                } else if let LuaExpr::NameExpr(name_expr) = &right
                    && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                {
                    Some(&left)
                } else {
                    None
                };
                if let Some(other_expr) = other_expr {
                    let other_ty = match other_expr {
                        LuaExpr::NameExpr(other_name) => {
                            model.type_of_expr(other_name.get_syntax_id())
                        }
                        LuaExpr::IndexExpr(other_index) => model.type_of_expr_at(
                            other_index.get_syntax_id(),
                            other_index.get_range().start(),
                        ),
                        _ => return None,
                    };
                    if !matches!(other_ty, LuaType::Unknown) {
                        if op == BinaryOperator::OpNe {
                            if other_ty.as_integer_const().is_some() {
                                return Some(Narrowing::EqualLiteral(other_ty));
                            }
                            return Some(Narrowing::Replace(other_ty));
                        }
                        // Similarly, `x == y` false cannot remove y's wide type entirely from x.
                        if is_singleton_value_type(&other_ty) {
                            return Some(Narrowing::Remove(other_ty));
                        }
                    }
                }
            }
            None
        }
        // `not x` false → x true → truthy.
        // `not isX(v)` false → return_cast's true branch (cast).
        LuaExpr::UnaryExpr(unary) => {
            if unary.get_op_token()?.get_op() != UnaryOperator::OpNot {
                return None;
            }
            let inner = unary.get_expr()?;
            if let LuaExpr::CallExpr(call) = &inner
                && let Some((arg, cast_ty, _, is_self)) = return_cast_for_call(model, call)
                && (!is_self || has_prior_narrowing || !is_conditional_receiver(model, &arg))
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(cast_ty));
            }
            if let LuaExpr::CallExpr(call) = &inner
                && let Some((arg, guard_ty)) = type_guard_call_target(model, call)
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Replace(guard_ty));
            }
            if let LuaExpr::IndexExpr(index_expr) = &inner {
                let LuaExpr::NameExpr(name_expr) = index_expr.get_prefix_expr()? else {
                    return None;
                };
                if model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
                    && let Some(key) = member_key_from_index_expr(model, index_expr)
                {
                    return Some(Narrowing::MemberTruthy {
                        key,
                        keep_matching: true,
                    });
                }
            }
            if let LuaExpr::NameExpr(name_expr) = inner
                && model.resolve_name(name_expr.get_position()).as_ref() == Some(decl)
            {
                return Some(Narrowing::Truthy);
            }
            None
        }
        // Bare `x` false → x falsy.
        LuaExpr::NameExpr(name_expr) => {
            if model.resolve_name(name_expr.get_position()).as_ref() == Some(decl) {
                Some(Narrowing::Falsy)
            } else {
                None
            }
        }
        // Dynamic member truthiness false branch: `obj[key]` false → keep components where the member is falsy.
        LuaExpr::IndexExpr(index_expr) => {
            let LuaExpr::NameExpr(name_expr) = index_expr.get_prefix_expr()? else {
                return None;
            };
            if model.resolve_name(name_expr.get_position()).as_ref() != Some(decl) {
                return None;
            }
            let key = member_key_from_index_expr(model, &index_expr)?;
            Some(Narrowing::MemberTruthy {
                key,
                keep_matching: false,
            })
        }
        // `---@return_cast name Type else Fallback`: the false branch prefers fallback;
        // when there is no fallback, remove the cast type (compatible with old behavior).
        LuaExpr::CallExpr(call) => {
            if let Some((arg, cast_ty, fallback_ty, is_self)) = return_cast_for_call(model, call)
                && (!is_self || has_prior_narrowing || !is_conditional_receiver(model, &arg))
                && let LuaExpr::NameExpr(arg_name) = &arg
                && model.resolve_name(arg_name.get_position()).as_ref() == Some(decl)
            {
                if let Some(fallback_ty) = fallback_ty {
                    return Some(Narrowing::Replace(fallback_ty));
                }
                if !matches!(cast_ty, LuaType::Unknown) {
                    return Some(Narrowing::Remove(cast_ty));
                }
            }
            None
        }
        _ => None,
    }
}

/// Remove falsy components (false / nil).
///
/// A truthy test on a definitely falsy type is unreachable. When filtering
/// other types, keep `Unknown` as the fallback if no components remain.
fn remove_falsy(ty: LuaType) -> LuaType {
    if ty.is_never() || ty.is_always_falsy() {
        return LuaType::Never;
    }
    let filtered = ty.filter_components(|component| {
        !matches!(
            component,
            LuaType::Nil
                | LuaType::Boolean
                | LuaType::BooleanConst(false)
                | LuaType::DocBooleanConst(false)
        )
    });
    if filtered.is_never() {
        LuaType::Unknown
    } else {
        filtered
    }
}

/// Remove truthy components (keep only false / nil).
fn remove_truthy(ty: LuaType) -> LuaType {
    if ty.is_never() {
        return ty;
    }
    let filtered = ty.filter_components(|component| {
        matches!(
            component,
            LuaType::Nil | LuaType::BooleanConst(false) | LuaType::DocBooleanConst(false)
        )
    });
    if filtered.is_never() {
        LuaType::Unknown
    } else {
        filtered
    }
}

/// Whether `component` should be removed by `removed` (including `integer <: number`, literals <: base types).
fn type_is_removed_by(component: &LuaType, removed: &LuaType) -> bool {
    if component == removed || component.same_integer_value(removed) {
        return true;
    }
    matches!(
        (component, removed),
        (
            LuaType::Integer | LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_),
            LuaType::Number,
        ) | (
            LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) | LuaType::FlagConst(..),
            LuaType::Integer
        ) | (
            LuaType::StringConst(_) | LuaType::DocStringConst(_),
            LuaType::String
        ) | (
            LuaType::BooleanConst(_) | LuaType::DocBooleanConst(_),
            LuaType::Boolean
        )
    )
}

/// Remove the specified components from a type (when `removed` is a union, remove all its components).
fn remove_type(ty: LuaType, removed: &LuaType) -> LuaType {
    if ty.is_never() {
        return ty;
    }
    let filtered = ty.filter_components(|component| {
        !removed
            .components()
            .any(|removed| type_is_removed_by(component, removed))
    });
    if filtered.is_never() {
        LuaType::Unknown
    } else {
        filtered
    }
}

/// Literal expression → literal type (for comparison guards).
fn literal_type(lit: &emmylua_parser::LuaLiteralExpr) -> Option<LuaType> {
    match lit.get_literal()? {
        LuaLiteralToken::Nil(_) => Some(LuaType::Nil),
        LuaLiteralToken::Bool(bool_token) => Some(LuaType::BooleanConst(bool_token.is_true())),
        LuaLiteralToken::String(str_token) => Some(LuaType::StringConst(
            smol_str::SmolStr::new(str_token.get_value()).into(),
        )),
        LuaLiteralToken::Number(num_token) => match num_token.get_number_value() {
            emmylua_parser::NumberResult::Int(i) => Some(LuaType::IntegerConst(i)),
            _ => Some(LuaType::Number),
        },
        _ => None,
    }
}

/// Whether a type is a "single-value type": `nil`, or a concrete string/integer/boolean constant.
/// Used for variable equality/inequality guards: only when the other side is a single value can false branches / inequality true branches safely "remove that type".
fn is_singleton_value_type(ty: &LuaType) -> bool {
    matches!(
        ty,
        LuaType::Nil
            | LuaType::StringConst(_)
            | LuaType::DocStringConst(_)
            | LuaType::IntegerConst(_)
            | LuaType::DocIntegerConst(_)
            | LuaType::FlagConst(..)
            | LuaType::BooleanConst(_)
            | LuaType::DocBooleanConst(_)
    )
}

/// Whether `prefix` is more specific than `base`, suitable for member projection.
/// Note: `type_check` treats source unions as "passes if any component is compatible";
/// here every component of the union must be compatible, avoiding `LeftFoo|LeftBar` projecting to `LeftFoo`.
fn member_type_more_specific(model: &SemanticModel, prefix: &LuaType, base: &LuaType) -> bool {
    // A reaching table value names a particular allocation. A compatible
    // table from the receiver's initializer can be a different allocation.
    if is_singleton_value_type(base) || matches!(base, LuaType::TableConst(_)) {
        return prefix == base;
    }
    if matches!(prefix, LuaType::TableConst(_))
        && let LuaType::Union(union) = base
        && union
            .iter()
            .any(|ty| matches!(ty, LuaType::TableConst(_)) && ty != prefix)
    {
        return false;
    }
    match (prefix, base) {
        (LuaType::Union(prefix_union), LuaType::Union(base_union)) => {
            prefix_union.iter().all(|component| {
                base_union
                    .iter()
                    .any(|base| model.type_check(component, base))
            })
        }
        (LuaType::Union(prefix_union), _) => prefix_union
            .iter()
            .all(|component| model.type_check(component, base)),
        (_, LuaType::Union(base_union)) => {
            base_union.iter().any(|base| model.type_check(prefix, base))
        }
        _ => model.type_check(prefix, base),
    }
}

/// Primitive type name → `LuaType` (the name returned by `type()`).
fn primitive_type_from_name(name: &str) -> Option<LuaType> {
    Some(match name {
        "nil" => LuaType::Nil,
        "boolean" => LuaType::Boolean,
        "number" => LuaType::Number,
        "string" => LuaType::String,
        "table" => LuaType::Table,
        "function" => LuaType::Function,
        "userdata" => LuaType::Userdata,
        "thread" => LuaType::Thread,
        _ => return None,
    })
}

/// Normalize built-in type references like `Ref("string")` to the corresponding primitive `LuaType`.
fn normalize_builtin_type(ty: LuaType) -> LuaType {
    match &ty {
        LuaType::Ref(id) | LuaType::Def(id) => {
            primitive_type_from_name(id.get_name()).unwrap_or(ty)
        }
        _ => ty,
    }
}

/// Filter a union by `type(x)`'s primitive: `keep_matching=true` keeps components compatible with `primitive`,
/// `false` keeps incompatible components (true branch of `type(x) ~= 'table'`).
fn filter_type_by_primitive(
    model: &SemanticModel,
    ty: LuaType,
    primitive: &LuaType,
    keep_matching: bool,
) -> LuaType {
    if matches!(ty, LuaType::Any | LuaType::Unknown) {
        // `any` should still narrow to `table` in the true branch of `type(x)=='table'`.
        return if keep_matching { primitive.clone() } else { ty };
    }
    let components: Vec<LuaType> = match ty {
        LuaType::Union(union) => union.into_vec(),
        other => vec![other],
    };
    let mut kept = Vec::new();
    for component in components {
        // Aliases need to be expanded to their target union before filtering, otherwise `alias = string|string[]`
        // would incorrectly keep the whole alias in the `type(x)=='string'` branch.
        if let LuaType::Ref(id) | LuaType::Def(id) = &component {
            if let Some(def) = model.type_def_of(id)
                && def.kind == TypeDefKind::Alias
                && let Some(target) = model.alias_target(&def)
            {
                // Single-target aliases (e.g. `---@alias MyFun fun(): string[]`) keep the named alias:
                // expanding directly to DocFunction would lose the "this is an alias" information callers need (e.g. pcall error slots).
                if !matches!(target, LuaType::Union(_) | LuaType::MultiLineUnion(_))
                    && component_matches_primitive(model, &component, primitive)
                {
                    kept.push(component.clone());
                    continue;
                }
                let expanded = filter_type_by_primitive(model, target, primitive, keep_matching);
                match expanded {
                    LuaType::Unknown => {}
                    LuaType::Union(union) => kept.extend(union.into_vec()),
                    other => kept.push(other),
                }
                continue;
            }
        }
        let matched = component_matches_primitive(model, &component, primitive);
        if matched == keep_matching {
            kept.push(component);
        }
    }
    LuaType::union(kept)
}

/// Member discriminant narrowing: when `x.kind == 'A'`, filter union components by whether their member type overlaps the literal.
fn filter_type_by_member_discriminant(
    model: &SemanticModel,
    ty: LuaType,
    key: &LuaMemberKey,
    literal: &LuaType,
    keep_matching: bool,
) -> LuaType {
    let components: Vec<LuaType> = match ty {
        LuaType::Union(union) => union.into_vec(),
        other => vec![other],
    };
    let mut kept = Vec::new();
    for component in components {
        if let LuaType::Ref(id) | LuaType::Def(id) = &component {
            if let Some(def) = model.type_def_of(id)
                && def.kind == TypeDefKind::Alias
                && let Some(target) = model.alias_target(&def)
            {
                let expanded =
                    filter_type_by_member_discriminant(model, target, key, literal, keep_matching);
                // Member discriminant should keep the original named type (`Ref(A)`) rather than expanding into an anonymous object.
                // `Never` means the alias is completely excluded under this branch.
                if !matches!(expanded, LuaType::Unknown | LuaType::Never) {
                    kept.push(component);
                }
                continue;
            }
        }
        let matched = model
            .member_type(&component, key)
            .map(|member_ty| types_may_overlap(member_ty, literal.clone()))
            .unwrap_or(false);
        if matched == keep_matching {
            kept.push(component);
        }
    }
    LuaType::union(kept)
}

/// Dynamic member truthiness narrowing: when `obj[key]` is true, keep union components whose member is truthy;
/// when false, keep falsy (nil/false) components.
fn filter_type_by_member_truthiness(
    model: &SemanticModel,
    ty: LuaType,
    key: &LuaMemberKey,
    keep_matching: bool,
) -> LuaType {
    let components: Vec<LuaType> = match ty {
        LuaType::Union(union) => union.into_vec(),
        other => vec![other],
    };
    let mut kept = Vec::new();
    for component in components {
        if let LuaType::Ref(id) | LuaType::Def(id) = &component {
            if let Some(def) = model.type_def_of(id)
                && def.kind == TypeDefKind::Alias
                && let Some(target) = model.alias_target(&def)
            {
                let expanded = filter_type_by_member_truthiness(model, target, key, keep_matching);
                if !matches!(expanded, LuaType::Unknown | LuaType::Never) {
                    kept.push(component);
                }
                continue;
            }
        }
        let member_ty = match model.member_type(&component, key) {
            Some(member_ty) => member_ty,
            None if !model.has_closed_member_surface(&component) => {
                // Open table types may gain the field at runtime; their truthiness
                // is unknown, so keep the component on both narrowing branches.
                kept.push(component);
                continue;
            }
            // Missing member on a closed named type is equivalent to nil:
            // `obj.missing` is false.
            None => LuaType::Nil,
        };
        let truthy = type_is_truthy(&member_ty);
        if truthy == keep_matching {
            kept.push(component);
        }
    }
    LuaType::union(kept)
}

fn type_is_truthy(ty: &LuaType) -> bool {
    !ty.components().all(|component| {
        matches!(
            component,
            LuaType::Nil | LuaType::BooleanConst(false) | LuaType::DocBooleanConst(false)
        )
    })
}

fn component_matches_primitive(
    model: &SemanticModel,
    component: &LuaType,
    primitive: &LuaType,
) -> bool {
    if component == primitive {
        return true;
    }
    // A function generic parameter `T` projects to `Ref(Global("T"))` with no actual type definition;
    // in that case check the `---@generic T: table` constraint to decide if it counts as table-compatible.
    if let LuaType::Ref(id) | LuaType::Def(id) = component {
        if model.type_def_of(id).is_none()
            && let Some(constraint_ty) = generic_param_constraint_type(model, id.get_name())
        {
            return component_matches_primitive(model, &constraint_ty, primitive);
        }
    }
    if let LuaType::TplRef(tpl) = component {
        if let Some(constraint_ty) = generic_param_constraint_type(model, tpl.get_name()) {
            return component_matches_primitive(model, &constraint_ty, primitive);
        }
    }
    if matches!(
        (component, primitive),
        (
            LuaType::Integer | LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_),
            LuaType::Number | LuaType::Integer,
        ) | (
            LuaType::StringConst(_) | LuaType::DocStringConst(_),
            LuaType::String,
        ) | (
            LuaType::BooleanConst(_) | LuaType::DocBooleanConst(_),
            LuaType::Boolean,
        )
    ) {
        return true;
    }
    // `---@enum` types represent member values (numbers/strings), not runtime tables;
    // even if the `---@enum` table itself is a table, `type(x) == 'table'` cannot keep enum member values.
    if *primitive == LuaType::Table
        && let LuaType::Ref(id) | LuaType::Def(id) = component
        && let Some(def) = model.type_def_of(id)
        && def.kind == TypeDefKind::Enum
    {
        return false;
    }
    if *primitive == LuaType::Table
        && let LuaType::Ref(id) | LuaType::Def(id) = component
        && let Some(def) = model.type_def_of(id)
        && def.kind == TypeDefKind::Class
        && [
            LuaType::Userdata,
            LuaType::Number,
            LuaType::String,
            LuaType::Boolean,
            LuaType::Function,
            LuaType::Thread,
        ]
        .iter()
        .any(|base| model.type_check(component, base))
    {
        return false;
    }
    model.type_check(component, primitive)
}

/// Find the `---@generic T: ...` constraint type in the current file's function signatures.
fn generic_param_constraint_type(model: &SemanticModel, name: &str) -> Option<LuaType> {
    let facts = model.file_facts()?;
    let file_id = model.file_id();
    for (signature, param) in facts.generic_param_constraints(name) {
        let Some(constraint_syntax) = param.constraint else {
            continue;
        };
        let Some(docs) = signature.docs.as_ref() else {
            continue;
        };
        return Some(model.doc_type_lua_in(file_id, constraint_syntax, &docs.generic_params));
    }
    None
}

/// Whether a condition expression may narrow `decl`: the condition names that declaration, or a discriminant variable sharing
/// its multi-return source (return_overload correlated narrowing). Used to safely skip CFG branches unrelated to the target declaration
/// during branch merges, avoiding exponential expansion on large linear fragments.
fn condition_may_narrow_decl(
    model: &SemanticModel,
    tree: &FlowTree,
    decl: &SemanticId,
    cond_ptr: &emmylua_parser::LuaAstPtr<LuaExpr>,
) -> bool {
    let Some(cond) = flow_condition_expr(model, cond_ptr) else {
        return false;
    };
    let mut decls = Vec::new();
    collect_condition_name_decls(model, &cond, &mut decls);
    decls
        .iter()
        .any(|d| d == decl || tree.has_shared_multi_return_refs(d, decl))
}

/// Compute the "local" nearest common predecessor of a group of branches: each branch follows Single predecessors until the first
/// Multiple or the start. For a simple if/else diamond, the common predecessor is the node containing that Multiple.
/// This differs from `FlowTree::get_nearest_common_antecedent`, which collects all predecessors back to the file start
/// and costs O(chain length) per merge on large linear fragments.
fn local_merge_common(tree: &FlowTree, branches: &[FlowId]) -> Option<FlowId> {
    let common_for = |start: FlowId| -> Option<FlowId> {
        let mut current = start;
        let mut visited = HashSet::new();
        loop {
            #[cfg(test)]
            flow_metrics::record_branch_scan_step();
            if !visited.insert(current) {
                return None;
            }
            let node = tree.get_flow_node(current)?;
            match node.antecedent.as_ref()? {
                FlowAntecedent::Single(next) => current = *next,
                FlowAntecedent::Multiple(_) => return Some(current),
            }
        }
    };
    let first = common_for(*branches.first()?)?;
    branches
        .iter()
        .skip(1)
        .all(|branch| common_for(*branch) == Some(first))
        .then_some(first)
}

/// Whether the linear branch from `start` to `stop` (excluding `stop`, the common predecessor) has no effect on `decl`.
/// No effect means: no assignment to `decl`, no guard/cast that may narrow `decl`, and no call that definitely does not return.
fn decl_branch_is_pure(
    model: &SemanticModel,
    tree: &FlowTree,
    decl: &SemanticId,
    purpose: &DeclTracePurpose,
    start: FlowId,
    stop: FlowId,
) -> bool {
    let mut current = start;
    let mut visited = HashSet::new();
    loop {
        if current == stop {
            return true;
        }
        #[cfg(test)]
        flow_metrics::record_branch_scan_step();
        if !visited.insert(current) {
            return false;
        }
        let Some(node) = tree.get_flow_node(current) else {
            return false;
        };
        match &node.kind {
            FlowNodeKind::Assignment(_) | FlowNodeKind::ImplFunc(_) => {
                if match purpose {
                    DeclTracePurpose::ReadValue => matches!(node.kind, FlowNodeKind::Assignment(_)),
                    DeclTracePurpose::AssignTarget(_) => false,
                    DeclTracePurpose::ReadContract(_) | DeclTracePurpose::OriginalSignatures(_) => {
                        true
                    }
                } && tree.get_flow_effects(current).iter().any(
                    |effect| matches!(effect, FlowEffect::AssignDecl { decl: d, .. } if d == decl),
                ) {
                    return false;
                }
            }
            FlowNodeKind::TrueCondition(cond_ptr) | FlowNodeKind::FalseCondition(cond_ptr) => {
                if match purpose {
                    DeclTracePurpose::ReadValue | DeclTracePurpose::ReadContract(_) => {
                        condition_may_narrow_decl(model, tree, decl, cond_ptr)
                    }
                    DeclTracePurpose::AssignTarget(_) => false,
                    DeclTracePurpose::OriginalSignatures(_) => flow_condition_expr(model, cond_ptr)
                        .is_some_and(|cond| {
                            original_condition_unreachable(
                                model,
                                tree,
                                cond,
                                matches!(node.kind, FlowNodeKind::TrueCondition(_)),
                            )
                        }),
                } {
                    return false;
                }
            }
            FlowNodeKind::CallExprStat(call_stat_ptr) => {
                if match purpose {
                    DeclTracePurpose::ReadValue
                    | DeclTracePurpose::ReadContract(_)
                    | DeclTracePurpose::AssignTarget(_) => {
                        call_stat_returns_never(model, call_stat_ptr)
                    }
                    DeclTracePurpose::OriginalSignatures(_) => {
                        unchanged_call_returns_never(model, tree, call_stat_ptr)
                    }
                } {
                    return false;
                }
            }
            FlowNodeKind::TagCast(_) | FlowNodeKind::AsCast(_) => {
                return false;
            }
            FlowNodeKind::Unreachable
                if matches!(purpose, DeclTracePurpose::OriginalSignatures(_)) =>
            {
                return false;
            }
            _ => {}
        }
        match node.antecedent.as_ref() {
            Some(FlowAntecedent::Single(next)) => current = *next,
            Some(FlowAntecedent::Multiple(_)) | None => return false,
        }
    }
}

fn walk_decl(
    model: &SemanticModel,
    decl: &SemanticId,
    tree: &FlowTree,
    antecedent: Option<&FlowAntecedent>,
    purpose: &DeclTracePurpose,
    mode: TraceMode,
    visited: &mut HashSet<FlowId>,
    path: &mut PathState,
    walk_depth: usize,
) -> Option<LuaType> {
    if walk_depth >= MAX_FLOW_WALK_DEPTH {
        // Budget exhausted: stop expanding branches and use the base value
        // narrowed by the guards collected on this path.
        return decl_trace_base(model, decl, purpose, path);
    }
    match antecedent {
        // Backtracked to the start: use the declaration type as the base and apply guards / casts collected on the path.
        None => decl_trace_base(model, decl, purpose, path),
        Some(FlowAntecedent::Single(next)) => trace_decl(
            model,
            decl,
            tree,
            *next,
            purpose,
            mode,
            visited,
            path,
            walk_depth + 1,
        ),
        Some(FlowAntecedent::Multiple(multi_id)) => {
            // Branch merge: each branch backtracks independently (visited / path must not be shared across branches).
            // Value reads take the union; assignment targets take the intersection — casts unique to one branch do not leak after the merge,
            // while casts present on both sides before the merge are retained.
            let branches = tree.get_multi_antecedents(*multi_id)?;
            // If all branches before merging into the next common predecessor have no effect on the target declaration, there is no need to expand
            // branch by branch: they all produce the same type, so just continue along the common predecessor. This avoids 2^N exponential
            // backtracking from large linear `if` fragments (where each branch is just an ordinary call/unrelated guard).
            if let Some(common) = local_merge_common(tree, branches)
                && branches
                    .iter()
                    .all(|branch| decl_branch_is_pure(model, tree, decl, purpose, *branch, common))
            {
                return trace_decl(
                    model,
                    decl,
                    tree,
                    common,
                    purpose,
                    mode,
                    visited,
                    path,
                    walk_depth + 1,
                );
            }
            let mut merged = LuaType::Unknown;
            let branch_mode = TraceMode::MergeBranch;
            for branch in branches {
                let mut branch_visited = visited.clone();
                let mut branch_path = path.clone();
                if let Some(branch_ty) = trace_decl(
                    model,
                    decl,
                    tree,
                    *branch,
                    purpose,
                    branch_mode,
                    &mut branch_visited,
                    &mut branch_path,
                    walk_depth + 1,
                ) {
                    if branch_ty.is_never() {
                        continue;
                    }
                    merged = match purpose {
                        DeclTracePurpose::OriginalSignatures(_) => {
                            // This is a set of surviving signatures. Keep each seed
                            // member once; ordinary type widening is not needed.
                            match (merged, branch_ty) {
                                (LuaType::Unknown, ty) | (ty, LuaType::Unknown) => ty,
                                (left, right) => LuaType::from_vec(vec![left, right]),
                            }
                        }
                        DeclTracePurpose::ReadValue | DeclTracePurpose::ReadContract(_) => {
                            merge_types(merged, branch_ty)
                        }
                        DeclTracePurpose::AssignTarget(_) => intersect_types(merged, branch_ty),
                    };
                }
            }
            Some(merged)
        }
    }
}

/// Whether the linear branch from `start` to `stop` (excluding `stop`) has no effect on member `member`.
fn member_branch_is_pure(
    model: &SemanticModel,
    tree: &FlowTree,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    start: FlowId,
    stop: FlowId,
) -> bool {
    let mut current = start;
    let mut visited = HashSet::new();
    loop {
        if current == stop {
            return true;
        }
        #[cfg(test)]
        flow_metrics::record_branch_scan_step();
        if !visited.insert(current) {
            return false;
        }
        let Some(node) = tree.get_flow_node(current) else {
            return false;
        };
        match &node.kind {
            FlowNodeKind::Assignment(_) => {
                if tree.get_flow_effects(current).iter().any(|effect| {
                    matches!(
                        effect,
                        FlowEffect::AssignMember {
                            member: assigned_member,
                            ..
                        } if assigned_member == member
                    )
                }) || member_write_match(model, tree, current, member, access, None)
                    != MemberWrite::Unrelated
                {
                    return false;
                }
            }
            FlowNodeKind::TrueCondition(cond) | FlowNodeKind::FalseCondition(cond) => {
                if let Some(access) = access
                    && let Some(cond) = flow_condition_expr(model, cond)
                    && cond
                        .syntax()
                        .descendants()
                        .filter_map(LuaIndexExpr::cast)
                        .any(|index| {
                            same_member_access(
                                model,
                                &LuaExpr::IndexExpr(access.clone()),
                                &LuaExpr::IndexExpr(index),
                            )
                        })
                {
                    return false;
                }
            }
            FlowNodeKind::TagCast(_) | FlowNodeKind::AsCast(_) => return false,
            _ => {}
        }
        match node.antecedent.as_ref() {
            Some(FlowAntecedent::Single(next)) => current = *next,
            Some(FlowAntecedent::Multiple(_)) | None => return false,
        }
    }
}

fn walk_member(
    model: &SemanticModel,
    member: &SemanticId,
    access: Option<&LuaIndexExpr>,
    tree: &FlowTree,
    antecedent: Option<&FlowAntecedent>,
    visited: &mut HashSet<FlowId>,
    path: &mut PathState,
    walk_depth: usize,
) -> MemberTrace {
    if walk_depth >= MAX_FLOW_WALK_DEPTH {
        // Budget exhausted: stop expanding branches and use the base member
        // value narrowed by the casts/guards collected on this path.
        return Ok(flow_member_value_type(model, member).map(|ty| finalize(model, ty, path)));
    }
    match antecedent {
        // Backtracked to the start: use the member's declaration type as the base and apply cast widening collected on the path.
        None => Ok(flow_member_value_type(model, member).map(|ty| finalize(model, ty, path))),
        Some(FlowAntecedent::Single(next)) => trace_member(
            model,
            member,
            access,
            tree,
            *next,
            visited,
            path,
            walk_depth + 1,
        ),
        Some(FlowAntecedent::Multiple(multi_id)) => {
            let Some(branches) = tree.get_multi_antecedents(*multi_id) else {
                return Ok(None);
            };
            if let Some(common) = local_merge_common(tree, branches)
                && branches.iter().all(|branch| {
                    member_branch_is_pure(model, tree, member, access, *branch, common)
                })
            {
                return trace_member(
                    model,
                    member,
                    access,
                    tree,
                    common,
                    visited,
                    path,
                    walk_depth + 1,
                );
            }
            let mut merged = LuaType::Unknown;
            for branch in branches {
                let mut branch_visited = visited.clone();
                let mut branch_path = path.clone();
                if let Some(branch_ty) = trace_member(
                    model,
                    member,
                    access,
                    tree,
                    *branch,
                    &mut branch_visited,
                    &mut branch_path,
                    walk_depth + 1,
                )? {
                    merged = merge_types(merged, branch_ty);
                }
            }
            Ok(Some(merged))
        }
    }
}

impl PathState {
    fn push_narrowing(&mut self, mut narrowing: Narrowing) {
        if let Narrowing::Correlated(incoming) = &mut narrowing {
            incoming.sort_by_key(|constraint| {
                (constraint.call.get_range().start(), constraint.return_index)
            });
            if let Some(Narrowing::Correlated(existing)) = self
                .narrowings
                .iter_mut()
                .find(|n| matches!(n, Narrowing::Correlated(_)))
            {
                // Keep possible rows, not guard history. Conflicting guards share
                // one empty row set instead of creating a new cache key per route.
                for constraint in incoming {
                    if let Some(prior) = existing.iter_mut().find(|prior| {
                        prior.call == constraint.call
                            && prior.return_index == constraint.return_index
                    }) {
                        prior.rows.retain(|(index, _)| {
                            constraint
                                .rows
                                .binary_search_by_key(index, |(other, _)| *other)
                                .is_ok()
                        });
                    } else {
                        existing.push(constraint.clone());
                    }
                }
                existing.sort_by_key(|constraint| {
                    (constraint.call.get_range().start(), constraint.return_index)
                });
                return;
            }
        }
        self.narrowings.push(narrowing);
    }

    fn for_origin(&self, reference: Option<&semantic_db::flow::DeclMultiReturnRef>) -> Self {
        let mut path = self.clone();
        path.narrowings.retain_mut(|narrowing| {
            if let Narrowing::Correlated(constraints) = narrowing {
                constraints.retain(|constraint| {
                    reference.is_some_and(|reference| {
                        constraint.call == reference.call_expr.get_syntax_id()
                            && constraint.return_index == reference.return_index
                    })
                });
                !constraints.is_empty()
            } else {
                true
            }
        });
        path
    }
}

/// Whether two types may overlap (used for return_overload discriminant slot matching).
fn types_may_overlap(left: LuaType, right: LuaType) -> bool {
    if matches!(left, LuaType::Unknown | LuaType::Any)
        || matches!(right, LuaType::Unknown | LuaType::Any)
    {
        return true;
    }
    let inter = narrow_intersect_types(left, right);
    !inter.is_never() && !matches!(inter, LuaType::Unknown)
}

/// Intersection with primitive subtyping (`integer <: number`, literals <: base types).
fn narrow_intersect_types(left: LuaType, right: LuaType) -> LuaType {
    let base = intersect_types(left.clone(), right.clone());
    if !matches!(base, LuaType::Unknown) {
        return base;
    }
    match (&left, &right) {
        (LuaType::Integer, LuaType::Number) | (LuaType::Number, LuaType::Integer) => {
            LuaType::Integer
        }
        (
            LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) | LuaType::FlagConst(..),
            LuaType::Integer | LuaType::Number,
        )
        | (
            LuaType::Integer | LuaType::Number,
            LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) | LuaType::FlagConst(..),
        ) => left,
        (LuaType::StringConst(_) | LuaType::DocStringConst(_), LuaType::String)
        | (LuaType::String, LuaType::StringConst(_) | LuaType::DocStringConst(_)) => left,
        (LuaType::BooleanConst(_) | LuaType::DocBooleanConst(_), LuaType::Boolean)
        | (LuaType::Boolean, LuaType::BooleanConst(_) | LuaType::DocBooleanConst(_)) => left,
        _ => base,
    }
}

/// Intersection of two types (`Unknown` is the identity; unions expand and take common components).
fn intersect_types(left: LuaType, right: LuaType) -> LuaType {
    if left == right {
        return left;
    }
    let left_components: Vec<LuaType> = match left {
        LuaType::Unknown => return right,
        LuaType::Union(union) => union.into_vec(),
        other => vec![other],
    };
    let right_components: Vec<LuaType> = match right {
        LuaType::Unknown => return merge_components(left_components),
        LuaType::Union(union) => union.into_vec(),
        other => vec![other],
    };
    let common: Vec<LuaType> = left_components
        .into_iter()
        .filter(|component| {
            right_components
                .iter()
                .any(|right| component == right || component.same_integer_value(right))
        })
        .collect();
    merge_components(common)
}

fn merge_components(types: Vec<LuaType>) -> LuaType {
    if types.is_empty() {
        LuaType::Unknown
    } else {
        LuaType::union(types)
    }
}

/// Union of two types (`Unknown` is the absorbing element; unions expand and deduplicate).
fn merge_types(left: LuaType, right: LuaType) -> LuaType {
    if left == right {
        return left;
    }
    // Unreachable branches do not participate in the union: `never | T = T`.
    if left.is_never() {
        return right;
    }
    if right.is_never() {
        return left;
    }
    let mut candidates: Vec<LuaType> = Vec::new();
    for ty in [left, right] {
        match ty {
            LuaType::Unknown => {}
            LuaType::Union(union) => candidates.extend(union.iter().cloned()),
            other => candidates.push(other),
        }
    }
    let mut types: Vec<LuaType> = Vec::new();
    for ty in candidates {
        // Wider base types absorb their constant/narrower type subsets (`"a" | string` → `string`).
        if types.iter().any(|existing| type_is_broader(existing, &ty)) {
            continue;
        }
        types.retain(|existing| !type_is_broader(&ty, existing));
        types.push(ty);
    }
    if types.is_empty() {
        LuaType::Unknown
    } else {
        LuaType::union(types)
    }
}

fn type_is_broader(broad: &LuaType, narrow: &LuaType) -> bool {
    matches!(
        (broad, narrow),
        (LuaType::String, LuaType::StringConst(_))
            | (LuaType::String, LuaType::DocStringConst(_))
            | (LuaType::Integer, LuaType::IntegerConst(_))
            | (LuaType::Integer, LuaType::DocIntegerConst(_))
            | (LuaType::Integer, LuaType::Number)
            | (LuaType::Number, LuaType::Integer)
            | (LuaType::Number, LuaType::IntegerConst(_))
            | (LuaType::Number, LuaType::DocIntegerConst(_))
            | (LuaType::Number, LuaType::FloatConst(_))
            | (LuaType::Boolean, LuaType::BooleanConst(_))
            | (LuaType::Boolean, LuaType::DocBooleanConst(_))
            | (LuaType::Table, LuaType::TableConst(_))
            | (LuaType::Table, LuaType::Array(_))
            | (LuaType::Table, LuaType::Object(_))
            | (LuaType::Table, LuaType::Tuple(_))
            | (LuaType::Function, LuaType::DocFunction(_))
            | (LuaType::Function, LuaType::Signature(_))
    )
}

/// Test-only counters for the flow fast paths and fallback trace work.
///
/// Thread-local, and test-only. The harness runs tests in parallel, so
/// process-global counters let unrelated tests inflate the values between a
/// `reset()` and the assertion — that made the `p4_5` guards fail intermittently
/// while the rest of the suite passed. Test instrumentation has no business in
/// shipped code, so none of this reaches a production build.
#[cfg(test)]
pub(crate) mod flow_metrics {
    use std::cell::Cell;

    thread_local! {
        static COUNTERS: Cell<FlowCounters> = const { Cell::new(FlowCounters::ZERO) };
    }

    #[derive(Clone, Copy)]
    struct FlowCounters {
        trace_steps: u64,
        branch_scan_steps: u64,
        original_trace_work: u64,
        callable_stability_checks: u64,
        fast_decl_hits: u64,
        fast_member_hits: u64,
        fast_target_hits: u64,
        trace_decl_entries: u64,
        correlated_row_work: u64,
        return_rows_built: u64,
    }

    impl FlowCounters {
        const ZERO: Self = Self {
            trace_steps: 0,
            branch_scan_steps: 0,
            original_trace_work: 0,
            callable_stability_checks: 0,
            fast_decl_hits: 0,
            fast_member_hits: 0,
            fast_target_hits: 0,
            trace_decl_entries: 0,
            correlated_row_work: 0,
            return_rows_built: 0,
        };
    }

    fn bump(update: impl Fn(&mut FlowCounters)) {
        COUNTERS.with(|counters| {
            let mut current = counters.get();
            update(&mut current);
            counters.set(current);
        });
    }

    pub(crate) fn record_callable_stability_check() {
        bump(|c| c.callable_stability_checks += 1);
    }
    pub(crate) fn callable_stability_checks() -> u64 {
        COUNTERS.with(|c| c.get().callable_stability_checks)
    }

    pub(crate) fn record_original_trace_work(work: u64) {
        bump(|c| c.original_trace_work += work);
    }

    pub(crate) fn original_trace_work() -> u64 {
        COUNTERS.with(|c| c.get().original_trace_work)
    }

    pub(crate) fn record_trace_step() {
        bump(|c| c.trace_steps += 1);
    }

    pub(crate) fn record_correlated_row_work(work: u64) {
        bump(|c| c.correlated_row_work += work);
    }

    pub(crate) fn correlated_row_work() -> u64 {
        COUNTERS.with(|c| c.get().correlated_row_work)
    }

    pub(crate) fn record_return_rows_built(rows: u64) {
        bump(|c| c.return_rows_built += rows);
    }

    pub(crate) fn return_rows_built() -> u64 {
        COUNTERS.with(|c| c.get().return_rows_built)
    }

    pub(crate) fn record_branch_scan_step() {
        bump(|c| c.branch_scan_steps += 1);
    }

    pub(crate) fn branch_scan_steps() -> u64 {
        COUNTERS.with(|c| c.get().branch_scan_steps)
    }

    pub(crate) fn record_fast_decl_hit() {
        bump(|c| c.fast_decl_hits += 1);
    }

    pub(crate) fn record_fast_member_hit() {
        bump(|c| c.fast_member_hits += 1);
    }

    pub(crate) fn record_fast_target_hit() {
        bump(|c| c.fast_target_hits += 1);
    }

    /// Entries into the uncached declaration walk. A chain of N guards that repeat
    /// one nested index expression in a condition list used to enter it ~2^N
    /// times, so the counter detects a return to that blow-up without hanging the
    /// test run on the wall clock.
    pub(crate) fn record_trace_decl_entry() {
        bump(|c| c.trace_decl_entries += 1);
    }

    pub(crate) fn reset() {
        COUNTERS.with(|counters| counters.set(FlowCounters::ZERO));
    }

    /// Number of uncached declaration-walk entries since the last [`reset`].
    pub(crate) fn trace_decl_entries() -> u64 {
        COUNTERS.with(|c| c.get().trace_decl_entries)
    }

    pub(crate) fn trace_steps() -> u64 {
        COUNTERS.with(|c| c.get().trace_steps)
    }

    #[allow(unused)]
    pub(crate) fn fast_path_hits() -> u64 {
        COUNTERS.with(|c| {
            let c = c.get();
            c.fast_decl_hits + c.fast_member_hits + c.fast_target_hits
        })
    }

    #[allow(unused)]
    pub(crate) fn fast_decl_hits() -> u64 {
        COUNTERS.with(|c| c.get().fast_decl_hits)
    }

    #[allow(unused)]
    pub(crate) fn fast_member_hits() -> u64 {
        COUNTERS.with(|c| c.get().fast_member_hits)
    }
}
