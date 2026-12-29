use emmylua_code_analysis::{
    LuaType, SemanticModel, humanize_semantic_type, humanize_semantic_type_hover,
};

pub fn humanize(model: &SemanticModel<'_>, ty: &LuaType) -> String {
    if matches!(ty, LuaType::TableConst(_)) {
        humanize_semantic_type_hover(model, ty)
    } else {
        humanize_semantic_type(model, ty)
    }
}
