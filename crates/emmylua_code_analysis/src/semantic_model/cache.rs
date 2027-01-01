//! Request-local cache shared across `SemanticModel` file views.
//!
//! A root model and its `model_for` views share one cache. Recursion state is
//! represented by `CacheEntry::InProgress` so re-entry checks stay O(1).

use super::LazyCache;
use super::SemanticModel;
use super::flags::{FlagEnum, FlagWrites};
use super::flow;
use super::type_check;
use hashbrown::{HashMap, HashSet};
use std::cell::Cell;
use std::rc::Rc;

use emmylua_parser::{LuaExpr, LuaSyntaxId};
use rowan::TextSize;
use smol_str::SmolStr;

use crate::member_key::LuaMemberKey;
use crate::semantic_db::MemberList;
use crate::semantic_db::def::SemanticId;
use crate::semantic_db::flow::FlowId;
use crate::{FileId, LuaFunctionType, LuaType, LuaTypeDeclId, LuaTypeNode};

use super::infer::unify::TplBindings;
use super::member::MemberInfo;
use super::{CallSiteAnalysis, ResolvedMember};
use crate::IndexInfo;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum BuiltinKey {
    Expression(LuaSyntaxId),
    Flow(SemanticId, FlowId),
    /// All writes, seeded by the point value or the declaration initializer.
    Declaration(SemanticId, Option<FlowId>),
    /// Standard global value before any workspace writes.
    InitialGlobal(SmolStr),
}

impl SemanticModel<'_> {
    /// An unfinished semantic dependency cannot prove either outcome.
    pub(crate) fn require_complete<T>(
        &self,
        query: impl FnOnce() -> T,
    ) -> Result<T, type_check::TypeCheckFailReason> {
        let revision = self.cache.borrow().revision();
        let result = query();
        let cache = self.cache.borrow();
        if cache.evaluation_exhausted {
            Err(type_check::TypeCheckFailReason::TooComplex)
        } else if cache.is_complete(revision) {
            Ok(result)
        } else {
            Err(type_check::TypeCheckFailReason::Unresolved)
        }
    }
}

/// Keep provisional memo entries while dependent queries still need them.
/// Discard them at the outer query boundary so the next query can retry.
#[must_use = "keep the scope alive until the query finishes"]
pub(super) struct QueryCacheScope<'a> {
    cache: &'a LazyCache,
    revision: u64,
}

impl<'a> QueryCacheScope<'a> {
    pub(super) fn new(cache: &'a LazyCache) -> Self {
        let mut state = cache.borrow_mut();
        if state.query_depth == 0 {
            state.evaluation_work = 0;
            state.evaluation_exhausted = false;
            state.evaluation_origin = None;
        }
        state.query_depth += 1;
        Self {
            cache,
            revision: state.revision(),
        }
    }
}

/// Share the resource budget across alias evaluation and type comparisons.
/// Queue-driven recursion uses the work budget. Nested semantic queries also
/// have a stack guard. Exhaustion is reported separately from type mismatch.
pub(super) struct TypeEvaluationScope<'a> {
    query: QueryCacheScope<'a>,
}

impl<'a> TypeEvaluationScope<'a> {
    pub(super) const MAX_TYPE_VISITS: usize = 1_000_000;
    pub(super) const MAX_EVALUATION_DEPTH: usize = 64;

    /// Enter a nested evaluation sharing the enclosing query's remaining work.
    /// Exhausted work or excessive semantic nesting records an incomplete
    /// evaluation before returning `None`; a fresh outer query resets the budget.
    pub(super) fn new(cache: &'a LazyCache) -> Option<Self> {
        let query = QueryCacheScope::new(cache);
        let mut state = cache.borrow_mut();
        if state.evaluation_depth >= Self::MAX_EVALUATION_DEPTH || state.evaluation_exhausted {
            state.exhaust_evaluation();
            return None;
        }
        state.evaluation_depth += 1;
        Some(Self { query })
    }

    /// Charge the types inspected or rebuilt by one evaluator operation.
    pub(super) fn visit(&self, ty: &LuaType) -> bool {
        let mut cache = self.query.cache.borrow_mut();
        if cache.evaluation_origin.is_none() {
            cache.evaluation_origin = match ty {
                LuaType::Ref(id) | LuaType::Def(id) => Some(id.clone()),
                LuaType::Generic(generic) => Some(generic.get_base_type_id()),
                _ => None,
            };
        }
        let mut pending = vec![ty];
        while let Some(ty) = pending.pop() {
            if cache.evaluation_exhausted || cache.evaluation_work >= Self::MAX_TYPE_VISITS {
                cache.exhaust_evaluation();
                return false;
            }
            cache.evaluation_work += 1;
            ty.push_direct_children(&mut pending);
        }
        true
    }
}

impl Drop for TypeEvaluationScope<'_> {
    fn drop(&mut self) {
        self.query.cache.borrow_mut().evaluation_depth -= 1;
    }
}

impl Drop for QueryCacheScope<'_> {
    fn drop(&mut self) {
        let mut cache = self.cache.borrow_mut();
        cache.query_depth -= 1;
        if cache.query_depth == 0 && !cache.is_complete(self.revision) {
            cache.discard_provisional();
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum CacheEntry<T> {
    InProgress,
    Ready(T),
    /// An unfinished result reused only within the current outer query.
    Provisional(T),
}

impl<T> CacheEntry<T> {
    fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    pub(crate) fn finish(value: T, complete: bool) -> Self {
        if complete {
            Self::Ready(value)
        } else {
            Self::Provisional(value)
        }
    }

    /// An unfinished comparison must not become proof of either outcome.
    pub(crate) fn get_complete<'a>(&'a self, cache: &SemanticLocalCache) -> Option<&'a T> {
        if let Self::Ready(value) = self {
            Some(value)
        } else {
            cache.mark_incomplete();
            None
        }
    }

    pub(crate) fn get<'a>(&'a self, cache: &SemanticLocalCache) -> Option<&'a T> {
        match self {
            Self::Ready(value) => Some(value),
            Self::InProgress => {
                cache.mark_incomplete();
                None
            }
            Self::Provisional(value) => {
                cache.mark_incomplete();
                Some(value)
            }
        }
    }

    /// Base expression/declaration/member inference uses empty recursive reads
    /// as seeds (for example, `value = value or {}`). Preserve that rule while
    /// propagating provisional results from dependent semantic queries.
    pub(crate) fn get_inference_seed<'a>(&'a self, cache: &SemanticLocalCache) -> Option<&'a T> {
        if matches!(self, Self::InProgress) {
            None
        } else {
            self.get(cache)
        }
    }
}

/// Immutable signature projection supplied by the caller. Equality includes the
/// generic bindings and whether the caller included the main signature.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct OriginalSignatures {
    pub(super) closure: LuaSyntaxId,
    pub(super) signatures: Rc<Vec<LuaFunctionType>>,
}

/// Declaration queries supported by the shared flow walk.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum DeclTracePurpose {
    ReadValue,
    /// Use this contract with guards and casts, without assignment types.
    /// The seed is part of the key because globals can combine several declarations.
    ReadContract(LuaType),
    /// Use the supplied contract (or declaration type) and casts, without assignments or guards.
    AssignTarget(Option<LuaType>),
    OriginalSignatures(OriginalSignatures),
}

/// Syntax facts used to choose a safe return-type query for a local function.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalCallableFlow {
    Reassigned,
    Unchanged,
    /// The value is unchanged, but a named cast can change its exposed type.
    Cast,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum TraceSubject {
    Decl {
        decl: SemanticId,
        purpose: DeclTracePurpose,
        merge_branch: bool,
        correlations: Vec<TraceCorrelation>,
    },
    Member {
        member: SemanticId,
        access: Option<LuaSyntaxId>,
        ignore_guards: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TraceCorrelation {
    pub(crate) call: LuaSyntaxId,
    pub(crate) return_index: usize,
    pub(crate) rows: Vec<(usize, LuaType)>,
    pub(crate) candidates: LuaType,
}

/// Memo key for one flow-trace state outside a cycle: `(file, subject, flow node)`.
/// Original-signature traces keep incoming PathState empty and memoize each
/// node's transfer during unwind, so a cached node never contains later casts.
///
/// Ordinary incoming guards and casts apply after reading the memo. Declaration
/// correlations are part of the subject: assignments can invalidate them.
/// Nodes on a cycle keep the uncached walk because they depend on visited nodes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TraceStateKey {
    pub(crate) file_id: FileId,
    pub(crate) subject: TraceSubject,
    pub(crate) flow_id: u32,
}

#[derive(Default)]
pub(crate) struct TypeDefCache {
    /// None 表示尚未计算, Some 空列表表示已知没有父类型.
    pub(crate) base_types: Option<Vec<LuaType>>,
}

#[derive(Default)]
pub(crate) struct SemanticLocalCache {
    /// Changes whenever a query reads an unfinished dependency. Most queries
    /// use this to decide whether a result can be cached. Type comparisons
    /// track completeness in their result, including discarded alternatives.
    incomplete_revision: Cell<u64>,
    query_depth: usize,
    evaluation_depth: usize,
    evaluation_work: usize,
    pub(crate) evaluation_exhausted: bool,
    evaluation_origin: Option<LuaTypeDeclId>,
    pub(crate) evaluation_errors: HashSet<Option<LuaTypeDeclId>>,
    /// Closure returns depend on the VM environment: track active queries only.
    pub(crate) closure_return_in_progress: HashSet<(FileId, LuaSyntaxId)>,
    pub(crate) expr_type: HashMap<(FileId, LuaSyntaxId), CacheEntry<LuaType>>,
    pub(crate) decl_type: HashMap<(FileId, SemanticId), CacheEntry<Option<LuaType>>>,
    pub(crate) member_type: HashMap<(FileId, SemanticId), CacheEntry<Option<LuaType>>>,
    pub(crate) resolve_member: HashMap<(FileId, LuaSyntaxId), Option<ResolvedMember>>,
    pub(crate) expr_type_at:
        HashMap<(FileId, LuaSyntaxId, TextSize, flow::ExprCastMode), CacheEntry<LuaType>>,
    /// Cast-bearing flow bindings on the node and its ancestors, nearest first.
    pub(crate) expr_cast_flows: HashMap<(FileId, LuaSyntaxId), Rc<Vec<FlowId>>>,
    pub(crate) resolve_name: HashMap<(FileId, TextSize), Option<SemanticId>>,
    /// Builtin identity at each read and declaration/flow state.
    pub(crate) builtin_function: HashMap<(FileId, BuiltinKey), Option<SmolStr>>,
    /// Whether all writes to a local occur in its own closure.
    pub(crate) builtin_local_writes: HashMap<(FileId, SemanticId), bool>,
    pub(crate) callable_local_flow: HashMap<(FileId, SemanticId), LocalCallableFlow>,
    pub(crate) resolve_owner_set: HashMap<SemanticId, Vec<SemanticId>>,
    pub(crate) member_type_at: HashMap<(FileId, SemanticId, TextSize), LuaType>,
    pub(crate) flow_decl: HashMap<(FileId, SemanticId, FlowId), LuaType>,
    pub(super) assignment_reachable: HashMap<(FileId, FlowId), CacheEntry<bool>>,
    /// The replacement type when it can be used to project fields.
    pub(super) receiver_replacement:
        HashMap<(FileId, FlowId, SemanticId), CacheEntry<Option<LuaType>>>,
    /// Whole-function, syntax-only check for the local-table last-element proof.
    pub(crate) array_length_stable: HashMap<(FileId, SemanticId), bool>,
    /// Memoized declaration/member-trace states for flow nodes outside a cycle. See
    /// [`TraceStateKey`] for why the path may be omitted from the key.
    pub(crate) trace_state: HashMap<TraceStateKey, CacheEntry<Option<LuaType>>>,
    pub(crate) correlated_narrowing:
        HashMap<(FileId, SemanticId, LuaSyntaxId, bool, FlowId), Vec<TraceCorrelation>>,
    pub(super) return_overload_rows:
        HashMap<(FileId, LuaSyntaxId), CacheEntry<Option<Rc<flow::ReturnOverloadRows>>>>,
    /// Fast negative/positive cache for `---@return_cast` lookup by call syntax.
    /// Most calls do not have `return_cast`, so caching the `None` result avoids
    /// repeatedly resolving callees and scanning signatures for the same call.
    pub(crate) return_cast:
        HashMap<(FileId, LuaSyntaxId), Option<(LuaExpr, LuaType, Option<LuaType>, bool)>>,
    pub(crate) callable_candidates: HashMap<(FileId, LuaSyntaxId), Vec<LuaFunctionType>>,
    pub(crate) call_site: HashMap<(FileId, LuaSyntaxId), CallSiteAnalysis>,
    pub(crate) call_site_signatures:
        HashMap<(FileId, LuaSyntaxId), Vec<(LuaFunctionType, TplBindings)>>,
    pub(crate) index_infos: HashMap<(FileId, LuaType), CacheEntry<Vec<IndexInfo>>>,
    pub(crate) member_infos: HashMap<(FileId, LuaType), Vec<MemberInfo>>,
    pub(crate) members_of_owner: HashMap<SemanticId, MemberList>,
    pub(crate) members_of_owner_named: HashMap<(SemanticId, SmolStr), MemberList>,
    pub(crate) member_info: HashMap<(FileId, LuaType, LuaMemberKey), Option<MemberInfo>>,
    pub(crate) type_check: HashMap<(FileId, LuaType, LuaType, bool), CacheEntry<bool>>,
    pub(crate) callable_functions: HashMap<(FileId, LuaType), Vec<LuaFunctionType>>,
    /// Active alias instances, shared with queries called during expansion.
    pub(crate) expanding_aliases: HashSet<LuaType>,
    pub(crate) alias_targets: HashMap<SemanticId, CacheEntry<Option<LuaType>>>,
    pub(crate) alias_heads: HashMap<(FileId, LuaType), CacheEntry<Option<LuaType>>>,
    pub(crate) type_defs: HashMap<LuaTypeDeclId, TypeDefCache>,
    pub(super) flag_writes: HashMap<FileId, Rc<FlagWrites>>,
    pub(crate) flag_enums: HashMap<SemanticId, Option<Rc<FlagEnum>>>,
}

impl SemanticLocalCache {
    fn exhaust_evaluation(&mut self) {
        self.evaluation_exhausted = true;
        self.evaluation_errors
            .insert(self.evaluation_origin.clone());
        self.mark_incomplete();
    }

    fn discard_provisional(&mut self) {
        self.expr_type.retain(|_, entry| entry.is_ready());
        self.decl_type.retain(|_, entry| entry.is_ready());
        self.index_infos.retain(|_, entry| entry.is_ready());
        self.member_type.retain(|_, entry| entry.is_ready());
        self.expr_type_at.retain(|_, entry| entry.is_ready());
        self.assignment_reachable
            .retain(|_, entry| entry.is_ready());
        self.receiver_replacement
            .retain(|_, entry| entry.is_ready());
        self.trace_state.retain(|_, entry| entry.is_ready());
        self.return_overload_rows
            .retain(|_, entry| entry.is_ready());
        self.type_check.retain(|_, entry| entry.is_ready());
        self.alias_targets.retain(|_, entry| entry.is_ready());
        self.alias_heads.retain(|_, entry| entry.is_ready());
    }

    pub(crate) fn revision(&self) -> u64 {
        self.incomplete_revision.get()
    }

    pub(crate) fn mark_incomplete(&self) {
        self.incomplete_revision
            .set(self.incomplete_revision.get().wrapping_add(1));
    }

    pub(crate) fn is_complete(&self, revision: u64) -> bool {
        self.revision() == revision
    }
}
