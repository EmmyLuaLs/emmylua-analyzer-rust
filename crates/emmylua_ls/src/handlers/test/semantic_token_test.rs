#[cfg(test)]
mod tests {
    use crate::handlers::{
        semantic_token::{SemanticTokenModifierKind, SemanticTokenTypeKind},
        test_lib::ProviderVirtualWorkspace,
    };
    use googletest::prelude::*;

    fn decode(data: &[u32]) -> Vec<(u32, u32, u32, u32, u32)> {
        let mut result = Vec::new();
        let mut line = 0;
        let mut col = 0;
        for chunk in data.as_chunks::<5>().0 {
            let delta_line = chunk[0];
            let delta_start = chunk[1];
            let length = chunk[2];
            let token_type = chunk[3];
            let token_modifiers = chunk[4];

            if delta_line > 0 {
                line += delta_line;
                col = 0;
            }
            col += delta_start;

            result.push((line, col, length, token_type, token_modifiers));
        }
        result
    }

    #[gtest]
    fn test_require_alias_prefix_is_namespace_in_index_expr() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file("mod.lua", "return {}");
        let main = ws.def_file(
            "main.lua",
            r#"local m = require("mod")
m.foo()
"#,
        );

        let data = ws.get_semantic_token_data_for_file(main)?;
        let tokens = decode(&data);

        let class_idx = SemanticTokenTypeKind::Class.to_u32();
        let namespace_idx = SemanticTokenTypeKind::Namespace.to_u32();
        let method_idx = SemanticTokenTypeKind::Method.to_u32();
        let readonly = SemanticTokenModifierKind::READONLY.to_u32();

        // `local m = require("mod")`
        verify_that!(&tokens, contains(eq(&(0, 6, 1, class_idx, readonly))))?;

        // `m.foo()`
        verify_that!(
            &tokens,
            all![
                contains(eq(&(1, 0, 1, namespace_idx, 0))),
                contains(eq(&(1, 2, 3, method_idx, 0))),
            ]
        )?;

        Ok(())
    }

    #[gtest]
    fn reassigned_require_alias_is_not_readonly() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file("mod.lua", "return {}");
        let data = ws.get_semantic_token_data(
            r#"local m = require("mod")
m = require("mod")
print(m)
"#,
        )?;
        let tokens = decode(&data);
        let class_idx = SemanticTokenTypeKind::Class.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(0, 6, 1, class_idx, 0))),
                contains(eq(&(1, 0, 1, class_idx, 0))),
                contains(eq(&(2, 6, 1, class_idx, 0))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn enum_table_members_use_enum_member_tokens() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"---@enum MyEnum
MyEnum = {
    AAA = 1,
    BBB = 2,
}
local x = MyEnum.AAA
"#,
        )?;
        let tokens = decode(&data);
        let enum_member = SemanticTokenTypeKind::EnumMember.to_u32();
        let declaration = SemanticTokenModifierKind::DECLARATION.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(2, 4, 3, enum_member, declaration))),
                contains(eq(&(3, 4, 3, enum_member, declaration))),
                contains(eq(&(5, 17, 3, enum_member, 0))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn member_assigned_enum_definition_is_property() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"local registry = {}
---@enum Choice
registry.Choice = {
    first = 13,
}
local value = registry.Choice.first
"#,
        )?;
        let tokens = decode(&data);
        let enum_member = SemanticTokenTypeKind::EnumMember.to_u32();
        let property = SemanticTokenTypeKind::Property.to_u32();
        let declaration = SemanticTokenModifierKind::DECLARATION.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(2, 9, 6, property, declaration))),
                contains(eq(&(3, 4, 5, enum_member, declaration))),
                contains(eq(&(5, 23, 6, property, 0))),
                contains(eq(&(5, 30, 5, enum_member, 0))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn readonly_variables_include_const_and_loop_bindings() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"local x <const> = 1
print(x)
for i = 1, 10 do
    print(i)
end
for k, v in pairs({}) do
    print(k, v)
end
---@readonly
local doc_const = {}
print(doc_const)
local mutable = 1
mutable = 2
print(mutable)
local untouched = 1
print(untouched)
"#,
        )?;
        let tokens = decode(&data);
        let variable = SemanticTokenTypeKind::Variable.to_u32();
        let declaration = SemanticTokenModifierKind::DECLARATION.to_u32();
        let readonly = SemanticTokenModifierKind::READONLY.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(0, 6, 1, variable, declaration | readonly))),
                contains(eq(&(1, 6, 1, variable, readonly))),
                contains(eq(&(2, 4, 1, variable, declaration | readonly))),
                contains(eq(&(3, 10, 1, variable, readonly))),
                contains(eq(&(5, 4, 1, variable, declaration | readonly))),
                contains(eq(&(5, 7, 1, variable, declaration | readonly))),
                contains(eq(&(6, 10, 1, variable, readonly))),
                contains(eq(&(6, 13, 1, variable, readonly))),
                contains(eq(&(9, 6, 9, variable, declaration | readonly))),
                contains(eq(&(10, 6, 9, variable, readonly))),
                contains(eq(&(11, 6, 7, variable, declaration))),
                contains(eq(&(12, 0, 7, variable, 0))),
                contains(eq(&(13, 6, 7, variable, 0))),
                contains(eq(&(14, 6, 9, variable, declaration | readonly))),
                contains(eq(&(15, 6, 9, variable, readonly))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn readonly_parameters_reflect_writes() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"local function f(untouched, written)
    written = written + 1
    return untouched + written
end
"#,
        )?;
        let tokens = decode(&data);
        let parameter = SemanticTokenTypeKind::Parameter.to_u32();
        let declaration = SemanticTokenModifierKind::DECLARATION.to_u32();
        let readonly = SemanticTokenModifierKind::READONLY.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(0, 17, 9, parameter, declaration | readonly))),
                contains(eq(&(0, 28, 7, parameter, declaration))),
                contains(eq(&(1, 4, 7, parameter, 0))),
                contains(eq(&(1, 14, 7, parameter, 0))),
                contains(eq(&(2, 11, 9, parameter, readonly))),
                contains(eq(&(2, 23, 7, parameter, 0))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn unresolved_call_callees_fall_back_to_function_or_method() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"local function use(target, value)
    target:doThing(value)
    Process(value)
end
"#,
        )?;
        let tokens = decode(&data);
        let method = SemanticTokenTypeKind::Method.to_u32();
        let function = SemanticTokenTypeKind::Function.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(1, 11, 7, method, 0))),
                contains(eq(&(2, 4, 7, function, 0))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn required_module_field_keeps_its_value_token_type() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        ws.def_file(
            "module.lua",
            r#"local data = {
    first = 1,
}
return data
"#,
        );
        let data = ws.get_semantic_token_data(
            r#"local data = require("module")
local value = data.first
"#,
        )?;
        let tokens = decode(&data);
        let namespace = SemanticTokenTypeKind::Namespace.to_u32();
        let property = SemanticTokenTypeKind::Property.to_u32();
        let method = SemanticTokenTypeKind::Method.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(1, 14, 4, namespace, 0))),
                contains(eq(&(1, 19, 5, property, 0))),
                not(contains(eq(&(1, 19, 5, method, 0)))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn table_value_fields_do_not_emit_property_declarations() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"local t = {
    1,
    name = 2,
    "text",
    other = 3,
}
"#,
        )?;
        let tokens = decode(&data);
        let property = SemanticTokenTypeKind::Property.to_u32();
        let declaration = SemanticTokenModifierKind::DECLARATION.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(2, 4, 4, property, declaration))),
                contains(eq(&(4, 4, 5, property, declaration))),
                not(contains(eq(&(1, 4, 1, property, declaration)))),
                not(contains(eq(&(3, 4, 6, property, declaration)))),
            ]
        )?;
        Ok(())
    }

    #[gtest]
    fn test_return_overload_tag_is_documentation_keyword() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"---@return_overload true, integer
"#,
        )?;
        let tokens = decode(&data);
        let keyword = SemanticTokenTypeKind::Keyword.to_u32();
        let doc = SemanticTokenModifierKind::DOCUMENTATION.to_u32();

        verify_that!(&tokens, contains(eq(&(0, 4, 15, keyword, doc))))?;
        Ok(())
    }
    #[gtest]
    fn test_raises_tag_is_documentation_keyword() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data("---@raises string\n")?;
        let tokens = decode(&data);
        let keyword = SemanticTokenTypeKind::Keyword.to_u32();
        let doc = SemanticTokenModifierKind::DOCUMENTATION.to_u32();

        verify_that!(&tokens, contains(eq(&(0, 4, 6, keyword, doc))))?;
        Ok(())
    }
    #[gtest]
    fn test_return_overload_rows_highlight_types() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(concat!(
            "--- @return_overload false, [string,string]\n",
            "--- @return_overload true, string\n",
        ))?;
        let tokens = decode(&data);
        let typ = SemanticTokenTypeKind::Type.to_u32();
        let variable = SemanticTokenTypeKind::Variable.to_u32();
        let default_library = SemanticTokenModifierKind::DEFAULT_LIBRARY.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(0, 21, 5, typ, 0))),
                contains(eq(&(0, 29, 6, typ, default_library))),
                contains(eq(&(0, 36, 6, typ, default_library))),
                contains(eq(&(1, 21, 4, typ, 0))),
                contains(eq(&(1, 27, 6, typ, default_library))),
                not(contains(eq(&(0, 29, 6, variable, 0)))),
                not(contains(eq(&(0, 36, 6, variable, 0)))),
                not(contains(eq(&(1, 27, 6, variable, 0)))),
            ]
        )?;
        Ok(())
    }
    #[gtest]
    fn test_mapped_type_parameter_is_highlighted() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"---@alias Pick<T, K> {[P in K]: T[P];}
"#,
        )?;
        let tokens = decode(&data);
        let typ = SemanticTokenTypeKind::Type.to_u32();
        let declaration = SemanticTokenModifierKind::DECLARATION.to_u32();

        verify_that!(
            &tokens,
            all![
                contains(eq(&(0, 23, 1, typ, declaration))),
                contains(eq(&(0, 34, 1, typ, 0))),
            ]
        )?;
        Ok(())
    }
    #[gtest]
    fn test_local_function() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let data = ws.get_semantic_token_data(
            r#"
            local function fix()
            end
            "#,
        )?;
        let tokens = decode(&data);
        let keyword = SemanticTokenTypeKind::Function.to_u32();
        let declaration = SemanticTokenModifierKind::DECLARATION.to_u32();
        let readonly = SemanticTokenModifierKind::READONLY.to_u32();

        verify_that!(
            &tokens,
            contains(eq(&(1, 27, 3, keyword, declaration | readonly)))
        )?;
        Ok(())
    }

    #[cfg(feature = "slow-tests")]
    fn make_issue_1028_repeated_prefix_guard_chain_content() -> String {
        let mut content = String::from("V_cfad19afc42b = V_cfad19afc42b or {}\n");
        for i in 0..600 {
            let table_key = 3_121_212;
            let field_key = 1_111_112 + i;
            content.push_str(&format!(
                "if V_cfad19afc42b[{table_key}] and V_cfad19afc42b[{table_key}][{field_key}] then\n    V_cfad19afc42b[{table_key}][{field_key}][\"__STR_{i}__\"] = \"__STR_{}__\"\nend\n\n",
                i + 1,
            ));
        }
        content
    }

    #[cfg(feature = "slow-tests")]
    // This used to never terminate: the repeated-prefix guard chain made flow
    // backtracking re-derive the same declaration-trace states along an
    // exponential number of merge routes (a chain of N guards entered
    // `trace_decl` ~2^N times — 393k calls at N=16). `semantic_model/flow.rs` now
    // memoizes those states on loop-free flow graphs, so the cost is linear and
    // this finishes in well under a second.
    #[gtest]
    fn test_issue_1028_i18n_semantic_tokens_repeated_prefix_guard_chain() -> Result<()> {
        let mut ws = ProviderVirtualWorkspace::new();
        let content = make_issue_1028_repeated_prefix_guard_chain_content();
        let file_id = ws.def_file("i18n.lua", &content);
        let data = ws.get_semantic_token_data_for_file(file_id)?;
        assert!(!data.is_empty());
        Ok(())
    }
}
