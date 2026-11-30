//! `cargo xtask adopt-move` and `adopt-split` (not implemented yet): replay an upstream commit's
//! pure moves, or its file splits, on our tree.

use std::path::Path;

use anyhow::{Result, bail};

/// `task` is `adopt-move` or `adopt-split`.
pub fn run(task: &str, _root: &Path, _args: &[String]) -> Result<()> {
    bail!("`cargo xtask {task}` is not implemented yet")
}
