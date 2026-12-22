//! Edit › Free Transform / Transform: projective transforms of layers (and the selection).

use photocraft_algo::transform::{Homography, Interp, QuadMap, warp_surface, warp_surface_in_canvas, warp_surface_map};
use photocraft_color::PixelFormat;
use photocraft_doc::{Document, Layer, LayerContent, LayerId, Locks};
use photocraft_geom::{Affine, Rect};
use photocraft_raster::Surface;
use photocraft_vector::projective;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

fn has_layer(s: &Session) -> std::result::Result<(), String> {
    s.active().and_then(|d| d.active_layer).map(|_| ()).ok_or_else(|| "no active layer".into())
}

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: "edit.transform".into(), msg: msg.into() }
}

/// Document-space bounds a transform of `layer` starts from (what Free Transform frames).
/// Content scans are cached per tile: snapping asks for every layer's bounds per Move drag.
pub fn transform_bounds(doc: &Document, layer: &Layer) -> Rect {
    let content = match &layer.content {
        LayerContent::Group(g) => g.children.iter().map(|l| transform_bounds(doc, l)).fold(Rect::EMPTY, |a, b| a.union(&b)),
        // The pixels it shows: the Eraser leaves its colour in pixels at alpha 0.
        LayerContent::Raster(s) => photocraft_compose::bounds::painted_bounds(s),
        _ => layer.surface().map_or(Rect::EMPTY, photocraft_compose::bounds::content_bounds),
    };
    let content =
        if content.is_empty() { layer.mask.as_ref().map_or(Rect::EMPTY, |m| photocraft_compose::bounds::content_bounds(&m.surface)) } else { content };
    match &doc.selection {
        Some(sel) if !layer.is_group() => content.intersect(&sel.content_bounds()),
        _ => content,
    }
}

/// Warp a surface whose pixels outside the content read as `default` (masks, selections):
/// warp the content with alpha, then flatten back onto the default value.
pub(crate) fn warp_gray(s: &Surface, h: &Homography, interp: Interp) -> Surface {
    warp_gray_map(s, &QuadMap::Projective(*h), interp)
}

/// local-image: [`warp_gray`] through a [`QuadMap`] (folded Distort / Perspective quads too).
pub(crate) fn warp_gray_map(s: &Surface, h: &QuadMap, interp: Interp) -> Surface {
    let default = s.default_pixel().first().copied().unwrap_or(0.0);
    let fmt = s.format();
    let src = s.content_bounds();
    let mut out = Surface::with_default(fmt, &[default]);
    if src.is_empty() {
        return out;
    }
    // Content-only copy (default 0 + alpha) so the "outside" is transparent during the warp.
    let with_alpha = PixelFormat::new(fmt.mode, fmt.sample, true);
    let mut tmp = Surface::new(with_alpha);
    let v = s.read_region(src);
    tmp.write_region(src, &v.iter().flat_map(|g| [*g, 1.0]).collect::<Vec<f32>>());
    let w = warp_surface_map(&tmp, src, h, interp);
    // Clear the old content region, then composite the warped content over it. These are written as
    // two sparse regions rather than one dense `src ∪ warped` block: a transform that moves the
    // content far away (e.g. a huge translation) would otherwise allocate a buffer spanning both and
    // hang/OOM. `Surface` is tile-sparse, so distant regions cost only their own tiles.
    let old: Vec<f32> = vec![default; src.width() as usize * src.height() as usize];
    out.write_region(src, &old);
    let b = w.content_bounds();
    if !b.is_empty() {
        let px = w.read_region(b);
        let flat: Vec<f32> = px.as_chunks::<2>().0.iter().map(|p| p[0] * p[1] + default * (1.0 - p[1])).collect();
        out.write_region(b, &flat);
    }
    out.prune();
    out
}

/// Split a single-channel surface whose outside reads as its default (a mask, a channel) by a
/// selection: (the selected values as grey + alpha = selection, the surface with the selected
/// values replaced by the default). `None` for surfaces that aren't a single grey channel.
pub fn split_gray_selected(s: &Surface, sel: &Surface) -> Option<(Surface, Surface)> {
    let fmt = s.format();
    if fmt.alpha || fmt.channels() != 1 {
        return None;
    }
    let default = s.default_pixel().first().copied().unwrap_or(0.0);
    let mut rest = s.clone();
    let mut lifted = Surface::new(PixelFormat::new(fmt.mode, fmt.sample, true));
    // Everything selected moves, including default-valued parts outside the painted content, so
    // the moved region stays aligned with the moved pixels.
    let area = sel.content_bounds();
    if area.is_empty() {
        return Some((lifted, rest));
    }
    let v = s.read_region(area);
    let w = area.width() as usize;
    let mut lp = Vec::with_capacity(v.len() * 2);
    let mut rp = Vec::with_capacity(v.len());
    for (i, g) in v.iter().enumerate() {
        let (x, y) = (area.x0 + (i % w) as i32, area.y0 + (i / w) as i32);
        let k = sel.sample_channel(x, y, 0);
        lp.extend([*g, k]);
        rp.push(g * (1.0 - k) + default * k);
    }
    lifted.write_region(area, &lp);
    lifted.prune();
    rest.write_region(area, &rp);
    rest.prune();
    Some((lifted, rest))
}

/// [`warp_gray`] limited to a selection: only the selected values move (the vacated area reads as
/// the default), as the selected pixels of the layer do.
pub(crate) fn warp_gray_selected(s: &Surface, sel: &Surface, h: &Homography, interp: Interp) -> Surface {
    warp_gray_selected_map(s, sel, &QuadMap::Projective(*h), interp)
}

/// local-image: [`warp_gray_selected`] through a [`QuadMap`].
pub(crate) fn warp_gray_selected_map(s: &Surface, sel: &Surface, h: &QuadMap, interp: Interp) -> Surface {
    let Some((lifted, mut out)) = split_gray_selected(s, sel) else { return warp_gray_map(s, h, interp) };
    let src = lifted.content_bounds();
    if src.is_empty() {
        return out;
    }
    let w = warp_surface_map(&lifted, src, h, interp);
    let b = w.content_bounds();
    if !b.is_empty() {
        let moved = w.read_region(b);
        let under = out.read_region(b);
        let flat: Vec<f32> = moved.as_chunks::<2>().0.iter().zip(&under).map(|(p, u)| p[0] * p[1] + u * (1.0 - p[1])).collect();
        out.write_region(b, &flat);
    }
    out.prune();
    out
}

/// The surface Free Transform moves by itself when the params target one (`"target"`): an
/// unlinked layer mask, an alpha channel or the Quick Mask. `None` means the layer, with its
/// linked masks (a targeted *linked* mask moves together with its layer, as in Photoshop).
pub fn lone_target<'a>(doc: &'a Document, layer: Option<LayerId>, p: &Value) -> Result<Option<&'a Surface>> {
    use crate::channel_cmds::Target;
    match crate::channel_cmds::target_of(p) {
        Target::Pixels => Ok(None),
        Target::Mask => {
            let id = layer.ok_or_else(|| EngineError::Other("no active layer".into()))?;
            let l = doc.layer(id).ok_or(EngineError::NoLayer(id))?;
            let m = l.mask.as_ref().ok_or_else(|| EngineError::Other("layer has no mask".into()))?;
            Ok((!m.linked).then_some(&m.surface))
        }
        Target::Alpha(i) => doc
            .channels
            .get(i)
            .map(|c| Some(&c.surface))
            .ok_or_else(|| EngineError::Other(format!("no alpha channel {i} (document has {})", doc.channels.len()))),
        Target::QuickMask => doc.quick_mask.as_ref().map(|c| Some(&c.surface)).ok_or_else(|| EngineError::Other("not in Quick Mask mode".into())),
    }
}

/// [`lone_target`], mutably.
pub fn lone_target_mut<'a>(doc: &'a mut Document, layer: Option<LayerId>, p: &Value) -> Result<Option<&'a mut Surface>> {
    if lone_target(doc, layer, p)?.is_none() {
        return Ok(None);
    }
    crate::channel_cmds::target_surface(doc, layer, p).map(|(s, _)| Some(s))
}

/// The frame Free Transform starts from on a lone target: its painted content (the whole canvas
/// when nothing is painted), within the selection.
pub fn target_bounds(doc: &Document, surf: &Surface) -> Rect {
    let content = surf.content_bounds();
    let content = if content.is_empty() { doc.bounds() } else { content };
    match &doc.selection {
        Some(sel) => content.intersect(&sel.content_bounds()),
        None => content,
    }
}

/// The layers Free Transform moves with the Layers panel's selection (upstream #6501): with
/// several layers selected, each one with its linked layers that no moving group carries, but
/// not the Background. With one layer selected (or only the Background besides it), the active
/// layer.
pub fn selection_targets(st: &crate::DocState) -> Vec<LayerId> {
    let selected = st.selected_layers();
    if selected.len() < 2 {
        return st.active_layer.into_iter().collect();
    }
    let ids: Vec<LayerId> = crate::layer_multi_cmds::move_targets(&st.doc, &selected)
        .into_iter()
        .filter(|id| !st.doc.layer(*id).is_some_and(crate::extra_cmds::is_background))
        .collect();
    if ids.is_empty() { st.active_layer.into_iter().collect() } else { ids }
}

/// Does `l` move whole under a selection? Groups, type, shapes, smart objects and symbols do;
/// only pixel layers move just their selected pixels (#205).
pub fn moves_whole(l: &Layer) -> bool {
    matches!(l.content, LayerContent::Group(_) | LayerContent::Text(_) | LayerContent::Shape(_) | LayerContent::Smart(_) | LayerContent::Symbol(_))
}

/// Does a transform of `l` move editable type: a type layer, or a group holding one at any depth?
/// Type keeps its transform, which is affine, so Distort and Perspective refuse it.
pub fn holds_type(l: &Layer) -> bool {
    matches!(l.content, LayerContent::Text(_)) || l.children().is_some_and(|children| children.iter().any(holds_type))
}

/// The locks `id` inherits from the groups around it.
pub(crate) fn group_locks(doc: &Document, id: LayerId) -> Locks {
    doc.path_of(id).and_then(|p| Some(doc.locks_at(p.split_last()?.1))).unwrap_or_default()
}

pub(crate) fn check_budget(src: Rect, m: &QuadMap, what: &str) -> Result<()> {
    match photocraft_algo::transform::warp_map_output_bounds(src, m) {
        Some(bounds) => check_area(bounds, what),
        None => Ok(()),
    }
}

/// Refuses a transformed `what` whose output box `bounds` is over the 2^30 px budget.
pub(crate) fn check_area(bounds: Rect, what: &str) -> Result<()> {
    let (w, height) = (u64::from(bounds.width()), u64::from(bounds.height()));
    let budget = 1u64 << 30;
    if w.saturating_mul(height) > budget {
        return Err(crate::allocation::error(
            "transforming pixels",
            &format!("the transformed {what} would be {w} x {height} px, more than the {budget} px limit"),
        ));
    }
    Ok(())
}

fn check_layer_budget(selection: Option<&Surface>, layer: &Layer, h: &QuadMap) -> Result<()> {
    let mut stack = vec![(layer, selection)];
    while let Some((layer, selection)) = stack.pop() {
        match &layer.content {
            LayerContent::Group(group) => stack.extend(group.children.iter().map(|child| (child, None))),
            LayerContent::Text(t) if crate::canvas_geom::keeps_own_pixels(t) => {
                if let Some(cache) = &t.cache {
                    check_budget(cache.content_bounds(), h, "layer")?;
                }
            }
            LayerContent::Text(_) | LayerContent::Shape(_) => {}
            LayerContent::Smart(sm) => {
                if let Some(cache) = &sm.cache {
                    check_budget(cache.content_bounds(), h, "smart object")?;
                }
                if let Some(mask) = &sm.filter_mask {
                    check_budget(mask.surface.content_bounds(), h, "smart filter mask")?;
                }
            }
            _ => {
                if let Some(surface) = layer.surface() {
                    check_budget(surface.content_bounds(), h, "layer")?;
                }
            }
        }
        if let Some(mask) = &layer.mask
            && mask.linked
        {
            let selected_pixels = !matches!(
                layer.content,
                LayerContent::Group(_) | LayerContent::Text(_) | LayerContent::Shape(_) | LayerContent::Smart(_) | LayerContent::Symbol(_)
            );
            let bounds = selection.filter(|_| selected_pixels).map_or_else(|| mask.surface.content_bounds(), Surface::content_bounds);
            check_budget(bounds, h, "layer mask")?;
        }
    }
    Ok(())
}

/// `group` holds the locks `l` inherits from the groups around it ([`group_locks`]).
pub(crate) fn transform_layer(doc_sel: Option<&Surface>, group: Locks, l: &mut Layer, h: &Homography, affine: Option<Affine>, interp: Interp) -> Result<()> {
    let m = QuadMap::Projective(*h);
    check_layer_budget(doc_sel, l, &m)?;
    transform_layer_map(doc_sel, group, l, &m, affine, interp, None)
}

/// [`transform_layer`] of a whole layer from a document whose canvas is `canvas` (the one a
/// Perspective Crop cuts, or a smart object's unpacked contents): its pixels keep their colour and
/// opacity up to that canvas's edges ([`warp_surface_in_canvas`]).
pub(crate) fn transform_layer_in_canvas(l: &mut Layer, h: &Homography, affine: Option<Affine>, interp: Interp, canvas: Rect) -> Result<()> {
    let m = QuadMap::Projective(*h);
    check_layer_budget(None, l, &m)?;
    transform_layer_map(None, Locks::default(), l, &m, affine, interp, Some(canvas))
}

/// local-image: [`transform_layer`] through a [`QuadMap`]: a folded (concave or self-crossing)
/// Distort / Perspective quad draws as two affine triangles. Smart objects take folded quads as
/// a warp (see [`transform`]); here they need a projective map. With `canvas`, pixels moved whole
/// through a projective map warp as [`warp_surface_in_canvas`] does.
pub(crate) fn transform_layer_map(
    doc_sel: Option<&Surface>,
    group: Locks,
    l: &mut Layer,
    m: &QuadMap,
    affine: Option<Affine>,
    interp: Interp,
    canvas: Option<Rect>,
) -> Result<()> {
    // Photoshop turns the Background into a normal layer before transforming it.
    if l.locks.position && l.name == "Background" {
        l.locks.position = false;
        l.locks.transparency = false;
        l.name = "Layer 0".into();
    }
    let locks = l.locks.union(group);
    if locks.position || locks.all {
        return Err(EngineError::Other(format!("layer \"{}\" is locked", l.name)));
    }
    // With a selection only the selected pixels move, and so only the same region of a linked
    // mask (#205). Groups, type, shapes, smart objects and symbols move whole.
    let mask_sel = doc_sel.filter(|_| !moves_whole(l));
    let warp_whole = |surf: &Surface| match (canvas, m.homography()) {
        (Some(canvas), Some(h)) => warp_surface_in_canvas(surf, surf.content_bounds(), h, interp, canvas),
        _ => warp_surface_map(surf, surf.content_bounds(), m, interp),
    };
    match &mut l.content {
        LayerContent::Group(g) => {
            for c in g.children.iter_mut() {
                transform_layer_map(None, locks, c, m, affine, interp, canvas)?;
            }
        }
        LayerContent::Text(t) => {
            let Some(a) = affine else {
                return Err(EngineError::Other("Distort and Perspective need rasterized type (Type › Rasterize Type Layer)".into()));
            };
            t.transform = a.mul(&t.transform);
            // Type in a font that isn't installed keeps its look: as in Photoshop the pixels it has
            // are transformed, instead of setting the text again in a substitute face.
            if crate::canvas_geom::keeps_own_pixels(t) {
                // Its saved record takes the change and keeps its boxes, measured with the real font.
                // One too short to hold a transform is dropped: export writes a new one.
                t.psd_raw = t.psd_raw.as_deref().and_then(|r| photocraft_text::psd::transform_tysh(r, &a)).map(std::sync::Arc::new);
                if let Some(c) = &mut t.cache {
                    *c = warp_whole(c);
                }
            }
        }
        LayerContent::Shape(sh) => {
            let Some(a) = affine else {
                return Err(EngineError::Other("Distort and Perspective need a rasterized shape (Layer › Rasterize › Shape)".into()));
            };
            crate::vector_cmds::transform_vector_shape(sh, &mut l.vector, &a)?;
        }
        LayerContent::Symbol(s) => {
            let a = affine.ok_or_else(|| EngineError::Other("Perspective needs detached or rasterized symbols".into()))?;
            crate::vector_packages::symbols::transform_cached_instance(s, a)?;
        }
        LayerContent::Smart(sm) => {
            let Some(h) = m.homography() else {
                return Err(EngineError::Other(
                    "Distort with folded corners on a smart object inside a group needs the smart object selected by itself".into(),
                ));
            };
            // Smart objects keep the transform and re-render from their source afterwards
            // (`refresh_text`), so repeated transforms don't degrade the pixels. Distort and
            // Perspective keep the full projective map, so the fourth corner survives re-renders.
            match affine {
                Some(a) => crate::smart_cmds::transform_placement(sm, &a),
                None => crate::smart_cmds::set_placement(sm, h.mul(&crate::smart_cmds::placement(sm))),
            }
            // Fallback appearance for sources that can't be re-rendered.
            if let Some(c) = &mut sm.cache {
                let src = c.content_bounds();
                *c = warp_surface(c, src, h, interp);
            }
            if let Some(m) = &mut sm.filter_mask {
                m.surface = warp_gray(&m.surface, h, interp);
            }
        }
        _ => {
            if let Some(surf) = l.surface_mut() {
                *surf = match doc_sel {
                    // Only the selected pixels move: lift them, clear them, warp and paste back.
                    Some(sel) => {
                        let (lifted, mut rest) = split_selected(surf, sel);
                        let moved = warp_surface_map(&lifted, lifted.content_bounds(), m, interp);
                        composite_over(&mut rest, &moved)?;
                        rest.prune();
                        rest
                    }
                    None => warp_whole(surf),
                };
            }
        }
    }
    if let Some(mask) = l.mask.as_mut()
        && mask.linked
    {
        mask.surface = match mask_sel {
            Some(sel) => warp_gray_selected_map(&mask.surface, sel, m, interp),
            None => warp_gray_map(&mask.surface, m, interp),
        };
    }
    if let Some(a) = affine {
        crate::vector_cmds::transform_vector_metadata(&mut l.vector, &a);
    }
    if let Some(vm) = l.vector_mask.as_mut()
        && vm.linked
        && !vm.path.is_empty()
    {
        vm.path = match (affine, m.homography()) {
            (Some(a), _) => vm.path.transform(&a),
            (None, Some(h)) => {
                projective::map_path(&vm.path, projective::Map::Projective(h.0), 0.1)
                    .map_err(|e| EngineError::Other(format!("the linked vector mask of \"{}\" can't follow this transform: {e}", l.name)))?
                    .path
            }
            (None, None) => {
                return Err(EngineError::Other(format!(
                    "Distort with folded corners can't bend the linked vector mask of \"{}\"; unlink or rasterize it first",
                    l.name
                )));
            }
        };
    }
    Ok(())
}

/// Split a layer surface by a selection: (selected pixels, everything else), both with alpha.
pub fn split_selected(surf: &Surface, sel: &Surface) -> (Surface, Surface) {
    let fmt = surf.format();
    let with_alpha = PixelFormat::new(fmt.mode, fmt.sample, true);
    let mut lifted = Surface::new(with_alpha);
    let mut rest = surf.convert(with_alpha);
    let src = surf.content_bounds();
    if src.is_empty() {
        return (lifted, rest);
    }
    let n = with_alpha.channels();
    let px = rest.read_region(src);
    let mut lp = px.clone();
    let mut rp = px;
    let w = src.width() as usize;
    for (i, (l, r)) in lp.chunks_exact_mut(n).zip(rp.chunks_exact_mut(n)).enumerate() {
        let (x, y) = (src.x0 + (i % w) as i32, src.y0 + (i / w) as i32);
        let k = sel.sample_channel(x, y, 0);
        // The selection lifts its share of a pixel's coverage, up to all of it: a selection made
        // from the layer's own alpha takes soft edges whole instead of leaving a × (1 − a) of them
        // behind. An opaque pixel splits as k and 1 − k.
        let a = l[n - 1];
        l[n - 1] = a.min(k.max(0.0));
        r[n - 1] = (a - l[n - 1]).max(0.0);
        if l[n - 1] <= 0.0 {
            l.fill(0.0);
        }
    }
    lifted.write_region(src, &lp);
    lifted.prune();
    rest.write_region(src, &rp);
    (lifted, rest)
}

pub(crate) fn refresh_text(doc: &Document, l: &mut Layer) -> Result<()> {
    match &mut l.content {
        // Its pixels and saved record were transformed with it.
        LayerContent::Text(t) if crate::canvas_geom::keeps_own_pixels(t) => {}
        LayerContent::Text(t) => crate::vector_integration::refresh_text(doc, t, &l.vector)?,
        LayerContent::Shape(sh) => crate::vector_cmds::refresh_shape(doc, sh),
        LayerContent::Smart(_) => {
            // Unavailable sources keep the warped cache.
            let _ = crate::smart_cmds::refresh_layer(doc, l);
        }
        LayerContent::Group(g) => {
            for child in &mut g.children {
                refresh_text(doc, child)?;
            }
        }
        LayerContent::Symbol(s) => {
            if let Ok(cache) = crate::vector_packages::symbols::render_instance(doc, s) {
                s.cache = Some(cache);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Normal-blend `top` over `dst` (both straight alpha, same format).
pub(crate) fn composite_over(dst: &mut Surface, top: &Surface) -> Result<()> {
    use photocraft_color::{SampleType, read_sample};
    use photocraft_geom::TileCoord;
    use photocraft_raster::Tile;
    use rayon::prelude::*;
    use std::sync::Arc;

    let fmt = dst.format();
    let n = fmt.channels();
    let a = n - 1;
    if top.default_pixel().get(a).is_none_or(|&ta| ta <= 0.0) {
        let mut top_tiles = crate::allocation::capacity(top.tile_count(), "compositing selected pixels")?;
        top_tiles.extend(top.tiles().map(|(&tc, tile)| (tc, tile.clone())));
        if top_tiles.is_empty() {
            return Ok(());
        }
        let bpp = fmt.bytes_per_pixel();
        let sb = fmt.sample.bytes();
        let alpha_off = bpp - sb;
        let dst_empty_default = dst.default_bytes().iter().all(|&b| b == 0);
        let dst_ref = &*dst;
        let mut results = crate::allocation::capacity(top_tiles.len(), "compositing selected pixels")?;
        top_tiles
            .into_par_iter()
            .map(|(tc, top_tile)| -> Result<Option<(TileCoord, Arc<Tile>)>> {
                let tb = top_tile.bytes();
                let all_opaque = match fmt.sample {
                    SampleType::U8 => tb.chunks_exact(bpp).all(|px| px.get(alpha_off) == Some(&u8::MAX)),
                    SampleType::U16 => tb.chunks_exact(bpp).all(|px| px.get(alpha_off..bpp) == Some(&[u8::MAX, u8::MAX])),
                    SampleType::F32 => tb.chunks_exact(bpp).all(|px| read_sample(px, SampleType::F32, a) == 1.0),
                };
                if all_opaque {
                    return Ok(Some((tc, top_tile)));
                }
                let all_transparent = match fmt.sample {
                    SampleType::U8 => tb.chunks_exact(bpp).all(|px| px.get(alpha_off) == Some(&0)),
                    SampleType::U16 => tb.chunks_exact(bpp).all(|px| px.get(alpha_off..bpp) == Some(&[0, 0])),
                    SampleType::F32 => tb.chunks_exact(bpp).all(|px| read_sample(px, SampleType::F32, a) <= 0.0),
                };
                if all_transparent {
                    return Ok(None);
                }
                if dst_ref.tile(tc).is_none() && dst_empty_default {
                    let clean_zero = match fmt.sample {
                        SampleType::U8 => tb.chunks_exact(bpp).all(|px| px.get(alpha_off) != Some(&0) || px.iter().all(|&b| b == 0)),
                        SampleType::U16 => tb.chunks_exact(bpp).all(|px| px.get(alpha_off..bpp) != Some(&[0, 0]) || px.iter().all(|&b| b == 0)),
                        SampleType::F32 => tb.chunks_exact(bpp).all(|px| read_sample(px, SampleType::F32, a) > 0.0 || px.iter().all(|&b| b == 0)),
                    };
                    if clean_zero {
                        return Ok(Some((tc, top_tile)));
                    }
                }
                let mut out_tile = match dst_ref.tile(tc) {
                    Some(dt) => dt.try_clone().map_err(|error| crate::allocation::error("compositing selected pixels", &error.to_string()))?,
                    None => dst_ref.try_default_tile().map_err(|error| crate::allocation::error("compositing selected pixels", &error.to_string()))?,
                };
                let mut tp = [0.0f32; 8];
                let mut dp = [0.0f32; 8];
                for (out_px, top_px) in out_tile.bytes_mut().chunks_exact_mut(bpp).zip(tb.chunks_exact(bpp)) {
                    match fmt.sample {
                        SampleType::U8 => {
                            let ta_b = top_px[alpha_off];
                            if ta_b == 0 {
                                continue;
                            }
                            if ta_b == u8::MAX {
                                out_px.copy_from_slice(top_px);
                                continue;
                            }
                        }
                        SampleType::U16 => {
                            if top_px[alpha_off..bpp] == [0, 0] {
                                continue;
                            }
                            if top_px[alpha_off..bpp] == [u8::MAX, u8::MAX] {
                                out_px.copy_from_slice(top_px);
                                continue;
                            }
                        }
                        SampleType::F32 => {
                            let ta = read_sample(top_px, SampleType::F32, a);
                            if ta <= 0.0 {
                                continue;
                            }
                            if ta == 1.0 {
                                out_px.copy_from_slice(top_px);
                                continue;
                            }
                        }
                    }
                    for c in 0..n {
                        tp[c] = read_sample(top_px, fmt.sample, c);
                        dp[c] = read_sample(out_px, fmt.sample, c);
                    }
                    let (ta, da) = (tp[a], dp[a]);
                    let oa = ta + da * (1.0 - ta);
                    if oa > 0.0 {
                        for c in 0..a {
                            dp[c] = (tp[c] * ta + dp[c] * da * (1.0 - ta)) / oa;
                        }
                    }
                    dp[a] = oa;
                    photocraft_raster::encode_pixel(&fmt, &dp[..n], out_px);
                }
                Ok(Some((tc, Arc::new(out_tile))))
            })
            .collect_into_vec(&mut results);
        let mut edits = crate::allocation::capacity(results.len(), "compositing selected pixels")?;
        for result in results {
            edits.extend(result?);
        }
        dst.put_tiles(edits);
        return Ok(());
    }
    let b = top.content_bounds();
    if b.is_empty() {
        return Ok(());
    }
    let t = crate::allocation::read_region(top, b, "compositing selected pixels")?;
    let mut d = crate::allocation::read_region(dst, b, "compositing selected pixels")?;
    for (dp, tp) in d.chunks_exact_mut(n).zip(t.chunks_exact(n)) {
        let (ta, da) = (tp[a], dp[a]);
        let oa = ta + da * (1.0 - ta);
        if oa > 0.0 {
            for c in 0..a {
                dp[c] = (tp[c] * ta + dp[c] * da * (1.0 - ta)) / oa;
            }
        }
        dp[a] = oa;
    }
    dst.try_write_region(b, &d).map_err(|error| crate::allocation::error("compositing selected pixels", &error.to_string()))?;
    Ok(())
}

fn quad_param(p: &Value) -> Option<[[f64; 2]; 4]> {
    let a = p.get("quad")?.as_array()?;
    if a.len() != 4 {
        return None;
    }
    let mut q = [[0.0; 2]; 4];
    for (i, v) in a.iter().enumerate() {
        let c = v.as_array()?;
        q[i] = [c.first()?.as_f64()?, c.get(1)?.as_f64()?];
    }
    Some(q)
}

fn transform(s: &mut Session, p: &Value) -> Result<Value> {
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let roots = p
        .get("layers")
        .map(|value| -> Result<Vec<LayerId>> {
            let values = value.as_array().filter(|v| !v.is_empty()).ok_or_else(|| bad("layers must be a non-empty array of layer ids"))?;
            let ids: Vec<_> = values.iter().map(|v| v.as_u64().map(LayerId).ok_or_else(|| bad("layers must contain layer ids"))).collect::<Result<_>>()?;
            if let Some(id) = ids.iter().find(|id| st.doc.layer(**id).is_none()) {
                return Err(EngineError::NoLayer(*id));
            }
            Ok(crate::layer_multi_cmds::move_targets(&st.doc, &ids))
        })
        .transpose()?;
    let id = roots.as_ref().and_then(|ids| ids.first().copied()).or_else(|| p.get("layer").and_then(Value::as_u64).map(LayerId)).or(st.active_layer);
    let lone = lone_target(&st.doc, id, p)?;
    // Given neither `layer` nor `layers`, the box moves the selected layers (upstream #6501).
    let roots = match roots {
        None if lone.is_none() && p.get("layer").is_none() => Some(selection_targets(st)).filter(|ids| ids.as_slice() != st.active_layer.as_slice()),
        roots => roots,
    };
    let id = roots.as_ref().and_then(|ids| ids.first().copied()).or(id);
    let id = match (id, lone.is_some() && crate::channel_cmds::is_channel_target(p)) {
        (_, true) => None,
        (Some(id), false) => Some(id),
        (None, false) => return Err(EngineError::Other("no active layer".into())),
    };
    let rect = match p.get("rect").and_then(Value::as_array) {
        Some(r) if r.len() == 4 => {
            let v: Vec<f64> = r.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect();
            [v[0], v[1], v[2], v[3]]
        }
        _ => {
            let b = match (lone, roots.as_deref(), id) {
                (Some(surf), _, _) => target_bounds(&st.doc, surf),
                (None, Some(ids), _) => ids.iter().try_fold(Rect::EMPTY, |bounds, id| {
                    let layer = st.doc.layer(*id).ok_or(EngineError::NoLayer(*id))?;
                    Ok::<_, EngineError>(bounds.union(&transform_bounds(&st.doc, layer)))
                })?,
                (None, None, Some(id)) => transform_bounds(&st.doc, st.doc.layer(id).ok_or(EngineError::NoLayer(id))?),
                (None, None, None) => Rect::EMPTY,
            };
            if b.is_empty() {
                return Err(EngineError::Other("nothing to transform".into()));
            }
            [b.x0 as f64, b.y0 as f64, b.x1 as f64, b.y1 as f64]
        }
    };
    // local-image: a concave or folded quad (a Distort corner dragged past its neighbours) draws
    // as two affine triangles instead of turning inside out through the horizon.
    if let Some(q) = quad_param(p)
        && let Some(folded) = QuadMap::new(rect, q).filter(QuadMap::is_folded)
    {
        if roots.as_ref().is_some_and(|ids| ids.len() > 1) {
            return Err(bad("folded transforms need one layer or group"));
        }
        return transform_folded(s, p, id, rect, folded);
    }
    let h = if let Some(q) = quad_param(p) {
        Homography::rect_to_quad(rect, q).ok_or_else(|| bad("degenerate quad"))?
    } else if let Some(m) = p.get("matrix").and_then(Value::as_array) {
        let v: Vec<f64> = m.iter().filter_map(Value::as_f64).collect();
        if v.len() != 6 {
            return Err(bad("matrix must be [a, b, c, d, e, f]"));
        }
        // Affine [a b c d e f] maps (x, y) → (a·x + c·y + e, b·x + d·y + f).
        Homography([v[0], v[2], v[4], v[1], v[3], v[5], 0.0, 0.0, 1.0])
    } else {
        return Err(bad("pass `quad` (where the rect's corners go) or `matrix`"));
    };
    if h.inverse().is_none() {
        return Err(bad("the transform collapses the layer"));
    }
    let m = h.0;
    let affine =
        (m[6].abs() < 1e-12 && m[7].abs() < 1e-12).then(|| Affine { m: [m[0] / m[8], m[3] / m[8], m[1] / m[8], m[4] / m[8], m[2] / m[8], m[5] / m[8]] });
    let interp = Interp::parse(p.get("interpolation").and_then(Value::as_str).unwrap_or("bicubic")).map_err(bad)?;
    let lone = lone.is_some();
    let map = QuadMap::Projective(h);
    let moved = s.edit("Free Transform", |doc, _| {
        let sel = doc.selection.clone();
        if let Some(sel) = &sel {
            check_budget(sel.content_bounds(), &map, "selection")?;
        }
        if lone {
            // A targeted unlinked mask, alpha channel or Quick Mask transforms by itself.
            let (surf, _) = crate::channel_cmds::target_surface(doc, id, p)?;
            check_budget(sel.as_ref().map_or_else(|| surf.content_bounds(), Surface::content_bounds), &map, "mask or channel")?;
            *surf = match &sel {
                Some(sel) => warp_gray_selected(surf, sel, &h, interp),
                None => warp_gray(surf, &h, interp),
            };
            if let Some(sel) = &doc.selection {
                doc.selection = Some(warp_gray(sel, &h, Interp::Bilinear)).filter(|s| !s.content_bounds().is_empty());
            }
            return Ok(Vec::new());
        }
        let ids = match &roots {
            Some(ids) => ids.clone(),
            None => vec![id.ok_or_else(|| EngineError::Other("no active layer".into()))?],
        };
        for id in &ids {
            let is_group = doc.layer(*id).is_some_and(Layer::is_group);
            let group = group_locks(doc, *id);
            let l = doc.layer_mut(*id).ok_or(EngineError::NoLayer(*id))?;
            transform_layer(if is_group { None } else { sel.as_ref() }, group, l, &h, affine, interp)?;
        }
        // Type layers re-render from their new transform.
        let snapshot = doc.clone();
        for &id in &ids {
            if let Some(l) = doc.layer_mut(id) {
                refresh_text(&snapshot, l)?;
            }
        }
        // The selection outline moves with the pixels.
        if let Some(sel) = &doc.selection {
            doc.selection = Some(warp_gray(sel, &h, Interp::Bilinear)).filter(|s| !s.content_bounds().is_empty());
        }
        Ok(ids.iter().map(|id| id.0).collect::<Vec<u64>>())
    })?;
    Ok(json!({"rect": rect, "layers": moved}))
}

/// Free Transform with a folded quad ([`QuadMap::Folded`]): pixel layers, groups, masks,
/// channels and the selection warp through the two triangles; a smart object takes it as a
/// custom warp (a fine mesh fitted to the two-triangle map, which keeps it re-renderable).
fn transform_folded(s: &mut Session, p: &Value, id: Option<LayerId>, rect: [f64; 4], m: QuadMap) -> Result<Value> {
    let interp = Interp::parse(p.get("interpolation").and_then(Value::as_str).unwrap_or("bicubic")).map_err(bad)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    if let Some(LayerContent::Smart(sm)) = id.and_then(|id| st.doc.layer(id)).map(|l| &l.content) {
        if sm.warp.is_some() {
            return Err(EngineError::Other("Distort with folded corners can't be combined with the smart object's warp".into()));
        }
        const N: usize = 16;
        let knots: Vec<f64> = (0..=N).map(|i| i as f64 / N as f64).collect();
        let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
        let mesh = photocraft_geom::warp::BezierMesh::fit(
            &|u, v| {
                let (x, y) = m.apply(rect[0] + u * w, rect[1] + v * h);
                [x, y]
            },
            knots.clone(),
            knots,
        );
        let warp = photocraft_geom::warp::Warp::custom(mesh, rect);
        let layer = id.map(|l| l.0);
        return s.execute(
            "edit.transform.warp",
            json!({"layer": layer, "rect": rect, "warp": warp, "interpolation": p.get("interpolation").cloned().unwrap_or(json!("bicubic"))}),
        );
    }
    let lone = lone_target(&st.doc, id, p)?.is_some();
    s.edit("Free Transform", |doc, _| {
        let sel = doc.selection.clone();
        if let Some(sel) = &sel {
            check_budget(sel.content_bounds(), &m, "selection")?;
        }
        if lone {
            let (surf, _) = crate::channel_cmds::target_surface(doc, id, p)?;
            check_budget(sel.as_ref().map_or_else(|| surf.content_bounds(), Surface::content_bounds), &m, "mask or channel")?;
            *surf = match &sel {
                Some(sel) => warp_gray_selected_map(surf, sel, &m, interp),
                None => warp_gray_map(surf, &m, interp),
            };
        } else {
            let id = id.ok_or_else(|| EngineError::Other("no active layer".into()))?;
            let is_group = doc.layer(id).is_some_and(Layer::is_group);
            let group = group_locks(doc, id);
            let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
            let sel = if is_group { None } else { sel.as_ref() };
            check_layer_budget(sel, l, &m)?;
            transform_layer_map(sel, group, l, &m, None, interp, None)?;
        }
        if let Some(sel) = &doc.selection {
            doc.selection = Some(warp_gray_map(sel, &m, Interp::Bilinear)).filter(|s| !s.content_bounds().is_empty());
        }
        Ok(())
    })?;
    Ok(json!({"rect": rect, "folded": true}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: "edit.transform",
        label: "Free Transform",
        menu: &[],
        shortcut: None,
        params: r##"{"layer":id?,"layers":[id]? (transform these layers together, with linked layers; default with neither = the selected layers but the Background),"rect":[x0,y0,x1,y1]? (source frame; default = the layers' content ∩ selection),"quad":[[x,y]×4]? (where the frame's corners go, clockwise from top-left; a concave or folded quad draws as two triangles),"matrix":[a,b,c,d,e,f]? (affine alternative),"interpolation":"bicubic|bilinear|nearest"="bicubic","target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target (an unlinked mask, an alpha channel or the Quick Mask transforms alone; a linked mask moves with its layer)}"##,
        enabled: has_layer,
        journal: true,
        run: transform,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1 x 8 px column on a 256 x 256 canvas.
    fn column_session() -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 256, "height": 256})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            let l = doc.layer_mut(active.unwrap()).unwrap();
            l.surface_mut().unwrap().fill_rect(Rect::new(100, 100, 101, 108), &[0.0, 1.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s
    }

    fn opaque_green(s: &Session, x: i32, y: i32) -> bool {
        let st = s.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        (surf.sample_channel(x, y, 1) - 1.0).abs() < 1e-3 && (surf.sample_channel(x, y, 3) - 1.0).abs() < 1e-3
    }

    /// The "pixel stretch": scales far past 1000% are taken, and the stretched column stays
    /// solid along its whole length.
    #[test]
    fn a_one_pixel_column_stretches_5000_percent() {
        let mut s = column_session();
        s.execute("edit.transform", json!({"quad": [[100, 100], [150, 100], [150, 108], [100, 108]]})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(100, 100, 150, 108));
        for x in [100, 101, 125, 149] {
            for y in 100..108 {
                assert!(opaque_green(&s, x, y), "({x}, {y})");
            }
        }
    }

    /// The technique as done in Photoshop: select a 1 px column of an image and stretch it across.
    #[test]
    fn a_selected_column_stretches_solid_over_the_image() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 256, "height": 256})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            surf.fill_rect(Rect::new(0, 0, 256, 256), &[1.0, 0.0, 0.0, 1.0]);
            surf.fill_rect(Rect::new(10, 0, 11, 256), &[0.0, 1.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("select.rect", json!({"x": 10, "y": 0, "width": 1, "height": 256})).unwrap();
        s.execute("edit.transform", json!({"quad": [[10, 0], [250, 0], [250, 256], [10, 256]]})).unwrap();
        for x in [10, 11, 100, 200, 249] {
            assert!(opaque_green(&s, x, 128), "x = {x}");
        }
        let st = s.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        assert!(surf.sample_channel(250, 128, 0) > 0.999 && surf.sample_channel(9, 128, 0) > 0.999, "the image either side is untouched");
    }

    /// Free Transform keeps pixels moved off the canvas, as Photoshop does: an 8 x 8 layer moved
    /// three canvas widths right and back comes back whole.
    #[test]
    fn a_layer_moved_far_off_the_canvas_and_back_keeps_its_pixels() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            for y in 0..8 {
                for x in 0..8 {
                    surf.fill_rect(Rect::new(20 + x, 20 + y, 21 + x, 21 + y), &[x as f32 / 8.0, y as f32 / 8.0, 0.5, 1.0]);
                }
            }
            Ok(())
        })
        .unwrap();
        let pixels = |s: &Session| {
            let st = s.active().unwrap();
            let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
            (0..8 * 8 * 4).map(|i| surf.sample_channel(20 + i / 4 % 8, 20 + i / 32, (i % 4) as usize)).collect::<Vec<_>>()
        };
        let before = pixels(&s);
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 192, 0]})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(212, 20, 220, 28));
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, -192, 0]})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(20, 20, 28, 28));
        assert_eq!(pixels(&s), before);
    }

    fn session() -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 100, "height": 100})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            let l = doc.layer_mut(active.unwrap()).unwrap();
            l.surface_mut().unwrap().fill_rect(Rect::new(10, 10, 30, 20), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s
    }

    fn active_bounds(s: &Session) -> Rect {
        let st = s.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds()
    }

    #[test]
    fn transform_multiple_layers_is_atomic_and_one_undo_step() {
        let mut s = session();
        let a = s.active().unwrap().active_layer.unwrap();
        s.execute("layer.duplicate", json!({})).unwrap();
        let b = s.active().unwrap().active_layer.unwrap();
        let before = s.active().unwrap().doc.clone();
        let steps = s.active().unwrap().history.past_len();
        let p = json!({"layers": [a.0, b.0], "matrix": [1, 0, 0, 1, 20, 10], "interpolation": "nearest"});
        s.execute("edit.transform", p.clone()).unwrap();
        assert_eq!(s.active().unwrap().history.past_len(), steps + 1);
        for id in [a, b] {
            assert_eq!(s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().content_bounds(), Rect::new(30, 20, 50, 30));
        }
        s.undo();
        assert_eq!(*s.active().unwrap().doc, *before);
        s.edit("lock", |d, _| {
            d.layer_mut(b).unwrap().locks.position = true;
            Ok(())
        })
        .unwrap();
        let locked = s.active().unwrap().doc.clone();
        assert!(s.execute("edit.transform", p).is_err());
        assert_eq!(*s.active().unwrap().doc, *locked, "failure rolls back every layer");
    }

    #[test]
    fn concave_distort_draws_two_triangles_and_undoes() {
        let mut s = session();
        // The 20×10 red box with its bottom-right corner dragged inside: a concave quad.
        let quad = json!([[10, 10], [30, 10], [18, 14], [10, 20]]);
        let r = s.execute("edit.transform", json!({"quad": quad})).unwrap();
        assert_eq!(r["folded"], json!(true));
        let b = active_bounds(&s);
        // Only the anti-aliased edge (a sharp corner's filter reach) leaves the quad's box.
        assert!(b.x0 >= 7 && b.y0 >= 7 && b.x1 <= 33 && b.y1 <= 23, "nothing far outside the quad: {b:?}");
        let st = s.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        assert!(surf.pixel(13, 12)[3] > 0.9, "inside the quad");
        assert!(surf.pixel(26, 18)[3] < 0.1, "outside the dent");
        assert!(s.undo());
        assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20));
        // A bow-tie still draws.
        s.execute("edit.transform", json!({"quad": [[10, 10], [30, 20], [30, 10], [10, 20]]})).unwrap();
        assert!(!active_bounds(&s).is_empty());
    }

    #[test]
    fn a_folded_distort_past_the_pixel_budget_is_refused() {
        // A concave quad two million pixels across, for the layer and for an unlinked mask alone.
        let quad = json!([[10, 10], [2_000_000, 10], [18, 14], [10, 2_000_000]]);
        let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
        for target in [json!("pixels"), json!("mask")] {
            let before = s.active().unwrap().doc.clone();
            let error = s.execute("edit.transform", json!({"rect": [10, 10, 30, 20], "quad": quad, "target": target})).unwrap_err().to_string();
            assert!(error.contains("not enough memory for transforming pixels"), "{target}: {error}");
            assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc), "{target}: the document is unchanged");
        }
    }

    #[test]
    fn folded_distort_on_a_smart_object_becomes_a_warp() {
        let mut s = session();
        s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        s.execute("edit.transform", json!({"quad": [[10, 10], [30, 10], [18, 14], [10, 20]]})).unwrap();
        let st = s.active().unwrap();
        let LayerContent::Smart(sm) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("smart object expected") };
        assert!(sm.warp.is_some(), "kept as a re-renderable warp");
        let c = sm.cache.as_ref().unwrap();
        assert!(c.pixel(13, 12)[3] > 0.8 && c.pixel(26, 18)[3] < 0.2, "{:?} {:?}", c.pixel(13, 12), c.pixel(26, 18));
    }

    #[test]
    fn ds2_transform_layers_uses_union_and_rejects_empty_requests() {
        let mut s = session();
        let a = s.active().unwrap().active_layer.unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        let b = s.active().unwrap().active_layer.unwrap();
        s.edit("paint second", |doc, _| {
            doc.layer_mut(b).unwrap().surface_mut().unwrap().fill_rect(Rect::new(50, 10, 70, 20), &[0.0, 1.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        let before = s.active().unwrap().doc.clone();
        for value in [json!([]), json!("bad"), json!([a.0, "bad"])] {
            assert!(s.execute("edit.transform", json!({"layers":value,"matrix":[1,0,0,1,5,0]})).is_err());
            assert_eq!(*s.active().unwrap().doc, *before);
        }
        let result = s.execute("edit.transform", json!({"layers":[a.0,b.0],"quad":[[10,10],[130,10],[130,20],[10,20]],"interpolation":"nearest"})).unwrap();
        assert_eq!(result["rect"], json!([10.0, 10.0, 70.0, 20.0]));
        assert_eq!(s.active().unwrap().doc.layer(a).unwrap().surface().unwrap().content_bounds(), Rect::new(10, 10, 50, 20));
        assert_eq!(s.active().unwrap().doc.layer(b).unwrap().surface().unwrap().content_bounds(), Rect::new(90, 10, 130, 20));
    }

    #[test]
    fn unknown_interpolation_name_is_refused() {
        let mut s = session();
        let before = s.active().unwrap().doc.clone();
        for name in ["lanczos", "bicubicSharper"] {
            let result = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 5, 0], "interpolation": name}));
            assert!(result.is_err(), "{name}: {result:?}");
            assert_eq!(*s.active().unwrap().doc, *before);
        }
    }

    #[test]
    fn ds2_single_layer_array_accepts_folded_quad_and_targets_named_layer() {
        let mut s = session();
        let a = s.active().unwrap().active_layer.unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        let other = s.active().unwrap().active_layer.unwrap();
        let result = s.execute("edit.transform", json!({"layers":[a.0],"quad":[[10,10],[30,10],[10,20],[30,20]]}));
        assert!(result.is_ok(), "{result:?}");
        assert!(s.active().unwrap().doc.layer(other).unwrap().surface().unwrap().content_bounds().is_empty());
    }

    /// The red block of [`session`] and a type layer beside it, both selected, the type active.
    fn block_and_type_selected() -> (Session, LayerId, LayerId) {
        let mut s = session();
        let block = s.active().unwrap().active_layer.unwrap();
        let text = LayerId(s.execute("type.create", json!({"x": 50, "y": 70, "text": "Hi", "size": 20})).unwrap()["layer"].as_u64().unwrap());
        s.execute("layer.select", json!({"layer": block.0})).unwrap();
        s.execute("layer.select", json!({"layer": text.0, "mode": "add"})).unwrap();
        (s, block, text)
    }

    fn layer_bounds(s: &Session, id: LayerId) -> Rect {
        s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().content_bounds()
    }

    fn text_matrix(s: &Session, id: LayerId) -> [f64; 6] {
        let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("not a type layer") };
        t.transform.m
    }

    /// Upstream #6501: with several layers selected, Free Transform moved only the active one.
    #[test]
    fn free_transform_moves_every_selected_layer_in_one_step() {
        let (mut s, block, text) = block_and_type_selected();
        let m0 = text_matrix(&s, text);
        let steps = s.active().unwrap().history.past_len();
        let r = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 30, 40], "interpolation": "nearest"})).unwrap();
        assert_eq!(r["layers"], json!([block.0, text.0]));
        assert_eq!(layer_bounds(&s, block), Rect::new(40, 50, 60, 60));
        assert_eq!(text_matrix(&s, text)[4..], [m0[4] + 30.0, m0[5] + 40.0], "the type keeps its transform");
        assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "one history step");
        s.undo();
        assert_eq!((layer_bounds(&s, block), text_matrix(&s, text)), (Rect::new(10, 10, 30, 20), m0), "one Undo takes both back");
    }

    #[test]
    fn the_background_stays_out_of_a_selection_of_several() {
        let (mut s, block, text) = block_and_type_selected();
        let bg = s.active().unwrap().doc.layers[0].id;
        let before = s.active().unwrap().doc.layer(bg).unwrap().clone();
        s.execute("layer.select", json!({"layer": bg.0, "mode": "add"})).unwrap();
        let r = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 3, 0], "interpolation": "nearest"})).unwrap();
        assert_eq!(r["layers"], json!([block.0, text.0]));
        assert_eq!(*s.active().unwrap().doc.layer(bg).unwrap(), before, "still the Background, unmoved");
    }

    #[test]
    fn a_selection_limits_the_pixels_of_every_selected_layer() {
        let (mut s, block, text) = block_and_type_selected();
        let m0 = text_matrix(&s, text);
        // The left half of the block: only those pixels move; the type moves whole.
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 20, "height": 100})).unwrap();
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50], "interpolation": "nearest"})).unwrap();
        let st = s.active().unwrap();
        let surf = st.doc.layer(block).unwrap().surface().unwrap();
        assert_eq!(surf.pixel(15, 15)[3], 0.0, "the selected part left");
        assert_eq!(surf.pixel(25, 15)[3], 1.0, "the rest stayed");
        assert_eq!(surf.pixel(15, 65)[3], 1.0, "and landed below");
        assert_eq!(text_matrix(&s, text)[5], m0[5] + 50.0);
    }

    /// Transform Again frames the selected layers together, so an empty active layer among them
    /// no longer refuses with "nothing to transform".
    #[test]
    fn transform_again_repeats_on_the_selected_layers() {
        let mut s = session();
        let block = s.active().unwrap().active_layer.unwrap();
        s.execute("edit.transform", json!({"rect": [10, 10, 30, 20], "quad": [[20, 10], [40, 10], [40, 20], [20, 20]], "interpolation": "nearest"})).unwrap();
        let empty = LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
        s.execute("layer.select", json!({"layer": block.0})).unwrap();
        s.execute("layer.select", json!({"layer": empty.0, "mode": "add"})).unwrap();
        s.execute("edit.transform.again", json!({})).unwrap();
        assert_eq!(layer_bounds(&s, block), Rect::new(30, 10, 50, 20));
    }

    #[test]
    fn scale_via_quad_and_undo() {
        let mut s = session();
        s.execute("edit.transform", json!({"quad": [[10, 10], [50, 10], [50, 30], [10, 30]]})).unwrap();
        let b = active_bounds(&s);
        assert!(b.width().abs_diff(40) <= 2 && b.height().abs_diff(20) <= 2, "{b:?}");
        s.undo();
        assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20));
    }

    #[test]
    fn affine_matrix_and_perspective() {
        let mut s = session();
        // Translate by (40, 50).
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50]})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
        // Perspective: top edge narrower than the bottom.
        s.execute("edit.transform", json!({"quad": [[55, 60], [65, 60], [75, 70], [45, 70]]})).unwrap();
        let b = active_bounds(&s);
        assert!(b.x0 <= 46 && b.x1 >= 74, "{b:?}");
        assert!(s.execute("edit.transform", json!({"quad": [[0, 0], [0, 0], [0, 0], [0, 0]]})).is_err());
    }

    #[test]
    fn a_linked_vector_mask_follows_a_perspective_transform() {
        let mut s = session();
        s.edit("mask", |doc, active| {
            let path = photocraft_vector::shapes::rect(10.0, 10.0, 20.0, 10.0);
            doc.layer_mut(active.unwrap()).unwrap().vector_mask = Some(photocraft_doc::VectorMask::new(path));
            Ok(())
        })
        .unwrap();
        // The mask frames the pixels exactly, so its corners go where the quad's do.
        let quad = [[12.0, 40.0], [52.0, 44.0], [46.0, 70.0], [10.0, 66.0]];
        s.execute("edit.transform", json!({ "quad": quad })).unwrap();
        let st = s.active().unwrap();
        let mask = st.doc.layer(st.active_layer.unwrap()).unwrap().vector_mask.as_ref().unwrap();
        let anchors: Vec<_> = mask.path.subpaths[0].knots.iter().map(|k| k.anchor).collect();
        for [x, y] in quad {
            assert!(anchors.iter().any(|a| (a.x - x).abs() < 1e-6 && (a.y - y).abs() < 1e-6), "no corner at ({x}, {y}): {anchors:?}");
        }
    }

    #[test]
    fn background_becomes_layer_0() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 40, "height": 40})).unwrap();
        s.execute("edit.transform", json!({"quad": [[0, 0], [20, 0], [20, 20], [0, 20]]})).unwrap();
        let st = s.active().unwrap();
        let l = &st.doc.layers[0];
        assert_eq!(l.name, "Layer 0");
        assert!(l.surface().unwrap().format().alpha);
        assert_eq!(l.surface().unwrap().pixel(30, 30)[3], 0.0, "revealed area is transparent");
    }

    #[test]
    fn with_selection_only_selected_pixels_move() {
        let mut s = session();
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50]})).unwrap();
        let st = s.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        assert_eq!(surf.pixel(15, 15)[3], 0.0, "lifted area is cleared");
        assert_eq!(surf.pixel(25, 15)[3], 1.0, "unselected part stays");
        assert_eq!(surf.pixel(15, 65)[3], 1.0, "moved pixels land");
        let sel = st.doc.selection.as_ref().unwrap().content_bounds();
        assert_eq!((sel.y0, sel.y1), (60, 70), "selection moves too");
    }

    /// A selection made from the layer's own soft edge (its transparency, or the moved pixels after
    /// a move) lifts each edge pixel whole and leaves no ghost; an opaque pixel half selected still
    /// splits half and half.
    #[test]
    fn soft_edges_selected_by_their_alpha_move_whole() {
        let mut s = session();
        s.edit("soft edge", |doc, active| {
            let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            for (x, a) in [(30, 0.75), (31, 0.5), (32, 0.25)] {
                surf.fill_rect(Rect::new(x, 10, x + 1, 20), &[1.0, 0.0, 0.0, a]);
            }
            let mut sel = Surface::new(PixelFormat::GRAY8);
            for (x, a) in [(30, 0.75), (31, 0.5), (32, 0.25)] {
                sel.fill_rect(Rect::new(x, 10, x + 1, 20), &[a]);
            }
            sel.fill_rect(Rect::new(10, 10, 20, 20), &[0.5]);
            doc.selection = Some(sel);
            Ok(())
        })
        .unwrap();
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50], "interpolation": "nearest"})).unwrap();
        for (x, a) in [(30, 0.75), (31, 0.5), (32, 0.25)] {
            assert_eq!(alpha_at(&s, x, 15), 0.0, "x {x}: nothing left where it was");
            assert!((alpha_at(&s, x, 65) - a).abs() < 0.01, "x {x}: alpha {} where {a} moved", alpha_at(&s, x, 65));
        }
        assert!((alpha_at(&s, 15, 15) - 0.5).abs() < 0.01, "half the opaque pixel stays");
        assert!((alpha_at(&s, 15, 65) - 0.5).abs() < 0.01, "half the opaque pixel moves");
    }

    #[test]
    fn type_layers_transform_as_vectors() {
        let mut s = session();
        let r = s.execute("type.create", json!({"x": 10, "y": 50, "text": "Hi", "size": 20})).unwrap();
        let id = r["layer"].as_u64().unwrap();
        let w0 = active_bounds(&s).width();
        s.execute("edit.transform", json!({"layer": id, "matrix": [2, 0, 0, 2, -10, -50]})).unwrap();
        let w1 = active_bounds(&s).width();
        assert!(w1 as f32 > w0 as f32 * 1.8, "{w0} → {w1}");
        let st = s.active().unwrap();
        let LayerContent::Text(t) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!() };
        assert!((t.transform.m[0] - 2.0).abs() < 1e-9);
        // Perspective on type is refused, like Photoshop.
        assert!(s.execute("edit.transform", json!({"layer": id, "quad": [[0, 0], [10, 0], [12, 10], [-2, 10]]})).is_err());
    }

    /// [`session`] plus a type layer at (10, 50) in a font that isn't installed, showing `pixels`
    /// as a PSD brings them, set in the real font: a block the fallback face would never draw.
    fn missing_font_type(pixels: Rect) -> (Session, LayerId) {
        let mut s = session();
        let r = s.execute("type.create", json!({"x": 10, "y": 50, "text": "Hi", "size": 20, "font": "No Such Font"})).unwrap();
        let id = LayerId(r["layer"].as_u64().unwrap());
        s.edit("psd pixels", |doc, _| {
            let LayerContent::Text(t) = &mut doc.layer_mut(id).unwrap().content else { panic!("not a type layer") };
            let mut c = Surface::new(t.cache.as_ref().unwrap().format());
            c.fill_rect(pixels, &[1.0, 0.0, 0.0, 1.0]);
            t.cache = Some(c);
            Ok(())
        })
        .unwrap();
        (s, id)
    }

    /// The pixels a type layer in a missing font shows are what moves, not the text set again in a
    /// substitute font. It stays a type layer.
    #[test]
    fn a_type_layer_with_a_missing_font_transforms_its_pixels() {
        let (mut s, id) = missing_font_type(Rect::new(20, 30, 40, 40));
        s.execute("edit.transform", json!({"layer": id.0, "matrix": [1, 0, 0, 1, 25, 5]})).unwrap();
        let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("still a type layer") };
        assert!((t.transform.m[4] - 35.0).abs() < 1e-9 && (t.transform.m[5] - 55.0).abs() < 1e-9, "{:?}", t.transform);
        let c = t.cache.as_ref().unwrap();
        assert_eq!(c.content_bounds(), Rect::new(45, 35, 65, 45));
        assert!(c.pixel(55, 40)[0] > 0.99);
        let saved = photocraft_text::psd::parse_tysh(t.psd_raw.as_ref().unwrap()).unwrap().transform;
        assert!((saved.m[4] - 35.0).abs() < 1e-9 && (saved.m[5] - 55.0).abs() < 1e-9, "the saved TySh follows: {saved:?}");
    }

    /// Shrunk with the canvas it filled (Convert to Layers of a scaled smart object), a missing-font
    /// type layer keeps its edge pixels opaque, as a pixel layer there does.
    #[test]
    fn a_missing_font_type_layer_shrunk_with_its_canvas_keeps_its_edge_opaque() {
        let canvas = Rect::new(0, 0, 40, 40);
        let (s, id) = missing_font_type(canvas);
        let mut l = s.active().unwrap().doc.layer(id).unwrap().clone();
        let half = Homography([0.5, 0., 0., 0., 0.5, 0., 0., 0., 1.]);
        transform_layer_in_canvas(&mut l, &half, Some(Affine { m: [0.5, 0., 0., 0.5, 0., 0.] }), Interp::Bicubic, canvas).unwrap();
        let LayerContent::Text(t) = &l.content else { panic!("still a type layer") };
        let c = t.cache.as_ref().unwrap();
        assert_eq!(c.content_bounds(), Rect::new(0, 0, 20, 20));
        for (x, y) in [(0, 0), (19, 0), (0, 19), (19, 19), (10, 0), (0, 10)] {
            assert!(c.pixel(x, y)[3] > 0.999, "{x},{y}: {:?}", c.pixel(x, y));
        }
    }

    /// The saved type record of a missing-font layer keeps what the file wrote (its layout and ink
    /// boxes, measured with the real font); only its transform follows.
    #[test]
    fn a_missing_font_type_record_keeps_its_descriptors_through_a_transform() {
        let (mut s, id) = missing_font_type(Rect::new(20, 30, 40, 40));
        s.edit("psd record", |doc, _| {
            let dpi = doc.resolution_dpi;
            let LayerContent::Text(t) = &mut doc.layer_mut(id).unwrap().content else { panic!("not a type layer") };
            t.psd_raw = Some(std::sync::Arc::new(photocraft_text::psd::build_tysh(t, dpi, Some([-3.0, -61.0, 517.0, 19.0]))));
            Ok(())
        })
        .unwrap();
        let before = {
            let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("not a type layer") };
            photocraft_text::psd::parse_tysh(t.psd_raw.as_ref().unwrap()).unwrap()
        };
        s.execute("edit.transform", json!({"layer": id.0, "matrix": [1, 0, 0, 1, 25, 5]})).unwrap();
        let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("still a type layer") };
        let after = photocraft_text::psd::parse_tysh(t.psd_raw.as_ref().unwrap()).unwrap();
        assert_eq!(after.transform.m, t.transform.m, "the transform follows");
        assert!(after.text == before.text && after.warp == before.warp && after.bounds == before.bounds, "the descriptors are the file's");
    }

    #[test]
    fn a_missing_font_type_layer_past_the_pixel_budget_is_refused_and_changes_nothing() {
        let (mut s, id) = missing_font_type(Rect::new(20, 30, 40, 40));
        let before = s.active().unwrap().doc.clone();
        let p = json!({"layer": id.0, "matrix": [1e5, 0, 0, 1e5, -2e6, -3e6]});
        let error = s.execute("edit.transform", p).unwrap_err().to_string();
        assert!(error.contains("not enough memory for transforming pixels"), "{error}");
        assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc), "the document is unchanged");
    }

    #[test]
    fn shapes_move_and_transform_as_vectors() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 200, "height": 200})).unwrap();
        s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 40, 20], "fill": "#ff0000"})).unwrap();
        s.execute("layer.translate", json!({"dx": 30, "dy": 5})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(40, 15, 80, 35));
        s.execute("edit.transform", json!({"matrix": [2, 0, 0, 2, -40, -15]})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(40, 15, 120, 55));
        assert!(s.execute("edit.transform", json!({"quad": [[40, 15], [120, 15], [130, 55], [30, 55]]})).is_err());
    }

    #[test]
    fn type_moves_with_the_move_command() {
        let mut s = session();
        s.execute("type.create", json!({"x": 10, "y": 50, "text": "Hi", "size": 20})).unwrap();
        let b0 = active_bounds(&s);
        s.execute("layer.translate", json!({"dx": 20, "dy": 10})).unwrap();
        let b1 = active_bounds(&s);
        assert_eq!((b1.x0 - b0.x0, b1.y0 - b0.y0), (20, 10));
    }

    // Layer masks and targets (#205)

    /// `session()` plus a reveal-all mask with `hide` painted black (linked unless `linked` is false).
    fn masked(hide: &[Rect], linked: bool) -> Session {
        let mut s = session();
        s.execute("layer.layerMask.revealAll", json!({})).unwrap();
        s.edit("mask", |doc, active| {
            let m = doc.layer_mut(active.unwrap()).unwrap().mask.as_mut().unwrap();
            for r in hide {
                m.surface.fill_rect(*r, &[0.0]);
            }
            m.linked = linked;
            Ok(())
        })
        .unwrap();
        s
    }

    fn mask_at(s: &Session, x: i32, y: i32) -> f32 {
        let st = s.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().mask.as_ref().unwrap().surface.sample_channel(x, y, 0)
    }

    fn alpha_at(s: &Session, x: i32, y: i32) -> f32 {
        let st = s.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().pixel(x, y)[3]
    }

    #[test]
    fn linked_raster_mask_moves_with_the_pixels() {
        let mut s = masked(&[Rect::new(10, 10, 20, 20)], true);
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50]})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
        assert!(mask_at(&s, 55, 65) < 0.01, "the hidden half moved with the pixels");
        assert!(mask_at(&s, 65, 65) > 0.99);
        assert!(mask_at(&s, 15, 15) > 0.99, "nothing hidden left behind");
    }

    #[test]
    fn linked_mask_with_a_selection_moves_only_the_selected_region() {
        // The selection covers the left half of the red rect; the mask hides its left quarter
        // (selected) and its right quarter (not selected).
        let mut s = masked(&[Rect::new(10, 10, 15, 20), Rect::new(25, 10, 30, 20)], true);
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50]})).unwrap();
        // Moved pixels and their mask line up.
        assert_eq!(alpha_at(&s, 12, 65), 1.0);
        assert!(mask_at(&s, 12, 65) < 0.01, "selected hidden quarter moved");
        assert!(mask_at(&s, 17, 65) > 0.99, "selected visible quarter moved");
        // The vacated area reads as revealed (default), with transparent pixels.
        assert_eq!(alpha_at(&s, 12, 15), 0.0);
        assert!(mask_at(&s, 12, 15) > 0.99);
        // The unselected part of the mask stays, aligned with the unselected pixels.
        assert_eq!(alpha_at(&s, 27, 15), 1.0);
        assert!(mask_at(&s, 27, 15) < 0.01, "unselected mask stays put");
        assert!(mask_at(&s, 27, 65) > 0.99, "and isn't copied along");
        // Every pixel's mask value is where it was relative to the pixel.
        for (x, y) in [(11, 61), (14, 69), (15, 61), (19, 69)] {
            let want = if x < 15 { 0.0 } else { 1.0 };
            assert!((mask_at(&s, x, y) - want).abs() < 0.01, "({x},{y})");
        }
    }

    #[test]
    fn unlinked_mask_stays_put() {
        let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50]})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
        assert!(mask_at(&s, 15, 15) < 0.01);
        assert!(mask_at(&s, 55, 65) > 0.99);
        // With a selection too.
        let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50]})).unwrap();
        assert!(mask_at(&s, 15, 15) < 0.01 && mask_at(&s, 15, 65) > 0.99);
    }

    #[test]
    fn targeted_unlinked_mask_transforms_alone() {
        let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50], "target": "mask"})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20), "pixels untouched");
        assert!(mask_at(&s, 55, 65) < 0.01, "mask moved");
        assert!(mask_at(&s, 15, 15) > 0.99, "vacated area reads as the default");
        s.undo();
        assert!(mask_at(&s, 15, 15) < 0.01, "one undo step");
        // With a selection, only its part of the mask.
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 5, "height": 10})).unwrap();
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50], "target": "mask"})).unwrap();
        assert!(mask_at(&s, 12, 65) < 0.01 && mask_at(&s, 12, 15) > 0.99);
        assert!(mask_at(&s, 17, 15) < 0.01, "unselected mask stays");
        assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20), "pixels untouched");
    }

    #[test]
    fn targeted_linked_mask_moves_with_its_layer() {
        // Photoshop: a linked mask can't move without its layer.
        let mut s = masked(&[Rect::new(10, 10, 20, 20)], true);
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50], "target": "mask"})).unwrap();
        assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
        assert!(mask_at(&s, 55, 65) < 0.01);
    }

    #[test]
    fn targeted_alpha_channel_transforms_alone() {
        let mut s = session();
        s.execute("channel.new", json!({})).unwrap();
        s.edit("paint channel", |doc, _| {
            doc.channels[0].surface.fill_rect(Rect::new(10, 10, 20, 20), &[1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50], "target": {"channel": 0}})).unwrap();
        let st = s.active().unwrap();
        let ch = &st.doc.channels[0].surface;
        assert!(ch.sample_channel(55, 65, 0) > 0.99 && ch.sample_channel(15, 15, 0) < 0.01);
        assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20), "layer untouched");
    }

    #[test]
    fn transform_targets_fail_gracefully() {
        let mut s = session();
        let m = json!([1, 0, 0, 1, 5, 5]);
        assert!(s.execute("edit.transform", json!({"matrix": m, "target": "mask"})).is_err(), "no mask");
        assert!(s.execute("edit.transform", json!({"matrix": m, "target": {"channel": 9}})).is_err());
        assert!(s.execute("edit.transform", json!({"matrix": m, "target": "quickMask"})).is_err());
        // Unknown target shapes fall back to the pixels.
        s.execute("edit.transform", json!({"matrix": m, "target": 7})).unwrap();
        s.execute("edit.transform", json!({"matrix": m, "target": {"channel": "x"}})).unwrap();
        // Selections that miss the mask entirely transform nothing, without panicking.
        let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
        s.execute("select.rect", json!({"x": 80, "y": 80, "width": 5, "height": 5})).unwrap();
        let _ = s.execute("edit.transform", json!({"matrix": [1e9, 0, 0, 1e9, 0, 0], "target": "mask"}));
        let _ = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 1e12, 0], "target": "mask"}));
    }

    #[test]
    fn split_gray_selected_rejects_non_gray() {
        let s = Surface::new(PixelFormat::RGBA8);
        let mut sel = Surface::new(PixelFormat::GRAY8);
        sel.fill_rect(Rect::new(0, 0, 4, 4), &[1.0]);
        assert!(split_gray_selected(&s, &sel).is_none());
    }

    #[test]
    fn dsfix_v026_symbol_linked_mask_moves_whole_with_selection() {
        use photocraft_doc::{LayerMask, SymbolId, SymbolInstance};
        let mut l = Layer::new("Symbol", LayerContent::Symbol(SymbolInstance { symbol: SymbolId(1), transform: Affine::IDENTITY, cache: None }));
        let mut mask = LayerMask::hide_all();
        mask.surface.fill_rect(Rect::new(10, 10, 20, 20), &[1.]);
        l.mask = Some(mask);
        let mut selection = Surface::new(PixelFormat::GRAY8);
        selection.fill_rect(Rect::new(10, 10, 15, 20), &[1.]);
        let a = Affine::translate(30., 0.);
        let h = Homography([1., 0., 30., 0., 1., 0., 0., 0., 1.]);
        transform_layer(Some(&selection), Locks::default(), &mut l, &h, Some(a), Interp::Nearest).unwrap();
        let m = &l.mask.as_ref().unwrap().surface;
        assert_eq!(m.sample_channel(42, 15, 0), 1.);
        assert_eq!(m.sample_channel(47, 15, 0), 1.);
        assert_eq!(m.sample_channel(17, 15, 0), 0.);
    }

    #[test]
    fn tile_compositing_matches_dense_straight_alpha_and_shares_opaque_tiles() {
        use photocraft_color::{ColorMode, SampleType};
        use photocraft_geom::TileCoord;
        for mode in [ColorMode::Rgb, ColorMode::Grayscale, ColorMode::Cmyk, ColorMode::Lab] {
            for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
                let format = PixelFormat::new(mode, sample, true);
                for default_alpha in [0.0, 0.3] {
                    let default = photocraft_raster::from_rgba(&format, [0.2, 0.4, 0.6, default_alpha]);
                    let mut top = Surface::with_default(format, &default);
                    let opaque = photocraft_raster::from_rgba(&format, [0.8, 0.2, 0.4, 1.0]);
                    top.fill_rect(Rect::new(256, 0, 512, 256), &opaque);
                    top.fill_rect(Rect::new(-5, -2, 3, 3), &photocraft_raster::from_rgba(&format, [0.3, 0.7, 0.1, 0.4]));
                    let mut actual = Surface::new(format);
                    actual.fill_rect(Rect::new(-10, -10, 260, 260), &photocraft_raster::from_rgba(&format, [0.2, 0.5, 0.9, 0.6]));
                    let mut expected = actual.clone();
                    let bounds = top.content_bounds();
                    let channels = format.channels();
                    let alpha = channels - 1;
                    let pixels = top.read_region(bounds);
                    let mut destination = expected.read_region(bounds);
                    for (dst, src) in destination.chunks_exact_mut(channels).zip(pixels.chunks_exact(channels)) {
                        let output_alpha = src[alpha] + dst[alpha] * (1.0 - src[alpha]);
                        if output_alpha > 0.0 {
                            for channel in 0..alpha {
                                dst[channel] = (src[channel] * src[alpha] + dst[channel] * dst[alpha] * (1.0 - src[alpha])) / output_alpha;
                            }
                        }
                        dst[alpha] = output_alpha;
                    }
                    expected.write_region(bounds, &destination);
                    composite_over(&mut actual, &top).unwrap();
                    for (a, b) in actual.read_region(bounds).iter().zip(expected.read_region(bounds)) {
                        assert!((a - b).abs() <= 2e-6, "{mode:?}/{sample:?}: {a} vs {b}");
                    }
                    if default_alpha == 0.0 {
                        let coordinate = TileCoord { tx: 1, ty: 0 };
                        assert!(std::sync::Arc::ptr_eq(actual.tile(coordinate).unwrap(), top.tile(coordinate).unwrap()));
                    }
                }
            }
        }
    }

    #[test]
    fn compositing_allocation_failure_leaves_the_destination_unchanged() {
        let mut top = Surface::new(PixelFormat::RGBA8);
        top.fill_rect(Rect::new(0, 0, 2, 2), &[1.0, 0.0, 0.0, 0.5]);
        let mut destination = Surface::new(PixelFormat::RGBA8);
        let before = destination.clone();
        crate::allocation::fail_next_for_test();
        let error = composite_over(&mut destination, &top).unwrap_err();
        assert!(error.to_string().contains("not enough memory for compositing selected pixels"));
        assert_eq!(destination, before);
    }
}
