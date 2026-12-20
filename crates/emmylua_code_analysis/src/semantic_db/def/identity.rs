//! Canonical cross-file owner / export identities.
//!
//! `SemanticId` identifies a concrete declaration site and is intentionally
//! file-local for `Decl` / `Member`. Workspace indexes, however, need stable
//! identities that survive a declaration moving inside its file:
//!
//! - a global name is always `OwnerId::Global("M")`;
//! - a named type is always `OwnerId::Type(scope, full_name)`;
//! - a module export is always `OwnerId::Module(file_id)`;
//! - a local table / declaration stays file-local, but keeps a stable
//!   `(file_id, range)` pair.
//!
//! `ExportKey` is the canonical map key for a single file contribution. It is
//! the unit the incremental workspace-index layer will add/remove/replace in
//! later phases.

use rowan::TextRange;
use smol_str::SmolStr;

use crate::FileId;

use super::{LuaMemberKey, MemberPathKey, SemanticId, TypeScope};

/// Canonical owner of members / runtime values.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OwnerId {
    /// Named type: `(scope, full_name)`; `full_name` already includes `@namespace`.
    Type(TypeScope, SmolStr),
    /// Global runtime name (`M`, `a.b`).
    Global(SmolStr),
    /// Module export identity (one per file's top-level `return`).
    Module(FileId),
    /// File-local declaration identity (`local M = {}`).
    Local(FileId, TextRange),
    /// Anonymous / nested table identity (`(file_id, table-range)`).
    Table(FileId, TextRange),
    /// Transitional escape hatch for identities that are not yet canonicalized
    /// (currently `SemanticId::Signature`). Remove once all owner kinds have a
    /// canonical variant.
    Concrete(SemanticId),
}

/// Canonical key for one contribution entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExportKey {
    Type(TypeScope, SmolStr),
    Global(SmolStr),
    RuntimeValue(SmolStr, SemanticId),
    Member(OwnerId, LuaMemberKey),
    RuntimeMember(MemberPathKey),
    Module(FileId),
}
/// Identity-level dependency key (P7).
///
/// A file's references register the canonical keys they read; workspace writes
/// publish the canonical keys they changed. Invalidation is the intersection of
/// the two, not a string-name scan.
///
/// Ordinary same-path content edits publish the **entire** old and new export
/// key sets via `publish_export_keys` (an over-approximation), then refresh
/// only consumer files found in the dependency index. Same-identity payload
/// changes therefore invalidate consumers without relying on an incomplete
/// delta surface. Structural changes (file add/remove, path/workspace/module
/// identity changes) still take the conservative full rebuild path.
///
/// Key contract:
///
/// | Key | Published by | Consumed by | Example change | Regression coverage |
/// |---|---|---|---|---|
/// | `Global(name)` | `publish_export_keys`: global/runtime exports | `build_file_references`: name-use resolution | add `Foo = {}` after `---@class Foo` | `class_then_runtime_global_refreshes_consumer_references` |
/// | `Type(scope, full_name)` | `publish_export_keys`: type definitions | `build_file_references`: resolved type owners | change `---@class Foo` fields/base | `field_type_change_refreshes_chained_member_references` |
/// | `RuntimeValue(name)` | `publish_export_keys`: type/runtime exports | `build_file_references`: `@class` implementation owners | add/remove `local M = {}` for `@class M` | `namespace_class_runtime_value_uses_canonical_name_consistently` |
/// | `Member(owner, key)` | `publish_export_keys`: member exports | `build_file_references`: member-owner uses | add/remove `function M.f()` | `base_class_change_refreshes_inherited_member_references` |
/// | `RuntimeMember(path)` | `publish_export_keys`: member path exports | `build_file_references`: runtime member path uses | rename a dotted runtime member | `random_incremental_operations_match_a_fresh_database` |
/// | `Module(file_id)` | `publish_export_keys`: module owner | `build_file_references`: module owner resolution | change top-level `return M` | `version_conditions_and_overload_order_changes_refresh_dependents` |
/// | `ModuleName(name)` | recorded by require literals; module entry changes currently use the full rebuild path | `build_file_references`: require-literal names | rename `lib.lua` to `pkg/lib.lua` | `random_incremental_operations_match_a_fresh_database` |
/// | `TypeName(name)` | `publish_export_keys`: type names (full and bare) | `build_file_references`: unresolved name/type owner uses | introduce a previously missing type name | `namespace_change_refreshes_unqualified_consumer_references` |
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DependencyKey {
    Global(SmolStr),
    Type(TypeScope, SmolStr),
    /// Runtime value implementing a named type (`local M = {}` for `@class M`).
    RuntimeValue(SmolStr),
    Member(OwnerId, LuaMemberKey),
    RuntimeMember(MemberPathKey),
    Module(FileId),
    /// Module name referenced by a require literal.
    ///
    /// Unlike Module(FileId), this is a negative dependency: it is recorded
    /// even when the module cannot be resolved yet, so adding, removing or
    /// renaming the module file can refresh the consumer require aliases and
    /// reference index through the normal changed-key intersection.
    ModuleName(SmolStr),
    /// Bare or qualified type name referenced before the type exists.
    ///
    /// This is a negative dependency recorded by unresolved name and member
    /// owner uses. Adding, renaming or removing a matching type publishes it,
    /// so the reference index can re-resolve without editing the consumer.
    TypeName(SmolStr),
}

/// Canonical dependency set of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDependencies {
    pub keys: hashbrown::HashSet<DependencyKey>,
}

impl FileDependencies {
    pub fn insert(&mut self, key: DependencyKey) {
        self.keys.insert(key);
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &DependencyKey> {
        self.keys.iter()
    }
}

/// Canonical keys changed by a file write (export surface delta).
pub type ChangedKeys = hashbrown::HashSet<DependencyKey>;
