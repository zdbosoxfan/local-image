//! The selection when photos leave the album on screen, and when an undo brings them back.

use std::{collections::HashSet, sync::Arc};

use lightcraft_catalog::{AlbumId, Op, PhotoId};

use crate::{LibrarySource, Selection, Session};

impl Session {
    /// The displayed order before `op`, when `op` takes selected photos out of the album on screen
    /// (`None`: the selection stays as it is). Toggle Target and Clear Quick also set the cover in
    /// the same step, and undo reverses the order of those two ops.
    pub(crate) fn album_removal_order(&mut self, op: &Op) -> Option<Arc<[PhotoId]>> {
        let LibrarySource::Album(shown) = self.source else { return None };
        let change = match op {
            Op::Batch { ops } => match ops.as_slice() {
                [change, Op::SetAlbumCover { .. }] | [Op::SetAlbumCover { .. }, change] => change,
                _ => return None,
            },
            change => change,
        };
        let Op::SetAlbumPhotos { id, photos } = change else { return None };
        if *id != shown {
            return None;
        }
        let current = &self.catalog.album(shown)?.photos;
        if photos.len() >= current.len() {
            return None;
        }
        // The album's own photos decide: a selected one can be outside the album. Linear, also for Select All.
        let mut leaving: HashSet<PhotoId> = self.selection.ids.iter().copied().chain(self.selection.active).collect();
        for id in photos {
            leaving.remove(id);
        }
        if !current.iter().any(|id| leaving.contains(id)) {
            return None;
        }
        Some(self.visible_shared().1)
    }

    /// The selection after a change to the album on screen: moved on in `before`
    /// ([`Session::album_removal_order`]), else back to `restore`, what the step being undone had
    /// displaced (only its photos visible now). Returns what this change displaced, for its undo step.
    pub(crate) fn follow_album_change(
        &mut self,
        before: Option<Arc<[PhotoId]>>,
        restore: Option<Box<(AlbumId, Selection)>>,
    ) -> Option<Box<(AlbumId, Selection)>> {
        let LibrarySource::Album(shown) = self.source else { return None };
        let active = self.selection.active;
        let displaced = if let Some(order) = before {
            let previous = self.selection.clone();
            self.select_survivor(&order);
            Some(Box::new((shown, previous)))
        } else {
            let (album, mut selection) = *restore?;
            if album != shown {
                return None;
            }
            let visible: HashSet<PhotoId> = self.visible().iter().copied().collect();
            retain_visible(&mut selection, &visible);
            if selection.active.is_some() {
                self.selection = selection;
            }
            None
        };
        if active != self.selection.active {
            self.active_mask = None;
            self.active_spot = None;
        }
        displaced
    }

    /// Keep the selected photos still in view. With none left, select the next one in `before`, or
    /// the previous one at the end, so culling goes on from there.
    fn select_survivor(&mut self, before: &[PhotoId]) {
        let at = before.iter().position(|id| Some(*id) == self.selection.active);
        let shown = self.visible_shared().1;
        let visible: HashSet<PhotoId> = shown.iter().copied().collect();
        retain_visible(&mut self.selection, &visible);
        if self.selection.active.is_none()
            && let Some(at) = at
        {
            let neighbour = before.iter().skip(at.saturating_add(1)).chain(before.iter().take(at).rev()).find(|id| visible.contains(id));
            // a collapsed stack can show a photo that wasn't in the old order
            self.selection = neighbour.or_else(|| shown.first()).copied().map(Selection::single).unwrap_or_default();
        }
    }
}

fn retain_visible(selection: &mut Selection, visible: &HashSet<PhotoId>) {
    selection.ids.retain(|id| visible.contains(id));
    selection.active = selection.active.filter(|id| visible.contains(id)).or_else(|| selection.ids.first().copied());
}
