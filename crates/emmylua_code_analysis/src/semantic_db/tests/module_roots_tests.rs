//! Caller-root and alias regressions ported from the retired LuaModuleIndex tests.
use crate::semantic_db::SemanticDatabase;
use crate::semantic_db::tests::portable_test_root;
use crate::{Emmyrc, EmmyrcLuaVersion, EmmyrcWorkspaceModuleMap, FileId, WorkspaceFolder};
use std::{path::PathBuf, sync::Arc};

fn root() -> PathBuf {
    portable_test_root()
}

fn setup(roots: &[&str], mapping: Option<(&str, &str)>) -> SemanticDatabase {
    let mut db = SemanticDatabase::new();
    let mut config = Emmyrc::default();
    if let Some((pattern, replace)) = mapping {
        config.workspace.module_map = vec![EmmyrcWorkspaceModuleMap {
            pattern: pattern.into(),
            replace: replace.into(),
        }];
    }
    db.update_config(Arc::new(config));
    for path in roots {
        db.add_main_workspace(root().join(path));
    }
    db
}
fn file(db: &mut SemanticDatabase, id: u32, path: &str, source: &str) -> FileId {
    let id = FileId::new(id).expect("valid file id");
    db.set_file(id, Some(root().join(path)), source.into());
    id
}

fn set_runtime_version(db: &mut SemanticDatabase, version: EmmyrcLuaVersion) {
    let mut config = Emmyrc::default();
    config.runtime.version = version;
    db.update_config(Arc::new(config));
}

#[test]
fn caller_root_is_independent_of_root_and_file_registration_order() {
    for roots in [["", "a", "b"], ["b", "a", ""]] {
        for paths in [
            ["a/helper.lua", "b/helper.lua"],
            ["b/helper.lua", "a/helper.lua"],
        ] {
            let mut db = setup(&roots, None);
            let first = file(&mut db, 1, paths[0], "return {}");
            let second = file(&mut db, 2, paths[1], "return {}");
            let a = file(&mut db, 3, "a/scripts/control.lua", "");
            let b = file(&mut db, 4, "b/scripts/control.lua", "");
            let a_helper = if paths[0].starts_with('a') {
                first
            } else {
                second
            };
            let b_helper = if paths[0].starts_with('b') {
                first
            } else {
                second
            };
            assert_eq!(db.module_file_from("helper", a), Some(a_helper));
            assert_eq!(db.module_file_from("helper", b), Some(b_helper));
            assert_eq!(db.module_names_of(a_helper), vec!["helper"]);
        }
    }
}

#[test]
fn aliases_survive_overlapping_roots_and_refresh_after_rename_remove_and_clear() {
    let mut db = setup(&["", "a", "b"], Some(("^([ab])[.](.*)$", "package_$1.$2")));
    let a = file(&mut db, 1, "a/helper.lua", "return {}");
    let b = file(&mut db, 2, "b/helper.lua", "return {}");
    assert_eq!(db.module_file_from("helper", a), Some(a));
    assert_eq!(db.module_file_from("package_b/helper", a), Some(b));
    let node = db.module_node("package_b.helper").unwrap();
    assert_eq!(db.module_node_file_ids(node), vec![b]);
    file(&mut db, 2, "b/renamed.lua", "return {}");
    assert!(db.module_node("package_b.helper").is_none());
    assert_eq!(db.module_file_from("package_b.renamed", a), Some(b));
    db.remove_file(b);
    assert!(db.module_node("package_b").is_none());
    assert_eq!(db.module_file_from("helper", a), Some(a));
    db.clear();
    assert!(db.module_file_of("helper").is_none());
}

#[test]
fn canonical_and_alias_names_are_mapped_exactly_once() {
    let mut db = setup(&["", "a"], Some(("^(.*)$", "mapped.$1")));
    let a = file(&mut db, 1, "a/helper.lua", "return {}");
    assert_eq!(
        db.module_names_of(a),
        vec!["mapped.helper", "mapped.a.helper"]
    );
    for name in ["helper", "a.helper", "mapped.helper", "mapped.a.helper"] {
        assert_eq!(db.module_file_from(name, a), Some(a), "{name}");
    }
    // Replacing a file must neither duplicate nodes nor retain stale aliases.
    file(&mut db, 1, "a/helper.lua", "return 2");
    let node = db.module_node("mapped.a.helper").unwrap();
    assert_eq!(db.module_node_file_ids(node), vec![a]);
    db.remove_file(a);
    assert!(db.module_node("mapped").is_none());
}

#[test]
fn enclosing_roots_mapping_to_same_alias_are_deduplicated() {
    let mut db = setup(
        &["", "a", "a/lib"],
        Some(("^(a[.])?lib[.](.*)$", "shared.$2")),
    );
    let a = file(&mut db, 1, "a/lib/helper.lua", "return {}");
    assert_eq!(db.module_names_of(a), vec!["helper", "shared.helper"]);
    assert_eq!(
        db.module_node_file_ids(db.module_node("shared.helper").unwrap()),
        vec![a]
    );
    db.remove_file(a);
    assert!(db.module_node("shared").is_none());
}

#[test]
fn hidden_local_candidate_shadows_visible_remote_and_is_removed_cleanly() {
    let mut db = setup(&["a", "b"], None);
    let remote = file(&mut db, 1, "b/helper.lua", "return {}");
    let local = file(&mut db, 2, "a/helper.lua", "---@meta no-require\nreturn {}");
    let caller = file(&mut db, 3, "a/control.lua", "");
    assert_eq!(db.module_file_from("helper", caller), Some(local));
    assert_eq!(db.module_file_of("helper"), Some(remote));
    db.remove_file(local);
    assert_eq!(db.module_file_from("helper", caller), Some(remote));
}

#[test]
fn fuzzy_lookup_prefers_local_root_but_exact_names_and_libraries_still_work() {
    let mut db = setup(&["a", "b"], None);
    db.add_library_workspace(&WorkspaceFolder::new(root().join("library"), true));
    let caller = file(&mut db, 1, "a/control.lua", "");
    let local = file(&mut db, 2, "a/deep/lib/helper.lua", "return {}");
    let other = file(&mut db, 3, "b/lib/helper.lua", "return {}");
    let library = file(&mut db, 4, "library/shared.lua", "return {}");
    assert_eq!(db.module_file_from("helper", caller), Some(local));
    assert_eq!(db.module_file_from("lib.helper", caller), Some(other));
    assert_eq!(db.module_file_from("shared", caller), Some(library));
    db.remove_file(local);
    assert_eq!(db.module_file_from("helper", caller), Some(other));
}

#[test]
fn callers_without_registered_roots_keep_global_resolution() {
    let mut db = setup(&["a", "b"], None);
    file(&mut db, 1, "a/helper.lua", "return {}");
    file(&mut db, 2, "b/helper.lua", "return {}");
    let outside = file(&mut db, 3, "outside/control.lua", "");
    for caller in [outside, FileId::new(12345).expect("valid file id")] {
        for name in ["helper", "missing"] {
            assert_eq!(db.module_file_from(name, caller), db.module_file_of(name));
        }
    }
}

#[test]
fn changing_roots_rebuilds_canonical_names_and_aliases() {
    let mut db = setup(&[""], Some(("^a[.](.*)$", "package_a.$1")));
    let a = file(&mut db, 1, "a/helper.lua", "return {}");
    assert_eq!(db.module_names_of(a), vec!["package_a.helper"]);
    db.add_main_workspace(root().join("a"));
    assert_eq!(db.module_names_of(a), vec!["helper", "package_a.helper"]);
    assert_eq!(db.module_file_from("helper", a), Some(a));
    assert_eq!(db.module_file_from("package_a.helper", a), Some(a));
}

#[test]
fn literal_paths_are_not_shadowed_by_fuzzy_module_names() {
    let mut db = setup(&["a", "b"], Some(("^@/", "src/")));
    let caller = file(&mut db, 1, "a/control.lua", "");
    let other = file(&mut db, 2, "b/src/helper.lua", "return 1");
    let local = file(&mut db, 3, "a/src/helper.lua", "return 2");
    file(&mut db, 4, "a/lua.lua", "return 3");
    for name in ["src/helper.lua", "@/helper.lua", "src/helper", "@/helper"] {
        assert_eq!(db.module_file_from(name, caller), Some(local), "{name}");
    }
    db.remove_file(local);
    assert_eq!(db.module_file_from("src/helper.lua", caller), Some(other));
}

#[test]
fn import_filters_exclude_roots_from_caller_scope_and_aliases() {
    let mut db = setup(&["a"], Some(("^a[.](.*)$", "package_a.$1")));
    // Neither package root accepts files under a/lib, despite containing them.
    db.add_library_workspace(&WorkspaceFolder::with_package(root(), "b".into()));
    db.add_library_workspace(&WorkspaceFolder::with_package(
        root().join("a/lib"),
        "other".into(),
    ));
    let caller = file(&mut db, 1, "a/lib/control.lua", "");
    let target = file(&mut db, 2, "a/lib/helper.lua", "return {}");
    assert_eq!(db.module_names_of(target), vec!["lib.helper"]);
    assert_eq!(db.module_file_from("lib.helper", caller), Some(target));
    assert!(db.module_node("package_a.lib.helper").is_none());
    // Registering an already known main root must not duplicate module entries.
    db.add_main_workspace(root().join("a"));
    assert_eq!(
        db.module_node_file_ids(db.module_node("lib.helper").unwrap()),
        vec![target]
    );
}

#[test]
fn versioned_modules_are_hidden_from_require_lookup() {
    let mut db = setup(&["a"], None);
    set_runtime_version(&mut db, EmmyrcLuaVersion::LuaJIT);
    let exact = file(&mut db, 1, "a/versioned.lua", "---@version 5.1\nreturn {}");
    let literal = file(&mut db, 2, "a/path/only.lua", "---@version 5.1\nreturn {}");
    let fuzzy = file(
        &mut db,
        3,
        "a/deep/lib/helper.lua",
        "---@version 5.1\nreturn {}",
    );
    let caller = file(&mut db, 4, "a/control.lua", "");

    assert_eq!(db.module_file_from("versioned", caller), None);
    assert_eq!(db.module_file_from("path/only.lua", caller), None);
    assert_eq!(db.module_file_from("helper", caller), None);

    set_runtime_version(&mut db, EmmyrcLuaVersion::Lua51);
    assert_eq!(db.module_file_from("versioned", caller), Some(exact));
    assert_eq!(db.module_file_from("path/only.lua", caller), Some(literal));
    assert_eq!(db.module_file_from("helper", caller), Some(fuzzy));
}

#[test]
fn version_hidden_module_falls_back_to_visible_candidate() {
    let mut db = setup(&["a", "b"], None);
    set_runtime_version(&mut db, EmmyrcLuaVersion::LuaJIT);
    let hidden = file(&mut db, 1, "a/helper.lua", "---@version 5.1\nreturn {}");
    let visible = file(&mut db, 2, "b/helper.lua", "return {}");
    let caller = file(&mut db, 3, "a/control.lua", "");
    assert_eq!(db.module_file_from("helper", caller), Some(visible));

    set_runtime_version(&mut db, EmmyrcLuaVersion::Lua51);
    assert_eq!(db.module_file_from("helper", caller), Some(hidden));

    set_runtime_version(&mut db, EmmyrcLuaVersion::LuaJIT);
    assert_eq!(db.module_file_from("helper", caller), Some(visible));
}

#[test]
fn member_version_conditions_do_not_hide_module() {
    let mut db = setup(&["a"], None);
    let module = file(
        &mut db,
        1,
        "a/mod.lua",
        "---@version 5.4\nlocal function new_feature() end\nreturn { new_feature = new_feature }",
    );
    let caller = file(&mut db, 2, "a/control.lua", "");

    for version in [EmmyrcLuaVersion::Lua53, EmmyrcLuaVersion::Lua54] {
        set_runtime_version(&mut db, version);
        assert_eq!(
            db.module_file_from("mod", caller),
            Some(module),
            "member-level @version must not hide module in {version:?}"
        );
    }
}

#[test]
fn module_level_version_is_not_overridden_by_member_version() {
    let mut db = setup(&["a"], None);
    let module = file(
        &mut db,
        1,
        "a/mod.lua",
        "---@version 5.1\nlocal M = {}\n---@version 5.4\nfunction M.lua54_feature() end\nreturn M",
    );
    let caller = file(&mut db, 2, "a/control.lua", "");

    set_runtime_version(&mut db, EmmyrcLuaVersion::Lua54);
    assert_eq!(
        db.module_file_from("mod", caller),
        None,
        "member @version must not make module visible outside its module-level version"
    );

    set_runtime_version(&mut db, EmmyrcLuaVersion::Lua51);
    assert_eq!(db.module_file_from("mod", caller), Some(module));
}

#[test]
fn version_hidden_module_falls_back_in_literal_pattern_and_fuzzy_lookup() {
    let mut db = setup(&["a", "b"], None);
    set_runtime_version(&mut db, EmmyrcLuaVersion::LuaJIT);
    let hidden_literal = file(&mut db, 1, "a/path/only.lua", "---@version 5.1\nreturn {}");
    let visible_literal = file(&mut db, 2, "b/path/only.lua", "return {}");
    let hidden_pattern = file(&mut db, 3, "a/pkg/init.lua", "---@version 5.1\nreturn {}");
    let visible_pattern = file(&mut db, 4, "b/pkg/init.lua", "return {}");
    let hidden_fuzzy = file(&mut db, 5, "a/lib/helper.lua", "---@version 5.1\nreturn {}");
    let visible_fuzzy = file(&mut db, 6, "a/deep/lib/helper.lua", "return {}");
    let caller = file(&mut db, 7, "a/control.lua", "");

    assert_eq!(
        db.module_file_from("path/only.lua", caller),
        Some(visible_literal)
    );
    assert_eq!(db.module_file_from("pkg", caller), Some(visible_pattern));
    assert_eq!(db.module_file_from("helper", caller), Some(visible_fuzzy));

    set_runtime_version(&mut db, EmmyrcLuaVersion::Lua51);
    assert_eq!(
        db.module_file_from("path/only.lua", caller),
        Some(hidden_literal)
    );
    assert_eq!(db.module_file_from("pkg", caller), Some(hidden_pattern));
    assert_eq!(db.module_file_from("helper", caller), Some(hidden_fuzzy));
}

#[test]
fn version_conditions_are_alternatives_for_module_lookup() {
    let mut db = setup(&["a"], None);
    let module = file(&mut db, 1, "a/mod.lua", "---@version 5.1, 5.4\nreturn {}");
    let caller = file(&mut db, 2, "a/control.lua", "");

    for version in [EmmyrcLuaVersion::Lua51, EmmyrcLuaVersion::Lua54] {
        set_runtime_version(&mut db, version);
        assert_eq!(db.module_file_from("mod", caller), Some(module));
    }
    set_runtime_version(&mut db, EmmyrcLuaVersion::Lua53);
    assert_eq!(db.module_file_from("mod", caller), None);
}
