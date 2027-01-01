use std::path::PathBuf;
use std::sync::Arc;

use emmylua_parser::{LuaAstNode, LuaIndexExpr};
use rowan::{TextRange, TextSize};
use smol_str::SmolStr;

use crate::SemanticDatabase;
use crate::check::{CheckConfig, check_file};
use crate::def::{
    ConstructorReturnMode, DeclKind, LuaMemberKey, MemberSource, MemberUse, ModuleExport,
    SemanticId, TypeDefKind, TypeVisibility,
};
use crate::facts::FileFacts;
use crate::flow::{FlowId, FlowNodeKind};
use crate::semantic_db::tests::portable_test_root;
use crate::types::{LiteralShell, PrimitiveType, TypeShell};
use crate::{
    DiagnosticCode, Emmyrc, EmmyrcWorkspaceModuleMap, FileId, LuaType, LuaTypeDeclId,
    SemanticModel, VirtualWorkspace, WorkspaceFolder, WorkspaceId, file_path_to_uri,
};

fn setup() -> SemanticDatabase {
    let mut db = SemanticDatabase::new();
    db.update_config(Arc::new(Emmyrc::default()));
    db
}

/// Register a file at `path`, resolved under [`portable_test_root`].
///
/// Callers pass a bare file name (`"a.lua"`). Resolving it here makes every fixture
/// path absolute by construction, which matters because two path-keyed layers
/// reject relative input: `file_path_to_uri` (via `Url::from_file_path`) and
/// `best_workspace_root` (via `Path::strip_prefix`). Windows-style literals like
/// `C:/ws/a.lua` are absolute on Windows only, so using them made URI- and
/// workspace-dependent tests pass there and fail elsewhere.
fn set_test_file(db: &mut SemanticDatabase, file_id: u32, path: &str, source: &str) -> FileId {
    let fid = FileId::new(file_id);
    db.set_file(
        fid,
        Some(portable_test_file_in_root(path)),
        source.to_string(),
    );
    fid
}

/// An absolute path that exists on any platform.
///
/// Tests must not use Windows-style literals such as `C:/ws/a.lua`: that string is
/// absolute on Windows but *relative* on Unix, and `file_path_to_uri` (which goes
/// through `Url::from_file_path`) rejects relative paths. The resulting `None` URI
/// is stored as a file without a URI, so URI-dependent assertions failed on CI
/// while passing on Windows.
pub(crate) fn portable_test_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

/// [`set_test_file`] but with a platform-independent absolute path.
fn set_test_file_portable(
    db: &mut SemanticDatabase,
    file_id: u32,
    name: &str,
    source: &str,
) -> FileId {
    let fid = FileId::new(file_id);
    db.set_file(fid, Some(portable_test_path(name)), source.to_string());
    fid
}

fn decl_local(facts: &FileFacts, name: &str) -> SemanticId {
    facts
        .decls
        .iter()
        .find(|decl| decl.name == name)
        .expect("decl not found")
        .id
        .clone()
}

fn assert_primitive(shell: &TypeShell, p: PrimitiveType) {
    assert_eq!(
        shell,
        &TypeShell::Primitive(p),
        "expected {:?}, got {:?}",
        p,
        shell
    );
}

#[test]
fn test_file_facts_extracts_decls_and_scopes() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local a = 1\nlocal b = 2");

    let facts = db.analysis().file_facts(fid).expect("facts");
    assert_eq!(facts.decls.len(), 2);
    assert_eq!(facts.decls[0].name, "a");
    assert_eq!(facts.decls[1].name, "b");
    // chunk + block + 2×local stat
    assert_eq!(facts.scopes.len(), 4);
}

#[test]
fn test_file_facts_cache_invalidates_on_text_and_metadata_update() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local a = 1");
    assert_eq!(db.analysis().file_facts(fid).expect("facts").decls.len(), 1);

    // Pure text update reuses the VFS state but must still invalidate per-file facts.
    set_test_file(
        &mut db,
        1,
        "a.lua",
        "local a = 1
local b = 2",
    );
    let facts = db
        .analysis()
        .file_facts(fid)
        .expect("facts after text update");
    assert_eq!(facts.decls.len(), 2);
    assert!(facts.decls.iter().any(|decl| decl.name == "b"));

    // Path/metadata update publishes a new VFS state and also replaces the facts cell.
    set_test_file(&mut db, 1, "b.lua", "local c = 3");
    let facts = db
        .analysis()
        .file_facts(fid)
        .expect("facts after metadata update");
    assert_eq!(facts.decls.len(), 1);
    assert!(facts.decls.iter().any(|decl| decl.name == "c"));
}

#[test]
fn test_decl_type_from_literal_initializer() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local a = 1");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    assert_primitive(
        &db.analysis().decl_type(fid, a).expect("type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_decl_type_name_resolution_chain() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local x = 1\nlocal y = x");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let y = decl_local(&facts, "y");
    assert_primitive(
        &db.analysis().decl_type(fid, y).expect("type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_decl_type_self_reference_cycle_fixpoint() {
    let mut db = setup();
    // `local a = a or 1`: a's type depends on itself → triggers semantic's native fixpoint.
    let fid = set_test_file(&mut db, 1, "a.lua", "local a = a or 1");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    assert_primitive(
        &db.analysis().decl_type(fid, a).expect("type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_decl_type_forward_reference_chain() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local a = b or 1\nlocal b = a or 2");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    let b = decl_local(&facts, "b");
    assert_primitive(
        &db.analysis().decl_type(fid, a).expect("a type"),
        PrimitiveType::Integer,
    );
    assert_primitive(
        &db.analysis().decl_type(fid, b).expect("b type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_decl_type_param_and_function() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "function foo(x)\nend");

    let facts = db.analysis().file_facts(fid).expect("facts");
    assert!(
        facts
            .decls
            .iter()
            .any(|d| d.name == "foo" && d.kind == DeclKind::Global)
    );
    assert!(
        facts
            .decls
            .iter()
            .any(|d| d.name == "x" && d.kind == DeclKind::Param)
    );
}

#[test]
fn test_resolve_type_def_public_cross_file() {
    let mut db = setup();
    // Default (no visibility) → Public → Global("Foo").
    set_test_file(&mut db, 1, "def.lua", "---@class Foo\nlocal Foo = {}");
    set_test_file(&mut db, 2, "other.lua", "local Bar = 1");

    let def = db
        .analysis()
        .resolve_type_def(FileId::new(2), "Foo")
        .expect("Foo resolves from other file");
    assert_eq!(def.name, "Foo");
    assert_eq!(def.full_name, "Foo");
    assert_eq!(def.file_id, FileId::new(1));
    assert_eq!(def.kind, TypeDefKind::Class);
    assert_eq!(def.visibility, TypeVisibility::Public);
    assert!(
        db.analysis()
            .resolve_type_def(FileId::new(2), "Bar")
            .is_none()
    );
    assert!(
        db.analysis()
            .resolve_type_def(FileId::new(2), "Missing")
            .is_none()
    );
}

#[test]
fn test_workspace_type_index_invalidates_after_text_update() {
    let mut db = setup();
    set_test_file(
        &mut db,
        1,
        "def.lua",
        "---@class Foo
local Foo = {}",
    );
    set_test_file(&mut db, 2, "other.lua", "local x = 1");

    assert!(
        db.analysis()
            .resolve_type_def(FileId::new(2), "Foo")
            .is_some(),
        "Foo should resolve before the text update"
    );

    // Pure text update removes the class; the plain workspace index must refresh.
    set_test_file(&mut db, 1, "def.lua", "local x = 1");
    assert!(
        db.analysis()
            .resolve_type_def(FileId::new(2), "Foo")
            .is_none(),
        "Foo should no longer resolve after the text update"
    );
}

#[test]
fn test_resolve_type_def_private_same_file_only() {
    let mut db = setup();
    // `---@class (private) Foo` → File(file1, "Foo"): only resolvable from file1.
    set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class (private) Foo\nlocal Foo = {}",
    );
    set_test_file(&mut db, 2, "b.lua", "local use = Foo");

    // Resolves from the same file; not from other files (scope isolation).
    let in_file = db
        .analysis()
        .resolve_type_def(FileId::new(1), "Foo")
        .expect("same file");
    assert_eq!(in_file.visibility, TypeVisibility::Private);
    assert!(
        db.analysis()
            .resolve_type_def(FileId::new(2), "Foo")
            .is_none()
    );
}

#[test]
fn test_resolve_type_def_prefers_same_file_private_over_global() {
    let mut db = setup();
    // file1 has both `(private) Foo` and global `Foo`; same-file resolution prefers the private one.
    set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class (private) Foo\nlocal Foo = {}",
    );
    set_test_file(&mut db, 2, "defs.lua", "---@class Foo\nlocal Foo = {}");

    let in_a = db
        .analysis()
        .resolve_type_def(FileId::new(1), "Foo")
        .expect("file1 Foo");
    assert_eq!(in_a.file_id, FileId::new(1));
    assert_eq!(in_a.visibility, TypeVisibility::Private);

    // file2 has no private Foo → resolves to the global Foo (defined in file2).
    let in_b = db
        .analysis()
        .resolve_type_def(FileId::new(2), "Foo")
        .expect("file2 Foo");
    assert_eq!(in_b.file_id, FileId::new(2));
}

#[test]
fn test_resolve_type_def_namespace_qualified() {
    let mut db = setup();
    // `@namespace pkg` → full_name = "pkg.Foo" (Public → Global). Same-file lookup resolves through the namespace qualifier.
    set_test_file(
        &mut db,
        1,
        "pkg.lua",
        "---@namespace pkg\n---@class Foo\nlocal Foo = {}",
    );
    set_test_file(&mut db, 2, "use.lua", "local x = pkg.Foo");

    // In a namespace file, the bare name resolves through the qualified name to Global("pkg.Foo").
    let def = db
        .analysis()
        .resolve_type_def(FileId::new(1), "Foo")
        .expect("qualified");
    assert_eq!(def.full_name, "pkg.Foo");
    assert_eq!(def.file_id, FileId::new(1));

    // In a non-namespace file, the bare name does not resolve (pkg.Foo is not a bare-name global).
    assert!(
        db.analysis()
            .resolve_type_def(FileId::new(2), "Foo")
            .is_none()
    );
}

#[test]
fn test_find_decl_by_offset_and_range() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local alpha = 1\nlocal beta = 2");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let alpha = decl_local(&facts, "alpha");
    let range = db.analysis().decl_range(fid, alpha.clone()).expect("range");
    assert_eq!(
        db.analysis()
            .decls(fid)
            .unwrap()
            .iter()
            .find(|d| d.id == alpha)
            .expect("alpha")
            .name,
        "alpha"
    );

    // Offset covered by the name token → that decl.
    let hit = db
        .analysis()
        .decl_by_offset(fid, range.start())
        .expect("hit");
    assert_eq!(hit, alpha);
    // Outside the name range (e.g. at a numeric literal) → no hit.
    let miss_offset = range.end() + TextSize::new(10);
    assert!(db.analysis().decl_by_offset(fid, miss_offset).is_none());
}

#[test]
fn test_syntax_tree_and_parse_errors() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local a = 1");

    assert!(db.analysis().syntax_tree(fid).is_some());
    assert!(db.analysis().chunk(fid).is_some());
    assert!(db.analysis().parse_errors(fid).is_none());

    let bad = set_test_file(&mut db, 2, "bad.lua", "local = =");
    assert!(db.analysis().parse_errors(bad).is_some());
}

#[test]
fn test_decl_type_doc_annotation() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "---@type string\nlocal a");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    assert_primitive(
        &db.analysis().decl_type(fid, a).expect("type"),
        PrimitiveType::String,
    );
}

#[test]
fn test_decl_type_doc_annotation_wins_over_initializer() {
    let mut db = setup();
    // `---@type` takes precedence over the initializer.
    let fid = set_test_file(&mut db, 1, "a.lua", "---@type string\nlocal a = 1");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    assert_primitive(
        &db.analysis().decl_type(fid, a).expect("type"),
        PrimitiveType::String,
    );
}

#[test]
fn test_decl_type_doc_annotation_union() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "---@type number | string\nlocal a");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    let shell = db.analysis().decl_type(fid, a).expect("type");
    assert_eq!(
        shell,
        TypeShell::Union(vec![
            TypeShell::Primitive(PrimitiveType::Number),
            TypeShell::Primitive(PrimitiveType::String)
        ])
    );
}

#[test]
fn test_decl_type_doc_annotation_named_type() {
    let mut db = setup();
    set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class Foo\nlocal Foo = {}\n---@type Foo\nlocal a",
    );
    let fid = FileId::new(1);

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    let shell = db.analysis().decl_type(fid, a).expect("type");
    assert_eq!(shell, TypeShell::Named("Foo".into()));
}

#[test]
fn test_decl_type_lua_projection() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@type string\nlocal a = 1\n---@class Bar\nlocal Bar = {}\n---@type Bar\nlocal b",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    let b = decl_local(&facts, "b");

    // Primitive type projection.
    let a_type = db.analysis().decl_type_lua(fid, a).expect("a lua type");
    assert_eq!(a_type, LuaType::String);

    // Named type → Ref (global).
    let b_type = db.analysis().decl_type_lua(fid, b).expect("b lua type");
    assert_eq!(b_type, LuaType::Ref(LuaTypeDeclId::global("Bar")));
}

#[test]
fn test_member_extraction_and_keys() {
    let mut db = setup();
    // Table field + assigned member + method.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local T = { foo = 1 }\nT.bar = 'x'\nfunction T:method() end",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let t = decl_local(&facts, "T");
    let keys = db.analysis().member_keys_of_decl(fid, t.clone());
    assert_eq!(keys, vec!["bar", "foo", "method"]);

    // Table field member owner = Decl(T).
    assert!(
        facts
            .members
            .iter()
            .any(|m| { m.owner == t && m.key.name() == Some("foo") })
    );
    // Method.
    let method = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("method"))
        .expect("method member");
    assert!(method.is_method);
}

#[test]
fn test_member_type() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local T = { foo = 1 }\nfunction T.bar() end\nT.baz = 'x'",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let find = |name: &str| {
        facts
            .members
            .iter()
            .position(|m| m.key.name() == Some(name))
            .map(|i| facts.members[i].id.clone())
            .expect("member")
    };

    assert_primitive(
        &db.analysis().member_type(fid, find("foo")).expect("foo"),
        PrimitiveType::Integer,
    );
    assert_primitive(
        &db.analysis().member_type(fid, find("bar")).expect("bar"),
        PrimitiveType::Function,
    );
    assert_primitive(
        &db.analysis().member_type(fid, find("baz")).expect("baz"),
        PrimitiveType::String,
    );
}

#[test]
fn test_member_type_via_name_reference() {
    let mut db = setup();
    // Member value references a local → goes through decl_type.
    let fid = set_test_file(&mut db, 1, "a.lua", "local x = 1\nlocal T = {}\nT.a = x");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a_local = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("a"))
        .map(|m| m.id.clone())
        .expect("member a");
    assert_primitive(
        &db.analysis().member_type(fid, a_local).expect("a type"),
        PrimitiveType::Integer,
    );
}

// 两种可选字段写法在直接查询声明类型时均应保留 nil, 包括未实例化的泛型.
#[test]
fn test_optional_field_member_type_includes_nil() {
    let nil = TypeShell::Primitive(PrimitiveType::Nil);

    // value? string → string | nil.
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "optional.lua",
        r#"
---@class Optional
---@field value? string
"#,
    );
    let facts = db.analysis().file_facts(fid).expect("facts");
    let member = facts
        .members
        .iter()
        .find(|member| member.key.name() == Some("value"))
        .expect("field");
    let actual = db
        .analysis()
        .member_type(fid, member.id.clone())
        .expect("member type");
    let mut expected = TypeShell::Primitive(PrimitiveType::String);
    expected.merge(nil.clone());
    assert_eq!(actual, expected, "value? string");

    // value string? → string | nil.
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "optional.lua",
        r#"
---@class Optional
---@field value string?
"#,
    );
    let facts = db.analysis().file_facts(fid).expect("facts");
    let member = facts
        .members
        .iter()
        .find(|member| member.key.name() == Some("value"))
        .expect("field");
    let actual = db
        .analysis()
        .member_type(fid, member.id.clone())
        .expect("member type");
    let mut expected = TypeShell::Primitive(PrimitiveType::String);
    expected.merge(nil.clone());
    assert_eq!(actual, expected, "value string?");

    // value? T → T | nil, 泛型未实例化时同样保留 nil.
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "optional.lua",
        r#"
---@class Optional<T>
---@field value? T
"#,
    );
    let facts = db.analysis().file_facts(fid).expect("facts");
    let member = facts
        .members
        .iter()
        .find(|member| member.key.name() == Some("value"))
        .expect("field");
    let actual = db
        .analysis()
        .member_type(fid, member.id.clone())
        .expect("member type");
    let mut expected = TypeShell::Generic("T".into());
    expected.merge(nil.clone());
    assert_eq!(actual, expected, "value? T");

    // value T? → T | nil.
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "optional.lua",
        r#"
---@class Optional<T>
---@field value T?
"#,
    );
    let facts = db.analysis().file_facts(fid).expect("facts");
    let member = facts
        .members
        .iter()
        .find(|member| member.key.name() == Some("value"))
        .expect("field");
    let actual = db
        .analysis()
        .member_type(fid, member.id.clone())
        .expect("member type");
    let mut expected = TypeShell::Generic("T".into());
    expected.merge(nil.clone());
    assert_eq!(actual, expected, "value T?");
}

// 从可选字段推导成员类型时应保留 nil, 包括泛型字段的实例化.
#[test]
fn test_optional_field_assignment_retains_nil_in_member_type() {
    let nil = TypeShell::Primitive(PrimitiveType::Nil);

    // 非泛型: 形参类型就是字段所属类型, 赋值后成员类型应为 string | nil.
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "optional.lua",
        r#"
local M = {}
---@class Optional
---@field value? string
---@param optional Optional
local function init(optional)
    M.value = optional.value
end
"#,
    );
    let facts = db.analysis().file_facts(fid).expect("facts");
    let member = facts
        .members
        .iter()
        .find(|member| {
            member.key.name() == Some("value")
                && matches!(member.source, MemberSource::Runtime { .. })
        })
        .expect("inferred member");
    let actual = db
        .analysis()
        .member_type(fid, member.id.clone())
        .expect("member type");
    let mut expected = TypeShell::Primitive(PrimitiveType::String);
    expected.merge(nil.clone());
    assert_eq!(actual, expected, "Optional");

    // 泛型实例化: T 绑定为 string, 成员类型仍应为 string | nil.
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "optional.lua",
        r#"
local M = {}
---@class Optional<T>
---@field value? T
---@param optional Optional<string>
local function init(optional)
    M.value = optional.value
end
"#,
    );
    let facts = db.analysis().file_facts(fid).expect("facts");
    let member = facts
        .members
        .iter()
        .find(|member| {
            member.key.name() == Some("value")
                && matches!(member.source, MemberSource::Runtime { .. })
        })
        .expect("inferred member");
    let actual = db
        .analysis()
        .member_type(fid, member.id.clone())
        .expect("member type");
    let mut expected = TypeShell::Primitive(PrimitiveType::String);
    expected.merge(nil.clone());
    assert_eq!(actual, expected, "Optional<string>");
}

#[test]
fn test_member_global_root() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "M.x = 1");

    let facts = db.analysis().file_facts(fid).expect("facts");
    assert!(facts.members.iter().any(|m| {
        matches!(&m.owner, SemanticId::Name(n) if n.as_str() == "M") && m.key.name() == Some("x")
    }));
}

#[test]
fn test_member_chain_resolution() {
    let mut db = setup();
    // T.a = T.b; T.b = 1 → a resolves to Integer through the IndexExpr member chain.
    let fid = set_test_file(&mut db, 1, "a.lua", "local T = {}\nT.a = T.b\nT.b = 1");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a_local = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("a"))
        .map(|m| m.id.clone())
        .expect("member a");
    assert_primitive(
        &db.analysis().member_type(fid, a_local).expect("a type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_member_phase2_cross_file_resolution() {
    let mut db = setup();
    // File B: global M + M.x.
    set_test_file(&mut db, 2, "b.lua", "M = {}\nM.x = 1\nfunction M.f() end");
    // File A: M.x reference (reading does not create members; only verifies phase 2 linking).
    let fid = set_test_file(&mut db, 1, "a.lua", "local y = M.x");
    let _ = db.analysis().file_facts(fid).expect("facts");

    // Phase 2: Name("M") links to file B's global M.
    let owner = db
        .analysis()
        .resolve_owner(SemanticId::name(SmolStr::new("M")));
    let decl_b = owner.expect("resolve M");
    assert!(
        matches!(&decl_b, SemanticId::Decl(_)),
        "Name(\"M\") 应解析为全局声明"
    );

    // Look up cross-file members by name (B's members all use Name("M") as the key).
    let members = db
        .analysis()
        .members_of_owner(SemanticId::name(SmolStr::new("M")));
    let names: Vec<&str> = members.iter().map(|m| m.name.as_str()).collect();
    assert!(names.contains(&"x"), "文件 B 的成员 x: {:?}", names);
    assert!(names.contains(&"f"), "文件 B 的方法 f: {:?}", names);
    let x_member = members
        .iter()
        .find(|m| m.name == "x")
        .expect("member x")
        .clone();
    assert_eq!(x_member.file_id, FileId::new(2));
    assert_primitive(
        &db.analysis()
            .member_type(x_member.file_id, x_member.id.clone())
            .expect("x type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_member_phase2_name_chain_resolution() {
    let mut db = setup();
    // File B: M = {}; M.N = {}; M.N.z = 1.
    set_test_file(&mut db, 2, "b.lua", "M = {}\nM.N = {}\nM.N.z = 1");
    // File A: reads M.N.z.
    let fid = set_test_file(&mut db, 1, "a.lua", "local v = M.N.z");

    // Name("M.N") → global M → member N (file B).
    let owner = db
        .analysis()
        .resolve_owner(SemanticId::name(SmolStr::new("M.N")));
    let n_member = owner.expect("resolve M.N");
    assert!(
        matches!(&n_member, SemanticId::Member(_)),
        "Name(\"M.N\") 应解析为成员"
    );
    let facts_b = db.analysis().file_facts(FileId::new(2)).expect("facts B");
    let _ = facts_b;
    // z is a member of N: members are declared with Name("M.N") as key and looked up by name key (cross-file).
    let zs = db
        .analysis()
        .members_of_owner(SemanticId::name(SmolStr::new("M.N")))
        .into_iter()
        .map(|m| m.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(zs, vec![SmolStr::new("z")]);

    // Semantic integrity: M.N accesses in a.lua are independent of b.lua ordering.
    let _ = db.analysis().syntax_tree(fid);
}

#[test]
fn test_member_cycle_converges() {
    let mut db = setup();
    // Real member cycle: T.a = T.b; T.b = T.a → semantic cycle_fn converges (Unknown, no panic).
    let fid = set_test_file(&mut db, 1, "a.lua", "local T = {}\nT.a = T.b\nT.b = T.a");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a_local = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("a"))
        .map(|m| m.id.clone())
        .expect("member a");
    let b_local = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("b"))
        .map(|m| m.id.clone())
        .expect("member b");

    // Converges (Unknown), no panic.
    let _ = db.analysis().member_type(fid, a_local);
    let _ = db.analysis().member_type(fid, b_local);
}

/// Lowering a union merges its members one by one, so a merge must not compare the members
/// already there with each other again (N members were O(N³)).
#[test]
#[ntest::timeout(5000)]
fn test_large_doc_union_lowers_fast() {
    const MEMBERS: usize = 2000;
    let members: Vec<String> = (0..MEMBERS).map(|i| format!("\"k{i}\"")).collect();
    // The repeated first member is dropped.
    let source = format!("---@type {}|\"k0\"\nlocal x", members.join("|"));
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", &source);
    let facts = db.analysis().file_facts(fid).expect("facts");
    let x = decl_local(&facts, "x");
    let TypeShell::Union(shells) = db.analysis().decl_type(fid, x).expect("x") else {
        panic!("not a union");
    };
    assert_eq!(shells.len(), MEMBERS);
}

/// `x or y` turns the `boolean` of `x` into `true`, which may already be a member.
#[test]
fn test_or_keeps_union_members_distinct() {
    let mut db = setup();
    let source = "---@type boolean|true|string\nlocal x\nlocal y = x or 1";
    let fid = set_test_file(&mut db, 1, "a.lua", source);
    let facts = db.analysis().file_facts(fid).expect("facts");
    let y = decl_local(&facts, "y");
    let TypeShell::Union(shells) = db.analysis().decl_type(fid, y).expect("y") else {
        panic!("not a union");
    };
    for (i, shell) in shells.iter().enumerate() {
        assert!(!shells[..i].contains(shell), "repeated member: {shells:?}");
    }
    assert!(shells.contains(&TypeShell::Literal(LiteralShell::Boolean(true))));
}

#[test]
fn test_expr_logic_and_comparison() {
    let mut db = setup();
    // and → merge; comparison → boolean; .. → string.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local a = true and 'x'\nlocal b = 1 < 2\nlocal c = 'a' .. 'b'",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    let b = decl_local(&facts, "b");
    let c = decl_local(&facts, "c");

    let a_shell = db.analysis().decl_type(fid, a).expect("a");
    assert!(a_shell == TypeShell::Primitive(PrimitiveType::String));
    assert_primitive(
        &db.analysis().decl_type(fid, b).expect("b"),
        PrimitiveType::Boolean,
    );
    assert_primitive(
        &db.analysis().decl_type(fid, c).expect("c"),
        PrimitiveType::String,
    );
}

#[test]
fn test_phase2_cross_file_member_in_expr_type() {
    let mut db = setup();
    // File B: member x = 1 of global M.
    set_test_file(&mut db, 2, "b.lua", "M = {}\nM.x = 1");
    // File A: local y = M.x — cross-file member reference.
    let fid = set_test_file(&mut db, 1, "a.lua", "local y = M.x");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let y = decl_local(&facts, "y");
    assert_primitive(
        &db.analysis().decl_type(fid, y).expect("y type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_phase2_invalidation_on_other_file_change() {
    let mut db = setup();
    set_test_file(&mut db, 2, "b.lua", "M = {}\nM.x = 1");
    let fid = set_test_file(&mut db, 1, "a.lua", "local y = M.x");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let y = decl_local(&facts, "y");
    // Editing B: M.x type changes → A's y type must invalidate and update (workspace-keyed).
    set_test_file(&mut db, 2, "b.lua", "M = {}\nM.x = 's'");
    assert_primitive(
        &db.analysis().decl_type(fid, y).expect("y type"),
        PrimitiveType::String,
    );
}

#[test]
fn test_member_keys_of_owner_merges_field_and_runtime() {
    let mut db = setup();
    // B: class M has @field f; also global runtime M.x = 1 (key = Name("M")).
    set_test_file(
        &mut db,
        2,
        "b.lua",
        "---@class M\n---@field f number\nM.x = 1",
    );
    let _fid = set_test_file(&mut db, 1, "a.lua", "local v = M");

    // Completion scenario: the `M.` prefix at the cursor resolves to Name("M") (unresolved global name).
    let name_owner = SemanticId::name(SmolStr::new("M"));
    let keys = db.analysis().member_keys_of_owner(name_owner.clone());
    // Union of @field (resolve → TypeDef key) and runtime (Name key).
    assert!(keys.contains(&SmolStr::new("f")), "含 @field: {:?}", keys);
    assert!(
        keys.contains(&SmolStr::new("x")),
        "含运行时成员: {:?}",
        keys
    );

    // The concrete id (TypeDef) only has its own members (@field).
    let resolved = db.analysis().resolve_owner(name_owner).expect("resolve M");
    assert!(matches!(&resolved, SemanticId::TypeDef(_)), "类型优先");
    let concrete_keys = db.analysis().member_keys_of_owner(resolved);
    assert!(concrete_keys.contains(&SmolStr::new("f")));
    assert!(
        !concrete_keys.contains(&SmolStr::new("x")),
        "具体 id 不含 Name 键运行时成员"
    );
}

#[test]
fn test_doc_generic_param_binding() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@generic T\n---@param x T\nfunction id(x)\nend",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    let shell = db
        .analysis()
        .param_type(fid, sig.closure_syntax, 0)
        .expect("param type");
    assert_eq!(
        shell,
        TypeShell::Generic(SmolStr::new("T")),
        "T 应绑定为泛型参数"
    );
}

#[test]
fn test_doc_fun_type_structured() {
    let mut db = setup();
    // fun(a: number): string → structured function type candidate.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@type fun(a: number): string\nlocal f",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let f = decl_local(&facts, "f");
    let shell = db.analysis().decl_type(fid, f).expect("f type");
    let candidate = shell.first_result();
    let TypeShell::Function(fun) = candidate else {
        panic!("expected Function candidate, got {:?}", candidate);
    };
    assert_eq!(fun.params[0], TypeShell::Primitive(PrimitiveType::Number));
    assert_eq!(fun.returns, TypeShell::Primitive(PrimitiveType::String));
}

#[test]
fn test_doc_named_type_resolves_cross_file() {
    let mut db = setup();
    // B: class Foo.
    set_test_file(&mut db, 2, "b.lua", "---@class Foo\nlocal Foo = {}");
    // A: ---@type Foo.
    let fid = set_test_file(&mut db, 1, "a.lua", "---@type Foo\nlocal a");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    let shell = db.analysis().decl_type(fid, a).expect("a type");
    assert_eq!(
        shell,
        TypeShell::Named(SmolStr::new("Foo")),
        "Foo 解析到 TypeDef 全名"
    );
}

#[test]
fn test_cross_file_global_name_fallback() {
    let mut db = setup();
    // B: global M (table) and pure class C.
    set_test_file(
        &mut db,
        2,
        "b.lua",
        "M = {}\nM.x = 1\n---@class C\nlocal C = {}",
    );
    // A: local y = M (M is in B); local c = C (pure type name).
    let fid = set_test_file(&mut db, 1, "a.lua", "local y = M\nlocal c = C");

    let facts = db.analysis().file_facts(fid).expect("facts");
    // Global M falls back → decl_type(its declaration) = table literal (synthesized Table type).
    let y = decl_local(&facts, "y");
    let y_shell = db.analysis().decl_type(fid, y).expect("y type");
    assert!(
        matches!(y_shell, TypeShell::Table(_)),
        "M 的类型应为合成 Table: {:?}",
        y_shell
    );
    // Pure type name C → Named("C").
    let c = decl_local(&facts, "c");
    let shell = db.analysis().decl_type(fid, c).expect("c type");
    assert_eq!(
        shell,
        TypeShell::Named(SmolStr::new("C")),
        "纯类型名回退到 Named"
    );
}

#[test]
fn test_require_module_resolution() {
    let mut db = setup();
    // B: module exports M (member x = 1).
    set_test_file(&mut db, 2, "b.lua", "M = {}\nM.x = 1\nreturn M");
    // A: require('b') → Named("M"); m.x → cross-file member.
    let fid = set_test_file(&mut db, 1, "a.lua", "local m = require('b')\nlocal v = m.x");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let m = decl_local(&facts, "m");
    let m_shell = db.analysis().decl_type(fid, m).expect("m type");
    assert!(
        m_shell.any(|candidate| matches!(candidate, TypeShell::Table(table) if table.file_id == 2))
            && m_shell.any(|candidate| matches!(candidate, TypeShell::Named(name) if name == "M")),
        "require 返回模块导出的表 + 名字身份: {:?}",
        m_shell
    );
    // m.x → member x of the exported M (cross-file).
    let v = decl_local(&facts, "v");
    assert_primitive(
        &db.analysis().decl_type(fid, v).expect("v type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_require_module_subdir_suffix() {
    let mut db = setup();
    // B: subdirectory module returns an integer.
    set_test_file(&mut db, 2, "sub/mod.lua", "return 42");
    // A: require('sub.mod') suffix match → Integer.
    let fid = set_test_file(&mut db, 1, "a.lua", "local n = require('sub.mod')");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let n = decl_local(&facts, "n");
    assert_primitive(
        &db.analysis().decl_type(fid, n).expect("n type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_invalidation_granularity_cross_file_decl_reexecutes() {
    let mut db = setup();
    // A: local y = M.x (cross-file) → should depend on workspace and re-execute after editing B.
    set_test_file(&mut db, 2, "b.lua", "M = {}\nM.x = 1");
    let fid = set_test_file(&mut db, 1, "a.lua", "local y = M.x");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let y = decl_local(&facts, "y");
    assert_primitive(
        &db.analysis().decl_type(fid, y.clone()).expect("y"),
        PrimitiveType::Integer,
    );

    // 所有相关查询已经是普通函数，这里只验证跨文件编辑后结果确实刷新为 String。
    set_test_file(
        &mut db,
        2,
        "b.lua",
        "M = {}
M.x = 's'",
    );
    let y_after = db.analysis().decl_type(fid, y.clone()).expect("y");
    assert_primitive(&y_after, PrimitiveType::String);
    // 再次读取仍是 String（普通函数每次都会基于最新 workspace 索引计算结果）。
    assert_primitive(
        &db.analysis().decl_type(fid, y).expect("y"),
        PrimitiveType::String,
    );
}

#[test]
fn test_file_exports_identity_memo() {
    let mut db = setup();
    let fid1 = set_test_file(&mut db, 1, "a.lua", "M = {}\nM.x = 1");
    let fid2 = set_test_file(&mut db, 2, "b.lua", "N = {}");

    let exports1 = db.analysis().file_exports(fid1).expect("exports1");
    assert_eq!(exports1.file_id, fid1);
    assert!(exports1.globals.iter().any(|g| g.name == "M"));
    assert!(exports1.members.iter().any(|m| m.key.to_path() == "x"));

    set_test_file(&mut db, 2, "b.lua", "N = {}\nN.y = 2");
    let edited = db.analysis().file_exports(fid2).expect("exports2");
    assert!(edited.members.iter().any(|m| m.key.to_path() == "y"));
}

#[test]
fn test_module_and_deprecated_file_cache() {
    let mut db = setup();
    let fid1 = set_test_file(&mut db, 1, "a.lua", "---@deprecated\nOld = 1\nreturn {}");
    let fid2 = set_test_file(&mut db, 2, "b.lua", "---@deprecated\nNew = 1\nreturn {}");

    assert_eq!(
        db.file_module_entry_of(fid1)
            .map(|entry| entry.full_module_name.clone()),
        Some("a".into())
    );
    assert_eq!(
        db.file_module_entry_of(fid2)
            .map(|entry| entry.full_module_name.clone()),
        Some("b".into())
    );
    assert!(
        db.file_deprecated_of(fid1)
            .is_some_and(|data| data.names.iter().any(|name| name == "Old"))
    );

    set_test_file(&mut db, 2, "b.lua", "return {}");
    assert!(
        db.file_deprecated_of(fid2)
            .is_some_and(|data| data.names.is_empty())
    );
}
#[test]
fn test_semantic_model_file_exports_and_signature_api() {
    let mut db = setup();
    let fid_impl = set_test_file(
        &mut db,
        1,
        "impl.lua",
        "---@param x integer\n---@return string\nfunction f(x) end\nM = {}\nM.v = 1",
    );
    let fid_use = set_test_file(&mut db, 2, "use.lua", "local n = 1");

    let model = SemanticModel::new(&db, fid_use);
    let exports = model.file_exports(fid_impl).expect("exports");
    assert!(exports.globals.iter().any(|g| g.name == "f"));
    assert!(exports.members.iter().any(|m| m.key.to_path() == "v"));
    assert_eq!(
        model.file_exports_current().map(|e| e.file_id),
        Some(fid_use)
    );

    let facts = db.analysis().file_facts(fid_impl).expect("facts");
    let f_decl = facts
        .decls
        .iter()
        .find(|d| d.name == "f")
        .expect("f decl")
        .id
        .clone();
    let signature = model.type_of_decl_signature(&f_decl).expect("signature");
    assert_eq!(signature.get_params().len(), 1);
    assert!(matches!(signature.get_ret(), LuaType::String));
}

#[test]
fn test_require_module_init_lua() {
    let mut db = setup();
    // init.lua → module name uses the parent directory.
    set_test_file(&mut db, 2, "pkg/init.lua", "return 7");
    let fid = set_test_file(&mut db, 1, "a.lua", "local n = require('pkg')");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let n = decl_local(&facts, "n");
    assert_primitive(
        &db.analysis().decl_type(fid, n).expect("n type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_require_module_map_rewrite() {
    let mut db = setup();
    // module_map: `@/` → `src/`.
    let mut emmyrc = Emmyrc::default();
    emmyrc.workspace.module_map = vec![EmmyrcWorkspaceModuleMap {
        pattern: "@/".to_string(),
        replace: "src/".to_string(),
    }];
    db.update_config(Arc::new(emmyrc));
    // File is under src/, require("@/mod") → "src/mod" → "src.mod" → match.
    set_test_file(&mut db, 2, "src/mod.lua", "return 9");
    let fid = set_test_file(&mut db, 1, "a.lua", "local n = require('@/mod')");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let n = decl_local(&facts, "n");
    assert_primitive(
        &db.analysis().decl_type(fid, n).expect("n type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_require_fuzzy_suffix_prefers_exact() {
    let mut db = setup();
    // The subdirectory b.lua module name is "sub.b": require("b") fuzzy-matches it by suffix.
    set_test_file(&mut db, 2, "sub/b.lua", "return 1");
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local n = require('b')\nlocal m = require('sub.b')",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    // require("b") → fuzzy → sub.b.
    let n = decl_local(&facts, "n");
    assert_primitive(
        &db.analysis().decl_type(fid, n).expect("n"),
        PrimitiveType::Integer,
    );
    // require("sub.b") → exact match.
    let m = decl_local(&facts, "m");
    assert_primitive(
        &db.analysis().decl_type(fid, m).expect("m type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_dual_identity_type_and_runtime_members() {
    let mut db = setup();
    // B: @class M + local M = {} (runtime value) + @field f + runtime M.x = 1.
    set_test_file(
        &mut db,
        2,
        "b.lua",
        "---@class M\n---@field f number\nlocal M = {}\nM.x = 1",
    );
    let _fid = set_test_file(&mut db, 1, "a.lua", "local v = M");

    // Name("M"): union of type (@field f) and runtime value (local M's member x).
    let name_owner = SemanticId::name(SmolStr::new("M"));
    let keys = db.analysis().member_keys_of_owner(name_owner.clone());
    assert!(keys.contains(&SmolStr::new("f")), "含 @field: {:?}", keys);
    assert!(
        keys.contains(&SmolStr::new("x")),
        "含运行时成员: {:?}",
        keys
    );

    // The concrete TypeDef id is also linked to the runtime value through dual identity.
    let type_def = db.analysis().resolve_owner(name_owner).expect("resolve M");
    assert!(matches!(&type_def, SemanticId::TypeDef(_)));
    let type_keys = db.analysis().member_keys_of_owner(type_def.clone());
    assert!(
        type_keys.contains(&SmolStr::new("f")),
        "含 @field: {:?}",
        type_keys
    );
    assert!(
        type_keys.contains(&SmolStr::new("x")),
        "TypeDef 经双重身份关联运行时成员: {:?}",
        type_keys
    );

    // Member type: `M.x` in A reads B's runtime x = 1 → Integer.
    let fid = set_test_file(&mut db, 1, "a.lua", "local y = M.x");
    let facts = db.analysis().file_facts(fid).expect("facts");
    let y = decl_local(&facts, "y");
    assert_primitive(
        &db.analysis().decl_type(fid, y).expect("y type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_anonymous_table_module_member() {
    let mut db = setup();
    // B: module returns anonymous table `{ x = 1 }`.
    set_test_file(&mut db, 2, "b.lua", "return { x = 1 }");
    // A: require('b').x → member of the anonymous table's synthesized owner.
    let fid = set_test_file(&mut db, 1, "a.lua", "local m = require('b')\nlocal v = m.x");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let m = decl_local(&facts, "m");
    let m_shell = db.analysis().decl_type(fid, m).expect("m type");
    assert!(
        matches!(m_shell, TypeShell::Table(_)),
        "模块导出匿名表 → Table(合成): {:?}",
        m_shell
    );
    let v = decl_local(&facts, "v");
    assert_primitive(
        &db.analysis().decl_type(fid, v).expect("v type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_anonymous_table_function_return_member() {
    let mut db = setup();
    // Function returns anonymous table `{ a = 's' }`.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local f = function() return { a = 's' } end\nlocal r = f()\nlocal s = r.a",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let r = decl_local(&facts, "r");
    assert!(
        matches!(
            db.analysis().decl_type(fid, r).expect("r type"),
            TypeShell::Table(_)
        ),
        "函数返回匿名表 → Table(合成)"
    );
    let s = decl_local(&facts, "s");
    assert_primitive(
        &db.analysis().decl_type(fid, s).expect("s type"),
        PrimitiveType::String,
    );
}

#[test]
fn test_generic_instantiation_member_substitution() {
    let mut db = setup();
    // Same file: Box<T> has value: T; Box<number> → value: number.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class Box<T>\n\
         ---@field value T\n\
         local Box = {}\n\
         ---@type Box<number>\n\
         local b\n\
         local v = b.value",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let v = decl_local(&facts, "v");
    assert_primitive(
        &db.analysis().decl_type(fid, v).expect("v type"),
        PrimitiveType::Number,
    );
}

#[test]
fn test_generic_instantiation_cross_file_and_function() {
    let mut db = setup();
    // B: Box<T>'s get(): T and value: T.
    set_test_file(
        &mut db,
        2,
        "b.lua",
        "---@class Box<T>\n---@field value T\n---@field get fun(): T\nlocal Box = {}",
    );
    // A: Box<string> → value: string; get() also returns string.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@type Box<string>\nlocal b\nlocal v = b.value\nlocal r = b.get()",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let v = decl_local(&facts, "v");
    assert_primitive(
        &db.analysis().decl_type(fid, v).expect("v type"),
        PrimitiveType::String,
    );
    let r = decl_local(&facts, "r");
    assert_primitive(
        &db.analysis().decl_type(fid, r).expect("r type"),
        PrimitiveType::String,
    );
}

#[test]
fn test_flow_tree_builds_cfg() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local x = 1\n\
         if type(x) == 'string' then\n\
           x = 2\n\
         end\n\
         print(x)",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let tree = db.analysis().flow_tree(fid).expect("flow tree");
    // The print name in call statement print(x) should bind to a flow node.
    let print_use = facts
        .name_uses
        .iter()
        .find(|u| u.name == "print")
        .expect("print use");
    let flow_id = tree.get_flow_id(print_use.syntax).expect("print 绑定 flow");
    let node = tree.get_flow_node(flow_id).expect("flow node");
    assert!(
        node.antecedent.is_some() || matches!(node.kind, FlowNodeKind::Start),
        "flow 节点应有前驱或为 Start"
    );

    // The assignment inside the conditional if (x = 2) should also have a flow binding (via name_use syntax).
    let has_condition_node = (0..tree.node_count()).any(|i| {
        tree.get_flow_node(FlowId(i))
            .is_some_and(|n| n.kind.is_conditional())
    });
    assert!(has_condition_node, "if 条件应产生 True/False 条件节点");
}

#[test]
fn test_lua_compilation_semantic_sync_and_check() {
    use lsp_types::Uri;
    use std::str::FromStr;

    let emmyrc = Arc::new(Emmyrc::default());
    let mut db = SemanticDatabase::new();
    db.update_config(emmyrc.clone());
    let uri = Uri::from_str("file:///C:/ws/check_test.lua").unwrap();
    let fid = db.set_file_content(
        &uri,
        Some(
            "local x = 1\n\
             local y = missing\n\
             print(x)\n\
             global_defined = 1\n\
             local z = global_defined\n\
             local w = print"
                .to_string(),
        ),
    );
    db.update_main_root(PathBuf::from("C:/ws"));

    // The semantic side can retrieve facts and types.
    let model = SemanticModel::new(&db, fid);
    let x = model
        .decls()
        .expect("decls")
        .iter()
        .find(|d| d.name == "x")
        .expect("x decl");
    assert!(matches!(
        model.type_of_decl(&x.id),
        Some(LuaType::IntegerConst(1))
    ));

    // check: only missing should be reported (local x, builtin print, and global global_defined are not undefined).
    let config = Arc::new(CheckConfig::new(&emmyrc));
    let diagnostics = check_file(&model, config);
    let undefined: Vec<&str> = diagnostics
        .iter()
        .filter(|d| d.code == DiagnosticCode::UndefinedGlobal)
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(undefined.len(), 1, "只报 missing: {:?}", undefined);
    assert!(
        undefined[0].contains("missing"),
        "命中 missing: {:?}",
        undefined
    );

    // Filtering: after disabling related diagnostic codes in config, no diagnostics are produced.
    let mut filtered_emmyrc = Emmyrc::default();
    filtered_emmyrc
        .diagnostics
        .disable
        .push(DiagnosticCode::UndefinedGlobal);
    filtered_emmyrc
        .diagnostics
        .disable
        .push(DiagnosticCode::Unused);
    let filtered_config = Arc::new(CheckConfig::new(&filtered_emmyrc));
    let filtered = check_file(&model, filtered_config);
    assert!(filtered.is_empty(), "禁用相关码后应无诊断: {:?}", filtered);
}

#[test]
fn test_syntax_error_checks() {
    use lsp_types::Uri;
    use std::str::FromStr;

    // (source, whether it should produce SyntaxError)
    let cases: &[(&str, bool)] = &[
        ("local = =", true),                       // error reported by parser
        ("local s = '\\u{110000}'", true),         // out-of-range unicode escape (self-check)
        ("function f() return ... end", true),     // `...` in a non-vararg function (self-check)
        ("goto missing", true),                    // goto to an undefined label (self-check)
        ("function f(...) return ... end", false), // vararg function is legal
        ("goto ok\n::ok::", false),                // goto to a declared label is legal
    ];

    for (source, expect_error) in cases {
        let emmyrc = Arc::new(Emmyrc::default());
        let mut db = SemanticDatabase::new();
        db.update_config(emmyrc.clone());
        let uri = Uri::from_str("file:///C:/ws/syntax.lua").unwrap();
        let fid = db.set_file_content(&uri, Some(source.to_string()));
        db.update_main_root(PathBuf::from("C:/ws"));
        let model = SemanticModel::new(&db, fid);
        let config = Arc::new(CheckConfig::new(&emmyrc));
        let diagnostics = check_file(&model, config);
        let has_syntax_error = diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::SyntaxError);
        assert_eq!(
            has_syntax_error,
            *expect_error,
            "source {:?}: expect SyntaxError={}, got {:?}",
            source,
            expect_error,
            diagnostics
                .iter()
                .map(|d| (d.code.get_name(), d.message.as_str()))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn test_semantic_snapshot_query_from_other_thread() {
    use crate::LuaArrayType;
    use lsp_types::Uri;
    use std::{str::FromStr, thread};

    let emmyrc = Arc::new(Emmyrc::default());
    let mut db = SemanticDatabase::new();
    db.update_config(emmyrc.clone());
    let uri = Uri::from_str("file:///C:/ws/thread_test.lua").unwrap();
    let fid = db.set_file_content(
        &uri,
        Some("local x = 1\nlocal y = x + 1\n---@type number[]\nlocal values = {x, y}".to_string()),
    );
    db.update_main_root(PathBuf::from("C:/ws"));

    // 多个线程共享数据库, 各自在线程内创建模型并验证推断结果.
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let model = SemanticModel::new(&db, fid);
                let x = model
                    .decls()
                    .expect("decls")
                    .iter()
                    .find(|d| d.name == "x")
                    .expect("x decl");
                assert_eq!(model.type_of_decl(&x.id), Some(LuaType::IntegerConst(1)));

                let values = model
                    .decls()
                    .expect("decls")
                    .iter()
                    .find(|d| d.name == "values")
                    .expect("values decl");
                assert_eq!(
                    model.type_of_decl(&values.id),
                    Some(LuaType::Array(
                        LuaArrayType::from_base_type(LuaType::Number).into()
                    ))
                );
            });
        }
    });

    // 并行查询结束后, 主线程仍可继续写入数据库.
    let uri2 = Uri::from_str("file:///C:/ws/thread_test2.lua").unwrap();
    db.set_file_content(&uri2, Some("local z = 2".to_string()));
    assert!(
        db.file_ids().contains(&fid),
        "写操作后 analysis 仍持有原文件"
    );
}

#[test]
fn test_lua_syntax_id_disambiguates_nested_same_start() {
    let mut db = setup();
    // Value expression is the outer `(x + 1) * 2`: the inner `(x + 1)` shares the starting `(` with the outer.
    // Position alone is not unique; LuaSyntaxId (kind+range) is required to locate the outer expression precisely.
    let fid = set_test_file(&mut db, 1, "a.lua", "local x = 1\nlocal a = (x + 1) * 2");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    assert_primitive(
        &db.analysis().decl_type(fid, a).expect("type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_name_uses_and_decl_references() {
    let mut db = setup();
    // Declarations are not NameExpr (naturally excluded); a appears 3 times (write target + value + argument).
    let fid = set_test_file(&mut db, 1, "a.lua", "local a = 1\na = a + 1\nprint(a)");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let a = decl_local(&facts, "a");
    let a_uses = facts.name_uses.iter().filter(|u| u.name == "a").count();
    assert_eq!(a_uses, 3);

    let refs = db.analysis().decl_references(fid, a);
    assert_eq!(refs.len(), 3);
}

#[test]
fn test_resolve_name_from_use() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "local x = 1\nlocal y = x + 1");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let x = decl_local(&facts, "x");

    // Find the use of `x` in `y = x + 1` and resolve it back to x's declaration.
    let x_use = facts
        .name_uses
        .iter()
        .find(|u| u.name == "x")
        .expect("x use");
    let resolved = db
        .analysis()
        .resolve_name(fid, x_use.syntax.get_range().start())
        .expect("resolved");
    assert_eq!(resolved, x);

    // The declaration position (local x) is not a NameExpr, so it does not resolve.
    assert!(
        db.analysis()
            .resolve_name(
                fid,
                facts
                    .decls
                    .iter()
                    .find(|d| d.id == x)
                    .unwrap()
                    .name_range
                    .start()
            )
            .is_none()
    );
}

#[test]
fn test_decl_references_respects_shadowing() {
    let mut db = setup();
    // Inner x shadows outer x: outer x's references are only the two visible in the outer scope (`x = x`); inner has only `return x`.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local x = 1\nlocal function f()\n  local x = 2\n  return x\nend\nx = x",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let x_decls = facts
        .decls
        .iter()
        .filter(|d| d.name == "x")
        .collect::<Vec<_>>();
    assert_eq!(x_decls.len(), 2, "expected outer + inner x");
    let outer = x_decls[0].id.clone(); // declaration order: outer first
    let inner = x_decls[1].id.clone();

    // Outer x references: the two x's in `x = x` (write + value).
    let outer_refs = db.analysis().decl_references(fid, outer);
    assert_eq!(outer_refs.len(), 2);
    // Inner x reference: the x in `return x`.
    let inner_refs = db.analysis().decl_references(fid, inner);
    assert_eq!(inner_refs.len(), 1);
}

#[test]
fn test_resolve_name_same_scope_shadowing_prefers_latest() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local x = 123
local x = 456
print(x)",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let x_decls = facts
        .decls
        .iter()
        .filter(|d| d.name == "x")
        .collect::<Vec<_>>();
    assert_eq!(x_decls.len(), 2);

    let first = x_decls[0].id.clone();
    let second = x_decls[1].id.clone();

    // The x in `print(x)` should resolve to the second `local x = 456`.
    let x_use = facts
        .name_uses
        .iter()
        .find(|u| u.name == "x" && u.syntax.get_range().start() > x_decls[1].name_range.start())
        .expect("x use after second decl");
    let resolved = db
        .analysis()
        .resolve_name(fid, x_use.syntax.get_range().start())
        .expect("resolved");
    assert_eq!(resolved, second);
    assert_ne!(resolved, first);
}

#[test]
fn test_call_returns_function_return_type() {
    let mut db = setup();
    // `f()`'s return type comes from f's body return.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local f = function() return 1 end\nlocal x = f()",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let x = decl_local(&facts, "x");
    assert_primitive(
        &db.analysis().decl_type(fid, x).expect("x type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_long_integer_arithmetic_returns_stay_integer() {
    let run = || {
        let mut db = setup();
        let source = format!(
            "---@param value integer\nlocal function f(value) return value{} end\nlocal result = f(0)",
            " + 1".repeat(4096),
        );
        let fid = set_test_file(&mut db, 1, "a.lua", &source);
        let facts = db.analysis().file_facts(fid).expect("facts");
        let result = decl_local(&facts, "result");
        assert_primitive(
            &db.analysis().decl_type(fid, result).expect("result type"),
            PrimitiveType::Integer,
        );
    };

    #[cfg(windows)]
    {
        // 深层 Rowan 语法树的析构需要更大的 Windows 测试线程栈.
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(run)
            .expect("spawn long arithmetic test thread")
            .join()
            .expect("long arithmetic test thread panicked");
    }
    #[cfg(not(windows))]
    run();
}

#[test]
fn test_signature_doc_return() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "---@return string\nfunction foo() end");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    let shell = db
        .analysis()
        .signature_return(fid, sig.closure_syntax)
        .expect("ret");
    assert_primitive(&shell, PrimitiveType::String);
}

#[test]
fn test_signature_mutual_recursion_converges() {
    let mut db = setup();
    // Recursive calls, including a prefixed return, stop without a panic.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "function foo() return bar() end\nfunction bar() return foo() end\nfunction prefixed() return 1, prefixed() end",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let foo_sig = facts
        .signatures
        .iter()
        .find(|s| s.name.as_deref() == Some("foo"))
        .expect("foo sig");
    let bar_sig = facts
        .signatures
        .iter()
        .find(|s| s.name.as_deref() == Some("bar"))
        .expect("bar sig");
    let prefixed_sig = facts
        .signatures
        .iter()
        .find(|s| s.name.as_deref() == Some("prefixed"))
        .expect("prefixed sig");
    let _ = db.analysis().signature_return(fid, foo_sig.closure_syntax);
    let _ = db.analysis().signature_return(fid, bar_sig.closure_syntax);
    let _ = db
        .analysis()
        .signature_return(fid, prefixed_sig.closure_syntax);
}

#[test]
fn test_func_params_not_duplicated() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "function f(x)\nend");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let param_count = facts
        .decls
        .iter()
        .filter(|d| d.kind == DeclKind::Param)
        .count();
    assert_eq!(param_count, 1, "param 不应被重复收集");
}

#[test]
fn test_signature_doc_param_type() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@param x string\nfunction f(x)\nend",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    assert_eq!(sig.param_names, vec!["x"]);
    let docs = sig.docs.as_ref().expect("doc");
    assert_eq!(docs.param_types.len(), 1);
    assert_eq!(docs.param_types[0].0, "x", "x 应有 ---@param 类型");
}

#[test]
fn test_named_vararg_signature_is_variadic() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "function f(...args) end");
    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    assert!(sig.is_variadic, "named vararg `...args` 应标记为可变参数");
    assert_eq!(sig.param_names, vec!["args"]);

    let fid2 = set_test_file(&mut db, 2, "b.lua", "function g(...) end");
    let facts2 = db.analysis().file_facts(fid2).expect("facts");
    let sig2 = facts2.signatures.first().expect("signature");
    assert!(sig2.is_variadic, "`...` 仍应标记为可变参数");
    assert_eq!(sig2.param_names, vec!["..."]);
}

#[test]
fn test_class_field_members() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class Foo\n---@field bar string\n---@field count number\nlocal Foo = {}",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    // @field member owner = Type(TypeDefLocal), pointing to the Foo definition in this file.
    let foo_id = facts.type_def_by_name("Foo").expect("Foo def").id.clone();
    assert!(
        facts
            .members
            .iter()
            .any(|m| { m.owner == foo_id && m.key.name() == Some("bar") })
    );
    assert_eq!(
        db.analysis().member_keys_of_type(fid, foo_id.clone()),
        vec!["bar", "count"]
    );
    assert!(
        db.analysis()
            .member_keys_of_decl(fid, decl_local(&facts, "Foo"))
            .is_empty()
    );
}

#[test]
fn test_type_def_generic_params() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class Box<T: Base, U = string>\nlocal Box = {}\n---@alias Pair<T, U>\nlocal Pair = 1",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let box_def = facts.type_def_by_name("Box").expect("Box def");
    assert_eq!(box_def.generic_params.len(), 2, "Box 应有 2 个泛型");
    assert_eq!(box_def.generic_params[0].name, "T");
    assert!(box_def.generic_params[0].constraint.is_some(), "T 有约束");
    assert!(box_def.generic_params[0].default.is_none());
    assert_eq!(box_def.generic_params[1].name, "U");
    assert!(box_def.generic_params[1].default.is_some(), "U 有默认类型");

    let pair_def = facts.type_def_by_name("Pair").expect("Pair def");
    assert_eq!(pair_def.generic_params.len(), 2, "alias 应有 2 个泛型");
    assert!(pair_def.generic_params[0].constraint.is_none());
}

#[test]
fn test_doc_deprecated_on_class_and_field() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@deprecated\n\
         ---@class OldThing\n\
         ---@deprecated\n\
         ---@field gone number\n\
         local OldThing = {}",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let old = facts.type_def_by_name("OldThing").expect("OldThing");
    assert!(old.deprecated, "@class 同块 @deprecated");
    assert!(
        facts
            .members
            .iter()
            .any(|m| m.key.name() == Some("gone") && m.deprecated),
        "@field 同块 @deprecated"
    );
}

#[test]
fn test_deprecated_message_on_type_field_decl_and_signature() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@deprecated Use NewThing instead\n\
         ---@class OldThing\n\
         ---@deprecated Use new_field instead\n\
         ---@field old_field number\n\
         local OldThing = {}\n\
         ---@deprecated Use new_fn instead\n\
         function old_fn() end",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let old = facts.type_def_by_name("OldThing").expect("OldThing");
    assert_eq!(
        old.deprecated_message.as_deref(),
        Some("Use NewThing instead")
    );
    let field = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("old_field"))
        .expect("old_field");
    assert!(field.deprecated);
    assert_eq!(
        field.deprecated_message.as_deref(),
        Some("Use new_field instead")
    );
    let decl = facts
        .decls
        .iter()
        .find(|d| d.name.as_str() == "old_fn")
        .expect("old_fn decl");
    assert!(decl.deprecated);
    assert_eq!(
        decl.deprecated_message.as_deref(),
        Some("Use new_fn instead")
    );
    let sig = facts.signatures.first().expect("signature");
    let docs = sig.docs.as_ref().expect("doc");
    assert!(docs.deprecated);
    assert_eq!(
        docs.deprecated_message.as_deref(),
        Some("Use new_fn instead")
    );
}

#[test]
fn test_deprecated_message_on_table_field() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "local M = {\n\
         \x20   ---@deprecated Use fresh\n\
         \x20   old = { nested = 1 },\n\
         }\n",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let field = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("old"))
        .expect("old field");
    assert!(field.deprecated);
    assert_eq!(field.deprecated_message.as_deref(), Some("Use fresh"));
    let nested = facts
        .members
        .iter()
        .find(|m| m.key.name() == Some("nested"))
        .expect("nested field");
    assert!(!nested.deprecated);
    assert_eq!(nested.deprecated_message, None);
}

#[test]
fn test_deprecated_attribute_message() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@[deprecated(\"use new_fn instead\")]\n\
         local old_fn = function() end",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let decl = facts
        .decls
        .iter()
        .find(|d| d.name.as_str() == "old_fn")
        .expect("old_fn decl");
    assert!(decl.deprecated);
    assert_eq!(
        decl.deprecated_message.as_deref(),
        Some("use new_fn instead")
    );
}

#[test]
fn test_signature_doc_generic_and_flags() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@generic T\n\
         ---@deprecated\n\
         ---@async\n\
         ---@overload fun(x: string): string\n\
         ---@param x T\n\
         ---@return T\n\
         function id(x)\nend",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    let docs = sig.docs.as_ref().expect("doc");
    assert_eq!(docs.generic_params.len(), 1, "函数级 @generic");
    assert_eq!(docs.generic_params[0].name, "T");
    assert!(docs.deprecated, "@deprecated");
    assert!(docs.is_async, "@async");
    assert_eq!(docs.overloads.len(), 1, "@overload 类型节点");
    assert!(
        docs.return_overloads.is_empty(),
        "匿名 @return 不算 overload"
    );
    assert_eq!(docs.returns.len(), 1);
}

#[test]
fn test_signature_doc_overload_for_assigned_function_value() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class demo\n\
         local M = {}\n\
         \n\
         ---@overload fun(x: string): number\n\
         local f = function(x)\n\
             return 1\n\
         end\n\
         \n\
         return M",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts
        .signatures
        .iter()
        .find(|sig| {
            sig.docs
                .as_ref()
                .is_some_and(|docs| !docs.overloads.is_empty())
        })
        .expect("signature with @overload");
    assert_eq!(sig.docs.as_ref().expect("docs").overloads.len(), 1);
    let demo = facts.type_def_by_name("demo").expect("demo");
    assert!(
        demo.call_overloads.is_empty(),
        "@overload of an assigned function value must not become a type call overload"
    );
}

#[test]
fn test_type_doc_overload_after_class() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class Callable\n\
         ---@overload fun(x: number): string\n\
         local Callable = {}\n\
         \n\
         return Callable",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let callable = facts.type_def_by_name("Callable").expect("Callable");
    assert_eq!(callable.call_overloads.len(), 1);
    assert!(
        facts.signatures.iter().all(|sig| sig
            .docs
            .as_ref()
            .is_none_or(|docs| docs.overloads.is_empty())),
        "@overload of a class must not become a signature overload"
    );
}

#[test]
fn test_signature_doc_return_overload() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@return number count\n---@return string name\nfunction f()\nend",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    let docs = sig.docs.as_ref().expect("doc");
    assert_eq!(
        docs.return_overloads.len(),
        0,
        "具名 @return 现在进入主返回行"
    );
    assert_eq!(docs.returns.len(), 2, "具名 @return 保留在 returns");
    assert_eq!(docs.named_returns.len(), 2, "具名信息保留");
    assert_eq!(docs.named_returns[0].0, "count");
    assert_eq!(docs.named_returns[1].0, "name");
    assert!(
        docs.return_overload_rows.is_empty(),
        "没有 @return_overload"
    );
}

#[test]
fn test_signature_doc_return_overload_unnamed() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@return_overload false, string\nfunction f()\nend",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    let docs = sig.docs.as_ref().expect("doc");
    assert_eq!(
        docs.return_overloads.len(),
        2,
        "@return_overload 是 overload 行"
    );
    assert_eq!(docs.return_overloads[0].0, None, "无名字");
    assert!(docs.returns.is_empty());
}

#[test]
fn test_signature_doc_return_overload_named() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@return_overload file\n---@return_overload nil, string err, integer errcode\nfunction open(path)\nend",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    let docs = sig.docs.as_ref().expect("doc");
    assert_eq!(docs.return_overload_rows, vec![1, 3]);
    assert_eq!(docs.return_overloads.len(), 4);
    assert_eq!(docs.return_overloads[0].0, None);
    assert_eq!(docs.return_overloads[1].0, None);
    assert_eq!(
        docs.return_overloads[2].0.as_deref(),
        Some("err"),
        "named overload return"
    );
    assert_eq!(docs.return_overloads[3].0.as_deref(), Some("errcode"));
    assert!(docs.returns.is_empty());
}

#[test]
fn test_signature_doc_raises() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class ParseError\n\
         ---@raises string # empty input\n\
         ---@raises ParseError\n\
         function f()\n\
         end",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let sig = facts.signatures.first().expect("signature");
    let docs = sig.docs.as_ref().expect("doc");
    assert!(!docs.is_empty(), "only @raises must still count as docs");
    assert_eq!(docs.raises.len(), 2, "@raises rows");
    let model = SemanticModel::new(&db, fid);
    assert_eq!(model.doc_type_lua(docs.raises[0]), LuaType::String);
    assert!(
        !matches!(model.doc_type_lua(docs.raises[1]), LuaType::Unknown),
        "@raises class type must resolve"
    );
}

#[test]
fn test_class_field_inheritance() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class Foo\n---@field bar string\nlocal Foo = {}\n---@class Bar : Foo\nlocal Bar = {}",
    );

    // Bar inherits Foo's members.
    let facts = db.analysis().file_facts(fid).expect("facts");
    let bar_id = facts.type_def_by_name("Bar").expect("Bar def").id.clone();
    assert_eq!(db.analysis().member_keys_of_type(fid, bar_id), vec!["bar"]);
}

#[test]
fn test_member_access_resolves_class_field() {
    let mut db = setup();
    // x's doc type is Foo → `x.bar` resolves through type members.
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@class Foo\n---@field bar string\nlocal Foo = {}\n---@type Foo\nlocal x = {}\nlocal y = x.bar",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let y = decl_local(&facts, "y");
    assert_primitive(
        &db.analysis().decl_type(fid, y).expect("y type"),
        PrimitiveType::String,
    );
}

#[test]
fn test_module_export_decl() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "mod.lua", "local M = {}\nM.x = 1\nreturn M");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let m = decl_local(&facts, "M");
    match db.analysis().module_export(fid).expect("export") {
        ModuleExport::Decl { decl, name } => {
            assert_eq!(decl, &m);
            assert_eq!(name, "M");
        }
        other => panic!("expected Decl, got {:?}", other),
    }
    // Module export type = declaration identity table + name identity (both owner paths reachable).
    let shell = db.analysis().module_export_type(fid).expect("export type");
    assert!(
        shell.any(|candidate| matches!(candidate, TypeShell::Table(table) if table.file_id == 1))
            && shell.any(|candidate| matches!(candidate, TypeShell::Named(name) if name == "M")),
        "expected exported table + name identity, got {:?}",
        shell
    );
}

#[test]
fn test_module_export_nested_class_decl_uses_named_type() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "linked.lua",
        "---@class LinkedTableA\n\n---@class LinkedTableA.API\nlocal API = {}\n\n---@return LinkedTable\nfunction API.create()\nend\n\nreturn API",
    );

    let shell = db.analysis().module_export_type(fid).expect("export type");
    assert_eq!(
        shell,
        TypeShell::Named("LinkedTableA.API".into()),
        "nested class module exports should use the declared named type: {:?}",
        shell
    );
}

#[test]
fn test_module_export_expr_and_none() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "mod.lua", "return { a = 1 }");
    assert!(matches!(
        db.analysis().module_export(fid).expect("export"),
        ModuleExport::Expr { .. }
    ));
    let shell = db.analysis().module_export_type(fid).expect("export type");
    assert!(
        matches!(shell, TypeShell::Table(_)),
        "匿名表导出 → Table(合成 owner): {:?}",
        shell
    );

    let no_ret = set_test_file(&mut db, 2, "no.lua", "local x = 1");
    assert!(matches!(
        db.analysis().module_export(no_ret).expect("export"),
        ModuleExport::None
    ));
}

#[test]
fn test_global_assignment_extracts_decl() {
    let mut db = setup();
    let fid = set_test_file(&mut db, 1, "a.lua", "foo = 1");

    let facts = db.analysis().file_facts(fid).expect("facts");
    let foo = decl_local(&facts, "foo");
    assert_primitive(
        &db.analysis().decl_type(fid, foo).expect("type"),
        PrimitiveType::Integer,
    );
}

#[test]
fn test_constructor_attribute_collected_on_following_param() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "a.lua",
        "---@generic T\n---@[constructor(\"__init\", \"Base\", false, \"doc\")]\n---@param class `T`\n---@return T\nfunction meta(class)\nend",
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let meta = facts
        .decls
        .iter()
        .find(|decl| decl.name == "meta")
        .expect("meta decl");
    let signature = facts
        .signature_by_closure(meta.value_expr_syntax.expect("closure"))
        .expect("signature");
    let docs = signature.docs.as_ref().expect("docs");
    assert_eq!(docs.constructor_params.len(), 1);
    let (param, attribute) = &docs.constructor_params[0];
    assert_eq!(param, "class");
    assert_eq!(attribute.name, "__init");
    assert_eq!(attribute.root_class.as_deref(), Some("Base"));
    assert!(!attribute.strip_self);
    assert_eq!(attribute.return_mode, ConstructorReturnMode::Doc);
}

#[test]
fn test_remote_uri_stable_mapping() {
    use lsp_types::Uri;
    use std::str::FromStr;

    let mut db = setup();
    let uri = Uri::from_str("untitled:Untitled-1").unwrap();
    let fid1 = db.set_file_content(&uri, Some("local a = 1".to_string()));
    let fid2 = db.set_file_content(&uri, Some("local b = 1".to_string()));
    assert_eq!(fid1, fid2);
    assert_eq!(db.lookup_file_id(&uri), Some(fid1));
    assert_eq!(db.file_uri(fid1).as_ref(), Some(&uri));
    // Remote files have no path, so they do not produce a path-backed LuaDocument.
    assert!(db.document(fid1).is_none());

    db.set_file_content(&uri, None);
    assert_eq!(db.lookup_file_id(&uri), None);
}

#[test]
fn test_multi_workspace_roots_and_module_index() {
    let mut db = setup();
    // Absolute on every platform: `best_workspace_root` matches files to roots with
    // `Path::strip_prefix`, so a relative `C:/…` root contains none of them off
    // Windows and every workspace lookup below would return `None`.
    let std_root = portable_test_path("emmylua_ws_std");
    let main_root = portable_test_path("emmylua_ws_main");
    let lib1_root = portable_test_path("emmylua_ws_lib1");
    let lib2_root = portable_test_path("emmylua_ws_lib2");

    db.add_std_workspace(std_root.clone());
    db.add_main_workspace(main_root.clone());
    db.add_library_workspace(&WorkspaceFolder::new(lib1_root.clone(), true));
    db.add_library_workspace(&WorkspaceFolder::new(lib2_root.clone(), true));

    let std_fid = set_test_file(
        &mut db,
        1,
        &std_root.join("string.lua").to_string_lossy(),
        "return {}",
    );
    let main_fid = set_test_file(
        &mut db,
        2,
        &main_root.join("main.lua").to_string_lossy(),
        "return {}",
    );
    let lib1_fid = set_test_file(
        &mut db,
        3,
        &lib1_root.join("mod.lua").to_string_lossy(),
        "return {}",
    );
    let lib2_fid = set_test_file(
        &mut db,
        4,
        &lib2_root.join("other.lua").to_string_lossy(),
        "return {}",
    );

    assert_eq!(db.workspace_id_of(std_fid), Some(WorkspaceId::Std));
    assert_eq!(db.workspace_id_of(main_fid), Some(WorkspaceId::Main));
    assert_eq!(db.workspace_id_of(lib1_fid), Some(WorkspaceId::Library(1)));
    assert_eq!(db.workspace_id_of(lib2_fid), Some(WorkspaceId::Library(2)));

    assert_eq!(db.module_name_of(main_fid).as_deref(), Some("main"));
    assert_eq!(db.module_name_of(lib1_fid).as_deref(), Some("mod"));
    assert_eq!(db.module_name_of(lib2_fid).as_deref(), Some("other"));

    assert!(db.is_std_file(std_fid));
    assert!(db.is_main_file(main_fid));
    assert!(db.is_library_file(lib1_fid));
    assert!(db.is_library_file(lib2_fid));

    assert_eq!(db.main_workspace_file_ids(), vec![main_fid]);
    assert_eq!(db.std_workspace_file_ids(), vec![std_fid]);
    let mut libs = db.library_workspace_file_ids();
    libs.sort();
    assert_eq!(libs, vec![lib1_fid, lib2_fid]);

    let info = db.module_info_of(lib1_fid).expect("module info");
    assert_eq!(info.full_module_name, "mod");
    assert_eq!(info.workspace_id, WorkspaceId::Library(1));

    // Module tree node API
    let node_id = db.module_node("mod").expect("module node");
    let node = db.module_node_info(node_id).expect("module node info");
    assert_eq!(node.file_ids, vec![lib1_fid]);
    assert_eq!(db.module_node_file_ids(node_id), vec![lib1_fid]);
    assert!(db.module_node("lib1.mod").is_none());
}

#[test]
fn test_file_outside_roots_without_main_workspace() {
    let mut db = setup();
    db.add_std_workspace(portable_test_path("emmylua_ws_std"));
    let fid = set_test_file_portable(
        &mut db,
        1,
        "emmylua_ws_outside.lua",
        "---@class Outside\nundefined_table.",
    );
    assert_eq!(db.workspace_id_of(fid), None);
    assert_eq!(db.analysis().type_def_locations(fid, "Outside").len(), 1);

    db.update_config(Arc::new(Emmyrc::default()));
    assert_eq!(db.analysis().type_def_locations(fid, "Outside").len(), 1);
}

#[test]
fn test_module_info_version_and_export_type() {
    let mut db = setup();
    db.add_main_workspace(portable_test_root());
    let fid = set_test_file(&mut db, 1, "mod.lua", "---@version 5.1\nreturn 42");

    let info = db.module_info_of(fid).expect("module info");
    assert!(
        !info.version_conds.is_empty(),
        "module version conds should be collected"
    );
    assert!(
        info.export_type.is_some(),
        "module export type should be projected"
    );
}

#[test]
fn test_vfs_file_ids_sorted_and_lookup_uses_snapshot() {
    let mut db = setup();
    let fid2 = set_test_file_portable(&mut db, 2, "emmylua_ws_b.lua", "local b = 1");
    let fid1 = set_test_file_portable(&mut db, 1, "emmylua_ws_a.lua", "local a = 1");
    assert_eq!(db.file_ids(), vec![fid1, fid2]);
    assert_eq!(
        db.lookup_file_id(&file_path_to_uri(&portable_test_path("emmylua_ws_b.lua")).unwrap()),
        Some(fid2)
    );
}

/// A file directly under [`portable_test_root`].
pub(crate) fn portable_test_file_in_root(relative: &str) -> PathBuf {
    portable_test_root().join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
}

/// A non-absolute path must not be used as a test fixture path.
///
/// `C:/ws/a.lua` is absolute on Windows but relative elsewhere, and both of the
/// path-keyed layers below reject relative input:
///
/// - `file_path_to_uri` goes through `Url::from_file_path`, which returns `None`;
/// - `best_workspace_root` classifies ownership with `Path::strip_prefix` against
///   the registered roots, which never matches.
///
/// Pinning that behaviour here makes the failure mode that used to appear only on
/// CI — files stored without a URI, workspace lookups returning `None` — visible
/// from any platform instead of hiding behind a Windows-only pass.
#[test]
fn test_relative_fixture_paths_are_rejected_by_uri_and_workspace_lookup() {
    let mut db = setup();
    db.add_main_workspace(portable_test_root());

    // A bare file name is relative everywhere, so both path-keyed layers reject it
    // on every platform: no URI can be derived, and no root is seen to contain it.
    let bare = PathBuf::from("a.lua");
    let fid_bare = FileId::new(1);
    db.set_file(fid_bare, Some(bare.clone()), "local a = 1".to_string());
    assert_eq!(file_path_to_uri(&bare), None);
    assert_eq!(db.file_uri(fid_bare), None);
    assert_eq!(db.workspace_id_of(fid_bare), None);

    // `C:/ws/a.lua` differs by platform, which is what made these fixtures pass on
    // Windows and fail off it: on Windows it is absolute and converts to a URI; on
    // Unix it is relative and does not. (It is outside the registered root either
    // way, so it belongs to no workspace on both.)
    let drive_letter_literal = format!("{}:/ws/a.lua", 'C');
    let drive_relative = PathBuf::from(&drive_letter_literal);
    let fid_drive = FileId::new(2);
    db.set_file(
        fid_drive,
        Some(drive_relative.clone()),
        "local a = 1".to_string(),
    );
    assert_eq!(db.file_path(fid_drive).as_ref(), Some(&drive_relative));
    assert_eq!(db.file_uri(fid_drive), file_path_to_uri(&drive_relative));
    assert_eq!(
        file_path_to_uri(&drive_relative).is_some(),
        drive_relative.is_absolute(),
        "URI conversion succeeds exactly when the literal is absolute"
    );

    // Recorded under an absolute root, the same content resolves in both layers.
    let fid_abs = FileId::new(3);
    db.set_file(
        fid_abs,
        Some(portable_test_file_in_root("a.lua")),
        "local a = 1".to_string(),
    );
    assert!(db.file_uri(fid_abs).is_some());
    assert_eq!(db.workspace_id_of(fid_abs), Some(WorkspaceId::Main));
}

fn access<'a>(facts: &'a FileFacts, source: &str, expression: &str) -> &'a MemberUse {
    let start = source.rfind(expression).unwrap();
    let range = TextRange::new(
        TextSize::from(start as u32),
        TextSize::from((start + expression.len()) as u32),
    );
    facts
        .member_uses
        .iter()
        .find(|usage| usage.syntax.get_range() == range)
        .unwrap()
}

fn resolved_id(model: &SemanticModel<'_>, usage: &MemberUse) -> Option<SemanticId> {
    let root = model.syntax_tree().unwrap().get_red_root();
    let index = LuaIndexExpr::cast(usage.syntax.to_node_from_root(&root).unwrap()).unwrap();
    model
        .resolve_member(&index)
        .and_then(|member| member.member_id)
}

// 相同末级字段按完整路径和词法声明分别建立身份, 根表不枚举嵌套字段.
#[test]
fn member_paths_separate_receivers_and_local_scopes() {
    let source = r#"
local t = { a = {}, b = {} }
t.a.x = 1
t.b.x = "outer"
A = t.a.x
B = t.b.x
do
    local t = { a = {} }
    t.a.x = true
    C = t.a.x
end
local u = { a = {} }
u.a.x = 2
D = u.a.x
"#;
    let mut ws = VirtualWorkspace::new();
    let file = ws.def_file("paths.lua", source);
    assert_eq!(ws.expr_ty("A"), LuaType::IntegerConst(1));
    assert_eq!(
        ws.expr_ty("B"),
        LuaType::StringConst(SmolStr::new("outer").into())
    );
    assert_eq!(ws.expr_ty("C"), LuaType::BooleanConst(true));
    assert_eq!(ws.expr_ty("D"), LuaType::IntegerConst(2));

    let model = ws.analysis.semantic_model(file);
    let facts = model.file_facts().unwrap();
    let usages: Vec<_> = facts
        .member_uses
        .iter()
        .filter(|usage| usage.key == LuaMemberKey::from("x") && usage.receiver.is_some())
        .collect();
    let roots: std::collections::HashSet<_> = usages
        .iter()
        .map(|usage| usage.receiver.as_ref().unwrap().root.clone())
        .collect();
    assert_eq!(roots.len(), 3);
    for root in roots {
        assert!(
            facts
                .members_of_owner(&root)
                .all(|member| member.key != LuaMemberKey::from("x"))
        );
    }
    let left = access(facts, source, "t.b.x");
    let right = access(facts, source, "u.a.x");
    assert_ne!(resolved_id(&model, left), resolved_id(&model, right));
}

// 静态键使用 Lua 语义, 点访问与字符串索引等价, 数字键不与字符串键合并.
#[test]
fn member_paths_normalize_syntax_without_stringifying_keys() {
    let source = r#"
local t = { a = {}, [1] = {}, ["1"] = {} }
t.a.x = 1
t[1].x = 2
t["1"].x = "string"
A = (t)["a"].x
B = t[1].x
C = t["1"].x
t[2] = 3
t["[2]"] = "brackets"
D = t[2]
E = t["[2]"]
"#;
    let mut ws = VirtualWorkspace::new();
    let file = ws.def_file("keys.lua", source);
    assert_eq!(ws.expr_ty("A"), LuaType::IntegerConst(1));
    assert_eq!(ws.expr_ty("B"), LuaType::IntegerConst(2));
    assert_eq!(
        ws.expr_ty("C"),
        LuaType::StringConst(SmolStr::new("string").into())
    );
    assert_eq!(ws.expr_ty("D"), LuaType::IntegerConst(3));
    assert_eq!(
        ws.expr_ty("E"),
        LuaType::StringConst(SmolStr::new("brackets").into())
    );
    let model = ws.analysis.semantic_model(file);
    let facts = model.file_facts().unwrap();
    assert_eq!(
        access(facts, source, "t.a.x").receiver,
        access(facts, source, "(t)[\"a\"].x").receiver
    );
    assert_ne!(
        access(facts, source, "t[1].x").receiver,
        access(facts, source, "t[\"1\"].x").receiver
    );
}

// self 的静态归属展开到方法接收者, 原始流路径仍绑定方法自己的参数.
#[test]
fn member_paths_keep_self_flow_identity_and_definition_sources() {
    let source = r#"
---@class T
---@field documented number
local T = { child = {} }
function T:init()
    self.child.x = 1
    local value = self.child.x
    local key
    self[key].x = 2
end
"#;
    let mut ws = VirtualWorkspace::new();
    let file = ws.def_file("self.lua", source);
    let model = ws.analysis.semantic_model(file);
    let facts = model.file_facts().unwrap();
    let usage = access(facts, source, "self.child.x");
    let raw = usage.access_path.as_ref().unwrap();
    let receiver = usage.receiver.as_ref().unwrap();
    assert!(facts.decl_by_id(&raw.root).unwrap().is_implicit_self);
    assert_eq!(receiver.root, facts.decl_named("T").unwrap().id);
    assert_eq!(receiver.keys, vec![LuaMemberKey::from("child")]);
    assert_ne!(raw.root, receiver.root);
    assert!(
        facts
            .members
            .iter()
            .any(|member| matches!(member.source, MemberSource::DocField))
    );
    assert!(
        facts
            .members
            .iter()
            .any(|member| matches!(member.source, MemberSource::TableField { .. }))
    );
    assert!(
        facts
            .members
            .iter()
            .any(|member| matches!(member.source, MemberSource::Runtime { .. }))
    );
    let dynamic = access(facts, source, "self[key].x");
    assert!(!dynamic.receiver.as_ref().unwrap().is_exact());
    assert_eq!(
        facts
            .members_of_receiver_key(dynamic.receiver.as_ref().unwrap(), &dynamic.key)
            .count(),
        0
    );
}

// 全局路径跨文件查找时保留语义键, 含点字符串也不会变成多段路径.
#[test]
fn member_paths_resolve_global_writes_across_files() {
    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "globals.lua",
        r#"
G = { a = { b = {} }, ["a.b"] = {} }
G.a.b.x = 1
G["a.b"].x = "literal"
"#,
    );
    ws.def_file(
        "read.lua",
        r#"
A = G.a.b.x
B = G["a.b"].x
"#,
    );
    assert_eq!(ws.expr_ty("A"), LuaType::Integer);
    assert_eq!(ws.expr_ty("B"), LuaType::String);
}

// 调用推断和重复定义诊断也按接收者路径选择函数, 不串用兄弟路径的签名.
#[test]
fn member_paths_select_nested_callable_targets() {
    let source = r#"
local t = { a = {}, b = {} }
---@return number
function t.a.get() return 1 end
---@return string
function t.b.get() return "text" end
A = t.a.get()
B = t.b.get()
"#;
    let mut ws = VirtualWorkspace::new();
    ws.def_file("calls.lua", source);
    assert_eq!(ws.expr_ty("A"), LuaType::Number);
    assert_eq!(ws.expr_ty("B"), LuaType::String);
    assert!(ws.has_no_diagnostic_in_namespace(DiagnosticCode::DuplicateSetField, source));
}

// 同一路径上的后续赋值由原有 flow 选择, 兄弟路径的赋值不覆盖它.
#[test]
fn member_paths_keep_reassignment_flow_on_the_same_path() {
    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"
local t = { a = {}, b = {} }
t.a.x = 1
t.b.x = false
t.a.x = "latest"
A = t.a.x
B = t.b.x
"#,
    );
    assert_eq!(
        ws.expr_ty("A"),
        LuaType::StringConst(SmolStr::new("latest").into())
    );
    assert_eq!(ws.expr_ty("B"), LuaType::BooleanConst(false));
}

// 未调用的嵌套闭包不能覆盖当前闭包中已赋值的成员.
#[test]
fn member_paths_ignore_uncalled_closure_writes() {
    for source in [
        r#"
local t = {}
t.value = 1
local function update()
    t.value = "uncalled"
end
Result = t.value
"#,
        r#"
local t = { value = 1 }
local function update()
    t.value = "uncalled"
end
Result = t.value
"#,
        r#"
local t = {}
local function read()
    t.value = 1
    local function update()
        t.value = "uncalled"
    end
    Result = t.value
end
"#,
    ] {
        let mut ws = VirtualWorkspace::new();
        ws.def(source);
        assert_eq!(ws.expr_ty("Result"), LuaType::IntegerConst(1), "{source}");
    }
}

// 初始化字段与后续赋值共用引用身份, 显式类型注解仍按成员解析的优先级选择.
#[test]
fn member_paths_keep_initializer_reference_identity() {
    for source in [
        r#"
local t = { value = 1 }
t.value = 2
local result = t.value
"#,
        r#"
local t = { value = 1 }
---@type number
t.value = 2
local result = t.value
"#,
    ] {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def_file("references.lua", source);
        let model = ws.analysis.semantic_model(file);
        let facts = model.file_facts().unwrap();
        let member = resolved_id(&model, access(facts, source, "t.value")).unwrap();
        let expected: Vec<_> = facts
            .member_uses
            .iter()
            .filter(|usage| usage.key == LuaMemberKey::from("value"))
            .map(|usage| (file, usage.key_range))
            .collect();
        assert_eq!(expected.len(), 2);
        assert_eq!(
            ws.analysis.db.member_reference_ranges(&member),
            expected,
            "{source}"
        );
    }
}

// 模块导出字段的初始化身份同时关联模块内赋值和跨文件读取.
#[test]
fn member_paths_keep_module_initializer_reference_identity() {
    let mut ws = VirtualWorkspace::new();
    let module = ws.def_file(
        "member_module.lua",
        r#"
local M = { value = 1 }
M.value = 2
return M
"#,
    );
    let source = r#"
local M = require("member_module")
local result = M.value
"#;
    let file = ws.def_file("read_member.lua", source);
    let model = ws.analysis.semantic_model(file);
    let facts = model.file_facts().unwrap();
    let usage = access(facts, source, "M.value");
    let member = resolved_id(&model, usage).unwrap();
    let module_facts = model.file_facts_of(module).unwrap();
    assert!(matches!(
        module_facts.member_by_id(&member).unwrap().source,
        MemberSource::TableField { .. }
    ));
    let mut expected: Vec<_> = module_facts
        .member_uses
        .iter()
        .filter(|usage| usage.key == LuaMemberKey::from("value"))
        .map(|usage| (module, usage.key_range))
        .collect();
    expected.push((file, usage.key_range));
    assert_eq!(expected.len(), 2);
    assert_eq!(ws.analysis.db.member_reference_ranges(&member), expected);
}

/// `resolve_member_id` reads the by-name bucket for a name key on the claim that it is the full
/// member list filtered by that name, in the same order. Pinned here for a module owner (whose
/// canonical bucket `merge_canonical_members` merges in), with repeated names, an `@field`
/// beside a runtime member of one name, and a member another file adds through `require`.
#[test]
fn test_named_members_are_the_full_list_filtered_by_name() {
    use crate::semantic_db::query;

    let mut db = setup();
    db.add_main_workspace(portable_test_root());
    let fid = set_test_file(
        &mut db,
        1,
        "m.lua",
        "---@class C\n---@field x integer\nlocal C = {}\nfunction C:f() end\nfunction C:f(a) end\nC.x = 1\nC[1] = true\nreturn C\n",
    );
    set_test_file(
        &mut db,
        2,
        "n.lua",
        "local C = require('m')\nfunction C:g() end\nfunction C:f(b) end\n",
    );
    let owner = db
        .file_facts_of(fid)
        .and_then(|facts| facts.decl_named("C"))
        .map(|decl| decl.id.clone())
        .expect("local C");
    let all = query::members_of_owner(&db, owner.clone());
    assert!(
        all.iter().any(|member| member.file_id == FileId::new(2)),
        "n.lua's members reach the owner through the canonical module bucket: {all:?}"
    );
    for name in ["f", "g", "x"] {
        let filtered: Vec<_> = all
            .iter()
            .filter(|member| member.name == name)
            .map(|member| (member.file_id, member.id.clone()))
            .collect();
        let named: Vec<_> = query::members_of_owner_named(&db, owner.clone(), SmolStr::new(name))
            .iter()
            .map(|member| (member.file_id, member.id.clone()))
            .collect();
        assert_eq!(named, filtered, "members named {name}");
    }
    let f = query::members_of_owner_named(&db, owner.clone(), SmolStr::new("f"));
    assert!(
        f.len() >= 2,
        "repeated `f` declarations are all listed: {f:?}"
    );
}

#[test]
fn test_decl_type_missing_and_unknown_multi_return_slots() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "multi_return_slots.lua",
        r#"
local a, b = 1

---@return string
local function single()
    return "ok"
end
local c, d = single()

local function forward(x)
    return 1, x
end
local e, f = forward()
"#,
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let b = decl_local(&facts, "b");
    let d = decl_local(&facts, "d");
    let e = decl_local(&facts, "e");
    let f = decl_local(&facts, "f");

    assert_primitive(
        &db.analysis().decl_type(fid, b).expect("b type"),
        PrimitiveType::Nil,
    );
    assert_primitive(
        &db.analysis().decl_type(fid, d).expect("d type"),
        PrimitiveType::Nil,
    );
    assert_primitive(
        &db.analysis().decl_type(fid, e).expect("e type"),
        PrimitiveType::Integer,
    );
    assert_eq!(
        db.analysis().decl_type(fid, f).expect("f type"),
        TypeShell::None,
        "an unknown final return is not a missing (nil) slot"
    );
}

#[test]
fn test_decl_readonly_reflects_writes_in_file() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "readonly.lua",
        r#"local written = 1
written = 2
local untouched = 1
local upvalue = 1
local function change_upvalue()
    upvalue = upvalue + 1
end
local function untouched_fn() end
local function reassigned_fn() end
reassigned_fn = function() end
---@readonly
local annotated = 1
annotated = 2
local constant <const> = 1
constant = 2
local close_value <close> = nil
close_value = nil
local function params(p_untouched, p_written)
    p_written = p_written + 1
    return p_untouched + p_written
end
for i = 1, 1 do
    i = 2
end
global_untouched = 1
"#,
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let is_readonly = |name: &str| {
        facts
            .decls
            .iter()
            .find(|decl| decl.name == name)
            .map(|decl| decl.is_readonly())
            .unwrap_or_else(|| panic!("decl `{name}` not found"))
    };

    assert!(!is_readonly("written"));
    assert!(is_readonly("untouched"));
    assert!(!is_readonly("upvalue"));
    assert!(is_readonly("change_upvalue"));
    assert!(is_readonly("untouched_fn"));
    assert!(!is_readonly("reassigned_fn"));
    assert!(is_readonly("annotated"));
    assert!(is_readonly("constant"));
    assert!(is_readonly("close_value"));
    assert!(is_readonly("i"));
    assert!(is_readonly("p_untouched"));
    assert!(!is_readonly("p_written"));
    assert!(!is_readonly("global_untouched"));
}

/// A return the shell cannot type makes the whole result unknown, also when the function may
/// reach its end: the empty row of that path must not stand alone as `()`.
#[test]
fn test_unknown_return_beside_a_fall_through_is_unknown() {
    let mut db = setup();
    let fid = set_test_file(
        &mut db,
        1,
        "fall_through.lua",
        r#"
local function falls(p, q)
    if p then return "x" end
    if q then return q end
end
local r = falls()
"#,
    );

    let facts = db.analysis().file_facts(fid).expect("facts");
    let r = decl_local(&facts, "r");
    assert_eq!(
        db.analysis().decl_type(fid, r).expect("r type"),
        TypeShell::None
    );
}
