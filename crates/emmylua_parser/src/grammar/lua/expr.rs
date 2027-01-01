use crate::SourceRange;
use crate::{
    LuaFeatures, SpecialFunction,
    grammar::{ParseFailReason, ParseResult, lua::is_statement_start_token},
    kind::{BinaryOperator, LuaOpKind, LuaSyntaxKind, LuaTokenKind, UNARY_PRIORITY, UnaryOperator},
    parser::{LuaParser, Marker, MarkerEventContainer, budget::MAX_RIGHT_ASSOC_CHAIN_DEPTH},
    parser_error::LuaParseError,
};

use super::{expect_token, if_token_bump, parse_block};

pub fn parse_expr(p: &mut LuaParser) -> ParseResult {
    parse_sub_expr(p, 0)
}

fn parse_sub_expr(p: &mut LuaParser, limit: i32) -> ParseResult {
    if !p.try_enter_recursion() {
        p.report_recursion_limit();
        return Err(ParseFailReason::RecursionLimit);
    }
    let result = parse_sub_expr_impl(p, limit);
    p.leave_recursion();
    result
}

fn parse_sub_expr_impl(p: &mut LuaParser, limit: i32) -> ParseResult {
    let mut cm = parse_prefix_expr(p)?;

    const TERNARY_LEFT: i32 = 1;

    // Right-associative chains (`..`, `^`) used to recurse once per operator,
    // so a long chain overflowed the thread stack. Keep their open binary
    // markers on an explicit stack instead: `cur_limit` is the precedence
    // limit that the recursive Pratt parser would have used for the current
    // right-hand side.
    let mut cur_limit = limit;
    let mut pending: Vec<PendingBinary> = Vec::new();

    loop {
        if p.current_token() == LuaTokenKind::TkTernary && TERNARY_LEFT > cur_limit {
            let m = cm.precede(p, LuaSyntaxKind::TernaryExpr);
            p.bump(); // consume '?'
            p.enter_ternary();
            match parse_sub_expr(p, 0) {
                Ok(_) => {}
                Err(_) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected expression after '?'"),
                        p.current_token_range(),
                    ));
                }
            }
            p.leave_ternary();
            match expect_token(p, LuaTokenKind::TkColon) {
                Ok(_) => {}
                Err(_) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected ':' in ternary expression"),
                        p.current_token_range(),
                    ));
                }
            }
            match parse_sub_expr(p, 0) {
                Ok(_) => {}
                Err(_) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected expression after ':'"),
                        p.current_token_range(),
                    ));
                }
            }
            cm = m.complete(p);
            continue;
        }

        let bop = LuaOpKind::to_binary_operator(p.current_token());
        if bop == BinaryOperator::OpNop || bop.get_priority().left <= cur_limit {
            if let Some(frame) = pending.pop() {
                cm = frame.marker.complete(p);
                cur_limit = frame.saved_limit;
                continue;
            }
            return Ok(cm);
        }
        let priority = bop.get_priority();
        let op_range = p.current_token_range();
        let op_token = p.current_token();
        let m = cm.precede(p, LuaSyntaxKind::BinaryExpr);
        p.bump();

        if priority.right < priority.left {
            if pending.len() >= MAX_RIGHT_ASSOC_CHAIN_DEPTH {
                // Bounded tree depth: report a recoverable error, consume one
                // token and close every open marker so the mark level stays
                // balanced.
                p.report_recursion_limit();
                m.complete(p);
                for frame in pending.drain(..).rev() {
                    frame.marker.complete(p);
                }
                return Err(ParseFailReason::RecursionLimit);
            }
            pending.push(PendingBinary {
                marker: m,
                op_token,
                op_range,
                saved_limit: cur_limit,
            });
            cur_limit = priority.right;
            cm = match parse_prefix_expr(p) {
                Ok(cm) => cm,
                Err(err) => {
                    while let Some(frame) = pending.pop() {
                        frame.report_unexpected_end(p);
                        frame.marker.complete(p);
                    }
                    return Err(err);
                }
            };
            continue;
        }

        match parse_sub_expr(p, priority.right) {
            Ok(_) => {}
            Err(err) => {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!(
                        "binary operator '%{op}' is not followed by an expression",
                        op = op_token
                    ),
                    op_range,
                ));
                m.complete(p);
                while let Some(frame) = pending.pop() {
                    frame.report_unexpected_end(p);
                    frame.marker.complete(p);
                }
                return Err(err);
            }
        }

        cm = m.complete(p);
    }
}

struct PendingBinary {
    marker: Marker,
    op_token: LuaTokenKind,
    op_range: SourceRange,
    saved_limit: i32,
}

impl PendingBinary {
    fn report_unexpected_end(&self, p: &mut LuaParser) {
        p.push_error(LuaParseError::syntax_error_from(
            &t!(
                "binary operator '%{op}' is not followed by an expression",
                op = self.op_token
            ),
            self.op_range,
        ));
    }
}

fn parse_prefix_expr(p: &mut LuaParser) -> ParseResult {
    let uop = LuaOpKind::to_unary_operator(p.current_token());
    if uop != UnaryOperator::OpNop {
        let m = p.mark(LuaSyntaxKind::UnaryExpr);
        let op_range = p.current_token_range();
        let op_token = p.current_token();
        p.bump();
        match parse_sub_expr(p, UNARY_PRIORITY) {
            Ok(_) => {}
            Err(_) => {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!(
                        "unary operator '%{op}' is not followed by an expression",
                        op = op_token
                    ),
                    op_range,
                ));
            }
        };
        Ok(m.complete(p))
    } else {
        parse_simple_expr(p)
    }
}

pub fn parse_simple_expr(p: &mut LuaParser) -> ParseResult {
    match p.current_token() {
        LuaTokenKind::TkInt
        | LuaTokenKind::TkFloat
        | LuaTokenKind::TkComplex
        | LuaTokenKind::TkNil
        | LuaTokenKind::TkTrue
        | LuaTokenKind::TkFalse
        | LuaTokenKind::TkDots
        | LuaTokenKind::TkString
        | LuaTokenKind::TkLongString => {
            let m = p.mark(LuaSyntaxKind::LiteralExpr);
            p.bump();
            Ok(m.complete(p))
        }
        LuaTokenKind::TkLeftBrace => parse_table_expr(p),
        LuaTokenKind::TkFunction => parse_closure_expr(p),
        LuaTokenKind::TkName
            if p.parse_config.support(LuaFeatures::ShortFunction)
                && p.peek_next_token() == LuaTokenKind::TkArrow =>
        {
            parse_short_function(p)
        }
        LuaTokenKind::TkLogicalOr | LuaTokenKind::TkBitOr
            if p.parse_config.support(LuaFeatures::ShortFunction) =>
        {
            parse_short_function(p)
        }
        LuaTokenKind::TkName | LuaTokenKind::TkLeftParen => parse_suffixed_expr(p),
        _ => {
            // Provide more specific error information
            let error_msg = match p.current_token() {
                LuaTokenKind::TkEof => t!("unexpected end of file, expected expression"),
                LuaTokenKind::TkRightParen => t!("unexpected ')', expected expression"),
                LuaTokenKind::TkRightBrace => t!("unexpected '}', expected expression"),
                LuaTokenKind::TkRightBracket => t!("unexpected ']', expected expression"),
                LuaTokenKind::TkComma => t!("unexpected ',', expected expression"),
                LuaTokenKind::TkSemicolon => t!("unexpected ';', expected expression"),
                LuaTokenKind::TkEnd => t!("unexpected 'end', expected expression"),
                LuaTokenKind::TkElse => t!("unexpected 'else', expected expression"),
                LuaTokenKind::TkElseIf => t!("unexpected 'elseif', expected expression"),
                LuaTokenKind::TkThen => t!("unexpected 'then', expected expression"),
                LuaTokenKind::TkDo => t!("unexpected 'do', expected expression"),
                LuaTokenKind::TkUntil => t!("unexpected 'until', expected expression"),
                _ => t!(
                    "unexpected token '%{token}', expected expression",
                    token = p.current_token()
                ),
            };

            p.push_error(LuaParseError::syntax_error_from(
                &error_msg,
                p.current_token_range(),
            ));
            Err(ParseFailReason::UnexpectedToken)
        }
    }
}

pub fn parse_closure_expr(p: &mut LuaParser) -> ParseResult {
    let m = p.mark(LuaSyntaxKind::ClosureExpr);

    if_token_bump(p, LuaTokenKind::TkFunction);

    parse_param_list(p, LuaTokenKind::TkLeftParen, LuaTokenKind::TkRightParen)?;

    if p.current_token() != LuaTokenKind::TkEnd {
        parse_block(p)?;
    }

    if p.current_token() == LuaTokenKind::TkEnd {
        p.bump();
    } else {
        p.push_error(LuaParseError::syntax_error_from(
            &t!("expected 'end' to close function definition"),
            p.current_token_range(),
        ));
    }

    Ok(m.complete(p))
}

fn parse_short_function(p: &mut LuaParser) -> ParseResult {
    let m = p.mark(LuaSyntaxKind::ClosureExpr);
    match p.current_token() {
        LuaTokenKind::TkName => {
            let m_param_list = p.mark(LuaSyntaxKind::ParamList);
            let m_param_name = p.mark(LuaSyntaxKind::ParamName);
            p.bump(); // consume the name
            m_param_name.complete(p);
            m_param_list.complete(p);
        }
        LuaTokenKind::TkLogicalOr => {
            p.set_current_token_kind(LuaTokenKind::TkEmptyShortParam);
            p.bump();
        }
        LuaTokenKind::TkBitOr => {
            parse_param_list(p, LuaTokenKind::TkBitOr, LuaTokenKind::TkBitOr)?;
        }
        _ => {}
    }

    if p.current_token() != LuaTokenKind::TkArrow {
        p.push_error(LuaParseError::syntax_error_from(
            &t!("expected '->' after parameter list in short function"),
            p.current_token_range(),
        ));
    } else {
        p.bump(); // consume '->'
    }

    // '-> expr' or '-> do block end'

    if p.current_token() == LuaTokenKind::TkDo {
        p.bump(); // consume 'do'
        parse_block(p)?;
        if p.current_token() == LuaTokenKind::TkEnd {
            p.bump(); // consume 'end'
        } else {
            p.push_error(LuaParseError::syntax_error_from(
                &t!("expected 'end' to close short function block"),
                p.current_token_range(),
            ));
        }
    } else {
        let m_block = p.mark(LuaSyntaxKind::Block);
        let m_return = p.mark(LuaSyntaxKind::ReturnStat);
        match parse_expr(p) {
            Ok(_) => {}
            Err(_) => {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!("expected expression after '->' in short function"),
                    p.current_token_range(),
                ));
            }
        };
        m_return.complete(p);
        m_block.complete(p);
    }

    Ok(m.complete(p))
}

fn parse_param_list(
    p: &mut LuaParser,
    open_token: LuaTokenKind,
    close_token: LuaTokenKind,
) -> ParseResult {
    let m = p.mark(LuaSyntaxKind::ParamList);

    if p.current_token() == open_token {
        p.bump();
    } else {
        p.push_error(LuaParseError::syntax_error_from(
            &t!("expected '(' to start parameter list"),
            p.current_token_range(),
        ));
    }

    let mut is_vararg = false;
    if p.current_token() != close_token {
        loop {
            match parse_param_name(p, &mut is_vararg) {
                Ok(_) => {
                    if is_vararg {
                        break;
                    }
                }
                Err(_) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected parameter name"),
                        p.current_token_range(),
                    ));
                    // Try to recover to next comma or right parenthesis
                    while !matches!(
                        p.current_token(),
                        LuaTokenKind::TkComma
                            | LuaTokenKind::TkRightParen
                            | LuaTokenKind::TkEof
                            | LuaTokenKind::TkEnd
                            | LuaTokenKind::TkBitOr
                    ) && !is_statement_start_token(p.current_token())
                    {
                        p.bump();
                    }
                }
            }

            if p.current_token() == LuaTokenKind::TkComma {
                p.bump();
                // Check if there is a parameter after comma
                if p.current_token() == close_token {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected parameter name after ','"),
                        p.current_token_range(),
                    ));
                    break;
                }
            } else {
                break;
            }
        }
    }

    if p.current_token() == close_token {
        p.bump();
    } else if is_vararg {
        p.push_error(LuaParseError::syntax_error_from(
            &t!("vararg '...' must be the last parameter"),
            p.current_token_range(),
        ));
    } else {
        p.push_error(LuaParseError::syntax_error_from(
            &t!("expected ')' to close parameter list"),
            p.current_token_range(),
        ));
    }

    Ok(m.complete(p))
}

fn parse_param_name(p: &mut LuaParser, is_vararg: &mut bool) -> ParseResult {
    let m = p.mark(LuaSyntaxKind::ParamName);
    let token = p.current_token();
    match token {
        LuaTokenKind::TkName => {
            p.bump();
        }
        LuaTokenKind::TkDots => {
            *is_vararg = true;
            p.bump();
            if token == LuaTokenKind::TkDots
                && p.parse_config.support(LuaFeatures::NamedVararg)
                && p.current_token() == LuaTokenKind::TkName
            {
                p.bump();
            }
        }
        _ => {
            p.push_error(LuaParseError::syntax_error_from(
                &t!("expected parameter name or '...' (vararg)"),
                p.current_token_range(),
            ));
            m.complete(p);
            return Err(ParseFailReason::UnexpectedToken);
        }
    }

    Ok(m.complete(p))
}

fn parse_table_expr(p: &mut LuaParser) -> ParseResult {
    let mut m = p.mark(LuaSyntaxKind::TableEmptyExpr);
    p.bump(); // consume '{'

    if p.current_token() == LuaTokenKind::TkRightBrace {
        p.bump();
        return Ok(m.complete(p));
    }

    // Parse first field
    match parse_field_with_recovery(p) {
        Ok(cm) => match cm.kind {
            LuaSyntaxKind::TableFieldAssign => {
                m.set_kind(p, LuaSyntaxKind::TableObjectExpr);
            }
            LuaSyntaxKind::TableFieldValue => {
                m.set_kind(p, LuaSyntaxKind::TableArrayExpr);
            }
            _ => {}
        },
        Err(_) => {
            // If first field parsing failed, continue trying to recover
            recover_to_table_boundary(p);
        }
    }

    // Parse remaining fields
    while matches!(
        p.current_token(),
        LuaTokenKind::TkComma | LuaTokenKind::TkSemicolon
    ) {
        let separator_token = p.current_token();
        p.bump(); // consume separator

        if p.current_token() == LuaTokenKind::TkRightBrace {
            // Allow trailing separator
            break;
        }

        match parse_field_with_recovery(p) {
            Ok(cm) => {
                if cm.kind == LuaSyntaxKind::TableFieldAssign {
                    m.set_kind(p, LuaSyntaxKind::TableObjectExpr);
                }
            }
            Err(_) => {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!("invalid table field after '%{sep}'", sep = separator_token),
                    p.current_token_range(),
                ));
                // Recover to next field boundary
                recover_to_table_boundary(p);
                if p.current_token() == LuaTokenKind::TkRightBrace {
                    break;
                }
            }
        }
    }

    // Handle closing brace
    if p.current_token() == LuaTokenKind::TkRightBrace {
        p.bump();
    } else {
        p.push_error(LuaParseError::syntax_error_from(
            &t!("expected '}' to close table constructor"),
            p.current_token_range(),
        ));

        // Try to recover: look for possible closing brace
        let mut found_brace = false;
        let mut brace_count = 1; // we are already inside the table
        let mut lookahead_count = 0;
        const MAX_LOOKAHEAD: usize = 50; // limit the number of tokens to look ahead

        while p.current_token() != LuaTokenKind::TkEof && lookahead_count < MAX_LOOKAHEAD {
            match p.current_token() {
                LuaTokenKind::TkRightBrace => {
                    brace_count -= 1;
                    if brace_count == 0 {
                        p.bump(); // consume the closing brace
                        found_brace = true;
                        break;
                    }
                    p.bump();
                }
                LuaTokenKind::TkLeftBrace => {
                    brace_count += 1;
                    p.bump();
                }
                // stop looking if we see a token that looks like it is outside the table
                LuaTokenKind::TkEnd
                | LuaTokenKind::TkElse
                | LuaTokenKind::TkElseIf
                | LuaTokenKind::TkUntil
                | LuaTokenKind::TkThen
                | LuaTokenKind::TkDo => {
                    break;
                }
                _ => {
                    p.bump();
                }
            }
            lookahead_count += 1;
        }

        if !found_brace {
            // if no closing brace was found, create an error marker at the current position
            p.push_error(LuaParseError::syntax_error_from(
                &t!("table constructor was not properly closed"),
                p.current_token_range(),
            ));
        }
    }

    Ok(m.complete(p))
}

fn parse_field_with_recovery(p: &mut LuaParser) -> ParseResult {
    let mut m = p.mark(LuaSyntaxKind::TableFieldValue);

    match p.current_token() {
        LuaTokenKind::TkLeftBracket => {
            // [expr] = expr form
            m.set_kind(p, LuaSyntaxKind::TableFieldAssign);
            p.bump(); // consume '['

            match parse_expr(p) {
                Ok(_) => {}
                Err(_) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected expression inside table index brackets"),
                        p.current_token_range(),
                    ));
                    // recover to the boundary
                    while !matches!(
                        p.current_token(),
                        LuaTokenKind::TkRightBracket
                            | LuaTokenKind::TkAssign
                            | LuaTokenKind::TkComma
                            | LuaTokenKind::TkSemicolon
                            | LuaTokenKind::TkRightBrace
                            | LuaTokenKind::TkEof
                    ) {
                        p.bump();
                    }
                }
            }

            if p.current_token() == LuaTokenKind::TkRightBracket {
                p.bump();
            } else {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!("expected ']' to close table index"),
                    p.current_token_range(),
                ));
            }

            if p.current_token() == LuaTokenKind::TkAssign {
                p.bump();
            } else {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!("expected '=' after table index"),
                    p.current_token_range(),
                ));
            }

            match parse_expr(p) {
                Ok(_) => {}
                Err(_) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected value expression after '='"),
                        p.current_token_range(),
                    ));
                }
            }
        }
        LuaTokenKind::TkName => {
            // could be name = expr or just expr
            if p.peek_next_token() == LuaTokenKind::TkAssign {
                m.set_kind(p, LuaSyntaxKind::TableFieldAssign);
                p.bump(); // consume name
                p.bump(); // consume '='
                match parse_expr(p) {
                    Ok(_) => {}
                    Err(_) => {
                        p.push_error(LuaParseError::syntax_error_from(
                            &t!("expected value expression after field name"),
                            p.current_token_range(),
                        ));
                    }
                }
            } else {
                // parse it as an expression
                match parse_expr(p) {
                    Ok(_) => {}
                    Err(_) => {
                        p.push_error(LuaParseError::syntax_error_from(
                            &t!("invalid table field expression"),
                            p.current_token_range(),
                        ));
                    }
                }
            }
        }
        // tokens that mean the table has actually ended
        LuaTokenKind::TkEof | LuaTokenKind::TkLocal => {
            p.push_error(LuaParseError::syntax_error_from(
                &t!("unexpected end of table field"),
                p.current_token_range(),
            ));
        }
        _ => {
            // try to parse as a regular expression
            match parse_expr(p) {
                Ok(_) => {}
                Err(_) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("invalid table field, expected expression, field assignment, or table end"),
                        p.current_token_range(),
                    ));
                }
            }
        }
    }

    Ok(m.complete(p))
}

fn recover_to_table_boundary(p: &mut LuaParser) {
    // skip until a table boundary or field separator is found
    while !matches!(
        p.current_token(),
        LuaTokenKind::TkComma
            | LuaTokenKind::TkSemicolon
            | LuaTokenKind::TkRightBrace
            | LuaTokenKind::TkEof
    ) {
        p.bump();
    }
}

fn parse_suffixed_expr(p: &mut LuaParser) -> ParseResult {
    let mut cm = match p.current_token() {
        LuaTokenKind::TkName => parse_name_or_special_function(p)?,
        LuaTokenKind::TkLeftParen => {
            let m = p.mark(LuaSyntaxKind::ParenExpr);
            let paren_range = p.current_token_range();
            p.bump();
            p.enter_paren();
            match parse_expr(p) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected expression inside parentheses"),
                        paren_range,
                    ));
                    p.leave_paren();
                    m.complete(p);
                    return Err(err);
                }
            }
            p.leave_paren();
            if p.current_token() == LuaTokenKind::TkRightParen {
                p.bump();
            } else {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!("expected ')' to close parentheses"),
                    paren_range,
                ));
            }
            m.complete(p)
        }
        _ => {
            p.push_error(LuaParseError::syntax_error_from(
                &t!("expect primary expression (identifier or parenthesized expression)"),
                p.current_token_range(),
            ));
            return Err(ParseFailReason::UnexpectedToken);
        }
    };

    loop {
        match p.current_token() {
            LuaTokenKind::TkDot | LuaTokenKind::TkLeftBracket => {
                let m = cm.precede(p, LuaSyntaxKind::IndexExpr);
                if let Err(err) = parse_index_struct(p) {
                    m.complete(p);
                    return Err(err);
                }
                cm = m.complete(p);
            }
            LuaTokenKind::TkColon => {
                if p.inside_ternary_branch() && !p.paren_depth_exceeds_ternary_ref() {
                    return Ok(cm);
                }
                let m = cm.precede(p, LuaSyntaxKind::IndexExpr);
                if let Err(err) = parse_index_struct(p) {
                    m.complete(p);
                    return Err(err);
                }
                cm = m.complete(p);
            }
            LuaTokenKind::TkSafeNavigation => {
                if matches!(
                    p.peek_next_token(),
                    LuaTokenKind::TkLeftParen
                        | LuaTokenKind::TkLeftBrace
                        | LuaTokenKind::TkString
                        | LuaTokenKind::TkLongString
                ) {
                    let m = cm.precede(p, LuaSyntaxKind::CallExpr);
                    p.bump(); // consume '?.'
                    if let Err(err) = parse_args(p) {
                        m.complete(p);
                        return Err(err);
                    }
                    cm = m.complete(p);
                } else {
                    let m = cm.precede(p, LuaSyntaxKind::SafeIndexExpr);
                    p.bump(); // consume '?.'
                    if let Err(err) = parse_safe_index_struct(p) {
                        m.complete(p);
                        return Err(err);
                    }
                    cm = m.complete(p);
                }
            }
            LuaTokenKind::TkLeftParen
            | LuaTokenKind::TkLongString
            | LuaTokenKind::TkString
            | LuaTokenKind::TkLeftBrace => {
                let m = cm.precede(p, LuaSyntaxKind::CallExpr);
                if let Err(err) = parse_args(p) {
                    m.complete(p);
                    return Err(err);
                }
                cm = m.complete(p);
            }
            _ => {
                return Ok(cm);
            }
        }
    }
}

fn parse_name_or_special_function(p: &mut LuaParser) -> ParseResult {
    let m = p.mark(LuaSyntaxKind::NameExpr);
    let special_kind = match p.parse_config.get_special_function(p.current_token_text()) {
        SpecialFunction::Require => LuaSyntaxKind::RequireCallExpr,
        SpecialFunction::Assert => LuaSyntaxKind::AssertCallExpr,
        SpecialFunction::Error => LuaSyntaxKind::ErrorCallExpr,
        SpecialFunction::Type => LuaSyntaxKind::TypeCallExpr,
        SpecialFunction::Setmetaatable => LuaSyntaxKind::SetmetatableCallExpr,
        _ => LuaSyntaxKind::None,
    };
    p.bump();
    let mut cm = m.complete(p);
    if special_kind == LuaSyntaxKind::None {
        return Ok(cm);
    }

    if matches!(
        p.current_token(),
        LuaTokenKind::TkLeftParen
            | LuaTokenKind::TkLongString
            | LuaTokenKind::TkString
            | LuaTokenKind::TkLeftBrace
    ) {
        let m1 = cm.precede(p, special_kind);
        if let Err(err) = parse_args(p) {
            m1.complete(p);
            return Err(err);
        }
        cm = m1.complete(p);
    }

    Ok(cm)
}

fn parse_index_struct(p: &mut LuaParser) -> Result<(), ParseFailReason> {
    let index_op_range = p.current_token_range();
    match p.current_token() {
        LuaTokenKind::TkLeftBracket => {
            p.bump();
            match parse_expr(p) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected expression inside table index brackets"),
                        index_op_range,
                    ));
                    return Err(err);
                }
            }
            match expect_token(p, LuaTokenKind::TkRightBracket) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected ']' to close table index"),
                        index_op_range,
                    ));
                    return Err(err);
                }
            }
        }
        LuaTokenKind::TkDot => {
            p.bump();
            match expect_token(p, LuaTokenKind::TkName) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected field name after '.'"),
                        index_op_range,
                    ));
                    return Err(err);
                }
            }
        }
        LuaTokenKind::TkColon => {
            p.bump();
            let name_token_range = p.current_token_range();
            match expect_token(p, LuaTokenKind::TkName) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected method name after ':'"),
                        index_op_range,
                    ));
                    return Err(err);
                }
            }
            if !matches!(
                p.current_token(),
                LuaTokenKind::TkLeftParen
                    | LuaTokenKind::TkLeftBrace
                    | LuaTokenKind::TkString
                    | LuaTokenKind::TkLongString
                    | LuaTokenKind::TkSafeNavigation
            ) {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!(
                        "colon accessor must be followed by a function call or table constructor or string literal"
                    ),
                    name_token_range,
                ));

                return Err(ParseFailReason::UnexpectedToken);
            }
        }
        _ => {
            p.push_error(LuaParseError::syntax_error_from(
                &t!("expect index struct"),
                p.current_token_range(),
            ));

            return Err(ParseFailReason::UnexpectedToken);
        }
    }

    Ok(())
}

/// Parses a safe index structure, which is used in safe navigation expressions (e.g., `?.`).
/// like `?.[expr]`, `?.name`, or `?.:method()`.
/// call like `?.(`, `?. ""`, or `?. {}`.
fn parse_safe_index_struct(p: &mut LuaParser) -> Result<(), ParseFailReason> {
    let index_op_range = p.current_token_range();
    match p.current_token() {
        LuaTokenKind::TkLeftBracket => {
            p.bump();
            match parse_expr(p) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected expression inside table index brackets"),
                        index_op_range,
                    ));
                    return Err(err);
                }
            }
            match expect_token(p, LuaTokenKind::TkRightBracket) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected ']' to close table index"),
                        index_op_range,
                    ));
                    return Err(err);
                }
            }
        }
        LuaTokenKind::TkName => {
            p.bump();
        }
        LuaTokenKind::TkColon => {
            p.bump();
            let name_token_range = p.current_token_range();
            match expect_token(p, LuaTokenKind::TkName) {
                Ok(_) => {}
                Err(err) => {
                    p.push_error(LuaParseError::syntax_error_from(
                        &t!("expected method name after ':'"),
                        index_op_range,
                    ));
                    return Err(err);
                }
            }
            if !matches!(
                p.current_token(),
                LuaTokenKind::TkLeftParen
                    | LuaTokenKind::TkLeftBrace
                    | LuaTokenKind::TkString
                    | LuaTokenKind::TkLongString
                    | LuaTokenKind::TkSafeNavigation
            ) {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!(
                        "colon accessor must be followed by a function call or table constructor or string literal"
                    ),
                    name_token_range,
                ));

                return Err(ParseFailReason::UnexpectedToken);
            }
        }
        LuaTokenKind::TkString
        | LuaTokenKind::TkLongString
        | LuaTokenKind::TkLeftParen
        | LuaTokenKind::TkLeftBrace => {
            // allow these tokens to be part of a safe navigation call expression
        }
        _ => {
            p.push_error(LuaParseError::syntax_error_from(
                &t!("expect safe index struct after '?.'"),
                p.current_token_range(),
            ));

            return Err(ParseFailReason::UnexpectedToken);
        }
    }

    Ok(())
}

fn parse_args(p: &mut LuaParser) -> ParseResult {
    let m = p.mark(LuaSyntaxKind::CallArgList);
    match p.current_token() {
        LuaTokenKind::TkLeftParen => {
            p.bump();
            p.enter_paren();
            if p.current_token() != LuaTokenKind::TkRightParen {
                loop {
                    match parse_expr(p) {
                        Ok(_) => {}
                        Err(_) => {
                            p.push_error(LuaParseError::syntax_error_from(
                                &t!("expected argument expression"),
                                p.current_token_range(),
                            ));
                            while !matches!(
                                p.current_token(),
                                LuaTokenKind::TkComma
                                    | LuaTokenKind::TkRightParen
                                    | LuaTokenKind::TkEof
                            ) && !is_statement_start_token(p.current_token())
                            {
                                p.bump();
                            }

                            if p.current_token() == LuaTokenKind::TkComma {
                                p.bump();
                                continue;
                            }
                            break;
                        }
                    }

                    if p.current_token() == LuaTokenKind::TkComma {
                        p.bump();
                        if p.current_token() == LuaTokenKind::TkRightParen {
                            p.push_error(LuaParseError::syntax_error_from(
                                &t!("expected expression after ','"),
                                p.current_token_range(),
                            ));
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }

            p.leave_paren();
            if p.current_token() == LuaTokenKind::TkRightParen {
                p.bump();
            } else {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!("expected ')' to close argument list"),
                    p.current_token_range(),
                ));
            }
        }
        LuaTokenKind::TkLeftBrace => match parse_table_expr(p) {
            Ok(_) => {}
            Err(err) => {
                p.push_error(LuaParseError::syntax_error_from(
                    &t!("invalid table constructor in function call"),
                    p.current_token_range(),
                ));
                m.complete(p);
                return Err(err);
            }
        },
        LuaTokenKind::TkString | LuaTokenKind::TkLongString => {
            let m1 = p.mark(LuaSyntaxKind::LiteralExpr);
            p.bump();
            m1.complete(p);
        }
        _ => {
            p.push_error(LuaParseError::syntax_error_from(
                &t!("expected '(', string, or table constructor for function call"),
                p.current_token_range(),
            ));

            m.complete(p);
            return Err(ParseFailReason::UnexpectedToken);
        }
    }

    Ok(m.complete(p))
}
