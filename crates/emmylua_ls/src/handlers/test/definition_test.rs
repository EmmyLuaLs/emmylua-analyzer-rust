#[cfg(test)]
mod tests {
    use crate::handlers::test_lib::{ProviderVirtualWorkspace, VirtualLocation, check};
    use emmylua_code_analysis::{DocSyntax, Emmyrc};
    use googletest::prelude::*;

    type Expected = VirtualLocation;

    #[gtest]
    fn test_vararg_definition_uses_the_nearest_function() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"
                local function outer(...)
                    local function inner(...)
                        return .<??>..
                    end
                    return inner(...)
                end
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 2
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_basic_definition() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"
                ---@generic T
                ---@param name `T`
                ---@return T
                local function new(name)
                    return name
                end

                ---@class Ability

                local a = new("<??>Ability")
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 8
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_table_field_definition_1() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"
                ---@class T
                ---@field func fun(self:string)

                ---@type T
                local t = {
                    f<??>unc = function(self)
                    end
                }
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 2
                },
                Expected {
                    file: "".to_string(),
                    line: 6
                },
            ]
        ));
        Ok(())
    }

    #[gtest]
    fn test_table_field_definition_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"
                ---@class T
                ---@field func fun(self: T) 注释注释

                ---@type T
                local t = {
                    func = function(self)
                    end,
                    a = 1,
                }

                t:func<??>()
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 2
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"
                local t = {}
                function t:test(a)
                    self.abc = a
                end

                print(t.abc<??>)
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 3
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_label_definition() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"
                while true do
                    goto co<??>nt
                    ::cont::
                end
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 3
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_overload() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "test.lua",
            r#"
                ---@class Goto1
                ---@class Goto2
                ---@class Goto3

                ---@class T
                ---@field func fun(a:Goto1) # 1
                ---@field func fun(a:Goto2) # 2
                ---@field func fun(a:Goto3) # 3
                local T = {}

                function T:func(a)
                end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type Goto2
                local Goto2

                ---@type T
                local t
                t.fu<??>nc(Goto2)
             "#,
            vec![
                Expected {
                    file: "test.lua".to_string(),
                    line: 6,
                },
                Expected {
                    file: "test.lua".to_string(),
                    line: 7,
                },
            ]
        ));

        check!(ws.check_definition(
            r#"
                ---@type T
                local t
                t.fu<??>nc()
             "#,
            vec![
                Expected {
                    file: "test.lua".to_string(),
                    line: 6,
                },
                Expected {
                    file: "test.lua".to_string(),
                    line: 7,
                },
                Expected {
                    file: "test.lua".to_string(),
                    line: 8,
                },
                Expected {
                    file: "test.lua".to_string(),
                    line: 11,
                },
            ]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_return_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "test.lua",
            r#"
                local function test()

                end

                return {
                    test = test,
                }
            "#,
        );
        check!(ws.check_definition(
            r#"
                local t = require("test")
                local test = t.test
                te<??>st()
            "#,
            vec![VirtualLocation {
                file: "test.lua".to_string(),
                line: 1
            }]
        ));

        Ok(())
    }

    #[gtest]
    fn test_goto_return_field_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        ws.def_file(
            "test.lua",
            r#"
                ---@class Export
                local export = {}
                ---@generic T
                ---@param name `T`|T
                ---@param tbl? table
                ---@return T
                local function new(name, tbl)
                end

                export.new = new
                return export
            "#,
        );
        check!(ws.check_definition(
            r#"
                local new = require("test").new
                new<??>("A")
            "#,
            vec![Expected {
                file: "test.lua".to_string(),
                line: 7
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_require_return_table_fallback() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "reported-tasks.lua",
            r#"
            ---@class TestModule
            local TestModule = {}
            function TestModule:getA()
            end
            return {
                TestModule = TestModule,
            }
        "#,
        );

        check!(ws.check_definition(
            r#"
                local reportedTasks = require("reported-tasks")
                reported<??>Tasks.TestModule:getA()
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 1,
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_generic_type() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "1.lua",
            r#"
                ---@generic T
                ---@param name `T`|T
                ---@return T
                function new(name)
                end
            "#,
        );
        ws.def_file(
            "2.lua",
            r#"
                ---@namespace AAA
                ---@class BBB<T>
            "#,
        );
        check!(ws.check_definition(
            r#"
                new("AAA.BBB<??>")
            "#,
            vec![Expected {
                file: "2.lua".to_string(),
                line: 2
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_export_function() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            r#"
                local function create()
                end

                return create
            "#,
        );
        check!(ws.check_definition(
            r#"
                local create = require('a')
                create<??>()
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 1
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_export_function_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            r#"
                local function testA()
                end

                local function create()
                end

                return create
            "#,
        );
        ws.def_file(
            "b.lua",
            r#"
                local Rxlua = {}
                local create = require('a')

                Rxlua.create = create
                return Rxlua
            "#,
        );
        check!(ws.check_definition(
            r#"
                local create = require('b').create
                create<??>()
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 4
            }]
        ));
        Ok(())
    }

    #[gtest]
    fn test_doc_resolve() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        let mut emmyrc = Emmyrc::default();
        emmyrc.doc.syntax = DocSyntax::Myst;
        ws.analysis.update_config(emmyrc.into());

        ws.def_file(
            "a.lua",
            r#"
                --- @class X
                --- @field a string

                --- @class ns.Y
                --- @field b string
            "#,
        );

        check!(ws.check_definition(
            r#"
                --- {lua:obj}`X<??>`
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 1
            }]
        ));

        check!(ws.check_definition(
            r#"
                --- {lua:obj}`X<??>.a`
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 1
            }]
        ));

        check!(ws.check_definition(
            r#"
                --- {lua:obj}`X.a<??>`
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 2
            }]
        ));

        check!(ws.check_definition(
            r#"
                --- @using ns

                --- {lua:obj}`X<??>`
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 1
            }]
        ));

        check!(ws.check_definition(
            r#"
                --- @using ns

                --- {lua:obj}`Y<??>`
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 4
            }]
        ));

        check!(ws.check_definition(
            r#"
                --- @using ns

                --- {lua:obj}`ns.Y<??>`
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 4
            }]
        ));

        check!(ws.check_definition(
            r#"
                --- {lua:obj}`c<??>`
                --- @class Z
                --- @field c string
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 3
            }]
        ));

        Ok(())
    }

    #[gtest]
    fn test_goto_variable_param() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            r#"
                ---@class Observable<T>

                ---test
                local function zipLatest(...)
                end
                return zipLatest
            "#,
        );
        ws.def_file(
            "b.lua",
            r#"
            local export = {}
            local zipLatest = require('a')
            export.zipLatest = zipLatest
            return export
            "#,
        );
        check!(ws.check_definition(
            r#"
                local zipLatest = require('b').zipLatest
                zipLatest<??>()
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 4,
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_see() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let mut emmyrc = Emmyrc::default();
        emmyrc.doc.syntax = DocSyntax::Myst;
        ws.analysis.update_config(emmyrc.into());

        ws.def_file(
            "a.lua",
            r#"
                ---@class Meep
            "#,
        );

        check!(ws.check_definition(
            r#"
                --- @see Mee<??>p
            "#,
            vec![Expected {
                file: "a.lua".to_string(),
                line: 1,
            }],
        ));

        check!(ws.check_definition(
            r#"
                --- @class Foo
                --- @field bar int
                local Foo = {}

                --- @see b<??>ar
                Foo.xxx = 0
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 2,
            }],
        ));

        Ok(())
    }

    #[gtest]
    fn test_accessors() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class A
            ---@[field_accessor]
            ---@field age number
            local A

            ---@private
            function A:getAge()
            end

            ---@private
            function A:setAge(value)
            end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj.age<??> = 1
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 3,
                },
                Expected {
                    file: "".to_string(),
                    line: 7,
                },
                Expected {
                    file: "".to_string(),
                    line: 11,
                }
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_accessors_explicit_getter_and_setter() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class A
            ---@[field_accessor("camelCase", "readAge", "writeAge")]
            ---@field age number
            local A

            ---@private
            function A:readAge()
            end

            ---@private
            function A:writeAge(value)
            end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj.age<??> = 1
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 3,
                },
                Expected {
                    file: "".to_string(),
                    line: 7,
                },
                Expected {
                    file: "".to_string(),
                    line: 11,
                }
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_accessors_pascal_case_convention() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class A
            ---@[field_accessor("PascalCase")]
            ---@field age number
            local A

            ---@private
            function A:GetAge()
            end

            ---@private
            function A:SetAge(value)
            end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj.age<??> = 1
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 3,
                },
                Expected {
                    file: "".to_string(),
                    line: 7,
                },
                Expected {
                    file: "".to_string(),
                    line: 11,
                }
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_accessors_snake_case_convention() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class A
            ---@[field_accessor("snake_case")]
            ---@field firstName string
            local A

            ---@private
            function A:get_first_name()
            end

            ---@private
            function A:set_first_name(value)
            end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj.firstName<??> = "x"
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 3,
                },
                Expected {
                    file: "".to_string(),
                    line: 7,
                },
                Expected {
                    file: "".to_string(),
                    line: 11,
                }
            ],
        ));

        Ok(())
    }

    /// `field_accessor` applies to the immediately following `@field` only.
    #[gtest]
    fn test_accessors_are_scoped_to_the_following_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class A
            ---@field age number
            ---@[field_accessor]
            ---@field name string
            local A

            ---@private
            function A:getName()
            end

            ---@private
            function A:setName(value)
            end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj.name<??> = "x"
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 4,
                },
                Expected {
                    file: "".to_string(),
                    line: 8,
                },
                Expected {
                    file: "".to_string(),
                    line: 12,
                }
            ],
        ));

        // The previous field has no `field_accessor` attribute: only the field
        // definition itself is returned.
        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj.age<??> = 1
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 2,
            }],
        ));

        Ok(())
    }

    /// `field_accessor` also applies to string-keyed fields.
    #[gtest]
    fn test_accessors_string_key_field() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class A
            ---@[field_accessor]
            ---@field ["age"] number
            local A

            ---@private
            function A:getAge()
            end

            ---@private
            function A:setAge(value)
            end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj.age<??> = 1
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 3,
                },
                Expected {
                    file: "".to_string(),
                    line: 7,
                },
                Expected {
                    file: "".to_string(),
                    line: 11,
                }
            ],
        ));

        Ok(())
    }

    /// Index fields are not addressable by a named member, so they do not get
    /// accessor locations.
    #[gtest]
    fn test_accessors_ignore_index_fields() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@class A
            ---@[field_accessor]
            ---@field [1] number
            local A

            ---@private
            function A:get1()
            end
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type A
                local obj
                obj[1<??>] = 1
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 3,
            }],
        ));

        Ok(())
    }

    /// A comment whose owner merely contains the class definition must not
    /// override the comment attached directly to the definition.
    #[gtest]
    fn test_accessors_prefer_exact_owner_comment() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();

        ws.def(
            r#"
            ---@[field_accessor("camelCase", "outerGet", "outerSet")]
            ---@field age number
            local Outer = {
                ---@class Inner
                ---@[field_accessor("camelCase", "getAge", "setAge")]
                ---@field age number
                ---@field getAge fun(self: Inner): number
                ---@field setAge fun(self: Inner, value: number)
                Inner = {},
            }
            "#,
        );

        check!(ws.check_definition(
            r#"
                ---@type Inner
                local obj
                obj.age<??> = 1
            "#,
            vec![
                Expected {
                    file: "".to_string(),
                    line: 6,
                },
                Expected {
                    file: "".to_string(),
                    line: 7,
                },
                Expected {
                    file: "".to_string(),
                    line: 8,
                }
            ],
        ));

        Ok(())
    }

    #[gtest]
    fn test_intersection() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def(
            r#"
        ---@class Matchers
        ---@field toBe fun(expected: any)

        ---@class Inverse
        ---@field negate number
        "#,
        );
        check!(ws.check_definition(
            r#"
            ---@type Matchers & Inverse
            local a
            a.ne<??>gate = 0
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 5,
            },],
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_intra_doc_link_type() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "widget.lua",
            r#"
                ---@class Widget
                ---@field name string
            "#,
        );

        check!(ws.check_definition(
            r#"
                --- See [`Wid<??>get`].
                local x = 1
            "#,
            vec![Expected {
                file: "widget.lua".to_string(),
                line: 1,
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_intra_doc_link_member() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "widget.lua",
            r#"
                ---@class Widget
                ---@field name string
            "#,
        );

        check!(ws.check_definition(
            r#"
                --- See [`Widget.na<??>me`].
                local x = 1
            "#,
            vec![Expected {
                file: "widget.lua".to_string(),
                line: 2,
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_intra_doc_link_object_kinds() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "types.lua",
            r#"
---@class Widget
---@field name string

---@class ns.Shape
---@field area number

---@enum Color
local Color = {
    Red = 1,
}

---@alias Handler fun(value: string): boolean
"#,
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

        for (link, file, line) in [
            ("[`ns.Sh<??>ape`]", "types.lua", 4),
            ("[`Col<??>or`]", "types.lua", 7),
            ("[`Color.R<??>ed`]", "types.lua", 9),
            ("[`Hand<??>ler`]", "types.lua", 12),
            ("[`fi<??>o`]", "fio.lua", 0),
            ("[`fio.op<??>en`]", "fio.lua", 2),
            ("[`g_con<??>fig`]", "globals.lua", 1),
            ("[`g_config.g<??>et`]", "globals.lua", 2),
        ] {
            let content = format!(
                r#"
                --- See {link}.
                local x = 1
                "#
            );
            check!(
                ws.check_definition(
                    &content,
                    vec![Expected {
                        file: file.to_string(),
                        line,
                    }],
                ),
                "link: {link}",
            );
        }
        Ok(())
    }

    #[gtest]
    fn test_goto_intra_doc_link_in_param_description() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "widget.lua",
            r#"
                ---@class Widget
            "#,
        );
        check!(ws.check_definition(
            r#"
                ---@param value string See [`Wid<??>get`].
                local function f(value) end
            "#,
            vec![Expected {
                file: "widget.lua".to_string(),
                line: 1,
            }],
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_intra_doc_link_ignores_non_links() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "widget.lua",
            r#"
                ---@class Widget
            "#,
        );

        check!(ws.check_no_definition(
            r#"
                --- See [`Miss<??>ing`].
                local x = 1
            "#,
        ));
        check!(ws.check_no_definition(
            r#"
                --- See [Wid<??>get].
                local x = 1
            "#,
        ));
        check!(ws.check_no_definition(
            r#"
                --- See [`Wid<??>get`](https://example.com).
                local x = 1
            "#,
        ));
        Ok(())
    }

    #[gtest]
    fn array_field_value_name_goto_definition() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"local payload = {}
handle { "first", <??>payload }
"#,
            vec![Expected {
                file: "".to_string(),
                line: 0
            }]
        ));
        Ok(())
    }

    /// A positional table field has no key, so tokens inside its value are not on a member key.
    #[gtest]
    fn test_name_inside_positional_field_value() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_definition(
            r#"
                local t = {
                    {
                        f = function(opts)
                            local _ = <??>opts
                        end,
                    },
                }
            "#,
            vec![Expected {
                file: "".to_string(),
                line: 3,
            }],
        ));
        Ok(())
    }
}
