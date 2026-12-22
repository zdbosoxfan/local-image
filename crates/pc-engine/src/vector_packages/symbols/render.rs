//! Bounds-limited instance caches through pc-vector/pc-text and the ordinary compositor.
use super::*;
use photocraft_algo::transform::{Interp, warp_surface};
use photocraft_doc::{Locks, ShapeLayer};
use photocraft_geom::Rect;
use photocraft_raster::Surface;

const MAX_CACHE_PIXELS: u64 = 16_000_000;
fn budget(rect: Rect) -> Result<()> {
    if u64::from(rect.width()) * u64::from(rect.height()) > MAX_CACHE_PIXELS { Err(bad("symbol cache pixel budget exceeded")) } else { Ok(()) }
}
fn mapped_bounds(rect: Rect, a: Affine) -> Result<Rect> {
    // The existing warp reads its source region before producing the destination.
    budget(rect)?;
    let corners = [(rect.x0, rect.y0), (rect.x1, rect.y0), (rect.x0, rect.y1), (rect.x1, rect.y1)]
        .map(|(x, y)| a.apply(photocraft_geom::Point::new(f64::from(x), f64::from(y))));
    if corners.iter().any(|p| !p.x.is_finite() || !p.y.is_finite() || p.x.abs() > validation::MAX_COORDINATE || p.y.abs() > validation::MAX_COORDINATE) {
        return Err(bad("expanded symbol coordinates exceed bounds"));
    }
    let min_x = corners.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let min_y = corners.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let max_y = corners.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    let rect = Rect::new(min_x.floor() as i32, min_y.floor() as i32, max_x.ceil() as i32, max_y.ceil() as i32);
    budget(rect)?;
    Ok(rect)
}
fn shape_valid(sh: &ShapeLayer) -> Result<()> {
    for knot in sh.path.subpaths.iter().flat_map(|p| &p.knots) {
        for p in [knot.anchor, knot.in_ctrl, knot.out_ctrl] {
            if !p.x.is_finite() || !p.y.is_finite() || p.x.abs() > validation::MAX_COORDINATE || p.y.abs() > validation::MAX_COORDINATE {
                return Err(bad("symbol path must be finite and bounded"));
            }
        }
    }
    if let Some(st) = &sh.stroke {
        let numbers = [st.width, st.miter_limit, st.dash_offset];
        if numbers.iter().chain(&st.dashes).any(|n| !n.is_finite() || n.abs() > 10_000.) || st.width < 0. {
            return Err(bad("symbol stroke must be finite and bounded"));
        }
    }
    Ok(())
}
fn composite_surface(doc: &Document, layers: Vec<Layer>, bounds: Rect) -> Result<Surface> {
    budget(bounds)?;
    // The compositor needs render settings and paint resources, not unrelated document
    // layers, masters, paths, metadata or history-sized auxiliary trees.
    let mut projected = Document::new("Symbol projection", doc.size, doc.mode, doc.depth);
    projected.id = doc.id;
    projected.resolution_dpi = doc.resolution_dpi;
    projected.icc_profile = doc.icc_profile.clone();
    projected.global_light = doc.global_light;
    projected.patterns = doc.patterns.clone();
    projected.channels = doc.channels.clone();
    projected.color_table = doc.color_table.clone();
    projected.duotone = doc.duotone.clone();
    projected.layers = layers;
    let fmt = doc.pixel_format();
    let n = fmt.channels();
    let mut cache = Surface::new(fmt);
    photocraft_compose::try_render_bands(&projected, bounds, 256, |band| -> Result<()> {
        let mut pixels = vec![0.; band.px.len() * n];
        for (p, out) in band.px.iter().zip(pixels.chunks_exact_mut(n)) {
            photocraft_raster::from_rgba_into(&fmt, *p, out);
        }
        cache.write_region(band.rect, &pixels);
        Ok(())
    })?;
    cache.prune();
    Ok(cache)
}
/// Applies the shared data projection exactly once. A scaled
/// geometry/appearance provider may substitute for this legacy preparation step, using the same Expansion.
pub fn prepare_expansion(doc: &Document, ex: expansion::Expansion) -> Result<Vec<Layer>> {
    prepare_expansion_with(doc, ex, true)
}

/// Export refreshes/outlines text later through its own font engine. Avoid the UI's
/// shared text lock during this preliminary transform pass.
pub fn prepare_expansion_for_export(doc: &Document, ex: expansion::Expansion) -> Result<Vec<Layer>> {
    prepare_expansion_with(doc, ex, false)
}
fn prepare_expansion_with(doc: &Document, mut ex: expansion::Expansion, refresh_type: bool) -> Result<Vec<Layer>> {
    validation::validate(&[], &ex.layers).map_err(|e| bad(e.to_string()))?;
    for a in ex.transforms.values() {
        validation::affine(*a).map_err(|e| bad(e.to_string()))?;
    }
    fn prepare(doc: &Document, layer: &mut Layer, transforms: &std::collections::BTreeMap<u64, Affine>, refresh_type: bool) -> Result<()> {
        let a = *transforms.get(&layer.id.0).ok_or_else(|| bad("projection transform missing"))?;
        if let LayerContent::Group(g) = &mut layer.content {
            for child in &mut g.children {
                prepare(doc, child, transforms, refresh_type)?;
            }
            if let Some(artboard) = &mut g.artboard {
                artboard.rect = mapped_bounds(artboard.rect, a)?;
            }
            // Parent masks/effects are transformed without re-applying a to children.
        } else {
            // Legacy Fill has no affine field. Preserve its complete canvas-relative paint by
            // projecting bare content to pixels before warping; enclosing masks/fx stay outside.
            // The shared data projection still retains editable Fill + affine for file/scaled
            // providers. Detached legacy transformed fills become ordinary raster layers.
            if a != Affine::IDENTITY && matches!(layer.content, LayerContent::Fill(_)) {
                let bare = Layer::new("Fill projection", layer.content.clone());
                let surface = composite_surface(doc, vec![bare], doc.bounds())?;
                layer.content = LayerContent::Raster(surface);
                layer.fill_cache = None;
            }
            if let LayerContent::Shape(sh) = &layer.content {
                shape_valid(sh)?;
            }
            if let LayerContent::Shape(shape) = &mut layer.content {
                if let Some(live) = &layer.vector.live_shape {
                    shape.path = super::super::drawing::geometry::generate(live).map_err(|e| bad(e.to_string()))?;
                }
                if !layer.vector.corners.is_empty() {
                    *shape = super::super::corners::project_shape(shape, &layer.vector.corners)?;
                }
                layer.vector.corners.clear();
                layer.vector.live_shape = None;
                if let Some(appearance) = &mut layer.vector.appearance {
                    photocraft_vector::appearance::scale_with_object(appearance, a).map_err(bad)?;
                }
            }
            if a != Affine::IDENTITY {
                layer.vector.live_shape = None;
                if let Some(surface) = layer.surface() {
                    mapped_bounds(surface.content_bounds(), a)?;
                }
                let locks = layer.locks;
                layer.locks = Locks::default();
                let h = crate::smart_cmds::affine_homography(&a);
                // Keep linked masks out of transform_layer; all masks below are projected once.
                let mask = layer.mask.take();
                let vector_mask = layer.vector_mask.take();
                // Type is set again from its text below or by the exporter. Without its pixels the
                // transform has no missing font to look up under the shared text lock.
                let type_pixels = if let LayerContent::Text(t) = &mut layer.content { t.cache.take() } else { None };
                crate::transform_cmds::transform_layer(None, Locks::default(), layer, &h, Some(a), Interp::Bicubic)?;
                if let LayerContent::Text(t) = &mut layer.content {
                    t.cache = type_pixels;
                }
                layer.mask = mask;
                layer.vector_mask = vector_mask;
                layer.locks = locks;
            }
            match &mut layer.content {
                LayerContent::Shape(sh) => {
                    shape_valid(sh)?;
                    sh.cache = Some(crate::vector_integration::render_shape(doc, sh, &layer.vector)?);
                }
                LayerContent::Text(t) if refresh_type => {
                    crate::vector_integration::refresh_text(doc, t, &layer.vector)?;
                    if let Some(cache) = &t.cache {
                        mapped_bounds(cache.content_bounds(), Affine::IDENTITY)?;
                    }
                }
                LayerContent::Smart(_) => {
                    crate::smart_cmds::refresh_layer(doc, layer)?;
                }
                _ => {}
            }
        }
        if a != Affine::IDENTITY {
            let h = crate::smart_cmds::affine_homography(&a);
            if let Some(m) = &mut layer.mask {
                mapped_bounds(m.surface.content_bounds(), a)?;
                m.surface = crate::transform_cmds::warp_gray(&m.surface, &h, Interp::Bicubic);
            }
            if let Some(vm) = &mut layer.vector_mask {
                vm.path = vm.path.transform(&a);
            }
            if let Some(clip) = &mut layer.vector.clip {
                *clip = clip.transform(&a);
            }
            if let Some((x, y)) = layer.effects.reference {
                let p = a.apply(photocraft_geom::Point::new(x, y));
                layer.effects.reference = Some((p.x, p.y));
            }
            if let Some(fc) = &mut layer.fill_cache {
                mapped_bounds(fc.surface.content_bounds(), a)?;
                fc.surface = warp_surface(&fc.surface, fc.surface.content_bounds(), &h, Interp::Bicubic);
            }
        }
        Ok(())
    }
    for l in &mut ex.layers {
        prepare(doc, l, &ex.transforms, refresh_type)?;
    }
    Ok(ex.layers)
}
/// Cache contains master art only. The enclosing instance layer's masks/effects/blend are
/// applied once by pc-compose/pc-gpu. Hidden instances are refreshed too for later visibility.
pub fn render_instance(doc: &Document, instance: &SymbolInstance) -> Result<Surface> {
    let temporary = Layer::new("Symbol projection", LayerContent::Symbol(instance.clone()));
    let ex = expansion::expand(doc, std::slice::from_ref(&temporary)).map_err(|e| bad(e.to_string()))?;
    let layers = prepare_expansion(doc, ex)?;
    let bounds = layers
        .iter()
        .map(|l| photocraft_compose::composite_bounds(l, doc.bounds()).unwrap_or(doc.bounds()))
        .fold(Rect::EMPTY, |a, b| a.union(&b))
        .intersect(&doc.bounds());
    composite_surface(doc, layers, bounds)
}

/// Legacy Free Transform's detached cached preview. Bounds/affine validation runs before
/// mutation; a later semantic refresh can replace these pixels without losing the fallback.
pub fn transform_cached_instance(instance: &mut SymbolInstance, a: Affine) -> Result<()> {
    validation::affine(a).map_err(|e| bad(e.to_string()))?;
    let transform = a.mul(&instance.transform);
    validation::affine(transform).map_err(|e| bad(e.to_string()))?;
    let cache = if let Some(cache) = &instance.cache {
        mapped_bounds(cache.content_bounds(), a)?;
        let h = crate::smart_cmds::affine_homography(&a);
        Some(warp_surface(cache, cache.content_bounds(), &h, Interp::Bicubic))
    } else {
        None
    };
    instance.transform = transform;
    instance.cache = cache;
    Ok(())
}
/// A release/canvas operation refreshes only symbol dependents in its target subtree.
pub fn refresh_layer_symbols(doc: &Document, layer: &mut Layer) -> Result<()> {
    match &mut layer.content {
        LayerContent::Symbol(s) => s.cache = Some(render_instance(doc, s)?),
        LayerContent::Group(g) => {
            for c in &mut g.children {
                refresh_layer_symbols(doc, c)?;
            }
        }
        _ => {}
    }
    Ok(())
}
