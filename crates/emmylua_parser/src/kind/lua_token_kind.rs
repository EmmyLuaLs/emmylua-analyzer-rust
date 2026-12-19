use core::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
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

impl LuaTokenKind {
    /// Every variant in discriminant order: `ALL[i] as u16 == i`.
    pub const ALL: &'static [LuaTokenKind] = &[
        LuaTokenKind::None,
        LuaTokenKind::TkAnd,
        LuaTokenKind::TkBreak,
        LuaTokenKind::TkDo,
        LuaTokenKind::TkElse,
        LuaTokenKind::TkElseIf,
        LuaTokenKind::TkEnd,
        LuaTokenKind::TkFalse,
        LuaTokenKind::TkFor,
        LuaTokenKind::TkFunction,
        LuaTokenKind::TkGoto,
        LuaTokenKind::TkIf,
        LuaTokenKind::TkIn,
        LuaTokenKind::TkLocal,
        LuaTokenKind::TkNil,
        LuaTokenKind::TkNot,
        LuaTokenKind::TkOr,
        LuaTokenKind::TkRepeat,
        LuaTokenKind::TkReturn,
        LuaTokenKind::TkThen,
        LuaTokenKind::TkTrue,
        LuaTokenKind::TkUntil,
        LuaTokenKind::TkWhile,
        LuaTokenKind::TkGlobal,
        LuaTokenKind::TkContinue,
        LuaTokenKind::TkConst,
        LuaTokenKind::TkToggle,
        LuaTokenKind::TkWhitespace,
        LuaTokenKind::TkEndOfLine,
        LuaTokenKind::TkPlus,
        LuaTokenKind::TkMinus,
        LuaTokenKind::TkMul,
        LuaTokenKind::TkDiv,
        LuaTokenKind::TkIDiv,
        LuaTokenKind::TkDot,
        LuaTokenKind::TkConcat,
        LuaTokenKind::TkDots,
        LuaTokenKind::TkComma,
        LuaTokenKind::TkAssign,
        LuaTokenKind::TkEq,
        LuaTokenKind::TkGe,
        LuaTokenKind::TkLe,
        LuaTokenKind::TkNe,
        LuaTokenKind::TkShl,
        LuaTokenKind::TkShr,
        LuaTokenKind::TkShrArithmetic,
        LuaTokenKind::TkLt,
        LuaTokenKind::TkGt,
        LuaTokenKind::TkMod,
        LuaTokenKind::TkPow,
        LuaTokenKind::TkLen,
        LuaTokenKind::TkBitAnd,
        LuaTokenKind::TkBitOr,
        LuaTokenKind::TkBitXor,
        LuaTokenKind::TkColon,
        LuaTokenKind::TkDbColon,
        LuaTokenKind::TkSemicolon,
        LuaTokenKind::TkPlusAssign,
        LuaTokenKind::TkMinusAssign,
        LuaTokenKind::TkStarAssign,
        LuaTokenKind::TkSlashAssign,
        LuaTokenKind::TkPercentAssign,
        LuaTokenKind::TkCaretAssign,
        LuaTokenKind::TkDoubleSlashAssign,
        LuaTokenKind::TkPipeAssign,
        LuaTokenKind::TkAmpAssign,
        LuaTokenKind::TkShiftLeftAssign,
        LuaTokenKind::TkShiftRightAssign,
        LuaTokenKind::TkShrArithmeticAssign,
        LuaTokenKind::TkConcatAssign,
        LuaTokenKind::TkXorAssign,
        LuaTokenKind::TkNilCoalescing,
        LuaTokenKind::TkSafeNavigation,
        LuaTokenKind::TkTernary,
        LuaTokenKind::TkArrow,
        LuaTokenKind::TkLogicalOr,
        LuaTokenKind::TkLogicalAnd,
        LuaTokenKind::TkEmptyShortParam,
        LuaTokenKind::TkLeftBracket,
        LuaTokenKind::TkRightBracket,
        LuaTokenKind::TkLeftParen,
        LuaTokenKind::TkRightParen,
        LuaTokenKind::TkLeftBrace,
        LuaTokenKind::TkRightBrace,
        LuaTokenKind::TkComplex,
        LuaTokenKind::TkInt,
        LuaTokenKind::TkFloat,
        LuaTokenKind::TkName,
        LuaTokenKind::TkString,
        LuaTokenKind::TkLongString,
        LuaTokenKind::TkShortComment,
        LuaTokenKind::TkLongComment,
        LuaTokenKind::TkShebang,
        LuaTokenKind::TkEof,
        LuaTokenKind::TkUnknown,
        LuaTokenKind::TkNormalStart,
        LuaTokenKind::TkLongCommentStart,
        LuaTokenKind::TkDocLongStart,
        LuaTokenKind::TkDocStart,
        LuaTokenKind::TKDocTriviaStart,
        LuaTokenKind::TkDocTrivia,
        LuaTokenKind::TkLongCommentEnd,
        LuaTokenKind::TKNonStdComment,
        LuaTokenKind::TkTagClass,
        LuaTokenKind::TkTagEnum,
        LuaTokenKind::TkTagInterface,
        LuaTokenKind::TkTagAlias,
        LuaTokenKind::TkTagModule,
        LuaTokenKind::TkTagField,
        LuaTokenKind::TkTagType,
        LuaTokenKind::TkTagParam,
        LuaTokenKind::TkTagReturn,
        LuaTokenKind::TkTagOverload,
        LuaTokenKind::TkTagGeneric,
        LuaTokenKind::TkTagSee,
        LuaTokenKind::TkTagDeprecated,
        LuaTokenKind::TkTagAsync,
        LuaTokenKind::TkTagCast,
        LuaTokenKind::TkTagOther,
        LuaTokenKind::TkTagVisibility,
        LuaTokenKind::TkTagReadonly,
        LuaTokenKind::TkTagDiagnostic,
        LuaTokenKind::TkTagMeta,
        LuaTokenKind::TkTagVersion,
        LuaTokenKind::TkTagAs,
        LuaTokenKind::TkTagNodiscard,
        LuaTokenKind::TkTagOperator,
        LuaTokenKind::TkTagMapping,
        LuaTokenKind::TkTagNamespace,
        LuaTokenKind::TkTagUsing,
        LuaTokenKind::TkTagSource,
        LuaTokenKind::TkTagReturnCast,
        LuaTokenKind::TkTagReturnOverload,
        LuaTokenKind::TkLanguage,
        LuaTokenKind::TKTagSchema,
        LuaTokenKind::TkCallGeneric,
        LuaTokenKind::TkDocOr,
        LuaTokenKind::TkDocAnd,
        LuaTokenKind::TkDocKeyOf,
        LuaTokenKind::TkDocExtends,
        LuaTokenKind::TkDocNew,
        LuaTokenKind::TkDocAs,
        LuaTokenKind::TkDocIn,
        LuaTokenKind::TkDocInfer,
        LuaTokenKind::TkDocConst,
        LuaTokenKind::TkDocElse,
        LuaTokenKind::TkDocContinue,
        LuaTokenKind::TkDocContinueOr,
        LuaTokenKind::TkDocDetail,
        LuaTokenKind::TkDocQuestion,
        LuaTokenKind::TkDocVisibility,
        LuaTokenKind::TkDocReadonly,
        LuaTokenKind::TkAt,
        LuaTokenKind::TkDocVersionNumber,
        LuaTokenKind::TkStringTemplateType,
        LuaTokenKind::TkDocMatch,
        LuaTokenKind::TKDocPath,
        LuaTokenKind::TkDocRegion,
        LuaTokenKind::TkDocEndRegion,
        LuaTokenKind::TkDocSeeContent,
        LuaTokenKind::TkDocAttributeUse,
    ];

    /// Validated conversion from the un-tagged `u16` discriminant.
    ///
    /// Returns `None` for every value that is not a variant discriminant.
    pub fn try_from_raw(raw: u16) -> Option<Self> {
        Self::ALL.get(raw as usize).copied()
    }
}

impl TryFrom<u16> for LuaTokenKind {
    type Error = u16;

    fn try_from(raw: u16) -> Result<Self, Self::Error> {
        Self::try_from_raw(raw).ok_or(raw)
    }
}
