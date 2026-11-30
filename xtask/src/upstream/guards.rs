//! `cargo xtask upstream-guards` (not implemented yet): every customization of an upstream file
//! listed in docs/upstream/local-changes.toml names files and tests that exist.

use std::path::Path;

use anyhow::{Result, bail};

pub fn run(_root: &Path, _args: &[String]) -> Result<()> {
    bail!("`cargo xtask upstream-guards` is not implemented yet")
}
