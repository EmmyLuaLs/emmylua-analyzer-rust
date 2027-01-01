use crate::{DiagnosticCode, VirtualWorkspace};
use emmylua_parser::{LuaAstNode, LuaLiteralExpr, LuaStringToken};

/// Collect the number of operands for each string literal in source order.
fn bindings_in(ws: &mut VirtualWorkspace, source: &str) -> Vec<Option<usize>> {
    let file = ws.def(source);
    let model = ws.analysis.semantic_model(file);
    model
        .chunk()
        .unwrap()
        .descendants::<LuaLiteralExpr>()
        .filter_map(|literal| literal.token::<LuaStringToken>())
        .map(|token| model.format_string_args(&token).map(|args| args.len()))
        .collect()
}

fn bindings(source: &str) -> Vec<Option<usize>> {
    bindings_in(&mut VirtualWorkspace::new_with_init_std_lib(), source)
}

#[test]
fn standard_function_receiver_and_shadowing() {
    let source = r#"
        string.format("%s %d", "%s", 17)
        local value = ("%d"):format(3)
        local fmt = string.format
        fmt("%%")
        fmt = function(value) end
        fmt("%d")
        local string = { format = function(fmt, ...) end }
        string.format("%d", 5)
    "#;
    assert_eq!(
        bindings(source),
        [Some(2), None, Some(1), Some(0), None, None]
    );
}

#[test]
fn a_project_type_named_format_string_does_not_opt_in() {
    let source = r#"
        ---@alias FormatString "plain" | "%d"
        ---@param style FormatString
        local function print_style(style) end
        print_style("%d")
        local other = {}
        ---@param style FormatString
        function other:style(style) end
        other:style("%d")
    "#;
    assert_eq!(
        bindings_in(&mut VirtualWorkspace::new(), source),
        [None, None]
    );
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    assert_eq!(bindings_in(&mut ws, source), [None, None]);

    let builtins = r#"
        local lib = string
        string.format("%d", 1)
        local fmt = string.format
        fmt("%d", 2)
        local text = ("%d"):format(3)
        lib.format("%d", 4)
        local render = lib.format
        render("%d", 5)
    "#;
    assert_eq!(bindings_in(&mut ws, builtins), [Some(1); 5]);
}

#[test]
fn format_marker_survives_alias_chains() {
    let source = r#"
        ---@alias Tag string
        ---@alias Pattern FormatString
        ---@alias LogPattern Pattern
        ---@alias LoopA LoopB
        ---@alias LoopB LoopA

        ---@param tag Tag
        ---@param fmt LogPattern
        local function write(tag, fmt, ...) end
        write("%s", "%d", 1)
        ---@param msg LoopA
        local function cyclic(msg) end
        cyclic("%s")
    "#;
    assert_eq!(bindings(source), [None, Some(1), None]);
}

#[test]
fn parenthesized_callees_and_library_aliases_follow_local_bindings() {
    let source = r#"
        local value = (string.format)("%d", 1)
        local fmt = (string.format)
        fmt("%d", 2)
        fmt = print
        fmt("%d")
        local lib = string
        lib.format("%d", 3)
        local render = (lib.format)
        render("%d", 4)
        lib = { format = print }
        lib.format("%d")
        local string = { format = print }
        local other = string
        other.format("%d")
    "#;
    assert_eq!(
        bindings(source),
        [Some(1), Some(1), None, Some(1), Some(1), None, None]
    );
}

#[test]
fn marker_preserves_string_checking() {
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    let check = DiagnosticCode::ParamTypeMismatch;
    assert!(ws.has_no_diagnostic(
        check,
        r#"local pattern = "%s"
        string.format(pattern, "value")"#
    ));
    assert!(!ws.has_no_diagnostic(check, "string.format(false)"));
}

#[test]
fn marked_parameters_in_methods_and_global_functions() {
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    ws.def_file(
        "logging.lua",
        r#"
        ---@param tag string
        ---@param fmt FormatString
        ---@param ... any
        function write_message(tag, fmt, ...) end
    "#,
    );
    let source = r#"
        write_message("%d", (("%s")), 42)
        local log = {}
        ---@param fmt FormatString
        ---@param ... any
        function log:write(fmt, ...) end
        log:write("%d", 1)
        log.write(log, "%s %s", 2, 3)
        log:write("%d" .. suffix, 4)
        ---@type fun(pattern: FormatString, ...: any)
        local emit
        emit("%d", 5)
        ---@param pattern? FormatString
        local function report(pattern, ...) end
        report("%d", 6)
    "#;
    assert_eq!(
        bindings_in(&mut ws, source),
        [None, Some(1), Some(1), Some(2), None, Some(1), Some(1)]
    );
}

#[test]
fn format_alias_chain_tracks_captured_values() {
    let source = r#"
        local s = string
        local lib = s
        local fmt = (lib.format)
        local render = fmt
        lib.format("%d", 42)
        render("%d", 42)
        fmt = print
        render("%d", 42)
        local plain = fmt
        plain("%d", 42)
    "#;
    assert_eq!(bindings(source), [Some(1), Some(1), Some(1), None]);
}

#[test]
fn format_library_field_replacements_apply_at_the_write() {
    for replacement in ["print", "plain", "function(fmt, ...) return fmt end"] {
        let source = format!(
            r#"
            local function plain(msg, ...) end
            local lib = string
            local second = lib
            lib.format("%d", 42)
            local saved = lib.format
            lib.format = {replacement}
            lib.format("%d", false)
            second.format("%d", false)
            saved("%d", 42)
            lib.format = saved
            second.format("%d", 42)
        "#
        );
        assert_eq!(
            bindings(&source),
            [Some(1), None, None, Some(1), Some(1)],
            "{replacement}"
        );
    }
}

#[test]
fn format_field_writes_respect_control_flow() {
    let source = r#"
        local lib = string
        local original = lib.format
        if false then lib.format = print end
        lib.format("%d", false)
        if debug_mode then
            lib.format = print
            lib.format("%d", false)
        else
            lib.format("%d", false)
        end
        lib.format("%d", false)
        lib.format = print
        if debug_mode then
            lib.format = original
            lib.format("%d", false)
        else
            lib.format("%d", false)
        end
    "#;
    assert_eq!(
        bindings(source),
        [Some(1), None, Some(1), None, Some(1), None]
    );
}

#[test]
fn format_library_replacement_applies_to_closures_and_string_methods() {
    let source = r#"
        local lib = string
        local original = lib.format
        lib.format = print
        local function log()
            lib.format("%d", false)
        end
        local plain = ("%d"):format(false)
        string.format = original
        local formatted = ("%d"):format(1)
    "#;
    assert_eq!(bindings(source), [None, None, Some(1)]);
}

#[test]
fn format_library_replacement_in_a_called_function() {
    let source = r#"
        local lib = string
        local original = lib.format
        local function install() lib.format = print end
        string.format("%d", 1)
        install()
        string.format("%d", false)
        local plain = ("%d"):format(false)
        string.format = original
        lib.format("%d", 2)
    "#;
    assert_eq!(bindings(source), [Some(1), None, None, Some(1)]);
}

#[test]
fn format_calls_through_local_table_exports() {
    let source = r#"
        local api = { emit = string.format }
        api.emit("%d", 42)
        local saved = api.emit
        api.emit = print
        saved("%d", false)
        api.emit("%d", false)
        local other = {}
        other.log = string.format
        other.log("%d", false)
        local callbacks = { string.format }
        local alias = callbacks
        alias[1] = print
        callbacks[1]("%d", false)
        alias[1] = string.format
        callbacks[1]("%d", 42)
    "#;
    assert_eq!(
        bindings(source),
        [Some(1), Some(1), None, Some(1), None, Some(1)]
    );
}

#[test]
fn format_calls_through_named_callback_types() {
    let source = r#"
        ---@alias LogWriter fun(fmt: FormatString, ...: any)
        ---@alias PlainWriter fun(msg: string, ...: any)
        ---@param log LogWriter
        ---@param plain PlainWriter
        local function report(log, plain)
            log("%d", false)
            plain("%d", false)
        end
    "#;
    assert_eq!(bindings(source), [Some(1), None]);
}

#[test]
fn format_calls_on_factory_results() {
    let source = r#"
        ---@class Logger
        local Logger = {}
        ---@param fmt FormatString
        function Logger:write(fmt, ...) end
        function Logger:plain(msg) end
        ---@return Logger
        function Logger:next() return self end
        ---@return Logger
        local function getLogger() return Logger end
        getLogger():write("%d", 1)
        getLogger():next():write("%d", 2)
        getLogger():plain("%d")
        local log
        log = getLogger()
        log:write("%d", 3)
        log = { write = print }
        log:write("%d", 4)
    "#;
    assert_eq!(bindings(source), [Some(1), Some(1), None, Some(1), None]);
}

#[test]
fn marker_aliases_survive_mixed_method_overloads() {
    let source = r#"
        local log = {}
        ---@alias Pattern FormatString
        ---@alias LogPattern Pattern
        ---@overload fun(self: self, kind: integer, fmt: LogPattern, ...: any)
        ---@param kind boolean
        ---@param value string
        function log:write(kind, value, ...) end
        log:write(1, "%d", 42)
        log:write(false, "%d")
        log.write(log, 1, "%d", 42)
        log.write(log, false, "%d")
    "#;
    assert_eq!(bindings(source), [Some(1), None, Some(1), None]);
}

#[test]
fn only_matching_overloads_mark_a_pattern() {
    let source = r#"
        ---@overload fun(kind: integer, fmt: FormatString, ...: any)
        ---@param kind boolean
        ---@param value string
        local function write(kind, value) end
        write(1, "%d", 42)
        write(false, "%d")
    "#;
    assert_eq!(bindings(source), [Some(1), None]);
}

#[test]
fn project_format_string_alias_keeps_its_own_type() {
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    ws.def(
        r#"---@alias FormatString "plain" | "rich"
        ---@param mode FormatString
        function show(mode) end"#,
    );
    assert!(!ws.has_no_diagnostic(DiagnosticCode::ParamTypeMismatch, r#"show("wrong")"#));
    assert!(!ws.has_no_diagnostic(
        DiagnosticCode::AssignTypeMismatch,
        "---@type FormatString\nlocal mode = 'wrong'"
    ));
    assert!(ws.has_no_diagnostic(
        DiagnosticCode::ParamTypeMismatch,
        r#"show("plain") string.format("count %d", 5)"#
    ));
    assert!(!ws.has_no_diagnostic(
        DiagnosticCode::InvalidFormatString,
        r#"string.format("%d", false)"#
    ));
}

#[test]
fn format_marker_survives_generic_aliases_but_not_unrelated_parameters() {
    let source = r#"
        ---@alias Maybe<T> T?
        ---@alias Choose<A,B> A
        ---@param fmt Maybe<FormatString>
        local function report(fmt, ...) end
        ---@param fmt Choose<string,FormatString>
        local function plain(fmt, ...) end
        ---@param fmt Choose<Maybe<FormatString>,string>
        local function nested(fmt, ...) end
        report("%d", 1)
        plain("%d", 2)
        nested("%d", 3)
    "#;
    assert_eq!(bindings(source), [Some(1), None, Some(1)]);
}

#[test]
fn format_field_assignment_retains_docs_until_replaced() {
    let source = r#"
        local log = {}
        ---@param fmt FormatString
        ---@param ... any
        log.write = function(fmt, ...) end
        log.write("%d", 1)
        local saved = log.write
        log.write = function(fmt, ...) end
        log.write("%d", 2)
        saved("%d", 3)
    "#;
    assert_eq!(bindings(source), [Some(1), None, Some(1)]);
}

#[test]
fn format_calls_follow_named_function_writes_at_the_call_site() {
    let source = r#"
        local log = {}
        function log.write(fmt, ...) end
        log.write("%d", 0)
        ---@param fmt FormatString
        ---@param ... any
        function log.write(fmt, ...) end
        local function reset()
            function log.write(fmt, ...) end
            log.write("%d", 0)
        end
        log.write("%d", 1)
        local saved = log.write
        function log.write(fmt, ...) end
        log.write("%d", 2)
        saved("%d", 3)
    "#;
    assert_eq!(bindings(source), [None, None, Some(1), None, Some(1)]);
}

#[test]
fn format_calls_do_not_reuse_docs_from_replaced_tables() {
    let source = r#"
        local log = {}
        ---@param fmt FormatString
        ---@param ... any
        log.write = function(fmt, ...) end
        local saved = log.write
        log = { write = print }
        log.write("%d", 2)
        saved("%d", 3)
        string = { format = print }
        string.format("%d", false)
        local value = ("%d"):format(4)
    "#;
    assert_eq!(bindings(source), [None, Some(1), None, Some(1)]);
}

#[test]
fn format_calls_use_members_added_to_a_new_receiver() {
    let source = r#"
        local log
        log = {}
        ---@param fmt FormatString
        ---@param ... any
        function log.write(fmt, ...) end
        log.write("%d", 1)
        local old = log
        log = {}
        log.write("%d", 2)
        ---@param fmt FormatString
        ---@param ... any
        log.write = function(fmt, ...) end
        log.write("%d", 3)
        old.write("%d", 4)
    "#;
    assert_eq!(bindings(source), [Some(1), None, Some(1), Some(1)]);
}
