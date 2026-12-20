//! Recursion guard for inference paths.

use hashbrown::HashSet;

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

/// Maximum number of active keys tracked by linear scan before building a hash index.
const LINEAR_SCAN_LIMIT: usize = 8;

/// Mutable active-path guard for recursive inference.
///
/// Usage:
/// ```ignore
/// guard.check(key)?;
/// let result = recurse(...);
/// guard.pop();
/// result
/// ```
///
/// Keeps active keys on a stack. Shallow paths (up to [`LINEAR_SCAN_LIMIT`]) use a
/// linear scan over the stack without allocating a separate index or hashing; only
/// deeper paths build a vector-backed hash set for O(1) membership checks.
#[derive(Debug, Default)]
pub struct InferGuard {
    stack: Vec<InferGuardKey>,
    active: Option<HashSet<InferGuardKey>>,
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
        if let Some(active) = &mut self.active {
            if !active.insert(key.clone()) {
                return Err(InferFailReason::Recursive);
            }
        } else {
            if self.stack.iter().any(|existing| existing == &key) {
                return Err(InferFailReason::Recursive);
            }
            if self.stack.len() >= LINEAR_SCAN_LIMIT {
                let mut active = HashSet::with_capacity(self.stack.len() + 1);
                for existing in &self.stack {
                    active.insert(existing.clone());
                }
                active.insert(key.clone());
                self.active = Some(active);
            }
        }
        self.stack.push(key);
        Ok(())
    }

    /// Remove the most recently checked key from the active path.
    pub fn pop(&mut self) {
        if let Some(key) = self.stack.pop()
            && let Some(active) = &mut self.active
        {
            active.remove(&key);
        }
    }

    /// Whether `key` is active on the current inference path.
    pub fn contains(&self, key: &InferGuardKey) -> bool {
        match &self.active {
            Some(active) => active.contains(key),
            None => self.stack.iter().any(|existing| existing == key),
        }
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
        InFiled::new(
            FileId::new(id).expect("valid file id"),
            TextRange::new(start.into(), end.into()),
        )
        .into()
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

    #[test]
    fn spills_after_linear_scan_limit_and_tracks_keys() {
        let mut guard = InferGuard::new();
        let keys: Vec<_> = (0..LINEAR_SCAN_LIMIT)
            .map(|i| table(0, i as u32 * 2, i as u32 * 2 + 1))
            .collect();

        for key in &keys {
            guard.check(key.clone()).expect("linear key");
        }
        assert_eq!(guard.depth(), LINEAR_SCAN_LIMIT);

        // Full linear tier still rejects duplicates without mutating state.
        assert_eq!(
            guard.check(keys[3].clone()),
            Err(InferFailReason::Recursive)
        );
        assert_eq!(guard.depth(), LINEAR_SCAN_LIMIT);

        let extra = table(0, 100, 101);
        guard.check(extra.clone()).expect("spill key");
        assert_eq!(guard.depth(), LINEAR_SCAN_LIMIT + 1);
        for key in &keys {
            assert!(guard.contains(key));
        }
        assert!(guard.contains(&extra));

        // Spilled tier rejects duplicates without mutating state.
        assert_eq!(guard.check(extra.clone()), Err(InferFailReason::Recursive));
        assert_eq!(guard.depth(), LINEAR_SCAN_LIMIT + 1);

        guard.pop();
        assert!(!guard.contains(&extra));
        guard.check(extra.clone()).expect("reentry after pop");
        assert_eq!(guard.depth(), LINEAR_SCAN_LIMIT + 1);

        guard.pop();
        guard.pop();
        assert!(!guard.contains(&keys[LINEAR_SCAN_LIMIT - 1]));
        assert!(guard.contains(&keys[LINEAR_SCAN_LIMIT - 2]));
        assert_eq!(guard.depth(), LINEAR_SCAN_LIMIT - 1);
    }
}
