//! The loupe's top-left labels: the info overlay (file name, date and size, or exposure) and the
//! filter pill, which the overlay starts below.

use egui::{Color32, Rect, Sense, Stroke, pos2, vec2};
use serde_json::json;

use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::register;

/// The info overlay at the canvas' top left (`view.infoOverlay`): file name with the capture date
/// and size, or with the camera and exposure.
pub(super) fn info_overlay(app: &LightcraftApp, p: &egui::Painter, canvas: Rect, photo: &lightcraft_catalog::Photo) {
    use crate::state::InfoOverlay;
    let lines: Vec<String> = match app.ui.info_overlay {
        InfoOverlay::Off => return,
        InfoOverlay::Basic => {
            let date = photo.captured.as_deref().unwrap_or(&photo.imported);
            vec![photo.file_name.clone(), format!("{} · {} × {}", pretty_date(date), photo.width, photo.height)]
        }
        InfoOverlay::Exposure => {
            let m = &photo.meta;
            let mut exp = Vec::new();
            if !m.shutter.is_empty() {
                exp.push(format!("{} s", m.shutter));
            }
            if let Some(a) = m.aperture {
                exp.push(format!("f/{a:.1}"));
            }
            if let Some(i) = m.iso {
                exp.push(format!("ISO {i}"));
            }
            if let Some(f) = m.focal_mm {
                exp.push(format!("{f:.0} mm"));
            }
            let camera = [m.camera.as_str(), m.lens.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
            let mut v = vec![photo.file_name.clone()];
            v.push(if exp.is_empty() { li_i18n::library::t("No exposure information").into() } else { exp.join("  ") });
            if !camera.is_empty() {
                v.push(camera);
            }
            v
        }
    };
    let t = Tokens::get(p.ctx());
    let top = canvas.top() + info_overlay_top(app);
    let mut y = top;
    for (i, l) in lines.iter().enumerate() {
        let font = if i == 0 { t.semibold(15.0) } else { t.font(12.5) };
        let g = p.layout_no_wrap(l.clone(), font, Color32::WHITE);
        let at = pos2(canvas.left() + 14.0, y);
        // a soft shadow keeps the text readable on bright photos
        p.galley(at + vec2(1.0, 1.0), g.clone(), Color32::from_black_alpha(200));
        p.galley(at, g.clone(), Color32::WHITE);
        y += g.size().y + 3.0;
    }
    register(p.ctx(), "canvas:infoOverlay", Rect::from_min_max(pos2(canvas.left(), top), pos2(canvas.left() + 320.0, y)));
}

/// `2026-09-30T12:00:00` → `2026-09-30 12:00`.
fn pretty_date(iso: &str) -> String {
    let d = iso.replacen('T', " ", 1);
    d.get(..16).map(str::to_string).unwrap_or(d)
}

/// The filter pill's distance from the canvas' top, and its height.
const FILTER_PILL_INSET: f32 = 3.0;
const FILTER_PILL_HEIGHT: f32 = 20.0;
/// Where the info overlay's text starts below the canvas' top, and its gap below the filter pill.
const INFO_OVERLAY_TOP: f32 = 12.0;
const INFO_OVERLAY_BELOW_PILL: f32 = 6.0;

/// Where the info overlay starts below the canvas' top: below the filter pill when a filter is
/// active in the loupe (upstream #3837: the pill covered the file name), else [`INFO_OVERLAY_TOP`].
fn info_overlay_top(app: &LightcraftApp) -> f32 {
    if !app.ui.fullscreen && !crate::panels::people_workspace::filter_chips(app).is_empty() {
        FILTER_PILL_INSET + FILTER_PILL_HEIGHT + INFO_OVERLAY_BELOW_PILL
    } else {
        INFO_OVERLAY_TOP
    }
}

/// A small pill at the loupe's top left naming the active filters: the filmstrip and Next / Previous
/// follow them, so a filter must never be invisible here. A click clears them all. It sits in the
/// canvas margin, so the photo does not move.
pub(super) fn filter_pill(app: &mut LightcraftApp, ui: &mut egui::Ui, canvas: Rect) {
    let chips = crate::panels::people_workspace::filter_chips(app);
    if chips.is_empty() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let p = ui.painter_at(canvas);
    let label = chips.iter().map(|c| c.label.as_str()).collect::<Vec<_>>().join("  ·  ");
    let g = p.layout_no_wrap(li_i18n::tr_format!("Filtered: {label}", label = label), t.font(12.0), Color32::from_gray(225));
    let w = (g.size().x + 40.0).min((canvas.width() - 24.0).max(60.0));
    let r = Rect::from_min_size(canvas.min + vec2(12.0, FILTER_PILL_INSET), vec2(w, FILTER_PILL_HEIGHT));
    let resp = ui.interact(r, egui::Id::new("loupe-filter-pill"), Sense::click());
    register(ui.ctx(), "loupe:filters", r);
    p.rect_filled(r, 10.0, Color32::from_black_alpha(if resp.hovered() { 225 } else { 185 }));
    let text_clip = Rect::from_min_max(r.min, pos2(r.right() - 24.0, r.max.y));
    p.with_clip_rect(text_clip).galley(pos2(r.left() + 10.0, r.center().y - g.size().y / 2.0), g, Color32::from_gray(225));
    let (c, m) = (pos2(r.right() - 13.0, r.center().y), 3.0);
    let cross = Stroke::new(1.3, if resp.hovered() { Color32::WHITE } else { Color32::from_gray(190) });
    p.line_segment([c - vec2(m, m), c + vec2(m, m)], cross);
    p.line_segment([c - vec2(m, -m), c + vec2(m, -m)], cross);
    if resp.on_hover_text(li_i18n::library::t("Click to clear these filters")).clicked() {
        let _ = app.run("library.clearFilter", json!({}));
    }
}
