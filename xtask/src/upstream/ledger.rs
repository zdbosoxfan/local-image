//! `cargo xtask upstream-status` (not implemented yet): the review cutoffs, the commits behind them
//! and the ledger of upstream commits seen but not ported.

use std::path::Path;

use anyhow::{Result, bail};

pub fn run(_root: &Path, _args: &[String]) -> Result<()> {
    bail!("`cargo xtask upstream-status` is not implemented yet")
}
