use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
/// Keep the variants fieldless with implicit, contiguous `u16` discriminants:
/// `try_from_raw` relies on that layout.
pub enum LuaTokenKind {
    None,
    // KeyWord
    TkAnd,
    TkBreak,
    TkDo,
    TkElse,
    TkElseIf,
    TkEnd,
    TkFalse,
    TkFor,
    TkFunction,
    TkGoto,
    TkIf,
    TkIn,
    TkLocal,
    TkNil,
    TkNot,
    TkOr,
    TkRepeat,
    TkReturn,
    TkThen,
    TkTrue,
    TkUntil,
    TkWhile,
    TkGlobal, // global *

    // extension keywords
    TkContinue, // continue
    TkConst,    // const
    TkToggle,   // !

    TkWhitespace,    // whitespace
    TkEndOfLine,     // end of line
    TkPlus,          // +
    TkMinus,         // -
    TkMul,           // *
    TkDiv,           // /
    TkIDiv,          // //
    TkDot,           // .
    TkConcat,        // ..
    TkDots,          // ...
    TkComma,         // ,
    TkAssign,        // =
    TkEq,            // ==
    TkGe,            // >=
    TkLe,            // <=
    TkNe,            // ~=
    TkShl,           // <<
    TkShr,           // >>
    TkShrArithmetic, // "~>>"
    TkLt,            // <
    TkGt,            // >
    TkMod,           // %
    TkPow,           // ^
    TkLen,           // #
    TkBitAnd,        // &
    TkBitOr,         // |
    TkBitXor,        // ~
    TkColon,         // :
    TkDbColon,       // ::
    TkSemicolon,     // ;

    // compound assignment operators
    TkPlusAssign,          // +=
    TkMinusAssign,         // -=
    TkStarAssign,          // *=
    TkSlashAssign,         // /=
    TkPercentAssign,       // %=
    TkCaretAssign,         // ^=
    TkDoubleSlashAssign,   // //=
    TkPipeAssign,          // |=
    TkAmpAssign,           // &=
    TkShiftLeftAssign,     // <<=
    TkShiftRightAssign,    // >>=
    TkShrArithmeticAssign, // ~>>=
    TkConcatAssign,        // ..=
    TkXorAssign,           // ~=
    // TkNilCoalescingAssign, // ??=

    // luajit extension operators
    TkNilCoalescing,   // ??
    TkSafeNavigation,  // ?.
    TkTernary,         // ?
    TkArrow,           // ->
    TkLogicalOr,       // ||
    TkLogicalAnd,      // &&
    TkEmptyShortParam, // ||

    TkLeftBracket,  // [
    TkRightBracket, // ]
    TkLeftParen,    // (
    TkRightParen,   // )
    TkLeftBrace,    // {
    TkRightBrace,   // }
    TkComplex,      // complex
    TkInt,          // int
    TkFloat,        // float

    TkName,         // name
    TkString,       // string
    TkLongString,   // long string
    TkShortComment, // short comment
    TkLongComment,  // long comment
    TkShebang,      // shebang
    TkEof,          // eof

    TkUnknown, // unknown

    // doc
    TkNormalStart,      // -- or ---
    TkLongCommentStart, // --[[
    TkDocLongStart,     // --[[@
    TkDocStart,         // ---@
    TKDocTriviaStart,   // --------------
    TkDocTrivia,        // other can not parsed
    TkLongCommentEnd,   // ]] or ]===]
    TKNonStdComment,    // // comment, non-standard lua comment

    // tag
    TkTagClass,     // class
    TkTagEnum,      // enum
    TkTagInterface, // interface
    TkTagAlias,     // alias
    TkTagModule,    // module

    TkTagField,          // field
    TkTagType,           // type
    TkTagParam,          // param
    TkTagReturn,         // return
    TkTagRaises,         // raises
    TkTagOverload,       // overload
    TkTagGeneric,        // generic
    TkTagSee,            // see
    TkTagDeprecated,     // deprecated
    TkTagAsync,          // async
    TkTagCast,           // cast
    TkTagOther,          // other
    TkTagVisibility,     // public private protected package
    TkTagReadonly,       // readonly
    TkTagDiagnostic,     // diagnostic
    TkTagMeta,           // meta
    TkTagVersion,        // version
    TkTagAs,             // as
    TkTagNodiscard,      // nodiscard
    TkTagOperator,       // operator
    TkTagMapping,        // mapping
    TkTagNamespace,      // namespace
    TkTagUsing,          // using
    TkTagSource,         // source
    TkTagReturnCast,     // return cast
    TkTagReturnOverload, // return overload
    TkLanguage,          // language
    TKTagSchema,         // schema
    TkCallGeneric,       // call generic. function_name--[[@<type>]](...)

    TkDocOr,              // |
    TkDocAnd,             // &
    TkDocKeyOf,           // keyof
    TkDocExtends,         // extends
    TkDocNew,             // new
    TkDocAs,              // as
    TkDocIn,              // in
    TkDocInfer,           // infer
    TkDocConst,           // const
    TkDocElse,            // else (for return_cast)
    TkDocContinue,        // ---
    TkDocContinueOr,      // ---| or ---|+  or ---|>
    TkDocDetail,          // a description
    TkDocQuestion,        // '?'
    TkDocVisibility,      // public private protected package
    TkDocReadonly,        // readonly
    TkAt,                 // '@', invalid lua token, but for postfix completion
    TkDocVersionNumber,   // version number
    TkStringTemplateType, // type template
    TkDocMatch,           // =
    TKDocPath,            // path
    TkDocRegion,          // region
    TkDocEndRegion,       // endregion
    TkDocSeeContent,      // see content
    TkDocAttributeUse,    // '@[', used for attribute usage
}

impl fmt::Display for LuaTokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl LuaTokenKind {
    const MAX_RAW: u16 = Self::TkDocAttributeUse as u16;

    /// Validated conversion from the un-tagged `u16` discriminant.
    ///
    /// Returns `None` for values outside the enum's contiguous discriminant
    /// range, from `None` through `TkDocAttributeUse`.
    pub fn try_from_raw(raw: u16) -> Option<Self> {
        if raw > Self::MAX_RAW {
            return None;
        }

        // SAFETY: `Self` is a `#[repr(u16)]` fieldless enum with implicit,
        // contiguous discriminants from 0 through `MAX_RAW`. The bound above
        // guarantees that `raw` is a valid discriminant for `Self`.
        Some(unsafe { std::mem::transmute::<u16, Self>(raw) })
    }
}

impl TryFrom<u16> for LuaTokenKind {
    type Error = u16;

    fn try_from(raw: u16) -> Result<Self, Self::Error> {
        Self::try_from_raw(raw).ok_or(raw)
    }
}

impl LuaTokenKind {
    pub fn syntax_text(self) -> Option<&'static str> {
        Some(match self {
            LuaTokenKind::TkAnd => "and",
            LuaTokenKind::TkBreak => "break",
            LuaTokenKind::TkContinue => "continue",
            LuaTokenKind::TkDo => "do",
            LuaTokenKind::TkElse => "else",
            LuaTokenKind::TkElseIf => "elseif",
            LuaTokenKind::TkEnd => "end",
            LuaTokenKind::TkFalse => "false",
            LuaTokenKind::TkFor => "for",
            LuaTokenKind::TkFunction => "function",
            LuaTokenKind::TkGoto => "goto",
            LuaTokenKind::TkIf => "if",
            LuaTokenKind::TkIn => "in",
            LuaTokenKind::TkLocal => "local",
            LuaTokenKind::TkNil => "nil",
            LuaTokenKind::TkNot => "not",
            LuaTokenKind::TkToggle => "!",
            LuaTokenKind::TkOr => "or",
            LuaTokenKind::TkRepeat => "repeat",
            LuaTokenKind::TkReturn => "return",
            LuaTokenKind::TkThen => "then",
            LuaTokenKind::TkTrue => "true",
            LuaTokenKind::TkUntil => "until",
            LuaTokenKind::TkWhile => "while",
            LuaTokenKind::TkGlobal => "global",
            LuaTokenKind::TkPlus => "+",
            LuaTokenKind::TkMinus => "-",
            LuaTokenKind::TkMul => "*",
            LuaTokenKind::TkDiv => "/",
            LuaTokenKind::TkIDiv => "//",
            LuaTokenKind::TkDot => ".",
            LuaTokenKind::TkConcat => "..",
            LuaTokenKind::TkDots => "...",
            LuaTokenKind::TkComma => ",",
            LuaTokenKind::TkAssign => "=",
            LuaTokenKind::TkEq => "==",
            LuaTokenKind::TkGe => ">=",
            LuaTokenKind::TkLe => "<=",
            LuaTokenKind::TkNe => "~=",
            LuaTokenKind::TkShl => "<<",
            LuaTokenKind::TkShr => ">>",
            LuaTokenKind::TkLt => "<",
            LuaTokenKind::TkGt => ">",
            LuaTokenKind::TkMod => "%",
            LuaTokenKind::TkPow => "^",
            LuaTokenKind::TkLen => "#",
            LuaTokenKind::TkBitAnd => "&",
            LuaTokenKind::TkBitOr => "|",
            LuaTokenKind::TkBitXor => "~",
            LuaTokenKind::TkColon => ":",
            LuaTokenKind::TkDbColon => "::",
            LuaTokenKind::TkSemicolon => ";",
            LuaTokenKind::TkPlusAssign => "+=",
            LuaTokenKind::TkMinusAssign => "-=",
            LuaTokenKind::TkStarAssign => "*=",
            LuaTokenKind::TkSlashAssign => "/=",
            LuaTokenKind::TkPercentAssign => "%=",
            LuaTokenKind::TkCaretAssign => "^=",
            LuaTokenKind::TkDoubleSlashAssign => "//=",
            LuaTokenKind::TkPipeAssign => "|=",
            LuaTokenKind::TkAmpAssign => "&=",
            LuaTokenKind::TkShiftLeftAssign => "<<=",
            LuaTokenKind::TkShiftRightAssign => ">>=",
            LuaTokenKind::TkLeftBracket => "[",
            LuaTokenKind::TkRightBracket => "]",
            LuaTokenKind::TkLeftParen => "(",
            LuaTokenKind::TkRightParen => ")",
            LuaTokenKind::TkLeftBrace => "{",
            LuaTokenKind::TkRightBrace => "}",
            LuaTokenKind::TkShrArithmetic => "~>>",
            LuaTokenKind::TkNilCoalescing => "??",
            LuaTokenKind::TkSafeNavigation => "?.",
            LuaTokenKind::TkTernary => "?",
            LuaTokenKind::TkShrArithmeticAssign => "~>>=",
            LuaTokenKind::TkConcatAssign => "..=",
            LuaTokenKind::TkXorAssign => "~=",
            LuaTokenKind::TkArrow => "->",
            LuaTokenKind::TkLogicalOr => "||",
            LuaTokenKind::TkLogicalAnd => "&&",
            // LuaTokenKind::TkNilCoalescingAssign => "??=",
            _ => return None,
        })
    }

    pub fn is_keyword(self) -> bool {
        matches!(
            self,
            LuaTokenKind::TkAnd
                | LuaTokenKind::TkBreak
                | LuaTokenKind::TkDo
                | LuaTokenKind::TkElse
                | LuaTokenKind::TkElseIf
                | LuaTokenKind::TkEnd
                | LuaTokenKind::TkFalse
                | LuaTokenKind::TkFor
                | LuaTokenKind::TkFunction
                | LuaTokenKind::TkGoto
                | LuaTokenKind::TkIf
                | LuaTokenKind::TkIn
                | LuaTokenKind::TkLocal
                | LuaTokenKind::TkNil
                | LuaTokenKind::TkNot
                | LuaTokenKind::TkOr
                | LuaTokenKind::TkRepeat
                | LuaTokenKind::TkReturn
                | LuaTokenKind::TkThen
                | LuaTokenKind::TkTrue
                | LuaTokenKind::TkUntil
                | LuaTokenKind::TkWhile
                | LuaTokenKind::TkContinue
        )
    }

    pub fn is_assign_op(self) -> bool {
        self.is_compound_assign_op() || self == LuaTokenKind::TkAssign
    }

    pub fn is_compound_assign_op(self) -> bool {
        matches!(
            self,
            LuaTokenKind::TkPlusAssign
                | LuaTokenKind::TkMinusAssign
                | LuaTokenKind::TkStarAssign
                | LuaTokenKind::TkSlashAssign
                | LuaTokenKind::TkPercentAssign
                | LuaTokenKind::TkCaretAssign
                | LuaTokenKind::TkDoubleSlashAssign
                | LuaTokenKind::TkPipeAssign
                | LuaTokenKind::TkAmpAssign
                | LuaTokenKind::TkShiftLeftAssign
                | LuaTokenKind::TkShiftRightAssign
                | LuaTokenKind::TkShrArithmeticAssign
                | LuaTokenKind::TkConcatAssign
                | LuaTokenKind::TkXorAssign
        )
    }
}
