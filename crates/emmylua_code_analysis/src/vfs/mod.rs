mod collect_workspace_files;
mod document;
mod file_id;
mod file_uri_handler;
mod loader;
mod virtual_url;

pub use collect_workspace_files::*;
pub use document::LuaDocument;
use emmylua_parser::{LineIndex, LuaParseError, LuaParser, LuaSyntaxTree};
pub use file_id::{FileId, InFiled, InvalidFileId, InvalidFileIdReason};
pub use file_uri_handler::{file_path_to_uri, uri_to_file_path};
use hashbrown::{HashMap, HashSet};
pub use loader::{LuaFileInfo, load_workspace_files, read_file_with_encoding};
use lsp_types::Uri;
use rowan::NodeCache;
use std::path::PathBuf;
use std::sync::Arc;
pub use virtual_url::VirtualUrlGenerator;

use crate::Emmyrc;

/// Number of mutable-file parses allowed before discarding the interning
/// `NodeCache`. The cache keeps every green node alive forever, so an
/// unbounded editing session would otherwise retain all intermediate trees.
const NODE_CACHE_PARSE_BUDGET: usize = 64;

/// Number of file-id slots in each dense chunk of the file table.
const FILE_CHUNK_SHIFT: usize = 12;
const FILE_CHUNK_SIZE: usize = 1 << FILE_CHUNK_SHIFT;
const FILE_CHUNK_MASK: usize = FILE_CHUNK_SIZE - 1;

#[derive(Debug)]
pub struct Vfs {
    /// Chunked dense file table indexed by `FileId.id`; removed slots become
    /// `FileId::VIRTUAL` tombstones. Chunking keeps the hot read path a pair
    /// of array indexes without forcing a large allocation when a fresh
    /// database starts above a reserved file-id watermark.
    files: Vec<Vec<FileData>>,
    protected_paths: HashSet<PathBuf>,
    next_file_id: u32,
    uri_map: HashMap<Uri, FileId>,
    path_map: HashMap<PathBuf, FileId>,
    emmyrc: Option<Arc<Emmyrc>>,
    node_cache: NodeCache,
    node_cache_parses: usize,
    #[cfg(test)]
    node_cache_resets: usize,
    #[cfg(test)]
    parse_count: usize,
}

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

impl Vfs {
    pub fn new() -> Self {
        Vfs {
            files: Vec::new(),
            protected_paths: HashSet::new(),
            next_file_id: 0,
            uri_map: HashMap::new(),
            path_map: HashMap::new(),
            emmyrc: None,
            node_cache: NodeCache::default(),
            node_cache_parses: 0,
            #[cfg(test)]
            node_cache_resets: 0,
            #[cfg(test)]
            parse_count: 0,
        }
    }

    pub(crate) fn file(&self, file_id: FileId) -> Option<&FileData> {
        self.file_slot(file_id)
            .filter(|file| file.file_id != FileId::VIRTUAL)
    }

    fn file_slot(&self, file_id: FileId) -> Option<&FileData> {
        let index = file_id.id as usize;
        self.files
            .get(index >> FILE_CHUNK_SHIFT)?
            .get(index & FILE_CHUNK_MASK)
    }

    fn file_slot_mut(&mut self, file_id: FileId) -> Option<&mut FileData> {
        let index = file_id.id as usize;
        self.files
            .get_mut(index >> FILE_CHUNK_SHIFT)?
            .get_mut(index & FILE_CHUNK_MASK)
    }

    pub(crate) fn file_ids(&self) -> Vec<FileId> {
        self.files
            .iter()
            .flat_map(|chunk| chunk.iter())
            .filter(|file| file.file_id != FileId::VIRTUAL)
            .map(|file| file.file_id)
            .collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.files
            .iter()
            .flat_map(|chunk| chunk.iter())
            .filter(|file| file.file_id != FileId::VIRTUAL)
            .count()
    }

    pub(crate) fn next_file_id(&self) -> u32 {
        self.next_file_id
    }

    pub(crate) fn set_next_file_id(&mut self, next: u32) {
        self.next_file_id = next;
    }

    #[cfg(test)]
    pub(crate) fn node_cache_resets(&self) -> usize {
        self.node_cache_resets
    }

    #[cfg(test)]
    pub(crate) fn parse_count(&self) -> usize {
        self.parse_count
    }

    pub(crate) fn protected_paths(&self) -> &HashSet<PathBuf> {
        &self.protected_paths
    }

    pub(crate) fn set_protected_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.protected_paths = paths.into_iter().collect();
    }

    pub(crate) fn lookup_by_path(&self, path: &PathBuf) -> Option<FileId> {
        self.path_map.get(path).copied()
    }

    pub(crate) fn lookup_by_uri(&self, uri: &Uri) -> Option<FileId> {
        self.uri_map.get(uri).cloned()
    }

    /// Inserts or replaces the file stored at `file_id`.
    ///
    /// A `uri` or `path` already owned by a *different* live file id is a
    /// conflict: the insertion is rejected and no state is changed, keeping
    /// the path/URI maps and the owning [`FileData`] in agreement. Returns
    /// `true` when the file was written.
    pub(crate) fn insert_at(
        &mut self,
        file_id: FileId,
        uri: Option<Uri>,
        path: Option<PathBuf>,
        text: String,
    ) -> bool {
        if file_id == FileId::VIRTUAL || file_id.id > FileId::MAX_ID {
            return false;
        }
        if let Some(uri) = &uri
            && self.uri_map.get(uri).is_some_and(|owner| *owner != file_id)
        {
            return false;
        }
        if let Some(path) = &path
            && self
                .path_map
                .get(path)
                .is_some_and(|owner| *owner != file_id)
        {
            return false;
        }

        let index = file_id.id as usize;
        let chunk_index = index >> FILE_CHUNK_SHIFT;
        let offset = index & FILE_CHUNK_MASK;
        if file_id.id >= self.next_file_id {
            self.next_file_id = file_id.id.saturating_add(1);
        }

        if let Some(old) = self
            .files
            .get(chunk_index)
            .and_then(|chunk| chunk.get(offset))
        {
            if let Some(old_uri) = &old.uri
                && self.uri_map.get(old_uri) == Some(&file_id)
            {
                self.uri_map.remove(old_uri);
            }
            if let Some(old_path) = &old.path
                && self.path_map.get(old_path) == Some(&file_id)
            {
                self.path_map.remove(old_path);
            }
        }

        let line_index = Arc::new(LineIndex::parse(&text));
        let protected = path
            .as_ref()
            .is_some_and(|path| self.protected_paths.contains(path));
        let tree = self.parse_with_cache(&text, protected);

        let file_data = FileData::new(file_id, uri, path, text, line_index, tree);
        if self.files.len() <= chunk_index {
            self.files.resize_with(chunk_index + 1, Vec::new);
        }
        let chunk = &mut self.files[chunk_index];
        if offset < chunk.len() {
            chunk[offset] = file_data;
        } else {
            chunk.resize_with(offset, || {
                FileData::new(
                    FileId::VIRTUAL,
                    None,
                    None,
                    "",
                    Arc::new(LineIndex::parse("")),
                    None,
                )
            });
            chunk.push(file_data);
        }

        let file = &self.files[chunk_index][offset];
        if let Some(uri) = &file.uri {
            self.uri_map.insert(uri.clone(), file_id);
        }
        if let Some(path) = &file.path {
            self.path_map.insert(path.clone(), file_id);
        }
        true
    }

    pub(crate) fn remove(&mut self, file_id: FileId) {
        if let Some(file_data) = self.file_slot(file_id) {
            let old_uri = file_data.uri.clone();
            let old_path = file_data.path.clone();
            if let Some(uri) = old_uri
                && self.uri_map.get(&uri) == Some(&file_id)
            {
                self.uri_map.remove(&uri);
            }
            if let Some(path) = old_path
                && self.path_map.get(&path) == Some(&file_id)
            {
                self.path_map.remove(&path);
            }
        }
        if let Some(file_data) = self.file_slot_mut(file_id) {
            file_data.file_id = FileId::VIRTUAL;
            file_data.uri = None;
            file_data.path = None;
            file_data.text = Arc::from("");
            file_data.line_index = Arc::new(LineIndex::parse(""));
            file_data.tree = None;
        }
    }

    fn allocate_id(&mut self) -> FileId {
        assert!(
            self.next_file_id <= FileId::MAX_ID,
            "file id space exhausted (max {})",
            FileId::MAX_ID
        );
        let id = FileId::new(self.next_file_id);
        self.next_file_id += 1;
        id
    }

    fn parse_with_cache(&mut self, text: &str, protected: bool) -> Option<Arc<LuaSyntaxTree>> {
        let emmyrc = self.emmyrc.clone()?;
        if !protected && self.node_cache_parses >= NODE_CACHE_PARSE_BUDGET {
            self.node_cache = NodeCache::default();
            self.node_cache_parses = 0;
            #[cfg(test)]
            {
                self.node_cache_resets += 1;
            }
        }
        if !protected {
            self.node_cache_parses += 1;
        }
        let parse_config = emmyrc.get_parse_config(&mut self.node_cache);
        #[cfg(test)]
        {
            self.parse_count += 1;
        }
        Some(Arc::new(LuaParser::parse(text, parse_config)))
    }

    pub(crate) fn allocate_file_id(&mut self) -> FileId {
        self.allocate_id()
    }

    pub(crate) fn line_index(&self, file_id: FileId) -> Option<&LineIndex> {
        self.file(file_id).map(|file| file.line_index.as_ref())
    }

    pub fn file_id(&mut self, uri: &Uri) -> FileId {
        self.get_file_id(uri).unwrap_or_else(|| self.allocate_id())
    }

    pub fn get_file_id(&self, uri: &Uri) -> Option<FileId> {
        self.lookup_by_uri(uri)
    }

    pub fn get_uri(&self, id: &FileId) -> Option<Uri> {
        self.file(*id).and_then(|file| file.uri.clone())
    }

    pub fn get_file_path(&self, id: &FileId) -> Option<&PathBuf> {
        self.file(*id).and_then(|file| file.path.as_ref())
    }

    pub fn set_file_content(&mut self, uri: &Uri, data: Option<String>) -> FileId {
        let fid = self.file_id(uri);

        if let Some(data) = data {
            let path = uri_to_file_path(uri);
            let _ = self.insert_at(fid, Some(uri.clone()), path, data);
        } else {
            self.remove(fid);
        }
        fid
    }

    pub fn remove_file(&mut self, uri: &Uri) -> Option<FileId> {
        let fid = self.get_file_id(uri)?;
        self.remove(fid);
        Some(fid)
    }

    pub fn update_config(&mut self, emmyrc: Arc<Emmyrc>) {
        self.emmyrc = Some(emmyrc);
        // Parser configuration (language version, special functions, enabled
        // extensions, ...) can change without the text changing. Reparse every
        // live file so no syntax tree built with the old configuration can
        // survive a configuration update.
        self.reparse_all();
    }

    /// Update configuration when the parser-relevant settings are unchanged.
    ///
    /// Existing syntax trees remain valid; semantic caches are still rebuilt
    /// by the database because resolution settings may have changed.
    pub(crate) fn update_config_without_reparse(&mut self, emmyrc: Arc<Emmyrc>) {
        self.emmyrc = Some(emmyrc);
    }

    fn reparse_all(&mut self) {
        self.node_cache = NodeCache::default();
        self.node_cache_parses = 0;
        for chunk_index in 0..self.files.len() {
            for offset in 0..self.files[chunk_index].len() {
                if self.files[chunk_index][offset].file_id == FileId::VIRTUAL {
                    continue;
                }
                let text = Arc::clone(&self.files[chunk_index][offset].text);
                let protected = self.files[chunk_index][offset]
                    .path
                    .as_ref()
                    .is_some_and(|path| self.protected_paths.contains(path));
                let tree = self.parse_with_cache(&text, protected);
                self.files[chunk_index][offset].tree = tree;
            }
        }
    }

    pub fn get_file_content(&self, id: &FileId) -> Option<&str> {
        self.file(*id).map(|file| file.text.as_ref())
    }

    pub fn get_document(&self, id: &FileId) -> Option<LuaDocument<'_>> {
        let file = self.file(*id)?;
        let path = file.path.as_ref()?;
        Some(LuaDocument::new(*id, path, &file.text, &file.line_index))
    }

    pub fn get_syntax_tree(&self, id: &FileId) -> Option<&LuaSyntaxTree> {
        self.file(*id).and_then(|file| file.tree.as_deref())
    }

    pub fn get_file_parse_error(&self, id: &FileId) -> Option<Vec<LuaParseError>> {
        let tree = self.get_syntax_tree(id)?;
        let errors = tree.get_errors();
        if errors.is_empty() {
            return None;
        }

        Some(errors.to_vec())
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.protected_paths.clear();
        self.next_file_id = 0;
        self.uri_map.clear();
        self.path_map.clear();
        self.emmyrc = None;
        self.node_cache = NodeCache::default();
        self.node_cache_parses = 0;
        #[cfg(test)]
        {
            self.node_cache_resets = 0;
            self.parse_count = 0;
        }
    }
}

/// Plain file data with its parsed line index / syntax tree.
#[derive(Debug, Clone)]
pub(crate) struct FileData {
    pub(crate) file_id: FileId,
    pub(crate) uri: Option<Uri>,
    pub(crate) path: Option<PathBuf>,
    pub(crate) text: Arc<str>,
    pub(crate) line_index: Arc<LineIndex>,
    pub(crate) tree: Option<Arc<LuaSyntaxTree>>,
}

impl FileData {
    pub(crate) fn new(
        file_id: FileId,
        uri: Option<Uri>,
        path: Option<PathBuf>,
        text: impl Into<Arc<str>>,
        line_index: Arc<LineIndex>,
        tree: Option<Arc<LuaSyntaxTree>>,
    ) -> Self {
        Self {
            file_id,
            uri,
            path,
            text: text.into(),
            line_index,
            tree,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn node_cache_is_rebuilt_after_bounded_mutable_parse_count() {
        let mut vfs = Vfs::new();
        vfs.update_config(Arc::new(Emmyrc::default()));
        let uri = Uri::from_str("file:///C:/emmylua-node-cache-test.lua").unwrap();

        for value in 0..(NODE_CACHE_PARSE_BUDGET * 4 + 3) {
            vfs.set_file_content(&uri, Some(format!("local value = {value}\n")));
        }

        assert!(
            vfs.node_cache_resets() >= 4,
            "NodeCache should be discarded periodically during a long edit session"
        );
        assert_eq!(
            vfs.get_file_content(&vfs.get_file_id(&uri).expect("file remains"))
                .map(str::to_owned),
            Some(format!(
                "local value = {}\n",
                NODE_CACHE_PARSE_BUDGET * 4 + 2
            ))
        );
    }

    #[test]
    fn removed_files_are_hidden_and_ids_are_not_reused() {
        let mut vfs = Vfs::new();
        vfs.update_config(Arc::new(Emmyrc::default()));
        let mut first_id = None;
        let mut last_id = None;

        for value in 0..1_000 {
            let uri = Uri::from_str(&format!("file:///C:/emmylua-vfs-{value}.lua")).unwrap();
            let file_id = vfs.set_file_content(&uri, Some(format!("local x = {value}")));
            if first_id.is_none() {
                first_id = Some(file_id);
            }
            last_id = Some(file_id);
            vfs.remove(file_id);
        }

        assert_eq!(vfs.len(), 0);
        assert!(vfs.file_ids().is_empty());
        assert!(vfs.get_file_content(&first_id.unwrap()).is_none());
        assert_eq!(vfs.next_file_id(), 1_000, "allocator ids stay monotonic");
        assert!(last_id.unwrap() > first_id.unwrap());
    }

    #[test]
    fn reserved_high_water_mark_accepts_the_first_file() {
        let mut vfs = Vfs::new();
        vfs.update_config(Arc::new(Emmyrc::default()));
        vfs.set_next_file_id(65_537);
        let uri = Uri::from_str("file:///C:/emmylua-reserved-watermark.lua").unwrap();

        let file_id = vfs.set_file_content(&uri, Some("local x = 1".to_string()));

        assert_eq!(file_id.id, 65_537);
        assert_eq!(vfs.get_file_id(&uri), Some(file_id));
        assert_eq!(vfs.get_file_content(&file_id), Some("local x = 1"));
        assert_eq!(vfs.file_ids(), vec![file_id]);
        assert_eq!(vfs.next_file_id(), 65_538);
    }
}
