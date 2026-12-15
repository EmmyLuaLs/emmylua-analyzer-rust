//! Regression test for type-definition descriptions (#1519).
//!
//! Type pages used to read the owning statement's comment block, which drops
//! descriptions written after `---@class` / `---@alias` / `---@enum`, as well
//! as descriptions of types that share one comment block or have no owning
//! statement at all.

mod common;

use std::path::Path;

const SOURCE: &str = r#"---@meta

---Description before the class tag.
---@class demo.before
---@field value integer A value.
local before = {}

---@class demo.after
---Description after the class tag.
---@field value integer A value.
local after = {}

---@class demo.multi_a
---Description of A.
---@class demo.multi_b
---Description of B.
local multi = {}

---@class demo.multi_para
---First paragraph.
---
---Second paragraph.
local multi_para = {}

---@enum demo.color
---Enum description.
local color = {
    Red = 1,
}

---@alias demo.after_alias string
---Alias description.

---@class demo.returned
---Returned class description.
return {}
"#;

fn read_type_page(out: &Path, name: &str) -> String {
    let page = out.join("docs").join("types").join(format!("{name}.md"));
    std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read type page {}: {err}", page.display()))
}

fn read_type_html(out: &Path, kind: &str, name: &str) -> String {
    let page = out.join(kind).join(format!("{name}.html"));
    std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read type page {}: {err}", page.display()))
}

#[test]
fn markdown_renders_class_description_after_tag() {
    let out = common::generate_fixture("type_descriptions_md", SOURCE);
    let md = read_type_page(&out, "demo.after");

    assert!(
        md.contains("Description after the class tag."),
        "class description after the tag was dropped:\n{md}"
    );
}

#[test]
fn markdown_renders_class_description_before_tag() {
    let out = common::generate_fixture("type_descriptions_md_before", SOURCE);
    let md = read_type_page(&out, "demo.before");

    assert!(
        md.contains("Description before the class tag."),
        "class description before the tag was dropped:\n{md}"
    );
}

#[test]
fn markdown_renders_multiline_description_after_tag() {
    let out = common::generate_fixture("type_descriptions_md_para", SOURCE);
    let md = read_type_page(&out, "demo.multi_para");

    assert!(
        md.contains("First paragraph.") && md.contains("Second paragraph."),
        "multi-paragraph description was dropped:\n{md}"
    );
    assert!(
        md.find("First paragraph.") < md.find("Second paragraph."),
        "multi-paragraph description order was changed:\n{md}"
    );
}

#[test]
fn markdown_keeps_description_per_class_in_shared_comment() {
    let out = common::generate_fixture("type_descriptions_md_multi", SOURCE);
    let a = read_type_page(&out, "demo.multi_a");
    let b = read_type_page(&out, "demo.multi_b");

    assert!(
        a.contains("Description of A."),
        "description of the first class in a shared comment was dropped:\n{a}"
    );
    assert!(
        !a.contains("Description of B."),
        "the first class picked up the second class description:\n{a}"
    );
    assert!(
        b.contains("Description of B."),
        "description of the second class in a shared comment was dropped:\n{b}"
    );
    assert!(
        !b.contains("Description of A."),
        "the second class picked up the first class description:\n{b}"
    );
}

#[test]
fn markdown_renders_enum_and_ownerless_alias_descriptions() {
    let out = common::generate_fixture("type_descriptions_md_kinds", SOURCE);
    let enum_page = read_type_page(&out, "demo.color");
    let alias_page = read_type_page(&out, "demo.after_alias");

    assert!(
        enum_page.contains("Enum description."),
        "enum description was dropped:\n{enum_page}"
    );
    assert!(
        alias_page.contains("Alias description."),
        "ownerless alias description was dropped:\n{alias_page}"
    );
}

#[test]
fn markdown_renders_description_for_type_owned_by_return_statement() {
    let out = common::generate_fixture("type_descriptions_md_return", SOURCE);
    let md = read_type_page(&out, "demo.returned");

    assert!(
        md.contains("Returned class description."),
        "class owned by a return statement lost its description:\n{md}"
    );
}

#[test]
fn html_renders_type_descriptions_after_tag() {
    let out = common::generate_html_fixture("type_descriptions_html", SOURCE);

    for (kind, name, description) in [
        ("class", "demo.before", "Description before the class tag."),
        ("class", "demo.after", "Description after the class tag."),
        ("class", "demo.returned", "Returned class description."),
        ("enum", "demo.color", "Enum description."),
        ("alias", "demo.after_alias", "Alias description."),
    ] {
        let html = read_type_html(&out, kind, name);
        assert!(
            html.contains("docblock doc-lead"),
            "{kind} {name} page has no leading description block:\n{html}"
        );
        assert!(
            html.contains(description),
            "{kind} {name} description was dropped:\n{html}"
        );
    }
}
