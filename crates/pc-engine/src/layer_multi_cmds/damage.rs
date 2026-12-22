use super::*;
use photocraft_compose::{effects::has_effects, masks::has_feather};
use photocraft_doc::{GroupIsolation, Surface};

/// The document pixels an edit of the layers `ids` (moved, shown, hidden or restyled; contents
/// otherwise as they were) can have changed from `before` to `after`, or `None` for anywhere.
pub fn layers_damage(before: &Document, after: &Document, ids: &[LayerId]) -> Option<Rect> {
    let mut out = Rect::EMPTY;
    for d in [before, after] {
        let canvas = d.bounds();
        for id in ids {
            // A layer gone from one side (never for a move) changes who knows what.
            let b = photocraft_compose::change_bounds(d.layer(*id)?, canvas)?;
            if !b.is_empty() {
                out = if out.is_empty() { b } else { out.union(&b) };
            }
        }
    }
    Some(out)
}

/// Report [`layers_damage`] as the active document's last change, so the canvas recomposites
/// only that (grown by the effect reach around it) instead of everything.
pub(crate) fn note_damage(s: &mut Session, before: &Document, ids: &[LayerId]) {
    let Some(st) = s.active_mut() else { return };
    if before.size != st.doc.size {
        return;
    }
    st.last_damage = layers_damage(before, &st.doc, ids);
}

/// The document pixels an edit from `before` to `after` can have changed when it only painted
/// layer pixels or masks, or changed the selection: the tiles that differ, `Rect::EMPTY` when none
/// does. `None` for anywhere: any other change, and pixels that can show outside their tiles.
pub(crate) fn step_damage(before: &Document, after: &Document) -> Option<Rect> {
    let mut patched = before.clone();
    patched.selection = after.selection.clone();
    let mut out = Rect::EMPTY;
    take_pixels(&mut patched.layers, &after.layers, false, &mut out)?;
    if patched != *after {
        return None;
    }
    // The effects of a non-isolated group follow what lies beneath it.
    let reads_below =
        after.walk().iter().any(|(_, _, l)| has_effects(l) && matches!(&l.content, LayerContent::Group(g) if g.isolation == GroupIsolation::NonIsolated));
    (out.is_empty() || !reads_below).then(|| out.intersect(&after.bounds()))
}

/// Gives `layers` the pixels and mask pixels of `after`, adding the tiles that differ to `out`.
/// `None` when the layers don't pair up or the change has no bounds; `spreads`: a group around
/// them has effects or vector features.
fn take_pixels(layers: &mut [Layer], after: &[Layer], spreads: bool, out: &mut Rect) -> Option<()> {
    if layers.len() != after.len() {
        return None;
    }
    for (l, a) in layers.iter_mut().zip(after) {
        if l.id != a.id {
            return None;
        }
        let spreads = spreads || has_effects(l) || !l.vector.is_empty();
        let mask = match (&mut l.mask, &a.mask) {
            (Some(m), Some(n)) => take_tiles(&mut m.surface, &n.surface)?,
            _ => Rect::EMPTY,
        };
        // A feather blurs past the tiles, and a fill can be laid out from its mask's bounds.
        if !mask.is_empty() && (has_feather(l) || matches!(l.content, LayerContent::Fill(_))) {
            return None;
        }
        let pixels = match (&mut l.content, &a.content) {
            (LayerContent::Raster(s), LayerContent::Raster(t)) => take_tiles(s, t)?,
            (LayerContent::Group(g), LayerContent::Group(h)) => {
                take_pixels(&mut g.children, &h.children, spreads, out)?;
                Rect::EMPTY
            }
            _ => Rect::EMPTY,
        };
        let changed = mask.union(&pixels);
        if !changed.is_empty() && (spreads || l.video.is_some()) {
            return None;
        }
        *out = out.union(&changed);
    }
    Some(())
}

/// Gives `surface` the tiles of `after` and returns the bounds of those that differ (unchanged
/// tiles are shared), or `None` when the format or the default pixel differs.
fn take_tiles(surface: &mut Surface, after: &Surface) -> Option<Rect> {
    if surface.format() != after.format() || surface.default_bytes() != after.default_bytes() {
        return None;
    }
    let differing = |a: &Surface, b: &Surface| {
        a.tiles().filter(|(c, t)| b.tile(**c).is_none_or(|o| !std::sync::Arc::ptr_eq(o, t))).fold(Rect::EMPTY, |r, (c, _)| r.union(&c.rect()))
    };
    let changed = differing(surface, after).union(&differing(after, surface));
    if !changed.is_empty() {
        *surface = after.clone();
    }
    Some(changed)
}

/// Content bounds used by Align/Distribute: the layer's pixels (type and shape layers use their
/// rendered pixels), or the union of a group's children. Fill and adjustment layers have none.
pub fn layer_bounds(l: &Layer) -> Option<Rect> {
    let r = match &l.content {
        LayerContent::Group(g) => g.children.iter().filter_map(layer_bounds).fold(Rect::EMPTY, |a, b| a.union(&b)),
        _ => l.surface().map(|s| s.content_bounds()).unwrap_or(Rect::EMPTY),
    };
    (!r.is_empty()).then_some(r)
}
