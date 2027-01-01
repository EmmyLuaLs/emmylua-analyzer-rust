//! Regression test for descriptions in the JSON export (#1548).
//!
//! The JSON generator used to drop module/member/field descriptions, parameter
//! and return descriptions, deprecation reasons and documented tags.

mod common;

const SOURCE: &str = r#"---Module overview.
local m = {}

---Doc func.
---@param x integer doc x
---@return integer result doc result
function m.foo(x)
    return x
end

---A class.
---@class m.cls
---@field bar string bar field
local cls = {}

return m
"#;

const TAGS_SOURCE: &str = r#"local M = {}

---Deprecated function.
---@deprecated Use new_fn instead
---@see other_fn see description
---@custom custom content
function M.old() end

return M
"#;

fn module_member<'a>(json: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    let modules = json["modules"].as_array().expect("modules array");
    assert_eq!(modules.len(), 1, "{json}");
    let members = modules[0]["members"].as_array().expect("members array");
    members
        .iter()
        .find(|member| member["name"] == name)
        .unwrap_or_else(|| panic!("module member `{name}` was not exported: {json}"))
}

#[test]
fn json_exports_module_function_and_parameter_descriptions() {
    let json = common::generate_json_fixture("json_descriptions_issue", SOURCE);
    let module = &json["modules"][0];

    assert_eq!(
        module["description"], "Module overview.",
        "module description was dropped: {module}"
    );

    let foo = module_member(&json, "foo");
    assert_eq!(
        foo["description"], "Doc func.",
        "function description was dropped: {foo}"
    );

    let params = foo["params"].as_array().expect("params array");
    assert_eq!(params.len(), 1, "unexpected params: {foo}");
    assert_eq!(params[0]["name"], "x");
    assert_eq!(params[0]["typ"], "integer");
    assert_eq!(
        params[0]["desc"], "doc x",
        "parameter description was dropped: {foo}"
    );

    let returns = foo["returns"].as_array().expect("returns array");
    assert_eq!(returns.len(), 1, "unexpected returns: {foo}");
    assert_eq!(returns[0]["name"], "result");
    assert_eq!(returns[0]["typ"], "integer");
    assert_eq!(
        returns[0]["desc"], "doc result",
        "return description was dropped: {foo}"
    );
}

#[test]
fn json_exports_class_and_field_descriptions() {
    let json = common::generate_json_fixture("json_descriptions_class_field", SOURCE);
    let types = json["types"].as_array().expect("types array");
    let cls = types
        .iter()
        .find(|ty| ty["name"] == "m.cls")
        .unwrap_or_else(|| panic!("class `m.cls` was not exported: {json}"));
    assert_eq!(
        cls["description"], "A class.",
        "class description was dropped: {cls}"
    );

    let members = cls["members"].as_array().expect("members array");
    let bar = members
        .iter()
        .find(|member| member["name"] == "bar")
        .unwrap_or_else(|| panic!("field `bar` was not exported: {cls}"));
    assert_eq!(
        bar["description"], "bar field",
        "field description was dropped: {bar}"
    );
}

#[test]
fn json_exports_deprecation_reason_and_tag_content() {
    let json = common::generate_json_fixture("json_descriptions_tags", TAGS_SOURCE);
    let old = module_member(&json, "old");

    assert_eq!(old["deprecated"], true, "unexpected deprecated flag: {old}");
    assert_eq!(
        old["deprecation_reason"], "Use new_fn instead",
        "deprecation reason was dropped: {old}"
    );

    let tags = old["tag_content"].as_array().expect("tag_content array");
    assert_eq!(tags.len(), 2, "unexpected tag_content: {old}");
    assert_eq!(tags[0]["tag_name"], "see");
    assert_eq!(tags[0]["content"], "other_fn see description");
    assert_eq!(tags[1]["tag_name"], "custom");
    assert_eq!(tags[1]["content"], "custom content");
}

#[test]
fn json_exports_deprecated_table_field() {
    let source = r#"local M = {
    ---Field description.
    ---@deprecated Use fresh
    old = 1,
}

return M
"#;
    let json = common::generate_json_fixture("json_descriptions_table_field", source);
    let old = module_member(&json, "old");

    assert_eq!(old["description"], "Field description.");
    assert_eq!(old["deprecated"], true, "unexpected deprecated flag: {old}");
    assert_eq!(
        old["deprecation_reason"], "Use fresh",
        "table field deprecation reason was dropped: {old}"
    );
}

#[test]
fn json_exports_deprecated_attribute_message() {
    let source = r#"local M = {}

---@[deprecated("use new_fn instead")]
function M.old() end

return M
"#;
    let json = common::generate_json_fixture("json_descriptions_deprecated_attribute", source);
    let old = module_member(&json, "old");

    assert_eq!(old["deprecated"], true, "unexpected deprecated flag: {old}");
    assert_eq!(
        old["deprecation_reason"], "use new_fn instead",
        "attribute deprecation reason was dropped: {old}"
    );
}

#[test]
fn json_dedupes_deprecated_flag_with_deprecation_reason() {
    let source = r#"---@class Mod
---@deprecated field reason
---@field dup string
local M = {}

function M.dup() end

return M
"#;
    let json = common::generate_json_fixture("json_descriptions_dedupe_deprecated", source);
    let dup = module_member(&json, "dup");

    assert_eq!(dup["deprecated"], true, "deprecation flag was lost: {dup}");
    assert_eq!(
        dup["deprecation_reason"], "field reason",
        "deprecation reason was lost: {dup}"
    );
}
