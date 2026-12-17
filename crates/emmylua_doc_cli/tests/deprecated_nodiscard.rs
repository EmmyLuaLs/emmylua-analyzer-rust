//! Regression tests for preserving and rendering `@deprecated [reason]` and
//! `@nodiscard [message]` in markdown, HTML and JSON output (#1496).

mod common;

use std::path::Path;

const MODULE_SOURCE: &str = r#"---@class demo
local M = {}

---@deprecated Use `M.new` instead
---@nodiscard The result must be checked
---@param value number
---@return number
function M.legacy(value)
    return value
end

return M
"#;

const TYPE_SOURCE: &str = r#"---@deprecated Use Base instead
---@class Old
---@field old_field number
local Old = {}

---@class Modern
---@deprecated Use `Modern.current` instead
---@field value number
local Modern = {}

return { Old = Old, Modern = Modern }
"#;

fn find_file(dir: &Path, extension: &str) -> std::path::PathBuf {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read fixture output") {
        let path = entry.expect("read entry").path();
        if path.is_dir() {
            found.extend(find_files_matching(&path, extension));
        } else if path.extension().is_some_and(|ext| ext == extension) {
            found.push(path);
        }
    }
    found.sort();
    found
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no .{extension} file under {}", dir.display()))
}

fn find_files_matching(dir: &Path, extension: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read directory") {
        let path = entry.expect("read entry").path();
        if path.is_dir() {
            found.extend(find_files_matching(&path, extension));
        } else if path.extension().is_some_and(|ext| ext == extension) {
            found.push(path);
        }
    }
    found
}

#[test]
fn markdown_preserves_deprecated_reason_and_nodiscard_message() {
    let out = common::generate_fixture("markdown_deprecated_nodiscard", MODULE_SOURCE);
    let page = find_file(&out.join("docs").join("modules"), "md");
    let markdown = std::fs::read_to_string(page).expect("read module markdown");

    assert!(
        markdown.contains("Use `M.new` instead"),
        "deprecation reason was lost:\n{markdown}"
    );
    assert!(
        markdown.contains("The result must be checked"),
        "nodiscard message was lost:\n{markdown}"
    );
    assert!(
        markdown.contains("Must not discard"),
        "missing nodiscard marker:\n{markdown}"
    );
}

#[test]
fn html_preserves_deprecated_reason_and_nodiscard_message() {
    let out = common::generate_html_fixture("html_deprecated_nodiscard", MODULE_SOURCE);
    let page = find_file(&out.join("module"), "html");
    let html = std::fs::read_to_string(page).expect("read module html");

    assert!(
        html.contains("Use `M.new` instead"),
        "deprecation reason was lost:\n{html}"
    );
    assert!(
        html.contains("The result must be checked"),
        "nodiscard message was lost:\n{html}"
    );
    assert!(
        html.contains("nodiscard-badge"),
        "missing nodiscard indicator:\n{html}"
    );
}

#[test]
fn json_exports_deprecated_reason_and_nodiscard_fields() {
    let json = common::generate_json_fixture("json_deprecated_nodiscard", MODULE_SOURCE);
    let module = &json["modules"][0];
    let legacy = module["members"]
        .as_array()
        .expect("module members array")
        .iter()
        .find(|member| member["name"] == "legacy")
        .unwrap_or_else(|| panic!("legacy member was not exported: {json}"));

    assert_eq!(legacy["deprecated"], true, "deprecated flag: {legacy}");
    assert_eq!(
        legacy["deprecation_reason"], "Use `M.new` instead",
        "deprecation reason: {legacy}"
    );
    assert_eq!(legacy["is_nodiscard"], true, "is_nodiscard: {legacy}");
    assert_eq!(
        legacy["nodiscard_message"], "The result must be checked",
        "nodiscard message: {legacy}"
    );
}

#[test]
fn markdown_renders_type_and_field_deprecation_reasons() {
    let out = common::generate_fixture("markdown_type_deprecated_reason", TYPE_SOURCE);
    let old_page = out.join("docs").join("types").join("Old.md");
    let old = std::fs::read_to_string(old_page).expect("read Old type markdown");
    assert!(
        old.contains("Use Base instead"),
        "type deprecation reason was lost:\n{old}"
    );

    let modern_page = out.join("docs").join("types").join("Modern.md");
    let modern = std::fs::read_to_string(modern_page).expect("read Modern type markdown");
    assert!(
        modern.contains("Use `Modern.current` instead"),
        "type deprecation reason was lost:\n{modern}"
    );
}

#[test]
fn json_preserves_attribute_deprecation_message_and_bare_nodiscard() {
    let source = r#"local m = {}

---@[deprecated("Use m.new instead")]
---@nodiscard
function m.old() end

return m
"#;
    let json = common::generate_json_fixture("json_attribute_deprecated_nodiscard", source);
    let member = &json["modules"][0]["members"][0];
    assert_eq!(member["deprecated"], true, "deprecated flag: {member}");
    assert_eq!(
        member["deprecation_reason"], "Use m.new instead",
        "attribute deprecation message: {member}"
    );
    assert_eq!(member["is_nodiscard"], true, "is_nodiscard: {member}");
    assert!(
        member["nodiscard_message"].is_null(),
        "bare @nodiscard must not have a message: {member}"
    );
}
