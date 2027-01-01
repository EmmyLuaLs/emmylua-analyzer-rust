//! Tests for the param_type_check / return_type_mismatch checkers.

use crate::DiagnosticCode;

use super::{check_last_file, check_source, count_by_code};

/// Argument type mismatch: f expects string, got 1.
#[test]
fn test_param_type_mismatch_basic() {
    let diagnostics = check_source("---@param s string\nlocal function f(s) end\nf(1)");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
        1
    );
}

/// Argument types match: not reported.
#[test]
fn test_param_type_match_ok() {
    let diagnostics = check_source(
        "---@param s string\nlocal function f(s) end\nf('x')\nlocal n = 1\n---@param x number\nlocal function g(x) end\ng(n)",
    );
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
        0
    );
}

/// Named type parameter: passing number where Ref(C) is expected is reported (empty table {} matches any table type, so not reported).
#[test]
fn test_param_type_mismatch_named() {
    let diagnostics =
        check_source("---@class C\nlocal C = {}\n---@param c C\nlocal function f(c) end\nf(1)");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
        1
    );
}

/// Undocumented function: skipped (nothing to check).
#[test]
fn test_param_type_no_doc_skipped() {
    let diagnostics = check_source("local function f(s) end\nf(1)");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
        0
    );
}

/// Actual return type does not match the `---@return` annotation.
#[test]
fn test_return_type_mismatch_basic() {
    let diagnostics = check_source("---@return string\nlocal function f()\n    return 1\nend");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ReturnTypeMismatch),
        1
    );
}

/// Return types match: not reported.
#[test]
fn test_return_type_match_ok() {
    let diagnostics = check_source("---@return string\nlocal function f()\n    return 'x'\nend");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ReturnTypeMismatch),
        0
    );
}

/// No `@return` annotation: skipped.
#[test]
fn test_return_type_no_doc_skipped() {
    let diagnostics = check_source("local function f()\n    return 1\nend");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ReturnTypeMismatch),
        0
    );
}

/// `---@type number` annotation does not match the initializer.
#[test]
fn test_assign_type_mismatch_doc_type() {
    let diagnostics = check_source("---@type number\nlocal x = 's'");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
        1
    );
}

/// Annotation matches: not reported.
#[test]
fn test_assign_type_doc_type_ok() {
    let diagnostics = check_source("---@type number\nlocal x = 1");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
        0
    );
}

/// Reassignment does not match the declared type.
#[test]
fn test_assign_type_mismatch_reassign() {
    let diagnostics = check_source("local x = 1\nx = 's'");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
        1
    );
}

/// Reassignment matches: not reported.
#[test]
fn test_assign_type_reassign_ok() {
    let diagnostics = check_source("local x = 1\nx = 2");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
        0
    );
}

/// Undocumented local declaration initializer: nothing to compare, not reported.
#[test]
fn test_assign_type_no_doc_skipped() {
    let diagnostics = check_source("local x = 's'");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
        0
    );
}

// ──────────────────────────────────────────────
// generic_constraint_mismatch
// ──────────────────────────────────────────────

/// `---@generic T: string` + number argument → T violates the constraint.
#[test]
fn test_generic_constraint_mismatch_basic() {
    let diagnostics =
        check_source("---@generic T: string\n---@param x T\nlocal function f(x) end\nf(1)");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::GenericConstraintMismatch),
        1
    );
}

/// Argument satisfies the constraint: not reported.
#[test]
fn test_generic_constraint_match_ok() {
    let diagnostics =
        check_source("---@generic T: string\n---@param x T\nlocal function f(x) end\nf('s')");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::GenericConstraintMismatch),
        0
    );
}

/// Unconstrained generic: not reported.
#[test]
fn test_generic_no_constraint_skipped() {
    let diagnostics = check_source("---@generic T\n---@param x T\nlocal function f(x) end\nf(1)");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::GenericConstraintMismatch),
        0
    );
}

/// Named type constraint: `T: Base` with number passed.
#[test]
fn test_generic_constraint_named() {
    let diagnostics = check_source(
        "---@class Base\nlocal Base = {}\n---@generic T: Base\n---@param x T\nlocal function f(x) end\nf(1)",
    );
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::GenericConstraintMismatch),
        1
    );
}

// ──────────────────────────────────────────────
// Alias expansion.
// ──────────────────────────────────────────────

/// `---@alias Dir -1|1` + argument 1: literal union collapses to number, not reported.
#[test]
fn test_alias_param_accepts_member() {
    let diagnostics =
        check_source("---@alias Dir -1|1\n---@param d Dir\nlocal function foo(d) end\nfoo(1)");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
        0
    );
}

/// Alias target mismatch: Dir=number, string passed → reported.
#[test]
fn test_alias_param_rejects_mismatch() {
    let diagnostics =
        check_source("---@alias Dir number\n---@param d Dir\nlocal function foo(d) end\nfoo('s')");
    assert_eq!(
        count_by_code(&diagnostics, DiagnosticCode::ParamTypeMismatch),
        1
    );
}

/// Recursive alias (A = B, B = A): guard prevents cycles, no crash.
#[test]
fn test_alias_recursive_no_crash() {
    let diagnostics = check_source(
        "---@alias A B\n---@alias B A\n---@param a A\nlocal function foo(a) end\nfoo(1)",
    );
    // Recursive alias cannot be decided: just ensure no crash (diagnostic count is not important).
    let _ = diagnostics;
}

/// A `---@type` on a global member is the contract in every file: a write elsewhere is checked
/// against it, it does not become a new declaration.
#[test]
fn test_write_to_global_member_declared_in_another_file() {
    let declaring = "G = {}\nG.sub = {}\n\n---@type boolean\nG.flag = false\n\n\
                     ---@type boolean\nG.sub.flag = false\n\nU = {}\nU.loose = 1\n";
    for (write, expected) in [
        ("G.flag = 'yes'", 1),
        ("G.sub.flag = 'yes'", 1),
        ("G.flag = 'yes'\nG.flag = true", 1),
        ("G.flag = true", 0),
        ("G.flag = true\nG.flag = false", 0),
        ("G.sub.flag = true", 0),
        // No `---@type` anywhere: nothing to hold the write to.
        ("U.loose = 'a'", 0),
        // A local of the same shape is not the global.
        ("local G = {}\nG.flag = 'yes'", 0),
    ] {
        let diagnostics = check_last_file(&[declaring, write]);
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::AssignTypeMismatch),
            expected,
            "{write}"
        );
    }
}

/// Writing a function to a global member another file declares with a plain value
/// (`vim.o.operatorfunc`) is no second implementation; over a function it is.
#[test]
fn test_function_written_to_a_declared_global_member_is_not_a_duplicate() {
    let declaring = "G = {}\n\n---@type string|function\nG.callback = ''\n\n\
                     ---@type fun()\nG.run = function() end\n";
    for (write, expected) in [
        ("G.callback = function() end", 0),
        ("G.run = function() end", 1),
    ] {
        let diagnostics = check_last_file(&[declaring, write]);
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::DuplicateSetField),
            expected,
            "{write}"
        );
    }
}
