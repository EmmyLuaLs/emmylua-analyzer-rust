use crate::common::render_typ;
use crate::doc_links::LinkContext;
use crate::doc_model::{DocModel, DocSignature};
use crate::markdown_generator::markdown_types::MemberParam;
use emmylua_code_analysis::{LuaType, RenderLevel};

fn render_param_type(model: &DocModel, ty: Option<&LuaType>) -> Option<String> {
    let text = render_typ(model, ty?, RenderLevel::Documentation);
    if text.is_empty() { None } else { Some(text) }
}

/// Rendered parameter, return-value and raises rows of a function.
#[derive(Debug, Default)]
pub struct FunctionDetails {
    pub params: Vec<MemberParam>,
    pub returns: Vec<MemberParam>,
    pub return_overloads: Vec<Vec<MemberParam>>,
    pub raises: Vec<MemberParam>,
}

/// Extracts parameter, return-value and raises rows for a function member.
///
/// Signature-backed functions use their explicit `---@param` / `---@return` /
/// `---@raises` annotations, so type-only and described entries stay visible
/// while inferred returns do not leak into the detail table. `DocFunction`
/// members (for example `---@field add fun(a: number): number`) fall back to
/// the function type itself.
pub fn function_details_md(
    model: &DocModel,
    typ: &LuaType,
    signature: Option<&DocSignature>,
    links: Option<&LinkContext>,
) -> Option<FunctionDetails> {
    let details = model.function_details(typ, signature)?;

    let mut params = details
        .params
        .iter()
        .map(|param| MemberParam {
            name: param.name.clone(),
            type_text: render_param_type(model, param.ty.as_ref()),
            description: param.description.clone(),
        })
        .collect::<Vec<_>>();
    let mut returns = details
        .returns
        .iter()
        .map(|ret| MemberParam {
            name: ret.name.clone(),
            type_text: render_param_type(model, ret.ty.as_ref()),
            description: ret.description.clone(),
        })
        .collect::<Vec<_>>();
    let mut return_overloads = details
        .return_overloads
        .iter()
        .map(|row| {
            row.iter()
                .map(|ret| MemberParam {
                    name: ret.name.clone(),
                    type_text: render_param_type(model, ret.ty.as_ref()),
                    description: ret.description.clone(),
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut raises = details
        .raises
        .iter()
        .map(|raise| MemberParam {
            name: raise.name.clone(),
            type_text: render_param_type(model, raise.ty.as_ref()),
            description: raise.description.clone(),
        })
        .collect::<Vec<_>>();

    if let Some(links) = links {
        for row in params
            .iter_mut()
            .chain(returns.iter_mut())
            .chain(raises.iter_mut())
        {
            row.description = row
                .description
                .as_deref()
                .map(|description| links.rewrite_markdown(description));
        }
        for ret in return_overloads.iter_mut().flatten() {
            ret.description = ret
                .description
                .as_deref()
                .map(|description| links.rewrite_markdown(description));
        }
    }

    Some(FunctionDetails {
        params,
        returns,
        return_overloads,
        raises,
    })
}

/// Renders the `---@overload` signatures of a signature-backed function as
/// markdown code blocks. Plain `DocFunction` types carry no overloads.
pub fn function_overloads_md(
    model: &DocModel,
    signature: Option<&DocSignature>,
    func_name: &str,
) -> Vec<String> {
    signature
        .map(|signature| {
            signature
                .overloads
                .iter()
                .map(|overload| render_function_type(model, overload, None, func_name, false))
                .collect()
        })
        .unwrap_or_default()
}

pub fn render_const_type(model: &DocModel, typ: &LuaType) -> String {
    let const_value = model.render_type(typ, RenderLevel::Documentation);

    match typ {
        LuaType::IntegerConst(_) | LuaType::DocIntegerConst(_) => {
            format!("integer = {}", const_value)
        }
        LuaType::FloatConst(_) => format!("number = {}", const_value),
        LuaType::StringConst(_) | LuaType::DocStringConst(_) => format!("string = {}", const_value),
        _ => const_value,
    }
}

pub fn render_function_type(
    model: &DocModel,
    typ: &LuaType,
    signature: Option<&DocSignature>,
    func_name: &str,
    is_local: bool,
) -> String {
    let local_prev = if is_local { "local " } else { "" };
    let Some(func) = model.function_info(typ, signature) else {
        return format!("```lua\n{}function {}\n```\n", local_prev, func_name);
    };

    let async_prev = if func.is_async { "async " } else { "" };
    let params = if !func.params.is_empty() {
        func.params
            .iter()
            .map(|param| match &param.ty {
                Some(ty) => format!(
                    "{}: {}",
                    param.name,
                    render_typ(model, ty, RenderLevel::Documentation)
                ),
                None => param.name.clone(),
            })
            .collect::<Vec<_>>()
    } else if let Some(signature) = signature {
        signature
            .params
            .iter()
            .map(|param| match &param.ty {
                Some(ty) => format!(
                    "{}: {}",
                    param.name,
                    render_typ(model, ty, RenderLevel::Documentation)
                ),
                None => param.name.clone(),
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let ret_strs = if !func.returns.is_empty() {
        func.returns
            .iter()
            .map(|ty| render_typ(model, ty, RenderLevel::Documentation))
            .collect::<Vec<_>>()
            .join(", ")
    } else if let Some(signature) = signature {
        signature
            .returns
            .iter()
            .map(|ret| render_typ(model, &ret.ty, RenderLevel::Documentation))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        String::new()
    };

    let mut result = String::new();
    result.push_str("```lua\n");
    result.push_str(async_prev);
    result.push_str(local_prev);
    result.push_str("function ");
    result.push_str(func_name);
    result.push('(');
    if params.len() > 1 {
        result.push('\n');
        for param in &params {
            result.push_str("  ");
            result.push_str(param);
            result.push_str(",\n");
        }
        result.pop(); // Remove the last comma
        result.pop(); // Remove the last newline
        result.push('\n');
    } else {
        result.push_str(&params.join(", "));
    }
    result.push(')');
    if ret_strs.len() > 15 {
        result.push('\n');
    }

    if !ret_strs.is_empty() && ret_strs != "unknown" {
        result.push_str("-> ");
        result.push_str(&ret_strs);
    }
    result.push_str("\n```\n");

    result
}
