//! Lua format specifiers inside a literal bound to a FormatString parameter.

use std::{borrow::Cow, fmt::Write};

use emmylua_code_analysis::{
    SemanticModel,
    format_string::{FormatPart, Value, can_complete_directive, conversions, parse, render},
};
use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaAstToken, LuaExpr, LuaStringToken, string_token_prefix_bytes,
};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionTextEdit,
    CompletionTriggerKind, Documentation, InsertTextFormat, Range, TextEdit,
};
use rowan::{TextRange, TextSize};

use crate::handlers::completion::completion_builder::CompletionBuilder;

use super::{CompletionContext, CompletionProvider, ProviderDecision};

pub struct FormatStringProvider;

impl CompletionProvider for FormatStringProvider {
    fn name(&self) -> &'static str {
        "format_string"
    }

    fn supports(&self, builder: &CompletionBuilder) -> bool {
        matches!(builder.context, CompletionContext::FormatString(_))
    }

    fn complete(&self, builder: &mut CompletionBuilder) -> ProviderDecision {
        if let CompletionContext::FormatString(Some(prefix)) = builder.context
            && !builder.is_cancelled()
        {
            add_specifiers(builder, prefix);
        }
        ProviderDecision::Stop
    }
}

pub(super) fn context(builder: &CompletionBuilder) -> Option<CompletionContext> {
    let cursor = builder.position_offset;
    if let Some(token) = LuaStringToken::cast(builder.trigger_token.clone())
        && let Some(text) = token
            .get_text()
            .get(..usize::from(cursor.checked_sub(token.get_position())?))
        && let Some(percent) = text.rfind('%')
    {
        let (before, spec) = text.split_at(percent);
        let can_complete = can_complete_directive(&builder.semantic_model, spec)
            .filter(|_| escaped_percent(&token, before) == Some(false));
        // The last retrigger closes the list. A fresh request outside a
        // directive can still complete paths, e.g. in "images/|icon_%d.png".
        let retrigger =
            builder.trigger_kind == CompletionTriggerKind::TRIGGER_FOR_INCOMPLETE_COMPLETIONS;
        if (can_complete.is_some() || retrigger)
            && builder.semantic_model.is_format_string_fragment(&token)
        {
            let range = (can_complete == Some(true))
                .then(|| TextRange::new(cursor - TextSize::of(spec), cursor));
            return Some(CompletionContext::FormatString(range));
        }
    }

    // A newly typed '%' must not open an unrelated list after modulo or '%%'.
    (builder.trigger_kind == CompletionTriggerKind::TRIGGER_CHARACTER
        && builder
            .document
            .get_text()
            .get(..usize::from(cursor))?
            .ends_with('%'))
    .then_some(CompletionContext::FormatString(None))
}

// Find the preceding string in a chain of concatenations. Stop at unknown
// values so a dynamic prefix never prevents suggestions in a literal.
fn previous_fragment(token: &LuaStringToken) -> Option<LuaStringToken> {
    let mut expr = token.get_parent::<LuaExpr>()?;
    let mut previous = loop {
        let parent = expr.get_parent::<LuaExpr>()?;
        match &parent {
            LuaExpr::ParenExpr(_) => {}
            LuaExpr::BinaryExpr(binary)
                if binary.get_op_token()?.get_op() == BinaryOperator::OpConcat =>
            {
                let left = binary.get_left_expr()?;
                if left != expr {
                    break left;
                }
            }
            _ => return None,
        }
        expr = parent;
    };
    loop {
        previous = match previous {
            LuaExpr::LiteralExpr(literal) => return literal.token(),
            LuaExpr::ParenExpr(paren) => paren.get_expr()?,
            LuaExpr::BinaryExpr(binary)
                if binary.get_op_token()?.get_op() == BinaryOperator::OpConcat =>
            {
                binary.get_exprs()?.1
            }
            _ => return None,
        };
    }
}

fn escaped_percent(token: &LuaStringToken, before: &str) -> Option<bool> {
    // Count consecutive percent signs in the Lua value, but keep the edit
    // range in source bytes. Both "\37%" and "%" .. "%" mean one literal '%'.
    let mut bytes = if let Some(long) = before.strip_prefix('[') {
        let (_, body) = long.split_once('[')?;
        // Lua discards the first newline in a long string.
        let body = body
            .strip_prefix("\r\n")
            .or_else(|| body.strip_prefix("\n\r"))
            .or_else(|| body.strip_prefix(['\r', '\n']))
            .unwrap_or(body);
        Cow::Borrowed(body.as_bytes())
    } else if before.contains('\\') {
        Cow::Owned(string_token_prefix_bytes(token.syntax(), before.len())?)
    } else {
        Cow::Borrowed(before.get(1..)?.as_bytes())
    };
    let mut current = token.clone();
    let mut escaped = false;
    loop {
        let count = bytes.iter().rev().take_while(|&&b| b == b'%').count();
        escaped ^= count % 2 != 0;
        if count < bytes.len() {
            break;
        }
        let Some(previous) = previous_fragment(&current) else {
            break;
        };
        bytes = Cow::Owned(previous.get_value().into_bytes());
        current = previous;
    }
    Some(escaped)
}

fn add_specifiers(builder: &mut CompletionBuilder, prefix_range: TextRange) -> Option<()> {
    let document = builder.document.clone();
    let prefix = document.get_text_slice(prefix_range);
    let start = prefix_range.start();
    // Manual completion can edit an existing specifier. When '%' was just
    // typed, the following characters already belonged to the surrounding text.
    let mut end = builder.position_offset;
    if builder.is_invoked() {
        let rest = document.get_text_slice(TextRange::new(
            start,
            builder.trigger_token.text_range().end(),
        ));
        match parse(&builder.semantic_model, rest).next()?.1 {
            FormatPart::Spec(directive, _) => end = start + TextSize::of(directive),
            FormatPart::Text("%") => end = start + TextSize::of("%%"),
            _ => {}
        }
    }
    let range = document.to_lsp_range(TextRange::new(start, end))?;

    for conversion in conversions(&builder.semantic_model).chars() {
        add_item(builder, range, format!("{prefix}{conversion}"), None, None);
    }

    // Never replace a user's width or precision with a preset once they
    // have entered their own digits.
    for (label, key, snippet) in [
        ("%.2f", "precision", Some("%.${1:2}f")),
        ("%04d", "zeroPad", Some("%0${1:4}d")),
        ("%-8s", "left", Some("%-${1:8}s")),
        ("%.4s", "limit", Some("%.${1:4}s")),
        ("%+d", "sign", None),
        ("% d", "space", None),
        ("%#x", "alternate", None),
    ] {
        if label.starts_with(prefix) && label.len() > prefix.len() + 1 {
            add_item(builder, range, label.into(), Some(key), snippet);
        }
    }
    Some(())
}

// Use the same parser and renderer as hover so the example reflects any
// modifiers already typed and only valid conversions are suggested.
fn example(model: &SemanticModel, label: &str) -> Option<(&'static str, String)> {
    let spec = match parse(model, label).next()?.1 {
        FormatPart::Text("%") => return Some(("percent", r#"string.format("%%") → "%""#.into())),
        FormatPart::Spec(_, spec) => spec,
        _ => return None,
    };
    let (key, sample) = match spec.conversion {
        's' => ("string", Value::String("hello")),
        'd' | 'i' => ("integer", Value::Integer(42)),
        'f' | 'F' => ("fixed", Value::Number(12.3456)),
        'q' => ("quoted", Value::String("Lua")),
        'c' => ("byte", Value::Integer(65)),
        'u' => ("unsigned", Value::Integer(42)),
        'o' => ("octal", Value::Integer(42)),
        'x' => ("hex", Value::Integer(42)),
        'X' => ("hexUpper", Value::Integer(42)),
        'e' => ("scientific", Value::Number(42.0)),
        'E' => ("scientificUpper", Value::Number(42.0)),
        'g' => ("general", Value::Number(1234567.0)),
        'G' => ("generalUpper", Value::Number(1234567.0)),
        'a' => ("hexFloat", Value::Number(3.5)),
        'A' => ("hexFloatUpper", Value::Number(3.5)),
        'p' => {
            return Some((
                "pointer",
                format!(r#"string.format("{label}", {{}}) → "0x…""#),
            ));
        }
        _ => return None,
    };
    let input = match sample {
        Value::Integer(i) => i.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("{s:?}"),
        _ => return None,
    };
    let mut example = format!(r#"string.format("{label}", {input})"#);
    if let Some(output) = render(model, &spec, sample) {
        let _ = write!(example, " → {output:?}");
    }
    Some((key, example))
}

fn add_item(
    builder: &mut CompletionBuilder,
    range: Range,
    label: String,
    preset: Option<&str>,
    snippet: Option<&str>,
) {
    let Some((conversion, example)) = example(&builder.semantic_model, &label) else {
        return;
    };
    let key = preset.unwrap_or(conversion);
    let description = t!(format!("completion.format.{key}")).to_string();
    let snippet = snippet.filter(|_| builder.snippet_support);
    let new_text = snippet.unwrap_or(&label).to_owned();
    // Keep commonly used conversions and precision near the top, ahead
    // of punctuation such as the space flag in "% d".
    let rank = match key {
        "string" => 0,
        "integer" if label.ends_with('d') => 1,
        "fixed" if label.ends_with('f') => 2,
        "precision" => 3,
        "zeroPad" => 4,
        "percent" => 5,
        _ => 6,
    };
    builder.add_completion_item(CompletionItem {
        sort_text: Some(format!("{rank}{label}")),
        label,
        label_details: Some(CompletionItemLabelDetails {
            description: Some(description.clone()),
            detail: None,
        }),
        kind: Some(CompletionItemKind::VALUE),
        detail: Some(description),
        documentation: Some(Documentation::String(example)),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
        insert_text_format: snippet.map(|_| InsertTextFormat::SNIPPET),
        ..Default::default()
    });
}
