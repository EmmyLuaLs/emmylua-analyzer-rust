//! The editor and the numeric hover must agree on both the enum and the
//! literal it describes. Keep the edit range restricted to one signed integer.
use std::{fmt::Write, rc::Rc};

use emmylua_code_analysis::{EmmyLuaAnalysis, FileId, FlagEnum, LuaDocument, SemanticModel};
use emmylua_parser::{
    LuaAstNode, LuaExpr, LuaSyntaxToken, LuaTokenKind, LuaUnaryExpr, UnaryOperator,
};
use lsp_types::{
    Hover, HoverContents, MarkupContent, MarkupKind, Position, Range, TextDocumentPositionParams,
    request::Request,
};
use rowan::{TextRange, TextSize};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::context::{
    CancelSource, RequestOutcome, ServerContextSnapshot, UpdateEvent, snapshot_query,
};
use crate::handlers::hover::desc::member_description;

/// Return the flag members and the editable integer range at a document position.
/// Clients can replace just that range after toggling a bit.
pub enum FlagsRequest {}

impl Request for FlagsRequest {
    type Params = TextDocumentPositionParams;
    type Result = Option<FlagInfo>;
    const METHOD: &'static str = "emmy/flags";
}

// Decimal strings preserve all 64 bits across JSON and JavaScript.
#[derive(Debug, Serialize, Deserialize)]
pub struct FlagInfo {
    range: Range,
    name: String,
    value: String,
    flags: Vec<FlagItem>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FlagItem {
    name: String,
    value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

pub async fn on_flags(
    context: ServerContextSnapshot,
    params: TextDocumentPositionParams,
    cancel_token: CancellationToken,
) -> RequestOutcome<FlagInfo> {
    // didChange is queued asynchronously. An older literal can have the same
    // value and a longer range, which would overwrite text after the number.
    let (done, ready) = tokio::sync::oneshot::channel();
    if context.update_tx().send(UpdateEvent::Flush(done)).is_err() {
        return RequestOutcome::Missing;
    }
    tokio::select! {
        _ = cancel_token.cancelled() => return RequestOutcome::Cancelled(CancelSource::Client),
        result = ready => if result.is_err() { return RequestOutcome::Missing; },
    }
    snapshot_query(context.analysis(), cancel_token, move |analysis| {
        let file = analysis.get_file_id(&params.text_document.uri)?;
        flag_info(analysis, file, params.position)
    })
    .await
}

fn flag_info(analysis: &EmmyLuaAnalysis, file: FileId, position: Position) -> Option<FlagInfo> {
    let model = analysis.semantic_model(file);
    let document = analysis.db().document(file)?;
    let (literal, range) = literal_at(&model, &document, position)?;
    Some(FlagInfo {
        range,
        name: literal.flags.name.clone(),
        value: literal.value.to_string(),
        flags: literal
            .flags
            .members
            .iter()
            .map(|flag| FlagItem {
                name: flag.key.to_path(),
                value: flag.value.to_string(),
                description: member_description(&model, &flag.id).text,
            })
            .collect(),
    })
}

struct FlagLiteral {
    range: TextRange,
    value: i64,
    flags: Rc<FlagEnum>,
}

fn literal_at(
    model: &SemanticModel,
    document: &LuaDocument,
    position: Position,
) -> Option<(FlagLiteral, Range)> {
    // A source edit must use UTF-16 columns even when the generic position
    // mapper counts Unicode scalars. Never let a large column cross a line.
    let line = document.get_line_range(position.line as usize)?;
    let text = document.get_text_slice(line).trim_end_matches(['\r', '\n']);
    let mut chars = text.chars();
    let mut column = position.character;
    while column > 0 {
        column = column.checked_sub(chars.next()?.len_utf16() as u32)?;
    }
    let offset = line.start() + TextSize::from((text.len() - chars.as_str().len()) as u32);
    let chunk = model.chunk()?;
    // Allow invoking the editor immediately after the last digit.
    let literal = chunk
        .syntax()
        .token_at_offset(offset)
        .find_map(|token| FlagLiteral::new(model, &token))?;
    // A validated signed integer contains only ASCII, so each byte within
    // the literal is exactly one UTF-16 unit.
    let start = position
        .character
        .checked_sub(u32::from(offset - literal.range.start()))?;
    let end = start + u32::from(literal.range.len());
    Some((
        literal,
        Range::new(
            Position::new(position.line, start),
            Position::new(position.line, end),
        ),
    ))
}

impl FlagLiteral {
    fn new(model: &SemanticModel, token: &LuaSyntaxToken) -> Option<Self> {
        let expr = match token.kind().into() {
            LuaTokenKind::TkInt => {
                let expr = LuaExpr::cast(token.parent()?)?;
                match expr.get_parent::<LuaUnaryExpr>() {
                    Some(unary) if unary.get_op_token()?.get_op() == UnaryOperator::OpUnm => {
                        LuaExpr::UnaryExpr(unary)
                    }
                    _ => expr,
                }
            }
            LuaTokenKind::TkMinus => LuaExpr::UnaryExpr(LuaUnaryExpr::cast(token.parent()?)?),
            _ => return None,
        };
        // Reject invalid/incomplete literals as well as comments or newlines
        // between the minus sign and the digits. No edit should remove trivia.
        // Replacing `-0` in `return-0` with `1` would create `return1`.
        if matches!(expr, LuaExpr::UnaryExpr(_))
            && expr
                .syntax()
                .first_token()?
                .prev_token()
                .is_some_and(|prev| {
                    prev.text()
                        .ends_with(|ch: char| ch.is_alphanumeric() || ch == '_')
                })
        {
            return None;
        }
        let source = expr.syntax().text().to_string();
        let digits = source
            .strip_prefix('-')
            .unwrap_or(&source)
            .trim_start_matches([' ', '\t']);
        if !valid_integer(digits) {
            return None;
        }
        Some(Self {
            range: expr.get_range(),
            value: model.constant_integer(&expr)?,
            flags: model.flags_for_literal(&expr)?,
        })
    }
}

fn valid_integer(text: &str) -> bool {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => !hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit()),
        None => !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit()),
    }
}

pub(super) fn literal_hover(
    model: &SemanticModel,
    document: &LuaDocument,
    position: Position,
) -> Option<Hover> {
    let (literal, range) = literal_at(model, document, position)?;
    Some(value_hover(
        model,
        &literal.flags,
        literal.value,
        literal.range.start(),
        range,
    ))
}

pub(super) fn value_hover(
    model: &SemanticModel,
    flags: &FlagEnum,
    value: i64,
    offset: TextSize,
    range: Range,
) -> Hover {
    let (code, table) = render(model, flags, value, offset);
    Hover {
        range: Some(range),
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: format!("```lua\n{code}\n```\n\n---\n\n{table}"),
        }),
    }
}

pub(super) fn render(
    model: &SemanticModel,
    flags: &FlagEnum,
    value: i64,
    offset: TextSize,
) -> (String, String) {
    let mut code = format!("{} = {value}", flags.name);
    if let Some(bits) = flags.describe_at(model, offset, value)
        && bits != value.to_string()
        && bits.chars().count() <= 120
        && !bits.contains(['\n', '\r', '`'])
    {
        let _ = write!(code, "  -- {bits}");
    }
    let mut table = format!("{}\n| :--- | ---: | :--- |", t!("hover.flags.header"));
    for flag in &flags.members {
        let name = flag
            .key
            .to_path()
            .replace(['\n', '\r'], " ")
            .replace('|', "\\|");
        let name = if name.contains('`') {
            let fence = "`".repeat(name.matches('`').count() + 1);
            format!("{fence} {name} {fence}")
        } else {
            format!("`{name}`")
        };
        let state = if flag.is_set(value) {
            "**true**"
        } else {
            "false"
        };
        let _ = write!(table, "\n| {name} | {} | {state} |", flag.value);
    }
    let unknown = value & !flags.mask;
    if unknown != 0 {
        let _ = write!(
            table,
            "\n\n{}",
            t!("hover.flags.unknownBits", bits = format!("{unknown:#x}"))
        );
    }
    (code, table)
}

#[cfg(test)]
mod tests;
