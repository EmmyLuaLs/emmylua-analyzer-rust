use emmylua_parser::{
    LuaLanguageLevel, LuaParseErrorKind, LuaParseEvent, LuaParser, LuaSyntaxKind, LuaTokenKind,
    ParserConfig,
};
use rowan::{NodeOrToken, TextRange, WalkEvent};

#[test]
fn events_match_tree_traversal_and_cover_the_source() {
    for source in [
        "",
        " \r\n\t",
        "return a.b(c)[1] + x * y -- trailing\n",
        "---@alias Choice\n---| '甲'\n---| '乙'\nlocal s = '🌙'\n",
        "local x {}\n---@param a number\n---@param b number\nlocal function f(a, b) end",
        "-",
    ] {
        let tree = LuaParser::parse(source, ParserConfig::default());
        let root = tree.get_red_root();
        let mut expected = root.preorder_with_tokens().filter_map(|step| match step {
            WalkEvent::Enter(NodeOrToken::Node(node)) => {
                Some(LuaParseEvent::StartNode(node.kind().into()))
            }
            WalkEvent::Enter(NodeOrToken::Token(token)) => Some(LuaParseEvent::Token(
                token.kind().into(),
                token.text_range().into(),
            )),
            WalkEvent::Leave(NodeOrToken::Node(_)) => Some(LuaParseEvent::FinishNode),
            WalkEvent::Leave(NodeOrToken::Token(_)) => None,
        });

        let mut offset = 0;
        let errors = LuaParser::parse_events(source, ParserConfig::default(), |event| {
            assert_eq!(expected.next(), Some(event));
            if let LuaParseEvent::Token(_, range) = event {
                assert_eq!(range.start_offset, offset);
                offset = range.end_offset();
                assert!(source.is_char_boundary(offset));
            }
        });
        assert_eq!(expected.next(), None);
        assert_eq!(offset, source.len());
        assert_eq!(errors, tree.get_errors());
    }
}

#[test]
fn calls_wrap_their_callee_and_leave_trivia_in_the_block() {
    let source = "do  -- hello\n f.x() -- first\n\n-- second\n end";
    let mut stack = Vec::new();
    let mut offset = 0;
    let mut spans = Vec::new();
    let errors = LuaParser::parse_events(source, ParserConfig::default(), |event| match event {
        LuaParseEvent::StartNode(kind) => stack.push((kind, offset)),
        LuaParseEvent::Token(_, range) => offset = range.end_offset(),
        LuaParseEvent::FinishNode => {
            let (kind, start) = stack.pop().unwrap();
            if matches!(
                kind,
                LuaSyntaxKind::IndexExpr | LuaSyntaxKind::CallExpr | LuaSyntaxKind::Block
            ) {
                spans.push((kind, &source[start..offset]));
            }
        }
    });
    assert!(errors.is_empty());
    assert!(stack.is_empty());
    assert_eq!(
        spans,
        [
            (LuaSyntaxKind::IndexExpr, "f.x"),
            (LuaSyntaxKind::CallExpr, "f.x()"),
            (
                LuaSyntaxKind::Block,
                "  -- hello\n f.x() -- first\n\n-- second\n "
            ),
            (LuaSyntaxKind::Block, source),
        ]
    );
}

#[test]
fn embedded_nul_is_lossless_and_parsing_continues() {
    for source in ["local s = \"a\0b\"", "local x = 1\0local y = 2"] {
        let tree = LuaParser::parse(source, ParserConfig::default());
        let root = tree.get_red_root();

        assert_eq!(root.to_string(), source, "tree is not lossless");
        assert_eq!(
            root.text_range(),
            TextRange::new(0.into(), (source.len() as u32).into()),
            "root range does not cover the source"
        );

        let mut offset = 0;
        LuaParser::parse_events(source, ParserConfig::default(), |event| {
            if let LuaParseEvent::Token(_, range) = event {
                assert_eq!(range.start_offset, offset);
                offset = range.end_offset();
            }
        });
        assert_eq!(offset, source.len());
    }

    // NUL inside a string is part of the string token.
    let source = "local s = \"a\0b\"";
    let tree = LuaParser::parse(source, ParserConfig::default());
    assert!(
        tree.get_red_root()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .any(|token| {
                LuaTokenKind::from(token.kind()) == LuaTokenKind::TkString
                    && token.text() == "\"a\0b\""
            })
    );

    // NUL outside a string becomes an unknown token, and parsing continues after it.
    let source = "local x = 1\0local y = 2";
    let tree = LuaParser::parse(source, ParserConfig::default());
    let tokens: Vec<_> = tree
        .get_red_root()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .collect();

    assert!(tokens.iter().any(|token| {
        LuaTokenKind::from(token.kind()) == LuaTokenKind::TkUnknown && token.text() == "\0"
    }));
    assert!(tokens.iter().any(|token| token.text() == "y"));
}

#[test]
fn events_respect_documentation_settings_and_report_parse_errors() {
    let source = "---@param\nlocal x =\n";
    for docs in [true, false] {
        let mut config = ParserConfig::with_level(LuaLanguageLevel::Lua51);
        config.enable_emmylua_doc = docs;
        let mut saw_comment = false;
        let errors = LuaParser::parse_events(source, config, |event| {
            if event == LuaParseEvent::StartNode(LuaSyntaxKind::Comment) {
                saw_comment = true;
            }
        });
        assert_eq!(saw_comment, docs);
        assert_eq!(
            errors.iter().any(|e| e.kind == LuaParseErrorKind::DocError),
            docs
        );
        assert!(
            errors
                .iter()
                .any(|e| e.kind == LuaParseErrorKind::SyntaxError)
        );
    }
}
