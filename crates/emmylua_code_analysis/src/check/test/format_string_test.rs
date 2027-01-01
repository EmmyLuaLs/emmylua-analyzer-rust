use std::sync::Arc;

use crate::check::{CheckConfig, check_file};
use crate::{DiagnosticCode, Emmyrc, EmmyrcLuaVersion, VirtualWorkspace};

fn warnings(source: &str, version: EmmyrcLuaVersion) -> Vec<&str> {
    let mut config = Emmyrc::default();
    config.runtime.version = version;
    let checks = Arc::new(CheckConfig::new(&config));
    let mut ws = VirtualWorkspace::new_with_config(config);
    let file = ws.def(source);
    let model = ws.analysis.semantic_model(file);
    check_file(&model, checks)
        .into_iter()
        .filter(|d| d.code == DiagnosticCode::InvalidFormatString)
        .map(|d| &source[usize::from(d.range.start())..usize::from(d.range.end())])
        .collect()
}

#[test]
fn highlights_each_incompatible_operand() {
    let source = r#"
        string.format("%% %08d %.2f %q %c", "oops", false, {}, 3.5)
        ---@alias Enabled boolean
        ---@param name string
        ---@param enabled Enabled
        local function show(name, enabled)
            string.format("%g %x", name, enabled)
        end
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        [r#""oops""#, "false", "{}", "3.5", "name", "enabled"]
    );
}

#[test]
fn checks_generic_tables_like_other_tables() {
    let source = r#"
        ---@alias Map table<string, integer>
        ---@param counts table<string, integer>
        ---@param totals Map
        ---@param mixed integer|table<string, integer>
        local function report(counts, totals, mixed)
            string.format("%d %.2f %s %d", counts, totals, counts, mixed)
        end
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        ["counts", "totals"]
    );
}

#[test]
fn modified_strings_reject_zero_bytes_before_applying_precision() {
    let source = r#"
        local binary = "a\0b"
        string.format("%.1s %-5s %s %q", "a\0b", binary, binary, binary)
        string.format("%.2s", "ok")
    "#;
    for version in [
        EmmyrcLuaVersion::Lua53,
        EmmyrcLuaVersion::Lua54,
        EmmyrcLuaVersion::Lua55,
    ] {
        assert_eq!(warnings(source, version), [r#""a\0b""#, "binary"]);
    }
    for version in [
        EmmyrcLuaVersion::Lua51,
        EmmyrcLuaVersion::Lua52,
        EmmyrcLuaVersion::LuaJIT,
    ] {
        assert!(warnings(source, version).is_empty());
    }
}

#[test]
fn distinguishes_class_instances_from_primitive_subclasses() {
    let source = r#"
        ---@class Payload
        ---@field active boolean
        local Payload = {}
        ---@class Box<T>
        ---@field value T
        ---@class Identifier: integer
        ---@class UserId: Identifier
        ---@param payload Payload
        ---@param boxed Box<integer>
        ---@param id UserId
        ---@param maybe Payload|number
        ---@param unresolved Missing
        local function report(payload, boxed, id, maybe, unresolved)
            string.format("%d %q %.2f", payload, Payload, boxed)
            string.format("%s %d %q %f %d", payload, id, id, maybe, unresolved)
        end
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        ["payload", "Payload", "boxed"]
    );
}

#[test]
fn checks_aliases_in_union_operands() {
    let source = r#"
        ---@alias Map table<string, integer>
        ---@alias Loop Loop|boolean
        ---@param optional Map?
        ---@param invalid Map|boolean
        ---@param valid Map|integer
        ---@param recursive Loop
        ---@param unresolved Map|Missing
        local function report(optional, invalid, valid, recursive, unresolved)
            string.format("%d %d %d %d %d", optional, invalid, valid, recursive, unresolved)
        end
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        ["optional", "invalid"]
    );
}

#[test]
fn highlights_invalid_or_missing_specifier_without_cascading() {
    let source = r#"
        string.format("☀ %% %s %.3f", "hello")
        string.format("bad %y %d")
        string.format("end %")
        string.format([=[%d %x]=], 1)
        string.format("line\n%04d")
        string.format("%z\n")
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        ["%.3f", "%y", "%", "%x", "%04d", "%z"]
    );
}

#[test]
fn avoids_matching_arguments_to_partial_patterns() {
    let source = r#"
        string.format(prefix .. " %d" .. suffix, "name", 42)
        string.format("value %" .. conversion, 42)
        local message = (prefix .. " %d"):format("name", 42)
    "#;
    assert!(warnings(source, EmmyrcLuaVersion::Lua54).is_empty());
}

#[test]
fn accepts_coercions_and_accounts_for_lua_argument_expansion() {
    let source = r#"
        string.format("%s %q %q %q %%", {}, false, nil, 4)
        string.format("%i %d %g %f", " 42 ", "0xff", "1.5e-3", "-0x1.fp2")
        string.format("%d %g", "\v42", "1e309")
        string.format("%s", "ok", 42)
        local function pair() return 1, 2 end
        string.format("%d %d", pair())
        ---@param a any
        ---@param b boolean|integer
        local function write(a, b, ...)
            string.format("%x %d %f %i", a, b, ...)
            string.format("%d %d", unknown())
            string.format("%d %d", table.unpack(a))
            string.format("%d %d", select(1, ...))
        end
    "#;
    assert!(warnings(source, EmmyrcLuaVersion::Lua54).is_empty());
}

#[test]
fn checks_each_declared_result_of_a_trailing_call() {
    let source = r#"
        ---@return integer, string
        local function pair() return 1, "text" end
        string.format("%d %d %s", pair())
        string.format("%d %s", (pair()))
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        ["pair()", "%s", "%s"]
    );
}

#[test]
fn honors_format_annotation_and_diagnostic_suppression() {
    let source = r#"
        ---@param level string
        ---@param pattern FormatString
        local function log(level, pattern, ...) end
        log("%z", "%d", "bad")
        log("debug", "\37d", false)
        ---@diagnostic disable-next-line: invalid-format-string
        log("debug", "%f", "bad")
        local function plain(pattern, ...) end
        plain("%d", "bad")
        local string = { format = plain }
        string.format("%d", "bad")
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        [r#""bad""#, "false"]
    );
}

#[test]
fn uses_the_configured_runtime_for_integer_and_quoted_values() {
    let source = r#"string.format("%d %q %s", 1.5, true, false)"#;
    assert_eq!(warnings(source, EmmyrcLuaVersion::Lua51), ["true", "false"]);
    assert_eq!(warnings(source, EmmyrcLuaVersion::Lua52), ["true"]);
    assert_eq!(warnings(source, EmmyrcLuaVersion::Lua53), ["1.5"]);
    assert!(warnings(source, EmmyrcLuaVersion::LuaJIT).is_empty());

    let repeated = r#"string.format("%0000001d", 3)"#;
    assert!(warnings(repeated, EmmyrcLuaVersion::LuaJIT).is_empty());
    assert_eq!(warnings(repeated, EmmyrcLuaVersion::Lua53), ["%0000001d"]);
}

#[test]
fn numeric_strings_follow_the_runtime() {
    let source = r#"string.format("%g %f %d %d", "inf", "-NaN", "0b11", "0b2")"#;
    assert_eq!(warnings(source, EmmyrcLuaVersion::LuaJIT), [r#""0b2""#]);
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua51),
        [r#""0b11""#, r#""0b2""#]
    );
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        [r#""inf""#, r#""-NaN""#, r#""0b11""#, r#""0b2""#]
    );
}

#[test]
fn lua52_checks_unsigned_values_after_truncation() {
    let source = r#"string.format("%u %x %o %X %d", -1, "-2", -3.0, -4, -5)"#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua52),
        ["-1", r#""-2""#, "-3.0", "-4"]
    );
    assert!(warnings(source, EmmyrcLuaVersion::Lua53).is_empty());
    assert!(warnings(r#"string.format("%u", -0.5)"#, EmmyrcLuaVersion::Lua52).is_empty());
}

#[test]
fn checks_the_values_written_through_a_table_alias() {
    let source = r#"
        local t = { a = "wrong", b = "42" }
        local alias = t
        alias.a = "42"
        alias.b = "wrong"
        string.format("%d %d", t.a, t.b)
    "#;
    assert_eq!(warnings(source, EmmyrcLuaVersion::Lua54), ["t.b"]);
}

#[test]
fn uses_the_right_result_of_a_multiple_assignment() {
    let source = r#"
        local stats = { hits = "old", word = 7, log = string.format }
        local text
        text, stats.hits = ("mississippi"):gsub("s", "S")
        string.format("%d", stats.hits)
        local function values() return 1, "wrong", print end
        text, stats.word, stats.log = values()
        string.format("%d", stats.word)
        stats.log("%d", false)
    "#;
    assert_eq!(warnings(source, EmmyrcLuaVersion::Lua54), ["stats.word"]);
}

#[test]
fn avoids_stale_format_warnings_after_captured_writes() {
    let source = r#"
        local count = "pending"
        local write = string.format
        local stats = { n = "old", log = string.format }
        local function update()
            count, stats.n = "42", 42
            write = print
            function stats.log(fmt, ...) end
        end
        update()
        string.format("%d %d", count, stats.n)
        write("%d", false)
        stats.log("%d", false)
    "#;
    assert!(warnings(source, EmmyrcLuaVersion::Lua54).is_empty());
}

#[test]
fn avoids_stale_format_warnings_after_conditional_writes() {
    let source = r#"
        local t = { n = "old" }
        if flag then t.n = "2" end
        if flag then string.format("%d", t.n) end
        local invalid = { n = "bad" }
        if flag then invalid.n = "worse" end
        string.format("%d", invalid.n)
    "#;
    assert_eq!(warnings(source, EmmyrcLuaVersion::Lua54), ["invalid.n"]);
}

#[test]
fn distinguishes_declared_single_results_from_unknown_result_counts() {
    let source = r#"
        ---@return any
        local function one() return 1 end
        ---@return unknown
        local function opaque() return 2 end
        ---@return any, any
        local function pair() return 1, 2 end
        string.format("%s %d", one())
        string.format("%s %f", opaque())
        string.format("%s %s", pair())
        ---@type fun(): any
        local typed_one = function() return 1 end
        string.format("%s %q", typed_one())
        local function forward(fn) return fn() end
        string.format("%s %s", forward(pair))
        ---@param fn function
        local function typed(fn) return fn() end
        string.format("%s %s", typed(pair))
        string.format("%s %s", unresolved())
    "#;
    assert_eq!(
        warnings(source, EmmyrcLuaVersion::Lua54),
        ["%d", "%f", "%q"]
    );
}

#[test]
fn format_results_follow_forwarders_through_locals_and_members() {
    let source = r#"
        local function pair() return 1, 2 end
        local function relay(fn) return fn() end
        local log = { wrap = relay, run = function(fn) return fn() end }
        function log:send(fn) return fn() end
        log.call = function(fn) return fn() end
        local later
        later = function(fn) return fn() end
        string.format("%s %s", log:send(pair))
        string.format("%s %s", log.call(pair))
        string.format("%s %s", log.wrap(pair))
        string.format("%s %s", log.run(pair))
        ---@type function
        local generic = function(fn) return fn() end
        ---@type any
        log.dynamic = function(fn) return fn() end
        string.format("%s %s", generic(pair))
        string.format("%s %s", log.dynamic(pair))
        string.format("%s %s", later(pair))
        ---@return any
        function log:single() return 1 end
        ---@alias Single fun(): any
        ---@type Single
        log.one = function() return 1 end
        string.format("%s %f", log.one())
        string.format("%s %d", log:single())
    "#;
    assert_eq!(warnings(source, EmmyrcLuaVersion::Lua54), ["%f", "%d"]);
}
