use emmylua_parser::{
    LuaAstNode, LuaAstPtr, LuaExpr, LuaKind, LuaParser, LuaSyntaxId, LuaSyntaxKind, LuaTokenKind,
    ParserConfig,
};

#[test]
fn ast_pointer_is_automatically_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<LuaAstPtr<LuaExpr>>();
    assert_send_sync::<LuaSyntaxId>();
    assert_send_sync::<LuaSyntaxKind>();
    assert_send_sync::<LuaTokenKind>();
    assert_send_sync::<LuaKind>();
}

#[test]
fn try_from_raw_never_constructs_an_invalid_kind() {
    let last_syntax_kind = LuaSyntaxKind::DocVersion as u16;
    let last_token_kind = LuaTokenKind::TkDocAttributeUse as u16;

    for raw in 0..=u16::MAX {
        let syntax = LuaSyntaxKind::try_from_raw(raw);
        assert_eq!(
            syntax.is_some(),
            raw <= last_syntax_kind,
            "syntax kind validity mismatch for {raw:#06x}"
        );
        if let Some(kind) = syntax {
            assert_eq!(kind as u16, raw);
        }
        assert_eq!(LuaSyntaxKind::try_from(raw).ok(), syntax);

        let token = LuaTokenKind::try_from_raw(raw);
        assert_eq!(
            token.is_some(),
            raw <= last_token_kind,
            "token kind validity mismatch for {raw:#06x}"
        );
        if let Some(kind) = token {
            assert_eq!(kind as u16, raw);
        }
        assert_eq!(LuaTokenKind::try_from(raw).ok(), token);

        let expected = if raw & 0x8000 != 0 {
            LuaSyntaxKind::try_from_raw(raw & 0x7FFF).map(LuaKind::Syntax)
        } else {
            LuaTokenKind::try_from_raw(raw).map(LuaKind::Token)
        };
        let kind = LuaKind::try_from_raw(raw);
        assert_eq!(kind, expected, "kind validity mismatch for {raw:#06x}");
        if let Some(kind) = kind {
            assert_eq!(kind.get_raw(), raw);
        }
        assert_eq!(LuaKind::try_from(raw).ok(), kind);
    }

    assert_eq!(LuaKind::try_from_raw(0x7FFF), None);
    assert_eq!(LuaKind::try_from_raw(0xFFFF), None);
    assert_eq!(LuaKind::try_from_raw(0x8000 + last_syntax_kind + 1), None);
    assert_eq!(LuaKind::try_from_raw(last_token_kind + 1), None);
}

#[test]
fn try_from_raw_accepts_the_last_variant_and_rejects_the_next_discriminant() {
    let last_syntax_kind = LuaSyntaxKind::DocVersion as u16;
    let last_token_kind = LuaTokenKind::TkDocAttributeUse as u16;

    assert_eq!(
        LuaSyntaxKind::try_from_raw(last_syntax_kind).map(|kind| kind as u16),
        Some(last_syntax_kind)
    );
    assert_eq!(LuaSyntaxKind::try_from_raw(last_syntax_kind + 1), None);
    assert_eq!(
        LuaTokenKind::try_from_raw(last_token_kind).map(|kind| kind as u16),
        Some(last_token_kind)
    );
    assert_eq!(LuaTokenKind::try_from_raw(last_token_kind + 1), None);
}

#[test]
fn syntax_id_deserialize_rejects_invalid_kind_and_range() {
    for encoded in [
        "\"ffff:0\"",
        "\"7fff:0\"",
        "\"1:200000001\"",
        "\"8000:100000000\"",
        "\"0:not-a-range\"",
        "\"not-a-kind:0\"",
        "\"0\"",
    ] {
        assert!(
            serde_json::from_str::<LuaSyntaxId>(encoded).is_err(),
            "expected {encoded} to be rejected"
        );
    }
}

#[test]
fn syntax_id_serde_roundtrip_for_valid_nodes_and_tokens() {
    let text = "local x = foo.bar[1]\nreturn x\n";
    let tree = LuaParser::parse(text, ParserConfig::default());
    let chunk = tree.get_chunk_node();
    let node_id = LuaSyntaxId::from_node(chunk.syntax());
    let json = serde_json::to_string(&node_id).unwrap();
    let decoded: LuaSyntaxId = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, node_id);
    assert_eq!(
        decoded.to_node(&tree).map(|n| n.text().to_string()),
        Some(text.to_string())
    );

    let token = chunk
        .syntax()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .next()
        .expect("the parsed chunk has a token");
    let token_id = LuaSyntaxId::from_token(&token);
    let json = serde_json::to_string(&token_id).unwrap();
    let decoded: LuaSyntaxId = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, token_id);
    assert_eq!(decoded.to_token(&tree).unwrap().text(), token.text());
}
