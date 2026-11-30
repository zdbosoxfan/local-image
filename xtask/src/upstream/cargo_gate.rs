//! The Cargo manifest gate (not implemented yet): sorts a root Cargo.toml change into dropped,
//! needs help or refused, instead of refusing every one.

use anyhow::{Result, bail};

#[expect(dead_code, reason = "port calls it once it is implemented")]
pub(super) fn hook() -> Result<()> {
    bail!("the Cargo manifest gate is not implemented yet")
}
