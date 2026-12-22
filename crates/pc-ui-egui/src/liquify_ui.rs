//! Filter › Liquify…: a full-window dialog like Photoshop's (tool strip on the left, properties on
//! the right, preview in the middle, OK / Cancel).
//!
//! The preview is a CPU proxy: the layer box-downsampled once to at most 1600 px
//! (`ProxyImage`), re-rendered through the displacement field only where a dab changed it
//! (bilinear field and source), converted to monitor values as the canvas is, and uploaded with a
//! partial texture update. A dab plus its update costs well under a millisecond on a 24 MP layer
//! before the monitor conversion, which `bench_liquify` does not measure. Strokes are recorded
//! exactly as the engine replays them (`stroke_begin` + `stroke_segment` per point), so OK runs
//! `filter.liquify` with the same strokes and gets the same field.

use egui::{Align2, Color32, FontId, Pos2, Rect as ERect, Sense, Stroke, TextureHandle, pos2, vec2};
use photocraft_algo::liquify::{LiquifyField, LiquifyStroke, LiquifyTool, ProxyImage, auto_cell};
use photocraft_doc::LayerId;
use photocraft_engine::display_color::CanvasDisplay;
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::canvas::ToolEvent;
use crate::theme::Tokens;
use crate::widgets;

/// Longest side of the preview proxy (px).
const PROXY_SIDE: usize = 1600;
const LEFT_W: f32 = 48.0;
const RIGHT_W: f32 = 292.0;
const REDO_STACK_LIMIT: usize = 100;

/// Options shown in the properties panel (and settable over the control channel).
#[derive(Clone, Debug)]
pub struct LiquifyOpts {
    pub tool: LiquifyTool,
    pub size: f32,
    pub density: f32,
    pub pressure: f32,
    pub rate: f32,
    pub show_mesh: bool,
    /// 0 small, 1 medium, 2 large.
    pub mesh_size: usize,
    pub show_mask: bool,
    pub show_backdrop: bool,
    pub backdrop_opacity: f32,
    pub reconstruct_amount: f32,
}

impl Default for LiquifyOpts {
    fn default() -> Self {
        LiquifyOpts {
            tool: LiquifyTool::ForwardWarp,
            size: 100.0,
            density: 50.0,
            pressure: 100.0,
            rate: 80.0,
            show_mesh: false,
            mesh_size: 1,
            show_mask: true,
            show_backdrop: false,
            backdrop_opacity: 50.0,
            reconstruct_amount: 100.0,
        }
    }
}

/// The `prefs.dialogs` key under which the brush settings are remembered between uses and
/// launches (#418).
const REMEMBERED: &str = "filter.liquify";

impl LiquifyOpts {
    /// Applies the settings named in `v` (the control channel's and the remembered keys),
    /// clamped to their ranges; the others are left as they are. A bad `tool` is an error, after
    /// everything else has been applied.
    pub fn apply(&mut self, v: &Value) -> Result<(), String> {
        let num = |k: &str| v.get(k).and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n as f32);
        let flag = |k: &str| v.get(k).and_then(Value::as_bool);
        if let Some(n) = num("size") {
            self.size = n.clamp(1.0, 15000.0);
        }
        for (k, slot) in
            [("density", &mut self.density), ("pressure", &mut self.pressure), ("rate", &mut self.rate), ("backdropOpacity", &mut self.backdrop_opacity)]
        {
            if let Some(n) = num(k) {
                *slot = n.clamp(0.0, 100.0);
            }
        }
        for (k, slot) in [("showMesh", &mut self.show_mesh), ("showMask", &mut self.show_mask), ("showBackdrop", &mut self.show_backdrop)] {
            if let Some(b) = flag(k) {
                *slot = b;
            }
        }
        if let Some(m) = v.get("meshSize").and_then(Value::as_str) {
            self.mesh_size = match m {
                "small" => 0,
                "large" => 2,
                _ => 1,
            };
        }
        if let Some(t) = v.get("tool") {
            self.tool = serde_json::from_value(t.clone()).map_err(|e| format!("bad tool: {e}"))?;
        }
        Ok(())
    }

    /// The settings as [`LiquifyOpts::apply`] reads them.
    pub fn to_json(&self) -> Value {
        let mesh = ["small", "medium", "large"].get(self.mesh_size).copied().unwrap_or("medium");
        json!({
            "tool": self.tool,
            "size": self.size,
            "density": self.density,
            "pressure": self.pressure,
            "rate": self.rate,
            "showMesh": self.show_mesh,
            "meshSize": mesh,
            "showMask": self.show_mask,
            "showBackdrop": self.show_backdrop,
            "backdropOpacity": self.backdrop_opacity,
        })
    }
}

pub struct LiquifyDialog {
    target: crate::command_feedback::SelectionTarget,
    pub layer: LayerId,
    layer_name: String,
    canvas: Rect,
    cell: f64,
    pub field: LiquifyField,
    pub strokes: Vec<LiquifyStroke>,
    redo: Vec<LiquifyStroke>,
    /// The stroke being drawn and its last point.
    cur: Option<(LiquifyStroke, [f64; 3])>,
    /// The lasso polygon being drawn (document px) and whether it thaws (Alt held at pointer-down).
    lasso: Option<(bool, Vec<[f64; 2]>)>,
    proxy: ProxyImage,
    /// How the canvas shows the document; `None` when its profile can't be converted, and the
    /// values then show as they are.
    display: Option<std::sync::Arc<CanvasDisplay>>,
    /// The proxy as shown (premultiplied monitor values).
    out: Vec<[u8; 4]>,
    tex: Option<TextureHandle>,
    /// Proxy pixels to re-render and upload (x0, y0, x1, y1).
    dirty: Option<[usize; 4]>,
    backdrop: Option<TextureHandle>,
    mask_tex: Option<TextureHandle>,
    mask_dirty: bool,
    pub opts: LiquifyOpts,
    /// Screen px per document px (0 = fit on next frame) and the view centre (document px).
    zoom: f32,
    center: [f64; 2],
    hover: Option<[f64; 2]>,
    last_dab: f64,
    /// Last dab + proxy update time (ms), shown in the footer.
    pub dab_ms: f64,
    /// What OK applies Liquify through, which the preview mixes the same way (#9541).
    selection: Option<PreviewSelection>,
}

/// The selection a Liquify preview is shown through, as the engine applies it on OK
/// (`distort_cmds::mix_by_selection`): the result over the original by its coverage. On a smart
/// object with a filter mask it is that mask, which the engine shows every filter through.
struct PreviewSelection {
    /// Coverage at each proxy pixel (row-major, the proxy's size).
    proxy: Vec<f32>,
    /// What shows where the mask hides the result, when that isn't the dialog's source: a filter
    /// mask shows the smart object's placed pixels, without any filter. The proxy's size.
    base: Option<ProxyImage>,
}

impl PreviewSelection {
    /// `mask` sampled at `proxy`'s pixel centres; `None` when it selects every one.
    fn new(mask: &photocraft_doc::LayerMask, proxy: &ProxyImage, base: Option<&photocraft_raster::Surface>) -> Option<Self> {
        let (bx, by, s) = (f64::from(proxy.bounds.x0), f64::from(proxy.bounds.y0), proxy.scale);
        let mut cov = Vec::with_capacity(proxy.w * proxy.h);
        for y in 0..proxy.h {
            let dy = (by + (y as f64 + 0.5) * s).floor() as i32;
            for x in 0..proxy.w {
                let dx = (bx + (x as f64 + 0.5) * s).floor() as i32;
                cov.push(mask.value(dx, dy).clamp(0.0, 1.0));
            }
        }
        if cov.iter().all(|c| *c >= 1.0) {
            return None;
        }
        Some(PreviewSelection { proxy: cov, base: base.map(|b| ProxyImage::new(b, proxy.bounds, PROXY_SIDE)) })
    }
}

/// `new` over `old` (both premultiplied) by coverage `c`.
fn mix(new: [f32; 4], old: [f32; 4], c: f32) -> [f32; 4] {
    std::array::from_fn(|k| old[k] + (new[k] - old[k]) * c)
}

/// Premultiplied document samples as premultiplied monitor bytes.
fn encode_preview(display: Option<&CanvasDisplay>, samples: &[[f32; 4]], out: &mut [[u8; 4]]) {
    if let Some(display) = display {
        display.premultiplied_rgba8(samples, out);
    } else {
        for (rgba, pixel) in samples.iter().zip(out) {
            *pixel = rgba.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
        }
    }
}

fn union(a: Option<[usize; 4]>, b: [usize; 4]) -> Option<[usize; 4]> {
    if b[0] >= b[2] || b[1] >= b[3] {
        return a;
    }
    Some(match a {
        Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
        None => b,
    })
}

impl LiquifyDialog {
    pub fn describe(&self) -> Value {
        json!({
            "layer": self.layer.0,
            "tool": self.opts.tool,
            "size": self.opts.size,
            "strokes": self.strokes.len() + usize::from(self.cur.is_some()),
            "redo": self.redo.len(),
            "meshSize": self.cell,
            "maxDisplacement": self.field.max_displacement(),
            "proxy": [self.proxy.w, self.proxy.h],
            "dabMs": self.dab_ms,
        })
    }

    fn template(&self) -> LiquifyStroke {
        let o = &self.opts;
        LiquifyStroke {
            tool: o.tool,
            size: f64::from(o.size),
            density: f64::from(o.density),
            pressure: f64::from(o.pressure),
            rate: f64::from(o.rate),
            points: Vec::new(),
            amount: None,
        }
    }

    fn mark(&mut self, doc_rect: Rect, mask: bool) {
        if doc_rect.is_empty() {
            return;
        }
        self.dirty = union(self.dirty, self.proxy.proxy_rect(doc_rect));
        self.mask_dirty |= mask;
    }

    fn begin(&mut self, p: [f64; 3], now: f64) {
        // A stroke still open has already changed the field; record it so undo can replay it.
        self.end();
        self.redo.clear();
        let mut s = self.template();
        s.points.push(p.to_vec());
        let t0 = crate::gpu_canvas::now_ms();
        let d = self.field.stroke_begin(&s, p);
        self.mark(d, matches!(s.tool, LiquifyTool::Freeze | LiquifyTool::Thaw));
        self.render_dirty();
        self.dab_ms = crate::gpu_canvas::now_ms() - t0;
        self.cur = Some((s, p));
        self.last_dab = now;
    }

    fn extend(&mut self, p: [f64; 3], now: f64) {
        let Some((mut s, last)) = self.cur.take() else { return };
        let t0 = crate::gpu_canvas::now_ms();
        let d = self.field.stroke_segment(&s, last, p);
        s.points.push(p.to_vec());
        self.mark(d, matches!(s.tool, LiquifyTool::Freeze | LiquifyTool::Thaw));
        self.render_dirty();
        self.dab_ms = crate::gpu_canvas::now_ms() - t0;
        self.cur = Some((s, p));
        self.last_dab = now;
    }

    fn end(&mut self) {
        if let Some((s, _)) = self.cur.take() {
            self.strokes.push(s);
        }
    }

    /// Closes the lasso polygon into the freeze mask, recorded like any stroke (so undo, replay
    /// and OK all treat it the same as Freeze/Thaw brush work).
    fn close_lasso(&mut self, subtract: bool, mut pts: Vec<[f64; 2]>) {
        if pts.len() < 3 {
            return;
        }
        if let (Some(&first), Some(&last)) = (pts.first(), pts.last())
            && ((first[0] - last[0]).abs() > 0.5 || (first[1] - last[1]).abs() > 0.5)
        {
            pts.push(first);
        }
        self.redo.clear();
        let mut s = self.template();
        s.tool = LiquifyTool::LassoMask;
        s.amount = Some(if subtract { 0.0 } else { 1.0 });
        s.points = pts.into_iter().map(|p| p.to_vec()).collect();
        let d = self.field.apply_stroke(&s);
        self.strokes.push(s);
        self.mark(d, true);
        self.render_dirty();
    }

    /// Applies a whole-field operation (Reconstruct…, mask buttons) as a stroke.
    fn global(&mut self, tool: LiquifyTool, amount: Option<f64>) {
        self.end();
        self.redo.clear();
        let mut s = LiquifyStroke::new(tool, 1.0);
        s.amount = amount;
        let d = self.field.apply_stroke(&s);
        self.strokes.push(s);
        self.mark(d, true);
        self.render_dirty();
    }

    fn rebuild(&mut self) {
        self.field = LiquifyField::from_strokes(self.canvas, self.cell, &self.strokes);
        self.dirty = Some([0, 0, self.proxy.w, self.proxy.h]);
        self.mask_dirty = true;
        self.render_dirty();
    }

    fn undo(&mut self) {
        self.end();
        if let Some(stroke) = self.strokes.pop() {
            if self.redo.len() == REDO_STACK_LIMIT {
                self.redo.remove(0);
            }
            self.redo.push(stroke);
            self.rebuild();
        }
    }

    fn redo(&mut self) {
        self.end();
        if let Some(stroke) = self.redo.pop() {
            let d = self.field.apply_stroke(&stroke);
            self.strokes.push(stroke);
            self.mark(d, true);
            self.render_dirty();
        }
    }

    fn restore_all(&mut self) {
        self.cur = None;
        self.lasso = None;
        self.strokes.clear();
        self.redo.clear();
        self.rebuild();
    }

    /// Re-renders the dirty proxy pixels into `out` (the texture upload happens in `show`).
    fn render_dirty(&mut self) {
        if let Some(r) = self.dirty {
            self.render_proxy(r);
        }
    }

    /// Renders proxy pixels `r` through the field, then through the selection, as monitor values.
    fn render_proxy(&mut self, r: [usize; 4]) {
        let display = self.display.as_deref();
        let selection = self.selection.as_ref().map(|sel| (&sel.proxy, &sel.base.as_ref().unwrap_or(&self.proxy).px));
        self.proxy.render_mapped(&self.field, r, &mut self.out, |start, samples, out| {
            if let Some((coverage, old)) = selection {
                for ((new, c), old) in samples.iter_mut().zip(coverage.iter().skip(start)).zip(old.iter().skip(start)) {
                    if *c < 1.0 {
                        *new = mix(*new, *old, *c);
                    }
                }
            }
            encode_preview(display, samples, out);
        });
    }

    fn upload(&mut self, ctx: &egui::Context) {
        let (w, h) = (self.proxy.w, self.proxy.h);
        match (&mut self.tex, self.dirty.take()) {
            (None, _) => {
                self.render_proxy([0, 0, w, h]);
                let img = egui::ColorImage::new([w, h], self.out.iter().map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])).collect());
                self.tex = Some(ctx.load_texture("liquify-proxy", img, egui::TextureOptions::LINEAR));
            }
            (Some(tex), Some(r)) => {
                let (x0, y0, x1, y1) = (r[0].min(w), r[1].min(h), r[2].min(w), r[3].min(h));
                if x1 > x0 && y1 > y0 {
                    let mut px = Vec::with_capacity((x1 - x0) * (y1 - y0));
                    for y in y0..y1 {
                        px.extend(self.out[y * w + x0..y * w + x1].iter().map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])));
                    }
                    tex.set_partial([x0, y0], egui::ColorImage::new([x1 - x0, y1 - y0], px), egui::TextureOptions::LINEAR);
                }
            }
            _ => {}
        }
        if self.mask_dirty || self.mask_tex.is_none() {
            self.mask_dirty = false;
            let f = &self.field;
            let img = egui::ColorImage::new(
                [f.w, f.h],
                f.freeze.iter().map(|v| Color32::from_rgba_unmultiplied(230, 40, 40, (v.clamp(0.0, 1.0) * 140.0) as u8)).collect(),
            );
            match &mut self.mask_tex {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.mask_tex = Some(ctx.load_texture("liquify-mask", img, egui::TextureOptions::LINEAR)),
            }
        }
    }
}

/// Opens the dialog on the active layer.
pub fn open(app: &mut PhotocraftApp, ctx: &egui::Context) -> Result<(), String> {
    let (layer, mut surf, _) = crate::distort_ui::active_pixels(app)?;
    let st = app.session.active().ok_or("no document")?;
    let canvas = st.doc.bounds();
    let display = app.session.color.canvas_display(&st.doc).ok();
    let name = st.doc.layer(layer).map(|l| l.name.clone()).unwrap_or_default();
    let cell = auto_cell(canvas);
    // A smart object's filter mask shows every filter through it, a new Liquify too, whatever is
    // selected (`smart_cmds::add_smart_filter`): Liquify edits the filters' output without the
    // mask, shown over the placed pixels. Otherwise a new Liquify goes through the selection.
    let mut base = None;
    let mask = match st.doc.layer(layer).map(|l| &l.content) {
        Some(photocraft_doc::LayerContent::Smart(sm)) if sm.filter_mask.is_some() => {
            if let Ok(Some(filtered)) = photocraft_engine::smart_cmds::render_below_filter(&st.doc, sm, sm.smart_filters.len()) {
                surf = filtered;
            }
            base = photocraft_engine::smart_cmds::render_below_filter(&st.doc, sm, 0).ok().flatten();
            sm.filter_mask.clone()
        }
        _ => st.doc.selection.clone().map(|sel| photocraft_doc::LayerMask { surface: sel, ..photocraft_doc::LayerMask::reveal_all() }),
    };
    let proxy = ProxyImage::new(&surf, canvas, PROXY_SIDE);
    let selection = mask.and_then(|m| PreviewSelection::new(&m, &proxy, base.as_ref()));
    let out = vec![[0u8; 4]; proxy.w * proxy.h];
    let center = [f64::from(canvas.x0 + canvas.x1) / 2.0, f64::from(canvas.y0 + canvas.y1) / 2.0];
    let mut d = LiquifyDialog {
        target: crate::command_feedback::SelectionTarget::capture(app).ok_or("no document")?,
        layer,
        layer_name: name,
        canvas,
        cell,
        field: LiquifyField::new(canvas, cell),
        strokes: Vec::new(),
        redo: Vec::new(),
        cur: None,
        lasso: None,
        proxy,
        display,
        out,
        tex: None,
        dirty: None,
        backdrop: None,
        mask_tex: None,
        mask_dirty: true,
        opts: LiquifyOpts::default(),
        zoom: 0.0,
        center,
        hover: None,
        last_dab: 0.0,
        dab_ms: 0.0,
        selection,
    };
    // A sensible starting brush (about a tenth of the image), then the settings last used, so
    // Liquify opens as it was left (#418). Saved values are clamped; a bad one is skipped.
    d.opts.size = ((canvas.width().max(canvas.height()) as f32) / 10.0).round().clamp(10.0, 1500.0);
    if let Some(saved) = app.session.prefs().dialogs.get(REMEMBERED) {
        let _ = d.opts.apply(saved);
    }
    d.upload(ctx);
    app.distort.liquify = Some(d);
    Ok(())
}

/// Keeps the brush settings for the next time Liquify opens, also after a restart.
fn remember(app: &mut PhotocraftApp, opts: &LiquifyOpts) {
    let v = opts.to_json();
    app.session.prefs.edit(|p| p.dialogs.insert(REMEMBERED.into(), v));
}

/// Cancel (button, Esc or the control channel): the document is untouched; the brush settings
/// are kept.
pub fn cancel(app: &mut PhotocraftApp) {
    if let Some(d) = app.distort.liquify.take() {
        remember(app, &d.opts);
    }
}

/// OK: runs `filter.liquify` with the recorded strokes (one history step).
pub fn commit(app: &mut PhotocraftApp) -> Result<Value, String> {
    let d = app.distort.liquify.as_ref().ok_or(tl!("Liquify is not open"))?;
    if !d.target.is_current(app) {
        return Err(tl!("The document or layer changed; reopen the dialog").into());
    }
    let d = app.distort.liquify.as_mut().ok_or(tl!("Liquify is not open"))?;
    d.end();
    let params = (!d.strokes.is_empty()).then(|| json!({"strokes": d.strokes, "meshSize": d.cell, "layer": d.layer.0}));
    let result = match params {
        Some(params) => app.run("filter.liquify", params)?,
        None => json!({"committed": false}),
    };
    if let Some(d) = app.distort.liquify.take() {
        remember(app, &d.opts);
    }
    Ok(result)
}

/// Control channel: `filter.liquify {"ui": {...}}` while the dialog is open.
pub fn control(app: &mut PhotocraftApp, ui: &Value) -> Result<Value, String> {
    if ui.get("commit").and_then(Value::as_bool) == Some(true) {
        let result = commit(app)?;
        return Ok(json!({"committed": result.get("committed").and_then(Value::as_bool).unwrap_or(true), "result": result}));
    }
    if ui.get("cancel").and_then(Value::as_bool) == Some(true) {
        cancel(app);
        return Ok(json!({"cancelled": true}));
    }
    if app.distort.liquify.as_ref().is_some_and(|dialog| !dialog.target.is_current(app)) {
        return Err(tl!("The document or layer changed; reopen the dialog").into());
    }
    let d = app.distort.liquify.as_mut().ok_or(tl!("Liquify is not open"))?;
    d.opts.apply(ui)?;
    let num = |k: &str| ui.get(k).and_then(Value::as_f64).map(|v| v as f32);
    let flag = |k: &str| ui.get(k).and_then(Value::as_bool);
    if flag("undo") == Some(true) {
        d.undo();
    }
    if flag("redo") == Some(true) {
        d.redo();
    }
    if flag("restoreAll") == Some(true) {
        d.restore_all();
    }
    if let Some(a) = num("reconstruct") {
        d.global(LiquifyTool::ReconstructAll, Some(f64::from(a)));
    }
    for (k, t) in [("maskAll", LiquifyTool::FreezeAll), ("maskNone", LiquifyTool::ThawAll), ("invertMask", LiquifyTool::InvertFreeze)] {
        if flag(k) == Some(true) {
            d.global(t, None);
        }
    }
    Ok(d.describe())
}

/// Pointer in document coordinates (from the preview or the control channel). Alt = subtract
/// from the freeze mask (lasso only); Shift adds, same as no modifier.
pub fn pointer(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers) {
    if app.distort.liquify.as_ref().is_some_and(|dialog| !dialog.target.is_current(app)) {
        return;
    }
    let now = crate::gpu_canvas::now_ms();
    let Some(d) = app.distort.liquify.as_mut() else { return };
    match ev {
        ToolEvent::Down { x, y, pressure } => {
            if d.opts.tool == LiquifyTool::LassoMask {
                d.lasso = Some((mods.alt, vec![[x, y]]));
            } else {
                d.begin([x, y, f64::from(pressure)], now);
            }
        }
        ToolEvent::Move { x, y, pressure } => {
            d.hover = Some([x, y]);
            if let Some((_, pts)) = &mut d.lasso {
                if pts.last().is_none_or(|&l| l[0] != x || l[1] != y) {
                    pts.push([x, y]);
                }
            } else if d.cur.is_some() {
                d.extend([x, y, f64::from(pressure)], now);
            }
        }
        ToolEvent::Up { x, y } => {
            if let Some((subtract, pts)) = d.lasso.take() {
                d.close_lasso(subtract, pts);
                return;
            }
            if let Some((_, last)) = d.cur
                && (last[0] != x || last[1] != y)
            {
                d.extend([x, y, last[2]], now);
            }
            d.end();
        }
    }
}

pub fn keys(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if app.distort.liquify.as_ref().is_some_and(|dialog| !dialog.target.is_current(app)) {
        return;
    }
    let Some(d) = app.distort.liquify.as_mut() else { return };
    let cmd_shift = egui::Modifiers::COMMAND | egui::Modifiers::SHIFT;
    if ctx.input_mut(|i| i.consume_key(cmd_shift, egui::Key::Z)) {
        d.redo();
    } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z)) {
        d.undo();
    }
    // Ctrl+H (Hide Extras) toggles the red freeze-mask overlay; the mask itself stays active.
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::H)) {
        d.opts.show_mask = !d.opts.show_mask;
    }
    // Ctrl+I inverts the freeze mask (the Invert All button); Ctrl+D clears it (None).
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::I)) {
        d.global(LiquifyTool::InvertFreeze, None);
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::D)) {
        d.global(LiquifyTool::ThawAll, None);
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::OpenBracket)) {
        d.opts.size = (d.opts.size * 0.9).max(1.0);
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::CloseBracket)) {
        d.opts.size = (d.opts.size * 1.1).min(15000.0);
    }
    for tool in LiquifyTool::ALL {
        let sc = crate::shortcuts::local_tool_shortcut(&app.session, shortcut_id(tool), shortcut(tool));
        if let Some(sc) = sc.as_deref().and_then(li_keys::input::parse)
            && li_keys::input::consume(ctx, &sc)
        {
            d.opts.tool = tool;
        }
    }
}

pub(crate) fn tool_icon_name(t: LiquifyTool) -> &'static str {
    match t {
        LiquifyTool::ForwardWarp => "forward-warp",
        LiquifyTool::Reconstruct => "reconstruct",
        LiquifyTool::Smooth => "smooth",
        LiquifyTool::TwirlCw => "twirl-cw",
        LiquifyTool::TwirlCcw => "twirl-ccw",
        LiquifyTool::Pucker => "pucker",
        LiquifyTool::Bloat => "bloat",
        LiquifyTool::PushLeft => "push-left",
        LiquifyTool::Freeze => "freeze",
        LiquifyTool::Thaw => "thaw",
        LiquifyTool::LassoMask => "freeze-lasso",
        LiquifyTool::ReconstructAll => "reconstruct-all",
        LiquifyTool::FreezeAll => "freeze-all",
        LiquifyTool::ThawAll => "thaw-all",
        LiquifyTool::InvertFreeze => "invert-freeze",
    }
}

pub(crate) fn shortcut_id(tool: LiquifyTool) -> &'static str {
    match tool {
        LiquifyTool::ForwardWarp => "tools.liquify.ForwardWarp",
        LiquifyTool::Reconstruct => "tools.liquify.Reconstruct",
        LiquifyTool::Smooth => "tools.liquify.Smooth",
        LiquifyTool::TwirlCw => "tools.liquify.TwirlCw",
        LiquifyTool::TwirlCcw => "tools.liquify.TwirlCcw",
        LiquifyTool::Pucker => "tools.liquify.Pucker",
        LiquifyTool::Bloat => "tools.liquify.Bloat",
        LiquifyTool::PushLeft => "tools.liquify.PushLeft",
        LiquifyTool::Freeze => "tools.liquify.Freeze",
        LiquifyTool::Thaw => "tools.liquify.Thaw",
        LiquifyTool::LassoMask => "tools.liquify.LassoMask",
        LiquifyTool::ReconstructAll => "tools.liquify.ReconstructAll",
        LiquifyTool::FreezeAll => "tools.liquify.FreezeAll",
        LiquifyTool::ThawAll => "tools.liquify.ThawAll",
        LiquifyTool::InvertFreeze => "tools.liquify.InvertFreeze",
    }
}

pub(crate) fn shortcut(t: LiquifyTool) -> &'static str {
    match t {
        LiquifyTool::ForwardWarp => "W",
        LiquifyTool::Reconstruct => "R",
        LiquifyTool::Smooth => "E",
        LiquifyTool::TwirlCw => "C",
        LiquifyTool::Pucker => "S",
        LiquifyTool::Bloat => "B",
        LiquifyTool::PushLeft => "O",
        LiquifyTool::Freeze => "F",
        LiquifyTool::Thaw => "D",
        LiquifyTool::LassoMask => "L",
        _ => "",
    }
}

fn load_backdrop(app: &PhotocraftApp, ctx: &egui::Context, layer: LayerId, canvas: Rect) -> Option<TextureHandle> {
    let st = app.session.active()?;
    let doc = crate::distort_ui::without_layer(&st.doc, layer);
    let buf = photocraft_compose::render(&doc, canvas);
    let display = app.session.color.canvas_display(&st.doc).ok();
    // Every `k`th pixel, so the longer side is at most `PROXY_SIDE`.
    let k = (canvas.width().max(canvas.height()) as usize).div_ceil(PROXY_SIDE).max(1);
    let (w, h) = ((canvas.width() as usize).div_ceil(k), (canvas.height() as usize).div_ceil(k));
    let px = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| buf.get(canvas.x0 + (x * k) as i32, canvas.y0 + (y * k) as i32)).collect();
    let reduced = photocraft_compose::Buffer { rect: Rect::new(0, 0, w as i32, h as i32), px };
    Some(ctx.load_texture("liquify-backdrop", crate::canvas::display_image(display.as_deref(), &reduced, st.doc.depth), egui::TextureOptions::LINEAR))
}

/// Drops the textures made for another display transform, so they are made again: the window may
/// move to another monitor, or its profile or the working space change, while the dialog is open.
fn refresh_display(app: &mut PhotocraftApp) {
    let (Some(d), Some(st)) = (app.distort.liquify.as_mut(), app.session.active()) else { return };
    let display = app.session.color.canvas_display(&st.doc).ok();
    if d.display.as_ref().map(|d| d.key) != display.as_ref().map(|d| d.key) {
        d.display = display;
        d.tex = None;
        d.backdrop = None;
    }
}

/// Draws the dialog (a full-window layer over the app).
pub fn show(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if app.distort.liquify.as_ref().is_some_and(|dialog| !dialog.target.is_current(app)) {
        if crate::dialogs::stale_document_notice(ctx, "liquify-stale-document", tl!("Liquify…")) {
            cancel(app);
        }
        return;
    }
    refresh_display(app);
    let t = Tokens::get(ctx);
    let screen = ctx.content_rect();
    if app.distort.liquify.as_ref().is_some_and(|d| d.opts.show_backdrop && d.backdrop.is_none()) {
        let tex = app.distort.liquify.as_ref().map(|d| (d.layer, d.canvas)).and_then(|(layer, canvas)| load_backdrop(app, ctx, layer, canvas));
        if let Some(d) = app.distort.liquify.as_mut() {
            d.backdrop = tex;
        }
    }
    let mut action: Option<&str> = None;
    let mut events: Vec<ToolEvent> = Vec::new();
    let mut mods = egui::Modifiers::NONE;
    egui::Area::new(egui::Id::new("liquify-dialog")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        let Some(d) = app.distort.liquify.as_mut() else { return };
        d.upload(ctx);
        let (full, _) = ui.allocate_exact_size(screen.size(), Sense::hover());
        let painter = ui.painter().clone();
        painter.rect_filled(full, 0.0, t.chrome);
        // Title strip.
        let title = ERect::from_min_size(full.min, vec2(full.width(), 30.0));
        painter.rect_filled(title, 0.0, t.dock);
        painter.line_segment([title.left_bottom(), title.right_bottom()], Stroke::new(1.0, t.separator));
        let pct = if d.zoom > 0.0 { d.zoom * 100.0 } else { 100.0 };
        painter.text(
            title.center(),
            Align2::CENTER_CENTER,
            format!("{} ({}, {:.0}%)", tl!("Liquify…").trim_end_matches('…'), d.layer_name, pct),
            FontId::proportional(13.0),
            t.text,
        );
        let body = ERect::from_min_max(pos2(full.left(), title.bottom()), full.max);
        // Left tool strip.
        let left = ERect::from_min_size(body.min, vec2(LEFT_W, body.height()));
        painter.rect_filled(left, 0.0, t.dock);
        painter.line_segment([left.right_top(), left.right_bottom()], Stroke::new(1.0, t.separator));
        let mut strip = ui.new_child(egui::UiBuilder::new().max_rect(left.shrink2(vec2(6.0, 8.0))));
        strip.spacing_mut().item_spacing.y = 4.0;
        for tool in LiquifyTool::ALL {
            let resp = crate::icons::tool_button(&mut strip, tool_icon_name(tool), 34.0, d.opts.tool == tool, "");
            crate::tool_tips::attach_liquify(&app.session, &strip, &resp, tool, shortcut(tool), tool_icon_name(tool));
            if resp.clicked() {
                d.opts.tool = tool;
            }
            if matches!(tool, LiquifyTool::Smooth | LiquifyTool::PushLeft | LiquifyTool::Thaw) {
                strip.add_space(6.0);
            }
        }
        // Right properties panel.
        let right = ERect::from_min_size(pos2(body.right() - RIGHT_W, body.top()), vec2(RIGHT_W, body.height()));
        painter.rect_filled(right, 0.0, t.dock);
        painter.line_segment([right.left_top(), right.left_bottom()], Stroke::new(1.0, t.separator));
        let mut props = ui.new_child(egui::UiBuilder::new().max_rect(right.shrink2(vec2(14.0, 12.0))));
        if !t.dark() {
            props.visuals_mut().weak_text_color = Some(t.text_secondary_on_fill);
        }
        egui::ScrollArea::vertical().id_salt("liquify-props").show(&mut props, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            widgets::section_label(ui, tl!("Brush Tool Options"));
            widgets::slider_row(ui, tl!("Size"), &mut d.opts.size, 1.0..=3000.0, "", None);
            widgets::slider_row(ui, tl!("Density"), &mut d.opts.density, 0.0..=100.0, "", None);
            widgets::slider_row(ui, tl!("Pressure"), &mut d.opts.pressure, 0.0..=100.0, "", None);
            widgets::slider_row(ui, tl!("Rate"), &mut d.opts.rate, 0.0..=100.0, "", None);
            widgets::hairline(ui);
            widgets::section_label(ui, tl!("Brush Reconstruct Options"));
            widgets::slider_row(ui, tl!("Amount"), &mut d.opts.reconstruct_amount, 0.0..=100.0, "%", None);
            ui.horizontal(|ui| {
                if liquify_action(ui, "reconstruct-all", tl!("Reconstruct"), 110.0).clicked() {
                    let a = f64::from(d.opts.reconstruct_amount);
                    d.global(LiquifyTool::ReconstructAll, Some(a));
                }
                if widgets::secondary_button(ui, tl!("Restore All"), 110.0).clicked() {
                    d.restore_all();
                }
            });
            widgets::hairline(ui);
            widgets::section_label(ui, tl!("Mask Options"));
            ui.horizontal_wrapped(|ui| {
                if liquify_action(ui, "thaw-all", tl!("None"), 70.0).clicked() {
                    d.global(LiquifyTool::ThawAll, None);
                }
                if liquify_action(ui, "freeze-all", tl!("Mask All"), 80.0).clicked() {
                    d.global(LiquifyTool::FreezeAll, None);
                }
                if liquify_action(ui, "invert-freeze", tl!("Invert All"), 80.0).clicked() {
                    d.global(LiquifyTool::InvertFreeze, None);
                }
            });
            widgets::hairline(ui);
            widgets::section_label(ui, tl!("View Options"));
            widgets::checkbox(ui, &mut d.opts.show_mesh, tl!("Show Mesh"));
            ui.horizontal(|ui| {
                ui.label(tl!("Mesh Size"));
                widgets::dropdown(ui, "liquify-mesh-size", &mut d.opts.mesh_size, &[(0, tl!("Small")), (1, tl!("Medium")), (2, tl!("Large"))], 110.0);
            });
            widgets::checkbox(ui, &mut d.opts.show_mask, tl!("Show Mask"));
            widgets::checkbox(ui, &mut d.opts.show_backdrop, tl!("Show Backdrop"));
            if d.opts.show_backdrop {
                widgets::slider_row(ui, tl!("Opacity"), &mut d.opts.backdrop_opacity, 0.0..=100.0, "", None);
            }
            widgets::hairline(ui);
            stroke_feedback(ui, d, diagnostics_enabled());
        });
        // Footer buttons.
        let foot = ERect::from_min_size(pos2(right.left() + 14.0, right.bottom() - 48.0), vec2(RIGHT_W - 28.0, 32.0));
        let mut fb = ui.new_child(egui::UiBuilder::new().max_rect(foot).layout(egui::Layout::right_to_left(egui::Align::Center)));
        if let Some(role) = widgets::dialog_buttons(
            &mut fb,
            &[
                widgets::DialogButton::new(widgets::ButtonRole::Default, tl!("OK"), 84.0),
                widgets::DialogButton::new(widgets::ButtonRole::Cancel, tl!("Cancel"), 84.0),
            ],
        ) {
            action = Some(if role == widgets::ButtonRole::Default { "ok" } else { "cancel" });
        }
        // Preview.
        let area = ERect::from_min_max(pos2(left.right(), body.top()), pos2(right.left(), body.bottom()));
        painter.rect_filled(area, 0.0, t.canvas);
        let (cw, ch) = (d.canvas.width() as f32, d.canvas.height() as f32);
        if d.zoom <= 0.0 {
            d.zoom = ((area.width() - 40.0) / cw).min((area.height() - 40.0) / ch).clamp(0.01, 4.0);
            d.center = [f64::from(d.canvas.x0) + f64::from(cw) / 2.0, f64::from(d.canvas.y0) + f64::from(ch) / 2.0];
        }
        let resp = ui.interact(area, egui::Id::new("liquify-preview"), Sense::click_and_drag());
        // Wheel zooms about the pointer.
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0
                && let Some(hp) = resp.hover_pos()
            {
                let before = to_doc(d, area, hp);
                d.zoom = (d.zoom * (scroll / 200.0).exp()).clamp(0.01, 32.0);
                let after = to_doc(d, area, hp);
                d.center = [d.center[0] + before[0] - after[0], d.center[1] + before[1] - after[1]];
            }
        }
        let img = ERect::from_min_max(
            to_screen(d, area, [f64::from(d.canvas.x0), f64::from(d.canvas.y0)]),
            to_screen(d, area, [f64::from(d.canvas.x1), f64::from(d.canvas.y1)]),
        );
        let clip = painter.with_clip_rect(area);
        widgets::checker(&clip, img.intersect(area), 8.0);
        let uv = ERect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        if d.opts.show_backdrop
            && let Some(b) = &d.backdrop
        {
            clip.image(b.id(), img, uv, Color32::from_white_alpha((d.opts.backdrop_opacity / 100.0 * 255.0) as u8));
        }
        // The proxy covers whole proxy pixels, a little past the canvas edge.
        let pr =
            ERect::from_min_max(img.min, img.min + vec2(d.proxy.w as f32 * d.proxy.scale as f32 * d.zoom, d.proxy.h as f32 * d.proxy.scale as f32 * d.zoom));
        if let Some(tex) = &d.tex {
            clip.image(tex.id(), pr, uv, Color32::WHITE);
        }
        if d.opts.show_mask
            && let Some(m) = &d.mask_tex
        {
            let f = &d.field;
            let mr = ERect::from_min_size(
                img.min - vec2(0.5, 0.5) * d.zoom * f.cell as f32 + vec2(0.5, 0.5) * d.zoom,
                vec2(f.w as f32, f.h as f32) * f.cell as f32 * d.zoom,
            );
            clip.image(m.id(), mr, uv, Color32::WHITE);
        }
        if d.opts.show_mesh {
            draw_mesh(d, &clip, area);
        }
        // The lasso polygon being drawn (danger colour freezes, accent thaws; the mask overlay paints the
        // applied area red like the Freeze brush).
        if let Some((subtract, pts)) = &d.lasso
            && pts.len() > 1
        {
            let color = if *subtract { t.accent } else { t.danger };
            let line: Vec<Pos2> = pts.iter().map(|p| to_screen(d, area, *p)).collect();
            clip.add(egui::Shape::line(line, Stroke::new(1.0, color)));
        }
        // Brush outline (the lasso has none).
        if let Some(hp) = resp.hover_pos() {
            if d.opts.tool != LiquifyTool::LassoMask {
                let r = d.opts.size * 0.5 * d.zoom;
                clip.circle_stroke(hp, r, Stroke::new(1.5, Color32::BLACK));
                clip.circle_stroke(hp, r, Stroke::new(0.75, Color32::WHITE));
            }
            d.hover = Some(to_doc(d, area, hp));
        }
        clip.rect_stroke(img, 0.0, Stroke::new(1.0, t.separator), egui::StrokeKind::Outside);
        // Mouse → strokes (Space or middle button pans).
        let pan = ui.input(|i| i.key_down(egui::Key::Space) || i.pointer.middle_down());
        if pan && resp.dragged() {
            let dl = resp.drag_delta();
            d.center = [d.center[0] - f64::from(dl.x / d.zoom), d.center[1] - f64::from(dl.y / d.zoom)];
        } else if let Some(pp) = resp.interact_pointer_pos() {
            let q = to_doc(d, area, pp);
            let pr = 1.0;
            mods = ui.input(|i| i.modifiers);
            if d.lasso.is_some() {
                // A lasso in progress: collect the polygon, no brush dabs.
                if resp.dragged() {
                    events.push(ToolEvent::Move { x: q[0], y: q[1], pressure: pr });
                    ctx.request_repaint();
                }
            } else if (resp.drag_started() || resp.is_pointer_button_down_on()) && d.cur.is_none() {
                // The stroke already began at the press; egui's later drag start must not restart it.
                events.push(ToolEvent::Down { x: q[0], y: q[1], pressure: pr });
            } else if resp.dragged() || resp.is_pointer_button_down_on() {
                let moved = d.cur.as_ref().is_some_and(|(_, l)| l[0] != q[0] || l[1] != q[1]);
                // Stationary tools keep working while the brush is held still (30 dabs/s).
                let held = d.opts.tool.is_stationary() && crate::gpu_canvas::now_ms() - d.last_dab > 33.0;
                if moved || held {
                    events.push(ToolEvent::Move { x: q[0], y: q[1], pressure: pr });
                }
                ctx.request_repaint();
            }
        }
        let primary_down = ui.input(|i| i.pointer.primary_down());
        let lasso_up = d.lasso.is_some() && !primary_down;
        if resp.drag_stopped() || lasso_up || (d.cur.is_some() && !primary_down) {
            let q = d.lasso.as_ref().and_then(|(_, pts)| pts.last().copied()).or_else(|| d.cur.as_ref().map(|(_, l)| [l[0], l[1]])).unwrap_or_default();
            events.push(ToolEvent::Up { x: q[0], y: q[1] });
        }
    });
    for ev in events {
        pointer(app, ev, mods);
    }
    match action {
        Some("ok") => {
            if let Err(error) = commit(app) {
                crate::notices::error(app, error);
            }
        }
        Some("cancel") => cancel(app),
        _ => {}
    }
}

fn to_screen(d: &LiquifyDialog, area: ERect, p: [f64; 2]) -> Pos2 {
    area.center() + vec2(((p[0] - d.center[0]) as f32) * d.zoom, ((p[1] - d.center[1]) as f32) * d.zoom)
}

fn to_doc(d: &LiquifyDialog, area: ERect, p: Pos2) -> [f64; 2] {
    let v = (p - area.center()) / d.zoom;
    [d.center[0] + f64::from(v.x), d.center[1] + f64::from(v.y)]
}

/// The deformed mesh: where the source grid lines land. Each output sample knows its source
/// position `p + d(p)`, so a source line `x = c` is the iso-line of that function, traced with
/// marching squares on a sample grid four times finer than the mesh (exact for any field, unlike
/// inverting the field point by point, which fails where it folds).
fn draw_mesh(d: &LiquifyDialog, painter: &egui::Painter, area: ERect) {
    let c = d.canvas;
    let cells = [64.0, 40.0, 24.0][d.opts.mesh_size.min(2)];
    let step = f64::from(c.width().max(c.height())) / cells;
    let h = step / 4.0;
    let nx = (f64::from(c.width()) / h).ceil() as usize + 1;
    let ny = (f64::from(c.height()) / h).ceil() as usize + 1;
    let (x0, y0) = (f64::from(c.x0), f64::from(c.y0));
    let mut src = Vec::with_capacity(nx * ny);
    for j in 0..ny {
        for i in 0..nx {
            let p = [x0 + i as f64 * h, y0 + j as f64 * h];
            let v = d.field.sample(p[0], p[1]);
            src.push([p[0] + v[0], p[1] + v[1]]);
        }
    }
    let stroke = Stroke::new(0.75, Color32::from_rgba_unmultiplied(90, 90, 90, 210));
    let pos = |i: usize, j: usize| [x0 + i as f64 * h, y0 + j as f64 * h];
    for axis in [0usize, 1] {
        let origin = if axis == 0 { x0 } else { y0 };
        for jj in 0..ny - 1 {
            for ii in 0..nx - 1 {
                let corners = [(ii, jj), (ii + 1, jj), (ii + 1, jj + 1), (ii, jj + 1)];
                let vals = corners.map(|(i, j)| src[j * nx + i][axis]);
                let (lo, hi) = (vals.iter().copied().fold(f64::MAX, f64::min), vals.iter().copied().fold(f64::MIN, f64::max));
                let mut k = ((lo - origin) / step).ceil() as i64;
                while origin + k as f64 * step <= hi {
                    let level = origin + k as f64 * step;
                    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(4);
                    for e in 0..4 {
                        let (a, b) = (vals[e] - level, vals[(e + 1) % 4] - level);
                        if (a <= 0.0) != (b <= 0.0) {
                            let t = a / (a - b);
                            let (pa, pb) = (pos(corners[e].0, corners[e].1), pos(corners[(e + 1) % 4].0, corners[(e + 1) % 4].1));
                            pts.push([pa[0] + (pb[0] - pa[0]) * t, pa[1] + (pb[1] - pa[1]) * t]);
                        }
                    }
                    for seg in pts.as_chunks::<2>().0 {
                        painter.line_segment([to_screen(d, area, seg[0]), to_screen(d, area, seg[1])], stroke);
                    }
                    k += 1;
                }
            }
        }
    }
}

fn liquify_action(ui: &mut egui::Ui, name: &str, label: &str, width: f32) -> egui::Response {
    ui.horizontal(|ui| {
        let icon = ui.add(crate::icons::tool_icon(ui, name, 20.0).sense(egui::Sense::click()));
        icon.union(widgets::secondary_button(ui, label, width))
    })
    .inner
}

/// Developer timing rows are opt-in: set `LOCAL_IMAGE_DIAGNOSTICS=1` before starting the app.
/// The same numbers stay available to automation through the dialog state (`dabMs`).
fn diagnostics_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LOCAL_IMAGE_DIAGNOSTICS").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// The ordinary footer line under the options, plus the developer rows when asked for.
fn stroke_feedback(ui: &mut egui::Ui, d: &LiquifyDialog, diagnostics: bool) {
    let t = Tokens::get(ui.ctx());
    let faint = |text: String| egui::RichText::new(text).color(if t.dark() { t.text_faint } else { t.text_secondary_on_fill }).size(11.0);
    ui.label(faint(li_i18n::fmt(tl!("Strokes: {count}"), &[("count", &d.strokes.len().to_string())])));
    if diagnostics {
        // Developer-only, so plain English and not part of the translation catalogue.
        ui.label(faint(format!("Field spacing: {} px/node", d.cell)));
        ui.label(faint(format!("Last dab: {:.2} ms", d.dab_ms)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normal_feedback_is_plain_and_metrics_need_the_developer_switch() {
        use egui_kittest::{Harness, kittest::Queryable};
        let mut app = app_with_layer();
        open(&mut app, &egui::Context::default()).unwrap();
        app.distort.liquify.as_mut().unwrap().dab_ms = 12.5;
        let before = app.session.active().unwrap().doc.clone();
        let field = format!("Field spacing: {} px/node", app.distort.liquify.as_ref().unwrap().cell);
        let mut h = Harness::builder().with_size(vec2(260., 190.)).build_ui_state(
            |ui, (app, diagnostics): &mut (PhotocraftApp, bool)| {
                ui.set_max_width(220.);
                stroke_feedback(ui, app.distort.liquify.as_ref().unwrap(), *diagnostics);
            },
            (app, false),
        );
        h.run_steps(2);
        assert!(h.query_by_label("Strokes: 0").is_some());
        assert!(h.query_by_label(&field).is_none());
        assert!(h.query_by_label("Last dab: 12.50 ms").is_none());
        assert!(h.query_by_label_contains("px/node").is_none() && h.query_by_label_contains(" ms").is_none());
        h.state_mut().1 = true;
        h.run_steps(2);
        let bounds = h.ctx.content_rect();
        assert!(bounds.contains_rect(h.get_by_label(&field).rect()));
        assert!(bounds.contains_rect(h.get_by_label("Last dab: 12.50 ms").rect()));
        assert_eq!(h.state().0.session.active().unwrap().doc, before);
    }

    fn warp_across(app: &mut PhotocraftApp, y: f64) {
        control(app, &json!({"tool": "forwardWarp", "size": 50})).unwrap();
        for ev in [
            ToolEvent::Down { x: 40.0, y, pressure: 1.0 },
            ToolEvent::Move { x: 60.0, y: y + 2.0, pressure: 1.0 },
            ToolEvent::Move { x: 80.0, y, pressure: 1.0 },
            ToolEvent::Up { x: 80.0, y },
        ] {
            pointer(app, ev, egui::Modifiers::NONE);
        }
    }

    /// Counts proxy pixels: (pixels where `hidden(x)` that match `original`, pixels elsewhere that
    /// differ from `input`), asserting every hidden pixel matches.
    fn hidden_and_changed(d: &LiquifyDialog, original: &[[u8; 4]], input: &[[u8; 4]], hidden: impl Fn(f64) -> bool) -> (usize, usize) {
        let doc_x = |i: usize| f64::from(d.proxy.bounds.x0) + ((i % d.proxy.w) as f64 + 0.5) * d.proxy.scale;
        let (mut kept, mut changed) = (0, 0);
        for (i, (a, (b, c))) in d.out.iter().zip(original.iter().zip(input)).enumerate() {
            if hidden(doc_x(i)) {
                kept += 1;
                assert_eq!(a, b, "proxy pixel {i} (x {}) is hidden", doc_x(i));
            } else if a != c {
                changed += 1;
            }
        }
        (kept, changed)
    }

    /// #9541: with a selection the preview changed the whole image, though OK applies Liquify only
    /// inside the selection. Unselected pixels stay as they were.
    #[test]
    fn the_preview_shows_liquify_only_inside_the_selection() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        app.session.execute("select.rect", json!({"x": 0, "y": 0, "width": 60, "height": 80})).unwrap();
        open(&mut app, &ctx).unwrap();
        warp_across(&mut app, 40.0);
        let d = app.distort.liquify.as_mut().unwrap();
        assert!(d.field.max_displacement() > 3.0);
        d.render_dirty();
        let mut original = vec![[0u8; 4]; d.proxy.w * d.proxy.h];
        d.proxy.render(&LiquifyField::new(d.canvas, d.cell), [0, 0, d.proxy.w, d.proxy.h], &mut original);
        let (outside, inside_changed) = hidden_and_changed(d, &original, &original, |x| x >= 60.0);
        assert!(outside > 0 && inside_changed > 0, "outside {outside}, changed inside {inside_changed}");
    }

    /// On a smart object with a filter mask, Liquify is shown through that mask, as the engine
    /// applies it (`add_smart_filter` keeps the mask), not through the selection. Where the mask
    /// hides it the placed pixels show.
    #[test]
    fn the_preview_on_a_smart_object_follows_its_filter_mask() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        app.session.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        // The first smart filter, run on the right half, makes that half the filter mask.
        app.session.execute("select.rect", json!({"x": 60, "y": 0, "width": 60, "height": 80})).unwrap();
        app.session.execute("filter.blur.gaussianBlur", json!({"radius": 0.5})).unwrap();
        app.session.execute("select.rect", json!({"x": 0, "y": 0, "width": 60, "height": 80})).unwrap();
        open(&mut app, &ctx).unwrap();
        warp_across(&mut app, 40.0);
        let st = app.session.active().unwrap();
        let Some(photocraft_doc::LayerContent::Smart(sm)) = st.doc.layer(st.active_layer.unwrap()).map(|l| &l.content) else { panic!("not a smart object") };
        let placed = photocraft_engine::smart_cmds::render_below_filter(&st.doc, sm, 0).unwrap().unwrap();
        let d = app.distort.liquify.as_mut().unwrap();
        d.render_dirty();
        let placed = ProxyImage::new(&placed, d.canvas, PROXY_SIDE);
        let mut original = vec![[0u8; 4]; d.proxy.w * d.proxy.h];
        placed.render(&LiquifyField::new(d.canvas, d.cell), [0, 0, d.proxy.w, d.proxy.h], &mut original);
        let mut input = vec![[0u8; 4]; d.proxy.w * d.proxy.h];
        d.proxy.render(&LiquifyField::new(d.canvas, d.cell), [0, 0, d.proxy.w, d.proxy.h], &mut input);
        let (masked, shown_changed) = hidden_and_changed(d, &original, &input, |x| x < 60.0);
        assert!(masked > 0 && shown_changed > 0, "masked {masked}, changed inside the mask {shown_changed}");
    }

    fn app_with_layer() -> PhotocraftApp {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.execute("file.new", json!({"width": 120, "height": 80, "depth": 8})).unwrap();
        app.session.execute("layer.new.layer", json!({})).unwrap();
        app.session
            .edit("paint", |doc, active| {
                let s = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
                for y in 10..70 {
                    for x in 10..110 {
                        let v = ((x / 5 + y / 5) % 2) as f32;
                        s.write_pixel(x, y, &[v, 0.3, 1.0 - v, 1.0]);
                    }
                }
                Ok(())
            })
            .unwrap();
        app.sync_views();
        app
    }

    /// #418: the brush settings survive Cancel, OK and Esc, and come back the next time Liquify
    /// opens (also after a restart: they live in the preferences).
    #[test]
    fn brush_settings_are_remembered_between_uses() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        let fresh = app.distort.liquify.as_ref().unwrap().opts.clone();
        assert_eq!((fresh.density, fresh.tool), (50.0, LiquifyTool::ForwardWarp), "first use: the defaults");
        let set = json!({"tool": "twirlCw", "size": 37, "density": 85, "pressure": 60, "rate": 30, "showMesh": true, "meshSize": "large", "showBackdrop": true, "backdropOpacity": 25});
        control(&mut app, &set).unwrap();
        control(&mut app, &json!({"cancel": true})).unwrap();
        assert!(app.distort.liquify.is_none());
        open(&mut app, &ctx).unwrap();
        assert_eq!(app.distort.liquify.as_ref().unwrap().opts.to_json(), {
            let mut o = LiquifyOpts::default();
            o.apply(&set).unwrap();
            o.to_json()
        });
        // OK and Esc keep the latest settings too.
        control(&mut app, &json!({"density": 90})).unwrap();
        commit(&mut app).unwrap();
        open(&mut app, &ctx).unwrap();
        assert_eq!(app.distort.liquify.as_ref().unwrap().opts.density, 90.0);
        control(&mut app, &json!({"density": 70})).unwrap();
        cancel(&mut app);
        assert_eq!(app.session.prefs().dialogs[REMEMBERED]["density"], json!(70.0));
        // A damaged preference keeps what it can and never fails to open.
        app.session.prefs.edit(|p| p.dialogs.insert(REMEMBERED.into(), json!({"tool": "nope", "density": "lots", "size": 1e12, "rate": 20})));
        open(&mut app, &ctx).unwrap();
        let o = &app.distort.liquify.as_ref().unwrap().opts;
        assert_eq!((o.tool, o.density, o.size, o.rate), (LiquifyTool::ForwardWarp, 50.0, 15000.0, 20.0));
        app.session.prefs.edit(|p| p.dialogs.insert(REMEMBERED.into(), json!("not an object")));
        cancel(&mut app);
        assert!(open(&mut app, &ctx).is_ok());
    }

    #[test]
    fn dialog_strokes_match_the_engine_and_commit_once() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        control(&mut app, &json!({"tool": "forwardWarp", "size": 40})).unwrap();
        for ev in [
            ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 },
            ToolEvent::Move { x: 48.0, y: 41.0, pressure: 1.0 },
            ToolEvent::Move { x: 56.0, y: 40.0, pressure: 1.0 },
            ToolEvent::Up { x: 56.0, y: 40.0 },
        ] {
            pointer(&mut app, ev, egui::Modifiers::NONE);
        }
        control(&mut app, &json!({"tool": "bloat"})).unwrap();
        for ev in [ToolEvent::Down { x: 80.0, y: 40.0, pressure: 1.0 }, ToolEvent::Move { x: 80.0, y: 40.0, pressure: 1.0 }, ToolEvent::Up { x: 80.0, y: 40.0 }]
        {
            pointer(&mut app, ev, egui::Modifiers::NONE);
        }
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!(d.strokes.len(), 2);
        assert_eq!(d.redo.len(), 0);
        // Replaying the recorded strokes gives exactly the interactive field.
        let replay = LiquifyField::from_strokes(d.canvas, d.cell, &d.strokes);
        assert_eq!(replay, d.field);
        assert!(d.field.max_displacement() > 3.0);
        // Undo inside the dialog drops the last stroke.
        control(&mut app, &json!({"undo": true})).unwrap();
        assert_eq!(app.distort.liquify.as_ref().unwrap().strokes.len(), 1);
        assert_eq!(app.distort.liquify.as_ref().unwrap().redo.len(), 1);
        control(&mut app, &json!({"redo": true})).unwrap();
        assert_eq!(app.distort.liquify.as_ref().unwrap().strokes.len(), 2);
        assert_eq!(app.distort.liquify.as_ref().unwrap().redo.len(), 0);
        control(&mut app, &json!({"undo": true})).unwrap();
        let before = app.session.active().unwrap().history.past_len();
        control(&mut app, &json!({"commit": true})).unwrap();
        assert!(app.distort.liquify.is_none());
        assert_eq!(app.session.active().unwrap().history.past_len(), before + 1);
    }

    #[test]
    fn undo_rerenders_the_proxy_before_the_next_texture_upload() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        control(&mut app, &json!({"tool": "forwardWarp", "size": 40})).unwrap();
        for ev in [
            ToolEvent::Down { x: 35.0, y: 40.0, pressure: 1.0 },
            ToolEvent::Move { x: 55.0, y: 40.0, pressure: 1.0 },
            ToolEvent::Up { x: 55.0, y: 40.0 },
            ToolEvent::Down { x: 70.0, y: 40.0, pressure: 1.0 },
            ToolEvent::Move { x: 90.0, y: 40.0, pressure: 1.0 },
            ToolEvent::Up { x: 90.0, y: 40.0 },
        ] {
            pointer(&mut app, ev, egui::Modifiers::NONE);
        }

        let before = app.distort.liquify.as_ref().unwrap().out.clone();
        control(&mut app, &json!({"undo": true})).unwrap();
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!(d.strokes.len(), 1);
        assert_ne!(d.out, before, "undo must update the pixels shown by the existing texture");

        let mut expected = vec![[0u8; 4]; d.proxy.w * d.proxy.h];
        d.proxy.render(&d.field, [0, 0, d.proxy.w, d.proxy.h], &mut expected);
        assert_eq!(d.out, expected, "dirty upload source must match the rebuilt field");
    }

    #[test]
    fn liquify_redo_restores_undone_stroke_and_a_new_stroke_clears_redo() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        control(&mut app, &json!({"tool": "forwardWarp", "size": 40})).unwrap();
        let draw = |app: &mut PhotocraftApp, x: f64| {
            for ev in
                [ToolEvent::Down { x, y: 40.0, pressure: 1.0 }, ToolEvent::Move { x: x + 14.0, y: 40.0, pressure: 1.0 }, ToolEvent::Up { x: x + 14.0, y: 40.0 }]
            {
                pointer(app, ev, egui::Modifiers::NONE);
            }
        };

        draw(&mut app, 30.0);
        draw(&mut app, 70.0);
        control(&mut app, &json!({"undo": true})).unwrap();
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!((d.strokes.len(), d.redo.len()), (1, 1));

        control(&mut app, &json!({"redo": true})).unwrap();
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!((d.strokes.len(), d.redo.len()), (2, 0));
        assert_eq!(LiquifyField::from_strokes(d.canvas, d.cell, &d.strokes), d.field);

        control(&mut app, &json!({"undo": true})).unwrap();
        draw(&mut app, 50.0);
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!((d.strokes.len(), d.redo.len()), (2, 0));
        control(&mut app, &json!({"redo": true})).unwrap();
        assert_eq!(app.distort.liquify.as_ref().unwrap().strokes.len(), 2, "redo after a new stroke is a no-op");
    }

    /// The Freeze Lasso freezes the dragged polygon (⌥ thaws it) as one recorded stroke, and a
    /// new lasso clears Redo like any other stroke.
    #[test]
    fn freeze_lasso_records_a_stroke_and_clears_redo() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        control(&mut app, &json!({"tool": "lassoMask"})).unwrap();
        let lasso = |app: &mut PhotocraftApp, m: egui::Modifiers, r: [f64; 4]| {
            pointer(app, ToolEvent::Down { x: r[0], y: r[1], pressure: 1.0 }, m);
            for (x, y) in [(r[2], r[1]), (r[2], r[3]), (r[0], r[3])] {
                pointer(app, ToolEvent::Move { x, y, pressure: 1.0 }, m);
            }
            pointer(app, ToolEvent::Up { x: r[0], y: r[3] }, m);
        };
        lasso(&mut app, egui::Modifiers::NONE, [20.0, 20.0, 80.0, 60.0]);
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!(d.strokes.len(), 1);
        assert_eq!(d.field.freeze_at(50.0, 40.0), 1.0, "frozen inside");
        assert_eq!(d.field.freeze_at(5.0, 5.0), 0.0, "not outside");
        lasso(&mut app, egui::Modifiers::ALT, [40.0, 30.0, 60.0, 50.0]);
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!(d.field.freeze_at(50.0, 40.0), 0.0, "⌥ thaws");
        assert_eq!(d.field.freeze_at(25.0, 25.0), 1.0);
        control(&mut app, &json!({"undo": true})).unwrap();
        assert_eq!(app.distort.liquify.as_ref().unwrap().field.freeze_at(50.0, 40.0), 1.0, "undo replays the first lasso");
        assert_eq!(app.distort.liquify.as_ref().unwrap().redo.len(), 1);
        lasso(&mut app, egui::Modifiers::NONE, [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(app.distort.liquify.as_ref().unwrap().redo.len(), 0, "a new lasso clears redo");
    }

    #[test]
    fn liquify_redo_stack_is_bounded() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        let d = app.distort.liquify.as_mut().unwrap();
        d.strokes = (0..=REDO_STACK_LIMIT).map(|_| LiquifyStroke::new(LiquifyTool::ForwardWarp, 1.0)).collect();
        for _ in 0..=REDO_STACK_LIMIT {
            d.undo();
        }
        assert_eq!(d.redo.len(), REDO_STACK_LIMIT);
    }

    #[test]
    fn shortcut_handler_undoes_liquify_even_when_egui_owns_keyboard_focus() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        for ev in [ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, ToolEvent::Move { x: 52.0, y: 40.0, pressure: 1.0 }, ToolEvent::Up { x: 52.0, y: 40.0 }]
        {
            pointer(&mut app, ev, egui::Modifiers::NONE);
        }
        assert_eq!(app.distort.liquify.as_ref().unwrap().strokes.len(), 1);

        let raw = egui::RawInput {
            events: vec![egui::Event::Key { key: egui::Key::Z, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx();
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("liquify-slider-focus")));
            assert!(ctx.egui_wants_keyboard_input());
            crate::shortcuts::handle(&mut app, ctx);
        });
        out.textures_delta.clear();
        assert_eq!(app.distort.liquify.as_ref().unwrap().strokes.len(), 0);
        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            }],
            ..Default::default()
        };
        let _ = ctx.run_ui(raw, |ui| {
            crate::shortcuts::handle(&mut app, ui.ctx());
        });
        assert_eq!(app.distort.liquify.as_ref().unwrap().strokes.len(), 1, "Cmd+Shift+Z redoes the last stroke");
    }

    /// A second pointer-down while a stroke is open must not drop the dabs already applied.
    #[test]
    fn second_down_without_up_keeps_the_open_strokes_dabs_recorded() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        control(&mut app, &json!({"tool": "forwardWarp", "size": 30})).unwrap();
        for ev in [
            ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 },
            ToolEvent::Move { x: 46.0, y: 41.0, pressure: 1.0 },
            ToolEvent::Down { x: 46.0, y: 41.0, pressure: 1.0 },
            ToolEvent::Move { x: 55.0, y: 42.0, pressure: 1.0 },
            ToolEvent::Up { x: 55.0, y: 42.0 },
        ] {
            pointer(&mut app, ev, egui::Modifiers::NONE);
        }
        let d = app.distort.liquify.as_ref().unwrap();
        assert!(LiquifyField::from_strokes(d.canvas, d.cell, &d.strokes) == d.field, "the live field must match the field rebuilt from the recorded strokes");
    }

    /// Short strokes drawn with the mouse (moves inside egui's drag threshold first) are recorded
    /// whole, as one stroke each, so undo removes only the last one.
    #[test]
    fn short_mouse_strokes_are_recorded_whole_and_undo_removes_only_the_last() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut app = app_with_layer();
        open(&mut app, &ctx).unwrap();
        control(&mut app, &json!({"tool": "forwardWarp", "size": 30})).unwrap();
        let screen = ERect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let frame = |app: &mut PhotocraftApp, events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| show(app, ui.ctx()));
            out.textures_delta.clear();
        };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        let mut before_last = Vec::new();
        let strokes = 6;
        for i in 0..strokes {
            let start = pos2(560.0 + i as f32 * 25.0, 380.0 + (i % 2) as f32 * 20.0);
            before_last = app.distort.liquify.as_ref().unwrap().out.clone();
            frame(&mut app, vec![egui::Event::PointerMoved(start)]);
            let press = egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE };
            frame(&mut app, vec![press]);
            let mut p = start;
            for _ in 0..8 {
                p += vec2(1.5, 1.0);
                frame(&mut app, vec![egui::Event::PointerMoved(p)]);
            }
            let release = egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
            frame(&mut app, vec![release]);
            frame(&mut app, vec![]);
            let d = app.distort.liquify.as_ref().unwrap();
            assert_eq!(d.strokes.len(), i + 1, "one recorded stroke per mouse stroke");
            assert!(LiquifyField::from_strokes(d.canvas, d.cell, &d.strokes) == d.field, "stroke {i}: the live field must match the recorded strokes");
        }
        control(&mut app, &json!({"undo": true})).unwrap();
        let d = app.distort.liquify.as_ref().unwrap();
        assert_eq!(d.strokes.len(), strokes - 1);
        let differ = d.out.iter().zip(&before_last).filter(|(a, b)| a != b).count();
        assert_eq!(differ, 0, "undo restores the pixels from before the last stroke");
    }

    #[test]
    fn menu_opens_the_dialog_and_routes_pointer_events() {
        let ctx = egui::Context::default();
        let mut app = app_with_layer();
        let r = crate::distort_ui::menu(&mut app, &ctx, "filter.liquify", &json!({})).unwrap().unwrap();
        assert!(r["liquify"]["proxy"].is_array());
        assert!(crate::distort_ui::pointer(&mut app, ToolEvent::Down { x: 50.0, y: 40.0, pressure: 1.0 }, egui::Modifiers::NONE));
        crate::distort_ui::pointer(&mut app, ToolEvent::Up { x: 60.0, y: 40.0 }, egui::Modifiers::NONE);
        assert_eq!(app.distort.liquify.as_ref().unwrap().strokes.len(), 1);
        control(&mut app, &json!({"cancel": true})).unwrap();
        assert!(app.distort.liquify.is_none());
        assert_eq!(app.session.active().unwrap().history.past_len(), 2, "cancel records nothing");
    }

    /// The Liquify proxy or backdrop texture shows the colours of the managed canvas, also after a
    /// partial update, and opening, cancelling and an empty OK leave the document alone.
    fn managed_preview_texture(path: &str) {
        use photocraft_cms::Builtin;
        for profile in [Builtin::Srgb, Builtin::ProPhotoCompat, Builtin::LinearSrgb] {
            for depth in [8, 16, 32] {
                for alpha in [1.0, 0.37, 0.01, 0.0] {
                    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
                    app.session.execute("file.new", json!({"width": 120, "height": 80, "depth": depth, "background": "transparent"})).unwrap();
                    app.sync_views();
                    app.session
                        .edit("fixture", |doc, active| {
                            let id = active.unwrap();
                            doc.layers.retain(|layer| layer.id == id);
                            doc.icc_profile = Some(profile.profile().to_bytes());
                            let bounds = doc.bounds();
                            doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(bounds, &[0.55, 0.35, 0.25, alpha]);
                            Ok(())
                        })
                        .unwrap();
                    if path == "backdrop" {
                        // The backdrop leaves out the edited layer: edit an empty one above.
                        app.session.execute("layer.new.layer", json!({})).unwrap();
                    }
                    app.session.color.settings.monitor_profile = "srgb".into();
                    let st = app.session.active().unwrap();
                    let before = st.doc.clone();
                    let layer = st.active_layer.unwrap();
                    let steps = st.history.past_len();
                    let display = app.session.color.canvas_display(&st.doc).unwrap();
                    let buf = photocraft_compose::flatten(&st.doc);
                    let image = display.to_rgba8(&buf);
                    let expected = Color32::from_rgba_unmultiplied(image.pixels[0], image.pixels[1], image.pixels[2], image.pixels[3]);
                    if profile == Builtin::ProPhotoCompat && alpha == 1.0 {
                        let raw = buf.to_rgba8();
                        assert!((0..3).any(|k| raw.pixels[k].abs_diff(image.pixels[k]) >= 4), "fixture must expose missing CMS");
                    }
                    let ctx = egui::Context::default();
                    open(&mut app, &ctx).unwrap();
                    let backdrop = (path == "backdrop").then(|| load_backdrop(&app, &ctx, layer, before.bounds()).unwrap());
                    let texture = backdrop.as_ref().or(app.distort.liquify.as_ref().unwrap().tex.as_ref()).unwrap().id();
                    let check = |partial| {
                        let mut delta = ctx.tex_manager().write().take_delta();
                        let updates = delta.set.get(&texture).expect("preview texture upload");
                        assert_eq!(updates[0].pos.is_some(), partial);
                        let egui::ImageData::Color(image) = &updates[0].image;
                        assert!(
                            image.pixels.iter().all(|p| p.to_array().iter().zip(expected.to_array()).all(|(a, b)| a.abs_diff(b) <= 2)),
                            "{path} {profile:?}@{depth} alpha={alpha}: {:?} != {expected:?}",
                            image.pixels[0]
                        );
                        delta.clear();
                    };
                    check(false);
                    if path == "proxy" {
                        let d = app.distort.liquify.as_mut().unwrap();
                        d.mark(Rect::new(50, 35, 55, 40), false);
                        d.render_dirty();
                        d.upload(&ctx);
                        check(true);
                    }
                    cancel(&mut app);
                    assert!(std::sync::Arc::ptr_eq(&before, &app.session.active().unwrap().doc));
                    assert_eq!(app.session.active().unwrap().history.past_len(), steps);
                    open(&mut app, &ctx).unwrap();
                    commit(&mut app).unwrap();
                    assert!(std::sync::Arc::ptr_eq(&before, &app.session.active().unwrap().doc));
                }
            }
        }
    }

    #[test]
    fn managed_preview_proxy_texture_matches_canvas() {
        managed_preview_texture("proxy");
    }

    #[test]
    fn managed_preview_backdrop_texture_matches_canvas() {
        managed_preview_texture("backdrop");
    }

    #[test]
    fn unavailable_display_transform_keeps_liquify_and_backdrop_visible() {
        use photocraft_cms::{Builtin, ProfileClass};
        let mut profile = Builtin::ProPhotoCompat.profile().clone();
        profile.class = ProfileClass::Abstract;
        let bytes = profile.with_encoded_bytes().to_bytes();
        let mut app = app_with_layer();
        app.session
            .edit("Unsupported display source", |doc, _| {
                doc.icc_profile = Some(bytes);
                Ok(())
            })
            .unwrap();
        app.session.color.settings.monitor_profile = "srgb".into();
        let st = app.session.active().unwrap();
        let (before, layer) = (st.doc.clone(), st.active_layer.unwrap());
        assert!(app.session.color.canvas_display(&before).is_err(), "the parsed RGB profile must reach the unsupported transform branch");
        let canvas = |doc: &photocraft_doc::Document| crate::canvas::display_image(None, &photocraft_compose::flatten(doc), doc.depth);
        let mut edited = (*before).clone();
        edited.layers.retain(|l| l.id == layer);
        let ctx = egui::Context::default();
        open(&mut app, &ctx).unwrap();
        let backdrop = load_backdrop(&app, &ctx, layer, before.bounds()).expect("same fallback as the canvas");
        let d = app.distort.liquify.as_ref().unwrap();
        assert!(d.display.is_none());
        let mut delta = ctx.tex_manager().write().take_delta();
        let others = crate::distort_ui::without_layer(&before, layer);
        for (texture, expected) in [(d.tex.as_ref().unwrap().id(), canvas(&edited)), (backdrop.id(), canvas(&others))] {
            let egui::ImageData::Color(image) = &delta.set.get(&texture).unwrap()[0].image;
            assert_eq!(image.size, expected.size);
            assert!(image.pixels.iter().zip(&expected.pixels).all(|(a, b)| a.to_array().iter().zip(b.to_array()).all(|(a, b)| a.abs_diff(b) <= 2)));
        }
        delta.clear();
        cancel(&mut app);
        assert!(std::sync::Arc::ptr_eq(&before, &app.session.active().unwrap().doc));
    }

    /// A fractional displacement blends the document's colours, and the monitor transform converts
    /// the blend, on both sides of the edge between two batches.
    #[test]
    fn displaced_samples_are_interpolated_before_the_display_transform() {
        use photocraft_cms::Builtin;
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.execute("file.new", json!({"width": 300, "height": 24, "depth": 32, "background": "transparent"})).unwrap();
        app.session
            .edit("uneven ProPhoto", |doc, active| {
                let id = active.unwrap();
                doc.layers.retain(|layer| layer.id == id);
                doc.icc_profile = Some(Builtin::ProPhotoCompat.profile().to_bytes());
                let surface = doc.layer_mut(id).unwrap().surface_mut().unwrap();
                for y in 0..24 {
                    for x in 0..300 {
                        let red = if x % 2 == 0 { 0.95 } else { 0.05 };
                        let green = if y % 2 == 0 { 0.12 } else { 0.78 };
                        let blue = 0.2 + (x % 3) as f32 * 0.2;
                        surface.write_pixel(x, y, &[red, green, blue, [1.0, 0.37, 0.01][(x + y) as usize % 3]]);
                    }
                }
                Ok(())
            })
            .unwrap();
        app.sync_views();
        app.session.color.settings.monitor_profile = "srgb".into();
        open(&mut app, &egui::Context::default()).unwrap();
        let st = app.session.active().unwrap();
        let source = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().clone();
        let d = app.distort.liquify.as_mut().unwrap();
        d.field.d.fill([0.25, 0.5]);
        d.dirty = Some([0, 0, 300, 24]);
        d.render_dirty();
        let display = d.display.clone().unwrap();
        for (x, y) in [(5, 5), (255, 10), (256, 10), (298, 22)] {
            let taps = [(x, y, 0.375), (x + 1, y, 0.125), (x, y + 1, 0.375), (x + 1, y + 1, 0.125)].map(|(x, y, w)| (source.pixel(x, y), w));
            let alpha: f32 = taps.iter().map(|(p, w)| p[3] * w).sum();
            let straight = [0, 1, 2].map(|k| taps.iter().map(|(p, w)| p[k] * p[3] * w).sum::<f32>() / alpha);
            let mut shown = [0.0f32; 3];
            display.transform.as_ref().unwrap().eval(&straight, &mut shown).unwrap();
            let expected = [shown[0] * alpha, shown[1] * alpha, shown[2] * alpha, alpha].map(|v| (v.clamp(0.0, alpha) * 255.0).round() as u8);
            let got = d.out[(y * 300 + x) as usize];
            assert!(got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1), "({x},{y}): {got:?} != {expected:?}");
        }
    }

    #[test]
    fn a_monitor_change_converts_the_open_preview_and_backdrop_again() {
        use photocraft_cms::Builtin;
        use photocraft_engine::display_color::Display;
        let mut app = app_with_layer();
        app.session
            .edit("ProPhoto", |doc, active| {
                let id = active.unwrap();
                doc.layers.retain(|layer| layer.id == id);
                doc.icc_profile = Some(Builtin::ProPhotoCompat.profile().to_bytes());
                Ok(())
            })
            .unwrap();
        app.session.execute("layer.new.layer", json!({})).unwrap();
        app.session
            .edit("fill", |doc, active| {
                let bounds = doc.bounds();
                doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(bounds, &[0.55, 0.35, 0.25, 1.0]);
                Ok(())
            })
            .unwrap();
        let monitor = |id: u32, profile: Builtin| Display {
            id,
            name: format!("Display {id}"),
            frame: [f64::from(id) * 1920.0, 0.0, 1920.0, 1080.0],
            profile_name: None,
            icc: Some(profile.profile().to_bytes()),
            compositor_managed: false,
        };
        app.session.color.settings.monitor_profile = "auto".into();
        app.session.color.set_displays(Ok(vec![monitor(1, Builtin::Srgb), monitor(2, Builtin::DisplayP3)]));
        app.session.color.main_display = Some(1);
        let st = app.session.active().unwrap();
        let (doc, layer) = (st.doc.clone(), st.active_layer.unwrap());
        let mut edited = (*doc).clone();
        edited.layers.retain(|l| l.id == layer);
        let others = crate::distort_ui::without_layer(&doc, layer);
        let canvas = |app: &PhotocraftApp| {
            let display = app.session.color.canvas_display(&doc).unwrap();
            [&edited, &*others].map(|doc| crate::canvas::display_image(Some(display.as_ref()), &photocraft_compose::flatten(doc), doc.depth))
        };
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        open(&mut app, &ctx).unwrap();
        app.distort.liquify.as_mut().unwrap().opts.show_backdrop = true;
        let frame = |app: &mut PhotocraftApp| {
            let raw = egui::RawInput { screen_rect: Some(ERect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))), ..Default::default() };
            ctx.run_ui(raw, |ui| show(app, ui.ctx()))
        };
        let textures = |app: &PhotocraftApp| {
            let d = app.distort.liquify.as_ref().unwrap();
            [d.tex.as_ref(), d.backdrop.as_ref()].map(|t| t.unwrap().id())
        };
        frame(&mut app).textures_delta.clear();
        let first = textures(&app);
        frame(&mut app).textures_delta.clear();
        assert_eq!(textures(&app), first, "the same monitor keeps the textures");
        let before = canvas(&app);
        app.session.color.main_display = Some(2);
        let expected = canvas(&app);
        let mut changed = frame(&mut app);
        for ((texture, expected), before) in textures(&app).into_iter().zip(expected).zip(before) {
            assert_ne!(expected.pixels, before.pixels, "the fixture must look different on the two monitors");
            let egui::ImageData::Color(image) = &changed.textures_delta.set.get(&texture).expect("converted again")[0].image;
            assert_eq!(image.size, expected.size);
            assert!(image.pixels.iter().zip(&expected.pixels).all(|(a, b)| a.to_array().iter().zip(b.to_array()).all(|(a, b)| a.abs_diff(b) <= 2)));
        }
        changed.textures_delta.clear();
    }
}

#[cfg(test)]
#[test]
fn ds_finding_liquify_shortcut_ids_are_stable_and_distinct() {
    let ids: Vec<_> = LiquifyTool::ALL.iter().map(|tool| shortcut_id(*tool)).collect();
    assert_eq!(ids.iter().copied().collect::<std::collections::HashSet<_>>().len(), ids.len());
    for tool in LiquifyTool::ALL {
        assert!(std::ptr::eq(shortcut_id(tool), shortcut_id(tool)));
    }
}
