use std::collections::HashSet;

use super::{EmmyAnnotator, EmmyAnnotatorType};
use crate::util::parse_desc;
use emmylua_code_analysis::{Emmyrc, LuaDocument, SemanticModel, WorkspaceId};
use emmylua_parser::{
    LuaAst, LuaAstNode, LuaAstToken, LuaDocDescription, LuaForRangeStat, LuaForStat,
    LuaLocalFuncStat, LuaLocalStat, LuaNameExpr, LuaParamList,
};
use emmylua_parser_desc::DescItemKind;
use rowan::TextRange;

/// Semantic-based annotator: aggregates declarations and references, and switches between read-only/mutable using the declaration's readonly fact.
pub fn build_annotators(
    model: &SemanticModel<'_>,
    document: &LuaDocument,
    emmyrc: &Emmyrc,
) -> Vec<EmmyAnnotator> {
    let mut result = vec![];
    let mut use_range_set = HashSet::new();
    let Some(root) = model.chunk() else {
        return result;
    };

    for node in root.descendants::<LuaAst>() {
        match node {
            LuaAst::LuaLocalStat(local_stat) => {
                build_local_stat_annotator(
                    model,
                    document,
                    &mut use_range_set,
                    &mut result,
                    local_stat,
                );
            }
            LuaAst::LuaParamList(params_list) => {
                build_params_annotator(
                    model,
                    document,
                    &mut use_range_set,
                    &mut result,
                    params_list,
                );
            }
            LuaAst::LuaForStat(for_stat) => {
                build_for_stat_annotator(
                    model,
                    document,
                    &mut use_range_set,
                    &mut result,
                    for_stat,
                );
            }
            LuaAst::LuaForRangeStat(for_range_stat) => {
                build_for_range_annotator(
                    model,
                    document,
                    &mut use_range_set,
                    &mut result,
                    for_range_stat,
                );
            }
            LuaAst::LuaLocalFuncStat(local_func_stat) => {
                build_local_func_stat_annotator(
                    model,
                    document,
                    &mut use_range_set,
                    &mut result,
                    local_func_stat,
                );
            }
            LuaAst::LuaNameExpr(name_expr) => {
                build_name_expr_annotator(document, &mut use_range_set, &mut result, name_expr);
            }
            LuaAst::LuaDocDescription(description) => {
                if emmyrc.semantic_tokens.render_documentation_markup {
                    build_description_annotator(
                        model,
                        document,
                        emmyrc,
                        &mut use_range_set,
                        &mut result,
                        description,
                    );
                }
            }
            _ => {}
        }
    }

    result
}

fn build_local_stat_annotator(
    model: &SemanticModel<'_>,
    document: &LuaDocument,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    local_stat: LuaLocalStat,
) -> Option<()> {
    for local_name in local_stat.get_local_name_list() {
        let name_token = local_name.get_name_token()?;
        let range = name_token.get_range();
        let decl = model.decl_by_offset(name_token.get_position())?;
        push_decl_annotator(
            model,
            document,
            use_range_set,
            result,
            decl,
            range,
            EmmyAnnotatorType::ReadOnlyLocal,
            EmmyAnnotatorType::MutLocal,
        );
    }
    Some(())
}

fn build_params_annotator(
    model: &SemanticModel<'_>,
    document: &LuaDocument,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    param_list: LuaParamList,
) -> Option<()> {
    for param_name in param_list.get_params() {
        let name_token = param_name.get_name_token()?;
        let range = name_token.get_range();
        let decl = model.decl_by_offset(name_token.get_position())?;
        push_decl_annotator(
            model,
            document,
            use_range_set,
            result,
            decl,
            range,
            EmmyAnnotatorType::ReadonlyParam,
            EmmyAnnotatorType::MutParam,
        );
    }
    Some(())
}

fn build_for_stat_annotator(
    model: &SemanticModel<'_>,
    document: &LuaDocument,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    for_stat: LuaForStat,
) -> Option<()> {
    let name_token = for_stat.get_var_name()?;
    let range = name_token.get_range();
    let decl = model.decl_by_offset(name_token.get_position())?;
    push_decl_annotator(
        model,
        document,
        use_range_set,
        result,
        decl,
        range,
        EmmyAnnotatorType::ReadonlyParam,
        EmmyAnnotatorType::MutParam,
    );
    Some(())
}

fn build_for_range_annotator(
    model: &SemanticModel<'_>,
    document: &LuaDocument,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    for_stat: LuaForRangeStat,
) -> Option<()> {
    for name_token in for_stat.get_var_name_list() {
        let range = name_token.get_range();
        let decl = model.decl_by_offset(name_token.get_position())?;
        push_decl_annotator(
            model,
            document,
            use_range_set,
            result,
            decl,
            range,
            EmmyAnnotatorType::ReadonlyParam,
            EmmyAnnotatorType::MutParam,
        );
    }
    Some(())
}

fn build_local_func_stat_annotator(
    model: &SemanticModel<'_>,
    document: &LuaDocument,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    local_func_stat: LuaLocalFuncStat,
) -> Option<()> {
    let local_name = local_func_stat.get_local_name()?;
    let name_token = local_name.get_name_token()?;
    let range = name_token.get_range();
    let decl = model.decl_by_offset(name_token.get_position())?;
    push_decl_annotator(
        model,
        document,
        use_range_set,
        result,
        decl,
        range,
        EmmyAnnotatorType::ReadOnlyLocal,
        EmmyAnnotatorType::MutLocal,
    );
    Some(())
}

fn build_name_expr_annotator(
    document: &LuaDocument,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    name_expr: LuaNameExpr,
) -> Option<()> {
    let name_range = name_expr.get_range();
    if use_range_set.contains(&name_range) {
        return Some(());
    }

    let name_text = name_expr.get_name_text()?;
    if name_text == "self" || name_text == "_" {
        return Some(());
    }

    let mut annotator = EmmyAnnotator {
        typ: EmmyAnnotatorType::Global,
        ranges: vec![],
    };
    annotator.ranges.push(document.to_lsp_range(name_range)?);
    result.push(annotator);
    Some(())
}

fn build_description_annotator(
    _model: &SemanticModel<'_>,
    document: &LuaDocument,
    emmyrc: &Emmyrc,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    description: LuaDocDescription,
) -> Option<()> {
    let text = document.get_text();
    let items = parse_desc(WorkspaceId::Main, emmyrc, text, description, None);

    let mut strong = EmmyAnnotator {
        typ: EmmyAnnotatorType::DocStrong,
        ranges: vec![],
    };
    let mut em = EmmyAnnotator {
        typ: EmmyAnnotatorType::DocEm,
        ranges: vec![],
    };

    for item in items {
        match item.kind {
            DescItemKind::Em => {
                use_range_set.insert(item.range);
                em.ranges.push(document.to_lsp_range(item.range)?);
            }
            DescItemKind::Strong => {
                use_range_set.insert(item.range);
                strong.ranges.push(document.to_lsp_range(item.range)?);
            }
            _ => {}
        }
    }

    result.push(em);
    result.push(strong);
    Some(())
}

#[allow(clippy::too_many_arguments)]
fn push_decl_annotator(
    model: &SemanticModel<'_>,
    document: &LuaDocument,
    use_range_set: &mut HashSet<TextRange>,
    result: &mut Vec<EmmyAnnotator>,
    decl: emmylua_code_analysis::SemanticId,
    decl_range: TextRange,
    readonly_type: EmmyAnnotatorType,
    mut_type: EmmyAnnotatorType,
) -> Option<()> {
    let is_readonly = model
        .file_facts()
        .and_then(|facts| facts.decl_by_id(&decl))
        .is_some_and(|decl| decl.is_readonly());
    let mut annotator = EmmyAnnotator {
        typ: if is_readonly { readonly_type } else { mut_type },
        ranges: vec![],
    };

    use_range_set.insert(decl_range);
    annotator.ranges.push(document.to_lsp_range(decl_range)?);

    for ref_syntax in model.decl_references(&decl) {
        let range = ref_syntax.get_range();
        use_range_set.insert(range);
        annotator.ranges.push(document.to_lsp_range(range)?);
    }

    result.push(annotator);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_lib::ProviderVirtualWorkspace;

    #[test]
    fn decl_annotator_uses_readonly_fact() {
        let mut ws = ProviderVirtualWorkspace::new();
        let file_id = ws.def_file(
            "annotator.lua",
            r#"local written = 1
written = 2
local untouched = 1
print(untouched)
local constant <const> = 1
constant = 2
---@readonly
local annotated = 1
annotated = 2
"#,
        );
        let model = ws.analysis.semantic_model(file_id);
        let document = ws.analysis.db().document(file_id).expect("document");
        let emmyrc = ws.get_emmyrc();
        let annotators = build_annotators(&model, &document, &emmyrc);

        let annotator_at = |line: u32, character: u32| {
            annotators
                .iter()
                .find(|annotator| {
                    annotator
                        .ranges
                        .iter()
                        .any(|range| range.start.line == line && range.start.character == character)
                })
                .unwrap_or_else(|| panic!("no annotator at {line}:{character}"))
        };

        let written = annotator_at(0, 6);
        assert_eq!(written.typ, EmmyAnnotatorType::MutLocal);
        assert!(
            written
                .ranges
                .iter()
                .any(|range| range.start.line == 1 && range.start.character == 0)
        );

        let untouched = annotator_at(2, 6);
        assert_eq!(untouched.typ, EmmyAnnotatorType::ReadOnlyLocal);
        assert!(
            untouched
                .ranges
                .iter()
                .any(|range| range.start.line == 3 && range.start.character == 6)
        );

        // `<const>` and `---@readonly` locals stay read-only even though the file writes them.
        let constant = annotator_at(4, 6);
        assert_eq!(constant.typ, EmmyAnnotatorType::ReadOnlyLocal);
        assert!(
            constant
                .ranges
                .iter()
                .any(|range| range.start.line == 5 && range.start.character == 0)
        );
        let annotated = annotator_at(7, 6);
        assert_eq!(annotated.typ, EmmyAnnotatorType::ReadOnlyLocal);
        assert!(
            annotated
                .ranges
                .iter()
                .any(|range| range.start.line == 8 && range.start.character == 0)
        );
    }
}
