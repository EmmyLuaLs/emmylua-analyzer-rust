#[cfg(test)]
mod tests {
    use crate::handlers::hover::hover;
    use crate::handlers::test_lib::{ProviderVirtualWorkspace, VirtualHoverResult, check};
    use googletest::prelude::*;
    use lsp_types::HoverContents;

    #[gtest]
    fn flags_hover_decomposes_combinations() -> Result<()> {
        for initializer in ["5", "Seg.A | Seg.C"] {
            let mut ws = ProviderVirtualWorkspace::new();
            check!(ws.check_hover(
                &format!("---@enum (flags) Seg\nlocal Seg = {{ A = 1, C = 4, All = 5 }}\n---@type Seg\nlocal ma<??>sk = {initializer}"),
                VirtualHoverResult {
                    value: concat!(
                        "```lua\nlocal mask: Seg = 5  -- Seg.A | Seg.C\n```\n\n---\n\n",
                        "| Flag | Mask | State |\n| :--- | ---: | :--- |",
                        "\n| `A` | 1 | **true** |\n| `C` | 4 | **true** |\n| `All` | 5 | **true** |"
                    ).to_string(),
                },
            ));
        }
        Ok(())
    }

    #[gtest]
    fn test_hover_generic_index_signature_and_named_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
            ---@class Base<K, V>
            ---@field [K] V
            ---@class Record: Base<integer, string>
            ---@field integer boolean

            ---@type Record
            local <??>value"#,
            VirtualHoverResult {
                value: "```lua\nlocal value: Record {\n    integer: boolean,\n    [integer]: string,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    fn dedent(input: &str) -> String {
        let lines: Vec<&str> = input.lines().collect();
        let mut min_indent = usize::MAX;
        for line in &lines {
            if line.trim().is_empty() {
                continue;
            }
            let indent = line.chars().take_while(|c| *c == ' ').count();
            min_indent = min_indent.min(indent);
        }
        if min_indent == usize::MAX {
            return String::new();
        }
        let mut out = String::new();
        for (i, line) in lines.iter().enumerate() {
            let trimmed = if line.len() >= min_indent {
                &line[min_indent..]
            } else {
                line
            };
            out.push_str(trimmed);
            if i + 1 < lines.len() {
                out.push('\n');
            }
        }
        out.trim_start_matches('\n').trim_end().to_string()
    }

    #[gtest]
    fn test_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class <??>A
                ---@field a number
                ---@field b string
                ---@field c boolean
            "#,
            VirtualHoverResult {
                value:
                    "```lua\n(class) A {\n    a: number,\n    b: string,\n    c: boolean,\n}\n```"
                        .to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_index_signature() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Foo
                ---@field [integer] string

                ---@type Foo
                local <??>foo
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal foo: Foo {\n    [integer]: string,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_nil_type_key_hidden() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class <??>AAA
                ---@field [true] 1
                ---@field [nil] 2
            "#,
            VirtualHoverResult {
                value: "```lua\n(class) AAA {\n    [true]: integer = 1,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_right_to_left() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        // check!(ws.check_hover(
        //     r#"
        //         ---@class H4
        //         local m = {
        //             x = 1
        //         }

        //         ---@type H4
        //         local m1

        //         m1.x = {}
        //         m1.<??>x = {}
        //     "#,
        //     VirtualHoverResult {
        //         value: "```lua\n(field) x: integer = 1\n```".to_string(),
        //     },
        // ));

        check!(ws.check_hover(
            r#"
                ---@class Node
                ---@field x number
                ---@field right Node?

                ---@return Node
                local function createRBNode()
                end

                ---@type Node
                local node

                if node.right then
                else
                    node.<??>right = createRBNode()
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) right: Node\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                 ---@class Node1
                ---@field x number

                ---@return Node1
                local function createRBNode()
                end

                ---@type Node1?
                local node

                if node then
                else
                    <??>node = createRBNode()
                end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal node: Node1 {\n    x: number,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_nil() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class A
                ---@field a? number

                ---@type A
                local a

                local d = a.<??>a
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) a: number?\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_function_infer_return_val() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                local function <??>f(a, b)
                    a = 1
                end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function f(a, b)\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_hover_param_string() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@param n string doc
                function foo(<??>n)
                end
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (parameter) n: string
                    ```

                    ---

                    doc
                    "#
                )
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_hover_param_func() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@param n fun():boolean doc
                function foo(<??>n)
                end
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (parameter) n: fun() -> boolean
                    ```

                    ---

                    doc
                    "#
                )
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_generic_param_constraint_and_field_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Animal
                ---@field name string 名字
                ---@field age integer 年龄

                ---@generic T: Animal
                ---@param animal T
                function checkAnimal(<??>animal)
                    print(animal.age)
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(parameter) animal: T extends Animal\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class Animal
                ---@field name string 名字
                ---@field age integer 年龄

                ---@generic T: Animal
                ---@param animal T
                function checkAnimal(animal)
                    print(animal.<??>age)
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) age: integer\n```\n\n---\n\n年龄".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class Animal
                ---@field name string 名字
                ---@field age integer 年龄

                ---@generic T: Animal
                ---@param animal T?
                function checkAnimal(<??>animal)
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(parameter) animal: T?\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_special_alias_call_type_syntax() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class KeyofHoverShape
                ---@field name string

                ---@type keyof KeyofHoverShape
                local <??>key
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal key: \"name\"\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class IndexHoverShape
                ---@field name string

                ---@type IndexHoverShape["name"]
                local <??>value
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal value: string\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class GenericIndexHoverShape
                ---@field name string

                ---@alias GenericIndexHoverPick<K extends keyof T, T> T[K]

                ---@type GenericIndexHoverPick<"name", GenericIndexHoverShape>
                local <??>value
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal value: string\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@class ExtendsHoverShape
                ---@field name string

                ---@type ExtendsHoverShape extends table and number or string
                local <??>is_table
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal is_table: number\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@alias AB<??>C<K extends keyof T, T> T[K]
            "#,
            VirtualHoverResult {
                value: "```lua\n(alias) ABC<K extends keyof T, T> = T[K]\n```".to_string(),
            },
        ));

        check!(
            ws.check_hover(
                r#"
                ---@alias Co<??>py<T> { readonly [K in keyof T]?: T[K] }
            "#,
                VirtualHoverResult {
                    value: "```lua\n(alias) Copy<T> = { readonly [K in keyof T]?: T[K]; }\n```"
                        .to_string(),
                },
            )
        );

        check!(
            ws.check_hover(
                r#"
                ---@class BoxHoverShape
                ---@field name string

                ---@class BoxHoverShape<??>Box<K extends keyof BoxHoverShape, T>
                ---@field value T
            "#,
                VirtualHoverResult {
                    value:
                        "```lua\n(class) BoxHoverShapeBox<K extends keyof BoxHoverShape, T>\n```"
                            .to_string(),
                },
            )
        );
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_narrowed_function_type() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@param n integer|fun():boolean
                function _G.foo(n)
                    local f = n
                    if type(f) ~= 'function' then
                        f = function()
                            return true
                        end
                    end
                    local _ = <??>f
                end
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (parameter) n: fun() -> boolean
                    ```
                    "#
                ),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_decl_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Buff.AddData
                ---@field pulse? number 心跳周期

                ---@type Buff.AddData
                local data

                data.pu<??>lse
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) pulse: number?\n```\n\n&nbsp;&nbsp;in class `Buff.AddData`\n\n---\n\n心跳周期".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_issue_535() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@type table<string, number>
                local t

                ---@class T1
                local a

                function a:init(p)
                    self._c<??>fg = t[p]
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) _cfg: number\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                ---@type table<string, number>
                local t = {}
                ---@class T2
                local a = {}

                function a:init(p)
                    self._cfg = t[p]
                end

                ---@param p T2
                function fun(p)
                    local x = p._c<??>fg
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) _cfg: number\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_signature_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                -- # A
                local function a<??>bc()
                end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function abc()\n```\n\n---\n\n# A".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_class_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---A1
                ---@class AB<??>C
                ---A2
            "#,
            VirtualHoverResult {
                value: "```lua\n(class) ABC\n```\n\n---\n\nA1".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_bound_local_decl_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- This is the MyModule documentation.
                --- It should appear when hovering over MyModule.
                --- @class MyModule
                local My<??>Module
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    local MyModule: MyModule
                    ```

                    ---

                    This is the MyModule documentation.
                    It should appear when hovering over MyModule.
                    "#,
                ),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_class_bound_member_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- @class MyModule
                local MyModule = {}

                --- This is the SubModule documentation.
                --- It should appear when hovering over SubModule.
                --- @class MyModule.SubModule
                MyModule.Sub<??>Module = {}
            "#,
            VirtualHoverResult {
                value: dedent(
                    r#"
                    ```lua
                    (field) SubModule: MyModule.SubModule
                    ```

                    ---

                    This is the SubModule documentation.
                    It should appear when hovering over SubModule.
                    "#,
                ),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_attribute_hover_uses_arg_types() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class custom_attribute: Attribute
                ---@overload fun(value: string)
                ---@overload fun(value: integer)

                ---@[custom_at<??>tribute(1)]
                local a
            "#,
            VirtualHoverResult {
                value: "```lua\n(class) custom_attribute(value: integer)\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_alias_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@alias Tes<??>Alias
                ---| 'A' # A1
                ---| 'B' # A2
            "#,
            VirtualHoverResult {
                value: "```lua\n(alias) TesAlias = (\"A\"|\"B\")\n    | \"A\" -- A1\n    | \"B\" -- A2\n\n```".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_type_desc() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                local export = {
                    ---@type number? activeSub
                    vvv = nil
                }

                export.v<??>vv
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) vvv: number?\n```\n\n---\n\nactiveSub".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_field_key() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class ObserverParams
                ---@field next fun() # 测试

                ---@param params fun() | ObserverParams
                function test(params)
                end
            "#,
        );
        check!(ws.check_hover(
            r#"
                test({
                    <??>next = function()
                    end
                })
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) ObserverParams.next()\n```\n\n---\n\n测试".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_field_key_for_generic() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class ObserverParams<T>
                ---@field next fun() # 测试

                ---@generic T
                ---@param params fun() | ObserverParams<T>
                function test(params)
                end
            "#,
        );
        check!(ws.check_hover(
            r#"
                test({
                    <??>next = function()
                    end
                })
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) ObserverParams.next()\n```\n\n---\n\n测试".to_string(),
            },
        ));
        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_before_dot_returns_object_info() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
                ---@class Node
                ---@field field number?
                ---@field method fun(self: Node)

                ---@type Node
                node = {}

                function node.method() end
            "#,
        );

        check!(ws.check_hover(
            r#"
                node<??>.field = nil
            "#,
            VirtualHoverResult {
                value: "```lua\n(global) node: Node {\n    field: number?,\n    method: function,\n}\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                node<??>:method()
            "#,
            VirtualHoverResult {
                value: "```lua\n(global) node: Node {\n    field: number?,\n    method: function,\n}\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                node<??>["key"] = "value"
            "#,
            VirtualHoverResult {
                value: "```lua\n(global) node: Node {\n    field: number?,\n    method: function,\n}\n```".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                node["key"<??>] = "value"
            "#,
            VirtualHoverResult {
                value: "\"key\"".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_see_tag() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- Description
                ---
                --- @see a.b.c
                local function te<??>st() end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function test()\n```\n\n---\n\nDescription\n\n---\n\n@*see* a.b.c".to_string(),
            },
        ));

        check!(ws.check_hover(
            r#"
                --- Description
                ---
                --- @see a.b.c see description
                local function te<??>st() end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function test()\n```\n\n---\n\nDescription\n\n---\n\n@*see* a.b.c see description".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_other_tag() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                --- Description
                ---
                --- @xyz content
                local function te<??>st() end
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal function test()\n```\n\n---\n\nDescription\n\n---\n\n@*xyz* content".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_class_with_nil() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
            ---@class A
            ---@field aAnnotation? string a标签

            ---@class B
            ---@field bAnnotation? string b标签
            "#,
        );
        check!(ws.check_hover(
            r#"
            ---@type A|B|nil
            local defaultOpt = {
                aAnnota<??>tion = "a",
            }
            "#,
            VirtualHoverResult {
                value:
                    "```lua\n(field) aAnnotation: string = \"a\"\n```\n\n---\n\na标签".to_string(),
            },
        ));

        Ok(())
    }

    // M3 batch 2 retirement: depends on the old humanize rendering stack (constant value / alias / keyof / overloaded attributes / narrowing / cross-file declared type projection, etc.); see migration notes §M3.
    #[gtest]
    fn test_hover_right_expr() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                local max = 0
                local key
                if type(key) ~= "number" then
                    return false
                end
                m<??>ax = key
            "#,
            VirtualHoverResult {
                value: "```lua\nlocal max: integer\n```".to_string(),
            },
        ));

        Ok(())
    }

    /// A field of a generic class must be projected through the prefix's type arguments at the use
    /// site: `@field aaa T` + `MyTable<int>` shows `integer`, not the declaration-site `T`.
    #[gtest]
    fn test_hover_generic_field_access_projected() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class MyTable<T>
                ---@field aaa T
                ---@field bbb T

                local c ---@type MyTable<int>

                print(c.<??>aaa)
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) aaa: integer\n```".to_string(),
            },
        ));
        check!(ws.check_hover(
            r#"
                ---@class MyTable<T>
                ---@field aaa T
                ---@field bbb T

                local c ---@type MyTable<int>

                local x = c.<??>bbb
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) bbb: integer\n```".to_string(),
            },
        ));
        Ok(())
    }

    /// Generic arguments keep their parameter positions: `Pair<int, string>.second` is `string`.
    #[gtest]
    fn test_hover_generic_field_access_projected_multi_param() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class Pair<T, U>
                ---@field first T
                ---@field second U

                local p ---@type Pair<int, string>

                print(p.<??>second)
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) second: string\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[test]
    fn test_class_method_self_field_hover() {
        let mut ws = ProviderVirtualWorkspace::new();
        let (source, position) = ProviderVirtualWorkspace::handle_file_content(
            r#"
            ---@class <??>LinkedTableA
            local M

            function M:init()
                self.a = 1
            end
            "#,
        )
        .unwrap();
        let file_id = ws.def(&source);
        let result = hover(&ws.analysis, file_id, position).expect("class hover");
        let HoverContents::Markup(content) = result.contents else {
            panic!("expected markup hover");
        };
        assert!(content.value.contains("a: integer"), "{}", content.value);
    }

    /// #1320: docs written above a `---@field` are that field's description.
    #[gtest]
    fn test_hover_field_doc_above_tag() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class A
                ---Above a1.
                ---@field a1 boolean

                ---@type A
                local a = {}
                print(a.<??>a1)
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) a1: boolean\n```\n\n---\n\nAbove a1.".to_string(),
            },
        ));
        check!(
            ws.check_hover(
                r#"
                ---@class C
                ---Above c1.
                ---@field c1 boolean same line c1

                ---@type C
                local c = {}
                print(c.<??>c1)
            "#,
                VirtualHoverResult {
                    value: "```lua\n(field) c1: boolean\n```\n\n---\n\nAbove c1.\n\nsame line c1"
                        .to_string(),
                },
            )
        );
        Ok(())
    }

    /// A workspace global class must extend the matching stdlib module instead
    /// of replacing it, including modules whose stdlib class is named
    /// differently (`os`/`oslib`, `table`/`tablelib`, ...).
    #[gtest]
    fn test_hover_merges_stdlib_with_workspace_class() -> Result<()> {
        let modules = [
            ("os", "date"),
            ("table", "insert"),
            ("math", "abs"),
            ("io", "open"),
            ("package", "searchpath"),
            ("coroutine", "create"),
            ("debug", "traceback"),
            ("utf8", "len"),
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

            for ((module, std_member), _) in modules.into_iter().zip(sources) {
                for expected in [std_member, "custom_extra"] {
                    let block = format!("local x = {module}.<??>{expected}");
                    let (content, position) =
                        ProviderVirtualWorkspace::handle_file_content(&block).unwrap();
                    let file_id = ws.def(&content);
                    let result = hover(&ws.analysis, file_id, position).unwrap_or_else(|| {
                        panic!(
                            "expected hover for {module}.{expected} \
                             (assignment: {with_assignment})"
                        )
                    });
                    let HoverContents::Markup(content) = result.contents else {
                        panic!("expected markup hover for {module}.{expected}");
                    };
                    assert!(
                        content.value.contains(expected),
                        "hover for {module}.{expected} lost the member\n\
                         (assignment: {with_assignment}):\n{}",
                        content.value
                    );
                    if expected == "custom_extra" {
                        assert!(
                            content.value.contains("-> string"),
                            "hover for {module}.{expected} lost its return type\n\
                             (assignment: {with_assignment}):\n{}",
                            content.value
                        );
                    } else {
                        assert!(
                            content.value.contains("function") || content.value.contains("fun("),
                            "hover for {module}.{expected} is not a function signature\n\
                             (assignment: {with_assignment}):\n{}",
                            content.value
                        );
                    }
                    assert!(
                        !content.value.contains("unknown"),
                        "hover for {module}.{expected} became unknown\n\
                         (assignment: {with_assignment}):\n{}",
                        content.value
                    );
                }
            }
        }
        Ok(())
    }

    #[gtest]
    fn test_quoted_field_key_hover() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class tarantool
                ---@field [<??>"package"] string The package name.
            "#,
            VirtualHoverResult {
                value:
                    "```lua\n(field) package: string\n```\n\n---\n\nThe package name.".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn test_quoted_field_type_hover_stays_literal() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class C
                ---@field kind "po<??>int"
                ---@type C
                local c = {}
            "#,
            VirtualHoverResult {
                value: "\"point\"".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn enum_table_hover_shows_enum_type() -> Result<()> {
        for annotation in ["---@enum MyEnum", "---@enum (flags) MyEnum"] {
            let mut ws = ProviderVirtualWorkspace::new();
            check!(ws.check_hover(
                &format!(
                    "{annotation}\nMyEnum = {{\n    AAA = 1,\n    BBB = 2,\n    CCC = 4,\n    DDD = 8\n}}\nlocal x = My<??>Enum.CCC"
                ),
                VirtualHoverResult {
                    value: "```lua\n(global) MyEnum: MyEnum\n```".to_string(),
                },
            ));
        }
        Ok(())
    }

    #[gtest]
    fn enum_member_hover_uses_enum_member_kind() -> Result<()> {
        for source in [
            "---@enum MyEnum\nMyEnum = {\n    AAA = 1,\n    BBB = 2,\n    CCC = 4,\n    DDD = 8\n}\nlocal x = MyEnum.<??>CCC",
            "---@enum MyEnum\nMyEnum = {\n    AAA = 1,\n    C<??>CC = 4,\n    DDD = 8\n}",
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            check!(ws.check_hover(
                source,
                VirtualHoverResult {
                    value: "```lua\n(enum member) CCC: MyEnum = 4\n```".to_string(),
                },
            ));
        }
        // Flag enums keep their value decomposition table alongside the member label.
        for source in [
            "---@enum (flags) MyEnum\nMyEnum = {\n    AAA = 1,\n    BBB = 2,\n    CCC = 4,\n    DDD = 8\n}\nlocal x = MyEnum.<??>CCC",
            "---@enum (flags) MyEnum\nMyEnum = {\n    AAA = 1,\n    C<??>CC = 4,\n    DDD = 8\n}",
        ] {
            let mut ws = ProviderVirtualWorkspace::new();
            let (content, position) =
                ProviderVirtualWorkspace::handle_file_content(source).unwrap();
            let file_id = ws.def(&content);
            let result = hover(&ws.analysis, file_id, position).expect("enum member hover");
            let HoverContents::Markup(content) = result.contents else {
                panic!("expected markup hover");
            };
            assert!(
                content
                    .value
                    .starts_with("```lua\n(enum member) CCC: MyEnum = 4"),
                "{}",
                content.value
            );
            assert!(
                content.value.contains("| `CCC` | 4 | **true** |"),
                "{}",
                content.value
            );
        }
        Ok(())
    }

    #[gtest]
    fn enum_constructor_in_other_file_resolves_member_hover() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "helper.lua",
            r#"---@generic T
---@param input T
---@return T
function identity(input)
end
"#,
        );
        check!(ws.check_hover(
            r#"---@enum Kind
local Kind = identity {
    first = 123,
}
local value = Kind.<??>first
"#,
            VirtualHoverResult {
                value: "```lua\n(enum member) first: Kind = 123\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn ordinary_table_hover_keeps_definition_order_and_is_vertical() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(
            ws.check_hover(
                r#"local record = {
    first<??>Field = {
        alpha = "alpha",
        beta = "beta",
    },
}
"#,
                VirtualHoverResult {
                    value: concat!(
                        "```lua\n(field) firstField: {\n",
                        "    alpha: \"alpha\",\n",
                        "    beta: \"beta\",\n",
                        "}\n```"
                    )
                    .to_string(),
                },
            )
        );
        Ok(())
    }

    #[gtest]
    fn trailing_table_field_comments_do_not_attach_to_next_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        for (field, description) in [("aaa", "hihi"), ("bbb", "ddd")] {
            let value = if field == "aaa" { 123 } else { 456 };
            check!(ws.check_hover(
                &format!(
                    r#"local x = {{
    aaa = 123, --hihi
    bbb = 456, --ddd
}}
local value = x.<??>{field}
"#
                ),
                VirtualHoverResult {
                    value: format!(
                        "```lua\n(field) {field}: integer = {value}\n```\n\n---\n\n{description}"
                    )
                },
            ));
        }
        Ok(())
    }

    #[gtest]
    fn trailing_statement_comment_does_not_attach_to_next_declaration() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"local a = 1 -- first
local <??>b = 2
"#,
            VirtualHoverResult {
                value: "```lua\nlocal b: integer\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn leading_table_field_comment_survives_previous_trailing_comment() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"local x = {
    aaa = 123, --hihi
    --bbb doc
    bbb = 456, --ddd
}
local value = x.<??>bbb
"#,
            VirtualHoverResult {
                value: "```lua\n(field) bbb: integer = 456\n```\n\n---\n\nbbb doc".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn dot_function_self_fields_join_owner_table_hover() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let self_hover = r#"local holder = {}
function holder.first()
    self.item = {
        value = 123,
    }
end
function holder.second()
    local result = <??>self.item[1]
end
"#;
        check!(
            ws.check_hover(
                self_hover,
                VirtualHoverResult {
                    value: concat!(
                        "```lua\n{\n",
                        "    first: function,\n",
                        "    item: { value: 123 },\n",
                        "    second: function,\n",
                        "}\n```"
                    )
                    .to_string(),
                },
            )
        );
        let item_hover = r#"local holder = {}
function holder.first()
    self.item = {
        value = 123,
    }
end
function holder.second()
    local result = self.<??>item[1]
end
"#;
        check!(ws.check_hover(
            item_hover,
            VirtualHoverResult {
                value: "```lua\n(field) item: {\n    value: 123,\n}\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn class_definition_on_call_initialized_field_attaches_type() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"local registry = {}
---@class registry.Entry
---@field name string
---@field count integer
registry.Entry = buildEntry()
local <??>entry = registry.Entry
"#,
            VirtualHoverResult {
                value: "```lua\n(field) Entry: registry.Entry\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn optional_table_hover_is_vertical() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(
            ws.check_hover(
                r#"local function pick(flag)
    if flag then
        return {
            first = 1,
            second = 2,
        }
    end
    return nil
end
local <??>value = pick(true)
"#,
                VirtualHoverResult {
                    value: concat!(
                        "```lua\nlocal value: {\n",
                        "    first: 1,\n",
                        "    second: 2,\n",
                        "}?\n```"
                    )
                    .to_string(),
                },
            )
        );
        Ok(())
    }

    #[gtest]
    fn class_definition_table_cross_file_field_hover() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "defs.lua",
            r#"---@class Sample
sample = {}
sample.first = 1
"#,
        );
        check!(ws.check_hover(
            r#"local value = sample.<??>first
"#,
            VirtualHoverResult {
                value: "```lua\n(field) first: integer = 1\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn class_definition_table_cross_file_new_field_hover() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "defs.lua",
            r#"---@class Sample
sample = {}
sample.first = 1
"#,
        );
        check!(ws.check_hover(
            r#"sample.second = 2
local value = sample.<??>second
"#,
            VirtualHoverResult {
                value: "```lua\n(field) second: integer = 2\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn array_field_value_name_hover_shows_variable() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"local payload = {}
handle { "first", <??>payload }
"#,
            VirtualHoverResult {
                value: "```lua\nlocal payload: table\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn member_enum_definition_hover_is_field_and_members_are_enum_members() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"local registry = {}
---@enum Choice
registry.<??>Choice = {
    first = 13,
}
"#,
            VirtualHoverResult {
                value: "```lua\n(field) Choice: Choice\n```".to_string(),
            },
        ));
        check!(ws.check_hover(
            r#"local registry = {}
---@enum Choice
registry.Choice = {
    first = 13,
}
local value = registry.Choice.<??>first
"#,
            VirtualHoverResult {
                value: "```lua\n(enum member) first: Choice = 13\n```".to_string(),
            },
        ));
        Ok(())
    }

    #[gtest]
    fn member_class_definition_hover_is_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"local registry = {}
---@class Entry
registry.<??>Entry = {
    name = "entry",
}
"#,
            VirtualHoverResult {
                value: "```lua\n(field) Entry: Entry\n```".to_string(),
            },
        ));
        Ok(())
    }

    /// #1321: a field read through a union (`P?`, `P|nil`, `P|Q`) hovers like a direct field.
    #[gtest]
    fn test_hover_field_through_union() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let prelude = r#"
                ---@class P
                ---@field x boolean doc of P.x

                ---@class Q
                ---@field y boolean doc of Q.y

                ---@type P?
                local opt = {}
                ---@type P|nil
                local pnil = {}
                ---@type P|Q
                local pq = {}
        "#;
        let x = "```lua\n(field) x: boolean\n```\n\n---\n\ndoc of P.x".to_string();
        let y = "```lua\n(field) y: boolean\n```\n\n---\n\ndoc of Q.y".to_string();
        for (access, expected) in [
            ("print(opt.<??>x)", &x),
            ("print(pnil.<??>x)", &x),
            ("print(pq.<??>x)", &x),
            ("print(pq.<??>y)", &y),
        ] {
            check!(ws.check_hover(
                &format!("{prelude}\n{access}"),
                VirtualHoverResult {
                    value: expected.clone(),
                },
            ));
        }
        Ok(())
    }

    /// #1321: an optional parameter's fields hover with their docs.
    #[gtest]
    fn test_hover_field_through_optional_param() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_hover(
            r#"
                ---@class P
                ---@field x boolean doc of P.x

                ---@param opts? P
                local function f(opts)
                    print(opts.<??>x)
                end
            "#,
            VirtualHoverResult {
                value: "```lua\n(field) x: boolean\n```\n\n---\n\ndoc of P.x".to_string(),
            },
        ));
        Ok(())
    }
}
