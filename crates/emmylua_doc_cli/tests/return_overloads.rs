//! Regression test for #1497: `---@return_overload` rows must be projected
//! into Markdown, HTML and JSON documentation, including named return slots.

mod common;

const MODULE_SOURCE: &str = r#"local M = {}

---@param path string
---@return_overload file
---@return_overload nil, string err, integer errcode
function M.open(path) end

return M
"#;

const MIXED_SOURCE: &str = r#"local M = {}

---@param value integer
---@return nil, string
---@return_overload integer
---@return_overload nil, string err
function M.parse(value) end

return M
"#;

const GLOBAL_FUNCTION_SOURCE: &str = r#"---@param path string
---@return_overload file
---@return_overload nil, string err, integer errcode
function open_file(path) end
"#;

const DESCRIPTION_SOURCE: &str = r#"local M = {}

---@return_overload file fh the opened file
---@return_overload nil, string err the failure reason
function M.open() end

return M
"#;

const TYPE_SOURCE: &str = r#"---@class demo
local M = {}

---@return_overload string ok
---@return_overload nil, string err
function M.open() end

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
fn markdown_renders_return_overload_variants() {
    let md = common::generate_module_markdown("markdown_return_overloads", MODULE_SOURCE);

    assert!(
        md.contains("**Return variants**"),
        "missing Return variants section:\n{md}"
    );
    assert!(
        md.contains("- (*file*)"),
        "missing success return variant:\n{md}"
    );
    assert!(
        md.contains("(*nil*), **err** (*string*), **errcode** (*integer*)"),
        "missing failure return variant with named slots:\n{md}"
    );
    assert!(
        !md.contains("**Returns**"),
        "a function with only @return_overload must not render an empty Returns table:\n{md}"
    );
}

#[test]
fn html_renders_return_overload_variants() {
    let out = common::generate_html_fixture("html_return_overloads", MODULE_SOURCE);
    let page = out.join("module").join("mod.html");
    let html = std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", page.display()));
    let methods = common::html_section(&html, "methods")
        .unwrap_or_else(|| panic!("module methods section was not rendered:\n{html}"));

    assert!(
        methods.contains("Return variants"),
        "missing Return variants block:\n{methods}"
    );
    assert!(
        methods.contains(">file<"),
        "missing success return variant:\n{methods}"
    );
    assert!(
        methods.contains(">nil<") && methods.contains(">string<") && methods.contains(">integer<"),
        "missing failure return variant types:\n{methods}"
    );
    assert!(
        methods.contains("<code>err</code>") && methods.contains("<code>errcode</code>"),
        "missing return variant slot names:\n{methods}"
    );
}

#[test]
fn json_exports_return_overloads_as_structured_rows() {
    let json = common::generate_json_fixture("json_return_overloads", MODULE_SOURCE);
    let open = module_member(&json, "open");

    let returns = open["returns"].as_array().expect("returns array");
    assert!(
        returns.is_empty(),
        "plain returns should stay empty when only @return_overload is used: {open}"
    );

    let rows = open["return_overloads"]
        .as_array()
        .expect("return_overloads array");
    assert_eq!(rows.len(), 2, "unexpected return overload rows: {open}");

    let success = rows[0].as_array().expect("success row");
    assert_eq!(success.len(), 1, "unexpected success row: {open}");
    assert_eq!(success[0]["typ"], "file");
    assert!(
        success[0]["name"].is_null(),
        "unnamed slots keep null name for JSON compatibility: {open}"
    );
    assert!(success[0]["desc"].is_null());

    let failure = rows[1].as_array().expect("failure row");
    assert_eq!(failure.len(), 3, "unexpected failure row: {open}");
    assert_eq!(failure[0]["typ"], "nil");
    assert_eq!(failure[1]["typ"], "string");
    assert_eq!(failure[1]["name"], "err");
    assert_eq!(failure[2]["typ"], "integer");
    assert_eq!(failure[2]["name"], "errcode");
}

#[test]
fn markdown_keeps_plain_and_overload_returns_together() {
    let md = common::generate_module_markdown("markdown_return_overloads_mixed", MIXED_SOURCE)
        .replace("\r\n", "\n");

    assert!(
        md.contains("**Returns**"),
        "plain @return rows were dropped:\n{md}"
    );
    assert!(
        md.contains("- (*nil*)\n- (*string*)"),
        "missing plain return rows:\n{md}"
    );
    assert!(
        md.contains("**Return variants**"),
        "missing return overload section:\n{md}"
    );
    assert!(
        md.contains("- (*integer*)"),
        "missing integer return variant:\n{md}"
    );
    assert!(
        md.contains("(*nil*), **err** (*string*)"),
        "missing named return variant:\n{md}"
    );
}

#[test]
fn json_keeps_plain_and_overload_returns_together() {
    let json = common::generate_json_fixture("json_return_overloads_mixed", MIXED_SOURCE);
    let parse = module_member(&json, "parse");

    assert_eq!(
        parse["returns"].as_array().map(Vec::len),
        Some(2),
        "plain @return rows were dropped: {parse}"
    );
    let rows = parse["return_overloads"]
        .as_array()
        .expect("return_overloads array");
    assert_eq!(rows.len(), 2, "unexpected return overload rows: {parse}");
    assert_eq!(rows[0][0]["typ"], "integer");
    assert_eq!(rows[1][1]["name"], "err");
    assert!(
        parse["returns"][0]["name"].is_null() && parse["returns"][0]["desc"].is_null(),
        "existing params/returns JSON shape must keep null fields: {parse}"
    );
}

#[test]
fn markdown_and_json_render_return_overload_descriptions_once() {
    let md = common::generate_module_markdown("markdown_return_overload_desc", DESCRIPTION_SOURCE);
    assert!(
        md.contains("- **fh** (*file*) - the opened file"),
        "missing row description:\n{md}"
    );
    assert!(
        md.contains("- (*nil*), **err** (*string*) - the failure reason"),
        "missing multi-slot row description:\n{md}"
    );

    let json = common::generate_json_fixture("json_return_overload_desc", DESCRIPTION_SOURCE);
    let open = module_member(&json, "open");
    let rows = open["return_overloads"]
        .as_array()
        .expect("return_overloads array");
    assert_eq!(rows[0][0]["name"], "fh");
    assert_eq!(rows[0][0]["desc"], "the opened file");
    assert_eq!(rows[1][0]["desc"], serde_json::Value::Null);
    assert_eq!(rows[1][1]["name"], "err");
    assert_eq!(rows[1][1]["desc"], "the failure reason");
}

#[test]
fn html_renders_return_overload_descriptions() {
    let out = common::generate_html_fixture("html_return_overload_desc", DESCRIPTION_SOURCE);
    let page = out.join("module").join("mod.html");
    let html = std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", page.display()));
    let methods = common::html_section(&html, "methods")
        .unwrap_or_else(|| panic!("module methods section was not rendered:\n{html}"));
    assert!(
        methods.contains("<code>fh</code> <span class=\"param-type\">")
            && methods.contains("— <p>the opened file</p>"),
        "missing HTML row description:\n{methods}"
    );
    assert!(
        methods.contains("— <p>the failure reason</p>"),
        "missing HTML multi-slot row description:\n{methods}"
    );
}

#[test]
fn markdown_renders_global_function_return_overloads() {
    let md = common::generate_global_markdown(
        "markdown_global_return_overloads",
        GLOBAL_FUNCTION_SOURCE,
    );

    assert!(
        md.contains("**Return variants**"),
        "missing Return variants section for global function:\n{md}"
    );
    assert!(
        md.contains("(*file*)"),
        "missing success variant for global function:\n{md}"
    );
    assert!(
        md.contains("(*nil*), **err** (*string*), **errcode** (*integer*)"),
        "missing failure variant for global function:\n{md}"
    );
}

#[test]
fn html_renders_global_function_return_overloads() {
    let out = common::generate_html_fixture("html_global_return_overloads", GLOBAL_FUNCTION_SOURCE);
    let page = out.join("global").join("open_file.html");
    let html = std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", page.display()));

    assert!(
        html.contains("Return variants"),
        "missing Return variants block for global function:\n{html}"
    );
    assert!(
        html.contains(">file<") && html.contains(">nil<"),
        "missing return variants for global function:\n{html}"
    );
    assert!(
        html.contains("<code>err</code>") && html.contains("<code>errcode</code>"),
        "missing named slots for global function:\n{html}"
    );
}

#[test]
fn json_exports_global_function_return_overloads() {
    let json =
        common::generate_json_fixture("json_global_return_overloads", GLOBAL_FUNCTION_SOURCE);
    let globals = json["globals"].as_array().expect("globals array");
    let open = globals
        .iter()
        .find(|global| global["name"] == "open_file")
        .unwrap_or_else(|| panic!("global `open_file` was not exported: {json}"));
    assert_eq!(open["type"], "field");
    let rows = open["return_overloads"]
        .as_array()
        .expect("global return_overloads array");
    assert_eq!(
        rows.len(),
        2,
        "unexpected global return overload rows: {open}"
    );
    assert_eq!(rows[0][0]["typ"], "file");
    assert_eq!(rows[1][2]["name"], "errcode");
}

#[test]
fn type_members_render_and_export_return_overloads() {
    let md = common::generate_type_markdown("markdown_type_return_overloads", TYPE_SOURCE, "demo");
    assert!(
        md.contains("**Return variants**"),
        "missing Return variants section on type page:\n{md}"
    );
    assert!(
        md.contains("- **ok** (*string*)"),
        "missing named type member variant:\n{md}"
    );

    let json = common::generate_json_fixture("json_type_return_overloads", TYPE_SOURCE);
    let types = json["types"].as_array().expect("types array");
    let demo = types
        .iter()
        .find(|typ| typ["name"] == "demo")
        .unwrap_or_else(|| panic!("type `demo` was not exported: {json}"));
    let members = demo["members"].as_array().expect("members array");
    let open = members
        .iter()
        .find(|member| member["name"] == "open")
        .unwrap_or_else(|| panic!("type member `open` was not exported: {json}"));
    let rows = open["return_overloads"]
        .as_array()
        .expect("type return_overloads array");
    assert_eq!(rows.len(), 2, "unexpected type member rows: {open}");
    assert_eq!(rows[1][1]["name"], "err");
}
