pub(crate) mod def;
pub(crate) mod exports;
pub(crate) mod facade;
pub(crate) mod facts;
pub(crate) mod flow;
pub(crate) mod index;
pub(crate) mod inputs;
pub(crate) mod query;
pub(crate) mod types;
pub(crate) mod update;

#[cfg(test)]
mod tests;

use hashbrown::{HashMap, HashSet};
use itertools::Itertools;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use emmylua_parser::{LineIndex, LuaSyntaxTree, LuaVersionNumber};
use lsp_types::Uri;

use crate::vfs::file_path_to_uri;
use crate::vfs::{LuaDocument, Vfs};
use crate::{
    Emmyrc, FileData, FileId, SemanticModel, WorkspaceFolder, WorkspaceImport, uri_to_file_path,
};
pub use def::*;
use inputs::{WorkspaceRoot, language_level_to_version};
use serde::{Deserialize, Serialize};

pub(crate) use facade::{AnalysisView, FileView};
pub use facade::{MemberList, TypeDefList};
pub use update::{BatchChange, FileChange, UpdateSummary};

pub(crate) struct FileCache {
    facts: facts::FileFacts,
    flow: flow::FlowTree,
    exports: Arc<exports::FileExportContribution>,
    references: Arc<query::FileReferences>,
    /// Per-file module entry, replacing ModuleShard lookup during indexing.
    pub(crate) module_entry: Option<query::ModuleEntry>,
    /// Per-file deprecated facts, replacing DeprecatedShard lookup.
    pub(crate) deprecated: Arc<query::DeprecatedFileData>,
    /// Cached file -> owning workspace, so shard/index scans do not strip paths
    /// against all roots on every lookup.
    pub(crate) workspace_id: Option<WorkspaceId>,
}

pub struct SemanticDatabase {
    /// Unique identity for this database instance; a rebuilt database gets a
    /// new epoch even if its generation values overlap.
    revision_epoch: u64,
    revision_generation: u64,
    /// Bounded executor for parallel per-file queries.
    compute: crate::compute::Compute,
    // ── Plain config/data ──
    config: Option<Arc<Emmyrc>>,
    /// Main workspace root (used for require module name fallback).
    main_root: Option<PathBuf>,
    /// Registered workspace roots.
    workspace_roots: Arc<[WorkspaceRoot]>,

    /// Cached workspace ids derived from `workspace_roots` (always includes
    /// `Main`, which also owns files outside every root).
    ///
    /// Refreshed only when roots change, so hot query paths do not allocate a
    /// fresh `Vec`/sort on every call.
    all_workspace_ids: Arc<[WorkspaceId]>,
    /// Cached lookup order derived from `all_workspace_ids`
    /// (main -> library -> std -> remote; library registration order stays stable).
    workspace_lookup_order: Arc<[WorkspaceId]>,

    /// Plain VFS state independent of workspace/config inputs.
    vfs: Vfs,

    /// Per-file caches, kept together so file invalidation is one entry update.
    files: HashMap<FileId, FileCache>,

    /// Cached fallback root for module-name derivation when no workspace roots
    /// are registered. Recomputed only on full rebuilds.
    module_fallback_root: Option<PathBuf>,

    /// Plain merged workspace indexes (type/member/decl/module/reference).
    workspace_index: query::WorkspaceIndexCache,

    /// Reverse identity-level dependency index: key -> files that read it.
    dependency_index: HashMap<DependencyKey, HashSet<FileId>>,
}

impl Default for SemanticDatabase {
    fn default() -> Self {
        static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
        Self {
            revision_epoch: NEXT_EPOCH.fetch_add(1, Ordering::Relaxed),
            revision_generation: 0,
            compute: crate::compute::Compute::inline(),
            config: None,
            main_root: None,
            workspace_roots: Arc::from(Vec::<WorkspaceRoot>::new()),
            all_workspace_ids: Arc::from(vec![WorkspaceId::Main]),
            workspace_lookup_order: Arc::from(vec![WorkspaceId::Main]),
            vfs: Vfs::new(),
            files: HashMap::new(),
            module_fallback_root: None,
            workspace_index: query::WorkspaceIndexCache::new(),
            dependency_index: HashMap::new(),
        }
    }
}

/// Identifies one coherent database state.
///
/// `epoch` identifies the database instance and changes when a new database is
/// constructed (including rebuilds and panic recovery); `generation` increases
/// on every input mutation inside that database, including `clear()`. Captured
/// revisions can therefore reject both stale results and stale
/// `FileId`/`SemanticId` cache entries from an older database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SemanticRevision {
    pub epoch: u64,
    pub generation: u64,
}

impl SemanticRevision {
    pub fn epoch(self) -> u64 {
        self.epoch
    }

    pub fn generation(self) -> u64 {
        self.generation
    }
}

impl SemanticDatabase {
    pub fn revision(&self) -> SemanticRevision {
        SemanticRevision {
            epoch: self.revision_epoch,
            generation: self.revision_generation,
        }
    }

    pub fn is_current(&self, revision: &SemanticRevision) -> bool {
        revision.epoch == self.revision_epoch && revision.generation == self.revision_generation
    }

    pub fn owns_revision(&self, revision: &SemanticRevision) -> bool {
        revision.epoch == self.revision_epoch
    }

    pub(crate) fn bump_revision(&mut self) {
        self.revision_generation = self
            .revision_generation
            .checked_add(1)
            .expect("semantic revision overflow");
    }

    pub(crate) fn set_compute(&mut self, compute: crate::compute::Compute) {
        self.compute = compute;
    }

    pub(crate) fn file_data(&self, file_id: FileId) -> Option<&FileData> {
        self.vfs.file(file_id)
    }

    pub(crate) fn workspace_roots(&self) -> &Arc<[WorkspaceRoot]> {
        &self.workspace_roots
    }

    /// Recompute the module-name fallback root after a file add/remove.
    ///
    /// With registered workspace roots the fallback is unused. Otherwise the
    /// fallback is either the explicit `main_root` or the common parent of all
    /// files. File add/remove is rare compared to file edits; edits never call
    /// this because the file id is already registered.
    fn refresh_module_fallback_root(&mut self) {
        if !self.workspace_roots.is_empty() {
            self.module_fallback_root = None;
            return;
        }
        if let Some(root) = &self.main_root {
            self.module_fallback_root = Some(root.clone());
            return;
        }
        let paths: Vec<PathBuf> = self
            .vfs
            .file_ids()
            .into_iter()
            .filter_map(|file_id| self.vfs.file(file_id))
            .filter_map(|file| file.path.clone())
            .collect();
        self.module_fallback_root = query::common_path_root(&paths);
    }

    pub(crate) fn module_fallback_root(&self) -> Option<PathBuf> {
        self.module_fallback_root.clone()
    }

    pub(crate) fn file_cache(&self, file_id: FileId) -> Option<&FileCache> {
        self.files.get(&file_id)
    }

    pub(crate) fn file_facts_of(&self, file_id: FileId) -> Option<&facts::FileFacts> {
        self.file_cache(file_id).map(|cache| &cache.facts)
    }

    pub(crate) fn flow_tree_of(&self, file_id: FileId) -> Option<&flow::FlowTree> {
        self.file_cache(file_id).map(|f| &f.flow)
    }

    pub(crate) fn file_exports_of(
        &self,
        file_id: FileId,
    ) -> Option<&exports::FileExportContribution> {
        match self.file_cache(file_id) {
            Some(cache) => Some(cache.exports.as_ref()),
            None => None,
        }
    }

    pub(crate) fn syntax_tree_of(&self, file_id: FileId) -> Option<&LuaSyntaxTree> {
        self.vfs.get_syntax_tree(&file_id)
    }

    #[allow(unused)]
    pub(crate) fn file_module_entry_of(&self, file_id: FileId) -> Option<&query::ModuleEntry> {
        self.file_cache(file_id)
            .and_then(|cache| cache.module_entry.as_ref())
    }

    #[allow(unused)]
    pub(crate) fn file_deprecated_of(&self, file_id: FileId) -> Option<&query::DeprecatedFileData> {
        self.file_cache(file_id)
            .map(|cache| cache.deprecated.as_ref())
    }

    pub(crate) fn workspace_index_cache(&self) -> &query::WorkspaceIndexCache {
        &self.workspace_index
    }
}

fn compute_workspace_ids(roots: &[WorkspaceRoot]) -> Vec<WorkspaceId> {
    // Several roots can belong to the same logical workspace (notably MAIN).
    // Aggregate each workspace index once, preserving registration order.
    let mut ids: Vec<WorkspaceId> = roots.iter().map(|root| root.id).unique().collect();
    if !ids.contains(&WorkspaceId::Main) {
        ids.push(WorkspaceId::Main);
    }
    ids
}

fn compute_workspace_lookup_order(ids: &[WorkspaceId]) -> Vec<WorkspaceId> {
    let mut ordered = ids.to_vec();
    ordered.sort_by_key(|ws_id| {
        if ws_id.is_main() {
            0
        } else if ws_id.is_library() {
            1
        } else if ws_id.is_std() {
            2
        } else {
            3
        }
    });
    ordered
}

impl fmt::Debug for SemanticDatabase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SemanticDatabase")
            .field("file_count", &self.vfs.len())
            .field("has_config", &self.config.is_some())
            .finish()
    }
}

impl SemanticDatabase {
    pub fn new() -> Self {
        Self::default()
    }

    fn set_workspace_roots(&mut self, roots: Arc<[WorkspaceRoot]>) {
        self.workspace_roots = roots;
        self.refresh_workspace_id_caches();
    }

    /// Recompute the cached workspace id list / lookup order.
    fn refresh_workspace_id_caches(&mut self) {
        let ids = compute_workspace_ids(&self.workspace_roots);
        self.workspace_lookup_order = Arc::from(compute_workspace_lookup_order(&ids));
        self.all_workspace_ids = Arc::from(ids);
    }

    pub(crate) fn all_workspace_ids(&self) -> &[WorkspaceId] {
        &self.all_workspace_ids
    }

    pub(crate) fn workspace_lookup_order(&self) -> &[WorkspaceId] {
        &self.workspace_lookup_order
    }

    /// Rebuild every per-file cache and shard cache from the current inputs.
    ///
    /// All reads are pure map lookups after this; writes are the only place where
    /// caches are populated.
    fn rebuild_all_caches(&mut self) {
        update::rebuild_all_caches(self);
    }

    fn rebuild_file_after_write(
        &mut self,
        file_id: FileId,
        old_workspace: Option<WorkspaceId>,
        metadata_changed: bool,
        old_module_entry: Option<query::ModuleEntry>,
    ) -> bool {
        update::rebuild_file_after_write(
            self,
            file_id,
            old_workspace,
            metadata_changed,
            old_module_entry,
        )
    }

    fn rebuild_file_after_remove(
        &mut self,
        file_id: FileId,
        old_workspace: Option<WorkspaceId>,
        old_exports: Option<Arc<exports::FileExportContribution>>,
        old_references: Option<Arc<query::FileReferences>>,
        old_module_entry: Option<query::ModuleEntry>,
    ) {
        update::rebuild_file_after_remove(
            self,
            file_id,
            old_workspace,
            old_exports,
            old_references,
            old_module_entry,
        );
    }

    fn reset_file_facts_cache(&mut self) {
        self.rebuild_all_caches();
    }

    /// Remove a file from the workspace file list and VFS snapshot.
    fn workspace_remove_file(&mut self, file_id: FileId) {
        self.bump_revision();
        let old_workspace = self.workspace_id_of(file_id);
        let old_module_entry = if self.file_facts_of(file_id).is_some() {
            query::build_module_entry(self, file_id)
        } else {
            None
        };
        let (old_exports, old_references) = match self.files.remove(&file_id) {
            Some(cache) => (Some(cache.exports), Some(cache.references)),
            None => (None, None),
        };
        self.vfs.remove(file_id);
        self.rebuild_file_after_remove(
            file_id,
            old_workspace,
            old_exports,
            old_references,
            old_module_entry,
        );
    }

    // ---- Config ----

    pub(crate) fn update_config(&mut self, emmyrc: Arc<Emmyrc>) {
        self.vfs.update_config(emmyrc.clone());
        self.config = Some(emmyrc);
        self.reset_file_facts_cache();
    }

    /// Update configuration whose parser-relevant fields are unchanged.
    ///
    /// Syntax trees are kept; derived semantic caches still rebuild because
    /// resolution settings (module patterns, visibility, etc.) can affect them.
    pub(crate) fn update_config_without_reparse(&mut self, emmyrc: Arc<Emmyrc>) {
        self.vfs.update_config_without_reparse(emmyrc.clone());
        self.config = Some(emmyrc);
        self.reset_file_facts_cache();
    }

    /// Main workspace root (used for require module name derivation).
    #[cfg(test)]
    pub(crate) fn update_main_root(&mut self, root: PathBuf) {
        self.main_root = Some(root);
        // The fallback root participates in module-entry derivation, so rebuild
        // module shards/indexes instead of leaving cached entries stale.
        self.reset_file_facts_cache();
    }

    pub fn main_root(&self) -> Option<PathBuf> {
        self.main_root.clone()
    }

    pub(crate) fn strict_array_index(&self) -> bool {
        self.config
            .as_ref()
            .map(|config| config.strict.array_index)
            .unwrap_or(true)
    }

    /// Run `f` for every workspace file on scoped worker threads.
    ///
    /// Each worker creates its own `SemanticModel` view over the shared read-only
    /// `SemanticDatabase`; `f` must be `Sync` because it is invoked concurrently.
    pub fn parallel_for_each_file<F>(&self, f: F)
    where
        F: Fn(FileId, &SemanticModel<'_>) + Sync,
    {
        let file_ids: Vec<FileId> = self.file_ids().to_vec();
        let compute = self.compute.clone();
        compute.scope(|scope| {
            for file_id in file_ids {
                let f = &f;
                scope.spawn(move || {
                    let model = SemanticModel::new(self, file_id);
                    f(file_id, &model);
                });
            }
        });
    }

    /// Register the built-in std workspace root.
    pub(crate) fn add_std_workspace(&mut self, root: PathBuf) {
        let mut roots = self.workspace_roots.to_vec();
        roots.retain(|root_entry| !root_entry.id.is_std());
        roots.push(WorkspaceRoot {
            id: WorkspaceId::Std,
            root,
            import: WorkspaceImport::All,
        });
        self.set_workspace_roots(Arc::from(roots));
        self.reset_file_facts_cache();
    }

    /// Register a main workspace root without discarding previously registered roots.
    pub(crate) fn add_main_workspace(&mut self, root: PathBuf) {
        let main_root_changed = self.main_root.as_deref() != Some(root.as_path());
        self.main_root = Some(root.clone());
        let mut roots = self.workspace_roots.to_vec();
        let already_registered = roots
            .iter()
            .any(|entry| entry.id.is_main() && entry.root == root);
        if already_registered && !main_root_changed {
            return;
        }
        if !already_registered {
            roots.push(WorkspaceRoot {
                id: WorkspaceId::Main,
                root,
                import: WorkspaceImport::All,
            });
            self.set_workspace_roots(Arc::from(roots));
        }
        self.reset_file_facts_cache();
    }

    /// Register a library workspace (allocates a new `WorkspaceId`).
    pub(crate) fn add_library_workspace(&mut self, workspace: &WorkspaceFolder) {
        let mut roots = self.workspace_roots.to_vec();
        let mut last_lib_id = 0;
        for root in &roots {
            if let WorkspaceId::Library(id) = root.id {
                if id > last_lib_id {
                    last_lib_id = id;
                }
            }
        }
        let id = WorkspaceId::Library(last_lib_id + 1);
        roots.push(WorkspaceRoot {
            id,
            root: workspace.root.clone(),
            import: workspace.import.clone(),
        });
        self.set_workspace_roots(Arc::from(roots));
        self.reset_file_facts_cache();
    }

    /// Keep only the std workspace (clear main/library before reload).
    pub(crate) fn clear_non_std_workspaces(&mut self) {
        let roots: Vec<WorkspaceRoot> = self
            .workspace_roots
            .iter()
            .filter(|root_entry| root_entry.id.is_std())
            .cloned()
            .collect();
        // The cached explicit main root must not survive clearing the main
        // workspace, otherwise module name fallback still points at it.
        self.main_root = None;
        self.set_workspace_roots(Arc::from(roots));
        self.reset_file_facts_cache();
    }

    /// Add paths that workspace reload must preserve (e.g. bundled std lib).
    pub(crate) fn add_protected_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut set = self.vfs.protected_paths().clone();
        set.extend(paths);
        self.vfs.set_protected_paths(set);
    }

    /// Currently protected paths (loaded std lib etc.).
    pub fn protected_paths(&self) -> &HashSet<PathBuf> {
        self.vfs.protected_paths()
    }

    /// Current configured runtime version (used for `---@version` visibility).
    pub fn lua_version(&self) -> Option<LuaVersionNumber> {
        self.config
            .as_ref()
            .map(|config| language_level_to_version(config.get_language_level()))
    }

    pub(crate) fn allocate_file_id(&mut self) -> FileId {
        self.vfs.allocate_file_id()
    }

    /// Next file id the allocator would hand out.
    pub fn file_id_high_water_mark(&self) -> u32 {
        self.vfs.next_file_id()
    }

    /// Raises the allocator high-water mark so ids below `next` are never
    /// reused. Lower values are ignored.
    pub fn reserve_file_ids_from(&mut self, next: u32) {
        let next = next.min(FileId::MAX_ID.saturating_add(1));
        if next > self.vfs.next_file_id() {
            self.vfs.set_next_file_id(next);
        }
    }

    pub fn lookup_file_id(&self, uri: &Uri) -> Option<FileId> {
        if let Some(path) = uri_to_file_path(uri)
            && let Some(id) = self.vfs.lookup_by_path(&path)
        {
            return Some(id);
        }
        self.vfs.lookup_by_uri(uri)
    }

    pub fn file_uri(&self, file_id: FileId) -> Option<Uri> {
        self.vfs.file(file_id).and_then(|file| file.uri.clone())
    }

    pub fn file_path(&self, file_id: FileId) -> Option<PathBuf> {
        self.vfs.file(file_id).and_then(|file| file.path.clone())
    }

    // ---- File management ----

    /// Update many files and rebuild derived caches once. Used for workspace
    /// loading / batch watcher updates to avoid O(N^2) incremental rebuilds.
    pub(crate) fn set_files(
        &mut self,
        files: Vec<(Uri, Option<String>)>,
    ) -> (Vec<FileId>, UpdateSummary) {
        // A batch is a sequence of edits for the same URI: keep the final
        // requested state for each URI, while preserving first-seen order for
        // the returned ids. Counts below therefore reflect actual files, not
        // raw input entries.
        let mut unique: Vec<(Uri, Option<String>)> = Vec::new();
        let mut positions: HashMap<Uri, usize> = HashMap::new();
        for (uri, text) in files {
            if let Some(&index) = positions.get(&uri) {
                unique[index].1 = text;
            } else {
                positions.insert(uri.clone(), unique.len());
                unique.push((uri, text));
            }
        }

        let mut file_ids = Vec::with_capacity(unique.len());
        let mut updated = 0usize;
        let mut removed = 0usize;
        // Existing-file content edits are the common batch shape (multiple
        // watched files, formatted buffers): apply the same incremental path
        // as single-file writes instead of rebuilding the whole workspace.
        if !unique.is_empty()
            && unique
                .iter()
                .all(|(uri, text)| text.is_some() && self.lookup_file_id(uri).is_some())
        {
            let mut file_ids = Vec::with_capacity(unique.len());
            let mut updated = 0usize;
            let mut full_rebuild = false;
            for (uri, text) in unique {
                let Some(text) = text else {
                    continue;
                };
                let file_id = self
                    .lookup_file_id(&uri)
                    .expect("incremental batch entries were checked as existing");
                let path = uri_to_file_path(&uri);
                if let Some(was_full_rebuild) = self.set_file_inner(file_id, path, Some(uri), text)
                {
                    updated += 1;
                    full_rebuild |= was_full_rebuild;
                    file_ids.push(file_id);
                }
            }
            return (
                file_ids,
                UpdateSummary {
                    updated,
                    removed: 0,
                    full_rebuild,
                },
            );
        }

        let mut changed = false;
        for (uri, text) in unique {
            let existing = self.lookup_file_id(&uri);
            match text {
                Some(text) => {
                    let file_id = existing.unwrap_or_else(|| self.vfs.allocate_file_id());
                    let path = uri_to_file_path(&uri);
                    if self.vfs.insert_at(file_id, Some(uri), path, text) {
                        updated += 1;
                        changed = true;
                        file_ids.push(file_id);
                    }
                }
                None => {
                    if let Some(file_id) = existing {
                        self.vfs.remove(file_id);
                        removed += 1;
                        changed = true;
                        file_ids.push(file_id);
                    }
                }
            }
        }
        if changed {
            self.rebuild_all_caches();
        }
        (
            file_ids,
            UpdateSummary {
                updated,
                removed,
                full_rebuild: changed,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn set_file_content(&mut self, uri: &Uri, text: Option<String>) -> FileId {
        let fid = self
            .lookup_file_id(uri)
            .unwrap_or_else(|| self.vfs.allocate_file_id());
        if let Some(text) = text {
            let path = uri_to_file_path(uri);
            let _ = self.set_file_inner(fid, path, Some(uri.clone()), text);
        } else {
            self.remove_file_inner(fid);
        }
        fid
    }

    #[cfg(test)]
    pub(crate) fn set_file(&mut self, file_id: FileId, path: Option<PathBuf>, text: String) {
        let uri = path.as_ref().and_then(file_path_to_uri);
        let _ = self.set_file_inner(file_id, path, uri, text);
    }

    fn set_file_inner(
        &mut self,
        file_id: FileId,
        path: Option<PathBuf>,
        uri: Option<Uri>,
        text: String,
    ) -> Option<bool> {
        let old_path = self.vfs.file(file_id).and_then(|file| file.path.clone());
        let old_uri = self.vfs.file(file_id).and_then(|file| file.uri.clone());
        let old_workspace = self.workspace_id_of(file_id);
        let old_module_entry = if self.file_facts_of(file_id).is_some() {
            query::build_module_entry(self, file_id)
        } else {
            None
        };
        let metadata_changed = old_path != path || old_uri != uri;
        if !self.vfs.insert_at(file_id, uri, path, text) {
            return None;
        }
        self.bump_revision();
        Some(self.rebuild_file_after_write(
            file_id,
            old_workspace,
            metadata_changed,
            old_module_entry,
        ))
    }

    /// Reload the workspace file set while preserving existing FileIds and protected files.
    ///
    /// This updates VFS in place and rebuilds derived caches once, instead of cloning
    /// the whole `FileData` table and rebuilding VFS from scratch.
    pub(crate) fn reload_workspace_files(
        &mut self,
        files: Vec<(PathBuf, Option<String>)>,
        open_files: Vec<(Uri, String)>,
    ) -> Vec<Uri> {
        let open_paths: HashSet<PathBuf> = open_files
            .iter()
            .filter_map(|(uri, _)| uri_to_file_path(uri))
            .collect();
        let mut kept_paths = open_paths.clone();
        // A `(path, None)` entry removes the file, so its URI must be reported
        // as stale just like a path that disappeared from the listing.
        kept_paths.extend(
            files
                .iter()
                .filter(|(_, text)| text.is_some())
                .map(|(path, _)| path.clone()),
        );
        kept_paths.extend(self.vfs.protected_paths().iter().cloned());

        let old_entries: Vec<(FileId, Option<PathBuf>, Option<Uri>)> = self
            .vfs
            .file_ids()
            .into_iter()
            .filter_map(|file_id| {
                self.vfs
                    .file(file_id)
                    .map(|file| (file_id, file.path.clone(), file.uri.clone()))
            })
            .collect();

        let stale_uris: Vec<Uri> = old_entries
            .iter()
            .filter_map(|(_, path, _)| {
                let path = path.as_ref()?;
                if kept_paths.contains(path) {
                    None
                } else {
                    file_path_to_uri(path)
                }
            })
            .collect();

        let mut removals: Vec<FileId> = old_entries
            .iter()
            .filter_map(|(file_id, path, _)| {
                let path = path.as_ref()?;
                (!kept_paths.contains(path)).then_some(*file_id)
            })
            .collect();

        let mut path_to_id: HashMap<PathBuf, FileId> = old_entries
            .iter()
            .filter_map(|(file_id, path, _)| path.clone().map(|path| (path, *file_id)))
            .collect();

        let mut inserts: Vec<(FileId, Option<PathBuf>, Option<Uri>, String)> = Vec::new();
        for (path, text) in files
            .into_iter()
            .filter(|(path, _)| !open_paths.contains(path))
        {
            let uri = file_path_to_uri(&path);
            let file_id = path_to_id.get(&path).copied();
            if let Some(text) = text {
                let file_id = file_id.unwrap_or_else(|| self.vfs.allocate_file_id());
                path_to_id.insert(path.clone(), file_id);
                inserts.push((file_id, Some(path), uri, text));
            } else if let Some(file_id) = file_id {
                if !removals.contains(&file_id) {
                    removals.push(file_id);
                }
                path_to_id.remove(&path);
            }
        }

        for (uri, text) in open_files {
            let path = uri_to_file_path(&uri);
            let file_id = self
                .lookup_file_id(&uri)
                .or_else(|| path.as_ref().and_then(|path| path_to_id.get(path).copied()))
                .unwrap_or_else(|| self.vfs.allocate_file_id());
            if let Some(path) = &path {
                path_to_id.insert(path.clone(), file_id);
            }
            inserts.push((file_id, path, Some(uri), text));
        }

        let changed = !removals.is_empty() || !inserts.is_empty();
        for file_id in removals {
            self.vfs.remove(file_id);
        }
        for (file_id, path, uri, text) in inserts {
            self.vfs.insert_at(file_id, uri, path, text);
        }
        if changed {
            self.rebuild_all_caches();
        }

        stale_uris
    }

    #[cfg(test)]
    pub(crate) fn remove_file(&mut self, file_id: FileId) {
        self.remove_file_inner(file_id);
    }

    fn remove_file_inner(&mut self, file_id: FileId) {
        self.workspace_remove_file(file_id);
    }

    /// Remove all registered workspaces, files and derived caches.
    ///
    /// The current [`Emmyrc`] configuration is retained and rebound to the
    /// fresh VFS, so files written after `clear()` are parsed with the same
    /// parser configuration. File ids from before the clear are no longer
    /// valid; register files again before querying them.
    pub fn clear(&mut self) {
        self.workspace_roots = Arc::from(Vec::<WorkspaceRoot>::new());
        self.all_workspace_ids = Arc::from(vec![WorkspaceId::Main]);
        self.workspace_lookup_order = Arc::from(vec![WorkspaceId::Main]);
        self.main_root = None;
        // Keep the allocator high-water mark monotonic across clear: old
        // FileIds/SemanticIds must not silently start addressing new files.
        let next_file_id = self.vfs.next_file_id();
        self.vfs = Vfs::new();
        self.vfs.set_next_file_id(next_file_id);
        if let Some(config) = &self.config {
            self.vfs.update_config(config.clone());
        }
        self.files = HashMap::new();

        self.module_fallback_root = None;
        self.workspace_index = query::WorkspaceIndexCache::new();
        self.dependency_index = HashMap::new();
        self.rebuild_all_caches();
    }

    /// Current VFS snapshot (immutable, shareable across threads).
    pub(crate) fn vfs(&self) -> &Vfs {
        &self.vfs
    }

    pub fn file_ids(&self) -> Vec<FileId> {
        self.vfs.file_ids()
    }

    /// Main workspace file list.
    pub fn main_workspace_file_ids(&self) -> Vec<FileId> {
        let has_roots = !self.workspace_roots().is_empty();
        if !has_roots {
            // Keep old behavior when no roots are registered: treat all files as main.
            return self.vfs.file_ids();
        }
        self.vfs
            .file_ids()
            .iter()
            .copied()
            .filter(|&file_id| self.workspace_id_of(file_id).is_some_and(|id| id.is_main()))
            .collect()
    }

    pub fn std_workspace_file_ids(&self) -> Vec<FileId> {
        self.vfs
            .file_ids()
            .iter()
            .copied()
            .filter(|&file_id| self.workspace_id_of(file_id).is_some_and(|id| id.is_std()))
            .collect()
    }

    pub fn library_workspace_file_ids(&self) -> Vec<FileId> {
        self.vfs
            .file_ids()
            .iter()
            .copied()
            .filter(|&file_id| {
                self.workspace_id_of(file_id)
                    .is_some_and(|id| id.is_library())
            })
            .collect()
    }

    pub fn get_file_text(&self, file_id: FileId) -> Option<&str> {
        self.vfs.file(file_id).map(|file| file.text.as_ref())
    }

    /// Per-file line index from the VFS.
    pub fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        self.vfs.line_index(file_id)
    }

    /// Document view borrowed from the VFS.
    pub fn document(&self, file_id: FileId) -> Option<LuaDocument<'_>> {
        self.vfs.get_document(&file_id)
    }

    // ── Input accessors (for tracked layer / facade) ──

    pub(crate) fn config(&self) -> Option<&Emmyrc> {
        self.config.as_deref()
    }

    // ── Facade ──

    /// Module name → module file (for require resolution and handlers such as document_link).
    pub fn module_file_of(&self, module_name: &str) -> Option<FileId> {
        self.analysis().module_file_of(module_name)
    }

    /// Module lookup relative to the caller's configured source root.
    pub fn module_file_from(&self, module_name: &str, caller: FileId) -> Option<FileId> {
        self.analysis().module_file_from(module_name, caller)
    }

    /// Canonical name and explicitly mapped aliases used in require completion.
    pub fn module_names_of(&self, file_id: FileId) -> Vec<String> {
        let Some(entry) = self
            .file_cache(file_id)
            .and_then(|cache| cache.module_entry.as_ref())
        else {
            return Vec::new();
        };
        std::iter::once(&entry.full_module_name)
            .chain(entry.aliases.iter())
            .map(ToString::to_string)
            .collect()
    }

    // ── Reference index ──

    /// All use sites of a declaration (Decl) (cross-file, aggregated through sharded reference index).
    pub fn decl_reference_ranges(&self, decl: &SemanticId) -> Vec<(FileId, rowan::TextRange)> {
        let Some(_config) = self.config() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &ws_id in self.all_workspace_ids() {
            let index = query::workspace_reference_index_for(self, ws_id);
            if let Some(ranges) = index.decl_refs.get(decl) {
                out.extend(ranges.iter().copied());
            }
        }
        out
    }

    /// All use sites of a member (Member) (cross-file, aggregated through sharded reference index).
    pub fn member_reference_ranges(&self, member: &SemanticId) -> Vec<(FileId, rowan::TextRange)> {
        let Some(_config) = self.config() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &ws_id in self.all_workspace_ids() {
            let index = query::workspace_reference_index_for(self, ws_id);
            if let Some(ranges) = index.member_refs.get(member) {
                out.extend(ranges.iter().copied());
            }
        }
        out
    }

    /// All definition sites of a member (Member) (cross-file, aggregated through sharded reference index).
    pub fn member_definition_ranges(&self, member: &SemanticId) -> Vec<(FileId, rowan::TextRange)> {
        let Some(_config) = self.config() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &ws_id in self.all_workspace_ids() {
            let index = query::workspace_reference_index_for(self, ws_id);
            if let Some(ranges) = index.member_defs.get(member) {
                out.extend(ranges.iter().copied());
            }
        }
        out
    }

    /// File → owning workspace id.
    pub fn workspace_id_of(&self, file_id: FileId) -> Option<WorkspaceId> {
        query::file_workspace_id(self, file_id)
    }

    pub fn is_std_file(&self, file_id: FileId) -> bool {
        self.workspace_id_of(file_id).is_some_and(|id| id.is_std())
    }

    pub fn is_main_file(&self, file_id: FileId) -> bool {
        self.workspace_id_of(file_id).is_some_and(|id| id.is_main())
    }

    pub fn is_library_file(&self, file_id: FileId) -> bool {
        self.workspace_id_of(file_id)
            .is_some_and(|id| id.is_library())
    }

    /// File → semantic module info (equivalent to ModuleIndex).
    pub fn module_info_of(&self, file_id: FileId) -> Option<ModuleInfo> {
        let ws_id = query::file_workspace_id(self, file_id).unwrap_or(WorkspaceId::Main);
        let index = query::workspace_module_index_for(self, ws_id);
        let mut info = index.module_info(file_id)?;
        if let Some(shell) = self.analysis().module_export_type(file_id) {
            info.export_type = Some(self.analysis().type_shell_lua(file_id, &shell));
        }
        Some(info)
    }

    /// Module path → module tree node id (empty path returns the root node).
    pub fn module_node(&self, module_path: &str) -> Option<ModuleNodeId> {
        for &ws_id in self.all_workspace_ids() {
            let index = query::workspace_module_index_for(self, ws_id);
            if let Some(node_id) = index.find_module_node(module_path) {
                return Some(node_id);
            }
        }
        None
    }

    /// Module tree node details.
    pub fn module_node_info(&self, node_id: ModuleNodeId) -> Option<ModuleNode> {
        let _config = self.config()?;
        let index = query::workspace_module_index_for(self, node_id.workspace_id);
        index.module_node(node_id).cloned()
    }

    /// File id list under a module tree node.
    pub fn module_node_file_ids(&self, node_id: ModuleNodeId) -> Vec<FileId> {
        let Some(_config) = self.config() else {
            return Vec::new();
        };
        let index = query::workspace_module_index_for(self, node_id.workspace_id);
        index
            .module_file_ids(node_id)
            .map(|ids| ids.to_vec())
            .unwrap_or_default()
    }

    /// File → module name (relative to owning workspace root, for auto-require).
    pub fn module_name_of(&self, file_id: FileId) -> Option<String> {
        let path = self.file_path(file_id)?;
        self.module_name_from_path(&path)
    }

    /// Path → module name (relative to owning workspace root).
    pub fn module_name_from_path(&self, path: &std::path::Path) -> Option<String> {
        let roots = self.workspace_roots();
        if let Some((_, root)) = query::find_workspace_root(roots.as_ref(), path)
            && let Some(name) = query::module_name_from_path(path, Some(&root))
        {
            return Some(name.to_string());
        }
        let root = self.main_root.as_deref();
        query::module_name_from_path(path, root).map(|name| name.to_string())
    }

    /// Query facade (crate-internal: used by semantic_model and tests).
    pub(crate) fn analysis(&self) -> AnalysisView<'_> {
        AnalysisView::new(self)
    }
}
