use crate::ModuleInfo;
use crate::semantic_db::def::version_conds_match;
use std::cell::LazyCell;

use super::prelude::*;
use crate::MemberList;
use crate::check::checker::generic_constraint_mismatch::resolved_call_signatures;
use crate::check::checker::param_count::callable_functions;
use crate::check::checker::param_type_check::callable_candidates_uncached;
use emmylua_parser::LuaIndexKey;

impl<'db> SemanticModel<'db> {
    /// Currently configured runtime version (used for `---@version` visibility checks).
    pub fn lua_version(&self) -> Option<LuaVersionNumber> {
        self.db().lua_version()
    }
    /// Whether any of the `---@version` conditions matches the configured runtime.
    ///
    /// An empty condition list means the declaration is visible in every version.
    pub(crate) fn versions_visible(
        &self,
        versions: &[emmylua_parser::LuaVersionCondition],
    ) -> bool {
        let Some(version) = self.lua_version() else {
            return true;
        };
        version_conds_match(versions, &version)
    }
    /// Whether a cross-file member reference is visible under the configured runtime version.
    ///
    /// Used where raw members are selected by key (e.g. stdlib global-table members): a
    /// `---@version`-hidden declaration must not shadow a later visible one.
    ///
    /// Missing file facts / member data is treated as visible: that is the safe
    /// default, so incomplete indexes do not hide declarations.
    pub(crate) fn member_ref_versions_visible(&self, member_ref: &MemberRef) -> bool {
        let Some(facts) = self.file_facts_of(member_ref.file_id) else {
            return true;
        };
        let Some(member) = facts.member_by_id(&member_ref.id) else {
            return true;
        };
        member::member_version_visible(self, facts, member)
    }

    /// Whether a declaration/member is visible under the configured Lua version.
    pub(crate) fn semantic_id_version_visible(&self, id: &SemanticId) -> bool {
        // Declarations store their `---@version` conditions directly, which
        // covers non-function declarations (for example `bit = {}`).
        if let SemanticId::Decl(key) = id
            && let Some(facts) = self.file_facts_of(key.file_id)
            && let Some(decl) = facts.decl_by_id(id)
            && !decl.version_conds.is_empty()
        {
            return self.versions_visible(&decl.version_conds);
        }
        let Some((file_id, signature_syntax)) = self.versioned_signature_syntax(id) else {
            return true;
        };
        let Some(facts) = self.file_facts_of(file_id) else {
            return true;
        };
        let Some(signature) = facts.signature_by_closure(signature_syntax) else {
            return true;
        };
        signature
            .docs
            .as_ref()
            .is_none_or(|docs| self.versions_visible(&docs.versions))
    }

    /// Whether a callee expression refers to a declaration/member that is
    /// visible under the configured Lua version. Used to avoid cascading
    /// parameter diagnostics for version-gated callees.
    pub(crate) fn is_callee_version_visible(&self, callee: &LuaExpr) -> bool {
        match callee {
            LuaExpr::NameExpr(name_expr) => {
                let Some(name) = name_expr.get_name_text() else {
                    return true;
                };
                if let Some(local) = self.resolve_local_name(name_expr.get_position()) {
                    return self.semantic_id_version_visible(&local);
                }
                let decls = self.global_decls_named_for_file(self.file_id(), name.as_str());
                decls.is_empty()
                    || decls
                        .iter()
                        .any(|decl| self.semantic_id_version_visible(decl))
            }
            LuaExpr::IndexExpr(index_expr) => !self.is_version_hidden_member_access(index_expr),
            _ => true,
        }
    }

    /// Whether a static index access resolves to a member that exists only in
    /// declarations hidden by `---@version` for the configured runtime.
    ///
    /// `member_infos_with_key` already filters version-hidden members, so an
    /// empty result plus a hidden resolved member means there is no visible
    /// candidate with this key. Owner types whose members `collect_members`
    /// cannot enumerate keep the optimistic "visible" default.
    pub(crate) fn is_version_hidden_member_access(&self, index_expr: &LuaIndexExpr) -> bool {
        let Some(index_key) = index_expr.get_index_key() else {
            return false;
        };
        let Some(key) = static_index_member_key(&index_key) else {
            return false;
        };
        let Some(prefix) = index_expr.get_prefix_expr() else {
            return false;
        };
        let prefix_ty = self.prefix_type_for_member_resolution(&prefix);
        if !member_surface_is_enumerable(&prefix_ty) {
            return false;
        }
        // `member_infos_with_key` covers `@field`, table literals, string
        // methods and class methods; if it finds a visible member, the access
        // is not hidden.
        if !self.member_infos_with_key(&prefix_ty, &key).is_empty() {
            return false;
        }
        let Some(resolved) = self.resolve_member(index_expr) else {
            return false;
        };
        let Some(member_id) = resolved.member_id.as_ref() else {
            return false;
        };
        if self.semantic_id_version_visible(member_id) {
            return false;
        }
        // Global std tables keep their runtime members under `Name("os")`
        // rather than the class `Ref`, so `member_infos_with_key` is empty for
        // them. Check the resolved owner for a visible sibling declaration
        // (e.g. `string.dump` exists in 5.1/5.2 and in 5.3+).
        if let LuaMemberKey::Name(name) = &key
            && self
                .members_of_owner_named(&resolved.owner, name)
                .iter()
                .any(|member| self.member_ref_versions_visible(member))
        {
            return false;
        }
        true
    }

    /// Whether a global name exists only in declarations hidden by `---@version`.
    pub(crate) fn is_version_hidden_global(&self, name: &str) -> bool {
        let decls = self.global_decls_named_for_file(self.file_id(), name);
        !decls.is_empty()
            && decls
                .iter()
                .all(|decl| !self.semantic_id_version_visible(decl))
    }

    pub(super) fn versioned_signature_syntax(
        &self,
        id: &SemanticId,
    ) -> Option<(FileId, LuaSyntaxId)> {
        match id {
            SemanticId::Decl(key) => {
                let facts = self.file_facts_of(key.file_id)?;
                let decl = facts.decl_by_id(id)?;
                let syntax = decl.value_expr_syntax.or(decl.owner_syntax)?;
                Some((key.file_id, syntax))
            }
            SemanticId::Member(key) => {
                let facts = self.file_facts_of(key.file_id)?;
                let member = facts.member_by_id(id)?;
                Some((key.file_id, member.value_syntax?))
            }
            _ => None,
        }
    }
    /// A file view that shares this model's query results and recursion state.
    pub fn model_for(&self, file_id: FileId) -> Self {
        Self {
            view: self.analysis().file(file_id),
            cache: self.cache.clone(),
        }
    }
    pub fn file_id(&self) -> FileId {
        self.view.file_id()
    }
    pub fn file_path(&self) -> Option<std::path::PathBuf> {
        self.db().file_path(self.view.file_id())
    }
    pub fn document(&self, file_id: FileId) -> Option<LuaDocument<'db>> {
        self.db().document(file_id)
    }
    pub fn document_current(&self) -> Option<LuaDocument<'db>> {
        self.document(self.view.file_id())
    }
    pub fn strict_array_index(&self) -> bool {
        self.db().strict_array_index()
    }
    pub fn file_ids(&self) -> Vec<FileId> {
        self.db().file_ids()
    }
    pub fn main_workspace_file_ids(&self) -> Vec<FileId> {
        self.db().main_workspace_file_ids()
    }
    pub fn file_path_of(&self, file_id: FileId) -> Option<std::path::PathBuf> {
        self.db().file_path(file_id)
    }
    pub fn file_uri_of(&self, file_id: FileId) -> Option<lsp_types::Uri> {
        self.db().file_uri(file_id)
    }
    pub fn module_name_of(&self, file_id: FileId) -> Option<String> {
        self.db().module_name_of(file_id)
    }
    pub fn module_names_of(&self, file_id: FileId) -> Vec<String> {
        self.db().module_names_of(file_id)
    }
    pub fn module_info_of(&self, file_id: FileId) -> Option<ModuleInfo> {
        self.db().module_info_of(file_id)
    }
    pub fn workspace_id_of(&self, file_id: FileId) -> Option<WorkspaceId> {
        self.db().workspace_id_of(file_id)
    }
    pub fn is_std_file(&self, file_id: FileId) -> bool {
        self.db().is_std_file(file_id)
    }
    pub fn is_main_file(&self, file_id: FileId) -> bool {
        self.db().is_main_file(file_id)
    }
    // -- File / syntax --

    pub fn syntax_tree(&self) -> Option<&'db LuaSyntaxTree> {
        self.view.syntax_tree()
    }
    /// Syntax tree of any file (used to locate cross-file doc type nodes).
    pub fn syntax_tree_of(&self, file_id: FileId) -> Option<&'db LuaSyntaxTree> {
        self.analysis().syntax_tree(file_id)
    }
    pub fn chunk(&self) -> Option<LuaChunk> {
        self.view.chunk()
    }
    /// Innermost closure containing `offset`, found by walking token ancestors.
    pub(crate) fn enclosing_closure_at(&self, offset: TextSize) -> Option<LuaClosureExpr> {
        let tree = self.syntax_tree()?;
        let root = tree.get_red_root();
        let token = match root.token_at_offset(offset) {
            rowan::TokenAtOffset::Single(token) => token,
            rowan::TokenAtOffset::Between(_, right) => right,
            rowan::TokenAtOffset::None => return None,
        };
        token.parent_ancestors().find_map(LuaClosureExpr::cast)
    }
    pub fn parse_errors(&self) -> Option<Vec<LuaParseError>> {
        self.view.parse_errors()
    }
    /// Whether the doc tag is in `emmyrc.doc.known_tags` (used by unknown_doc_tag checks).
    pub fn is_known_doc_tag(&self, name: &str) -> bool {
        self.analysis().is_known_doc_tag(name)
    }
    // -- Facts --

    /// Per-file facts arena (decls/scopes/members/... + `---@diagnostic` annotations).
    pub fn file_facts(&self) -> Option<&'db FileFacts> {
        self.view.file_facts()
    }
    /// Cross-file facts (member flags from members_of_owner results, etc.).
    pub fn file_facts_of(&self, file_id: FileId) -> Option<&'db FileFacts> {
        self.analysis().file_facts(file_id)
    }
    /// Exported facts for a file (types/globals/runtime_values/members/module identity layer).
    /// Cross-file consumption entry: computed only on the defining file's facts, never entering the defining file's function bodies.
    pub fn file_exports(&self, file_id: FileId) -> Option<&'db FileExports> {
        self.analysis().file_exports(file_id)
    }
    /// Exported facts for the current file.
    pub fn file_exports_current(&self) -> Option<&'db FileExports> {
        self.file_exports(self.view.file_id())
    }
    pub fn decls(&self) -> Option<&'db [Decl]> {
        self.view.decls()
    }
    pub fn scopes(&self) -> Option<&'db [Scope]> {
        self.view.scopes()
    }
    pub fn members(&self) -> Option<&'db [Member]> {
        self.view.members()
    }
    pub fn signatures(&self) -> Option<&'db [Signature]> {
        self.view.signatures()
    }
    pub fn name_uses(&self) -> Option<&'db [NameUse]> {
        self.view.name_uses()
    }
    pub fn decl_by_offset(&self, offset: TextSize) -> Option<SemanticId> {
        self.view.decl_by_offset(offset)
    }

    // -- 成员查询 --

    pub fn member_use(&self, syntax: LuaSyntaxId) -> Option<&'db MemberUse> {
        self.analysis().member_use(self.file_id(), syntax)
    }

    /// Members whose owner is a `SemanticId` (cross-file).
    pub fn members_of_owner(&self, owner: &SemanticId) -> MemberList {
        if let Some(cached) = self.cache.borrow().members_of_owner.get(owner) {
            return cached.clone();
        }
        let result = self.analysis().members_of_owner(owner.clone());
        self.cache
            .borrow_mut()
            .members_of_owner
            .insert(owner.clone(), result.clone());
        result
    }

    /// Members of an owner with a specific name.
    pub fn members_of_owner_named(&self, owner: &SemanticId, name: &str) -> MemberList {
        let key = (owner.clone(), SmolStr::new(name));
        if let Some(cached) = self.cache.borrow().members_of_owner_named.get(&key) {
            return cached.clone();
        }
        let result = self
            .analysis()
            .members_of_owner_named(owner.clone(), SmolStr::new(name));
        self.cache
            .borrow_mut()
            .members_of_owner_named
            .insert(key, result.clone());
        result
    }

    pub fn members_of_owner_key(&self, owner: &SemanticId, key: &LuaMemberKey) -> MemberList {
        match key {
            LuaMemberKey::Name(name) => self.members_of_owner_named(owner, name),
            LuaMemberKey::None => MemberList::default(),
            LuaMemberKey::Integer(_) => self
                .members_of_owner(owner)
                .iter()
                .filter(|member| {
                    self.file_facts_of(member.file_id)
                        .and_then(|facts| facts.member_by_id(&member.id))
                        .is_some_and(|member| &member.key == key)
                })
                .cloned()
                .collect::<Vec<_>>()
                .into(),
        }
    }

    pub fn members_of_receiver_key(&self, receiver: &AccessPath, key: &LuaMemberKey) -> MemberList {
        self.analysis().members_of_receiver_key(receiver, key)
    }

    pub fn member_keys_of_owner(&self, owner: &SemanticId) -> Vec<SmolStr> {
        self.analysis().member_keys_of_owner(owner.clone())
    }

    // -- Names / references --

    pub fn resolve_name(&self, offset: TextSize) -> Option<SemanticId> {
        let key = (self.view.file_id(), offset);
        if let Some(cached) = self.cache.borrow().resolve_name.get(&key) {
            return cached.clone();
        }
        let result = self.view.resolve_name(offset);
        self.cache
            .borrow_mut()
            .resolve_name
            .insert(key, result.clone());
        result
    }
    /// Resolve a name use to a **local** declaration only.
    ///
    /// Unlike `resolve_name`, this never falls back to the workspace global index.
    /// It is useful for checkers that only need same-file declarations and then
    /// handle cross-file cases with a cheaper precomputed structure.
    pub(crate) fn resolve_local_name(&self, offset: TextSize) -> Option<SemanticId> {
        let facts = self.file_facts()?;
        let name_use = facts.name_use_at_offset(offset)?;
        facts
            .find_visible_decl_before_offset(&name_use.name, offset)
            .map(|decl| decl.id.clone())
    }
    /// Workspace global declaration (cross-file). The `Decl` key carries the declaring file.
    pub fn global_decl(&self, name: &str) -> Option<SemanticId> {
        self.analysis().global_decl(name)
    }

    /// Same-workspace global declarations with this name (overload candidates).
    pub fn global_decls_named_for_file(&self, file_id: FileId, name: &str) -> Vec<SemanticId> {
        self.analysis().global_decls_named_for_file(file_id, name)
    }

    /// First non-empty workspace's global declarations with this name.
    pub fn global_decls_named_primary(&self, name: &str) -> Vec<SemanticId> {
        self.analysis().global_decls_named_primary(name)
    }

    pub fn decl_references(&self, decl: &SemanticId) -> Vec<LuaSyntaxId> {
        self.analysis()
            .decl_references(self.view.file_id(), decl.clone())
    }

    /// Syntax location -> semantic declaration (mirrors old `find_decl`; M0 supports Decl / Member / TypeDef):
    /// Definition name -> declaration name hit -> index member key -> doc name type -> name use point.
    pub fn find_decl(
        &self,
        node_or_token: rowan::NodeOrToken<LuaSyntaxNode, LuaSyntaxToken>,
    ) -> Option<SemanticId> {
        let token = match node_or_token {
            rowan::NodeOrToken::Node(node) => node.first_token()?,
            rowan::NodeOrToken::Token(token) => token,
        };
        let offset = token.text_range().start();

        // 1. Declaration name (definition site; the `x` in `local x = 1`).
        if let Some(facts) = self.file_facts()
            && let Some(decl) = facts.decl_at_offset(offset)
        {
            return Some(decl.id.clone());
        }

        // 1.5 Member key (definition site: the `x` in `{ x = 1 }` / `@field x` / `@field [1]` / `T.x = v`) -> Member.
        if let Some(facts) = self.file_facts()
            && let Some(member) = facts.member_at_offset(offset)
        {
            return Some(member.id.clone());
        }

        let parent = token.parent()?;
        let kind: LuaSyntaxKind = parent.kind().into();
        // 2. Index-expression member key (the `x` in `T.x`, including definition sites) -> Member.
        if kind == LuaSyntaxKind::IndexExpr
            && let Some(index_expr) = LuaIndexExpr::cast(parent.clone())
        {
            if let Some(resolved) = self.resolve_member(&index_expr) {
                return resolved.member_id;
            }
        }
        // 3. Doc name type (the `Old` in `---@type Old`) -> TypeDef.
        if kind == LuaSyntaxKind::TypeName
            && let Some(name_type) = LuaDocNameType::cast(parent.clone())
            && let Some(name) = name_type.get_name_text()
            && let Some(def) = self.resolve_type_def(&name)
        {
            return Some(def.id);
        }
        // 3b. Name token of `---@class Test.Abc` (parent node DocTagClass; names may be dotted full names).
        if kind == LuaSyntaxKind::DocTagClass
            && let Some(tag) = LuaDocTagClass::cast(parent.clone())
            && let Some(name_token) = tag.get_name_token()
            && let Some(def) = self.resolve_type_def(name_token.get_name_text())
        {
            return Some(def.id);
        }
        // 3c. Name token of `---@alias schema.DiagnosticCode` -> TypeDef.
        if kind == LuaSyntaxKind::DocTagAlias
            && let Some(tag) = LuaDocTagAlias::cast(parent.clone())
            && let Some(name_token) = tag.get_name_token()
            && let Some(def) = self.resolve_type_def(name_token.get_name_text())
        {
            return Some(def.id);
        }
        // 4. Binding use (name expression or vararg literal) -> Decl.
        self.resolve_name(offset)
    }
    /// Syntax location (node / token) -> semantic info (type + declaration identity).
    /// Shared query for LSP features such as hover / semantic_token and checkers.
    pub fn semantic_info(
        &self,
        node_or_token: rowan::NodeOrToken<LuaSyntaxNode, LuaSyntaxToken>,
    ) -> Option<SemanticInfo> {
        let token = match node_or_token {
            rowan::NodeOrToken::Node(node) => node.first_token()?,
            rowan::NodeOrToken::Token(token) => token,
        };
        let offset = token.text_range().start();

        // 1. Declaration name (definition site: `local x` / parameter / function name / for variable) -> Decl.
        if let Some(facts) = self.file_facts()
            && let Some(decl) = facts.decl_at_offset(offset)
        {
            return Some(SemanticInfo {
                typ: self.type_of_decl(&decl.id).unwrap_or(LuaType::Unknown),
                decl: Some(decl.id.clone()),
            });
        }

        // 2. Member key (the `x` in table field `{ x = 1 }` / `@field x` / `T.x = v` at definition sites) -> Member.
        if let Some(facts) = self.file_facts()
            && let Some(member) = facts.member_at_offset(offset)
        {
            return Some(SemanticInfo {
                typ: self.type_of_member(&member.id).unwrap_or(LuaType::Unknown),
                decl: Some(member.id.clone()),
            });
        }

        let parent = token.parent()?;
        let kind: LuaSyntaxKind = parent.kind().into();

        // 3. Doc name type (the Old/Foo in `---@type Old` / `---@class Foo`) -> TypeDef.
        if kind == LuaSyntaxKind::TypeName
            && let Some(name_type) = LuaDocNameType::cast(parent.clone())
            && let Some(name) = name_type.get_name_text()
            && let Some(def) = self.resolve_type_def(&name)
        {
            return Some(SemanticInfo {
                typ: self.type_def_ref(&def),
                decl: Some(def.id),
            });
        }

        // 3b. Name token of `---@class Test.Abc` (parent node DocTagClass) -> TypeDef.
        if kind == LuaSyntaxKind::DocTagClass
            && let Some(tag) = LuaDocTagClass::cast(parent.clone())
            && let Some(name_token) = tag.get_name_token()
            && let Some(def) = self.resolve_type_def(name_token.get_name_text())
        {
            return Some(SemanticInfo {
                typ: self.type_def_ref(&def),
                decl: Some(def.id),
            });
        }
        // 3c. Name token of `---@alias schema.DiagnosticCode` -> TypeDef.
        if kind == LuaSyntaxKind::DocTagAlias
            && let Some(tag) = LuaDocTagAlias::cast(parent.clone())
            && let Some(name_token) = tag.get_name_token()
            && let Some(def) = self.resolve_type_def(name_token.get_name_text())
        {
            return Some(SemanticInfo {
                typ: self.type_def_ref(&def),
                decl: Some(def.id),
            });
        }

        // 4. Index-expression member key (the `x` in `T.x` at use sites) -> Member (falls back to the expression type if not found).
        if kind == LuaSyntaxKind::IndexExpr
            && let Some(index_expr) = LuaIndexExpr::cast(parent.clone())
            && let Some(resolved) = self.resolve_member(&index_expr)
            && let Some(member_id) = resolved.member_id
        {
            // A generic instance prefix (`c.aaa` with `local c ---@type MyTable<int>` and `@field aaa T`)
            // must report the projected member type (`integer`), not the declaration-site `T`.
            let typ = self
                .project_member_type_of_generic_prefix(&index_expr, &member_id)
                .or_else(|| self.type_of_member(&member_id))
                .unwrap_or(LuaType::Unknown);
            return Some(SemanticInfo {
                typ,
                decl: Some(member_id),
            });
        }

        // 5. Expression -> type and declaration identity for binding uses.
        if let Some(expr) = LuaExpr::cast(parent) {
            let decl = self.resolve_name(offset);
            let typ = if matches!(&expr, LuaExpr::NameExpr(_)) {
                self.assignment_target_value_type(&expr)
                    .unwrap_or_else(|| self.type_of_expr(expr.get_syntax_id()))
            } else {
                self.type_of_expr(expr.get_syntax_id())
            };
            return Some(SemanticInfo { typ, decl });
        }
        None
    }
    pub(super) fn assignment_rhs(expr: &LuaExpr) -> Option<(LuaExpr, usize)> {
        let assign = expr.syntax().parent().and_then(LuaAssignStat::cast)?;
        let (vars, values) = assign.get_var_and_expr_list();
        let idx = vars
            .iter()
            .position(|var| var.to_expr().get_syntax_id() == expr.get_syntax_id())?;
        let value = values.get(idx).or_else(|| values.last())?;
        Some((value.clone(), idx.saturating_sub(values.len() - 1)))
    }

    /// Hover type for assignment target `x = value`: when the right-hand type is known and non-nil,
    /// show the actual type after assignment (`x = create()` no longer shows the old `T?`).
    pub fn assignment_target_value_type(&self, expr: &LuaExpr) -> Option<LuaType> {
        let (value, slot) = Self::assignment_rhs(expr)?;
        if matches!(expr, LuaExpr::IndexExpr(_)) {
            return self
                .type_of_expr_at(value.get_syntax_id(), value.get_position())
                .get_result_slot_type(slot);
        }
        if slot > 0 || !matches!(expr, LuaExpr::NameExpr(_)) {
            return None;
        }
        // Pure name references `x = y` keep declaration/literal display (hover still shows `integer` rather than widened `number`);
        // Assignments that clearly produce a new value (calls/constructors) use the RHS type (`x = create()` removes the old `T?`).
        if matches!(value, LuaExpr::NameExpr(_)) {
            return None;
        }
        let ty = self.type_of_expr(value.get_syntax_id());
        (!matches!(ty, LuaType::Unknown | LuaType::Nil)).then_some(ty)
    }
    /// Projects a member declaration type through the index expression's prefix generic arguments:
    /// `local c ---@type MyTable<int>` + `---@field aaa T` -> `c.aaa: integer`.
    /// Returns `None` when the prefix is not an instantiated generic (or the member type is unknown),
    /// so callers keep the declaration-site member type in every other case.
    fn project_member_type_of_generic_prefix(
        &self,
        index_expr: &LuaIndexExpr,
        member_id: &SemanticId,
    ) -> Option<LuaType> {
        let prefix = index_expr.get_prefix_expr()?;
        let prefix_ty = self.prefix_type_for_member_resolution(&prefix);
        let LuaType::Generic(generic) = &prefix_ty else {
            return None;
        };
        let member_type = self.type_of_member(member_id)?;
        let names = self
            .type_def_of(generic.get_base_type_id_ref())
            .map(|def| {
                def.generic_params
                    .iter()
                    .map(|param| param.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Some(self.substitute_generic_params_named(&member_type, generic.get_params(), &names))
    }
    /// Whether a syntax node references the given declaration (convenience wrapper, equivalent to `is_reference_to(NodeOrToken::Node)`).
    pub fn is_reference_to_syntax(&self, node: &LuaSyntaxNode, decl: &SemanticId) -> bool {
        self.is_reference_to(rowan::NodeOrToken::Node(node.clone()), decl)
    }
    /// Whether a syntax node can access the given declaration (convenience wrapper).
    pub fn is_visible_syntax(&self, node: &LuaSyntaxNode, decl: &SemanticId) -> bool {
        self.is_visible(rowan::NodeOrToken::Node(node.clone()), decl)
    }
    /// Whether a syntax location (node / token) references the given declaration (references / rename / highlight scenarios).
    pub fn is_reference_to(
        &self,
        node_or_token: rowan::NodeOrToken<LuaSyntaxNode, LuaSyntaxToken>,
        decl: &SemanticId,
    ) -> bool {
        let Some(info) = self.semantic_info(node_or_token) else {
            return false;
        };
        info.decl.as_ref() == Some(decl)
    }
    /// Whether a syntax location (node / token) can access the given declaration (visibility check).
    /// M0: Public/Internal -> visible; Package/Private/Protected -> visible within the same file (intra-class access refinement left for later).
    pub fn is_visible(
        &self,
        node_or_token: rowan::NodeOrToken<LuaSyntaxNode, LuaSyntaxToken>,
        decl: &SemanticId,
    ) -> bool {
        let _ = node_or_token;
        // Declaring file (visibility is determined by the declaring file).
        let decl_file = match decl {
            SemanticId::Decl(key) => key.file_id,
            SemanticId::Member(key) => key.file_id,
            SemanticId::TypeDef(key) => match key.scope {
                TypeScope::File(file_id) => file_id,
                _ => return true, // Global types are always visible
            },
            _ => return true,
        };
        // Member visibility annotation.
        if let SemanticId::Member(_) = decl
            && let Some(facts) = self.file_facts_of(decl_file)
            && let Some(member) = facts.member_by_id(decl)
        {
            use VisibilityKind;
            return match member.visibility {
                VisibilityKind::Public | VisibilityKind::Internal => true,
                VisibilityKind::Package | VisibilityKind::Private | VisibilityKind::Protected => {
                    decl_file == self.view.file_id()
                }
            };
        }
        // Type definitions: File scope (@private) is visible only in the same file.
        if let SemanticId::TypeDef(_) = decl {
            return decl_file == self.view.file_id();
        }
        true
    }
    /// Assembles `ResolvedMember` (fills type/visibility/method flag).
    pub(crate) fn resolved_member(
        &self,
        member_id: Option<SemanticId>,
        file_id: Option<FileId>,
        owner: SemanticId,
        member_use: &MemberUse,
    ) -> ResolvedMember {
        let mut member_type = None;
        let mut visibility = None;
        let mut is_method = false;
        let mut key = member_use.key.clone();
        if let (Some(member_id), Some(file_id)) = (&member_id, file_id)
            && let Some(facts) = self.file_facts_of(file_id)
            && let Some(member) = facts.member_by_id(member_id)
        {
            if key.is_none() {
                key = member.key.clone();
            }
            // Type is computed lazily (avoids recursion when resolve_member is reverse-called by type_of_member);
            // Consumers can query type_of_member later when they need the full type.
            member_type = None;
            visibility = Some(member.visibility);
            if let Some(value_syntax) = member.value_syntax
                && let Some(signature) = facts.signature_by_closure(value_syntax)
            {
                is_method = signature.is_method;
            }
        }
        ResolvedMember {
            member_id,
            file_id,
            owner,
            receiver: member_use.receiver.clone(),
            name: match &key {
                LuaMemberKey::Name(name) => name.clone(),
                key => key.to_path().into(),
            },
            key,
            member_type,
            visibility,
            is_method,
        }
    }
    /// Gets the prefix type during member resolution: NameExpr goes directly through non-flow `type_of_decl`,
    /// avoiding recursive explosion from the VM's `type_of_expr` -> `type_of_decl_at` during flow backtracking.
    pub(crate) fn prefix_type_for_member_resolution(&self, expr: &LuaExpr) -> LuaType {
        if let LuaExpr::NameExpr(name_expr) = expr {
            if let Some(decl) = self.resolve_name(name_expr.get_position()) {
                let mut ty = self.type_of_decl(&decl).unwrap_or(LuaType::Unknown);
                // `type_of_decl` may return Unknown for parameters with no call-site inference;
                // member resolution needs the annotated parameter type (the `p._cfg` for `---@param p T2`).
                if matches!(ty, LuaType::Unknown)
                    && let Some(param_ty) = self.param_type_for_decl(&decl)
                {
                    ty = param_ty;
                }
                let ty = self.attach_param_decl_constraint(&decl, ty);
                return self.generic_constraint_at(&ty, expr).unwrap_or(ty);
            }
        }
        self.type_of_expr(expr.get_syntax_id())
    }
    /// Takes the `---@param` annotation type directly from the parameter's owning closure (skips `type_of_decl`).
    pub(crate) fn param_type_for_decl(&self, decl: &SemanticId) -> Option<LuaType> {
        let SemanticId::Decl(decl_key) = decl else {
            return None;
        };
        let facts = self.file_facts_of(decl_key.file_id)?;
        let decl_info = facts.decl_by_id(decl)?;
        if !matches!(decl_info.kind, DeclKind::Param) {
            return None;
        }
        let closure_syntax = decl_info.owner_syntax?;
        let signature = facts
            .signatures
            .iter()
            .find(|sig| sig.closure_syntax == closure_syntax)?;
        let param_index = signature
            .param_names
            .iter()
            .position(|name| name == &decl_info.name)?;
        self.param_type(closure_syntax, param_index)
    }
    /// Whether the union member is missing from some components: when `A|C` has `handle` only on A,
    /// `target.handle` should report a missing member in parameter checks rather than silently taking A's field type.
    pub fn member_missing_in_union(&self, index_expr: &LuaIndexExpr) -> bool {
        let Some(index_key) = index_expr.get_index_key() else {
            return false;
        };
        let Some(prefix) = index_expr.get_prefix_expr() else {
            return false;
        };
        // This argument-only check needs the owner after casts, guards and assignments.
        // type_of_expr_at caches by syntax/offset. Do not skip declared non-unions:
        // casts and assignments can widen them into unions with missing members.
        let prefix_ty = self.type_of_expr_at(prefix.get_syntax_id(), index_expr.get_position());
        let LuaType::Union(union) = &prefix_ty else {
            return false;
        };
        let key = LuaMemberKey::Name(SmolStr::new(index_key.get_path_part()));
        union.into_vec().iter().any(|component| {
            if self.member_type(component, &key).is_some() {
                return false;
            }
            // Only closed named types have a definite missing member (`nil`).
            // Table literals / structural table types are open and infer `Unknown`;
            // an unresolved name placeholder also has no member surface.
            self.has_closed_member_surface(component)
        })
    }
    /// Resolves member references in index expressions (single member resolution entry point):
    /// same-file member -> same-file class `@field` -> cross-file runtime member (resolve owner -> merge members).
    /// Cached `callable_functions` result for a callee type.
    pub(crate) fn callable_functions_cached(&self, ty: &LuaType) -> Vec<LuaFunctionType> {
        let key = (self.file_id(), ty.clone());
        if let Some(cached) = self.cache.borrow().callable_functions.get(&key) {
            return cached.clone();
        }
        let revision = self.cache.borrow().revision();
        let value = callable_functions(self, ty);
        self.cache.publish_if_complete(revision, |cache| {
            cache.callable_functions.insert(key, value.clone());
        });
        value
    }
    /// Unified callable candidates for a name callee.
    ///
    /// `f` may be declared in multiple files (global overloads); this entry goes
    /// through the same `signature_candidates` projection used by the VM, so
    /// diagnostics/completion see the same set. `None` keeps single-declaration
    /// inference; `Some` includes the current file's casts and guards.
    pub(crate) fn callable_candidates_for_name_expr(
        &self,
        callee: &LuaExpr,
    ) -> Option<Vec<LuaFunctionType>> {
        let LuaExpr::NameExpr(name_expr) = callee else {
            return None;
        };
        let owner = self.resolve_name(name_expr.get_position())?;
        // Only intervene for actual same-workspace global overloads. A single
        // declaration keeps the legacy projection path, which preserves its
        // generic/closure details.
        let SemanticId::Decl(key) = &owner else {
            return None;
        };
        let facts = self.file_facts_of(key.file_id)?;
        let decl = facts.decl_by_id(&owner)?;
        if !matches!(decl.kind, DeclKind::Global) {
            return None;
        }
        let decls = self.global_decls_named_for_file(key.file_id, decl.name.as_str());
        if decls.len() <= 1 {
            return None;
        }
        let vm = infer::vm::InferVm::new(self, &[]);
        // Identical duplicate declarations (same file content loaded twice, common in
        // tests / project duplicates) must keep the legacy single-symbol path; only
        // genuinely different global declarations are overloads.
        let mut per_decl: Vec<Vec<LuaFunctionType>> = Vec::with_capacity(decls.len());
        let mut contracts = Vec::with_capacity(decls.len());
        for decl in &decls {
            let mut candidates = if let SemanticId::Decl(key) = decl
                && self
                    .file_facts_of(key.file_id)
                    .and_then(|facts| facts.decl_by_id(decl))
                    .is_some_and(|decl| decl.doc_type_syntax.is_some())
                && let Some(declared) = self.type_of_decl(decl)
            {
                let candidates = infer::vm::expand_callable_types_in_model(self, &declared);
                if !candidates.is_empty() {
                    contracts.push(declared);
                }
                candidates
            } else {
                Vec::new()
            };
            if candidates.is_empty() {
                candidates = vm
                    .callable_candidates_for_owner_single(decl)
                    .unwrap_or_default();
                contracts.extend(
                    candidates
                        .iter()
                        .cloned()
                        .map(|fun| LuaType::DocFunction(Rc::new(fun))),
                );
            }
            per_decl.push(candidates);
        }
        let first = per_decl.first()?;
        if per_decl.iter().all(|candidates| candidates == first) {
            return None;
        }
        // Apply this file's casts and guards once to the combined contract.
        // Keep callable class types intact until guards have narrowed them.
        let contract = flow::type_of_decl_contract_at(
            self,
            &owner,
            name_expr.get_position(),
            LuaType::from_vec(contracts),
        );
        // Some(empty) is a complete result: a cast can remove every callable.
        let mut candidates = Vec::new();
        for candidate in infer::vm::expand_callable_types_in_model(self, &contract) {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        Some(candidates)
    }

    /// All callable candidates for call checks and rendering, before argument matching.
    ///
    /// Combines the diagnostic candidate path (member `CallableCandidateSet`,
    /// cross-file globals) with the full signature projection (main + `---@overload`)
    /// so all rendering paths share one candidate list.
    pub fn callable_candidates_for_expr(&self, callee: &LuaExpr) -> Vec<LuaFunctionType> {
        if let Some(globals) = self.callable_candidates_for_name_expr(callee) {
            return globals;
        }
        // The declared contract, including named casts, takes priority over
        // implementation docs and assignments.
        if let LuaExpr::NameExpr(name_expr) = callee
            && let Some(SemanticId::Decl(key)) = self.resolve_name(name_expr.get_position())
            && self
                .file_facts_of(key.file_id)
                .and_then(|facts| facts.decl_by_id(&SemanticId::Decl(key.clone())))
                .is_some_and(|decl| decl.doc_type_syntax.is_some())
        {
            let owner = SemanticId::Decl(key);
            let contract = self.type_of_decl(&owner).unwrap_or(LuaType::Unknown);
            let declared =
                flow::type_of_decl_contract_at(self, &owner, name_expr.get_position(), contract);
            let candidates = infer::vm::expand_callable_types_in_model(self, &declared);
            if !candidates.is_empty() {
                return candidates;
            }
        }
        let mut out = self.callable_candidates_cached(callee);
        // The value type may omit `---@overload` signatures. Keep its richer
        // generic projection when there are no overloads to add.
        if let LuaExpr::NameExpr(name_expr) = callee
            && let Some(owner) = self.resolve_name(name_expr.get_position())
            && let SemanticId::Decl(key) = &owner
            && let Some(facts) = self.file_facts_of(key.file_id)
            && let Some(decl) = facts.decl_by_id(&owner)
            && let Some(original) = decl.value_expr_syntax
            && let Some(signature) = facts.signature_by_closure(original)
            && signature
                .docs
                .as_ref()
                .is_some_and(|docs| !docs.overloads.is_empty())
        {
            let vm = infer::vm::InferVm::new(self, &[]);
            if let Some(projection) = vm.signature_projection(key.file_id, signature) {
                let mut candidates = projection.overloads;
                // Keep the value's richer projection if the original main is present.
                // A replacement does not cover a main on another live path.
                if !self
                    .type_of_signature_in_file(key.file_id, original)
                    .is_some_and(|main| out.contains(&main))
                {
                    candidates.extend(projection.main);
                }
                for candidate in flow::original_decl_signatures_at(
                    self,
                    &owner,
                    original,
                    name_expr.get_position(),
                    candidates,
                ) {
                    if !out.contains(&candidate) {
                        out.push(candidate);
                    }
                }
            }
        }
        out
    }

    pub(crate) fn callable_candidates_cached(&self, callee: &LuaExpr) -> Vec<LuaFunctionType> {
        let syntax = callee.get_syntax_id();
        let file_id = self.view.file_id();
        if let Some(cached) = self
            .cache
            .borrow()
            .callable_candidates
            .get(&(file_id, syntax))
        {
            return cached.clone();
        }
        let revision = self.cache.borrow().revision();
        let value = callable_candidates_uncached(self, callee);
        self.cache.publish_if_complete(revision, |cache| {
            cache
                .callable_candidates
                .insert((file_id, syntax), value.clone());
        });
        value
    }
    pub(crate) fn call_site_analysis(&self, call_expr: &LuaCallExpr) -> CallSiteAnalysis {
        let syntax = call_expr.get_syntax_id();
        let file_id = self.view.file_id();
        if let Some(cached) = self.cache.borrow().call_site.get(&(file_id, syntax)) {
            return cached.clone();
        }
        let revision = self.cache.borrow().revision();
        let analysis = self.call_site_analysis_uncached(call_expr);
        self.cache.publish_if_complete(revision, |cache| {
            cache.call_site.insert((file_id, syntax), analysis.clone());
        });
        analysis
    }
    pub(crate) fn call_site_analysis_uncached(&self, call_expr: &LuaCallExpr) -> CallSiteAnalysis {
        let Some(callee) = call_expr.get_prefix_expr() else {
            return CallSiteAnalysis {
                candidates: Vec::new(),
                arg_types: Vec::new(),
                colon_call: call_expr.is_colon_call(),
                receiver_ty: LuaType::Unknown,
                explicit_generics: Vec::new(),
            };
        };
        let candidates = self.callable_candidates_for_expr(&callee);
        if candidates.is_empty() {
            return CallSiteAnalysis {
                candidates,
                arg_types: Vec::new(),
                colon_call: call_expr.is_colon_call(),
                receiver_ty: LuaType::Unknown,
                explicit_generics: Vec::new(),
            };
        }
        let args = call_expr
            .get_args_list()
            .map(|list| list.get_args().collect::<Vec<_>>())
            .unwrap_or_default();
        let arg_types: Vec<LuaType> = args
            .iter()
            .map(|arg| self.type_of_expr_at(arg.get_syntax_id(), arg.get_position()))
            .collect();
        let colon_call = call_expr.is_colon_call();
        let receiver_ty = if colon_call {
            LuaIndexExpr::cast(callee.syntax().clone())
                .and_then(|index| index.get_prefix_expr())
                .map(|prefix| self.type_of_expr_at(prefix.get_syntax_id(), prefix.get_position()))
                .unwrap_or(LuaType::Unknown)
        } else {
            LuaType::Unknown
        };
        let explicit_generics: Vec<LuaSyntaxId> = call_expr
            .get_call_generic_type_list()
            .map(|list| list.get_types().map(|ty| ty.get_syntax_id()).collect())
            .unwrap_or_default();
        // Resolved signatures are intentionally lazy: they are only needed by the
        // generic-constraint checker. Computing them eagerly for every call is one of
        // the largest costs in `ParamTypeChecker`.
        CallSiteAnalysis {
            candidates,
            arg_types,
            colon_call,
            receiver_ty,
            explicit_generics,
        }
    }
    /// Lazily compute and cache resolved call signatures (generic bindings per candidate).
    pub(crate) fn call_site_signatures(
        &self,
        call_expr: &LuaCallExpr,
    ) -> Vec<(LuaFunctionType, infer::unify::TplBindings)> {
        let syntax = call_expr.get_syntax_id();
        let file_id = self.view.file_id();
        if let Some(cached) = self
            .cache
            .borrow()
            .call_site_signatures
            .get(&(file_id, syntax))
        {
            return cached.clone();
        }
        let revision = self.cache.borrow().revision();
        let analysis = self.call_site_analysis(call_expr);
        let signatures = resolved_call_signatures(
            self,
            call_expr,
            &analysis.candidates,
            &analysis.arg_types,
            analysis.colon_call,
            &analysis.receiver_ty,
        );
        self.cache.publish_if_complete(revision, |cache| {
            cache
                .call_site_signatures
                .insert((file_id, syntax), signatures.clone());
        });
        signatures
    }
    pub fn resolve_member(&self, index_expr: &LuaIndexExpr) -> Option<ResolvedMember> {
        let syntax = index_expr.get_syntax_id();
        let file_id = self.view.file_id();
        if let Some(cached) = self.cache.borrow().resolve_member.get(&(file_id, syntax)) {
            return cached.clone();
        }
        let revision = self.cache.borrow().revision();
        let result = self.resolve_member_impl(index_expr);
        self.cache.publish_if_complete(revision, |cache| {
            cache
                .resolve_member
                .insert((file_id, syntax), result.clone());
        });
        result
    }
    pub(crate) fn resolve_member_impl(&self, index_expr: &LuaIndexExpr) -> Option<ResolvedMember> {
        let member_use = self.member_use(index_expr.get_syntax_id())?;
        let owner = member_use.owner.clone()?;
        let name = LazyCell::new(|| match &member_use.key {
            LuaMemberKey::Name(name) => name.clone(),
            key => key.to_path().into(),
        });
        let prefix_ty = LazyCell::new(|| {
            index_expr
                .get_prefix_expr()
                .map(|prefix| self.prefix_type_for_member_resolution(&prefix))
        });
        let module_owner = LazyCell::new(|| self.require_module_owner(index_expr));

        // 1. Same-file members (owner key). Members with explicit `---@type` take priority over purely inferred runtime members;
        // if only runtime members exist and the prefix type is a named type with a same-named `@field`, skip this step --
        // under `---@param data CreateData`, `data.owner = ""` should resolve to the class field rather than this assignment.
        {
            let facts = self.file_facts()?;
            let same_file_member = facts.member_for_use(member_use);
            let prefer_typed = same_file_member
                .is_none_or(|member| member.doc_type_syntax.is_none())
                && (prefix_ty
                    .as_ref()
                    .and_then(|ty| match ty {
                        LuaType::Ref(id) | LuaType::Def(id) => Some(id),
                        LuaType::Generic(generic) => Some(generic.get_base_type_id_ref()),
                        _ => None,
                    })
                    .and_then(|id| self.type_def_of(id))
                    .is_some_and(|def| {
                        !self
                            .members_of_owner_key(&def.id, &member_use.key)
                            .is_empty()
                    })
                    || module_owner.as_ref().is_some_and(|owner| {
                        !self.members_of_owner_key(owner, &member_use.key).is_empty()
                    }));
            if !prefer_typed && let Some(member) = same_file_member {
                // Across files too: a write here is held to a global member's `---@type` elsewhere.
                if member.doc_type_syntax.is_none()
                    && let Some(typed) = self.typed_member_of_owner_key(&owner, &member_use.key)
                {
                    return Some(self.resolved_member(
                        Some(typed.id),
                        Some(typed.file_id),
                        owner,
                        member_use,
                    ));
                }
                return Some(self.resolved_member(
                    Some(member.id.clone()),
                    Some(self.view.file_id()),
                    owner,
                    member_use,
                ));
            }
        }

        // 2. Same-file class definition: `@field` for `C.field`.
        if let Some(facts) = self.file_facts()
            && let Some(LuaExpr::NameExpr(prefix)) = index_expr.get_prefix_expr()
            && let Some(prefix_text) = prefix.get_name_text()
            && let Some(def) = facts.type_def_by_name(&prefix_text)
            && let Some(member_id) = facts
                .field_members_of_type(&def.id, &name)
                .map(|member| member.id.clone())
        {
            return Some(self.resolved_member(
                Some(member_id),
                Some(self.view.file_id()),
                owner,
                member_use,
            ));
        }

        // 3. Prefix type is a named type -> its `@field` members (cross-file, e.g. `c.secret` where c: C).
        //    Also look up the runtime value declaration for that type (`---@class Game` + `local Game = {}`),
        //    otherwise dot access like `game.add` cannot resolve `function Game:add()`.
        if let Some(prefix_ty) = prefix_ty.as_ref() {
            let type_id = match prefix_ty {
                LuaType::Ref(id) | LuaType::Def(id) => Some(id),
                LuaType::Generic(generic) => Some(generic.get_base_type_id_ref()),
                LuaType::TplRef(tpl) => match tpl.get_constraint() {
                    Some(LuaType::Ref(id)) | Some(LuaType::Def(id)) => Some(id),
                    Some(LuaType::Generic(generic)) => Some(generic.get_base_type_id_ref()),
                    _ => None,
                },
                _ => None,
            };
            if let Some(id) = type_id
                && let Some(def) = self.type_def_of(id)
            {
                // Class types also consider runtime implementations (`---@class Game` + `local Game = {}` +
                // `function Game:add()`); enums/aliases only look at the `@field` surface to avoid
                // treating fields in enum implementations as valid members.
                // Enum definition tables (`Def`) are runtime tables and expose the
                // fields of their initializer; enum *values* (`Ref`) only use the
                // declared `@field` surface.
                let prefix_is_enum_definition = def.kind == TypeDefKind::Enum
                    && matches!(prefix_ty, LuaType::Def(prefix_id) if prefix_id == id);
                let owners = if def.kind == TypeDefKind::Class || prefix_is_enum_definition {
                    self.analysis().resolve_owner_set(def.id.clone())
                } else {
                    vec![def.id.clone()]
                };
                for resolved in owners {
                    if let Some(member_ref) = self
                        .members_of_owner_key(&resolved, &member_use.key)
                        .first()
                    {
                        return Some(self.resolved_member(
                            Some(member_ref.id.clone()),
                            Some(member_ref.file_id),
                            owner,
                            member_use,
                        ));
                    }
                    // Runtime members from `self.x = ...` in method bodies: attach members on the implicit self parameter
                    // to the class/runtime owner of that method (fields assigned in `function T:init`,
                    // then `p.x` from a `T` instance should resolve).
                    for method_ref in self.members_of_owner(&resolved).iter() {
                        let Some(method_facts) = self.file_facts_of(method_ref.file_id) else {
                            continue;
                        };
                        let Some(method_member) = method_facts.member_by_id(&method_ref.id) else {
                            continue;
                        };
                        let Some(closure_syntax) = method_member.value_syntax else {
                            continue;
                        };
                        let Some(self_decl) = method_facts
                            .decls
                            .iter()
                            .find(|d| d.name == "self" && d.owner_syntax == Some(closure_syntax))
                        else {
                            continue;
                        };
                        let self_members = method_facts
                            .members_of_owner_named(&self_decl.id, name.as_str())
                            .collect::<Vec<_>>();
                        if let Some(self_member_ref) = self_members.into_iter().next() {
                            let file_id = match &self_member_ref.id {
                                SemanticId::Member(key) => Some(key.file_id),
                                _ => None,
                            };
                            return Some(self.resolved_member(
                                Some(self_member_ref.id.clone()),
                                file_id,
                                owner,
                                member_use,
                            ));
                        }
                    }
                }
                // Runtime enum tables (`---@enum Name` + `Name = { A = 1 }`) keep their
                // fields on the table member rather than on the enum type definition.
                if def.kind == TypeDefKind::Enum
                    && self.enum_table_receiver_matches(&def, member_use)
                    && let Some(table_owner) = self.enum_table_owner(&def)
                    && let Some(member_ref) = self
                        .members_of_owner_key(&table_owner, &member_use.key)
                        .first()
                {
                    return Some(self.resolved_member(
                        Some(member_ref.id.clone()),
                        Some(member_ref.file_id),
                        owner,
                        member_use,
                    ));
                }
                // Alias types have no `@field` surface of their own. Resolve through the alias
                // target so `---@type SomeAlias` values can still find class/table members.
                if def.kind == TypeDefKind::Alias
                    && let Some(info) = self.member_info(prefix_ty, &member_use.key)
                    && let Some(member_id) = info.id
                {
                    let file_id = match &member_id {
                        SemanticId::Member(key) => Some(key.file_id),
                        _ => None,
                    };
                    return Some(self.resolved_member(Some(member_id), file_id, owner, member_use));
                }
            }
        }

        // 3.5 Prefix type is an anonymous table (TableConst) -> its table-field members.
        //     Handles the `y` in `T.x.y` after `local T = { x = { y = 1 } }`.
        if let Some(LuaType::TableConst(in_field)) = prefix_ty.as_ref() {
            let table_owner = SemanticId::member(in_field.file_id, in_field.value);
            let mut table_owners = vec![table_owner];
            // TableConst for named local tables (`local checker = { ... }`) must also resolve
            // members like `function checker:is_player()`, not only the synthetic owner of anonymous tables.
            if let Some(decl) = self
                .file_facts_of(in_field.file_id)
                .and_then(|facts| facts.decl_by_value_range(in_field.value))
            {
                table_owners.push(decl.id.clone());
            }
            for table_owner in table_owners {
                if let Some(member) = self
                    .members_of_owner_key(&table_owner, &member_use.key)
                    .first()
                {
                    return Some(self.resolved_member(
                        Some(member.id.clone()),
                        Some(member.file_id),
                        owner,
                        member_use,
                    ));
                }
                // Runtime members defined by `self.x = ...` in that table's method bodies are also attached to the table.
                for method_ref in self.members_of_owner(&table_owner).iter() {
                    let Some(method_facts) = self.file_facts_of(method_ref.file_id) else {
                        continue;
                    };
                    let Some(method_member) = method_facts.member_by_id(&method_ref.id) else {
                        continue;
                    };
                    if !method_member.is_method {
                        continue;
                    }
                    let Some(closure_syntax) = method_member.value_syntax else {
                        continue;
                    };
                    let Some(self_decl) = method_facts
                        .decls
                        .iter()
                        .find(|d| d.name == "self" && d.owner_syntax == Some(closure_syntax))
                    else {
                        continue;
                    };
                    let self_members = method_facts
                        .members_of_owner_named(&self_decl.id, name.as_str())
                        .collect::<Vec<_>>();
                    if let Some(self_member_ref) = self_members.into_iter().next() {
                        let file_id = match &self_member_ref.id {
                            SemanticId::Member(key) => Some(key.file_id),
                            _ => None,
                        };
                        return Some(self.resolved_member(
                            Some(self_member_ref.id.clone()),
                            file_id,
                            owner,
                            member_use,
                        ));
                    }
                }
            }
        }

        // 4. Cross-file runtime members + require module export members.
        //    Expand multiple identities locally (avoids dependency cycles between tracked resolve_owner_set and type_of_member):
        //    Old-path owners take priority; non-public members or members with doc declarations win by score.
        let old_owner = self.resolve_owner(&owner);
        // P5b: candidate owners come from deterministic canonical owner
        // resolution instead of ad-hoc type/global/alias heuristics.
        let mut cross_owners: Vec<SemanticId> = Vec::new();
        if member_use.has_direct_owner() {
            for owner_id in self.analysis().resolve_owner_ids(&owner) {
                if let Some(raw) = self.analysis().owner_id_to_semantic_id(&owner_id)
                    && !cross_owners.contains(&raw)
                {
                    cross_owners.push(raw);
                }
            }
        }
        // Keep the raw owner itself for members stored under `Name` / `Decl` /
        // `Member` keys (global runtime members, local table members).
        if member_use.has_direct_owner() && !cross_owners.contains(&owner) {
            cross_owners.push(owner.clone());
        }
        if let Some(module_owner) = module_owner.as_ref()
            && !cross_owners.contains(module_owner)
        {
            cross_owners.push(module_owner.clone());
        }
        // Explicit, deterministic preference order (replaces the previous
        // numeric score). The key is intentionally orderable, not weighted:
        //   1. non-resolved owners before the raw owner (`old_owner`);
        //   2. non-public members before public ones;
        //   3. documented members before inferred ones;
        //   4. source/discovery order.
        let mut best: Option<((u8, u8, u8, usize), MemberRef)> = None;
        let mut candidate_index = 0;
        let mut consider = |resolved: &SemanticId, member: &MemberRef, def: &Member| {
            let key = (
                u8::from(old_owner.as_ref() == Some(resolved)),
                u8::from(def.visibility == VisibilityKind::Public),
                u8::from(def.doc_type_syntax.is_none()),
                candidate_index,
            );
            candidate_index += 1;
            if best.as_ref().is_none_or(|(best_key, _)| key < *best_key) {
                best = Some((key, member.clone()));
            }
        };
        if let Some(receiver) = &member_use.receiver {
            for member in self
                .members_of_receiver_key(receiver, &member_use.key)
                .iter()
            {
                if let Some(def) = self
                    .file_facts_of(member.file_id)
                    .and_then(|facts| facts.member_definition(&member.id))
                {
                    let mut member = member.clone();
                    member.id = def.id.clone();
                    consider(&def.owner, &member, def);
                }
            }
        }
        for resolved in &cross_owners {
            let members = self.members_of_owner_key(resolved, &member_use.key);
            for member in members.iter() {
                if let Some(def) = self
                    .file_facts_of(member.file_id)
                    .and_then(|facts| facts.member_by_id(&member.id))
                    .filter(|def| {
                        def.key == member_use.key
                            && !matches!(def.source, MemberSource::Runtime { .. })
                    })
                {
                    consider(resolved, member, def);
                }
            }
        }
        if let Some((_, member)) = best {
            return Some(self.resolved_member(
                Some(member.id),
                Some(member.file_id),
                owner,
                member_use,
            ));
        }

        // Inherited/cross-class members: `member_info` projects along parent types, enabled only for class types;
        // same-name member resolution on unions is left to flow narrowing to avoid breaking dynamic field tests on `Foo|Bar`.
        if let Some(prefix_ty) = prefix_ty.as_ref() {
            let is_class = match prefix_ty {
                LuaType::Ref(id) | LuaType::Def(id) => self
                    .type_def_of(id)
                    .is_some_and(|def| def.kind == TypeDefKind::Class),
                LuaType::Generic(generic) => self
                    .type_def_of(generic.get_base_type_id_ref())
                    .is_some_and(|def| def.kind == TypeDefKind::Class),
                _ => false,
            };
            if is_class {
                if let Some(info) = self.member_info(prefix_ty, &member_use.key)
                    && let Some(id) = info.id
                    && let Some(file_id) = info.file_id
                {
                    return Some(self.resolved_member(Some(id), Some(file_id), owner, member_use));
                }
            }
        }

        Some(self.resolved_member(None, None, owner, member_use))
    }

    /// The owner's member with this key that carries a `---@type`, in any file.
    fn typed_member_of_owner_key(
        &self,
        owner: &SemanticId,
        key: &LuaMemberKey,
    ) -> Option<MemberRef> {
        self.members_of_owner_key(owner, key)
            .iter()
            .find(|member| {
                self.file_facts_of(member.file_id)
                    .and_then(|facts| facts.member_by_id(&member.id))
                    .is_some_and(|member| member.doc_type_syntax.is_some())
            })
            .cloned()
    }

    /// Whether member access targets the runtime table bound to an enum, rather than
    /// a value of the enum type (enum values are scalars and own no runtime fields).
    fn enum_table_receiver_matches(&self, def: &TypeDef, member_use: &MemberUse) -> bool {
        let Some(receiver) = member_use.receiver.as_ref() else {
            return false;
        };
        if !receiver.keys.is_empty() {
            return false;
        }
        let Some(owner_syntax) = def.owner_syntax else {
            return false;
        };
        let Some(facts) = self.file_facts_of(def.file_id) else {
            return false;
        };
        facts
            .decls_by_owner_syntax(owner_syntax)
            .any(|decl| match &receiver.root {
                root if root == &decl.id => true,
                SemanticId::Name(name) => {
                    matches!(decl.kind, DeclKind::Global) && &decl.name == name
                }
                _ => false,
            })
    }

    /// `local M = require("mod")` / `require("mod")` -> module export declaration owner.
    ///
    /// Also follows simple local alias chains (`local N = M`) and parentheses so
    /// every alias form attaches members to the canonical module owner.
    pub(crate) fn require_module_owner(&self, index_expr: &LuaIndexExpr) -> Option<SemanticId> {
        let prefix = index_expr.get_prefix_expr()?;
        self.require_module_member_owner_of_expr(&prefix, 0)
    }

    /// Owner of the table/value a require-rooted expression points to.
    ///
    /// - direct `require("mod")` / alias `M` -> module export owner;
    /// - `M.sub` / `require("mod").sub` -> the `sub` member's table owner,
    ///   so `M.sub.foo` resolves `foo` against the nested table.
    fn require_module_member_owner_of_expr(
        &self,
        expr: &LuaExpr,
        depth: usize,
    ) -> Option<SemanticId> {
        if depth > 8 {
            return None;
        }
        match expr {
            LuaExpr::ParenExpr(paren) => {
                self.require_module_member_owner_of_expr(&paren.get_expr()?, depth + 1)
            }
            LuaExpr::IndexExpr(index_expr) => {
                let parent = self.require_module_member_owner_of_expr(
                    &index_expr.get_prefix_expr()?,
                    depth + 1,
                )?;
                let name = SmolStr::new(index_expr.get_index_key()?.get_path_part());
                let members = self.members_of_owner_named(&parent, name.as_str());
                let member = members.first()?;
                self.member_value_owner_of(&member)
                    .or_else(|| Some(member.id.clone()))
            }
            _ => {
                let module_file = self.require_module_file_of_expr(expr)?;
                self.module_export_owner_of(module_file)
            }
        }
    }

    /// Table/value owner behind a member definition, used for nested require paths.
    fn member_value_owner_of(&self, member: &MemberRef) -> Option<SemanticId> {
        let facts = self.file_facts_of(member.file_id)?;
        let member_def = facts.member_by_id(&member.id)?;
        let value_syntax = member_def.value_syntax?;
        let tree = self.syntax_tree_of(member.file_id)?;
        let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
        let value_expr = LuaExpr::cast(node)?;
        match value_expr {
            LuaExpr::TableExpr(table) => {
                Some(SemanticId::member(member.file_id, table.get_range()))
            }
            LuaExpr::NameExpr(name_expr) => {
                let name = name_expr.get_name_text()?;
                let decl =
                    facts.find_visible_decl_before_offset(&name, name_expr.get_position())?;
                Some(decl.id.clone())
            }
            _ => Some(member.id.clone()),
        }
    }

    /// Expression -> required module file.
    ///
    /// Supports `require("mod")`, `local M = require("mod"); M` and
    /// `local N = M` chains (depth-limited).
    pub(crate) fn require_module_file_of_expr(&self, expr: &LuaExpr) -> Option<FileId> {
        self.require_module_file_of_expr_inner(expr, 0)
    }

    fn require_module_file_of_expr_inner(&self, expr: &LuaExpr, depth: usize) -> Option<FileId> {
        if depth > 8 {
            return None;
        }
        match expr {
            LuaExpr::CallExpr(call) => self.require_module_file_of_call(call),
            LuaExpr::ParenExpr(paren) => {
                self.require_module_file_of_expr_inner(&paren.get_expr()?, depth + 1)
            }
            LuaExpr::NameExpr(name_expr) => {
                let decl = self.resolve_name(name_expr.get_position())?;
                let facts = self.file_facts()?;
                let decl = facts.decl_by_id(&decl)?;
                let value_syntax = decl.value_expr_syntax?;
                let tree = self.syntax_tree()?;
                let node = value_syntax.to_node_from_root(&tree.get_red_root())?;
                let value_expr = LuaExpr::cast(node)?;
                self.require_module_file_of_expr_inner(&value_expr, depth + 1)
            }
            _ => None,
        }
    }

    fn require_module_file_of_call(&self, call: &LuaCallExpr) -> Option<FileId> {
        let prefix = call.get_prefix_expr()?;
        let LuaExpr::NameExpr(name_expr) = prefix else {
            return None;
        };
        if name_expr.get_name_text().as_deref() != Some("require") {
            return None;
        }
        let arg = call.get_args_list()?.get_args().next()?;
        let module_name = match self.type_of_expr(arg.get_syntax_id()) {
            LuaType::StringConst(s) | LuaType::DocStringConst(s) => s.as_ref().to_string(),
            _ => return None,
        };
        self.module_file_of(&module_name)
    }

    fn module_export_owner_of(&self, module_file: FileId) -> Option<SemanticId> {
        let module_facts = self.file_facts_of(module_file)?;
        match &module_facts.module_export {
            ModuleExport::Decl { decl, .. } => Some(decl.clone()),
            ModuleExport::Expr { value_syntax } => {
                Some(SemanticId::member(module_file, value_syntax.get_range()))
            }
            _ => None,
        }
    }
}

/// Static member key of an index expression (`t.x`, `t["x"]`, `t[1]`).
fn static_index_member_key(key: &LuaIndexKey) -> Option<LuaMemberKey> {
    match key {
        LuaIndexKey::Name(name) => Some(LuaMemberKey::Name(name.get_name_text().into())),
        LuaIndexKey::String(string) => Some(LuaMemberKey::Name(string.get_value().into())),
        LuaIndexKey::Integer(integer) => match integer.get_number_value() {
            NumberResult::Int(value) => Some(LuaMemberKey::Integer(value)),
            _ => None,
        },
        _ => None,
    }
}

/// Owner types handled by `member::collect_members`; only for these can
/// `member_infos_with_key` authoritatively decide whether a visible member exists.
fn member_surface_is_enumerable(ty: &LuaType) -> bool {
    matches!(
        ty,
        LuaType::Ref(_)
            | LuaType::Def(_)
            | LuaType::TableConst(_)
            | LuaType::Object(_)
            | LuaType::Generic(_)
            | LuaType::String
            | LuaType::StringConst(_)
            | LuaType::DocStringConst(_)
            | LuaType::Intersection(_)
            | LuaType::Union(_)
    )
}
