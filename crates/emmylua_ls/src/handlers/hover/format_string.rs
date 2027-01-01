use emmylua_code_analysis::format_string::{
    FormatPart, FormatSpec, Value, parse, preview_literal, render,
};
use emmylua_code_analysis::{LuaType, SemanticModel};
use emmylua_parser::{
    BinaryOperator, LuaAstNode, LuaAstToken, LuaExpr, LuaLiteralToken, LuaStringToken,
    LuaSyntaxToken,
};

const PREVIEW_BYTES: usize = 2048;

pub(super) fn preview(model: &SemanticModel<'_>, token: &LuaSyntaxToken) -> Option<String> {
    if !token.text().contains(['%', '\\']) {
        return None;
    }
    let args = model.format_string_args(&LuaStringToken::cast(token.clone())?)?;
    let text = preview_literal(token)?;
    if !text.contains('%') {
        return None;
    }

    let mut args = model.format_operands(&args);
    let mut output = String::new();
    let mut requires_luajit_21 = false;
    for (index, (_, part)) in parse(model, &text).enumerate() {
        if index >= 128 || output.len() >= PREVIEW_BYTES {
            output.push('…');
            break;
        }
        match part {
            FormatPart::Text(text) => {
                let remaining = PREVIEW_BYTES - output.len();
                if text.len() > remaining {
                    output.push_str(&text[..text.floor_char_boundary(remaining)]);
                    output.push('…');
                    break;
                }
                output.push_str(text);
            }
            FormatPart::Spec(directive, spec) => {
                requires_luajit_21 |= spec.requires_luajit_21;
                let arg = args.next();
                if let Some(value) = arg
                    .as_ref()
                    .and_then(|(_, source, ty)| render_operand(model, source, ty, &spec))
                {
                    output.push_str(&value);
                } else {
                    // Keep the directive visible when a value is only known at runtime.
                    output.push('⟨');
                    if let Some((expr @ (LuaExpr::NameExpr(_) | LuaExpr::IndexExpr(_)), ..)) = arg
                        && expr.get_range().len() <= 48.into()
                    {
                        output.push_str(&expr.get_text());
                        output.push_str(" · ");
                    }
                    output.push_str(directive);
                    output.push('⟩');
                }
            }
            FormatPart::Invalid(_) => return None,
        }
    }
    let mut preview = markdown(&output);
    if requires_luajit_21 {
        preview.push_str("\n\n");
        preview.push_str(&t!("hover.formatLuaJit21"));
    }
    Some(preview)
}

fn render_operand(
    model: &SemanticModel<'_>,
    source: &LuaExpr,
    ty: &LuaType,
    spec: &FormatSpec,
) -> Option<String> {
    let value = match ty {
        LuaType::StringConst(s) | LuaType::DocStringConst(s) => {
            // The source preserves byte escapes and physical line endings.
            if let LuaExpr::LiteralExpr(literal) = source
                && let Some(LuaLiteralToken::String(token)) = literal.get_literal()
            {
                let text = preview_literal(token.syntax())?;
                return render(model, spec, Value::String(&text));
            }
            // Inferred Latin-1 characters may stand for individual raw bytes.
            if s.contains(|c| matches!(c, '\u{80}'..='\u{ff}' | '\r')) {
                return None;
            }
            Value::String(s)
        }
        LuaType::FloatConst(n) => Value::Number(*n),
        LuaType::BooleanConst(b) | LuaType::DocBooleanConst(b) => Value::Boolean(*b),
        LuaType::Nil => Value::Nil,
        _ => {
            let n = ty.as_integer_const()?;
            // The analyzer can fold an exact quotient to an integer; Lua's
            // division operator always yields a float, even for 1 / 1.
            if matches!(spec.conversion, 's' | 'q')
                && let LuaExpr::BinaryExpr(binary) = source
                && binary.get_op_token()?.get_op() == BinaryOperator::OpDiv
            {
                Value::Number(n as f64)
            } else {
                Value::Integer(n)
            }
        }
    };
    render(model, spec, value)
}

fn markdown(output: &str) -> String {
    let mut body = String::new();
    let mut run = 0;
    let mut length = 3;
    for c in output.chars() {
        if body.len() >= PREVIEW_BYTES {
            body.push('…');
            break;
        }
        if c == '~' {
            run += 1;
            length = length.max(run + 1);
        } else {
            run = 0;
        }
        if c.is_control() && !matches!(c, '\n' | '\t') {
            body.extend(c.escape_default());
        } else {
            body.push(c);
        }
    }
    // A formatted value may itself contain Markdown fences.
    let fence = "~".repeat(length);
    format!(
        "**{}**\n\n{fence}text\n{body}\n{fence}",
        t!("hover.formatPreview")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_lib::{ProviderVirtualWorkspace, VirtualHoverResult};
    use emmylua_code_analysis::EmmyrcLuaVersion;

    fn check(source: &str, expected: &str) {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        ws.check_hover(
            source,
            VirtualHoverResult {
                value: expected.to_string(),
            },
        )
        .unwrap();
    }

    #[test]
    fn format_preview_renders_precision_padding_and_percent() {
        check(
            r#"string.format("<??>%s = %04d / %.2f%%", "Lua", 7, 2.125)"#,
            "**Format preview**\n\n~~~text\nLua = 0007 / 2.12%\n~~~",
        );
    }

    #[test]
    fn format_preview_keeps_platform_dependent_hex_modifiers_visible() {
        check(
            r#"string.format("<??>%a %.2a", 1.5, 1.5)"#,
            "**Format preview**\n\n~~~text\n0x1.8p+0 \u{27e8}%.2a\u{27e9}\n~~~",
        );
    }

    #[test]
    fn format_preview_notes_luajit_21_once() {
        let mut ws = ProviderVirtualWorkspace::new_with_init_std_lib();
        let mut config = ws.get_emmyrc();
        config.runtime.version = EmmyrcLuaVersion::LuaJIT;
        ws.update_emmyrc(config);
        let note = t!("hover.formatLuaJit21");
        ws.check_hover(
            r#"string.format("<??>%0000001d %######x", 3, 15)"#,
            VirtualHoverResult {
                value: format!("**Format preview**\n\n~~~text\n3 0xf\n~~~\n\n{note}"),
            },
        )
        .unwrap();
    }

    #[test]
    fn format_preview_counts_escaped_utf8_bytes() {
        check(
            r#"string.format("<??>\xC3\xA9 [%3s] [%.2s] [%.1s] %s", "\xC3\xA9", "\195\169!", "\xC3\169", "\255")"#,
            "**Format preview**\n\n~~~text\né [ é] [é] [⟨%.1s⟩] ⟨%s⟩\n~~~",
        );
    }

    #[test]
    fn format_preview_uses_original_bytes_through_locals_and_parentheses() {
        check(
            r#"local binary = "\255"
            local name = "\xC3\xA9"
            local captured = name
            name = "new"
            string.format("<??>[%3s] [%3s] [%3s] [%s]", ("\255"), binary, (captured), name)"#,
            "**Format preview**\n\n~~~text\n[⟨%3s⟩] [⟨binary · %3s⟩] [ é] [new]\n~~~",
        );
    }

    #[test]
    fn format_preview_counts_physical_line_endings_once() {
        check(
            "string.format(\"<??>[%5s] [%.3s]\", [[x\r\ny]], \"x\\\r\ny\")",
            "**Format preview**\n\n~~~text\n[  x\ny] [x\ny]\n~~~",
        );
    }

    #[test]
    fn format_preview_on_marked_parameters_preserves_unknown_values() {
        check(
            r#"
            ---@param tag string
            ---@param fmt FormatString
            local function log(tag, fmt, ...) end
            ---@param speed number
            local function report(speed)
                log("debug", [=[<??>%s at %.1f]=], "Running", speed)
            end
        "#,
            "**Format preview**\n\n~~~text\nRunning at ⟨speed · %.1f⟩\n~~~",
        );
    }

    #[test]
    fn format_preview_keeps_markdown_inside_code_block() {
        check(
            r#"string.format("%<??>s", "\n~~~\n[link](test)")"#,
            "**Format preview**\n\n~~~~text\n\n~~~\n[link](test)\n~~~~",
        );
        assert!(markdown(&"ü".repeat(6000)).ends_with("…\n~~~"));
    }

    #[test]
    fn format_preview_leaves_ordinary_literals_alone() {
        check(r#"print("<??>%s", "Lua")"#, r#""%s""#);
    }

    #[test]
    fn format_preview_preserves_bytes_from_assignments_and_fields() {
        check(
            r#"local s = "old"
            s = "\195\169"
            local t = { value = "\xC3\xA9", binary = "\255" }
            string.format("<??>[%3s] [%3s] [%s]", s, t.value, t.binary)"#,
            "**Format preview**\n\n~~~text\n[ é] [ é] [⟨t.binary · %s⟩]\n~~~",
        );
    }

    #[test]
    fn format_preview_reads_each_assignment_at_capture_time() {
        check(
            r#"local t = { name = "old" }
            local s
            s = "\xC3\xA9"
            t.name = s
            local saved = (t.name)
            s = "\195\164"
            t.name = s
            string.format("<??>[%3s] [%3s] [%3s]", saved, s, t.name)"#,
            "**Format preview**\n\n~~~text\n[ é] [ ä] [ ä]\n~~~",
        );
    }

    #[test]
    fn format_preview_pads_a_missing_assignment_result_with_nil() {
        check(
            r#"local x, y
            x, y = 42
            string.format("<??>%s %s", x, y)"#,
            "**Format preview**\n\n~~~text\n42 nil\n~~~",
        );
    }

    #[test]
    fn format_preview_keeps_only_the_copy_saved_before_a_captured_write() {
        check(
            r#"local count = "pending"
            local saved = count
            local function update() count = "42" end
            update()
            string.format("<??>%s %s", saved, count)"#,
            "**Format preview**\n\n~~~text\npending ⟨count · %s⟩\n~~~",
        );
    }

    #[test]
    fn format_preview_keeps_conditional_writes_unknown() {
        check(
            r#"local t = { n = 42 }
            local same = { n = 42 }
            if flag then t.n, same.n = 7, 42 end
            string.format("<??>%d %d", t.n, same.n)"#,
            "**Format preview**\n\n~~~text\n⟨t.n · %d⟩ 42\n~~~",
        );
    }

    #[test]
    fn format_preview_keeps_bytes_across_unrelated_branches() {
        check(
            r#"local s = "old"
            s = "\195\169"
            local t = { "old", "\255", 1 }
            local alias = t
            alias[1] = "\195\169"
            alias[3] = 42
            string.format("<??>[%3s] [%3s] [%s] %d", s, t[1], t[2], t[3])
            if _G then print(1) end"#,
            "**Format preview**\n\n~~~text\n[ é] [ é] [⟨t[2] · %s⟩] 42\n~~~",
        );
    }

    #[test]
    fn format_preview_avoids_reencoding_untraceable_bytes() {
        check(
            r#"local t = { nested = { text = "\255" } }
            string.format("<??>%s", t.nested.text)"#,
            "**Format preview**\n\n~~~text\n⟨t.nested.text · %s⟩\n~~~",
        );
    }

    #[test]
    fn format_preview_preserves_tiny_exponents() {
        check(
            r#"string.format("<??>%e %a", 5e-324, -0x1p-1074)"#,
            "**Format preview**\n\n~~~text\n4.940656e-324 -0x1p-1074\n~~~",
        );
    }

    #[test]
    fn format_preview_preserves_floating_division() {
        check(
            r#"local ratio = 1 / 1
            string.format("<??>%s|%q", 1 / 1, ratio)"#,
            "**Format preview**\n\n~~~text\n1.0|0x1p+0\n~~~",
        );
    }
}
