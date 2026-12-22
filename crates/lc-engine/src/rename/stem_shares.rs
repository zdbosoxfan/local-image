//! Whose the stem-named sidecar (`IMG_1.xmp`) of a moving file is, when several catalogued files share the stem.

use std::collections::{HashMap, HashSet};

use lightcraft_catalog::{PhotoId, Source};

use super::file_sources;
use crate::sidecar::StemOwners;
use crate::{Session, UndoEntry};

/// How a moving file stands to the stem-named sidecar of its stem, as the library decides it ([`StemOwners`]: a raw
/// first, then the file name).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StemShare {
    /// No other catalogued file has this stem: a stem sidecar that another file on disk still shares is copied, not
    /// taken away.
    #[default]
    Alone,
    /// Another catalogued file has this stem, and this file owns the stem sidecar: it moves with this file, so the file
    /// left behind doesn't read a copy of it.
    Owner,
    /// Another catalogued file has this stem and owns the stem sidecar: it stays, and no copy of it goes along under
    /// the new name.
    Sibling,
}

/// [`StemShare`] of each move, by the pair of its paths in either direction ([`share_key`]): the move back after a
/// failure, and the undo or redo of the move, treat the stem sidecar as the move did. Keyed by both paths, so a move
/// whose destination is another move's source keeps its own share. A move that isn't listed is [`StemShare::Alone`].
pub(crate) type StemShares = HashMap<(String, String), StemShare>;

/// The key of the move between `a` and `b` (either way round) in [`StemShares`].
pub(super) fn share_key(a: &str, b: &str) -> (String, String) {
    if a <= b { (a.to_string(), b.to_string()) } else { (b.to_string(), a.to_string()) }
}

impl Session {
    /// How each file `moves` takes from the library stands to the stem sidecar of its stem, worked out while the library
    /// still has the files at their old paths.
    pub(crate) fn stem_shares(&self, moves: &[(String, String)]) -> StemShares {
        if moves.is_empty() {
            return StemShares::new();
        }
        let from: HashSet<&str> = moves.iter().map(|(a, _)| a.as_str()).collect();
        let owners = StemOwners::of(&self.catalog);
        let mut by_path: HashMap<&str, StemShare> = HashMap::new();
        for p in self.catalog.photos().filter(|p| p.copy_of.is_none()) {
            let Source::File { path } = &p.source else { continue };
            if !from.contains(path.as_str()) {
                continue;
            }
            let share = match owners.owns_shared(p) {
                None => StemShare::Alone,
                Some(true) => StemShare::Owner,
                Some(false) => StemShare::Sibling,
            };
            // two records of one file rank as two files of the stem: the file owns the stem sidecar when either does
            let entry = by_path.entry(path).or_insert(share);
            if share == StemShare::Owner {
                *entry = share;
            }
        }
        moves.iter().filter_map(|(a, b)| Some((share_key(a, b), *by_path.get(a.as_str())?))).collect()
    }

    /// Keep `shares` with the undo step committed since `commits` commits, if one was, so its undo and redo move each stem
    /// sidecar as these moves did: the library can rank the stem of the new name differently (a raw of that name), and
    /// must not decide it again.
    pub(super) fn keep_stem_shares(&mut self, commits: u64, shares: StemShares) {
        if self.commits() != commits
            && let Some(step) = self.undo.last_mut()
        {
            step.stem_shares = shares;
        }
    }

    /// The stem shares of the undo steps `steps` (oldest first) merged into one. The merged step moves each photo once,
    /// between its path now and its path before the first of the steps that moved it, and that move takes the decision
    /// that first step took for that photo, read from that step alone: another photo's step can have moved between the
    /// same two paths.
    pub(crate) fn merged_stem_shares(&self, steps: &[UndoEntry]) -> StemShares {
        // per photo: each step that sets its path, in order, with the path it had before
        let mut paths: HashMap<PhotoId, Vec<(&UndoEntry, String)>> = HashMap::new();
        for step in steps {
            for (id, before) in file_sources(&step.op) {
                paths.entry(id).or_default().push((step, before));
            }
        }
        let mut shares = StemShares::new();
        for (id, befores) in paths {
            let Some(Source::File { path: now }) = self.catalog.photo(id).map(|p| &p.source) else { continue };
            let Some((_, start)) = befores.first() else { continue };
            if start == now {
                continue;
            }
            // the first step that moved the photo: one that brought it back where it was (a merged a → b → a) decided nothing
            let afters = befores.iter().skip(1).map(|(_, path)| path).chain(std::iter::once(now));
            let decided = befores
                .iter()
                .zip(afters)
                .find(|((_, before), after)| before != *after)
                .and_then(|((step, before), after)| step.stem_shares.get(&share_key(before, after)));
            if let Some(share) = decided {
                shares.insert(share_key(start, now), *share);
            }
        }
        shares
    }
}
