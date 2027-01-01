use crate::{
    LuaKind,
    kind::{LuaSyntaxKind, LuaTokenKind},
};

use super::{LuaAstNode, LuaComment, LuaSyntaxNode};

#[allow(unused)]
pub trait LuaCommentOwner: LuaAstNode {
    fn get_comments(&self) -> Vec<LuaComment> {
        let mut comments = vec![];
        if let Some(attached_comment) = find_attached_comment(self.syntax())
            && let Some(comment) = LuaComment::cast(attached_comment)
        {
            comments.push(comment);
        }

        if let Some(inline_comment) = find_inline_comment(self.syntax())
            && let Some(comment) = LuaComment::cast(inline_comment)
        {
            comments.push(comment);
        }

        comments
    }

    fn get_left_comment(&self) -> Option<LuaComment> {
        if let Some(attached_comment) = find_attached_comment(self.syntax()) {
            return LuaComment::cast(attached_comment);
        }

        None
    }
}

fn find_attached_comment(node: &LuaSyntaxNode) -> Option<LuaSyntaxNode> {
    let mut prev_sibling = node.prev_sibling_or_token();
    let mut meet_end_of_line = false;
    for _ in 0..=2 {
        let sibling = prev_sibling?;
        match sibling.kind() {
            LuaKind::Token(LuaTokenKind::TkWhitespace) => {}
            LuaKind::Token(LuaTokenKind::TkEndOfLine) => {
                if meet_end_of_line {
                    return None;
                }
                meet_end_of_line = true;
            }
            LuaKind::Syntax(LuaSyntaxKind::Comment) => {
                let comment = sibling.into_node()?;
                // A comment that follows code on the previous line is an inline
                // comment for that code, not a leading comment for this node.
                // Only comments that start their own line attach forward.
                return is_line_starting_comment(&comment).then_some(comment);
            }
            _ => {
                return None;
            }
        }
        prev_sibling = sibling.prev_sibling_or_token();
    }

    None
}

fn is_line_starting_comment(comment: &LuaSyntaxNode) -> bool {
    let mut prev = comment.prev_sibling_or_token();
    while let Some(sibling) = prev {
        match sibling.kind() {
            LuaKind::Token(LuaTokenKind::TkWhitespace) => {
                prev = sibling.prev_sibling_or_token();
            }
            LuaKind::Token(LuaTokenKind::TkEndOfLine) => return true,
            _ => return false,
        }
    }
    true
}

fn find_inline_comment(node: &LuaSyntaxNode) -> Option<LuaSyntaxNode> {
    let mut next_sibling = node.next_sibling_or_token();
    for _ in 0..=3 {
        let sibling = next_sibling?;
        match sibling.kind() {
            LuaKind::Token(
                LuaTokenKind::TkWhitespace | LuaTokenKind::TkComma | LuaTokenKind::TkSemicolon,
            ) => {}
            LuaKind::Syntax(LuaSyntaxKind::Comment) => return sibling.into_node(),
            _ => {
                return None;
            }
        }
        next_sibling = sibling.next_sibling_or_token();
    }

    None
}
