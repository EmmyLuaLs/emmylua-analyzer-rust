//! Regression tests for `---@raises` documentation in markdown output.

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

const RAISES_ONLY_SOURCE: &str = r#"local M = {}

---@raises string # always fails
function M.fail()
    error("failed")
end

return M
"#;

const DESCRIPTION_STYLES_SOURCE: &str = r#"local M = {}

---@raises string @when the input is empty
---@raises ParseError # when the input is malformed
---    and cannot be parsed
function M.fail()
end

return M
"#;

#[test]
fn markdown_renders_raises_types_and_descriptions() {
    let md = common::generate_module_markdown("markdown_raises", SOURCE);

    assert!(
        md.contains("**Raises**"),
        "missing `**Raises**` section:\n{md}"
    );
    assert!(
        md.contains("(*string*)"),
        "missing thrown `string` type:\n{md}"
    );
    assert!(
        md.contains("ParseError"),
        "missing thrown class type:\n{md}"
    );
    assert!(
        md.contains("when `text` is empty"),
        "missing description of `@raises string`:\n{md}"
    );
    assert!(
        md.contains("when input is malformed"),
        "missing description of `@raises ParseError`:\n{md}"
    );
    assert!(
        !md.contains("@raises "),
        "raw `@raises` line leaked into the markdown:\n{md}"
    );
}

#[test]
fn markdown_renders_function_with_only_raises() {
    let md = common::generate_module_markdown("markdown_raises_only", RAISES_ONLY_SOURCE);

    assert!(
        md.contains("**Raises**"),
        "`@raises`-only function lost its details section:\n{md}"
    );
    assert!(
        md.contains("(*string*)") && md.contains("always fails"),
        "missing `@raises` type or description:\n{md}"
    );
}

#[test]
fn markdown_renders_raises_at_and_hash_descriptions_with_continuation() {
    let md =
        common::generate_module_markdown("markdown_raises_descriptions", DESCRIPTION_STYLES_SOURCE);

    assert!(
        md.contains("when the input is empty"),
        "missing `@`-marker description:\n{md}"
    );
    assert!(
        md.contains("when the input is malformed"),
        "missing `#`-marker description:\n{md}"
    );
    assert!(
        md.contains("and cannot be parsed"),
        "missing continuation line:\n{md}"
    );
    assert!(
        !md.contains("@when the input") && !md.contains("# when the input"),
        "description marker leaked into markdown:\n{md}"
    );
}
