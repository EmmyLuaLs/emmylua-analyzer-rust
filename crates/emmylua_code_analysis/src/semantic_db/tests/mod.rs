mod fix_tests;
mod flow_loop_memo_tests;
mod flow_read_memo_tests;
mod incremental_tests;
mod lifecycle_tests;
mod module_roots_tests;
mod query_tests;

use std::path::PathBuf;

/// The main workspace root the phase tests register, absolute on every platform.
///
/// Beyond the URI problem above, `best_workspace_root` decides ownership with
/// `Path::strip_prefix` against each registered root. A relative `C:/ws` root
/// therefore stops containing the test files on Unix and workspace lookups return
/// `None`, even though the identical code passes on Windows.
pub(crate) fn portable_test_root() -> PathBuf {
    std::env::temp_dir().join("emmylua_phase_ws")
}
