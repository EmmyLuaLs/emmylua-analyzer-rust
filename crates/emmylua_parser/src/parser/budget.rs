//! Fixed parser recursion budget.
//!
//! Both parsers are recursive descent: parentheses, right-associative
//! operators, nested blocks and EmmyLua doc types descend recursively. The
//! nesting must be bounded independently of the operating system thread stack
//! size so adversarial or malformed input yields a recoverable parse error
//! instead of exhausting the stack.
//!
//! The budget counts *nested guarded parser entries*, not tokens, so flat
//! input of any length still parses in linear time. It is deliberately far
//! below the nesting at which a debug build can exhaust a 2 MiB thread stack.

/// Maximum number of nested guarded parser entries (Lua expressions, blocks,
/// and EmmyLua doc types share this budget).
pub(crate) const MAX_PARSE_RECURSION_DEPTH: usize = 192;

/// Maximum length of one right-associative operator chain (`..` or `^`).
///
/// Right-associative chains are parsed iteratively, so this is a syntax-tree
/// depth budget rather than a call-stack budget: it keeps the produced AST
/// (and the recursive visitors/destructors that walk it) bounded. Flat
/// left-associative chains are unaffected.
pub(crate) const MAX_RIGHT_ASSOC_CHAIN_DEPTH: usize = 768;
