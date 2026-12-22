//! The loupe's Before view: what may stand in for it until its own render arrives, and what it says
//! when it has nothing to show.

use egui::{Align2, Rect, vec2};
use lightcraft_catalog::PhotoId;

use crate::LightcraftApp;
use crate::render::Slot;
use crate::theme::Tokens;

/// Whether the preview or thumbnail may stand in for `slot` until its own render arrives. They
/// show the photo's current settings, so for the Before view only while those are its before
/// settings: an edited photo would otherwise flash its edits before the Before render replaces them.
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
