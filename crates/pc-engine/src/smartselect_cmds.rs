//! Smart selection commands: Quick Selection, Object Selection, Select Subject, Select and Mask
//! (Refine Edge) and Focus Area. The algorithms live in `photocraft_algo::segment` and
//! `photocraft_algo::matting`; these commands pick the pixels to analyse (active layer or
//! composite), run them, and store the result as the selection (or a mask / new layer).

use std::sync::Arc;

use li_matte::RefineParams;
use photocraft_algo::matting;
use photocraft_algo::segment::{Sampler, SurfaceSampler, focus, grabcut, quick, subject};
use photocraft_algo::selection::{Region, SelectionMode, combine_region};
use photocraft_doc::{Document, Layer, LayerContent, LayerId, LayerMask};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::linear_light::{Tones, picked_pixels};
use crate::{EngineError, Result, Session};
use lightcraft_sysmem::JobCtl;

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}
fn has_selection(s: &Session) -> std::result::Result<(), String> {
    s.active().filter(|d| d.doc.selection.is_some()).map(|_| ()).ok_or_else(|| "no selection".into())
}

fn f(p: &Value, k: &str, d: f32) -> f32 {
    p.get(k).and_then(Value::as_f64).map_or(d, |v| v as f32)
}
fn b(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}
fn mode(p: &Value, default: &str) -> SelectionMode {
    let m = p.get("mode").and_then(Value::as_str).unwrap_or(default);
    SelectionMode::parse(if m == "new" { "replace" } else { m })
}
fn bad(cmd: &str, msg: &str) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

/// Composite of all visible layers.
/// Samples a layer's surface, or the composite (`None`), in the values a picker shows.
struct DocSampler<'a> {
    doc: &'a Document,
    surface: Option<&'a Surface>,
    tones: Option<Tones>,
}

impl Sampler for DocSampler<'_> {
    fn rgba(&self, r: Rect) -> Vec<[f32; 4]> {
        let px = self.surface.map_or_else(|| photocraft_compose::render(self.doc, r).px, |s| SurfaceSampler(s).rgba(r));
        if self.tones.is_some() { picked_pixels(self.tones.as_ref(), &px).into_owned() } else { px }
    }
}

/// Runs `f` with a sampler over the active layer (or the composite with `all_layers`, or when the
/// active layer has no pixels).
fn with_sampler<R>(s: &Session, all_layers: bool, f: impl FnOnce(&dyn Sampler, &Document) -> R) -> Result<R> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    Ok(with_doc_sampler(&d.doc, d.active_layer, all_layers, f))
}

/// Runs `f` with a sampler over `layer`'s pixels in `doc` (or the composite with `all_layers`, or
/// when the layer has no pixels).
pub(crate) fn with_doc_sampler<R>(doc: &Document, layer: Option<LayerId>, all_layers: bool, f: impl FnOnce(&dyn Sampler, &Document) -> R) -> R {
    let surface = layer.filter(|_| !all_layers).and_then(|id| doc.layer(id)).and_then(Layer::surface);
    f(&DocSampler { doc, surface, tones: Tones::picked(doc) }, doc)
}

/// Stores `region` combined with the current selection by `m` as one history step.
fn apply(s: &mut Session, label: &str, region: Option<Region>, m: SelectionMode) -> Result<Value> {
    apply_dropping(s, label, region, m, None)
}

/// [`apply`]; with `layer`, the selection it leaves also loses that layer's fully transparent
/// pixels ([`drop_transparent`]).
fn apply_dropping(s: &mut Session, label: &str, region: Option<Region>, m: SelectionMode, layer: Option<LayerId>) -> Result<Value> {
    if region.is_none() && matches!(m, SelectionMode::Add | SelectionMode::Subtract) {
        // Nothing found: leave the selection (and history) alone.
        let selected = s.active().ok_or(EngineError::NoDocument)?.doc.selection.is_some();
        return Ok(json!({ "selected": selected, "changed": false }));
    }
    let bbox = region.as_ref().map(|r| r.bbox);
    let selected = s.edit(label, |doc, _| {
        let out = combine_region(doc.selection.as_ref(), region.as_ref(), m);
        doc.selection = match layer.and_then(|id| doc.layer(id)) {
            Some(l) => out.and_then(|sel| drop_transparent(l, sel)),
            None => out,
        };
        Ok(doc.selection.is_some())
    })?;
    Ok(json!({ "selected": selected, "changed": true, "bounds": bbox.map(|r| [r.x0, r.y0, r.width() as i32, r.height() as i32]) }))
}

/// `sel` without the pixels that are fully transparent on `layer`, for a pixel or type layer
/// (Quick Selection with Sample All Layers off, #12919). Other layers (smart objects, shapes,
/// fills, groups; not measured) leave it as it is.
///
/// Works through the selection's own tiles, so two small pieces far apart don't read the whole
/// box around them.
fn drop_transparent(layer: &Layer, sel: photocraft_raster::Surface) -> Option<photocraft_raster::Surface> {
    let surf = match layer.content {
        LayerContent::Raster(_) | LayerContent::Text(_) => layer.surface(),
        _ => None,
    };
    let Some(surf) = surf else { return Some(sel) };
    let mut out = photocraft_raster::Surface::new(photocraft_color::PixelFormat::GRAY8);
    for (tc, _) in sel.tiles() {
        let rect = tc.rect();
        let mask = SurfaceSampler(surf).rgba(rect).iter().map(|p| if p[3] > 0.0 { 255 } else { 0 }).collect();
        if let Some(mut kept) = combine_region(Some(&sel), Some(&Region { bbox: rect, mask }), SelectionMode::Intersect) {
            out.put_tiles(kept.take_tiles(rect));
        }
    }
    (out.tile_count() > 0).then_some(out)
}

fn points(p: &Value) -> Vec<(f32, f32)> {
    p.get("points")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|q| Some((q.get(0)?.as_f64()? as f32, q.get(1)?.as_f64()? as f32))).collect())
        .unwrap_or_default()
}

/// Auto-Enhance for Quick Selection: a light edge refinement that flows the edge towards image
/// edges and removes blockiness.
const ENHANCE: RefineParams = RefineParams { radius: 4.0, smart_radius: true, smooth: 15.0, feather: 0.0, contrast: 25.0, shift_edge: 0.0 };

fn quick_selection(s: &mut Session, p: &Value) -> Result<Value> {
    let pts = points(p);
    if pts.is_empty() {
        return Err(bad("select.quick", "needs at least one point"));
    }
    let size = f(p, "size", 30.0).clamp(1.0, 5000.0);
    let m = match p.get("mode").and_then(Value::as_str).unwrap_or("add") {
        "subtract" => SelectionMode::Subtract,
        "replace" | "new" => SelectionMode::Replace,
        _ => SelectionMode::Add,
    };
    let enhance = b(p, "enhanceEdge", false);
    let all = b(p, "sampleAllLayers", false);
    let (doc, layer) = snapshot(s)?;
    // With Sample All Layers off and the layer's pixels targeted (not its mask or a single
    // channel), every stroke drops the layer's fully transparent pixels, in every mode (#12919).
    let pixels_targeted = !crate::commands::is_mask_target(p)
        && !crate::channel_cmds::is_channel_target(p)
        && s.active().is_some_and(|d| d.channel_view.target == crate::channel_cmds::ChannelTarget::Composite);
    let drop_from = layer.filter(|_| !all && pixels_targeted);
    // local-image: the installed subject model as a weak prior (`subjectAssist`, on by default;
    // nothing happens without a model).
    let model = if b(p, "subjectAssist", true) { crate::seg::SubjectModel::current() } else { None };
    // The model runs once per pixel state: only the stroke that has to run it becomes a job
    // (later strokes reuse the map and stay as immediate as before).
    let needs_model = model.as_ref().is_some_and(|m| crate::seg::cached_probability(m, &doc, layer, all).is_none());
    let work = move |ctx: &JobCtl| -> Result<Option<Region>> {
        if needs_model {
            ctx.report(0.0, "Selecting");
        }
        let prior = model.as_ref().and_then(|m| crate::seg::probability_with(m, &doc, layer, all, ctx.cancel_flag()));
        ctx.check()?;
        Ok(with_doc_sampler(&doc, layer, all, |smp, doc| {
            let canvas = doc.bounds();
            let prior = prior.as_ref().map(|p| quick::Prior { area: p.0, prob: &p.1 });
            // Transparency is an edge for the cut (#12921); Enhance Edge reads the pixels as before.
            let r = quick::quick_select_with(&quick::CutSampler(smp), canvas, &pts, size, quick::WORK_PX, prior)?;
            if enhance { matting::refine_mask(smp, &matting::region_reader(&r), r.bbox, canvas, &ENHANCE) } else { Some(r) }
        }))
    };
    let finish = move |s: &mut Session, region: Option<Region>| apply_dropping(s, "Quick Selection", region, m, drop_from);
    if needs_model {
        crate::jobs::run(s, "Quick Selection", true, work, finish)
    } else {
        let region = work(&JobCtl::new())?;
        finish(s, region)
    }
}

fn rect_param(p: &Value) -> Option<Rect> {
    let a = p.get("rect")?.as_array()?;
    let v: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
    if v.len() < 4 {
        return None;
    }
    // Negative sizes (dragging up/left) are normalised.
    let (x0, x1) = (v[0].min(v[0] + v[2]), v[0].max(v[0] + v[2]));
    let (y0, y1) = (v[1].min(v[1] + v[3]), v[1].max(v[1] + v[3]));
    Some(Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32))
}

/// local-image: edge refinement for a learned (low-resolution, upscaled) subject map: a smart
/// radius that scales with the image so the edge snaps to the real boundary.
pub(crate) fn learned_refine(canvas: Rect) -> RefineParams {
    let r = (canvas.width().min(canvas.height()) as f32 / 320.0).clamp(2.0, 24.0);
    RefineParams { radius: r, smart_radius: true, smooth: 0.0, feather: 0.0, contrast: 20.0, shift_edge: 0.0 }
}

/// The document as the command sees it (copy-on-write: cloning the `Arc` is free) and its active
/// layer, for a job's worker.
fn snapshot(s: &Session) -> Result<(Arc<Document>, Option<LayerId>)> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    Ok((d.doc.clone(), d.active_layer))
}

/// local-image: a learned region, refined against the pixels the tool samples. Runs on a job's
/// worker (or inline for `Session::execute`).
fn learned(
    doc: &Document,
    layer: Option<LayerId>,
    all_layers: bool,
    ctx: &JobCtl,
    find: impl FnOnce(&Document, Option<LayerId>) -> Option<Region>,
) -> Result<Option<Region>> {
    // A cancelled model run also finds nothing: report the cancel, not "no subject".
    let found = find(doc, layer);
    ctx.check()?;
    let Some(r) = found else { return Ok(None) };
    ctx.report(0.7, "Refining edge");
    Ok(Some(with_doc_sampler(doc, layer, all_layers, |smp, doc| {
        let canvas = doc.bounds();
        let refined = matting::refine_mask(smp, &matting::region_reader(&r), r.bbox, canvas, &learned_refine(canvas));
        refined.unwrap_or(r)
    })))
}

fn check_object_pixels(s: &Session, all: bool, area: Rect) -> Result<()> {
    let st = s.active().ok_or(EngineError::NoDocument)?;
    if !all
        && let Some(surf) = st.active_layer.and_then(|id| st.doc.layer(id)).and_then(Layer::surface)
        && surf.content_bounds().intersect(&area).is_empty()
    {
        let reason = if surf.content_bounds().is_empty() { "the active layer is empty" } else { "the active layer has no pixels in that area" };
        return Err(bad("select.object", &format!("{reason}; set \"sampleAllLayers\": true or select a layer with pixels")));
    }
    Ok(())
}

/// Object Selection with Hard Edge off: `region` with a softer rim. A 3x3 tent (1-2-1 each way)
/// turns a hard edge into a two-pixel ramp, about 75% just inside and 25% just outside it, so the
/// result is one pixel wider on each side. Pixels past `canvas` repeat the canvas edge, so an
/// object that touches the document border stays fully selected there.
fn soften_edge(region: &Region, canvas: Rect) -> Region {
    let src = region.bbox;
    let bbox = Rect::new(src.x0.saturating_sub(1), src.y0.saturating_sub(1), src.x1.saturating_add(1), src.y1.saturating_add(1)).intersect(&canvas);
    if bbox.is_empty() || src.is_empty() {
        return region.clone();
    }
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let at = |x: i32, y: i32| -> u32 {
        let (x, y) = (x.clamp(canvas.x0, canvas.x1 - 1), y.clamp(canvas.y0, canvas.y1 - 1));
        if !src.contains(x, y) {
            return 0;
        }
        let (cx, cy) = (x.abs_diff(src.x0) as usize, y.abs_diff(src.y0) as usize);
        if cx >= sw || cy >= sh {
            return 0;
        }
        region.mask.get(cy * sw + cx).copied().map_or(0, u32::from)
    };
    let (w, h) = (bbox.width() as usize, bbox.height() as usize);
    // Horizontal pass over the rows the vertical pass reads: one above and one below the box.
    let mut tmp = vec![0u32; w * (h + 2)];
    for (y, row) in (bbox.y0.saturating_sub(1)..).zip(tmp.chunks_exact_mut(w)) {
        for (x, t) in (bbox.x0..).zip(row.iter_mut()) {
            *t = at(x.saturating_sub(1), y) + 2 * at(x, y) + at(x.saturating_add(1), y);
        }
    }
    let mut mask = Vec::with_capacity(w * h);
    for win in tmp.chunks_exact(w).collect::<Vec<_>>().windows(3) {
        if let [above, mid, below] = win {
            mask.extend(above.iter().zip(mid.iter()).zip(below.iter()).map(|((a, m), b)| ((a + 2 * m + b + 8) / 16).min(255) as u8));
        }
    }
    Region { bbox, mask }
}

fn object_selection(s: &mut Session, p: &Value) -> Result<Value> {
    // `"hardEdge"` (default on): off, the found object gets `soften_edge`'s rim.
    let hard = b(p, "hardEdge", true);
    let all = b(p, "sampleAllLayers", false);
    let m = mode(p, "replace");
    // local-image: click mode (`"point": [x, y]`): the object under the click, from SAM 2.1, or
    // else the subject model. A background job (the model and the edge refinement take seconds on
    // large images); repeated clicks on the same pixels reuse the image's embedding or map.
    if let Some(pt) = p.get("point").and_then(Value::as_array) {
        let xy = (pt.first().and_then(Value::as_f64), pt.get(1).and_then(Value::as_f64));
        let (Some(x), Some(y)) = xy else { return Err(bad("select.object", "\"point\" must be [x, y]")) };
        check_object_pixels(s, all, Rect::from_xywh(x.floor() as i32, y.floor() as i32, 1, 1))?;
        let model = crate::seg::ObjectModel::current()
            .ok_or_else(|| bad("select.object", "click mode needs a selection model (Edit › Preferences › Local AI…); drag a rectangle instead"))?;
        let (x, y) = (x.floor() as i32, y.floor() as i32);
        return match model {
            crate::seg::ObjectModel::Sam(dir) => {
                let canvas = s.active().ok_or(EngineError::NoDocument)?.doc.bounds();
                let (w, h) = (canvas.width() as usize, canvas.height() as usize);
                let prompt = li_seg::sam::Prompt::click((x - canvas.x0) as f32 + 0.5, (y - canvas.y0) as f32 + 0.5, w, h, true);
                sam_object(s, dir, prompt, all, hard, m)
            }
            crate::seg::ObjectModel::Subject(model) => {
                let (doc, layer) = snapshot(s)?;
                let canvas = doc.bounds();
                crate::jobs::run(
                    s,
                    "Object Selection",
                    true,
                    move |ctx| {
                        ctx.report(0.0, "Selecting object");
                        learned(&doc, layer, all, ctx, |doc, layer| crate::seg::object_at_with(&model, doc, layer, all, x, y, ctx.cancel_flag()))
                    },
                    move |s, region| apply(s, "Object Selection", region.map(|r| if hard { r } else { soften_edge(&r, canvas) }), m),
                )
            }
        };
    }
    let rect = rect_param(p).ok_or_else(|| bad("select.object", "needs \"rect\": [x, y, w, h] or \"point\": [x, y]"))?;
    check_object_pixels(s, all, rect)?;
    // local-image: the dragged box goes to SAM 2.1 when it is installed; else GrabCut.
    if let Some(crate::seg::ObjectModel::Sam(dir)) = crate::seg::ObjectModel::current() {
        let canvas = s.active().ok_or(EngineError::NoDocument)?.doc.bounds();
        let (w, h) = (canvas.width() as usize, canvas.height() as usize);
        let corner = |x: i32, y: i32| [(x - canvas.x0) as f32, (y - canvas.y0) as f32];
        let prompt = li_seg::sam::Prompt::drag(corner(rect.x0, rect.y0), corner(rect.x1, rect.y1), w, h);
        return sam_object(s, dir, prompt, all, hard, m);
    }
    let region = with_sampler(s, all, |smp, doc| {
        let found = grabcut::object_select(smp, doc.bounds(), rect, 160_000);
        if hard { found } else { found.map(|r| soften_edge(&r, doc.bounds())) }
    })?;
    apply(s, "Object Selection", region, m)
}

/// local-image: Object Selection with SAM 2.1 from `prompt` (the click or the box), as a job; the
/// object found is refined against the sampled pixels like the subject model's.
fn sam_object(s: &mut Session, dir: std::path::PathBuf, prompt: li_seg::sam::Prompt, all: bool, hard: bool, m: SelectionMode) -> Result<Value> {
    let (doc, layer) = snapshot(s)?;
    let canvas = doc.bounds();
    crate::jobs::run(
        s,
        "Object Selection",
        true,
        move |ctx| {
            ctx.report(0.0, "Selecting object");
            let found = crate::seg::sam_object(&dir, &doc, layer, all, prompt, ctx.cancel_flag());
            ctx.check()?;
            let found = found.map_err(|e| bad("select.object", &format!("{e:#}")))?;
            learned(&doc, layer, all, ctx, |_, _| found)
        },
        move |s, region| apply(s, "Object Selection", region.map(|r| if hard { r } else { soften_edge(&r, canvas) }), m),
    )
}

/// Select › Subject: a background job (the model, or the classical saliency + GrabCut, on the
/// selected layer's pixels, or the composite when no pixel layer is selected); the selection mode
/// is applied to the selection when it finishes.
fn select_subject(s: &mut Session, p: &Value) -> Result<Value> {
    // The selected layer's pixels; the composite only when no pixel layer is selected.
    let all = b(p, "sampleAllLayers", false);
    // local-image: the learned model when one is installed (`"engine": "auto|classic|learned"`).
    let model = crate::seg::requested_model(p).map_err(|m| bad("select.subject", &m))?;
    let m = mode(p, "replace");
    let (doc, layer) = snapshot(s)?;
    crate::jobs::run(
        s,
        "Select Subject",
        true,
        move |ctx| {
            ctx.report(0.0, "Selecting subject");
            if let Some(model) = model
                && let Some(r) = learned(&doc, layer, all, ctx, |doc, layer| crate::seg::subject_with(&model, doc, layer, all, ctx.cancel_flag()))?
            {
                return Ok(Some(r));
            }
            ctx.check()?;
            Ok(with_doc_sampler(&doc, layer, all, |smp, doc| subject::select_subject(smp, doc.bounds())))
        },
        move |s, region| apply(s, "Select Subject", region, m),
    )
}

fn focus_area(s: &mut Session, p: &Value) -> Result<Value> {
    let (range, noise) = (f(p, "range", 0.5).clamp(0.0, 1.0), f(p, "noise", 0.0).clamp(0.0, 1.0));
    let region = with_sampler(s, b(p, "sampleAllLayers", true), |smp, doc| focus::focus_area(smp, doc.bounds(), range, noise))?;
    apply(s, "Focus Area", region, mode(p, "replace"))
}

fn refine_params(p: &Value) -> RefineParams {
    RefineParams {
        radius: f(p, "radius", 0.0).clamp(0.0, 250.0),
        smart_radius: b(p, "smartRadius", false),
        smooth: f(p, "smooth", 0.0).clamp(0.0, 100.0),
        feather: f(p, "feather", 0.0).clamp(0.0, 1000.0),
        contrast: f(p, "contrast", 0.0).clamp(0.0, 100.0),
        shift_edge: f(p, "shiftEdge", 0.0).clamp(-100.0, 100.0),
    }
}

/// Select and Mask: refines the selection edge, then outputs to the selection, a layer mask on
/// the active layer, or a new layer (with or without a mask). Decontaminating colours needs a
/// new layer, so it upgrades `selection` / `layerMask` output to `newLayerWithMask` (as
/// Photoshop does). New-layer outputs hide the source layer.
fn refine_edge(s: &mut Session, p: &Value) -> Result<Value> {
    let params = refine_params(p);
    let decontaminate = b(p, "decontaminate", false);
    let amount = f(p, "amount", 100.0).clamp(0.0, 100.0);
    let mut output = p.get("output").and_then(Value::as_str).unwrap_or("selection").to_string();
    if !matches!(output.as_str(), "selection" | "layerMask" | "newLayer" | "newLayerWithMask") {
        return Err(bad("select.refineEdge", "output must be selection|layerMask|newLayer|newLayerWithMask"));
    }
    if decontaminate && matches!(output.as_str(), "selection" | "layerMask") {
        output = "newLayerWithMask".into();
    }
    let active = s.active().and_then(|d| d.active_layer);
    let region = with_sampler(s, b(p, "sampleAllLayers", false), |smp, doc| {
        let mask = active.and_then(|id| doc.layer(id)).and_then(|l| l.mask.as_ref()).map(|m| &m.surface);
        let sel = if p.get("target").and_then(Value::as_str) == Some("mask") { mask.or(doc.selection.as_ref()) } else { doc.selection.as_ref().or(mask) };
        let Some(sel) = sel else { return Ok(None) };
        // The refined result is dense over the selection's bounds: refuse what would not fit
        // rather than allocate it (a whole-canvas selection on a gigapixel canvas).
        let content = sel.content_bounds();
        let area = matting::refine_area(content, doc.bounds(), &params);
        let (w, h, max) = (area.width(), area.height(), matting::MAX_REFINE_AREA);
        if u64::from(w) * u64::from(h) > max {
            let msg = format!("the selection is too large to refine ({w} × {h} px; at most {max} px in all): select a smaller area");
            return Err(bad("select.refineEdge", &msg));
        }
        Ok(matting::refine_mask(smp, &matting::surface_reader(sel), content, doc.bounds(), &params))
    })??;
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let active = d.active_layer.filter(|id| d.doc.layer(*id).is_some());
    match output.as_str() {
        "selection" => {
            let selected = s.edit("Select and Mask", |doc, _| {
                doc.selection = region.as_ref().map(matting::region_surface);
                Ok(doc.selection.is_some())
            })?;
            Ok(json!({ "output": output, "selected": selected }))
        }
        "layerMask" => {
            let id = active.ok_or_else(|| EngineError::Other("no active layer".into()))?;
            s.edit("Select and Mask", |doc, _| {
                let surface =
                    region.as_ref().map(matting::region_surface).unwrap_or_else(|| photocraft_raster::Surface::new(photocraft_color::PixelFormat::GRAY8));
                crate::extra_cmds::background_to_layer(doc, id);
                let existing = doc.layer(id).and_then(|l| l.mask.as_ref()).cloned().unwrap_or_else(LayerMask::reveal_all);
                doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?.mask = Some(LayerMask { surface, ..existing });
                doc.selection = None;
                Ok(())
            })?;
            Ok(json!({ "output": output, "layer": id.0, "selected": false }))
        }
        _ => {
            let id = active.ok_or_else(|| EngineError::Other("no active layer".into()))?;
            let src_layer = d.doc.layer(id).ok_or(EngineError::NoLayer(id))?;
            let src = src_layer
                .surface()
                .ok_or_else(|| EngineError::Other(format!("the active layer is a {} layer without pixels", src_layer.content.kind_name())))?;
            let name = format!("{} copy", src_layer.name);
            let empty = Region { bbox: Rect::EMPTY, mask: Vec::new() };
            let reg = region.as_ref().unwrap_or(&empty);
            let pixels = if decontaminate { matting::decontaminate(src, reg, params.radius, amount) } else { src.clone() };
            let with_mask = output == "newLayerWithMask";
            let (content, mask) = if with_mask {
                (pixels, Some(LayerMask { surface: matting::region_surface(reg), ..LayerMask::reveal_all() }))
            } else {
                (matting::masked_copy(&pixels, reg), None)
            };
            let new_id = s.edit("Select and Mask", |doc, act| {
                let mut layer = Layer::new(name, LayerContent::Raster(content));
                layer.mask = mask;
                let nid = doc.insert_above(Some(id), layer);
                if let Some(l) = doc.layer_mut(id) {
                    l.visible = false;
                }
                doc.selection = None;
                *act = Some(nid);
                Ok(nid)
            })?;
            Ok(json!({ "output": output, "layer": new_id.0, "selected": false }))
        }
    }
}

macro_rules! spec {
    ($id:literal, $label:literal, [$($m:literal),*], $params:literal, $en:expr, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: None, params: $params, enabled: $en, run: $run, journal: true }
    };
}

/// Smart selection command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!(
            "select.quick",
            "Quick Selection",
            [],
            r##"{"points":[[x,y],…],"size":px=30,"mode":"add|subtract|replace"="add","sampleAllLayers":bool=false,"enhanceEdge":bool=false,"subjectAssist":bool=true (use the installed selection model as a weak prior)} (specular highlights inside the painted object are included)"##,
            has_doc,
            quick_selection
        ),
        spec!(
            "select.object",
            "Object Selection",
            [],
            r##"{"rect":[x,y,w,h] (SAM 2.1 when installed, else GrabCut) | "point":[x,y] (click mode: the object under the point, from SAM 2.1 or else the subject model),"mode":"replace|add|subtract|intersect"="replace","sampleAllLayers":bool=false,"hardEdge":bool=true (off: a softer rim, one pixel wider on each side)}"##,
            has_doc,
            object_selection
        ),
        spec!(
            "select.subject",
            "Subject",
            ["Select"],
            r##"{"sampleAllLayers":bool=false,"engine":"auto|classic|learned"="auto" (learned = the installed U²-Net/IS-Net model),"mode":"replace|add|subtract|intersect"="replace"} (samples the selected layer; the composite when no pixel layer is selected)"##,
            has_doc,
            select_subject
        ),
        spec!(
            "select.refineEdge",
            "Refine Edge",
            [],
            r##"{"radius":px=0,"smartRadius":bool=false,"smooth":0..100=0,"feather":px=0,"contrast":0..100=0,"shiftEdge":-100..100=0,"decontaminate":bool=false,"amount":0..100=100,"output":"selection|layerMask|newLayer|newLayerWithMask"="selection","sampleAllLayers":bool=false}"##,
            has_selection,
            refine_edge
        ),
        spec!(
            "select.focusArea",
            "Focus Area…",
            ["Select"],
            r##"{"range":0..1=0.5,"noise":0..1=0,"sampleAllLayers":bool=true,"mode":"replace|add|subtract|intersect"="replace"}"##,
            has_doc,
            focus_area
        ),
    ]
}

#[cfg(test)]
mod quick_drop_transparent_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_algo::segment::Rng;

    /// A document whose background shows `px(x, y)` (RGB, 0–1), at the given depth.
    fn session_with(w: u32, h: u32, depth: u32, px: impl Fn(u32, u32) -> [f32; 3]) -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": w, "height": h, "depth": depth})).unwrap();
        s.edit("paint", |doc, _| {
            let bg = doc.layers[0].surface_mut().unwrap();
            let n = bg.channels();
            let mut data = Vec::with_capacity((w * h) as usize * n);
            for y in 0..h {
                for x in 0..w {
                    let c = px(x, y);
                    data.extend_from_slice(&c[..n.min(3)]);
                    if n == 4 {
                        data.push(1.0);
                    }
                }
            }
            bg.write_region(Rect::new(0, 0, w as i32, h as i32), &data);
            Ok(())
        })
        .unwrap();
        s
    }

    fn noise_field(w: u32, h: u32, seed: u64) -> Vec<f32> {
        let mut rng = Rng::new(seed);
        (0..w * h).map(|_| rng.normal()).collect()
    }

    /// Warm textured left part (x < 60), cool right part.
    fn two_regions(depth: u32) -> Session {
        let nz = noise_field(140, 100, 1);
        session_with(140, 100, depth, move |x, y| {
            let n = 0.04 * nz[(y * 140 + x) as usize];
            if x < 60 { [0.8 + n, 0.5 + n, 0.3] } else { [0.2, 0.35 + n, 0.6 + n] }.map(|v| v.clamp(0.0, 1.0))
        })
    }

    /// Textured disc (centre (100, 80), radius 45) on a noisy background.
    fn disc(depth: u32) -> (Session, impl Fn(i32, i32) -> bool) {
        let nz = noise_field(200, 160, 2);
        let inside = |x: i32, y: i32| {
            let (dx, dy) = (x as f32 + 0.5 - 100.0, y as f32 + 0.5 - 80.0);
            dx * dx + dy * dy <= 45.0 * 45.0
        };
        let s = session_with(200, 160, depth, move |x, y| {
            let n = 0.05 * nz[(y * 200 + x) as usize];
            if inside(x as i32, y as i32) {
                let t = ((x + y) as f32 * 0.35).sin() * 0.5 + 0.5;
                [0.85 + 0.05 * t + n, 0.2 + 0.3 * t + n, 0.15 + n]
            } else {
                [0.25 + n, 0.45 + n, 0.7 + n]
            }
            .map(|v| v.clamp(0.0, 1.0))
        });
        (s, inside)
    }

    fn cov(s: &Session, x: i32, y: i32) -> f32 {
        s.active().unwrap().doc.selection.as_ref().map_or(0.0, |m| m.sample_channel(x, y, 0))
    }

    fn sel_iou(s: &Session, w: i32, h: i32, truth: impl Fn(i32, i32) -> bool) -> f32 {
        let (mut i, mut u) = (0, 0);
        for y in 0..h {
            for x in 0..w {
                let (a, b) = (cov(s, x, y) >= 0.5, truth(x, y));
                i += (a && b) as i32;
                u += (a || b) as i32;
            }
        }
        i as f32 / u.max(1) as f32
    }

    #[test]
    fn quick_selection_subject_assist_is_optional() {
        // Without an installed model the assist changes nothing; turning it off is accepted.
        let mut on = two_regions(8);
        on.execute("select.quick", json!({"points": [[20, 50], [35, 50]], "size": 8})).unwrap();
        let mut off = two_regions(8);
        off.execute("select.quick", json!({"points": [[20, 50], [35, 50]], "size": 8, "subjectAssist": false})).unwrap();
        if crate::seg::installed().is_none() {
            assert_eq!(on.active().unwrap().doc.selection, off.active().unwrap().doc.selection);
        }
        assert!(cov(&off, 30, 50) > 0.5 && cov(&off, 100, 50) < 0.5);
    }

    #[test]
    fn quick_selection_add_subtract_undo() {
        for depth in [8, 16] {
            let mut s = two_regions(depth);
            let r = s.execute("select.quick", json!({"points": [[20, 50], [35, 50]], "size": 8})).unwrap();
            assert_eq!(r["selected"], true);
            for y in (0..100).step_by(7) {
                for x in (0..140).step_by(3) {
                    let c = cov(&s, x, y);
                    if x < 57 {
                        assert!(c >= 0.5, "depth {depth}: ({x},{y}) not selected");
                    } else if x > 62 {
                        assert!(c < 0.5, "depth {depth}: leaked to ({x},{y})");
                    }
                }
            }
            // A second stroke on the right adds it.
            s.execute("select.quick", json!({"points": [[100, 50]], "size": 8})).unwrap();
            assert!(cov(&s, 130, 90) >= 0.5 && cov(&s, 10, 10) >= 0.5);
            // Subtract the left region again.
            s.execute("select.quick", json!({"points": [[20, 50]], "size": 8, "mode": "subtract"})).unwrap();
            assert!(cov(&s, 10, 10) < 0.5 && cov(&s, 130, 90) >= 0.5);
            s.execute("edit.undo", json!({})).unwrap();
            assert!(cov(&s, 10, 10) >= 0.5);
            assert!(s.execute("select.quick", json!({"points": []})).is_err());
        }
    }

    #[test]
    fn quick_selection_subtract_from_select_all_and_enhance() {
        let mut s = two_regions(8);
        s.execute("select.all", json!({})).unwrap();
        s.execute("select.quick", json!({"points": [[100, 30], [110, 70]], "size": 10, "mode": "subtract"})).unwrap();
        assert!(cov(&s, 10, 50) >= 0.99);
        assert!(cov(&s, 120, 20) < 0.01 && cov(&s, 70, 90) < 0.01);
        s.execute("select.deselect", json!({})).unwrap();
        s.execute("select.quick", json!({"points": [[20, 50]], "size": 8, "enhanceEdge": true})).unwrap();
        assert!(cov(&s, 10, 10) >= 0.5 && cov(&s, 100, 50) < 0.5);
    }

    #[test]
    fn object_selection_disc() {
        for depth in [8, 16, 32] {
            let (mut s, inside) = disc(depth);
            s.execute("select.object", json!({"rect": [40, 20, 120, 120]})).unwrap();
            let v = sel_iou(&s, 200, 160, &inside);
            assert!(v > 0.95, "depth {depth}: IoU {v}");
        }
        let (mut s, _) = disc(8);
        assert!(s.execute("select.object", json!({"rect": [1, 2]})).is_err());
        // Negative width/height (drag up-left) work too.
        s.execute("select.object", json!({"rect": [160, 140, -120, -120]})).unwrap();
        assert!(cov(&s, 100, 80) >= 0.5);
    }

    /// SAM 2.1 from `LI_SEG_TEST_MODELS` (a models folder with it in `segmentation/`) picks the
    /// disc from a click inside it and from a box around it.
    #[test]
    #[ignore = "opt-in real SAM 2.1, LI_SEG_TEST_MODELS"]
    fn sam_picks_the_disc_from_a_click_and_a_box() {
        let dir = std::path::PathBuf::from(std::env::var_os("LI_SEG_TEST_MODELS").expect("LI_SEG_TEST_MODELS"));
        let (s, inside) = disc(8);
        let doc = s.active().unwrap().doc.clone();
        let never = std::sync::atomic::AtomicBool::new(false);
        let prompts = [li_seg::sam::Prompt::click(100.5, 80.5, 200, 160, true), li_seg::sam::Prompt::drag([50.0, 30.0], [150.0, 130.0], 200, 160)];
        for prompt in prompts {
            let r = crate::seg::sam_object(&dir, &doc, None, true, prompt, &never).unwrap().expect("SAM 2.1 is installed and finds the disc");
            let (mut i, mut u) = (0, 0);
            for y in 0..160 {
                for x in 0..200 {
                    let picked = r.bbox.contains(x, y) && r.mask[(y - r.bbox.y0) as usize * r.bbox.width() as usize + (x - r.bbox.x0) as usize] >= 128;
                    i += (picked && inside(x, y)) as i32;
                    u += (picked || inside(x, y)) as i32;
                }
            }
            assert!(i as f32 / u as f32 > 0.9, "{prompt:?}: IoU {}", i as f32 / u as f32);
        }
    }

    #[test]
    fn select_subject_centred_object() {
        let (mut s, inside) = disc(8);
        assert!(s.is_enabled("select.subject"));
        s.execute("select.subject", json!({})).unwrap();
        let v = sel_iou(&s, 200, 160, inside);
        assert!(v > 0.9, "IoU {v}");
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.active().unwrap().doc.selection.is_none());
    }

    /// Select Subject looks at the selected layer only; with no layer selected it looks at the
    /// whole image.
    #[test]
    fn select_subject_samples_the_selected_layer_else_the_composite() {
        let (mut s, inside) = disc(8);
        // A layer above holding only a small square in the corner: the disc is not on it.
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("paint.pencil", json!({"points": [[10, 10], [30, 10]], "size": 3, "color": "#000000"})).unwrap();
        s.execute("select.subject", json!({})).unwrap();
        assert!(cov(&s, 100, 80) < 0.5, "the disc on the layer below was selected");
        s.execute("select.deselect", json!({})).unwrap();
        // No layer selected: the whole image, so the disc is found.
        s.execute("select.deselectLayers", json!({})).unwrap();
        s.execute("select.subject", json!({})).unwrap();
        assert!(sel_iou(&s, 200, 160, &inside) > 0.9);
    }

    /// A vertical Gaussian-blurred edge at x = 40 (warm left, cool right) with the left half selected.
    fn blurred_edge_selected() -> Session {
        let mut s = session_with(80, 40, 8, |x, _| {
            let t = 1.0 / (1.0 + ((x as f32 + 0.5 - 40.0) / 1.8).exp());
            [0.9 * t + 0.1 * (1.0 - t), 0.8 * t + 0.2 * (1.0 - t), 0.2 * t + 0.6 * (1.0 - t)]
        });
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 40, "height": 40})).unwrap();
        s
    }

    fn soft_count(s: &photocraft_raster::Surface, y: i32) -> usize {
        (0..80)
            .filter(|x| {
                let v = s.sample_channel(*x, y, 0);
                v > 0.05 && v < 0.95
            })
            .count()
    }

    #[test]
    fn refine_edge_outputs_and_undo() {
        // Selection output: the hard edge becomes a soft matte following the blur.
        let mut s = blurred_edge_selected();
        assert!(s.is_enabled("select.refineEdge"));
        s.execute("select.refineEdge", json!({"radius": 8})).unwrap();
        let sel = s.active().unwrap().doc.selection.clone().unwrap();
        assert!(soft_count(&sel, 20) >= 4, "selection edge not soft");
        assert!(sel.sample_channel(5, 20, 0) > 0.99 && sel.sample_channel(75, 20, 0) < 0.01);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(soft_count(s.active().unwrap().doc.selection.as_ref().unwrap(), 20), 0);

        // Layer mask output.
        let layers_before = s.active().unwrap().doc.layer_count();
        let r = s.execute("select.refineEdge", json!({"radius": 8, "output": "layerMask"})).unwrap();
        let d = s.active().unwrap();
        let l = d.doc.layer(photocraft_doc::LayerId(r["layer"].as_u64().unwrap())).unwrap();
        let m = l.mask.as_ref().unwrap();
        assert!(soft_count(&m.surface, 20) >= 4);
        assert!(m.value(5, 20) > 0.99 && m.value(75, 20) < 0.01);
        assert!(d.doc.selection.is_none());
        assert_eq!(d.doc.layer_count(), layers_before);
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.active().unwrap().doc.layers[0].mask.is_none());
        assert!(s.active().unwrap().doc.selection.is_some());

        // New layer: pixels with the refined alpha; the source is hidden.
        let r = s.execute("select.refineEdge", json!({"radius": 8, "feather": 1, "output": "newLayer"})).unwrap();
        let d = s.active().unwrap();
        let nid = photocraft_doc::LayerId(r["layer"].as_u64().unwrap());
        assert_eq!(d.active_layer, Some(nid));
        assert_eq!(d.doc.layer_count(), layers_before + 1);
        let nl = d.doc.layer(nid).unwrap();
        let surf = nl.surface().unwrap();
        assert!(surf.format().alpha);
        let a = |x: i32| surf.pixel(x, 20)[3];
        assert!(a(5) > 0.99 && a(75) == 0.0 && a(40) > 0.05 && a(40) < 0.95);
        assert!(!d.doc.layers[0].visible);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.active().unwrap().doc.layer_count(), layers_before);
        assert!(s.active().unwrap().doc.layers[0].visible);

        // New layer with mask + decontamination (selection output upgrades to it).
        let r = s.execute("select.refineEdge", json!({"radius": 8, "decontaminate": true, "amount": 100})).unwrap();
        assert_eq!(r["output"], "newLayerWithMask");
        let d = s.active().unwrap();
        let nl = d.doc.layer(photocraft_doc::LayerId(r["layer"].as_u64().unwrap())).unwrap();
        assert!(nl.mask.is_some());
        let px = nl.surface().unwrap().pixel(41, 20);
        let orig = d.doc.layers[0].surface().unwrap().pixel(41, 20);
        // The fringe colour moved towards the warm foreground (more red, less blue).
        assert!(px[0] > orig[0] + 0.05 && px[2] < orig[2] - 0.05, "{px:?} vs {orig:?}");
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.execute("select.refineEdge", json!({"output": "bogus"})).is_err());
        s.execute("select.deselect", json!({})).unwrap();
        assert!(!s.is_enabled("select.refineEdge"));
    }

    #[test]
    fn refine_edge_shift_and_contrast() {
        let mut s = blurred_edge_selected();
        // Shift Edge leaves a hard selection where it is (selected x < 40), at either end.
        for shift in [100, -100] {
            s.execute("select.refineEdge", json!({"shiftEdge": shift})).unwrap();
            assert!(cov(&s, 39, 20) > 0.99 && cov(&s, 40, 20) < 0.01, "Shift Edge {shift}% moved a hard edge");
            s.execute("edit.undo", json!({})).unwrap();
        }
        // A feathered one moves: -100% pulls its half-covered point inside the old edge.
        s.execute("select.refineEdge", json!({"feather": 4, "shiftEdge": -100})).unwrap();
        // The feather reaches about 13 px, so the deep-interior probe sits beyond it.
        assert!(cov(&s, 37, 20) < 0.5 && cov(&s, 24, 20) > 0.99);
        s.execute("edit.undo", json!({})).unwrap();
        s.execute("select.refineEdge", json!({"feather": 8, "contrast": 100})).unwrap();
        assert!(cov(&s, 38, 20) == 1.0 && cov(&s, 42, 20) == 0.0);
    }

    /// A refine whose result would be dense over more than [`matting::MAX_REFINE_AREA`] pixels
    /// (a whole-canvas selection on a huge canvas) is refused before anything is allocated, and
    /// the selection stays as it was. A small selection on the same canvas still refines.
    #[test]
    fn refine_edge_refuses_a_selection_too_large_to_refine() {
        let mut s = Session::new();
        s.add_document(
            Document::new("huge", photocraft_doc::Size::new(100_000, 100_000), photocraft_doc::ColorMode::Rgb, photocraft_color::SampleType::U8),
            None,
        );
        let t = std::time::Instant::now();
        s.execute("select.rect", json!({"x": 10, "y": 60, "width": 10, "height": 10})).unwrap();
        s.execute("select.refineEdge", json!({"radius": 4})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        s.execute("select.all", json!({})).unwrap();
        let all = s.active().and_then(|d| d.doc.selection.clone()).expect("selected");
        let e = s.execute("select.refineEdge", json!({"radius": 4})).expect_err("too large to refine");
        assert!(e.to_string().contains("too large to refine"), "{e}");
        assert!(s.active().and_then(|d| d.doc.selection.as_ref()) == Some(&all), "the selection is unchanged");
        assert!(t.elapsed() < std::time::Duration::from_secs(20), "{:?}", t.elapsed());
    }

    #[test]
    fn focus_area_command() {
        let nz = noise_field(160, 100, 3);
        let mut blurred = vec![0.0f32; nz.len()];
        for y in 0..100i32 {
            for x in 0..160i32 {
                let mut a = 0.0;
                for dy in -4..=4 {
                    for dx in -4..=4 {
                        a += nz[((y + dy).clamp(0, 99) * 160 + (x + dx).clamp(0, 159)) as usize];
                    }
                }
                blurred[(y * 160 + x) as usize] = a / 81.0;
            }
        }
        let mut s = session_with(160, 100, 8, move |x, y| {
            let i = (y * 160 + x) as usize;
            let v = 0.5 + 0.15 * if x < 80 { nz[i] } else { blurred[i] * 3.0 };
            [v, v, v].map(|c| c.clamp(0.0, 1.0))
        });
        s.execute("select.focusArea", json!({})).unwrap();
        assert!(cov(&s, 30, 50) >= 0.5 && cov(&s, 130, 50) < 0.5);
    }

    // Background jobs (audit F13)

    use crate::jobs::{JobEvent, JobId, JobOutcome, Started};
    use crate::seg::{MockModel, mock_subject_model_on_thread};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Tests with a mock model share the process-wide probability cache: one at a time.
    static MOCK_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A mock subject model installed on this thread for the test's lifetime.
    struct Mocked {
        model: Arc<MockModel>,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for Mocked {
        fn drop(&mut self) {
            mock_subject_model_on_thread(None);
        }
    }

    /// The `disc` fixture's subject: 1 inside the centred disc, 0 elsewhere.
    fn mocked(gate: Option<Arc<AtomicBool>>) -> Mocked {
        let serial = MOCK_SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let model = MockModel::new(gate, |w, h| {
            let (cx, cy, r) = (w as f32 / 2.0, h as f32 / 2.0, w.min(h) as f32 * 0.28);
            Some((0..w * h).map(|i| (((i % w) as f32 + 0.5 - cx).hypot((i / w) as f32 + 0.5 - cy) <= r) as u8 as f32).collect())
        });
        mock_subject_model_on_thread(Some(model.clone()));
        Mocked { model, _serial: serial }
    }

    fn job(r: Started) -> JobId {
        match r {
            Started::Job(id) => id,
            Started::Done(v) => panic!("expected a background job, ran inline: {v}"),
        }
    }

    fn wait_event(s: &mut Session, id: JobId) -> JobEvent {
        let t = Instant::now();
        loop {
            if let Some(e) = s.poll_jobs().into_iter().find(|e| e.id == id) {
                return e;
            }
            assert!(t.elapsed() < Duration::from_secs(60), "job {id:?} did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Start `cmd` in the background and wait for its result.
    fn run_job(s: &mut Session, cmd: &str, p: Value) -> Value {
        let id = job(s.start(cmd, p).unwrap());
        match wait_event(s, id).outcome {
            JobOutcome::Done(v) => v,
            o => panic!("{cmd}: {o:?}"),
        }
    }

    fn steps(s: &Session) -> usize {
        s.active().unwrap().history.past_len()
    }

    #[test]
    fn select_subject_runs_as_a_job_the_caller_does_not_wait_for() {
        let gate = Arc::new(AtomicBool::new(false));
        let mk = mocked(Some(gate.clone()));
        let (mut s, inside) = disc(8);
        let before = steps(&s);
        let t = Instant::now();
        let id = job(s.start("select.subject", json!({})).unwrap());
        // `start` returned while the model is still held by the gate.
        assert!(t.elapsed() < Duration::from_secs(5));
        assert_eq!(s.job(id).map(|j| j.label), Some("Select Subject".to_string()));
        assert!(s.active().unwrap().doc.selection.is_none(), "nothing applied yet");
        // Another selection or edit on the busy document is refused with the job's name.
        let err = s.start("select.object", json!({"point": [100, 80]})).unwrap_err().to_string();
        assert!(err.contains("Select Subject"), "{err}");
        assert!(s.execute("select.all", json!({})).is_err());
        gate.store(true, Ordering::SeqCst);
        let e = wait_event(&mut s, id);
        let JobOutcome::Done(v) = &e.outcome else { panic!("{e:?}") };
        assert_eq!(v["selected"], true);
        assert!(sel_iou(&s, 200, 160, &inside) > 0.9);
        assert_eq!(steps(&s), before + 1, "one undo step");
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Select Subject"));
        assert!(s.undo());
        assert!(s.active().unwrap().doc.selection.is_none());
        assert_eq!(mk.model.calls(), 1);
    }

    #[test]
    fn cancelling_an_object_click_unlocks_at_once_and_changes_nothing() {
        let gate = Arc::new(AtomicBool::new(false));
        let mk = mocked(Some(gate.clone()));
        let (mut s, _) = disc(8);
        let (doc_before, before) = (s.active().unwrap().doc.clone(), steps(&s));
        let id = job(s.start("select.object", json!({"point": [100, 80]})).unwrap());
        let t = Instant::now();
        while mk.model.calls() == 0 && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(s.cancel_job(id));
        assert!(s.active_job().is_none(), "the document is unlocked at once");
        assert_eq!(wait_event(&mut s, id).outcome, JobOutcome::Cancelled);
        gate.store(true, Ordering::SeqCst);
        s.join_cancelled_jobs();
        assert!(s.poll_jobs().is_empty(), "nothing arrives later");
        assert!(Arc::ptr_eq(&s.active().unwrap().doc, &doc_before));
        assert_eq!(steps(&s), before);
        assert!(s.active().unwrap().doc.selection.is_none());
    }

    /// Cancel stops the model itself (its stage check sees the job's flag), not only the result:
    /// the worker ends without the gate ever opening, nothing is cached for those pixels, and the
    /// next request runs the model again.
    #[test]
    fn cancelling_a_selection_stops_the_model_run_promptly() {
        let gate = Arc::new(AtomicBool::new(false));
        let mk = mocked(Some(gate.clone()));
        let (mut s, _) = disc(8);
        let id = job(s.start("select.subject", json!({})).unwrap());
        let t = Instant::now();
        while mk.model.calls() == 0 && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(s.cancel_job(id));
        let t = Instant::now();
        s.join_cancelled_jobs();
        assert!(t.elapsed() < Duration::from_secs(5), "the worker kept running for {:?} after the cancel", t.elapsed());
        assert!(!gate.load(Ordering::SeqCst));
        let (doc, layer) = snapshot(&s).unwrap();
        let model = crate::seg::SubjectModel::current().unwrap();
        assert!(crate::seg::cached_probability(&model, &doc, layer, true).is_none(), "a cancelled run caches nothing");
        gate.store(true, Ordering::SeqCst);
        let v = run_job(&mut s, "select.subject", json!({}));
        assert_eq!(v["selected"], true);
        assert_eq!(mk.model.calls(), 2);
    }

    #[test]
    fn a_selection_job_on_a_document_that_changed_is_discarded() {
        let gate = Arc::new(AtomicBool::new(false));
        let _mk = mocked(Some(gate.clone()));
        let (mut s, _) = disc(8);
        let id = job(s.start("select.subject", json!({})).unwrap());
        // An edit that bypasses the command lock (a direct engine edit).
        s.edit("paint", |doc, _| {
            let surf = doc.layers[0].surface_mut().unwrap();
            let n = surf.channels();
            surf.write_region(Rect::new(0, 0, 1, 1), &vec![0.0; n]);
            Ok(())
        })
        .unwrap();
        let before = steps(&s);
        gate.store(true, Ordering::SeqCst);
        let e = wait_event(&mut s, id);
        let JobOutcome::Failed(msg) = &e.outcome else { panic!("{e:?}") };
        assert!(msg.contains("changed while it ran"), "{msg}");
        assert!(s.active().unwrap().doc.selection.is_none());
        assert_eq!(steps(&s), before);
    }

    #[test]
    fn the_selection_mode_is_applied_when_the_job_finishes() {
        let _mk = mocked(None);
        let (mut s, _) = disc(8);
        // Add: a left strip plus the clicked disc.
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 30, "height": 160})).unwrap();
        run_job(&mut s, "select.object", json!({"point": [100, 80], "mode": "add"}));
        assert!(cov(&s, 10, 10) >= 0.5 && cov(&s, 100, 80) >= 0.5 && cov(&s, 180, 10) < 0.5);
        // Intersect with the right half.
        s.execute("select.rect", json!({"x": 100, "y": 0, "width": 100, "height": 160})).unwrap();
        run_job(&mut s, "select.object", json!({"point": [100, 80], "mode": "intersect"}));
        assert!(cov(&s, 120, 80) >= 0.5 && cov(&s, 80, 80) < 0.5 && cov(&s, 180, 10) < 0.5);
        // Subtract from everything.
        s.execute("select.all", json!({})).unwrap();
        run_job(&mut s, "select.subject", json!({"mode": "subtract"}));
        assert!(cov(&s, 100, 80) < 0.5 && cov(&s, 5, 5) >= 0.5);
        // A click off the subject finds nothing: Add leaves the selection (and history) alone.
        let before = steps(&s);
        let r = run_job(&mut s, "select.object", json!({"point": [5, 5], "mode": "add"}));
        assert_eq!(r["changed"], false);
        assert_eq!(steps(&s), before);
    }

    #[test]
    fn repeated_object_clicks_reuse_the_model_map() {
        let mk = mocked(None);
        let (mut s, inside) = disc(8);
        run_job(&mut s, "select.object", json!({"point": [100, 80]}));
        assert_eq!(mk.model.calls(), 1);
        assert!(sel_iou(&s, 200, 160, &inside) > 0.9);
        // A selection change doesn't touch the pixels: the next clicks and Select Subject reuse it.
        run_job(&mut s, "select.object", json!({"point": [110, 90], "mode": "add"}));
        run_job(&mut s, "select.subject", json!({"sampleAllLayers": false}));
        assert_eq!(mk.model.calls(), 1, "cache hit");
        // Sample All Layers reads other pixels (the composite): its own map.
        run_job(&mut s, "select.object", json!({"point": [100, 80], "sampleAllLayers": true}));
        assert_eq!(mk.model.calls(), 2);
        run_job(&mut s, "select.subject", json!({"sampleAllLayers": true}));
        assert_eq!(mk.model.calls(), 2);
        // New pixels: the model runs again.
        s.edit("paint", |doc, _| {
            let surf = doc.layers[0].surface_mut().unwrap();
            let n = surf.channels();
            surf.write_region(Rect::new(0, 0, 1, 1), &vec![0.0; n]);
            Ok(())
        })
        .unwrap();
        run_job(&mut s, "select.object", json!({"point": [100, 80], "sampleAllLayers": true}));
        assert_eq!(mk.model.calls(), 3);
    }

    #[test]
    fn quick_selection_backgrounds_only_the_stroke_that_runs_the_model() {
        let mk = mocked(None);
        let (mut s, _) = disc(8);
        let id = job(s.start("select.quick", json!({"points": [[100, 80]], "size": 10})).unwrap());
        assert!(matches!(wait_event(&mut s, id).outcome, JobOutcome::Done(_)));
        assert!(cov(&s, 100, 80) >= 0.5);
        // The next stroke reuses the prior: immediate, as before.
        let r = s.start("select.quick", json!({"points": [[110, 70]], "size": 10})).unwrap();
        assert!(matches!(r, Started::Done(_)), "{r:?}");
        assert_eq!(mk.model.calls(), 1);
        // Without Subject Assist nothing is backgrounded either.
        let r = s.start("select.quick", json!({"points": [[10, 10]], "size": 10, "subjectAssist": false})).unwrap();
        assert!(matches!(r, Started::Done(_)), "{r:?}");
    }

    #[test]
    fn automation_still_gets_the_result_synchronously() {
        let _mk = mocked(None);
        let (mut s, inside) = disc(8);
        // `Session::execute` (scripts, the CLI, actions) runs the job inline and returns its result.
        let r = s.execute("select.subject", json!({})).unwrap();
        assert_eq!((r["selected"].clone(), r["changed"].clone()), (json!(true), json!(true)));
        assert!(r["bounds"].is_array());
        assert!(!s.has_jobs());
        assert!(sel_iou(&s, 200, 160, &inside) > 0.9);
        let r = s.execute("select.object", json!({"point": [100, 80], "mode": "subtract"})).unwrap();
        assert_eq!(r["selected"], false);
        assert!(s.active().unwrap().doc.selection.is_none());
        let r = s.execute("select.subject", json!({"engine": "classic"})).unwrap();
        assert_eq!(r["selected"], true);
    }

    // Object Selection › Hard Edge

    const OBJ_W: i32 = 200;
    const OBJ_H: i32 = 160;

    /// A red rectangle (60..140 × 50..110) on blue.
    fn red_rect(depth: u32) -> Session {
        session_with(
            OBJ_W as u32,
            OBJ_H as u32,
            depth,
            |x, y| {
                if (60..140).contains(&x) && (50..110).contains(&y) { [0.86, 0.12, 0.12] } else { [0.12, 0.12, 0.86] }
            },
        )
    }

    /// The selection as 8-bit coverage over the whole canvas, row by row.
    fn sel(s: &Session) -> Vec<u8> {
        (0..OBJ_H).flat_map(|y| (0..OBJ_W).map(move |x| (x, y))).map(|(x, y)| (cov(s, x, y) * 255.0).round() as u8).collect()
    }

    fn sel_bounds(s: &Session) -> Rect {
        s.active().unwrap().doc.selection.as_ref().map_or(Rect::EMPTY, |m| m.content_bounds())
    }

    fn partial(m: &[u8]) -> usize {
        m.iter().filter(|v| (1..255).contains(*v)).count()
    }

    /// The 1-2-1 by 1-2-1 tent over a whole-canvas mask, written out pixel by pixel; past the
    /// canvas the border pixel repeats.
    fn tent(m: &[u8]) -> Vec<u8> {
        let at = |x: i32, y: i32| u32::from(m[(y.clamp(0, OBJ_H - 1) * OBJ_W + x.clamp(0, OBJ_W - 1)) as usize]);
        let mut out = Vec::with_capacity(m.len());
        for y in 0..OBJ_H {
            for x in 0..OBJ_W {
                let mut sum = 0;
                for (dy, wy) in [(-1, 1), (0, 2), (1, 1)] {
                    for (dx, wx) in [(-1, 1), (0, 2), (1, 1)] {
                        sum += wy * wx * at(x + dx, y + dy);
                    }
                }
                out.push(((sum + 8) / 16) as u8);
            }
        }
        out
    }

    fn select_rect(depth: u32, params: Value) -> (Session, Value) {
        let mut s = red_rect(depth);
        let r = s.execute("select.object", params).unwrap();
        (s, r)
    }

    #[test]
    fn hard_edge_is_on_by_default_and_leaves_the_result_alone() {
        let (plain, _) = select_rect(8, json!({"rect": [50, 40, 100, 80]}));
        let (on, r) = select_rect(8, json!({"rect": [50, 40, 100, 80], "hardEdge": true}));
        assert_eq!(r["changed"], true);
        assert_eq!(sel(&plain), sel(&on));
        assert_eq!(sel_bounds(&plain), sel_bounds(&on));
    }

    #[test]
    fn hard_edge_off_gives_a_softer_wider_rim_at_each_depth() {
        for depth in [8, 16, 32] {
            let (hard, rh) = select_rect(depth, json!({"rect": [50, 40, 100, 80]}));
            let (soft, r) = select_rect(depth, json!({"rect": [50, 40, 100, 80], "hardEdge": false}));
            assert_eq!(r["changed"], true, "depth {depth}");
            let (hb, sb) = (sel_bounds(&hard), sel_bounds(&soft));
            assert_eq!(sb, Rect::new(hb.x0 - 1, hb.y0 - 1, hb.x1 + 1, hb.y1 + 1), "depth {depth}: one pixel wider on each side");
            let at = |r: &Value, i: usize| r["bounds"][i].as_i64().unwrap();
            assert_eq!([at(&r, 0), at(&r, 1), at(&r, 2), at(&r, 3)], [at(&rh, 0) - 1, at(&rh, 1) - 1, at(&rh, 2) + 2, at(&rh, 3) + 2], "depth {depth}");
            assert!(partial(&sel(&soft)) > partial(&sel(&hard)), "depth {depth}: more partly selected pixels");
            // Every pixel is the hard result under the tent: the rim ramps over the pixels on
            // either side of the hard edge, the inside and the outside are untouched.
            assert_eq!(sel(&soft), tent(&sel(&hard)), "depth {depth}");
            assert!(cov(&soft, 100, 80) >= 0.99 && cov(&soft, 3, 3) == 0.0, "depth {depth}");
        }
    }

    #[test]
    fn a_wrong_type_hard_edge_is_the_default() {
        let (plain, _) = select_rect(8, json!({"rect": [50, 40, 100, 80]}));
        for v in [json!("false"), json!(0), json!(null), json!([false]), json!({"on": false})] {
            let (s, r) = select_rect(8, json!({"rect": [50, 40, 100, 80], "hardEdge": v}));
            assert_eq!(r["changed"], true, "hardEdge {v}");
            assert_eq!(sel(&s), sel(&plain), "hardEdge {v}");
        }
    }

    #[test]
    fn hard_edge_off_softens_an_object_click_and_the_model_map_stays_as_found() {
        let mk = mocked(None);
        let (mut s, _) = disc(8);
        run_job(&mut s, "select.object", json!({"point": [100, 80]}));
        let hard = sel(&s);
        run_job(&mut s, "select.object", json!({"point": [100, 80], "hardEdge": false}));
        assert_eq!(sel(&s), tent(&hard));
        // A soft click leaves no softened object behind for the next hard click.
        run_job(&mut s, "select.object", json!({"point": [90, 70]}));
        assert_eq!(sel(&s), hard);
        assert_eq!(mk.model.calls(), 1);
        // One history step each.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(sel(&s), tent(&hard));
    }

    #[test]
    fn soften_edge_ramps_inside_the_canvas_and_stays_full_at_its_border() {
        let canvas = Rect::new(0, 0, 10, 10);
        // A 4x4 block in the top-left corner: its left and top sides are the document's.
        let r = soften_edge(&Region { bbox: Rect::new(0, 0, 4, 4), mask: vec![255; 16] }, canvas);
        assert_eq!(r.bbox, Rect::new(0, 0, 5, 5));
        assert_eq!(r.mask.len(), 25);
        let at = |x: i32, y: i32| (r.at(x, y) * 255.0).round() as u8;
        assert_eq!([at(0, 0), at(2, 0), at(3, 0), at(4, 0)], [255, 255, 191, 64], "the top row, along the border");
        assert_eq!([at(0, 3), at(0, 4)], [191, 64], "the left column");
        assert_eq!([at(3, 3), at(4, 4)], [143, 16], "the free corner");
        // Away from the border the box grows on every side.
        let r = soften_edge(&Region { bbox: Rect::new(4, 4, 6, 6), mask: vec![255; 4] }, canvas);
        assert_eq!(r.bbox, Rect::new(3, 3, 7, 7));
        assert_eq!(r.at(3, 3), r.at(6, 6));
    }

    #[test]
    fn soften_edge_survives_odd_regions() {
        let canvas = Rect::new(0, 0, 10, 10);
        // Empty, outside the canvas, and a mask shorter than its box: no panic, nothing invented.
        let empty = Region { bbox: Rect::new(3, 3, 3, 3), mask: Vec::new() };
        assert_eq!(soften_edge(&empty, canvas), empty);
        let outside = Region { bbox: Rect::new(20, 20, 24, 24), mask: vec![255; 16] };
        assert_eq!(soften_edge(&outside, canvas), outside);
        let short = soften_edge(&Region { bbox: Rect::new(2, 2, 6, 6), mask: vec![255; 3] }, canvas);
        assert_eq!(short.mask.len(), 36);
        assert_eq!(short.at(8, 8), 0.0);
        let far = Region { bbox: Rect::new(i32::MAX - 2, i32::MAX - 2, i32::MAX, i32::MAX), mask: vec![255; 4] };
        assert_eq!(soften_edge(&far, canvas), far);
    }

    #[test]
    fn the_params_string_documents_hard_edge() {
        let specs = specs();
        let spec = specs.iter().find(|c| c.id == "select.object").unwrap();
        assert!(spec.params.contains(r#""hardEdge":bool=true"#), "{}", spec.params);
    }
}
