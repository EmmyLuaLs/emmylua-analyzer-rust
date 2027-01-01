//! # FileFacts: the minimal per-file fact arena
//!
//! Only stores raw facts that require whole-file inspection: declarations + lexical scopes + type definitions.
//! Everything else (types, resolution, narrowing) is node-keyed queries.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use emmylua_parser::{
    BinaryOperator, LuaAssignStat, LuaAst, LuaAstNode, LuaAstToken, LuaBlock, LuaCallExpr,
    LuaChunk, LuaClosureExpr, LuaComment, LuaDocDescriptionOwner, LuaDocFieldKey,
    LuaDocGenericDeclList, LuaDocTag, LuaDocTagAttributeUse, LuaDocTagDiagnostic, LuaDocTagField,
    LuaDocType, LuaDocTypeFlag, LuaExpr, LuaFuncStat, LuaIfClauseStat, LuaIndexExpr, LuaIndexKey,
    LuaLiteralExpr, LuaLiteralToken, LuaLocalStat, LuaNameExpr, LuaNameToken, LuaStat, LuaSyntaxId,
    LuaSyntaxKind, LuaTableExpr, LuaTableField, LuaVarExpr, LuaVersionCondition, NumberResult,
    UnaryOperator,
};
use rowan::{TextRange, TextSize, WalkEvent};
use smol_str::SmolStr;

use crate::DiagnosticCode;
use crate::FileId;
use crate::semantic_db::def::SignatureReturnCast;
use crate::semantic_db::types::exact_integer;

use super::index::{Bucket, build_buckets, find_bucket};

use super::def::operator::is_operator_name;
use super::def::{
    AccessPath, ConstructorAttribute, ConstructorReturnMode, Decl, DeclKind, DocGenericParam,
    LuaMemberKey, Member, MemberSource, MemberUse, ModuleExport, ModuleVisibility, NameUse,
    OperatorDef, Scope, ScopeChild, ScopeKind, SemanticId, Signature, SignatureDoc, TypeDef,
    TypeDefFlags, TypeDefKind, TypeScope, TypeVisibility,
};
use crate::WorkspaceId;
use emmylua_parser::VisibilityKind;

/// `---@diagnostic disable[-next-line|-line]` annotation: affected range + disabled code (None = all).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticDisable {
    pub range: TextRange,
    pub code: Option<DiagnosticCode>,
}

/// Whether a doc-comment owner declares a function value (and therefore an
/// `---@overload` tag belongs to its signature, not to a surrounding class).
fn doc_owner_has_function_value(owner: &LuaAst) -> bool {
    match owner {
        LuaAst::LuaFuncStat(_) | LuaAst::LuaLocalFuncStat(_) => true,
        LuaAst::LuaLocalStat(stat) => stat
            .get_value_exprs()
            .any(|expr| matches!(expr, LuaExpr::ClosureExpr(_))),
        LuaAst::LuaAssignStat(stat) => {
            let (_, exprs) = stat.get_var_and_expr_list();
            exprs
                .iter()
                .any(|expr| matches!(expr, LuaExpr::ClosureExpr(_)))
        }
        _ => false,
    }
}

/// Doc annotation usage error (consumed by analyze_error checker; currently only `@field` without a `@class` context).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotationError {
    pub range: TextRange,
    pub message: SmolStr,
}

impl DiagnosticDisable {
    /// Same semantics as the old `DiagnosticAction::is_match(disable=true)`: ranges intersect and codes match.
    pub fn matches(&self, range: &TextRange, code: &DiagnosticCode) -> bool {
        if self.range.intersect(*range).is_none() {
            return false;
        }
        match &self.code {
            Some(disable_code) => disable_code == code,
            None => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFacts {
    pub file_id: FileId,
    pub decls: Vec<Decl>,
    pub scopes: Vec<Scope>,
    pub type_defs: Vec<TypeDef>,
    pub members: Vec<Member>,
    pub name_uses: Vec<NameUse>,
    /// All index-expression use sites in the file (`a.b` / `arr[1]` / `t[k]`).
    /// For on-demand cross-file reference index resolution, avoiding cross-file resolve during FileFacts.
    pub member_uses: Vec<MemberUse>,
    pub signatures: Vec<Signature>,
    pub module_export: ModuleExport,
    /// Module export visibility (`---@meta no-require` → Hide; export target `---@internal/@public` tags).
    pub module_visibility: ModuleVisibility,
    /// Whether the file contains `---@meta`.
    pub is_meta: bool,
    /// Module-level `---@version` conditions (require visibility filtered by runtime version).
    pub version_conds: Vec<LuaVersionCondition>,
    /// `---@operator add(Vector): Vector` operator overloads.
    pub operators: Vec<OperatorDef>,
    /// `---@namespace foo`: namespace prefix for file types.
    pub namespace: Option<SmolStr>,
    /// `---@using bar`: qualified namespace list used during type resolution.
    pub usings: Vec<SmolStr>,
    /// `---@diagnostic disable-next-line/disable-line/disable` annotations (range-matched).
    pub diagnostic_disables: Vec<DiagnosticDisable>,
    /// File-level `---@diagnostic disable: code` (all codes when the code list is empty).
    pub file_diagnostic_disabled: HashSet<DiagnosticCode>,
    /// File-level `---@diagnostic enable: code` (force-enable, overriding global config disables).
    pub file_diagnostic_enabled: HashSet<DiagnosticCode>,
    /// Doc annotation usage errors (`@field` must be under a `@class`, etc.).
    pub annotation_errors: Vec<AnnotationError>,
    /// Generic parameter names declared without a constraint anywhere in this file.
    unconstrained_generic_names: HashSet<SmolStr>,
    /// Declared constraints for generic parameter names in this file
    /// (`(signature index, generic-param index)`).
    generic_param_constraints_by_name: HashMap<SmolStr, Vec<(usize, usize)>>,

    // Buckets / indexes
    name_use_by_start: Vec<(TextSize, usize)>,
    decl_by_range_start: Vec<(TextSize, usize)>,
    member_by_range_start: Vec<(TextSize, usize)>,
    visible_decls_by_name: HashMap<SmolStr, Vec<VisibleDeclEntry>>,
    decl_by_name: Vec<Bucket<SmolStr>>,
    decl_by_id: HashMap<SemanticId, usize>,
    member_by_id: HashMap<SemanticId, usize>,
    member_use_by_syntax: HashMap<LuaSyntaxId, usize>,
    members_by_receiver: HashMap<AccessPath, HashMap<LuaMemberKey, Vec<usize>>>,
    member_by_value_syntax: HashMap<LuaSyntaxId, usize>,
    type_def_by_id: HashMap<SemanticId, usize>,
    members_by_owner: HashMap<SemanticId, Vec<usize>>,
    members_by_owner_name: HashMap<(SemanticId, SmolStr), Vec<usize>>,
    members_by_name: HashMap<SmolStr, Vec<usize>>,
    type_def_by_full_name: HashMap<SmolStr, usize>,
    type_def_by_name: HashMap<SmolStr, usize>,
    type_defs_by_name_end: Vec<(TextSize, usize)>,
    type_defs_by_owner_syntax: HashMap<LuaSyntaxId, Vec<usize>>,
    decl_by_value_syntax: HashMap<LuaSyntaxId, usize>,
    decl_by_value_range: HashMap<TextRange, usize>,
    decls_by_owner_syntax: HashMap<LuaSyntaxId, Vec<usize>>,
    members_by_owner_syntax: HashMap<LuaSyntaxId, Vec<usize>>,
    signature_by_closure: HashMap<LuaSyntaxId, usize>,
    signature_by_position: HashMap<TextSize, usize>,
    /// `setmetatable(table, meta)` calls in declaration or member initializers:
    /// `(first-arg range, first-arg syntax, metatable-value syntax)`.
    setmetatable_calls: Vec<(TextRange, LuaSyntaxId, LuaSyntaxId)>,
    operator_by_owner_name: HashMap<(SemanticId, SmolStr), usize>,
    field_member_by_type_name: HashMap<(SemanticId, SmolStr), usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VisibleDeclEntry {
    visible_from: TextSize,
    visibility_end: TextSize,
    index: usize,
}

impl FileFacts {
    pub fn decl(&self, index: usize) -> Option<&Decl> {
        self.decls.get(index)
    }

    pub fn decl_by_id(&self, id: &SemanticId) -> Option<&Decl> {
        let index = self.decl_by_id.get(id)?;
        self.decls.get(*index)
    }

    pub fn member(&self, index: usize) -> Option<&Member> {
        self.members.get(index)
    }

    /// Finds the `NameUse` whose token range contains `offset`.
    ///
    /// Uses the precomputed start-sorted index instead of scanning all name uses.
    pub fn name_use_at_offset(&self, offset: TextSize) -> Option<&NameUse> {
        let idx = self
            .name_use_by_start
            .partition_point(|(start, _)| *start <= offset);
        for (_, index) in self.name_use_by_start[..idx].iter().rev() {
            let name_use = &self.name_uses[*index];
            if name_use.syntax.get_range().contains(offset) {
                return Some(name_use);
            }
        }
        None
    }

    /// Finds the declaration whose name range contains `offset`.
    pub fn decl_at_offset(&self, offset: TextSize) -> Option<&Decl> {
        let idx = self
            .decl_by_range_start
            .partition_point(|(start, _)| *start <= offset);
        for (_, index) in self.decl_by_range_start[..idx].iter().rev() {
            let decl = &self.decls[*index];
            if decl.name_range.contains(offset) {
                return Some(decl);
            }
        }
        None
    }

    /// Finds the member whose key range contains `offset`.
    pub fn member_at_offset(&self, offset: TextSize) -> Option<&Member> {
        let idx = self
            .member_by_range_start
            .partition_point(|(start, _)| *start <= offset);
        for (_, index) in self.member_by_range_start[..idx].iter().rev() {
            let member = &self.members[*index];
            if member
                .id
                .member_key_range()
                .is_some_and(|range| range.contains(offset))
            {
                return Some(member);
            }
        }
        None
    }

    pub fn member_by_id(&self, id: &SemanticId) -> Option<&Member> {
        let index = self.member_by_id.get(id)?;
        self.members.get(*index)
    }

    pub fn member_use(&self, syntax: LuaSyntaxId) -> Option<&MemberUse> {
        self.member_uses
            .get(*self.member_use_by_syntax.get(&syntax)?)
    }

    fn name_reference(&self, syntax: LuaSyntaxId) -> Option<SemanticId> {
        let usage = self.name_use_at_offset(syntax.get_range().start())?;
        if usage.syntax != syntax {
            return None;
        }
        Some(
            self.find_visible_decl_before_offset(&usage.name, syntax.get_range().start())
                .filter(|decl| !matches!(decl.kind, DeclKind::Global))
                .map(|decl| decl.id.clone())
                .unwrap_or_else(|| SemanticId::name(usage.name.clone())),
        )
    }

    /// `owner[key_expr]` 的候选成员: 按键表达式的词法引用关联同一变量声明的字段.
    /// 变量取值无法静态确定, 结果可能为空或存在多个.
    pub fn members_of_owner_computed_key(
        &self,
        owner: &SemanticId,
        key_expr: LuaSyntaxId,
    ) -> impl Iterator<Item = &Member> {
        let reference = self.name_reference(key_expr);
        self.members_of_owner(owner).filter(move |member| {
            let MemberSource::TableField {
                key_expr: Some(key),
            } = member.source
            else {
                return false;
            };
            reference.is_some() && self.name_reference(key) == reference
        })
    }

    pub fn member_receiver(&self, member: &Member) -> Option<&AccessPath> {
        let MemberSource::Runtime { access } = member.source else {
            return None;
        };
        self.member_use(access)?.receiver.as_ref()
    }

    pub fn members_of_receiver_key(
        &self,
        receiver: &AccessPath,
        key: &LuaMemberKey,
    ) -> impl Iterator<Item = &Member> {
        self.members_by_receiver
            .get(receiver)
            .and_then(|members| members.get(key))
            .into_iter()
            .flatten()
            .map(|&index| &self.members[index])
    }

    /// 在本文件内为一次索引访问选定成员; 候选不唯一时以显式注解优先, 其次取源码靠前的声明.
    pub(crate) fn member_for_use(&self, usage: &MemberUse) -> Option<&Member> {
        let priority = |member: &&Member| {
            (
                member.doc_type_syntax.is_none(),
                member.id.member_key_range().map(|range| range.start()),
            )
        };
        let runtime = usage.receiver.as_ref().and_then(|receiver| {
            self.members_of_receiver_key(receiver, &usage.key)
                .min_by_key(priority)
        });
        let Some(owner) = usage.owner.as_ref().filter(|_| usage.has_direct_owner()) else {
            return runtime;
        };
        let is_non_runtime =
            |member: &&Member| !matches!(member.source, MemberSource::Runtime { .. });
        let declared = match (&usage.key, usage.key_expr) {
            (LuaMemberKey::Name(name), _) => self
                .members_of_owner_named(owner, name)
                .filter(is_non_runtime)
                .min_by_key(priority),
            (LuaMemberKey::None, Some(key_expr)) => self
                .members_of_owner_computed_key(owner, key_expr)
                .filter(is_non_runtime)
                .min_by_key(priority),
            _ => self
                .members_of_owner(owner)
                .filter(is_non_runtime)
                .filter(|member| member.key == usage.key)
                .min_by_key(priority),
        };
        runtime.into_iter().chain(declared).min_by_key(priority)
    }

    /// 成员的规范定义; 运行时写入的成员解析到该写入所指向的成员, 其余成员即为自身.
    pub(crate) fn member_definition(&self, id: &SemanticId) -> Option<&Member> {
        let member = self.member_by_id(id)?;
        match member.source {
            MemberSource::Runtime { access } => self.member_for_use(self.member_use(access)?),
            _ => Some(member),
        }
    }

    /// 成员是否直接属于根容器; 局部变量的嵌套写入 (`local t; t.a.b = 1`) 只算接收者上的成员.
    pub fn is_direct_member(&self, member: &Member) -> bool {
        match self.member_receiver(member) {
            Some(receiver) => receiver.is_exact() && receiver.has_direct_owner(),
            None => !matches!(member.source, MemberSource::Runtime { .. }),
        }
    }

    pub fn member_by_value_syntax(&self, syntax: LuaSyntaxId) -> Option<&Member> {
        let index = self.member_by_value_syntax.get(&syntax)?;
        self.members.get(*index)
    }

    /// Members whose owner is `SemanticId` (in this file).
    pub fn members_of_owner(&self, owner: &SemanticId) -> impl Iterator<Item = &Member> {
        self.members_by_owner
            .get(owner)
            .into_iter()
            .flat_map(|indices| indices.iter())
            .filter_map(move |&index| self.members.get(index))
    }

    /// All members with a given name in this file (used for overload/same-name candidate scans).
    pub fn members_named(&self, name: &str) -> impl Iterator<Item = &Member> {
        self.members_by_name
            .get(name)
            .into_iter()
            .flat_map(|indices| indices.iter())
            .filter_map(move |&index| self.members.get(index))
    }

    /// Members of a specific owner with a specific field name.
    pub fn members_of_owner_named(
        &self,
        owner: &SemanticId,
        name: &str,
    ) -> impl Iterator<Item = &Member> {
        self.members_by_owner_name
            .get(&(owner.clone(), SmolStr::new(name)))
            .into_iter()
            .flat_map(|indices| indices.iter())
            .filter_map(move |&index| self.members.get(index))
    }

    /// Type operator overloads (by owner + operator name).
    pub fn operator_of(&self, owner: &SemanticId, name: &str) -> Option<&OperatorDef> {
        let index = self
            .operator_by_owner_name
            .get(&(owner.clone(), SmolStr::new(name)))?;
        self.operators.get(*index)
    }

    /// `@field` members of the named type (`TypeDef` id).
    pub fn field_members_of_type(&self, type_def_id: &SemanticId, name: &str) -> Option<&Member> {
        let index = self
            .field_member_by_type_name
            .get(&(type_def_id.clone(), SmolStr::new(name)))?;
        self.members.get(*index)
    }

    pub fn type_def_by_id(&self, id: &SemanticId) -> Option<&TypeDef> {
        let index = self.type_def_by_id.get(id)?;
        self.type_defs.get(*index)
    }

    pub fn type_def_by_full_name(&self, full_name: &str) -> Option<&TypeDef> {
        let index = self.type_def_by_full_name.get(&SmolStr::new(full_name))?;
        self.type_defs.get(*index)
    }

    pub fn type_def_by_name(&self, name: &str) -> Option<&TypeDef> {
        let index = self.type_def_by_name.get(&SmolStr::new(name))?;
        self.type_defs.get(*index)
    }

    /// 使用精确范围查询声明, 用于区分同文件中的同名声明.
    pub fn type_def_by_name_range(&self, range: TextRange) -> Option<&TypeDef> {
        self.nearest_type_def_before(range.end())
            .filter(|def| def.name_range == range)
    }

    /// Nearest type definition whose name ends before `start` (positional lookup only; it is
    /// not a binding relation, use [`Self::type_defs_by_owner_syntax`] for that).
    pub fn nearest_type_def_before(&self, start: TextSize) -> Option<&TypeDef> {
        let index = self
            .type_defs_by_name_end
            .partition_point(|(end, _)| *end <= start)
            .checked_sub(1)?;
        let (_, type_def_index) = self.type_defs_by_name_end[index];
        self.type_defs.get(type_def_index)
    }

    pub fn type_def_by_owner_syntax(&self, owner_syntax: LuaSyntaxId) -> Option<&TypeDef> {
        let index = *self.type_defs_by_owner_syntax.get(&owner_syntax)?.first()?;
        self.type_defs.get(index)
    }

    /// All type definitions annotated by `owner_syntax` (normally one, but preserving
    /// every match keeps callers that previously scanned `type_defs` exact).
    pub fn type_defs_by_owner_syntax(
        &self,
        owner_syntax: LuaSyntaxId,
    ) -> impl Iterator<Item = &TypeDef> {
        self.type_defs_by_owner_syntax
            .get(&owner_syntax)
            .into_iter()
            .flat_map(move |indices| {
                indices
                    .iter()
                    .filter_map(|&index| self.type_defs.get(index))
            })
    }

    pub fn decl_by_value_syntax(&self, value_syntax: LuaSyntaxId) -> Option<&Decl> {
        let index = self.decl_by_value_syntax.get(&value_syntax)?;
        self.decls.get(*index)
    }

    /// Declaration whose initializer value has `range` (table-literal identity lookup).
    pub fn decl_by_value_range(&self, range: TextRange) -> Option<&Decl> {
        let index = self.decl_by_value_range.get(&range)?;
        self.decls.get(*index)
    }

    /// Declaration annotated by the same doc owner syntax (e.g. `---@class` -> runtime table decl).
    pub fn decl_by_owner_syntax(&self, owner_syntax: LuaSyntaxId) -> Option<&Decl> {
        let index = *self.decls_by_owner_syntax.get(&owner_syntax)?.first()?;
        self.decls.get(index)
    }

    /// All declarations annotated by `owner_syntax`.
    pub fn decls_by_owner_syntax(&self, owner_syntax: LuaSyntaxId) -> impl Iterator<Item = &Decl> {
        self.decls_by_owner_syntax
            .get(&owner_syntax)
            .into_iter()
            .flat_map(move |indices| indices.iter().filter_map(|&index| self.decls.get(index)))
    }

    /// Members assigned by the statement `owner_syntax` (`a.b = v` -> `b`), the runtime side of a
    /// `---@class` on that statement.
    pub fn members_by_owner_syntax(
        &self,
        owner_syntax: LuaSyntaxId,
    ) -> impl Iterator<Item = &Member> {
        self.members_by_owner_syntax
            .get(&owner_syntax)
            .into_iter()
            .flat_map(move |indices| indices.iter().filter_map(|&index| self.members.get(index)))
    }

    /// Finds the first declaration by name (any kind, in this file).
    pub fn decl_named(&self, name: &str) -> Option<&Decl> {
        let indices = find_bucket(&self.decl_by_name, &SmolStr::new(name))?;
        let first = *indices.first()? as usize;
        self.decls.get(first)
    }

    pub fn signature_by_closure(&self, closure_syntax: LuaSyntaxId) -> Option<&Signature> {
        let index = self.signature_by_closure.get(&closure_syntax)?;
        self.signatures.get(*index)
    }

    /// Signature and parameter index for a parameter declaration.
    ///
    /// Parameters carry their owning closure syntax, so this is O(1) in the normal
    /// case; the fallback preserves the legacy first-same-name lookup for malformed
    /// or synthetic declarations without an owner.
    pub fn signature_and_param_index_of_decl(&self, decl: &Decl) -> Option<(&Signature, usize)> {
        if let Some(owner_syntax) = decl.owner_syntax
            && let Some(signature) = self.signature_by_closure(owner_syntax)
            && let Some(index) = signature
                .param_names
                .iter()
                .position(|name| name == &decl.name)
        {
            return Some((signature, index));
        }
        self.signatures.iter().find_map(|signature| {
            signature
                .param_names
                .iter()
                .position(|name| name == &decl.name)
                .map(|index| (signature, index))
        })
    }

    /// Whether `name` is a generic parameter declared without a constraint in this file.
    pub fn is_unconstrained_generic_name(&self, name: &str) -> bool {
        self.unconstrained_generic_names.contains(name)
    }

    /// Declared constraints for generic parameter `name`, with the owning signature
    /// (so callers can project the constraint in its full generic-parameter context).
    pub fn generic_param_constraints(
        &self,
        name: &str,
    ) -> impl Iterator<Item = (&Signature, &DocGenericParam)> {
        self.generic_param_constraints_by_name
            .get(name)
            .into_iter()
            .flat_map(move |entries| {
                entries
                    .iter()
                    .filter_map(move |&(signature_index, param_index)| {
                        let signature = self.signatures.get(signature_index)?;
                        let docs = signature.docs.as_ref()?;
                        let param = docs.generic_params.get(param_index)?;
                        Some((signature, param))
                    })
            })
    }

    /// `setmetatable(table, meta)` calls in declaration or member initializers.
    pub fn setmetatable_calls(&self) -> &[(TextRange, LuaSyntaxId, LuaSyntaxId)] {
        &self.setmetatable_calls
    }

    /// Legacy `LuaSignatureId` stores a file position; look the signature up in O(1).
    pub(crate) fn signature_by_position(&self, position: TextSize) -> Option<&Signature> {
        let index = self.signature_by_position.get(&position)?;
        self.signatures.get(*index)
    }

    /// Finds a declaration by name visible at `offset` (scope-aware: visible within its enclosing Block/Chunk/FuncStat/Closure).
    pub fn find_visible_decl_before_offset(&self, name: &str, offset: TextSize) -> Option<&Decl> {
        let entries = self.visible_decls_by_name.get(name)?;
        let idx = entries.partition_point(|entry| entry.visible_from <= offset);
        for entry in entries[..idx].iter().rev() {
            if offset <= entry.visibility_end {
                return self.decls.get(entry.index);
            }
        }
        None
    }

    pub(crate) fn references_to<'a>(
        &'a self,
        decl: &'a Decl,
    ) -> impl Iterator<Item = LuaSyntaxId> + 'a {
        let start = visible_from(&self.scopes, decl);
        let end = visibility_end(&self.scopes, decl.scope_id);
        let first = self
            .name_use_by_start
            .partition_point(|(pos, _)| *pos < start);
        let last = self
            .name_use_by_start
            .partition_point(|(pos, _)| *pos <= end);
        self.name_use_by_start[first..last]
            .iter()
            .filter_map(move |&(offset, index)| {
                let usage = &self.name_uses[index];
                (usage.name == decl.name
                    && self
                        .find_visible_decl_before_offset(&usage.name, offset)
                        .is_some_and(|candidate| candidate.id == decl.id))
                .then_some(usage.syntax)
            })
    }

    /// All declarations lexically visible at `offset` (used by completion env provider).
    pub fn visible_decls_at_offset(&self, offset: TextSize) -> Vec<&Decl> {
        self.decls
            .iter()
            .filter(|decl| {
                visible_from(&self.scopes, decl) <= offset
                    && offset <= visibility_end(&self.scopes, decl.scope_id)
            })
            .collect()
    }

    /// Whether this code in this range is disabled by a `---@diagnostic disable*` annotation (mirrors old `is_file_diagnostic_code_disabled`).
    pub fn is_range_diagnostic_disabled(&self, code: &DiagnosticCode, range: &TextRange) -> bool {
        self.diagnostic_disables
            .iter()
            .any(|disable| disable.matches(range, code))
    }
}

/// Start of declaration visibility:
/// `local x = ...` is visible only **after the statement ends** (not inside its own initializer; in `local x = x`, the right-hand x is global),
/// other declarations (including `local function`, registered in the outer scope) are visible from their name position.
fn visible_from(scopes: &[Scope], decl: &Decl) -> TextSize {
    let scope = &scopes[decl.scope_id as usize];
    match scope.kind {
        ScopeKind::LocalStat => scope.end,
        // For-loop control variables are only in scope inside the loop body.
        ScopeKind::ForStat | ScopeKind::ForRangeStat => scope.start,
        _ => decl.name_offset(),
    }
}

/// Declaration visibility ends at the end of the nearest "visibility boundary" scope (Block/Chunk/FuncStat/Closure/Repeat).
/// In Lua, local declarations are visible throughout the enclosing block, not just their declaration statement.
fn visibility_end(scopes: &[Scope], scope_id: u32) -> TextSize {
    let mut current = scope_id;
    loop {
        let scope = &scopes[current as usize];
        if matches!(
            scope.kind,
            ScopeKind::Block
                | ScopeKind::Chunk
                | ScopeKind::ForStat
                | ScopeKind::ForRangeStat
                | ScopeKind::FuncStat
                | ScopeKind::Closure
                | ScopeKind::Repeat
        ) {
            return scope.end;
        }
        match scope.parent {
            Some(parent) => current = parent,
            None => return scope.end,
        }
    }
}

/// Performs the same scope-aware lookup on already-collected decls/scopes (used during construction).
fn find_visible_decl<'a>(
    decls: &'a [Decl],
    scopes: &[Scope],
    name: &str,
    offset: TextSize,
) -> Option<&'a Decl> {
    decls
        .iter()
        .filter(|decl| {
            decl.name == name
                && visible_from(scopes, decl) <= offset
                && offset <= visibility_end(scopes, decl.scope_id)
        })
        .max_by_key(|decl| visible_from(scopes, decl))
}

// ──────────────────────────────────────────────
// Extraction walker (implemented from scratch: declarations + scopes + type definitions)
// ──────────────────────────────────────────────

pub struct FactsBuilder {
    file_id: FileId,
    workspace_id: WorkspaceId,
    decls: Vec<Decl>,
    scopes: Vec<Scope>,
    scope_stack: Vec<u32>,
    type_defs: Vec<TypeDef>,
    members: Vec<Member>,
    name_uses: Vec<NameUse>,
    member_uses: Vec<MemberUse>,
    member_use_by_syntax: HashMap<LuaSyntaxId, usize>,
    signatures: Vec<Signature>,
    module_export: ModuleExport,
    operators: Vec<OperatorDef>,
    namespace: Option<SmolStr>,
    usings: Vec<SmolStr>,
    /// Current statement being processed (for doc comment ownership).
    current_owner_syntax: Option<LuaSyntaxId>,
    /// Index-expression members by their assigning statement (see `FileFacts::members_by_owner_syntax`).
    members_by_owner_syntax: HashMap<LuaSyntaxId, Vec<usize>>,
    /// Whether the comment block right after the statement contains `---@deprecated` (consumed by runtime members `T.x = v`; reset after statement processing).
    current_comment_deprecated: bool,
    /// Message from `---@deprecated [message]` on the current statement's comment block.
    current_comment_deprecated_message: Option<SmolStr>,
    /// `---@type` annotations: owner statement position → type nodes.
    doc_type_map: HashMap<LuaSyntaxId, Vec<LuaSyntaxId>>,
    /// `---@module "name"` annotations: owner statement position → module name.
    doc_module_map: HashMap<LuaSyntaxId, SmolStr>,
    /// Owner statements of `---@deprecated` annotations (attributed to declarations).
    doc_deprecated_owners: HashSet<LuaSyntaxId>,
    /// Messages of owner-level `---@deprecated [message]` annotations.
    doc_deprecated_messages: HashMap<LuaSyntaxId, SmolStr>,
    /// Owner statements of `---@readonly` annotations (attributed to declarations / members).
    doc_readonly_owners: HashSet<LuaSyntaxId>,
    /// Function doc annotations: owner statement → signature doc details.
    signature_doc_map: HashMap<LuaSyntaxId, SignatureDoc>,
    /// Owner statements with any doc comment block (including empty `---` comments).
    doc_comment_owners: HashSet<LuaSyntaxId>,
    /// Most recent bare `@class/@alias/@enum` name (for `@field` ownership).
    current_class: Option<SemanticId>,
    /// `---@[constructor("init")]`: constructor attributes waiting for the following `---@param`.
    /// The attribute line and `@param` line may be in adjacent comment blocks (mirrors old `find_attach_attribute`).
    pending_constructor: Option<(LuaSyntaxId, ConstructorAttribute)>,
    /// `---@[lsp_optimization("delayed_definition")]`: declaration types delayed until a later assignment.
    delayed_definition_owners: HashSet<LuaSyntaxId>,
    /// `---@diagnostic` annotation facts.
    diagnostic_disables: Vec<DiagnosticDisable>,
    file_diagnostic_disabled: HashSet<DiagnosticCode>,
    file_diagnostic_enabled: HashSet<DiagnosticCode>,
    /// File contains `---@meta` (Meta flag for type definitions).
    is_meta: bool,
    /// `---@meta` name (`no-require` / `_` → module Hide).
    meta_name: Option<SmolStr>,
    /// Visibility tags such as `---@internal/@public`: owner statement → visibility.
    visibility_labels: HashMap<LuaSyntaxId, VisibilityKind>,
    /// Module export visibility (post-processing: first top-level return).
    module_visibility: ModuleVisibility,
    /// Module-level `---@version` conditions.
    module_version_conds: Vec<LuaVersionCondition>,
    /// Doc annotation usage errors (`@field` must be under a `@class`, etc.).
    annotation_errors: Vec<AnnotationError>,
    /// `setmetatable(table, meta)` calls in declaration or member initializers.
    setmetatable_calls: Vec<(TextRange, LuaSyntaxId, LuaSyntaxId)>,
    /// Declarations that receive a write reference in this file.
    written_decl_ids: HashSet<SemanticId>,
}

/// Module return flow (collects only the first reachable `return expr`, for module export).
#[derive(Default, Clone)]
struct ModuleReturnFlow {
    first_expr: Option<LuaExpr>,
    can_fall_through: bool,
    can_break: bool,
}

impl ModuleReturnFlow {
    fn fallthrough() -> Self {
        Self {
            can_fall_through: true,
            ..Default::default()
        }
    }

    fn merge_choice(&mut self, other: Self) {
        if self.first_expr.is_none() {
            self.first_expr = other.first_expr;
        }
        self.can_fall_through |= other.can_fall_through;
        self.can_break |= other.can_break;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModuleConditionState {
    Truthy,
    Falsy,
    Dynamic,
}

fn module_condition_state(expr: &LuaExpr) -> ModuleConditionState {
    match static_truthiness(expr) {
        Some(true) => ModuleConditionState::Truthy,
        Some(false) => ModuleConditionState::Falsy,
        None => ModuleConditionState::Dynamic,
    }
}

/// Syntax-level constant folding: `1 == 1` / `true` / `{}` / `function() end`.
/// The VM only gives broad `Boolean` / `Number` types, so comparison results must be computed from literals.
pub(crate) fn static_truthiness(expr: &LuaExpr) -> Option<bool> {
    match expr {
        LuaExpr::LiteralExpr(literal) => match literal.get_literal() {
            Some(LuaLiteralToken::Nil(_)) => Some(false),
            Some(LuaLiteralToken::Bool(token)) => Some(token.is_true()),
            Some(LuaLiteralToken::String(_)) | Some(LuaLiteralToken::Number(_)) => Some(true),
            _ => None,
        },
        LuaExpr::TableExpr(_) | LuaExpr::ClosureExpr(_) => Some(true),
        LuaExpr::ParenExpr(paren) => paren.get_expr().and_then(|inner| static_truthiness(&inner)),
        LuaExpr::UnaryExpr(unary) => {
            if unary
                .get_op_token()
                .is_some_and(|op| op.get_op() == UnaryOperator::OpNot)
            {
                unary
                    .get_expr()
                    .and_then(|inner| static_truthiness(&inner).map(|truthy| !truthy))
            } else {
                None
            }
        }
        LuaExpr::BinaryExpr(binary) => {
            let (left, right) = binary.get_exprs()?;
            let op = binary.get_op_token()?.get_op();
            match op {
                BinaryOperator::OpAnd => match static_truthiness(&left) {
                    Some(false) => Some(false),
                    Some(true) => static_truthiness(&right),
                    _ => None,
                },
                BinaryOperator::OpOr => match static_truthiness(&left) {
                    Some(true) => Some(true),
                    Some(false) => static_truthiness(&right),
                    _ => None,
                },
                BinaryOperator::OpEq | BinaryOperator::OpNe => {
                    let (left_value, right_value) = (static_value(&left)?, static_value(&right)?);
                    let equal = left_value == right_value;
                    let truthy = if op == BinaryOperator::OpEq {
                        equal
                    } else {
                        !equal
                    };
                    Some(truthy)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
enum StaticValue {
    Nil,
    Bool(bool),
    Number(f64),
    String(String),
}

fn static_value(expr: &LuaExpr) -> Option<StaticValue> {
    match expr {
        LuaExpr::LiteralExpr(literal) => match literal.get_literal() {
            Some(LuaLiteralToken::Nil(_)) => Some(StaticValue::Nil),
            Some(LuaLiteralToken::Bool(token)) => Some(StaticValue::Bool(token.is_true())),
            Some(LuaLiteralToken::String(token)) => Some(StaticValue::String(token.get_value())),
            Some(LuaLiteralToken::Number(token)) => match token.get_number_value() {
                // A runtime can use integers or doubles. Fold only exact conversions.
                NumberResult::Int(i) if i.unsigned_abs() <= 1 << 53 => {
                    Some(StaticValue::Number(i as f64))
                }
                NumberResult::Uint(u) if u <= 1 << 53 => Some(StaticValue::Number(u as f64)),
                NumberResult::Float(f) => Some(StaticValue::Number(f)),
                _ => None,
            },
            _ => None,
        },
        LuaExpr::ParenExpr(paren) => paren.get_expr().and_then(|inner| static_value(&inner)),
        _ => None,
    }
}

fn module_block_flow(
    block: LuaBlock,
    is_never_call: &impl Fn(&LuaCallExpr) -> bool,
) -> ModuleReturnFlow {
    let mut flow = ModuleReturnFlow::default();
    let mut can_fall_through = true;
    for stat in block.get_stats() {
        if !can_fall_through {
            break;
        }
        let stat_flow = module_stat_flow(stat, is_never_call);
        flow.merge_choice(stat_flow.clone());
        can_fall_through = stat_flow.can_fall_through;
    }
    flow.can_fall_through = can_fall_through;
    flow
}

pub(crate) fn closure_can_fall_through(
    closure: &LuaClosureExpr,
    is_never_call: &impl Fn(&LuaCallExpr) -> bool,
) -> bool {
    // A jump can skip a return; the structured block analysis does not follow it.
    if closure
        .descendants::<emmylua_parser::LuaGotoStat>()
        .next()
        .is_some()
    {
        return true;
    }
    let block = closure.get_block().or_else(|| {
        closure
            .syntax()
            .parent()?
            .children()
            .find_map(LuaBlock::cast)
    });
    block.is_none_or(|block| module_block_flow(block, is_never_call).can_fall_through)
}

fn module_optional_block_flow(
    block: Option<LuaBlock>,
    is_never_call: &impl Fn(&LuaCallExpr) -> bool,
) -> ModuleReturnFlow {
    match block {
        Some(block) => module_block_flow(block, is_never_call),
        None => ModuleReturnFlow::fallthrough(),
    }
}

fn module_stat_flow(
    stat: LuaStat,
    is_never_call: &impl Fn(&LuaCallExpr) -> bool,
) -> ModuleReturnFlow {
    match stat {
        LuaStat::DoStat(do_stat) => module_optional_block_flow(do_stat.get_block(), is_never_call),
        LuaStat::WhileStat(while_stat) => {
            let Some(condition) = while_stat.get_condition_expr() else {
                return ModuleReturnFlow::fallthrough();
            };
            match module_condition_state(&condition) {
                ModuleConditionState::Falsy => ModuleReturnFlow::fallthrough(),
                ModuleConditionState::Truthy => {
                    let body = module_optional_block_flow(while_stat.get_block(), is_never_call);
                    ModuleReturnFlow {
                        first_expr: body.first_expr,
                        can_fall_through: body.can_break,
                        can_break: false,
                    }
                }
                ModuleConditionState::Dynamic => {
                    let body = module_optional_block_flow(while_stat.get_block(), is_never_call);
                    ModuleReturnFlow {
                        first_expr: body.first_expr,
                        can_fall_through: true,
                        can_break: false,
                    }
                }
            }
        }
        LuaStat::RepeatStat(repeat_stat) => {
            let body = module_optional_block_flow(repeat_stat.get_block(), is_never_call);
            let mut flow = ModuleReturnFlow {
                first_expr: body.first_expr,
                can_fall_through: body.can_break,
                can_break: false,
            };
            if body.can_fall_through {
                match repeat_stat.get_condition_expr() {
                    Some(condition) => match module_condition_state(&condition) {
                        ModuleConditionState::Truthy => flow.can_fall_through = true,
                        ModuleConditionState::Falsy => {
                            flow.can_fall_through = body.can_break;
                        }
                        ModuleConditionState::Dynamic => flow.can_fall_through = true,
                    },
                    None => flow.can_fall_through = true,
                }
            }
            flow
        }
        LuaStat::IfStat(if_stat) => {
            let mut flow = ModuleReturnFlow::default();
            let mut can_reach_next_clause = true;
            if let Some(condition) = if_stat.get_condition_expr() {
                match module_condition_state(&condition) {
                    ModuleConditionState::Truthy => {
                        return module_optional_block_flow(if_stat.get_block(), is_never_call);
                    }
                    ModuleConditionState::Falsy => {}
                    ModuleConditionState::Dynamic => {
                        flow.merge_choice(module_optional_block_flow(
                            if_stat.get_block(),
                            is_never_call,
                        ));
                    }
                }
            } else {
                return ModuleReturnFlow::fallthrough();
            }
            for clause in if_stat.get_all_clause() {
                if !can_reach_next_clause {
                    break;
                }
                match clause {
                    LuaIfClauseStat::ElseIf(clause) => {
                        if let Some(condition) = clause.get_condition_expr() {
                            match module_condition_state(&condition) {
                                ModuleConditionState::Truthy => {
                                    flow.merge_choice(module_optional_block_flow(
                                        clause.get_block(),
                                        is_never_call,
                                    ));
                                    can_reach_next_clause = false;
                                }
                                ModuleConditionState::Falsy => {}
                                ModuleConditionState::Dynamic => {
                                    flow.merge_choice(module_optional_block_flow(
                                        clause.get_block(),
                                        is_never_call,
                                    ));
                                }
                            }
                        } else {
                            can_reach_next_clause = false;
                        }
                    }
                    LuaIfClauseStat::Else(clause) => {
                        flow.merge_choice(module_optional_block_flow(
                            clause.get_block(),
                            is_never_call,
                        ));
                        can_reach_next_clause = false;
                    }
                }
            }
            if can_reach_next_clause {
                flow.can_fall_through = true;
            }
            flow
        }
        LuaStat::ForStat(for_stat) => {
            let body = module_optional_block_flow(for_stat.get_block(), is_never_call);
            ModuleReturnFlow {
                first_expr: body.first_expr,
                can_fall_through: true,
                can_break: false,
            }
        }
        LuaStat::ForRangeStat(for_range_stat) => {
            let body = module_optional_block_flow(for_range_stat.get_block(), is_never_call);
            ModuleReturnFlow {
                first_expr: body.first_expr,
                can_fall_through: true,
                can_break: false,
            }
        }
        LuaStat::CallExprStat(stat)
            if stat
                .get_call_expr()
                .is_some_and(|call| call.is_error() && is_never_call(&call)) =>
        {
            ModuleReturnFlow::default()
        }
        LuaStat::BreakStat(_) => ModuleReturnFlow {
            can_break: true,
            ..Default::default()
        },
        LuaStat::ReturnStat(return_stat) => {
            let mut flow = ModuleReturnFlow::default();
            if let Some(expr) = return_stat.get_expr_list().next() {
                flow.first_expr = Some(expr);
            }
            flow
        }
        _ => ModuleReturnFlow::fallthrough(),
    }
}

impl FactsBuilder {
    pub fn new(file_id: FileId, workspace_id: WorkspaceId) -> Self {
        Self {
            file_id,
            workspace_id,
            decls: Vec::new(),
            scopes: Vec::new(),
            scope_stack: Vec::new(),
            type_defs: Vec::new(),
            members: Vec::new(),
            name_uses: Vec::new(),
            member_uses: Vec::new(),
            member_use_by_syntax: HashMap::new(),
            signatures: Vec::new(),
            module_export: ModuleExport::None,
            operators: Vec::new(),
            namespace: None,
            usings: Vec::new(),
            current_owner_syntax: None,
            members_by_owner_syntax: HashMap::new(),
            current_comment_deprecated: false,
            current_comment_deprecated_message: None,
            doc_type_map: HashMap::new(),
            doc_module_map: HashMap::new(),
            doc_deprecated_owners: HashSet::new(),
            doc_deprecated_messages: HashMap::new(),
            doc_readonly_owners: HashSet::new(),
            signature_doc_map: HashMap::new(),
            doc_comment_owners: HashSet::new(),
            current_class: None,
            pending_constructor: None,
            delayed_definition_owners: HashSet::new(),
            diagnostic_disables: Vec::new(),
            file_diagnostic_disabled: HashSet::new(),
            file_diagnostic_enabled: HashSet::new(),
            is_meta: false,
            meta_name: None,
            visibility_labels: HashMap::new(),
            module_visibility: ModuleVisibility::Public,
            module_version_conds: Vec::new(),
            annotation_errors: Vec::new(),
            setmetatable_calls: Vec::new(),
            written_decl_ids: HashSet::new(),
        }
    }

    pub fn build(mut self, chunk: &LuaChunk, text: &str) -> FileFacts {
        // One full tree walk: scopes/declarations/members + comments (namespace/using/type defs/---@type).
        // Namespace dependencies and ---@type ownership are resolved in post-processing (over collected Vecs, without re-walking the tree).
        for event in chunk.walk_descendants::<LuaAst>() {
            match event {
                WalkEvent::Enter(node) => self.enter(&node, text),
                WalkEvent::Leave(node) => self.leave(&node),
            }
        }

        // Post-processing 0: inline `---@type` ownership for table fields (comments enter doc_type_map after the field node is visited).
        self.assign_member_doc_types(chunk);

        // Post-processing 1: type-def full_name depends on namespace (which may appear after the class definition).
        self.finalize_type_defs();

        // Post-processing 2: attach ---@type to declarations by owner.
        self.assign_doc_types();

        // A declaration's effective mutability depends on all write references in the file.
        for decl in &mut self.decls {
            decl.has_write = self.written_decl_ids.contains(&decl.id);
        }

        // Post-processing 2.5: apply delayed-definition attributes to declarations.
        for decl in &mut self.decls {
            if decl
                .owner_syntax
                .is_some_and(|owner| self.delayed_definition_owners.contains(&owner))
            {
                decl.delayed_definition = true;
            }
        }

        // Post-processing 3: module export from top-level return (needs decls fully collected).
        self.collect_module_export(chunk);
        self.collect_export_module_version_conds();

        // Post-processing 4: index `setmetatable(table, meta)` calls once.
        self.collect_setmetatable_calls(chunk);

        let mut name_use_by_start = self
            .name_uses
            .iter()
            .enumerate()
            .map(|(i, name_use)| (name_use.syntax.get_range().start(), i))
            .collect::<Vec<_>>();
        name_use_by_start.sort_by_key(|(start, _)| *start);

        let mut decl_by_range_start = self
            .decls
            .iter()
            .enumerate()
            .map(|(i, decl)| (decl.name_range.start(), i))
            .collect::<Vec<_>>();
        decl_by_range_start.sort_by_key(|(start, _)| *start);

        let mut member_by_range_start = self
            .members
            .iter()
            .enumerate()
            .filter_map(|(i, member)| member.id.member_key_range().map(|range| (range.start(), i)))
            .collect::<Vec<_>>();
        member_by_range_start.sort_by_key(|(start, _)| *start);

        let mut visible_decls_by_name: HashMap<SmolStr, Vec<VisibleDeclEntry>> = HashMap::new();
        for (index, decl) in self.decls.iter().enumerate() {
            let entry = VisibleDeclEntry {
                visible_from: visible_from(&self.scopes, decl),
                visibility_end: visibility_end(&self.scopes, decl.scope_id),
                index,
            };
            visible_decls_by_name
                .entry(decl.name.clone())
                .or_default()
                .push(entry);
        }
        for entries in visible_decls_by_name.values_mut() {
            entries.sort_by_key(|entry| entry.visible_from);
        }

        let mut decl_entries = self
            .decls
            .iter()
            .enumerate()
            .map(|(i, decl)| (decl.name.clone(), i as u32))
            .collect::<Vec<_>>();
        decl_entries.sort_by(|a, b| (a.0.as_str(), a.1).cmp(&(b.0.as_str(), b.1)));
        let decl_by_name = build_buckets(decl_entries);

        let decl_by_id = self
            .decls
            .iter()
            .enumerate()
            .map(|(i, decl)| (decl.id.clone(), i))
            .collect();
        let member_by_id = self
            .members
            .iter()
            .enumerate()
            .map(|(i, member)| (member.id.clone(), i))
            .collect();
        let mut member_by_value_syntax = HashMap::new();
        for (index, member) in self.members.iter().enumerate() {
            if let Some(syntax) = member.value_syntax {
                member_by_value_syntax.entry(syntax).or_insert(index);
            }
        }
        let type_def_by_id = self
            .type_defs
            .iter()
            .enumerate()
            .map(|(i, def)| (def.id.clone(), i))
            .collect();

        let type_def_by_full_name = self
            .type_defs
            .iter()
            .enumerate()
            .map(|(i, def)| (def.full_name.clone(), i))
            .collect::<HashMap<_, _>>();
        let type_def_by_name = self
            .type_defs
            .iter()
            .enumerate()
            .map(|(i, def)| (def.name.clone(), i))
            .collect::<HashMap<_, _>>();
        let mut type_defs_by_name_end = self
            .type_defs
            .iter()
            .enumerate()
            .map(|(index, def)| (def.name_range.end(), index))
            .collect::<Vec<_>>();
        type_defs_by_name_end.sort_unstable_by_key(|(end, _)| *end);
        let signature_by_closure = self
            .signatures
            .iter()
            .enumerate()
            .map(|(i, sig)| (sig.closure_syntax, i))
            .collect::<HashMap<_, _>>();
        let signature_by_position = self
            .signatures
            .iter()
            .enumerate()
            .map(|(i, sig)| (sig.closure_syntax.get_range().start(), i))
            .collect::<HashMap<_, _>>();
        let unconstrained_generic_names = self
            .signatures
            .iter()
            .filter_map(|signature| signature.docs.as_ref())
            .flat_map(|docs| docs.generic_params.iter())
            .filter(|param| param.constraint.is_none())
            .map(|param| param.name.clone())
            .collect::<HashSet<_>>();
        let mut generic_param_constraints_by_name: HashMap<SmolStr, Vec<(usize, usize)>> =
            HashMap::new();
        for (signature_index, signature) in self.signatures.iter().enumerate() {
            if let Some(docs) = &signature.docs {
                for (param_index, param) in docs.generic_params.iter().enumerate() {
                    if param.constraint.is_some() {
                        generic_param_constraints_by_name
                            .entry(param.name.clone())
                            .or_default()
                            .push((signature_index, param_index));
                    }
                }
            }
        }
        let mut type_defs_by_owner_syntax: HashMap<LuaSyntaxId, Vec<usize>> = HashMap::new();
        for (index, def) in self.type_defs.iter().enumerate() {
            if let Some(syntax) = def.owner_syntax {
                type_defs_by_owner_syntax
                    .entry(syntax)
                    .or_default()
                    .push(index);
            }
        }
        let decl_by_value_syntax = self
            .decls
            .iter()
            .enumerate()
            .filter_map(|(i, decl)| decl.value_expr_syntax.map(|syntax| (syntax, i)))
            .collect::<HashMap<_, _>>();
        let decl_by_value_range = self
            .decls
            .iter()
            .enumerate()
            .filter_map(|(i, decl)| decl.value_expr_syntax.map(|syntax| (syntax.get_range(), i)))
            .collect::<HashMap<_, _>>();
        let mut decls_by_owner_syntax: HashMap<LuaSyntaxId, Vec<usize>> = HashMap::new();
        for (index, decl) in self.decls.iter().enumerate() {
            if let Some(syntax) = decl.owner_syntax {
                decls_by_owner_syntax.entry(syntax).or_default().push(index);
            }
        }
        let operator_by_owner_name = self
            .operators
            .iter()
            .enumerate()
            .map(|(i, op)| ((op.owner.clone(), op.name.clone()), i))
            .collect::<HashMap<_, _>>();

        let mut facts = FileFacts {
            file_id: self.file_id,
            decls: self.decls,
            scopes: self.scopes,
            type_defs: self.type_defs,
            members: self.members,
            name_uses: self.name_uses,
            member_uses: self.member_uses,
            signatures: self.signatures,
            module_export: self.module_export,
            module_visibility: self.module_visibility,
            is_meta: self.is_meta,
            version_conds: self.module_version_conds,
            operators: self.operators,
            namespace: self.namespace,
            usings: self.usings,
            diagnostic_disables: self.diagnostic_disables,
            file_diagnostic_disabled: self.file_diagnostic_disabled,
            file_diagnostic_enabled: self.file_diagnostic_enabled,
            annotation_errors: self.annotation_errors,
            setmetatable_calls: self.setmetatable_calls,
            unconstrained_generic_names,
            generic_param_constraints_by_name,
            name_use_by_start,
            decl_by_range_start,
            member_by_range_start,
            visible_decls_by_name,
            decl_by_name,
            decl_by_id,
            member_by_id,
            member_use_by_syntax: self.member_use_by_syntax,
            members_by_receiver: HashMap::new(),
            member_by_value_syntax,
            type_def_by_id,
            members_by_owner: HashMap::new(),
            members_by_owner_name: HashMap::new(),
            members_by_name: HashMap::new(),
            type_def_by_full_name,
            type_def_by_name,
            type_defs_by_name_end,
            type_defs_by_owner_syntax,
            decl_by_value_syntax,
            decl_by_value_range,
            decls_by_owner_syntax,
            members_by_owner_syntax: self.members_by_owner_syntax,
            signature_by_closure,
            signature_by_position,
            operator_by_owner_name,
            field_member_by_type_name: HashMap::new(),
        };

        for (index, member) in facts.members.iter().enumerate() {
            if let Some(receiver) = facts.member_receiver(member)
                && receiver.is_exact()
                && !member.key.is_none()
            {
                let receiver = receiver.clone();
                facts
                    .members_by_receiver
                    .entry(receiver)
                    .or_default()
                    .entry(member.key.clone())
                    .or_default()
                    .push(index);
            }
            if let Some(name) = member.key.name() {
                facts
                    .members_by_name
                    .entry(SmolStr::new(name))
                    .or_default()
                    .push(index);
            }
            if !facts.is_direct_member(member) {
                continue;
            }
            facts
                .members_by_owner
                .entry(member.owner.clone())
                .or_default()
                .push(index);
            if let Some(name) = member.key.name() {
                let name_smol = SmolStr::new(name);
                facts
                    .members_by_owner_name
                    .entry((member.owner.clone(), name_smol.clone()))
                    .or_default()
                    .push(index);
                facts
                    .field_member_by_type_name
                    .entry((member.owner.clone(), name_smol))
                    .or_insert(index);
            }
        }
        facts
    }

    fn extend_module_version_conds(
        &mut self,
        conditions: impl IntoIterator<Item = LuaVersionCondition>,
    ) {
        for condition in conditions {
            if !self.module_version_conds.contains(&condition) {
                self.module_version_conds.push(condition);
            }
        }
    }

    /// Version tags on the module export's declaration (`local M = {}` ... `return M`)
    /// describe the module as a whole, unlike tags on exported members.
    fn collect_export_module_version_conds(&mut self) {
        let decl_id = match &self.module_export {
            ModuleExport::Decl { decl, .. } => decl.clone(),
            _ => return,
        };
        let Some(owner_syntax) = self
            .decls
            .iter()
            .find(|decl| decl.id == decl_id)
            .and_then(|decl| decl.owner_syntax)
        else {
            return;
        };
        let Some(versions) = self
            .signature_doc_map
            .get(&owner_syntax)
            .map(|docs| docs.versions.clone())
        else {
            return;
        };
        self.extend_module_version_conds(versions);
    }

    fn collect_doc_comment(&mut self, comment: &LuaComment, text: &str) {
        let owner = comment.get_owner();
        let owner_syntax = owner.as_ref().map(|owner| owner.get_syntax_id());
        if let Some(owner_syntax) = owner_syntax {
            self.doc_comment_owners.insert(owner_syntax);
        }
        let tags: Vec<LuaDocTag> = comment.get_doc_tags().collect();
        let is_meta_comment = tags.iter().any(|tag| matches!(tag, LuaDocTag::Meta(_)));
        // `---@deprecated` ownership (mirrors old `analyze_deprecated` tag-position semantics):
        // 1) if the next tag is `@field` → only mark that field;
        // 2) otherwise → mark the type (`@class`/`@alias`/`@enum`) + statement owner (decl/member/signature).
        // Consecutive doc lines in one comment block are merged into one LuaComment by the parser; tag order is line order.
        let mut field_deprecated: HashMap<usize, Option<SmolStr>> = HashMap::new();
        // Set only for owner-level deprecation. A deprecated tag immediately
        // followed by `@field` is recorded in `field_deprecated` instead and
        // must not mark the type or signature below.
        let mut owner_type_deprecated = false;
        let mut owner_type_deprecated_message: Option<SmolStr> = None;
        for (idx, tag) in tags.iter().enumerate() {
            let Some(message) = deprecated_tag_message(tag) else {
                continue;
            };
            if matches!(tags.get(idx + 1), Some(LuaDocTag::Field(_))) {
                field_deprecated.insert(idx + 1, message);
            } else {
                owner_type_deprecated = true;
                if message.is_some() {
                    owner_type_deprecated_message = message;
                }
            }
        }
        self.current_comment_deprecated = owner_type_deprecated;
        self.current_comment_deprecated_message = owner_type_deprecated_message.clone();
        if owner_type_deprecated
            && let Some(owner_syntax) = owner_syntax
            && let Some(message) = &owner_type_deprecated_message
        {
            self.doc_deprecated_messages
                .insert(owner_syntax, message.clone());
        }
        for (idx, tag) in tags.iter().enumerate() {
            match tag {
                LuaDocTag::Namespace(ns_tag) => {
                    // An incomplete `---@namespace <??>` has no name token, so don't clear an already parsed namespace.
                    if let Some(name) = ns_tag.get_name_token() {
                        self.namespace = Some(name.get_name_text().into());
                    }
                }
                LuaDocTag::Using(using_tag) => {
                    if let Some(name) = using_tag.get_name_token() {
                        self.usings.push(name.get_name_text().into());
                    }
                }
                LuaDocTag::Class(class_tag) => {
                    let supers = class_tag
                        .get_supers()
                        .map(|list| list.get_types().collect())
                        .unwrap_or_default();
                    self.push_type_def(
                        class_tag.get_name_token(),
                        TypeDefKind::Class,
                        class_tag.get_type_flag(),
                        supers,
                        collect_generics(class_tag.get_generic_decl()),
                        owner_type_deprecated,
                        owner_type_deprecated_message.clone(),
                        None,
                        owner_syntax,
                    );
                }
                LuaDocTag::Alias(alias_tag) => {
                    self.push_type_def(
                        alias_tag.get_name_token(),
                        TypeDefKind::Alias,
                        alias_tag.get_type_flag(),
                        Vec::new(),
                        collect_generics(alias_tag.get_generic_decl_list()),
                        owner_type_deprecated,
                        owner_type_deprecated_message.clone(),
                        alias_tag.get_type().map(|t| t.get_syntax_id()),
                        owner_syntax,
                    );
                }
                LuaDocTag::Enum(enum_tag) => {
                    self.push_type_def(
                        enum_tag.get_name_token(),
                        TypeDefKind::Enum,
                        enum_tag.get_type_flag(),
                        Vec::new(),
                        Vec::new(),
                        owner_type_deprecated,
                        owner_type_deprecated_message.clone(),
                        None,
                        owner_syntax,
                    );
                }
                LuaDocTag::Field(field_tag) => {
                    if self.current_class.is_none() {
                        self.annotation_errors.push(AnnotationError {
                            range: field_tag.get_range(),
                            message: SmolStr::new("`@field` must be used under a `@class`"),
                        });
                    }
                    let deprecated_message = field_deprecated.get(&idx).cloned().flatten();
                    self.collect_field_member(
                        &field_tag,
                        field_deprecated.contains_key(&idx),
                        deprecated_message,
                    );
                }
                LuaDocTag::Operator(operator_tag) => {
                    let Some(name_token) = operator_tag.get_name_token() else {
                        continue;
                    };
                    let name = SmolStr::new(name_token.get_name_text());
                    if !is_operator_name(&name) {
                        self.annotation_errors.push(AnnotationError {
                            range: name_token.get_range(),
                            message: SmolStr::new(format!("unknown operator `{name}`")),
                        });
                        // Do not register an invalid operator: downstream
                        // consumers expect every `OperatorDef` name to be valid.
                        continue;
                    }
                    if let (Some(owner), Some(returns)) =
                        (self.current_class.clone(), operator_tag.get_return_type())
                    {
                        let params = operator_tag
                            .get_param_list()
                            .map(|list| {
                                list.get_types()
                                    .map(|doc_type| doc_type.get_syntax_id())
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.operators.push(OperatorDef {
                            owner,
                            name,
                            params,
                            returns: returns.get_syntax_id(),
                        });
                    }
                }
                LuaDocTag::Readonly(readonly) => {
                    let _ = readonly;
                    if let Some(owner_syntax) = owner_syntax {
                        self.doc_readonly_owners.insert(owner_syntax);
                    }
                }
                LuaDocTag::Nodiscard(nodiscard) => {
                    if let Some(owner_syntax) = owner_syntax {
                        use emmylua_parser::LuaDocDescriptionOwner;
                        let message = nodiscard
                            .get_description()
                            .map(|desc| SmolStr::new(desc.get_description_text()))
                            .unwrap_or_default();
                        // A `---@nodiscard` without a description must still be recorded (Some("") means NoDiscard).
                        self.signature_doc_map
                            .entry(owner_syntax)
                            .or_default()
                            .nodiscard = Some(message);
                    }
                }
                LuaDocTag::Type(type_tag) => {
                    if let Some(owner_syntax) = owner_syntax {
                        let types: Vec<LuaSyntaxId> = type_tag
                            .get_type_list()
                            .map(|ty| ty.get_syntax_id())
                            .collect();
                        if !types.is_empty() {
                            self.doc_type_map.insert(owner_syntax, types);
                        }
                    }
                }
                LuaDocTag::Module(module_tag) => {
                    if let (Some(owner_syntax), Some(string_token)) =
                        (owner_syntax, module_tag.get_string_token())
                    {
                        self.doc_module_map
                            .insert(owner_syntax, SmolStr::new(string_token.get_value()));
                    }
                }
                LuaDocTag::Param(param_tag) => {
                    let Some(doc_type) = param_tag.get_type() else {
                        continue;
                    };
                    let Some(name) = param_tag
                        .get_name_token()
                        .map(|token| SmolStr::new(token.get_name_text()))
                        .or_else(|| param_tag.is_vararg().then(|| SmolStr::new("...")))
                    else {
                        continue;
                    };
                    let constructor = owner_syntax.and_then(|owner| {
                        self.pending_constructor
                            .take()
                            .filter(|(pending_owner, _)| *pending_owner == owner)
                            .map(|(_, attribute)| attribute)
                    });
                    if let Some(owner_syntax) = owner_syntax {
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        if param_tag.is_nullable() {
                            entry.nullable_params.push(name.clone());
                        }
                        if let Some(attribute) = constructor {
                            entry.constructor_params.push((name.clone(), attribute));
                        }
                        entry.param_types.push((name, doc_type.get_syntax_id()));
                    }
                }
                LuaDocTag::AttributeUse(attribute_use_tag) => {
                    if let Some(owner_syntax) = owner_syntax {
                        if let Some(attribute) = collect_constructor_attribute(attribute_use_tag) {
                            self.pending_constructor = Some((owner_syntax, attribute));
                        }
                        if is_lsp_delayed_definition(attribute_use_tag) {
                            self.delayed_definition_owners.insert(owner_syntax);
                        }
                        // `---@[deprecated]` / `---@[deprecated("message")]`: the attribute form
                        // of `---@deprecated`. A following `@field` marks only that field (handled
                        // above); otherwise it applies to the type/signature/declaration owner.
                        if owner_type_deprecated && deprecated_tag_message(tag).is_some() {
                            let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                            entry.deprecated = true;
                            entry.deprecated_message = owner_type_deprecated_message.clone();
                            self.doc_deprecated_owners.insert(owner_syntax);
                        }
                    }
                }
                LuaDocTag::Return(return_tag) => {
                    if let Some(owner_syntax) = owner_syntax {
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        let infos = return_tag.get_info_list();
                        // Named/anonymous `---@return`s all go into `returns` in source order
                        // as the "main return rows"; `return_overloads` keeps only real `---@return_overload`.
                        // Names are stored separately in `named_returns` so the presentation layer can restore `-> name: type`.
                        for (doc_type, name) in infos {
                            if let Some(name_token) = name {
                                entry.named_returns.push((
                                    name_token.get_name_text().into(),
                                    doc_type.get_syntax_id(),
                                ));
                            }
                            entry.returns.push(doc_type.get_syntax_id());
                        }
                    }
                }
                LuaDocTag::Raises(raises_tag) => {
                    if let Some(owner_syntax) = owner_syntax
                        && let Some(doc_type) = raises_tag.get_type()
                    {
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        entry.raises.push(doc_type.get_syntax_id());
                    }
                }
                LuaDocTag::ReturnOverload(overload_tag) => {
                    if let Some(owner_syntax) = owner_syntax {
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        let slots: Vec<_> = overload_tag.get_info_list();
                        entry.return_overload_rows.push(slots.len());
                        for (doc_type, name) in slots {
                            let name = name.map(|token| token.get_name_text().into());
                            entry
                                .return_overloads
                                .push((name, doc_type.get_syntax_id()));
                        }
                    }
                }
                LuaDocTag::ReturnCast(return_cast_tag) => {
                    if let Some(owner_syntax) = owner_syntax {
                        let Some(name_token) = return_cast_tag.get_name_token() else {
                            continue;
                        };
                        let op_types: Vec<_> = return_cast_tag.get_op_types().collect();
                        let Some(cast_op) = op_types.first() else {
                            continue;
                        };
                        let Some(cast_type) = cast_op.get_type() else {
                            continue;
                        };
                        let fallback = op_types.get(1).and_then(|op| op.get_type());
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        entry.return_cast = Some(SignatureReturnCast {
                            name: name_token.get_name_text().into(),
                            cast: cast_type.get_syntax_id(),
                            fallback: fallback.map(|ty| ty.get_syntax_id()),
                        });
                    }
                }
                LuaDocTag::Overload(overload_tag) => {
                    if let Some(doc_type) = overload_tag.get_type() {
                        // Comment block on a function statement → signature overload;
                        // `---@overload` immediately after `---@class X` → type call overload.
                        // Function values assigned in a local/assignment statement
                        // (`local add = function(...)`) also document the signature.
                        let owner_is_function =
                            owner.as_ref().is_some_and(doc_owner_has_function_value);
                        if !owner_is_function
                            && let Some(type_def_id) = self.current_class.clone()
                            && let Some(def) =
                                self.type_defs.iter_mut().find(|def| def.id == type_def_id)
                        {
                            def.call_overloads.push(doc_type.get_syntax_id());
                        } else if let Some(owner_syntax) = owner_syntax {
                            self.signature_doc_map
                                .entry(owner_syntax)
                                .or_default()
                                .overloads
                                .push(doc_type.get_syntax_id());
                        }
                    }
                }
                LuaDocTag::Generic(generic_tag) => {
                    if let Some(owner_syntax) = owner_syntax {
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        entry
                            .generic_params
                            .extend(collect_generics(generic_tag.get_generic_decl_list()));
                    }
                }
                LuaDocTag::Deprecated(_) => {
                    // No following @field: applies to the type (class/alias/enum tag) + statement owner.
                    if let Some(owner_syntax) = owner_syntax
                        && owner_type_deprecated
                    {
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        entry.deprecated = true;
                        entry.deprecated_message = owner_type_deprecated_message.clone();
                        self.doc_deprecated_owners.insert(owner_syntax);
                    }
                }
                LuaDocTag::Diagnostic(diag_tag) => {
                    self.collect_diagnostic_tag(comment, diag_tag, text);
                }
                LuaDocTag::Async(_) => {
                    if let Some(owner_syntax) = owner_syntax {
                        self.signature_doc_map
                            .entry(owner_syntax)
                            .or_default()
                            .is_async = true;
                    }
                }
                LuaDocTag::Meta(meta_tag) => {
                    // `---@meta`: Meta flag for type definitions in this file (mirrors old analyzer.is_meta).
                    self.is_meta = true;
                    self.meta_name = meta_tag
                        .get_name_token()
                        .map(|token| token.get_name_text().into());
                }
                LuaDocTag::Visibility(visibility_tag) => {
                    // `---@internal/@public/...`: attributed to the owner statement (declaration / return statement).
                    if let Some(owner_syntax) = owner_syntax
                        && let Some(token) = visibility_tag.get_visibility_token()
                        && let Some(kind) = token.get_visibility()
                    {
                        self.visibility_labels.insert(owner_syntax, kind);
                    }
                }
                LuaDocTag::Version(version_tag) => {
                    let conditions: Vec<LuaVersionCondition> = version_tag
                        .get_version_list()
                        .filter_map(|version| version.get_version_condition())
                        .collect();
                    if conditions.is_empty() {
                        continue;
                    }
                    // A comment block with `---@meta` marks the file as a module,
                    // and a tag on the top-level return or on the exported
                    // declaration describes the module itself. Tags on ordinary
                    // declarations/members are declaration-level only.
                    let is_top_level_return =
                        matches!(owner.as_ref(), Some(LuaAst::LuaReturnStat(_)))
                            && comment
                                .ancestors::<LuaBlock>()
                                .next()
                                .is_some_and(|block| block.get_parent::<LuaChunk>().is_some());
                    if is_meta_comment || is_top_level_return {
                        self.extend_module_version_conds(conditions.iter().cloned());
                    }
                    if let Some(owner_syntax) = owner_syntax {
                        let entry = self.signature_doc_map.entry(owner_syntax).or_default();
                        entry.versions.extend(conditions);
                    }
                }
                _ => {}
            }
        }
    }

    /// Extracts `---@diagnostic disable[-next-line|-line] / enable` (mirrors old `analyze_diagnostic`).
    fn collect_diagnostic_tag(
        &mut self,
        comment: &LuaComment,
        diag_tag: &LuaDocTagDiagnostic,
        text: &str,
    ) {
        let Some(action_token) = diag_tag.get_action_token() else {
            return;
        };
        let action = action_token.get_text();
        let codes: Vec<DiagnosticCode> = diag_tag
            .get_code_list()
            .map(|list| {
                list.get_codes()
                    .filter_map(|code| DiagnosticCode::from_str(code.get_name_text()).ok())
                    .collect()
            })
            .unwrap_or_default();
        match action {
            "disable" => {
                // File-level (top-level block of chunk) → file-level disable; otherwise disable for the affecting block range.
                let owner_block = comment.ancestors::<LuaBlock>().next();
                let is_file_disable = owner_block
                    .as_ref()
                    .is_some_and(|block| block.get_parent::<LuaChunk>().is_some());
                if is_file_disable {
                    let codes = if codes.is_empty() {
                        DiagnosticCode::all()
                    } else {
                        codes
                    };
                    self.file_diagnostic_disabled.extend(codes);
                } else if let Some(block) = owner_block {
                    push_diagnostic_disables(
                        &mut self.diagnostic_disables,
                        block.get_range(),
                        codes,
                    );
                }
            }
            "disable-next-line" => {
                let comment_range = comment.get_range();
                let comment_end_line = line_index(text, comment_range.end());
                // Ignore if there is no next line (mirrors old logic: skip when get_line_range fails).
                let Some(next_line_range) = line_range(text, comment_end_line + 1) else {
                    return;
                };
                let valid_range = TextRange::new(comment_range.start(), next_line_range.end());
                push_diagnostic_disables(&mut self.diagnostic_disables, valid_range, codes);
            }
            "disable-line" => {
                let comment_range = comment.get_range();
                let comment_end_line = line_index(text, comment_range.end());
                let Some(line_range) = line_range(text, comment_end_line) else {
                    return;
                };
                push_diagnostic_disables(&mut self.diagnostic_disables, line_range, codes);
            }
            "enable" => {
                if codes.is_empty() {
                    self.file_diagnostic_disabled.clear();
                } else {
                    for code in codes {
                        self.file_diagnostic_disabled.remove(&code);
                        self.file_diagnostic_enabled.insert(code);
                    }
                }
            }
            _ => {}
        }
    }

    /// Collects a type definition (full_name starts as the bare name; namespace is added in post-processing); also records `current_class`.
    #[allow(clippy::too_many_arguments)]
    fn push_type_def(
        &mut self,
        name_token: Option<LuaNameToken>,
        kind: TypeDefKind,
        flag: Option<LuaDocTypeFlag>,
        super_types: Vec<LuaDocType>,
        generic_params: Vec<DocGenericParam>,
        deprecated: bool,
        deprecated_message: Option<SmolStr>,
        alias_type: Option<LuaSyntaxId>,
        owner_syntax: Option<LuaSyntaxId>,
    ) {
        let Some(name_token) = name_token else {
            return;
        };
        let name: SmolStr = name_token.get_name_text().into();
        let super_types = super_types
            .into_iter()
            .map(|ty| ty.get_syntax_id())
            .collect();
        let mut def = TypeDef::new(
            self.file_id,
            self.workspace_id,
            name.clone(),
            name,
            type_visibility(flag.clone()),
            kind,
            name_token.get_range(),
            super_types,
        );
        def.generic_params = generic_params;
        def.alias_type = alias_type;
        def.deprecated = deprecated;
        def.deprecated_message = deprecated_message;
        def.owner_syntax = owner_syntax;
        def.flags = type_def_flags(flag, self.is_meta);
        // Only value enums are masks. An explicit (key) keeps its existing meaning.
        def.flags.enum_flags &= def.kind == TypeDefKind::Enum && !def.flags.enum_key;
        self.current_class = Some(def.id.clone());
        self.type_defs.push(def);
    }

    /// `---@field bar string` → named-type member (owner = current class `TypeDef` id).
    fn collect_field_member(
        &mut self,
        field_tag: &LuaDocTagField,
        deprecated: bool,
        deprecated_message: Option<SmolStr>,
    ) {
        let Some(type_def_id) = self.current_class.clone() else {
            return;
        };
        let Some(key) = field_tag.get_field_key() else {
            return;
        };
        // Integer keys in `@field [1]` are encoded as `LuaMemberKey::Integer` (matching index expression keys).
        let member_key = match &key {
            LuaDocFieldKey::Type(_) => LuaMemberKey::None,
            LuaDocFieldKey::Integer(token) => match token.get_number_value() {
                NumberResult::Int(i) => LuaMemberKey::Integer(i),
                _ => LuaMemberKey::Name(doc_field_key_name(&key)),
            },
            _ => LuaMemberKey::Name(doc_field_key_name(&key)),
        };
        let mut member = Member::new(
            self.file_id,
            field_tag
                .get_field_key_range()
                .unwrap_or_else(|| field_tag.get_range()),
            member_key,
            type_def_id,
            MemberSource::DocField,
        );
        member.index_key_syntax = match &key {
            LuaDocFieldKey::Type(ty) => Some(ty.get_syntax_id()),
            _ => None,
        };
        member.is_nullable = field_tag.is_nullable();
        member.value_syntax = field_tag
            .get_type()
            .map(|doc_type| doc_type.get_syntax_id());
        member.deprecated = deprecated;
        member.deprecated_message = deprecated_message;
        // Access visibility annotation: `---@field private pin string` (prefix) or `---@field x number @private` (trailing).
        member.visibility = field_tag
            .syntax()
            .children_with_tokens()
            .filter_map(|it| it.into_token())
            .find(|token| {
                let kind: emmylua_parser::LuaTokenKind = token.kind().into();
                matches!(
                    kind,
                    emmylua_parser::LuaTokenKind::TkDocVisibility
                        | emmylua_parser::LuaTokenKind::TkTagVisibility
                )
            })
            .and_then(emmylua_parser::LuaDocVisibilityToken::cast)
            .and_then(|token| token.get_visibility())
            .unwrap_or(VisibilityKind::Public);
        self.mark_member(&mut member);
        self.members.push(member);
    }

    fn enter(&mut self, node: &LuaAst, text: &str) {
        match node {
            LuaAst::LuaChunk(chunk) => self.push_scope(chunk.get_range(), ScopeKind::Chunk),
            LuaAst::LuaBlock(block) => {
                // The repeat body and until condition share a scope (Lua semantics: body locals are visible in the condition).
                let is_repeat_body = block
                    .syntax()
                    .parent()
                    .is_some_and(|parent| parent.kind() == LuaSyntaxKind::RepeatStat.into());
                if !is_repeat_body {
                    self.push_scope(block.get_range(), ScopeKind::Block);
                }
            }
            LuaAst::LuaComment(comment) => self.collect_doc_comment(comment, text),
            LuaAst::LuaLocalStat(stat) => {
                self.push_scope(stat.get_range(), ScopeKind::LocalStat);
                self.current_owner_syntax = Some(stat.get_syntax_id());
                self.collect_local_stat(stat);
                self.current_comment_deprecated = false;
                self.current_comment_deprecated_message = None;
            }
            LuaAst::LuaAssignStat(stat) => {
                self.push_scope(stat.get_range(), ScopeKind::AssignStat);
                self.current_owner_syntax = Some(stat.get_syntax_id());
                self.collect_assign_stat(stat);
                self.current_comment_deprecated = false;
                self.current_comment_deprecated_message = None;
            }
            LuaAst::LuaForStat(stat) => {
                let scope_range = stat
                    .get_block()
                    .map(|block| block.get_range())
                    .unwrap_or_else(|| stat.get_range());
                self.push_scope(scope_range, ScopeKind::ForStat);
                self.current_owner_syntax = Some(stat.get_syntax_id());
                if let Some(var) = stat.get_var_name() {
                    self.add_decl(
                        var.get_name_text().into(),
                        DeclKind::Local {
                            is_const: true,
                            is_iter: true,
                            is_close: false,
                        },
                        var.get_range(),
                    );
                }
            }
            LuaAst::LuaForRangeStat(stat) => {
                let scope_range = stat
                    .get_block()
                    .map(|block| block.get_range())
                    .unwrap_or_else(|| stat.get_range());
                self.push_scope(scope_range, ScopeKind::ForRangeStat);
                self.current_owner_syntax = Some(stat.get_syntax_id());
                for var in stat.get_var_name_list() {
                    self.add_decl(
                        var.get_name_text().into(),
                        DeclKind::Local {
                            is_const: true,
                            is_iter: true,
                            is_close: false,
                        },
                        var.get_range(),
                    );
                }
            }
            LuaAst::LuaFuncStat(stat) => {
                self.push_scope(stat.get_range(), ScopeKind::FuncStat);
                self.current_owner_syntax = Some(stat.get_syntax_id());
                self.collect_func_stat(stat);
                self.current_comment_deprecated = false;
                self.current_comment_deprecated_message = None;
            }
            LuaAst::LuaLocalFuncStat(stat) => {
                // `local function f`: the name is registered in the **outer scope** (visible after the function ends),
                // while parameters/body live in inner FuncStat + Closure scopes.
                // owner_syntax must be set before add_decl_with_value (for doc comment ownership).
                self.current_owner_syntax = Some(stat.get_syntax_id());
                if let (Some(local_name), Some(closure)) =
                    (stat.get_local_name(), stat.get_closure())
                {
                    if let Some(name) = local_name.get_name_token() {
                        self.add_decl_with_value(
                            name.get_name_text().into(),
                            DeclKind::Local {
                                is_const: false,
                                is_iter: false,
                                is_close: false,
                            },
                            name.get_range(),
                            Some(closure.get_syntax_id()),
                        );
                    }
                }
                self.push_scope(stat.get_range(), ScopeKind::FuncStat);
            }
            LuaAst::LuaRepeatStat(stat) => {
                self.push_scope(stat.get_range(), ScopeKind::Repeat);
            }
            LuaAst::LuaClosureExpr(closure) => {
                self.push_scope(closure.get_range(), ScopeKind::Closure);
                // Parameters and locals in the function body belong to the closure scope and must not inherit the outer `---@type`.
                // Signature docs still belong to the outer statement (LocalStat/FuncStat), so save them now and use them in
                // collect_signature; after collect_params, the body uses the closure owner.
                let statement_owner = self.current_owner_syntax;
                self.current_owner_syntax = Some(closure.get_syntax_id());
                self.collect_params(closure);
                self.collect_signature(closure, statement_owner);
            }
            LuaAst::LuaNameExpr(name_expr) => {
                if let Some(name) = name_expr.get_name_text() {
                    self.name_uses.push(NameUse {
                        syntax: name_expr.get_syntax_id(),
                        name: name.into(),
                    });
                }
            }
            LuaAst::LuaLiteralExpr(literal)
                if matches!(literal.get_literal(), Some(LuaLiteralToken::Dots(_))) =>
            {
                // Varargs bind only in the nearest function; they cannot be captured.
                if literal
                    .ancestors::<LuaClosureExpr>()
                    .next()
                    .and_then(|closure| closure.get_params_list())
                    .is_some_and(|params| {
                        params
                            .get_params()
                            .any(|param| param.is_dots() && param.get_name_token().is_none())
                    })
                {
                    self.name_uses.push(NameUse {
                        syntax: literal.get_syntax_id(),
                        name: SmolStr::new("..."),
                    });
                }
            }
            LuaAst::LuaIndexExpr(index_expr) => {
                self.collect_member_use(index_expr);
            }
            LuaAst::LuaTableExpr(table) => {
                // Anonymous table literal: fields are collected into a synthetic owner (`return { x = 1 }` etc.).
                let owner = SemanticId::member(self.file_id, table.get_range());
                self.collect_table_fields(&table, owner);
            }
            _ => {}
        }
    }

    fn leave(&mut self, node: &LuaAst) {
        if is_scope_owner(node) {
            // The repeat body's Block was not pushed, so it must not be popped.
            if matches!(node.syntax().kind().into(), LuaSyntaxKind::Block)
                && node
                    .syntax()
                    .parent()
                    .is_some_and(|parent| parent.kind() == LuaSyntaxKind::RepeatStat.into())
            {
                return;
            }
            self.scope_stack.pop();
        }
    }

    /// Slot for a multi-return assignment: in `local a, b = f()`, b points to the 2nd return value of f();
    /// in `local a, b, c = f(), g()`, c points to the 2nd return value of g().
    fn assignment_value_slot(
        value_exprs: &[LuaExpr],
        index: usize,
    ) -> (Option<LuaSyntaxId>, Option<usize>) {
        if let Some(expr) = value_exprs.get(index) {
            return (Some(expr.get_syntax_id()), Some(0));
        }
        if let Some(expr) = value_exprs.last() {
            let last_index = value_exprs.len() - 1;
            return (Some(expr.get_syntax_id()), Some(index - last_index));
        }
        (None, None)
    }

    fn collect_local_stat(&mut self, stat: &LuaLocalStat) {
        let name_list = stat.get_local_name_list().collect::<Vec<_>>();
        let value_exprs = stat.get_value_exprs().collect::<Vec<_>>();

        for (index, local_name) in name_list.iter().enumerate() {
            let Some(name_token) = local_name.get_name_token() else {
                continue;
            };
            let attrib = local_name.get_attrib();
            let is_const = attrib.as_ref().is_some_and(|a| a.is_const());
            let is_close = attrib.as_ref().is_some_and(|a| a.is_close());
            // Only record when the name directly corresponds to a value expression (in `local a, b = f()`, b points to the 2nd slot of the whole f()).
            let (value_expr_syntax, multi_return_index) =
                Self::assignment_value_slot(&value_exprs, index);
            let decl_id = self.add_decl_with_value(
                name_token.get_name_text().into(),
                DeclKind::Local {
                    is_const,
                    is_iter: false,
                    is_close,
                },
                name_token.get_range(),
                value_expr_syntax,
            );
            if let Some(decl) = self.decls.last_mut() {
                decl.doc_type_index = Some(index);
                if let Some(multi_return_index) = multi_return_index {
                    decl.multi_return_index = Some(multi_return_index);
                }
            }
            // `local T = { ... }`: table fields are T's members (owner = T's declaration id).
            if let Some(LuaExpr::TableExpr(table)) = value_exprs.get(index) {
                self.collect_table_fields(table, decl_id);
            }
        }
    }

    fn collect_assign_stat(&mut self, stat: &LuaAssignStat) {
        let (vars, value_exprs) = stat.get_var_and_expr_list();
        for (idx, var) in vars.iter().enumerate() {
            let value_expr_syntax = value_exprs.get(idx).map(|expr| expr.get_syntax_id());
            match var {
                LuaVarExpr::NameExpr(name_expr) => {
                    let Some(name_token) = name_expr.get_name_token() else {
                        continue;
                    };
                    let name = name_token.get_name_text();
                    let existing = self
                        .find_visible_decl_before_offset(name, name_expr.get_position())
                        .map(|decl| decl.id.clone());
                    if let Some(decl_id) = existing
                        && name != "_"
                    {
                        self.written_decl_ids.insert(decl_id);
                    } else if name != "_" {
                        let (value_expr_syntax, multi_return_index) =
                            Self::assignment_value_slot(&value_exprs, idx);
                        let _decl_id = self.add_decl_with_value(
                            name.into(),
                            DeclKind::Global,
                            name_token.get_range(),
                            value_expr_syntax,
                        );
                        if let Some(multi_return_index) = multi_return_index
                            && let Some(decl) = self.decls.last_mut()
                        {
                            decl.multi_return_index = Some(multi_return_index);
                        }
                    }
                }
                LuaVarExpr::IndexExpr(index_expr) => {
                    self.collect_member_from_index_expr(index_expr, value_expr_syntax, false);
                }
            }
        }
    }

    fn collect_func_stat(&mut self, stat: &LuaFuncStat) {
        let Some(func_name) = stat.get_func_name() else {
            return;
        };
        let Some(closure) = stat.get_closure() else {
            return;
        };

        match func_name {
            LuaVarExpr::NameExpr(name_expr) => {
                if let Some(name_token) = name_expr.get_name_token() {
                    let name = name_token.get_name_text();
                    let existing = self
                        .find_visible_decl_before_offset(name, name_expr.get_position())
                        .map(|decl| decl.id.clone());
                    if let Some(decl_id) = existing {
                        self.written_decl_ids.insert(decl_id);
                    } else {
                        self.add_decl_with_value(
                            name.into(),
                            DeclKind::Global,
                            name_token.get_range(),
                            Some(closure.get_syntax_id()),
                        );
                    }
                }
            }
            LuaVarExpr::IndexExpr(index_expr) => {
                let is_method = index_expr
                    .get_index_token()
                    .is_some_and(|token| token.is_colon());
                self.collect_member_from_index_expr(
                    &index_expr,
                    Some(closure.get_syntax_id()),
                    is_method,
                );
            }
        }
        // Parameters and signatures are collected on ClosureExpr enter (to avoid duplicates).
    }

    /// `a.b.c = v` → Member{ owner: SemanticId, name }. The owner is resolved from the prefix:
    /// local in this file → `Decl`; global name → `Name(path)` (linked in phase 2).
    fn collect_member_from_index_expr(
        &mut self,
        index_expr: &LuaIndexExpr,
        value_syntax: Option<LuaSyntaxId>,
        is_method: bool,
    ) {
        let use_index = self.collect_member_use(index_expr);
        let member_use = &mut self.member_uses[use_index];
        member_use.is_write = true;
        if member_use.key.is_none() {
            return;
        }
        let member_key = member_use.key.clone();
        let Some(owner) = member_use.owner.clone() else {
            return;
        };
        let key_range = member_use.key_range;
        let implicit_self = member_use
            .access_path
            .as_ref()
            .and_then(|path| self.decls.iter().find(|decl| decl.id == path.root))
            .filter(|decl| decl.is_implicit_self)
            .and_then(|decl| decl.owner_syntax);
        // `_G.name = value` / `_ENV.name = value` also defines a real global declaration.
        if let Some(LuaExpr::NameExpr(prefix_name)) = index_expr.get_prefix_expr()
            && matches!(prefix_name.get_name_text().as_deref(), Some("_G" | "_ENV"))
            && let LuaMemberKey::Name(global_name) = &member_key
            && let Some(range) = index_expr.get_index_key().and_then(|key| key.get_range())
            && self
                .find_visible_decl_before_offset(global_name.as_str(), range.start())
                .is_none()
        {
            self.add_decl_with_value(global_name.clone(), DeclKind::Global, range, value_syntax);
        }
        let mut member = Member::new(
            self.file_id,
            key_range,
            member_key,
            owner,
            MemberSource::Runtime {
                access: index_expr.get_syntax_id(),
            },
        );
        member.value_syntax = value_syntax;
        member.is_method = is_method;
        member.implicit_self = implicit_self;
        member.deprecated = self.current_comment_deprecated;
        member.deprecated_message = self.current_comment_deprecated_message.clone();
        // A `---@type` annotation on the assignment statement is also attached to the runtime member, as a fallback annotation for flow member assignment.
        if member.doc_type_syntax.is_none()
            && let Some(owner_syntax) = self.current_owner_syntax
            && let Some(type_syntaxes) = self.doc_type_map.get(&owner_syntax)
        {
            member.doc_type_syntax = type_syntaxes.first().copied();
        }
        self.mark_member(&mut member);
        if let Some(owner_syntax) = self.current_owner_syntax {
            self.members_by_owner_syntax
                .entry(owner_syntax)
                .or_default()
                .push(self.members.len());
        }
        self.members.push(member);
    }

    fn collect_member_use(&mut self, index: &LuaIndexExpr) -> usize {
        let syntax = index.get_syntax_id();
        if let Some(&index) = self.member_use_by_syntax.get(&syntax) {
            return index;
        }
        let index_key = index.get_index_key();
        let key_expr = match &index_key {
            Some(LuaIndexKey::Expr(expr)) => Some(expr.get_syntax_id()),
            _ => None,
        };
        let key = index_key
            .as_ref()
            .and_then(member_key_from_index_key)
            .unwrap_or(LuaMemberKey::None);
        let raw = self.access_path(LuaExpr::IndexExpr(index.clone()), false);
        let receiver = index
            .get_prefix_expr()
            .and_then(|expr| self.access_path(expr, true))
            .map(|(path, _)| path);
        let owner = receiver.as_ref().map(|receiver| {
            let SemanticId::Name(root) = &receiver.root else {
                return receiver.root.clone();
            };
            if receiver.keys.is_empty() {
                return receiver.root.clone();
            }
            // 限定名称仅用于既有静态关联, 运行时索引始终保留各段语义键.
            let mut name = root.as_str().to_owned();
            for key in &receiver.keys {
                name.push('.');
                match key {
                    LuaMemberKey::Name(part) => name.push_str(part),
                    key => name.push_str(&key.to_path()),
                }
            }
            SemanticId::name(SmolStr::new(name))
        });
        let use_index = self.member_uses.len();
        self.member_uses.push(MemberUse {
            syntax,
            is_write: false,
            key,
            key_range: member_key_range(index),
            key_expr,
            root_syntax: raw.as_ref().map(|(_, syntax)| *syntax),
            access_path: raw.map(|(path, _)| path),
            receiver,
            owner,
        });
        self.member_use_by_syntax.insert(syntax, use_index);
        use_index
    }

    /// 将表达式解析为「根 + 成员键路径」; 根按词法可见声明确定, 不做类型推断或别名展开.
    /// `resolve_self` 为 true 时, `self` 会解析为所在方法的隐含接收者.
    fn access_path(
        &self,
        mut expr: LuaExpr,
        resolve_self: bool,
    ) -> Option<(AccessPath, LuaSyntaxId)> {
        let mut keys = Vec::new();
        loop {
            match expr {
                LuaExpr::ParenExpr(paren) => expr = paren.get_expr()?,
                LuaExpr::IndexExpr(index) => {
                    keys.push(
                        index
                            .get_index_key()
                            .as_ref()
                            .and_then(member_key_from_index_key)
                            .unwrap_or(LuaMemberKey::None),
                    );
                    expr = index.get_prefix_expr()?;
                }
                LuaExpr::NameExpr(name_expr) => {
                    let name = name_expr.get_name_text()?;
                    keys.reverse();
                    let decl = self
                        .find_visible_decl_before_offset(&name, name_expr.get_position())
                        .filter(|decl| !matches!(decl.kind, DeclKind::Global));
                    if resolve_self
                        && let Some(decl) = decl.filter(|decl| decl.is_implicit_self)
                        && let Some(receiver) = implicit_self_receiver_prefix(decl, &name_expr)
                        && let Some((mut path, root_syntax)) = self.access_path(receiver, true)
                    {
                        path.keys.extend(keys);
                        return Some((path, root_syntax));
                    }
                    // Dot-defined table functions often use `self` as the owning table
                    // as well. They have no implicit `self` declaration, so resolve
                    // `self` to the member owner that the VM already uses for them.
                    if decl.is_none()
                        && name == "self"
                        && let Some(closure) = name_expr.ancestors::<LuaClosureExpr>().next()
                        && let Some(member) = self
                            .members
                            .iter()
                            .find(|member| member.value_syntax == Some(closure.get_syntax_id()))
                    {
                        return Some((
                            AccessPath {
                                root: member.owner.clone(),
                                keys,
                            },
                            name_expr.get_syntax_id(),
                        ));
                    }
                    let root = decl
                        .map(|decl| decl.id.clone())
                        .unwrap_or_else(|| SemanticId::name(SmolStr::new(name)));
                    return Some((AccessPath { root, keys }, name_expr.get_syntax_id()));
                }
                _ => return None,
            }
        }
    }

    /// Direct fields of `{ foo = 1, ... }` → owner = the local declaring the table (`Decl`).
    fn collect_table_fields(&mut self, table: &LuaTableExpr, owner: SemanticId) {
        for (field, key) in table.get_fields_with_keys() {
            let key_expr = match &key {
                LuaIndexKey::Expr(expr) => Some(expr.get_syntax_id()),
                _ => None,
            };
            let member_key = member_key_from_index_key(&key)
                .unwrap_or_else(|| LuaMemberKey::Name(SmolStr::new(key.get_path_part())));
            let mut member = Member::new(
                self.file_id,
                field_key_range(&field),
                member_key,
                owner.clone(),
                MemberSource::TableField { key_expr },
            );
            member.value_syntax = field.get_value_expr().map(|expr| expr.get_syntax_id());
            self.mark_member(&mut member);
            self.members.push(member);
        }
    }

    /// Member ownership flags: `---@readonly` / statement-level visibility tags like `---@private`.
    fn mark_member(&self, member: &mut Member) {
        if let Some(owner) = self.current_owner_syntax {
            member.readonly = self.doc_readonly_owners.contains(&owner);
            // `---@private function M.init()` / `---@private M.log = 1`:
            // Statement-level visibility tags apply to runtime members (@field's own tags take precedence).
            if member.visibility == VisibilityKind::Public
                && let Some(visibility) = self.visibility_labels.get(&owner)
            {
                member.visibility = *visibility;
            }
        }
    }

    fn collect_params(&mut self, closure: &LuaClosureExpr) {
        let Some(params) = closure.get_params_list() else {
            return;
        };
        for param in params.get_params() {
            let name = if let Some(token) = param.get_name_token() {
                token.get_name_text().into()
            } else if param.is_dots() {
                SmolStr::new("...")
            } else {
                continue;
            };
            self.add_decl(name, DeclKind::Param, param.get_range());
        }
    }

    /// Extracts the `ClosureExpr` signature (name/method/params + doc annotations).
    fn collect_signature(&mut self, closure: &LuaClosureExpr, doc_owner: Option<LuaSyntaxId>) {
        // At this point current_owner_syntax is the closure itself, so params/self declarations belong to the closure;
        // signature docs are still looked up from the outer statement.
        let mut name = None;
        let mut is_method = false;
        let mut self_range = None;
        if let Some(func_stat) = closure.get_parent::<LuaFuncStat>() {
            if let Some(func_name) = func_stat.get_func_name() {
                match func_name {
                    LuaVarExpr::NameExpr(name_expr) => {
                        name = name_expr.get_name_text().map(Into::into);
                    }
                    LuaVarExpr::IndexExpr(index_expr) => {
                        if let Some(index_token) = index_expr.get_index_token() {
                            is_method = index_token.is_colon();
                            if is_method {
                                self_range = Some(index_token.syntax().text_range());
                            }
                        }
                        name = index_expr
                            .get_index_key()
                            .map(|k| k.get_path_part())
                            .and_then(|p| (!p.is_empty()).then(|| SmolStr::new(p)));
                    }
                }
            }
        }

        let mut is_variadic = false;
        let param_names: Vec<SmolStr> = closure
            .get_params_list()
            .map(|params| {
                params
                    .get_params()
                    .map(|param| {
                        if param.is_dots() {
                            is_variadic = true;
                        }
                        param
                            .get_name_token()
                            .map(|token| token.get_name_text().into())
                            .or_else(|| param.is_dots().then(|| SmolStr::new("...")))
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Register the implicit `self` in methods as a closure-scope parameter so it can participate in flow narrowing.
        // Point the declaration at the method colon: this also lets the unused-self diagnostic grey out the colon
        // (instead of an invisible/zero-width range inside the parameter list).
        if is_method && let Some(self_range) = self_range {
            self.add_implicit_self_decl(SmolStr::new("self"), self_range);
        }

        let mut docs = doc_owner.and_then(|owner| self.signature_doc_map.remove(&owner));
        if docs.is_none() && doc_owner.is_some_and(|owner| self.doc_comment_owners.contains(&owner))
        {
            docs = Some(SignatureDoc::default());
        }

        self.signatures.push(Signature {
            id: SemanticId::signature(self.file_id, closure.get_syntax_id()),
            file_id: self.file_id,
            closure_syntax: closure.get_syntax_id(),
            name,
            is_method,
            owner_syntax: doc_owner,
            param_names,
            is_variadic,
            docs: docs.filter(|doc| !doc.is_empty()).map(Box::new),
        });
    }

    fn add_decl(&mut self, name: SmolStr, kind: DeclKind, name_range: TextRange) -> SemanticId {
        self.add_decl_with_value(name, kind, name_range, None)
    }

    fn add_implicit_self_decl(&mut self, name: SmolStr, name_range: TextRange) -> SemanticId {
        let id = self.add_decl(name, DeclKind::Param, name_range);
        if let Some(decl) = self.decls.last_mut() {
            decl.is_implicit_self = true;
        }
        id
    }

    fn add_decl_with_value(
        &mut self,
        name: SmolStr,
        kind: DeclKind,
        name_range: TextRange,
        value_expr_syntax: Option<LuaSyntaxId>,
    ) -> SemanticId {
        let scope_id = self.scope_stack.last().copied().unwrap_or(0);
        let mut decl = Decl::new(self.file_id, name, kind, name_range);
        decl.scope_id = scope_id;
        decl.value_expr_syntax = value_expr_syntax;
        decl.owner_syntax = self.current_owner_syntax;
        // `@version` docs are collected for every doc-comment owner (not only
        // closures), so table globals such as `bit = {}` keep their version
        // conditions too. Signature docs are consumed later for functions; copy
        // the conditions now.
        decl.version_conds = decl
            .owner_syntax
            .and_then(|owner| self.signature_doc_map.get(&owner))
            .map(|docs| docs.versions.clone())
            .unwrap_or_default();
        let decl_id = decl.id.clone();
        self.scopes[scope_id as usize]
            .children
            .push(ScopeChild::Decl(decl_id.clone()));
        self.decls.push(decl);
        decl_id
    }

    /// A type definition's full_name depends on namespace (which may appear after the class definition) — completed in post-processing.
    /// Also rebuilds identity so id.full_name stays consistent with def.full_name.
    fn finalize_type_defs(&mut self) {
        let Some(ns) = &self.namespace else {
            return;
        };
        let mut owner_remap: HashMap<SemanticId, SemanticId> = HashMap::new();
        for def in &mut self.type_defs {
            let old_id = def.id.clone();
            def.full_name = SmolStr::new(format!("{}.{}", ns, def.name));
            let scope = match def.visibility {
                TypeVisibility::Public => TypeScope::Global,
                TypeVisibility::Internal => TypeScope::Internal(self.workspace_id),
                TypeVisibility::Private => TypeScope::File(def.file_id),
            };
            def.id = SemanticId::type_def(scope, def.full_name.clone());
            owner_remap.insert(old_id, def.id.clone());
        }
        // Namespace qualification rebuilds TypeDef identity; member/operator owners are updated accordingly.
        for member in &mut self.members {
            if let Some(new_owner) = owner_remap.get(&member.owner) {
                member.owner = new_owner.clone();
            }
        }
        for operator in &mut self.operators {
            if let Some(new_owner) = owner_remap.get(&operator.owner) {
                operator.owner = new_owner.clone();
            }
        }
    }

    /// Inline `---@type` / `---@module` on table fields or member assignment
    /// statements, and `---@deprecated` on table fields: attach to the LHS
    /// member(s) by key range.
    ///
    /// Table fields are collected before the comments inside the table are
    /// visited during the tree walk, so their `---@deprecated` ownership is
    /// resolved here, after the walk.
    fn assign_member_doc_types(&mut self, chunk: &LuaChunk) {
        let has_table_field_deprecation = self.doc_deprecated_owners.iter().any(|owner| {
            matches!(
                owner.get_kind(),
                LuaSyntaxKind::TableFieldAssign | LuaSyntaxKind::TableFieldValue
            )
        });
        if self.doc_type_map.is_empty()
            && self.doc_module_map.is_empty()
            && !has_table_field_deprecation
        {
            return;
        }
        let root = chunk.get_root();
        let mut member_key_starts: Vec<(TextSize, usize)> = self
            .members
            .iter()
            .enumerate()
            .filter_map(|(index, member)| {
                member
                    .id
                    .member_key_range()
                    .map(|range| (range.start(), index))
            })
            .collect();
        member_key_starts.sort_by_key(|(start, _)| *start);
        let member_indices_in_range = |range: TextRange| {
            let start = member_key_starts.partition_point(|(start, _)| *start < range.start());
            member_key_starts[start..]
                .iter()
                .take_while(move |(start, _)| *start < range.end())
                .map(|(_, index)| *index)
                .collect::<Vec<_>>()
        };

        // `---@type T` above `xx.aaa = value`: the owner is the assignment
        // statement, so resolve the LHS IndexExpr range explicitly.
        let target_ranges = |owner: &LuaSyntaxId| -> Vec<TextRange> {
            match owner.get_kind() {
                LuaSyntaxKind::TableFieldAssign => vec![owner.get_range()],
                LuaSyntaxKind::AssignStat => {
                    let Some(node) = owner.to_node_from_root(&root) else {
                        return Vec::new();
                    };
                    let Some(assign) = LuaAssignStat::cast(node) else {
                        return Vec::new();
                    };
                    assign
                        .get_var_and_expr_list()
                        .0
                        .iter()
                        .filter_map(|var| match var {
                            LuaVarExpr::IndexExpr(index_expr) => Some(index_expr.get_range()),
                            _ => None,
                        })
                        .collect()
                }
                _ => Vec::new(),
            }
        };

        let mut doc_type_assignments: Vec<(usize, LuaSyntaxId)> = Vec::new();
        let mut module_assignments: Vec<(usize, SmolStr)> = Vec::new();
        let mut doc_assigned = vec![false; self.members.len()];
        let mut module_assigned = vec![false; self.members.len()];

        for (owner, type_syntaxes) in &self.doc_type_map {
            for owner_range in target_ranges(owner) {
                for index in member_indices_in_range(owner_range) {
                    if doc_assigned[index] {
                        continue;
                    }
                    let member = &self.members[index];
                    if member.doc_type_syntax.is_some() {
                        doc_assigned[index] = true;
                        continue;
                    }
                    let Some(key_range) = member.id.member_key_range() else {
                        continue;
                    };
                    if !owner_range.contains_range(key_range) {
                        continue;
                    }
                    if let Some(type_syntax) = type_syntaxes.first().copied() {
                        doc_type_assignments.push((index, type_syntax));
                    }
                    doc_assigned[index] = true;
                }
            }
        }

        for (owner, module_path) in &self.doc_module_map {
            for owner_range in target_ranges(owner) {
                for index in member_indices_in_range(owner_range) {
                    if module_assigned[index] {
                        continue;
                    }
                    let member = &self.members[index];
                    if member.module_path.is_some() {
                        module_assigned[index] = true;
                        continue;
                    }
                    let Some(key_range) = member.id.member_key_range() else {
                        continue;
                    };
                    if !owner_range.contains_range(key_range) {
                        continue;
                    }
                    module_assignments.push((index, module_path.clone()));
                    module_assigned[index] = true;
                }
            }
        }

        for (index, type_syntax) in doc_type_assignments {
            self.members[index].doc_type_syntax = Some(type_syntax);
        }
        let mut deprecated_assignments: Vec<(usize, Option<SmolStr>)> = Vec::new();
        for owner in &self.doc_deprecated_owners {
            if !matches!(
                owner.get_kind(),
                LuaSyntaxKind::TableFieldAssign | LuaSyntaxKind::TableFieldValue
            ) {
                continue;
            }
            let Some(node) = owner.to_node_from_root(&root) else {
                continue;
            };
            let Some(field) = LuaTableField::cast(node) else {
                continue;
            };
            let key_range = field_key_range(&field);
            let Some(index) = self.members.iter().position(|member| {
                matches!(member.source, MemberSource::TableField { .. })
                    && member.id.member_key_range() == Some(key_range)
            }) else {
                continue;
            };
            deprecated_assignments.push((index, self.doc_deprecated_messages.get(owner).cloned()));
        }

        for (index, module_path) in module_assignments {
            self.members[index].module_path = Some(module_path);
        }
        for (index, message) in deprecated_assignments {
            let member = &mut self.members[index];
            member.deprecated = true;
            member.deprecated_message = message;
        }
    }

    /// Attaches `---@type` / `---@deprecated` annotations to declarations by owner position (iterates collected decls, without re-walking the tree).
    fn assign_doc_types(&mut self) {
        for decl in &mut self.decls {
            if let Some(owner) = decl.owner_syntax {
                if let Some(type_syntaxes) = self.doc_type_map.get(&owner) {
                    decl.doc_type_syntax = decl
                        .doc_type_index
                        .and_then(|index| type_syntaxes.get(index).copied())
                        .or_else(|| type_syntaxes.first().copied());
                }
                decl.module_path = self.doc_module_map.get(&owner).cloned();
                decl.deprecated = self.doc_deprecated_owners.contains(&owner);
                decl.deprecated_message = self.doc_deprecated_messages.get(&owner).cloned();
                decl.readonly = self.doc_readonly_owners.contains(&owner);
            }
        }
        // Member readonly ownership: the statement containing the member key (current_owner_syntax is available at collection time;
        // assigning by member id's key_range here is not feasible, so it is set at the collection point).
    }

    /// Indexes `setmetatable(table, meta)` calls, including arguments and returns.
    ///
    /// Table member lookup otherwise has to scan every declaration to find the
    /// matching `setmetatable` call for a table literal.
    fn collect_setmetatable_calls(&mut self, chunk: &LuaChunk) {
        for call in chunk.descendants::<LuaCallExpr>() {
            let is_setmetatable = match call.get_prefix_expr() {
                Some(LuaExpr::NameExpr(name_expr)) => {
                    name_expr.get_name_text().as_deref() == Some("setmetatable")
                }
                Some(LuaExpr::IndexExpr(index_expr)) => index_expr
                    .get_index_name_token()
                    .is_some_and(|name| name.get_name_text() == "setmetatable"),
                _ => false,
            };
            if !is_setmetatable {
                continue;
            }
            let Some(mut args) = call.get_args_list().map(|list| list.get_args()) else {
                continue;
            };
            let Some(first) = args.next() else {
                continue;
            };
            let Some(metatable) = args.next() else {
                continue;
            };
            self.setmetatable_calls.push((
                first.get_range(),
                first.get_syntax_id(),
                metatable.get_syntax_id(),
            ));
        }
    }

    fn collect_module_export(&mut self, chunk: &LuaChunk) {
        let Some(block) = chunk.get_block() else {
            return;
        };
        // Module visibility still uses the first top-level return as the baseline (mirrors old analyze_chunk_return).
        for stat in block.get_stats() {
            if let LuaStat::ReturnStat(ret) = &stat
                && let Some(expr) = ret.get_expr_list().next()
            {
                self.module_visibility = self.return_visibility(&stat, &expr);
                break;
            }
        }

        // Module export takes the first "reachable" return expression (including truthy while/if control flow).
        let flow = module_block_flow(block, &|_| false);
        let Some(expr) = flow.first_expr else {
            self.module_export = ModuleExport::None;
            return;
        };
        self.module_export = match &expr {
            LuaExpr::NameExpr(name_expr) => {
                let name = name_expr.get_name_text().unwrap_or_default();
                let offset = name_expr.get_position();
                if let Some(decl) = self.find_visible_decl_before_offset(&name, offset) {
                    ModuleExport::Decl {
                        decl: decl.id.clone(),
                        name: name.into(),
                    }
                } else {
                    ModuleExport::Global { name: name.into() }
                }
            }
            _ => ModuleExport::Expr {
                value_syntax: expr.get_syntax_id(),
            },
        };
    }

    /// Visibility of the first top-level return (mirrors old `analyze_chunk_return` semantics):
    /// `---@meta no-require`/`_` → Hide (highest priority);
    /// NameExpr → use the visibility tag on the **declaration** (tags on the return statement are ignored);
    /// other expressions (anonymous tables, etc.) → use the visibility tag on the return statement; default Public.
    fn return_visibility(&self, stat: &LuaStat, expr: &LuaExpr) -> ModuleVisibility {
        if matches!(self.meta_name.as_deref(), Some("no-require") | Some("_")) {
            return ModuleVisibility::Hide;
        }
        let label = match expr {
            LuaExpr::NameExpr(name_expr) => {
                let name = name_expr.get_name_text().unwrap_or_default();
                let offset = name_expr.get_position();
                self.find_visible_decl_before_offset(&name, offset)
                    .and_then(|decl| decl.owner_syntax)
                    .and_then(|owner| self.visibility_labels.get(&owner))
                    .copied()
            }
            _ => self.visibility_labels.get(&stat.get_syntax_id()).copied(),
        };
        match label {
            Some(VisibilityKind::Internal) => ModuleVisibility::Internal,
            Some(VisibilityKind::Public) => ModuleVisibility::Public,
            _ => ModuleVisibility::Public,
        }
    }

    fn push_scope(&mut self, range: TextRange, kind: ScopeKind) {
        let id = self.scopes.len() as u32;
        let parent = self.scope_stack.last().copied();
        self.scopes.push(Scope {
            id,
            parent,
            kind,
            start: range.start(),
            end: range.end(),
            children: Vec::new(),
        });
        if let Some(parent_id) = parent {
            self.scopes[parent_id as usize]
                .children
                .push(ScopeChild::Scope(id));
        }
        self.scope_stack.push(id);
    }

    fn find_visible_decl_before_offset(&self, name: &str, offset: TextSize) -> Option<&Decl> {
        find_visible_decl(&self.decls, &self.scopes, name, offset)
    }
}

fn is_scope_owner(node: &LuaAst) -> bool {
    matches!(
        node.syntax().kind().into(),
        LuaSyntaxKind::Chunk
            | LuaSyntaxKind::Block
            | LuaSyntaxKind::LocalStat
            | LuaSyntaxKind::AssignStat
            | LuaSyntaxKind::ForStat
            | LuaSyntaxKind::ForRangeStat
            | LuaSyntaxKind::FuncStat
            | LuaSyntaxKind::LocalFuncStat
            | LuaSyntaxKind::ClosureExpr
            | LuaSyntaxKind::RepeatStat
    )
}

/// `LuaIndexKey` → file-independent member key.
fn member_key_from_index_key(key: &LuaIndexKey) -> Option<LuaMemberKey> {
    match key {
        LuaIndexKey::Name(_) | LuaIndexKey::String(_) => {
            Some(LuaMemberKey::Name(SmolStr::new(key.get_path_part())))
        }
        LuaIndexKey::Integer(num) => match num.get_number_value() {
            NumberResult::Int(i) => Some(LuaMemberKey::Integer(i)),
            NumberResult::Uint(i) => Some(LuaMemberKey::Integer(i as i64)),
            NumberResult::Float(value) => exact_integer(value).map(LuaMemberKey::Integer),
            _ => None,
        },
        LuaIndexKey::Idx(idx) => Some(LuaMemberKey::Integer(*idx as i64)),
        LuaIndexKey::Expr(_) => None,
    }
}

/// Member-key token range (for goto-def), falling back to the whole index expression range.
fn member_key_range(index_expr: &LuaIndexExpr) -> TextRange {
    index_expr
        .get_index_key()
        .and_then(|key| key.get_range())
        .unwrap_or_else(|| index_expr.get_range())
}

/// Table-field key token range, falling back to the whole field range.
fn field_key_range(field: &LuaTableField) -> TextRange {
    // Array-style value fields (`{ "a", value }`) have no source key token. Give
    // them an empty identity at the value start instead of the whole field range,
    // so tokens inside the value expression do not resolve as the field's key.
    if field.is_value_field() {
        return TextRange::empty(field.get_range().start());
    }
    field
        .get_field_key()
        .and_then(|key| key.get_range())
        .unwrap_or_else(|| field.get_range())
}

/// `LuaDocGenericDeclList` → generic parameters (doc node references).
fn collect_generics(list: Option<LuaDocGenericDeclList>) -> Vec<DocGenericParam> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.get_generic_decl()
        .map(|decl| {
            let name = decl
                .get_name_token()
                .map(|token| token.get_name_text().into())
                .unwrap_or_default();
            DocGenericParam::new(
                name,
                decl.get_constraint_type().map(|t| t.get_syntax_id()),
                decl.get_default_type().map(|t| t.get_syntax_id()),
                decl.has_const_modifier(),
                decl.is_variadic(),
            )
        })
        .collect()
}

/// `---@field` key → name text.
fn doc_field_key_name(key: &LuaDocFieldKey) -> SmolStr {
    match key {
        LuaDocFieldKey::Name(token) => token.get_name_text().into(),
        LuaDocFieldKey::String(token) => token.get_value().into(),
        LuaDocFieldKey::Integer(token) => SmolStr::new(format!("{}", token.get_number_value())),
        LuaDocFieldKey::Type(doc_type) => doc_type_name(doc_type).unwrap_or_default(),
    }
}

/// Returns the name when the doc type is `Name` (or the base name of a generic instantiation `Foo<T>` → `Foo`).
fn doc_type_name(doc_type: &LuaDocType) -> Option<SmolStr> {
    match doc_type {
        LuaDocType::Name(name_type) => name_type.get_name_text().map(Into::into),
        LuaDocType::Generic(generic) => generic.get_name_type()?.get_name_text().map(Into::into),
        _ => None,
    }
}

/// Whether `---@[lsp_optimization("delayed_definition")]` is the delayed-definition attribute.
fn is_lsp_delayed_definition(tag: &LuaDocTagAttributeUse) -> bool {
    for attribute_use in tag.get_attribute_uses() {
        let Some(name_type) = attribute_use.get_type() else {
            continue;
        };
        let Some(name) = name_type.get_name_text() else {
            continue;
        };
        if name != "lsp_optimization" {
            continue;
        }
        let Some(arg_list) = attribute_use.get_arg_list() else {
            continue;
        };
        for arg in arg_list.get_args() {
            if let Some(LuaLiteralToken::String(token)) = arg.get_literal()
                && token.get_value() == "delayed_definition"
            {
                return true;
            }
        }
    }
    false
}

/// If the tag is `---@deprecated [message]` or `---@[deprecated("message")]`,
/// returns `Some(message)` where `None` means deprecated without a message.
fn deprecated_tag_message(tag: &LuaDocTag) -> Option<Option<SmolStr>> {
    match tag {
        LuaDocTag::Deprecated(deprecated) => {
            Some(deprecated.get_description().and_then(|description| {
                normalize_deprecation_message(&description.get_description_text())
            }))
        }
        LuaDocTag::AttributeUse(attribute_use_tag) => {
            for attribute_use in attribute_use_tag.get_attribute_uses() {
                let is_deprecated = attribute_use
                    .get_type()
                    .and_then(|name_type| name_type.get_name_text())
                    .is_some_and(|name| name == "deprecated");
                if is_deprecated {
                    let message = attribute_use
                        .get_arg_list()
                        .and_then(|list| list.get_args().next())
                        .and_then(literal_string)
                        .and_then(|message| normalize_deprecation_message(message.as_str()));
                    return Some(message);
                }
            }
            None
        }
        _ => None,
    }
}

fn normalize_deprecation_message(text: &str) -> Option<SmolStr> {
    let description = text.trim_start_matches(['#', '@']);
    let mut result = String::new();
    let mut start_with_one_space = None;
    for mut line in description.lines() {
        let indent_count = line.chars().take_while(|c| c.is_whitespace()).count();
        if indent_count == line.len() {
            result.push('\n');
            continue;
        }
        if start_with_one_space.is_none() {
            start_with_one_space = Some(indent_count == 1);
        }
        if let Some(true) = start_with_one_space
            && let Some(c) = line.chars().next()
            && c.is_whitespace()
        {
            line = &line[c.len_utf8()..];
        }
        result.push_str(line);
        result.push('\n');
    }
    let trimmed = result.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(SmolStr::new(trimmed))
    }
}

/// `---@[constructor("init", "Base", false, "doc")]` → constructor attributes.
/// Only the built-in `constructor` is recognized; positional args match std lib `Attribute.constructor`'s
/// `---@operator call(name, root_class, strip_self, return_mode)`.
fn collect_constructor_attribute(tag: &LuaDocTagAttributeUse) -> Option<ConstructorAttribute> {
    for attribute_use in tag.get_attribute_uses() {
        let name = attribute_use.get_type()?.get_name_text()?;
        if name != "constructor" {
            continue;
        }
        let mut args = attribute_use.get_arg_list()?.get_args();
        let method_name = literal_string(args.next()?)?;
        let root_class = args.next().and_then(literal_string);
        let strip_self = args.next().and_then(literal_bool).unwrap_or(true);
        let return_mode = args
            .next()
            .and_then(literal_string)
            .as_deref()
            .and_then(ConstructorReturnMode::from_name)
            .unwrap_or_default();
        return Some(ConstructorAttribute {
            name: method_name,
            root_class,
            strip_self,
            return_mode,
        });
    }
    None
}

fn literal_string(expr: LuaLiteralExpr) -> Option<SmolStr> {
    match expr.get_literal()? {
        LuaLiteralToken::String(token) => Some(SmolStr::new(token.get_value())),
        _ => None,
    }
}

fn literal_bool(expr: LuaLiteralExpr) -> Option<bool> {
    match expr.get_literal()? {
        LuaLiteralToken::Bool(token) => Some(token.is_true()),
        _ => None,
    }
}

/// `@public`→Public, `@internal`→Internal, `@private`/`@file`→Private, default Public.
fn type_visibility(flag: Option<LuaDocTypeFlag>) -> TypeVisibility {
    let Some(flag) = flag else {
        return TypeVisibility::Public;
    };
    let mut visibility = TypeVisibility::Public;
    for token in flag.get_attrib_tokens() {
        match token.get_name_text() {
            "public" => visibility = TypeVisibility::Public,
            "internal" => visibility = TypeVisibility::Internal,
            "private" | "file" => visibility = TypeVisibility::Private,
            _ => {}
        }
    }
    visibility
}

/// Type definition flags
fn type_def_flags(flag: Option<LuaDocTypeFlag>, is_meta: bool) -> TypeDefFlags {
    let mut flags = TypeDefFlags {
        meta: is_meta,
        ..Default::default()
    };
    let Some(flag) = flag else {
        return flags;
    };
    for token in flag.get_attrib_tokens() {
        match token.get_name_text() {
            "partial" => flags.partial = true,
            "constructor" => flags.constructor = true,
            "key" => flags.enum_key = true,
            "flags" => flags.enum_flags = true,
            _ => {}
        }
    }
    flags
}

// ──────────────────────────────────────────────
// `---@diagnostic` line-number helpers (disable ranges need line numbers, computed directly from text)
// ──────────────────────────────────────────────

/// Creates disable entries from a code list (empty list = DisableAll with code None).
fn push_diagnostic_disables(
    disables: &mut Vec<DiagnosticDisable>,
    range: TextRange,
    codes: Vec<DiagnosticCode>,
) {
    if codes.is_empty() {
        disables.push(DiagnosticDisable { range, code: None });
    } else {
        for code in codes {
            disables.push(DiagnosticDisable {
                range,
                code: Some(code),
            });
        }
    }
}

/// Zero-based line number of offset (counted by '\n').
fn line_index(text: &str, offset: TextSize) -> usize {
    text[..usize::from(offset)]
        .bytes()
        .filter(|b| *b == b'\n')
        .count()
}

/// Range of line `line` (excluding the newline); returns `None` if the line does not exist.
fn line_range(text: &str, line: usize) -> Option<TextRange> {
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut current = 0usize;
    while current < line {
        let pos = bytes[start..].iter().position(|b| *b == b'\n')?;
        start += pos + 1;
        current += 1;
    }
    let end = bytes[start..]
        .iter()
        .position(|b| *b == b'\n')
        .map(|pos| start + pos)
        .unwrap_or(bytes.len());
    Some(TextRange::new(
        TextSize::from(start as u32),
        TextSize::from(end as u32),
    ))
}

/// 获得隐式 `self` 引用的成员归属
pub(crate) fn implicit_self_receiver_prefix(
    self_decl: &Decl,
    name_expr: &LuaNameExpr,
) -> Option<LuaExpr> {
    let closure = name_expr
        .ancestors::<LuaClosureExpr>()
        .find(|closure| Some(closure.get_syntax_id()) == self_decl.owner_syntax)?;
    let LuaVarExpr::IndexExpr(method) = closure.get_parent::<LuaFuncStat>()?.get_func_name()?
    else {
        return None;
    };
    method.get_prefix_expr()
}
