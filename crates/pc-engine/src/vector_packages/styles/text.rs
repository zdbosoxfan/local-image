//! pc-text's native layout/outline adapter; glyph contours convert through path_text's
//! `glyph_subpaths`. Original Local Image code; no second text shaper.
use super::*;
use crate::vector_packages::path_text::curves::glyph_subpaths;
use photocraft_doc::{Path, ShapeLayer, TextLayer};
use photocraft_geom::Point;
use photocraft_text::{
    layout::TextLayout,
    render::{self, PathEl},
};

pub(super) fn layout(doc: &Document, t: &TextLayer) -> Result<TextLayout> {
    if t.text.len() > 65_536 || t.runs.len() > 4096 || t.paragraphs.len() > 4096 || t.transform.m.iter().any(|v| !v.is_finite() || v.abs() > 1_000_000.) {
        return Err(error("styled text exceeds layout budget"));
    }
    let mut validation = t.clone();
    validation.warp = None;
    crate::vector_packages::path_text::on_path::validate_text(&validation).map_err(|e| error(e.0))?;
    if let photocraft_doc::text::TextShape::Box { x, y, width, height } = t.shape
        && (![x, y, width, height].iter().all(|v| v.is_finite() && v.abs() <= 1_000_000.) || width <= 0. || height <= 0.)
    {
        return Err(error("invalid styled text frame"));
    }
    Ok(photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner()).layout(t, doc.resolution_dpi))
}
pub(super) fn shape(t: &TextLayer, layout: &TextLayout) -> Result<ShapeLayer> {
    let warp = render::layout_warp(layout, t.warp.as_ref());
    let mut outlines = render::outlines(layout, &t.transform, warp.as_ref());
    for d in &layout.decorations {
        let mut points = [[d.x0, d.y0], [d.x1, d.y0], [d.x1, d.y1], [d.x0, d.y1]]
            .map(|[x, y]| {
                let (x, y) = warp.as_ref().map_or((f64::from(x), f64::from(y)), |w| w.apply(f64::from(x), f64::from(y)));
                let p = t.transform.apply(Point::new(x, y));
                [p.x, p.y]
            })
            .into_iter();
        let mut elements = Vec::new();
        if let Some(p) = points.next() {
            elements.push(PathEl::MoveTo(p));
        }
        elements.extend(points.map(PathEl::LineTo));
        elements.push(PathEl::Close);
        outlines.push(elements);
    }
    from_outlines(t, outlines)
}
pub(super) fn from_outlines(t: &TextLayer, outlines: Vec<Vec<PathEl>>) -> Result<ShapeLayer> {
    if outlines.iter().map(Vec::len).sum::<usize>() > 1_000_000 {
        return Err(error("styled text outline budget"));
    }
    // Each glyph is its own Combine component, so overlapping glyphs never cancel.
    let path = Path::new(outlines.iter().flat_map(|elements| glyph_subpaths(elements)).collect());
    crate::vector_api::validate_path(&path)?;
    Ok(ShapeLayer { path, fill: Some(Fill::Solid(t.color)), ..Default::default() })
}
pub(super) fn bytes(doc: &Document, t: &TextLayer, l: &TextLayout) -> u128 {
    let warp = render::layout_warp(l, t.warp.as_ref());
    let r = render::ink_rect_warped(l, &t.transform, warp.as_ref());
    if r.is_empty() {
        return 0;
    }
    let tile = photocraft_geom::TILE_SIZE;
    let nx = i64::from((r.x1 - 1).div_euclid(tile)) - i64::from(r.x0.div_euclid(tile)) + 1;
    let ny = i64::from((r.y1 - 1).div_euclid(tile)) - i64::from(r.y0.div_euclid(tile)) + 1;
    nx as u128 * ny as u128 * tile as u128 * tile as u128 * doc.pixel_format().bytes_per_pixel() as u128
}
pub(super) fn render(doc: &Document, t: &TextLayer, l: &TextLayout) -> photocraft_raster::Surface {
    let warp = render::layout_warp(l, t.warp.as_ref());
    let r = render::rasterize_warped(l, &t.transform, doc.pixel_format(), t.antialias, warp.as_ref());
    // Keep only the bounded canvas cache; no full-canvas staging allocation.
    let mut result = photocraft_raster::Surface::new(doc.pixel_format());
    let clip = r.rect.intersect(&doc.bounds());
    for y in clip.y0..clip.y1 {
        for x in clip.x0..clip.x1 {
            let px = r.surface.pixel(x, y);
            if px.last().is_some_and(|a| *a != 0.) {
                result.write_pixel(x, y, &px);
            }
        }
    }
    result
}
