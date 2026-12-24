//! Interactive Liquify (full-window dialog), Puppet Warp and Perspective Warp (on-canvas modes).
//!
//! All three are previews over plain data (strokes, pins, planes); committing runs the engine
//! command with that data (`filter.liquify`, `edit.puppetWarp`, `edit.perspectiveWarp`, or the
//! smart-object twins), so the result is one history step and exactly replayable. This module
//! holds the shared runtime state and the hooks the shell calls (menus, pointer, keys, overlay,
//! options bar); the modes live in `liquify_ui`, `puppet_ui` and `perspective_ui`.

use std::sync::Arc;

use egui::{Color32, ColorImage};
use photocraft_doc::{Document, LayerContent, LayerId};
use photocraft_engine::jobs::{JobEvent, JobId, JobOutcome};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::canvas::{ToolEvent, ViewXform};

/// Runtime state of the distortion modes (not serialisable: textures, solvers).
#[derive(Default)]
pub struct Distort {
    pub liquify: Option<crate::liquify_ui::LiquifyDialog>,
    pub puppet: Option<crate::puppet_ui::PuppetSession>,
    pub perspective: Option<crate::perspective_ui::PerspSession>,
    /// local-image: Edit › Transform › Cage (cage_ui).
    pub cage: Option<crate::cage_ui::CageSession>,
    /// Filter Gallery dialog (gallery_ui).
    pub gallery: Option<crate::gallery_ui::GalleryDialog>,
    /// The document the open on-canvas sessions belong to, noted by [`drop_foreign`] on the first
    /// frame they are open.
    owner: Option<photocraft_doc::DocId>,
    /// Committed modes whose edit runs as a background job ([`keep_committed`]).
    committing: Vec<Committing>,
}

/// A committed mode, kept until its job ends: a failed or cancelled job gives it back.
struct Committing {
    job: JobId,
    layer: LayerId,
    give_back: Box<dyn FnOnce(&mut Distort)>,
}

impl Distort {
    pub fn active(&self) -> bool {
        self.liquify.is_some() || self.puppet.is_some() || self.perspective.is_some() || self.cage.is_some()
    }

    /// An on-canvas session (Puppet Warp, Perspective Warp, Cage) is open. The Liquify and Filter
    /// Gallery dialogs report a changed document themselves.
    fn on_canvas(&self) -> bool {
        self.puppet.is_some() || self.perspective.is_some() || self.cage.is_some()
    }

    /// Short description for `ui.inspect`.
    pub fn describe(&self) -> Value {
        json!({
            "liquify": self.liquify.as_ref().map(|d| d.describe()),
            "puppet": self.puppet.as_ref().map(|p| p.describe()),
            "perspective": self.perspective.as_ref().map(|p| p.describe()),
            "cage": self.cage.as_ref().map(|c| c.describe()),
            "gallery": self.gallery.as_ref().map(|g| g.describe()),
        })
    }
}

/// The active layer's pixels (a pixel layer, or a smart object's rendering) and its id.
pub(crate) fn active_pixels(app: &PhotocraftApp) -> Result<(LayerId, Surface, bool), String> {
    let st = app.session.active().ok_or("no document")?;
    let id = st.active_layer.ok_or("no active layer")?;
    let l = st.doc.layer(id).ok_or("no layer")?;
    match &l.content {
        LayerContent::Raster(s) => Ok((id, s.clone(), false)),
        LayerContent::Smart(sm) => sm.cache.clone().map(|c| (id, c, true)).ok_or_else(|| "the smart object has no pixels".to_string()),
        other => Err(format!("needs a pixel layer or smart object (active layer is a {} layer)", other.kind_name())),
    }
}

/// [`active_pixels`] for a view to draw: with encoded colours.
pub(crate) fn preview_pixels(app: &PhotocraftApp) -> Result<(LayerId, Surface, bool), String> {
    let (id, surface, smart) = active_pixels(app)?;
    let doc = &app.session.active().ok_or("no document")?.doc;
    Ok((id, photocraft_engine::linear_light::encoded_surface(doc, &surface).into_owned(), smart))
}

/// The document with layer `id` hidden (what shows behind a live preview of that layer).
pub(crate) fn without_layer(doc: &Document, id: LayerId) -> Arc<Document> {
    let mut d = doc.clone();
    if let Some(l) = d.layer_mut(id) {
        l.visible = false;
    }
    Arc::new(d)
}

/// A texture image of `surf` over `r`, downsampled so the longer side is at most `max_side`.
pub(crate) fn surface_image(surf: &Surface, r: Rect, max_side: usize) -> ColorImage {
    let (w, h) = (r.width().max(1) as usize, r.height().max(1) as usize);
    let k = w.max(h).div_ceil(max_side).max(1);
    let (tw, th) = (w.div_ceil(k), h.div_ceil(k));
    let mut px = vec![Color32::TRANSPARENT; tw * th];
    let mut row = vec![[0u8; 4]; w];
    for ty in 0..th {
        let y = r.y0 + (ty * k) as i32;
        surf.read_rgba8_into(Rect::new(r.x0, y, r.x1, y + 1), &mut row);
        for tx in 0..tw {
            let p = row[(tx * k).min(w - 1)];
            let a = if surf.format().alpha { p[3] } else { 255 };
            px[ty * tw + tx] = Color32::from_rgba_unmultiplied(p[0], p[1], p[2], a);
        }
    }
    ColorImage::new([tw, th], px)
}

/// The document shown on the canvas while Puppet or Perspective Warp previews a layer.
pub fn display_doc(app: &PhotocraftApp, idx: usize) -> Option<(Arc<Document>, u64)> {
    if app.session.active_index() != Some(idx) {
        return None;
    }
    if let Some(p) = &app.distort.puppet {
        return Some((p.preview_doc.clone(), (1 << 42) + p.key));
    }
    if let Some(p) = &app.distort.perspective {
        return Some((p.preview_doc.clone(), (1 << 42) + p.key));
    }
    // local-image: while a closed cage deforms, the layer shows through the preview mesh.
    if let Some(c) = app.distort.cage.as_ref().filter(|c| c.closed) {
        return Some((c.preview_doc.clone(), (1 << 42) + c.key));
    }
    None
}

/// Menu / control routing. `Some` when this module handles the invocation.
pub fn menu(app: &mut PhotocraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let empty = params.as_object().is_none_or(|o| o.is_empty());
    let ui = params.get("ui");
    match id {
        "filter.filterGallery" if empty => Some(crate::gallery_ui::open(app).map(|_| json!({"gallery": app.distort.describe()["gallery"]}))),
        "filter.filterGallery" if ui.is_some() && app.distort.gallery.is_some() => Some(crate::gallery_ui::control(app, ui.unwrap_or(&Value::Null))),
        "filter.liquify" if empty => Some(crate::liquify_ui::open(app, ctx).map(|_| json!({"liquify": app.distort.describe()["liquify"]}))),
        "filter.liquify" if ui.is_some() && app.distort.liquify.is_some() => Some(crate::liquify_ui::control(app, ui.unwrap_or(&Value::Null))),
        "edit.puppetWarp" | "layer.smartObjects.puppetWarp" if empty => {
            Some(crate::puppet_ui::begin(app, ctx, id).map(|_| json!({"puppet": app.distort.describe()["puppet"]})))
        }
        "edit.puppetWarp" | "layer.smartObjects.puppetWarp" if ui.is_some() && app.distort.puppet.is_some() => {
            Some(crate::puppet_ui::control(app, ui.unwrap_or(&Value::Null)))
        }
        "edit.perspectiveWarp" | "layer.smartObjects.perspectiveWarp" if empty => {
            Some(crate::perspective_ui::begin(app, ctx, id).map(|_| json!({"perspective": app.distort.describe()["perspective"]})))
        }
        "edit.perspectiveWarp" | "layer.smartObjects.perspectiveWarp" if ui.is_some() && app.distort.perspective.is_some() => {
            Some(crate::perspective_ui::control(app, ui.unwrap_or(&Value::Null)))
        }
        "edit.transform.cage" if empty => Some(crate::cage_ui::begin(app).map(|_| json!({"cage": app.distort.describe()["cage"]}))),
        "edit.transform.cage" if ui.is_some() && app.distort.cage.is_some() => Some(crate::cage_ui::control(app, ctx, ui.unwrap_or(&Value::Null))),
        _ => None,
    }
}

/// Pointer events (document coordinates) while a mode is active. True when consumed.
pub fn pointer(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers) -> bool {
    if app.distort.liquify.is_some() {
        crate::liquify_ui::pointer(app, ev, mods);
        return true;
    }
    if app.distort.puppet.is_some() {
        crate::puppet_ui::pointer(app, ev, mods);
        return true;
    }
    if app.distort.perspective.is_some() {
        crate::perspective_ui::pointer(app, ev, mods);
        return true;
    }
    if app.distort.cage.is_some() {
        crate::cage_ui::pointer(app, ev);
        return true;
    }
    false
}

/// Keyboard: ↩ commits, Esc cancels (and Liquify's own shortcuts). True when the key handling
/// of the rest of the app should be skipped.
pub fn keys(app: &mut PhotocraftApp, ctx: &egui::Context) -> bool {
    use egui::{Key, Modifiers};
    let enter = |ctx: &egui::Context| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
    let esc = |ctx: &egui::Context| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    if app.distort.gallery.is_some() {
        if enter(ctx) {
            if let Err(error) = crate::gallery_ui::commit(app) {
                crate::notices::error(app, error);
            }
        } else if esc(ctx) {
            app.distort.gallery = None;
        }
        return true;
    }
    if app.distort.liquify.is_some() {
        if enter(ctx) {
            if let Err(error) = crate::liquify_ui::commit(app) {
                crate::notices::error(app, error);
            }
        } else if esc(ctx) {
            crate::liquify_ui::cancel(app);
        } else {
            crate::liquify_ui::keys(app, ctx);
        }
        return true;
    }
    if app.distort.puppet.is_some() {
        if enter(ctx) {
            if let Err(error) = crate::puppet_ui::commit(app) {
                crate::notices::error(app, error);
            }
        } else if esc(ctx) {
            app.distort.puppet = None;
        }
        return true;
    }
    if app.distort.perspective.is_some() {
        if enter(ctx) {
            if let Err(error) = crate::perspective_ui::commit(app) {
                crate::notices::error(app, error);
            }
        } else if esc(ctx) {
            app.distort.perspective = None;
        }
        return true;
    }
    if app.distort.cage.is_some() {
        crate::cage_ui::keys(app, ctx);
        return true;
    }
    false
}

/// Canvas overlay for the on-canvas modes.
pub fn draw_overlay(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform) {
    if let Some(p) = &app.distort.puppet {
        crate::puppet_ui::draw(p, painter, xf);
    }
    if let Some(p) = &app.distort.perspective {
        crate::perspective_ui::draw(p, painter, xf);
    }
    if let Some(c) = &app.distort.cage {
        crate::cage_ui::draw(c, painter, xf);
    }
}

/// Options bar for the on-canvas modes. True when drawn.
pub fn options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) -> bool {
    if app.distort.puppet.is_some() {
        crate::puppet_ui::options_bar(app, ui);
        return true;
    }
    if app.distort.perspective.is_some() {
        crate::perspective_ui::options_bar(app, ui);
        return true;
    }
    if app.distort.cage.is_some() {
        crate::cage_ui::options_bar(app, ui);
        return true;
    }
    false
}

/// Drops the open on-canvas sessions once the active document is not the one they were started on
/// (closed, or another one opened or switched to). Without this, Puppet Warp's preview of the old
/// document replaced the new document's canvas.
pub fn drop_foreign(app: &mut PhotocraftApp) {
    let current = app.session.active().map(|s| s.doc.id);
    if !app.distort.on_canvas() {
        app.distort.owner = None;
    } else if app.distort.owner.is_none() {
        app.distort.owner = current;
    } else if app.distort.owner != current {
        app.distort.puppet = None;
        app.distort.perspective = None;
        app.distort.cage = None;
        app.distort.owner = None;
    }
}

/// Keeps a committed mode while its command (`started` is the command's result) runs as a
/// background job; `give_back` opens the mode again as it was.
pub(crate) fn keep_committed(app: &mut PhotocraftApp, started: &Value, layer: LayerId, give_back: impl FnOnce(&mut Distort) + 'static) {
    if started["pending"].as_bool() == Some(true)
        && let Some(job) = started["job"].as_u64().map(JobId)
    {
        app.distort.committing.push(Committing { job, layer, give_back: Box::new(give_back) });
    }
}

/// A job ended (see [`crate::jobs_ui`]): when it was a commit that failed or was cancelled, the
/// mode comes back as it was, as after an inline error, so the user can fix the cause and retry.
/// Only when no mode is open, the document is still the active one and the layer still exists.
pub(crate) fn on_job_event(app: &mut PhotocraftApp, e: &JobEvent) {
    let Some(i) = app.distort.committing.iter().position(|c| c.job == e.id) else { return };
    let committed = app.distort.committing.remove(i);
    if matches!(e.outcome, JobOutcome::Done(_)) || app.distort.active() {
        return;
    }
    if app.session.active().is_some_and(|st| Some(st.doc.id) == e.document && st.doc.layer(committed.layer).is_some()) {
        (committed.give_back)(&mut app.distort);
    }
}

/// Full-window dialogs (Liquify, Filter Gallery).
pub fn show(app: &mut PhotocraftApp, ctx: &egui::Context) {
    drop_foreign(app);
    if app.distort.gallery.is_some() {
        crate::gallery_ui::show(app, ctx);
    }
    if app.distort.liquify.is_some() {
        crate::liquify_ui::show(app, ctx);
    }
}

/// Screen distance (document px) that counts as "on" a handle at the current zoom.
pub(crate) fn tolerance(app: &PhotocraftApp) -> f64 {
    let z = app.session.active_index().and_then(|i| app.ui.views.get(i)).map_or(1.0, |v| v.zoom.max(0.01));
    8.0 / f64::from(z)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A painted layer with `command`'s mode open and an edit ready to commit.
    fn edited(ctx: &egui::Context, command: &str) -> PhotocraftApp {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.execute("file.new", json!({"width": 100, "height": 80, "depth": 8})).unwrap();
        app.session.execute("layer.new.layer", json!({})).unwrap();
        app.session
            .edit("paint", |doc, active| {
                doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(20, 20, 80, 60), &[1.0, 0.0, 0.0, 1.0]);
                Ok(())
            })
            .unwrap();
        app.sync_views();
        app.background_jobs = true;
        menu(&mut app, ctx, command, &json!({})).unwrap().unwrap();
        let mut ui = |v: Value| menu(&mut app, ctx, command, &json!({ "ui": v })).unwrap().unwrap();
        match command {
            "edit.perspectiveWarp" => {
                let src = [[20, 20], [80, 20], [80, 60], [20, 60]];
                ui(json!({"mode": "warp", "planes": [{"src": src, "dst": [[30, 20], [70, 20], [80, 60], [20, 60]]}]}));
            }
            "edit.transform.cage" => {
                for p in [[30, 30], [60, 30], [60, 50], [30, 50]] {
                    ui(json!({"point": p}));
                }
                ui(json!({"close": true, "move": {"index": 1, "to": [70, 25]}}));
            }
            // Liquify pushes from the first point to the last; Puppet Warp pins the first and
            // drags the pin at the second.
            _ => {
                for ev in [
                    ToolEvent::Down { x: 30.0, y: 40.0, pressure: 1.0 },
                    ToolEvent::Up { x: 30.0, y: 40.0 },
                    ToolEvent::Down { x: 60.0, y: 40.0, pressure: 1.0 },
                    ToolEvent::Move { x: 60.0, y: 35.0, pressure: 1.0 },
                    ToolEvent::Up { x: 60.0, y: 30.0 },
                ] {
                    assert!(pointer(&mut app, ev, egui::Modifiers::NONE));
                }
            }
        }
        app
    }

    #[test]
    fn a_cancelled_commit_brings_the_mode_back_ready_to_retry() {
        let ctx = egui::Context::default();
        for command in ["filter.liquify", "edit.puppetWarp", "edit.perspectiveWarp", "edit.transform.cage"] {
            let mut app = edited(&ctx, command);
            let mode = app.distort.describe();
            let doc = app.session.active().unwrap().doc.clone();
            let steps = app.session.active().unwrap().history.past_len();
            let commit = |app: &mut PhotocraftApp| {
                menu(app, &ctx, command, &json!({"ui": {"commit": true}})).unwrap().unwrap();
                assert!(!app.distort.active(), "{command}: the mode closes while the job runs");
                app.session.active_job().unwrap().id
            };

            // Cancelled before its result is polled, so it never lands whatever the worker has done.
            let job = commit(&mut app);
            assert!(app.session.cancel_job(job), "{command}");
            app.session.join_cancelled_jobs();
            crate::jobs_ui::tick(&mut app, &ctx);
            assert_eq!(app.distort.describe(), mode, "{command}: the mode comes back as it was");
            assert!(Arc::ptr_eq(&app.session.active().unwrap().doc, &doc), "{command}: nothing applied");

            let job = commit(&mut app);
            app.session.wait_job(job).unwrap();
            crate::jobs_ui::tick(&mut app, &ctx);
            assert!(!app.distort.active() && app.distort.committing.is_empty(), "{command}: an applied commit stays closed");
            assert_eq!(app.session.active().unwrap().history.past_len(), steps + 1, "{command}");
        }
    }
}
