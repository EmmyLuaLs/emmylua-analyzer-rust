//! Workspace member index: owner -> member references.

use hashbrown::{HashMap, HashSet};
use std::sync::Arc;

use smol_str::SmolStr;

use crate::semantic_db::SemanticDatabase;
use crate::semantic_db::def::{LuaMemberKey, MemberPathKey, MemberRef, OwnerId, SemanticId};
use crate::semantic_db::exports::FileExports;
use crate::semantic_db::query::file_matches_workspace_id;
use crate::{FileId, WorkspaceId};

/// Workspace-level member index: owner -> member references.
///
/// Each owner bucket keeps the declarations in source order, so overloads stay
/// stable, and a per-file key list makes remove/add O(file contribution).
///
/// Aggregate lists (`all` / `by_name`) are stored as `Arc<[MemberRef]>` and
/// rebuilt once per owner after a file add/remove batch; queries clone the
/// `Arc` instead of re-collecting the bucket on every call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OwnerMembers {
    by_id: HashMap<SemanticId, MemberRef>,
    by_key_ids: HashMap<LuaMemberKey, Vec<SemanticId>>,
    order: Vec<SemanticId>,
    all: Arc<[MemberRef]>,
    by_key: HashMap<LuaMemberKey, Arc<[MemberRef]>>,
}

impl OwnerMembers {
    fn insert(&mut self, member_id: SemanticId, member: MemberRef, key: LuaMemberKey) -> bool {
        if self.by_id.contains_key(&member_id) {
            return false;
        }
        self.by_id.insert(member_id.clone(), member);
        self.order.push(member_id.clone());
        if !key.is_none() {
            self.by_key_ids.entry(key).or_default().push(member_id);
        }
        true
    }

    /// Remove a batch of members belonging to one file from this owner bucket.
    ///
    /// Removing members one by one used to scan `order` and every named bucket
    /// for each id, making a file with k members O(k²). Batch removal scans the
    /// bucket once after the O(1) `by_id` removals.
    fn remove_many(&mut self, member_ids: &HashSet<SemanticId>) -> bool {
        let mut removed_any = false;
        for member_id in member_ids {
            removed_any |= self.by_id.remove(member_id).is_some();
        }
        if !removed_any {
            return false;
        }
        self.order.retain(|id| self.by_id.contains_key(id));
        for member_ids in self.by_key_ids.values_mut() {
            member_ids.retain(|id| self.by_id.contains_key(id));
        }
        self.by_key_ids
            .retain(|_, member_ids| !member_ids.is_empty());
        true
    }

    /// Rebuild the shared aggregate lists after this bucket changed.
    fn rebuild_caches(&mut self) {
        let all: Vec<MemberRef> = self
            .order
            .iter()
            .filter_map(|member_id| self.by_id.get(member_id).cloned())
            .collect();
        self.all = Arc::from(all);

        let mut by_key = HashMap::with_capacity(self.by_key_ids.len());
        for (key, member_ids) in &self.by_key_ids {
            let members: Vec<MemberRef> = member_ids
                .iter()
                .filter_map(|member_id| self.by_id.get(member_id).cloned())
                .collect();
            by_key.insert(key.clone(), Arc::from(members));
        }
        self.by_key = by_key;
    }

    fn all(&self) -> Arc<[MemberRef]> {
        Arc::clone(&self.all)
    }

    fn named(&self, name: &str) -> Option<Arc<[MemberRef]>> {
        self.keyed(&LuaMemberKey::Name(SmolStr::new(name)))
    }

    fn keyed(&self, key: &LuaMemberKey) -> Option<Arc<[MemberRef]>> {
        self.by_key.get(key).cloned()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceMemberIndex {
    owners: HashMap<SemanticId, OwnerMembers>,
    /// Canonical `OwnerId` buckets. Module export / require alias members attach
    /// here so `require("mod").extra` can see members contributed by other files.
    owners_by_id: HashMap<OwnerId, OwnerMembers>,
    by_file: HashMap<FileId, Vec<(SemanticId, SemanticId)>>,
    by_file_owner_id: HashMap<FileId, Vec<(OwnerId, SemanticId)>>,
    paths: HashMap<OwnerId, HashMap<Arc<[LuaMemberKey]>, OwnerMembers>>,
    by_file_paths: HashMap<FileId, Vec<(MemberPathKey, SemanticId)>>,
}

impl WorkspaceMemberIndex {
    pub(crate) fn members_of_receiver_key(
        &self,
        root: &OwnerId,
        path: &[LuaMemberKey],
        key: &LuaMemberKey,
    ) -> Option<Arc<[MemberRef]>> {
        let bucket = self.paths.get(root)?.get(path)?;
        bucket.keyed(key)
    }

    fn rebuild_path_caches(&mut self, touched: HashSet<(OwnerId, Arc<[LuaMemberKey]>)>) {
        for (root, path) in touched {
            let Some(paths) = self.paths.get_mut(&root) else {
                continue;
            };
            if let Some(bucket) = paths.get_mut(&path) {
                if bucket.by_id.is_empty() {
                    paths.remove(&path);
                } else {
                    bucket.rebuild_caches();
                }
            }
            if paths.is_empty() {
                self.paths.remove(&root);
            }
        }
    }

    fn rebuild_owner_caches<T: Eq + std::hash::Hash>(
        owners: &mut HashMap<T, OwnerMembers>,
        touched: HashSet<T>,
    ) {
        for owner in touched {
            let is_empty = owners
                .get(&owner)
                .is_none_or(|bucket| bucket.by_id.is_empty());
            if is_empty {
                owners.remove(&owner);
            } else if let Some(bucket) = owners.get_mut(&owner) {
                bucket.rebuild_caches();
            }
        }
    }

    pub(crate) fn members_of_owner(&self, owner: &SemanticId) -> Option<Arc<[MemberRef]>> {
        self.owners.get(owner).map(OwnerMembers::all)
    }

    pub(crate) fn members_of_owner_named(
        &self,
        owner: &SemanticId,
        name: &str,
    ) -> Option<Arc<[MemberRef]>> {
        self.owners.get(owner).and_then(|bucket| bucket.named(name))
    }

    pub(crate) fn members_of_owner_id(&self, owner: &OwnerId) -> Option<Arc<[MemberRef]>> {
        self.owners_by_id.get(owner).map(OwnerMembers::all)
    }

    pub(crate) fn members_of_owner_id_named(
        &self,
        owner: &OwnerId,
        name: &str,
    ) -> Option<Arc<[MemberRef]>> {
        self.owners_by_id
            .get(owner)
            .and_then(|bucket| bucket.named(name))
    }

    fn remove_file_entries(
        &mut self,
        file_id: FileId,
    ) -> (
        HashSet<SemanticId>,
        HashSet<OwnerId>,
        HashSet<(OwnerId, Arc<[LuaMemberKey]>)>,
    ) {
        let mut removed_by_path: HashMap<(OwnerId, Arc<[LuaMemberKey]>), HashSet<SemanticId>> =
            HashMap::new();
        if let Some(entries) = self.by_file_paths.remove(&file_id) {
            for (key, member_id) in entries {
                removed_by_path
                    .entry((key.root, key.path))
                    .or_default()
                    .insert(member_id);
            }
        }
        let mut touched_paths = HashSet::new();
        for ((root, path), member_ids) in removed_by_path {
            if let Some(bucket) = self
                .paths
                .get_mut(&root)
                .and_then(|paths| paths.get_mut(&path))
                && bucket.remove_many(&member_ids)
            {
                touched_paths.insert((root, path));
            }
        }
        let mut touched_raw: HashSet<SemanticId> = HashSet::new();
        let mut removed_raw: HashMap<SemanticId, HashSet<SemanticId>> = HashMap::new();
        if let Some(keys) = self.by_file.remove(&file_id) {
            for (owner, member_id) in keys {
                removed_raw.entry(owner).or_default().insert(member_id);
            }
        }
        for (owner, member_ids) in removed_raw {
            if let Some(bucket) = self.owners.get_mut(&owner)
                && bucket.remove_many(&member_ids)
            {
                touched_raw.insert(owner);
            }
        }
        let mut touched_canonical: HashSet<OwnerId> = HashSet::new();
        let mut removed_canonical: HashMap<OwnerId, HashSet<SemanticId>> = HashMap::new();
        if let Some(keys) = self.by_file_owner_id.remove(&file_id) {
            for (owner, member_id) in keys {
                removed_canonical
                    .entry(owner)
                    .or_default()
                    .insert(member_id);
            }
        }
        for (owner, member_ids) in removed_canonical {
            if let Some(bucket) = self.owners_by_id.get_mut(&owner)
                && bucket.remove_many(&member_ids)
            {
                touched_canonical.insert(owner);
            }
        }
        (touched_raw, touched_canonical, touched_paths)
    }

    pub(crate) fn remove_file(&mut self, file_id: FileId) {
        let (touched_raw, touched_canonical, touched_paths) = self.remove_file_entries(file_id);
        self.rebuild_touched_caches(touched_raw, touched_canonical);
        self.rebuild_path_caches(touched_paths);
    }

    /// Insert one file's member contributions without rebuilding aggregate caches.
    ///
    /// Returns the `by_file` key lists; callers that batch many files (full
    /// workspace build) call [`Self::rebuild_touched_caches`] once at the end.
    fn add_file_inner(
        &mut self,
        exports: &FileExports,
        touched_raw: &mut HashSet<SemanticId>,
        touched_canonical: &mut HashSet<OwnerId>,
        touched_paths: &mut HashSet<(OwnerId, Arc<[LuaMemberKey]>)>,
    ) -> (
        Vec<(SemanticId, SemanticId)>,
        Vec<(OwnerId, SemanticId)>,
        Vec<(MemberPathKey, SemanticId)>,
    ) {
        let mut keys = Vec::new();
        let mut canonical_keys = Vec::new();
        let mut path_keys = Vec::new();
        for member in &exports.members {
            let member_id = member.member.clone();
            let member_ref = MemberRef {
                file_id: member.file_id,
                id: member_id.clone(),
                name: match &member.key {
                    LuaMemberKey::Name(name) => name.clone(),
                    key => key.to_path().into(),
                },
            };

            if let Some(key) = &member.path_key {
                let bucket = self
                    .paths
                    .entry_ref(&key.root)
                    .or_default()
                    .entry_ref(&key.path)
                    .or_default();
                if bucket.insert(member_id.clone(), member_ref.clone(), key.key.clone()) {
                    path_keys.push((key.clone(), member_id.clone()));
                    touched_paths.insert((key.root.clone(), key.path.clone()));
                }
            }
            if !member.is_direct {
                continue;
            }

            let owner = member.owner.clone();
            let bucket = self.owners.entry(owner.clone()).or_default();
            if bucket.insert(member_id.clone(), member_ref.clone(), member.key.clone()) {
                keys.push((owner.clone(), member_id.clone()));
                touched_raw.insert(owner);
            }

            let canonical_owner = member.owner_id.clone();
            let canonical_bucket = self
                .owners_by_id
                .entry(canonical_owner.clone())
                .or_default();
            if canonical_bucket.insert(member_id.clone(), member_ref, member.key.clone()) {
                canonical_keys.push((canonical_owner.clone(), member_id));
                touched_canonical.insert(canonical_owner);
            }
        }
        (keys, canonical_keys, path_keys)
    }

    fn rebuild_touched_caches(
        &mut self,
        touched_raw: HashSet<SemanticId>,
        touched_canonical: HashSet<OwnerId>,
    ) {
        Self::rebuild_owner_caches(&mut self.owners, touched_raw);
        Self::rebuild_owner_caches(&mut self.owners_by_id, touched_canonical);
    }

    /// Raw owner identities present in this workspace bucket.
    fn owner_ids(&self) -> impl Iterator<Item = SemanticId> + '_ {
        self.owners.keys().cloned()
    }

    /// Raw `(owner, name)` keys present in this workspace bucket.
    fn owner_name_keys(&self) -> impl Iterator<Item = (SemanticId, SmolStr)> + '_ {
        self.owners.iter().flat_map(|(owner, bucket)| {
            bucket
                .by_key_ids
                .keys()
                .filter_map(move |key| key.name().map(|name| (owner.clone(), SmolStr::new(name))))
        })
    }

    pub(crate) fn add_file(&mut self, file_id: FileId, exports: &FileExports) {
        let mut touched_raw: HashSet<SemanticId> = HashSet::new();
        let mut touched_canonical: HashSet<OwnerId> = HashSet::new();
        let mut touched_paths = HashSet::new();
        let (keys, canonical_keys, path_keys) = self.add_file_inner(
            exports,
            &mut touched_raw,
            &mut touched_canonical,
            &mut touched_paths,
        );
        self.rebuild_touched_caches(touched_raw, touched_canonical);
        self.rebuild_path_caches(touched_paths);
        self.by_file.insert(file_id, keys);
        self.by_file_owner_id.insert(file_id, canonical_keys);
        self.by_file_paths.insert(file_id, path_keys);
    }

    /// Replace one file's contribution and rebuild the touched owner/path
    /// caches once, instead of rebuilding them after removal and again after
    /// insertion.
    pub(crate) fn replace_file(&mut self, file_id: FileId, exports: &FileExports) {
        let (mut touched_raw, mut touched_canonical, mut touched_paths) =
            self.remove_file_entries(file_id);
        let (keys, canonical_keys, path_keys) = self.add_file_inner(
            exports,
            &mut touched_raw,
            &mut touched_canonical,
            &mut touched_paths,
        );
        self.rebuild_touched_caches(touched_raw, touched_canonical);
        self.rebuild_path_caches(touched_paths);
        self.by_file.insert(file_id, keys);
        self.by_file_owner_id.insert(file_id, canonical_keys);
        self.by_file_paths.insert(file_id, path_keys);
    }
}

/// Member index scoped to a single workspace.
pub(crate) fn build_workspace_member_index(
    db: &SemanticDatabase,
    ws_id: WorkspaceId,
) -> WorkspaceMemberIndex {
    let mut index = WorkspaceMemberIndex::default();
    let mut touched_raw: HashSet<SemanticId> = HashSet::new();
    let mut touched_canonical: HashSet<OwnerId> = HashSet::new();
    let mut touched_paths = HashSet::new();
    for file_id in db.vfs().file_ids() {
        let Some(cache) = db.file_cache(file_id) else {
            continue;
        };
        let exports = cache.exports.as_ref();
        if !file_matches_workspace_id(db, file_id, ws_id) {
            continue;
        }
        let (keys, canonical_keys, path_keys) = index.add_file_inner(
            exports,
            &mut touched_raw,
            &mut touched_canonical,
            &mut touched_paths,
        );
        index.by_file.insert(file_id, keys);
        index.by_file_owner_id.insert(file_id, canonical_keys);
        index.by_file_paths.insert(file_id, path_keys);
    }
    index.rebuild_touched_caches(touched_raw, touched_canonical);
    index.rebuild_path_caches(touched_paths);
    index
}

/// Merge one raw owner bucket across workspaces, returning the single workspace
/// bucket `Arc` when possible so repeated queries can clone it.
pub(crate) fn aggregate_member_bucket(
    ws_ids: &[WorkspaceId],
    members: &HashMap<WorkspaceId, WorkspaceMemberIndex>,
    owner: &SemanticId,
    named: Option<&str>,
) -> Option<Arc<[MemberRef]>> {
    let mut single: Option<Arc<[MemberRef]>> = None;
    let mut extra: Vec<MemberRef> = Vec::new();
    for &ws_id in ws_ids {
        let Some(index) = members.get(&ws_id) else {
            continue;
        };
        let bucket = match named {
            Some(name) => index.members_of_owner_named(owner, name),
            None => index.members_of_owner(owner),
        };
        let Some(bucket) = bucket else {
            continue;
        };
        if bucket.is_empty() {
            continue;
        }
        if single.is_none() && extra.is_empty() {
            single = Some(bucket);
        } else {
            if let Some(first) = single.take() {
                extra.extend(first.iter().cloned());
            }
            extra.extend(bucket.iter().cloned());
        }
    }
    match single {
        Some(bucket) => Some(bucket),
        None => (!extra.is_empty()).then(|| Arc::from(extra)),
    }
}

/// Build cross-workspace raw owner / named owner aggregate caches.
pub(crate) fn build_member_aggregates(
    ws_ids: &[WorkspaceId],
    members: &HashMap<WorkspaceId, WorkspaceMemberIndex>,
) -> (
    HashMap<SemanticId, Arc<[MemberRef]>>,
    HashMap<(SemanticId, SmolStr), Arc<[MemberRef]>>,
) {
    let mut owner_keys: HashSet<SemanticId> = HashSet::new();
    let mut name_keys: HashSet<(SemanticId, SmolStr)> = HashSet::new();
    for &ws_id in ws_ids {
        let Some(index) = members.get(&ws_id) else {
            continue;
        };
        owner_keys.extend(index.owner_ids());
        name_keys.extend(index.owner_name_keys());
    }

    let owner_members = owner_keys
        .into_iter()
        .filter_map(|owner| {
            aggregate_member_bucket(ws_ids, members, &owner, None).map(|bucket| (owner, bucket))
        })
        .collect();

    let owner_members_named = name_keys
        .into_iter()
        .filter_map(|key| {
            aggregate_member_bucket(ws_ids, members, &key.0, Some(key.1.as_str()))
                .map(|bucket| (key, bucket))
        })
        .collect();

    (owner_members, owner_members_named)
}
