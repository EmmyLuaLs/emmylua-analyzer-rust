//! Regression test for `@field` descriptions written above the tag (#1519).
//!
//! Field descriptions must include text from the lines above the tag, not just
//! the same-line description.

mod common;

const SOURCE: &str = r#"---@meta

---@class demo.fields
---@field first integer First same-line.
---Above second.
---@field second integer Second same-line.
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
        md.contains("Above second.") && md.contains("Second same-line."),
        "field description above or on the tag line was dropped:\n{md}"
    );
    assert!(
        md.find("Above second.") < md.find("Second same-line."),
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
