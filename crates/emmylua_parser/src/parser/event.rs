use std::ops::Range;

use super::MarkEvent;
use crate::{LuaSyntaxKind, LuaTokenKind, SourceRange};

/// One step in a depth-first traversal of the syntax tree.
///
/// [`LuaParser::parse_events`](crate::LuaParser::parse_events) emits a single
/// [`Chunk`](LuaSyntaxKind::Chunk) with balanced node boundaries. Tokens include
/// whitespace and comments. Their byte ranges refer to the original input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuaParseEvent {
    /// Enter a node before its children.
    StartNode(LuaSyntaxKind),
    /// Visit a token in source order.
    Token(LuaTokenKind, SourceRange),
    /// Leave the most recently opened node.
    FinishNode,
}

// A completed subtree is a chain of events. Only its endpoints are needed
// to attach it to a parent once the ownership of nearby trivia is known.
#[derive(Debug)]
struct Child {
    first: usize,
    last: usize,
    trivia: Trivia,
}

#[derive(Debug, PartialEq, Eq)]
enum Trivia {
    None,
    Whitespace,
    Comment,
}

#[derive(Debug, Default)]
pub(crate) struct EventOrder {
    // The next marker in tree order. A forward parent is marked as seen
    // when it opens, before its first child can be linked.
    next: Vec<usize>,
    children: Vec<Child>,
}

impl EventOrder {
    pub(crate) fn new(events: &[MarkEvent]) -> Self {
        let mut order = Self {
            next: vec![usize::MAX; events.len()],
            children: Vec::new(),
        };
        let mut parents = Vec::new();

        for (index, event) in events.iter().enumerate() {
            match *event {
                MarkEvent::NodeStart {
                    kind: LuaSyntaxKind::None,
                    ..
                }
                | MarkEvent::Trivia => {}
                MarkEvent::NodeStart { .. } => {
                    // precede() records a parent after its first child. Open
                    // the whole chain outermost first and skip it on revisit.
                    if order.next[index] != usize::MAX {
                        continue;
                    }
                    let base = parents.len();
                    let mut start = index;
                    loop {
                        let MarkEvent::NodeStart { parent, .. } = events[start] else {
                            unreachable!()
                        };
                        order.next[start] = start;
                        parents.push((start, order.children.len()));
                        if parent == 0 {
                            break;
                        }
                        start = parent;
                    }
                    parents[base..].reverse();
                }
                MarkEvent::EatToken { kind, .. } => {
                    let trivia = match kind {
                        LuaTokenKind::TkWhitespace | LuaTokenKind::TkEndOfLine => {
                            Trivia::Whitespace
                        }
                        LuaTokenKind::TkDocContinue => Trivia::Comment,
                        _ => Trivia::None,
                    };
                    order.children.push(Child {
                        first: index,
                        last: index,
                        trivia,
                    });
                }
                MarkEvent::NodeEnd => {
                    if !order.children.is_empty()
                        && let Some((start, offset)) = parents.pop()
                    {
                        order.finish_node(events, start, offset, index);
                    }
                }
            }
        }

        // Recovery may emit an end before the first token. The implicit
        // end of the chunk then closes the pending node at events.len().
        if !order.children.is_empty()
            && let Some((start, offset)) = parents.pop()
        {
            order.finish_node(events, start, offset, events.len());
        }
        order
    }

    fn finish_node(&mut self, events: &[MarkEvent], start: usize, offset: usize, end: usize) {
        let mut from = offset;
        let MarkEvent::NodeStart { kind, .. } = events[start] else {
            unreachable!()
        };
        let mut to = self.children.len();
        if matches!(kind, LuaSyntaxKind::Block | LuaSyntaxKind::Chunk) {
            // A block owns the trivia between its opening keyword and body.
            while from > 0 && self.children[from - 1].trivia != Trivia::None {
                from -= 1;
            }
        } else {
            // Comments and multiline unions keep nested documentation.
            let keep_comments = matches!(
                kind,
                LuaSyntaxKind::Comment | LuaSyntaxKind::TypeMultiLineUnion
            );
            let trim = |child: &Child| match child.trivia {
                Trivia::None => false,
                Trivia::Whitespace => true,
                Trivia::Comment => !keep_comments,
            };
            while from < to && trim(&self.children[from]) {
                from += 1;
            }
            while from < to && trim(&self.children[to - 1]) {
                to -= 1;
            }
        }

        let tail = self.link_children(start, from..to);
        self.next[tail] = end;

        let trivia = match kind {
            LuaSyntaxKind::Comment | LuaSyntaxKind::DocDescription => Trivia::Comment,
            _ => Trivia::None,
        };
        let node = Child {
            first: start,
            last: end,
            trivia,
        };
        if from == to {
            self.children.push(node);
        } else {
            self.children[from] = node;
            self.children.drain(from + 1..to);
        }

        // Bound the work for enclosing expressions that trim the same
        // leading or trailing trivia, even in deeply nested expressions.
        self.compact_trivia(from + 1, self.children.len());
        self.compact_trivia(offset, from);
    }

    fn link_children(&mut self, mut tail: usize, range: Range<usize>) -> usize {
        for child in &self.children[range] {
            self.next[tail] = child.first;
            tail = child.last;
        }
        tail
    }

    fn compact_trivia(&mut self, start: usize, end: usize) {
        // Only the whitespace around comments needs to stay separate.
        // At most three spans remain: whitespace, comments, whitespace.
        if end <= start + 3 {
            return;
        }

        let mut left = start;
        let mut right = end;
        while left < right && self.children[left].trivia == Trivia::Whitespace {
            left += 1;
        }
        while left < right && self.children[right - 1].trivia == Trivia::Whitespace {
            right -= 1;
        }

        // Join from the right to keep the remaining indices valid.
        for range in [right..end, left..right, start..left] {
            if range.len() > 1 {
                let head = range.start;
                let rest = head + 1..range.end;
                self.children[head].last =
                    self.link_children(self.children[head].last, rest.clone());
                self.children.drain(rest);
            }
        }
    }

    pub(crate) fn emit(&self, events: &[MarkEvent], mut emit: impl FnMut(LuaParseEvent)) {
        emit(LuaParseEvent::StartNode(LuaSyntaxKind::Chunk));
        for child in &self.children {
            let mut index = child.first;
            loop {
                let event = match events.get(index).unwrap_or(&MarkEvent::NodeEnd) {
                    MarkEvent::NodeStart { kind, .. } => LuaParseEvent::StartNode(*kind),
                    MarkEvent::EatToken { kind, range } => LuaParseEvent::Token(*kind, *range),
                    MarkEvent::NodeEnd => LuaParseEvent::FinishNode,
                    MarkEvent::Trivia => unreachable!(),
                };
                emit(event);
                if index == child.last {
                    break;
                }
                index = self.next[index];
            }
        }
        emit(LuaParseEvent::FinishNode);
    }
}
