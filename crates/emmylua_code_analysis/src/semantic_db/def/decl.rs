use emmylua_parser::{LuaSyntaxId, LuaVersionCondition};
use rowan::{TextRange, TextSize};
use smol_str::SmolStr;

use crate::FileId;

use super::SemanticId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclKind {
    /// `local x` / `local x <const>` / `local x <close>` / for-loop variables.
    /// `is_const`: `<const>` attribute; `is_iter`: `for` loop variable;
    /// `is_close`: `<close>` attribute.
    Local {
        is_const: bool,
        is_iter: bool,
        is_close: bool,
    },
    Param,
    Global,
}

impl DeclKind {
    pub fn is_local(&self) -> bool {
        matches!(self, DeclKind::Local { .. } | DeclKind::Param)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Decl {
    /// Globally unique identity (file + name range).
    pub id: SemanticId,
    pub file_id: FileId,
    pub name: SmolStr,
    pub kind: DeclKind,
    /// Name token range.
    pub name_range: TextRange,
    pub scope_id: u32,
    /// Initializer expression (uniquely identified by `LuaSyntaxId`; position alone cannot distinguish parent/child expressions).
    pub value_expr_syntax: Option<LuaSyntaxId>,
    /// Multi-return assignment slot (`payload = 1` for `local ok, payload = f()`).
    pub multi_return_index: Option<usize>,
    /// Name index within the same `local` statement (`b = 1` for `local a, b ---@type A, B`).
    pub doc_type_index: Option<usize>,
    /// Owning statement (uniquely identified by `LuaSyntaxId`; doc-comment ownership key).
    pub owner_syntax: Option<LuaSyntaxId>,
    /// True for the implicit `self` parameter of colon-defined methods.
    /// Its name range points at the colon so unused-self diagnostics can grey out the colon.
    pub is_implicit_self: bool,
    /// `---@type` annotation type node (uniquely identified by `LuaSyntaxId`).
    pub doc_type_syntax: Option<LuaSyntaxId>,
    /// Module name from `---@module "name"` (resolved as ModuleRef type).
    pub module_path: Option<SmolStr>,
    /// `---@deprecated` (same comment block as the declaration).
    pub deprecated: bool,
    /// Message from `---@deprecated [message]` (same comment block as the declaration).
    pub deprecated_message: Option<SmolStr>,
    /// `---@readonly` (annotation owned by this declaration).
    pub readonly: bool,
    /// Whether a write reference to this declaration exists in its file.
    /// Filled in once `FileFacts` has collected all declarations and scopes.
    pub has_write: bool,
    /// `---@[lsp_optimization("delayed_definition")]`: type resolution is deferred to a later assignment.
    pub delayed_definition: bool,
    /// `---@version` conditions owned by this declaration (works for non-function
    /// declarations such as `bit = {}` as well as closures).
    pub version_conds: Vec<LuaVersionCondition>,
}

impl Decl {
    pub fn name_offset(&self) -> TextSize {
        self.name_range.start()
    }

    /// Whether this declaration is effectively read-only in its file.
    ///
    /// Locals and parameters are read-only when they are explicitly marked
    /// (`---@readonly`) or language-level read-only (`<const>`, `<close>`,
    /// for-loop variables), or when no write reference exists in the file.
    /// Globals only honor explicit annotations because other files may write them.
    pub fn is_readonly(&self) -> bool {
        self.readonly
            || matches!(
                self.kind,
                DeclKind::Local { is_const: true, .. }
                    | DeclKind::Local { is_iter: true, .. }
                    | DeclKind::Local { is_close: true, .. }
            )
            || (self.kind.is_local() && !self.has_write)
    }

    pub fn new(file_id: FileId, name: SmolStr, kind: DeclKind, name_range: TextRange) -> Self {
        Decl {
            id: SemanticId::decl(file_id, name_range),
            file_id,
            name,
            kind,
            name_range,
            scope_id: 0,
            value_expr_syntax: None,
            multi_return_index: None,
            doc_type_index: None,
            owner_syntax: None,
            doc_type_syntax: None,
            is_implicit_self: false,
            module_path: None,
            deprecated: false,
            deprecated_message: None,
            readonly: false,
            has_write: false,
            delayed_definition: false,
            version_conds: Vec::new(),
        }
    }
}
