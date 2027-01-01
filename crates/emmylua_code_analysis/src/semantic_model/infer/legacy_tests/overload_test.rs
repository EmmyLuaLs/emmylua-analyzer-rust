#[cfg(test)]
mod test {

    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn test_table() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"
        table.concat({'', ''}, ' ')
        "#
        ));
    }

    #[test]
    fn test_sub_string() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::MissingParameter,
            r#"
        local t = ("m2"):sub(1)
        "#
        ));
    }

    #[test]
    fn test_class_default_constructor() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        ws.def(
            r#"

            ---@generic T
            ---@[constructor("__init")]
            ---@param name `T`
            ---@return T
            function meta(name)
            end
        "#,
        );

        ws.def(
            r#"
        ---@class MyClass
        local M = meta("MyClass")

        function M:__init()
        end

        A = M()
        "#,
        );

        let ty = ws.expr_ty("A");
        let expected = ws.ty("MyClass");
        assert_eq!(ws.humanize_type(ty), ws.humanize_type(expected));
    }

    #[test]
    fn test_issue_770() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::RedundantParameter,
            r#"
        local table = {1,2}
        if next(table, 2) == '2' then
            print('ok')
        end
        "#
        ));
    }
    /// An overload whose required param the call leaves out loses to a signature that needs no
    /// more arguments, though it is listed first (`vim.fn.expand(s)`).
    #[test]
    fn test_overload_missing_a_required_argument_loses() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@overload fun(s: string, nosuf: boolean?, list: true|table): integer
            ---@param s string
            ---@param nosuf? boolean
            ---@param list? false
            ---@return string
            local function expand(s, nosuf, list) end

            ---@alias Maybe string?
            ---@overload fun(a: string, b: Maybe): integer
            ---@param a string
            ---@param b? boolean
            ---@return string
            local function alias(a, b) end

            ---@overload fun(a: string, b: any, c: string): integer
            ---@param a string
            ---@param b any
            ---@param c? string
            ---@return string
            local function tail(a, b, c) end

            one = expand('')
            all = expand('', nil, {})
            -- Nothing required is missing from either: the overload stays first.
            both = alias('')
            -- `...` may give the required one.
            open = tail('', ...)
            closed = tail('')
            "#,
        );
        let got = ["one", "all", "both", "open", "closed"].map(|name| {
            let ty = ws.expr_ty(name);
            format!("{name}: {}", ws.humanize_type(ty))
        });
        assert_eq!(
            got,
            [
                "one: string",
                "all: integer",
                "both: integer",
                "open: integer",
                "closed: string"
            ]
        );
    }
}
