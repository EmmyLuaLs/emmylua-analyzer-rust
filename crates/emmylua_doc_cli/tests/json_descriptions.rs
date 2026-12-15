//! Regression test for descriptions in the JSON export (#1519).
//!
//! `property_json()` used to hard-code `description: None`, so every JSON
//! consumer lost type, field and module documentation.

mod common;

const SOURCE: &str = r#"---@meta

---Class description.
---@class demo.json
---@field value integer Field description.
local demo = {}
"#;

const FIELD_ABOVE_SOURCE: &str = r#"---@meta

---@class demo.json
---@field value integer
---Above other.
---@field other integer
local demo = {}
"#;

const MODULE_GLOBAL_SOURCE: &str = r#"---Module description.
local m = {}

---Global description.
demo_global = {}

return m
"#;

fn find_type<'a>(json: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    json["types"]
        .as_array()
        .unwrap_or_else(|| panic!("missing types array: {json}"))
        .iter()
        .find(|ty| ty["name"] == name)
        .unwrap_or_else(|| panic!("type {name} not found: {json}"))
}

#[test]
fn json_exports_class_description() {
    let json = common::generate_json_fixture("json_descriptions_class", SOURCE);
    let ty = find_type(&json, "demo.json");

    assert_eq!(
        ty["description"], "Class description.",
        "class description was dropped: {ty}"
    );
}

#[test]
fn json_exports_field_description() {
    let json = common::generate_json_fixture("json_descriptions_field", SOURCE);
    let ty = find_type(&json, "demo.json");
    let field = ty["members"]
        .as_array()
        .unwrap_or_else(|| panic!("missing members array: {ty}"))
        .iter()
        .find(|member| member["name"] == "value")
        .unwrap_or_else(|| panic!("field value not found: {ty}"));

    assert_eq!(
        field["description"], "Field description.",
        "field description was dropped: {field}"
    );
}

#[test]
fn json_exports_field_description_above_tag() {
    let json = common::generate_json_fixture("json_descriptions_field_above", FIELD_ABOVE_SOURCE);
    let ty = find_type(&json, "demo.json");
    let field = ty["members"]
        .as_array()
        .unwrap_or_else(|| panic!("missing members array: {ty}"))
        .iter()
        .find(|member| member["name"] == "other")
        .unwrap_or_else(|| panic!("field other not found: {ty}"));

    assert_eq!(
        field["description"], "Above other.",
        "field description above the tag was dropped: {field}"
    );
}

#[test]
fn json_exports_module_and_global_descriptions() {
    let json =
        common::generate_json_fixture("json_descriptions_module_global", MODULE_GLOBAL_SOURCE);

    let module = &json["modules"]
        .as_array()
        .and_then(|modules| modules.first())
        .unwrap_or_else(|| panic!("module not found: {json}"));
    assert_eq!(
        module["description"], "Module description.",
        "module description was dropped: {module}"
    );

    let global = json["globals"]
        .as_array()
        .unwrap_or_else(|| panic!("missing globals array: {json}"))
        .iter()
        .find(|global| global["name"] == "demo_global")
        .unwrap_or_else(|| panic!("global demo_global not found: {json}"));
    assert_eq!(
        global["description"], "Global description.",
        "global description was dropped: {global}"
    );
}
