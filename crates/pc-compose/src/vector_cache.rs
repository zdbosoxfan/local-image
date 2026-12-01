//! The `liVF` PSD block: a versioned marker that a layer's stored pixels are an authoritative
//! render of an advanced vector layer. pc-io writes it on PSD export; the compositor reads it
//! so cached pixels keep their shape-effect frame and text blending gamma.
//!
//! Layout after [`CACHE_VERSION`]: kind (1 byte), flags (1 byte, bit 0 = shape proxy), the
//! pixel digest (32 bytes), then the paint frame relative to the cache origin (4 x i32 BE).

use photocraft_doc::Layer;
use photocraft_geom::Rect;

pub const CACHE_KEY: [u8; 4] = *b"liVF";
pub const CACHE_VERSION: &[u8] = b"Local Image vector cache\0\0\0\0\x01\0";

/// Pixel compositing behavior survives editability loss. This is not native editable data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CacheKind {
    Raster = 0,
    Shape = 1,
    PathText = 2,
}

pub fn cache_kind(data: &[u8]) -> Option<CacheKind> {
    if data.len() != CACHE_VERSION.len() + 50 || !data.starts_with(CACHE_VERSION) {
        return None;
    }
    let kind = match data[CACHE_VERSION.len()] {
        0 => CacheKind::Raster,
        1 => CacheKind::Shape,
        2 => CacheKind::PathText,
        _ => return None,
    };
    let flags = data[CACHE_VERSION.len() + 1];
    let frame = relative_frame(data);
    (flags <= u8::from(kind == CacheKind::Shape)
        && frame.iter().all(|v| v.unsigned_abs() <= 2_000_000)
        && frame[2] >= frame[0]
        && frame[3] >= frame[1]
        && (kind == CacheKind::Shape || frame == [0; 4]))
        .then_some(kind)
}

fn relative_frame(data: &[u8]) -> [i32; 4] {
    std::array::from_fn(|k| {
        let i = CACHE_VERSION.len() + 34 + k * 4;
        i32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]])
    })
}

fn cache_data(layer: &Layer) -> Option<&[u8]> {
    layer.psd_blocks.iter().find(|(k, _)| k == &CACHE_KEY).map(|(_, d)| &d[..])
}

/// The kind of a layer's valid `liVF` block, if it has one.
pub fn layer_cache_kind(layer: &Layer) -> Option<CacheKind> {
    cache_kind(cache_data(layer)?)
}

/// Shape effect gradient/pattern frame, relative to cache origin so normal Move stays exact.
pub fn cache_paint_bounds(layer: &Layer) -> Option<Rect> {
    let data = cache_data(layer)?;
    if cache_kind(data) != Some(CacheKind::Shape) {
        return None;
    }
    let f = relative_frame(data);
    if f == [0; 4] {
        return None;
    }
    let b = layer.surface()?.content_bounds();
    Some(Rect::new(b.x0.checked_add(f[0])?, b.y0.checked_add(f[1])?, b.x0.checked_add(f[2])?, b.y0.checked_add(f[3])?))
}
