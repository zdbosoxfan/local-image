//! `cargo xtask pins-check` (not implemented yet): the pinned non-storytold sources still match their
//! recorded hashes, and which have newer upstream versions.

use std::path::Path;

use anyhow::{Result, bail};

pub fn run(_root: &Path, _args: &[String]) -> Result<()> {
    bail!("`cargo xtask pins-check` is not implemented yet")
}
