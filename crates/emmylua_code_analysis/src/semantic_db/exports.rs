//! # FileExportContribution — cross-file export facts layer
//!
//! Corresponds to rust-analyzer's DefMap/public surface above ItemTree:
//! - Only collects this file's own fact identities; declarations/member types are not computed here
//!   (type queries execute lazily by SemanticId, avoiding the cycle
//!   file_exports → decl_type → resolve_type_def → workspace_type_index);
//! - Workspace indexes merge only this layer, without visiting FileFacts per file.
//!
//! A contribution carries canonical `OwnerId` / `ExportKey` identities plus the
//! member data the incremental workspace-index layer needs (`value_syntax`,
//! `is_method`, `visibility`, source `order`). Overloads are never merged here:
//! every declaration stays a separate `MemberExport`.

use emmylua_parser::{
    LuaAstNode, LuaCallExpr, LuaExpr, LuaLiteralToken, LuaSingleArgExpr, LuaSyntaxId,
    LuaSyntaxNode, VisibilityKind,
};

use hashbrown::HashMap;
use smol_str::SmolStr;

use crate::semantic_db::def::{
    DeclKind, ExportKey, LuaMemberKey, MemberPathKey, ModuleExport, OwnerId, SemanticId, TypeDef,
    TypeScope,
};
use crate::{Emmyrc, FileId};

use super::SemanticDatabase;
use super::facts::FileFacts;
use super::query::{self};

/// Export contribution visible from a single file.
///
/// This is the unit the incremental workspace-index layer adds/removes when a
/// file is written. It is intentionally immutable once built and shared through
/// `Arc<FileExportContribution>` in `FileCache`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileExportContribution {
    pub file_id: FileId,
    /// Types defined in this file (including private ones; shard index uses scope).
    pub types: Vec<TypeDef>,
    /// Global declaration identities: `name → decl_id`.
    pub globals: Vec<GlobalExport>,
    /// Runtime value identities: `(bare type name, same-name declaration id)` (`local M = {}` implements `@class M`).
    pub runtime_values: Vec<(SmolStr, SemanticId)>,
    /// Member identities: `owner + key → member_id`, in source order.
    pub members: Vec<MemberExport>,
    /// Module export (top-level `return M`).
    pub module: Option<ModuleExport>,
    /// Local `require` aliases (`local M = require("mod")`, `local N = M`).
    ///
    /// The alias target is what makes `function M.extra() end` in another file
    /// attach its member contribution to `OwnerId::Module(mod_file)` instead of
    /// a consumer-local owner.
    pub aliases: Vec<RequireAliasContribution>,
}

/// One local declaration bound to a required module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireAliasContribution {
    pub file_id: FileId,
    /// Alias declaration (`local M` / `local N = M`).
    pub decl: SemanticId,
    /// Required module file.
    pub module_file: FileId,
}

impl RequireAliasContribution {
    pub fn owner_id(&self) -> OwnerId {
        OwnerId::Module(self.module_file)
    }
}

/// Backwards-compatible public alias. New code should prefer `FileExportContribution`.
pub type FileExports = FileExportContribution;

impl Default for FileExportContribution {
    fn default() -> Self {
        Self {
            file_id: FileId::VIRTUAL,
            types: Vec::new(),
            globals: Vec::new(),
            runtime_values: Vec::new(),
            members: Vec::new(),
            module: None,
            aliases: Vec::new(),
        }
    }
}

impl FileExportContribution {
    /// Canonical module-export owner for this file, if it has a top-level return.
    pub fn module_owner(&self) -> Option<OwnerId> {
        self.module.as_ref().map(|_| OwnerId::Module(self.file_id))
    }

    /// Surface equality used by the incremental update path.
    ///
    /// `value_syntax` is intentionally ignored for member entries: changing the
    /// initializer text (e.g. `M.x = 1` -> `M.x = 100`) does not change the
    /// workspace-index contribution identity. Type/global/module facts still use
    /// full equality because their payload is consumed by workspace indexes.
    pub fn surface_eq(&self, other: &Self) -> bool {
        self.file_id == other.file_id
            && self.types == other.types
            && self.globals == other.globals
            && self.runtime_values == other.runtime_values
            && self.module == other.module
            && self.aliases == other.aliases
            && self.members.len() == other.members.len()
            && self
                .members
                .iter()
                .zip(other.members.iter())
                .all(|(left, right)| left.surface_eq(right))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalExport {
    pub file_id: FileId,
    pub name: SmolStr,
    pub decl: SemanticId,
}

impl GlobalExport {
    pub fn export_key(&self) -> ExportKey {
        ExportKey::Global(self.name.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberExport {
    pub file_id: FileId,
    /// Raw owner identity as stored in `FileFacts` (kept while queries still use it).
    pub owner: SemanticId,
    /// Canonical owner identity used by the incremental workspace-index layer.
    pub owner_id: OwnerId,
    pub key: LuaMemberKey,
    /// 运行时成员的完整路径键, 与静态 owner 关联分别保存.
    pub path_key: Option<MemberPathKey>,
    pub is_direct: bool,
    // used for incremental updates.
    pub index_key_syntax: Option<LuaSyntaxId>,
    pub index_key_text: Option<SmolStr>,
    pub member: SemanticId,
    /// Initializer expression / closure syntax (`None` for pure `@field` docs).
    pub value_syntax: Option<LuaSyntaxId>,
    /// Method definition (`:`).
    pub is_method: bool,
    /// Access visibility (`@private` / `@protected` / ...).
    pub visibility: VisibilityKind,
    pub deprecated: bool,
    /// Message from `---@deprecated [message]`.
    pub deprecated_message: Option<SmolStr>,
    /// Source order inside `FileFacts.members`; preserved so overloads stay stable.
    pub order: u32,
}

impl MemberExport {
    pub fn export_key(&self) -> ExportKey {
        match &self.path_key {
            Some(key) => ExportKey::RuntimeMember(key.clone()),
            None => ExportKey::Member(self.owner_id.clone(), self.key.clone()),
        }
    }

    /// Surface equality for workspace-index updates: ignore `value_syntax` only.
    pub fn surface_eq(&self, other: &Self) -> bool {
        self.file_id == other.file_id
            && self.owner == other.owner
            && self.owner_id == other.owner_id
            && self.key == other.key
            && self.path_key == other.path_key
            && self.is_direct == other.is_direct
            && self.index_key_syntax == other.index_key_syntax
            && self.index_key_text == other.index_key_text
            && self.member == other.member
            && self.is_method == other.is_method
            && self.visibility == other.visibility
            && self.deprecated == other.deprecated
            && self.deprecated_message == other.deprecated_message
            && self.order == other.order
    }
}

impl TypeDef {
    /// Canonical export key for this type definition.
    pub fn export_key(&self) -> ExportKey {
        match &self.id {
            SemanticId::TypeDef(key) => ExportKey::Type(key.scope, key.full_name.clone()),
            _ => ExportKey::Type(TypeScope::File(self.file_id), self.full_name.clone()),
        }
    }
}

/// Convert a raw `SemanticId` owner into a canonical `OwnerId`.
///
/// `Decl` / `Member` are file-local concrete identities; global declarations are
/// normalized to `OwnerId::Global`, and nested table owners to `OwnerId::Table`.
pub(crate) fn owner_id_from_semantic_id(facts: &FileFacts, owner: &SemanticId) -> OwnerId {
    match owner {
        SemanticId::Name(name) => OwnerId::Global(SmolStr::new(name.as_str())),
        SemanticId::TypeDef(key) => OwnerId::Type(key.scope, key.full_name.clone()),
        SemanticId::Decl(key) => match facts.decl_by_id(owner) {
            Some(decl) if matches!(decl.kind, DeclKind::Global) => {
                OwnerId::Global(decl.name.clone())
            }
            _ => OwnerId::Local(key.file_id, key.name_range),
        },
        SemanticId::Member(key) => OwnerId::Table(key.file_id, key.key_range),
        SemanticId::Signature(_) => OwnerId::Concrete(owner.clone()),
    }
}

pub(super) fn build_file_exports(
    db: &SemanticDatabase,
    file: FileId,
    file_id: FileId,
) -> FileExportContribution {
    let facts = db.file_facts_of(file).expect("file facts must exist");
    let aliases = build_require_alias_contributions(db, file_id);

    let types = facts.type_defs.clone();

    let globals = facts
        .decls
        .iter()
        .filter(|decl| matches!(decl.kind, DeclKind::Global))
        .map(|decl| GlobalExport {
            file_id,
            name: decl.name.clone(),
            decl: decl.id.clone(),
        })
        .collect();

    let members = facts
        .members
        .iter()
        .enumerate()
        .map(|(order, member)| MemberExport {
            file_id,
            owner: member.owner.clone(),
            owner_id: canonical_member_owner_id(facts, file_id, &member.owner, &aliases),
            key: member.key.clone(),
            path_key: facts
                .member_receiver(member)
                .filter(|receiver| receiver.is_exact() && !member.key.is_none())
                .map(|receiver| {
                    MemberPathKey::new(
                        canonical_member_owner_id(facts, file_id, &receiver.root, &aliases),
                        &receiver.keys,
                        member.key.clone(),
                    )
                }),
            is_direct: facts.is_direct_member(member),
            index_key_syntax: member.index_key_syntax,
            index_key_text: member.index_key_syntax.and_then(|syntax| {
                syntax
                    .to_node_from_root(&db.syntax_tree_of(file_id)?.get_red_root())
                    .map(|node| node.text().to_string().into())
            }),
            member: member.id.clone(),
            value_syntax: member.value_syntax,
            is_method: member.is_method,
            visibility: member.visibility,
            deprecated: member.deprecated,
            deprecated_message: member.deprecated_message.clone(),
            order: order as u32,
        })
        .collect();

    let runtime_values = facts
        .type_defs
        .iter()
        .filter(|def| !def.is_type_only_flags())
        .filter_map(|def| {
            facts
                .decl_named(def.name.as_str())
                .map(|decl| (def.name.clone(), decl.id.clone()))
        })
        .collect();

    let module =
        Some(facts.module_export.clone()).filter(|export| !matches!(export, ModuleExport::None));

    FileExportContribution {
        file_id,
        types,
        globals,
        runtime_values,
        members,
        module,
        aliases,
    }
}

/// Canonical `OwnerId` for a member owner.
///
/// - members of the file's module export target become `OwnerId::Module(file_id)`;
/// - members reached through a `require` alias become `OwnerId::Module(target_file)`;
/// - everything else keeps the raw identity mapping.
fn canonical_member_owner_id(
    facts: &FileFacts,
    file_id: FileId,
    owner: &SemanticId,
    aliases: &[RequireAliasContribution],
) -> OwnerId {
    if let Some(module_file) = module_export_owner_file(facts, file_id, owner) {
        return OwnerId::Module(module_file);
    }
    if let Some(alias) = aliases.iter().find(|alias| &alias.decl == owner) {
        return alias.owner_id();
    }
    owner_id_from_semantic_id(facts, owner)
}

/// If `owner` is the raw owner of this file's top-level module export, return the file id.
pub(crate) fn module_export_owner_file(
    facts: &FileFacts,
    file_id: FileId,
    owner: &SemanticId,
) -> Option<FileId> {
    match &facts.module_export {
        ModuleExport::Decl { decl, .. } if decl == owner => Some(file_id),
        ModuleExport::Expr { value_syntax } => match owner {
            SemanticId::Member(key) if key.key_range == value_syntax.get_range() => Some(file_id),
            _ => None,
        },
        _ => None,
    }
}

/// Collect `local M = require("mod")` aliases (including simple local alias chains).
///
/// Uses a fixed-point pass so source order does not matter:
/// `local N = M` resolves once `M` has a known target.
pub(crate) fn build_require_alias_contributions(
    db: &SemanticDatabase,
    file_id: FileId,
) -> Vec<RequireAliasContribution> {
    let Some(config) = db.config() else {
        return Vec::new();
    };
    let facts = db.file_facts_of(file_id).expect("file facts must exist");
    if facts.decls.is_empty() {
        return Vec::new();
    }
    let Some(tree) = db.syntax_tree_of(file_id) else {
        return Vec::new();
    };
    let root = tree.get_red_root();
    let mut targets: HashMap<SemanticId, FileId> = HashMap::new();

    // Fixed point: a chain `local A = require(...); local B = A` may be
    // visited in any declaration order.
    let mut changed = true;
    let mut rounds = 0;
    while changed && rounds <= facts.decls.len() {
        changed = false;
        rounds += 1;
        for decl in &facts.decls {
            if !decl.kind.is_local() || targets.contains_key(&decl.id) {
                continue;
            }
            let Some(value_syntax) = decl.value_expr_syntax else {
                continue;
            };
            let Some(node) = value_syntax.to_node_from_root(&root) else {
                continue;
            };
            let Some(expr) = LuaExpr::cast(node) else {
                continue;
            };
            if let Some(module_file) =
                require_alias_target(db, config, facts, &root, &expr, &targets)
            {
                targets.insert(decl.id.clone(), module_file);
                changed = true;
            }
        }
    }

    // Deterministic source order: HashMap iteration order differs between
    // database instances, which made export vectors compare unequal across
    // incremental and fresh builds.
    facts
        .decls
        .iter()
        .filter_map(|decl| {
            targets
                .get(&decl.id)
                .map(|&module_file| RequireAliasContribution {
                    file_id,
                    decl: decl.id.clone(),
                    module_file,
                })
        })
        .collect()
}

fn require_alias_target(
    db: &SemanticDatabase,
    config: &Emmyrc,
    facts: &FileFacts,
    root: &LuaSyntaxNode,
    expr: &LuaExpr,
    targets: &HashMap<SemanticId, FileId>,
) -> Option<FileId> {
    match expr {
        LuaExpr::CallExpr(call) => require_module_file_from_call(db, config, facts.file_id, call),
        LuaExpr::ParenExpr(paren) => {
            require_alias_target(db, config, facts, root, &paren.get_expr()?, targets)
        }
        LuaExpr::NameExpr(name) => {
            let name_text = name.get_name_text()?;
            let decl = facts.find_visible_decl_before_offset(&name_text, name.get_position())?;
            targets.get(&decl.id).copied()
        }
        _ => {
            let _ = (db, config, root);
            None
        }
    }
}

fn require_module_file_from_call(
    db: &SemanticDatabase,
    config: &Emmyrc,
    caller: FileId,
    call: &LuaCallExpr,
) -> Option<FileId> {
    if !call.is_require() {
        return None;
    }
    let arg = call.get_args_list()?.get_single_arg_expr()?;
    let LuaSingleArgExpr::LiteralExpr(literal) = arg else {
        return None;
    };
    let LuaLiteralToken::String(token) = literal.get_literal()? else {
        return None;
    };
    query::module_file_from(db, config, &token.get_value(), caller)
}
