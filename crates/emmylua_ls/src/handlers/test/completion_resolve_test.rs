#[cfg(test)]
mod tests {
    use crate::handlers::test_lib::{
        ProviderVirtualWorkspace, VirtualCompletionResolveItem, check,
    };
    use googletest::prelude::*;

    #[gtest]
    fn test_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        check!(ws.check_completion_resolve(
            r#"
                ---@overload fun(event: "AAA", callback: fun(trg: string, data: number)): number
                ---@overload fun(event: "BBB", callback: fun(trg: string, data: string)): string
                ---@param event string
                ---@param callback fun(trg: string, data: number)
                ---@return number
                local function test(event, callback)
                    if event == "" then
                    end
                end

                test<??>
            "#,
            VirtualCompletionResolveItem {
                detail:
                    "local function test(event: string, callback: fun(trg: string, data: number)) -> number (+2 overloads)"
                        .to_string(),
                documentation: None,
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        check!(ws.check_completion_resolve(
            r#"
                ---@class Hover.Test2
                ---@field event fun(event: "游戏-初始化")
                ---@field event fun(event: "游戏-恢复", key: string)
                local Test2 = {}

                Test2.<??>
            "#,
            VirtualCompletionResolveItem {
                detail: "(field) Test2.event(event: \"游戏-初始化\") (+1 overloads)".to_string(),
                documentation: None,
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_table_field_function_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_resolve(
            r#"
                ---@class T
                ---@field func fun(self:string) 注释注释

                ---@type T
                local t = {
                    <??>
                }
            "#,
            VirtualCompletionResolveItem {
                detail: "(field) T.func(self: string)".to_string(),
                documentation: Some("\n注释注释".to_string()),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_table_field_function_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_resolve(
            r#"
                ---@class T
                ---@field func fun(self: T) 注释注释

                ---@type T
                local t = {
                    <??>
                }
            "#,
            VirtualCompletionResolveItem {
                detail: "(method) T:func()".to_string(),
                documentation: Some("\n注释注释".to_string()),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_intersection() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class Matchers<T>
            ---@field toBe fun(self: Assertion<T>, expected: any) -- 测试

            ---@class Inverse<T>
            ---@field not_ T

            ---@class Assertion<T>: Matchers<T>
        "#,
        );
        check!(ws.check_completion_resolve(
            r#"

            ---@type Assertion<any>
            local expect
            expect:<??>
            "#,
            VirtualCompletionResolveItem {
                detail: "(method) Matchers:toBe(expected: any)".to_string(),
                documentation: Some("\n测试".to_string()),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_version_visibility() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@meta
                CO = {}

                --- @version 5.1, JIT
                ---
                --- 5.1/jit
                --- @return thread?
                --- @nodiscard
                function CO.running() end

                --- @version > 5.2
                --- 5.2+
                --- @return thread, boolean
                --- @nodiscard
                function CO.running() end
                "#,
        );
        check!(ws.check_completion_resolve(
            r#"
            CO.running<??>
            "#,
            VirtualCompletionResolveItem {
                detail: "function CO.running() -> thread, boolean".to_string(),
                documentation: Some("\n5.2+".to_string()),
            },
        ));
        Ok(())
    }

    // A module table can have a runtime function that shares its key with a class
    // `@field`; resolving `M.fn` must use the runtime declaration's documentation.
    #[gtest]
    fn test_module_function_preferred_over_same_named_class_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "uuid.lua",
            r#"
                ---@class uuid
                ---@field bin fun(self: uuid): string Object bin method.

                local uuid = {}

                ---Module bin function.
                ---@return string
                function uuid.bin() end

                return uuid
            "#,
        );
        check!(ws.check_completion_resolve(
            r#"
                local uuid = require('uuid')
                uuid.<??>
            "#,
            VirtualCompletionResolveItem {
                detail: "function uuid.bin() -> string".to_string(),
                documentation: Some("\nModule bin function.".to_string()),
            },
        ));
        Ok(())
    }

    // Direct class-table access (`M.`) also uses the runtime declaration.
    #[gtest]
    fn test_class_table_function_preferred_over_same_named_class_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_resolve(
            r#"
                ---@class uuid
                ---@field bin fun(self: uuid): string Object bin method.

                local uuid = {}

                ---Module bin function.
                ---@return string
                function uuid.bin() end

                uuid.<??>
            "#,
            VirtualCompletionResolveItem {
                detail: "function uuid.bin() -> string".to_string(),
                documentation: Some("\nModule bin function.".to_string()),
            },
        ));
        Ok(())
    }

    // Access through an instance keeps the declared `@field` documentation.
    #[gtest]
    fn test_instance_field_kept_over_same_named_runtime_function() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_resolve(
            r#"
                ---@class uuid
                ---@field bin fun(self: uuid): string Object bin method.

                local uuid = {}

                ---Module bin function.
                ---@return string
                function uuid.bin() end

                ---@type uuid
                local u
                u.<??>
            "#,
            VirtualCompletionResolveItem {
                detail: "(method) uuid:bin() -> string".to_string(),
                documentation: Some("\nObject bin method.".to_string()),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_quoted_field_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_completion_resolve(
            r#"
                ---@class tarantool
                ---@field ["package"] string The package name.

                ---@type tarantool
                local t = {}
                t.<??>
            "#,
            VirtualCompletionResolveItem {
                detail: "(field) package: string".to_string(),
                documentation: Some("\nThe package name.".to_string()),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_field_signature_in_completion_documentation() -> Result<()> {
        use crate::context::ClientId;
        use crate::handlers::completion::{completion, completion_resolve};
        use lsp_types::{CompletionResponse, CompletionTriggerKind, Documentation, Position};
        use tokio_util::sync::CancellationToken;

        let mut ws = ProviderVirtualWorkspace::new();
        ws.def("---@class Foo\n---对象说明。\n---@field ready fun(self: Foo): boolean");
        let file = ws.def("---@type Foo\nlocal o = {}\no.");
        let response = completion(
            &ws.analysis,
            file,
            Position::new(2, 2),
            CompletionTriggerKind::INVOKED,
            CancellationToken::new(),
        )
        .or_fail()?;
        let items = match response {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items,
        };
        let item = items
            .into_iter()
            .find(|item| item.label == "ready")
            .or_fail()?;
        let signature = "(method) Foo:ready() -> boolean";
        for (client, expected) in [
            (ClientId::VSCode, "\n对象说明。"),
            (
                ClientId::Other,
                "\n```lua\n(method) Foo:ready() -> boolean\n```\n\n对象说明。",
            ),
        ] {
            let resolved = completion_resolve(&ws.analysis, item.clone(), client);
            verify_eq!(resolved.detail.as_deref(), Some(signature))?;
            let Some(Documentation::MarkupContent(doc)) = resolved.documentation else {
                return fail!("missing completion documentation");
            };
            verify_eq!(doc.value, expected)?;
        }
        Ok(())
    }
}
