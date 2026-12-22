//! Layer bounds exactly as `photocraft-compose` computes them (`layer_bounds`), with the per-tile
//! content scan cached by copy-on-write tile identity, so an effect layer's region costs a hash
//! lookup per tile instead of a pixel scan per frame.

use photocraft_doc::Layer;
use photocraft_geom::Rect;
#[cfg(test)]
use photocraft_raster::Surface;

pub use photocraft_compose::bounds::content_bounds;
pub use photocraft_compose::{composite_bounds, layer_bounds, transparent_outside};

/// The region a layer's effect maps cover: its effect source bounds (for a group, its children
/// with their own effects: `photocraft_compose::effect_source_bounds`) grown by
/// the effect reach, within the canvas grown likewise (`photocraft_compose::effect_maps`).
pub fn effect_region(layer: &Layer, canvas: Rect) -> Rect {
    let m = photocraft_compose::effects::margin(layer);
    photocraft_compose::effect_source_bounds(layer, canvas).inflate(m).intersect(&canvas.inflate(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::PixelFormat;

    #[test]
    fn matches_surface_content_bounds() {
        // The clones are taken while `s` does not know its bounds yet, so every side scans; the
        // second clone finds its tiles cached.
        let check = |s: &Surface| {
            let cached = [content_bounds(&s.clone()), content_bounds(&s.clone())];
            assert_eq!(cached, [s.content_bounds(); 2]);
        };
        let mut s = Surface::new(PixelFormat::RGBA8);
        check(&s);
        s.fill_rect(Rect::new(10, 300, 40, 700), &[1.0, 0.0, 0.0, 1.0]);
        s.fill_rect(Rect::new(-50, 5, -3, 9), &[0.0, 0.0, 1.0, 0.5]);
        check(&s);
        // After a change.
        s.fill_rect(Rect::new(600, 600, 601, 601), &[0.0, 1.0, 0.0, 1.0]);
        check(&s);
        let mut g = Surface::with_default(PixelFormat::GRAY8, &[1.0]);
        g.fill_rect(Rect::new(3, 3, 9, 9), &[0.5]);
        check(&g);
    }
}
