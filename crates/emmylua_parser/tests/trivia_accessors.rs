use std::collections::HashMap;

use emmylua_parser::{
    LuaAst, LuaAstNode, LuaAstToken, LuaFeaturesSet, LuaIndexExpr, LuaIndexKey, LuaLanguageLevel,
    LuaParser, LuaTableField, LuaTokenKind, ParserConfig, PathTrait,
};

fn parse(text: &str, enable_doc: bool) -> emmylua_parser::LuaSyntaxTree {
    let config = ParserConfig::new(
        LuaLanguageLevel::Lua55,
        None,
        HashMap::new(),
        LuaFeaturesSet::default(),
        enable_doc,
    );
    LuaParser::parse(text, config)
}

fn first_index(tree: &emmylua_parser::LuaSyntaxTree) -> LuaIndexExpr {
    tree.get_chunk_node()
        .descendants::<LuaIndexExpr>()
        .next()
        .expect("expected a LuaIndexExpr")
}

fn first_table_field(tree: &emmylua_parser::LuaSyntaxTree) -> LuaTableField {
    tree.get_chunk_node()
        .descendants::<LuaTableField>()
        .next()
        .expect("expected a LuaTableField")
}

fn assert_expr_key(key: Option<LuaIndexKey>, expected: &str) {
    match key.expect("expected an index key") {
        LuaIndexKey::Expr(expr) => assert_eq!(expr.syntax().text().to_string(), expected),
        other => panic!("expected an expression key, got {other:?}"),
    }
}

fn assert_name_key(key: Option<LuaIndexKey>, expected: &str) {
    match key.expect("expected an index key") {
        LuaIndexKey::Name(name) => assert_eq!(name.get_name_text(), expected),
        other => panic!("expected a name key, got {other:?}"),
    }
}

#[test]
fn bracket_keys_skip_comment_nodes_and_comment_tokens() {
    for enable_doc in [true, false] {
        let text = "local x = t[--[[c]]foo]";
        let tree = parse(text, enable_doc);
        assert!(
            tree.get_errors().is_empty(),
            "unexpected errors: {:?}",
            tree.get_errors()
        );
        assert_expr_key(first_index(&tree).get_index_key(), "foo");
        assert_eq!(
            first_index(&tree).get_access_path().as_deref(),
            Some("t.[foo]")
        );

        let text = "local t = { [--[[c]]foo] = 1 }";
        let tree = parse(text, enable_doc);
        assert!(
            tree.get_errors().is_empty(),
            "unexpected errors: {:?}",
            tree.get_errors()
        );
        assert_expr_key(first_table_field(&tree).get_field_key(), "foo");
    }
}

#[test]
fn bracket_keys_skip_whitespace_and_newlines() {
    for text in [
        "local t = { [ foo ] = 1 }",
        "local t = { [\n foo \n] = 1 }",
        "local t = { [--[[c]] foo] = 1 }",
    ] {
        for enable_doc in [true, false] {
            let tree = parse(text, enable_doc);
            assert!(
                tree.get_errors().is_empty(),
                "unexpected errors for {text:?}: {:?}",
                tree.get_errors()
            );
            assert_expr_key(first_table_field(&tree).get_field_key(), "foo");
        }
    }

    for text in [
        "local x = t[ foo ]",
        "local x = t[\nfoo\n]",
        "local x = t [--[[c]] foo ]",
        "local x = t\n--[[c]]\n[foo]",
    ] {
        for enable_doc in [true, false] {
            let tree = parse(text, enable_doc);
            assert!(
                tree.get_errors().is_empty(),
                "unexpected errors for {text:?}: {:?}",
                tree.get_errors()
            );
            assert_expr_key(first_index(&tree).get_index_key(), "foo");
        }
    }
}

#[test]
fn bracket_literal_keys_still_resolve() {
    for enable_doc in [true, false] {
        let tree = parse("local x = t[--[[c]]\"k\"]", enable_doc);
        assert!(tree.get_errors().is_empty());
        match first_index(&tree).get_index_key().unwrap() {
            LuaIndexKey::String(token) => assert_eq!(token.get_value(), "k"),
            other => panic!("expected string key, got {other:?}"),
        }

        let tree = parse("local x = t[--[[c]]42]", enable_doc);
        assert!(tree.get_errors().is_empty());
        match first_index(&tree).get_index_key().unwrap() {
            LuaIndexKey::Integer(token) => {
                assert_eq!(token.get_number_value().as_integer(), Some(42))
            }
            other => panic!("expected integer key, got {other:?}"),
        }
    }
}

#[test]
fn named_index_skips_trivia_and_returns_a_name_token() {
    for text in [
        "local x = t.x",
        "local x = t . x",
        "local x = t\n.x",
        "local x = t\n--[[c]]\n.x",
        "local x = t --[[c]] . x",
        "local x = t --[[c]]\n.x",
    ] {
        for enable_doc in [true, false] {
            let tree = parse(text, enable_doc);
            assert!(
                tree.get_errors().is_empty(),
                "unexpected errors for {text:?}: {:?}",
                tree.get_errors()
            );
            let index = first_index(&tree);
            assert_name_key(index.get_index_key(), "x");
            let name = index
                .get_index_name_token()
                .unwrap_or_else(|| panic!("expected name token for {text:?}"));
            assert_eq!(name.get_name_text(), "x");
            assert_eq!(name.get_token_kind(), LuaTokenKind::TkName);
        }
    }
}

#[test]
fn colon_index_and_safe_navigation_skip_trivia() {
    for text in [
        "local x = t:foo()",
        "local x = t : foo()",
        "local x = t\n--[[c]]\n:foo()",
    ] {
        for enable_doc in [true, false] {
            let tree = parse(text, enable_doc);
            assert!(
                tree.get_errors().is_empty(),
                "unexpected errors for {text:?}: {:?}",
                tree.get_errors()
            );
            let index = first_index(&tree);
            assert_name_key(index.get_index_key(), "foo");
            let name = index.get_index_name_token().expect("expected name token");
            assert_eq!(name.get_name_text(), "foo");
            assert_eq!(name.get_token_kind(), LuaTokenKind::TkName);
        }
    }

    for text in [
        "local x = a?.b",
        "local x = a?. b",
        "local x = a?.\n--[[c]]\nb",
    ] {
        for enable_doc in [true, false] {
            let config = ParserConfig::new(
                LuaLanguageLevel::LuaJIT,
                None,
                HashMap::new(),
                LuaFeaturesSet::features_luajit(),
                enable_doc,
            );
            let tree = LuaParser::parse(text, config);
            assert!(
                tree.get_errors().is_empty(),
                "unexpected errors for {text:?}: {:?}",
                tree.get_errors()
            );
            let index = first_index(&tree);
            assert_name_key(index.get_index_key(), "b");
            let name = index.get_index_name_token().expect("expected name token");
            assert_eq!(name.get_name_text(), "b");
            assert_eq!(name.get_token_kind(), LuaTokenKind::TkName);
        }
    }
}

#[test]
fn table_field_name_key_skips_leading_comments() {
    for text in [
        "local t = { x = 1 }",
        "local t = { --[[c]] x = 1 }",
        "local t = {\n--[[c]]\nx = 1 }",
    ] {
        for enable_doc in [true, false] {
            let tree = parse(text, enable_doc);
            assert!(tree.get_errors().is_empty());
            assert_name_key(first_table_field(&tree).get_field_key(), "x");
        }
    }
}

fn xorshift(state: &mut u64) -> u64 {
    let mut value = *state;
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    *state = value;
    value
}

#[test]
fn random_token_soup_accessors_never_panic() {
    const TOKENS: &[&str] = &[
        "local",
        "x",
        "t",
        "foo",
        "=",
        "[",
        "]",
        ".",
        ":",
        "(",
        ")",
        "{",
        "}",
        ",",
        ";",
        "\n",
        "\r\n",
        " ",
        "  ",
        "\t",
        "--[[c]]",
        "--[[\n]]",
        "--",
        "-- c\n",
        "\"s\"",
        "'q'",
        "1",
        "0x10",
        "+",
        "-",
        "*",
        "/",
        "?",
        "?.",
        "??",
        "function",
        "return",
        "end",
        "if",
        "then",
        "else",
        "elseif",
        "for",
        "in",
        "do",
        "while",
        "repeat",
        "until",
        "~",
        "~=",
        "<",
        ">",
        "::",
        "goto",
        "\\",
        "\"",
        "'",
        "\0",
        "用",
        "---@type",
        "---@class",
        "---@param",
        "...",
        "#",
        "@",
        "$",
        "`",
        "|",
        "&",
        "and",
        "or",
        "not",
        "nil",
        "true",
        "false",
        "--[=[\n]=]",
        "[[long]]",
    ];

    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    for case in 0..1_500 {
        let len = (xorshift(&mut state) % 64) as usize;
        let mut text = String::new();
        for _ in 0..len {
            let token = TOKENS[(xorshift(&mut state) as usize) % TOKENS.len()];
            text.push_str(token);
            if xorshift(&mut state).is_multiple_of(6) {
                text.push(' ');
            }
        }
        for enable_doc in [true, false] {
            let tree = parse(&text, enable_doc);
            let root = tree.get_red_root();
            assert_eq!(
                root.text().to_string(),
                text,
                "roundtrip failed for case {case}: {text:?}"
            );
            let mut cursor = 0usize;
            for token in root
                .descendants_with_tokens()
                .filter_map(|e| e.into_token())
            {
                assert_eq!(
                    usize::from(token.text_range().start()),
                    cursor,
                    "token coverage gap/overlap in case {case}: {text:?}"
                );
                cursor += token.text().len();
            }
            assert_eq!(cursor, text.len(), "token coverage mismatch in case {case}");
            for node in tree.get_chunk_node().descendants::<LuaAst>() {
                match node {
                    LuaAst::LuaIndexExpr(expr) => {
                        let _ = expr.get_index_token();
                        let _ = expr.get_index_key();
                        let _ = expr.get_index_name_token();
                        let _ = expr.get_access_path();
                        let _ = expr.get_member_path();
                    }
                    LuaAst::LuaTableField(field) => {
                        let _ = field.get_field_key();
                        let _ = field.get_value_expr();
                    }
                    _ => {}
                }
            }
        }
    }
}
