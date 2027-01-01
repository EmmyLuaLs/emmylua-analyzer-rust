#[cfg(test)]
mod tests {
    use crate::handlers::document_symbol::document_symbol;
    use crate::handlers::test_lib::ProviderVirtualWorkspace;
    use googletest::prelude::*;
    use lsp_types::{DocumentSymbol, DocumentSymbolResponse, Position, Range};

    fn find_symbol<'a>(symbols: &'a [DocumentSymbol], name: &str) -> Option<&'a DocumentSymbol> {
        for symbol in symbols {
            if symbol.name == name {
                return Some(symbol);
            }
            if let Some(children) = &symbol.children {
                if let Some(found) = find_symbol(children, name) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn child_names(symbol: &DocumentSymbol) -> Vec<&str> {
        symbol
            .children
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|child| child.name.as_str())
            .collect()
    }

    fn pos_le(left: Position, right: Position) -> bool {
        (left.line, left.character) <= (right.line, right.character)
    }

    fn range_contains(outer: Range, inner: Range) -> bool {
        pos_le(outer.start, inner.start) && pos_le(inner.end, outer.end)
    }

    fn assert_valid_ranges(symbols: &[DocumentSymbol]) {
        for symbol in symbols {
            assert!(
                range_contains(symbol.range, symbol.selection_range),
                "selection range of {} is outside its range",
                symbol.name
            );
            if let Some(children) = &symbol.children {
                for child in children {
                    assert!(
                        range_contains(symbol.range, child.range),
                        "child {} is outside parent {}",
                        child.name,
                        symbol.name
                    );
                }
                assert_valid_ranges(children);
            }
        }
    }

    #[gtest]
    fn document_symbols_are_nested_under_functions_and_tables() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let file_id = ws.def(
            r#"
                local Module = {
                    value = 1,
                    run = function(self, x)
                        local total = 0
                        local function helper(y)
                            return x + y
                        end
                        if total > 0 then
                            local in_branch = helper(total)
                            total = total + in_branch
                        end
                        for i = 1, 10 do
                            total = total + i
                        end
                        return total
                    end,
                }
                local first, second = 1, { nested = true }
                return Module
            "#,
        );
        let Some(DocumentSymbolResponse::Nested(symbols)) = document_symbol(&ws.analysis, file_id)
        else {
            panic!("expected nested document symbols");
        };
        assert_valid_ranges(&symbols);

        let module = find_symbol(&symbols, "Module").expect("Module symbol");
        let module_children = child_names(module);
        assert!(module_children.contains(&"value"));
        assert!(module_children.contains(&"run"));

        let run = find_symbol(&symbols, "run").expect("run member");
        verify_that!(run.kind, eq(lsp_types::SymbolKind::FUNCTION))?;
        let run_children = child_names(run);
        for expected in ["self", "x", "total", "helper", "if", "for"] {
            assert!(
                run_children.contains(&expected),
                "missing {expected} in {run_children:?}"
            );
        }

        let helper = find_symbol(&symbols, "helper").expect("nested helper");
        assert!(child_names(helper).contains(&"y"));

        let if_symbol = find_symbol(&symbols, "if").expect("if container");
        assert!(child_names(if_symbol).contains(&"in_branch"));

        let for_symbol = find_symbol(&symbols, "for").expect("for container");
        assert!(child_names(for_symbol).contains(&"i"));

        let second = find_symbol(&symbols, "second").expect("second local");
        assert!(child_names(second).contains(&"nested"));
        assert!(find_symbol(&symbols, "first").is_some());
        Ok(())
    }

    #[gtest]
    fn document_symbols_nest_local_functions_and_closures() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let file_id = ws.def(
            r#"
                local function outer(a)
                    local b = a
                    local function inner(c)
                        return c
                    end
                    return inner(b)
                end
                local assigned = function(d)
                    local e = d
                    return e
                end
            "#,
        );
        let Some(DocumentSymbolResponse::Nested(symbols)) = document_symbol(&ws.analysis, file_id)
        else {
            panic!("expected nested document symbols");
        };
        assert_valid_ranges(&symbols);

        let outer = find_symbol(&symbols, "outer").expect("outer function");
        verify_that!(outer.kind, eq(lsp_types::SymbolKind::FUNCTION))?;
        let outer_children = child_names(outer);
        for expected in ["a", "b", "inner"] {
            assert!(
                outer_children.contains(&expected),
                "missing {expected} in {outer_children:?}"
            );
        }
        let inner = find_symbol(&symbols, "inner").expect("inner function");
        assert!(child_names(inner).contains(&"c"));

        let assigned = find_symbol(&symbols, "assigned").expect("assigned closure");
        let assigned_children = child_names(assigned);
        assert!(
            assigned_children.contains(&"closure"),
            "{assigned_children:?}"
        );
        let closure = find_symbol(&symbols, "closure").expect("closure symbol");
        let closure_children = child_names(closure);
        assert!(closure_children.contains(&"d"), "{closure_children:?}");
        assert!(closure_children.contains(&"e"), "{closure_children:?}");
        Ok(())
    }
}
