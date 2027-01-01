#[cfg(test)]
mod test {
    use crate::check;
    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn test_vararg_unknown_and_boolean_conditions_are_not_constant() {
        let diagnostics = check::test::check_source(
            r#"
            local function unknown(...)
                if ... then print('present') end
                assert(...)
            end
            ---@param ... boolean
            local function boolean(...)
                if ... then print('true') end
                assert(...)
            end
            unknown(false)
            boolean(false)
        "#,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    }

    #[test]
    fn test_vararg_false_conditions_still_report_impossible_branches() {
        let diagnostics = check::test::check_source(
            r#"
            ---@param ... false
            local function always_false(...)
                if ... then print('unreachable') end
                assert(...)
            end
            always_false(false)
        "#,
        );
        let messages: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.code, d.message.as_str()))
            .collect();
        assert_eq!(
            messages,
            vec![
                (
                    DiagnosticCode::UnnecessaryAssert,
                    "Impossible assert: this expression is always falsy; prefer `error()`"
                ),
                (
                    DiagnosticCode::UnnecessaryIf,
                    "Impossible `if` statement: this condition is always falsy"
                ),
            ]
        );
    }

    #[test]
    fn test_issue_392() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf,
        r#"
        local a = false ---@type boolean|nil
        if a == nil or a then -- Unnecessary `if` statement: this condition is always truthy [unnecessary-if]
            print('a is not false')
        end
        "#
        ));
    }

    #[test]
    fn test_issue_396() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(DiagnosticCode::UnnecessaryIf,
        r#"
        local a = false ---@type 'a'|'b'
        if a ~= 'a' then -- Unnecessary `if` statement: this condition is always truthy [unnecessary-if]
        end
        "#
        ));
    }

    /// A `table<K, V>` read has the type `V`, but nothing says the table has an entry for the key: the
    /// condition is no proof of itself, read directly or through a local.
    #[test]
    fn test_index_signature_read_may_find_no_entry() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let source = |body: &str| {
            format!(
                "---@class EntryBox\n---@field n integer\n---@field named EntryBox\n---@field [string] EntryBox\n\n\
                 ---@param t table<integer, EntryBox>\n---@param s table<string, EntryBox>\n\
                 ---@param o {{ [integer]: EntryBox }}\n---@param c EntryBox\n\
                 ---@param deep table<string, table<integer, EntryBox>>\n\
                 ---@param k integer\n---@param q integer\n---@param b boolean\n\
                 local function f(t, s, o, c, deep, k, q, b)\n{body}\nend\nreturn f"
            )
        };
        let code_of = |body: &str| {
            if body.contains("assert(") {
                DiagnosticCode::UnnecessaryAssert
            } else {
                DiagnosticCode::UnnecessaryIf
            }
        };
        let mut wrong = Vec::new();
        for body in [
            "if t[k] then print(1) end",
            "assert(t[k])",
            "if (t[k]) then print(1) end",
            "if t[1] then print(1) end",
            "if s.x then print(1) end",
            "if o[k] then print(1) end",
            "if c.other then print(1) end",
            "if deep.x[k] then print(1) end",
            "if t[k] and s.x then print(1) end",
            "if t[k] or s.x then print(1) end",
            "local v = t[k]\nif v then print(1) end",
            "local v = t[k]\nassert(v)",
            "local v = t[k]\nt[k] = nil\nif v then print(1) end",
            "local v = t[k]\nlocal w = v\nif w then print(1) end",
            "local v = t[k] or s.x\nif v then print(1) end",
            "local v = c\nv = t[k]\nif v then print(1) end",
            "local v = c\nfor i = 1, 3 do\n  v = t[i]\n  if v then print(1) end\nend",
            "local v = t[k]\nlocal function g()\n  if v then print(1) end\nend\ng()",
            // Coarse: an entry read among a local's writes counts for all its reads, so this true one goes too.
            "local v = t[k]\nv = c\nif v then print(1) end",
            // A cast anywhere in the file makes the trace walk past the write, back to the declaration.
            "local z = c\n---@cast z EntryBox\nlocal v = c\nv = t[k]\nif v then print(z) end",
            // A guard on another key, before a write, or on one branch only proves nothing.
            "if t[q] then\n  if t[k] then print(1) end\nend",
            "if not t[k] then return end\nt[k] = nil\nif t[k] then print(1) end",
            "local v = t[k]\nif not v then return end\nv = t[q]\nif v then print(1) end",
            "local v = t[k]\nif b then\n  if not v then return end\nend\nif v then print(1) end",
        ] {
            if !ws.has_no_diagnostic(code_of(body), &source(body)) {
                wrong.push(format!("reported:\n{body}"));
            }
        }
        // Still redundant: a guard or a write on every path, a fallback, a cast, a declared type, a named field.
        for body in [
            "if not t[k] then return end\nif t[k] then print(1) end",
            "t[k] = c\nif t[k] then print(1) end",
            "if not t[k] then t[k] = c end\nif t[k] then print(1) end",
            "local v = t[k]\nif not v then return end\nif v then print(1) end",
            "local v = t[k]\nif v == nil then return end\nassert(v)",
            "local v = t[k] or c\nif v then print(1) end",
            "if t[k] or c then print(1) end",
            "local v = t[k] --[[@as EntryBox]]\nif v then print(1) end",
            "local v = t[k] ---@type EntryBox\nif v then print(1) end",
            "if c.named then print(1) end",
            "assert(c.named)",
            "for i = 1, #t do\n  if t[i] then print(1) end\nend",
            "for _, v in pairs(t) do\n  if v then print(1) end\nend",
        ] {
            if ws.has_no_diagnostic(code_of(body), &source(body)) {
                wrong.push(format!("missing:\n{body}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n---\n"));
    }
}
