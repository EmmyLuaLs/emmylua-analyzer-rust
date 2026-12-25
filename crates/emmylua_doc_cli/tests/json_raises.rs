//! Regression tests for `---@raises` documentation in JSON output.

mod common;

const SOURCE: &str = r#"local M = {}

---@class ParseError
---@field code integer

---@param text string
---@return table
---@raises string # when `text` is empty
---@raises ParseError # when input is malformed
function M.parse(text)
    return {}
end

return M
"#;

#[test]
fn json_exports_raises() {
    let json = common::generate_json_fixture("json_raises", SOURCE);
    let modules = json["modules"].as_array().expect("modules array");
    assert_eq!(modules.len(), 1, "{json}");
    let members = modules[0]["members"].as_array().expect("members array");
    let parse = members
        .iter()
        .find(|member| member["name"] == "parse")
        .unwrap_or_else(|| panic!("module member `parse` was not exported: {json}"));

    let raises = parse["raises"].as_array().expect("raises array");
    assert_eq!(raises.len(), 2, "unexpected raises: {parse}");
    assert_eq!(raises[0]["typ"], "string");
    assert_eq!(raises[0]["desc"], "when `text` is empty");
    assert_eq!(raises[1]["typ"], "ParseError");
    assert_eq!(raises[1]["desc"], "when input is malformed");
}
