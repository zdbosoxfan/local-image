//! Shape layers painted with a pattern from the document. The vector crate renders a shape's
//! coverage but cannot reach the document's pattern table, so the pattern is resolved here and
//! sampled as a pattern fill layer samples it.

use std::sync::Arc;

use photocraft_doc::{Document, Fill, Pattern, ShapeLayer};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use photocraft_vector::{CompiledShape, DEFAULT_TOLERANCE, Paint, PaintSource};

use crate::pattern::{Placement, Tile};

/// A pattern laid out for one shape.
struct PatternPaint {
    tile: Tile,
    place: Placement,
}

impl std::fmt::Debug for PatternPaint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PatternPaint").field("place", &self.place).finish_non_exhaustive()
    }
}

impl PaintSource for PatternPaint {
    fn at(&self, x: f64, y: f64) -> [f32; 4] {
        let (u, v) = self.place.map(x, y);
        self.tile.sample(u, v)
    }
}

/// The frame a shape's linked pattern starts from: the path's bounds on whole pixels within
/// `canvas`, as a pattern fill layer's vector mask places it ([`crate::fill_frame`]); the canvas
/// when that is empty.
fn shape_frame(bounds: (f64, f64, f64, f64), canvas: Rect) -> Rect {
    let (x0, y0, x1, y1) = bounds;
    let b = Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32).intersect(&canvas);
    if b.is_empty() { canvas } else { b }
}

/// The paint of a pattern `fill` on a shape whose path has the control bounds `bounds`. `None` for
/// other fills, and for a pattern that is missing or not paintable (the shape then draws no paint
/// there, as a pattern fill layer).
fn pattern_paint(patterns: &[Pattern], fill: &Fill, bounds: (f64, f64, f64, f64), canvas: Rect) -> Option<Paint> {
    let Fill::Pattern { name, scale, id, angle, link, phase } = fill else { return None };
    let tile = Tile::new(photocraft_doc::pattern::find(patterns, id, name)?)?;
    let place = Placement::new(shape_frame(bounds, canvas), *link, *phase, *scale, *angle);
    Some(Paint::Source(Arc::new(PatternPaint { tile, place })))
}

/// The pixels a shape layer's cache holds in `doc`: [`photocraft_vector::render_shape`] over the
/// canvas in the document's pixel format, with pattern fills and strokes painted from the
/// document's patterns.
pub fn render_shape(doc: &Document, shape: &ShapeLayer) -> Surface {
    let canvas = doc.bounds();
    CompiledShape::with_paints(shape, DEFAULT_TOLERANCE, canvas, &|fill, bounds| pattern_paint(&doc.patterns, fill, bounds, canvas))
        .render(doc.pixel_format(), canvas)
}
