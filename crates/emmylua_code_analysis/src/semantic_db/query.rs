//! # Node-keyed derived query layer
//!
//! Node-keyed derived queries plus plain workspace indexes. Recursive cycles converge via the native `cycle_fn`.

use super::facts;
use hashbrown::{HashMap, HashSet};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::SemanticDatabase;
use super::def::Decl;
use super::def::TypeScope;
use super::def::{
    AccessPath, ChangedKeys, ConstructorAttribute, DeclKind, DependencyKey, DocGenericParam,
    ExportKey, LuaMemberKey, MemberPathKey, MemberRef, MemberSource, MemberUse, ModuleExport,
    ModuleInfo, ModuleNode, ModuleNodeId, ModuleVisibility, OwnerId, SemanticId, TypeDef,
    TypeDefKind,
};
use super::exports::{
    FileExports, GlobalExport, MemberExport, module_export_owner_file, owner_id_from_semantic_id,
};
use super::facts::{FactsBuilder, FileFacts};
use super::inputs::WorkspaceRoot;
use super::types::{
    LiteralShell, PrimitiveType, TableId, TypeCandidate, TypeShell, checked_integer_arithmetic,
};
use crate::Emmyrc;
use crate::FileId;
use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaCallExpr, LuaClosureExpr, LuaDocType, LuaExpr, LuaIndexExpr,
    LuaLiteralExpr, LuaLiteralToken, LuaReturnStat, LuaSyntaxId, LuaSyntaxTree,
    LuaTypeBinaryOperator, LuaVersionCondition, UnaryOperator,
};
use rowan::{TextRange, TextSize};

pub(crate) use super::index::members::{
    WorkspaceMemberIndex, aggregate_member_bucket, build_member_aggregates,
    build_workspace_member_index,
};
pub(crate) use super::index::references::{
    FileReferences, WorkspaceReferenceIndex, build_file_references, build_workspace_reference_index,
};
pub(crate) use super::index::types::{
    DeprecatedFileData, DeprecatedIndex, WorkspaceTypeIndex, build_deprecated_file,
    build_global_type_aggregate, build_workspace_deprecated_index, build_workspace_type_index,
};
use crate::WorkspaceId;
use smol_str::SmolStr;

/// Per-file minimum fact arena (declarations + scopes + type definitions).
///
/// Results are cached in the plain `SemanticDatabase` file cache and invalidated
/// by file/config/workspace writes. It reads the same input fields so callers
/// are correctly invalidated when the underlying text/config/roots change.
pub(crate) fn build_file_facts(db: &SemanticDatabase, file_id: FileId, text: &str) -> FileFacts {
    let workspace_id = file_workspace_id(db, file_id).unwrap_or(WorkspaceId::Main);
    let tree = db
        .vfs()
        .get_syntax_tree(&file_id)
        .expect("syntax tree must be built before read");
    let chunk = tree.get_chunk_node();
    FactsBuilder::new(file_id, workspace_id).build(&chunk, text)
}

/// Rebuild all write-time caches from the current inputs.
///
/// This is the only place where the per-file and shard caches are populated.
/// Read-side query functions perform pure map lookups and never call `get_or_init`.
pub(crate) fn changed_keys(old: Option<&FileExports>, new: Option<&FileExports>) -> ChangedKeys {
    let empty = FileExports::default();
    let old = old.unwrap_or(&empty);
    let new = new.unwrap_or(&empty);
    let mut changed = ChangedKeys::default();

    // Globals: same-name declaration identity/payload changes.
    let old_globals: HashMap<&str, &GlobalExport> = old
        .globals
        .iter()
        .map(|global| (global.name.as_str(), global))
        .collect();
    let new_globals: HashMap<&str, &GlobalExport> = new
        .globals
        .iter()
        .map(|global| (global.name.as_str(), global))
        .collect();
    for (name, old_global) in &old_globals {
        if new_globals.get(name) != Some(old_global) {
            changed.insert(DependencyKey::Global(SmolStr::new(*name)));
        }
    }
    for name in new_globals.keys() {
        if !old_globals.contains_key(name) {
            changed.insert(DependencyKey::Global(SmolStr::new(*name)));
        }
    }

    // Named types: canonical `(scope, full_name)` key.
    fn type_map(exports: &FileExports) -> HashMap<ExportKey, Vec<&TypeDef>> {
        let mut map: HashMap<ExportKey, Vec<&TypeDef>> = HashMap::new();
        for def in &exports.types {
            map.entry(def.export_key()).or_default().push(def);
        }
        map
    }
    let old_types = type_map(old);
    let new_types = type_map(new);
    for (key, old_defs) in &old_types {
        if new_types.get(key) != Some(old_defs)
            && let ExportKey::Type(scope, name) = key
        {
            insert_type_changed_keys(&mut changed, *scope, name);
        }
    }
    for key in new_types.keys() {
        if !old_types.contains_key(key)
            && let ExportKey::Type(scope, name) = key
        {
            insert_type_changed_keys(&mut changed, *scope, name);
        }
    }

    // Runtime values: `local M = {}` implementing `@class M`.
    let runtime_map = |exports: &FileExports| {
        exports
            .runtime_values
            .iter()
            .map(|(name, decl)| (name.clone(), decl.clone()))
            .collect::<HashMap<SmolStr, SemanticId>>()
    };
    let old_runtime = runtime_map(old);
    let new_runtime = runtime_map(new);
    for (name, old_decl) in &old_runtime {
        if new_runtime.get(name) != Some(old_decl) {
            changed.insert(DependencyKey::RuntimeValue(name.clone()));
            changed.insert(DependencyKey::Global(name.clone()));
        }
    }
    for name in new_runtime.keys() {
        if !old_runtime.contains_key(name) {
            changed.insert(DependencyKey::RuntimeValue(name.clone()));
            changed.insert(DependencyKey::Global(name.clone()));
        }
    }

    // Members: canonical `(OwnerId, LuaMemberKey)`.
    fn member_map(exports: &FileExports) -> HashMap<DependencyKey, Vec<&MemberExport>> {
        let mut map: HashMap<DependencyKey, Vec<&MemberExport>> = HashMap::new();
        for member in &exports.members {
            let key = match member.export_key() {
                ExportKey::Member(owner_id, key) => DependencyKey::Member(owner_id, key),
                ExportKey::RuntimeMember(key) => DependencyKey::RuntimeMember(key),
                _ => continue,
            };
            map.entry(key).or_default().push(member);
            if member.path_key.is_some() && member.is_direct {
                map.entry(DependencyKey::Member(
                    member.owner_id.clone(),
                    member.key.clone(),
                ))
                .or_default()
                .push(member);
            }
        }
        map
    }
    let old_members = member_map(old);
    let new_members = member_map(new);
    for (key, old_entries) in &old_members {
        let same = new_members.get(key).is_some_and(|new_entries| {
            new_entries.len() == old_entries.len()
                && new_entries
                    .iter()
                    .zip(old_entries.iter())
                    .all(|(new_member, old_member)| new_member.surface_eq(old_member))
        });
        if !same {
            changed.insert(key.clone());
        }
    }
    for key in new_members.keys() {
        if !old_members.contains_key(key) {
            changed.insert(key.clone());
        }
    }

    // Module export identity.
    if old.module != new.module {
        changed.insert(DependencyKey::Module(old.file_id));
        changed.insert(DependencyKey::Module(new.file_id));
    }

    // Require aliases: consumers of the aliased module must refresh.
    if old.aliases != new.aliases {
        for alias in old.aliases.iter().chain(new.aliases.iter()) {
            changed.insert(DependencyKey::Module(alias.module_file));
        }
    }

    changed
}

/// Publish the positive Type key plus negative TypeName keys for a changed type.
///
/// File-private types are skipped: they are only visible in their own file, and
/// references in the declaring file are rebuilt in the same write.
fn insert_type_changed_keys(changed: &mut ChangedKeys, scope: TypeScope, full_name: &SmolStr) {
    changed.insert(DependencyKey::Type(scope, full_name.clone()));
    if matches!(scope, TypeScope::File(_)) {
        return;
    }
    changed.insert(DependencyKey::TypeName(full_name.clone()));
    if let Some((_, bare)) = full_name.rsplit_once('.') {
        changed.insert(DependencyKey::TypeName(SmolStr::new(bare)));
    }
}

pub(crate) fn workspace_type_index_for(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> &WorkspaceTypeIndex {
    db.workspace_index_cache()
        .types
        .get(&ws_id)
        .expect("workspace type index must be built before read")
}

pub(crate) fn workspace_deprecated_index_for(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> &DeprecatedIndex {
    db.workspace_index_cache()
        .deprecated
        .get(&ws_id)
        .expect("workspace deprecated index must be built before read")
}

pub(crate) fn file_matches_workspace_id(
    db: &SemanticDatabase,
    file_id: FileId,
    ws_id: WorkspaceId,
) -> bool {
    file_workspace_id(db, file_id).unwrap_or(WorkspaceId::Main) == ws_id
}

fn find_global_types(db: &SemanticDatabase, full_name: &str) -> Arc<[TypeDef]> {
    // The cross-workspace aggregate is maintained by `rebuild_workspace_indexes`
    // and `refresh_global_type_keys`; repeated queries only clone an `Arc`.
    db.workspace_index_cache()
        .global_types
        .get(full_name)
        .cloned()
        .unwrap_or_default()
}

fn find_internal_types(db: &SemanticDatabase, ws: WorkspaceId, full_name: &str) -> Arc<[TypeDef]> {
    workspace_type_index_for(db, ws).find_all(TypeScope::Internal(ws), full_name)
}

fn find_file_types(db: &SemanticDatabase, file_id: FileId, full_name: &str) -> Arc<[TypeDef]> {
    let ws = file_workspace_id(db, file_id).unwrap_or(WorkspaceId::Main);
    workspace_type_index_for(db, ws).find_all(TypeScope::File(file_id), full_name)
}

/// Resolve **all definition locations** of a named type in the current file scope
/// (mirrors `resolve_type_def` resolution order, but returns every same-name definition in the bucket; for duplicate-type checks).
pub(crate) fn resolve_type_def_locations(
    db: &SemanticDatabase,
    file_id: FileId,
    bare_name: SmolStr,
) -> Arc<[TypeDef]> {
    let facts = db
        .file_facts_of(file_id)
        .expect("file facts must be available");
    let ws = file_workspace_id(db, file_id).unwrap_or(WorkspaceId::Main);

    if let Some(ns) = &facts.namespace {
        let full = SmolStr::new(format!("{}.{}", ns, bare_name));
        let defs = find_internal_types(db, ws, &full);
        if !defs.is_empty() {
            return defs;
        }
        let defs = find_global_types(db, &full);
        if !defs.is_empty() {
            return defs;
        }
    }
    for us in &facts.usings {
        let full = SmolStr::new(format!("{}.{}", us, bare_name));
        let defs = find_internal_types(db, ws, &full);
        if !defs.is_empty() {
            return defs;
        }
        let defs = find_global_types(db, &full);
        if !defs.is_empty() {
            return defs;
        }
    }

    let defs = find_file_types(db, file_id, &bare_name);
    if !defs.is_empty() {
        return defs;
    }
    let defs = find_internal_types(db, ws, &bare_name);
    if !defs.is_empty() {
        return defs;
    }
    find_global_types(db, &bare_name)
}

/// Resolve a named type in the current file scope (mirrors the old `find_type_decl` order):
/// 1. file namespace qualification (Internal -> Global);
/// 2. `@using` qualification (Internal -> Global);
/// 3. bare name (**same-file Private** -> Internal -> Global).
pub(crate) fn resolve_type_def(
    db: &SemanticDatabase,
    file: FileId,
    bare_name: SmolStr,
) -> Option<TypeDef> {
    resolve_type_def_locations(db, file, bare_name)
        .first()
        .cloned()
}

/// Constructor attribute associated with a type definition.
///
/// Class tables are usually created by factory functions like `meta("ClassName")` with `---@[constructor("init")]`;
/// the attribute belongs to the factory function signature. Here we trace back from the runtime value declaration
/// bound to the type definition to that factory call, so class tables required across files keep constructor-call semantics.
pub(crate) fn constructor_attribute_of_type(
    db: &SemanticDatabase,
    type_def: SemanticId,
) -> Option<ConstructorAttribute> {
    for resolved in resolve_owner_set(db, type_def.clone()) {
        if matches!(resolved, SemanticId::Decl(_)) {
            if let Some(attribute) = constructor_attribute_of_decl(db, resolved.clone()) {
                return Some(attribute);
            }
        }
    }
    None
}

fn constructor_attribute_of_decl(
    db: &SemanticDatabase,
    decl: SemanticId,
) -> Option<ConstructorAttribute> {
    let key = match &decl {
        SemanticId::Decl(key) => key,
        _ => return None,
    };
    let facts = db.file_facts_of(key.file_id)?;
    let decl = facts.decl_by_id(&decl)?;
    let value_syntax = decl.value_expr_syntax?;
    let tree = db.syntax_tree_of(key.file_id)?;
    let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
    let call = LuaCallExpr::cast(node)?;
    let prefix = call.get_prefix_expr()?;
    let LuaExpr::NameExpr(name_expr) = &prefix else {
        return None;
    };
    let callee_decl = resolve_name(db, key.file_id, name_expr.get_position())?;
    let callee_file_id = match &callee_decl {
        SemanticId::Decl(key) => key.file_id,
        _ => return None,
    };
    let callee_facts = db.file_facts_of(callee_file_id)?;
    let callee = callee_facts.decl_by_id(&callee_decl)?;
    let callee_closure = callee.value_expr_syntax?;
    let signature = callee_facts.signature_by_closure(callee_closure)?;
    let docs = signature.docs.as_ref()?;
    docs.constructor_params
        .first()
        .map(|(_, attribute)| attribute.clone())
}

/// Recompute the aggregate buckets for owners / names changed by a file update.
pub(crate) fn workspace_member_index_for(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> &WorkspaceMemberIndex {
    db.workspace_index_cache()
        .members
        .get(&ws_id)
        .expect("workspace member index must be built before read")
}

pub(crate) fn workspace_reference_index_for(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> &WorkspaceReferenceIndex {
    db.workspace_index_cache()
        .references
        .get(&ws_id)
        .expect("workspace reference index must be built before read")
}

/// Whether `resolve_member_id` can be trusted directly for this owner/name pair.
///
/// Name-rooted owners are unambiguous. Local declarations are trusted only when they
/// cannot carry an annotated class type / same-owner `@class` shadow / same-name doc member;
/// otherwise the full resolver must decide between runtime member and `@field`.
/// Query-level member resolution: owner/name -> concrete member id.
pub(crate) fn resolve_member_id(
    db: &SemanticDatabase,
    facts: &FileFacts,
    member_use: &MemberUse,
) -> Option<SemanticId> {
    let receiver = member_use.receiver.as_ref()?;
    // A receiver annotated with a named type (`local a ---@type A`, `---@param p A`)
    // must resolve through that type's `@field` surface: a same-file runtime write
    // (`a.x = 1`) creates a shadow member that would otherwise answer every use.
    // Mirrors the semantic model's typed-member preference.
    if let Some(member) = typed_member_of_receiver(db, receiver, &member_use.key) {
        return Some(member);
    }
    if let Some(member) = facts.member_for_use(member_use)
        && (member.doc_type_syntax.is_some()
            || !matches!(
                canonical_owner_id(db, &receiver.root),
                Some(OwnerId::Module(module)) if module != facts.file_id
            ))
    {
        return Some(member.id.clone());
    }
    if let Some(member) = members_of_receiver_key(db, receiver, &member_use.key).first() {
        return db
            .file_facts_of(member.file_id)?
            .member_definition(&member.id)
            .map(|member| member.id.clone());
    }
    // A chained receiver (`self._mask:create_mask`) is not indexed by the runtime
    // path index: only writes along `self._mask` land there, while the method is
    // declared on `_mask`'s type. Resolve through the receiver prefix type.
    if let Some(member) = typed_member_of_chained_receiver(db, facts, member_use) {
        return Some(member);
    }
    if !member_use.has_direct_owner() {
        return None;
    }
    let owner = member_use.owner.as_ref()?;
    if let Some(key_expr) = member_use.key_expr
        && let Some(member) = facts.members_of_owner_computed_key(owner, key_expr).next()
    {
        return Some(member.id.clone());
    }
    for resolved in resolve_owner_set(db, owner.clone()) {
        for member in members_of_owner(db, resolved).iter() {
            let member_facts = if member.file_id == facts.file_id {
                Some(facts)
            } else {
                db.file_facts_of(member.file_id)
            };
            if member_facts
                .and_then(|facts| facts.member_by_id(&member.id))
                .is_some_and(|member| {
                    member.key == member_use.key
                        && !matches!(member.source, MemberSource::Runtime { .. })
                })
            {
                return Some(member.id.clone());
            }
        }
    }
    None
}

pub(crate) fn member_path_key(
    db: &SemanticDatabase,
    receiver: &AccessPath,
    key: &LuaMemberKey,
) -> Option<MemberPathKey> {
    if !receiver.is_exact() || key.is_none() {
        return None;
    }
    Some(MemberPathKey::new(
        canonical_owner_id(db, &receiver.root)?,
        &receiver.keys,
        key.clone(),
    ))
}

/// 返回接收者指定键的成员候选.
pub(crate) fn members_of_receiver_key(
    db: &SemanticDatabase,
    receiver: &AccessPath,
    key: &LuaMemberKey,
) -> Arc<[MemberRef]> {
    if !receiver.is_exact() || key.is_none() {
        return Arc::default();
    }
    let mut result: Option<Arc<[MemberRef]>> = None;
    let mut merged = Vec::new();
    if db.config().is_some()
        && let Some(root) = canonical_owner_id(db, &receiver.root)
    {
        for &workspace in db.workspace_lookup_order() {
            let index = workspace_member_index_for(db, workspace);
            if let Some(bucket) = index.members_of_receiver_key(&root, &receiver.keys, key) {
                match &result {
                    None => result = Some(bucket),
                    Some(previous) => {
                        if merged.is_empty() {
                            merged.reserve(previous.len() + bucket.len());
                            merged.extend_from_slice(previous);
                        }
                        merged.extend_from_slice(&bucket);
                    }
                }
            }
        }
    }
    if !merged.is_empty() {
        result = Some(Arc::from(merged));
    }
    result.unwrap_or_else(|| {
        let SemanticId::Decl(root) = &receiver.root else {
            return Arc::default();
        };
        let Some(facts) = db.file_facts_of(root.file_id) else {
            return Arc::default();
        };
        let members: Vec<_> = facts
            .members_of_receiver_key(receiver, key)
            .map(|member| MemberRef {
                file_id: facts.file_id,
                id: member.id.clone(),
                name: match &member.key {
                    LuaMemberKey::Name(name) => name.clone(),
                    key => key.to_path().into(),
                },
            })
            .collect();
        Arc::from(members)
    })
}

/// Canonical module owner for a raw file-local owner identity.
///
/// Covers both this file's own module export target (`return M`) and local
/// declarations bound to another module through `require`.
fn logical_module_owner_id(db: &SemanticDatabase, owner: &SemanticId) -> Option<OwnerId> {
    let file_id = match owner {
        SemanticId::Decl(key) => key.file_id,
        SemanticId::Member(key) => key.file_id,
        _ => return None,
    };
    let facts = db.file_facts_of(file_id)?;
    if let Some(module_file) = module_export_owner_file(facts, file_id, owner) {
        return Some(OwnerId::Module(module_file));
    }
    let exports = db.file_cache(file_id)?.exports.as_ref();
    exports
        .aliases
        .iter()
        .find(|alias| &alias.decl == owner)
        .map(|alias| alias.owner_id())
}

/// Merge canonical `OwnerId` bucket members into a raw member list.
///
/// Returns the raw `Arc` unchanged when there is nothing to add, so the common
/// raw-owner query does not allocate on every call.
fn merge_canonical_members(
    db: &SemanticDatabase,
    owner: &SemanticId,
    raw: Arc<[MemberRef]>,
    named: Option<&str>,
) -> Arc<[MemberRef]> {
    let Some(owner_id) = logical_module_owner_id(db, owner) else {
        return raw;
    };
    let mut extra: Vec<MemberRef> = Vec::new();
    for &ws_id in db.all_workspace_ids.iter() {
        let index = workspace_member_index_for(db, ws_id);
        let members = match named {
            Some(name) => index.members_of_owner_id_named(&owner_id, name),
            None => index.members_of_owner_id(&owner_id),
        };
        let Some(members) = members else {
            continue;
        };
        for member in members.iter() {
            let already_known = raw
                .iter()
                .any(|existing| existing.id == member.id && existing.file_id == member.file_id)
                || extra
                    .iter()
                    .any(|existing| existing.id == member.id && existing.file_id == member.file_id);
            if !already_known {
                extra.push(member.clone());
            }
        }
    }
    if extra.is_empty() {
        return raw;
    }
    let mut out = Vec::with_capacity(raw.len() + extra.len());
    out.extend(raw.iter().cloned());
    out.extend(extra);
    Arc::from(out)
}
/// Read the raw (non-canonical) member bucket for an owner.
///
/// Prefers the workspace member index, whose buckets are shared `Arc` values;
/// falls back to the owner's `FileFacts` when the index has no contribution
/// (e.g. an unconfigured database or a facts-only test setup).
fn raw_owner_members(db: &SemanticDatabase, owner: &SemanticId) -> Arc<[MemberRef]> {
    let from_index = if db.config().is_some() {
        members_from_workspaces(db, owner, None)
    } else {
        Arc::from(Vec::new())
    };
    if !from_index.is_empty() {
        return from_index;
    }
    let owner_file = match owner {
        SemanticId::Decl(key) => Some(key.file_id),
        SemanticId::Member(key) => Some(key.file_id),
        _ => None,
    };
    if let Some(owner_file_id) = owner_file {
        let facts = db
            .file_facts_of(owner_file_id)
            .expect("Failed to get file facts for owner file");
        return Arc::from(
            facts
                .members_of_owner(owner)
                .map(|member| MemberRef {
                    file_id: owner_file_id,
                    id: member.id.clone(),
                    name: member.key.to_path().into(),
                })
                .collect::<Vec<_>>(),
        );
    }
    from_index
}

fn raw_owner_members_named(
    db: &SemanticDatabase,
    owner: &SemanticId,
    name: &str,
) -> Arc<[MemberRef]> {
    let from_index = if db.config().is_some() {
        members_from_workspaces(db, owner, Some(name))
    } else {
        Arc::from(Vec::new())
    };
    if !from_index.is_empty() {
        return from_index;
    }
    let owner_file = match owner {
        SemanticId::Decl(key) => Some(key.file_id),
        SemanticId::Member(key) => Some(key.file_id),
        _ => None,
    };
    if let Some(owner_file_id) = owner_file {
        let facts = db
            .file_facts_of(owner_file_id)
            .expect("Failed to get file facts for owner file");
        return Arc::from(
            facts
                .members_of_owner_named(owner, name)
                .map(|member| MemberRef {
                    file_id: owner_file_id,
                    id: member.id.clone(),
                    name: member.key.to_path().into(),
                })
                .collect::<Vec<_>>(),
        );
    }
    from_index
}

/// Collect one raw owner bucket from the workspace member indexes.
///
/// When only one workspace has a non-empty bucket (the common case), its cached
/// `Arc` is returned directly instead of cloning every member.
fn members_from_workspaces(
    db: &SemanticDatabase,
    owner: &SemanticId,
    named: Option<&str>,
) -> Arc<[MemberRef]> {
    let cache = db.workspace_index_cache();
    if let Some(name) = named {
        if let Some(bucket) = cache
            .owner_members_named
            .get(&(owner.clone(), SmolStr::new(name)))
        {
            return Arc::clone(bucket);
        }
    } else if let Some(bucket) = cache.owner_members.get(owner) {
        return Arc::clone(bucket);
    }

    // Fallback for buckets not present in the aggregate cache (facts-only test
    // setups / owner without contributions): merge in workspace order.
    let mut single: Option<Arc<[MemberRef]>> = None;
    let mut extra: Vec<MemberRef> = Vec::new();
    for &ws_id in db.all_workspace_ids() {
        let index = workspace_member_index_for(db, ws_id);
        let members = match named {
            Some(name) => index.members_of_owner_named(owner, name),
            None => index.members_of_owner(owner),
        };
        let Some(members) = members else {
            continue;
        };
        if members.is_empty() {
            continue;
        }
        if single.is_none() && extra.is_empty() {
            single = Some(members);
        } else {
            if let Some(first) = single.take() {
                extra.extend(first.iter().cloned());
            }
            extra.extend(members.iter().cloned());
        }
    }
    match single {
        Some(members) => members,
        None => Arc::from(extra),
    }
}

/// Members of an owner `SemanticId` (cross-file; reads cached workspace buckets,
/// falling back to the declaring file's `FileFacts`).
pub(crate) fn members_of_owner(db: &SemanticDatabase, owner: SemanticId) -> Arc<[MemberRef]> {
    let raw = raw_owner_members(db, &owner);
    merge_canonical_members(db, &owner, raw, None)
}

/// Members of an owner with a specific name.
///
/// Uses the workspace member index's `by_name` cache when available; file-local
/// owners fall back to their own `FileFacts` (which already indexes by name).
pub(crate) fn members_of_owner_named(
    db: &SemanticDatabase,
    owner: SemanticId,
    name: SmolStr,
) -> Arc<[MemberRef]> {
    let raw = raw_owner_members_named(db, &owner, name.as_str());
    merge_canonical_members(db, &owner, raw, Some(name.as_str()))
}

/// Member keys of an owner `SemanticId` (cross-file, completion candidates).
/// Union: owner key (runtime `M.x`) + resolved concrete id key (`@field` etc.).
pub(crate) fn member_keys_of_owner(db: &SemanticDatabase, owner: SemanticId) -> Vec<SmolStr> {
    let mut keys: Vec<SmolStr> = Vec::new();
    // Union of dual identities: same-name type (@field) + runtime value (member declaration).
    for resolved in resolve_owner_set(db, owner.clone()) {
        keys.extend(
            members_of_owner(db, resolved)
                .iter()
                .filter(|&member| {
                    db.file_facts_of(member.file_id).is_some_and(|facts| {
                        facts
                            .member_by_id(&member.id)
                            .is_some_and(|decl| !decl.key.is_none())
                    })
                })
                .cloned()
                .map(|member| member.name),
        );
    }
    keys.sort();
    keys.dedup();
    keys
}

/// All type definitions for a given scope + full name (cross-file, reuses the workspace type index).
pub(crate) fn type_defs_in_scope(
    db: &SemanticDatabase,
    scope: TypeScope,
    full_name: SmolStr,
) -> Arc<[TypeDef]> {
    match scope {
        TypeScope::Global => find_global_types(db, &full_name),
        TypeScope::Internal(ws) => find_internal_types(db, ws, &full_name),
        TypeScope::File(file_id) => find_file_types(db, file_id, &full_name),
    }
}

/// Look up a global type (`@class` etc.) by full name (cross-file, reuses the workspace type index).
pub(crate) fn global_type_by_name(db: &SemanticDatabase, full_name: SmolStr) -> Option<SemanticId> {
    find_global_types(db, &full_name)
        .first()
        .map(|def| def.id.clone())
}

/// Per-file declaration contributions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FileDeclContribution {
    globals: Vec<(SmolStr, SemanticId)>,
    types: Vec<(SemanticId, SmolStr)>,
    runtime_values: Vec<(SmolStr, SemanticId)>,
}

/// Workspace declaration index: global declarations + type runtime values + type
/// definition locations, with per-file contributions for incremental updates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDeclIndex {
    /// Global-name -> declarations, in file contribution order.
    global_by_name: HashMap<SmolStr, Vec<SemanticId>>,
    /// Type runtime values by bare name: `local M = {}` implementing `@class M`.
    runtime_by_name: HashMap<SmolStr, Vec<SemanticId>>,
    /// Type runtime values by `(file_id, bare_name)`.
    runtime_by_file_name: HashMap<(FileId, SmolStr), SemanticId>,
    /// Type definition -> all declaring files `(file_id, bare name)`. A class may be
    /// declared in several files (`(partial)` redeclarations, meta API definitions),
    /// and each file's attachments contribute runtime-value associations.
    type_def_locations: HashMap<SemanticId, Vec<(FileId, SmolStr)>>,
    by_file: HashMap<FileId, FileDeclContribution>,
}

impl WorkspaceDeclIndex {
    /// All global declarations with this name (cross-file overload candidates).
    pub(crate) fn global_decls_named(&self, name: &SmolStr) -> &[SemanticId] {
        self.global_by_name
            .get(name)
            .map(|decls| decls.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn runtime_value_in(
        &self,
        file_id: FileId,
        bare_name: &SmolStr,
    ) -> Option<SemanticId> {
        self.runtime_by_file_name
            .get(&(file_id, bare_name.clone()))
            .cloned()
    }

    pub(crate) fn runtime_decls_named(&self, bare_name: &SmolStr) -> &[SemanticId] {
        self.runtime_by_name
            .get(bare_name)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn type_def_locations(&self, id: &SemanticId) -> &[(FileId, SmolStr)] {
        self.type_def_locations
            .get(id)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn remove_file(&mut self, file_id: FileId) {
        let Some(contribution) = self.by_file.remove(&file_id) else {
            return;
        };
        for (name, decl) in contribution.globals {
            if let Some(decls) = self.global_by_name.get_mut(&name) {
                decls.retain(|existing| existing != &decl);
                if decls.is_empty() {
                    self.global_by_name.remove(&name);
                }
            }
        }
        for (type_id, _) in contribution.types {
            if let Some(locations) = self.type_def_locations.get_mut(&type_id) {
                locations.retain(|(fid, _)| *fid != file_id);
                if locations.is_empty() {
                    self.type_def_locations.remove(&type_id);
                }
            }
        }
        for (name, decl) in contribution.runtime_values {
            if let Some(decls) = self.runtime_by_name.get_mut(&name) {
                decls.retain(|existing| existing != &decl);
                if decls.is_empty() {
                    self.runtime_by_name.remove(&name);
                }
            }
            self.runtime_by_file_name.remove(&(file_id, name));
        }
    }

    pub(crate) fn add_file(&mut self, file_id: FileId, exports: &FileExports) {
        let mut contribution = FileDeclContribution::default();
        for global in &exports.globals {
            contribution
                .globals
                .push((global.name.clone(), global.decl.clone()));
            self.global_by_name
                .entry(global.name.clone())
                .or_default()
                .push(global.decl.clone());
        }
        for def in &exports.types {
            contribution.types.push((def.id.clone(), def.name.clone()));
            // 稳定排序
            let locations = self.type_def_locations.entry(def.id.clone()).or_default();
            if let Err(position) = locations.binary_search_by_key(&file_id, |(fid, _)| *fid) {
                locations.insert(position, (file_id, def.name.clone()));
            }
        }
        for (name, decl) in &exports.runtime_values {
            contribution
                .runtime_values
                .push((name.clone(), decl.clone()));
            self.runtime_by_name
                .entry(name.clone())
                .or_default()
                .push(decl.clone());
            self.runtime_by_file_name
                .entry((file_id, name.clone()))
                .or_insert_with(|| decl.clone());
        }
        self.by_file.insert(file_id, contribution);
    }
}

pub(crate) fn build_workspace_decl_index(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> WorkspaceDeclIndex {
    let mut index = WorkspaceDeclIndex::default();
    for file_id in db.vfs().file_ids() {
        let Some(cache) = db.file_cache(file_id) else {
            continue;
        };
        if file_matches_workspace_id(db, file_id, ws_id) {
            index.add_file(file_id, cache.exports.as_ref());
        }
    }
    index
}

pub(crate) fn workspace_decl_index_for(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> &WorkspaceDeclIndex {
    db.workspace_index_cache()
        .decls
        .get(&ws_id)
        .expect("workspace declaration index must be built before read")
}

/// Look up a global variable/function declaration by name (cross-file, reuses the workspace declaration index).
pub(crate) fn global_decl_by_name(db: &SemanticDatabase, name: SmolStr) -> Option<SemanticId> {
    let roots = db.workspace_roots();
    if roots.is_empty() {
        let decls = workspace_decl_index_for(db, WorkspaceId::Main).global_decls_named(&name);
        return first_version_visible_decl(db, decls);
    }
    for root in roots.iter() {
        let decls = workspace_decl_index_for(db, root.id).global_decls_named(&name);
        if let Some(decl) = first_version_visible_decl(db, decls) {
            return Some(decl);
        }
    }
    None
}

/// Pick the newest declaration whose `---@version` conditions match the
/// configured runtime. Version-hidden declarations must not be used as a
/// fallback: otherwise names removed in a newer Lua release (for example
/// `loadstring` in Lua 5.2+) keep resolving to their old signatures.
fn first_version_visible_decl(db: &SemanticDatabase, decls: &[SemanticId]) -> Option<SemanticId> {
    // Prefer the newest visible declaration: this keeps the historical
    // "last declaration wins" behavior for duplicate non-versioned globals,
    // while still skipping every `---@version`-hidden candidate.
    decls
        .iter()
        .rev()
        .find(|decl| decl_version_visible(db, decl))
        .cloned()
}

fn decl_version_visible(db: &SemanticDatabase, decl_id: &SemanticId) -> bool {
    let Some(version) = db.lua_version() else {
        return true;
    };
    let SemanticId::Decl(key) = decl_id else {
        return true;
    };
    let Some(facts) = db.file_facts_of(key.file_id) else {
        return true;
    };
    let Some(decl) = facts.decl_by_id(decl_id) else {
        return true;
    };
    // Declarations carry `---@version` conditions directly. This also covers
    // non-function declarations (table globals such as `bit = {}`) which have
    // no closure signature.
    if !decl.version_conds.is_empty() {
        return decl
            .version_conds
            .iter()
            .any(|condition| condition.check(&version));
    }
    let signature = decl
        .value_expr_syntax
        .and_then(|syntax| facts.signature_by_closure(syntax))
        .or_else(|| {
            decl.owner_syntax
                .and_then(|syntax| facts.signature_by_closure(syntax))
        });
    let Some(signature) = signature else {
        return true;
    };
    signature.docs.as_ref().is_none_or(|docs| {
        docs.versions.is_empty()
            || docs
                .versions
                .iter()
                .any(|condition| condition.check(&version))
    })
}

/// All global declarations with this name in one workspace.
pub(crate) fn global_decls_named_in_workspace(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
    name: &str,
) -> Vec<SemanticId> {
    let name = SmolStr::new(name);
    workspace_decl_index_for(db, ws_id)
        .global_decls_named(&name)
        .to_vec()
}

/// Global overload candidates for a declaration's owning workspace.
///
/// Cross-file overloads are a same-workspace concept; a main workspace `f` must not
/// merge with a std/library `f` (otherwise shadowing changes diagnostics).
pub(crate) fn global_decls_named_for_file(
    db: &SemanticDatabase,
    file_id: FileId,
    name: &str,
) -> Vec<SemanticId> {
    if let Some(ws_id) = file_workspace_id(db, file_id) {
        let decls = global_decls_named_in_workspace(db, ws_id, name);
        if !decls.is_empty() {
            return decls;
        }
    }
    global_decls_named_primary(db, name)
}

/// First non-empty workspace in explicit priority order (main > library > std).
pub(crate) fn global_decls_named_primary(db: &SemanticDatabase, name: &str) -> Vec<SemanticId> {
    for &ws_id in db.workspace_lookup_order() {
        let decls = global_decls_named_in_workspace(db, ws_id, name);
        if !decls.is_empty() {
            return decls;
        }
    }
    Vec::new()
}

/// Per-file module information (equivalent to a semantic ModuleIndex entry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleEntry {
    pub file_id: FileId,
    pub path: PathBuf,
    pub source_root: PathBuf,
    pub aliases: Vec<SmolStr>,
    pub full_module_name: SmolStr,
    pub name: SmolStr,
    pub workspace_id: WorkspaceId,
    pub visible: ModuleVisibility,
    pub is_meta: bool,
    pub version_conds: Vec<LuaVersionCondition>,
}

/// Build one file's module entry using the current workspace roots.
pub(crate) fn build_module_entry(db: &SemanticDatabase, file_id: FileId) -> Option<ModuleEntry> {
    let roots = db.workspace_roots();
    let fallback_root = db.module_fallback_root();
    let path = db.file_path(file_id)?;
    let file_ws = file_workspace_id(db, file_id);
    let root_path = match &file_ws {
        Some(_) if !roots.is_empty() => find_workspace_root(&roots, &path).map(|(_, root)| root),
        _ if roots.is_empty() => fallback_root,
        _ => None,
    }?;
    let config = db.config()?;
    let full_module_name = SmolStr::new(map_module_name(
        config,
        &module_name_from_path(&path, Some(&root_path))?,
    ));
    let mut aliases = Vec::new();
    for root in roots.iter() {
        let Ok(relative) = path.strip_prefix(&root.root) else {
            continue;
        };
        if !root.import.includes_path(relative) {
            continue;
        }
        let Some(name) = module_name_from_path(&path, Some(&root.root)) else {
            continue;
        };
        let mapped = SmolStr::new(map_module_name(config, &name));
        // Only explicitly mapped names from enclosing roots become aliases.
        if mapped != name && mapped != full_module_name && !aliases.contains(&mapped) {
            aliases.push(mapped);
        }
    }
    aliases.sort();
    let facts = db.file_facts_of(file_id)?;
    let name = SmolStr::new(
        full_module_name
            .rsplit('.')
            .next()
            .unwrap_or(&full_module_name),
    );
    Some(ModuleEntry {
        file_id,
        path,
        source_root: root_path,
        aliases,
        full_module_name,
        name,
        workspace_id: file_ws.unwrap_or(WorkspaceId::Main),
        visible: facts.module_visibility,
        is_meta: facts.is_meta,
        version_conds: facts.version_conds.clone(),
    })
}

/// Workspace module index: module name (relative to workspace root) -> file.
/// Module index scoped to a single workspace.
pub(crate) fn build_workspace_module_index(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> ModuleIndex {
    let roots = db.workspace_roots();
    let ws_roots: Vec<PathBuf> = roots
        .iter()
        .filter(|root| root.id == ws_id)
        .map(|root| root.root.clone())
        .collect();

    let mut entries: Vec<ModuleEntry> = Vec::new();
    let mut by_path: HashMap<PathBuf, FileId> = HashMap::new();
    let mut module_name_to_file_ids: HashMap<SmolStr, Vec<FileId>> = HashMap::new();

    for file_id in db.vfs().file_ids() {
        let Some(cache) = db.file_cache(file_id) else {
            continue;
        };
        let Some(entry) = cache.module_entry.as_ref() else {
            continue;
        };
        if entry.workspace_id != ws_id {
            continue;
        }
        by_path.insert(normalize_path(&entry.path), entry.file_id);
        module_name_to_file_ids
            .entry(entry.name.clone())
            .or_default()
            .push(entry.file_id);
        entries.push(entry.clone());
    }

    entries.sort_by(|a, b| {
        a.full_module_name
            .as_str()
            .cmp(b.full_module_name.as_str())
            .then_with(|| a.workspace_id.cmp(&b.workspace_id))
            .then_with(|| a.file_id.id.cmp(&b.file_id.id))
    });
    for file_ids in module_name_to_file_ids.values_mut() {
        file_ids.sort_unstable();
        file_ids.dedup();
    }
    let entry_by_file_id = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.file_id, index))
        .collect();

    let (nodes, root) = build_module_tree(&entries, ws_id);

    ModuleIndex {
        workspace_id: ws_id,
        entries,
        entry_by_file_id,
        by_path,
        module_name_to_file_ids,
        roots: ws_roots,
        nodes,
        root,
    }
}

pub(crate) fn workspace_module_index_for(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> &ModuleIndex {
    db.workspace_index_cache()
        .modules
        .get(&ws_id)
        .expect("workspace module index must be built before read")
}

fn build_module_tree(
    entries: &[ModuleEntry],
    ws_id: WorkspaceId,
) -> (HashMap<ModuleNodeId, ModuleNode>, ModuleNodeId) {
    let root = ModuleNodeId {
        id: 0,
        workspace_id: ws_id,
    };
    let mut nodes = HashMap::new();
    nodes.insert(
        root,
        ModuleNode {
            children: Vec::new(),
            file_ids: Vec::new(),
            parent: None,
        },
    );
    let mut next_id = 1u32;

    for entry in entries {
        for module_name in std::iter::once(&entry.full_module_name).chain(entry.aliases.iter()) {
            let parts: Vec<&str> = module_name.split('.').collect();
            let mut current = root;
            for (index, part) in parts.iter().enumerate() {
                let is_last = index + 1 == parts.len();
                let child_id = {
                    let node = nodes.get_mut(&current).expect("module node exists");
                    if let Some(position) = node
                        .children
                        .iter()
                        .position(|(name, _)| name.as_str() == *part)
                    {
                        node.children[position].1
                    } else {
                        let id = ModuleNodeId {
                            id: next_id,
                            workspace_id: ws_id,
                        };
                        next_id += 1;
                        node.children.push((SmolStr::new(*part), id));
                        id
                    }
                };
                nodes.entry(child_id).or_insert_with(|| ModuleNode {
                    children: Vec::new(),
                    file_ids: Vec::new(),
                    parent: Some(current),
                });
                if is_last {
                    nodes
                        .get_mut(&child_id)
                        .expect("module node just inserted")
                        .file_ids
                        .push(entry.file_id);
                }
                current = child_id;
            }
        }
    }

    (nodes, root)
}

/// Select the most specific workspace root containing `path`.
///
/// Prefer the shortest relative path; on a tie keep the old LuaModuleIndex
/// semantics (main root wins over non-main).
fn best_workspace_root<'a>(roots: &'a [WorkspaceRoot], path: &Path) -> Option<&'a WorkspaceRoot> {
    let mut best: Option<(usize, &WorkspaceRoot)> = None;
    for root in roots {
        let Ok(rel) = path.strip_prefix(&root.root) else {
            continue;
        };
        if !root.import.includes_path(rel) {
            continue;
        }
        let rel_len = rel.components().count();
        let replace = match &best {
            None => true,
            Some((best_len, best_root)) => {
                rel_len < *best_len
                    || (rel_len == *best_len && root.id.is_main() && !best_root.id.is_main())
            }
        };
        if replace {
            best = Some((rel_len, root));
        }
    }
    best.map(|(_, root)| root)
}

/// Choose the workspace root that contains `path`.
///
/// Returns `(workspace id, root path)`. Callers that only need the id should use
/// [`find_workspace_id`] to avoid cloning the root path.
pub(crate) fn find_workspace_root(
    roots: &[WorkspaceRoot],
    path: &Path,
) -> Option<(WorkspaceId, PathBuf)> {
    let root = best_workspace_root(roots, path)?;
    Some((root.id, root.root.clone()))
}

/// Root lookup without the `PathBuf` clone used by the legacy signature.
pub(crate) fn find_workspace_id(roots: &[WorkspaceRoot], path: &Path) -> Option<WorkspaceId> {
    best_workspace_root(roots, path).map(|root| root.id)
}

/// File path -> owning workspace, without touching the VFS or file cache.
pub(crate) fn file_workspace_id_for_path(
    roots: &[WorkspaceRoot],
    path: Option<&Path>,
) -> Option<WorkspaceId> {
    let path = path?;
    if roots.is_empty() {
        return Some(WorkspaceId::Main);
    }
    find_workspace_id(roots, path)
}

/// File -> its workspace.
pub(crate) fn file_workspace_id(db: &SemanticDatabase, file_id: FileId) -> Option<WorkspaceId> {
    if let Some(cache) = db.file_cache(file_id) {
        return cache.workspace_id;
    }
    let path = db.file_path(file_id)?;
    file_workspace_id_for_path(db.workspace_roots().as_ref(), Some(&path))
}

/// Rootless lookup retains deterministic workspace priority.
pub(crate) fn module_file_of(
    db: &SemanticDatabase,
    config: &Emmyrc,
    module_name: SmolStr,
) -> Option<FileId> {
    module_file_in_root(db, config, module_name, None)
}

/// Prefer the caller's most specific configured root, even when multiple roots
/// share WorkspaceId::MAIN. Unknown/unregistered callers use rootless lookup.
pub(crate) fn module_file_from(
    db: &SemanticDatabase,
    config: &Emmyrc,
    module_name: SmolStr,
    caller: FileId,
) -> Option<FileId> {
    let root = db
        .file_path(caller)
        .and_then(|path| find_workspace_root(db.workspace_roots(), &path).map(|(_, root)| root));
    module_file_in_root(db, config, module_name, root.as_deref())
}

fn map_module_name(config: &Emmyrc, name: &str) -> String {
    let mut name = name.to_string();
    for (pattern, replace) in config.module_replace() {
        if let Ok(regex) = regex::Regex::new(pattern.as_str()) {
            name = regex.replace(&name, replace.as_str()).into_owned();
        }
    }
    name
}

fn module_file_in_root(
    db: &SemanticDatabase,
    config: &Emmyrc,
    module_name: SmolStr,
    source_root: Option<&Path>,
) -> Option<FileId> {
    let name = module_name.replace(['\\', '/'], ".");
    let raw = module_name.replace('\\', "/");
    let literal = map_module_name(config, &raw);
    let rewritten = literal.replace(['\\', '/'], ".");
    let mapped = if rewritten == name {
        map_module_name(config, &name)
    } else {
        rewritten
    };
    let lookup = |find: &dyn Fn(&ModuleIndex) -> Option<FileId>| {
        db.workspace_lookup_order()
            .iter()
            .enumerate()
            .filter_map(|(order, &ws_id)| {
                let index = workspace_module_index_for(db, ws_id);
                let file_id = find(index)?;
                Some((index.root_preference(file_id, source_root), order, file_id))
            })
            .min_by_key(|(root, order, _)| (*root, *order))
            .map(|(_, _, file)| file)
    };
    // Keep upstream's path-style imports ahead of fuzzy matches: otherwise
    // `src/helper.lua` could resolve to an unrelated module named `lua`.
    if literal.contains('/')
        && let Some(file) = lookup(&|index| index.resolve_literal_path(&literal, source_root))
    {
        return Some(file);
    }
    // Already-mapped aliases must not be rewritten a second time. Exact names
    // across all roots take precedence over any fuzzy fallback.
    if let Some(file) = lookup(&|index| index.exact(&name, source_root)) {
        return Some(file);
    }
    if mapped != name {
        if let Some(file) = lookup(&|index| index.exact(&mapped, source_root)) {
            return Some(file);
        }
    }
    let patterns = config.module_patterns();
    for query in [mapped.as_str(), name.as_str()] {
        if let Some(file) = lookup(&|index| index.fuzzy_prefix(query, source_root)) {
            return Some(file);
        }
        if let Some(file) = lookup(&|index| index.fuzzy(query, source_root)) {
            return Some(file);
        }
    }
    lookup(&|index| index.resolve_by_pattern(&mapped, &patterns, source_root))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleIndex {
    /// Workspace this index belongs to (needed when rebuilding the module tree).
    workspace_id: WorkspaceId,
    /// Module entries sorted by `(full_module_name, workspace_id, file_id)`.
    entries: Vec<ModuleEntry>,
    /// File -> entry index (module queries by file are O(1)).
    entry_by_file_id: HashMap<FileId, usize>,
    /// Normalized path -> file (for pattern / literal path resolution).
    by_path: HashMap<PathBuf, FileId>,
    /// Module last segment -> files (for fuzzy search).
    module_name_to_file_ids: HashMap<SmolStr, Vec<FileId>>,
    /// All workspace root paths (for pattern resolution).
    roots: Vec<PathBuf>,
    /// Module tree nodes.
    nodes: HashMap<ModuleNodeId, ModuleNode>,
    /// Module tree root node.
    root: ModuleNodeId,
}

impl ModuleIndex {
    /// Replace one file's module entry and rebuild only this workspace's derived maps.
    ///
    /// Module path/visibility changes are rare, so this is intentionally
    /// workspace-local rather than global.
    /// Replace one file module entry.
    ///
    /// Rebuilds the derived maps only when the entry actually changed:
    /// value-only edits keep the same module entry and must not re-sort the
    /// whole workspace module index.
    ///
    /// Returns true when rebuild_derived ran.
    pub(crate) fn apply_file_change(
        &mut self,
        file_id: FileId,
        new_entry: Option<ModuleEntry>,
    ) -> bool {
        let old_entry = self
            .entry_by_file_id
            .get(&file_id)
            .and_then(|&index| self.entries.get(index));
        let unchanged = match (old_entry, new_entry.as_ref()) {
            (Some(old), Some(new)) => old == new,
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            return false;
        }
        if let Some(index) = self.entry_by_file_id.get(&file_id).copied()
            && index < self.entries.len()
        {
            self.entries.remove(index);
        }
        if let Some(entry) = new_entry {
            self.entries.push(entry);
        }
        self.rebuild_derived();
        true
    }

    fn rebuild_derived(&mut self) {
        self.entries.sort_by(|a, b| {
            a.full_module_name
                .as_str()
                .cmp(b.full_module_name.as_str())
                .then_with(|| a.workspace_id.cmp(&b.workspace_id))
                .then_with(|| a.file_id.id.cmp(&b.file_id.id))
        });
        self.entry_by_file_id = self
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.file_id, index))
            .collect();
        self.by_path = self
            .entries
            .iter()
            .map(|entry| (normalize_path(&entry.path), entry.file_id))
            .collect();
        self.module_name_to_file_ids.clear();
        for entry in &self.entries {
            self.module_name_to_file_ids
                .entry(entry.name.clone())
                .or_default()
                .push(entry.file_id);
        }
        for file_ids in self.module_name_to_file_ids.values_mut() {
            file_ids.sort_unstable();
            file_ids.dedup();
        }
        let (nodes, root) = build_module_tree(&self.entries, self.workspace_id);
        self.nodes = nodes;
        self.root = root;
    }

    fn root_preference(&self, file_id: FileId, source_root: Option<&Path>) -> bool {
        source_root.is_some()
            && self
                .entry_by_file_id
                .get(&file_id)
                .and_then(|&index| self.entries.get(index))
                .map(|entry| entry.source_root.as_path())
                != source_root
    }

    fn exact(&self, name: &str, source_root: Option<&Path>) -> Option<FileId> {
        let node = self.nodes.get(&self.find_module_node(name)?)?;
        node.file_ids
            .iter()
            .filter_map(|file| {
                self.entry_by_file_id
                    .get(file)
                    .and_then(|&index| self.entries.get(index))
            })
            .min_by_key(|entry| {
                (
                    self.root_preference(entry.file_id, source_root),
                    entry.visible.is_hidden(),
                )
            })
            .map(|entry| entry.file_id)
    }

    fn preferred_roots<'a>(
        &'a self,
        source_root: Option<&'a Path>,
    ) -> impl Iterator<Item = &'a PathBuf> {
        self.roots
            .iter()
            .filter(move |root| Some(root.as_path()) == source_root)
            .chain(
                self.roots
                    .iter()
                    .filter(move |root| Some(root.as_path()) != source_root),
            )
    }

    /// Match a literal relative path containing `/` (`signalstrings/signalstrings.lua`).
    fn resolve_literal_path(&self, name: &str, source_root: Option<&Path>) -> Option<FileId> {
        let rel = name.replace('\\', "/");
        for root in self.preferred_roots(source_root) {
            let candidate = root.join(&rel);
            if let Some(file_id) = self.by_path.get(&normalize_path(&candidate)) {
                return Some(*file_id);
            }
        }
        None
    }

    /// Prefix-stripping exact matching: `some.prefix.mod` also tries `prefix.mod`, `mod`.
    ///
    /// Longest remaining suffix wins, so an exact longer module name is always
    /// preferred over a shorter prefix match.
    fn fuzzy_prefix(&self, name: &str, source_root: Option<&Path>) -> Option<FileId> {
        let mut parts: Vec<&str> = name.split('.').collect();
        while parts.len() > 1 {
            parts.remove(0);
            let candidate = parts.join(".");
            if let Some(file_id) = self.exact(&candidate, source_root) {
                return Some(file_id);
            }
        }
        None
    }

    /// Suffix fuzzy matching (old `fuzzy_find_module`): `event` matches `lua.cmp.utils.event`;
    /// prefer the fewest leading segments, then take one stably in module-name lexicographic order.
    fn fuzzy(&self, name: &str, source_root: Option<&Path>) -> Option<FileId> {
        let last_name = name.rsplit('.').next().unwrap_or(name);
        let file_ids = self.module_name_to_file_ids.get(last_name)?;
        let suffix = format!(".{name}");
        file_ids
            .iter()
            .filter_map(|&file_id| {
                let entry = self
                    .entry_by_file_id
                    .get(&file_id)
                    .and_then(|&index| self.entries.get(index))?;
                let full_module_name = entry.full_module_name.as_str();
                let leading_segment_count = if full_module_name == name {
                    Some(0)
                } else {
                    full_module_name
                        .strip_suffix(&suffix)
                        .map(|prefix| prefix.split('.').count())
                }?;
                Some((leading_segment_count, entry))
            })
            .min_by(|(left_count, left), (right_count, right)| {
                self.root_preference(left.file_id, source_root)
                    .cmp(&self.root_preference(right.file_id, source_root))
                    .then_with(|| left_count.cmp(right_count))
                    .then_with(|| left.full_module_name.cmp(&right.full_module_name))
            })
            .map(|(_, entry)| entry.file_id)
    }

    /// Exact-match candidate paths under each root using require patterns (`?` -> `a/b`).
    fn resolve_by_pattern(
        &self,
        name: &str,
        patterns: &[SmolStr],
        source_root: Option<&Path>,
    ) -> Option<FileId> {
        let rel = name.replace('.', "/");
        for root in self.preferred_roots(source_root) {
            for pattern in patterns {
                let candidate = pattern.replace('?', &rel);
                let candidate = root.join(candidate);
                if let Some(file_id) = self.by_path.get(&normalize_path(&candidate)) {
                    return Some(*file_id);
                }
            }
        }
        None
    }

    pub(crate) fn find_module_node(&self, module_path: &str) -> Option<ModuleNodeId> {
        if module_path.is_empty() {
            return Some(self.root);
        }
        let mut current = self.root;
        for part in module_path.replace(['\\', '/'], ".").split('.') {
            let node = self.nodes.get(&current)?;
            let child_id = node
                .children
                .iter()
                .find(|(name, _)| name.as_str() == part)
                .map(|(_, id)| *id)?;
            current = child_id;
        }
        Some(current)
    }

    pub(crate) fn module_node(&self, id: ModuleNodeId) -> Option<&ModuleNode> {
        self.nodes.get(&id)
    }

    pub(crate) fn module_file_ids(&self, id: ModuleNodeId) -> Option<&[FileId]> {
        self.nodes.get(&id).map(|node| node.file_ids.as_slice())
    }

    pub(crate) fn module_info(&self, file_id: FileId) -> Option<ModuleInfo> {
        let entry = self
            .entry_by_file_id
            .get(&file_id)
            .and_then(|&index| self.entries.get(index))?;
        Some(ModuleInfo {
            file_id: entry.file_id,
            full_module_name: entry.full_module_name.clone(),
            name: entry.name.clone(),
            visible: entry.visible,
            workspace_id: entry.workspace_id,
            is_meta: entry.is_meta,
            version_conds: entry.version_conds.clone(),
            export_type: None,
        })
    }
}

/// Plain merged workspace indexes.
///
/// This is a write-time built cache. It is never mutated by read-side queries;
/// `rebuild_all_caches` replaces it wholesale whenever inputs change.
#[derive(Debug, Default)]
pub(crate) struct WorkspaceIndexCache {
    pub(crate) types: HashMap<WorkspaceId, WorkspaceTypeIndex>,
    /// Cross-workspace global type aggregate (`full_name` -> definitions in
    /// workspace lookup order), so repeated global type queries clone an `Arc`.
    pub(crate) global_types: HashMap<SmolStr, Arc<[TypeDef]>>,
    pub(crate) members: HashMap<WorkspaceId, WorkspaceMemberIndex>,
    /// Cross-workspace raw owner buckets (`owner -> members` in workspace order).
    pub(crate) owner_members: HashMap<SemanticId, Arc<[MemberRef]>>,
    /// Cross-workspace named owner buckets (`(owner, name) -> members`).
    pub(crate) owner_members_named: HashMap<(SemanticId, SmolStr), Arc<[MemberRef]>>,
    pub(crate) decls: HashMap<WorkspaceId, WorkspaceDeclIndex>,
    pub(crate) modules: HashMap<WorkspaceId, ModuleIndex>,
    pub(crate) deprecated: HashMap<WorkspaceId, DeprecatedIndex>,
    pub(crate) references: HashMap<WorkspaceId, WorkspaceReferenceIndex>,
}

impl WorkspaceIndexCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

/// File path -> module name: relative to workspace root, strip `.lua`, `init.lua` -> parent dir, `/` -> `.`.
pub(crate) fn module_name_from_path(path: &Path, root: Option<&Path>) -> Option<SmolStr> {
    let rel = match root {
        Some(root) => path.strip_prefix(root).unwrap_or(path),
        None => path,
    };
    let text = rel.to_string_lossy().replace('\\', "/");
    let text = text.strip_suffix(".lua").unwrap_or(&text);
    let text = text.strip_suffix("/init").unwrap_or(&text);
    if text.is_empty() {
        return None;
    }
    Some(SmolStr::new(text.replace('/', ".")))
}

/// Common prefix of all files' parent directories as the fallback workspace root.
pub(crate) fn common_path_root(paths: &[PathBuf]) -> Option<PathBuf> {
    let parents: Vec<PathBuf> = paths
        .iter()
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect();
    let first = parents.first()?;
    let mut common = first.clone();
    for p in &parents[1..] {
        let a: Vec<_> = common.components().collect();
        let b: Vec<_> = p.components().collect();
        let n = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
        let mut next = PathBuf::new();
        for comp in &a[..n] {
            next.push(comp.as_os_str());
        }
        common = next;
        if common.as_os_str().is_empty() {
            break;
        }
    }
    (!common.as_os_str().is_empty()).then_some(common)
}

/// Normalize a path (strip trailing separators, unify slashes) for exact by_path matching.
fn normalize_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        // Windows filesystems are case-insensitive: normalize module-name index to lowercase so require("Module") can match module.lua.
        let lowered = path.to_string_lossy().to_lowercase();
        Path::new(&lowered).components().collect()
    }
    #[cfg(not(windows))]
    {
        path.components().collect()
    }
}

/// Phase 2 association: resolve `Name("a.b")` to a real definition (type/variable/member chain).
/// `Decl`/`TypeDef`/`Member` are already concrete and returned as-is.
pub(crate) fn resolve_owner(db: &SemanticDatabase, owner: SemanticId) -> Option<SemanticId> {
    let SemanticId::Name(name) = &owner else {
        return Some(owner.clone());
    };
    if let Some(dot) = name.rfind('.') {
        // "a.b" -> resolve "a" first, then take its member "b".
        let head = SmolStr::new(&name[..dot]);
        let tail = &name[dot + 1..];
        let resolved = resolve_owner(db, SemanticId::name(head.clone()))?;
        // Members are looked up by union: declared under the head's name key (same-file `M.N = {}`) or under a concrete id key (`@field` etc.).
        let mut members = members_of_owner(db, SemanticId::name(head.clone())).to_vec();
        members.extend(members_of_owner(db, resolved).iter().cloned());
        members
            .into_iter()
            .find(|member| member.name.as_str() == tail)
            .map(|member| member.id)
    } else {
        global_type_by_name(db, SmolStr::new(name.as_str()))
            .or_else(|| global_decl_by_name(db, SmolStr::new(name.as_str())))
    }
}

/// Canonical `OwnerId` for a raw semantic identity.
///
/// Module export targets and require aliases are normalized to `OwnerId::Module`;
/// all other identities map through the file contribution mapping.
pub(crate) fn canonical_owner_id(db: &SemanticDatabase, owner: &SemanticId) -> Option<OwnerId> {
    match owner {
        SemanticId::Name(name) => Some(OwnerId::Global(SmolStr::new(name.as_str()))),
        SemanticId::TypeDef(key) => Some(OwnerId::Type(key.scope, key.full_name.clone())),
        SemanticId::Signature(_) => Some(OwnerId::Concrete(owner.clone())),
        SemanticId::Decl(key) => {
            if let Some(module_owner) = logical_module_owner_id(db, owner) {
                return Some(module_owner);
            }
            let facts = db.file_facts_of(key.file_id)?;
            Some(owner_id_from_semantic_id(facts, owner))
        }
        SemanticId::Member(key) => {
            if let Some(module_owner) = logical_module_owner_id(db, owner) {
                return Some(module_owner);
            }
            let facts = db.file_facts_of(key.file_id)?;
            Some(owner_id_from_semantic_id(facts, owner))
        }
    }
}

/// Convert a canonical owner back to a raw definition identity.
///
/// `OwnerId::Module` returns the module export target; `OwnerId::Global` prefers
/// a real declaration over the unresolved `Name`.
pub(crate) fn owner_id_to_semantic_id(
    db: &SemanticDatabase,
    owner_id: &OwnerId,
) -> Option<SemanticId> {
    match owner_id {
        OwnerId::Type(scope, name) => type_defs_in_scope(db, *scope, name.clone())
            .first()
            .map(|def| def.id.clone()),
        OwnerId::Global(name) => {
            global_decl_by_name(db, name.clone()).or_else(|| Some(SemanticId::name(name.clone())))
        }
        OwnerId::Local(file_id, name_range) => Some(SemanticId::decl(*file_id, *name_range)),
        OwnerId::Table(file_id, key_range) => Some(SemanticId::member(*file_id, *key_range)),
        OwnerId::Module(file_id) => module_export_owner_raw(db, *file_id),
        OwnerId::Concrete(id) => Some(id.clone()),
    }
}

/// Raw owner of a file's module export (`return M` / `return { ... }`).
pub(crate) fn module_export_owner_raw(
    db: &SemanticDatabase,
    file_id: FileId,
) -> Option<SemanticId> {
    let facts = db.file_facts_of(file_id)?;
    match &facts.module_export {
        ModuleExport::Decl { decl, .. } => Some(decl.clone()),
        ModuleExport::Expr { value_syntax } => {
            Some(SemanticId::member(file_id, value_syntax.get_range()))
        }
        ModuleExport::Global { .. } | ModuleExport::None => None,
    }
}

/// Direct canonical-owner member lookup across workspaces (deterministic priority).
pub(crate) fn members_of_owner_id_named_all(
    db: &SemanticDatabase,
    owner_id: &OwnerId,
    name: &str,
) -> Vec<MemberRef> {
    let mut out: Vec<MemberRef> = Vec::new();
    for &ws_id in db.workspace_lookup_order() {
        let index = workspace_member_index_for(db, ws_id);
        let Some(members) = index.members_of_owner_id_named(owner_id, name) else {
            continue;
        };
        for member in members.iter() {
            if !out
                .iter()
                .any(|existing| existing.id == member.id && existing.file_id == member.file_id)
            {
                out.push(member.clone());
            }
        }
    }
    out
}

fn push_unique_owner_id(out: &mut Vec<OwnerId>, owner_id: OwnerId) {
    if !out.contains(&owner_id) {
        out.push(owner_id);
    }
}

/// Add the runtime value declaration(s) associated with a named type.
///
/// `---@class M` + `local M = {}` (or a global meta table) is a dual identity:
/// members declared through the runtime table must be visible when resolving
/// the type/global name.
fn push_type_associated_owner_ids(
    db: &SemanticDatabase,
    type_id: &SemanticId,
    out: &mut Vec<OwnerId>,
) {
    for &ws_id in db.workspace_lookup_order() {
        let index = workspace_decl_index_for(db, ws_id);
        let locations = index.type_def_locations(type_id);
        if locations.is_empty() {
            continue;
        }
        for &(file_id, ref bare_name) in locations {
            if let Some(decl_id) = index.runtime_value_in(file_id, bare_name) {
                if let Some(decl_owner) = canonical_owner_id(db, &decl_id) {
                    push_unique_owner_id(out, decl_owner);
                }
                // Main-workspace `---@meta` API files use a global runtime table
                // (`_KLuaPlayer = {}`) as the type surface, while its methods are
                // declared under `Name("_KLuaPlayer")`. Include that owner so
                // `@class _KLuaPlayer` + `function _KLuaPlayer.Msg` resolves.
                if let SemanticId::Decl(key) = &decl_id
                    && let Some(decl_facts) = db.file_facts_of(key.file_id)
                    && let Some(decl) = decl_facts.decl_by_id(&decl_id)
                    && matches!(decl.kind, DeclKind::Global)
                    && decl_facts.is_meta
                    && file_workspace_id(db, key.file_id).is_some_and(|ws| ws.is_main())
                {
                    push_unique_owner_id(
                        out,
                        OwnerId::Concrete(SemanticId::name(decl.name.clone())),
                    );
                }
            }
            if let Some(facts) = db.file_facts_of(file_id) {
                for def in facts.type_defs.iter().filter(|def| def.id == *type_id) {
                    let Some(owner_syntax) = def.owner_syntax else {
                        continue;
                    };
                    for decl in facts.decls_by_owner_syntax(owner_syntax) {
                        if let Some(decl_owner) = canonical_owner_id(db, &decl.id) {
                            push_unique_owner_id(out, decl_owner);
                        }
                    }
                }
            }
        }
        break;
    }
}

/// Deterministic identity-level owner resolution.
///
/// This is the P5 canonical replacement for the old heuristic
/// `resolve_owner_set()` + score path. Order is stable and explicit:
/// 1. canonical identity of the input;
/// 2. runtime value / `owner_syntax` associations for named types;
/// 3. global named type for a global name;
/// 4. dotted-name member chain (`M.sub`).
pub(crate) fn resolve_owner_ids(db: &SemanticDatabase, owner: &SemanticId) -> Vec<OwnerId> {
    let mut out: Vec<OwnerId> = Vec::new();
    if let Some(owner_id) = canonical_owner_id(db, owner) {
        push_unique_owner_id(&mut out, owner_id);
    }

    match owner {
        SemanticId::Name(name) => {
            let name_str = SmolStr::new(name.as_str());
            // Named type + its runtime value (`---@class M` + `local M = {}`).
            for def in type_defs_in_scope(db, TypeScope::Global, name_str.clone()).iter() {
                if let ExportKey::Type(scope, full_name) = def.export_key() {
                    push_unique_owner_id(&mut out, OwnerId::Type(scope, full_name));
                }
                push_type_associated_owner_ids(db, &def.id, &mut out);
            }
            // Global runtime declaration (`_G[name]`, std globals, ...).
            if let Some(decl) = global_decl_by_name(db, name_str.clone())
                && let Some(owner_id) = canonical_owner_id(db, &decl)
            {
                push_unique_owner_id(&mut out, owner_id);
            }
            // Runtime declarations named like the type, plus their `owner_syntax`
            // associated classes (differently-named runtime tables).
            for &ws_id in db.workspace_lookup_order() {
                for decl_id in workspace_decl_index_for(db, ws_id).runtime_decls_named(&name_str) {
                    if let Some(owner_id) = canonical_owner_id(db, decl_id) {
                        push_unique_owner_id(&mut out, owner_id);
                    }
                    if let SemanticId::Decl(key) = decl_id
                        && let Some(facts) = db.file_facts_of(key.file_id)
                        && let Some(decl) = facts.decl_by_id(decl_id)
                        && let Some(owner_syntax) = decl.owner_syntax
                    {
                        for def in facts.type_defs_by_owner_syntax(owner_syntax).filter(|def| {
                            matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum)
                        }) {
                            if let ExportKey::Type(scope, full_name) = def.export_key() {
                                push_unique_owner_id(&mut out, OwnerId::Type(scope, full_name));
                            }
                        }
                    }
                }
            }
            if let Some(dot) = name.rfind('.') {
                let head = SmolStr::new(&name[..dot]);
                let tail = SmolStr::new(&name[dot + 1..]);
                for head_owner in resolve_owner_ids(db, &SemanticId::name(head)) {
                    for member in members_of_owner_id_named_all(db, &head_owner, &tail) {
                        if let Some(member_owner) = canonical_owner_id(db, &member.id) {
                            push_unique_owner_id(&mut out, member_owner);
                        }
                    }
                }
            }
        }
        SemanticId::TypeDef(key) => {
            push_unique_owner_id(&mut out, OwnerId::Type(key.scope, key.full_name.clone()));
            push_type_associated_owner_ids(db, owner, &mut out);
        }
        SemanticId::Decl(key) => {
            if let Some(facts) = db.file_facts_of(key.file_id)
                && let Some(decl) = facts.decl_by_id(owner)
            {
                if let Some(owner_syntax) = decl.owner_syntax {
                    for def in facts
                        .type_defs_by_owner_syntax(owner_syntax)
                        .filter(|def| matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum))
                    {
                        if let ExportKey::Type(scope, full_name) = def.export_key() {
                            push_unique_owner_id(&mut out, OwnerId::Type(scope, full_name));
                        }
                    }
                }
                push_decl_annotation_owner_ids(db, facts, decl, &mut out);
            }
        }
        _ => {}
    }

    out
}

/// Bridge a declaration's top-level annotation type to the named type it denotes:
/// `local a ---@type A` / `---@param p A` -> `OwnerId::Type(.., A)`, so member
/// resolution on the annotated receiver reaches A's `@field` members.
/// Only a single top-level class bridges: a union (`A|B`) must stay with flow
/// narrowing, and an instantiation (`Box<number>`) must stay on the type-level
/// path so generic arguments keep being substituted.
fn push_decl_annotation_owner_ids(
    db: &SemanticDatabase,
    facts: &FileFacts,
    decl: &Decl,
    out: &mut Vec<OwnerId>,
) {
    let Some(type_syntax) = decl_annotation_type_syntax(facts, decl) else {
        return;
    };
    let shell = lower_doc_type(db, facts.file_id, type_syntax, &[]);
    let mut owners: Vec<OwnerId> = Vec::new();
    for candidate in &shell.candidates {
        let name = match candidate {
            TypeCandidate::Named(name) => name.clone(),
            // Instantiations (`Box<number>`) keep their argument substitution on
            // the type-level path; a raw member id would lose the substitution.
            TypeCandidate::GenericInstance(_) => return,
            _ => continue,
        };
        let Some(def) = resolve_type_def(db, facts.file_id, name) else {
            continue;
        };
        if !matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum) {
            continue;
        }
        if let ExportKey::Type(scope, full_name) = def.export_key() {
            push_unique_owner_id(&mut owners, OwnerId::Type(scope, full_name));
        }
    }
    // A union (`A|B`) has no single member surface; leave it to flow narrowing.
    if let [owner] = owners.as_slice() {
        push_unique_owner_id(out, owner.clone());
    }
}

/// Annotation type syntax of a declaration: its own `---@type`, or the matching
/// `---@param` for a parameter.
fn decl_annotation_type_syntax(facts: &FileFacts, decl: &Decl) -> Option<LuaSyntaxId> {
    decl.doc_type_syntax.or_else(|| {
        if !matches!(decl.kind, DeclKind::Param) {
            return None;
        }
        let (signature, _) = facts.signature_and_param_index_of_decl(decl)?;
        let docs = signature.docs.as_ref()?;
        docs.param_types
            .iter()
            .find(|(name, _)| name == &decl.name)
            .map(|(_, type_syntax)| *type_syntax)
    })
}

/// Named types in a declaration's annotation that do not resolve yet. A consumer
/// indexed before the type is declared keeps a stale negative otherwise: its
/// receiver has no owner surface, so nothing records that a later `---@class`
/// could change how `local a ---@type A; a.x` resolves.
pub(crate) fn decl_annotation_missing_type_names(
    db: &SemanticDatabase,
    facts: &FileFacts,
    decl: &Decl,
) -> Vec<SmolStr> {
    let Some(type_syntax) = decl_annotation_type_syntax(facts, decl) else {
        return Vec::new();
    };
    let shell = lower_doc_type(db, facts.file_id, type_syntax, &[]);
    shell
        .candidates
        .iter()
        .filter_map(|candidate| match candidate {
            TypeCandidate::Named(name)
                if resolve_type_def(db, facts.file_id, name.clone()).is_none() =>
            {
                Some(name.clone())
            }
            _ => None,
        })
        .collect()
}

/// First non-runtime member of a named type in the receiver's owner set.
/// Root receivers only; `typed_member_of_chained_receiver` covers `a.b` receivers.
fn typed_member_of_receiver(
    db: &SemanticDatabase,
    receiver: &AccessPath,
    key: &LuaMemberKey,
) -> Option<SemanticId> {
    if !receiver.keys.is_empty() || key.is_none() {
        return None;
    }
    for resolved in resolve_owner_set(db, receiver.root.clone()) {
        if !matches!(resolved, SemanticId::TypeDef(_)) {
            continue;
        }
        for member in members_of_owner(db, resolved).iter() {
            let Some(member_facts) = db.file_facts_of(member.file_id) else {
                continue;
            };
            if member_facts.member_by_id(&member.id).is_some_and(|member| {
                member.key == *key && !matches!(member.source, MemberSource::Runtime { .. })
            }) {
                return Some(member.id.clone());
            }
        }
    }
    None
}

/// Member on a chained receiver (`self._mask:create_mask`, `self.attach.archive:inspect`):
/// resolve the receiver type key by key and take the member from its owners. The
/// runtime path index cannot answer this because the method is declared on the
/// type, not on the receiver path.
///
/// `shortcut:` each hop re-types its member, so a hop whose type comes from a
/// runtime initializer can re-enter type evaluation. The walk itself is bounded by
/// the receiver path length, and a repeated member name (`n.next.next`) is a
/// legitimate hop, not a cycle. Upgrade to a path-level fixed point if a
/// runtime-typed chain (not `@field`-typed) ever loops the semantic layer.
fn typed_member_of_chained_receiver(
    db: &SemanticDatabase,
    facts: &FileFacts,
    member_use: &MemberUse,
) -> Option<SemanticId> {
    chained_receiver_walk(db, facts, member_use).0
}

/// Class surfaces read while walking a chained receiver. A consumer file built
/// before the field's class/member arrives keeps a stale negative result without
/// them, because chained receivers record no direct-owner dependency.
pub(crate) fn chained_receiver_dependencies(
    db: &SemanticDatabase,
    facts: &FileFacts,
    member_use: &MemberUse,
) -> Vec<DependencyKey> {
    chained_receiver_walk(db, facts, member_use).1
}

fn chained_receiver_walk(
    db: &SemanticDatabase,
    facts: &FileFacts,
    member_use: &MemberUse,
) -> (Option<SemanticId>, Vec<DependencyKey>) {
    let mut deps = Vec::new();
    let Some(receiver) = member_use.receiver.as_ref() else {
        return (None, deps);
    };
    if receiver.keys.is_empty() || !receiver.is_exact() || member_use.key.is_none() {
        return (None, deps);
    }
    let Some(config) = db.config() else {
        return (None, deps);
    };
    // Seed from the receiver root's owners. For an implicit `self` the root is the
    // class receiver (`Box` in `function Box:on_refresh`), whose owner set carries
    // the `---@class` surface; for `---@param p A` it is `p`'s annotation owner.
    let root_owners = resolve_owner_set(db, receiver.root.clone());
    let mut shell = None;
    let mut first = true;
    let mut keys = receiver
        .keys
        .iter()
        .chain(std::iter::once(&member_use.key))
        .peekable();
    while let Some(key) = keys.next() {
        let (member, step_deps) = if first {
            first = false;
            let (member, mut step_deps) = typed_member_in_owners(db, key, &root_owners);
            // Roots typed only by an expression (`get():x`, table literal) have no
            // owner surface; fall back to the root expression's type.
            if member.is_none() {
                let root_shell = chained_receiver_root_syntax(db, facts, member_use)
                    .map(|syntax| expr_type_of(db, facts.file_id, config, syntax))
                    .unwrap_or_else(TypeShell::unknown);
                let (member, extra_deps) =
                    typed_member_in_shell(db, facts.file_id, &root_shell, key);
                step_deps.extend(extra_deps);
                (member, step_deps)
            } else {
                (member, step_deps)
            }
        } else {
            match &shell {
                Some(shell) => typed_member_in_shell(db, facts.file_id, shell, key),
                None => (None, Vec::new()),
            }
        };
        deps.extend(step_deps);
        let Some(member) = member else {
            return (None, deps);
        };
        if keys.peek().is_none() {
            return (Some(member), deps);
        }
        let SemanticId::Member(member_key) = &member else {
            return (None, deps);
        };
        shell = Some(member_type(db, member_key.file_id, config, member));
        if shell.as_ref().is_some_and(TypeShell::is_unknown) {
            return (None, deps);
        }
    }
    (None, deps)
}

/// Innermost expression of the receiver chain (`self` in `self.attach.archive`).
/// `MemberUse.root_syntax` cannot be used here: for an implicit `self` it is the
/// enclosing class receiver (`Box`), whose runtime table type is not the class type.
fn chained_receiver_root_syntax(
    db: &SemanticDatabase,
    facts: &FileFacts,
    member_use: &MemberUse,
) -> Option<LuaSyntaxId> {
    let tree = db.syntax_tree_of(facts.file_id)?;
    let mut expr = LuaExpr::IndexExpr(LuaIndexExpr::cast(
        member_use.syntax.to_node_from_root(&tree.get_red_root())?,
    )?);
    loop {
        expr = match expr {
            LuaExpr::ParenExpr(paren) => paren.get_expr()?,
            LuaExpr::IndexExpr(index) => index.get_prefix_expr()?,
            other => return Some(other.get_syntax_id()),
        };
    }
}

/// Member `key` on a receiver's owner set (declaration or class surface).
fn typed_member_in_owners(
    db: &SemanticDatabase,
    key: &LuaMemberKey,
    owners: &[SemanticId],
) -> (Option<SemanticId>, Vec<DependencyKey>) {
    let mut deps = Vec::new();
    let mut runtime = None;
    for owner in owners {
        if !matches!(owner, SemanticId::TypeDef(_)) {
            continue;
        }
        if let Some(member) = typed_member_in_owner(db, owner, key, &mut runtime, &mut deps) {
            return (Some(member), deps);
        }
    }
    (runtime, deps)
}

/// Member `key` on a typed shell, preferring the declared (`@field`) member over a
/// same-name runtime write, as on a direct receiver. Also returns the identity keys
/// of the class surfaces read, so a later write that adds the type or member
/// refreshes the consumer file.
fn typed_member_in_shell(
    db: &SemanticDatabase,
    file_id: FileId,
    shell: &TypeShell,
    key: &LuaMemberKey,
) -> (Option<SemanticId>, Vec<DependencyKey>) {
    let mut deps = Vec::new();
    let mut runtime = None;
    for candidate in &shell.candidates {
        let name = match candidate {
            TypeCandidate::Named(name) => name.clone(),
            TypeCandidate::GenericInstance(instance) => instance.name.clone(),
            _ => continue,
        };
        let Some(def) = resolve_type_def(db, file_id, name.clone()) else {
            deps.push(DependencyKey::TypeName(name));
            continue;
        };
        if !matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum) {
            continue;
        }
        for resolved in resolve_owner_set(db, def.id.clone()) {
            if let Some(member) = typed_member_in_owner(db, &resolved, key, &mut runtime, &mut deps)
            {
                return (Some(member), deps);
            }
        }
    }
    (runtime, deps)
}

/// Scan one owner surface for `key`. Declared members win; a runtime write is only
/// kept as a fallback. Records the member-identity dependency when the surface has
/// a type key.
fn typed_member_in_owner(
    db: &SemanticDatabase,
    owner: &SemanticId,
    key: &LuaMemberKey,
    runtime: &mut Option<SemanticId>,
    deps: &mut Vec<DependencyKey>,
) -> Option<SemanticId> {
    if let SemanticId::TypeDef(type_key) = owner {
        deps.push(DependencyKey::Member(
            OwnerId::Type(type_key.scope, type_key.full_name.clone()),
            key.clone(),
        ));
        push_type_name_deps(deps, &type_key.full_name);
    }
    for member in members_of_owner(db, owner.clone()).iter() {
        let Some(member_facts) = db.file_facts_of(member.file_id) else {
            continue;
        };
        let Some(member_def) = member_facts.member_by_id(&member.id) else {
            continue;
        };
        if member_def.key != *key {
            continue;
        }
        if let Some(owner_id) = canonical_owner_id(db, &member_def.owner) {
            deps.push(DependencyKey::Member(owner_id, key.clone()));
        }
        // `@field` wins over a same-name runtime write, as on a direct receiver.
        if !matches!(member_def.source, MemberSource::Runtime { .. }) {
            return Some(member.id.clone());
        }
        runtime.get_or_insert_with(|| member.id.clone());
    }
    None
}

/// A type change publishes the full name and its last segment; subscribe to both.
fn push_type_name_deps(deps: &mut Vec<DependencyKey>, full_name: &SmolStr) {
    deps.push(DependencyKey::TypeName(full_name.clone()));
    if let Some(bare) = full_name.rsplit('.').next()
        && bare != full_name.as_str()
    {
        deps.push(DependencyKey::TypeName(SmolStr::new(bare)));
    }
}

/// Phase 2 association: resolve an owner to an **identity set** (dual identity: same-name type + runtime value).
/// `Name("M")` -> `{TypeDef(M), Decl(M)}`; member lookup uses the union across sets.
/// For name chains (`a.b`), recursively take members along each head identity.
pub(crate) fn resolve_owner_set(db: &SemanticDatabase, owner: SemanticId) -> Vec<SemanticId> {
    // Deterministic P5/P7 wrapper built on `resolve_owner_ids()`.
    // The raw owner stays first for member keys stored directly under
    // `Name` / `Decl` / `Member` identities.
    let mut out: Vec<SemanticId> = Vec::new();
    push_unique(&mut out, owner.clone());
    for owner_id in resolve_owner_ids(db, &owner) {
        if let Some(raw) = owner_id_to_semantic_id(db, &owner_id) {
            push_unique(&mut out, raw);
        }
    }
    out
}

fn push_unique(out: &mut Vec<SemanticId>, id: SemanticId) {
    if !out.contains(&id) {
        out.push(id);
    }
}

// ──────────────────────────────────────────────
// L3 semantics: declaration types (with cycle convergence)
// ──────────────────────────────────────────────

/// Type of a declaration. Recursive dependencies (mutual references) converge via semantic's native fixed point.
/// Priority: `---@type` annotation -> initializer expression.
/// Keyed by file so an initializer can still resolve cross-file members.
pub(crate) fn decl_type(
    db: &SemanticDatabase,
    file_id: FileId,
    config: &Emmyrc,
    decl: SemanticId,
) -> TypeShell {
    let facts = db.file_facts_of(file_id).expect("Failed to get file facts");
    let Some(decl) = facts.decl_by_id(&decl) else {
        return TypeShell::unknown();
    };

    if let Some(type_syntax) = decl.doc_type_syntax {
        let shell = lower_doc_type(db, file_id, type_syntax, &[]);
        if !shell.is_unknown() {
            return shell;
        }
    }

    // `---@module "name"`: project directly to a module reference.
    if let Some(module_path) = &decl.module_path
        && let Some(module_file) = module_file_from(db, config, module_path.clone(), file_id)
    {
        return TypeShell::from_module_ref(module_file);
    }

    // Parameter declaration: `---@param` annotation (belongs to the closure signature, matched by name).
    if matches!(decl.kind, DeclKind::Param)
        && let Some((sig, _)) = facts.signature_and_param_index_of_decl(decl)
        && let Some(docs) = &sig.docs
        && let Some((_, type_syntax)) = docs.param_types.iter().find(|(name, _)| name == &decl.name)
    {
        let generics = docs.generic_params.as_slice();
        let mut shell = lower_doc_type(db, file_id, *type_syntax, generics);
        if !shell.is_unknown() {
            // `---@param name? T`: the parameter type must include nil.
            if docs.nullable_params.iter().any(|n| n == &decl.name) {
                shell.merge(&TypeShell::from_primitive(PrimitiveType::Nil));
            }
            return shell;
        }
    }

    // `for k, v in pairs(x)`: take types from the iterator function's return slots (owner is ForRangeStat).
    if matches!(decl.kind, DeclKind::Local { is_iter: true, .. })
        && let Some(shell) = iter_slot_type(db, &facts, file_id, config, &decl)
        && !shell.is_unknown()
    {
        return shell;
    }

    if let Some(value_expr_syntax) = decl.value_expr_syntax {
        let shell = expr_type_of(db, file_id, config, value_expr_syntax);
        if !shell.is_unknown() {
            // Globals cannot carry generic parameters not instantiated inside the function body (the `a` in `function f(x) a = x end` is unknown outside).
            if matches!(decl.kind, DeclKind::Global) {
                let generic_names: HashSet<&str> = facts
                    .signatures
                    .iter()
                    .filter_map(|sig| sig.docs.as_ref())
                    .flat_map(|docs| docs.generic_params.iter().map(|g| g.name.as_str()))
                    .collect();
                if shell.candidates.iter().any(|candidate| {
                    matches!(
                        candidate,
                        TypeCandidate::Generic(name) if generic_names.contains(name.as_str())
                    )
                }) {
                    return TypeShell::unknown();
                }
            }
            return shell;
        }
    }

    TypeShell::unknown()
}

/// Fall back to a declared iterator metamethod when typing a generic for loop.
fn iter_slot_type(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file_id: FileId,
    config: &Emmyrc,
    decl: &Decl,
) -> Option<TypeShell> {
    // Inferring the table argument can ask for this loop variable again.
    let guard_key = (file_id, decl.id.clone());
    if ITER_SLOT_IN_PROGRESS.with(|stack| stack.borrow().contains(&guard_key)) {
        return None;
    }
    let _guard = IterSlotGuard::enter(guard_key);

    let owner = decl.owner_syntax?;
    let tree = db.syntax_tree_of(file_id)?;
    let node = owner.to_node_from_root(&tree.get_red_root())?;
    let loop_stat = emmylua_parser::LuaForRangeStat::cast(node)?;
    let slot_index = loop_stat
        .get_var_name_list()
        .position(|var| var.get_name_text() == decl.name.as_str())?;

    let LuaExpr::CallExpr(call) = loop_stat.get_expr_list().next()? else {
        return None;
    };
    let LuaExpr::NameExpr(callee) = call.get_prefix_expr()? else {
        return None;
    };
    let metamethod_name = match callee.get_name_text()?.as_str() {
        "pairs" => "__pairs",
        "ipairs" => "__ipairs",
        _ => return None,
    };

    // A local function can shadow `pairs` or `ipairs`. Leave its return type
    // to normal call inference.
    let SemanticId::Decl(callee_decl) = resolve_name(db, file_id, callee.get_position())? else {
        return None;
    };
    if !db.is_std_file(callee_decl.file_id) {
        return None;
    }

    let table_arg = call.get_args_list()?.get_args().next()?;
    let table_type = expr_type(db, facts, file_id, config, table_arg);

    // Use the declared type as a metatable hint for the class convention
    // `setmetatable({}, Class)`. The actual metatable can be a different table.
    for candidate in &table_type.candidates {
        let (type_name, generic_args) = match candidate {
            TypeCandidate::Named(name) => (name, &[][..]),
            TypeCandidate::GenericInstance(instance) => (&instance.name, instance.args.as_slice()),
            _ => continue,
        };
        let def = resolve_type_def(db, file_id, type_name.clone())?;

        // The metamethod may be declared on the type or its associated runtime value.
        for owner in resolve_owner_set(db, def.id.clone()) {
            let members = members_of_owner(db, owner);
            for metamethod in members
                .iter()
                .filter(|member| member.name == metamethod_name)
            {
                let Some(slot) =
                    lower_metamethod_iterator_slot(db, metamethod, &def.generic_params, slot_index)
                else {
                    continue;
                };

                let substituted = substitute_generics(&slot, &def.generic_params, generic_args);
                if !substituted.is_unknown() {
                    return Some(substituted);
                }
            }
        }
    }
    None
}

fn lower_metamethod_iterator_slot(
    db: &SemanticDatabase,
    metamethod: &MemberRef,
    generics: &[DocGenericParam],
    slot_index: usize,
) -> Option<TypeShell> {
    let file_id = metamethod.file_id;
    let facts = db.file_facts_of(file_id)?;
    let member = facts.member_by_id(&metamethod.id)?;
    let signature = facts.signature_by_closure(member.value_syntax?)?;

    // The metamethod's first result is the iterator function, for example
    // `---@return fun(): integer, T`. The loop variable comes from that function's results.
    let iterator_annotation = signature.docs.as_ref()?.returns.first()?;
    let tree = db.syntax_tree_of(file_id)?;
    let node = iterator_annotation.to_node_from_root(&tree.get_red_root())?;
    let LuaDocType::Func(iterator) = LuaDocType::cast(node)? else {
        return None;
    };

    let results = iterator.get_return_type_list()?;
    let slot = results
        .get_return_type_list()
        .filter_map(|result| result.get_name_and_type().1)
        .nth(slot_index)?;
    Some(lower_doc_type_node(db, file_id, generics, &slot))
}

/// Lower a doc type node to `TypeShell`.
/// `generics` = generic params in the current scope (`T` -> `Generic(T)`); named types resolve to TypeDef (cross-file).
pub(crate) fn lower_doc_type(
    db: &SemanticDatabase,
    file_id: FileId,
    type_syntax: LuaSyntaxId,
    generics: &[DocGenericParam],
) -> TypeShell {
    let Some(tree) = db.syntax_tree_of(file_id) else {
        return TypeShell::unknown();
    };
    let root = tree.get_red_root();
    let Some(node) = type_syntax.to_node_from_root(&root) else {
        return TypeShell::unknown();
    };
    let Some(doc_type) = LuaDocType::cast(node) else {
        return TypeShell::unknown();
    };
    lower_doc_type_node(db, file_id, generics, &doc_type)
}

pub(crate) fn lower_doc_type_node(
    db: &SemanticDatabase,
    file: FileId,
    generics: &[DocGenericParam],
    doc_type: &LuaDocType,
) -> TypeShell {
    match doc_type {
        LuaDocType::Name(name_type) => match name_type.get_name_text() {
            Some(name) => {
                // Generic parameters take precedence (shadow same-name types).
                if generics.iter().any(|g| g.name == name) {
                    TypeShell::from_generic(&name)
                } else if let Some(primitive) = primitive_from_name(&name) {
                    primitive
                } else if let Some(def) = resolve_type_def(db, file, SmolStr::new(&name)) {
                    TypeShell::from_name(def.full_name.as_str())
                } else {
                    TypeShell::from_name(&name)
                }
            }
            None => TypeShell::unknown(),
        },
        LuaDocType::Literal(literal) => match literal.get_literal() {
            Some(LuaLiteralToken::String(str)) => {
                TypeShell::from_literal(LiteralShell::String(SmolStr::new(str.get_value())))
            }
            Some(LuaLiteralToken::Number(number)) => match number.get_number_value() {
                emmylua_parser::NumberResult::Int(i) => {
                    TypeShell::from_literal(LiteralShell::Integer(i))
                }
                emmylua_parser::NumberResult::Uint(u) => {
                    TypeShell::from_literal(LiteralShell::Integer(u as i64))
                }
                // Float constants preserve bit patterns (f64 has no `Ord`; `LiteralShell::Float(u64)`).
                emmylua_parser::NumberResult::Float(f) => {
                    TypeShell::from_literal(LiteralShell::Float(f.to_bits()))
                }
                emmylua_parser::NumberResult::Number => {
                    TypeShell::from_primitive(PrimitiveType::Number)
                }
            },
            Some(LuaLiteralToken::Bool(bool_token)) => {
                TypeShell::from_literal(LiteralShell::Boolean(bool_token.is_true()))
            }
            // The parser emits a bare `?` literal only as the right operand of a binary type
            // operator, i.e. LuaLS's optional spelling `T|?`, which means `T|nil`.
            Some(LuaLiteralToken::Nil(_)) | Some(LuaLiteralToken::Question(_)) => {
                TypeShell::from_literal(LiteralShell::Nil)
            }
            _ => TypeShell::unknown(),
        },
        LuaDocType::Array(array) => array
            .get_type()
            .map(|base| TypeShell::from_array(lower_doc_type_node(db, file, generics, &base)))
            .unwrap_or_else(|| TypeShell::from_primitive(PrimitiveType::Table)),
        LuaDocType::Variadic(variadic) => variadic
            .get_type()
            .map(|inner| TypeShell::from_variadic(lower_doc_type_node(db, file, generics, &inner)))
            .unwrap_or_else(TypeShell::unknown),
        LuaDocType::Tuple(tuple) => {
            let types = tuple
                .get_types()
                .map(|item| lower_doc_type_node(db, file, generics, &item))
                .collect();
            TypeShell::from_tuple(types)
        }
        LuaDocType::Object(object) => {
            // An empty object literal `{}` is a structural type and must not be lowered to broad `table`;
            // otherwise flow analysis would narrow `myenum|{}`'s table branch to `Table` and lose `{}`.
            if object.get_fields().next().is_none() {
                TypeShell::from_primitive(PrimitiveType::EmptyObject)
            } else {
                TypeShell::from_primitive(PrimitiveType::Table)
            }
        }
        LuaDocType::Generic(generic_type) => {
            // `Box<number>`: base type name + arguments (generic instantiation).
            if let Some(name) = generic_type.get_name_type().and_then(|n| n.get_name_text()) {
                let mut args = Vec::new();
                if let Some(list) = generic_type.get_generic_types() {
                    for arg in list.get_types() {
                        args.push(lower_doc_type_node(db, file, generics, &arg));
                    }
                }
                TypeShell::from_generic_instance(&name, args)
            } else {
                TypeShell::unknown()
            }
        }
        LuaDocType::StrTpl(str_tpl) => {
            // `` `T` ``: string argument replaces the placeholder name (`xxx.`T`` -> prefix "xxx.", `` `T`.xxx `` -> suffix ".xxx").
            let (prefix, name, suffix) = str_tpl.get_name();
            let tpl_index = name
                .as_deref()
                .and_then(|n| generics.iter().position(|g| g.name == n))
                .map(|idx| idx as u32);
            TypeShell::from_str_tpl(
                &prefix.unwrap_or_default(),
                &name.unwrap_or_default(),
                tpl_index,
                &suffix.unwrap_or_default(),
            )
        }
        LuaDocType::Func(func_type) => {
            // `fun<T, U>(...)`: merge generic declarations into scope; `T` in params/returns -> `Generic("T")`.
            let mut local_generics: Vec<DocGenericParam> = generics.to_vec();
            let mut fun_generics: Vec<SmolStr> = Vec::new();
            if let Some(decl_list) = func_type.get_generic_decl_list() {
                for decl in decl_list.get_generic_decl() {
                    if let Some(token) = decl.get_name_token() {
                        let name = token.get_name_text().to_string();
                        local_generics.push(DocGenericParam::new(
                            SmolStr::new(&name),
                            None,
                            None,
                            false,
                            false,
                        ));
                        fun_generics.push(SmolStr::new(&name));
                    }
                }
            }
            let mut params = Vec::new();
            let mut param_names = Vec::new();
            let mut is_variadic = false;
            for param in func_type.get_params() {
                if param.is_dots() {
                    is_variadic = true;
                }
                param_names.push(
                    param
                        .get_name_token()
                        .map(|token| SmolStr::new(token.get_name_text()))
                        .or_else(|| param.is_dots().then(|| SmolStr::new("...")))
                        .unwrap_or_default(),
                );
                if let Some(param_type) = param.get_type() {
                    let mut shell = lower_doc_type_node(db, file, &local_generics, &param_type);
                    // `fun(i?: integer)` params are nullable: the nullable marker is not on the type node.
                    if param.is_nullable() {
                        shell.merge(&TypeShell::from_primitive(PrimitiveType::Nil));
                    }
                    params.push(shell);
                } else {
                    params.push(TypeShell::unknown());
                }
            }
            let mut returns_multi = Vec::new();
            let mut returns = TypeShell::unknown();
            if let Some(list) = func_type.get_return_type_list() {
                for ret in list.get_return_type_list() {
                    if let (_, Some(ret_type)) = ret.get_name_and_type() {
                        let shell = lower_doc_type_node(db, file, &local_generics, &ret_type);
                        returns.merge(&shell);
                        returns_multi.push(shell);
                    }
                }
            }
            let async_state = if func_type.is_async() {
                1
            } else if func_type.is_sync() {
                2
            } else {
                0
            };
            let is_variadic = is_variadic;
            TypeShell::from_function(
                params,
                param_names,
                returns,
                returns_multi,
                fun_generics,
                async_state,
                false,
                is_variadic,
            )
        }
        LuaDocType::Binary(binary) => {
            let op = binary.get_op_token().map(|token| token.get_op());
            if op == Some(LuaTypeBinaryOperator::Union) {
                if let Some((left, right)) = binary.get_types() {
                    let mut shell = lower_doc_type_node(db, file, generics, &left);
                    shell.merge(&lower_doc_type_node(db, file, generics, &right));
                    return shell;
                }
            }
            TypeShell::unknown()
        }
        LuaDocType::Nullable(nullable) => nullable
            .get_type()
            .map(|inner| {
                // `T?` = T | nil.
                let mut shell = lower_doc_type_node(db, file, generics, &inner);
                shell.merge(&TypeShell::from_primitive(PrimitiveType::Nil));
                shell
            })
            .unwrap_or_else(TypeShell::unknown),
        LuaDocType::MultiLineUnion(multi) => {
            let mut shell = TypeShell::unknown();
            for field in multi.get_fields() {
                if let Some(item) = field.get_type() {
                    shell.merge(&lower_doc_type_node(db, file, generics, &item));
                }
            }
            shell
        }
        _ => TypeShell::unknown(),
    }
}

/// Base type name -> `PrimitiveType`.
pub(crate) fn primitive_from_name(name: &str) -> Option<TypeShell> {
    let primitive = match name {
        "string" => PrimitiveType::String,
        "number" => PrimitiveType::Number,
        "integer" | "int" => PrimitiveType::Integer,
        "boolean" | "bool" => PrimitiveType::Boolean,
        "nil" | "void" => PrimitiveType::Nil,
        "table" => PrimitiveType::Table,
        "function" => PrimitiveType::Function,
        _ => return None,
    };
    Some(TypeShell::from_primitive(primitive))
}

/// Declared type of a member. Members can be mutually recursive (`T.foo = T.bar`), also converged by semantic's native fixed point.
pub(crate) fn member_type(
    db: &SemanticDatabase,
    file_id: FileId,
    config: &Emmyrc, // TODO: remove this params
    member: SemanticId,
) -> TypeShell {
    let facts = db
        .file_facts_of(file_id)
        .expect("Failed to get file facts for the given file id");
    let Some(member) = facts.member_by_id(&member) else {
        return TypeShell::unknown();
    };

    // `---@module "name"`: project directly to a module reference.
    if let Some(module_path) = &member.module_path
        && let Some(module_file) = module_file_from(db, config, module_path.clone(), file_id)
    {
        return TypeShell::from_module_ref(module_file);
    }

    if let Some(syntax) = member.doc_type_syntax {
        return lower_doc_type(db, file_id, syntax, &[]);
    }

    // Value: owner is `TypeDef` (@field) -> doc type node; otherwise -> expression.
    if let Some(value_syntax) = member.value_syntax {
        match &member.owner {
            SemanticId::TypeDef(_) => {
                let generics = facts
                    .type_def_by_id(&member.owner)
                    .map(|def| def.generic_params.as_slice())
                    .unwrap_or(&[]);
                let mut shell = lower_doc_type(db, file_id, value_syntax, generics);
                if !shell.is_unknown() {
                    if member.is_nullable {
                        shell.merge(&TypeShell::from_primitive(PrimitiveType::Nil));
                    }
                    return shell;
                }
            }
            _ => {
                let shell = expr_type_of(db, file_id, config, value_syntax);
                if !shell.is_unknown() {
                    return shell;
                }
            }
        }
    }

    if member.is_method {
        return TypeShell::from_primitive(PrimitiveType::Function);
    }

    TypeShell::unknown()
}

/// Direct member names of a local declaration (completion candidates).
pub(crate) fn member_keys_of_decl(
    db: &SemanticDatabase,
    file_id: FileId,
    decl: SemanticId,
) -> Vec<SmolStr> {
    let facts = db
        .file_facts_of(file_id)
        .expect("Failed to get file facts for the given file id");
    let mut keys = facts
        .members_of_owner(&decl)
        .filter(|member| member.index_key_syntax.is_none())
        .map(|member| member.key.to_path().into())
        .collect::<Vec<_>>();
    keys.sort();
    keys.dedup();
    keys
}

/// Member keys of a named type (including parent types, completion candidates). `type_def` is a global type id.
pub(crate) fn member_keys_of_type(
    db: &SemanticDatabase,
    file: FileId,
    type_def: SemanticId,
) -> Vec<SmolStr> {
    let facts = db
        .file_facts_of(file)
        .expect("Failed to get file facts for the given file id");
    let Some(def) = facts.type_def_by_id(&type_def) else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    let mut visited = Vec::new();
    collect_type_keys(db, &facts, def.id.clone(), &mut visited, &mut keys);
    keys.sort();
    keys.dedup();
    keys
}

/// Type of a named type's member (including parent types). Pure function; caller must be in a tracked context.
pub(crate) fn type_member(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    type_def: SemanticId,
    name: &str,
    visited: &mut Vec<SemanticId>,
) -> Option<TypeShell> {
    if visited.contains(&type_def) {
        return None;
    }
    visited.push(type_def.clone());

    if let Some(member) = facts.field_members_of_type(&type_def, name) {
        let shell = member_type(db, file, config, member.id.clone());
        if !shell.is_unknown() {
            return Some(shell);
        }
    }

    let def = facts.type_def_by_id(&type_def)?;
    for super_def in local_base_type_defs(db, facts, def) {
        if let Some(shell) =
            type_member(db, facts, file, config, super_def.id.clone(), name, visited)
        {
            return Some(shell);
        }
    }
    None
}

fn collect_type_keys(
    db: &SemanticDatabase,
    facts: &FileFacts,
    type_def: SemanticId,
    visited: &mut Vec<SemanticId>,
    out: &mut Vec<SmolStr>,
) {
    if visited.contains(&type_def) {
        return;
    }
    visited.push(type_def.clone());
    for member in facts
        .members
        .iter()
        .filter(|member| member.owner == type_def && member.index_key_syntax.is_none())
    {
        out.push(member.key.to_path().into());
    }
    if let Some(def) = facts.type_def_by_id(&type_def) {
        for super_def in local_base_type_defs(db, facts, def) {
            collect_type_keys(db, facts, super_def.id.clone(), visited, out);
        }
    }
}

fn local_base_type_defs<'a>(
    db: &SemanticDatabase,
    facts: &'a FileFacts,
    def: &TypeDef,
) -> Vec<&'a TypeDef> {
    let root = db
        .syntax_tree_of(def.file_id)
        .expect("Failed to get syntax tree")
        .get_red_root();
    let mut pending = def.base_types.iter().rev().copied().collect::<Vec<_>>();
    let mut defs = Vec::new();
    while let Some(syntax) = pending.pop() {
        let Some(doc_type) = syntax.to_node_from_root(&root).and_then(LuaDocType::cast) else {
            continue;
        };
        if let LuaDocType::Binary(binary) = doc_type
            && matches!(
                binary.get_op_token().map(|op| op.get_op()),
                Some(LuaTypeBinaryOperator::Intersection | LuaTypeBinaryOperator::Union)
            )
            && let Some((left, right)) = binary.get_types()
        {
            pending.push(right.get_syntax_id());
            pending.push(left.get_syntax_id());
            continue;
        }
        let shell = lower_doc_type(db, def.file_id, syntax, &def.generic_params);
        for candidate in &shell.candidates {
            let name = match candidate {
                TypeCandidate::Named(name) => name,
                TypeCandidate::GenericInstance(instance) => &instance.name,
                _ => continue,
            };
            if let Some(base) = resolve_type_def(db, def.file_id, name.clone())
                && let Some(local_base) = facts.type_def_by_id(&base.id)
            {
                defs.push(local_base);
            }
        }
    }
    defs
}

/// Name use site -> global id of declaration (scope-aware; falls back to a workspace global declaration when local lookup misses).
pub(crate) fn resolve_name(
    db: &SemanticDatabase,
    file_id: FileId,
    offset: TextSize,
) -> Option<SemanticId> {
    let facts = db.file_facts_of(file_id)?;
    let name_use = facts.name_use_at_offset(offset)?;
    facts
        .find_visible_decl_before_offset(&name_use.name, offset)
        .map(|decl| decl.id.clone())
        .or_else(|| global_decl_by_name(db, name_use.name.clone()))
}

/// All references to a declaration (name use sites or vararg literals).
pub(crate) fn decl_references(
    db: &SemanticDatabase,
    file_id: FileId,
    decl: SemanticId,
) -> Vec<LuaSyntaxId> {
    let facts = db.file_facts_of(file_id).expect("Failed to get file facts");
    let Some(decl) = facts.decl_by_id(&decl) else {
        return Vec::new();
    };
    facts.references_to(decl).collect()
}

// ──────────────────────────────────────────────
// L3 semantics: signature returns (with cycle convergence)
// ──────────────────────────────────────────────

/// Doc annotations use one shell per return slot. Inferred returns use one shell
/// containing complete return-row alternatives, so shorter rows retain missing values.
pub(crate) fn signature_returns(
    db: &SemanticDatabase,
    file: FileId,
    config: &Emmyrc,
    closure_syntax: LuaSyntaxId,
) -> Vec<TypeShell> {
    let facts = db.file_facts_of(file).expect("Failed to get file facts");
    let Some(sig) = facts.signature_by_closure(closure_syntax) else {
        return Vec::new();
    };

    if let Some(docs) = &sig.docs
        && !docs.returns.is_empty()
    {
        let generics = docs.generic_params.as_slice();
        let mut slots = Vec::with_capacity(docs.returns.len());
        for &type_syntax in &docs.returns {
            slots.push(lower_doc_type(db, file, type_syntax, generics));
        }
        if slots.iter().any(|slot| !slot.is_unknown()) {
            return slots;
        }
    }

    // `---@return_overload`: expand rows into multi-return slots, union across rows, fill missing slots with nil.
    if let Some(docs) = &sig.docs
        && !docs.return_overload_rows.is_empty()
    {
        let generics = docs.generic_params.as_slice();
        let mut rows: Vec<Vec<LuaSyntaxId>> = Vec::new();
        let mut index = 0;
        for &len in &docs.return_overload_rows {
            let end = (index + len).min(docs.return_overloads.len());
            rows.push(
                docs.return_overloads[index..end]
                    .iter()
                    .map(|(_, syntax)| *syntax)
                    .collect(),
            );
            index = end;
        }
        let max_len = rows.iter().map(|row| row.len()).max().unwrap_or(0);
        let mut slots = Vec::with_capacity(max_len);
        for slot in 0..max_len {
            let mut shell = TypeShell::unknown();
            for row in &rows {
                if let Some(&type_syntax) = row.get(slot) {
                    shell.merge(&lower_doc_type(db, file, type_syntax, generics));
                } else {
                    shell.merge(&TypeShell::from_primitive(PrimitiveType::Nil));
                }
            }
            slots.push(shell);
        }
        if slots.iter().any(|slot| !slot.is_unknown()) {
            return slots;
        }
    }

    let tree = db.syntax_tree_of(file).expect("Failed to get syntax tree");
    let root = tree.get_red_root();
    let Some(node) = closure_syntax.to_node_from_root(&root) else {
        return Vec::new();
    };
    let Some(closure) = LuaClosureExpr::cast(node) else {
        return Vec::new();
    };
    let returns: Vec<_> = closure
        .descendants::<LuaReturnStat>()
        .filter(|ret| {
            ret.ancestors::<LuaClosureExpr>()
                .next()
                .is_some_and(|owner| owner.get_syntax_id() == closure_syntax)
        })
        .collect();
    let mut rows = TypeShell::unknown();
    for ret in returns {
        let exprs: Vec<_> = ret.get_expr_list().collect();
        let mut slots = Vec::with_capacity(exprs.len());
        for (index, expr) in exprs.iter().enumerate() {
            let shell = match &expr {
                LuaExpr::NameExpr(name) if name.get_name_text().as_deref() == Some("self") => {
                    method_self_return_shell(&facts, closure_syntax)
                }
                _ => None,
            }
            .unwrap_or_else(|| expr_type_of(db, file, config, expr.get_syntax_id()));
            let shell = if index + 1 < exprs.len() {
                shell.first_result()
            } else {
                shell
            };
            slots.push(shell);
        }
        let row = if slots.len() == 1 {
            slots.pop().expect("len checked")
        } else {
            TypeShell {
                candidates: vec![TypeCandidate::Multi(slots)],
            }
        };
        rows.merge(&row);
    }
    // When there is no explicit return annotation and the body cannot infer a type, keep member returns from class-field declarations.
    if rows.is_unknown() {
        if let Some(expected) = member_expected_returns(db, &facts, file, config, closure_syntax) {
            return expected;
        }
    }
    // Reaching the end returns no values. Keep this row through forwarded calls;
    // a single-value read then fills the missing result with nil.
    if !facts.is_meta && closure_can_fall_through(db, file, &closure) {
        rows.merge(&TypeShell {
            candidates: vec![TypeCandidate::Multi(Vec::new())],
        });
    }
    vec![rows]
}

pub(crate) fn closure_can_fall_through(
    db: &SemanticDatabase,
    file: FileId,
    closure: &LuaClosureExpr,
) -> bool {
    facts::closure_can_fall_through(closure, &|call| {
        let Some(LuaExpr::NameExpr(name)) = call.get_prefix_expr() else {
            return false;
        };
        let Some(SemanticId::Decl(key)) = resolve_name(db, file, name.get_position()) else {
            return false;
        };
        db.is_std_file(key.file_id)
            // A deferred call can observe a later global replacement.
            && global_decls_named_for_file(db, file, "error").iter().all(|decl| {
                matches!(decl, SemanticId::Decl(key) if db.workspace_id_of(key.file_id).is_none_or(|id| id.is_std()))
            })
    })
}

/// When a member implementation function (`function Test.e()`) has no `---@return`, use the return type
/// of the same-named `---@field e fun(): ...` as this implementation's signature return.
fn member_expected_returns(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    closure_syntax: LuaSyntaxId,
) -> Option<Vec<TypeShell>> {
    let member = facts
        .members
        .iter()
        .find(|member| member.value_syntax == Some(closure_syntax))?;
    for field in facts
        .members
        .iter()
        .filter(|field| field.key == member.key && field.owner != member.owner)
        .filter(|field| matches!(&field.owner, SemanticId::TypeDef(_)))
    {
        let shell = member_type(db, file, config, field.id.clone());
        for candidate in shell.candidates {
            if let TypeCandidate::Function(fun) = candidate {
                if fun.returns_multi.len() > 1 {
                    return Some(fun.returns_multi.clone());
                } else {
                    return Some(vec![fun.returns.clone()]);
                }
            }
        }
    }
    None
}

/// Self return type for `function T:method() return self end`:
/// first find the type definition associated with the method (`---@class T` comment's owner statement); fall back to the owner table identity if no type is found.
fn method_self_return_shell(facts: &FileFacts, closure_syntax: LuaSyntaxId) -> Option<TypeShell> {
    let member = facts
        .member_by_value_syntax(closure_syntax)
        .filter(|member| member.is_method)?;
    let type_def = match &member.owner {
        SemanticId::TypeDef(type_def) => {
            facts.type_def_by_id(&SemanticId::TypeDef(type_def.clone()))
        }
        SemanticId::Decl(owner_decl) => {
            let owner_decl = facts.decl_by_id(&SemanticId::Decl(owner_decl.clone()))?;
            facts.type_def_by_owner_syntax(owner_decl.owner_syntax?)
        }
        _ => None,
    };
    if let Some(def) = type_def {
        return Some(TypeShell::from_name(def.full_name.as_str()));
    }

    // No type definition: fall back to the owner declaration's initializer identity (usually a table literal).
    let owner_decl = match &member.owner {
        SemanticId::Decl(owner_decl) => facts.decl_by_id(&SemanticId::Decl(owner_decl.clone()))?,
        _ => return None,
    };
    let value_syntax = owner_decl.value_expr_syntax?;
    Some(TypeShell::from_table(TableId::from_range(
        facts.file_id,
        value_syntax.get_range(),
    )))
}

/// Function return type (merged view, compatible with old consumers). Doc annotations take priority; otherwise scan the function body's `return` statements.
/// Mutual recursion (`foo`->`bar`->`foo`) converges via semantic's native fixed point.
pub(crate) fn signature_return(
    db: &SemanticDatabase,
    file: FileId,
    config: &Emmyrc,
    closure_syntax: LuaSyntaxId,
) -> TypeShell {
    let mut shell = TypeShell::unknown();
    for slot in signature_returns(db, file, config, closure_syntax) {
        shell.merge(&slot);
    }
    shell
}

/// Type of the function's `param_index`-th parameter (`---@param` annotation + generic binding).
pub(crate) fn param_type(
    db: &SemanticDatabase,
    file: FileId,
    closure_syntax: LuaSyntaxId,
    param_index: usize,
) -> TypeShell {
    let facts = db.file_facts_of(file).expect("Failed to get file facts");
    let Some(sig) = facts.signature_by_closure(closure_syntax) else {
        return TypeShell::unknown();
    };
    let Some(docs) = &sig.docs else {
        return TypeShell::unknown();
    };
    let Some(param_name) = sig.param_names.get(param_index) else {
        return TypeShell::unknown();
    };
    let Some((_, type_syntax)) = docs.param_types.iter().find(|(name, _)| name == param_name)
    else {
        return TypeShell::unknown();
    };
    lower_doc_type(db, file, *type_syntax, &docs.generic_params)
}

/// Call target -> its function body (closure) `LuaSyntaxId`.
fn callee_closure_syntax(facts: &FileFacts, callee: LuaExpr) -> Option<LuaSyntaxId> {
    match callee {
        LuaExpr::NameExpr(name_expr) => {
            let name = name_expr.get_name_text()?;
            let offset = name_expr.get_position();
            let decl = facts.find_visible_decl_before_offset(&name, offset)?;
            decl.value_expr_syntax
        }
        LuaExpr::IndexExpr(index_expr) => {
            let member_use = facts.member_use(index_expr.get_syntax_id())?;
            let receiver = member_use.receiver.as_ref()?;
            let member = facts
                .members_of_receiver_key(receiver, &member_use.key)
                .next()
                .or_else(|| {
                    member_use.has_direct_owner().then_some(())?;
                    if let Some(key_expr) = member_use.key_expr {
                        return facts
                            .members_of_owner_computed_key(member_use.owner.as_ref()?, key_expr)
                            .next();
                    }
                    facts
                        .members_of_owner(member_use.owner.as_ref()?)
                        .find(|member| {
                            member.key == member_use.key
                                && !matches!(member.source, MemberSource::Runtime { .. })
                        })
                })?;
            member.value_syntax
        }
        LuaExpr::ClosureExpr(closure) => Some(closure.get_syntax_id()),
        _ => None,
    }
}

// ──────────────────────────────────────────────
// L3 semantics: module exports
// ──────────────────────────────────────────────

/// Value type exported by a module (type of `return M` / table literal, etc.).
pub(crate) fn module_export_type(
    db: &SemanticDatabase,
    file_id: FileId,
    config: &Emmyrc,
) -> TypeShell {
    let facts = db.file_facts_of(file_id).expect("Failed to get file facts");
    match &facts.module_export {
        // `return M`: declaration identity table (TableConst members reachable) + name identity (Named -> decl owner reachable).
        ModuleExport::Decl { decl, name } => {
            let mut shell = decl_type(db, file_id, config, decl.clone());
            // A declaration annotated with `---@class Foo` (including nested
            // names such as `Foo.Bar`) already has the canonical named type.
            // Merging the runtime variable name (`Bar`) would produce an
            // unrelated union member and make `require("mod")` appear as
            // `(Bar|{...})` instead of `Foo.Bar`.
            let declared_type_name = facts
                .decl_by_id(decl)
                .and_then(|decl| decl.owner_syntax)
                .and_then(|owner| facts.type_def_by_owner_syntax(owner))
                .filter(|def| matches!(def.kind, TypeDefKind::Class | TypeDefKind::Enum))
                .map(|def| def.full_name.clone());
            if let Some(type_name) = declared_type_name {
                shell = TypeShell::from_name(type_name.as_str());
            } else {
                shell.merge(&TypeShell::from_name(name.as_str()));
            }
            shell
        }
        ModuleExport::Global { name } => {
            // For global exports, resolve by workspace declaration identity first, then fall back to the name.
            let decl = global_decl_by_name(db, SmolStr::new(name.as_str()));
            if let Some(decl) = decl {
                let SemanticId::Decl(decl_key) = &decl else {
                    return TypeShell::from_name(name.as_str());
                };

                let shell = decl_type(db, decl_key.file_id, config, decl);
                if !shell.is_unknown() {
                    return shell;
                }
            }
            TypeShell::from_name(name.as_str())
        }
        ModuleExport::Expr { value_syntax } => {
            let tree = db
                .syntax_tree_of(file_id)
                .expect("Failed to get syntax tree");
            let Some(expr) = find_expr_by_syntax_id(&tree, value_syntax) else {
                return TypeShell::unknown();
            };
            expr_type(db, &facts, file_id, config, expr)
        }
        ModuleExport::None => TypeShell::unknown(),
    }
}

// ──────────────────────────────────────────────
// Expression types
// ──────────────────────────────────────────────

/// Locate an expression in the syntax tree by `LuaSyntaxId` (kind+range, unique).
pub(crate) fn find_expr_by_syntax_id(
    tree: &LuaSyntaxTree,
    syntax_id: &LuaSyntaxId,
) -> Option<LuaExpr> {
    let root = tree.get_red_root();
    let node = syntax_id.to_node_from_root(&root)?;
    LuaExpr::cast(node)
}

// TODO: remove future
thread_local! {
    static EXPR_TYPE_IN_PROGRESS: RefCell<Vec<(FileId, LuaSyntaxId)>> =
        const { RefCell::new(Vec::new()) };
}

struct ExprTypeGuard {
    key: (FileId, LuaSyntaxId),
}

impl ExprTypeGuard {
    fn enter(key: (FileId, LuaSyntaxId)) -> Self {
        EXPR_TYPE_IN_PROGRESS.with(|stack| stack.borrow_mut().push(key.clone()));
        Self { key }
    }
}
// TODO: remove future
thread_local! {
    static ITER_SLOT_IN_PROGRESS: RefCell<Vec<(FileId, SemanticId)>> =
        const { RefCell::new(Vec::new()) };
}

struct IterSlotGuard {
    key: (FileId, SemanticId),
}

impl IterSlotGuard {
    fn enter(key: (FileId, SemanticId)) -> Self {
        ITER_SLOT_IN_PROGRESS.with(|stack| stack.borrow_mut().push(key.clone()));
        Self { key }
    }
}

impl Drop for IterSlotGuard {
    fn drop(&mut self) {
        ITER_SLOT_IN_PROGRESS.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(pos) = stack.iter().rposition(|key| key == &self.key) {
                stack.remove(pos);
            }
        });
    }
}

impl Drop for ExprTypeGuard {
    fn drop(&mut self) {
        EXPR_TYPE_IN_PROGRESS.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(pos) = stack.iter().rposition(|key| key == &self.key) {
                stack.remove(pos);
            }
        });
    }
}

/// Type of an expression (by syntax position, node-keyed). Entry point for the semantic/infer layer.
///
/// Semantic's tracked memo/cycle handling is replaced by a per-thread in-progress guard:
/// re-entering the same expression while it is still being inferred returns `Unknown`,
/// which matches the previous Semantic `cycle_initial` behavior.
pub(crate) fn expr_type_of(
    db: &SemanticDatabase,
    file_id: FileId,
    config: &Emmyrc,
    expr_syntax: LuaSyntaxId,
) -> TypeShell {
    let key = (file_id, expr_syntax);
    if EXPR_TYPE_IN_PROGRESS.with(|stack| stack.borrow().contains(&key)) {
        return TypeShell::unknown();
    }
    let _guard = ExprTypeGuard::enter(key);
    let facts = db.file_facts_of(file_id).expect("Failed to get file facts");
    let tree = db
        .syntax_tree_of(file_id)
        .expect("Failed to get syntax tree");
    let Some(expr) = find_expr_by_syntax_id(&tree, &expr_syntax) else {
        return TypeShell::unknown();
    };
    expr_type(db, &facts, file_id, config, expr)
}

fn expr_type(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    expr: LuaExpr,
) -> TypeShell {
    // Deep member/call chains (1500+ levels) use an explicit task stack: avoids exhausting the native stack by recursive prefix evaluation.
    if let Some(shell) = expr_type_chain(db, facts, file, config, expr.clone()) {
        return shell;
    }
    expr_type_node(db, facts, file, config, expr)
}

#[derive(Clone)]
enum ChainFrame {
    Call(LuaCallExpr, LuaExpr),
    Index(LuaIndexExpr),
    Paren,
}

fn expr_type_chain(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    expr: LuaExpr,
) -> Option<TypeShell> {
    let mut current = expr;
    let mut frames: Vec<ChainFrame> = Vec::new();
    loop {
        match current {
            LuaExpr::CallExpr(call) => {
                let prefix = call.get_prefix_expr()?;
                frames.push(ChainFrame::Call(call, prefix.clone()));
                current = prefix;
            }
            LuaExpr::IndexExpr(index) => {
                let prefix = index.get_prefix_expr()?;
                frames.push(ChainFrame::Index(index));
                current = prefix;
            }
            LuaExpr::ParenExpr(paren) => {
                let inner = paren.get_expr()?;
                frames.push(ChainFrame::Paren);
                current = inner;
            }
            _ => break,
        }
    }
    let mut shell = expr_type_node(db, facts, file, config, current);
    for frame in frames.iter().rev() {
        match frame {
            ChainFrame::Call(call, prefix) => {
                shell =
                    expr_type_call(db, facts, file, config, call.clone(), prefix.clone(), shell);
            }
            ChainFrame::Index(index) => {
                shell = expr_type_index(db, facts, file, config, index.clone(), shell);
            }
            ChainFrame::Paren => shell = shell.first_result(),
        }
    }
    Some(shell)
}

fn expr_type_node(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    expr: LuaExpr,
) -> TypeShell {
    match expr {
        LuaExpr::LiteralExpr(literal)
            if matches!(literal.get_literal(), Some(LuaLiteralToken::Dots(_))) =>
        {
            let shell = resolve_name(db, file, literal.get_position())
                .map(|decl| decl_type(db, file, config, decl))
                .unwrap_or_else(TypeShell::unknown);
            if matches!(shell.candidates.as_slice(), [TypeCandidate::Variadic(_)]) {
                shell
            } else {
                TypeShell::from_repeat(shell)
            }
        }
        LuaExpr::LiteralExpr(literal) => literal_type(&literal),
        LuaExpr::TableExpr(table) => {
            TypeShell::from_table(TableId::from_range(file, table.get_range()))
        }
        LuaExpr::ClosureExpr(_) => TypeShell::from_primitive(PrimitiveType::Function),
        LuaExpr::NameExpr(name_expr) => {
            let Some(name) = name_expr.get_name_text() else {
                return TypeShell::unknown();
            };
            if name == "nil" {
                return TypeShell::from_primitive(PrimitiveType::Nil);
            }

            let offset = name_expr.get_position();
            if let Some(decl) = facts.find_visible_decl_before_offset(&name, offset) {
                return decl_type(db, file, config, decl.id.clone());
            }
            // Cross-file global fallback: global variable -> global type name.
            let global_name = SmolStr::new(name.as_str());
            if let Some(decl) = global_decl_by_name(db, global_name.clone()) {
                if let SemanticId::Decl(key) = &decl {
                    let shell = decl_type(db, key.file_id, config, decl);
                    if !shell.is_unknown() {
                        return shell;
                    }
                }
            }
            if let Some(type_def) = global_type_by_name(db, global_name) {
                if let SemanticId::TypeDef(key) = &type_def {
                    return TypeShell::from_name(key.full_name.as_str());
                }
            }
            TypeShell::unknown()
        }
        LuaExpr::IndexExpr(index_expr) => {
            let Some(prefix) = index_expr.get_prefix_expr() else {
                return TypeShell::unknown();
            };
            let prefix_shell = expr_type(db, facts, file, config, prefix);
            expr_type_index(db, facts, file, config, index_expr, prefix_shell)
        }
        LuaExpr::CallExpr(call_expr) => {
            let Some(prefix) = call_expr.get_prefix_expr() else {
                return TypeShell::unknown();
            };
            let prefix_shell = expr_type(db, facts, file, config, prefix.clone());
            expr_type_call(db, facts, file, config, call_expr, prefix, prefix_shell)
        }
        LuaExpr::BinaryExpr(binary) => {
            let op = binary.get_op_token().map(|token| token.get_op());
            match op {
                Some(BinaryOperator::OpOr) | Some(BinaryOperator::OpAnd) => {
                    if let Some((left, right)) = binary.get_exprs() {
                        let mut shell = expr_type(db, facts, file, config, left).first_result();
                        if op == Some(BinaryOperator::OpOr) {
                            // or 的左侧只保留真值, 右侧继续参与固定点合并.
                            shell.candidates.retain_mut(|candidate| match candidate {
                                TypeCandidate::Primitive(PrimitiveType::Nil)
                                | TypeCandidate::Literal(
                                    LiteralShell::Nil | LiteralShell::Boolean(false),
                                ) => false,
                                TypeCandidate::Primitive(PrimitiveType::Boolean) => {
                                    *candidate =
                                        TypeCandidate::Literal(LiteralShell::Boolean(true));
                                    true
                                }
                                _ => true,
                            });
                        }
                        shell.merge(&expr_type(db, facts, file, config, right).first_result());
                        return shell;
                    }
                    TypeShell::unknown()
                }
                Some(BinaryOperator::OpConcat) => TypeShell::from_primitive(PrimitiveType::String),
                Some(
                    BinaryOperator::OpLt
                    | BinaryOperator::OpLe
                    | BinaryOperator::OpGt
                    | BinaryOperator::OpGe
                    | BinaryOperator::OpEq
                    | BinaryOperator::OpNe,
                ) => TypeShell::from_primitive(PrimitiveType::Boolean),
                Some(
                    BinaryOperator::OpAdd
                    | BinaryOperator::OpSub
                    | BinaryOperator::OpMul
                    | BinaryOperator::OpIDiv
                    | BinaryOperator::OpMod
                    | BinaryOperator::OpDiv,
                ) => expr_type_arithmetic(db, facts, file, config, LuaExpr::BinaryExpr(binary)),
                Some(BinaryOperator::OpPow) => TypeShell::from_primitive(PrimitiveType::Number),
                _ => TypeShell::unknown(),
            }
        }
        LuaExpr::UnaryExpr(unary) => {
            let op = unary.get_op_token().map(|token| token.get_op());
            if op == Some(UnaryOperator::OpNot) {
                TypeShell::from_primitive(PrimitiveType::Boolean)
            } else if op == Some(UnaryOperator::OpUnm) {
                expr_type_arithmetic(db, facts, file, config, LuaExpr::UnaryExpr(unary))
            } else {
                unary
                    .get_expr()
                    .map(|expr| expr_type(db, facts, file, config, expr).first_result())
                    .unwrap_or_else(TypeShell::unknown)
            }
        }
        LuaExpr::ParenExpr(paren) => paren
            .get_expr()
            .map(|expr| expr_type(db, facts, file, config, expr).first_result())
            .unwrap_or_else(TypeShell::unknown),
        _ => TypeShell::unknown(),
    }
}

/// Evaluate numeric categories and checked constants in one source-bounded walk.
/// Keeping both on the same task stack avoids native recursion and repeated subtree scans.
fn expr_type_arithmetic(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    expr: LuaExpr,
) -> TypeShell {
    enum Task {
        Expr(LuaExpr),
        Binary(BinaryOperator),
        Negate,
    }
    let mut tasks = vec![Task::Expr(expr)];
    let mut values: Vec<(TypeShell, Option<i64>)> = Vec::new();
    while let Some(task) = tasks.pop() {
        match task {
            Task::Expr(LuaExpr::ParenExpr(paren)) => {
                let Some(expr) = paren.get_expr() else {
                    return TypeShell::unknown();
                };
                tasks.push(Task::Expr(expr));
            }
            Task::Expr(LuaExpr::UnaryExpr(unary))
                if unary
                    .get_op_token()
                    .is_some_and(|op| op.get_op() == UnaryOperator::OpUnm) =>
            {
                let Some(expr) = unary.get_expr() else {
                    return TypeShell::unknown();
                };
                tasks.push(Task::Negate);
                tasks.push(Task::Expr(expr));
            }
            Task::Expr(LuaExpr::BinaryExpr(binary))
                if binary.get_op_token().is_some_and(|op| {
                    matches!(
                        op.get_op(),
                        BinaryOperator::OpAdd
                            | BinaryOperator::OpSub
                            | BinaryOperator::OpMul
                            | BinaryOperator::OpDiv
                            | BinaryOperator::OpIDiv
                            | BinaryOperator::OpMod
                    )
                }) =>
            {
                let Some((left, right)) = binary.get_exprs() else {
                    return TypeShell::unknown();
                };
                tasks.push(Task::Binary(
                    binary.get_op_token().expect("guard checked").get_op(),
                ));
                tasks.push(Task::Expr(right));
                tasks.push(Task::Expr(left));
            }
            Task::Expr(expr) => {
                let constant = match &expr {
                    LuaExpr::LiteralExpr(literal) => match literal.get_literal() {
                        Some(LuaLiteralToken::Number(number)) => match number.get_number_value() {
                            emmylua_parser::NumberResult::Int(value) => Some(value),
                            emmylua_parser::NumberResult::Uint(value) => Some(value as i64),
                            _ => None,
                        },
                        _ => None,
                    },
                    _ => None,
                };
                values.push((
                    expr_type(db, facts, file, config, expr).first_result(),
                    constant,
                ));
            }
            Task::Binary(op) => {
                let (right, right_constant) = values.pop().expect("right operand evaluated");
                let (left, left_constant) = values.pop().expect("left operand evaluated");
                let constants = left_constant.zip(right_constant);
                let constant =
                    constants.and_then(|(left, right)| checked_integer_arithmetic(op, left, right));
                let integer = |candidate: &TypeCandidate| {
                    matches!(
                        candidate,
                        TypeCandidate::Primitive(PrimitiveType::Integer)
                            | TypeCandidate::Literal(LiteralShell::Integer(_))
                    )
                };
                let mut shell = TypeShell::unknown();
                if op == BinaryOperator::OpDiv {
                    shell = TypeShell::from_primitive(if constant.is_some() {
                        PrimitiveType::Integer
                    } else {
                        PrimitiveType::Number
                    });
                } else if matches!(
                    op,
                    BinaryOperator::OpAdd | BinaryOperator::OpSub | BinaryOperator::OpMul
                ) && constants.is_some()
                    && constant.is_none()
                {
                    shell = TypeShell::from_primitive(PrimitiveType::Number);
                } else if !left.is_unknown() && !right.is_unknown() {
                    // Map operand pairs so growing candidate sets remain monotone.
                    if left.candidates.iter().any(integer) && right.candidates.iter().any(integer) {
                        shell.merge(&TypeShell::from_primitive(PrimitiveType::Integer));
                    }
                    if left.candidates.iter().any(|ty| !integer(ty))
                        || right.candidates.iter().any(|ty| !integer(ty))
                    {
                        shell.merge(&TypeShell::from_primitive(PrimitiveType::Number));
                    }
                }
                values.push((shell, constant));
            }
            Task::Negate => {
                let (shell, constant) = values.pop().expect("operand evaluated");
                let negated = constant.and_then(i64::checked_neg);
                if constant.is_some() && negated.is_none() {
                    values.push((TypeShell::from_primitive(PrimitiveType::Number), None));
                    continue;
                }
                let mut result = TypeShell::unknown();
                for candidate in shell.candidates {
                    let candidate = match candidate {
                        TypeCandidate::Literal(LiteralShell::Float(bits)) => {
                            TypeCandidate::Literal(LiteralShell::Float(
                                (-f64::from_bits(bits)).to_bits(),
                            ))
                        }
                        TypeCandidate::Literal(LiteralShell::Integer(value)) => {
                            match value.checked_neg() {
                                Some(value) => TypeCandidate::Literal(LiteralShell::Integer(value)),
                                None => TypeCandidate::Primitive(PrimitiveType::Number),
                            }
                        }
                        candidate => candidate,
                    };
                    result.merge(&TypeShell {
                        candidates: vec![candidate],
                    });
                }
                values.push((result, negated));
            }
        }
    }
    values
        .pop()
        .map(|(shell, _)| shell)
        .unwrap_or_else(TypeShell::unknown)
}

fn expr_type_index(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    index_expr: LuaIndexExpr,
    prefix_shell: TypeShell,
) -> TypeShell {
    let Some(member_use) = facts.member_use(index_expr.get_syntax_id()) else {
        return TypeShell::unknown();
    };
    if let Some(member_id) = resolve_member_id(db, facts, member_use)
        && let SemanticId::Member(location) = &member_id
    {
        return member_type(db, location.file_id, config, member_id);
    }
    let name = member_use.key.to_path();
    // 3. If the prefix type is a named class/export name -> cross-file owner members (@field + runtime), then inherited @fields.
    for candidate in &prefix_shell.candidates {
        // Generic instantiation `Box<number>`: member types contain `Generic(T)`, substitute with actual args.
        if let TypeCandidate::GenericInstance(ins) = candidate {
            if let Some(def) = resolve_type_def(db, file, SmolStr::new(ins.name.as_str())) {
                if let Some(shell) = member_type_via_owner(db, config, &def.id, &name) {
                    let substituted = substitute_generics(&shell, &def.generic_params, &ins.args);
                    if !substituted.is_unknown() {
                        return substituted;
                    }
                }
            }
        }
        // Anonymous table literal: members are collected under a synthetic owner; look them up by that owner.
        if let TypeCandidate::Table(table_id) = candidate {
            let owner = SemanticId::member(
                FileId::new(table_id.file_id),
                TextRange::new(TextSize::from(table_id.start), TextSize::from(table_id.end)),
            );
            if let Some(shell) = member_type_via_owner(db, config, &owner, &name) {
                return shell;
            }
        }
        if let TypeCandidate::Named(type_name) = candidate {
            // Cross-file: runtime members under Name(type_name) key + resolved @fields.
            // Direct class-table writes (`Foo.extra`) can see dot assignments;
            // instance access through a named type (`other.extra`) only inherits `:` methods,
            // not arbitrary members from the global class table as instance fields.
            let prefix_is_class_table = index_expr.get_prefix_expr().is_some_and(|prefix| {
                matches!(
                    &prefix,
                    LuaExpr::NameExpr(name)
                        if name.get_name_text().as_deref() == Some(type_name.as_str())
                )
            });
            let named_owner = SemanticId::name(type_name.clone());
            let is_class_instance = resolve_type_def(db, file, type_name.clone())
                .is_some_and(|def| def.kind == TypeDefKind::Class);
            if prefix_is_class_table || !is_class_instance {
                if let Some(shell) = member_type_via_owner(db, config, &named_owner, &name) {
                    return shell;
                }
            } else if let Some(shell) =
                member_type_via_owner_method(db, config, &named_owner, &name)
            {
                return shell;
            }
            // Inherited @fields (in-file class definitions).
            let def = facts
                .type_def_by_name(type_name.as_str())
                .or_else(|| facts.type_def_by_full_name(type_name.as_str()));
            if let Some(def) = def {
                let mut visited = Vec::new();
                if let Some(shell) =
                    type_member(db, facts, file, config, def.id.clone(), &name, &mut visited)
                {
                    return shell;
                }
            }
        }
    }
    TypeShell::unknown()
}

fn expr_type_call(
    db: &SemanticDatabase,
    facts: &FileFacts,
    file: FileId,
    config: &Emmyrc,
    call_expr: LuaCallExpr,
    prefix: LuaExpr,
    prefix_shell: TypeShell,
) -> TypeShell {
    // require special case: module name -> module file -> module export type.
    if call_expr.is_require()
        && let Some(module_name) = require_module_name(&call_expr)
        && let Some(module_file_id) = module_file_from(db, config, SmolStr::new(&module_name), file)
    {
        let shell = module_export_type(db, module_file_id, config);
        if !shell.is_unknown() {
            return shell;
        }
    }
    match callee_closure_syntax(facts, prefix) {
        Some(closure_syntax) => {
            let mut slots = signature_returns(db, file, config, closure_syntax);
            if slots.is_empty() {
                TypeShell::unknown()
            } else if slots.len() == 1 {
                slots.pop().expect("len checked")
            } else {
                TypeShell {
                    candidates: vec![TypeCandidate::Multi(slots)],
                }
            }
        }
        None => {
            // Function-value call: if callee type is fun(...), take its return type (including generic substitution).
            for candidate in &prefix_shell.candidates {
                if let TypeCandidate::Function(fun) = candidate {
                    return if fun.returns_multi.len() > 1 {
                        TypeShell {
                            candidates: vec![TypeCandidate::Multi(fun.returns_multi.clone())],
                        }
                    } else {
                        fun.returns.clone()
                    };
                }
            }
            TypeShell::unknown()
        }
    }
}

/// Phase 2 member type: union of members by owner key + resolved concrete id key (cross-file).
/// Each member's type is resolved in its declaring file (`member_type` keyed by file input, so invalidation is file-precise).
fn member_type_via_owner(
    db: &SemanticDatabase,
    config: &Emmyrc,
    owner: &SemanticId,
    name: &str,
) -> Option<TypeShell> {
    // Union of dual identities: same-name type (@field) + runtime value (member declaration).
    for owner in resolve_owner_set(db, owner.clone()) {
        for member in members_of_owner(db, owner).iter().cloned() {
            if member.name != name {
                continue;
            }
            let shell = member_type(db, member.file_id, config, member.id);
            if !shell.is_unknown() {
                return Some(shell);
            }
        }
    }
    None
}

/// Same as `member_type_via_owner`, but only accepts `:` method members.
/// Instance access inherits methods from the class table, not arbitrary dot-assignments on it.
fn member_type_via_owner_method(
    db: &SemanticDatabase,
    config: &Emmyrc,
    owner: &SemanticId,
    name: &str,
) -> Option<TypeShell> {
    for resolved in resolve_owner_set(db, owner.clone()) {
        for member in members_of_owner(db, resolved).iter().cloned() {
            if member.name != name {
                continue;
            }
            let member_facts = db.file_facts_of(member.file_id)?;
            let Some(member_def) = member_facts.member_by_id(&member.id) else {
                continue;
            };
            if !member_def.is_method {
                continue;
            }
            let shell = member_type(db, member.file_id, config, member.id);
            if !shell.is_unknown() {
                return Some(shell);
            }
        }
    }
    None
}

/// Generic substitution: replace `Generic(param)` candidates in a shell with argument types (recursing into function types).
fn substitute_generics(
    shell: &TypeShell,
    params: &[DocGenericParam],
    args: &[TypeShell],
) -> TypeShell {
    let mut out = TypeShell::unknown();
    for candidate in &shell.candidates {
        match candidate {
            TypeCandidate::Generic(gname) => {
                let index = params.iter().position(|p| &p.name == gname);
                if let Some(index) = index
                    && let Some(arg) = args.get(index)
                {
                    out.merge(arg);
                } else {
                    out.merge(&TypeShell {
                        candidates: vec![candidate.clone()],
                    });
                }
            }
            TypeCandidate::Array(base) => {
                out.merge(&TypeShell::from_array(substitute_generics(
                    base, params, args,
                )));
            }
            TypeCandidate::Variadic(base) => {
                out.merge(&TypeShell::from_variadic(substitute_generics(
                    base, params, args,
                )));
            }
            TypeCandidate::Repeat(base) => {
                out.merge(&TypeShell::from_repeat(substitute_generics(
                    base, params, args,
                )));
            }
            TypeCandidate::Multi(slots) => {
                out.merge(&TypeShell {
                    candidates: vec![TypeCandidate::Multi(
                        slots
                            .iter()
                            .map(|slot| substitute_generics(slot, params, args))
                            .collect(),
                    )],
                });
            }
            TypeCandidate::Tuple(types) => {
                out.merge(&TypeShell::from_tuple(
                    types
                        .iter()
                        .map(|ty| substitute_generics(ty, params, args))
                        .collect(),
                ));
            }
            TypeCandidate::Function(fun) => {
                let new_params = fun
                    .params
                    .iter()
                    .map(|p| substitute_generics(p, params, args))
                    .collect();
                let new_returns = substitute_generics(&fun.returns, params, args);
                let new_returns_multi = fun
                    .returns_multi
                    .iter()
                    .map(|r| substitute_generics(r, params, args))
                    .collect();
                out.merge(&TypeShell::from_function(
                    new_params,
                    fun.param_names.clone(),
                    new_returns,
                    new_returns_multi,
                    fun.generic_params.clone(),
                    fun.async_state,
                    fun.is_colon_define,
                    fun.is_variadic,
                ));
            }
            _ => out.merge(&TypeShell {
                candidates: vec![candidate.clone()],
            }),
        }
    }
    out
}

fn literal_type(literal: &LuaLiteralExpr) -> TypeShell {
    match literal.get_literal() {
        Some(LuaLiteralToken::String(_)) => TypeShell::from_primitive(PrimitiveType::String),
        Some(LuaLiteralToken::Number(number)) => match number.get_number_value() {
            emmylua_parser::NumberResult::Int(_) | emmylua_parser::NumberResult::Uint(_) => {
                TypeShell::from_primitive(PrimitiveType::Integer)
            }
            emmylua_parser::NumberResult::Float(f) => {
                TypeShell::from_literal(LiteralShell::Float(f.to_bits()))
            }
            emmylua_parser::NumberResult::Number => {
                TypeShell::from_primitive(PrimitiveType::Number)
            }
        },
        Some(LuaLiteralToken::Bool(_)) => TypeShell::from_primitive(PrimitiveType::Boolean),
        Some(LuaLiteralToken::Nil(_)) => TypeShell::from_primitive(PrimitiveType::Nil),
        Some(LuaLiteralToken::Dots(_)) => TypeShell::unknown(),
        _ => TypeShell::unknown(),
    }
}

/// Module name for a `require` call (the first argument must be a string literal; dynamic arguments are left to the infer layer).
fn require_module_name(call_expr: &LuaCallExpr) -> Option<String> {
    let arg_list = call_expr.get_args_list()?;
    let first = arg_list.get_args().next()?;
    match first {
        LuaExpr::LiteralExpr(literal) => match literal.get_literal()? {
            LuaLiteralToken::String(token) => Some(token.get_value()),
            _ => None,
        },
        _ => None,
    }
}
