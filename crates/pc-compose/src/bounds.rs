//! `Surface::content_bounds` with the per-tile scan cached by copy-on-write tile identity, so an
//! edit rescans only the tiles it changed. The surface keeps the result between edits (the CPU
//! compositor asks for an effect layer's bounds in every render tile; the GPU planner every frame).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use photocraft_color::{SampleType, read_sample};
use photocraft_geom::{Rect, TILE_SIZE};
use photocraft_raster::{Surface, Tile};

struct Entry {
    tile: Weak<Tile>,
    /// Content bounds inside the tile (tile-local), for one default pixel.
    default: Box<[u8]>,
    bounds: Option<(u16, u16, u16, u16)>,
}

/// Tile pointer, plus the sample type when alpha was scanned: a shared uniform tile may serve
/// surfaces of different formats with the same pixel size.
type Key = (usize, Option<SampleType>);

fn cache() -> &'static Mutex<HashMap<Key, Entry>> {
    static C: std::sync::OnceLock<Mutex<HashMap<Key, Entry>>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

/// Pixels of `t`, `bpp` bytes each, that `counts` accepts (tile-local half-open bounds).
fn scan(t: &Tile, bpp: usize, counts: impl Fn(&[u8]) -> bool) -> Option<(u16, u16, u16, u16)> {
    let ts = TILE_SIZE as usize;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for (y, row) in t.bytes().chunks_exact(ts * bpp).enumerate() {
        let Some(first) = row.chunks_exact(bpp).position(&counts) else { continue };
        let last = ts - 1 - row.chunks_exact(bpp).rev().position(&counts).unwrap_or(0);
        x0 = x0.min(first);
        x1 = x1.max(last + 1);
        y0 = y0.min(y);
        y1 = y + 1;
    }
    (x0 != usize::MAX).then_some((x0 as u16, y0 as u16, x1 as u16, y1 as u16))
}

/// `Surface::content_bounds`, cached per tile.
pub fn content_bounds(s: &Surface) -> Rect {
    s.content_bounds_with(|| cached_bounds(s, None))
}

/// Bounds of the pixels of `s` with alpha above 0, cached per tile. The Eraser only lowers alpha,
/// so an erased pixel keeps its colour and still counts in [`content_bounds`]. A surface without
/// alpha, or whose default pixel is not transparent, keeps its content bounds.
pub fn painted_bounds(s: &Surface) -> Rect {
    let fmt = s.format();
    if !fmt.alpha || s.default_pixel().last().is_none_or(|a| *a > 0.0) {
        return content_bounds(s);
    }
    cached_bounds(s, Some(fmt.sample))
}

/// Bounds of the pixels that differ from the default or, given the sample type, that have alpha
/// above 0.
fn cached_bounds(s: &Surface, alpha: Option<SampleType>) -> Rect {
    if s.tile_count() == 0 {
        return Rect::EMPTY;
    }
    let fmt = s.format();
    let mut dp = vec![0u8; fmt.bytes_per_pixel()];
    photocraft_raster::encode_pixel(&fmt, &s.default_pixel(), &mut dp);
    let last = fmt.channels() - 1;
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if c.len() > 1 << 16 {
        c.retain(|_, e| e.tile.strong_count() > 0);
    }
    let mut out = Rect::EMPTY;
    for (coord, t) in s.tiles() {
        let key = (Arc::as_ptr(t) as usize, alpha);
        let hit = c.get(&key).filter(|e| e.tile.upgrade().is_some_and(|u| Arc::ptr_eq(&u, t)) && *e.default == *dp).map(|e| e.bounds);
        let b = match hit {
            Some(b) => b,
            None => {
                let b = match alpha {
                    None => scan(t, dp.len(), |px| px != dp),
                    Some(sample) => scan(t, dp.len(), |px| read_sample(px, sample, last) > 0.0),
                };
                c.insert(key, Entry { tile: Arc::downgrade(t), default: dp.clone().into_boxed_slice(), bounds: b });
                b
            }
        };
        if let Some((x0, y0, x1, y1)) = b {
            let o = coord.rect();
            let r = Rect::new(x0.into(), y0.into(), x1.into(), y1.into()).translate(o.x0, o.y0);
            out = if out.is_empty() { r } else { out.union(&r) };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::{ColorMode, PixelFormat};

    fn formats() -> Vec<PixelFormat> {
        let mut v = Vec::new();
        for mode in [ColorMode::Rgb, ColorMode::Grayscale, ColorMode::Cmyk, ColorMode::Lab] {
            for sample in SampleType::ALL {
                v.push(PixelFormat::new(mode, sample, true));
            }
        }
        v
    }

    /// An opaque block with its right half at alpha 0 but its colour kept (what the Eraser leaves).
    fn erased_block(fmt: PixelFormat) -> Surface {
        let mut s = Surface::new(fmt);
        let n = fmt.channels();
        let mut px = vec![0.7; n];
        px[n - 1] = 1.0;
        s.fill_rect(Rect::new(250, 20, 350, 120), &px);
        px[n - 1] = 0.0;
        s.fill_rect(Rect::new(300, 20, 350, 120), &px);
        s
    }

    #[test]
    fn pixels_at_alpha_zero_are_not_painted_in_any_format() {
        for fmt in formats() {
            let s = erased_block(fmt);
            assert_eq!(content_bounds(&s), Rect::new(250, 20, 350, 120), "{fmt:?}: the bytes still differ");
            assert_eq!(painted_bounds(&s), Rect::new(250, 20, 300, 120), "{fmt:?}");
        }
    }

    #[test]
    fn a_faint_pixel_counts() {
        for fmt in formats() {
            let mut s = erased_block(fmt);
            let n = fmt.channels();
            let mut px = vec![0.7; n];
            // The least alpha each depth stores.
            px[n - 1] = match fmt.sample {
                SampleType::U8 => 1.0 / 255.0,
                SampleType::U16 => 1.0 / 65535.0,
                SampleType::F32 => 1e-6,
            };
            s.fill_rect(Rect::new(340, 110, 341, 111), &px);
            assert_eq!(painted_bounds(&s), Rect::new(250, 20, 341, 120), "{fmt:?}");
        }
    }

    #[test]
    fn negative_or_nan_alpha_in_32_bit_is_not_painted() {
        for a in [-1.0, f32::NAN, -0.0] {
            let mut s = Surface::new(PixelFormat::RGBA32F);
            s.fill_rect(Rect::new(0, 0, 10, 10), &[1.0, 0.0, 0.0, 1.0]);
            s.fill_rect(Rect::new(10, 0, 20, 10), &[1.0, 0.0, 0.0, a]);
            assert_eq!(painted_bounds(&s), Rect::new(0, 0, 10, 10), "alpha {a}");
        }
    }

    #[test]
    fn an_erased_layer_and_an_empty_one_have_no_painted_bounds() {
        let mut s = Surface::new(PixelFormat::RGBA16);
        assert!(painted_bounds(&s).is_empty());
        s.fill_rect(Rect::new(-40, -40, 600, 30), &[0.2, 0.3, 0.4, 0.0]);
        assert!(!content_bounds(&s).is_empty());
        assert!(painted_bounds(&s).is_empty());
    }

    #[test]
    fn surfaces_without_alpha_or_with_an_opaque_default_keep_their_content_bounds() {
        let mut gray = Surface::new(PixelFormat::GRAY8);
        gray.fill_rect(Rect::new(3, 4, 30, 40), &[0.5]);
        assert_eq!(painted_bounds(&gray), content_bounds(&gray));
        let mut white = Surface::with_default(PixelFormat::RGBA8, &[1.0, 1.0, 1.0, 1.0]);
        white.fill_rect(Rect::new(3, 4, 30, 40), &[0.0, 0.0, 0.0, 0.0]);
        assert_eq!(painted_bounds(&white), Rect::new(3, 4, 30, 40));
    }

    #[test]
    fn an_edit_in_place_is_scanned_again() {
        let mut s = erased_block(PixelFormat::RGBA8);
        assert_eq!(painted_bounds(&s), Rect::new(250, 20, 300, 120));
        // The tile is held by this surface alone, so the write may happen in place.
        s.fill_rect(Rect::new(250, 20, 260, 120), &[0.7, 0.7, 0.7, 0.0]);
        assert_eq!(painted_bounds(&s), Rect::new(260, 20, 300, 120));
        s.fill_rect(Rect::new(340, 20, 350, 30), &[0.7, 0.7, 0.7, 0.5]);
        assert_eq!(painted_bounds(&s), Rect::new(260, 20, 350, 120));
    }

    #[test]
    fn the_surface_keeps_its_bounds_until_the_next_edit() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        assert_eq!((content_bounds(&s), s.known_content_bounds()), (Rect::EMPTY, Some(Rect::EMPTY)));
        let edits = [
            (Rect::new(10, 300, 40, 700), [1.0, 0.0, 0.0, 1.0], Rect::new(10, 300, 40, 700)),
            (Rect::new(-50, 5, -3, 9), [0.0, 0.0, 1.0, 0.5], Rect::new(-50, 5, 40, 700)),
            (Rect::new(600, 600, 601, 601), [0.0, 1.0, 0.0, 1.0], Rect::new(-50, 5, 601, 700)),
            // Erasing shrinks them again.
            (Rect::new(-50, 5, -3, 9), [0.0; 4], Rect::new(10, 300, 601, 700)),
        ];
        for (rect, px, want) in edits {
            s.fill_rect(rect, &px);
            assert_eq!(s.known_content_bounds(), None);
            assert_eq!((content_bounds(&s), s.known_content_bounds()), (want, Some(want)));
        }
        let mut mask = Surface::with_default(PixelFormat::GRAY8, &[1.0]);
        mask.fill_rect(Rect::new(3, 3, 9, 9), &[0.5]);
        assert_eq!(content_bounds(&mask), Rect::new(3, 3, 9, 9));
    }
}
