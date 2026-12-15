//! Regression test for `@field` descriptions written above the tag (#1519).
//!
//! Field descriptions must include text from the lines above the tag, not just
//! the same-line description.

mod common;

const SOURCE: &str = r#"---@meta

---@class demo.fields
---Above first.
---@field first integer First same-line.
---@field second integer
---Above third.
---@field third integer
local fields = {}
"#;

#[test]
fn markdown_renders_field_description_above_tag() {
    let md = common::generate_type_markdown("field_descriptions_above", SOURCE, "demo.fields");

    assert!(
        md.contains("Above third."),
        "field description above the tag was dropped:\n{md}"
    );
}

#[test]
fn markdown_joins_field_description_above_and_same_line() {
    let md =
        common::generate_type_markdown("field_descriptions_above_inline", SOURCE, "demo.fields");

    assert!(
        md.contains("Above first.") && md.contains("First same-line."),
        "field description above or on the tag line was dropped:\n{md}"
    );
    assert!(
        md.find("Above first.") < md.find("First same-line."),
        "field description order was changed:\n{md}"
    );
}

#[test]
fn markdown_renders_field_same_line_description() {
    let md = common::generate_type_markdown("field_descriptions_inline", SOURCE, "demo.fields");

    assert!(
        md.contains("First same-line."),
        "field same-line description was dropped:\n{md}"
    );
}

#[test]
fn html_renders_field_description_above_tag() {
    let out = common::generate_html_fixture("field_descriptions_html", SOURCE);
    let page = out.join("class").join("demo.fields.html");
    let html = std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", page.display()));

    assert!(
        html.contains("Above first.") && html.contains("First same-line."),
        "field descriptions above or on the tag line were dropped:\n{html}"
    );
    assert!(
        html.contains("Above third."),
        "field description above the tag was dropped:\n{html}"
    );
    assert!(
        html.find("id=\"demo.fields.third\"") < html.find("Above third."),
        "field description above the tag was attributed to the wrong field:\n{html}"
    );
}
