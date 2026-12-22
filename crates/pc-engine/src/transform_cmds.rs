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
mod tests;
