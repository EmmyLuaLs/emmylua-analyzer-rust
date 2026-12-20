use std::collections::HashMap;

use emmylua_parser::{LuaFeaturesSet, LuaLanguageLevel, LuaParser, ParserConfig};

fn config(enable_doc: bool) -> ParserConfig<'static> {
    ParserConfig::new(
        LuaLanguageLevel::Lua55,
        None,
        HashMap::new(),
        LuaFeaturesSet::default(),
        enable_doc,
    )
}

fn assert_rejected_losslessly(name: &str, text: &str, enable_doc: bool) {
    let tree = LuaParser::parse(text, config(enable_doc));
    assert!(
        !tree.get_errors().is_empty(),
        "{name}: deep input should expose its parse error"
    );
    assert_eq!(
        tree.get_red_root().text().to_string(),
        text,
        "{name}: deep input must still round-trip losslessly"
    );
    drop(tree);
}

#[test]
fn deep_nesting_is_rejected_on_a_two_mib_stack() {
    std::thread::Builder::new()
        .name("emmylua-deep-parse".into())
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            // Parentheses: recursive grammar entry, guarded before the stack
            // can overflow.
            let parens = format!("local x = {}1{}", "(".repeat(20_000), ")".repeat(20_000));
            assert_rejected_losslessly("parens", &parens, true);

            // Right-associative concatenation: one recursive descent per link.
            let concat = format!("local x = {}", vec!["a"; 100_000].join(" .. "));
            assert_rejected_losslessly("concat", &concat, true);

            // Deep unary chains recurse through the same expression budget.
            let unary = format!("local x = {}1", "not ".repeat(20_000));
            assert_rejected_losslessly("unary", &unary, true);

            // Nested table constructors recurse through expression parsing.
            let tables = format!("local x = {}1{}", "{".repeat(20_000), "}".repeat(20_000));
            assert_rejected_losslessly("tables", &tables, true);

            // Nested blocks have their own guarded recursive entry.
            let blocks = format!("{}print(1){}", "do ".repeat(20_000), " end".repeat(20_000));
            assert_rejected_losslessly("blocks", &blocks, true);

            // EmmyLua doc types are parsed by a second recursive-descent parser
            // that shares the same thread-independent budget.
            let doc_parens = format!(
                "---@type {}integer{}\nlocal x",
                "(".repeat(20_000),
                ")".repeat(20_000)
            );
            assert_rejected_losslessly("doc_parens", &doc_parens, true);

            let doc_objects = format!(
                "---@type {}integer{}\nlocal x",
                "{x: ".repeat(20_000),
                "}".repeat(20_000)
            );
            assert_rejected_losslessly("doc_objects", &doc_objects, true);
        })
        .expect("spawn deep parse thread")
        .join()
        .expect("deep parse thread panicked");
}

#[test]
fn moderately_nested_input_still_parses_without_errors() {
    // Well inside the fixed budget: normal code must be unaffected.
    let parens = format!("local x = {}1{}", "(".repeat(24), ")".repeat(24));
    let tree = LuaParser::parse(&parens, config(true));
    assert!(
        tree.get_errors().is_empty(),
        "unexpected errors: {:?}",
        tree.get_errors()
    );

    let concat = format!("local x = {}", vec!["a"; 64].join(" .. "));
    let tree = LuaParser::parse(&concat, config(true));
    assert!(
        tree.get_errors().is_empty(),
        "unexpected errors: {:?}",
        tree.get_errors()
    );

    // Right-associative chains are parsed iteratively, so chains longer than
    // the recursion budget still parse normally (the tree-depth budget is
    // much larger than the recursion budget).
    let concat = format!("local x = {}", vec!["'a'"; 512].join(" .. "));
    let tree = LuaParser::parse(&concat, config(true));
    assert!(
        tree.get_errors().is_empty(),
        "unexpected errors: {:?}",
        tree.get_errors()
    );

    let tables = format!("local x = {}1{}", "{".repeat(24), "}".repeat(24));
    let tree = LuaParser::parse(&tables, config(true));
    assert!(
        tree.get_errors().is_empty(),
        "unexpected errors: {:?}",
        tree.get_errors()
    );

    let doc = format!(
        "---@type {}integer{}\nlocal x",
        "(".repeat(24),
        ")".repeat(24)
    );
    let tree = LuaParser::parse(&doc, config(true));
    assert!(
        tree.get_errors().is_empty(),
        "unexpected errors: {:?}",
        tree.get_errors()
    );
}
