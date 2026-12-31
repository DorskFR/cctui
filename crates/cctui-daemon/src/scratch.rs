//! Folders for unit tests.

use std::cell::RefCell;
use std::path::PathBuf;

thread_local! {
    static SCRATCH: RefCell<Vec<tempfile::TempDir>> = const { RefCell::new(Vec::new()) };
}

/// A new folder in the temp dir, removed with its content when the test ends,
/// passed or failed: every test runs on a thread of its own.
pub fn scratch(name: &str) -> PathBuf {
    let dir = tempfile::Builder::new().prefix(&format!("{name}-")).tempdir().expect("scratch dir");
    let path = dir.path().to_path_buf();
    SCRATCH.with_borrow_mut(|dirs| dirs.push(dir));
    path
}
