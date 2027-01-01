//! Named type definitions (`---@class` / `@alias` / `@enum`).

use emmylua_parser::{LuaAstNode, LuaLocalStat, LuaSyntaxId};
use rowan::TextRange;
use smol_str::SmolStr;

use crate::{FileId, GenericTplId, LuaTypeDeclId, semantic_db::def::WorkspaceId};

use super::{DocGenericParam, SemanticId};

/// Type scope (corresponding to old `LuaTypeIdentifier`: Global / Internal / File).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeScope {
    Global,
    Internal(WorkspaceId),
    File(FileId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeVisibility {
    Public,
    Internal,
    Private,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeDefKind {
    Class,
    Alias,
    Enum,
}

/// Type definition flags
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TypeDefFlags {
    /// `---@class Foo(partial)`.
    pub partial: bool,
    /// `---@class Foo(constructor)`.
    pub constructor: bool,
    /// File contains `---@meta`.
    pub meta: bool,
    /// enum(key).
    pub enum_key: bool,
    /// Integer enum whose members can be combined with bitwise operators.
    pub enum_flags: bool,
}

/// Named type definition. Types **have scope**: identity = `(scope, full_name)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeDef {
    /// Globally unique identity (scope + full name).
    pub id: SemanticId,
    pub file_id: FileId,
    /// Bare name (`Bar`), for display.
    pub name: SmolStr,
    /// Full name (`ns.Bar`, including `@namespace` qualification).
    pub full_name: SmolStr,
    pub visibility: TypeVisibility,
    pub kind: TypeDefKind,
    /// Name token range (goto-def positioning).
    pub name_range: TextRange,
    /// The complete syntax node for the direct parent type. `---@class Foo<T>: Bar<T>, Baz`.
    pub base_types: Vec<LuaSyntaxId>,
    /// Generic parameters (`---@class Foo<T: Base>` / `---@alias Foo<T>`).
    pub generic_params: Vec<DocGenericParam>,
    /// Target type node of `---@alias Dir -1|1` (Alias only).
    pub alias_type: Option<LuaSyntaxId>,
    /// `---@overload fun(...)` (owned by this type; consumed by `---@operator call` / attribute checks).
    pub call_overloads: Vec<LuaSyntaxId>,
    /// Statement that owns the doc comment (the `---@class X` comment's owner).
    /// Used to associate `---@class GenericTest<T>` with the following `local M = {}`.
    pub owner_syntax: Option<LuaSyntaxId>,
    /// `---@deprecated` (same comment block as `@class`/`@alias`/`@enum`).
    pub deprecated: bool,
    /// Message from `---@deprecated [message]` (same comment block as `@class`/`@alias`/`@enum`).
    pub deprecated_message: Option<SmolStr>,
    /// 类型定义的附加标记.
    pub flags: TypeDefFlags,
}

impl TypeDef {
    /// A local table inside an @meta file can define a mask without exposing
    /// a corresponding table or members in the Lua runtime.
    pub fn is_type_only_flags(&self) -> bool {
        self.flags.enum_flags
            && self.flags.meta
            && self
                .owner_syntax
                .is_some_and(|owner| LuaLocalStat::can_cast(owner.get_kind()))
    }

    /// Stable generic identity for this type definition's `index`th parameter.
    pub fn generic_tpl_id(&self, index: usize) -> GenericTplId {
        GenericTplId::ClassType {
            file_id: self.file_id.id,
            start: self.name_range.start().into(),
            index: index as u32,
        }
    }

    pub fn new(
        file_id: FileId,
        workspace_id: WorkspaceId,
        name: SmolStr,
        full_name: SmolStr,
        visibility: TypeVisibility,
        kind: TypeDefKind,
        name_range: TextRange,
        base_types: Vec<LuaSyntaxId>,
    ) -> Self {
        let scope = match visibility {
            TypeVisibility::Public => TypeScope::Global,
            TypeVisibility::Internal => TypeScope::Internal(workspace_id),
            TypeVisibility::Private => TypeScope::File(file_id),
        };
        TypeDef {
            id: SemanticId::type_def(scope, full_name.clone()),
            file_id,
            name,
            full_name,
            visibility,
            kind,
            name_range,
            base_types,
            generic_params: Vec::new(),
            alias_type: None,
            call_overloads: Vec::new(),
            owner_syntax: None,
            deprecated: false,
            deprecated_message: None,
            flags: TypeDefFlags::default(),
        }
    }

    pub fn type_decl_id(&self) -> LuaTypeDeclId {
        let SemanticId::TypeDef(key) = &self.id else {
            unreachable!("type definition must have a type identity");
        };
        match key.scope {
            TypeScope::Global => LuaTypeDeclId::global(&key.full_name),
            TypeScope::Internal(workspace_id) => {
                LuaTypeDeclId::internal(workspace_id, &key.full_name)
            }
            TypeScope::File(file_id) => LuaTypeDeclId::file(file_id, &key.full_name),
        }
    }
}
