//! Regression test for #1469: a function-typed field declared with several
//! return values must render every return value, not just the first one behind
//! a misleading variadic-looking `...` prefix.

mod common;

const MULTI_RETURN_SOURCE: &str = r#"---@meta

---@class test
---@field start fun(opts?: string): boolean?, string?, integer?

local m = {}

return m
"#;

const VARIADIC_PARAM_SOURCE: &str = r#"---@meta

---@class test
---@field log fun(fmt: string, ...: any)

local m = {}

return m
"#;

const VARIADIC_RETURN_SOURCE: &str = r#"---@meta

---@class test
---@field spread fun(): string...
---@field mixed fun(): boolean, string...

local m = {}

return m
"#;

const NO_RETURN_SOURCE: &str = r#"---@meta

---@class test
---@field ping fun()

local m = {}

return m
"#;

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

fn read_html(out: &std::path::Path, page: &str) -> String {
    let path = out.join(page);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read html page {}: {err}", path.display()))
}

/// Returns the HTML of a single member, stopping at the next member or the end
/// of the page, so assertions cannot pick up text from sibling members.
fn member_html<'a>(html: &'a str, anchor: &str) -> &'a str {
    let marker = format!("id=\"{anchor}\"");
    let start = html
        .find(&marker)
        .unwrap_or_else(|| panic!("missing member {anchor}:\n{html}"));
    let rest = &html[start..];
    let end = rest.find("<div class=\"member\"").unwrap_or(rest.len());
    let block = &rest[..end];
    assert!(
        block.contains("member-body"),
        "member {anchor} block is incomplete:\n{block}"
    );
    block
}

/// Renders only the signature area of a member, excluding its detail tables.
fn signature_html(member: &str) -> String {
    let body = member
        .find("<div class=\"member-body\">")
        .unwrap_or_else(|| panic!("missing member body:\n{member}"));
    strip_tags(&member[..body])
}

/// Renders only the detail tables of a member, excluding its signature.
fn details_html(member: &str) -> String {
    let body = member
        .find("<div class=\"member-body\">")
        .unwrap_or_else(|| panic!("missing member body:\n{member}"));
    strip_tags(&member[body..])
}

fn return_rows(html: &str) -> usize {
    let returns = &html[html
        .find(">Returns<")
        .unwrap_or_else(|| panic!("missing Returns section:\n{html}"))..];
    returns.matches("class=\"param-row\"").count()
}

#[test]
fn html_renders_all_returns_of_function_field() {
    let out =
        common::generate_html_fixture("function_field_multi_return_html", MULTI_RETURN_SOURCE);
    let html = read_html(&out, "class/test.html");
    let member = member_html(&html, "test.start");
    let signature = signature_html(member);

    assert!(
        signature.contains(
            "function test.start(opts: nil | string) -> nil | boolean, nil | string, nil | integer"
        ),
        "signature should list every return value:\n{signature}"
    );
    assert!(
        !signature.contains("..."),
        "a fixed return pack must not be rendered with a variadic prefix:\n{signature}"
    );
    assert_eq!(
        return_rows(member),
        3,
        "expected one row per return value:\n{member}"
    );
}

#[test]
fn markdown_renders_all_returns_of_function_field() {
    let md = common::generate_type_markdown(
        "function_field_multi_return_md",
        MULTI_RETURN_SOURCE,
        "test",
    );

    assert!(
        md.contains("-> nil | boolean, nil | string, nil | integer"),
        "signature should list every return value:\n{md}"
    );
    assert!(
        md.contains("- (*nil | boolean*)"),
        "missing the first return value:\n{md}"
    );
    assert!(
        md.contains("- (*nil | string*)"),
        "missing the second return value:\n{md}"
    );
    assert!(
        md.contains("- (*nil | integer*)"),
        "missing the third return value:\n{md}"
    );
    assert!(
        !md.contains("(nil | boolean, nil | string, nil | integer)"),
        "returns should be separate rows, not one tuple row:\n{md}"
    );
}

#[test]
fn html_keeps_variadic_parameter_ellipsis() {
    let out =
        common::generate_html_fixture("function_field_variadic_param_html", VARIADIC_PARAM_SOURCE);
    let html = read_html(&out, "class/test.html");
    let member = member_html(&html, "test.log");
    let signature = signature_html(member);

    assert!(
        signature.contains("function test.log(fmt: string, ...: any)"),
        "a variadic parameter should keep its `...` name:\n{signature}"
    );
}

#[test]
fn html_keeps_variadic_return_ellipsis() {
    let out = common::generate_html_fixture(
        "function_field_variadic_return_html",
        VARIADIC_RETURN_SOURCE,
    );
    let html = read_html(&out, "class/test.html");

    let spread = member_html(&html, "test.spread");
    let spread_signature = signature_html(spread);
    assert!(
        spread_signature.contains("function test.spread() -> ...string"),
        "a variadic return should keep its `...` prefix in the signature:\n{spread_signature}"
    );
    let spread_details = details_html(spread);
    assert!(
        spread_details.contains("...string"),
        "a variadic return should keep its `...` prefix in the details:\n{spread_details}"
    );

    let mixed = member_html(&html, "test.mixed");
    let mixed_signature = signature_html(mixed);
    assert!(
        mixed_signature.contains("function test.mixed() -> boolean, ...string"),
        "a fixed return followed by a variadic one should render both:\n{mixed_signature}"
    );
    let mixed_details = details_html(mixed);
    assert!(
        mixed_details.contains("...string"),
        "the variadic tail should keep its `...` in the details:\n{mixed_details}"
    );
    assert_eq!(return_rows(mixed), 2, "expected two return rows:\n{mixed}");
}

#[test]
fn html_zero_return_function_field_has_no_variadic_marker() {
    let out = common::generate_html_fixture("function_field_no_return_html", NO_RETURN_SOURCE);
    let html = read_html(&out, "class/test.html");
    let member = member_html(&html, "test.ping");
    let signature = signature_html(member);
    let details = details_html(member);

    assert!(
        signature.contains("function test.ping()"),
        "missing zero-return signature:\n{signature}"
    );
    assert!(
        !signature.contains("...") && !details.contains("..."),
        "a function without returns must not render a variadic marker:\n{signature}\n{details}"
    );
}

#[test]
fn markdown_keeps_variadic_return_ellipsis() {
    let md = common::generate_type_markdown(
        "function_field_variadic_return_md",
        VARIADIC_RETURN_SOURCE,
        "test",
    );

    assert!(
        md.contains("-> string..."),
        "a variadic return should keep its `...` suffix in the signature:\n{md}"
    );
    assert!(
        md.contains("- (*string...*)"),
        "a variadic return should keep its `...` suffix in the details:\n{md}"
    );
    assert!(
        md.contains("-> boolean, string..."),
        "a fixed return followed by a variadic one should render both:\n{md}"
    );
}
