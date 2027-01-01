#[cfg(test)]
mod tests {
    use emmylua_code_analysis::{DocSyntax, Emmyrc, EmmyrcFilenameConvention, EmmyrcLuaVersion};
    use googletest::prelude::*;
    use lsp_types::{
        CompletionItem, CompletionItemKind, CompletionResponse, CompletionTriggerKind,
        InsertTextFormat, Position, Range, TextEdit,
    };
    use tokio_util::sync::CancellationToken;

    use crate::handlers::{
        completion::completion,
        test_lib::{ProviderVirtualWorkspace, VirtualCompletionItem, check},
    };

    fn get_completion_response(
        ws: &mut ProviderVirtualWorkspace,
        block_str: &str,
        trigger_kind: CompletionTriggerKind,
        snippet_support: bool,
    ) -> Result<CompletionResponse> {
        let (content, position) = ProviderVirtualWorkspace::handle_file_content(block_str)?;
        let file_id = ws.def(&content);
        completion(
            &ws.analysis,
            file_id,
            position,
            trigger_kind,
            snippet_support,
            CancellationToken::new(),
        )
        .ok_or("failed to get completion")
        .or_fail()
    }

    fn get_completion_items(
        ws: &mut ProviderVirtualWorkspace,
        block_str: &str,
        trigger_kind: CompletionTriggerKind,
    ) -> Result<Vec<CompletionItem>> {
        let result = get_completion_response(ws, block_str, trigger_kind, false)?;
        Ok(match result {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items,
        })
    }

    fn format_edit(
        line: u32,
        start: u32,
        end: u32,
        text: &str,
    ) -> Option<lsp_types::CompletionTextEdit> {
        Some(lsp_types::CompletionTextEdit::Edit(TextEdit {
            range: Range::new(Position::new(line, start), Position::new(line, end)),
            new_text: text.into(),
        }))
    }

    #[gtest]
    fn format_string_project_alias_keeps_literal_suggestions() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let items = get_completion_items(
            &mut ws,
            r#"
            ---@alias FormatString "plain" | "rich"
            ---@param mode FormatString
            local function show(mode) end
            show("<??>")
        "#,
            CompletionTriggerKind::INVOKED,
        )?;
        let mut labels: Vec<_> = items.into_iter().map(|item| item.label).collect();
        labels.sort();
        assert_eq!(labels, ["plain", "rich"]);
        Ok(())
    }

    #[gtest]
    fn format_string_completion_on_assigned_member() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let items = get_completion_items(
            &mut ws,
            r#"
            local log = {}
            ---@param fmt FormatString
            log.write = function(fmt, ...) end
            log.write("%<??>", 5)
        "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        assert!(items.iter().any(|item| item.label == "%d"));
        Ok(())
    }

    #[gtest]
    fn format_string_conversions_and_precision_snippet() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let source = r#"string.format("load %<??> kg", 3.14159)"#;
        let trigger = CompletionTriggerKind::TRIGGER_CHARACTER;
        let items = get_completion_items(&mut ws, source, trigger)?;
        for item in &items {
            let detail = item.detail.as_deref().or_fail()?;
            assert!(!detail.is_empty() && !detail.starts_with("completion.format."));
        }
        for conversion in "aAcdiouxXeEfgGqsp%".chars() {
            let label = format!("%{conversion}");
            let item = items.iter().find(|item| item.label == label).or_fail()?;
            assert!(
                matches!(&item.documentation, Some(lsp_types::Documentation::String(example)) if example.contains(&label))
            );
        }
        let CompletionResponse::List(snippets) =
            get_completion_response(&mut ws, source, trigger, true)?
        else {
            return fail!("expected format completions");
        };
        for (items, format, text) in [
            (&items, None, "%.2f"),
            (
                &snippets.items,
                Some(InsertTextFormat::SNIPPET),
                "%.${1:2}f",
            ),
        ] {
            let item = items.iter().find(|i| i.label == "%.2f").or_fail()?;
            assert_eq!(item.insert_text_format, format);
            assert_eq!(item.text_edit, format_edit(0, 20, 21, text));
        }
        Ok(())
    }

    #[gtest]
    fn format_string_custom_parameter_keeps_partial_specifier() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let source = r#"---@param level string
---@param fmt FormatString
---@param ... any
local function log(level, fmt, ...) end
log("info", "π/\n%08.3<??> ms", 2.3)"#;
        let items = get_completion_items(&mut ws, source, CompletionTriggerKind::INVOKED)?;
        for (label, example) in [
            ("%08.3f", r#"string.format("%08.3f", 12.3456) → "0012.346""#),
            ("%08.3a", r#"string.format("%08.3a", 3.5)"#),
        ] {
            let item = items.iter().find(|item| item.label == label).or_fail()?;
            assert_eq!(item.text_edit, format_edit(4, 17, 22, label));
            assert_eq!(
                item.documentation,
                Some(lsp_types::Documentation::String(example.into()))
            );
        }
        assert!(!items.iter().any(|item| item.label.ends_with(['q', '%'])));
        Ok(())
    }

    #[gtest]
    fn format_string_concat_replaces_only_the_active_specifier() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let source = r#"---@param level string
---@param fmt FormatString
---@param ... any
local function log(level, fmt, ...) end
log("info", prefix .. ("π/\n%.3<??> ms") .. suffix, 2.3)"#;
        let trigger = CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS;
        let items = get_completion_items(&mut ws, source, trigger)?;
        let item = items.iter().find(|item| item.label == "%.3f").or_fail()?;
        assert_eq!(item.text_edit, format_edit(4, 28, 31, "%.3f"));
        Ok(())
    }

    #[gtest]
    fn format_string_invoked_completion_edits_existing_directive() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let manual = CompletionTriggerKind::INVOKED;
        let typed = CompletionTriggerKind::TRIGGER_CHARACTER;
        for (pattern, trigger, label, end) in [
            ("%<??>d kg", manual, "%.2f", 17),
            ("%0<??>8d kg", manual, "%0f", 19),
            ("%.2<??>f kg", manual, "%.2e", 19),
            ("%<??>% kg", manual, "%s", 17),
            ("%<??>days", typed, "%d", 16),
        ] {
            let source = format!(r#"string.format("{pattern}", 3)"#);
            let items = get_completion_items(&mut ws, &source, trigger)?;
            let item = items.iter().find(|item| item.label == label).or_fail()?;
            assert_eq!(item.text_edit, format_edit(0, 15, end, label), "{source}");
        }
        Ok(())
    }

    #[gtest]
    fn format_string_allows_path_completion_outside_a_directive() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let mut config = ws.get_emmyrc();
        config.resource.paths = vec![env!("CARGO_MANIFEST_DIR").to_owned()];
        ws.update_emmyrc(config);
        for reason in [
            CompletionTriggerKind::TRIGGER_CHARACTER,
            CompletionTriggerKind::INVOKED,
        ] {
            let items = get_completion_items(
                &mut ws,
                r#"string.format("src/<??>icon_%s.png", "ok")"#,
                reason,
            )?;
            assert!(items.iter().any(|item| item.label == "lib.rs"));
            assert!(!items.iter().any(|item| item.label == "%d"));
        }
        Ok(())
    }

    #[gtest]
    fn format_string_retriggers_through_width_then_stops() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let mut config = ws.get_emmyrc();
        config.resource.paths = vec![env!("CARGO_MANIFEST_DIR").to_owned()];
        ws.update_emmyrc(config);
        let trigger = CompletionTriggerKind::TRIGGER_CHARACTER;
        let retrigger = CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS;
        for (source, reason, expected) in [
            (r#"string.format("src/%<??>", 3)"#, trigger, "%d"),
            (r#"string.format("src/%08<??>", 3)"#, retrigger, "%08d"),
        ] {
            let CompletionResponse::List(list) =
                get_completion_response(&mut ws, source, reason, false)?
            else {
                return fail!("expected a list for {source}");
            };
            assert!(list.is_incomplete);
            assert!(list.items.iter().any(|item| item.label == expected));
        }
        let done = get_completion_items(&mut ws, r#"string.format("src/%08d<??>", 3)"#, retrigger)?;
        assert!(done.is_empty());

        let mut config = ws.get_emmyrc();
        config.runtime.version = EmmyrcLuaVersion::LuaJIT;
        ws.update_emmyrc(config);
        let supported =
            get_completion_items(&mut ws, r#"string.format("src/%00000<??>", 3)"#, retrigger)?;
        assert!(supported.iter().any(|item| item.label == "%00000d"));
        for reason in [retrigger, CompletionTriggerKind::INVOKED] {
            let extended =
                get_completion_items(&mut ws, r#"string.format("src/%000000<??>", 3)"#, reason)?;
            assert!(extended.is_empty());
        }
        Ok(())
    }

    #[gtest]
    fn format_string_trigger_respects_escapes_and_argument_position() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let trigger = CompletionTriggerKind::TRIGGER_CHARACTER;
        for source in [
            r#"string.format("%%<??>")"#,
            r#"string.format("\37%<??>")"#,
            r#"string.format("\x25%<??>\n")"#,
            r#"string.format("\u{25}%<??>")"#,
            r#"string.format("%" .. "%<??>")"#,
            r#"string.format((prefix .. "\37") .. ("" .. "%<??>"))"#,
            r#"string.format([[%]] .. [[%<??>]])"#,
            r#"string.format("%s", "%<??>")"#,
            r#"string.format("%s", prefix .. "%<??>")"#,
            r#"string.format(prefix .. helper("%<??>"))"#,
            r#"string.format(prefix .. ("%<??>" or fallback))"#,
            r#"print("%<??>")"#,
            r#"print(prefix .. "%<??>")"#,
            r#"local x = 3 %<??> 2"#,
        ] {
            assert!(
                get_completion_items(&mut ws, source, trigger)?.is_empty(),
                "{source}"
            );
        }
        for source in [
            r#"string.format([=[%%%<??>]=])"#,
            r#"string.format("\37%%<??>")"#,
            r#"string.format("\\37%<??>")"#,
            r#"string.format([[\37%<??>]])"#,
            r#"string.format("%" .. "%" .. "%<??>")"#,
            r#"string.format("%" .. prefix .. "%<??>")"#,
            r#"string.format(prefix.."load %<??>"..suffix, x)"#,
            r#"local lib = string
            local result = (lib.format)(prefix .. "load %<??>" .. suffix, x)"#,
            r#"---@alias Pattern FormatString
            ---@param fmt Pattern
            local function write(fmt, ...) end
            write(prefix .. "load %<??>" .. suffix, x)"#,
            r#"string.format(("%<??>" .. suffix), 3)"#,
            r#"("%<??>"):format(3)"#,
            r#"(prefix .. "%<??>"):format(3)"#,
            r#"string.format("%<??>"#,
        ] {
            let items = get_completion_items(&mut ws, source, trigger)?;
            assert!(items.iter().any(|item| item.label == "%d"), "{source}");
        }
        Ok(())
    }

    #[gtest]
    fn test_require_completion_skips_removed_module() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file("lib/helper.lua", "return {}");
        // The new semantic database removes stale module entries with the file.
        ws.def_file("lib.missing.lua", "return {}");
        let missing = ws.virtual_url_generator.new_uri("lib.missing.lua");
        ws.analysis.update_file_by_uri(&missing, None);
        let items = get_completion_items(
            &mut ws,
            r#"require("lib.<??>")"#,
            CompletionTriggerKind::INVOKED,
        )?;
        assert!(items.iter().any(|item| item.label == "helper"));
        assert!(!items.iter().any(|item| item.label == "missing"));
        Ok(())
    }

    #[gtest]
    fn test_require_completion_resolves_full_candidates_in_callers_root() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let mut config = ws.get_emmyrc();
        config.workspace.module_map = vec![emmylua_code_analysis::EmmyrcWorkspaceModuleMap {
            pattern: "^([ab])[.](.*)$".into(),
            replace: "package_$1.$2".into(),
        }];
        ws.update_emmyrc(config);
        let base = ws.virtual_url_generator.base.clone();
        for root in ["a", "b"] {
            ws.analysis.add_main_workspace(base.join(root));
        }
        // Index the other root first so selecting the first file would be wrong.
        ws.def_file("b/lib/helper.lua", "return {}");
        ws.def_file("a/lib/helper.lua", "return {}");
        let expected_uri = ws
            .virtual_url_generator
            .new_uri("a/lib/helper.lua")
            .to_string();
        ws.virtual_url_generator.base = base.join("a");
        for prefix in ["lib.he", "lib/he", r"lib\he", "package_a.lib.he"] {
            let items = get_completion_items(
                &mut ws,
                &format!(r#"require("{}<??>")"#, prefix.replace('\\', "\\\\")),
                CompletionTriggerKind::INVOKED,
            )?;
            let item = items
                .iter()
                .find(|item| item.label == "helper")
                .unwrap_or_else(|| panic!("missing helper for {prefix}: {items:?}"));
            assert_eq!(item.detail.as_deref(), Some(expected_uri.as_str()));
            assert_eq!(
                item.filter_text.as_deref(),
                Some(format!("{}helper", &prefix[..prefix.len() - 2]).as_str())
            );
        }
        Ok(())
    }

    #[gtest]
    fn test_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        check!(ws.check_completion(
            r#"
                local zabcde
                za<??>
            "#,
            vec![VirtualCompletionItem {
                label: "zabcde".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_array_completion_keeps_fields_on_elements() -> Result<()> {
        for (expression, has_name) in [("items", false), ("items[1]", true)] {
            let mut ws = ProviderVirtualWorkspace::new();
            ws.def_file(
                "item.lua",
                r#"
---@class Item
---@field name string
"#,
            );
            let items = get_completion_items(
                &mut ws,
                &format!(
                    r#"
---@type Item[]
local items
{expression}.<??>
"#
                ),
                CompletionTriggerKind::INVOKED,
            )?;
            assert_eq!(
                items.iter().any(|item| item.label == "name"),
                has_name,
                "{expression}: {items:?}"
            );
        }
        Ok(())
    }

    #[gtest]
    fn test_named_array_completion_only_includes_container_fields() -> Result<()> {
        for (typ, has_label) in [
            ("ItemArray", false),
            ("Array<Item>", false),
            ("Items", false),
            ("GenericItems<Item>", false),
            ("DerivedItems", false),
            ("LabeledItems", true),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            ws.def_file(
                "item.lua",
                r#"
---@class Item
---@field name string
---@alias ItemArray Item[]
---@alias Array<T> T[]
---@class Items: Item[]
---@class GenericItems<T>: T[]
---@class DerivedItems: Items
---@class LabeledItems: Item[]
---@field label string
"#,
            );
            let items = get_completion_items(
                &mut ws,
                &format!(
                    r#"
---@type {typ}
local items
items.<??>
"#
                ),
                CompletionTriggerKind::INVOKED,
            )?;
            assert!(
                !items.iter().any(|item| item.label == "name"),
                "{typ}: {items:?}"
            );
            assert_eq!(
                items.iter().any(|item| item.label == "label"),
                has_label,
                "{typ}: {items:?}"
            );
        }
        Ok(())
    }

    #[gtest]
    fn test_array_append_index_completion_after_len_operator() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
                local someTable = {}
                someTable[#<??>]
            "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        let item = items
            .iter()
            .find(|item| item.label == "#someTable + 1")
            .ok_or_else(|| format!("completion item `#someTable + 1` not found in {items:?}"))
            .or_fail()?;
        let completion_edit_text = match item.text_edit.as_ref() {
            Some(lsp_types::CompletionTextEdit::Edit(edit)) => Some(edit.new_text.as_str()),
            Some(lsp_types::CompletionTextEdit::InsertAndReplace(edit)) => {
                Some(edit.new_text.as_str())
            }
            None => item.insert_text.as_deref(),
        };

        verify_eq!(item.kind, Some(CompletionItemKind::SNIPPET))?;
        verify_eq!(completion_edit_text, Some("someTable + 1] = $0"))?;

        Ok(())
    }

    #[gtest]
    fn test_array_append_index_completion_for_integer_indexed_class() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
                ---@class A
                ---@field [int] string

                ---@type A
                local a
                a[#<??>]
            "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        let item = items
            .iter()
            .find(|item| item.label == "#a + 1")
            .ok_or_else(|| format!("completion item `#a + 1` not found in {items:?}"))
            .or_fail()?;
        let completion_edit_text = match item.text_edit.as_ref() {
            Some(lsp_types::CompletionTextEdit::Edit(edit)) => Some(edit.new_text.as_str()),
            Some(lsp_types::CompletionTextEdit::InsertAndReplace(edit)) => {
                Some(edit.new_text.as_str())
            }
            None => item.insert_text.as_deref(),
        };

        verify_eq!(item.kind, Some(CompletionItemKind::SNIPPET))?;
        verify_eq!(completion_edit_text, Some("a + 1] = $0"))?;

        Ok(())
    }

    #[gtest]
    fn test_array_append_index_completion_only_after_left_bracket() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
                local someTable = {}
                someTable[1 + #<??>]
            "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;

        if items.iter().any(|item| item.label == "#someTable + 1") {
            fail!("unexpected completion item `#someTable + 1` found in {items:?}")?;
        }
        Ok(())
    }

    #[gtest]
    fn test_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion(
            r#"
                ---@overload fun(event: "AAA", callback: fun(trg: string, data: number)): number
                ---@overload fun(event: "BBB", callback: fun(trg: string, data: string)): string
                local function test(event, callback)
                end

                test("AAA", function(trg, data)
                <??>
                end)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "data".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "trg".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "test".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("(event, callback)".to_string()),
                },
            ],
        ));

        // Actively triggered completion
        check!(ws.check_completion(
            r#"
                ---@overload fun(event: "AAA", callback: fun(trg: string, data: number)): number
                ---@overload fun(event: "BBB", callback: fun(trg: string, data: string)): string
                local function test(event, callback)
                end
                test(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"AAA\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"BBB\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "test".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("(event, callback)".to_string()),
                },
            ],
        ));

        // Passively triggered completion
        check!(ws.check_completion_with_kind(
            r#"
                ---@overload fun(event: "AAA", callback: fun(trg: string, data: number)): number
                ---@overload fun(event: "BBB", callback: fun(trg: string, data: string)): string
                local function test(event, callback)
                end
                test(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"AAA\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"BBB\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_3() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        // Passively triggered completion
        check!(ws.check_completion_with_kind(
            r#"
                ---@class Test
                ---@field event fun(a: "A", b: number)
                ---@field event fun(a: "B", b: string)
                local Test = {}
                Test.event(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"A\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"B\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));

        // Actively triggered completion
        check!(ws.check_completion(
            r#"
                ---@class Test1
                ---@field event fun(a: "A", b: number)
                ---@field event fun(a: "B", b: string)
                local Test = {}
                Test.event(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"A\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"B\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "Test".to_string(),
                    kind: CompletionItemKind::CLASS,
                    ..Default::default()
                },
            ],
        ));

        check!(ws.check_completion(
            r#"
                ---@class Test2
                ---@field event fun(a: "A", b: number)
                ---@field event fun(a: "B", b: string)
                local Test = {}
                Test.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "event".to_string(),
                kind: CompletionItemKind::FUNCTION,
                label_detail: Some("(a, b)".to_string()),
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_overload_completion_literal_param_detail() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
                ---@class Root
                local Root

                ---@overload fun(idx: 0): "IgnoreNetwork"
                ---@overload fun(idx: 1): "StructureLocked"
                ---@param idx int
                function Root:PropertyName(idx) end

                Root:<??>
            "#,
            CompletionTriggerKind::INVOKED,
        )?;
        let mut details = items
            .iter()
            .filter(|item| item.label == "PropertyName")
            .map(|item| {
                item.label_details
                    .as_ref()
                    .and_then(|details| details.detail.clone())
            })
            .collect::<Vec<_>>();
        details.sort();

        verify_eq!(
            details,
            vec![
                Some("(0)-> \"IgnoreNetwork\"".to_string()),
                Some("(1)-> \"StructureLocked\"".to_string()),
                Some("(idx)".to_string()),
            ]
        )?;

        Ok(())
    }

    #[gtest]
    fn test_overload_completion_all_doc_literal_param_details() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
                ---@class Root
                local Root

                ---@overload fun(value: "network"): "StringLiteral"
                ---@overload fun(value: 0): "IntegerLiteral"
                ---@overload fun(value: true): "TrueLiteral"
                ---@overload fun(value: false): "FalseLiteral"
                ---@overload fun(value: nil): "NilLiteral"
                ---@param value string|integer|boolean|nil
                function Root:LiteralName(value) end

                Root:<??>
            "#,
            CompletionTriggerKind::INVOKED,
        )?;
        let mut details = items
            .iter()
            .filter(|item| item.label == "LiteralName")
            .map(|item| {
                item.label_details
                    .as_ref()
                    .and_then(|details| details.detail.clone())
            })
            .collect::<Vec<_>>();
        details.sort();

        verify_eq!(
            details,
            vec![
                Some("(\"network\")-> \"StringLiteral\"".to_string()),
                Some("(0)-> \"IntegerLiteral\"".to_string()),
                Some("(false)-> \"FalseLiteral\"".to_string()),
                Some("(nil)-> \"NilLiteral\"".to_string()),
                Some("(true)-> \"TrueLiteral\"".to_string()),
                Some("(value)".to_string()),
            ]
        )?;

        Ok(())
    }

    #[gtest]
    fn test_raises_type_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
                ---@class ParseError
                ---@raises <??>
                function parse() end
            "#,
            CompletionTriggerKind::INVOKED,
        )?;
        assert!(
            items.iter().any(|item| {
                item.label == "ParseError" && item.kind == Some(CompletionItemKind::CLASS)
            }),
            "expected ParseError class completion after @raises: {items:?}"
        );
        Ok(())
    }

    #[gtest]
    fn test_raises_tag_completion_has_documentation() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(&mut ws, r#"---@ra<??>"#, CompletionTriggerKind::INVOKED)?;
        let raises = items
            .iter()
            .find(|item| item.label == "raises")
            .ok_or("missing `raises` tag completion")
            .or_fail()?;
        let documentation = raises
            .documentation
            .as_ref()
            .ok_or("missing `raises` completion documentation")
            .or_fail()?;
        let text = match documentation {
            lsp_types::Documentation::String(text) => text.clone(),
            lsp_types::Documentation::MarkupContent(content) => content.value.clone(),
        };
        assert!(
            text.contains("`raises`") && !text.contains("tags.raises"),
            "unexpected `raises` completion documentation: {text}"
        );
        Ok(())
    }

    #[gtest]
    fn test_4() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_completion(
            r#"
                local isIn = setmetatable({}, {
                    ---@return string <??>
                    __index = function(t, k) return k end,
                })
            "#,
            vec![]
        ));
        Ok(())
    }

    #[gtest]
    fn test_5() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_completion(
            r#"
                ---@class Test
                ---@field event fun(a: "A", b: number)
                ---@field event fun(a: "B", b: string)
                local Test = {}
                Test.event("<??>")
            "#,
            vec![
                VirtualCompletionItem {
                    label: "A".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "B".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
        ));

        check!(ws.check_completion(
            r#"
                ---@overload fun(event: "AAA", callback: fun(trg: string, data: number)): number
                ---@overload fun(event: "BBB", callback: fun(trg: string, data: string)): string
                local function test(event, callback)
                end
                test("<??>")
            "#,
            vec![
                VirtualCompletionItem {
                    label: "AAA".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "BBB".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_union_array_literal_param_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_completion(
            r#"
                ---@alias Name 'foo1' | 'bar' | 'baz'

                ---@param name Name | Name[]
                function foo(name) end

                foo({'foo<??>'})
            "#,
            vec![
                VirtualCompletionItem {
                    label: "foo1".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "bar".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "baz".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_recursive_union_array_literal_param_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_completion(
            r#"
                ---@alias RecursiveName RecursiveName | 'foo1' | 'bar'

                ---@param name RecursiveName | RecursiveName[]
                function foo(name) end

                foo({'foo1<??>'})
            "#,
            vec![
                VirtualCompletionItem {
                    label: "foo1".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "bar".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn flags_completion_uses_the_matching_overload() -> Result<()> {
        for (kind, expected, excluded) in [
            ("fast", "Opt.Fast", "Bits.Read"),
            ("read", "Bits.Read", "Opt.Fast"),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let src = format!(
                r#"
                ---@enum (flags) Mode
                local Bits = {{ Read = 1 }}
                ---@enum (flags) State
                local Opt = {{ Fast = 2 }}
                ---@overload fun(kind: "fast", flags: State)
                ---@param kind "read"
                ---@param flags Mode?
                local function open(kind, flags) end
                open("{kind}", <??>)
            "#
            );
            let items =
                get_completion_items(&mut ws, &src, CompletionTriggerKind::TRIGGER_CHARACTER)?;
            assert!(items.iter().any(|item| item.label == expected), "{src}");
            assert!(!items.iter().any(|item| item.label == excluded), "{src}");
        }
        Ok(())
    }

    #[gtest]
    fn flags_keep_different_values_with_the_same_label() -> Result<()> {
        for (ty, arg) in [
            ("PrintMode|ScanMode", "<??>"),
            ("(PrintMode|ScanMode)[]", "{ 0<??> }"),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            ws.def("---@meta\n---@enum (flags) PrintMode\nlocal Print = { Color = 2 }\n---@enum (flags) ScanMode\nlocal Scan = { Color = 4 }");
            let src = format!("---@param value {ty}\nlocal function use(value) end\nuse({arg})");
            let items = get_completion_items(&mut ws, &src, CompletionTriggerKind::INVOKED)?;
            let mut values = items
                .iter()
                .filter(|item| item.label == "Color")
                .filter_map(|item| item.insert_text.as_deref())
                .collect::<Vec<_>>();
            values.sort_unstable();
            assert_eq!(values, ["2", "4"], "{src}");
        }
        Ok(())
    }

    #[gtest]
    fn flags_metadata_completion_inserts_numbers() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def("---@meta\n---@enum (flags) AccessMask\nlocal AccessMask = { Read = 1, Write = 4, High = 1 << 63 }");
        let items = get_completion_items(
            &mut ws,
            "---@param mask AccessMask\nlocal function show(mask) end\nshow(<??>)",
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        assert_eq!(items.len(), 3, "{items:#?}");
        for (name, value) in [
            ("Read", "1"),
            ("Write", "4"),
            ("High", "0x8000000000000000"),
        ] {
            let item = items.iter().find(|item| item.label == name).unwrap();
            assert_eq!(item.insert_text.as_deref(), Some(value));
            assert_eq!(item.kind, Some(CompletionItemKind::ENUM_MEMBER));
        }
        Ok(())
    }

    #[gtest]
    fn flags_insert_numbers_if_the_runtime_table_is_out_of_scope() -> Result<()> {
        let local = "---@enum (flags) Mask\nlocal Bits = { Read = 1 }";
        let global = "---@enum (flags) Mask\nBits = { Read = 1 }";
        let with_local = |body: &str| ("", format!("{local}\n{body}"));
        for (definition, setup) in [
            (local, String::new()),
            ("---@enum (flags) Mask\nBits = { Read = 1 }\nBits.Read = 4", String::new()),
            (global, "local Bits = {}".to_owned()),
            ("", format!("do local _ENV = {{}}\n{global}\nend")),
            ("", format!("{global}\n_ENV = {{}}")),
            (
                "",
                "---@enum (flags) Mask\nEnums['my-mask'] = { Read = 1 }".into(),
            ),
            with_local("local Bits = {}"),
            with_local("Bits = {}"),
            ("", format!("{global}\nBits = {{}}")),
            with_local("local alt = Bits\nalt.Read = 128"),
            with_local("local alt = Bits\nfunction alt.Read() end"),
            with_local("local alt\nalt = Bits\nalt.Read = 128"),
            with_local("local k = 'Read'\nBits[k] = 128"),
            with_local("local t = { [Bits.Read] = Bits }\nt[1].Read = 128"),
            with_local("local function get() return { alias = Bits } end\nlocal t = get().alias\nt.Read = 128"),
            with_local("local function set(...) local t = ... t.Read = 128 end\nset(Bits)"),
            with_local("Bits[unknown] = 128"),
            with_local("Bits.reset = function(self) self.Read = 128 end\nBits:reset()"),
            with_local("local t={x={}}\nlocal function set() t.x.Read=128 end\nt.x=Bits\nset()"),
            with_local("local t={saved=Bits}\nt.saved.Read=128"),
            with_local("local t={}\nt.saved=Bits\nt.saved.Read=128"),
            ("", "local M = {}\nlocal ns = M\n---@enum (flags) Mask\nns.Bits = { Read=1 }\nM.Bits.Read=128".into()),
            with_local("local t=Bits\nif cond then t={} end\nt.Read=128"),
            with_local("local t={}\nif cond then t=Bits end\nt.Read=128"),
            (
                "",
                "---@enum (flags) Mask\nlocal Bits = { [1] = 2, Read = 1 }\nlocal alt = Bits\nalt[1] = 128".into(),
            ),
            with_local("Bits.Read = 128"),
            (
                "",
                "local E = {}\n---@enum (flags) Mask\nE.Bits = { Read = 1 }\nE.Bits = {}".into(),
            ),
            with_local("if cond then Bits = {} end"),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            if !definition.is_empty() {
                ws.def_file("flags.lua", definition);
            }
            let source =
                format!("{setup}\n---@param mask Mask\nlocal function use(mask) end\nuse(<??>)");
            let items = get_completion_items(&mut ws, &source, CompletionTriggerKind::INVOKED)?;
            let item = items
                .iter()
                .find(|item| item.label == "Read")
                .unwrap_or_else(|| panic!("{source}: {items:?}"));
            assert_eq!(item.insert_text.as_deref(), Some("1"), "{source}");
        }
        Ok(())
    }

    #[gtest]
    fn flags_insert_numbers_when_a_later_write_can_run_first() -> Result<()> {
        for body in [
            "local function f() use(<??>) end\nBits={Read=4}\nf()",
            "for i=1,2 do use(<??>) Bits.Read=4 end",
            "for i=1,2 do use(<??>) Bits.Read=4 end\nBits.Read=1",
            "local t={inner={saved=Bits}}\nt.inner.saved.Read=4\nuse(<??>)",
            "local t={saved=Bits}\nlocal k='saved'\nt[k].Read=4\nuse(<??>)",
            "local t={saved={}}\nlocal function f() t.saved.Read=4 end\nlocal k='saved'\nt[k]=Bits\nf()\nuse(<??>)",
            "for i=1,2 do use(<??>) Bits={Read=4} end",
            "local function set(t) t.Read=4 end\nset(Bits)\nuse(<??>)",
            "for _, v in ipairs({Bits}) do v.Read=4 end\nuse(<??>)",
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let src = format!(
                "---@enum (flags) Mode\nlocal Bits={{Read=1}}\n---@param m Mode\nlocal function use(m) end\n{body}"
            );
            let items =
                get_completion_items(&mut ws, &src, CompletionTriggerKind::TRIGGER_CHARACTER)?;
            assert!(
                items
                    .iter()
                    .any(|item| item.label == "Read" && item.insert_text.as_deref() == Some("1")),
                "{body}"
            );
        }
        Ok(())
    }

    #[gtest]
    fn flags_global_completion_respects_environment_writes() -> Result<()> {
        for (setup, label) in [
            ("_G.Bits.Read=4", "Read"),
            ("local _ENV = {Bits={}}", "Read"),
            ("local _G={Bits={}}; _G.Bits.Read=4", "Bits.Read"),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let items = get_completion_items(
                &mut ws,
                &format!(
                    "---@enum (flags) Mode\nBits = {{Read=1}}\n{setup}\n---@type Mode\nlocal mode=<??>"
                ),
                CompletionTriggerKind::INVOKED,
            )?;
            assert!(
                items.iter().any(|item| item.label == label),
                "{setup}: {label}"
            );
        }
        Ok(())
    }

    #[gtest]
    fn flags_dotted_completion_uses_the_runtime_path() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def("---@meta\nEnums = {}\n---@enum (flags) Segments\nEnums.Segments = { Front = 1 }");
        let items = get_completion_items(
            &mut ws,
            "---@param mask Segments\nlocal function show(mask) end\nshow(<??>)",
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        assert_eq!(items.len(), 1, "{items:#?}");
        assert_eq!(items[0].label, "Enums.Segments.Front");
        Ok(())
    }

    #[gtest]
    fn flags_completion_keeps_only_string_alternatives_inside_quotes() -> Result<()> {
        for arg in [r#""<??>""#, "[[<??>]]"] {
            let mut ws = ProviderVirtualWorkspace::new();
            let source = format!(
                r#"---@enum (flags) Mode
local Bits = {{ ["read-only"] = 1, Write = 2 }}
---@param mode Mode | "auto"
local function use(mode) end
use({arg})"#
            );
            let items = get_completion_items(&mut ws, &source, CompletionTriggerKind::INVOKED)?;
            assert!(items.iter().any(|item| item.label == "auto"), "{arg}");
            assert!(
                !items.iter().any(|item| item.label.starts_with("Bits")),
                "{arg}"
            );
        }
        Ok(())
    }

    #[gtest]
    fn flags_table_completion_uses_the_matching_overload() -> Result<()> {
        for (field, expected, excluded) in [
            ("<??>", "other", "first"),
            ("mask = <??>", "Opt.Fast", "Bits.Read"),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let src = format!(
                r#"
                ---@enum (flags) Mode
                local Bits = {{ Read = 1 }}
                ---@enum (flags) State
                local Opt = {{ Fast = 2 }}
                local t = {{}}
                ---@overload fun(kind: "fast", opts: {{other: boolean, mask: State}})
                ---@param kind "read"
                ---@param opts {{first: boolean, mask: Mode}}
                function t.run(kind, opts) end
                t.run("fast", {{ {field} }})
            "#
            );
            let items = get_completion_items(&mut ws, &src, CompletionTriggerKind::INVOKED)?;
            let has = |key: &str| items.iter().any(|item| item.label.starts_with(key));
            assert!(has(expected) && !has(excluded), "{src}");
        }
        Ok(())
    }

    #[gtest]
    fn flags_member_completion_in_table_arguments() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let source = r#"
            ---@enum (flags) Mode
            local Bits = {None=0, Read=1, Write=4}
            local t = {}
            ---@param opts {mask: Mode}
            function t:set(opts) end
            t.set(t, {mask = Bits.R<??>})
        "#;
        let items =
            get_completion_items(&mut ws, source, CompletionTriggerKind::TRIGGER_CHARACTER)?;
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["Read"]);
        Ok(())
    }

    #[gtest]
    fn flags_dot_completion_only_inserts_identifiers() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
            ---@enum (flags) Mode
            local Bits = { ["read-only"] = 1, ["end"] = 2, [8] = 4, Read = 1 }
            return Bits.<??>
            "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        let labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["Read"]);
        Ok(())
    }

    #[gtest]
    fn flags_completion_uses_bracket_syntax_for_non_identifiers() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
            ---@enum (flags) Mode
            local Bits = { [ "read-only" ] = 1, ["end"] = 2, ['a"b'] = 4, [ 7 ] = 8, ['\0271'] = 16, ["é"] = 32, ["\xff"] = 64, [-1] = 128, [("\xfe")] = 256 }
            ---@param mode Mode
            local function use(mode) end
            use(<??>)
            "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        let mut labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        labels.sort_unstable();
        assert_eq!(
            labels,
            [
                r#"Bits["\0271"]"#,
                r#"Bits["\xff"]"#,
                r#"Bits["a\"b"]"#,
                r#"Bits["end"]"#,
                r#"Bits["read-only"]"#,
                r#"Bits["é"]"#,
                r#"Bits[("\xfe")]"#,
                "Bits[-1]",
                "Bits[7]"
            ]
        );
        Ok(())
    }

    #[gtest]
    fn flags_insert_the_value_for_computed_keys() -> Result<()> {
        for key in ["key", "1.5"] {
            let mut ws = ProviderVirtualWorkspace::new();
            let source = format!(
                r#"
                local key = 'Write'
                ---@enum (flags) Mode
                local Bits = {{ [{key}] = 4 }}
                ---@param mode Mode
                local function use(mode) end
                use(<??>)
            "#
            );
            let items = get_completion_items(&mut ws, &source, CompletionTriggerKind::INVOKED)?;
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].insert_text.as_deref(), Some("4"), "{key}");
        }
        Ok(())
    }

    #[gtest]
    fn incomplete_flag_metadata_never_inserts_a_local_table() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "defs.lua",
            "---@meta\n---@enum (flags) Mode\nlocal Bits = { Read=1, Write=unknown() }",
        );
        let items = get_completion_items(
            &mut ws,
            "---@param m Mode\nlocal function use(m) end\nuse(<??>)",
            CompletionTriggerKind::INVOKED,
        )?;
        assert!(!items.iter().any(|item| item.label.starts_with("Bits.")));
        Ok(())
    }

    #[gtest]
    fn flags_use_the_table_target_in_parallel_declarations() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
            ---@enum (flags) Mode
            local a, Bits = 7, { Read = 1 }
            ---@param m Mode
            local function set(m) end
            set(<??>)
        "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;
        assert_eq!(items[0].label, "Bits.Read");
        Ok(())
    }

    #[gtest]
    fn flag_constants_offer_the_named_enum_after_assignment_and_in_comparisons() -> Result<()> {
        for tail in [
            "---@type Mode\nlocal x=1\nx=4\nx = <??>",
            "local x=Bits.Read\nif x == <??> then end",
            "local x=Bits.Read\nif x==<??> then end",
            "local x=Bits.Read\nif x~=<??> then end",
            "local x=condition and Bits.Read or Bits.Write\nif x == <??>0 then end",
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let items = get_completion_items(
                &mut ws,
                &format!("---@enum (flags) Mode\nlocal Bits = {{ Read=1, Write=4 }}\n{tail}"),
                CompletionTriggerKind::TRIGGER_CHARACTER,
            )?;
            for label in ["Bits.Read", "Bits.Write"] {
                assert_eq!(
                    items.iter().filter(|item| item.label == label).count(),
                    1,
                    "{tail}: {label}"
                );
            }
        }
        Ok(())
    }

    #[gtest]
    fn flags_complete_without_spaces_and_through_aliases() -> Result<()> {
        for operand in [
            "Bits.Read|",
            "Bits.Read |",
            "Bits.Read| ",
            "m | 1 | ",
            "m|",
            "read() | ",
        ] {
            for trigger in [
                CompletionTriggerKind::TRIGGER_CHARACTER,
                CompletionTriggerKind::INVOKED,
            ] {
                let mut ws = ProviderVirtualWorkspace::new();
                let items = get_completion_items(
                    &mut ws,
                    &format!(
                        r#"
                    ---@enum (flags) Mode
                    local Bits = {{ Read = 1, Write = 4 }}
                    ---@alias Also Mode
                    ---@return Mode, boolean
                    local function read() return 1, true end
                    ---@param m Also
                    local function run(m)
                        local result = {operand}<??>
                    end
                "#
                    ),
                    trigger,
                )?;
                for name in ["Bits.Read", "Bits.Write"] {
                    assert!(
                        items.iter().any(|item| item.label == name),
                        "{operand}: {name}"
                    );
                }
            }
        }
        Ok(())
    }

    #[gtest]
    fn flags_offer_members_after_bitwise_or() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(
            ws.check_completion_with_kind(
                r#"
                ---@enum (flags) Segment
                local Seg = { A = 1, C = 4 }
                ---@type Segment
                local mask = Seg.A
                mask = 4
                local result = mask |<??> 8
            "#,
                ["Seg.A", "Seg.C"]
                    .into_iter()
                    .map(|label| VirtualCompletionItem {
                        label: label.to_string(),
                        kind: CompletionItemKind::ENUM_MEMBER,
                        ..Default::default()
                    })
                    .collect(),
                CompletionTriggerKind::TRIGGER_CHARACTER,
            )
        );
        Ok(())
    }

    #[gtest]
    fn test_enum() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        check!(ws.check_completion(
            r#"
                ---@overload fun(event: C6.Param, callback: fun(trg: string, data: number)): number
                ---@overload fun(event: C6.Param, callback: fun(trg: string, data: string)): string
                local function test2(event, callback)
                end

                ---@enum C6.Param
                local EP = {
                    A = "A",
                    B = "B"
                }

                test2(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "EP.A".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "EP.B".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_enum_string() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        check!(ws.check_completion(
            r#"
                ---@overload fun(event: C6.Param, callback: fun(trg: string, data: number)): number
                ---@overload fun(event: C6.Param, callback: fun(trg: string, data: string)): string
                local function test2(event, callback)
                end

                ---@enum C6.Param
                local EP = {
                    A = "A",
                    B = "B"
                }

                test2("<??>")
            "#,
            vec![
                VirtualCompletionItem {
                    label: "A".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "B".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_type_comparison() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@alias std.type
                ---| "nil"
                ---| "number"
                ---| "string"

                ---@param v any
                ---@return std.type type
                function type(v) end
            "#,
        );
        check!(ws.check_completion(
            r#"
                local a = 1

                if type(a) == "<??>" then
                elseif type(a) == "boolean" then
                end
            "#,
            vec![
                VirtualCompletionItem {
                    label: "nil".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "number".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "string".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
        ));

        check!(ws.check_completion_with_kind(
            r#"
                local a = 1

                if type(a) == <??> then
                end
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"nil\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"number\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"string\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));

        check!(ws.check_completion_with_kind(
            r#"
                local a = 1

                if type(a) ~= "nil" then
                elseif type(a) == <??> then
                end
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"nil\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"number\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"string\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_issue_272() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_with_kind(
            r#"
                ---@class Box

                ---@class BoxyBox : Box

                ---@class Truck
                ---@field box Box
                local Truck = {}

                ---@class TruckyTruck : Truck
                ---@field box BoxyBox
                local TruckyTruck = {}
                TruckyTruck.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "box".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_function_self() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_with_kind(
            r#"
                ---@class A
                local A
                function A:test()
                s<??>
                end
            "#,
            vec![VirtualCompletionItem {
                label: "self".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_class_attr() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_with_kind(
            r#"
                ---@class (<??>) A
                ---@field a string
            "#,
            vec![
                VirtualCompletionItem {
                    label: "internal".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "partial".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "exact".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "constructor".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "file".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "public".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "private".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));

        check!(ws.check_completion_with_kind(
            r#"
                ---@class (partial,<??>) B
                ---@field a string
            "#,
            vec![
                VirtualCompletionItem {
                    label: "internal".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "exact".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "constructor".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "file".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "public".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "private".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));

        check!(ws.check_completion_with_kind(
            r#"
                ---@enum (<??>) C
            "#,
            vec![
                VirtualCompletionItem {
                    label: "internal".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "key".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "partial".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "file".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "public".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "private".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_str_tpl_ref_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_completion_with_kind(
            r#"
                ---@class A
                ---@class B
                ---@class C

                ---@generic T
                ---@param name `T`
                ---@return T
                local function new(name)
                    return name
                end

                local a = new(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"A\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"B\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"C\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_str_tpl_ref_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
                ---@namespace N
                ---@class C
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@class A
                ---@class B

                ---@generic T
                ---@param name N.`T`
                ---@return T
                local function new(name)
                    return name
                end

                local a = new(<??>)
            "#,
            vec![VirtualCompletionItem {
                label: "\"C\"".to_string(),
                kind: CompletionItemKind::ENUM_MEMBER,
                ..Default::default()
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_str_tpl_ref_3() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
                ---@class Component
                ---@class C: Component

                ---@class D: C
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@class A
                ---@class B

                ---@generic T: Component
                ---@param name `T`
                ---@return T
                local function new(name)
                    return name
                end

                local a = new(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"C\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"Component\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"D\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_str_tpl_ref_4() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
            ---@class C: string

            ---@class D: C
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
            ---@generic T: string
            ---@param name `T`
            ---@return T
            local function new(name)
                return name
            end

            local a = new(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"C\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"D\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_table_field_function_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_completion_with_kind(
            r#"
                ---@class T
                ---@field func fun(self:string) 注释注释

                ---@type T
                local t = {
                    <??>
                }
            "#,
            vec![VirtualCompletionItem {
                label: "func =".to_string(),
                kind: CompletionItemKind::PROPERTY,
                ..Default::default()
            }],
            CompletionTriggerKind::INVOKED,
        ));
        Ok(())
    }
    #[gtest]
    fn test_table_field_function_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_with_kind(
            r#"
                ---@class T
                ---@field func fun(self:string) 注释注释

                ---@type T
                local t = {
                    func = <??>
                }
            "#,
            vec![VirtualCompletionItem {
                label: "fun".to_string(),
                kind: CompletionItemKind::SNIPPET,
                label_detail: Some("(self)".to_string()),
            }],
            CompletionTriggerKind::INVOKED,
        ));
        Ok(())
    }

    #[gtest]
    fn test_issue_499() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_with_kind(
            r#"
                ---@class T
                ---@field func fun(a:string): string

                ---@type T
                local t = {
                    func = <??>
                }
            "#,
            vec![VirtualCompletionItem {
                label: "fun".to_string(),
                kind: CompletionItemKind::SNIPPET,
                label_detail: Some("(a)".to_string()),
            }],
            CompletionTriggerKind::INVOKED,
        ));
        Ok(())
    }

    #[gtest]
    fn test_name_completion_in_table_list_constructor() -> Result<()> {
        for source in [
            "aaa_value = 1\nlocal d = {\n    aaa<??>\n}",
            "aaa_value = 1\nlocal d = { 1, aaa<??> }",
            "aaa_value = 1\nlocal d = { key = aaa<??> }",
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let items = get_completion_items(&mut ws, source, CompletionTriggerKind::INVOKED)?;
            assert!(
                items.iter().any(|item| item.label == "aaa_value"),
                "{source:?}: {:?}",
                items.iter().map(|item| &item.label).collect::<Vec<_>>()
            );
        }
        Ok(())
    }

    #[gtest]
    fn test_enum_field_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@enum Enum
                local Enum = {
                    a = 1,
                }
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@param p Enum
                function func(p)
                    local x1 = p.<??>
                end
            "#,
            vec![],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_issue_502() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@param a { foo: { bar: number } }
                function buz(a) end
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                buz({
                    foo = {
                        b<??>
                    }
                })
            "#,
            vec![VirtualCompletionItem {
                label: "bar = ".to_string(),
                kind: CompletionItemKind::PROPERTY,
                ..Default::default()
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_class_function_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class C1
                ---@field on_add fun(a: string, b: string)
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@type C1
                local c1

                c1.on_add = <??>
            "#,
            vec![VirtualCompletionItem {
                label: "function(a, b) end".to_string(),
                kind: CompletionItemKind::FUNCTION,
                ..Default::default()
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_class_function_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class C1
                ---@field on_add fun(self: C1, a: string, b: string)
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@type C1
                local c1

                function c1:<??>()

                end
            "#,
            vec![VirtualCompletionItem {
                label: "on_add".to_string(),
                kind: CompletionItemKind::FUNCTION,
                label_detail: Some("(a, b)".to_string()),
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_class_function_3() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class (partial) SkillMutator
                ---@field on_add? fun(self: self, owner: string)

                ---@class (partial) SkillMutator.A
                ---@field on_add? fun(self: self, owner: string)
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@class (partial) SkillMutator.A
                local a
                a.on_add = <??>
            "#,
            vec![VirtualCompletionItem {
                label: "function(self, owner) end".to_string(),
                kind: CompletionItemKind::FUNCTION,
                ..Default::default()
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_class_function_4() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class (partial) SkillMutator
                ---@field on_add? fun(self: self, owner: string)

                ---@class (partial) SkillMutator.A
                ---@field on_add? fun(self: self, owner: string)
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@class (partial) SkillMutator.A
                local a
                function a:<??>()

                end

            "#,
            vec![VirtualCompletionItem {
                label: "on_add".to_string(),
                kind: CompletionItemKind::FUNCTION,
                label_detail: Some("(owner)".to_string()),
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_callback_completion_after_whitespace() -> Result<()> {
        for call in [
            "first(<??>",
            "first( <??>",
            "second(1,<??>",
            "second(1, <??>",
            "second(1,\n    <??>",
            "holder.callback = <??>",
            "holder.callback =\n    <??>",
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let source = format!(
                r#"
                ---@param callback fun(name: string, age: number): boolean
                local function first(callback) end

                ---@param n integer
                ---@param callback fun(name: string, age: number): boolean
                local function second(n, callback) end

                ---@class Holder
                ---@field callback fun(name: string, age: number): boolean

                ---@type Holder
                local holder

                {call}
                "#
            );
            let items = get_completion_items(&mut ws, &source, CompletionTriggerKind::INVOKED)?;
            assert!(
                items
                    .iter()
                    .any(|item| item.label == "function(name, age) end"),
                "{call:?}"
            );
        }
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_auto_require() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let mut emmyrc = ws.get_emmyrc();
        emmyrc.completion.auto_require_naming_convention = EmmyrcFilenameConvention::KeepClass;
        ws.update_emmyrc(emmyrc);
        ws.def_file(
            "map.lua",
            r#"
                ---@class Map
                local Map = {}

                return Map
            "#,
        );
        check!(ws.check_completion(
            r#"
                ma<??>
            "#,
            vec![VirtualCompletionItem {
                label: "Map".to_string(),
                kind: CompletionItemKind::MODULE,
                label_detail: Some("    (in map)".to_string()),
            }],
        ));
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_auto_require_table_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "aaaa.lua",
            r#"
                local export = {}

                ---@enum MapName
                export.MapName = {
                    A = 1,
                    B = 2,
                }

                return export
            "#,
        );
        ws.def_file(
            "bbbb.lua",
            r#"
                local export = {}

                ---@enum PA
                export.PA = {
                    A = 1,
                }

                return export
            "#,
        );
        check!(ws.check_completion(
            r#"
                mapn<??>
            "#,
            vec![VirtualCompletionItem {
                label: "MapName".to_string(),
                kind: CompletionItemKind::CLASS,
                label_detail: Some("    (in aaaa)".to_string()),
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_field_is_alias_function() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@alias ProxyHandler.Setter fun(raw: any)

                ---@class ProxyHandler
                ---@field set? ProxyHandler.Setter
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@class MHandler: ProxyHandler
                local MHandler

                MHandler.set = <??>
            "#,
            vec![VirtualCompletionItem {
                label: "function(raw) end".to_string(),
                kind: CompletionItemKind::FUNCTION,
                ..Default::default()
            }],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_namespace_base() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@namespace Reactive
            "#,
        );
        ws.def(
            r#"
                ---@namespace AlienSignals
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                ---@namespace <??>
            "#,
            vec![
                VirtualCompletionItem {
                    label: "AlienSignals".to_string(),
                    kind: CompletionItemKind::MODULE,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "Reactive".to_string(),
                    kind: CompletionItemKind::MODULE,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));

        check!(ws.check_completion_with_kind(
            r#"
                ---@namespace Reactive
                ---@namespace <??>
            "#,
            vec![],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));

        check!(ws.check_completion_with_kind(
            r#"
                ---@namespace Reactive
                ---@using <??>
            "#,
            vec![VirtualCompletionItem {
                label: "using AlienSignals".to_string(),
                kind: CompletionItemKind::MODULE,
                ..Default::default()
            }],
            CompletionTriggerKind::INVOKED,
        ));
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_auto_require_field_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        // After an explicit module return declaration, the stable surface is no longer distinguished.
        ws.def_file(
            "AAA.lua",
            r#"
                local function map()
                end
                return {
                    map = map,
                }
            "#,
        );
        check!(ws.check_completion(
            r#"
                map<??>
            "#,
            vec![VirtualCompletionItem {
                label: "map".to_string(),
                kind: CompletionItemKind::FUNCTION,
                label_detail: Some("    (in AAA)".to_string()),
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_issue_558() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "AAA.lua",
            r#"
                    ---@class ability
                    ---@field t abilityType

                    ---@enum (key) abilityType
                    local abilityType = {
                        passive = 1,
                    }

                    ---@param a ability
                    function test(a)

                    end
            "#,
        );
        check!(ws.check_completion(
            r#"
                test({
                    t = <??>
                })
            "#,
            vec![VirtualCompletionItem {
                label: "\"passive\"".to_string(),
                kind: CompletionItemKind::ENUM_MEMBER,
                ..Default::default()
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_index_key_alias() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Attribute
            ---@class index_alias: Attribute
            ---@overload fun(name: string)
            "#,
        );
        check!(ws.check_completion(
            r#"
                local export = {
                    [1] = 1, ---@[index_alias("nameX")]
                }

                export.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "nameX".to_string(),
                kind: CompletionItemKind::CONSTANT,
                ..Default::default()
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_issue_572() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion(
            r#"
                ---@class A
                ---@field optional_num number?
                local a = {}

                function a:set()
                end

                --- @class B : A
                local b = {}

                function b:set()
                    self.optional_num = 2
                end
                b.<??>
            "#,
            vec![
                VirtualCompletionItem {
                    label: "optional_num".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "set".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("(self) -> nil".to_string()),
                },
            ],
        ));
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_file_start() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_completion(
            "table<??>",
            vec![VirtualCompletionItem {
                label: "table".to_string(),
                kind: CompletionItemKind::CLASS,
                ..Default::default()
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_field_index_function() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"
                ---@class A<T>
                ---@[index_alias("next")]
                ---@field [1] fun()
                A = {}
            "#,
        );
        // Test index member alias syntax
        check!(ws.check_completion(
            r#"
                A.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "next".to_string(),
                kind: CompletionItemKind::FUNCTION,
                label_detail: Some("()".to_string()),
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_private_config() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let mut emmyrc = ws.get_emmyrc();
        emmyrc.doc.private_name = vec!["_*".to_string()];
        ws.update_emmyrc(emmyrc);
        ws.def(
            r#"
                ---@class A
                ---@field _abc number
                ---@field _next fun()
                A = {}
            "#,
        );
        check!(ws.check_completion(
            r#"
                ---@type A
                local a
                a.<??>
            "#,
            vec![],
        ));
        check!(ws.check_completion(
            r#"
                A.<??>
            "#,
            vec![
                VirtualCompletionItem {
                    label: "_abc".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "_next".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_require_private() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let mut emmyrc = ws.get_emmyrc();
        emmyrc.doc.private_name = vec!["_*".to_string()];
        ws.update_emmyrc(emmyrc);
        ws.def_file(
            "a.lua",
            r#"
                ---@class A
                ---@field _next fun()
                local A = {}

                return {
                    A = A,
                }
            "#,
        );
        check!(ws.check_completion(
            r#"
                local A = require("a").A
                A.<??>
            "#,
            vec![],
        ));
        Ok(())
    }

    #[gtest]
    fn test_doc_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        let mut emmyrc = Emmyrc::default();
        emmyrc.doc.syntax = DocSyntax::Rst;
        ws.analysis.update_config(emmyrc.into());

        ws.def_file(
            "mod_empty.lua",
            r#"
            "#,
        );

        ws.def_file(
            "mod_with_class.lua",
            r#"
                --- @class mod_with_class.Cls
                --- @class mod_with_class.ns1.ns2.Cls
            "#,
        );

        ws.def_file(
            "mod_with_class_and_def.lua",
            r#"
                local ns = {}

                --- @class mod_with_class_and_def.Cls
                ns.Cls = {}

                function ns.foo() end

                return ns
            "#,
        );

        ws.def_file(
            "mod_with_sub_mod.lua",
            r#"
                GLOBAL = 0
                return {
                    x = 1
                }
            "#,
        );

        ws.def_file(
            "mod_with_sub_mod/sub_mod.lua",
            r#"
                return {
                    foo = 1,
                    bar = function() end,
                }
            "#,
        );

        ws.def_file(
            "cls.lua",
            r#"
                --- @class Foo
                --- @field x integer
                --- @field [1] string
            "#,
        );

        check!(ws.check_completion(
            r#"
                --- :lua:obj:`<??>`

                return {
                    foo = 0
                }
            "#,
            vec![
                VirtualCompletionItem {
                    label: "mod_with_class_and_def".to_string(),
                    kind: CompletionItemKind::MODULE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "mod_with_class".to_string(),
                    kind: CompletionItemKind::MODULE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "GLOBAL".to_string(),
                    kind: CompletionItemKind::CONSTANT,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "mod_with_class_and_def".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "foo".to_string(),
                    kind: CompletionItemKind::CONSTANT,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "mod_with_class".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "cls".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "mod_empty".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "mod_with_sub_mod".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
            ],
        ));

        check!(ws.check_completion(r"--- :lua:obj:`mod_empty.<??>`", vec![]));

        check!(ws.check_completion(
            r"--- :lua:obj:`mod_with_class.<??>`",
            vec![
                VirtualCompletionItem {
                    label: "Cls".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "ns1".to_string(),
                    kind: CompletionItemKind::MODULE,
                    label_detail: None,
                },
            ],
        ));

        check!(ws.check_completion(
            r"--- :lua:obj:`mod_with_class.ns1.<??>`",
            vec![VirtualCompletionItem {
                label: "ns2".to_string(),
                kind: CompletionItemKind::MODULE,
                label_detail: None,
            }],
        ));

        check!(ws.check_completion(
            r"--- :lua:obj:`mod_with_class.ns1.ns2.<??>`",
            vec![VirtualCompletionItem {
                label: "Cls".to_string(),
                kind: CompletionItemKind::CLASS,
                label_detail: None,
            }],
        ));

        check!(ws.check_completion(
            r"--- :lua:obj:`mod_with_class_and_def.<??>`",
            vec![
                VirtualCompletionItem {
                    label: "Cls".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "foo".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                },
            ],
        ));

        check!(ws.check_completion(
            r"--- :lua:obj:`mod_with_sub_mod.<??>`",
            vec![
                VirtualCompletionItem {
                    label: "sub_mod".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::CONSTANT,
                    label_detail: None,
                },
            ],
        ));

        check!(ws.check_completion(
            r"--- :lua:obj:`mod_with_sub_mod.sub_mod.<??>`",
            vec![
                VirtualCompletionItem {
                    label: "bar".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                },
                VirtualCompletionItem {
                    label: "foo".to_string(),
                    kind: CompletionItemKind::CONSTANT,
                    label_detail: None,
                },
            ],
        ));

        check!(ws.check_completion(
            r"--- :lua:obj:`Foo.<??>`",
            vec![
                VirtualCompletionItem {
                    label: "[1]".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_doc_completion_in_members() -> Result<()> {
        let make_ws = || {
            let mut ws = ProviderVirtualWorkspace::new();

            let mut emmyrc = Emmyrc::default();
            emmyrc.doc.syntax = DocSyntax::Rst;
            ws.analysis.update_config(emmyrc.into());
            ws
        };

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- @class Foo
                --- @field x integer
                local Foo = {}

                --- :lua:obj:`<??>`
                Foo.y = 0
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "y".to_string(),
                    kind: CompletionItemKind::CONSTANT,
                    label_detail: None,
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- @class Foo
                --- @field x integer
                local Foo = {}

                --- :lua:obj:`<??>`
                Foo.y = function() end
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "y".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- @class Foo
                --- @field x integer
                local Foo = {}

                --- :lua:obj:`<??>`
                function Foo.y() end
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "y".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- @class Foo
                --- @field x integer
                local Foo = {}

                --- :lua:obj:`<??>`
                function Foo:y() end
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "y".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("(self)".to_string()),
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- @class Foo
                --- @field x integer
                local Foo = {
                    --- :lua:obj:`<??>`
                    y = 0
                }
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "y".to_string(),
                    kind: CompletionItemKind::CONSTANT,
                    label_detail: None,
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- @class Foo
                --- @field x integer
                local Foo = {
                    --- :lua:obj:`<??>`
                    y = function() end
                }
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "y".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- @class Foo
                --- @field x integer
                local Foo = {}

                function Foo:init()
                    --- :lua:obj:`<??>`
                    self.y = 0
                end
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Foo".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "x".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "y".to_string(),
                    kind: CompletionItemKind::CONSTANT,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "init".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("(self) -> nil".to_string()),
                },
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_doc_completion_myst_empty() -> Result<()> {
        let make_ws = || {
            let mut ws = ProviderVirtualWorkspace::new();
            let mut emmyrc = Emmyrc::default();
            emmyrc.doc.syntax = DocSyntax::Myst;
            ws.analysis.update_config(emmyrc.into());

            ws.def_file(
                "a.lua",
                r#"
                ---@class A
            "#,
            );

            ws
        };

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- {lua:obj}<??>``...
            "#,
            vec![],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- {lua:obj}`<??>`...
            "#,
            vec![
                VirtualCompletionItem {
                    label: "A".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "a".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- {lua:obj}``<??>...
            "#,
            vec![],
        ));

        // donot support this now
        // let mut ws = make_ws();
        // check!(ws.check_completion(
        //     r#"
        //         --- {lua:obj}`<??>...
        //     "#,
        //     vec![
        //         VirtualCompletionItem {
        //             label: "A".to_string(),
        //             kind: CompletionItemKind::CLASS,
        //             label_detail: None,
        //         },
        //         VirtualCompletionItem {
        //             label: "a".to_string(),
        //             kind: CompletionItemKind::FILE,
        //             label_detail: None,
        //         },
        //         VirtualCompletionItem {
        //             label: "virtual_0".to_string(),
        //             kind: CompletionItemKind::FILE,
        //             label_detail: None,
        //         },
        //     ],
        // ));

        Ok(())
    }

    #[gtest]
    fn test_doc_completion_rst_empty() -> Result<()> {
        let make_ws = || {
            let mut ws = ProviderVirtualWorkspace::new();
            let mut emmyrc = Emmyrc::default();
            emmyrc.doc.syntax = DocSyntax::Rst;
            ws.analysis.update_config(emmyrc.into());

            ws.def_file(
                "a.lua",
                r#"
                ---@class A
            "#,
            );

            ws
        };

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- :lua:obj:<??>``...
            "#,
            vec![],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- :lua:obj:`<??>`...
            "#,
            vec![
                VirtualCompletionItem {
                    label: "A".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "a".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- :lua:obj:``<??>...
            "#,
            vec![],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- :lua:obj:`<??>...
            "#,
            vec![
                VirtualCompletionItem {
                    label: "A".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "a".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_doc_completion_rst_default_role_empty() -> Result<()> {
        let make_ws = || {
            let mut ws = ProviderVirtualWorkspace::new();
            let mut emmyrc = Emmyrc::default();
            emmyrc.doc.syntax = DocSyntax::Rst;
            emmyrc.doc.rst_default_role = Some("lua:obj".to_string());
            ws.analysis.update_config(emmyrc.into());

            ws.def_file(
                "a.lua",
                r#"
                ---@class A
            "#,
            );

            ws
        };

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- <??>``...
            "#,
            vec![],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- `<??>`...
            "#,
            vec![
                VirtualCompletionItem {
                    label: "A".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "a".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
            ],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- ``<??>...
            "#,
            vec![],
        ));

        let mut ws = make_ws();
        check!(ws.check_completion(
            r#"
                --- `<??>...
            "#,
            vec![
                VirtualCompletionItem {
                    label: "A".to_string(),
                    kind: CompletionItemKind::CLASS,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "a".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    label_detail: None,
                },
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_issue_646() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Base
            ---@field a string
            "#,
        );
        check!(ws.check_completion(
            r#"
            ---@generic T: Base
            ---@param file T
            function dirname(file)
                file.<??>
            end
            "#,
            vec![VirtualCompletionItem {
                label: "a".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            },],
        ));
        Ok(())
    }

    // M3 batch 4 retirement: env/desc/auto_require/generic/overload/enum/keyof completions depend on the old DbIndex provider; see migration notes §M3.
    #[gtest]
    fn test_colon_member_completion_after_method_trigger() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
            ---@class B
            local B = {}
            function B:one()
                return self
            end

            do
                B:one():<??>
            end
            "#,
            CompletionTriggerKind::TRIGGER_CHARACTER,
        )?;

        let item = items
            .iter()
            .find(|item| item.label == "one")
            .ok_or_else(|| format!("completion item `one` not found in {items:?}"))
            .or_fail()?;
        verify_eq!(item.kind, Some(CompletionItemKind::FUNCTION))?;

        Ok(())
    }

    #[gtest]
    fn test_colon_member_completion_before_scope_boundaries() -> Result<()> {
        let cases = [
            (
                "before end",
                r#"
                do
                    B:one():<??>
                end
                "#,
            ),
            (
                "before else",
                r#"
                if true then
                    B:one():<??>
                else
                end
                "#,
            ),
            (
                "before elseif",
                r#"
                if true then
                    B:one():<??>
                elseif false then
                end
                "#,
            ),
            (
                "before until",
                r#"
                repeat
                    B:one():<??>
                until true
                "#,
            ),
            (
                "before then",
                r#"
                if B:one():<??> then
                end
                "#,
            ),
            (
                "before while do",
                r#"
                while B:one():<??> do
                end
                "#,
            ),
            (
                "before numeric for comma",
                r#"
                for i = B:one():<??>, 10 do
                end
                "#,
            ),
            (
                "before numeric for do",
                r#"
                for i = 1, B:one():<??> do
                end
                "#,
            ),
            (
                "before generic for do",
                r#"
                for _, v in B:one():<??> do
                end
                "#,
            ),
        ];
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class B
                B = {}
                function B:one()
                    return self
                end
        "#,
        );

        for (name, block) in cases {
            let items =
                get_completion_items(&mut ws, block, CompletionTriggerKind::TRIGGER_CHARACTER)?;

            let item = items
                .iter()
                .find(|item| item.label == "one")
                .ok_or_else(|| format!("completion item `one` not found in {name}: {items:?}"))
                .or_fail()?;
            verify_eq!(item.kind, Some(CompletionItemKind::FUNCTION))?;
        }

        Ok(())
    }

    #[gtest]
    fn test_see_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Meep
            "#,
        );
        check!(ws.check_completion(
            r#"
            --- @see M<??>
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Meep".to_string(),
                    kind: CompletionItemKind::CLASS,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "virtual_1".to_string(),
                    kind: CompletionItemKind::FILE,
                    ..Default::default()
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_generic_extends_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "std.lua",
            r#"
                ---@alias std.type
                ---| "nil"
                ---| "number"
            "#,
        );
        ws.def(
            r#"
                ---@generic TP: std.type | table
                ---@param tp `TP`|TP
                function is_type(tp)
                end
            "#,
        );
        check!(ws.check_completion_with_kind(
            r#"
                is_type(<??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"nil\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"number\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER,
        ));
        Ok(())
    }

    #[gtest]
    fn test_generic_partial() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
        ---@alias Partial<T> { [P in keyof T]?: T[P]; }
        "#,
        );
        check!(ws.check_completion(
            r#"
            ---@class AA
            ---@field a string
            ---@field b number

            ---@type Partial<AA>
            local a = {}
            a.<??>
            "#,
            vec![
                VirtualCompletionItem {
                    label: "a".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "b".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    ..Default::default()
                }
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_intersection_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Matchers<T>

            ---@class Inverse<T>
            ---@field negate T

            ---@class Assertions<T>: Matchers<T> & Inverse<T>
        "#,
        );
        check!(ws.check_completion(
            r#"
            ---@type Assertions<number>
            local t
            t.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "negate".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            },],
        ));
        Ok(())
    }

    #[gtest]
    fn test_super_generic() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion(
            r#"
            ---@class box<T>: T

            ---@class AAA
            ---@field a number

            ---@type box<AAA>
            local a = {}
            a.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "a".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            },],
        ));
        Ok(())
    }

    #[gtest]
    fn test_keyof_enum() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion(
            r#"
            ---@enum A
            local styles = {
                reset = 1
            }

            ---@type table<keyof A, string>
            local t
            t.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "reset".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            },],
        ));
        Ok(())
    }

    #[gtest]
    fn test_generic_constraint() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@alias std.RawGet<T, K> unknown

            ---@generic T, K extends keyof T
            ---@param object T
            ---@param key K
            ---@return std.RawGet<T, K>
            function pick(object, key)
            end

            ---@class Person
            ---@field age integer
        "#,
        );

        check!(ws.check_completion_with_kind(
            r#"
            ---@type Person
            local person

            pick(person, <??>)
            "#,
            vec![VirtualCompletionItem {
                label: "\"age\"".to_string(),
                kind: CompletionItemKind::ENUM_MEMBER,
                ..Default::default()
            },],
            CompletionTriggerKind::TRIGGER_CHARACTER
        ),);
        Ok(())
    }

    #[gtest]
    fn test_generic_constraint_inline_object_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@generic T, K extends keyof T
            ---@param object T
            ---@param key K
            function pick(object, key)
            end
            "#,
        );

        check!(ws.check_completion_with_kind(
            r#"
            pick({ foo = 1, bar = 2 }, <??>)
            "#,
            vec![
                VirtualCompletionItem {
                    label: "\"bar\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "\"foo\"".to_string(),
                    kind: CompletionItemKind::ENUM_MEMBER,
                    ..Default::default()
                },
            ],
            CompletionTriggerKind::TRIGGER_CHARACTER
        ));

        Ok(())
    }

    #[gtest]
    fn test_function_generic_value_is_nil() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Expect
            ---@overload fun<T>(actual: T): Assertion<T>

            ---@class Assertion<T>
            ---@field toBe fun(self: self)

            ---@type table
            GTable = {}
            "#,
        );

        check!(ws.check_completion_with_kind(
            r#"
            ---@type Expect
            local expect = {}

            expect(GTable["a"]):<??>
            "#,
            vec![VirtualCompletionItem {
                label: "toBe".to_string(),
                kind: CompletionItemKind::FUNCTION,
                label_detail: Some("()".to_string()),
            },],
            CompletionTriggerKind::TRIGGER_CHARACTER
        ));

        Ok(())
    }

    #[gtest]
    fn test_module_return_signature() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "test.lua",
            r#"
            local function processError()
                return 1
            end
            return processError
            "#,
        );

        check!(ws.check_completion_with_kind(
            r#"
            processError<??>
            "#,
            vec![VirtualCompletionItem {
                label: "processError".to_string(),
                kind: CompletionItemKind::FUNCTION,
                label_detail: Some("    (in test)".to_string()),
            }],
            CompletionTriggerKind::INVOKED
        ));

        Ok(())
    }

    #[gtest]
    fn test_alias_member_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion(
            r#"
                ---@class Foo
                ---@field x number

                ---@alias FooAlias Foo

                ---@type FooAlias
                local foo
                foo.<??>
            "#,
            vec![VirtualCompletionItem {
                label: "x".to_string(),
                kind: CompletionItemKind::VARIABLE,
                ..Default::default()
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_member_completion_of_a_class_table_from_another_file() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "lib.lua",
            "---@class LibClass\nLib = {}\nfunction Lib.start() end\nLib.version = 1\n",
        );
        for (source, expected) in [
            ("io.<??>", "open"),
            ("string.<??>", "format"),
            ("Lib.<??>", "start"),
        ] {
            let items = get_completion_items(&mut ws, source, CompletionTriggerKind::INVOKED)?;
            assert!(
                items.iter().any(|item| item.label == expected),
                "{source}: {:?}",
                items.iter().map(|item| &item.label).collect::<Vec<_>>()
            );
        }
        Ok(())
    }

    #[gtest]
    fn test_member_completion_merges_stdlib_with_workspace_class() -> Result<()> {
        // (global module name, a member declared by the stdlib module)
        let modules = [
            ("os", "date"),
            ("table", "insert"),
            ("math", "abs"),
            ("io", "open"),
            ("package", "searchpath"),
            ("coroutine", "create"),
            ("debug", "traceback"),
            ("utf8", "len"),
            // The stdlib class has the same name as the global here.
            ("string", "format"),
        ];
        for with_assignment in [false, true] {
            let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
            let mut sources = Vec::new();
            for (module, _) in modules {
                let mut source =
                    format!("---@meta\n---@class {module}\n---@field custom_extra fun(): string\n");
                if with_assignment {
                    source.push_str(&format!("\n---@type {module}\n{module} = {{}}\n"));
                }
                ws.def_file(&format!("{module}.lua"), &source);
                sources.push((module, source));
            }

            for ((module, std_member), (_, source)) in modules.into_iter().zip(sources) {
                let items = get_completion_items(
                    &mut ws,
                    &format!("{module}.<??>"),
                    CompletionTriggerKind::INVOKED,
                )?;
                let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
                for expected in [std_member, "custom_extra"] {
                    assert!(
                        labels.contains(&expected),
                        "missing {expected} after `{module}.` \
                         (assignment: {with_assignment})\nstub:\n{source}\nlabels: {labels:?}"
                    );
                }
            }
        }
        Ok(())
    }

    #[gtest]
    fn test_doc_alias_type_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "alias.lua",
            "---@alias FooAlias Foo
---@class Foo
---@field x number",
        );
        check!(ws.check_completion(
            r#"
                ---@type FooAl<??>
            "#,
            vec![VirtualCompletionItem {
                label: "FooAlias".to_string(),
                kind: CompletionItemKind::STRUCT,
                ..Default::default()
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_intra_doc_link_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "widget.lua",
            "---@class Widget
---@field name string",
        );
        check!(ws.check_completion(
            r#"
                --- See [`Wid<??>`].
            "#,
            vec![
                VirtualCompletionItem {
                    label: "Widget".to_string(),
                    kind: CompletionItemKind::CLASS,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "virtual_0".to_string(),
                    kind: CompletionItemKind::FILE,
                    ..Default::default()
                },
                VirtualCompletionItem {
                    label: "widget".to_string(),
                    kind: CompletionItemKind::FILE,
                    ..Default::default()
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_intra_doc_link_member_completion() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "types.lua",
            "---@class Widget
---@field name string",
        );
        ws.def_file(
            "fio.lua",
            r#"
local fio = {}
function fio.open() end
return fio
"#,
        );
        ws.def_file(
            "globals.lua",
            r#"
g_config = {}
function g_config.get() end
"#,
        );

        for (block, expected) in [
            (
                r#"
                    --- See [`Widget.n<??>`].
                "#,
                vec![VirtualCompletionItem {
                    label: "name".to_string(),
                    kind: CompletionItemKind::VARIABLE,
                    ..Default::default()
                }],
            ),
            (
                r#"
                    --- See [`fio.<??>`].
                "#,
                vec![VirtualCompletionItem {
                    label: "open".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                }],
            ),
            (
                r#"
                    --- See [`g_config.<??>`].
                "#,
                vec![VirtualCompletionItem {
                    label: "get".to_string(),
                    kind: CompletionItemKind::FUNCTION,
                    label_detail: Some("()".to_string()),
                }],
            ),
        ] {
            check!(ws.check_completion(block, expected), "block: {block}");
        }
        Ok(())
    }

    #[gtest]
    fn cross_file_enum_definition_members_complete() -> Result<()> {
        for (helper, definition) in [
            ("", "---@enum Choice\nchoice = { first = 13 }\n"),
            (
                "---@generic T\n---@param entries T\n---@return T\nfunction makeEnum(entries) end\n",
                "---@enum Choice\nchoice = makeEnum { first = 13 }\n",
            ),
            (
                "function makeEnum(entries) end\n",
                "---@enum Choice\nchoice = makeEnum { first = 13 }\n",
            ),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            if !helper.is_empty() {
                ws.def_file("helper.lua", helper);
            }
            ws.def_file("defs.lua", definition);
            let items =
                get_completion_items(&mut ws, "choice.<??>", CompletionTriggerKind::INVOKED)?;
            let item = items
                .iter()
                .find(|item| item.label == "first")
                .unwrap_or_else(|| panic!("{definition}: {items:?}"));
            assert_eq!(item.kind, Some(CompletionItemKind::CONSTANT));
        }
        Ok(())
    }

    #[gtest]
    fn member_assigned_enum_and_class_definition_members_complete() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        for (source, expected) in [
            (
                r#"local registry = {}
---@enum Choice
registry.Choice = {
    first = 13,
}
registry.Choice.<??>
"#,
                "first",
            ),
            (
                r#"local registry = {}
---@class Entry
registry.Entry = {
    name = "entry",
}
registry.Entry.<??>
"#,
                "name",
            ),
        ] {
            let items = get_completion_items(&mut ws, source, CompletionTriggerKind::INVOKED)?;
            assert!(
                items.iter().any(|item| item.label == expected),
                "{source}: {items:?}"
            );
        }
        for (definition, source, expected) in [
            (
                r#"local registry = {}
---@enum Choice
registry.Choice = {
    first = 13,
}
return registry
"#,
                "local registry = require('defs')\nregistry.Choice.<??>\n",
                "first",
            ),
            (
                r#"local registry = {}
---@class Entry
registry.Entry = {
    name = "entry",
}
return registry
"#,
                "local registry = require('defs')\nregistry.Entry.<??>\n",
                "name",
            ),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            ws.def_file("defs.lua", definition);
            let items = get_completion_items(&mut ws, source, CompletionTriggerKind::INVOKED)?;
            assert!(
                items.iter().any(|item| item.label == expected),
                "{source}: {items:?}"
            );
        }
        Ok(())
    }
}
