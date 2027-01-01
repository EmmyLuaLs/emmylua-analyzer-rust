//! Numeric coercions for Lua format operands.

use emmylua_parser::LuaVersionNumber;

#[derive(Debug, Clone, Copy)]
pub enum Value<'a> {
    Integer(i64),
    Number(f64),
    String(&'a str),
    Boolean(bool),
    Nil,
}

fn numeric_string(text: &str, version: &LuaVersionNumber) -> Option<Value<'static>> {
    let text = text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    // Only Lua 5.3+ tries integers first and wraps hexadecimal integers at 64 bits.
    let integers = *version >= LuaVersionNumber::new(5, 3, 0);
    if integers && let Ok(n) = text.parse() {
        return Some(Value::Integer(n));
    }
    let magnitude = text.strip_prefix(['+', '-']).unwrap_or(text);
    let negative = text.starts_with('-');
    // LuaJIT 2.1 accepts a sign before the binary prefix.
    if *version == LuaVersionNumber::LUA_JIT
        && let Some(bits) = magnitude
            .strip_prefix("0b")
            .or_else(|| magnitude.strip_prefix("0B"))
        && bits.starts_with(['0', '1'])
    {
        let n = u64::from_str_radix(bits, 2).ok()? as f64;
        return Some(Value::Number(if negative { -n } else { n }));
    }
    let Some(hex) = magnitude
        .strip_prefix("0x")
        .or_else(|| magnitude.strip_prefix("0X"))
    else {
        // Only Lua 5.1 and LuaJIT accept inf, infinity and nan as numeric strings.
        if *version >= LuaVersionNumber::new(5, 2, 0)
            && !matches!(magnitude.as_bytes().first(), Some(b'0'..=b'9' | b'.'))
        {
            return None;
        }
        return text.parse().ok().map(Value::Number);
    };
    if integers && !hex.contains(['.', 'p', 'P']) {
        let n = hex.chars().try_fold(0i64, |n, c| {
            Some(n.wrapping_mul(16).wrapping_add(c.to_digit(16)? as i64))
        })?;
        return (!hex.is_empty()).then_some(Value::Integer(if negative {
            n.wrapping_neg()
        } else {
            n
        }));
    }
    let n = parse_hex_float(hex)?;
    Some(Value::Number(if negative { -n } else { n }))
}

fn parse_hex_float(hex: &str) -> Option<f64> {
    let (mantissa, exponent) = hex.split_once(['p', 'P']).unwrap_or((hex, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }

    let mut power = i64::from(exponent.parse::<i32>().ok()?) - 4 * fraction.len() as i64;
    let mut n = 0.0;
    for c in whole.chars().chain(fraction.chars()) {
        let digit = c.to_digit(16)?;
        // Round each digit as Lua does. Once n reaches 2^53, another hex
        // digit can only change the scale, but it still has to be valid.
        if n < (1u64 << f64::MANTISSA_DIGITS) as f64 {
            n = n * 16.0 + f64::from(digit);
        } else {
            power += 4;
        }
    }
    if n == 0.0 {
        return Some(0.0);
    }
    // Split the scale for subnormals: powi(-1074) can overflow the
    // denominator. Any exponent beyond these limits gives zero or infinity.
    let power = power.clamp(-2048, 2048) as i32;
    Some(if power < -1022 {
        n * f64::MIN_POSITIVE * 2f64.powi(power + 1022)
    } else {
        n * 2f64.powi(power)
    })
}

impl Value<'_> {
    pub(crate) fn number_for(self, version: &LuaVersionNumber) -> Option<f64> {
        match self {
            Self::Integer(i) => Some(i as f64),
            Self::Number(n) => Some(n),
            Self::String(s) => numeric_string(s, version)?.number_for(version),
            _ => None,
        }
    }

    // Lua 5.2 truncates before checking the unsigned range, so -0.5 becomes zero.
    pub(crate) fn unsigned(self, version: &LuaVersionNumber) -> Option<u64> {
        let n = self.number_for(version)?.trunc();
        (0.0..u64::MAX as f64).contains(&n).then_some(n as u64)
    }

    pub(crate) fn integer(self, version: &LuaVersionNumber) -> Option<i64> {
        let n = if *version < LuaVersionNumber::new(5, 3, 0) {
            self.number_for(version)?.trunc()
        } else {
            match self {
                Self::Integer(i) => return Some(i),
                Self::String(s) => return numeric_string(s, version)?.integer(version),
                Self::Number(n) => n,
                _ => return None,
            }
        };
        // i64::MAX as f64 rounds up to 2^63, so the upper bound is exclusive.
        (n.fract() == 0.0 && ((i64::MIN as f64)..(i64::MAX as f64)).contains(&n))
            .then_some(n as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::{LuaVersionNumber, Value::*};

    #[test]
    fn numeric_strings_try_integer_conversion_before_float() {
        let lua54 = LuaVersionNumber::new(5, 4, 0);
        assert_eq!(String("\x0b42\x0b").integer(&lua54), Some(42));
        assert!(String("-0").number_for(&lua54).unwrap().is_sign_positive());
        assert!(
            String("-0.0")
                .number_for(&lua54)
                .unwrap()
                .is_sign_negative()
        );
        assert_eq!(String("1e309").number_for(&lua54), Some(f64::INFINITY));
        assert_eq!(String("1e309").integer(&lua54), None);
        assert_eq!(String("inf").number_for(&lua54), None);
        assert_eq!(String("-NaN").number_for(&lua54), None);
    }

    #[test]
    fn hexadecimal_strings_wrap_only_on_integer_runtimes() {
        let hex = String("0xFFFFFFFFFFFFFFFF");
        for version in [
            LuaVersionNumber::new(5, 1, 0),
            LuaVersionNumber::new(5, 2, 0),
            LuaVersionNumber::LUA_JIT,
        ] {
            assert_eq!(hex.number_for(&version), Some(18446744073709551616.0));
        }
        assert_eq!(hex.number_for(&LuaVersionNumber::new(5, 3, 0)), Some(-1.0));
    }

    #[test]
    fn numeric_strings_use_lua_hex_syntax() {
        let lua54 = LuaVersionNumber::new(5, 4, 0);
        assert_eq!(String(" 0x12 ").integer(&lua54), Some(18));
        assert_eq!(String("-0x1.fp2").number_for(&lua54), Some(-7.75));
        assert_eq!(String("-0x1.fp2").integer(&lua54), None);
        assert_eq!(
            String("0x1p-1074").number_for(&lua54),
            Some(f64::from_bits(1))
        );
        assert_eq!(String("0x").number_for(&lua54), None);
        assert_eq!(String("0x.").number_for(&lua54), None);
        assert_eq!(String("0xffp").number_for(&lua54), None);
    }
}
