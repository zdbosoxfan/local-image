//! Edit › Auto-Align Layers and Auto-Blend Layers, on the selected pixel layers.
//!
//! Both share Photomerge's registration and blending ([`photocraft_algo::panorama`] via
//! `photo_cmds`). Auto-Align matches Harris / steered-BRIEF features between every pair of
//! layers, chains the verified pairs from the reference layer (maximum spanning tree) and
//! bundle-adjusts all of them, then warps each layer. Projections: Auto, Perspective
//! (homography), Cylindrical and Spherical (rigid motion on the cylinder / sphere, focal length
//! from the homographies or EXIF), Collage (similarity) and Reposition (translation). The
//! reference stays put in the planar projections.
//!
//! Auto-Blend gives each selected layer a mask so the composite shows, per pixel, the sharpest
//! layer (Stack Images, for focus stacking) or one layer per region with seams routed where the
//! layers agree (Panorama). With Seamless Tones and Colors it also adds a merged layer blended
//! with Laplacian pyramids so transitions are invisible.

use lightcraft_merge::editor::panorama::Layout;
use photocraft_algo::pyramid;
use photocraft_algo::transform::Interp;
use photocraft_doc::{Document, Layer, LayerContent, LayerId, LayerMask};
use photocraft_geom::Rect;
use photocraft_raster::{Surface, to_rgba};
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::photo_cmds::{plane_matrix, register, seam_blend, seam_order, warp_placed};
use crate::{EngineError, Result, Session};

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

/// The selected raster layers, bottom to top.
fn selected_pixel_layers(s: &Session) -> Vec<LayerId> {
    let Some(st) = s.active() else { return Vec::new() };
    st.selected_layers().into_iter().filter(|id| st.doc.layer(*id).is_some_and(|l| matches!(l.content, LayerContent::Raster(_)))).collect()
}

/// A Background's built-in position lock permits conversion to an ordinary layer when moved.
fn pinned(doc: &Document, id: LayerId) -> bool {
    let locks = doc.effective_locks(id);
    let background = doc.layers.first().is_some_and(|l| l.id == id && crate::extra_cmds::is_background(l));
    locks.all || locks.pixels || (locks.position && !background)
}

fn two_layers(s: &Session) -> std::result::Result<(), String> {
    s.active().ok_or("no document open")?;
    if selected_pixel_layers(s).len() < 2 { Err("select two or more pixel layers in the Layers panel".into()) } else { Ok(()) }
}

const BLEND_UNAVAILABLE: &str = "The command \"Auto-Blend Layers\" is not currently available.";

/// Whether a type layer or a smart object is among the selected layers. Auto-Blend is unavailable
/// then, as in Photoshop, instead of quietly blending only the pixel layers.
fn has_type_or_smart_object(s: &Session) -> bool {
    let Some(st) = s.active() else { return false };
    st.selected_layers().iter().any(|id| st.doc.layer(*id).is_some_and(|l| matches!(l.content, LayerContent::Text(_) | LayerContent::Smart(_))))
}

fn blend_enabled(s: &Session) -> std::result::Result<(), String> {
    if has_type_or_smart_object(s) {
        return Err(BLEND_UNAVAILABLE.into());
    }
    two_layers(s)
}

fn auto_align(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "edit.autoAlignLayers";
    let ids = selected_pixel_layers(s);
    if ids.len() < 2 {
        return Err(bad(cmd, "select two or more pixel layers"));
    }
    let projection = p.get("projection").and_then(Value::as_str).unwrap_or("auto");
    let layout = Layout::parse(projection)
        .ok_or_else(|| bad(cmd, format!("unknown projection `{projection}` (auto|perspective|cylindrical|spherical|collage|reposition)")))?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let doc = st.doc.clone();
    let reference = match p.get("reference").and_then(Value::as_u64) {
        Some(r) if ids.contains(&LayerId(r)) => LayerId(r),
        Some(r) => return Err(bad(cmd, format!("reference {r} is not a selected pixel layer"))),
        None => ids.iter().copied().find(|id| pinned(&doc, *id)).unwrap_or(ids[0]),
    };
    let ref_idx = ids.iter().position(|i| *i == reference).unwrap_or(0);
    let area = doc.bounds();
    let surfs: Vec<&Surface> = ids.iter().map(|id| doc.layer(*id).and_then(|l| l.surface()).ok_or(EngineError::NoLayer(*id))).collect::<Result<_>>()?;
    let images: Vec<(&Surface, Rect)> = surfs.iter().map(|s| (*s, area)).collect();
    let focal35 = doc.metadata.exif.as_ref().and_then(|e| photocraft_algo::exif::read(e).focal_length_35mm);
    let geometric = p.get("geometricCorrection").and_then(Value::as_bool).unwrap_or(false);
    let interp = Interp::parse(p.get("interpolation").and_then(Value::as_str).unwrap_or("bicubic")).map_err(|e| bad(cmd, e))?;
    let al = register(&images, layout, Some(ref_idx), geometric, focal35)
        .ok_or_else(|| EngineError::Other("Auto-Align couldn't find enough matching detail between the layers".into()))?;
    let planar = matches!(al.layout, Layout::Perspective | Layout::Collage | Layout::Reposition);
    let mut inliers = vec![0usize; ids.len()];
    for &(a, b, n) in &al.pairs {
        inliers[a] += n;
        inliers[b] += n;
    }
    // Everything but the reference moves in planar layouts; every layer is reprojected otherwise.
    let moves: Vec<usize> = (0..ids.len()).filter(|&i| al.placements[i].is_some() && (i != ref_idx || !planar)).collect();
    let failed: Vec<u64> = (0..ids.len()).filter(|&i| al.placements[i].is_none()).map(|i| ids[i].0).collect();
    if moves.is_empty() {
        return Err(EngineError::Other("Auto-Align couldn't find enough matching detail between the layers".into()));
    }
    if let Some(l) = moves.iter().find(|&&i| pinned(&doc, ids[i])).and_then(|&i| doc.layer(ids[i])) {
        return Err(EngineError::Other(format!("Auto-Align can't move the locked layer \"{}\"", l.name)));
    }
    let warped: Vec<(LayerId, Surface, Option<Surface>)> = moves
        .iter()
        .map(|&i| {
            let pl = al.placements[i].as_ref().ok_or_else(|| EngineError::Other("Auto-Align lost a layer's placement".into()))?;
            let l = doc.layer(ids[i]).ok_or(EngineError::NoLayer(ids[i]))?;
            let surf = l.surface().ok_or(EngineError::NoLayer(ids[i]))?;
            let b = surf.content_bounds();
            let px = if b.is_empty() { surf.clone() } else { warp_placed(surf, b, (0.0, 0.0), pl, (0.0, 0.0), interp) };
            let mask = l.mask.as_ref().map(|m| {
                let mb = m.surface.content_bounds();
                if mb.is_empty() { m.surface.clone() } else { warp_placed(&m.surface, mb, (0.0, 0.0), pl, (0.0, 0.0), Interp::Bilinear) }
            });
            Ok((ids[i], px, mask))
        })
        .collect::<Result<_>>()?;
    s.edit("Auto-Align Layers", |doc, _| {
        for (id, px, mask) in &warped {
            crate::extra_cmds::background_to_layer(doc, *id);
            let l = doc.layer_mut(*id).ok_or(EngineError::NoLayer(*id))?;
            if let Some(surf) = l.surface_mut() {
                *surf = px.clone();
            }
            if let (Some(m), Some(ms)) = (&mut l.mask, mask) {
                m.surface = ms.clone();
            }
        }
        Ok(())
    })?;
    let model = match al.layout {
        Layout::Reposition => "reposition",
        Layout::Collage => "collage",
        Layout::Perspective | Layout::Auto => "perspective",
        Layout::Cylindrical => "cylindrical",
        Layout::Spherical => "spherical",
    };
    let aligned: Vec<Value> = moves
        .iter()
        .filter_map(|&i| {
            let pl = al.placements[i].as_ref()?;
            Some(json!({"layer": ids[i].0, "model": model, "matches": inliers[i], "matrix": plane_matrix(pl, (0.0, 0.0)).map(|h| h.0.to_vec())}))
        })
        .collect();
    Ok(json!({"reference": reference.0, "layout": al.layout.name(), "focal": al.focal, "rms": al.rms, "aligned": aligned, "failed": failed}))
}

/// Native-channel pixels of a layer over `area` (transparent outside its content).
fn pixels(l: &Layer, area: Rect) -> Option<(Vec<f32>, photocraft_color::PixelFormat)> {
    let s = l.surface()?;
    Some((s.read_region(area), s.format()))
}

fn auto_blend(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "edit.autoBlendLayers";
    if has_type_or_smart_object(s) {
        return Err(EngineError::Other(BLEND_UNAVAILABLE.into()));
    }
    let ids = selected_pixel_layers(s);
    if ids.len() < 2 {
        return Err(bad(cmd, "select two or more pixel layers"));
    }
    let method = p.get("method").and_then(Value::as_str).unwrap_or("panorama");
    if !matches!(method, "panorama" | "stack") {
        return Err(bad(cmd, "`method` must be panorama|stack"));
    }
    let seamless = p.get("seamlessTones").and_then(Value::as_bool).unwrap_or(true);
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let doc: std::sync::Arc<Document> = st.doc.clone();
    let mut area = Rect::EMPTY;
    for id in &ids {
        if let Some(b) = doc.layer(*id).and_then(|l| l.surface()).map(|s| s.content_bounds()) {
            area = area.union(&b);
        }
    }
    let area = area.intersect(&doc.bounds());
    if area.is_empty() {
        return Err(EngineError::Other("the selected layers are empty".into()));
    }
    // Held per work-area pixel as f32: each layer's pixels, luminance, alpha and mask weight, plus
    // the merged picture and the depth map. Refused before any layer is expanded.
    let channels = ids.iter().filter_map(|id| doc.layer(*id).and_then(|l| l.surface()).map(|s| s.channels() as u64)).max().unwrap_or(4);
    let per_px = (ids.len() as u64).saturating_mul(channels.saturating_add(3)).saturating_add(channels.saturating_mul(2)).saturating_mul(4);
    crate::allocation::check_dense(area, per_px, "Auto-Blend")?;
    let (w, h) = (area.width() as usize, area.height() as usize);
    let mut imgs: Vec<Vec<f32>> = Vec::new();
    let mut luma: Vec<Vec<f32>> = Vec::new();
    let mut alpha: Vec<Vec<f32>> = Vec::new();
    let mut fmt = None;
    for id in &ids {
        let l = doc.layer(*id).ok_or(EngineError::NoLayer(*id))?;
        let (px, f) = pixels(l, area).ok_or(EngineError::NoLayer(*id))?;
        let n = f.channels();
        let (mut lv, mut av) = (vec![0.0f32; w * h], vec![0.0f32; w * h]);
        for i in 0..w * h {
            let c = to_rgba(&f, &px[i * n..(i + 1) * n]);
            lv[i] = li_color::luminance_709([c[0], c[1], c[2]]);
            av[i] = c[3];
        }
        if fmt.is_some_and(|g: photocraft_color::PixelFormat| g != f) {
            return Err(EngineError::Other("the layers have different pixel formats".into()));
        }
        fmt = Some(f);
        imgs.push(px);
        luma.push(lv);
        alpha.push(av);
    }
    let fmt = fmt.ok_or(EngineError::NoDocument)?;
    let (weights, blended) = if method == "stack" {
        let weights = pyramid::stack_weights(w, h, &luma, &alpha);
        let blended = seamless.then(|| {
            let refs: Vec<&[f32]> = imgs.iter().map(Vec::as_slice).collect();
            pyramid::blend(w, h, fmt.channels(), &refs, &weights, pyramid::auto_levels(w, h))
        });
        (weights, blended)
    } else {
        // Panorama: seams routed through agreement, multi-band blended (photo_cmds).
        let surfs: Vec<Surface> =
            ids.iter().map(|id| doc.layer(*id).and_then(|l| l.surface()).cloned().ok_or(EngineError::NoLayer(*id))).collect::<Result<_>>()?;
        let order = seam_order(&surfs, 0);
        let b = seam_blend(&surfs, area, &order, seamless, false, None);
        let weights: Vec<Vec<f32>> = b.layers.iter().map(|(_, m)| m.read_region(area)).collect();
        let blended = seamless.then(|| b.composite.read_region(area));
        (weights, blended)
    };
    let top = *ids.last().ok_or_else(|| EngineError::Other("Auto-Blend needs two or more layers".into()))?;
    let label = "Auto-Blend Layers";
    // The Background can't have a mask. In a two-layer panorama Photoshop leaves it the
    // Background, unmasked under the other layer, which shows only where the Background has no
    // pixels; otherwise (not measured) it becomes a normal layer first, as when adding a mask.
    let background = doc.layers.first().filter(|l| ids.contains(&l.id) && crate::extra_cmds::is_background(l)).map(|l| l.id);
    let keep_background = background.filter(|_| method == "panorama" && ids.len() == 2);
    let mut weights = weights;
    if let Some(bg_alpha) = keep_background.and_then(|bg| ids.iter().position(|id| *id == bg)).map(|i| &alpha[i]) {
        for (id, wt) in ids.iter().zip(weights.iter_mut()) {
            if Some(*id) != keep_background {
                for (v, a) in wt.iter_mut().zip(bg_alpha) {
                    *v *= 1.0 - a;
                }
            }
        }
    }
    let new_layer = s.edit(label, |doc, active| {
        for (id, wt) in ids.iter().zip(&weights) {
            if Some(*id) == background {
                if keep_background.is_some() {
                    continue;
                }
                crate::extra_cmds::background_to_layer(doc, *id);
            }
            let l = doc.layer_mut(*id).ok_or(EngineError::NoLayer(*id))?;
            let mut mask = LayerMask::hide_all();
            mask.surface.write_region(area, wt);
            mask.surface.prune();
            l.mask = Some(mask);
        }
        let Some(px) = &blended else { return Ok(None) };
        let mut l = Layer::raster(doc.next_layer_name("Blended"), fmt);
        if let Some(surf) = l.surface_mut() {
            surf.write_region(area, px);
            surf.prune();
        }
        let nid = doc.insert_above(Some(top), l);
        *active = Some(nid);
        Ok(Some(nid))
    })?;
    Ok(json!({"method": method, "layers": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "blended": new_layer.map(|l| l.0)}))
}

macro_rules! spec {
    ($id:literal, $label:literal, $params:literal, $enabled:expr, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: &["Edit"], shortcut: None, params: $params, enabled: $enabled, run: $run, journal: true }
    };
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!(
            "edit.autoAlignLayers",
            "Auto-Align Layers…",
            r##"{"projection":"auto|perspective|cylindrical|spherical|collage|reposition","reference":layer id?=the locked selected layer, else the bottom selected layer,"geometricCorrection":bool=false,"interpolation":"bicubic|bilinear|nearest"}"##,
            two_layers,
            auto_align
        ),
        spec!("edit.autoBlendLayers", "Auto-Blend Layers…", r##"{"method":"panorama|stack","seamlessTones":bool=true}"##, blend_enabled, auto_blend),
    ]
}

/// V8 key-object alignment. It adds a separate command; existing pixel registration and
/// Photoshop layer.align IDs keep their original semantics and linked-layer behavior.
pub(crate) fn vector_align(s: &mut Session, p: &Value) -> Result<Value> {
    use crate::vector_packages::constraints::arithmetic::error;
    use crate::vector_packages::layout::{self, Capture};
    let capture: Capture =
        serde_json::from_value(p.get("capture").cloned().ok_or_else(|| error("alignment requires capture"))?).map_err(|e| error(e.to_string()))?;
    capture.check(s)?;
    let edge = p.get("edge").and_then(Value::as_str).ok_or_else(|| error("alignment requires edge"))?;
    let (axis, fraction) = match edge {
        "left" => (0, 0.),
        "centerX" => (0, 0.5),
        "right" => (0, 1.),
        "top" => (1, 0.),
        "centerY" => (1, 0.5),
        "bottom" => (1, 1.),
        _ => return Err(error("unknown alignment edge")),
    };
    let key = p.get("key").map(|v| v.as_u64().map(LayerId).ok_or_else(|| error("key must be a layer id"))).transpose()?;
    if key.is_some_and(|id| !capture.layers.contains(&id)) {
        return Err(error("key must belong to the captured selection"));
    }
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let target = match key {
        Some(id) => layout::bounds(st.doc.layer(id).ok_or(EngineError::NoLayer(id))?)?,
        None => layout::selection_bounds(&st.doc, &capture.layers)?,
    };
    let coordinate = target[axis] + fraction * target[axis + 2];
    let shifts = capture
        .layers
        .iter()
        .map(|id| {
            let b = layout::bounds(st.doc.layer(*id).ok_or(EngineError::NoLayer(*id))?)?;
            let mut delta = [0.; 2];
            delta[axis] = coordinate - b[axis] - fraction * b[axis + 2];
            Ok((*id, delta))
        })
        .collect::<Result<Vec<_>>>()?;
    publish_vector_moves(s, &capture, shifts)?;
    Ok(json!({"aligned":capture.layers.len(),"key":key}))
}
/// Equal gaps or an explicit gap in document pixels. An interior key stays stationary;
/// neighbours are placed to either side in stable geometric order. With no explicit gap,
/// the original outer span is retained. Negative gaps deliberately allow overlap.
pub(crate) fn vector_spacing(s: &mut Session, p: &Value) -> Result<Value> {
    use crate::vector_packages::constraints::arithmetic::{error, finite};
    use crate::vector_packages::layout::{self, Capture};
    let capture: Capture =
        serde_json::from_value(p.get("capture").cloned().ok_or_else(|| error("spacing requires capture"))?).map_err(|e| error(e.to_string()))?;
    capture.check(s)?;
    if capture.layers.len() < 2 {
        return Err(error("spacing needs at least two layers"));
    }
    let axis = match p.get("axis").and_then(Value::as_str) {
        Some("x") => 0,
        Some("y") => 1,
        _ => return Err(error("axis must be x or y")),
    };
    let key = p.get("key").map(|v| v.as_u64().map(LayerId).ok_or_else(|| error("key must be a layer id"))).transpose()?;
    if key.is_some_and(|id| !capture.layers.contains(&id)) {
        return Err(error("key must belong to the captured selection"));
    }
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let mut items =
        capture.layers.iter().map(|id| Ok((*id, layout::bounds(st.doc.layer(*id).ok_or(EngineError::NoLayer(*id))?)?))).collect::<Result<Vec<_>>>()?;
    items.sort_by(|a, b| a.1[axis].total_cmp(&b.1[axis]).then_with(|| a.0.0.cmp(&b.0.0)));
    let first = items.first().ok_or_else(|| error("empty selection"))?;
    let end = items.iter().map(|(_, b)| b[axis] + b[axis + 2]).fold(f64::NEG_INFINITY, f64::max);
    let span = end - first.1[axis];
    let total: f64 = items.iter().map(|(_, b)| b[axis + 2]).sum();
    let gap = match p.get("spacing") {
        Some(v) => finite(v.as_f64().ok_or_else(|| error("spacing must be numeric"))?)?,
        None => (span - total) / (items.len() - 1) as f64,
    };
    let anchor = key.and_then(|id| items.iter().position(|(layer, _)| *layer == id)).unwrap_or(0);
    let mut positions = vec![0.; items.len()];
    positions[anchor] = items[anchor].1[axis];
    for i in anchor + 1..items.len() {
        positions[i] = positions[i - 1] + items[i - 1].1[axis + 2] + gap;
    }
    for i in (0..anchor).rev() {
        positions[i] = positions[i + 1] - gap - items[i].1[axis + 2];
    }
    let shifts = items
        .iter()
        .zip(positions)
        .map(|((id, b), position)| {
            finite(position)?;
            let mut delta = [0.; 2];
            delta[axis] = position - b[axis];
            Ok((*id, delta))
        })
        .collect::<Result<Vec<_>>>()?;
    publish_vector_moves(s, &capture, shifts)?;
    Ok(json!({"spacing":gap,"key":key}))
}
fn publish_vector_moves(s: &mut Session, capture: &crate::vector_packages::layout::Capture, shifts: Vec<(LayerId, [f64; 2])>) -> Result<()> {
    use crate::vector_packages::layout;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let mut prepared = Vec::new();
    let mut pixels = 0u64;
    for (id, d) in shifts {
        let layer = layout::transformed(&st.doc, st.doc.layer(id).ok_or(EngineError::NoLayer(id))?, photocraft_geom::Affine::translate(d[0], d[1]))?;
        pixels = pixels.saturating_add(layout::prepared_pixels(&layer)?);
        layout::check_pixel_sum(pixels)?;
        prepared.push(layer);
    }
    capture.check(s)?;
    s.edit("Vector Align / Spacing", |doc, _| {
        for l in prepared {
            let id = l.id;
            *doc.layer_mut(id).ok_or(EngineError::NoLayer(id))? = l;
        }
        Ok(())
    })
}

#[cfg(test)]
#[path = "align_cmds/auto_blend_background_tests.rs"]
mod auto_blend_background_tests;

#[cfg(test)]
#[path = "align_cmds/auto_blend_layer_kinds_tests.rs"]
mod auto_blend_layer_kinds_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic texture written into a layer at offset (dx, dy).
    fn texture_layer(s: &mut Session, name: &str, dx: i32, dy: i32) -> LayerId {
        s.execute("layer.new.layer", json!({"name": name})).unwrap();
        let id = s.active().unwrap().active_layer.unwrap();
        paint_texture(s, id, dx, dy);
        id
    }

    fn paint_texture(s: &mut Session, id: LayerId, dx: i32, dy: i32) {
        s.edit("tex", |doc, _| {
            let surf = doc.layer_mut(id).unwrap().surface_mut().unwrap();
            let mut seed = 99u64;
            let mut rnd = || {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as f64 / (1u64 << 31) as f64
            };
            surf.fill_rect(Rect::new(dx, dy, dx + 240, dy + 180), &[0.4, 0.4, 0.4, 1.0]);
            for _ in 0..120 {
                let (x, y) = ((rnd() * 220.0) as i32, (rnd() * 160.0) as i32);
                let (sw, sh) = (4 + (rnd() * 14.0) as i32, 4 + (rnd() * 10.0) as i32);
                let v = rnd() as f32;
                surf.fill_rect(Rect::new(dx + x, dy + y, dx + x + sw, dy + y + sh), &[v, 1.0 - v, v * 0.5, 1.0]);
            }
            Ok(())
        })
        .unwrap();
    }

    fn select(s: &mut Session, ids: &[LayerId]) {
        s.execute("layer.select", json!({"layer": ids[0].0})).unwrap();
        for id in &ids[1..] {
            s.execute("layer.select", json!({"layer": id.0, "mode": "add"})).unwrap();
        }
    }

    #[test]
    fn auto_align_repositions_at_all_depths() {
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 300, "height": 240, "depth": depth, "background": "transparent"})).unwrap();
            let a = texture_layer(&mut s, "A", 20, 20);
            let b = texture_layer(&mut s, "B", 31, 13);
            assert!(!s.is_enabled("edit.autoAlignLayers"), "one layer selected");
            select(&mut s, &[a, b]);
            assert!(s.is_enabled("edit.autoAlignLayers"));
            let r = s.execute("edit.autoAlignLayers", json!({"projection": "reposition"})).unwrap();
            assert_eq!(r["reference"], a.0);
            let bb = s.active().unwrap().doc.layer(b).unwrap().surface().unwrap().content_bounds();
            assert!((bb.x0 - 20).abs() <= 1 && (bb.y0 - 20).abs() <= 1, "depth {depth}: {bb:?} {r}");
            s.undo();
            let bb = s.active().unwrap().doc.layer(b).unwrap().surface().unwrap().content_bounds();
            assert_eq!((bb.x0, bb.y0), (31, 13));
        }
    }

    #[test]
    fn auto_align_auto_projection_and_errors() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 300, "height": 240, "background": "transparent"})).unwrap();
        let a = texture_layer(&mut s, "A", 20, 20);
        let b = texture_layer(&mut s, "B", 26, 25);
        select(&mut s, &[a, b]);
        let r = s.execute("edit.autoAlignLayers", json!({})).unwrap();
        let m = r["aligned"][0]["matrix"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
        assert!((m[2] + 6.0).abs() < 1.0 && (m[5] + 5.0).abs() < 1.0, "{r}");
        assert!(s.execute("edit.autoAlignLayers", json!({"projection": "sideways"})).is_err());
        assert!(s.execute("edit.autoAlignLayers", json!({"reference": 9999})).is_err());
    }

    #[test]
    fn auto_blend_panorama_masks_and_seamless_layer() {
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 200, "height": 60, "depth": depth, "background": "transparent"})).unwrap();
            s.execute("layer.new.layer", json!({"name": "left"})).unwrap();
            s.edit("l", |doc, active| {
                doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(0, 0, 130, 60), &[0.2, 0.3, 0.8, 1.0]);
                Ok(())
            })
            .unwrap();
            let left = s.active().unwrap().active_layer.unwrap();
            s.execute("layer.new.layer", json!({"name": "right"})).unwrap();
            s.edit("r", |doc, active| {
                doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(70, 0, 200, 60), &[0.9, 0.6, 0.2, 1.0]);
                Ok(())
            })
            .unwrap();
            let right = s.active().unwrap().active_layer.unwrap();
            select(&mut s, &[left, right]);
            let r = s.execute("edit.autoBlendLayers", json!({"method": "panorama"})).unwrap();
            let doc = &s.active().unwrap().doc;
            let ml = doc.layer(left).unwrap().mask.as_ref().unwrap();
            let mr = doc.layer(right).unwrap().mask.as_ref().unwrap();
            assert_eq!((ml.value(10, 30), mr.value(10, 30)), (1.0, 0.0), "depth {depth}");
            assert_eq!((ml.value(190, 30), mr.value(190, 30)), (0.0, 1.0));
            let blended = LayerId(r["blended"].as_u64().unwrap());
            let px = doc.layer(blended).unwrap().surface().unwrap().pixel(5, 30);
            assert!((px[2] - 0.8).abs() < 0.02, "{px:?}");
            s.undo();
            assert!(s.active().unwrap().doc.layer(left).unwrap().mask.is_none());
        }
    }

    #[test]
    fn auto_blend_stack_without_seamless() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 64, "height": 64, "background": "transparent"})).unwrap();
        s.execute("layer.new.layer", json!({"name": "sharp"})).unwrap();
        s.edit("checker", |doc, active| {
            let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            for y in (0..64).step_by(2) {
                for x in (0..64).step_by(2) {
                    let v = if (x / 2 + y / 2) % 2 == 0 { 0.1 } else { 0.9 };
                    surf.fill_rect(Rect::new(x, y, x + 2, y + 2), &[v, v, v, 1.0]);
                }
            }
            Ok(())
        })
        .unwrap();
        let a = s.active().unwrap().active_layer.unwrap();
        s.execute("layer.new.layer", json!({"name": "flat"})).unwrap();
        s.edit("flat", |doc, active| {
            doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(0, 0, 64, 64), &[0.5, 0.5, 0.5, 1.0]);
            Ok(())
        })
        .unwrap();
        let flat = s.active().unwrap().active_layer.unwrap();
        select(&mut s, &[a, flat]);
        let r = s.execute("edit.autoBlendLayers", json!({"method": "stack", "seamlessTones": false})).unwrap();
        assert!(r["blended"].is_null());
        let doc = &s.active().unwrap().doc;
        // The detailed layer is sharper everywhere.
        let shown = (0..64).filter(|x| doc.layer(a).unwrap().mask.as_ref().unwrap().value(*x, 32) > 0.5).count();
        assert_eq!(shown, 64);
        assert_eq!(doc.layer(flat).unwrap().mask.as_ref().unwrap().value(10, 10), 0.0);
        assert!(s.execute("edit.autoBlendLayers", json!({"method": "sideways"})).is_err());
    }

    #[test]
    fn dsfix_v059_spacing_uses_farthest_edge_on_both_axes() {
        use crate::vector_packages::layout::{Capture, bounds};
        use photocraft_doc::{ColorMode, Document, Layer, LayerContent, SampleType, ShapeLayer, Size};
        for axis in ["x", "y"] {
            let mut doc = Document::new("Spacing", Size::new(160, 160), ColorMode::Rgb, SampleType::U8);
            let mut ids = Vec::new();
            for (start, size) in [(0., 10.), (20., 100.), (100., 10.)] {
                let rect = if axis == "x" { [start, 20., size, 10.] } else { [20., start, 10., size] };
                let l = Layer::new(
                    "Shape",
                    LayerContent::Shape(ShapeLayer { path: photocraft_vector::shapes::rect(rect[0], rect[1], rect[2], rect[3]), ..Default::default() }),
                );
                ids.push(l.id);
                doc.layers.push(l);
            }
            let mut s = Session::new();
            s.add_document(doc, None);
            let capture = Capture::begin(&s, ids.clone()).unwrap();
            let result = vector_spacing(&mut s, &json!({"capture":capture,"axis":axis})).unwrap();
            assert_eq!(result["spacing"], 0.);
            let i = usize::from(axis == "y");
            let b = bounds(s.active().unwrap().doc.layer(ids[2]).unwrap()).unwrap();
            assert_eq!(b[i] + b[i + 2], 120.);
            assert!(s.undo());
        }
    }
    #[test]
    fn auto_align_keeps_a_locked_layer_as_the_reference() {
        for lock in ["all", "position", "pixels"] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 300, "height": 240, "background": "transparent"})).unwrap();
            let a = texture_layer(&mut s, "A", 20, 20);
            let b = texture_layer(&mut s, "B", 31, 13);
            s.edit("lock", |doc, _| {
                doc.layer_mut(b).unwrap().locks =
                    photocraft_doc::Locks { all: lock == "all", position: lock == "position", pixels: lock == "pixels", ..Default::default() };
                Ok(())
            })
            .unwrap();
            select(&mut s, &[a, b]);
            let r = s.execute("edit.autoAlignLayers", json!({"projection": "reposition"})).unwrap();
            assert_eq!(r["reference"], b.0, "{lock}: {r}");
            let doc = &s.active().unwrap().doc;
            let bb = doc.layer(b).unwrap().surface().unwrap().content_bounds();
            assert_eq!((bb.x0, bb.y0), (31, 13), "{lock}: the locked layer stays put");
            let ab = doc.layer(a).unwrap().surface().unwrap().content_bounds();
            assert!((ab.x0 - 31).abs() <= 1 && (ab.y0 - 13).abs() <= 1, "{lock}: {ab:?} {r}");
            // An explicit reference that would move the locked layer is refused.
            s.undo();
            assert!(s.execute("edit.autoAlignLayers", json!({"projection": "reposition", "reference": a.0})).is_err());
            // Two locked layers: nothing may move.
            s.edit("lock", |doc, _| {
                doc.layer_mut(a).unwrap().locks =
                    photocraft_doc::Locks { all: lock == "all", position: lock == "position", pixels: lock == "pixels", ..Default::default() };
                Ok(())
            })
            .unwrap();
            assert!(s.execute("edit.autoAlignLayers", json!({"projection": "reposition"})).is_err());
            let bb = s.active().unwrap().doc.layer(a).unwrap().surface().unwrap().content_bounds();
            assert_eq!((bb.x0, bb.y0), (20, 20));
        }
    }

    #[test]
    fn auto_align_moves_the_background_as_a_normal_layer() {
        let setup = || {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 300, "height": 240, "background": "white"})).unwrap();
            let bg = s.active().unwrap().doc.layers[0].id;
            paint_texture(&mut s, bg, 20, 20);
            let b = texture_layer(&mut s, "B", 31, 13);
            select(&mut s, &[bg, b]);
            (s, bg, b)
        };
        for projection in ["cylindrical", "spherical", "auto"] {
            let (mut s, bg, b) = setup();
            let r = s.execute("edit.autoAlignLayers", json!({"projection": projection})).unwrap_or_else(|e| panic!("{projection}: {e}"));
            let doc = &s.active().unwrap().doc;
            let moved = r["aligned"].as_array().unwrap().iter().any(|a| a["layer"] == bg.0);
            assert_eq!(moved, projection != "auto" || r["layout"] != "perspective", "{projection}: {r}");
            assert_eq!(crate::extra_cmds::is_background(doc.layer(bg).unwrap()), !moved, "{projection}: a moved Background is a normal layer: {r}");
            if moved {
                assert_eq!(doc.layer(bg).unwrap().name, "Layer 0", "{projection}");
            }
            assert!(doc.layer(b).is_some(), "{projection}");
            s.undo();
            assert!(crate::extra_cmds::is_background(s.active().unwrap().doc.layer(bg).unwrap()), "{projection}: undo restores the Background");
        }
        // Planar, with the other layer as the reference: the Background moves onto it.
        let (mut s, bg, b) = setup();
        s.execute("edit.autoAlignLayers", json!({"projection": "reposition", "reference": b.0})).unwrap();
        let doc = &s.active().unwrap().doc;
        assert!(!crate::extra_cmds::is_background(doc.layer(bg).unwrap()));
        // Default reference: the Background (bottom) stays put and stays the Background.
        let (mut s, bg, b) = setup();
        let r = s.execute("edit.autoAlignLayers", json!({"projection": "reposition"})).unwrap();
        assert_eq!(r["reference"], bg.0, "{r}");
        let doc = &s.active().unwrap().doc;
        assert!(crate::extra_cmds::is_background(doc.layer(bg).unwrap()));
        let bb = doc.layer(b).unwrap().surface().unwrap().content_bounds();
        assert!((bb.x0 - 20).abs() <= 1 && (bb.y0 - 20).abs() <= 1, "{bb:?} {r}");
    }
}
