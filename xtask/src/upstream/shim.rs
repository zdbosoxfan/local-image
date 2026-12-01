//! The ident shim: docs/upstream-idents.toml rewrites an upstream's crate paths to ours, so a
//! renamed crate path is no difference. Merging an upstream change through it is not implemented
//! yet.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::by_key;

const IDENTS: &str = "docs/upstream-idents.toml";

/// One upstream's table of docs/upstream-idents.toml, longest key first.
#[derive(Debug, Default)]
pub(super) struct Shim {
    renames: Vec<(String, String)>,
}

impl Shim {
    fn new(table: BTreeMap<String, String>) -> Result<Self> {
        if table.contains_key("") {
            bail!("an empty key renames nothing");
        }
        let mut renames: Vec<(String, String)> = table.into_iter().collect();
        renames.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        Ok(Shim { renames })
    }

    /// `text` with each key replaced by its value, in one pass from the start that tries the
    /// longest key first, so replaced text is never matched again.
    pub(super) fn apply(&self, text: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        let mut rest = text;
        while let Some(&first) = rest.first() {
            match self.renames.iter().find(|(from, _)| rest.starts_with(from.as_bytes())) {
                Some((from, to)) => {
                    out.extend_from_slice(to.as_bytes());
                    rest = &rest[from.len()..];
                }
                None => {
                    out.push(first);
                    rest = &rest[1..];
                }
            }
        }
        out
    }
}

/// The shim for upstream `key`. An upstream without a table, or a tree without the file, renames
/// nothing; every table must name a known upstream.
pub(super) fn load_shim(root: &Path, key: &str) -> Result<Shim> {
    let path = root.join(IDENTS);
    if !path.exists() {
        return Ok(Shim::default());
    }
    let mut shims = parse(&std::fs::read_to_string(path).context(IDENTS)?).context(IDENTS)?;
    Ok(shims.remove(key).unwrap_or_default())
}

fn parse(text: &str) -> Result<BTreeMap<String, Shim>> {
    let tables: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(text)?;
    tables
        .into_iter()
        .map(|(key, table)| {
            if by_key(&key).is_none() {
                bail!("unknown upstream `{key}`");
            }
            let shim = Shim::new(table).with_context(|| format!("[{key}]"))?;
            Ok((key, shim))
        })
        .collect()
}

#[expect(dead_code, reason = "port calls it once it is implemented")]
pub(super) fn hook() -> Result<()> {
    bail!("the ident shim is not implemented yet")
}

#[cfg(test)]
mod tests;
