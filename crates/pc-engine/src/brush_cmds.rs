//! Brush engine commands: the Brush/Pencil/Mixer Brush/Color Replacement tools, brush presets and
//! the session brush (`tools.setBrush`). The UI's options bar and Brush Settings panel call these.
//!
//! Brushes are [`BrushSettings`] serialised as camelCase JSON; any command taking a `"brush"`
//! object deep-merges it onto the session brush, so partial objects work
//! (`{"scattering": {"enabled": true}}`). Strokes are deterministic: the jitter seed is the `seed`
//! param or a hash of the points, so a journaled command replays to identical pixels.

use photocraft_doc::LayerContent;
use photocraft_geom::Rect;
use photocraft_paint::mixer::{MixerSettings, apply_mixer_stroke};
use photocraft_paint::replace::{Limits, ReplaceMode, ReplaceSettings, Sampling, apply_color_replacement_by};
use photocraft_paint::{BrushPreset, BrushSettings, GrayTile, Stroke, StrokePoint, StrokeRenderer, TipShape};
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, color_param, has_paintable, is_mask_target, paint_surface};
use crate::linear_light::{Tones, paint_color, picked_pixels, with_tone};
use crate::{EngineError, Result, Session};

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}
fn num(p: &Value, k: &str) -> Option<f32> {
    p.get(k).and_then(Value::as_f64).map(|v| v as f32)
}
fn flag(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}
fn always(_: &Session) -> std::result::Result<(), String> {
    Ok(())
}

/// Largest stroke coordinate accepted (a few times the largest document side, 300 000 px).
pub(crate) const MAX_COORD: f64 = 1_000_000.0;

/// Rejects stroke coordinates that are not finite or lie beyond ±[`MAX_COORD`]: a stroke runs dab
/// by dab along its length, so an absurd coordinate would mean billions of dabs (or a hang in the
/// path walker for NaN). Shared by the command parser and the live previews (upstream c88dbd26).
pub(crate) fn check_coords(pts: &[StrokePoint], cmd: &str) -> Result<()> {
    if pts.iter().any(|q| !(q.x.abs() <= MAX_COORD && q.y.abs() <= MAX_COORD)) {
        return Err(bad(cmd, format!("point coordinates must be finite and within ±{MAX_COORD}")));
    }
    Ok(())
}

/// Parse `points`: arrays `[x, y, pressure?, tiltX?, tiltY?, rotation?, timeMs?, wheel?]` or
/// objects `{"x":…, "y":…, "pressure":…, "tiltX":…, …, "time":…}`.
pub fn parse_points(p: &Value, cmd: &str) -> Result<Vec<StrokePoint>> {
    let arr = p.get("points").and_then(Value::as_array).ok_or_else(|| bad(cmd, "missing `points`"))?;
    let pts: Vec<StrokePoint> = arr
        .iter()
        .filter_map(|v| match v {
            Value::Array(a) => {
                let g = |i: usize| a.get(i).and_then(Value::as_f64);
                let mut sp = StrokePoint::new(g(0)?, g(1)?, g(2).unwrap_or(1.0) as f32);
                sp.tilt_x = g(3).unwrap_or(0.0) as f32;
                sp.tilt_y = g(4).unwrap_or(0.0) as f32;
                sp.rotation = g(5).unwrap_or(0.0) as f32;
                sp.time = g(6).unwrap_or(0.0);
                sp.wheel = g(7).unwrap_or(1.0) as f32;
                Some(sp)
            }
            Value::Object(_) => serde_json::from_value(v.clone()).ok(),
            _ => None,
        })
        .collect();
    if pts.is_empty() {
        return Err(bad(cmd, "`points` is empty"));
    }
    check_coords(&pts, cmd)?;
    Ok(pts)
}

/// Deep-merge `patch` into `base` (objects merge key by key; anything else replaces).
fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        // A different variant of an externally tagged enum (`{"tile":…}` → `{"procedural":…}`)
        // replaces the old one instead of merging into a two-variant object.
        (Value::Object(b), Value::Object(p)) if b.len() == 1 && p.len() == 1 && b.keys().next() != p.keys().next() => {
            *b = p.clone();
        }
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(bv) if bv.is_object() && v.is_object() => merge(bv, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// Apply a JSON brush patch onto a brush.
pub fn merge_brush(base: &BrushSettings, patch: &Value, cmd: &str) -> Result<BrushSettings> {
    // Bitmaps the patch doesn't touch (sampled tips, pattern tiles: up to megabytes of base64) skip
    // the JSON round trip, so a Brush Settings slider on an imported tip stays cheap.
    let touches = |path: &[&str]| {
        let mut v = patch;
        for k in path {
            match v.get(k) {
                Some(x) => v = x,
                // A non-object on the way replaces the whole section.
                None => return !v.is_object(),
            }
        }
        true
    };
    let mut light = base.clone();
    let tip = (!touches(&["tip"])).then(|| std::mem::take(&mut light.tip));
    let dual_tip = (!touches(&["dualBrush", "tip"])).then(|| std::mem::take(&mut light.dual_brush.tip));
    let pattern = (!touches(&["texture", "pattern"])).then(|| std::mem::take(&mut light.texture.pattern));
    let mut v = serde_json::to_value(&light).map_err(|e| bad(cmd, e.to_string()))?;
    merge(&mut v, patch);
    let mut out: BrushSettings = serde_json::from_value(v).map_err(|e| bad(cmd, format!("invalid brush: {e}")))?;
    if let Some(t) = tip {
        out.tip = t;
    }
    if let Some(t) = dual_tip {
        out.dual_brush.tip = t;
    }
    if let Some(p) = pattern {
        out.texture.pattern = p;
    }
    if patch.get("size").is_some() && !touches(&["dualBrush", "size"]) {
        let new_size = out.size;
        out.size = base.size;
        out.resize_with_dual_brush(new_size);
    }
    Ok(out)
}

/// Rejects brush sizes and Scatter amounts outside their documented ranges, before a brush is
/// stored or painted with.
pub(crate) fn validate_brush(brush: &BrushSettings, cmd: &str) -> Result<()> {
    let max = photocraft_paint::MAX_BRUSH_SIZE;
    if !brush.size.is_finite() || brush.size > max {
        return Err(bad(cmd, format!("brush size must be finite and at most {max} px")));
    }
    if brush.dual_brush.enabled && (!brush.dual_brush.size.is_finite() || brush.dual_brush.size > max) {
        return Err(bad(cmd, format!("dual brush size must be finite and at most {max} px")));
    }
    // Upstream 7fec6e94 (#977): Scatter may exceed 1 (100 %) but not the 1000 % maximum: a huge
    // amount pushed dab centres to infinity. `{:?}` keeps 1e38 short and shows infinity as `inf`.
    let scatter_max = photocraft_paint::MAX_SCATTER;
    let in_range = |v: f32| (0.0..=scatter_max).contains(&v);
    let sc = brush.scattering.scatter.jitter;
    if brush.scattering.enabled && !in_range(sc) {
        return Err(bad(cmd, format!("scatter amount {sc:?} is out of range: it must be between 0 and {scatter_max} (1000 %)")));
    }
    let ds = brush.dual_brush.scatter;
    if brush.dual_brush.enabled && !in_range(ds) {
        return Err(bad(cmd, format!("dual brush scatter amount {ds:?} is out of range: it must be between 0 and {scatter_max} (1000 %)")));
    }
    Ok(())
}

fn find_preset<'a>(s: &'a Session, name: &str, cmd: &str) -> Result<&'a BrushPreset> {
    photocraft_paint::presets::find(&s.tools.presets, name).ok_or_else(|| bad(cmd, format!("no brush preset named `{name}`")))
}

/// Resolve the brush for a stroke command: session brush ← `preset` ← `brush` ← scalar shorthand
/// params (`size`, `hardness`, …); colours from the session; seed from `seed` or the points.
pub fn resolve_brush(s: &Session, p: &Value, cmd: &str) -> Result<BrushSettings> {
    let mut b = s.tools.brush.clone();
    if let Some(name) = p.get("preset").and_then(Value::as_str) {
        b = find_preset(s, name, cmd)?.brush.clone().picked_over(&s.tools.brush);
    }
    if let Some(patch) = p.get("brush").filter(|v| v.is_object()) {
        b = merge_brush(&b, patch, cmd)?;
    }
    if let Some(v) = num(p, "size") {
        b.resize_with_dual_brush(v.max(0.5));
    }
    // local-image: strokes drawn by hand on the canvas are joined with a spline (see
    // `BrushSettings::freehand`).
    b.freehand = flag(p, "freehand", false);
    if let Some(v) = num(p, "hardness") {
        b.hardness = v.clamp(0.0, 1.0);
    }
    if let Some(v) = num(p, "opacity") {
        b.opacity = v.clamp(0.0, 1.0);
    }
    if let Some(v) = num(p, "flow") {
        b.flow = v.clamp(0.0, 1.0);
    }
    if let Some(v) = num(p, "spacing") {
        b.spacing = v.clamp(0.01, 10.0);
    }
    if let Some(v) = num(p, "smoothing") {
        b.smoothing.amount = v.clamp(0.0, 1.0);
    }
    b.color = paint_color(s, p, color_param(cmd, p, "color", s.tools.foreground)?);
    b.background = paint_color(s, p, color_param(cmd, p, "background", s.tools.background)?);
    // local-image: the Clear painting mode erases, with the Eraser's rules.
    b.erase = flag(p, "erase", false) || b.paint_mode == photocraft_paint::brush::PaintMode::Clear;
    b.seed = match p.get("seed").and_then(Value::as_u64) {
        Some(v) => v,
        None => photocraft_paint::rng::seed_from_bytes(p.get("points").map(|v| v.to_string()).unwrap_or_default().as_bytes()),
    };
    validate_brush(&b, cmd)?;
    Ok(b)
}

fn layer_id(s: &Session, p: &Value) -> Result<photocraft_doc::LayerId> {
    match p.get("layer").and_then(Value::as_u64) {
        Some(id) => Ok(photocraft_doc::LayerId(id)),
        None => s.active().and_then(|d| d.active_layer).ok_or(EngineError::Other("no active layer".into())),
    }
}

fn damage_json(s: &mut Session, dmg: Rect) -> Value {
    if let Some(st) = s.active_mut() {
        st.last_damage = Some(dmg);
    }
    json!({ "damage": [dmg.x0, dmg.y0, dmg.width(), dmg.height()] })
}

/// The target layer (`None` for a channel), brush and zoom of a stroke. On a mask or channel the
/// eraser paints the background colour (Photoshop).
fn stroke_target(s: &Session, p: &Value, brush: BrushSettings) -> Result<(Option<photocraft_doc::LayerId>, BrushSettings, f32)> {
    let gray = is_mask_target(p) || crate::channel_cmds::is_channel_target(p);
    let id = if crate::channel_cmds::is_channel_target(p) { None } else { Some(layer_id(s, p)?) };
    let brush = if gray && brush.erase { BrushSettings { erase: false, color: brush.background, ..brush } } else { brush };
    Ok((id, brush, num(p, "zoom").unwrap_or(1.0)))
}

/// Erasing a layer with locked transparency (e.g. the Background) can't remove opacity, so it
/// paints the background colour instead (Photoshop).
fn erase_locked(brush: &mut BrushSettings, lock: bool, bg: [f32; 4]) {
    if brush.erase && lock {
        brush.erase = false;
        brush.color = bg;
    }
}

/// Stroke with a resolved brush onto the target layer (pixels or mask).
fn stroke_with(s: &mut Session, cmd: &str, p: &Value, label: &str, brush: BrushSettings, pts: Vec<StrokePoint>, auto_erase: bool) -> Result<Value> {
    let bg = brush.background;
    let fg = brush.color;
    let symmetry = s.active().and_then(|st| st.symmetry_path.clone());
    let (id, brush, zoom) = stroke_target(s, p, brush)?;
    // The live stroke the canvas drew, when it rendered exactly this stroke: its pixels.
    let live = s.live_commit.take().and_then(|l| l.result_for(s, cmd, p, id, &brush, zoom, &pts, auto_erase, symmetry.as_ref()));
    if live.is_some() {
        s.live_commits_reused += 1;
    }
    let (dmg, cut_short) = s.edit(label, |doc, _| {
        let sel = doc.selection.clone();
        let tones = Tones::picked_target(doc, p);
        let (surf, lock) = crate::channel_cmds::target_surface(doc, id, p)?;
        if let Some((done, damage, cut_short)) = live {
            *surf = done;
            return Ok((damage, cut_short));
        }
        let mut brush = brush;
        erase_locked(&mut brush, lock, bg);
        if auto_erase {
            apply_auto_erase(&mut brush, surf, pts.first(), tones.as_ref(), fg, bg);
        }
        let fmt = surf.format();
        let render = |pts: &[StrokePoint]| {
            let mut r = stroke_renderer(&brush, fmt, zoom);
            r.push(pts);
            r.finish();
            r
        };
        let pre = surf.clone();
        let mut original = render(&pts);
        let mirror = symmetry
            .as_ref()
            .map(|axis| axis.reflect_points(&pts))
            .filter(|reflected| crate::symmetry_cmds::SymmetryAxis::has_distinct_mirror(&pts, reflected))
            .map(|reflected| render(&reflected));
        let cut_short = original.budget_exhausted() || mirror.as_ref().is_some_and(StrokeRenderer::budget_exhausted);
        let damage = match &mirror {
            Some(mirror) => original.composite_union(mirror, &pre, surf, sel.as_ref(), lock),
            None => original.composite(&pre, surf, sel.as_ref(), lock, true),
        };
        Ok((damage, cut_short))
    })?;
    let mut r = damage_json(s, dmg);
    if cut_short {
        r["warnings"] = json!(["The stroke stopped early: it covers more brush area than one stroke may paint."]);
    }
    Ok(r)
}

/// A renderer for one pass (the stroke or its mirror) of a Brush, Eraser or Pencil stroke.
fn stroke_renderer(brush: &BrushSettings, fmt: photocraft_color::PixelFormat, zoom: f32) -> StrokeRenderer {
    let renderer = StrokeRenderer::new(brush, Some(fmt), zoom);
    #[cfg(test)]
    let renderer = match tests::DAB_AREA_BUDGET.get() {
        Some(pixels) => renderer.with_dab_area_budget(pixels),
        None => renderer,
    };
    renderer
}

/// Pencil Auto Erase: a stroke that starts on a pixel of the foreground colour paints the
/// background colour instead (Photoshop). `tones` turn the stored colours into picked ones.
fn apply_auto_erase(brush: &mut BrushSettings, surf: &Surface, start: Option<&StrokePoint>, tones: Option<&Tones>, fg: [f32; 4], bg: [f32; 4]) {
    let Some(p0) = start else { return };
    let start = [surf.rgba(p0.x.floor() as i32, p0.y.floor() as i32), fg];
    let [c, fg] = *picked_pixels(tones, &start) else { return };
    if c[3] > 0.0 && (0..3).all(|i| (c[i] - fg[i]).abs() < 1.5 / 255.0) {
        brush.color = bg;
    }
}

/// The Pencil's brush: the session brush made aliased (every pixel fully painted or untouched,
/// dabs on the pixel grid), hard and at full flow, with the options-bar mode.
fn pencil_brush(s: &Session, p: &Value) -> Result<BrushSettings> {
    let mut brush = with_blend_mode(resolve_brush(s, p, "paint.pencil")?, p);
    brush.aliased = true;
    if num(p, "hardness").is_none() {
        brush.hardness = 1.0;
    }
    if num(p, "flow").is_none() {
        brush.flow = 1.0;
    }
    Ok(brush)
}

/// Applies the options-bar blend `mode` to a brush. `"mode"` accepts any blend-mode name
/// (normal|multiply|screen|…). The Eraser has no blend mode in Photoshop, so it is forced to Normal.
fn with_blend_mode(mut b: BrushSettings, p: &Value) -> BrushSettings {
    use photocraft_paint::brush::PaintMode;
    if b.erase {
        b.mode = photocraft_color::BlendMode::Normal;
    } else if let Some(name) = p.get("mode").and_then(Value::as_str) {
        // local-image: "behind" and "clear" are painting modes, not blend modes.
        match name.to_ascii_lowercase().as_str() {
            "behind" => (b.mode, b.paint_mode) = (photocraft_color::BlendMode::Normal, PaintMode::Behind),
            "clear" => (b.mode, b.paint_mode, b.erase) = (photocraft_color::BlendMode::Normal, PaintMode::Clear, true),
            _ => {
                if let Some(m) = crate::commands::blend_from_str(name) {
                    (b.mode, b.paint_mode) = (m, PaintMode::Blend);
                }
            }
        }
    }
    b
}

/// A finished live stroke still targets its original validated raster when the user has
/// selected another layer during its deferred commit. No document edit may have intervened.
pub(crate) fn paintable_or_live(s: &Session) -> std::result::Result<(), String> {
    if let Some(l) = &s.live_commit
        && let Some(st) = s.active()
        && l.revision == st.revision
        && std::ptr::eq(l.base.as_ptr(), std::sync::Arc::as_ptr(&st.doc))
    {
        return Ok(());
    }
    has_paintable(s)
}

/// `paint.stroke`: the Brush (and Eraser) tool.
pub fn paint_stroke(s: &mut Session, p: &Value) -> Result<Value> {
    let pts = parse_points(p, "paint.stroke")?;
    let brush = with_blend_mode(resolve_brush(s, p, "paint.stroke")?, p);
    let label = if brush.erase { "Eraser" } else { "Brush Tool" };
    stroke_with(s, "paint.stroke", p, label, brush, pts, false)
}

/// Splits only CPU pixel work on the existing global pool, using the frozen compute budget
/// supplied by the canvas. Coordinating channels and repaint callbacks remain on its OS thread.
#[derive(Debug)]
struct LiveExecutor {
    threads: usize,
}
impl photocraft_paint::render::StrokeExecutor for LiveExecutor {
    fn rows(&self, out: &mut [f32], depth: Option<&mut [f32]>, width: usize, row: &photocraft_paint::render::RasterRow<'_>) {
        use rayon::prelude::*;
        let rows = out.len() / width;
        let band = rows.div_ceil(self.threads).max(1);
        let pixels = width * band;
        match depth {
            Some(depth) => out.par_chunks_mut(pixels).zip(depth.par_chunks_mut(pixels)).enumerate().for_each(|(i, (o, d))| {
                for (y, (o, d)) in o.chunks_mut(width).zip(d.chunks_mut(width)).enumerate() {
                    row(i * band + y, o, Some(d));
                }
            }),
            None => out.par_chunks_mut(pixels).enumerate().for_each(|(i, o)| {
                for (y, o) in o.chunks_mut(width).enumerate() {
                    row(i * band + y, o, None);
                }
            }),
        }
    }
    fn coverage(&self, tasks: &mut [photocraft_paint::render::CoverageTask<'_>]) {
        use rayon::prelude::*;
        let band = tasks.len().div_ceil(self.threads).max(1);
        tasks.par_chunks_mut(band).for_each(|tasks| tasks.iter_mut().for_each(photocraft_paint::render::CoverageTask::run));
    }
    fn composite(
        &self,
        plan: &photocraft_paint::render::LiveCompositePlan,
        pre: &Surface,
        target: &mut Surface,
        selection: Option<&Surface>,
        lock: bool,
    ) -> Rect {
        use rayon::prelude::*;
        let mut jobs = plan.jobs(target);
        let band = jobs.len().div_ceil(self.threads).max(1);
        jobs.par_chunks_mut(band).for_each(|jobs| {
            for job in jobs {
                plan.run(job, pre, selection, lock);
            }
        });
        target.put_tiles(jobs.into_iter().map(photocraft_paint::render::CompositeTile::into_tile));
        plan.damage()
    }
}

/// A `paint.stroke` rendered while it is drawn, onto a copy of the active document, so the canvas
/// shows the real dabs before the stroke commits. Committing the same params and points with
/// `"seed": live.seed` gives the same pixels.
#[derive(Clone)]
pub struct LiveStroke {
    /// The active document with the stroke so far.
    pub doc: std::sync::Arc<photocraft_doc::Document>,
    /// Jitter seed to pass to `paint.stroke`.
    pub seed: u64,
    renderer: StrokeRenderer,
    mirror: Option<(crate::symmetry_cmds::SymmetryAxis, StrokeRenderer)>,
    mirror_distinct: bool,
    pre: Surface,
    sel: Option<Surface>,
    lock: bool,
    layer: Option<photocraft_doc::LayerId>,
    params: Value,
    /// Where the doc shows the stroke's end as finishing it would draw it (see `push`).
    tail: Rect,
    // What the commit must match to reuse the pixels (see `Session::prepare_live_commit`).
    cmd: &'static str,
    /// The document and revision the stroke started from.
    base: std::sync::Weak<photocraft_doc::Document>,
    revision: u64,
    /// The brush as `stroke_target` gave it (before locked transparency or Auto Erase).
    brush: BrushSettings,
    zoom: f32,
    auto_erase: bool,
    symmetry: Option<crate::symmetry_cmds::SymmetryAxis>,
    /// Every point rendered so far.
    points: Vec<StrokePoint>,
    /// The damage rect the commit returns for the stroke so far.
    final_damage: Rect,
}

impl LiveStroke {
    pub fn uses_build_up(&self) -> bool {
        self.cmd == "paint.stroke" && self.brush.build_up
    }

    /// Use the host compute budget for disjoint pixel work on a disposable preview worker.
    pub fn set_worker_budget(&mut self, threads: usize) {
        let executor = std::sync::Arc::new(LiveExecutor { threads: threads.max(1) });
        self.renderer.set_executor(executor.clone());
        if let Some((_, mirror)) = &mut self.mirror {
            mirror.set_executor(executor);
        }
    }

    /// Interrupt a disposable preview worker without joining it on the UI thread.
    pub fn set_cancel_flag(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.renderer.set_cancel_flag(flag.clone());
        if let Some((_, mirror)) = &mut self.mirror {
            mirror.set_cancel_flag(flag);
        }
    }

    /// Bind explicit release-time settings to this preview when they describe the same pixels.
    /// The resolved brush, target and geometry must match; points are checked by the commit.
    /// This freezes queued commands without forcing a full rerender for equivalent parameters.
    pub fn bind_commit_params(&mut self, s: &Session, cmd: &str, p: &Value) -> Result<bool> {
        if self.cmd != cmd {
            return Ok(false);
        }
        let brush = if cmd == "paint.pencil" { pencil_brush(s, p)? } else { with_blend_mode(resolve_brush(s, p, cmd)?, p) };
        let (layer, brush, zoom) = stroke_target(s, p, brush)?;
        let st = s.active().ok_or(EngineError::NoDocument)?;
        fn rest(v: &Value) -> Option<Vec<(&String, &Value)>> {
            v.as_object().map(|o| o.iter().filter(|(k, _)| !matches!(k.as_str(), "points" | "seed" | "brush" | "color" | "background" | "layer")).collect())
        }
        let same = self.revision == st.revision
            && std::ptr::eq(self.base.as_ptr(), std::sync::Arc::as_ptr(&st.doc))
            && self.layer == layer
            && self.brush == brush
            && self.zoom.to_bits() == zoom.to_bits()
            && self.symmetry.as_ref() == st.symmetry_path.as_ref()
            && self.auto_erase == (cmd == "paint.pencil" && flag(p, "autoErase", false))
            && rest(&self.params) == rest(p);
        if same {
            self.params = p.clone();
        }
        Ok(same)
    }

    /// Start from `paint.stroke` params; their `points` are rendered.
    pub fn begin(s: &Session, p: &Value) -> Result<Self> {
        Self::begin_with(s, "paint.stroke", p)
    }

    /// Start a live stroke of `cmd`: `paint.stroke` (the Brush and Eraser) or `paint.pencil`.
    /// Committing `cmd` with the same params and `"seed": live.seed` gives the same pixels.
    pub fn begin_with(s: &Session, cmd: &str, p: &Value) -> Result<Self> {
        let mut live = Self::begin_unpainted(s, cmd, p)?;
        live.push(&parse_points(p, cmd)?)?;
        Ok(live)
    }

    /// Prepare a stroke without rasterizing its input. The interactive canvas can transfer this
    /// state to a named worker; its first `push` must include `p`'s points in their original order.
    pub fn begin_unpainted(s: &Session, cmd: &str, p: &Value) -> Result<Self> {
        has_paintable(s).map_err(EngineError::Other)?;
        let pts = parse_points(p, cmd)?;
        let pencil = match cmd {
            "paint.stroke" => false,
            "paint.pencil" => true,
            other => return Err(bad(other, "live strokes are `paint.stroke` or `paint.pencil`")),
        };
        let brush = if pencil { pencil_brush(s, p)? } else { with_blend_mode(resolve_brush(s, p, cmd)?, p) };
        let (seed, fg) = (brush.seed, brush.color);
        let (layer, mut brush, zoom) = stroke_target(s, p, brush)?;
        let committed_brush = brush.clone();
        let st = s.active().ok_or(EngineError::NoDocument)?;
        let (base, revision, symmetry) = (std::sync::Arc::downgrade(&st.doc), st.revision, st.symmetry_path.clone());
        let mut doc = (*st.doc).clone();
        let sel = doc.selection.clone();
        let tones = Tones::picked_target(&doc, p);
        let (surf, lock) = crate::channel_cmds::target_surface(&mut doc, layer, p)?;
        let brush_background = brush.background;
        erase_locked(&mut brush, lock, brush_background);
        let auto_erase = pencil && flag(p, "autoErase", false);
        if auto_erase {
            apply_auto_erase(&mut brush, surf, pts.first(), tones.as_ref(), fg, brush_background);
        }
        let renderer = stroke_renderer(&brush, surf.format(), zoom);
        let mirror = symmetry.clone().map(|axis| (axis, stroke_renderer(&brush, surf.format(), zoom)));
        let pre = surf.clone();
        let live = Self {
            doc: std::sync::Arc::new(doc),
            seed,
            renderer,
            mirror,
            mirror_distinct: false,
            pre,
            sel,
            lock,
            layer,
            params: p.clone(),
            tail: Rect::EMPTY,
            cmd: if pencil { "paint.pencil" } else { "paint.stroke" },
            base,
            revision,
            brush: committed_brush,
            zoom,
            auto_erase,
            symmetry,
            points: Vec::new(),
            final_damage: Rect::EMPTY,
        };
        Ok(live)
    }

    /// The target's pixels, the damage rect and whether the dab-area budget cut the stroke short,
    /// as committing `cmd` with `p` would produce them, when that commit is exactly this stroke on
    /// the document it started from (see [`Session::prepare_live_commit`]); `None` otherwise.
    #[allow(clippy::too_many_arguments)]
    fn result_for(
        self,
        s: &Session,
        cmd: &str,
        p: &Value,
        layer: Option<photocraft_doc::LayerId>,
        brush: &BrushSettings,
        zoom: f32,
        pts: &[StrokePoint],
        auto_erase: bool,
        symmetry: Option<&crate::symmetry_cmds::SymmetryAxis>,
    ) -> Option<(Surface, Rect, bool)> {
        let st = s.active()?;
        // Everything but the points and the seed (the brush comparison covers the seed).
        fn rest(v: &Value) -> Option<Vec<(&String, &Value)>> {
            v.as_object().map(|o| o.iter().filter(|(k, _)| *k != "points" && *k != "seed").collect())
        }
        let same = self.cmd == cmd
            && st.revision == self.revision
            && self.base.strong_count() > 0
            && std::ptr::eq(self.base.as_ptr(), std::sync::Arc::as_ptr(&st.doc))
            && self.layer == layer
            && self.zoom.to_bits() == zoom.to_bits()
            && self.auto_erase == auto_erase
            && self.symmetry.as_ref() == symmetry
            && self.brush == *brush
            && self.points.as_slice() == pts
            && rest(&self.params) == rest(p);
        if !same {
            return None;
        }
        let damage = self.final_damage;
        let mirror_cut_short = self.mirror_distinct && self.mirror.as_ref().is_some_and(|(_, m)| m.budget_exhausted());
        let cut_short = self.renderer.budget_exhausted() || mirror_cut_short;
        let (layer, params) = (self.layer, self.params);
        let mut doc = std::sync::Arc::unwrap_or_clone(self.doc);
        let (surf, _) = crate::channel_cmds::target_surface(&mut doc, layer, &params).ok()?;
        Some((std::mem::replace(surf, Surface::new(photocraft_color::PixelFormat::GRAY8)), damage, cut_short))
    }

    /// Everything the stroke has touched so far.
    pub fn bounds(&self) -> Rect {
        let bounds = self.renderer.bounds().union(&self.tail);
        if self.mirror_distinct { self.mirror.as_ref().map_or(bounds, |(_, renderer)| bounds.union(&renderer.bounds())) } else { bounds }
    }

    /// Render more points; returns the rectangle that changed. The doc shows the stroke as
    /// committing it now would: with smoothing, the brush lags behind the pointer and catches up
    /// when the stroke ends, so that catch-up tail is drawn too (and redrawn on every step), and
    /// nothing new appears on release.
    ///
    /// Invalid coordinates reject the whole batch without changing the preview (upstream c88dbd26).
    pub fn push(&mut self, pts: &[StrokePoint]) -> Result<Rect> {
        check_coords(pts, self.cmd)?;
        self.points.extend_from_slice(pts);
        self.renderer.push(pts);
        if let Some((axis, mirror)) = &mut self.mirror {
            let reflected = axis.reflect_points(pts);
            self.mirror_distinct |= crate::symmetry_cmds::SymmetryAxis::has_distinct_mirror(pts, &reflected);
            mirror.push(&reflected);
        }
        let (surf, _) = crate::channel_cmds::target_surface(std::sync::Arc::make_mut(&mut self.doc), self.layer, &self.params)?;
        if let (true, Some((_, mirror))) = (self.mirror_distinct, &mut self.mirror) {
            // Preview the finished strokes through one coverage buffer, as the commit composites
            // them (shared axis pixels receive the brush opacity once), redrawing only what
            // changed since the last step.
            let (damage, tail, done) = self.renderer.composite_union_live(mirror, &self.pre, surf, self.sel.as_ref(), self.lock, self.tail);
            self.final_damage = done;
            self.tail = tail;
            return Ok(damage);
        }
        let (damage, tail, done) = self.renderer.composite_live(&self.pre, surf, self.sel.as_ref(), self.lock, self.tail);
        self.final_damage = done;
        self.tail = tail;
        Ok(damage)
    }
}

fn pencil(s: &mut Session, p: &Value) -> Result<Value> {
    let pts = parse_points(p, "paint.pencil")?;
    let brush = pencil_brush(s, p)?;
    let label = if brush.erase { "Eraser" } else { "Pencil" };
    stroke_with(s, "paint.pencil", p, label, brush, pts, flag(p, "autoErase", false))
}

fn pct(p: &Value, k: &str, d: f32) -> f32 {
    num(p, k).unwrap_or(d).clamp(0.0, 100.0) / 100.0
}

fn mixer_brush(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "paint.mixerBrush";
    let pts = parse_points(p, cmd)?;
    let brush = resolve_brush(s, p, cmd)?;
    // The brush's Mixer Brush options, overridden by the scalar params.
    let bm = &brush.mixer;
    let m = MixerSettings {
        wet: pct(p, "wet", bm.wet * 100.0),
        load: pct(p, "load", bm.load * 100.0),
        mix: pct(p, "mix", bm.mix * 100.0),
        flow: pct(p, "flow", bm.flow * 100.0),
        sample_all_layers: flag(p, "sampleAllLayers", bm.sample_all_layers),
    };
    let sample_all = m.sample_all_layers;
    let (clean, load_after) = (flag(p, "cleanAfterStroke", true), flag(p, "loadAfterStroke", true));
    let mut state = s.tools.mixer.clone();
    if load_after || state.reservoir.is_none() {
        state.load(brush.color);
    }
    let id = if crate::channel_cmds::is_channel_target(p) { None } else { Some(layer_id(s, p)?) };
    let stroke = Stroke { brush, points: pts };
    let dmg = s.edit("Mixer Brush", |doc, _| {
        let sel = doc.selection.clone();
        let sample = if sample_all {
            let ds = photocraft_paint::dabs(&stroke);
            let ctx = photocraft_paint::BrushContext::new(&stroke.brush);
            let area = ds.iter().fold(Rect::EMPTY, |r, d| r.union(&ctx.dab_rect(d, false)));
            let buf = photocraft_compose::render(doc, area);
            let mut surf = Surface::new(photocraft_color::PixelFormat::RGBA32F);
            let flat: Vec<f32> = buf.px.iter().flatten().copied().collect();
            if !area.is_empty() {
                surf.write_region(area, &flat);
            }
            Some(surf)
        } else {
            None
        };
        let (surf, lock) = crate::channel_cmds::target_surface(doc, id, p)?;
        apply_mixer_stroke(surf, sample.as_ref(), &stroke, &m, &mut state, sel.as_ref(), lock).map_err(|e| bad(cmd, e.to_string()))
    })?;
    if clean {
        state.clean();
    }
    s.tools.mixer = state;
    Ok(damage_json(s, dmg))
}

fn color_replacement(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "paint.colorReplacement";
    let pts = parse_points(p, cmd)?;
    let brush = resolve_brush(s, p, cmd)?;
    fn parse<T: serde::de::DeserializeOwned>(p: &Value, cmd: &str, k: &str) -> Result<Option<T>> {
        p.get(k).cloned().map(serde_json::from_value).transpose().map_err(|e| bad(cmd, format!("`{k}`: {e}")))
    }
    let rs = ReplaceSettings {
        mode: parse(p, cmd, "mode")?.unwrap_or(ReplaceMode::Color),
        sampling: parse(p, cmd, "sampling")?.unwrap_or(Sampling::Continuous),
        limits: parse(p, cmd, "limits")?.unwrap_or(Limits::Contiguous),
        tolerance: pct(p, "tolerance", 30.0),
        anti_alias: flag(p, "antiAlias", true),
        color: brush.color,
        background: paint_color(s, &Value::Null, s.tools.background),
    };
    let id = layer_id(s, p)?;
    let stroke = Stroke { brush, points: pts };
    let dmg = s.edit("Color Replacement", |doc, _| {
        let sel = doc.selection.clone();
        let lock = doc.effective_locks(id).transparency;
        let tones = Tones::picked(doc);
        let surf = paint_surface(doc, id, &json!({}))?;
        with_tone(tones.as_ref(), |compare| apply_color_replacement_by(surf, &stroke, &rs, compare, sel.as_ref(), lock)).map_err(|e| bad(cmd, e.to_string()))
    })?;
    Ok(damage_json(s, dmg))
}

fn brush_json(b: &BrushSettings) -> Value {
    serde_json::to_value(b).unwrap_or(Value::Null)
}

fn presets_list(s: &mut Session, p: &Value) -> Result<Value> {
    let full = flag(p, "full", false);
    Ok(json!({
        "presets": s.tools.presets.iter().map(|pr| {
            let mut v = json!({
                "name": pr.name,
                "builtin": pr.builtin,
                "size": pr.brush.size,
                "hardness": pr.brush.hardness,
                "tip": match &pr.brush.tip { TipShape::Round => "round", TipShape::Sampled(_) => "sampled" },
            });
            if full {
                v["brush"] = brush_json(&pr.brush);
            }
            v
        }).collect::<Vec<_>>()
    }))
}

fn name_param(p: &Value, cmd: &str) -> Result<String> {
    crate::brush_preset_cmds::text(p, "name", cmd)
}

fn upsert(s: &mut Session, preset: BrushPreset) {
    match s.tools.presets.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&preset.name)) {
        Some(x) => *x = preset,
        None => s.tools.presets.push(preset),
    }
    s.brush_presets_changed();
}

fn presets_save(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.presets.save";
    let name = name_param(p, cmd)?;
    let brush = match p.get("brush").filter(|v| v.is_object()) {
        Some(patch) => merge_brush(&s.tools.brush, patch, cmd)?,
        None => s.tools.brush.clone(),
    };
    upsert(s, BrushPreset { name: name.clone(), brush, builtin: false, group: String::new() });
    Ok(json!({ "name": name, "count": s.tools.presets.len() }))
}

fn presets_delete(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.presets.delete";
    let name = name_param(p, cmd)?;
    let before = s.tools.presets.len();
    s.tools.presets.retain(|x| !x.name.eq_ignore_ascii_case(&name));
    if s.tools.presets.len() == before {
        return Err(bad(cmd, format!("no brush preset named `{name}`")));
    }
    s.brush_presets_changed();
    Ok(json!({ "count": s.tools.presets.len() }))
}

fn has_selection_and_pixels(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document")?;
    if d.doc.selection.is_none() {
        return Err("no selection".into());
    }
    let l = d.active_layer.and_then(|id| d.doc.layer(id)).ok_or("no active layer")?;
    if matches!(l.content, LayerContent::Raster(_)) { Ok(()) } else { Err("active layer is not a pixel layer".into()) }
}

/// Largest sampled tip side (like Photoshop's 5000 px limit, kept smaller for preset size).
pub const MAX_TIP: u32 = 2500;

fn define_from_selection(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.defineFromSelection";
    let name = name_param(p, cmd)?;
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let sel = d.doc.selection.as_ref().ok_or_else(|| bad(cmd, "no selection"))?;
    let id = d.active_layer.ok_or(EngineError::Other("no active layer".into()))?;
    let surf = d.doc.layer(id).and_then(|l| l.surface()).ok_or_else(|| bad(cmd, "not a pixel layer"))?;
    let area = sel.content_bounds().intersect(&d.doc.bounds());
    if area.is_empty() {
        return Err(bad(cmd, "the selection is empty"));
    }
    // Paint amount = darkness × alpha × selection (black = full paint, like Photoshop).
    let (w, h) = (area.width() as usize, area.height() as usize);
    // The sampled tip and the selection mask are each a buffer over the whole selection; a large
    // selection must fail with an error instead of aborting the process.
    let len = w.checked_mul(h).ok_or_else(|| bad(cmd, "the selection is too large"))?;
    let mut v = crate::allocation::filled(len, 0.0, "defining a brush from the selection")?;
    let sc = sel.channels();
    let sv = crate::allocation::read_region(sel, area, "defining a brush from the selection")?;
    let tones = Tones::picked(&d.doc);
    for y in 0..h {
        let row: Vec<_> = (0..w).map(|x| surf.rgba(area.x0 + x as i32, area.y0 + y as i32)).collect();
        for (x, c) in picked_pixels(tones.as_ref(), &row).iter().enumerate() {
            let l = photocraft_color::blend::lum([c[0], c[1], c[2]]);
            v[y * w + x] = ((1.0 - l) * c[3] * sv[(y * w + x) * sc]).clamp(0.0, 1.0);
        }
    }
    // Crop to the painted extent.
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if v[y * w + x] > 1e-4 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return Err(bad(cmd, "the selected pixels contain no paint (all white or transparent)"));
    }
    let (tw, th) = ((x1 - x0) as u32, (y1 - y0) as u32);
    if tw.max(th) > MAX_TIP {
        return Err(bad(cmd, format!("selection too large for a brush tip ({tw}×{th}; max {MAX_TIP} px)")));
    }
    let mut data = Vec::with_capacity((tw * th) as usize);
    for y in y0..y1 {
        data.extend_from_slice(&v[y * w + x0..y * w + x1]);
    }
    let tip = GrayTile::from_f32(tw, th, &data);
    let brush = BrushSettings { tip: TipShape::Sampled(tip), size: tw.max(th) as f32, spacing: 0.25, pressure_size: false, ..BrushSettings::default() };
    upsert(s, BrushPreset { name: name.clone(), brush: brush.clone(), builtin: false, group: String::new() });
    s.tools.brush = brush;
    Ok(json!({ "name": name, "width": tw, "height": th }))
}

pub(crate) fn set_brush(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "tools.setBrush";
    let mut b = s.tools.brush.clone();
    if let Some(name) = p.get("preset").and_then(Value::as_str) {
        b = find_preset(s, name, cmd)?.brush.clone().picked_over(&s.tools.brush);
    }
    if flag(p, "reset", false) {
        b = BrushSettings::default();
    }
    let mut patch = p.clone();
    if let Some(o) = patch.as_object_mut() {
        for k in ["preset", "reset", "coalesce"] {
            o.remove(k);
        }
        if let Some(inner) = o.remove("brush") {
            let tmp = merge_brush(&b, &inner, cmd)?;
            // Before the second merge: a non-finite value would serialise as `null` there and be
            // reported as a type error instead of naming the value (#977).
            validate_brush(&tmp, cmd)?;
            b = tmp;
        }
    }
    b = merge_brush(&b, &patch, cmd)?;
    validate_brush(&b, cmd)?;
    let before = std::mem::replace(&mut s.tools.brush, b);
    // A coalesced gesture (one slider drag) journals as one call: remember the brush it started from.
    let key = p.get("coalesce").and_then(Value::as_str).filter(|_| p.get("preset").is_none() && p.get("reset").is_none());
    let continuing = |s: &Session, k: &str| {
        s.tools.brush_gesture.as_ref().is_some_and(|(g, _)| g == k)
            && s.journal.last().is_some_and(|(id, lp)| id == cmd && lp.get("coalesce").and_then(Value::as_str) == Some(k))
    };
    match key {
        Some(k) if continuing(s, k) => {}
        Some(k) => s.tools.brush_gesture = Some((k.to_string(), before)),
        None => s.tools.brush_gesture = None,
    }
    Ok(brush_json(&s.tools.brush))
}

/// The brush as JSON with the bitmaps (sampled tips, pattern tiles) that `skip` names replaced by
/// placeholders: they can be megabytes of base64, and skipped ones are equal on both sides.
fn light_json(b: &BrushSettings, skip: (bool, bool, bool)) -> Value {
    let mut c = b.clone();
    if skip.0 {
        c.tip = TipShape::Round;
    }
    if skip.1 {
        c.dual_brush.tip = TipShape::Round;
    }
    if skip.2 {
        c.texture.pattern = photocraft_paint::Pattern::default();
    }
    serde_json::to_value(&c).unwrap_or(Value::Null)
}

/// Fields of `new` that differ from `old`, nested objects diffed key by key: the minimal
/// `tools.setBrush` `brush` patch that turns `old` into `new` (`{}` when nothing changed).
pub fn brush_patch(old: &BrushSettings, new: &BrushSettings) -> Value {
    let skip = (old.tip == new.tip, old.dual_brush.tip == new.dual_brush.tip, old.texture.pattern == new.texture.pattern);
    fn diff(a: &Value, b: &Value) -> Option<Value> {
        match (a, b) {
            (Value::Object(ao), Value::Object(bo)) => {
                let mut out = serde_json::Map::new();
                for (k, bv) in bo {
                    match ao.get(k) {
                        Some(av) => {
                            if let Some(d) = diff(av, bv) {
                                out.insert(k.clone(), d);
                            }
                        }
                        None => {
                            out.insert(k.clone(), bv.clone());
                        }
                    }
                }
                (!out.is_empty()).then_some(Value::Object(out))
            }
            // Enums with payloads (tips, patterns) are replaced whole.
            _ => (a != b).then(|| b.clone()),
        }
    }
    diff(&light_json(old, skip), &light_json(new, skip)).unwrap_or_else(|| json!({}))
}

/// Journal hook ([`Session::execute`]): consecutive `tools.setBrush` calls with the same
/// `coalesce` key (one drag in the options bar or the Brush Settings panel) are one journal
/// entry, the patch from the brush before the gesture to the brush now. Returns true when the
/// call was folded into the previous entry.
pub fn coalesce_journal(s: &mut Session, id: &str, params: &Value) -> bool {
    if id != "tools.setBrush" {
        return false;
    }
    let Some(key) = params.get("coalesce").and_then(Value::as_str) else { return false };
    let Some((gk, start)) = s.tools.brush_gesture.as_ref() else { return false };
    if gk != key {
        return false;
    }
    let patch = brush_patch(start, &s.tools.brush);
    match s.journal.last_mut() {
        Some((last, lp)) if last == id && lp.get("coalesce").and_then(Value::as_str) == Some(key) => {
            *lp = json!({ "brush": patch, "coalesce": key });
            true
        }
        _ => false,
    }
}

macro_rules! spec {
    ($id:literal, $label:literal, $params:literal, $en:expr, $run:expr, $journal:expr) => {
        CommandSpec { id: $id, label: $label, menu: &[], shortcut: None, params: $params, enabled: $en, run: $run, journal: $journal }
    };
}

/// Brush command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!(
            "paint.pencil",
            "Pencil",
            r##"{"points":[[x,y,pressure?,tiltX?,tiltY?,rotation?,timeMs?,wheel?],…],"brush":{…}?,"preset":name?,"size":0.5..5000 px?,"opacity":0..1?,"color":"#rrggbb"?=foreground,"mode":"normal|multiply|screen|…"="normal","erase":bool?,"autoErase":bool=false,"seed":u64?,"target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target}"##,
            paintable_or_live,
            pencil,
            true
        ),
        spec!(
            "paint.mixerBrush",
            "Mixer Brush",
            r##"{"points":[…],"brush":{…}?,"preset":name?,"size":0.5..5000 px?,"wet":0..100=brush.mixer.wet,"load":0..100=brush.mixer.load,"mix":0..100=brush.mixer.mix,"flow":0..100=brush.mixer.flow,"color":"#rrggbb"?=foreground,"sampleAllLayers":bool=brush.mixer.sampleAllLayers,"cleanAfterStroke":bool=true,"loadAfterStroke":bool=true,"seed":u64?}"##,
            has_paintable,
            mixer_brush,
            true
        ),
        spec!(
            "paint.colorReplacement",
            "Color Replacement",
            r##"{"points":[…],"brush":{…}?,"size":px?,"mode":"hue|saturation|color|luminosity"="color","sampling":"continuous|once|backgroundSwatch"="continuous","limits":"contiguous|discontiguous|findEdges"="contiguous","tolerance":0..100=30,"antiAlias":bool=true,"color":"#rrggbb"?=foreground,"seed":u64?}"##,
            crate::commands::has_paintable,
            color_replacement,
            true
        ),
        spec!("brush.presets.list", "List Brush Presets", r##"{"full":bool=false}"##, always, presets_list, false),
        spec!("brush.presets.save", "Save Brush Preset", r##"{"name":string,"brush":{…BrushSettings}?=current brush}"##, always, presets_save, true),
        spec!("brush.presets.delete", "Delete Brush Preset", r##"{"name":string}"##, always, presets_delete, true),
        spec!("brush.defineFromSelection", "Define Brush Preset…", r##"{"name":string}"##, has_selection_and_pixels, define_from_selection, true),
        spec!("brush.get", "Get Brush", "{}", always, |s, _| Ok(brush_json(&s.tools.brush)), false),
        spec!("tools.setBrush", "Set Brush", r##"{"preset":name?,"reset":bool?,…BrushSettings fields (camelCase, deep-merged)}"##, always, set_brush, true),
    ]
}

#[cfg(test)]
mod tests;
