//! Regression tests for `---@raises` documentation in HTML output.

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

const RAISES_ONLY_GLOBAL_SOURCE: &str = r#"---@raises string # always fails
function fail()
    error("failed")
end
"#;

fn read_module_html(fixture_name: &str, source: &str) -> String {
    let out = common::generate_html_fixture(fixture_name, source);
    let page = out.join("module").join("mod.html");
    std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", page.display()))
}

#[test]
fn html_renders_raises_section() {
    let html = read_module_html("html_raises", SOURCE);
    let methods = common::html_section(&html, "methods")
        .unwrap_or_else(|| panic!("module methods section was not rendered:\n{html}"));

    assert!(
        methods.contains("Raises"),
        "missing `Raises` detail block:\n{methods}"
    );
    assert!(
        methods.contains("string"),
        "missing thrown `string` type:\n{methods}"
    );
    assert!(
        methods.contains("ParseError"),
        "missing thrown `ParseError` type:\n{methods}"
    );
    assert!(
        methods.contains("when <code>text</code> is empty"),
        "missing `@raises string` description:\n{methods}"
    );
    assert!(
        methods.contains("when input is malformed"),
        "missing `@raises ParseError` description:\n{methods}"
    );
    assert!(
        !methods.contains("@raises"),
        "raw `@raises` line leaked into the HTML:\n{methods}"
    );
}

#[test]
fn html_renders_raises_for_simple_global_function() {
    let out = common::generate_html_fixture("html_raises_global", RAISES_ONLY_GLOBAL_SOURCE);
    let page = out.join("global").join("fail.html");
    let html = std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", page.display()));

    assert!(
        html.contains("Raises"),
        "missing `Raises` detail block for global function:\n{html}"
    );
    assert!(
        html.contains("string") && html.contains("always fails"),
        "missing `@raises` type or description for global function:\n{html}"
    );
}
