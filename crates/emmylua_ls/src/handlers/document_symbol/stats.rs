use emmylua_code_analysis::LuaType;
use emmylua_parser::{
    LuaAssignStat, LuaAstNode, LuaAstToken, LuaDoStat, LuaExpr, LuaForRangeStat, LuaForStat,
    LuaFuncStat, LuaIfClauseStat, LuaIfStat, LuaLocalFuncStat, LuaLocalStat, LuaNameToken,
    LuaSyntaxId, LuaVarExpr,
};
use lsp_types::SymbolKind;
use rowan::TextRange;

use super::builder::{DocumentSymbolBuilder, LuaSymbol};
use super::expr::closure_param_detail;

#[derive(Clone)]
pub struct SymbolBinding {
    pub symbol_id: LuaSyntaxId,
    pub value_expr: Option<LuaExpr>,
}

pub struct IfSymbolContext {
    pub if_id: LuaSyntaxId,
    pub clause_symbols: Vec<(LuaIfClauseStat, LuaSyntaxId)>,
}

fn binding_range(name_range: TextRange, value_expr: Option<&LuaExpr>) -> TextRange {
    match value_expr {
        Some(value) => name_range.cover(value.get_range()),
        None => name_range,
    }
}

fn variable_symbol(
    builder: &DocumentSymbolBuilder,
    name: String,
    name_range: TextRange,
    range: TextRange,
    decl_id: &emmylua_code_analysis::SemanticId,
) -> LuaSymbol {
    let typ = builder.type_of_decl(decl_id);
    let desc =
        builder.get_symbol_kind_and_detail((!matches!(typ, LuaType::Unknown)).then_some(&typ));
    LuaSymbol::with_selection_range(name, desc.1, desc.0, range, name_range)
}

pub fn build_local_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    local_stat: LuaLocalStat,
    parent_id: LuaSyntaxId,
) -> Vec<SymbolBinding> {
    let local_names: Vec<_> = local_stat.get_local_name_list().collect();
    let local_values: Vec<_> = local_stat.get_value_exprs().collect();
    let simple_local = local_names.len() == 1;
    let mut bindings = Vec::new();

    for (index, local_name) in local_names.into_iter().enumerate() {
        let Some(name_token) = local_name.get_name_token() else {
            continue;
        };
        let Some(decl_id) = builder.decl_by_offset(name_token.get_position()) else {
            continue;
        };
        let name_range = name_token.get_range();
        let value_expr = local_values.get(index).cloned();
        let range = if simple_local {
            local_stat.get_range()
        } else {
            binding_range(name_range, value_expr.as_ref())
        };
        let symbol = variable_symbol(
            builder,
            name_token.get_name_text().to_string(),
            name_range,
            range,
            &decl_id,
        );
        let symbol_id =
            builder.add_node_symbol(local_name.syntax().clone(), symbol, Some(parent_id));
        bindings.push(SymbolBinding {
            symbol_id,
            value_expr,
        });
    }

    bindings
}

pub fn build_assign_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    assign_stat: LuaAssignStat,
    parent_id: LuaSyntaxId,
) -> Vec<SymbolBinding> {
    let (vars, exprs) = assign_stat.get_var_and_expr_list();
    let simple_var = vars.len() == 1;
    let mut bindings = Vec::new();

    for (index, var) in vars.into_iter().enumerate() {
        let LuaVarExpr::NameExpr(name_expr) = &var else {
            continue;
        };
        let Some(name_token) = name_expr.get_name_token() else {
            continue;
        };
        let Some(decl_id) = builder.decl_by_offset(name_token.get_position()) else {
            continue;
        };
        let name_range = name_token.get_range();
        let value_expr = exprs.get(index).cloned();
        let range = if simple_var {
            assign_stat.get_range()
        } else {
            binding_range(name_range, value_expr.as_ref())
        };
        let symbol = variable_symbol(
            builder,
            name_token.get_name_text().to_string(),
            name_range,
            range,
            &decl_id,
        );
        let symbol_id = builder.add_node_symbol(var.syntax().clone(), symbol, Some(parent_id));
        bindings.push(SymbolBinding {
            symbol_id,
            value_expr,
        });
    }

    bindings
}

fn build_loop_variable_symbol(
    builder: &mut DocumentSymbolBuilder,
    token: LuaNameToken,
    parent_id: LuaSyntaxId,
) -> Option<()> {
    let decl_id = builder.decl_by_offset(token.get_position())?;
    let name_range = token.get_range();
    let symbol = variable_symbol(
        builder,
        token.get_name_text().to_string(),
        name_range,
        name_range,
        &decl_id,
    );
    builder.add_token_symbol(token.syntax().clone(), symbol, Some(parent_id));
    Some(())
}

pub fn build_for_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    for_stat: LuaForStat,
    parent_id: LuaSyntaxId,
) -> LuaSyntaxId {
    let for_symbol = LuaSymbol::new(
        "for".to_string(),
        None,
        SymbolKind::MODULE,
        for_stat.get_range(),
    );
    let for_symbol_id =
        builder.add_node_symbol(for_stat.syntax().clone(), for_symbol, Some(parent_id));

    if let Some(iter_token) = for_stat.get_var_name() {
        build_loop_variable_symbol(builder, iter_token, for_symbol_id);
    }
    for_symbol_id
}

pub fn build_for_range_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    for_range_stat: LuaForRangeStat,
    parent_id: LuaSyntaxId,
) -> LuaSyntaxId {
    let for_symbol = LuaSymbol::new(
        "for in".to_string(),
        None,
        SymbolKind::MODULE,
        for_range_stat.get_range(),
    );
    let for_in_id =
        builder.add_node_symbol(for_range_stat.syntax().clone(), for_symbol, Some(parent_id));

    for var in for_range_stat.get_var_name_list() {
        build_loop_variable_symbol(builder, var, for_in_id);
    }

    for_in_id
}

pub fn build_local_func_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    local_func: LuaLocalFuncStat,
    parent_id: LuaSyntaxId,
) -> Option<LuaSyntaxId> {
    let func_name = local_func.get_local_name()?;
    let name_token = func_name.get_name_token()?;
    let detail = local_func
        .get_closure()
        .and_then(|closure| closure_param_detail(&closure));
    let symbol = LuaSymbol::with_selection_range(
        name_token.get_name_text().to_string(),
        detail,
        SymbolKind::FUNCTION,
        local_func.get_range(),
        name_token.get_range(),
    );

    Some(builder.add_node_symbol(local_func.syntax().clone(), symbol, Some(parent_id)))
}

pub fn build_func_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    func: &LuaFuncStat,
    parent_id: LuaSyntaxId,
) -> Option<LuaSyntaxId> {
    let func_name = func.get_func_name()?;
    let name = func_name.syntax().text().to_string().trim().to_string();
    let detail = func
        .get_closure()
        .and_then(|closure| closure_param_detail(&closure));
    let symbol = LuaSymbol::with_selection_range(
        name,
        detail,
        SymbolKind::FUNCTION,
        func.get_range(),
        func_name.get_range(),
    );

    Some(builder.add_node_symbol(func.syntax().clone(), symbol, Some(parent_id)))
}

pub fn build_if_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    if_stat: &LuaIfStat,
    parent_id: LuaSyntaxId,
) -> IfSymbolContext {
    let if_symbol = LuaSymbol::new(
        "if".to_string(),
        None,
        SymbolKind::MODULE,
        if_stat.get_range(),
    );
    let if_id = builder.add_node_symbol(if_stat.syntax().clone(), if_symbol, Some(parent_id));
    let mut clause_symbols = Vec::new();

    for branch in if_stat.get_all_clause() {
        let name = match &branch {
            LuaIfClauseStat::Else(_) => "else",
            LuaIfClauseStat::ElseIf(_) => "elseif",
        };
        let symbol = LuaSymbol::new(
            name.to_string(),
            None,
            SymbolKind::MODULE,
            branch.get_range(),
        );
        let clause_id = builder.add_node_symbol(branch.syntax().clone(), symbol, Some(if_id));
        clause_symbols.push((branch, clause_id));
    }

    IfSymbolContext {
        if_id,
        clause_symbols,
    }
}

pub fn build_do_stat_symbol(
    builder: &mut DocumentSymbolBuilder,
    do_stat: &LuaDoStat,
    parent_id: LuaSyntaxId,
) -> LuaSyntaxId {
    let symbol = LuaSymbol::new(
        "do end".to_string(),
        None,
        SymbolKind::MODULE,
        do_stat.get_range(),
    );
    builder.add_node_symbol(do_stat.syntax().clone(), symbol, Some(parent_id))
}
