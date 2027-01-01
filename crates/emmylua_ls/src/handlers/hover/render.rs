use emmylua_code_analysis::{
    LuaType, SemanticModel, humanize_semantic_type, humanize_semantic_type_hover,
};

fn contains_table_literal(ty: &LuaType) -> bool {
    match ty {
        LuaType::TableConst(_) => true,
        LuaType::Union(union) => union.iter().any(contains_table_literal),
        LuaType::Intersection(intersection) => {
            intersection.get_types().iter().any(contains_table_literal)
        }
        LuaType::Instance(instance) => contains_table_literal(instance.get_base()),
        _ => false,
    }
}

pub fn humanize(model: &SemanticModel<'_>, ty: &LuaType) -> String {
    if contains_table_literal(ty) {
        humanize_semantic_type_hover(model, ty)
    } else {
        humanize_semantic_type(model, ty)
    }
}
