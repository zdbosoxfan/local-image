//! `cargo xtask auto-port` (not implemented yet): ports each new upstream commit that places without
//! doubt and merges cleanly, one commit per port, with no LLM, and records the rest as needing help.

use std::path::Path;

use anyhow::{Result, bail};

pub fn run(_root: &Path, _args: &[String]) -> Result<()> {
    bail!("`cargo xtask auto-port` is not implemented yet")
}
