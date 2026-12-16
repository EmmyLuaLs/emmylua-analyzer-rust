//! Recursion guard for inference paths.

use std::collections::HashSet;

use emmylua_parser::LuaSyntaxId;
use rowan::TextRange;

use crate::{InFiled, SemanticId};

use super::result::{InferFailReason, InferResult};

/// Identity tracked by [`InferGuard`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum InferGuardKey {
    /// Declaration, member, type definition, signature, or global name.
    Semantic(SemanticId),
    /// Table literal identity (file + value range).
    Table(InFiled<TextRange>),
    /// Syntax node identity.
    Syntax(LuaSyntaxId),
}

impl From<SemanticId> for InferGuardKey {
    fn from(id: SemanticId) -> Self {
        Self::Semantic(id)
    }
}

impl From<InFiled<TextRange>> for InferGuardKey {
    fn from(table: InFiled<TextRange>) -> Self {
        Self::Table(table)
    }
}

impl From<LuaSyntaxId> for InferGuardKey {
    fn from(syntax: LuaSyntaxId) -> Self {
        Self::Syntax(syntax)
    }
}

/// Mutable active-path guard for recursive inference.
///
/// Usage:
/// ```ignore
/// guard.check(key)?;
/// let result = recurse(...);
/// guard.pop();
/// result
/// ```
#[derive(Debug, Clone, Default)]
pub struct InferGuard {
    stack: Vec<InferGuardKey>,
    active: HashSet<InferGuardKey>,
}

impl InferGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark `key` as active for the current inference path.
    ///
    /// Returns [`InferFailReason::Recursive`] without changing the guard when the
    /// key is already active in an ancestor call.
    pub fn check(&mut self, key: impl Into<InferGuardKey>) -> InferResult<()> {
        let key = key.into();
        if !self.active.insert(key.clone()) {
            return Err(InferFailReason::Recursive);
        }
        self.stack.push(key);
        Ok(())
    }

    /// Remove the most recently checked key from the active path.
    pub fn pop(&mut self) {
        if let Some(key) = self.stack.pop() {
            self.active.remove(&key);
        }
    }

    /// Whether `key` is active on the current inference path.
    pub fn contains(&self, key: &InferGuardKey) -> bool {
        self.active.contains(key)
    }

    /// Number of active keys.
    pub fn depth(&self) -> usize {
        self.stack.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileId;

    fn table(id: u32, start: u32, end: u32) -> InferGuardKey {
        InFiled::new(FileId::new(id), TextRange::new(start.into(), end.into())).into()
    }

    #[test]
    fn check_rejects_active_key_and_pop_allows_reentry() {
        let mut guard = InferGuard::new();
        let key = table(0, 1, 2);

        assert!(guard.check(key.clone()).is_ok());
        assert_eq!(guard.check(key.clone()), Err(InferFailReason::Recursive));

        guard.pop();
        assert!(guard.check(key).is_ok());
        assert_eq!(guard.depth(), 1);
    }

    #[test]
    fn failed_check_does_not_modify_guard() {
        let mut guard = InferGuard::new();
        let key = table(0, 1, 2);

        guard.check(key.clone()).expect("first check");
        let depth = guard.depth();
        assert_eq!(guard.check(key), Err(InferFailReason::Recursive));
        assert_eq!(guard.depth(), depth);
    }

    #[test]
    fn pop_removes_keys_in_lifo_order() {
        let mut guard = InferGuard::new();
        let first = table(0, 1, 2);
        let second = table(0, 3, 4);

        guard.check(first.clone()).expect("first check");
        guard.check(second.clone()).expect("second check");
        assert!(guard.contains(&first) && guard.contains(&second));

        guard.pop();
        assert!(guard.contains(&first));
        assert!(!guard.contains(&second));

        guard.pop();
        assert!(!guard.contains(&first));
        assert_eq!(guard.depth(), 0);
    }
}
