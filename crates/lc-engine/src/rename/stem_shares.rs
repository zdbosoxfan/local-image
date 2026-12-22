//! Whose the stem-named sidecar (`IMG_1.xmp`) of a moving file is, when several catalogued files share the stem.

use std::collections::{HashMap, HashSet};

use lightcraft_catalog::{MediaKind, PhotoId, Source};

use super::{MoveFs, file_sources, has_packet};
use crate::sidecar::{ImportStems, SidecarNaming, StemOwners, same_stem};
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
    /// Another catalogued file has this stem and owns the stem sidecar (or another one owns the stem sidecar of the new
    /// name, and this file has none to take there): it stays, and no copy of it goes along under the new name.
    Sibling,
    /// This file owns the stem sidecar of its stem, and at the new name another catalogued file (a raw of that name)
    /// owns the stem sidecar there: the packet goes along under this file's own `<file>.xmp` name, so it neither lands
    /// in that file's sidecar nor loses its file the next time this one moves.
    Demoted,
    /// [`StemShare::Alone`] at the old name and [`StemShare::Demoted`] at the new one: the packet goes along under this
    /// file's own `<file>.xmp` name, but a stem sidecar that another file on disk still shares is copied, not taken away.
    DemotedAlone,
    /// The move back of a [`StemShare::Demoted`] or [`StemShare::DemotedAlone`] one: the stem sidecar at the old name is
    /// another file's and stays, and the file's own `<file>.xmp` becomes the stem sidecar again.
    Promoted,
}

impl StemShare {
    /// The share of the move from `b` to `a`, given the share of the move from `a` to `b`.
    fn reversed(self) -> StemShare {
        match self {
            StemShare::Demoted | StemShare::DemotedAlone => StemShare::Promoted,
            StemShare::Promoted => StemShare::Demoted,
            StemShare::Alone | StemShare::Owner | StemShare::Sibling => self,
        }
    }
}

/// [`StemShare`] of each move, by its paths in the direction it was decided ([`share_key`]); the move back after a
/// failure, and the undo or redo of the move, treat the stem sidecar as the move did ([`share_of`]). Keyed by both paths,
/// so a move whose destination is another move's source keeps its own share. A move that isn't listed is
/// [`StemShare::Alone`].
pub(crate) type StemShares = HashMap<(String, String), StemShare>;

/// The key of the move from `a` to `b` in [`StemShares`].
pub(super) fn share_key(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

/// The share of the move from `a` to `b`: the one decided for it, else the reverse of the one decided for the move from
/// `b` to `a`.
pub(super) fn share_of(shares: &StemShares, a: &str, b: &str) -> Option<StemShare> {
    shares.get(&share_key(a, b)).copied().or_else(|| shares.get(&share_key(b, a)).map(|share| share.reversed()))
}

/// Put the decisions `decided` into `shares`, replacing what `shares` has for those moves in either direction.
pub(crate) fn overlay_shares(shares: &mut StemShares, decided: &StemShares) {
    for ((a, b), share) in decided {
        shares.remove(&share_key(b, a));
        shares.insert(share_key(a, b), *share);
    }
}

impl Session {
    /// How each file `moves` takes from the library stands to the stem sidecar of its stem, worked out while the library
    /// still has the files at their old paths.
    pub(crate) fn stem_shares(&self, fs: &dyn MoveFs, moves: &[(String, String)]) -> StemShares {
        if moves.is_empty() {
            return StemShares::new();
        }
        let from: HashSet<&str> = moves.iter().map(|(a, _)| a.as_str()).collect();
        let owners = StemOwners::of(&self.catalog);
        let mut by_path: HashMap<&str, (StemShare, MediaKind)> = HashMap::new();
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
            let entry = by_path.entry(path).or_insert((share, p.kind));
            if share == StemShare::Owner {
                entry.0 = share;
            }
        }
        // where sidecars are named after the stem: the moving files that own the stem sidecar at their new name, ranked
        // against each other and the library's files that stay
        let at_destination = (self.xmp.naming == SidecarNaming::Stem).then(|| {
            let arriving = moves.iter().filter_map(|(a, b)| by_path.get(a.as_str()).map(|(_, kind)| (b.as_str(), *kind)));
            let mut staying = ImportStems::library_files(&self.catalog);
            staying.retain(|(path, ..)| !from.contains(path.as_str()));
            ImportStems::for_import(&staying, arriving)
        });
        let mut shares = StemShares::new();
        for (a, b) in moves {
            let Some((mut share, _)) = by_path.get(a.as_str()).copied() else { continue };
            if share != StemShare::Sibling && !same_stem(a, b) && at_destination.as_ref().is_some_and(|stems| !stems.owns(b)) {
                share = match share {
                    // with no stem sidecar to take along there is nothing to demote, and nothing for undo to promote
                    _ if !has_packet(fs, a, SidecarNaming::Stem) => StemShare::Sibling,
                    StemShare::Owner => StemShare::Demoted,
                    _ => StemShare::DemotedAlone,
                };
            }
            shares.insert(share_key(a, b), share);
        }
        shares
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
    /// from its path before the first of the steps that moved it to its path now, and that move takes the decision
    /// that first step took for that photo, read from that step alone: another photo's step can have moved between the
    /// same two paths. A packet that a later step took under the file's own name stays a demoted one, moved or copied as
    /// the photo stood to it at its first path. When none did, a step that left another file's stem sidecar alone makes
    /// the merged one leave it alone too: its undo never takes a stem sidecar the photo doesn't own at its path now.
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
            // a step that brought the photo back where it was (a merged a → b → a) decided nothing; taking the packet under
            // the file's own name, or back under the stem, carries through the steps after it unless one reverses it
            let afters = befores.iter().skip(1).map(|(_, path)| path).chain(std::iter::once(now));
            let mut first: Option<StemShare> = None;
            let mut carried: Option<StemShare> = None;
            let mut sibling = false;
            let mut owned_at_start: Option<bool> = None;
            for ((step, before), after) in befores.iter().zip(afters).filter(|((_, before), after)| before != *after) {
                let Some(share) = share_of(&step.stem_shares, before, after) else { continue };
                let owned = *owned_at_start.get_or_insert(matches!(share, StemShare::Owner | StemShare::Demoted));
                match share {
                    StemShare::Demoted | StemShare::DemotedAlone | StemShare::Promoted => {
                        let share = match share {
                            StemShare::Promoted => share,
                            _ if owned => StemShare::Demoted,
                            _ => StemShare::DemotedAlone,
                        };
                        carried = if carried.is_some_and(|c| c != share) { None } else { Some(share) };
                    }
                    StemShare::Alone | StemShare::Owner | StemShare::Sibling => {
                        sibling |= share == StemShare::Sibling;
                        first.get_or_insert(share);
                    }
                }
            }
            if let Some(share) = carried.or(sibling.then_some(StemShare::Sibling)).or(first) {
                shares.insert(share_key(start, now), share);
            }
        }
        shares
    }
}
