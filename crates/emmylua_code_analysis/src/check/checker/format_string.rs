//! Check literal format strings against their arguments without evaluating Lua.

use emmylua_parser::{
    LuaAstNode, LuaAstToken, LuaExpr, LuaLiteralExpr, LuaLiteralToken, LuaSyntaxToken,
    LuaVersionNumber,
};

use super::{CheckContext, Checker};
use crate::format_string::{
    FormatPart, FormatSpec, Value, directive_range, literal_value, parse, version,
};
use crate::semantic_model::render::humanize_type;
use crate::semantic_model::type_eval::expand_alias_branches;
use crate::{DiagnosticCode, LuaType, LuaTypeDeclId, SemanticModel, TypeDefKind};

pub struct FormatStringChecker;

impl Checker for FormatStringChecker {
    const CODES: &[DiagnosticCode] = &[DiagnosticCode::InvalidFormatString];

    fn check(context: &mut CheckContext<'_>, model: &SemanticModel<'_>) {
        let Some(chunk) = model.chunk() else {
            return;
        };
        for literal in chunk.descendants::<LuaLiteralExpr>() {
            let Some(LuaLiteralToken::String(string)) = literal.get_literal() else {
                continue;
            };
            let token = string.syntax();
            // Escapes such as \37 can introduce a percent sign.
            if !token.text().contains(['%', '\\']) {
                continue;
            }
            if let Some(text) = literal_value(token)
                && text.contains('%')
                && let Some(args) = model.format_string_args(&string)
            {
                check_format(context, model, token, &text, &args);
            }
        }
    }
}

fn check_format(
    context: &mut CheckContext<'_>,
    model: &SemanticModel<'_>,
    token: &LuaSyntaxToken,
    text: &str,
    args: &[LuaExpr],
) {
    let code = DiagnosticCode::InvalidFormatString;
    let version = version(model);
    let mut operands = model.format_operands(args);
    for (offset, part) in parse(model, text) {
        let (directive, spec) = match part {
            FormatPart::Text(_) => continue,
            FormatPart::Spec(directive, spec) => (directive, spec),
            FormatPart::Invalid(directive) => {
                context.add_diagnostic(
                    code,
                    directive_range(token, text, offset, directive),
                    t!(
                        "Invalid format specifier `%{specifier}`. Use `%%` for a percent sign.",
                        specifier = directive
                    ),
                );
                // An invalid directive makes subsequent argument positions ambiguous.
                break;
            }
        };
        let Some((arg, _, slot)) = operands.next() else {
            context.add_diagnostic(
                code,
                directive_range(token, text, offset, directive),
                t!(
                    "Missing argument for format specifier `%{specifier}`.",
                    specifier = directive
                ),
            );
            break;
        };
        // Lua 5.3+ checks the whole string for zero bytes before applying
        // width or precision. Plain %s copies the bytes unchanged.
        if spec.conversion == 's'
            && spec.has_modifiers()
            && matches!(&slot, LuaType::StringConst(s) | LuaType::DocStringConst(s) if s.contains('\0'))
            && version >= LuaVersionNumber::new(5, 3, 0)
        {
            context.add_diagnostic(
                code,
                arg.get_range(),
                t!(
                    "Format specifier `%{specifier}` cannot format a string containing a zero byte.",
                    specifier = directive
                ),
            );
            continue;
        }
        let Some(expected) = Expected::for_conversion(&version, &spec) else {
            continue;
        };
        if let Some(actual) = expand_alias_branches(model, &slot)
            && !expected.accepts(model, &actual)
        {
            context.add_diagnostic(
                code,
                arg.get_range(),
                t!(
                    "Format specifier `%{specifier}` expects `%{expected}`, found `%{actual}`.",
                    specifier = directive,
                    expected = expected.name(),
                    actual = humanize_type(model, &actual)
                ),
            );
        }
    }
}

#[derive(Clone, Copy)]
enum Expected {
    Integer,
    Unsigned,
    Number,
    StringOrNumber,
    Literal,
}

impl Expected {
    fn for_conversion(version: &LuaVersionNumber, spec: &FormatSpec) -> Option<Self> {
        let modern = *version >= LuaVersionNumber::new(5, 3, 0);
        match spec.conversion {
            _ if spec.requires_unsigned(version) => Some(Self::Unsigned),
            's' if *version == LuaVersionNumber::new(5, 1, 0) => Some(Self::StringOrNumber),
            's' | 'p' => None,
            'q' if *version == LuaVersionNumber::LUA_JIT => None,
            'q' if modern => Some(Self::Literal),
            'q' => Some(Self::StringOrNumber),
            'c' | 'd' | 'i' | 'o' | 'u' | 'x' | 'X' if modern => Some(Self::Integer),
            _ => Some(Self::Number),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::Unsigned => "unsigned integer",
            Self::Number => "number",
            Self::StringOrNumber => "string|number",
            Self::Literal => "string|number|boolean|nil",
        }
    }

    fn accepts(self, model: &SemanticModel, ty: &LuaType) -> bool {
        let accepts_value = |value: Value| match self {
            Self::Integer => value.integer(&version(model)).is_some(),
            Self::Unsigned => value.unsigned(&version(model)).is_some(),
            Self::Number => value.number_for(&version(model)).is_some(),
            _ => true,
        };
        match ty {
            LuaType::Union(types) => types.iter().any(|member| self.accepts(model, member)),
            LuaType::MultiLineUnion(types) => {
                types.iter().any(|member| self.accepts(model, member))
            }
            LuaType::Generic(generic) => self.accepts_named(model, generic.get_base_type_id_ref()),
            LuaType::Ref(id) | LuaType::Def(id) => self.accepts_named(model, id),
            LuaType::FloatConst(n) => accepts_value(Value::Number(*n)),
            LuaType::StringConst(s) | LuaType::DocStringConst(s) => accepts_value(Value::String(s)),
            _ if ty.is_integer() => ty
                .as_integer_const()
                .is_none_or(|n| accepts_value(Value::Integer(n))),
            _ if ty.is_string() => matches!(self, Self::StringOrNumber | Self::Literal),
            _ if ty.is_boolean() || ty.is_nil() => matches!(self, Self::Literal),
            // Unknown types and unresolved declarations may still be compatible.
            _ => {
                !(ty.is_table()
                    || ty.is_object()
                    || ty.is_function()
                    || ty.is_thread()
                    || ty.is_userdata()
                    || ty.is_io())
            }
        }
    }

    fn accepts_named(self, model: &SemanticModel, id: &LuaTypeDeclId) -> bool {
        // Only reject known classes. An enum may represent an integer and an
        // unresolved declaration or recursive alias gives us no evidence.
        if model
            .type_def_of(id)
            .is_none_or(|def| def.kind != TypeDefKind::Class)
        {
            return true;
        }
        // A nominal class may inherit a primitive, e.g. an integer ID.
        let ty = LuaType::Ref(id.clone());
        [
            LuaType::Integer,
            LuaType::Number,
            LuaType::String,
            LuaType::Boolean,
            LuaType::Nil,
        ]
        .iter()
        .any(|base| self.accepts(model, base) && model.type_check(&ty, base))
    }
}
