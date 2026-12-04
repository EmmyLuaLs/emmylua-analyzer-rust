//! Regression test for #1504.
//!
//! A child class overrides a parent method with `---@field name fun(...)`.
//! The field's own signature must drive the `Parameters` / `Returns` detail
//! tables; a same-named parent declaration may only contribute matching
//! descriptions.

mod common;

const SOURCE: &str = r#"---@class base
local base = {}

---Send data.
---@param octets string what is to be sent.
---@param flags? string[]|string additional flags.
---@return number|nil
function base:send(octets, flags) end

---@class derived: base
---@field send fun(self: derived, data: string): number Derived send.

---@type derived
local m = {}
return m
"#;

#[test]
fn html_field_override_does_not_inherit_parent_signature_details() {
    let out = common::generate_html_fixture("html_field_override", SOURCE);
    let page = out.join("class").join("derived.html");
    let html = std::fs::read_to_string(&page)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", page.display()));
    let methods = common::html_section(&html, "methods")
        .unwrap_or_else(|| panic!("derived methods section was not rendered:\n{html}"));

    assert!(
        methods.contains("<code>data</code>"),
        "missing the field's own parameter:\n{methods}"
    );
    assert!(
        !methods.contains("octets"),
        "parent parameter leaked into the overriding field:\n{methods}"
    );
    assert!(
        !methods.contains("flags"),
        "parent parameter leaked into the overriding field:\n{methods}"
    );
    assert!(
        !methods.contains("<span class=\"hl-kw\">nil</span>"),
        "parent return type leaked into the overriding field:\n{methods}"
    );
}
