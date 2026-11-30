//! The ident shim (not implemented yet): rewrites upstream crate paths to ours in both sides of a
//! change before the three-way merge, so a renamed crate path is no difference.

use anyhow::{Result, bail};

#[expect(dead_code, reason = "port calls it once it is implemented")]
pub(super) fn hook() -> Result<()> {
    bail!("the ident shim is not implemented yet")
}
