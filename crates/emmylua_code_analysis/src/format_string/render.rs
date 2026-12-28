//! Format known values for hover without running Lua or invoking metamethods.
use super::{FormatSpec, Value};
use emmylua_parser::LuaVersionNumber;
use std::fmt::Write;

impl Value<'_> {
    fn text(self, version: &LuaVersionNumber, quoted: bool) -> Option<String> {
        let lua51 = *version == LuaVersionNumber::new(5, 1, 0);
        let legacy = *version < LuaVersionNumber::new(5, 3, 0);
        let text = match self {
            Self::String(s) if quoted => return Some(quote(s, lua51)),
            Self::String(s) => s.to_owned(),
            Self::Boolean(_) | Self::Nil
                if lua51 || (quoted && *version == LuaVersionNumber::new(5, 2, 0)) =>
            {
                return None;
            }
            Self::Nil => "nil".to_owned(),
            Self::Boolean(b) => b.to_string(),
            Self::Integer(_) | Self::Number(_) if legacy => decimal(
                self.number_for(version).filter(|n| n.is_finite())?,
                'g',
                14,
                false,
            )?,
            Self::Integer(i64::MIN) if quoted => "0x8000000000000000".to_owned(),
            Self::Integer(i) => i.to_string(),
            Self::Number(n) if n.is_finite() => {
                if quoted {
                    return Some(hex_float(n));
                }
                // Lua 5.5 retries with 17 digits when 15 cannot round-trip the value.
                let round_trip = *version >= LuaVersionNumber::new(5, 5, 0);
                let mut s = decimal(n, 'g', if round_trip { 15 } else { 14 }, false)?;
                if round_trip && s.parse::<f64>().ok()? != n {
                    s = decimal(n, 'g', 17, false)?;
                }
                if !s.contains(['.', 'e']) {
                    s.push_str(".0");
                }
                s
            }
            _ => return None,
        };
        // Before Lua 5.3, %q quotes a string conversion rather than a Lua literal.
        Some(if quoted && legacy {
            quote(&text, lua51)
        } else {
            text
        })
    }

    fn format_integer(self, version: &LuaVersionNumber, spec: &FormatSpec) -> Option<i64> {
        if spec.requires_unsigned(version) {
            // Lua 5.2 builds can use either 32 or 64 bits. Preview only portable values.
            return u32::try_from(self.unsigned(version)?).ok().map(i64::from);
        }
        let n = self.integer(version)?;
        match (version.major, version.minor, spec.conversion) {
            // On Lua 5.1/5.2 the signed range depends on the build.
            (5, 1 | 2, 'd' | 'i') => i32::try_from(n).ok().map(i64::from),
            // Stock Lua 5.1 formats unsigned values as C unsigned long.
            (5, 1, 'u' | 'o' | 'x' | 'X') => Some(n as std::ffi::c_ulong as i64),
            _ => Some(n),
        }
    }
}

/// Render a single validated directive. Unrepresentable bytes and values that
/// depend on runtime state (e.g. pointer addresses) have no static preview.
pub(super) fn render_version(
    version: &LuaVersionNumber,
    spec: &FormatSpec,
    value: Value<'_>,
) -> Option<String> {
    if spec.width.unwrap_or(0) > 99
        || spec.precision.unwrap_or(0) > 99
        || matches!(value, Value::String(s) if s.len() > 4096)
    {
        return None;
    }

    let c = spec.conversion;
    let mut prefix = "";
    // LuaJIT 2.1 pads strings and characters with spaces even with the zero flag.
    let mut zero_pad =
        spec.zero && !(*version == LuaVersionNumber::LUA_JIT && matches!(c, 's' | 'c'));
    let body = match c {
        'q' => return value.text(version, true),
        's' => {
            let mut text = value.text(version, false)?;
            if let Some(zero) = text.find('\0') {
                // Lua 5.1/5.2 use C strings except for long values without precision.
                if matches!((version.major, version.minor), (5, 1 | 2)) {
                    if text.len() < 100 || spec.precision.is_some() {
                        text.truncate(zero);
                    }
                } else if *version != LuaVersionNumber::LUA_JIT && spec.has_modifiers() {
                    return None;
                }
            }
            if let Some(limit) = spec.precision {
                // Precision counts bytes. A partial UTF-8 character cannot be displayed.
                if limit < text.len() && !text.is_char_boundary(limit) {
                    return None;
                }
                text.truncate(limit);
            }
            text
        }
        'c' => {
            let byte = value.format_integer(version, spec)? as u8;
            if !byte.is_ascii() {
                return None;
            }
            char::from(byte).to_string()
        }
        'd' | 'i' | 'u' | 'o' | 'x' | 'X' => {
            let n = value.format_integer(version, spec)?;
            let mut digits = match c {
                'x' => format!("{n:x}"),
                'X' => format!("{n:X}"),
                'o' => format!("{n:o}"),
                'u' => (n as u64).to_string(),
                _ => n.unsigned_abs().to_string(),
            };
            if let Some(p) = spec.precision {
                zero_pad = false;
                if p == 0 && n == 0 {
                    digits.clear();
                } else {
                    digits = format!("{digits:0>p$}");
                }
            }
            prefix = match c {
                'd' | 'i' => sign(spec, n < 0),
                'x' if spec.alternate && n != 0 => "0x",
                'X' if spec.alternate && n != 0 => "0X",
                'o' if spec.alternate && !digits.starts_with('0') => "0",
                _ => "",
            };
            digits
        }
        'a' | 'A' | 'f' | 'F' | 'e' | 'E' | 'g' | 'G' => {
            let n = value.number_for(version)?;
            if !n.is_finite() {
                return non_finite(version, spec, n);
            }
            if matches!(c, 'a' | 'A') {
                // Some Lua builds reject all modifiers on hexadecimal floats.
                if spec.has_modifiers() {
                    return None;
                }
                let mut text = hex_float(n);
                if c == 'A' {
                    text.make_ascii_uppercase();
                }
                return Some(text);
            }
            prefix = sign(spec, n.is_sign_negative());
            decimal(n.abs(), c, spec.precision.unwrap_or(6), spec.alternate)?
        }
        _ => return None,
    };
    let mut text = pad(spec, prefix, &body, zero_pad);
    // Lua 5.1 takes the C string length after padding a character.
    if c == 'c'
        && *version == LuaVersionNumber::new(5, 1, 0)
        && let Some(zero) = text.find('\0')
    {
        text.truncate(zero);
    }
    Some(text)
}

fn non_finite(version: &LuaVersionNumber, spec: &FormatSpec, n: f64) -> Option<String> {
    if *version > LuaVersionNumber::new(5, 1, 0) {
        return None;
    }
    let body = if n.is_nan() { "nan" } else { "inf" };
    let prefix = if n.is_nan() && *version == LuaVersionNumber::LUA_JIT {
        if spec.space { " " } else { "" }
    } else {
        sign(spec, n.is_sign_negative())
    };
    let mut text = pad(spec, prefix, body, false);
    if spec.conversion.is_ascii_uppercase() {
        text.make_ascii_uppercase();
    }
    Some(text)
}

fn sign(spec: &FormatSpec, negative: bool) -> &'static str {
    if negative {
        "-"
    } else if spec.sign {
        "+"
    } else if spec.space {
        " "
    } else {
        ""
    }
}

fn pad(spec: &FormatSpec, prefix: &str, body: &str, zero_pad: bool) -> String {
    let n = spec
        .width
        .unwrap_or(0)
        .saturating_sub(prefix.len() + body.len());
    if spec.left {
        format!("{prefix}{body}{}", " ".repeat(n))
    } else if zero_pad {
        format!("{prefix}{}{body}", "0".repeat(n))
    } else {
        format!("{}{prefix}{body}", " ".repeat(n))
    }
}

fn quote(text: &str, lua51: bool) -> String {
    let mut s = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\\' | '\n' => {
                s.push('\\');
                s.push(c);
            }
            '\r' if lua51 => s.push_str("\\r"),
            '\0' if lua51 => s.push_str("\\000"),
            c if !lua51 && c.is_ascii_control() => {
                // A following digit must not become part of the escape.
                let width = if chars.peek().is_some_and(char::is_ascii_digit) {
                    3
                } else {
                    1
                };
                let _ = write!(s, "\\{:0width$}", c as u8);
            }
            _ => s.push(c),
        }
    }
    s.push('"');
    s
}

fn decimal(n: f64, conversion: char, mut precision: usize, alternate: bool) -> Option<String> {
    let general = matches!(conversion, 'g' | 'G');
    if general {
        precision = precision.max(1) - 1;
    }
    let mut suffix = String::new();
    let mut digits = if matches!(conversion, 'f' | 'F') {
        format!("{n:.precision$}")
    } else {
        // The rounded exponent determines whether %g switches to exponential form.
        let scientific = format!("{n:.precision$e}");
        let (mantissa, exp) = scientific.split_once('e')?;
        let exp: i32 = exp.parse().ok()?;
        if general && (-4..=precision as i32).contains(&exp) {
            let places = (precision as i32 - exp) as usize;
            format!("{n:.places$}")
        } else {
            let letter = if conversion.is_ascii_uppercase() {
                'E'
            } else {
                'e'
            };
            suffix = format!("{letter}{exp:+03}");
            mantissa.to_owned()
        }
    };
    if alternate && !digits.contains('.') {
        digits.push('.');
    } else if general && !alternate && digits.contains('.') {
        digits.truncate(digits.trim_end_matches('0').trim_end_matches('.').len());
    }
    digits.push_str(&suffix);
    Some(digits)
}

fn hex_float(n: f64) -> String {
    let sign = if n.is_sign_negative() { "-" } else { "" };
    if n == 0.0 {
        return format!("{sign}0x0p+0");
    }

    // Normalize subnormals so every nonzero value has a leading 1.
    let n = n.abs();
    let (bits, shift) = if n.is_subnormal() {
        ((n * 2f64.powi(52)).to_bits(), 52)
    } else {
        (n.to_bits(), 0)
    };
    let exponent = (bits >> 52) as i32 - 1023 - shift;
    let fraction = bits & ((1 << 52) - 1);
    let mantissa = format!("1.{fraction:013x}");
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    format!("{sign}0x{mantissa}p{exponent:+}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use Value::*;

    fn render(spec: &FormatSpec, value: Value<'_>) -> Option<std::string::String> {
        render_version(&LuaVersionNumber::new(5, 4, 0), spec, value)
    }

    fn spec(conversion: char) -> FormatSpec {
        FormatSpec {
            conversion,
            ..Default::default()
        }
    }

    #[test]
    fn older_runtimes_quote_strings() {
        let jit = LuaVersionNumber::LUA_JIT;
        assert_eq!(
            render_version(&jit, &spec('q'), Boolean(true)).as_deref(),
            Some("\"true\"")
        );
        assert_eq!(
            render_version(&jit, &spec('F'), Number(2.5)).as_deref(),
            Some("2.500000")
        );
        let lua51 = LuaVersionNumber::new(5, 1, 0);
        assert_eq!(render_version(&lua51, &spec('s'), Nil), None);
        assert_eq!(
            render_version(&lua51, &spec('q'), Number(2.0)).as_deref(),
            Some("\"2\"")
        );
    }

    #[test]
    fn lua51_quotes_and_unsigned_integers() {
        let lua51 = LuaVersionNumber::new(5, 1, 0);
        assert_eq!(
            render_version(&lua51, &spec('q'), String("\t\r\0a")).as_deref(),
            Some("\"\t\\r\\000a\"")
        );
        assert_eq!(
            render_version(&lua51, &spec('u'), Integer(-1)),
            Some(std::ffi::c_ulong::MAX.to_string())
        );
    }

    #[test]
    fn luajit_conversions() {
        let jit = LuaVersionNumber::LUA_JIT;
        for (c, value, expected) in [
            ('s', String("hi"), "  hi"),
            ('c', Integer(65), "   A"),
            ('d', String(" -0B11 "), "-003"),
            ('g', String("inf"), " inf"),
        ] {
            let spec = FormatSpec {
                zero: true,
                width: Some(4),
                ..spec(c)
            };
            assert_eq!(
                render_version(&jit, &spec, value).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn lua52_unsigned_conversions_truncate_before_checking_range() {
        let lua52 = LuaVersionNumber::new(5, 2, 0);
        assert_eq!(render_version(&lua52, &spec('x'), Integer(-1)), None);
        assert_eq!(render_version(&lua52, &spec('u'), Integer(1 << 32)), None);
        assert_eq!(
            render_version(&lua52, &spec('u'), String("-0.5")).as_deref(),
            Some("0")
        );
    }

    #[test]
    fn lua55_preserves_significant_digits_in_string_conversions() {
        let lua55 = LuaVersionNumber::new(5, 5, 0);
        let preview = |n| render_version(&lua55, &spec('s'), Number(n));
        assert_eq!(preview(1e14).as_deref(), Some("100000000000000.0"));
        assert_eq!(
            preview(1.0000000000000002).as_deref(),
            Some("1.0000000000000002")
        );
        assert_eq!(render(&spec('s'), Number(1e14)).as_deref(), Some("1e+14"));
    }

    #[test]
    fn zero_bytes_follow_the_runtime() {
        let lua51 = LuaVersionNumber::new(5, 1, 0);
        let lua52 = LuaVersionNumber::new(5, 2, 0);
        let long = format!("a\0{}", "b".repeat(98));
        for version in [&lua51, &lua52] {
            let preview = |s| render_version(version, &spec('s'), String(s));
            assert_eq!(preview(&long[..99]).as_deref(), Some("a"));
            assert_eq!(preview(&long).as_deref(), Some(long.as_str()));
        }
        assert_eq!(
            render_version(&lua51, &spec('c'), Integer(0)).as_deref(),
            Some("")
        );
        assert_eq!(
            render_version(&lua52, &spec('c'), Integer(0)).as_deref(),
            Some("\0")
        );
    }

    #[test]
    fn legacy_signed_previews_use_the_portable_range() {
        let large = String("0xFFFFFFFF");
        for minor in [1, 2] {
            let version = LuaVersionNumber::new(5, minor, 0);
            assert_eq!(render_version(&version, &spec('d'), large), None);
            assert_eq!(
                render_version(&version, &spec('i'), Integer(-2147483649)),
                None
            );
        }
        assert_eq!(render(&spec('d'), large).as_deref(), Some("4294967295"));
    }

    #[test]
    fn integer_flags_and_precision() {
        let mut d = FormatSpec {
            sign: true,
            zero: true,
            width: Some(6),
            ..spec('d')
        };
        assert_eq!(render(&d, String(" 42 ")).as_deref(), Some("+00042"));
        d.precision = Some(3);
        assert_eq!(render(&d, Number(-2.0)).as_deref(), Some("  -002"));
        d.left = true;
        assert_eq!(render(&d, Integer(1)).as_deref(), Some("+001  "));
        let hex = FormatSpec {
            alternate: true,
            zero: true,
            width: Some(8),
            ..spec('X')
        };
        assert_eq!(render(&hex, Integer(42)).as_deref(), Some("0X00002A"));
        let mut octal = FormatSpec {
            precision: Some(0),
            ..spec('o')
        };
        assert_eq!(render(&octal, Integer(0)).as_deref(), Some(""));
        octal.alternate = true;
        assert_eq!(render(&octal, Integer(0)).as_deref(), Some("0"));
        assert_eq!(render(&spec('u'), Integer(-1)), Some(u64::MAX.to_string()));
        assert_eq!(render(&spec('c'), Integer(65)).as_deref(), Some("A"));
    }

    #[test]
    fn float_precision_and_exponents() {
        let f = FormatSpec {
            precision: Some(2),
            ..spec('f')
        };
        assert_eq!(render(&f, String(" 1.234 ")).as_deref(), Some("1.23"));
        assert_eq!(render(&f, Number(-0.0)).as_deref(), Some("-0.00"));
        assert_eq!(
            render(&spec('E'), Number(0.01)).as_deref(),
            Some("1.000000E-02")
        );
        let g = FormatSpec {
            precision: Some(3),
            ..spec('g')
        };
        assert_eq!(render(&g, Number(999.6)).as_deref(), Some("1e+03"));
        assert_eq!(render(&g, Number(0.00012)).as_deref(), Some("0.00012"));
        assert_eq!(render(&spec('A'), Number(1.5)).as_deref(), Some("0X1.8P+0"));
        for conversion in ['a', 'q'] {
            assert_eq!(
                render(&spec(conversion), Number(f64::from_bits(1))).as_deref(),
                Some("0x1p-1074")
            );
        }
    }

    #[test]
    fn string_bytes_and_lua_literals() {
        let mut s = FormatSpec {
            precision: Some(2),
            width: Some(4),
            ..spec('s')
        };
        assert_eq!(render(&s, String("éx")).as_deref(), Some("  é"));
        s.precision = Some(1);
        assert_eq!(render(&s, String("éx")), None);
        assert_eq!(render(&spec('s'), Number(2.0)).as_deref(), Some("2.0"));
        let mut q = spec('q');
        assert_eq!(
            render(&q, String("a\"\\\t7")).as_deref(),
            Some(r#""a\"\\\0097""#)
        );
        assert_eq!(render(&q, Boolean(false)).as_deref(), Some("false"));
        assert_eq!(render(&q, Nil).as_deref(), Some("nil"));
        q.width = Some(8);
        assert_eq!(render(&q, String("abc")).as_deref(), Some("\"abc\""));
    }

    #[test]
    fn skip_uncertain_or_oversized_output() {
        assert_eq!(render(&spec('d'), Number(1.2)), None);
        assert_eq!(render(&spec('d'), String("abc")), None);
        assert_eq!(render(&spec('f'), Number(f64::NAN)), None);
        assert_eq!(render(&spec('f'), String("1e309")), None);
        assert_eq!(render(&spec('p'), String("abc")), None);
        let too_wide = FormatSpec {
            width: Some(usize::MAX),
            ..spec('d')
        };
        assert_eq!(render(&too_wide, Integer(7)), None);
    }
}
