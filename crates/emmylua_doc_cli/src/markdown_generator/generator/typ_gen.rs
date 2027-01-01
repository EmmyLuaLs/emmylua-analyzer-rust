use crate::doc_links::{DocLinkIndex, DocPageRef, LinkContext};
use crate::doc_model::{DocMember, DocModel, DocType, DocTypeKind};
use crate::markdown_generator::{
    escape_type_name,
    generator::collect_property_with_links,
    markdown_types::{Doc, IndexStruct, MemberDoc, MkdocsIndex},
    render::{function_details_md, function_overloads_md, render_const_type, render_function_type},
};
use emmylua_code_analysis::RenderLevel;
use std::path::Path;
use tera::{Context, Tera};

pub fn generate_type_markdown(
    model: &DocModel,
    tl: &Tera,
    doc_type: &DocType,
    output: &Path,
    mkdocs_index: &mut MkdocsIndex,
    doc_links: &DocLinkIndex,
) -> Option<()> {
    let mut context = Context::new();
    let typ_name = simple_type_name(doc_type);
    let mut doc = Doc {
        name: typ_name,
        ..Default::default()
    };
    let links = LinkContext::new(doc_links, DocPageRef::for_type(doc_type), "");

    match doc_type.kind {
        DocTypeKind::Class => {
            generate_class_type_markdown(
                model,
                tl,
                doc_type,
                &mut doc,
                &mut context,
                output,
                mkdocs_index,
                &links,
            );
        }
        DocTypeKind::Enum => {
            generate_enum_type_markdown(
                model,
                tl,
                doc_type,
                &mut doc,
                &mut context,
                output,
                mkdocs_index,
                &links,
            );
        }
        DocTypeKind::Alias => {
            generate_alias_type_markdown(
                model,
                tl,
                doc_type,
                &mut doc,
                &mut context,
                output,
                mkdocs_index,
                &links,
            );
        }
    }
    Some(())
}

fn generate_class_type_markdown(
    model: &DocModel,
    tl: &Tera,
    doc_type: &DocType,
    doc: &mut Doc,
    context: &mut Context,
    output: &Path,
    mkdocs_index: &mut MkdocsIndex,
    links: &LinkContext,
) -> Option<()> {
    let typ_name = simple_type_name(doc_type);
    if let Some(index) = doc_type.full_name.rfind('.') {
        doc.namespace = Some(doc_type.full_name[..index].to_string());
    }
    doc.property = collect_property_with_links(&doc_type.property, Some(links));

    if !doc_type.bases.is_empty() {
        let super_type_texts: Vec<String> = doc_type
            .bases
            .iter()
            .map(|ty| model.render_type(ty, RenderLevel::Simple))
            .collect();
        doc.supers = Some(super_type_texts.join(", "));
    }

    let (methods, fields) = collect_owner_members(model, &doc_type.members, &typ_name, Some(links));
    if !methods.is_empty() {
        doc.methods = Some(methods);
    }
    if !fields.is_empty() {
        doc.fields = Some(fields);
    }

    context.insert("doc", &doc);
    let render_text = match tl.render("lua_type_template.tl", context) {
        Ok(text) => text,
        Err(e) => {
            log::error!("Failed to render template: {}", e);
            return None;
        }
    };

    let file_type_name = format!("{}.md", escape_type_name(&doc_type.full_name));
    mkdocs_index.types.push(IndexStruct {
        name: format!("class {}", typ_name),
        file: format!("types/{}", file_type_name.clone()),
    });

    let outpath = output.join(file_type_name);
    log::info!("Writing class file: {}", outpath.display());
    std::fs::write(outpath, render_text).ok()?;
    Some(())
}

fn generate_enum_type_markdown(
    model: &DocModel,
    tl: &Tera,
    doc_type: &DocType,
    doc: &mut Doc,
    context: &mut Context,
    output: &Path,
    mkdocs_index: &mut MkdocsIndex,
    links: &LinkContext,
) -> Option<()> {
    let typ_name = simple_type_name(doc_type);
    if let Some(index) = doc_type.full_name.rfind('.') {
        doc.namespace = Some(doc_type.full_name[..index].to_string());
    }
    doc.property = collect_property_with_links(&doc_type.property, Some(links));

    let field_members: Vec<MemberDoc> = doc_type
        .members
        .iter()
        .map(|member| MemberDoc {
            name: member.name.clone(),
            anchor: member.qualified_name(&typ_name),
            display: model.render_type(&member.ty, RenderLevel::Simple),
            property: collect_property_with_links(&member.property, Some(links)),
            ..Default::default()
        })
        .collect();
    if !field_members.is_empty() {
        doc.fields = Some(field_members);
    }

    context.insert("doc", &doc);
    let render_text = match tl.render("lua_enum_template.tl", context) {
        Ok(text) => text,
        Err(e) => {
            log::error!("Failed to render template: {}", e);
            return None;
        }
    };

    let file_type_name = format!("{}.md", escape_type_name(&doc_type.full_name));
    mkdocs_index.types.push(IndexStruct {
        name: format!("enum {}", typ_name),
        file: format!("types/{}", file_type_name.clone()),
    });

    let outpath = output.join(file_type_name);
    log::info!("Writing enum file: {}", outpath.display());
    std::fs::write(outpath, render_text).ok()?;
    Some(())
}

fn generate_alias_type_markdown(
    model: &DocModel,
    tl: &Tera,
    doc_type: &DocType,
    doc: &mut Doc,
    context: &mut Context,
    output: &Path,
    mkdocs_index: &mut MkdocsIndex,
    links: &LinkContext,
) -> Option<()> {
    let typ_name = simple_type_name(doc_type);
    if let Some(index) = doc_type.full_name.rfind('.') {
        doc.namespace = Some(doc_type.full_name[..index].to_string());
    }
    doc.property = collect_property_with_links(&doc_type.property, Some(links));

    if let Some(origin_typ) = &doc_type.alias_type {
        let origin_type_display = model.render_type(origin_typ, RenderLevel::Documentation);
        doc.display = Some(format!(
            "```lua\n(alias) {} = {}\n```\n",
            typ_name, origin_type_display
        ));
    }

    context.insert("doc", &doc);
    let render_text = match tl.render("lua_alias_template.tl", context) {
        Ok(text) => text,
        Err(e) => {
            log::error!("Failed to render template: {}", e);
            return None;
        }
    };

    let file_type_name = format!("{}.md", escape_type_name(&doc_type.full_name));
    mkdocs_index.types.push(IndexStruct {
        name: format!("alias {}", typ_name),
        file: format!("types/{}", file_type_name.clone()),
    });

    let outpath = output.join(file_type_name);
    log::info!("Writing alias file: {}", outpath.display());
    std::fs::write(outpath, render_text).ok()?;
    Some(())
}

/// A human-readable type name without namespace/qualification (`Iterator` for
/// `fun.Iterator`); page file names still use the full name.
fn simple_type_name(doc_type: &DocType) -> String {
    doc_type
        .full_name
        .rsplit('.')
        .next()
        .unwrap_or(&doc_type.full_name)
        .to_string()
}

pub(crate) fn collect_owner_members(
    model: &DocModel,
    members: &[DocMember],
    owner_name: &str,
    links: Option<&LinkContext>,
) -> (Vec<MemberDoc>, Vec<MemberDoc>) {
    let mut method_members: Vec<MemberDoc> = Vec::new();
    let mut field_members: Vec<MemberDoc> = Vec::new();

    for member in members {
        if member
            .property
            .visibility
            .is_some_and(|visibility| visibility != emmylua_parser::VisibilityKind::Public)
        {
            continue;
        }

        let title_name = member.qualified_name(owner_name);
        let property = collect_property_with_links(&member.property, links);
        if model
            .function_info(&member.ty, member.signature.as_ref())
            .is_some()
        {
            let display = render_function_type(
                model,
                &member.ty,
                member.signature.as_ref(),
                &title_name,
                false,
            );
            let details = function_details_md(model, &member.ty, member.signature.as_ref(), links)
                .unwrap_or_default();
            let overloads = function_overloads_md(model, member.signature.as_ref(), &title_name);
            method_members.push(MemberDoc {
                anchor: title_name.clone(),
                name: title_name,
                display,
                property,
                params: details.params,
                returns: details.returns,
                return_overloads: details.return_overloads,
                raises: details.raises,
                overloads,
            });
        } else if member.ty.is_const() {
            let display = render_const_type(model, &member.ty);
            field_members.push(MemberDoc {
                anchor: title_name.clone(),
                name: title_name.clone(),
                display: format!("```lua\n{title_name}: {display}\n```\n"),
                property,
                ..Default::default()
            });
        } else {
            let typ_display = model.render_type(&member.ty, RenderLevel::Detailed);
            field_members.push(MemberDoc {
                anchor: title_name.clone(),
                name: title_name.clone(),
                display: format!("```lua\n{title_name} : {typ_display}\n```\n"),
                property,
                ..Default::default()
            });
        }
    }

    (method_members, field_members)
}
