use emmylua_parser::{LuaAstNode, LuaClosureExpr, LuaSyntaxId, LuaSyntaxKind, LuaTableExpr};
use lsp_types::SymbolKind;

use super::builder::{DocumentSymbolBuilder, LuaSymbol};

pub fn closure_param_detail(closure: &LuaClosureExpr) -> Option<String> {
    let param_list = closure.get_params_list()?;
    let detail_text = format!(
        "({})",
        param_list
            .get_params()
            .map(|param| {
                if param.is_dots() {
                    "...".to_string()
                } else {
                    param
                        .get_name_token()
                        .map(|token| token.get_name_text().to_string())
                        .unwrap_or_default()
                }
            })
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Some(detail_text)
}

pub fn build_closure_expr_symbol(
    builder: &mut DocumentSymbolBuilder,
    closure: LuaClosureExpr,
    parent_id: LuaSyntaxId,
) -> LuaSyntaxId {
    let parent_kind = closure.syntax().parent().map(|parent| parent.kind().into());
    let convert_parent_to_function = matches!(
        parent_kind,
        Some(LuaSyntaxKind::TableFieldAssign | LuaSyntaxKind::TableFieldValue)
    );
    let needs_own_symbol = match parent_kind {
        Some(LuaSyntaxKind::LocalFuncStat | LuaSyntaxKind::FuncStat) => false,
        Some(_) if convert_parent_to_function => false,
        _ => true,
    };

    let detail = closure_param_detail(&closure);
    let mut effective_parent = parent_id;

    if needs_own_symbol {
        let symbol = LuaSymbol::new(
            "closure".to_string(),
            detail.clone(),
            SymbolKind::MODULE,
            closure.get_range(),
        );

        effective_parent =
            builder.add_node_symbol(closure.syntax().clone(), symbol, Some(parent_id));
    } else if convert_parent_to_function {
        builder.with_symbol_mut(&parent_id, |symbol| {
            symbol.set_kind(SymbolKind::FUNCTION);
            symbol.set_detail(detail.clone());
        });
    }

    if let Some(param_list) = closure.get_params_list() {
        for param in param_list.get_params() {
            let Some(decl_id) = builder.decl_by_offset(param.get_position()) else {
                continue;
            };
            let typ = builder.type_of_decl(&decl_id);
            let desc = builder.get_symbol_kind_and_detail(Some(&typ));
            let Some(decl) = builder.decl_by_id(&decl_id) else {
                continue;
            };
            let symbol = LuaSymbol::with_selection_range(
                decl.name.to_string(),
                desc.1,
                desc.0,
                decl.name_range,
                decl.name_range,
            );

            builder.add_node_symbol(param.syntax().clone(), symbol, Some(effective_parent));
        }
    }

    effective_parent
}

pub fn build_table_symbol(
    builder: &mut DocumentSymbolBuilder,
    table: LuaTableExpr,
    parent_id: LuaSyntaxId,
    inline_to_parent: bool,
) -> LuaSyntaxId {
    let table_id = if inline_to_parent {
        parent_id
    } else {
        let symbol = LuaSymbol::new(
            "table".to_string(),
            None,
            SymbolKind::STRUCT,
            table.get_range(),
        );

        builder.add_node_symbol(table.syntax().clone(), symbol, Some(parent_id))
    };

    if table.is_object() {
        for field in table.get_fields() {
            if !field.is_assign_field() {
                continue;
            }
            let Some(key) = field.get_field_key() else {
                continue;
            };
            let name = key.get_path_part();
            let range = field.get_range();
            let selection_range = key.get_range().unwrap_or(range);
            let symbol = LuaSymbol::with_selection_range(
                name,
                None,
                SymbolKind::FIELD,
                range,
                selection_range,
            );

            builder.add_node_symbol(field.syntax().clone(), symbol, Some(table_id));
        }
    }

    table_id
}
