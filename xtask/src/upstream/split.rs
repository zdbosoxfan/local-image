//! Split following (not implemented yet): places a change to a file the upstream split out of one
//! we still hold whole, or refuses it.

use anyhow::{Result, bail};

#[expect(dead_code, reason = "port calls it once it is implemented")]
pub(super) fn hook() -> Result<()> {
    bail!("split following is not implemented yet")
}
