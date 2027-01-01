//! Inference result and failure reasons.

use crate::LuaType;

/// Result of an inference step.
///
/// Inference failures are distinct from a legitimately inferred `LuaType::Unknown`:
/// callers can decide whether to report a failure, degrade to `Unknown`, or retry.
pub type InferResult<T = LuaType> = Result<T, InferFailReason>;

/// Why an inference step could not produce a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InferFailReason {
    /// The same inference key is already active on the current recursion path.
    Recursive,
    /// Inference exceeded its depth limit.
    DepthLimit,
    /// A semantic dependency is unfinished or could not be resolved.
    Unresolved,
}

impl InferFailReason {
    pub fn is_recursive(&self) -> bool {
        matches!(self, Self::Recursive)
    }
}
