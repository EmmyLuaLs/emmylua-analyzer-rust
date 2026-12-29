use emmylua_code_analysis::FileId;
use lsp_types::{HoverContents, Position, Range};

use crate::handlers::{
    emmy_flags::{FlagInfo, flag_info},
    hover::hover,
    test_lib::ProviderVirtualWorkspace,
};

const META: &str = r#"---@meta
---@enum (flags) Mask
local Mask = {
    None = 0,
    ---Read access
    Read = 1,
    Alias = 1,
    Write = 4,
    Both = 5,
    High = 1 << 63,
}
---@param index integer
---@param mask Mask?
function setMask(index, mask) end
---@class Settings
---@field mask Mask?
"#;

fn fixture(source: &str) -> (ProviderVirtualWorkspace, FileId, Position) {
    let mut ws = ProviderVirtualWorkspace::new();
    ws.def(META);
    let (source, position) = ProviderVirtualWorkspace::handle_file_content(source).unwrap();
    let file = ws.def(&source);
    (ws, file, position)
}

fn info(source: &str) -> Option<FlagInfo> {
    let (ws, file, position) = fixture(source);
    flag_info(&ws.analysis, file, position)
}

fn markup(source: &str) -> String {
    let (ws, file, position) = fixture(source);
    let HoverContents::Markup(markup) = hover(&ws.analysis, file, position).unwrap().contents
    else {
        panic!("expected Markdown");
    };
    markup.value
}

#[test]
fn flags_literal_and_variable_show_every_state() {
    for source in [
        "---@type Mask\nlocal v = <??>1",
        "---@type Mask\nlocal <??>v = 1",
        "---@type Mask\nlocal v = 1\nreturn <??>v",
        "setMask(9, <??>1)",
    ] {
        let hover = markup(source);
        for part in [
            "Mask = 1  -- Read",
            "| `None` | 0 | false |",
            "| `Read` | 1 | **true** |",
            "| `Alias` | 1 | **true** |",
            "| `Write` | 4 | false |",
            "| `Both` | 5 | false |",
            "| `High` | -9223372036854775808 | false |",
        ] {
            assert!(hover.contains(part), "{source}: missing {part} in {hover}");
        }
        assert!(!hover.contains("Mask.Read"));
    }
    let zero = markup("setMask(1, <??>0)");
    assert!(zero.contains("| `None` | 0 | **true** |"));
    assert!(zero.contains("| `Read` | 1 | false |"));
    let extra = markup("setMask(1, 0x<??>85)");
    assert!(extra.contains("| `Both` | 5 | **true** |"));
    assert!(extra.contains("Unknown bits `0x80`"));
}

#[test]
fn flags_hover_escapes_unusual_member_names() {
    let hover = markup(
        "---@enum (flags) Odd\nlocal Odd = { ['Read|Write'] = 3, ['A`B'] = 4 }\n---@type Odd\nlocal v = <??>4",
    );
    assert!(hover.contains("| `Read\\|Write` | 3 | false |"), "{hover}");
    assert!(hover.contains("| `` A`B `` | 4 | **true** |"), "{hover}");
}

#[test]
fn flags_hover_does_not_suggest_an_overwritten_table() {
    let hover = markup(
        "---@enum (flags) Mode\nlocal Bits = { Read = 1 }\nBits.Read = 4\n---@type Mode\nlocal mode = <??>1",
    );
    assert!(hover.contains("Mode = 1  -- Read"), "{hover}");
    assert!(!hover.contains("Bits.Read"));
}

#[test]
fn flags_hover_uses_the_reaching_value() {
    for source in [
        "---@param v Mask\nlocal function f(v) if v == 4 then return <??>v end end",
        "---@type Mask\nlocal v = 1\nif v == 4 then return <??>v end",
        "---@type Mask\nlocal v = 1\nlocal n = 4\nv = n\nreturn <??>v",
        "---@type Mask\nlocal v = 1\nwhile test do v = 4\nprint(<??>v) end",
        "---@type Mask\nlocal v = 1\n<??>v = 4",
        "---@type Mask\nlocal v = 1\nv = 4\nreturn <??>v",
        "---@type Mask\nlocal v\nv = 4\nreturn <??>v",
    ] {
        let hover = markup(source);
        assert!(hover.contains("Mask = 4  -- Write"), "{source}: {hover}");
    }
    for source in [
        "---@type Mask\nlocal v = 1\nv = 4\nif test then v = 1 end\nreturn <??>v",
        "---@type Mask\nlocal v = 1\nv = 4\nlocal function f() v = 1 end\nf()\nreturn <??>v",
        "---@type Mask\nlocal v = 1\nv = 4\nv = (...)\nreturn <??>v",
        "---@type Mask\nlocal v = 1\nv = 4\nwhile test do v = 1 end\nreturn <??>v",
        "---@type Mask\nlocal v = 1\nv = getMask()\nreturn <??>v",
        "---@type Mask\nlocal v = 1\nif test then v = 4 end\nreturn <??>v",
        "---@type Mask\nlocal v = 1\nlocal function get() return <??>v end\nv=4\nreturn get()",
        "---@type Mask\nlocal v = 1\nfor i=1,2 do print(<??>v) v=4 end",
        "---@type Mask\nlocal v = 1\nv=4\nfor i=1,2 do print(<??>v) v=1 end",
        "---@type Mask\nlocal v = 1\nlocal function later() v = 4 end\nreturn <??>v",
    ] {
        let hover = markup(source);
        assert!(!hover.contains("| Flag |"), "{source}: {hover}");
    }
}

#[test]
fn flags_editor_preserves_full_integer_and_literal_range() {
    let item = info("setMask(9, (0x8000<??>000000000005))").unwrap();
    assert_eq!(item.name, "Mask");
    // JSON numbers would lose the low bits in JavaScript clients.
    let json = serde_json::to_value(&item).unwrap();
    assert_eq!(json["value"], "-9223372036854775803");
    assert_eq!(
        item.range,
        Range::new(Position::new(0, 12), Position::new(0, 30))
    );
    assert_eq!(item.flags.len(), 6);
    let flags = json["flags"].as_array().unwrap();
    let high = flags.iter().find(|f| f["name"] == "High").unwrap();
    assert_eq!(high["value"], "-9223372036854775808");
    let read = item.flags.iter().find(|f| f.name == "Read").unwrap();
    assert_eq!(read.description.as_deref(), Some("Read access"));
    for literal in ["<??>- 1", "- <??>1", "- 1<??>"] {
        let item = info(&format!("setMask(9, {literal})")).unwrap();
        assert_eq!(item.value, "-1");
        assert_eq!(
            item.range,
            Range::new(Position::new(0, 11), Position::new(0, 14))
        );
    }
}

#[test]
fn flags_editor_follows_expected_type() {
    for source in [
        "---@type Mask\nlocal mask = <??>5",
        "local mask = <??>5 --[[@as Mask]]",
        "---@type Mask\nmask = <??>5",
        "---@type Mask\nlocal mask\nmask = <??>5",
        "---@type Mask\nlocal mask\nreturn mask == <??>5",
        "---@type Mask\nlocal mask = 1\nmask = 4\nreturn mask | <??>5",
        "---@type Mask\nlocal mask\nreturn mask | <??>5",
        "---@alias AlsoMask Mask\n---@type AlsoMask?\nlocal m = <??>5",
        "---@type Settings\nlocal options = {mask = <??>5}",
        "---@type table<string,Mask>\nlocal options = {foo = <??>5}",
        "---@type table<integer,Mask>\nlocal options = {[1] = <??>5}",
        "---@type table<integer,Mask>\nlocal options = {[-1] = <??>5}",
        "---@type table<integer,Mask>\nlocal options = {[1+1] = <??>5}",
        "---@enum (flags) Other\nlocal Bits={On=1}\n---@type {mask:Mask}\nlocal opts={mask=Bits.On}\nopts.mask=<??>5",
        "---@type Settings\nlocal options\noptions.mask = <??>5",
        "---@return Mask\nlocal function get() return <??>5 end",
        "---@param opts Settings\nlocal function f(opts) end\nf({mask = <??>5})",
        "local t = {}\n---@param opts {mask: Mask}\nfunction t:set(opts) end\nt:set({mask = <??>5})",
        "local t = {}\n---@param opts {mask: Mask}\nfunction t:set(opts) end\nt.set(t, {mask = <??>5})",
        "local t = {}\n---@param opts {mask: Mask}\nfunction t.set(self, opts) end\nt:set({mask = <??>5})",
        "local t = {}\n---@param m Mask\nfunction t:set(m) end\nt:set(<??>5)",
        "local t = {}\n---@param m Mask\nfunction t:set(m) end\nt.set(t, <??>5)",
    ] {
        let result = info(source).unwrap_or_else(|| panic!("missing editor for {source}"));
        assert_eq!(result.name, "Mask", "{source}");
        assert_eq!(result.value, "5", "{source}");
    }
}

#[test]
fn flags_editor_uses_other_arguments_to_resolve_overloads() {
    let declarations = r#"
---@enum (flags) Other
local Other = { Execute = 2 }
---@overload fun(kind: "b", mode: Other)
---@param kind "a"
---@param mode Mask
local function apply(kind, mode) end
"#;
    for (kind, expected) in [("a", "Mask"), ("b", "Other")] {
        let source = format!("{declarations}apply(\"{kind}\", <??>2)");
        assert_eq!(info(&source).unwrap().name, expected);
    }
    assert!(info(&format!("{declarations}apply(\"c\", <??>2)")).is_none());
}

#[test]
fn flags_editor_rejects_ambiguous_overloads() {
    let source = r#"
---@enum (flags) Other
local Other = { Execute = 1 }
---@overload fun(mode: Other)
---@param mode Mask
local function apply(mode) end
apply(<??>1)
"#;
    assert!(info(source).is_none());
}

#[test]
fn flags_editor_requires_an_unambiguous_table_field() {
    let source = r#"
---@enum (flags) Other
local Other = { Execute = 1 }
---@overload fun(opts: {mode: Other, query: string})
---@param opts {mode: Mask, body: string}
local function post(opts) end
post({mode = <??>1})
"#;
    assert!(info(source).is_none());
}

#[test]
fn flags_editor_prefers_the_viable_overload() {
    let source = r#"
---@enum (flags) Other
local Other = { Execute = 2 }
---@overload fun(mode: Other, extra?: string): string
---@param mode Mask
---@return boolean
local function apply(mode) return false end
apply(<??>2)
"#;
    assert_eq!(info(source).unwrap().name, "Other");
}

#[test]
fn flags_editor_rejects_untyped_and_nonliteral_values() {
    for source in [
        "local n = <??>5",
        "setMask(<??>1, 0)",
        "setMask(1, '<??>5')",
        "setMask(1, <??>1abc)",
        "setMask(1, <??>0b101)",
        "setMask(1, <??>1_000)",
        "setMask(1, <??>0x1g)",
        "---@return Mask\nlocal function get() return<??>-0 end",
        "---@return Mask\nlocal function get() return-<??>0 end",
        "setMask(1, <??>-0b101)",
        "setMask(1, -<??>1_000)",
        "setMask(1, -1<??>abc)",
        "setMask(1, <??>-0x1g)",
        "setMask(1, <??>5.0)",
        "setMask(1, <??>5 + 2)",
        "setMask(1, 1 << <??>5)",
        "setMask(1, - -- keep\n<??>5)",
        "---@type Mask\nlocal <??>mask = 1",
        "---@type Mask\nlocal v = 1\nsetMask(1, <??>v)",
        "---@enum Kind\nlocal Kind = { A = 1 }\n---@type Kind\nlocal k = <??>1",
        "---@enum (flags) Other\nlocal Other = { A = <??>1, C = 4 }",
        "Enums = {}\n---@enum (flags) Other\nEnums.Other = { A = <??>1, C = 4 }",
        "---@enum (flags) Other\nlocal Other = { A = 1 }\n---@type Other|Mask\nlocal k = <??>1",
    ] {
        assert!(info(source).is_none(), "{source}");
    }
}

#[test]
fn flags_hover_does_not_invent_member_values() {
    for source in [
        "---@enum (flags) Mode\nlocal Bits = { Read = 1, Write = 4 }\nif test then Bits.Read = 4 end\n---@type Mode\nlocal <??>mask = Bits.Read | Bits.Write",
        "---@enum (flags) Mode\nlocal Bits = { Read = 1, Write = 4 }\nif test then Bits.Read = 4 end\nlocal <??>after = Bits.Read | Bits.Write",
        "---@enum (flags) Mode\nlocal Bits = { Read = 1, Write = 4 }\nif test then Bits.Read = 4 end\nlocal <??>after = Bits.Read",
        "---@class Options\n---@field Read Mask\nlocal opts = {}\n---@type Mask\nlocal <??>mask = opts.Read | 4",
    ] {
        let hover = markup(source);
        assert!(
            !hover.contains(" = 5") && !hover.contains("| Flag |"),
            "{hover}"
        );
    }
}

#[test]
fn flags_editor_respects_aliases_and_folded_constants() {
    let source = r#"
            ---@enum (flags) Mode
            local Bits = { Read = 1, Write = 2 + 2 }
            ---@alias Also Mode
            ---@param m Also
            local function add(m) return m | 1 | <??>4 end
        "#;
    let item = info(source).unwrap();
    assert_eq!(item.name, "Mode");
    assert_eq!(item.flags[1].value, "4");
    for bit in ["1.0 << 0", "(1 / 1) & 1", "~(-2.0)"] {
        let source = source.replace("Read = 1", &format!("Read = {bit}"));
        assert_eq!(info(&source).unwrap().flags[0].value, "1", "{source}");
    }
}

#[test]
fn flags_editor_requires_a_complete_mask() {
    for expr in [
        "unknown()",
        "2 / 0",
        "1.5",
        "1.5 << 0",
        "1.0",
        "1 / 1",
        "0x",
        "0b101",
        "1abc",
        "4, [8] =",
    ] {
        assert!(
            info(&format!(
                r#"
                    ---@enum (flags) Access
                    local Bits = {{ Read = 1, Write = {expr} }}
                    ---@type Access
                    local mask = <??>1
                "#
            ))
            .is_none(),
            "{expr}"
        );
    }
}

#[test]
fn flags_editor_accepts_unions_from_one_enum_only() {
    for value in ["Bits.Read", "Bits.Write", "1"] {
        let item = info(&format!(
            r#"
                ---@enum (flags) Mode
                local Bits = {{ Read = 1, Write = 4 }}
                ---@param m Mode
                local function check(m)
                    if m == {value} then print(m) end
                    local bad = m | <??>8
                end
            "#
        ))
        .unwrap();
        assert_eq!(item.name, "Mode");
    }
    let item = info(
        r#"
            ---@enum (flags) Mode
            local Bits = { Read = 1, Write = 4 }
            ---@param cond boolean
            local function test(cond)
                local x = cond and Bits.Read or Bits.Write
                local bad = x | <??>8
            end
        "#,
    )
    .unwrap();
    assert_eq!(item.name, "Mode");
}

#[test]
fn flags_hover_tracks_member_and_local_writes() {
    let pre = "---@enum (flags) Mode\nlocal Bits = { Read=1, Write=4 }\n";
    for text in [
        "local cfg={mask=Bits.Read}\ncfg.ma<??>sk=Bits.Write",
        "local cfg={mask=Bits.Read}\ncfg.mask=Bits.Write\nprint(cfg.ma<??>sk)",
        "local cfg={}\ncfg.ma<??>sk=Bits.Write",
        "local cfg={}\ncfg.mask=Bits.Write\nprint(cfg.ma<??>sk)",
    ] {
        let h = markup(&format!("{pre}{text}"));
        assert!(h.contains("(field) mask: Mode = 4"), "{h}");
    }
    for target in ["Bits", "other"] {
        let source = format!("{pre}local other = Bits\n{target}.Read = 4\n");
        for text in [
            "print(Bits.Re<??>ad)",
            "local <??>current = Bits.Read | Bits.Write",
            "local current = Bits.Read | Bits.Write\nprint(cur<??>rent)",
            "---@type Mode\nlocal <??>current = Bits.Read | Bits.Write",
        ] {
            let h = markup(&format!("{source}{text}"));
            assert!(h.contains(" = 4 "), "{target}: {h}");
        }
    }
    for (target, expected) in [("Bits", 4), ("{}", 5)] {
        let h = markup(&format!(
            "---@enum (flags) Mode\nlocal Bits = {{ [1] = 1, Write = 4 }}\n\
             local other = {target}\nother[1] = 4\n\
             ---@type Mode\nlocal <??>current = Bits[1] | Bits.Write"
        ));
        assert!(h.contains(&format!(" = {expected} ")), "{target}: {h}");
    }
    for (value, expected) in [("4", 4), ("Bits.Read | Bits.Write", 5), ("0", 0)] {
        let h = markup(&format!(
            "{pre}---@type Mode\nlocal current = Bits.Read\ncurrent = {value}\nprint(cur<??>rent)"
        ));
        assert!(h.contains(&format!(" = {expected}")), "{h}");
    }
}

#[test]
fn flags_editor_replaces_only_the_number_after_a_surrogate_pair() {
    let mut ws = ProviderVirtualWorkspace::new();
    ws.def(META);
    let prefix = r#"local label = "😃"; setMask(1, "#;
    let file = ws.def(&format!("{prefix}1)"));
    let pos = Position::new(0, prefix.encode_utf16().count() as u32);
    let info = flag_info(&ws.analysis, file, pos).unwrap();
    assert_eq!(info.range.start, pos);
    assert_eq!(info.range.end, Position::new(0, pos.character + 1));
    let hover = hover(&ws.analysis, file, pos).unwrap();
    assert_eq!(hover.range, Some(info.range));
    assert!(flag_info(&ws.analysis, file, Position::new(0, pos.character + 10)).is_none());
}

#[test]
fn flags_hover_on_global_members_shows_the_value() {
    let h = markup("---@enum (flags) Mode\nBits = { Read = 1 }\nprint(Bits.Re<??>ad)");
    assert!(h.contains("Mode = 1"), "{h}");
    assert!(h.contains("| `Read` | 1 | **true** |"), "{h}");
}

#[test]
fn flags_hover_does_not_assume_a_conditional_receiver() {
    for (initial, other) in [("Bits", "{}"), ("{}", "Bits")] {
        let h = markup(&format!(
            "---@enum (flags) Mode\nlocal Bits = {{ Read=1, Write=4 }}\n\
             local t={initial}\nif cond then t={other} end\nt.Read=4\n\
             local <??>value = Bits.Read"
        ));
        assert!(!h.contains(" = 1 ") && !h.contains(" = 4 "), "{h}");
    }
}

#[test]
fn flags_do_not_publish_a_state_across_captured_writes() {
    for body in [
        "local function read() return Bits.Re<??>ad end\nBits.Read=4\nreturn read()",
        "---@type Mode\nlocal mask=4\nlocal function set() mask=4 end\nmask=1\nset()\nreturn <??>mask",
        "local function write() Bits.Read=4 end\nwrite()\nlocal <??>value=Bits.Read",
        "local function write() Bits.Read=4 end\nwrite()\nlocal <??>value=Bits.Read|0\nBits.Read=1",
        "local k='Read'\nlocal function f() k='Write' end\nf()\nBits[k]=4\nlocal <??>value=Bits.Read|0",
        "local t=Bits\nlocal function f() t={} end\nf()\nt.Read=4\nlocal <??>value=Bits.Read|0",
    ] {
        let h = markup(&format!(
            "---@enum (flags) Mode\nlocal Bits = {{Read=1, Write=4}}\n{body}"
        ));
        assert!(!h.contains(" = 1 ") && !h.contains("**true**"), "{h}");
    }
}

#[test]
fn flags_do_not_fold_writes_across_iterations_or_conditional_keys() {
    for body in [
        "local k=...\nif ... then Bits[k]=4 end\nlocal <??>result=Bits.Read|Bits.Write",
        "for i=1,2 do local <??>result=Bits.Read\nBits.Read=4 end",
        "local function f() local <??>result=Bits.Read end\nBits={Read=4}\nf()",
    ] {
        let h = markup(&format!(
            "---@enum (flags) Mode\nlocal Bits={{Read=1,Write=4}}\n{body}"
        ));
        assert!(!h.contains("**true**"), "{body}: {h}");
    }
}

#[test]
fn flags_editor_respects_a_cast_at_the_write() {
    let source = "---@enum (flags) Other\nlocal Bits = { Execute=2 }\n\
       ---@type Mask\nlocal mask = 1\n---@cast mask Other\nmask = <??>2\nprint(mask)";
    assert_eq!(info(source).unwrap().name, "Other");
    assert!(markup(source).contains("Execute"));
    let read = source
        .replace("<??>", "")
        .replace("print(mask)", "print(ma<??>sk)");
    let hover = markup(&read);
    assert!(hover.contains("Execute"), "{hover}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn flags_request_reads_the_queued_edit() {
    use crate::context::{ServerContext, UpdateEvent};
    use crate::handlers::on_request_handler;
    use lsp_server::{Connection, Message, Request as ServerRequest};
    use serde_json::json;
    use std::time::Duration;

    let (server, client) = Connection::memory();
    let mut context = ServerContext::new(server.into(), Default::default());
    let ctx = context.snapshot();
    let uri: lsp_types::Uri = "file:///mask.lua".parse().unwrap();
    let source = "---@enum (flags) Mode\nlocal Bits={Read=1}\n---@type Mode\nlocal mask = ";
    ctx.analysis()
        .update(|analysis| {
            analysis.update_file_by_uri(&uri, Some(format!("{source}0x00000001")));
        })
        .await;
    let change = serde_json::from_value(json!({
        "textDocument": {"uri": uri, "version": 2},
        "contentChanges": [{"text": format!("{source}1; print(mask)")}],
    }))
    .unwrap();
    ctx.update_tx()
        .send(UpdateEvent::DidChange(change))
        .unwrap();
    let pos = Position::new(3, 13);
    let request = ServerRequest::new(
        1.into(),
        "emmy/flags".into(),
        json!({
            "textDocument": {"uri": uri}, "position": pos
        }),
    );
    on_request_handler(request, &mut context).await.unwrap();
    let Message::Response(response) = client
        .receiver
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
    else {
        panic!("expected a flags response");
    };
    let info: FlagInfo = serde_json::from_value(response.response_result.unwrap()).unwrap();
    assert_eq!(info.range, Range::new(pos, Position::new(3, 14)));
}

#[test]
fn flags_hover_follows_updates_to_a_typed_local() {
    for (init, op, expected) in [(1, "| Bits.Write", 5), (5, "& ~Bits.Write", 1)] {
        let update = format!("mask = mask {op}");
        for usage in [
            format!("<??>{update}"),
            format!("{update}\nreturn <??>mask"),
        ] {
            let h = markup(&format!(
                "---@enum (flags) Mode\nlocal Bits = {{ Read = 1, Write = 4 }}\n\
                 ---@type Mode\nlocal mask = {init}\n{usage}"
            ));
            assert!(h.contains(&format!("Mode = {expected}")), "{h}");
        }
    }
    let h = markup(
        "---@return Mask\nlocal function read() end\n---@type Mask\nlocal m = 1\n<??>m = read()",
    );
    assert!(!h.contains("Mask = 1"), "{h}");
}

#[test]
fn flags_hover_checks_both_the_origin_and_the_read_site() {
    for (update, state) in [
        ("", true),
        ("current = 4", false),
        ("if ... then current = 4 end", false),
    ] {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file("values.lua", &format!(
            "---@enum (flags) Mode\nBits = {{ Read = 1, Write = 4 }}\n---@type Mode\ncurrent = 1\n{update}"
        ));
        let (text, position) =
            ProviderVirtualWorkspace::handle_file_content("local Bits = {}\nreturn <??>current")
                .unwrap();
        let file = ws.def(&text);
        let HoverContents::Markup(h) = hover(&ws.analysis, file, position).unwrap().contents else {
            panic!("expected Markdown")
        };
        assert_eq!(
            h.value.contains("Mode = 1"),
            state,
            "{update} {:?}",
            h.value
        );
        assert!(!h.value.contains("Bits.Read"));
    }
}

#[test]
fn flags_editor_checks_keys_exports_and_return_slots() {
    for fields in ["[1+1]=1,[2]=4", "[2]=1,[1+1.0]=4", r#"Read=1,[("Read")]=4"#] {
        let src =
            format!("---@enum (flags) M\nlocal Bits = {{{fields}}}\n---@type M\nlocal x = <??>1");
        assert!(info(&src).is_none(), "{fields}");
    }
    assert!(info("local b = Mask.Read\nreturn b | <??>8").is_none());
    assert!(
        info("---@return Mask,boolean\nlocal function f() return 1,true end\nreturn f() | <??>4")
            .is_some()
    );
}
