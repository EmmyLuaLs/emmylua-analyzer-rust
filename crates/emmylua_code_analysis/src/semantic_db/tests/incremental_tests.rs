//! WP1.2 incremental-vs-fresh differential regressions.
//!
//! Same-path content edits update the changed file in place and refresh only
//! dependent reference indexes; structural changes fall back to a full derived
//! cache rebuild. These tests compare the incremental database against one
//! built from the final texts for known invalidation gaps and for a
//! deterministic random operation sequence.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use emmylua_parser::{LuaAstNode, LuaExpr};

use crate::semantic_db::tests::portable_test_root;
use crate::semantic_db::{BatchChange, SemanticDatabase};
use crate::{
    DeclKind, Emmyrc, FileId, SemanticModel, file_path_to_uri, humanize_semantic_type_detailed,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileState {
    path: PathBuf,
    text: String,
}

fn diff_root() -> PathBuf {
    portable_test_root().join("wp1_incremental")
}

fn build_fresh(files: &BTreeMap<FileId, FileState>) -> SemanticDatabase {
    let mut db = SemanticDatabase::new();
    db.update_config(Arc::new(Emmyrc::default()));
    db.add_main_workspace(diff_root());
    for (&file_id, state) in files {
        db.set_file(file_id, Some(state.path.clone()), state.text.clone());
    }
    db
}

/// Normalized observable state: declaration/member reference ranges and
/// detailed rendered types for every expression.
fn semantic_snapshot(db: &SemanticDatabase, file_ids: &[FileId]) -> Vec<String> {
    let mut out = Vec::new();
    for &file_id in file_ids {
        let Some(facts) = db.file_facts_of(file_id) else {
            continue;
        };
        for decl in &facts.decls {
            let mut ranges = db.decl_reference_ranges(&decl.id);
            ranges.sort_by_key(|(file, range)| (*file, range.start(), range.end()));
            out.push(format!("decl {:?} {} refs {ranges:?}", decl.id, decl.name));
        }
        for type_def in &facts.type_defs {
            let mut ranges = db.decl_reference_ranges(&type_def.id);
            ranges.sort_by_key(|(file, range)| (*file, range.start(), range.end()));
            out.push(format!(
                "type {:?} {} refs {ranges:?}",
                type_def.id, type_def.full_name
            ));
        }
        for member in &facts.members {
            let mut refs = db.member_reference_ranges(&member.id);
            refs.sort_by_key(|(file, range)| (*file, range.start(), range.end()));
            let mut defs = db.member_definition_ranges(&member.id);
            defs.sort_by_key(|(file, range)| (*file, range.start(), range.end()));
            out.push(format!(
                "member {:?} refs {refs:?} defs {defs:?}",
                member.id
            ));
        }

        let Some(tree) = db.syntax_tree_of(file_id) else {
            continue;
        };
        let model = SemanticModel::new(db, file_id);
        let mut expression_types = Vec::new();
        for expr in tree
            .get_chunk_node()
            .syntax()
            .descendants()
            .filter_map(LuaExpr::cast)
        {
            let ty = model.type_of_expr_at(expr.get_syntax_id(), expr.get_position());
            expression_types.push(format!(
                "{:?}@{} => {}",
                expr.get_syntax_id(),
                u32::from(expr.get_position()),
                humanize_semantic_type_detailed(&model, &ty)
            ));
        }
        expression_types.sort();
        out.extend(
            expression_types
                .into_iter()
                .map(|entry| format!("expr {file_id:?} {entry}")),
        );
    }
    out.sort();
    out
}

fn assert_incremental_matches_fresh(
    incremental: &SemanticDatabase,
    files: &BTreeMap<FileId, FileState>,
    context: &str,
) {
    let fresh = build_fresh(files);
    let file_ids: Vec<FileId> = files.keys().copied().collect();
    assert_eq!(
        incremental.file_ids().len(),
        file_ids.len(),
        "{context}: active file count differs"
    );
    for &file_id in &file_ids {
        assert_eq!(
            incremental.file_facts_of(file_id),
            fresh.file_facts_of(file_id),
            "{context}: facts differ for {file_id:?}"
        );
        assert_eq!(
            incremental.file_exports_of(file_id),
            fresh.file_exports_of(file_id),
            "{context}: exports differ for {file_id:?}"
        );
    }
    assert_eq!(
        semantic_snapshot(incremental, &file_ids),
        semantic_snapshot(&fresh, &file_ids),
        "{context}: normalized incremental state differs from a fresh DB"
    );
}

#[test]
fn class_then_runtime_global_refreshes_consumer_references() {
    let decl_id = FileId::new(301);
    let use_id = FileId::new(302);
    let mut files = BTreeMap::new();
    files.insert(
        decl_id,
        FileState {
            path: diff_root().join("class_then_global.lua"),
            text: "---@class Foo\n".to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("class_then_global_use.lua"),
            text: "local value = Foo\nreturn value\n".to_string(),
        },
    );
    let mut db = build_fresh(&files);

    let new_text = "---@class Foo\nFoo = {}\n";
    db.set_file(
        decl_id,
        Some(files[&decl_id].path.clone()),
        new_text.to_string(),
    );
    files.get_mut(&decl_id).expect("decl file").text = new_text.to_string();

    assert_incremental_matches_fresh(&db, &files, "class Foo -> runtime global Foo");
    let facts = db.file_facts_of(decl_id).expect("facts");
    let global = facts
        .decls
        .iter()
        .find(|decl| decl.name == "Foo" && matches!(decl.kind, DeclKind::Global))
        .expect("runtime global Foo declaration");
    let ranges = db.decl_reference_ranges(&global.id);
    assert!(
        ranges.iter().any(|(file, _)| *file == use_id),
        "consumer reference to the new runtime global is missing: {ranges:?}"
    );
}

#[test]
fn namespace_class_runtime_value_uses_canonical_name_consistently() {
    let decl_id = FileId::new(303);
    let use_id = FileId::new(304);
    let mut files = BTreeMap::new();
    files.insert(
        decl_id,
        FileState {
            path: diff_root().join("ns_runtime.lua"),
            text: "---@namespace MyNs\n---@class Foo\n".to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("ns_runtime_use.lua"),
            text: "---@namespace MyNs\nlocal value = Foo\nreturn value\n".to_string(),
        },
    );
    let mut db = build_fresh(&files);

    let new_text = "---@namespace MyNs\n---@class Foo\nlocal Foo = {}\n";
    db.set_file(
        decl_id,
        Some(files[&decl_id].path.clone()),
        new_text.to_string(),
    );
    files.get_mut(&decl_id).expect("decl file").text = new_text.to_string();

    assert_incremental_matches_fresh(&db, &files, "namespace + runtime value Foo");
}

#[test]
fn version_conditions_and_overload_order_changes_refresh_dependents() {
    let lib_id = FileId::new(305);
    let use_id = FileId::new(306);
    let initial = "\
---@class Ops
local Ops = {}
---@version >5.2
---@overload fun(x: string): string
function Ops.run(x)
    return x
end
return Ops
";
    let updated = "\
---@class Ops
local Ops = {}
---@version <5.4
---@overload fun(x: integer): integer
---@overload fun(x: string): string
function Ops.run(x)
    return x
end
return Ops
";
    let mut files = BTreeMap::new();
    files.insert(
        lib_id,
        FileState {
            path: diff_root().join("versioned_lib.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("versioned_use.lua"),
            text: "local Ops = require(\"versioned_lib\")\nlocal result = Ops.run(\"x\")\nreturn result\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);

    db.set_file(
        lib_id,
        Some(files[&lib_id].path.clone()),
        updated.to_string(),
    );
    files.get_mut(&lib_id).expect("lib file").text = updated.to_string();

    assert_incremental_matches_fresh(&db, &files, "version conditions and overload order change");
}

#[test]
fn duplicate_global_names_do_not_hide_surface_changes() {
    let file_id = FileId::new(307);
    let consumer_id = FileId::new(309);
    let mut files = BTreeMap::new();
    let initial = "function Overloaded() end\nfunction Overloaded(value) return value end\n";
    files.insert(
        file_id,
        FileState {
            path: diff_root().join("duplicate_globals.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        consumer_id,
        FileState {
            path: diff_root().join("duplicate_globals_use.lua"),
            text: "local value = Overloaded\nreturn value\n".to_string(),
        },
    );
    let mut db = build_fresh(&files);
    let updated = "function Overloaded(value) return value end\nfunction Overloaded() end\n";
    db.set_file(
        file_id,
        Some(files[&file_id].path.clone()),
        updated.to_string(),
    );
    files.get_mut(&file_id).expect("file").text = updated.to_string();
    assert_incremental_matches_fresh(&db, &files, "duplicate global declaration order change");
}

#[test]
fn field_type_change_refreshes_chained_member_references() {
    let defs_id = FileId::new(601);
    let use_id = FileId::new(602);
    let initial = "\
---@class FieldAlpha
---@field hit integer
local FieldAlpha = {}
---@class FieldBeta
---@field shot string
local FieldBeta = {}
---@class FieldHolder
---@field child FieldAlpha
local FieldHolder = {}
return FieldHolder
";
    let updated = initial.replace("child FieldAlpha", "child FieldBeta");
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("field_types.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("field_types_use.lua"),
            text: "local Holder = require(\"field_types\")\nlocal value = Holder.child.hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;
    assert_incremental_matches_fresh(
        &db,
        &files,
        "field type change refreshes chained member refs",
    );
}

#[test]
fn base_class_change_refreshes_inherited_member_references() {
    let defs_id = FileId::new(603);
    let use_id = FileId::new(604);
    let initial = "\
---@class BaseOne
---@field hit integer
local BaseOne = {}
---@class BaseTwo
---@field shot string
local BaseTwo = {}
---@class SubChild: BaseOne
local SubChild = {}
return SubChild
";
    let updated = initial.replace("SubChild: BaseOne", "SubChild: BaseTwo");
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("base_change.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("base_change_use.lua"),
            text: "local Child = require(\"base_change\")\nlocal value = Child.hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;
    assert_incremental_matches_fresh(
        &db,
        &files,
        "base class change refreshes inherited member refs",
    );
}

#[test]
fn inferred_return_type_change_refreshes_chained_member_references() {
    let defs_id = FileId::new(605);
    let use_id = FileId::new(606);
    let initial = "\
---@class ReturnFoo
---@field hit integer
local ReturnFoo = {}
---@class ReturnBar
---@field shot string
local ReturnBar = {}
local function make()
    return ReturnFoo
end
return make
";
    let updated = initial.replace("return ReturnFoo", "return ReturnBar");
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("return_type.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("return_type_use.lua"),
            text: "local make = require(\"return_type\")\nlocal value = make().hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;
    assert_incremental_matches_fresh(
        &db,
        &files,
        "inferred return type change refreshes chained member refs",
    );
}

#[test]
fn global_function_return_inference_change_refreshes_consumer() {
    let defs_id = FileId::new(607);
    let use_id = FileId::new(608);
    let initial = "\
---@class GlobalFoo
---@field hit integer
local GlobalFoo = {}
---@class GlobalBar
---@field shot string
local GlobalBar = {}
function MakeGlobal()
    return GlobalFoo
end
";
    let updated = initial.replace("return GlobalFoo", "return GlobalBar");
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("global_return.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("global_return_use.lua"),
            text: "local value = MakeGlobal().hit\nreturn value\n".to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;
    assert_incremental_matches_fresh(
        &db,
        &files,
        "global function return inference change refreshes consumer",
    );
}

#[test]
fn exported_member_return_inference_change_refreshes_consumer() {
    let defs_id = FileId::new(619);
    let use_id = FileId::new(620);
    let initial = "\
---@class MemberReturnFoo
---@field hit integer
local MemberReturnFoo = {}
---@class MemberReturnBar
---@field shot string
local MemberReturnBar = {}
---@class MemberFactory
local MemberFactory = {}
function MemberFactory.make()
    return MemberReturnFoo
end
return MemberFactory
";
    let updated = initial.replace("return MemberReturnFoo", "return MemberReturnBar");
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("member_return_type.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("member_return_type_use.lua"),
            text: "local Factory = require(\"member_return_type\")\nlocal value = Factory.make().hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;

    assert_incremental_matches_fresh(
        &db,
        &files,
        "member return inference change refreshes consumer",
    );
}

#[test]
fn type_alias_target_change_refreshes_chained_member_references() {
    let defs_id = FileId::new(609);
    let use_id = FileId::new(610);
    let initial = "\
---@class AliasAlpha
---@field hit integer
local AliasAlpha = {}
---@class AliasBeta
---@field shot string
local AliasBeta = {}
---@alias AliasTarget AliasAlpha
---@class AliasHolder
---@field child AliasTarget
local AliasHolder = {}
return AliasHolder
";
    let updated = initial.replace(
        "---@alias AliasTarget AliasAlpha",
        "---@alias AliasTarget AliasBeta",
    );
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("alias_types.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("alias_types_use.lua"),
            text: "local Holder = require(\"alias_types\")\nlocal value = Holder.child.hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;
    assert_incremental_matches_fresh(&db, &files, "type alias target change refreshes consumer");
}

#[test]
fn namespace_change_refreshes_unqualified_consumer_references() {
    let defs_id = FileId::new(611);
    let use_id = FileId::new(612);
    let initial = "\
---@namespace AlphaNs
---@class NsThing
---@field hit integer
local NsThing = {}
return NsThing
";
    let updated = initial.replace("---@namespace AlphaNs", "---@namespace BetaNs");
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("namespace_types.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("namespace_types_use.lua"),
            text: "---@namespace AlphaNs\nlocal thing = NsThing\nlocal value = thing.hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;
    assert_incremental_matches_fresh(
        &db,
        &files,
        "namespace change refreshes unqualified consumer",
    );
}

#[test]
fn require_reexport_chain_refreshes_consumer_references() {
    let leaf_id = FileId::new(613);
    let bridge_id = FileId::new(614);
    let use_id = FileId::new(615);
    let initial = "\
---@class LeafValue
---@field hit integer
local LeafValue = {}
return LeafValue
";
    let updated = initial.replace("---@field hit integer", "---@field hit string");
    let mut files = BTreeMap::new();
    files.insert(
        leaf_id,
        FileState {
            path: diff_root().join("reexport_leaf.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        bridge_id,
        FileState {
            path: diff_root().join("reexport_bridge.lua"),
            text: "local Leaf = require(\"reexport_leaf\")\nreturn Leaf\n".to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("reexport_use.lua"),
            text: "local Bridge = require(\"reexport_bridge\")\nlocal value = Bridge.hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    db.set_file(leaf_id, Some(files[&leaf_id].path.clone()), updated.clone());
    files.get_mut(&leaf_id).expect("leaf file").text = updated;
    assert_incremental_matches_fresh(&db, &files, "require re-export chain refreshes consumer");
}

#[test]
fn require_alias_member_reference_refreshes_after_export_edit() {
    let lib_id = FileId::new(616);
    let provider_id = FileId::new(617);
    let consumer_id = FileId::new(618);
    let mut files = BTreeMap::new();
    files.insert(
        lib_id,
        FileState {
            path: diff_root().join("direct_require_lib.lua"),
            text: "local Lib = {}\nreturn Lib\n".to_string(),
        },
    );
    files.insert(
        provider_id,
        FileState {
            path: diff_root().join("direct_require_provider.lua"),
            text: "local Lib = require(\"direct_require_lib\")\n".to_string(),
        },
    );
    files.insert(
        consumer_id,
        FileState {
            path: diff_root().join("require_alias_consumer.lua"),
            text: "local Lib = require(\"direct_require_lib\")\nlocal value = Lib.extra\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    let provider_path = files[&provider_id].path.clone();
    let updated = "local Lib = require(\"direct_require_lib\")\nfunction Lib.extra() end\n";
    db.set_file(provider_id, Some(provider_path), updated.to_string());
    files.get_mut(&provider_id).expect("provider file").text = updated.to_string();

    assert_incremental_matches_fresh(&db, &files, "direct require member reference");
    let extra = db
        .file_facts_of(provider_id)
        .expect("provider facts")
        .members
        .iter()
        .find(|member| member.key.to_path() == "extra")
        .expect("provider extra member");
    assert!(
        db.member_reference_ranges(&extra.id)
            .iter()
            .any(|(file_id, _)| *file_id == consumer_id),
        "consumer reference must refresh when the provider publishes via a require alias"
    );
}

#[test]
fn comment_only_edit_does_not_refresh_consumers() {
    let defs_id = FileId::new(621);
    let use_id = FileId::new(622);
    let initial = "\
---@class StableProvider
---@field hit integer
local StableProvider = {}
return StableProvider
";
    let mut files = BTreeMap::new();
    files.insert(
        defs_id,
        FileState {
            path: diff_root().join("stable_provider.lua"),
            text: initial.to_string(),
        },
    );
    files.insert(
        use_id,
        FileState {
            path: diff_root().join("stable_provider_use.lua"),
            text: "local Stable = require(\"stable_provider\")\nlocal value = Stable.hit\nreturn value\n"
                .to_string(),
        },
    );
    let mut db = build_fresh(&files);
    let consumer_before = Arc::clone(&db.file_cache(use_id).expect("consumer cache").references);

    let updated = format!("{initial}-- comment-only edit\n");
    db.set_file(defs_id, Some(files[&defs_id].path.clone()), updated.clone());
    files.get_mut(&defs_id).expect("defs file").text = updated;

    assert_incremental_matches_fresh(&db, &files, "comment-only edit");
    assert!(
        Arc::ptr_eq(
            &consumer_before,
            &db.file_cache(use_id).expect("consumer cache").references
        ),
        "a comment-only edit must not rebuild unchanged consumer references"
    );
}

#[test]
fn reload_with_open_file_override_matches_fresh_state() {
    let file_id = FileId::new(308);
    let path = diff_root().join("open_override.lua");
    let uri = file_path_to_uri(&path).expect("absolute test path");
    let disk_text = "---@class DiskOnly\nlocal x = 1\n";
    let open_text = "---@class OpenOverride\n---@field value string\nlocal x = {}\nreturn x\n";
    let mut db = SemanticDatabase::new();
    db.update_config(Arc::new(Emmyrc::default()));
    db.add_main_workspace(diff_root());
    db.reload_workspace_files(
        vec![(path.clone(), Some(disk_text.to_string()))],
        vec![(uri, open_text.to_string())],
    );
    let mut files = BTreeMap::new();
    files.insert(
        file_id,
        FileState {
            path,
            text: open_text.to_string(),
        },
    );
    // The reload allocated its own id; compare against a fresh DB that uses
    // the same id so SemanticIds line up.
    let actual_id = db
        .lookup_file_id(&file_path_to_uri(&files[&file_id].path).unwrap())
        .unwrap();
    let mut actual_files = BTreeMap::new();
    let state = files.remove(&file_id).unwrap();
    actual_files.insert(actual_id, state);
    assert_incremental_matches_fresh(&db, &actual_files, "reload workspace with open override");
}

const LIB_VARIANTS: &[&str] = &[
    "\
---@class Lib
---@field value integer
local Lib = {}
function Lib.get()
    return 1
end
return Lib
",
    "\
---@class Lib
local Lib = {}
---@overload fun(x: string): string
---@overload fun(x: integer): integer
function Lib.get(x)
    return x
end
return Lib
",
    "\
---@class Lib
local Lib = {}
---@version >5.2
function Lib.get()
    return 1
end
---@version <5.3
function Lib.old()
    return 0
end
return Lib
",
    "\
---@namespace Ns
---@class Thing
---@field n integer
function Thing.make()
end
",
    "\
---@class Shared
Shared = {}
function Shared.run()
end
",
    "\
local Lib = {}
Lib.x = 1
function Lib.get()
    return Lib.x
end
return Lib
",
    "\
---@class RandomAlpha
---@field hit integer
local RandomAlpha = {}
---@class RandomBeta
---@field shot string
local RandomBeta = {}
---@class RandomHolder
---@field child RandomAlpha
local RandomHolder = {}
return RandomHolder
",
    "\
---@class RandomBase
---@field hit integer
local RandomBase = {}
---@class RandomSub: RandomBase
---@field shot string
local RandomSub = {}
return RandomSub
",
    "return {}\n",
];

const MAIN_VARIANTS: &[&str] = &[
    "local M = require(\"{mod}\")\nlocal v = M.get()\nreturn v\n",
    "local M = require(\"{mod}\")\n---@type M\nlocal v = M\nreturn v\n",
    "---@class Local\nlocal L = {}\nlocal M = require(\"{mod}\")\nlocal x = M.value\nreturn x\n",
    "---@namespace Ns\nlocal t = Thing\nreturn t\n",
    "local s = Shared\nreturn s\n",
    "local M = require(\"{mod}\")\nlocal value = M.child.hit\nreturn value\n",
    "local M = require(\"{mod}\")\nlocal value = M.hit\nreturn value\n",
];

const CONSUMER_VARIANTS: &[&str] = &[
    "local M = require(\"{mod}\")\nlocal r = M.get()\nreturn r\n",
    "local t = {}\nfunction t.f()\n    return 1\nend\nreturn t.f()\n",
    "---@class Child: Lib\nlocal C = {}\nreturn C\n",
    "---@return string\n---@return nil, string err\nfunction f()\nend\nreturn f\n",
    "local M = require(\"{mod}\")\nlocal value = M.child.hit\nreturn value\n",
];

struct Scenario {
    lib_variant: usize,
    main_variant: usize,
    consumer_variant: usize,
    lib_path: PathBuf,
    consumer_present: bool,
}

impl Scenario {
    fn module_name(&self) -> String {
        let relative = self
            .lib_path
            .strip_prefix(diff_root())
            .expect("lib path under diff root");
        relative
            .with_extension("")
            .to_string_lossy()
            .replace(['/', '\\'], ".")
    }

    fn files(&self) -> BTreeMap<FileId, FileState> {
        let module_name = self.module_name();
        let mut files = BTreeMap::new();
        files.insert(
            FileId::new(400),
            FileState {
                path: self.lib_path.clone(),
                text: LIB_VARIANTS[self.lib_variant].replace("{mod}", &module_name),
            },
        );
        files.insert(
            FileId::new(401),
            FileState {
                path: diff_root().join("main.lua"),
                text: MAIN_VARIANTS[self.main_variant].replace("{mod}", &module_name),
            },
        );
        if self.consumer_present {
            files.insert(
                FileId::new(402),
                FileState {
                    path: diff_root().join("consumer.lua"),
                    text: CONSUMER_VARIANTS[self.consumer_variant].replace("{mod}", &module_name),
                },
            );
        }
        files
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn pick(&mut self, upper: usize) -> usize {
        (self.next() as usize) % upper
    }
}

#[test]
fn random_incremental_operations_match_a_fresh_database() {
    let mut rng = Rng(0x5EED_1A2B_3C4D_9F00);
    let mut scenario = Scenario {
        lib_variant: 0,
        main_variant: 0,
        consumer_variant: 0,
        lib_path: diff_root().join("lib.lua"),
        consumer_present: true,
    };
    let mut files = scenario.files();
    let mut db = build_fresh(&files);
    let mut operation_log = Vec::new();

    for step in 0..200 {
        let action = match rng.pick(10) {
            0..=2 => {
                scenario.lib_variant = rng.pick(LIB_VARIANTS.len());
                "mutate lib"
            }
            3..=5 => {
                scenario.main_variant = rng.pick(MAIN_VARIANTS.len());
                "mutate main"
            }
            6 => {
                scenario.consumer_present = true;
                scenario.consumer_variant = rng.pick(CONSUMER_VARIANTS.len());
                "write consumer"
            }
            7 => {
                scenario.consumer_present = !scenario.consumer_present;
                if scenario.consumer_present {
                    "re-add consumer"
                } else {
                    "remove consumer"
                }
            }
            8 => {
                scenario.lib_path = if scenario.lib_path == diff_root().join("lib.lua") {
                    diff_root().join("pkg").join("lib.lua")
                } else {
                    diff_root().join("lib.lua")
                };
                "rename lib module"
            }
            _ => "batch mutate main+consumer",
        };

        let new_files = scenario.files();
        if action == "batch mutate main+consumer" {
            scenario.main_variant = rng.pick(MAIN_VARIANTS.len());
            if scenario.consumer_present {
                scenario.consumer_variant = rng.pick(CONSUMER_VARIANTS.len());
            }
            let batch_files = scenario.files();
            let mut changes = Vec::new();
            for id in [FileId::new(401), FileId::new(402)] {
                if let Some(state) = batch_files.get(&id) {
                    let uri = file_path_to_uri(&state.path).expect("absolute test path");
                    changes.push((uri, Some(state.text.clone())));
                }
            }
            db.apply_batch(BatchChange { files: changes });
            files = batch_files;
        } else {
            for (&file_id, state) in &new_files {
                let unchanged = files.get(&file_id).is_some_and(|old| old == state);
                if !unchanged {
                    db.set_file(file_id, Some(state.path.clone()), state.text.clone());
                }
            }
            for file_id in files.keys() {
                if !new_files.contains_key(file_id) {
                    db.remove_file(*file_id);
                }
            }
            files = new_files;
        }

        operation_log.push(format!("{step}: {action}"));
        let context = format!(
            "step {step} after {action}; operations: {}",
            operation_log.join("; ")
        );
        assert_incremental_matches_fresh(&db, &files, &context);
    }
}
