//! What the loupe's views show of a photo: their own render, what may stand in for it until it
//! arrives, or why there is nothing; and the Before side of a wipe.

use egui::{Align2, Color32, Pos2, Rect, pos2, vec2};
use lightcraft_catalog::PhotoId;

use crate::LightcraftApp;
use crate::render::{Slot, Tex};
use crate::state::BeforeAfter;
use crate::theme::Tokens;

/// What the view `slot` shows of photo `id`, and what that is: its own render, else the stand-ins it
/// may show (no blank frame between photos, and the full render replaces them in place).
pub(super) fn slot_view(app: &LightcraftApp, id: PhotoId, slot: Slot) -> Option<(&Tex, &'static str)> {
    let mine = |s: Slot| app.renderer.textures.get(&s).filter(|t| t.photo == id);
    if let Some(t) = mine(slot) {
        return Some((t, "render"));
    }
    if !stand_in_shows(app, id, slot) {
        return None;
    }
    if slot == Slot::Before {
        // (the preview and a quick thumbnail can't be traced to the settings they show)
        let thumb = app.session.catalog.photo(id).and_then(|ph| app.renderer.thumb_of_current(ph));
        return thumb.map(|t| (t, "thumb"));
    }
    let preview = mine(Slot::Preview).map(|t| (t, t.quick.map(super::quick_name).unwrap_or("preview")));
    preview.or_else(|| app.renderer.thumb(id).map(|t| (t, "thumb")))
}

/// Whether pixels of the photo's current settings may stand in for `slot` until its own render
/// arrives: for the Before view only while those are its before settings, as an edited photo would
/// otherwise flash its edits before the Before render replaces them.
pub(crate) fn stand_in_shows(app: &LightcraftApp, id: PhotoId, slot: Slot) -> bool {
    slot != Slot::Before || app.session.catalog.photo(id).is_some_and(|ph| *ph.develop == app.session.before_settings(ph))
}

/// What the middle of `area` says when `slot` has nothing to draw there: why its render failed, or
/// that it is rendering. A failed Before render shows only its error: the photo itself may open
/// fine (the After view beside it can show it), so the "can't be opened" heading is for Main.
pub(super) fn none_message(app: &LightcraftApp, p: &egui::Painter, t: &Tokens, area: Rect, id: PhotoId, slot: Slot) {
    let p = p.with_clip_rect(area);
    let centre = area.center();
    match app.renderer.failure_of(slot, id) {
        Some(e) if slot == Slot::Before => {
            p.text(centre, Align2::CENTER_CENTER, e, t.font(12.0), t.text_dim);
        }
        Some(e) => {
            let heading = li_i18n::library::t("This photo can't be opened");
            p.text(centre - vec2(0.0, 10.0), Align2::CENTER_CENTER, heading, t.semibold(14.0), t.text);
            p.text(centre + vec2(0.0, 12.0), Align2::CENTER_CENTER, e, t.font(12.0), t.text_dim);
        }
        None => {
            p.text(centre, Align2::CENTER_CENTER, li_i18n::library::t("Rendering…"), t.font(13.0), t.text_dim);
        }
    }
}

/// The part of the canvas on one side of a wipe's line, which crosses the middle of the photo where
/// it is drawn (`at`); all of it when `mode` is no wipe.
pub(super) fn wipe_side(mode: BeforeAfter, before: bool, at: Rect, canvas: Rect) -> Rect {
    let line = at.center();
    let side = match (mode, before) {
        (BeforeAfter::Split, true) => Rect::from_min_max(canvas.min, pos2(line.x, canvas.bottom())),
        (BeforeAfter::Split, false) => Rect::from_min_max(pos2(line.x, canvas.top()), canvas.max),
        (BeforeAfter::SplitTopBottom, true) => Rect::from_min_max(canvas.min, pos2(canvas.right(), line.y)),
        (BeforeAfter::SplitTopBottom, false) => Rect::from_min_max(pos2(canvas.left(), line.y), canvas.max),
        _ => canvas,
    };
    side.intersect(canvas)
}

/// The Before side of a wipe over the photo at `at`, showing what the Before view alone does: never
/// the edited After view, which stays on its side of the line. Over a hovered look, which covers both
/// sides, an empty one says nothing.
pub(super) fn wipe_before(app: &LightcraftApp, p: &egui::Painter, t: &Tokens, id: PhotoId, at: Rect, canvas: Rect, over_hover: bool) {
    let mode = app.ui.before_after;
    if let Some((tex, _)) = slot_view(app, id, Slot::Before) {
        let share = if mode == BeforeAfter::Split { vec2(0.5, 1.0) } else { vec2(1.0, 0.5) };
        p.image(tex.id(), Rect::from_min_size(at.min, at.size() * share), Rect::from_min_size(Pos2::ZERO, share), Color32::WHITE);
    } else if !over_hover {
        none_message(app, p, t, wipe_side(mode, true, at, canvas), id, Slot::Before);
    }
}
