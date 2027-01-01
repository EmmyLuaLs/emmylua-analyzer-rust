//! Parsing and type checking for Lua format strings.
mod render;
mod value;

use crate::SemanticModel;
use emmylua_parser::{
    LuaSyntaxToken, LuaTokenKind, LuaVersionNumber, string_token_bytes, string_token_value,
};
use rowan::{TextRange, TextSize};
pub use value::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FormatSpec {
    pub conversion: char,
    pub requires_luajit_21: bool,
    width: Option<usize>,
    precision: Option<usize>,
    left: bool,
    sign: bool,
    space: bool,
    alternate: bool,
    zero: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FormatPart<'a> {
    Text(&'a str),
    Spec(&'a str, FormatSpec),
    Invalid(&'a str),
}

pub(crate) fn version(model: &SemanticModel<'_>) -> LuaVersionNumber {
    model
        .lua_version()
        .unwrap_or_else(|| LuaVersionNumber::new(5, 4, 0))
}

pub fn conversions(model: &SemanticModel<'_>) -> &'static str {
    options(&version(model))
}

fn options(version: &LuaVersionNumber) -> &'static str {
    match (version.major, version.minor) {
        (2, _) => "cdiouxXeEfFgGaAqsp%",
        (5, 1) => "cdiouxXeEfgGqs%",
        (5, 2 | 3) => "cdiouxXeEfgGaAqs%",
        _ => "cdiouxXeEfgGaAqsp%",
    }
}

impl FormatSpec {
    pub(crate) fn requires_unsigned(&self, version: &LuaVersionNumber) -> bool {
        *version == LuaVersionNumber::new(5, 2, 0)
            && matches!(self.conversion, 'u' | 'o' | 'x' | 'X')
    }

    pub(crate) fn has_modifiers(&self) -> bool {
        self.width.is_some()
            || self.precision.is_some()
            || self.left
            || self.sign
            || self.space
            || self.alternate
            || self.zero
    }

    fn accepts(&self, conversion: char, version: &LuaVersionNumber) -> bool {
        if !options(version).contains(conversion) {
            return false;
        }
        if conversion == '%' {
            return !self.has_modifiers();
        }
        if version < &LuaVersionNumber::new(5, 4, 0) {
            return true;
        }

        // Lua 5.4+ checks the allowed flags and precision per conversion.
        match conversion {
            'q' => !self.has_modifiers(),
            'c' | 'p' | 's' => {
                !self.sign
                    && !self.space
                    && !self.alternate
                    && !self.zero
                    && (conversion == 's' || self.precision.is_none())
            }
            'd' | 'i' => !self.alternate,
            'u' => !self.sign && !self.space && !self.alternate,
            'o' | 'x' | 'X' => !self.sign && !self.space,
            _ => true,
        }
    }
}

fn digits(text: &str) -> (&str, &str) {
    let tail = text.trim_start_matches(|c: char| c.is_ascii_digit());
    text.split_at(text.len() - tail.len())
}

/// Scan flags, width and precision after a percent sign. Always advance
/// past malformed fields so the parser can recover at the next directive.
fn modifiers<'a>(text: &'a str, version: &LuaVersionNumber) -> (Option<FormatSpec>, &'a str) {
    let rest = text.trim_start_matches(['-', '+', ' ', '#', '0']);
    let flags = &text[..text.len() - rest.len()];
    let (width, rest) = digits(rest);
    let (precision, rest) = match rest.strip_prefix('.') {
        Some(rest) => {
            let (digits, rest) = digits(rest);
            (Some(digits), rest)
        }
        None => (None, rest),
    };
    // Lua 5.4+ limits the entire modifier sequence. LuaJIT 2.1 lifted the
    // five-flag limit. The analyzer reports one version for all LuaJIT modes.
    let long_flags = flags.len() > 5;
    let jit = *version == LuaVersionNumber::LUA_JIT;
    let too_long = if *version >= LuaVersionNumber::new(5, 4, 0) {
        text.len() - rest.len() > 20
    } else {
        long_flags && !jit
    };
    if too_long || width.len() > 2 || precision.is_some_and(|p| p.len() > 2) {
        return (None, rest);
    }
    (
        Some(FormatSpec {
            requires_luajit_21: jit && long_flags,
            width: width.parse().ok(),
            precision: precision.map(|p| p.parse().unwrap_or(0)),
            left: flags.contains('-'),
            sign: flags.contains('+'),
            space: flags.contains(' '),
            alternate: flags.contains('#'),
            zero: flags.contains('0'),
            ..FormatSpec::default()
        }),
        rest,
    )
}

/// Return `None` outside an unfinished directive. `Some(false)` suppresses
/// other completions, such as file paths, inside an unsupported prefix.
pub fn can_complete_directive(model: &SemanticModel<'_>, text: &str) -> Option<bool> {
    let (spec, tail) = modifiers(text.strip_prefix('%')?, &version(model));
    if !tail.is_empty() {
        return None;
    }
    Some(spec.is_some_and(|spec| !spec.requires_luajit_21))
}

/// Render a conversion using the configured runtime's number and quoting rules.
pub fn render(model: &SemanticModel<'_>, spec: &FormatSpec, value: Value<'_>) -> Option<String> {
    render::render_version(&version(model), spec, value)
}

/// Byte offset in the decoded pattern and the corresponding literal or conversion.
pub fn parse<'a>(
    model: &SemanticModel<'_>,
    text: &'a str,
) -> impl Iterator<Item = (usize, FormatPart<'a>)> {
    parts(version(model), text)
}

fn parts(
    version: LuaVersionNumber,
    mut text: &str,
) -> impl Iterator<Item = (usize, FormatPart<'_>)> {
    let length = text.len();
    std::iter::from_fn(move || {
        let start = length - text.len();
        if text.is_empty() {
            return None;
        }
        if let Some(tail) = text.strip_prefix("%%") {
            text = tail;
            return Some((start, FormatPart::Text("%")));
        }
        let Some(rest) = text.strip_prefix('%') else {
            let (plain, tail) = text.split_at(text.find('%').unwrap_or(text.len()));
            text = tail;
            return Some((start, FormatPart::Text(plain)));
        };
        let (spec, tail) = modifiers(rest, &version);
        let conversion = tail.chars().next();
        let end = text.len() - tail.len() + conversion.map_or(0, char::len_utf8);
        let (directive, rest) = text.split_at(end);
        text = rest;
        Some((
            start,
            match (spec, conversion) {
                (Some(mut spec), Some(c)) if spec.accepts(c, &version) => {
                    spec.conversion = c;
                    FormatPart::Spec(directive, spec)
                }
                _ => FormatPart::Invalid(directive),
            },
        ))
    })
}

/// Binary data in a format string need not prevent checking its directives.
pub(crate) fn literal_value(token: &LuaSyntaxToken) -> Option<String> {
    string_token_value(complete_literal(token)?).ok()
}

/// Previews require displayable UTF-8, with the original byte lengths intact.
pub fn preview_literal(token: &LuaSyntaxToken) -> Option<String> {
    String::from_utf8(string_token_bytes(complete_literal(token)?).ok()?).ok()
}

/// While typing, a long string can still lack part or all of its closing delimiter.
fn complete_literal(token: &LuaSyntaxToken) -> Option<&LuaSyntaxToken> {
    let text = token.text();
    match token.kind().into() {
        LuaTokenKind::TkString
            if text.len() >= 2 && text.as_bytes().first() == text.as_bytes().last() => {}
        LuaTokenKind::TkLongString => {
            let (equals, body) = text.strip_prefix('[')?.split_once('[')?;
            body.strip_suffix(']')?
                .strip_suffix(equals)?
                .strip_suffix(']')?;
        }
        _ => return None,
    }
    Some(token)
}

/// Underline a directive borrowed from the decoded string. A matching
/// prefix or suffix preserves the offset even with escapes on the other side.
pub(crate) fn directive_range(
    token: &LuaSyntaxToken,
    decoded: &str,
    offset: usize,
    directive: &str,
) -> TextRange {
    let range = token.text_range();
    let raw = token.text();
    let start = if raw.starts_with('[') {
        let Some(prefix) = raw.find(decoded) else {
            return range;
        };
        prefix + offset
    } else if raw
        .get(1..)
        .is_some_and(|body| body.starts_with(&decoded[..offset + directive.len()]))
    {
        1 + offset
    } else if raw
        .strip_suffix(['\'', '"'])
        .is_some_and(|body| body.ends_with(&decoded[offset..]))
    {
        raw.len() - 1 - decoded[offset..].len()
    } else {
        return range;
    };
    TextRange::at(
        range.start() + TextSize::from(start as u32),
        TextSize::of(directive),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VirtualWorkspace;

    #[test]
    fn completion_prefixes_end_before_the_conversion() {
        let mut ws = VirtualWorkspace::new();
        let file = ws.def("");
        let model = ws.analysis.semantic_model(file);
        for prefix in ["%", "%#08.", "%.2"] {
            assert_eq!(can_complete_directive(&model, prefix), Some(true));
        }
        assert_eq!(can_complete_directive(&model, "%123"), Some(false));
        for other in ["%%", "%.2f", "plain"] {
            assert_eq!(can_complete_directive(&model, other), None);
        }
    }

    #[test]
    fn parse_flags_precision_and_invalid_input() {
        let mut parts =
            parts(LuaVersionNumber::new(5, 4, 0), "%% %#08x%.f%🙂%123d%+s%.").map(|(_, part)| part);
        assert_eq!(parts.next(), Some(FormatPart::Text("%")));
        assert_eq!(parts.next(), Some(FormatPart::Text(" ")));
        assert_eq!(
            parts.next(),
            Some(FormatPart::Spec(
                "%#08x",
                FormatSpec {
                    conversion: 'x',
                    width: Some(8),
                    alternate: true,
                    zero: true,
                    ..Default::default()
                }
            ))
        );
        assert!(matches!(
            parts.next(),
            Some(FormatPart::Spec(
                "%.f",
                FormatSpec {
                    precision: Some(0),
                    ..
                }
            ))
        ));
        for invalid in ["%🙂", "%123d", "%+s", "%."] {
            assert_eq!(parts.next(), Some(FormatPart::Invalid(invalid)));
        }
        assert_eq!(parts.next(), None);
    }

    #[test]
    fn format_modifier_limits_follow_the_runtime() {
        let valid = |minor, text| {
            matches!(
                parts(LuaVersionNumber::new(5, minor, 0), text).next(),
                Some((_, FormatPart::Spec(..)))
            )
        };
        assert!(!valid(3, "%######x"));
        assert!(valid(4, "%######x"));
        assert!(valid(4, "%################10.3x"));
        assert!(!valid(4, "%#################10.3x"));
    }

    #[test]
    fn version_specific_conversions() {
        assert!(options(&LuaVersionNumber::LUA_JIT).contains('F'));
        assert!(!options(&LuaVersionNumber::new(5, 4, 0)).contains('F'));
        for (minor, expected) in [(1, 0), (2, 1), (3, 1), (4, 2), (5, 2)] {
            let count = parts(LuaVersionNumber::new(5, minor, 0), "%a%p")
                .filter(|(_, p)| matches!(p, FormatPart::Spec(..)))
                .count();
            assert_eq!(count, expected);
        }
    }
}
