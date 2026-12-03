//! # enum_value_mismatch - the constant compared with an enum variable is not in the enum value set
//!
//! M0: `enum_var == constant` (if/elseif condition): the constant literal text must be in the set of enum `@field` value nodes
//! text set. Typed extraction of `@field` constant values (IntegerConst etc.) is left for later.

use emmylua_parser::{
    BinaryOperator, LuaAst, LuaAstNode, LuaExpr, LuaIndexKey, LuaLiteralToken, LuaTableExpr,
};

use crate::semantic_db::def::{TypeDef, TypeDefKind};
use crate::semantic_model::SemanticModel;
use crate::{DiagnosticCode, LuaMemberKey, LuaType};

use super::{CheckContext, Checker};

pub struct EnumValueMismatchChecker;

impl Checker for EnumValueMismatchChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::EnumValueMismatch];

    fn check(context: &mut CheckContext<'_>, semantic_model: &SemanticModel<'_>) {
        let Some(tree) = semantic_model.syntax_tree() else {
            return;
        };
        let root = tree.get_red_root();
        for node in root.descendants().filter_map(LuaAst::cast) {
            let condition_expr = match node {
                LuaAst::LuaIfStat(if_stat) => if_stat.get_condition_expr(),
                LuaAst::LuaElseIfClauseStat(elseif_stat) => elseif_stat.get_condition_expr(),
                _ => None,
            };
            if let Some(expr) = condition_expr {
                check_condition(context, semantic_model, &expr);
            }
        }
    }
}

fn check_condition(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    condition_expr: &LuaExpr,
) {
    let LuaExpr::BinaryExpr(binary_expr) = condition_expr else {
        return;
    };
    let Some(op_token) = binary_expr.get_op_token() else {
        return;
    };
    if !matches!(
        op_token.get_op(),
        BinaryOperator::OpEq | BinaryOperator::OpNe
    ) {
        return;
    }
    let Some((left_expr, right_expr)) = binary_expr.get_exprs() else {
        return;
    };
    let left_type = semantic_model.type_of_expr(left_expr.get_syntax_id());
    let right_type = semantic_model.type_of_expr(right_expr.get_syntax_id());
    // The left side is an enum variable and the right side is a constant (or vice versa).
    check_pair(context, semantic_model, &right_expr, &left_type);
    check_pair(context, semantic_model, &left_expr, &right_type);
}

fn check_pair(
    context: &mut CheckContext<'_>,
    semantic_model: &SemanticModel<'_>,
    value_expr: &LuaExpr,
    enum_type: &LuaType,
) {
    let (LuaType::Ref(id) | LuaType::Def(id)) = enum_type else {
        return;
    };
    let Some(def) = semantic_model.type_def_of(id) else {
        return;
    };
    if def.kind != TypeDefKind::Enum {
        return;
    }
    // Constant literal text.
    let Some(value_text) = literal_text(value_expr) else {
        return;
    };
    // Enum value text set: `@field` (owner=TypeDef) plus runtime table fields (`local Status = {...}`, owner=Decl).
    let tree = semantic_model.syntax_tree().expect("tree");
    let root = tree.get_red_root();
    let mut member_refs = semantic_model.members_of_owner(&def.id).as_slice().to_vec();
    if let Some(facts) = semantic_model.file_facts_of(def.file_id) {
        // The runtime table behind `---@enum Name` may be named differently
        // (`local AddType = {...}` for a dotted `Attribute.AddType`).
        let decl = facts
            .decl_named(def.name.as_str())
            .or_else(|| def.owner_syntax.and_then(|s| facts.decl_by_owner_syntax(s)));
        if let Some(decl) = decl {
            member_refs.extend(semantic_model.members_of_owner(&decl.id).iter().cloned());
        }
    }
    let mut enum_value_texts: Vec<String> = member_refs
        .iter()
        .filter_map(|member_ref| {
            let facts = semantic_model.file_facts_of(member_ref.file_id)?;
            let member = facts.member_by_id(&member_ref.id)?;
            if def.flags.enum_key {
                // `(key)` enums compare against the keys, not stored values.
                return match &member.key {
                    LuaMemberKey::Name(name) => Some(name.to_string()),
                    LuaMemberKey::Integer(i) => Some(i.to_string()),
                    LuaMemberKey::None => None,
                };
            }
            let value_syntax = member.value_syntax?;
            let node = value_syntax.to_node_from_root(&root)?;
            // Runtime member: LuaExpr literal; `@field`: doc type literal node.
            if let Some(text) = LuaExpr::cast(node.clone()).and_then(|expr| literal_text(&expr)) {
                return Some(text);
            }
            let raw = node.text().to_string();
            Some(raw.trim_matches(['"', '\'']).to_string())
        })
        .collect();
    // Member-assignment pattern (`---@enum X` above `M.X = {...}`): the value
    // table is stored under the member identity, not the TypeDef/Decl owner, so
    // read its fields straight from the owning statement (in the def's file).
    enum_value_texts.extend(owner_table_texts(&def, semantic_model));
    if enum_value_texts.iter().any(|text| text == &value_text) {
        return;
    }
    // Comparing against nil is the standard unset check.
    if value_text == "nil" {
        return;
    }
    context.add_diagnostic(
        DiagnosticCode::EnumValueMismatch,
        value_expr.get_range(),
        t!(
            "Value '%{value}' does not match any enum value. Expected one of: %{enum_values}",
            value = value_text,
            enum_values = enum_value_texts.join(", ")
        ),
    );
}

/// Key/value texts of the enum's owner-statement table literal
/// (`---@enum X` above `M.X = {...}`): `(key)` enums accept the keys,
/// ordinary enums the value literals.
fn owner_table_texts(def: &TypeDef, semantic_model: &SemanticModel) -> Vec<String> {
    let Some(owner_syntax) = def.owner_syntax else {
        return Vec::new();
    };
    let Some(def_tree) = semantic_model.syntax_tree_of(def.file_id) else {
        return Vec::new();
    };
    let Some(owner_node) = owner_syntax.to_node_from_root(&def_tree.get_red_root()) else {
        return Vec::new();
    };
    let Some(table) = owner_node.descendants().find_map(LuaTableExpr::cast) else {
        return Vec::new();
    };
    table
        .get_fields_with_keys()
        .iter()
        .filter_map(|(field, key)| {
            if def.flags.enum_key {
                table_field_key_text(key)
            } else {
                field
                    .get_value_expr()
                    .and_then(|value| literal_text(&value))
            }
        })
        .collect()
}

/// Text of an explicit table field key (name / bracket string / integer).
fn table_field_key_text(key: &LuaIndexKey) -> Option<String> {
    match key {
        LuaIndexKey::Name(token) => Some(token.get_name_text().to_string()),
        LuaIndexKey::String(token) => Some(token.get_value()),
        LuaIndexKey::Integer(token) => Some(format!("{}", token.get_number_value())),
        LuaIndexKey::Idx(index) => Some(index.to_string()),
        _ => None,
    }
}

/// Text of a literal expression (number / string / boolean).
fn literal_text(expr: &LuaExpr) -> Option<String> {
    let LuaExpr::LiteralExpr(lit) = expr else {
        return None;
    };
    match lit.get_literal()? {
        LuaLiteralToken::Number(number) => Some(format!("{}", number.get_number_value())),
        LuaLiteralToken::String(str) => Some(str.get_value()),
        LuaLiteralToken::Bool(bool) => Some(bool.is_true().to_string()),
        LuaLiteralToken::Nil(_) => Some("nil".to_string()),
        _ => None,
    }
}
