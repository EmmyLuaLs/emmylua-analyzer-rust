#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u16)]
pub enum LuaSyntaxKind {
    None,
    // source
    Chunk,

    // block
    Block,

    // statements
    EmptyStat,
    LocalStat,
    LocalFuncStat,
    IfStat,
    ElseIfClauseStat,
    ElseClauseStat,
    WhileStat,
    DoStat,
    ForStat,
    ForRangeStat,
    RepeatStat,
    FuncStat,
    LabelStat,
    BreakStat,
    ContinueStat,
    ConstStat,
    ReturnStat,
    GotoStat,
    CallExprStat,
    AssignStat,
    GlobalStat,
    UnknownStat,

    // expressions
    ParenExpr,
    LiteralExpr,
    ClosureExpr,
    UnaryExpr,
    BinaryExpr,
    TableArrayExpr,       // { a, b, c}
    TableObjectExpr,      // { a = 1, b = 2, c = 3}
    TableEmptyExpr,       // {}
    CallExpr,             // a()
    RequireCallExpr,      // require('a')
    ErrorCallExpr,        // error('a')
    AssertCallExpr,       // assert(a)
    TypeCallExpr,         // type(a)
    SetmetatableCallExpr, // setmetatable(a, b)
    IndexExpr,
    NameExpr,
    TernaryExpr,   // a ? b : c
    SafeIndexExpr, // a?.b

    // other
    LocalName,
    ParamName,
    ParamList,
    CallArgList,
    TableFieldAssign,
    TableFieldValue,
    Attribute,

    // comment
    Comment,

    // doc tag
    DocTagClass,
    DocTagEnum,
    DocTagInterface,
    DocTagAlias,
    DocTagField,
    DocTagType,
    DocTagParam,
    DocTagReturn,
    DocTagRaises,
    DocTagReturnOverload,
    DocTagGeneric,
    DocTagSee,
    DocTagDeprecated,
    DocTagCast,
    DocTagOverload,
    DocTagAsync,
    DocTagVisibility,
    DocTagMeta,
    DocTagOther,
    DocTagDiagnostic,
    DocTagVersion,
    DocTagAs,
    DocTagNodiscard,
    DocTagOperator,
    DocTagModule,
    DocTagMapping,
    DocTagNamespace,
    DocTagUsing,
    DocTagSource,
    DocTagReadonly,
    DocTagReturnCast,
    DocTagLanguage,
    DocTagAttributeUse, // '@['
    DocTagCallGeneric,
    DocTagSchema,

    // doc Type
    TypeArray,          // baseType []
    TypeUnary,          // keyof type
    TypeUnion,          // aType | bType | cType (flat, n-ary)
    TypeBinary,         // aType & bType, aType extends bType, aType in bType
    TypeConditional,    // <conditionType> and <trueType> or <falseType>
    TypeFun,            // fun(<paramList>): returnType
    TypeGeneric,        // name<typeList>
    TypeTuple,          // [typeList]
    TypeObject, // { a: aType, b: bType } or { [1]: aType, [2]: bType } or { a: aType, b: bType, [number]: string }
    TypeLiteral, // "string" or <integer> or true or false
    TypeName,   // name
    TypeInfer,  // infer T
    TypeVariadic, // type...
    TypeNullable, // <Type>?
    TypeStringTemplate, // prefixName.`T`
    TypeMultiLineUnion, // | simple type # description

    // follow donot support now
    TypeMatch,
    TypeIndexAccess, // type[keyType]
    TypeMapped,      // { [p in KeyType]+? : ValueType }

    // doc other
    DocObjectField,
    DocContinueOrField,
    // doc parameter
    DocTypedParameter,
    DocNamedReturnType,
    DocGenericParameter,
    DocGenericDeclareList,
    DocDiagnosticNameList,
    DocTypeList,
    DocTypeFlag,             // (partial, global, local, ...)
    DocAttributeUse,         // use. attribute in @[attribute1, attribute2, ...]
    DocAttributeCallArgList, // use. argument list in @[attribute_name(arg1, arg2, ...)]
    DocOpType,               // +<type>, -<type>, +?
    DocEnumFieldList,        // ---| <EnumField>
    DocMappedKey,            // <+/-readonly> [Property in <keyof> KeyType]<+/-?>
    DocEnumField, // <string> # description or <integer> # description or <name> # description
    DocOneLineField, // <type> # description
    DocDiagnosticCodeList, // unused-local, undefined-global ...
    // start with '#' or '@'
    DocDescription,

    // [<|>] [<framework>] <version>, <version> can be '5.1', '5.2', '5.3', '5.4', 'JIT', <framework> can be 'openresty'
    DocVersion,
}

impl LuaSyntaxKind {
    /// Every variant in discriminant order: `ALL[i] as u16 == i`.
    pub const ALL: &'static [LuaSyntaxKind] = &[
        LuaSyntaxKind::None,
        LuaSyntaxKind::Chunk,
        LuaSyntaxKind::Block,
        LuaSyntaxKind::EmptyStat,
        LuaSyntaxKind::LocalStat,
        LuaSyntaxKind::LocalFuncStat,
        LuaSyntaxKind::IfStat,
        LuaSyntaxKind::ElseIfClauseStat,
        LuaSyntaxKind::ElseClauseStat,
        LuaSyntaxKind::WhileStat,
        LuaSyntaxKind::DoStat,
        LuaSyntaxKind::ForStat,
        LuaSyntaxKind::ForRangeStat,
        LuaSyntaxKind::RepeatStat,
        LuaSyntaxKind::FuncStat,
        LuaSyntaxKind::LabelStat,
        LuaSyntaxKind::BreakStat,
        LuaSyntaxKind::ContinueStat,
        LuaSyntaxKind::ConstStat,
        LuaSyntaxKind::ReturnStat,
        LuaSyntaxKind::GotoStat,
        LuaSyntaxKind::CallExprStat,
        LuaSyntaxKind::AssignStat,
        LuaSyntaxKind::GlobalStat,
        LuaSyntaxKind::UnknownStat,
        LuaSyntaxKind::ParenExpr,
        LuaSyntaxKind::LiteralExpr,
        LuaSyntaxKind::ClosureExpr,
        LuaSyntaxKind::UnaryExpr,
        LuaSyntaxKind::BinaryExpr,
        LuaSyntaxKind::TableArrayExpr,
        LuaSyntaxKind::TableObjectExpr,
        LuaSyntaxKind::TableEmptyExpr,
        LuaSyntaxKind::CallExpr,
        LuaSyntaxKind::RequireCallExpr,
        LuaSyntaxKind::ErrorCallExpr,
        LuaSyntaxKind::AssertCallExpr,
        LuaSyntaxKind::TypeCallExpr,
        LuaSyntaxKind::SetmetatableCallExpr,
        LuaSyntaxKind::IndexExpr,
        LuaSyntaxKind::NameExpr,
        LuaSyntaxKind::TernaryExpr,
        LuaSyntaxKind::SafeIndexExpr,
        LuaSyntaxKind::LocalName,
        LuaSyntaxKind::ParamName,
        LuaSyntaxKind::ParamList,
        LuaSyntaxKind::CallArgList,
        LuaSyntaxKind::TableFieldAssign,
        LuaSyntaxKind::TableFieldValue,
        LuaSyntaxKind::Attribute,
        LuaSyntaxKind::Comment,
        LuaSyntaxKind::DocTagClass,
        LuaSyntaxKind::DocTagEnum,
        LuaSyntaxKind::DocTagInterface,
        LuaSyntaxKind::DocTagAlias,
        LuaSyntaxKind::DocTagField,
        LuaSyntaxKind::DocTagType,
        LuaSyntaxKind::DocTagParam,
        LuaSyntaxKind::DocTagReturn,
        LuaSyntaxKind::DocTagReturnOverload,
        LuaSyntaxKind::DocTagGeneric,
        LuaSyntaxKind::DocTagSee,
        LuaSyntaxKind::DocTagDeprecated,
        LuaSyntaxKind::DocTagCast,
        LuaSyntaxKind::DocTagOverload,
        LuaSyntaxKind::DocTagAsync,
        LuaSyntaxKind::DocTagVisibility,
        LuaSyntaxKind::DocTagMeta,
        LuaSyntaxKind::DocTagOther,
        LuaSyntaxKind::DocTagDiagnostic,
        LuaSyntaxKind::DocTagVersion,
        LuaSyntaxKind::DocTagAs,
        LuaSyntaxKind::DocTagNodiscard,
        LuaSyntaxKind::DocTagOperator,
        LuaSyntaxKind::DocTagModule,
        LuaSyntaxKind::DocTagMapping,
        LuaSyntaxKind::DocTagNamespace,
        LuaSyntaxKind::DocTagUsing,
        LuaSyntaxKind::DocTagSource,
        LuaSyntaxKind::DocTagReadonly,
        LuaSyntaxKind::DocTagReturnCast,
        LuaSyntaxKind::DocTagLanguage,
        LuaSyntaxKind::DocTagAttributeUse,
        LuaSyntaxKind::DocTagCallGeneric,
        LuaSyntaxKind::DocTagSchema,
        LuaSyntaxKind::TypeArray,
        LuaSyntaxKind::TypeUnary,
        LuaSyntaxKind::TypeUnion,
        LuaSyntaxKind::TypeBinary,
        LuaSyntaxKind::TypeConditional,
        LuaSyntaxKind::TypeFun,
        LuaSyntaxKind::TypeGeneric,
        LuaSyntaxKind::TypeTuple,
        LuaSyntaxKind::TypeObject,
        LuaSyntaxKind::TypeLiteral,
        LuaSyntaxKind::TypeName,
        LuaSyntaxKind::TypeInfer,
        LuaSyntaxKind::TypeVariadic,
        LuaSyntaxKind::TypeNullable,
        LuaSyntaxKind::TypeStringTemplate,
        LuaSyntaxKind::TypeMultiLineUnion,
        LuaSyntaxKind::TypeMatch,
        LuaSyntaxKind::TypeIndexAccess,
        LuaSyntaxKind::TypeMapped,
        LuaSyntaxKind::DocObjectField,
        LuaSyntaxKind::DocContinueOrField,
        LuaSyntaxKind::DocTypedParameter,
        LuaSyntaxKind::DocNamedReturnType,
        LuaSyntaxKind::DocGenericParameter,
        LuaSyntaxKind::DocGenericDeclareList,
        LuaSyntaxKind::DocDiagnosticNameList,
        LuaSyntaxKind::DocTypeList,
        LuaSyntaxKind::DocTypeFlag,
        LuaSyntaxKind::DocAttributeUse,
        LuaSyntaxKind::DocAttributeCallArgList,
        LuaSyntaxKind::DocOpType,
        LuaSyntaxKind::DocEnumFieldList,
        LuaSyntaxKind::DocMappedKey,
        LuaSyntaxKind::DocEnumField,
        LuaSyntaxKind::DocOneLineField,
        LuaSyntaxKind::DocDiagnosticCodeList,
        LuaSyntaxKind::DocDescription,
        LuaSyntaxKind::DocVersion,
    ];

    /// Validated conversion from the un-tagged `u16` discriminant.
    ///
    /// Returns `None` for every value that is not a variant discriminant.
    pub fn try_from_raw(raw: u16) -> Option<Self> {
        Self::ALL.get(raw as usize).copied()
    }
}

impl TryFrom<u16> for LuaSyntaxKind {
    type Error = u16;

    fn try_from(raw: u16) -> Result<Self, Self::Error> {
        Self::try_from_raw(raw).ok_or(raw)
    }
}
