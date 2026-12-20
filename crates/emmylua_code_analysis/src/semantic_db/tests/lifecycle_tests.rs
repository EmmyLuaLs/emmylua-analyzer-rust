//! WP1.1 database lifecycle, configuration reload and VFS identity tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::compute::{Compute, DEFAULT_STACK_BYTES};
use crate::semantic_db::tests::portable_test_root;
use crate::semantic_db::{BatchChange, FileChange, SemanticDatabase, UpdateSummary};
use crate::{
    EmmyLuaAnalysis, Emmyrc, EmmyrcLuaVersion, FileId, SemanticModel, Vfs, file_path_to_uri,
};

fn setup() -> SemanticDatabase {
    let mut db = SemanticDatabase::new();
    db.update_config(Arc::new(Emmyrc::default()));
    db
}

#[test]
fn clear_retains_config_and_rebinds_it_to_the_new_vfs() {
    let mut db = setup();
    let old_id = FileId::new(1).expect("valid file id");
    db.set_file(
        old_id,
        Some(portable_test_root().join("before_clear.lua")),
        "local before_clear = 1".to_string(),
    );

    db.clear();
    assert!(db.file_ids().is_empty());
    assert!(db.get_file_text(old_id).is_none());
    assert!(db.main_root().is_none());

    // The retained configuration must be active for files written after clear.
    let file_id = FileId::new(2).expect("valid file id");
    db.set_file(
        file_id,
        Some(portable_test_root().join("after_clear.lua")),
        "---@class AfterClear\nlocal x: AfterClear = {}\nreturn x".to_string(),
    );
    let model = SemanticModel::new(&db, file_id);
    let decls = model
        .decls()
        .expect("facts must be built for a file written after clear");
    assert!(decls.iter().any(|decl| decl.name == "x"), "{decls:?}");
    assert!(db.file_facts_of(file_id).is_some());
    assert!(db.syntax_tree_of(file_id).is_some());
}

#[test]
fn clear_then_add_main_workspace_derives_module_names() {
    let mut db = setup();
    db.add_main_workspace(portable_test_root().join("old_root"));
    db.clear();

    let root = portable_test_root().join("new_root");
    db.add_main_workspace(root.clone());
    let file_id = FileId::new(3).expect("valid file id");
    db.set_file(
        file_id,
        Some(root.join("lib").join("mod.lua")),
        "return {}".to_string(),
    );
    assert_eq!(db.main_root(), Some(root));
    assert_eq!(db.module_name_of(file_id).as_deref(), Some("lib.mod"));
}

#[test]
fn clear_invalidates_old_ids_and_never_reuses_them() {
    let mut db = setup();
    let uri = file_path_to_uri(&portable_test_root().join("wp1_clear_ids.lua"))
        .expect("absolute test path");
    let old_id = db.set_file_content(&uri, Some("local before_clear = 1".to_string()));

    db.clear();
    assert!(db.get_file_text(old_id).is_none());
    assert!(db.lookup_file_id(&uri).is_none());

    let new_id = db.set_file_content(&uri, Some("local after_clear = 1".to_string()));
    assert_ne!(
        old_id, new_id,
        "clear must not make old ids address new files"
    );
    assert!(new_id.id > old_id.id);
    assert!(SemanticModel::new(&db, old_id).decls().is_none());
    let decls = SemanticModel::new(&db, new_id)
        .decls()
        .expect("new file has facts");
    assert!(decls.iter().any(|decl| decl.name == "after_clear"));
}

#[test]
fn same_full_name_type_defs_share_logical_identity_but_not_decl_sites() {
    let mut db = setup();
    let first = FileId::new(30).expect("valid file id");
    let second = FileId::new(31).expect("valid file id");
    db.set_file(
        first,
        Some(portable_test_root().join("wp1_identity_first.lua")),
        "---@class SharedName\nlocal first = 1".to_string(),
    );
    db.set_file(
        second,
        Some(portable_test_root().join("wp1_identity_second.lua")),
        "---@class SharedName\nlocal second = 1".to_string(),
    );
    let first_facts = db.file_facts_of(first).expect("first facts");
    let second_facts = db.file_facts_of(second).expect("second facts");
    let first_type = first_facts
        .type_defs
        .iter()
        .find(|type_def| type_def.full_name == "SharedName")
        .expect("first type");
    let second_type = second_facts
        .type_defs
        .iter()
        .find(|type_def| type_def.full_name == "SharedName")
        .expect("second type");
    assert_eq!(
        first_type.id, second_type.id,
        "TypeDef identity is the logical (scope, full_name) key"
    );
    assert_eq!(first_type.file_id, first);
    assert_eq!(second_type.file_id, second);
}

#[test]
fn clear_non_std_workspaces_drops_cached_main_root_and_fallback() {
    let mut db = setup();
    let root = portable_test_root().join("wp1_clear_non_std");
    db.add_main_workspace(root.clone());
    let file_id = FileId::new(4).expect("valid file id");
    db.set_file(
        file_id,
        Some(root.join("sub").join("mod.lua")),
        "return {}".to_string(),
    );
    assert_eq!(db.module_name_of(file_id).as_deref(), Some("sub.mod"));

    db.clear_non_std_workspaces();
    assert!(db.main_root().is_none());
    // The cached explicit main root must not leak into name derivation after
    // clearing non-std workspaces; the fallback is derived from remaining files.
    assert_ne!(db.module_name_of(file_id).as_deref(), Some("sub.mod"));
    assert_eq!(db.module_fallback_root(), Some(root.join("sub")));
}

#[test]
fn update_config_reparses_existing_files_with_the_new_version() {
    let mut db = SemanticDatabase::new();
    let mut emmyrc = Emmyrc::default();
    emmyrc.runtime.version = EmmyrcLuaVersion::Lua51;
    db.update_config(Arc::new(emmyrc.clone()));

    let file_id = FileId::new(5).expect("valid file id");
    let path = portable_test_root().join("wp1_versioned.lua");
    let text = "goto done\n::done::\nfunction f() end\n";
    db.set_file(file_id, Some(path), text.to_string());
    assert!(
        db.vfs.get_file_parse_error(&file_id).is_some(),
        "goto must be a syntax error under Lua 5.1"
    );

    let mut newer = emmyrc;
    newer.runtime.version = EmmyrcLuaVersion::Lua54;
    db.update_config(Arc::new(newer));

    assert!(
        db.vfs.get_file_parse_error(&file_id).is_none(),
        "goto must parse after upgrading to Lua 5.4 without rewriting the text"
    );
    assert_eq!(db.get_file_text(file_id), Some(text));
    let model = SemanticModel::new(&db, file_id);
    let decls = model.decls().expect("facts rebuilt after config update");
    assert!(decls.iter().any(|decl| decl.name == "f"), "{decls:?}");
}

#[test]
fn analysis_config_update_reuses_syntax_trees_when_parser_config_is_unchanged() {
    let root = portable_test_root().join("wp1_config_reuse");
    let mut analysis = EmmyLuaAnalysis::new();
    let initial = Arc::new(Emmyrc::default());
    analysis.update_config(initial.clone());
    analysis.add_main_workspace(root.clone());
    let path = root.join("mod.lua");
    let uri = file_path_to_uri(&path).expect("absolute test path");
    let _ = analysis.update_file_by_uri(&uri, Some("local x = 1".to_string()));
    let file_id = analysis.get_file_id(&uri).expect("file was written");
    let parses_before = analysis.db().vfs().parse_count();

    let mut diagnostic_only = (*initial).clone();
    diagnostic_only.diagnostics.enable = !diagnostic_only.diagnostics.enable;
    analysis.update_config(Arc::new(diagnostic_only));
    assert_eq!(
        analysis.db().vfs().parse_count(),
        parses_before,
        "diagnostic-only config change must not reparse syntax trees"
    );
    assert!(SemanticModel::new(analysis.db(), file_id).decls().is_some());

    let mut parser_changed = (*initial).clone();
    parser_changed.runtime.version = EmmyrcLuaVersion::Lua51;
    analysis.update_config(Arc::new(parser_changed));
    assert_eq!(
        analysis.db().vfs().parse_count(),
        parses_before + 1,
        "parser-relevant config change must reparse existing files"
    );
}

#[test]
fn existing_file_batch_uses_incremental_updates() {
    let mut db = setup();
    let first = FileId::new(40).expect("valid file id");
    let second = FileId::new(41).expect("valid file id");
    let first_path = portable_test_root().join("wp1_incremental_batch_one.lua");
    let second_path = portable_test_root().join("wp1_incremental_batch_two.lua");
    let first_uri = file_path_to_uri(&first_path).expect("absolute test path");
    let second_uri = file_path_to_uri(&second_path).expect("absolute test path");
    db.set_file(first, Some(first_path), "local first = 1".to_string());
    db.set_file(second, Some(second_path), "local second = 1".to_string());
    let summary = db.apply_batch(BatchChange {
        files: vec![
            (first_uri, Some("local first = 2".to_string())),
            (second_uri, Some("local second = 2".to_string())),
        ],
    });
    assert_eq!(summary.updated, 2);
    assert_eq!(summary.removed, 0);
    assert!(!summary.full_rebuild);
    assert_eq!(db.get_file_text(first), Some("local first = 2"));
    assert_eq!(db.get_file_text(second), Some("local second = 2"));
    assert!(
        SemanticModel::new(&db, first)
            .decls()
            .is_some_and(|decls| decls.iter().any(|decl| decl.name == "first"))
    );
}

#[test]
fn semantic_revision_tracks_mutations_and_database_identity() {
    let mut db = setup();
    let initial = db.revision();
    assert!(db.is_current(&initial));
    let other = setup();
    assert!(!other.owns_revision(&initial));
    assert!(!other.is_current(&initial));

    let file_id = FileId::new(50).expect("valid file id");
    let path = portable_test_root().join("wp1_revision.lua");
    db.set_file(file_id, Some(path.clone()), "local x = 1".to_string());
    let after_write = db.revision();
    assert!(db.is_current(&after_write));
    assert!(db.owns_revision(&after_write));
    assert!(!db.is_current(&initial));
    assert!(after_write.generation() > initial.generation());

    db.set_file(file_id, Some(path), "local x = 2".to_string());
    let after_edit = db.revision();
    assert!(after_edit.generation() > after_write.generation());
    assert!(!db.is_current(&after_write));

    db.clear();
    let after_clear = db.revision();
    assert!(after_clear.generation() > after_edit.generation());
    assert!(db.owns_revision(&after_edit));
    assert!(!db.is_current(&after_edit));

    let rebuilt = setup();
    assert!(!rebuilt.owns_revision(&after_clear));
    assert!(!rebuilt.is_current(&after_clear));
}

#[test]
fn parallel_for_each_file_uses_bounded_compute_pool() {
    let mut db = setup();
    let mut ids = Vec::new();
    for index in 0..16 {
        let file_id = FileId::new(100 + index).expect("valid file id");
        db.set_file(
            file_id,
            Some(portable_test_root().join(format!("wp1_parallel_{index}.lua"))),
            "local value = 1".to_string(),
        );
        ids.push(file_id);
    }
    db.set_compute(Compute::pool(2, DEFAULT_STACK_BYTES));
    let active = AtomicUsize::new(0);
    let max_active = AtomicUsize::new(0);
    let visited = AtomicUsize::new(0);
    db.parallel_for_each_file(|_file_id, _model| {
        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
        max_active.fetch_max(current, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        visited.fetch_add(1, Ordering::SeqCst);
        active.fetch_sub(1, Ordering::SeqCst);
    });
    assert_eq!(visited.load(Ordering::SeqCst), ids.len());
    assert!(
        max_active.load(Ordering::SeqCst) <= 2,
        "parallel_for_each_file must not create more workers than the compute pool"
    );
}

#[test]
fn vfs_rejects_duplicate_path_and_uri_owners() {
    let mut vfs = Vfs::new();
    vfs.update_config(Arc::new(Emmyrc::default()));
    let path = portable_test_root().join("wp1_vfs_conflict.lua");
    let uri = file_path_to_uri(&path).expect("absolute test path");
    let first = FileId::new(10).expect("valid file id");
    let second = FileId::new(11).expect("valid file id");

    assert!(vfs.insert_at(
        first,
        Some(uri.clone()),
        Some(path.clone()),
        "local first = 1".to_string()
    ));
    assert!(!vfs.insert_at(
        second,
        Some(uri.clone()),
        Some(path.clone()),
        "local second = 1".to_string()
    ));
    assert_eq!(vfs.lookup_by_uri(&uri), Some(first));
    assert_eq!(vfs.lookup_by_path(&path), Some(first));
    assert_eq!(
        vfs.get_file_content(&first).map(str::to_owned).as_deref(),
        Some("local first = 1")
    );
    assert!(vfs.get_file_content(&second).is_none());

    // Deleting a non-owner must not remove the owner's mappings.
    vfs.remove(second);
    assert_eq!(vfs.lookup_by_uri(&uri), Some(first));
    assert_eq!(vfs.lookup_by_path(&path), Some(first));
    vfs.remove(first);
    assert_eq!(vfs.lookup_by_uri(&uri), None);
    assert_eq!(vfs.lookup_by_path(&path), None);
}

#[test]
fn apply_file_change_rejects_conflicting_file_id_without_corrupting_mappings() {
    let mut db = setup();
    let path = portable_test_root().join("wp1_conflict.lua");
    let uri = file_path_to_uri(&path).expect("absolute test path");
    let first = FileId::new(20).expect("valid file id");
    let second = FileId::new(21).expect("valid file id");
    let other_path = portable_test_root().join("wp1_conflict_other.lua");

    db.set_file(first, Some(path.clone()), "local first = 1".to_string());
    db.set_file(
        second,
        Some(other_path.clone()),
        "local second = 1".to_string(),
    );

    // `second` is live, but the target path/URI already belongs to `first`.
    let rejected = db.apply_file_change(FileChange::Set {
        file_id: second,
        path: Some(path.clone()),
        uri: Some(uri.clone()),
        text: "local second = 1".to_string(),
    });
    assert_eq!(rejected.expect("live id").updated, 0);
    assert_eq!(db.lookup_file_id(&uri), Some(first));
    assert_eq!(db.get_file_text(first), Some("local first = 1"));
    assert_eq!(db.get_file_text(second), Some("local second = 1"));

    let removed = db.apply_file_change(FileChange::Remove { file_id: second });
    assert_eq!(removed.expect("live id").removed, 1);
    assert_eq!(db.lookup_file_id(&uri), Some(first));
    assert_eq!(db.get_file_text(first), Some("local first = 1"));

    // Public entry points validate that an id belongs to this database.
    let unknown = FileId::new(999).expect("valid id range");
    let error = db
        .apply_file_change(FileChange::Remove { file_id: unknown })
        .expect_err("unknown id must be rejected");
    assert_eq!(error.reason, crate::vfs::InvalidFileIdReason::NotInDatabase);
    let error = db
        .apply_file_change(FileChange::Remove {
            file_id: FileId::VIRTUAL,
        })
        .expect_err("virtual id must be rejected");
    assert_eq!(error.reason, crate::vfs::InvalidFileIdReason::Virtual);
    assert!(FileId::new(FileId::MAX_ID + 1).is_err());
}

#[test]
fn reload_workspace_files_reports_stale_uri_for_explicit_none_entry() {
    let mut db = setup();
    let root = portable_test_root().join("wp1_reload_stale");
    let removed_path = root.join("removed.lua");
    let kept_path = root.join("kept.lua");
    let new_path = root.join("new.lua");
    let removed_uri = file_path_to_uri(&removed_path).expect("absolute test path");
    let new_uri = file_path_to_uri(&new_path).expect("absolute test path");

    db.reload_workspace_files(
        vec![
            (removed_path.clone(), Some("return 1".to_string())),
            (kept_path.clone(), Some("return 2".to_string())),
        ],
        Vec::new(),
    );
    let stale = db.reload_workspace_files(
        vec![
            (removed_path.clone(), None),
            (new_path.clone(), Some("return 3".to_string())),
        ],
        Vec::new(),
    );
    assert!(stale.contains(&removed_uri), "{stale:?}");
    assert!(!stale.contains(&new_uri), "{stale:?}");
    assert!(db.lookup_file_id(&removed_uri).is_none());
    assert!(db.lookup_file_id(&new_uri).is_some());
}

#[test]
fn update_summary_counts_real_batch_operations() {
    let mut db = setup();
    let empty = db.apply_batch(BatchChange::default());
    assert_eq!(
        empty,
        UpdateSummary {
            updated: 0,
            removed: 0,
            full_rebuild: false
        }
    );

    let uri_one = file_path_to_uri(&portable_test_root().join("wp1_batch_one.lua"))
        .expect("absolute test path");
    let uri_two = file_path_to_uri(&portable_test_root().join("wp1_batch_two.lua"))
        .expect("absolute test path");

    let inserted = db.apply_batch(BatchChange {
        files: vec![
            (uri_one.clone(), Some("local one = 1".to_string())),
            (uri_two.clone(), Some("local two = 1".to_string())),
        ],
    });
    assert_eq!(
        (inserted.updated, inserted.removed, inserted.full_rebuild),
        (2, 0, true)
    );

    let partial = db.apply_batch(BatchChange {
        files: vec![
            (uri_one.clone(), None),
            (uri_two.clone(), Some("local two = 2".to_string())),
        ],
    });
    assert_eq!(
        (partial.updated, partial.removed, partial.full_rebuild),
        (1, 1, true)
    );
    assert!(db.lookup_file_id(&uri_one).is_none());
    assert_eq!(
        db.get_file_text(db.lookup_file_id(&uri_two).expect("second file remains")),
        Some("local two = 2")
    );

    let all_removed = db.apply_batch(BatchChange {
        files: vec![(uri_two.clone(), None)],
    });
    assert_eq!(
        (
            all_removed.updated,
            all_removed.removed,
            all_removed.full_rebuild
        ),
        (0, 1, true)
    );

    // Repeating the same URI is one effective update and keeps the last text.
    let mut db = setup();
    let (duplicate, ids) = db.apply_batch_with_ids(BatchChange {
        files: vec![
            (uri_one.clone(), Some("local first = 1".to_string())),
            (uri_one.clone(), Some("local last = 2".to_string())),
        ],
    });
    assert_eq!(
        (duplicate.updated, duplicate.removed, duplicate.full_rebuild),
        (1, 0, true)
    );
    assert_eq!(ids.len(), 1);
    let id = ids[0];
    assert_eq!(db.get_file_text(id), Some("local last = 2"));

    let (duplicate_remove, ids) = db.apply_batch_with_ids(BatchChange {
        files: vec![(uri_one.clone(), None), (uri_one.clone(), None)],
    });
    assert_eq!(
        (
            duplicate_remove.updated,
            duplicate_remove.removed,
            duplicate_remove.full_rebuild
        ),
        (0, 1, true)
    );
    assert_eq!(ids, vec![id]);
    assert!(db.lookup_file_id(&uri_one).is_none());

    let unknown_remove = db.apply_batch(BatchChange {
        files: vec![(uri_one.clone(), None)],
    });
    assert_eq!(
        unknown_remove,
        UpdateSummary {
            updated: 0,
            removed: 0,
            full_rebuild: false
        }
    );
}
