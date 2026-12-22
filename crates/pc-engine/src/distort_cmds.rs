//! Filter › Liquify, Edit › Puppet Warp and Edit › Perspective Warp (plus their Layer › Smart
//! Objects twins).
//!
//! All three take their whole edit as data, so each is one replayable command and one history
//! step: Liquify the brush strokes (replayed onto a fresh displacement field,
//! `photocraft_algo::liquify`), Puppet Warp the pins (`photocraft_algo::puppet`, ARAP on a mesh
//! of the opaque region), Perspective Warp the planes (`photocraft_algo::perspective`). On a
//! smart object each becomes a smart filter (as in Photoshop): the params are stored with the
//! smart object and re-applied to a fresh render of the source, so editing never accumulates
//! resampling. The params are the data in every case (strokes, pins and planes are small
//! compared with a field or a mesh, and replay is deterministic), so nothing needs a blob.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use lightcraft_sysmem::jobs::Interrupt;
use photocraft_algo::liquify::{LiquifyField, LiquifyStroke, apply_liquify, auto_cell};
use photocraft_algo::perspective::{PerspectiveMap, Plane, Straighten, straighten};
use photocraft_algo::puppet::{PuppetDensity, PuppetMode, PuppetPin, PuppetWarp, puppet_warp, puppet_warp_with_mask};
use photocraft_algo::transform::Interp;
use photocraft_algo::warp::{warp_mesh_gray, warp_mesh_surface};
use photocraft_color::PixelFormat;
use photocraft_doc::{Document, Layer, LayerContent, LayerId, Locks, SmartFilter};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::photo_cmds::Stopwatch;
use crate::{EngineError, Result, Session};

pub const LIQUIFY: &str = "filter.liquify";
pub const PUPPET: &str = "edit.puppetWarp";
pub const PUPPET_SMART: &str = "layer.smartObjects.puppetWarp";
pub const PERSPECTIVE: &str = "edit.perspectiveWarp";
pub const PERSPECTIVE_SMART: &str = "layer.smartObjects.perspectiveWarp";

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

// Params

/// Liquify params: the strokes and the field resolution (`meshSize`, px per field node).
pub fn liquify_params(cmd: &str, p: &Value, canvas: Rect) -> Result<(Vec<LiquifyStroke>, f64)> {
    let strokes: Vec<LiquifyStroke> = match p.get("strokes") {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| bad(cmd, format!("bad `strokes`: {e}")))?,
        None => Vec::new(),
    };
    for s in &strokes {
        s.validate().map_err(|e| bad(cmd, e))?;
    }
    let cell = match p.get("meshSize") {
        None | Some(Value::Null) => auto_cell(canvas),
        Some(v) => {
            let c = v.as_f64().ok_or_else(|| bad(cmd, "`meshSize` is px per field node (1..64)"))?;
            if !(1.0..=64.0).contains(&c) {
                return Err(bad(cmd, "`meshSize` must be 1..64"));
            }
            c
        }
    };
    Ok((strokes, cell))
}

/// Puppet Warp params.
pub fn puppet_params(cmd: &str, p: &Value) -> Result<PuppetWarp> {
    let pins: Vec<PuppetPin> = match p.get("pins") {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| bad(cmd, format!("bad `pins` (each {{\"src\":[x,y],\"dst\":[x,y],\"rotate\":deg?,\"depth\":n?}}): {e}")))?,
        None => Vec::new(),
    };
    if pins.iter().any(|q| q.src.iter().chain(&q.dst).any(|v| !v.is_finite()) || q.rotate.is_some_and(|r| !r.is_finite())) {
        return Err(bad(cmd, "pin coordinates must be finite"));
    }
    let mode = match p.get("mode").and_then(Value::as_str) {
        Some(m) => PuppetMode::parse(m).ok_or_else(|| bad(cmd, format!("unknown mode \"{m}\" (rigid|normal|distort)")))?,
        None => PuppetMode::Normal,
    };
    let density = match p.get("density").and_then(Value::as_str) {
        Some(d) => PuppetDensity::parse(d).ok_or_else(|| bad(cmd, format!("unknown density \"{d}\" (fewer|normal|more)")))?,
        None => PuppetDensity::Normal,
    };
    let expansion = p.get("expansion").and_then(Value::as_f64).unwrap_or(2.0);
    if !expansion.is_finite() || expansion.abs() > 200.0 {
        return Err(bad(cmd, "`expansion` must be -200..200 px"));
    }
    Ok(PuppetWarp { pins, mode, density, expansion })
}

/// Perspective Warp params (planes, after the optional straighten).
pub fn perspective_params(cmd: &str, p: &Value) -> Result<Vec<Plane>> {
    let mut planes: Vec<Plane> = match p.get("planes") {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| bad(cmd, format!("bad `planes` (each {{\"src\":[4×[x,y]],\"dst\":[4×[x,y]]}}): {e}")))?,
        None => return Err(bad(cmd, "pass `planes`: [{\"src\":[[x,y]×4],\"dst\":[[x,y]×4]}]")),
    };
    if planes.is_empty() {
        return Err(bad(cmd, "`planes` is empty"));
    }
    if planes.iter().any(|q| q.src.iter().chain(&q.dst).flatten().any(|v| !v.is_finite())) {
        return Err(bad(cmd, "plane corners must be finite"));
    }
    if let Some(s) = p.get("straighten").and_then(Value::as_str) {
        let mode = Straighten::parse(s).ok_or_else(|| bad(cmd, format!("unknown straighten \"{s}\" (horizontal|vertical|auto)")))?;
        straighten(&mut planes, mode);
    }
    if PerspectiveMap::new(&planes).is_none() {
        return Err(bad(cmd, "a plane is degenerate (its corners must form a quad)"));
    }
    Ok(planes)
}

fn interp(cmd: &str, p: &Value) -> Result<Interp> {
    Interp::parse(p.get("interpolation").and_then(Value::as_str).unwrap_or("bicubic")).map_err(|e| bad(cmd, e))
}

// Pixel operations

/// Mixes `new` over `old` by the selection's coverage (premultiplied when there is alpha).
///
/// Where the selection covers nothing the result is `old`, so only the part of the content bounds
/// the selection reaches is blended into a copy of `old`: a small selection over distant sparse
/// content does not expand the empty space between them. Refused, before any dense buffer, when
/// that part would still pass the working budget.
fn mix_by_selection(old: &Surface, new: &Surface, sel: &Surface) -> Result<Surface> {
    let content = old.content_bounds().union(&new.content_bounds());
    // Outside its tiles the selection's coverage is its default.
    let sel_default_empty = sel.default_pixel().first().is_none_or(|v| *v <= 0.0);
    let area = if sel_default_empty { content.intersect(&sel.content_bounds()) } else { content };
    let mut out = old.clone();
    if area.is_empty() {
        return Ok(out);
    }
    let fmt = old.format();
    let n = fmt.channels();
    crate::allocation::check_dense(area, (n as u64).saturating_mul(12), "blending Liquify through the selection")?;
    let (o, w) = (old.read_region(area), new.read_region(area));
    let mut r = vec![0.0f32; o.len()];
    let aw = area.width() as usize;
    for (i, ((op, np), rp)) in o.chunks_exact(n).zip(w.chunks_exact(n)).zip(r.chunks_exact_mut(n)).enumerate() {
        let k = sel.sample_channel(area.x0 + (i % aw) as i32, area.y0 + (i / aw) as i32, 0).clamp(0.0, 1.0);
        if !fmt.alpha {
            for c in 0..n {
                rp[c] = op[c] + (np[c] - op[c]) * k;
            }
            continue;
        }
        let a = n - 1;
        let oa = op[a] + (np[a] - op[a]) * k;
        rp[a] = oa;
        for c in 0..a {
            let pm = op[c] * op[a] + (np[c] * np[a] - op[c] * op[a]) * k;
            rp[c] = if oa > 0.0 { (pm / oa).clamp(0.0, 1.0) } else { 0.0 };
        }
    }
    out.write_region(area, &r);
    out.prune();
    Ok(out)
}

/// Liquifies a surface over `canvas` (the field's extent).
pub fn liquify_surface(surf: &Surface, strokes: &[LiquifyStroke], cell: f64, canvas: Rect) -> Surface {
    let field = LiquifyField::from_strokes(canvas, cell, strokes);
    apply_liquify(surf, &field)
}

/// Puppet-warps a surface's content; `None` when the result would span more than
/// [`photocraft_algo::puppet::MAX_WARP_PIXELS`] (upstream 3f7d8afc).
pub fn puppet_surface(surf: &Surface, w: &PuppetWarp, interp: Interp) -> Option<Surface> {
    // Sized by what is covered, not by what is stored: clear pixels stored white or black warp alike.
    let b = surf.covered_bounds();
    if w.is_identity() || b.is_empty() {
        return Some(surf.clone());
    }
    puppet_warp(surf, b, w, interp)
}

/// Perspective-warps a surface's content.
pub fn perspective_surface(surf: &Surface, planes: &[Plane], interp: Interp) -> Surface {
    // Sized by what is covered, not by what is stored: clear pixels stored white or black warp alike.
    let b = surf.covered_bounds();
    if PerspectiveMap::is_identity(planes) || b.is_empty() {
        return surf.clone();
    }
    let Some(m) = PerspectiveMap::new(planes) else { return surf.clone() };
    warp_mesh_surface(surf, b, &|x, y| m.map(x, y), interp)
}

/// Smart-filter hook: re-applies a stored Liquify / Puppet / Perspective Warp / Cage to a
/// rendered smart object (`Ok(None)` for other ids). Stored params that no longer parse are an
/// `Err`, so the filter is not silently dropped from the render.
pub fn apply_to_surface(id: &str, params: &Value, surf: &Surface, canvas: Rect) -> Result<Option<Surface>> {
    let out = match id {
        LIQUIFY => {
            let (strokes, cell) = liquify_params(id, params, canvas)?;
            liquify_surface(surf, &strokes, cell, canvas)
        }
        // A stored warp too far to render leaves the smart object as it is (#1019).
        PUPPET | PUPPET_SMART => puppet_surface(surf, &puppet_params(id, params)?, interp(id, params)?).unwrap_or_else(|| surf.clone()),
        PERSPECTIVE | PERSPECTIVE_SMART => perspective_surface(surf, &perspective_params(id, params)?, interp(id, params)?),
        // local-image: Edit › Transform › Cage on a smart object.
        crate::cage_cmds::CAGE => crate::cage_cmds::apply_to_surface(params, surf)?,
        _ => return Ok(None),
    };
    Ok(Some(out))
}

// Commands

fn target(s: &Session, p: &Value) -> Result<LayerId> {
    match p.get("layer").and_then(Value::as_u64) {
        Some(v) => Ok(LayerId(v)),
        None => s.active().and_then(|d| d.active_layer).ok_or(EngineError::Other("no active layer".into())),
    }
}

fn pixel_layer(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    let id = d.active_layer.ok_or("no active layer")?;
    match &d.doc.layer(id).ok_or("no active layer")?.content {
        LayerContent::Raster(_) => Ok(()),
        LayerContent::Smart(sm) if sm.cache.is_some() => Ok(()),
        other => Err(format!("needs a pixel layer or smart object (active layer is a {} layer)", other.kind_name())),
    }
}

fn smart_layer(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    match d.active_layer.and_then(|id| d.doc.layer(id)).map(|l| &l.content) {
        Some(LayerContent::Smart(_)) => Ok(()),
        _ => Err("the active layer is not a smart object".into()),
    }
}

/// Perspective Warp warps a pixel layer whole, whatever the selection, and a smart object only
/// while there is no selection.
fn perspective_selection(s: &Session, id: LayerId) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    if d.doc.selection.is_some() && matches!(d.doc.layer(id).map(|l| &l.content), Some(LayerContent::Smart(_))) {
        return Err("Perspective Warp can't be used on a smart object while there is a selection: deselect first".into());
    }
    Ok(())
}

fn active_perspective_selection(s: &Session) -> std::result::Result<(), String> {
    let id = s.active().and_then(|d| d.active_layer).ok_or("no active layer")?;
    perspective_selection(s, id)
}

/// Unlocks a Background layer for an operation that exposes transparency (as Photoshop does).
fn float_background(l: &mut Layer) {
    if l.locks.position && l.name == "Background" {
        l.locks.position = false;
        l.locks.transparency = false;
        l.name = "Layer 0".into();
    }
}

fn check_locks(l: &Layer, group: Locks, position: bool) -> Result<()> {
    let locks = l.locks.union(group);
    if locks.all || locks.pixels || (position && locks.position) {
        return Err(EngineError::Other(format!("layer \"{}\" is locked", l.name)));
    }
    Ok(())
}

/// Deforms a linked layer mask the same way as the layer.
pub(crate) type MaskFn = Option<Box<dyn Fn(&Surface) -> Surface + Send>>;
/// Deforms a layer's pixels (with the selection and canvas); `None` when they would not change. An
/// `Err` leaves the layer as it was (upstream 3f7d8afc).
pub(crate) type LayerFn = Box<dyn Fn(&Surface, Option<&Surface>, Rect, &Interrupt) -> Result<Option<Surface>> + Send>;
/// Work done before a smart object records its smart filter (Liquify measures its field there for
/// the result).
pub(crate) type SmartFn = Option<Box<dyn FnOnce(&Interrupt) -> Result<()> + Send>>;

/// Shared driver: a smart object records `cmd` as a smart filter (after `smart`); a pixel layer is
/// edited in place by `f(surface, selection)`. A background job when started with
/// [`Session::start`]: a missing, locked or non-pixel layer is refused before it starts, and its
/// result applies as one undo step. When `f` changes nothing there is no step (`changed: false`).
/// `finish` completes the command's result.
pub(crate) fn run_on_layer(
    s: &mut Session,
    cmd: &str,
    label: &str,
    p: &Value,
    moves: bool,
    f: LayerFn,
    mask: MaskFn,
    smart: SmartFn,
    finish: impl FnOnce(Value) -> Value + Send + 'static,
) -> Result<Value> {
    let id = target(s, p)?;
    let mut params = p.clone();
    if let Value::Object(m) = &mut params {
        m.remove("layer");
    }
    let mut doc = (*s.active().ok_or(EngineError::NoDocument)?.doc).clone();
    let group = crate::transform_cmds::group_locks(&doc, id);
    let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
    let smart_object = matches!(l.content, LayerContent::Smart(_));
    if !smart_object {
        if moves {
            float_background(l);
        }
        check_locks(l, group, moves)?;
        if !matches!(l.content, LayerContent::Raster(_)) {
            return Err(EngineError::Other(format!("{label} needs a pixel layer (rasterize it first)")));
        }
    }
    let (cmd, name, step) = (cmd.to_string(), label.to_string(), label.to_string());
    crate::jobs::run(
        s,
        label,
        true,
        move |ctx| {
            ctx.check()?;
            let canvas = doc.bounds();
            let selection = doc.selection.clone();
            if smart_object {
                let sf = SmartFilter { command: cmd, params, blend: photocraft_color::BlendMode::Normal, opacity: 1.0, visible: true };
                ctx.stage(0.0, 1.0, &name, |ctl| {
                    if let Some(smart) = smart {
                        smart(ctl)?;
                    }
                    crate::smart_cmds::add_smart_filter(&mut doc, id, sf, selection.as_ref())
                })?;
                return Ok(Some(doc));
            }
            let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
            let Some(out) = ctx.stage(0.0, 0.9, &name, |ctl| f(crate::pixels_mut(l)?, selection.as_ref(), canvas, ctl))? else {
                return Ok(None);
            };
            ctx.check()?;
            // A linked layer mask follows a geometric warp.
            if let (Some(mf), Some(m)) = (mask, l.mask.as_mut())
                && m.linked
            {
                m.surface = ctx.stage(0.9, 1.0, &name, |_| mf(&m.surface));
            }
            *crate::pixels_mut(l)? = out;
            Ok(Some(doc))
        },
        move |s, doc: Option<Document>| {
            let changed = doc.is_some();
            if let Some(doc) = doc {
                s.edit(&step, move |d, _| {
                    *d = doc;
                    Ok(())
                })?;
            }
            Ok(finish(json!({"layer": id.0, "changed": changed})))
        },
    )
}

fn liquify(s: &mut Session, p: &Value) -> Result<Value> {
    let canvas = s.active().ok_or(EngineError::NoDocument)?.doc.bounds();
    let (strokes, cell) = liquify_params(LIQUIFY, p, canvas)?;
    let id = target(s, p)?;
    if strokes.is_empty() {
        return Ok(json!({"layer": id.0, "changed": false}));
    }
    let t0 = Stopwatch::start();
    // Replaying the strokes over a large canvas takes a while, so the job builds the field and
    // leaves its largest displacement here for the result.
    let found: Arc<OnceLock<f32>> = Arc::default();
    let (moved, measured, smart_strokes) = (found.clone(), found.clone(), strokes.clone());
    run_on_layer(
        s,
        LIQUIFY,
        "Liquify",
        p,
        false,
        Box::new(move |surf, sel, _, ctl| {
            let field = LiquifyField::from_strokes(canvas, cell, &strokes);
            moved.get_or_init(|| field.max_displacement());
            if field.is_identity() {
                return Ok(None);
            }
            ctl.check()?;
            let out = apply_liquify(surf, &field);
            Ok(Some(match sel {
                Some(sel) => mix_by_selection(surf, &out, sel)?,
                None => out,
            }))
        }),
        None,
        Some(Box::new(move |ctl| {
            measured.get_or_init(|| LiquifyField::from_strokes(canvas, cell, &smart_strokes).max_displacement());
            ctl.check()?;
            Ok(())
        })),
        move |mut r| {
            r["ms"] = json!(t0.ms());
            r["maxDisplacement"] = json!(found.get());
            r
        },
    )
}

/// Lifts the selected pixels (when there is a selection), deforms them with `f` and puts them
/// back over the rest; without a selection deforms the whole surface.
fn deform_selected(surf: &Surface, sel: Option<&Surface>, f: &dyn Fn(&Surface) -> Result<Surface>) -> Result<Surface> {
    match sel {
        Some(sel) => {
            let (lifted, mut rest) = crate::transform_cmds::split_selected(surf, sel);
            let moved = f(&lifted)?;
            crate::transform_cmds::composite_over(&mut rest, &moved)?;
            rest.prune();
            Ok(rest)
        }
        None => {
            let fmt = surf.format();
            let src = if fmt.alpha { surf.clone() } else { surf.convert(PixelFormat::new(fmt.mode, fmt.sample, true)) };
            f(&src)
        }
    }
}

fn puppet(s: &mut Session, p: &Value, cmd: &str) -> Result<Value> {
    let w = puppet_params(cmd, p)?;
    let id = target(s, p)?;
    let smart = matches!(s.active().and_then(|d| d.doc.layer(id)).map(|l| &l.content), Some(LayerContent::Smart(_)));
    if w.is_identity() && !smart {
        return Ok(json!({"layer": id.0, "changed": false}));
    }
    let it = interp(cmd, p)?;
    let name = cmd.to_string();
    let linked = s.active().and_then(|d| d.doc.layer(id)).and_then(|l| l.mask.as_ref()).filter(|m| m.linked).map(|m| m.surface.clone());
    // The layer's warp solves the mesh once and leaves the moved mask here for the mask step.
    let moved_mask: Arc<Mutex<Option<Surface>>> = Arc::default();
    let left = moved_mask.clone();
    let layer_fn: LayerFn = Box::new(move |surf, sel, _, _| {
        deform_selected(surf, sel, &|x| {
            // As `puppet_surface` sizes it.
            let b = x.covered_bounds();
            if b.is_empty() {
                return Ok(x.clone());
            }
            let too_far = || bad(&name, "the pins stretch the content too far: the result would cover more than 2^30 pixels");
            let (out, mask) = puppet_warp_with_mask(x, b, &w, it, linked.as_ref()).ok_or_else(too_far)?;
            *left.lock().unwrap_or_else(PoisonError::into_inner) = mask;
            Ok(out)
        })
        .map(Some)
    });
    let mask_fn: MaskFn = Some(Box::new(move |m| moved_mask.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_else(|| m.clone())));
    run_on_layer(s, cmd, "Puppet Warp", p, true, layer_fn, mask_fn, None, |r| r)
}

fn perspective(s: &mut Session, p: &Value, cmd: &str) -> Result<Value> {
    let planes = perspective_params(cmd, p)?;
    let id = target(s, p)?;
    perspective_selection(s, id).map_err(EngineError::Other)?;
    let smart = matches!(s.active().and_then(|d| d.doc.layer(id)).map(|l| &l.content), Some(LayerContent::Smart(_)));
    if PerspectiveMap::is_identity(&planes) && !smart {
        return Ok(json!({"layer": id.0, "changed": false, "planes": planes}));
    }
    let it = interp(cmd, p)?;
    let map = PerspectiveMap::new(&planes);
    let mask_fn: MaskFn = Some(Box::new(move |m| match &map {
        Some(map) => warp_mesh_gray(m, &|x, y| map.map(x, y), Interp::Bilinear),
        None => m.clone(),
    }));
    let warped = planes.clone();
    run_on_layer(
        s,
        cmd,
        "Perspective Warp",
        p,
        true,
        Box::new(move |surf, _, _, _| deform_selected(surf, None, &|x| Ok(perspective_surface(x, &warped, it))).map(Some)),
        mask_fn,
        None,
        move |mut r| {
            r["planes"] = json!(planes);
            r
        },
    )
}

pub fn specs() -> Vec<CommandSpec> {
    const L: &str = r##"{"strokes":[{"tool":"forwardWarp|reconstruct|smooth|twirlCw|twirlCcw|pucker|bloat|pushLeft|freeze|thaw|lassoMask|reconstructAll","size":px=100,"density":0-100=50,"pressure":0-100=100,"rate":0-100=80,"points":[[x,y,pressure?]…],"amount":%? (reconstructAll; lassoMask: 1 freezes the polygon in points, 0 thaws it)}…],"meshSize":px? (field resolution, px per node; default 2, or 4 above 4 MP),"layer":id?} — strokes replay in order on a fresh field; a selection limits the effect; on a smart object it becomes a smart filter"##;
    const P: &str = r##"{"pins":[{"src":[x,y],"dst":[x,y],"rotate":deg?,"depth":n?}…],"mode":"rigid|normal|distort"="normal","density":"fewer|normal|more"="normal","expansion":px=2,"interpolation":"bicubic|bilinear|nearest","layer":id?} — mesh over the opaque region, as-rigid-as-possible; on a smart object it becomes a smart filter"##;
    const Q: &str = r##"{"planes":[{"src":[[x,y]×4],"dst":[[x,y]×4]}…] (corners clockwise from top-left; corners that coincide in src are linked),"straighten":"horizontal|vertical|auto"?,"interpolation":"bicubic|bilinear|nearest","layer":id?}"##;
    vec![
        CommandSpec {
            id: LIQUIFY,
            label: "Liquify…",
            menu: &["Filter"],
            shortcut: Some("Cmd+Shift+X"),
            params: L,
            enabled: crate::filters::has_filterable_layer,
            journal: true,
            run: liquify,
        },
        CommandSpec {
            id: PUPPET,
            label: "Puppet Warp",
            menu: &["Edit"],
            shortcut: None,
            params: P,
            enabled: pixel_layer,
            journal: true,
            run: |s, p| puppet(s, p, PUPPET),
        },
        CommandSpec {
            id: PUPPET_SMART,
            label: "Puppet Warp",
            menu: &["Layer", "Smart Objects"],
            shortcut: None,
            params: P,
            enabled: smart_layer,
            journal: true,
            run: |s, p| puppet(s, p, PUPPET_SMART),
        },
        CommandSpec {
            id: PERSPECTIVE,
            label: "Perspective Warp",
            menu: &["Edit"],
            shortcut: None,
            params: Q,
            enabled: |s| pixel_layer(s).and_then(|()| active_perspective_selection(s)),
            journal: true,
            run: |s, p| perspective(s, p, PERSPECTIVE),
        },
        CommandSpec {
            id: PERSPECTIVE_SMART,
            label: "Perspective Warp",
            menu: &["Layer", "Smart Objects"],
            shortcut: None,
            params: Q,
            enabled: |s| smart_layer(s).and_then(|()| active_perspective_selection(s)),
            journal: true,
            run: |s, p| perspective(s, p, PERSPECTIVE_SMART),
        },
    ]
}

#[cfg(test)]
mod tests;
