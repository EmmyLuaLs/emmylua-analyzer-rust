#[cfg(test)]
mod tests {
    use emmylua_code_analysis::{DocSyntax, Emmyrc, EmmyrcFilenameConvention};
    use googletest::prelude::*;
    use lsp_types::{
        CompletionItem, CompletionItemKind, CompletionResponse, CompletionTriggerKind,
    };
    use tokio_util::sync::CancellationToken;

    use crate::handlers::{
        completion::completion,
        test_lib::{ProviderVirtualWorkspace, VirtualCompletionItem, check},
    };

    fn get_completion_items(
        ws: &mut ProviderVirtualWorkspace,
        block_str: &str,
        trigger_kind: CompletionTriggerKind,
    ) -> Result<Vec<CompletionItem>> {
        let (content, position) = ProviderVirtualWorkspace::handle_file_content(block_str)?;
        let file_id = ws.def(&content);
        let result = completion(
            &ws.analysis,
            file_id,
            position,
            trigger_kind,
            CancellationToken::new(),
        )
        .ok_or("failed to get completion")
        .or_fail()?;

        Ok(match result {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items,
        })
    }

    #[gtest]
    fn test_member_completion_skips_nonmatching_candidates() -> Result<()> {
        for (prefix, expected) in [
            (
                "",
                vec![
                    "train",
                    "current_surface",
                    "select_count",
                    "current_network_id",
                ],
            ),
            ("c", vec!["current_surface", "current_network_id"]),
            ("current_n", vec!["current_network_id"]),
            ("select", vec!["select_count"]),
            ("missing", vec![]),
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let code = format!(
                r#"
                ---@class KnownTrain
                ---@field train table
                ---@field current_surface integer
                ---@field select_count integer
                ---@field current_network_id integer?
                ---@param new_known_train KnownTrain
                local function edit(new_known_train)
                    new_known_train.{prefix}<??> = 1
                end
                "#
            );
            for _ in 0..2 {
                let items = get_completion_items(&mut ws, &code, CompletionTriggerKind::INVOKED)?;
                let mut labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
                labels.sort_unstable();
                let mut expected_sorted = expected.clone();
                expected_sorted.sort_unstable();
                assert_eq!(labels, expected_sorted, "prefix {prefix:?}");
            }
        }
        Ok(())
    }

    #[gtest]
    fn test_member_completion_skips_nonmatching_methods() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let items = get_completion_items(
            &mut ws,
            r#"
            ---@class Train
            ---@field activate fun(self: Train)
            ---@field current_network_id integer
            ---@field connect fun(self: Train)
            ---@field stop fun(self: Train)
            ---@field cancel fun(self: Train)
            ---@param train Train
            local function edit(train)
                train:c<??>
            end
            "#,
            CompletionTriggerKind::INVOKED,
        )?;
        let mut labels: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
        labels.sort_unstable();
        assert_eq!(labels, ["cancel", "connect"]);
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
}
