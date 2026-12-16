use emmylua_code_analysis::LuaType;

use crate::doc_links::{DocLinkIndex, DocPageRef, LinkContext};
use crate::doc_model::{
    DocDetailParam, DocGlobal, DocMember, DocModel, DocModule, DocType, DocTypeKind,
};
use crate::html_generator::html_type::{self, TypeLinker};
use crate::html_generator::types::{HtmlDoc, HtmlMember, HtmlParam};
use crate::markdown_generator::generator::collect_property;

use super::html_type::{render_const_type_html, render_function_signature_html, render_type_html};
use super::markdown::render_markdown_with_links;
use super::render::{html_escape, signature_pre};

/// Rendering context shared by page generators.
pub struct GenContext<'a> {
    pub model: &'a DocModel,
    /// Maps a type declaration id to a page href (prefixed relative to the
    /// page being generated).
    pub linker: &'a TypeLinker<'a>,
    /// Symbol index used to resolve intra-doc links in descriptions.
    pub links: &'a DocLinkIndex,
}

const ROOT_PREFIX: &str = "../";

pub fn build_type_doc(ctx: &GenContext, doc_type: &DocType) -> Option<HtmlDoc> {
    let typ_name = doc_type.full_name.clone();
    let mut doc = HtmlDoc {
        name: typ_name,
        ..Default::default()
    };
    let links = LinkContext::new(ctx.links, DocPageRef::for_type(doc_type), ROOT_PREFIX);

    match doc_type.kind {
        DocTypeKind::Class => build_class_doc(ctx, doc_type, &mut doc, &links),
        DocTypeKind::Enum => build_enum_doc(ctx, doc_type, &mut doc, &links),
        DocTypeKind::Alias => build_alias_doc(ctx, doc_type, &mut doc, &links),
    }
    Some(doc)
}

fn build_class_doc(ctx: &GenContext, doc_type: &DocType, doc: &mut HtmlDoc, links: &LinkContext) {
    let model = ctx.model;
    doc.kind = "class".to_string();
    doc.title = format!("class {}", doc.name);
    if let Some(index) = doc_type.full_name.rfind('.') {
        doc.set_namespace(&doc_type.full_name[..index]);
    }
    doc.set_property(collect_property(&doc_type.property), Some(links));

    if !doc_type.bases.is_empty() {
        let super_texts: Vec<String> = doc_type
            .bases
            .iter()
            .map(|super_typ| render_type_html(model, super_typ, ctx.linker))
            .collect();
        doc.set_supers(super_texts.join(", "));
    }

    let (methods, fields) = collect_members(ctx, &doc_type.members, &doc_type.name, links);
    doc.methods = methods;
    doc.fields = fields;
}

fn build_enum_doc(ctx: &GenContext, doc_type: &DocType, doc: &mut HtmlDoc, links: &LinkContext) {
    doc.kind = "enum".to_string();
    doc.title = format!("enum {}", doc.name);
    if let Some(index) = doc_type.full_name.rfind('.') {
        doc.set_namespace(&doc_type.full_name[..index]);
    }
    doc.set_property(collect_property(&doc_type.property), Some(links));

    let (_, fields) = collect_members(ctx, &doc_type.members, &doc_type.name, links);
    doc.fields = fields;
}

fn build_alias_doc(ctx: &GenContext, doc_type: &DocType, doc: &mut HtmlDoc, links: &LinkContext) {
    let model = ctx.model;
    doc.kind = "alias".to_string();
    doc.title = format!("alias {}", doc.name);
    if let Some(index) = doc_type.full_name.rfind('.') {
        doc.set_namespace(&doc_type.full_name[..index]);
    }
    doc.set_property(collect_property(&doc_type.property), Some(links));

    if let Some(origin_typ) = &doc_type.alias_type {
        let is_union = matches!(origin_typ, LuaType::Union(_) | LuaType::MultiLineUnion(_));
        let style = if is_union {
            html_type::TypeStyle::Multiline
        } else {
            html_type::TypeStyle::Inline
        };
        let origin_type_display =
            html_type::render_type_style(model, origin_typ, ctx.linker, style);
        let name = html_escape(&doc.name);
        doc.display = Some(if is_union {
            signature_pre(format!("(alias) {name} =\n{origin_type_display}"))
        } else {
            signature_pre(format!("(alias) {name} = {origin_type_display}"))
        });
    }
}

pub fn build_module_doc(ctx: &GenContext, module: &DocModule) -> Option<HtmlDoc> {
    let mut doc = HtmlDoc {
        kind: "module".to_string(),
        name: module.name.clone(),
        title: format!("module {}", module.name),
        ..Default::default()
    };
    let links = LinkContext::new(ctx.links, DocPageRef::for_module(&module.name), ROOT_PREFIX);
    doc.set_property(collect_property(&module.property), Some(&links));

    let members = ctx.model.members_for_module(module);
    let (methods, fields) = collect_members(ctx, &members, &module.name, &links);
    doc.methods = methods;
    doc.fields = fields;
    Some(doc)
}

pub fn build_global_doc(ctx: &GenContext, global: &DocGlobal) -> Option<HtmlDoc> {
    let name = global.name.clone();
    let mut doc = HtmlDoc {
        kind: "global".to_string(),
        name: name.clone(),
        title: format!("global {}", name),
        ..Default::default()
    };
    let links = LinkContext::new(ctx.links, DocPageRef::for_global(&name), ROOT_PREFIX);
    doc.set_property(collect_property(&global.property), Some(&links));

    match &global.ty {
        LuaType::TableConst(_) | LuaType::Instance(_) => {
            let members = ctx.model.members_for_global(global);
            let (methods, fields) = collect_members(ctx, &members, &name, &links);
            doc.methods = methods;
            doc.fields = fields;
        }
        _ => build_simple_global(ctx, global, &mut doc, &links),
    }
    Some(doc)
}

fn build_simple_global(
    ctx: &GenContext,
    global: &DocGlobal,
    doc: &mut HtmlDoc,
    links: &LinkContext,
) {
    let model = ctx.model;
    let name = &global.name;
    let ty = &global.ty;
    if let Some(func) = model.function_info(ty, global.signature.as_ref()) {
        doc.display = Some(signature_pre(render_function_signature_html(
            model,
            ty,
            global.signature.as_ref(),
            name,
            false,
            ctx.linker,
        )));
        if let Some(details) = model.function_details(ty, global.signature.as_ref()) {
            doc.params = html_params(model, &details.params, ctx.linker, Some(links));
            doc.returns = html_params(model, &details.returns, ctx.linker, Some(links));
            doc.return_overloads = details
                .return_overloads
                .iter()
                .map(|row| html_params(model, row, ctx.linker, Some(links)))
                .collect();
            doc.raises = details
                .raises
                .iter()
                .map(|raise| HtmlParam {
                    name: raise.name.clone(),
                    type_html: raise
                        .ty
                        .as_ref()
                        .map(|ty| render_type_html(model, ty, ctx.linker))
                        .unwrap_or_default(),
                    description: raise
                        .description
                        .as_deref()
                        .map(|description| render_markdown_with_links(description, Some(links))),
                })
                .collect();
        }
        doc.overloads =
            html_type::signature_overloads_html(model, &func.overloads, name, ctx.linker)
                .into_iter()
                .map(signature_pre)
                .collect();
    } else if ty.is_const() {
        let typ_display = render_const_type_html(model, ty, ctx.linker);
        doc.display = Some(signature_pre(format!(
            "{}: {}",
            html_escape(name),
            typ_display
        )));
    } else {
        let typ_display = render_type_html(model, ty, ctx.linker);
        doc.display = Some(signature_pre(format!(
            "{} : {}",
            html_escape(name),
            typ_display
        )));
    }
}

/// Renders a field path like `Vector.x` with syntax highlighting
/// (`owner` as variable, `.` as operator, `name` as property).
fn field_name_html(owner: &str, member: &DocMember) -> String {
    let separator = if member.key.is_name() {
        "<span class=\"hl-op\">.</span>"
    } else {
        ""
    };
    format!(
        "<span class=\"hl-var\">{}</span>{separator}<span class=\"hl-prop\">{}</span>",
        html_escape(owner),
        html_escape(&member.name)
    )
}

/// Collects public methods and fields of a member owner with linked signatures.
pub fn collect_members(
    ctx: &GenContext,
    members: &[DocMember],
    owner_name: &str,
    links: &LinkContext,
) -> (Vec<HtmlMember>, Vec<HtmlMember>) {
    let model = ctx.model;
    let mut methods = Vec::new();
    let mut fields = Vec::new();

    for member in members {
        if member
            .property
            .visibility
            .is_some_and(|visibility| visibility != emmylua_parser::VisibilityKind::Public)
        {
            continue;
        }

        let title_name = member.qualified_name(owner_name);
        let property = collect_property(&member.property);

        if let Some(func) = model.function_info(&member.ty, member.signature.as_ref()) {
            let display = signature_pre(render_function_signature_html(
                model,
                &member.ty,
                member.signature.as_ref(),
                &title_name,
                false,
                ctx.linker,
            ));
            let mut html_member = HtmlMember::from_property(
                title_name.clone(),
                member.name.clone(),
                display,
                property,
                Some(links),
            );
            if let Some(details) = model.function_details(&member.ty, member.signature.as_ref()) {
                html_member.params = html_params(model, &details.params, ctx.linker, Some(links));
                html_member.returns = html_params(model, &details.returns, ctx.linker, Some(links));
                html_member.return_overloads = details
                    .return_overloads
                    .iter()
                    .map(|row| html_params(model, row, ctx.linker, Some(links)))
                    .collect();
                html_member.raises = details
                    .raises
                    .iter()
                    .map(|raise| HtmlParam {
                        name: raise.name.clone(),
                        type_html: raise
                            .ty
                            .as_ref()
                            .map(|ty| render_type_html(model, ty, ctx.linker))
                            .unwrap_or_default(),
                        description: raise.description.as_deref().map(|description| {
                            render_markdown_with_links(description, Some(links))
                        }),
                    })
                    .collect();
            }
            html_member.overloads = html_type::signature_overloads_html(
                model,
                &func.overloads,
                &title_name,
                ctx.linker,
            )
            .into_iter()
            .map(signature_pre)
            .collect();
            methods.push(html_member);
        } else if member.ty.is_const() {
            let const_type_display = render_const_type_html(model, &member.ty, ctx.linker);
            let display = signature_pre(format!(
                "{}<span class=\"hl-op\">:</span> {}",
                field_name_html(owner_name, member),
                const_type_display
            ));
            fields.push(HtmlMember::from_property(
                title_name,
                member.name.clone(),
                display,
                property,
                Some(links),
            ));
        } else {
            let typ_display = render_type_html(model, &member.ty, ctx.linker);
            let display = signature_pre(format!(
                "{} <span class=\"hl-op\">:</span> {}",
                field_name_html(owner_name, member),
                typ_display
            ));
            fields.push(HtmlMember::from_property(
                title_name,
                member.name.clone(),
                display,
                property,
                Some(links),
            ));
        }
    }

    methods.sort_by(|a, b| a.short_name.cmp(&b.short_name));
    fields.sort_by(|a, b| a.short_name.cmp(&b.short_name));

    (methods, fields)
}

fn html_params(
    model: &DocModel,
    rows: &[DocDetailParam],
    linker: &TypeLinker,
    links: Option<&LinkContext>,
) -> Vec<HtmlParam> {
    rows.iter()
        .map(|param| HtmlParam {
            name: param.name.clone(),
            type_html: param
                .ty
                .as_ref()
                .map(|ty| render_type_html(model, ty, linker))
                .unwrap_or_default(),
            description: param
                .description
                .as_deref()
                .map(|description| render_markdown_with_links(description, links)),
        })
        .collect()
}
