//! `cargo xtask craft-libs-sync` (not implemented yet): rebases our craft-libs fork on the upstream
//! and moves its pins to one rev.

use std::path::Path;

use anyhow::{Result, bail};

pub fn run(_root: &Path, _args: &[String]) -> Result<()> {
    bail!("`cargo xtask craft-libs-sync` is not implemented yet")
}
