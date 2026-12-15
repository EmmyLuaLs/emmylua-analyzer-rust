## EmmyLua-Parser

EmmyLua-Parser is a parser for Lua5.1, Lua5.2, Lua5.3, Lua5.4, and LuaJIT and also supports EmmyLua/LuaCats annotations. Its purpose is to generate AST and CST from the parsed code for further analysis.

### Internationalization (i18n) Support

This crate supports multiple languages, defaulting to English (en-US). Users can optionally initialize i18n to set a different language.

### Features

- Lossless syntax tree generation
- Easy-to-use API based on the `rowan` library
- Support for Lua5.1, Lua5.2, Lua5.3, Lua5.4, Lua5.5 and LuaJIT
- Support for EmmyLua/LuaCats annotations
- Ability to parse code with syntax errors

### Usage

```rust
let code = r#"
    local a = 1
    local b = 2
    print(a + b)
"#;
let tree = LuaParser::parse(code, ParserConfig::default());

let chunk = tree.get_chunk_node();
for node in chunk.descendants::<LuaAst>() {
    println!("{:?}", node);
}
```

### Parsing without a syntax tree

Use `LuaParser::parse_events` to visit nodes and tokens without allocating a Rowan tree.
The parser resolves parent relationships and comment placement before calling the
visitor. Token ranges are byte offsets into the input, including whitespace and
comments. The function returns the same diagnostics as `LuaParser::parse`.

```rust
use emmylua_parser::{LuaParseEvent, LuaParser, LuaTokenKind, ParserConfig};

let code = "local name = 42";
let errors = LuaParser::parse_events(code, ParserConfig::default(), |event| {
    if let LuaParseEvent::Token(LuaTokenKind::TkName, range) = event {
        println!("{}", &code[range.start_offset..range.end_offset()]);
    }
});
assert!(errors.is_empty());
```
