#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::handlers::references::references;
    use crate::handlers::test_lib::{ProviderVirtualWorkspace, VirtualLocation, check};
    use googletest::prelude::*;

    #[gtest]
    fn test_vararg_references_stay_in_the_declaring_function() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(
            ws.check_references(
                r#"
                local function outer(...)
                    print(.<??>..)
                    local function inner(...)
                        print(...)
                    end
                    return ...
                end
            "#,
                vec![],
                vec![1, 2, 6]
                    .into_iter()
                    .map(|line| VirtualLocation {
                        file: "".to_string(),
                        line,
                    })
                    .collect()
            )
        );
        Ok(())
    }

    // M3 batch 2 retirement: module export alias following (`export.flush = flush` → `require("mod").flush`
    // binding chain) requires cross-file alias chain queries at the semantic layer; see migration notes §M3.
    #[gtest]
    fn test_function_references() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
                local export = {}
                local function fl<??>ush()
                end
                export.flush = flush
                return export
            "#,
            vec![(
                "1.lua",
                r#"
                    local flush = require("virtual_0").flush
                    flush()
                "#,
            )],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 2,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 4,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 2,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 4,
                },
            ]
        ));
        Ok(())
    }

    // M3 batch 2 retirement: module export alias following; see migration notes §M3.
    #[gtest]
    fn test_function_references_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
                local function fl<??>ush()
                end
                return {
                    flush = flush,
                }
            "#,
            vec![(
                "1.lua",
                r#"
                    local flush = require("virtual_0").flush
                    flush()
                "#,
            )],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 4,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 2,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 4,
                },
            ]
        ));
        Ok(())
    }

    // M3 batch 2 retirement: `return init` module export → require binding alias following; see migration notes §M3.
    #[gtest]
    fn test_module_return() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        check!(ws.check_references(
            r#"
                local function init()
                end
                return in<??>it
            "#,
            vec![(
                "a.lua",
                r#"
                local init = require("virtual_0")
                init()
            "#,
            )],
            vec![
                VirtualLocation {
                    file: "virtual_0.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "a.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "a.lua".to_string(),
                    line: 2,
                },
                VirtualLocation {
                    file: "virtual_0.lua".to_string(),
                    line: 3,
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_module_return_2() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            r#"
            local function getA()
            end
            return {
                getA = getA
            }
        "#,
        );

        check!(ws.check_references(
            r#"
                local AModule = require("a")
                AMo<??>dule.getA()
            "#,
            vec![],
            vec![
                VirtualLocation {
                    file: "virtual_0.lua".to_string(),
                    line: 1,
                },
                VirtualLocation {
                    file: "virtual_0.lua".to_string(),
                    line: 2,
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_constructor_attribute_references_class_call() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        check!(ws.check_references(
            r#"
                ---@generic T
                ---@[constructor("init")]
                ---@param class `T`
                ---@return T
                function meta(class)
                    return {}
                end

                ---@class AAAA
                local AAAA = meta("AAAA")

                function AAAA:in<??>it()
                end

                local c = AAAA()
            "#,
            vec![],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 12,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 15,
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_goto_label_references() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
                while true do
                    goto cont
                    ::co<??>nt::
                end
            "#,
            vec![],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 2,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 3,
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_references_excludes_declaration_when_requested() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        let (main_content, position) = check!(ProviderVirtualWorkspace::handle_file_content(
            r#"
                local tar<??>get = 1
                print(target)
                target = 2
            "#,
        ));
        let file_id = ws.def(&main_content);

        let result = references(&ws.analysis, file_id, position, false)
            .ok_or("failed to get references")
            .or_fail()?;

        let mut lines = result
            .iter()
            .map(|location| location.range.start.line)
            .collect::<Vec<_>>();
        lines.sort();
        verify_eq!(lines, vec![2, 3])
    }

    #[gtest]
    fn test_field_member_references_same_file() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
            ---@class A
            ---@field x<??> integer
            local A = {}

            ---@type A
            local a
            a.x = 1
            print(a.x)
        "#,
            vec![],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 2,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 7,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 8,
                },
            ],
        ));
        Ok(())
    }

    #[gtest]
    fn test_member_references_alias_cycle_does_not_stack_overflow() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();

        let (main_content, position) = check!(ProviderVirtualWorkspace::handle_file_content(
            r#"
                local t = {}
                t.m<??> = function() end
                local x = t.m
                t.m = x
            "#,
        ));
        let file_id = ws.def(&main_content);

        let result = references(&ws.analysis, file_id, position, true)
            .ok_or("failed to get references")
            .or_fail()?;

        let lines: HashSet<u32> = result.iter().map(|l| l.range.start.line).collect();
        assert!(lines.contains(&2));
        assert!(lines.contains(&3));
        assert!(lines.contains(&4));
        Ok(())
    }

    #[gtest]
    fn test_field_member_references_cross_file() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
            ---@class A
            ---@field x<??> integer
            local A = {}
        "#,
            vec![(
                "1.lua",
                r#"
                    ---@type A
                    local a
                    a.x = 1
                    print(a.x)
                "#,
            )],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 2,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 3,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 4,
                },
            ],
        ));
        Ok(())
    }

    // A `(partial)` class may be opened in several files; a class-factory receiver
    // (`local M = y3.class.get("World")`) resolves `self` through its own file's
    // `---@class (partial)` statement.
    #[gtest]
    fn test_field_member_references_partial_class() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
            ---@class LocalTimer
            ---@field resume fun(self: LocalTimer)
            local LocalTimer = {}

            ---@class (partial) World
            ---@field private _timeline_time<??>r LocalTimer?
            local M = y3.class.get("World")
        "#,
            vec![(
                "1.lua",
                r#"
                    ---@class (partial) World
                    local M = y3.class.get("World")

                    function M:resume()
                        self._timeline_timer:resume()
                    end
                "#,
            )],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 6,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 5,
                },
            ],
        ));
        Ok(())
    }

    // A method attached to a class-factory receiver (`function patch:create_mask`)
    // must be found from a typed receiver in another file (`self._mask:create_mask`).
    #[gtest]
    fn test_method_references_via_typed_field_receiver() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
            ---@class UI
            ---@field _tooltip_bound? boolean
            local patch = y3.class.get("UI")

            function patch:create_ma<??>sk(callback)
            end
        "#,
            vec![(
                "1.lua",
                r#"
                    ---@class Box
                    ---@field _mask UI
                    local Box = {}

                    function Box:on_refresh()
                        self._mask:create_mask(function() end)
                    end
                "#,
            )],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 5,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 6,
                },
            ],
        ));
        Ok(())
    }

    // A same-method runtime write (`self.f = ...`) must not shadow the `@field`
    // member for the read that follows it.
    #[gtest]
    fn test_field_member_references_class_factory_instance() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
            ---@class LocalTimer
            ---@field resume fun(self: LocalTimer)
            local LocalTimer = {}

            ---@class World
            ---@field _timeline_time<??>r LocalTimer?
            local M = y3.class.get("World")

            function M:tick()
                self._timeline_timer = LocalTimer.new()
                self._timeline_timer:resume()
            end
        "#,
            vec![],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 6,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 10,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 11,
                },
            ],
        ));
        Ok(())
    }

    // Bug shape 1: the method lives on a module-table class (`---@class` next to
    // `local M`), and the receiver arrives through two `@field` hops across files
    // (`Task.attach -> Controller.archive -> Archive`). The usage file is loaded
    // BEFORE the file that declares `Controller`, so the consumer index must
    // refresh when that class arrives.
    #[gtest]
    fn test_method_references_via_two_level_typed_field_receiver() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
            ---@class (partial) Archive
            local M = y3.class.get("Archive")

            function M:inspe<??>ct(slot)
            end
        "#,
            vec![
                (
                    "1.lua",
                    r#"
                        ---@class Task
                        ---@field attach Controller
                        local Task = {}

                        function Task:on_start()
                            self.attach.archive:inspect(1)
                        end
                    "#,
                ),
                (
                    "2.lua",
                    r#"
                        ---@class Controller
                        ---@field archive Archive
                        local Controller = {}
                    "#,
                ),
            ],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 4,
                },
                VirtualLocation {
                    file: "1.lua".to_string(),
                    line: 6,
                },
            ],
        ));
        Ok(())
    }

    // A method definition's own key is a declaration, not a usage.
    #[gtest]
    fn test_method_references_exclude_declaration_when_requested() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let (main_content, position) = check!(ProviderVirtualWorkspace::handle_file_content(
            r#"
                ---@class (partial) A
                local M = y3.class.get("A")

                function M:ru<??>n(x)
                    return x
                end

                ---@class Box
                ---@field a A
                local Box = {}

                function Box:tick()
                    self.a:run(1)
                end
            "#,
        ));
        let file_id = ws.def(&main_content);

        let lines_for = |include_declaration: bool| -> Result<Vec<u32>> {
            let mut lines = references(&ws.analysis, file_id, position, include_declaration)
                .ok_or("failed to get references")
                .or_fail()?
                .iter()
                .map(|location| location.range.start.line)
                .collect::<Vec<_>>();
            lines.sort();
            Ok(lines)
        };

        verify_eq!(lines_for(true)?, vec![4, 13])?;
        verify_eq!(lines_for(false)?, vec![13])
    }

    // Bug shape 2: a local function passed as a call argument
    // (`rule.bint(128):delayed(coin_up)`). The declaration is a separate result;
    // a usage-only request returns just the argument.
    #[gtest]
    fn test_local_function_argument_references_exclude_declaration() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let (main_content, position) = check!(ProviderVirtualWorkspace::handle_file_content(
            r#"
                local function coin_u<??>p(cur, old)
                    return cur + old
                end

                local rule = { bint = function(self, n) return self end }
                local config = { coin = rule.bint(128):delayed(coin_up) }
            "#,
        ));
        let file_id = ws.def(&main_content);

        let usage_lines = |include_declaration: bool| -> Result<Vec<u32>> {
            let mut lines = references(&ws.analysis, file_id, position, include_declaration)
                .ok_or("failed to get references")
                .or_fail()?
                .iter()
                .map(|location| location.range.start.line)
                .collect::<Vec<_>>();
            lines.sort();
            Ok(lines)
        };

        verify_eq!(usage_lines(true)?, vec![1, 6])?;
        verify_eq!(usage_lines(false)?, vec![6])
    }

    // Member declarations must honour `include_declaration` too: an `@field` key is
    // a declaration, not a usage, even though it comes from another file's index.
    #[gtest]
    fn test_member_references_exclude_declaration_when_requested() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let (main_content, position) = check!(ProviderVirtualWorkspace::handle_file_content(
            r#"
                ---@class A
                ---@field x<??> integer
                local A = {}

                ---@type A
                local a
                a.x = 1
                print(a.x)
            "#,
        ));
        let file_id = ws.def(&main_content);

        let result = references(&ws.analysis, file_id, position, false)
            .ok_or("failed to get references")
            .or_fail()?;
        let mut lines = result
            .iter()
            .map(|location| location.range.start.line)
            .collect::<Vec<_>>();
        lines.sort();
        verify_eq!(lines, vec![7, 8])
    }

    // A repeated member name along one chain (`w.parent.parent`) is a legitimate
    // hop, not a cycle: the per-chain key set is finite.
    #[gtest]
    fn test_repeated_member_references_along_chained_receiver() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        check!(ws.check_references(
            r#"
            ---@class Wrapper
            ---@field parent Wrapper
            local Wrapper = {}

            function Wrapper:ti<??>tle()
            end

            ---@type Wrapper
            local w
            w.parent.parent:title()
        "#,
            vec![],
            vec![
                VirtualLocation {
                    file: "".to_string(),
                    line: 5,
                },
                VirtualLocation {
                    file: "".to_string(),
                    line: 10,
                },
            ],
        ));
        Ok(())
    }

    // The consumer file is indexed before `A` exists. Without the type-name
    // dependency on the failed `---@type` resolution, its `a.x` result would stay
    // a stale negative and the field declaration would find no reference.
    #[gtest]
    fn test_field_references_refresh_after_late_type_declaration() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "use.lua",
            r#"
            ---@type A
            local a
            a.x = 1
        "#,
        );

        let (def_content, position) = check!(ProviderVirtualWorkspace::handle_file_content(
            r#"
            ---@class A
            ---@field x<??> integer
            local A = {}
        "#,
        ));
        let def_file = ws.def(&def_content);

        let result = references(&ws.analysis, def_file, position, true)
            .ok_or("failed to get references")
            .or_fail()?;
        let mut lines = result
            .iter()
            .map(|location| location.range.start.line)
            .collect::<Vec<_>>();
        lines.sort();
        verify_eq!(lines, vec![2, 3])
    }
}
