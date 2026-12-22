//! CPU reference compositor.
//!
//! Flattens a [`Document`] layer tree into straight-alpha RGBA (f32) for any rectangle. It encodes
//! Photoshop layer semantics in one place:
//! - blend modes, opacity × fill opacity, visibility
//! - layer masks with density
//! - clipping groups (clipped layers composite *atop* their base)
//! - pass-through vs isolated groups
//! - adjustment layers (applied to the composite below)
//! - fill layers, Dissolve
//!
//! This is the reference the GPU backend (milestone M5) must match within 1/255. Compositing
//! currently happens in display RGB. CMYK layers are read through the document's CMYK profile
//! (the built-in coated CMYK when untagged) and composited in sRGB; mode-native (CMYK/Lab)
//! compositing arrives with ICC in M8.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![expect(clippy::allow_attributes_without_reason, clippy::let_underscore_must_use, reason = "baseline 2026-10-25: unreviewed")]

pub mod adjust;
pub mod bounds;
pub mod effects;
mod fallible;
pub mod fill_layout;
pub mod filter_mask;
pub mod gradient_fill;
pub mod masks;
pub mod mosaic;
pub mod multichannel;
mod native;
pub mod pattern;
mod pdf_group;
pub mod proxy;
pub mod psblend;
pub mod scaled_view;
pub mod shape_paint;
pub mod shape_split;
pub mod vector_cache;

pub use fallible::{RenderBandsError, try_render_bands};

use fallible::{BufferAlloc, InfallibleBufferAlloc};
use photocraft_color::blend::BlendMode;
use photocraft_doc::{Document, Fill, Layer, LayerContent, Pattern};
use photocraft_geom::Rect;
use photocraft_raster::{Rgba8Image, Surface};
use psblend as blend;
use vector_cache::{CacheKind, layer_cache_kind};

/// Straight-alpha RGBA float buffer covering a rectangle.
#[derive(Clone, Debug, PartialEq)]
pub struct Buffer {
    pub rect: Rect,
    pub px: Vec<[f32; 4]>,
}

impl Buffer {
    pub fn transparent(rect: Rect) -> Self {
        Self { rect, px: vec![[0.0; 4]; rect.width() as usize * rect.height() as usize] }
    }
    pub fn filled(rect: Rect, c: [f32; 4]) -> Self {
        Self { rect, px: vec![c; rect.width() as usize * rect.height() as usize] }
    }
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> [f32; 4] {
        self.px[((y - self.rect.y0) as usize) * self.rect.width() as usize + (x - self.rect.x0) as usize]
    }
    pub fn to_rgba8(&self) -> Rgba8Image {
        let mut img = Rgba8Image::new(self.rect.width(), self.rect.height());
        for (o, p) in img.pixels.as_chunks_mut::<4>().0.iter_mut().zip(&self.px) {
            for (dst, v) in o.iter_mut().zip(p) {
                *dst = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
        img
    }
    /// Flatten over an opaque background colour.
    pub fn over_background(&self, bg: [f32; 3]) -> Buffer {
        let mut out = self.clone();
        for p in &mut out.px {
            *p = pixel_over(*p, bg);
        }
        out
    }
}

fn pixel_over(mut p: [f32; 4], bg: [f32; 3]) -> [f32; 4] {
    let a = p[3];
    for i in 0..3 {
        p[i] = p[i] * a + bg[i] * (1.0 - a);
    }
    p[3] = 1.0;
    p
}

/// Tile size for parallel rendering (tile results are independent).
pub const RENDER_TILE: i32 = 256;

/// Composite the whole document over `rect`, in parallel 256² tiles on
/// native targets (single-threaded on wasm).
pub fn render(doc: &Document, rect: Rect) -> Buffer {
    render_tiled(doc, rect, RENDER_TILE)
}

/// Most pixels one [`render`] call will produce (2^30, a 16 GiB buffer; 32768² px). Larger rects
/// (a hostile canvas size is up to 300000 px a side) return an empty buffer instead of aborting
/// on allocation; callers wanting more render in pieces (upstream 2842973d).
pub const MAX_RENDER_PIXELS: u64 = 1 << 30;

/// [`render`] with an explicit tile size (tests check tile independence).
pub fn render_tiled(doc: &Document, rect: Rect, tile: i32) -> Buffer {
    let patterns = pattern::PreparedPatterns::new(&doc.patterns, pattern::PREPARED_PATTERN_BYTES);
    let cx = Ctx::for_doc(doc, &patterns);
    let Ok(buffer) = render_tiled_with(doc, rect, tile, &cx);
    buffer
}

fn render_tiled_with<A: BufferAlloc>(doc: &Document, rect: Rect, tile: i32, cx: &Ctx<A>) -> Result<Buffer, A::Error> {
    let tile = tile.max(1);
    // Lab documents mix Normal blending in CIELAB, as Photoshop does (psblend::LAB_MIX).
    let lab = doc.mode == photocraft_color::ColorMode::Lab;
    // CMYK layers are read through the document's own CMYK profile (thread-local scope).
    let cmyk = cmyk_space(doc);
    let cmyk = cmyk.as_ref();
    if rect.is_empty() {
        return cx.alloc.transparent(rect);
    }
    // Refuse rects too large to hold: an empty buffer, not an allocation failure.
    if u64::from(rect.width()) * u64::from(rect.height()) > MAX_RENDER_PIXELS {
        return cx.alloc.transparent(Rect::EMPTY);
    }
    if i64::from(rect.width()) <= i64::from(tile) && i64::from(rect.height()) <= i64::from(tile) {
        return photocraft_color::convert::with_cmyk_space(cmyk, || -> Result<Buffer, A::Error> {
            let mut buf = multichannel::backdrop(doc, rect, cx.alloc)?;
            psblend::with_lab_mix(lab, || composite_stack(&doc.layers, &mut buf, cx))?;
            Ok(buf)
        });
    }
    // Effect maps are built once, here, before any tile needs them (#276).
    prepare_effects(&doc.layers, rect, cx, |f| photocraft_color::convert::with_cmyk_space(cmyk, || psblend::with_lab_mix(lab, f)))?;
    let run = |t: Rect| {
        photocraft_color::convert::with_cmyk_space(cmyk, || -> Result<Buffer, A::Error> {
            let mut b = multichannel::backdrop(doc, t, cx.alloc)?;
            psblend::with_lab_mix(lab, || composite_stack(&doc.layers, &mut b, cx))?;
            Ok(b)
        })
    };
    // Tiles are written straight into the output, one row of tiles (a band) at a time, so the
    // peak is the output plus the tiles in flight, not a second full-size copy.
    let w = rect.width() as usize;
    let mut out = cx.alloc.transparent(rect)?;
    let band_tiles = |y0: i32| {
        let y1 = y0.saturating_add(tile).min(rect.y1);
        let mut v = Vec::new();
        let mut x = rect.x0;
        while x < rect.x1 {
            let x1 = x.saturating_add(tile).min(rect.x1);
            v.push(Rect::new(x, y0, x1, y1));
            x = x1;
        }
        v
    };
    let put = |band: &mut [[f32; 4]], y0: i32, part: &Buffer| {
        let pw = part.rect.width() as usize;
        for (row, src) in part.px.chunks_exact(pw).enumerate() {
            let o = ((part.rect.y0 - y0) as usize + row) * w + (part.rect.x0 - rect.x0) as usize;
            band[o..o + pw].copy_from_slice(src);
        }
    };
    let band_len = w * tile as usize;
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        let bands = rect.height().div_ceil(tile as u32) as usize;
        if bands >= 2 * rayon::current_num_threads() {
            // Enough bands to keep every core busy: one band per task, its tiles in turn.
            out.px.par_chunks_mut(band_len).enumerate().try_for_each(|(i, band)| -> Result<(), A::Error> {
                let y0 = rect.y0 + i as i32 * tile;
                for t in band_tiles(y0) {
                    put(band, y0, &run(t)?);
                }
                Ok(())
            })?;
        } else {
            // Few, wide bands: the tiles of each band in parallel.
            for (i, band) in out.px.chunks_mut(band_len).enumerate() {
                let y0 = rect.y0 + i as i32 * tile;
                let parts = band_tiles(y0).into_par_iter().map(run).collect::<Result<Vec<Buffer>, A::Error>>()?;
                for part in &parts {
                    put(band, y0, part);
                }
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    for (i, band) in out.px.chunks_mut(band_len).enumerate() {
        let y0 = rect.y0 + i as i32 * tile;
        for t in band_tiles(y0) {
            put(band, y0, &run(t)?);
        }
    }
    Ok(out)
}

/// Enter the existing document CMYK conversion scope while preparing detached
/// caches. The scoped helper restores the previous thread context on return or
/// unwind; parallel conversion workers must propagate the captured scope.
pub use photocraft_color::convert::with_cmyk_space;

/// The document's own CMYK profile for reading its CMYK pixels (`None`: not a CMYK document,
/// untagged, or the built-in coated CMYK). Enter it with `photocraft_color::convert::with_cmyk_space`
/// around code that converts the document's CMYK pixels or colours to RGB.
pub fn cmyk_space(doc: &Document) -> Option<std::sync::Arc<photocraft_color::convert::CmykSpace>> {
    if doc.mode != photocraft_color::ColorMode::Cmyk {
        return None;
    }
    photocraft_color::convert::CmykSpace::for_profile(doc.icc_profile.as_ref())
}

/// Pixels per band of [`render_bands`] (a 14000 px wide band is ~600 rows, ~130 MB of f32).
pub const BAND_PIXELS: u64 = 8 << 20;

/// Composite `rect` in horizontal bands, top to bottom, handing each band to `sink` (tiles inside
/// a band render in parallel). Peak memory is one band instead of the whole composite, so huge
/// documents can be exported or displayed without a full-size float copy. `band_rows` of 0 picks
/// about [`BAND_PIXELS`] per band; bands are whole multiples of [`RENDER_TILE`] rows.
pub fn render_bands<E>(doc: &Document, rect: Rect, band_rows: i32, sink: impl FnMut(Buffer) -> Result<(), E>) -> Result<(), E> {
    render_bands_with(doc, rect, band_rows, &InfallibleBufferAlloc, |never: std::convert::Infallible| match never {}, sink)
}

/// [`render_bands`] with its buffers from `alloc`, whose failures `allocation_error` turns into
/// the caller's error.
fn render_bands_with<A: BufferAlloc, E>(
    doc: &Document,
    rect: Rect,
    band_rows: i32,
    alloc: &A,
    allocation_error: impl Fn(A::Error) -> E,
    mut sink: impl FnMut(Buffer) -> Result<(), E>,
) -> Result<(), E> {
    if rect.is_empty() {
        return Ok(());
    }
    // Keep prepared pixels and compiled vector masks across bands without retaining any rendered band.
    let patterns = pattern::PreparedPatterns::new(&doc.patterns, pattern::PREPARED_PATTERN_BYTES);
    let cx = Ctx::with_alloc(doc, &patterns, alloc);
    let rows = band_rows_for(rect.width(), band_rows);
    let mut y = rect.y0;
    while y < rect.y1 {
        let y1 = y.saturating_add(rows).min(rect.y1);
        let band = render_tiled_with(doc, Rect::new(rect.x0, y, rect.x1, y1), RENDER_TILE, &cx).map_err(&allocation_error)?;
        sink(band)?;
        y = y1;
    }
    Ok(())
}

/// Band height for [`render_bands`]: `requested` rounded up to whole tiles, or ~[`BAND_PIXELS`].
pub fn band_rows_for(width: u32, requested: i32) -> i32 {
    let want = if requested > 0 { i64::from(requested) } else { (BAND_PIXELS / u64::from(width.max(1))) as i64 };
    let tiles = (want + i64::from(RENDER_TILE) - 1) / i64::from(RENDER_TILE);
    (tiles.clamp(1, 1 << 16) * i64::from(RENDER_TILE)) as i32
}

/// The document's composite as a pixel surface in `fmt` (straight RGBA converted to its model
/// and depth), optionally flattened over an opaque `background`; rendered and written in bands,
/// so no full-size float composite is held. Tiles equal to the default pixel are pruned.
pub fn flatten_to_surface(doc: &Document, fmt: photocraft_color::PixelFormat, background: Option<[f32; 3]>) -> Surface {
    composite_to_surface(doc, doc.bounds(), fmt, background)
}

/// [`flatten_to_surface`] over `rect` only (the rest of the surface stays empty). A CMYK document
/// of plain Normal raster layers is composited in its ink values instead of through RGB.
pub fn composite_to_surface(doc: &Document, rect: Rect, fmt: photocraft_color::PixelFormat, background: Option<[f32; 3]>) -> Surface {
    let paper = background == Some([1.; 3]);
    if (background.is_none() || paper)
        && let Some(surface) = native::flatten_cmyk(doc, rect, fmt, paper)
    {
        return surface;
    }
    let space = cmyk_space(doc);
    let mut s = Surface::new(fmt);
    let n = fmt.channels();
    let _ = render_bands(doc, rect, 0, |band| -> Result<(), ()> {
        // Writes the band's part of one tile; the rest of the tile may belong to the band before.
        let write = |(tc, tile): (photocraft_geom::TileCoord, std::sync::Arc<photocraft_raster::Tile>)| {
            let part = tc.rect().intersect(&band.rect);
            let (x0, x1) = ((part.x0 - band.rect.x0) as usize, (part.x1 - band.rect.x0) as usize);
            let rows = band.px.chunks_exact(band.rect.width() as usize).skip((part.y0 - band.rect.y0) as usize).take(part.height() as usize);
            let mut data = vec![0.0; (x1 - x0) * part.height() as usize * n];
            photocraft_color::convert::with_cmyk_space(space.as_ref(), || {
                for (p, out) in rows.flat_map(|row| &row[x0..x1]).zip(data.chunks_exact_mut(n)) {
                    let p = background.map_or(*p, |bg| pixel_over(*p, bg));
                    photocraft_raster::from_rgba_into(&fmt, p, out);
                }
            });
            let mut one = Surface::new(fmt);
            one.put_tiles([(tc, tile)]);
            one.write_region(part, &data);
            one.take_tiles(tc.rect())
        };
        let tiles = s.take_tiles(band.rect);
        #[cfg(not(target_arch = "wasm32"))]
        let done: Vec<_> = {
            use rayon::prelude::*;
            tiles.into_par_iter().flat_map_iter(write).collect()
        };
        #[cfg(target_arch = "wasm32")]
        let done = tiles.into_iter().flat_map(write);
        s.put_tiles(done);
        Ok(())
    });
    s.prune();
    s
}

/// Composite the full canvas.
pub fn flatten(doc: &Document) -> Buffer {
    render(doc, doc.bounds())
}

/// Render an arbitrary subset: a single layer (e.g. for thumbnails), isolated.
pub fn render_layer(layer: &Layer, rect: Rect) -> Buffer {
    let mut buf = Buffer::transparent(rect);
    let patterns = pattern::PreparedPatterns::new(&[], pattern::PREPARED_PATTERN_BYTES);
    let Ok(()) = composite_stack(
        std::slice::from_ref(layer),
        &mut buf,
        &Ctx {
            alloc: &InfallibleBufferAlloc,
            isolated_contents: Vec::new(),
            #[cfg(test)]
            layer_visits: Default::default(),
            #[cfg(test)]
            memo_stats: Default::default(),
            roots: std::slice::from_ref(layer),
            document: None,
            backdrop_key: layers_identity(std::slice::from_ref(layer)),
            suppress_adjustments: false,
            counterfactual_root: None,
            capture: None,
            canvas: rect,
            transfer: adjust::Transfer::Srgb,
            light: photocraft_doc::GlobalLight::default(),
            patterns: &patterns,
            paint_key: Ctx::paint_key(&[], photocraft_color::convert::active_cmyk_space().as_ref().map_or(0, |space| space.id)),
            mode: photocraft_color::ColorMode::Rgb,
            depth: photocraft_color::SampleType::F32,
            vector_masks: RenderVectorMasks::default(),
            fx_maps: Default::default(),
        },
    );
    buf
}

/// Documents above this many pixels get thumbnails from a proxy (see [`proxy`]) when that is
/// faithful; smaller ones are reduced from the exact composite.
pub const PROXY_THUMBNAIL_PIXELS: u64 = 16 << 20;

/// Downscaled RGBA8 render of the document (area-averaged) for thumbnails, navigators and
/// histograms, at most `max_side` pixels on its longer side. Large documents are reduced from a
/// downsampled proxy (about twice the thumbnail's size), so a thumbnail of a 200 MP document
/// costs milliseconds and no full-size composite; the rest stream the exact composite in bands.
pub fn thumbnail(doc: &Document, max_side: u32) -> Rgba8Image {
    thumbnail_buffer(doc, max_side).to_rgba8()
}

/// [`thumbnail`] as straight-alpha floats (for callers that colour-convert it first).
pub fn thumbnail_buffer(doc: &Document, max_side: u32) -> Buffer {
    let b = doc.bounds();
    let longest = b.width().max(b.height()).max(1);
    let scale = (max_side as f32 / longest as f32).min(1.0);
    let w = ((b.width() as f32 * scale).round() as u32).max(1);
    let h = ((b.height() as f32 * scale).round() as u32).max(1);
    let k = longest / max_side.max(1).saturating_mul(2);
    if k >= 2 && doc.size.area() > PROXY_THUMBNAIL_PIXELS && proxy::proxy_faithful(doc) {
        render_reduced(&proxy::proxy_document(doc, k), w, h)
    } else {
        render_reduced(doc, w, h)
    }
}

/// The document's composite area-averaged (premultiplied) down to `w`×`h` (clamped to the
/// document size), rendered in bands so no full-size composite is held.
pub fn render_reduced(doc: &Document, w: u32, h: u32) -> Buffer {
    render_reduced_in_bands(doc, w, h, None, 0)
}

/// The part of [`render_reduced`]`(doc, w, h)` that a change to `damage` (document pixels) can
/// affect: the output pixels whose source areas meet it, rendered from just those areas, with the
/// same values the whole reduction gives them. The buffer's rect is in output pixels (empty when
/// `damage` misses the document), so a reduced canvas texture can update only what a stroke touched.
pub fn render_reduced_damage(doc: &Document, w: u32, h: u32, damage: Rect) -> Buffer {
    render_reduced_in_bands(doc, w, h, Some(damage), 0)
}

/// [`render_reduced`] (or, with `damage`, [`render_reduced_damage`]) with an explicit band height
/// (see [`render_bands`]).
fn render_reduced_in_bands(doc: &Document, w: u32, h: u32, damage: Option<Rect>, band_rows: i32) -> Buffer {
    let b = doc.bounds();
    let (fw, fh) = (b.width() as usize, b.height() as usize);
    let (w, h) = (w.clamp(1, b.width().max(1)) as usize, h.clamp(1, b.height().max(1)) as usize);
    let full = Rect::from_xywh(0, 0, w as u32, h as u32);
    if fw == 0 || fh == 0 {
        return Buffer::transparent(if damage.is_some() { Rect::EMPTY } else { full });
    }
    // Output column / row of each document column / row: output pixel t covers [t·f/n, (t+1)·f/n).
    let span = |t: usize, f: usize, n: usize| (t * f / n, ((t + 1) * f / n).max(t * f / n + 1).min(f));
    // The output pixel whose span holds document column / row `x` (spans are contiguous: n <= f).
    let cell = |x: usize, f: usize, n: usize| ((x + 1) * n).saturating_sub(1) / f;
    // Output pixels to produce and the document area they cover.
    let out = match damage {
        None => full,
        Some(d) => {
            let d = d.intersect(&b);
            if d.is_empty() {
                return Buffer::transparent(Rect::EMPTY);
            }
            let (x0, x1) = ((d.x0 - b.x0) as usize, (d.x1 - b.x0) as usize);
            let (y0, y1) = ((d.y0 - b.y0) as usize, (d.y1 - b.y0) as usize);
            Rect::new(cell(x0, fw, w) as i32, cell(y0, fh, h) as i32, cell(x1 - 1, fw, w) as i32 + 1, cell(y1 - 1, fh, h) as i32 + 1)
        }
    };
    let (ox0, oy0, ow, oh) = (out.x0 as usize, out.y0 as usize, out.width() as usize, out.height() as usize);
    let (sx0, sx1) = (span(ox0, fw, w).0, span(ox0 + ow - 1, fw, w).1);
    let (sy0, sy1) = (span(oy0, fh, h).0, span(oy0 + oh - 1, fh, h).1);
    let src = Rect::new(b.x0 + sx0 as i32, b.y0 + sy0 as i32, b.x0 + sx1 as i32, b.y0 + sy1 as i32);
    if (w, h) == (fw, fh) {
        let mut px = render(doc, src);
        px.rect = out;
        return px;
    }
    let map = |f: usize, n: usize| {
        let mut m = vec![0u32; f];
        for t in 0..n {
            let (a, z) = span(t, f, n);
            m[a..z].fill(t as u32);
        }
        m
    };
    let (cols, rows) = (map(fw, w), map(fh, h));
    let cols = &cols[sx0..sx1];
    let mut acc = vec![[0.0f32; 4]; ow * oh];
    let ok: Result<(), ()> = render_bands(doc, src, band_rows, |band| {
        let (by0, by1) = ((band.rect.y0 - b.y0) as usize, (band.rect.y1 - b.y0) as usize);
        let (t0, t1) = (rows[by0] as usize, rows[by1 - 1] as usize + 1);
        let sw = sx1 - sx0;
        // Each output row sums its source rows in this band (in order, top to bottom).
        let sum_row = |t: usize, out: &mut [[f32; 4]]| {
            let (a, z) = span(t, fh, h);
            for y in a.max(by0)..z.min(by1) {
                let src = &band.px[(y - by0) * sw..(y - by0 + 1) * sw];
                for (p, &c) in src.iter().zip(cols) {
                    let o = &mut out[c as usize - ox0];
                    for i in 0..3 {
                        o[i] += p[i] * p[3];
                    }
                    o[3] += p[3];
                }
            }
        };
        let part = &mut acc[(t0 - oy0) * ow..(t1 - oy0) * ow];
        #[cfg(not(target_arch = "wasm32"))]
        {
            use rayon::prelude::*;
            part.par_chunks_mut(ow).enumerate().for_each(|(i, out)| sum_row(t0 + i, out));
        }
        #[cfg(target_arch = "wasm32")]
        for (i, out) in part.chunks_mut(ow).enumerate() {
            sum_row(t0 + i, out);
        }
        Ok(())
    });
    debug_assert!(ok.is_ok());
    for (i, p) in acc.iter_mut().enumerate() {
        let ((x0, x1), (y0, y1)) = (span(ox0 + i % ow, fw, w), span(oy0 + i / ow, fh, h));
        let n = ((y1 - y0) * (x1 - x0)).max(1) as f32;
        let a = p[3];
        *p = if a > 0.0 { [p[0] / a, p[1] / a, p[2] / a, a / n] } else { [0.0; 4] };
    }
    Buffer { rect: out, px: acc }
}

type VectorMaskSlot = std::sync::Arc<std::sync::OnceLock<photocraft_vector::CompiledVectorMask>>;

#[derive(Default)]
struct RenderVectorMasks {
    /// Compiled masks by content (upstream f586e713, #4426). A caller passing a temporary clone
    /// would make an address useless as a key: a dropped clone's address is reused by the next
    /// one, and a later layer would receive an earlier layer's compiled mask.
    masks: std::sync::Mutex<Vec<(photocraft_doc::VectorMask, VectorMaskSlot)>>,
}

impl RenderVectorMasks {
    fn values(&self, mask: &photocraft_doc::VectorMask, rect: Rect) -> Vec<f32> {
        let slot = {
            let mut masks = self.masks.lock().unwrap_or_else(|e| e.into_inner());
            match masks.iter().find(|(m, _)| m == mask) {
                Some((_, slot)) => slot.clone(),
                None => {
                    let slot = VectorMaskSlot::default();
                    masks.push((mask.clone(), slot.clone()));
                    slot
                }
            }
        };
        // Compilation is sequential. Rendering can enter Rayon and must happen after
        // initialization, so waiting tiles cannot re-enter a slot still being built.
        let compiled = slot.get_or_init(|| photocraft_vector::CompiledVectorMask::new(mask));
        compiled.render(rect)
    }
}

#[derive(Clone)]
struct BackdropCapture {
    target: photocraft_doc::LayerId,
    value: std::sync::Arc<std::sync::Mutex<Option<Buffer>>>,
}
type IsolatedContentMemo = std::sync::Arc<std::sync::Mutex<Option<IsolatedContent>>>;
struct IsolatedContent {
    key: (u64, [i32; 4]),
    nodes: usize,
    buffer: std::sync::Arc<MemoBuffer>,
    #[cfg(test)]
    stats: std::sync::Arc<MemoStats>,
}
struct MemoBuffer {
    buffer: Buffer,
    #[cfg(test)]
    stats: std::sync::Arc<MemoStats>,
}
#[cfg(test)]
#[derive(Default)]
struct MemoStats {
    live: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    bytes: std::sync::atomic::AtomicUsize,
    peak_bytes: std::sync::atomic::AtomicUsize,
}
#[cfg(test)]
impl Drop for IsolatedContent {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.stats.live.fetch_sub(1, Relaxed);
    }
}
#[cfg(test)]
impl Drop for MemoBuffer {
    fn drop(&mut self) {
        self.stats.bytes.fetch_sub(self.buffer.px.len() * std::mem::size_of::<[f32; 4]>(), std::sync::atomic::Ordering::Relaxed);
    }
}
/// Rendering context shared down the tree.
struct Ctx<'a, A = InfallibleBufferAlloc> {
    alloc: &'a A,
    // One heavy isolated subtree per paired scope, never retained across tiles.
    isolated_contents: Vec<IsolatedContentMemo>,
    #[cfg(test)]
    layer_visits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    memo_stats: std::sync::Arc<MemoStats>,
    roots: &'a [Layer],
    document: Option<&'a Document>,
    backdrop_key: u64,
    suppress_adjustments: bool,
    counterfactual_root: Option<photocraft_doc::LayerId>,
    capture: Option<BackdropCapture>,
    /// Document canvas: fill layers and gradients are laid out relative to it, never to the render rect.
    canvas: Rect,
    /// Tone transfer used by adjustments that work in linear light.
    transfer: adjust::Transfer,
    /// Global light for layer effects.
    light: photocraft_doc::GlobalLight,
    /// Prepared document patterns, shared across all tiles and bands of this render call.
    patterns: &'a pattern::PreparedPatterns<'a>,
    /// Pattern pixels and CMYK conversion context affecting cached effect maps.
    paint_key: u64,
    /// The document's colour mode (channel restrictions name its channels).
    mode: photocraft_color::ColorMode,
    depth: photocraft_color::SampleType,
    vector_masks: RenderVectorMasks,
    /// Effect maps used by this render, by cache key: built before the parallel tiles (see
    /// [`prepare_effects`]) and held for the whole render, so eviction can't force a rebuild.
    fx_maps: std::sync::Mutex<std::collections::HashMap<u64, std::sync::Arc<effects::FxMaps>>>,
}

impl<'a, A: BufferAlloc> Ctx<'a, A> {
    fn derived(&self, suppress_adjustments: bool, capture: Option<BackdropCapture>) -> Ctx<'_, A> {
        Ctx {
            alloc: self.alloc,
            isolated_contents: self.isolated_contents.clone(),
            #[cfg(test)]
            layer_visits: self.layer_visits.clone(),
            #[cfg(test)]
            memo_stats: self.memo_stats.clone(),
            roots: self.roots,
            document: self.document,
            backdrop_key: self.backdrop_key,
            suppress_adjustments,
            counterfactual_root: self.counterfactual_root,
            capture,
            canvas: self.canvas,
            transfer: self.transfer,
            light: self.light,
            patterns: self.patterns,
            paint_key: self.paint_key,
            mode: self.mode,
            depth: self.depth,
            vector_masks: RenderVectorMasks::default(),
            fx_maps: Default::default(),
        }
    }
    fn capture_done(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| capture.value.lock().unwrap_or_else(|e| e.into_inner()).is_some())
    }
    fn capture_before(&self, layer: &Layer, backdrop: &Buffer, clipped: bool) -> Result<bool, A::Error> {
        let Some(capture) = self.capture.as_ref().filter(|c| c.target == layer.id) else { return Ok(false) };
        let value = if clipped { self.alloc.opaque_copy(backdrop)? } else { self.alloc.copy(backdrop)? };
        *capture.value.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        Ok(true)
    }
    fn backdrop_for(&self, layer: &Layer, rect: Rect) -> Result<Buffer, A::Error> {
        let capture = BackdropCapture { target: layer.id, value: Default::default() };
        let replay = self.derived(false, Some(capture.clone()));
        let mut backdrop = match self.document {
            Some(doc) => multichannel::backdrop(doc, rect, self.alloc)?,
            None => self.alloc.transparent(rect)?,
        };
        // Replay only the actual prefix: capture hooks stop every active stack
        // before the target's own operation, including nested/clipped groups.
        composite_stack(self.roots, &mut backdrop, &replay)?;
        let captured = capture.value.lock().unwrap_or_else(|e| e.into_inner()).take();
        captured.map_or_else(|| self.alloc.transparent(rect), Ok)
    }

    fn with_alloc(doc: &'a Document, patterns: &'a pattern::PreparedPatterns<'a>, alloc: &'a A) -> Self {
        Self {
            alloc,
            isolated_contents: Vec::new(),
            #[cfg(test)]
            layer_visits: Default::default(),
            #[cfg(test)]
            memo_stats: Default::default(),
            roots: &doc.layers,
            document: Some(doc),
            backdrop_key: layers_identity(&doc.layers),
            suppress_adjustments: false,
            counterfactual_root: None,
            capture: None,
            canvas: doc.bounds(),
            transfer: adjust::Transfer::for_document(doc.mode, doc.depth),
            light: doc.global_light,
            patterns,
            paint_key: Ctx::paint_key(patterns.source(), cmyk_space(doc).as_ref().map_or(0, |space| space.id)),
            mode: doc.mode,
            depth: doc.depth,
            vector_masks: RenderVectorMasks::default(),
            fx_maps: Default::default(),
        }
    }
}

impl<'a> Ctx<'a> {
    fn paint_key(patterns: &[Pattern], cmyk: u64) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut key = std::collections::hash_map::DefaultHasher::new();
        cmyk.hash(&mut key);
        // Compute once per render context, not once per layer or tile. Order matters
        // because duplicate pattern names resolve to the first matching entry.
        for p in patterns {
            (&p.id, &p.name, p.width, p.height, p.surface.revision()).hash(&mut key);
        }
        key.finish()
    }

    fn for_doc(doc: &'a Document, patterns: &'a pattern::PreparedPatterns<'a>) -> Self {
        Self::with_alloc(doc, patterns, &InfallibleBufferAlloc)
    }
}

/// Deepest group nesting [`prepare_effects`] walks (deeper layers build their maps on demand).
const PREPARE_DEPTH: u32 = 64;

/// Build the effect maps of every visible layer in `layers` (groups included) that can reach
/// `rect` before tiles render in parallel, layers concurrently on native targets, each build
/// inside `setting` (the tiles' thread-local colour setting). Tiles then only read finished maps:
/// none builds one while others need it (#276), and none duplicates another's build. Builds never
/// wait on each other (`cached_effect_maps`), so building them in parallel can't deadlock.
fn prepare_effects<A: BufferAlloc>(
    layers: &[Layer],
    rect: Rect,
    cx: &Ctx<A>,
    setting: impl Fn(&mut dyn FnMut() -> Result<(), A::Error>) -> Result<(), A::Error> + Sync,
) -> Result<(), A::Error> {
    let mut todo = Vec::new();
    effect_layers(layers, rect, 0, &mut todo);
    let build = |l: &&Layer| setting(&mut || effect_maps(l, cx).map(|_| ()));
    #[cfg(not(target_arch = "wasm32"))]
    if todo.len() > 1 {
        use rayon::prelude::*;
        return todo.par_iter().try_for_each(build);
    }
    todo.iter().try_for_each(build)
}

/// The visible layers of `layers` (groups included) with effects that can reach `rect`.
fn effect_layers<'l>(layers: &'l [Layer], rect: Rect, depth: u32, out: &mut Vec<&'l Layer>) {
    let mut base_visible = true;
    for l in layers {
        if !l.clipped {
            base_visible = l.visible;
        }
        // A clipping group is drawn only when its base is.
        if !l.visible || !base_visible {
            continue;
        }
        if effects::has_effects(l) && !empty_in(l, rect) {
            out.push(l);
        }
        if let LayerContent::Group(g) = &l.content
            && depth < PREPARE_DEPTH
        {
            effect_layers(&g.children, rect, depth + 1, out);
        }
    }
}

/// Composite a sibling list (bottom→top) onto `backdrop`.
fn composite_stack<A: BufferAlloc>(layers: &[Layer], backdrop: &mut Buffer, cx: &Ctx<A>) -> Result<(), A::Error> {
    composite_stack_covered(layers, backdrop, cx, None)
}
fn composite_stack_covered<A: BufferAlloc>(layers: &[Layer], backdrop: &mut Buffer, cx: &Ctx<A>, mut coverage: Option<&mut [f32]>) -> Result<(), A::Error> {
    let mut i = 0;
    while i < layers.len() {
        if cx.capture_done() {
            return Ok(());
        }
        let base = &layers[i];
        // Collect the clipping group: following layers with `clipped = true`.
        let mut j = i + 1;
        while j < layers.len() && layers[j].clipped && !base.clipped {
            j += 1;
        }
        let clipped = &layers[i + 1..j];
        if base.visible {
            composite_layer_covered(base, clipped, backdrop, cx, coverage.as_deref_mut())?;
            if let (LayerContent::Adjustment(_), Some(q)) = (&base.content, adjustment_quantum(cx.depth)) {
                quantize(backdrop, q);
            }
        }
        i = j.max(i + 1);
    }
    Ok(())
}

/// Steps per unit of an integer document's samples: Photoshop applies adjustment layers to
/// buffers of the document's depth (8-bit: 255 levels, 16-bit: 32768), so their result is
/// rounded there; a steep curve then amplifies the rounding of its input exactly as in
/// Photoshop (psd-tools adjustment_nested_composition_4: 9.6 → 5.1 % of pixels off;
/// exposure_grayscale passes). Blends stay in float (quantising them too made other files
/// worse).
pub fn adjustment_quantum(depth: photocraft_color::SampleType) -> Option<f32> {
    match depth {
        photocraft_color::SampleType::U8 => Some(255.0),
        photocraft_color::SampleType::U16 => Some(32768.0),
        photocraft_color::SampleType::F32 => None,
    }
}

fn quantize(b: &mut Buffer, q: f32) {
    for p in &mut b.px {
        for v in p.iter_mut() {
            *v = (*v * q + 0.5).floor() / q;
        }
    }
}

/// Deterministic hash for Dissolve (document-coordinate based, so it is stable under tiling).
#[inline]
fn dissolve_noise(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ 0x9e37_79b9;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    (h & 0xffff) as f32 / 65536.0
}

/// Where a layer's effects take their shape from: [`layer_bounds`], except that a group's
/// children count with their own effects (a child's outside stroke shapes the group's drop
/// shadow and must not be cut off at the child's pixels; upstream 980cf05b, #3274).
pub fn effect_source_bounds(layer: &Layer, canvas: Rect) -> Rect {
    match &layer.content {
        LayerContent::Group(g) if g.artboard.is_none() => g.children.iter().filter(|c| c.visible).fold(Rect::EMPTY, |acc, c| {
            let m = if effects::has_effects(c) { effects::margin(c) } else { 0 };
            let b = effect_source_bounds(c, canvas);
            let b = if b.is_empty() { b } else { b.inflate(m) };
            if b.is_empty() {
                acc
            } else if acc.is_empty() {
                b
            } else {
                acc.union(&b)
            }
        }),
        _ => layer_bounds(layer, canvas),
    }
}

/// Bounds of a layer's own pixels (union over group children; the canvas
/// for fill layers; an artboard's board).
pub fn layer_bounds(layer: &Layer, canvas: Rect) -> Rect {
    match &layer.content {
        LayerContent::Group(g) if g.artboard.is_some() => g.artboard.as_ref().map_or(Rect::EMPTY, |a| a.rect),
        LayerContent::Group(g) => g.children.iter().filter(|c| c.visible).fold(Rect::EMPTY, |acc, c| {
            let b = layer_bounds(c, canvas);
            if b.is_empty() {
                acc
            } else if acc.is_empty() {
                b
            } else {
                acc.union(&b)
            }
        }),
        LayerContent::Fill(_) => canvas,
        _ => {
            let b = layer.surface().map_or(Rect::EMPTY, bounds::content_bounds);
            let b = if let LayerContent::Shape(shape) = &layer.content {
                let vector = shape_bounds(shape).map_or(Rect::EMPTY, |r| r.intersect(&canvas));
                if b.is_empty() {
                    vector
                } else if vector.is_empty() {
                    b
                } else {
                    b.union(&vector)
                }
            } else {
                b
            };
            // Effects follow a filled shape's outline, also where its fill is transparent.
            match effect_outline(layer).and_then(|_| paint_bounds(layer)).filter(|_| effects::has_effects(layer)) {
                Some(p) if !b.is_empty() => b.union(&p),
                Some(p) => p,
                None => b,
            }
        }
    }
}

/// The path a shape layer's effects are shaped by: its fill path. Photoshop builds a filled
/// shape's layer effects from its vector outline, not from its pixels: a stroke runs along the
/// whole path even where a gradient fill fades out (psd-tools stroke-effects). `None` for other
/// layers, shapes without fill, empty and inverted paths, and shapes whose vector stroke reaches
/// past the path (their pixels give the outline: psd-tools double-stroke-effects).
pub fn effect_outline(layer: &Layer) -> Option<&photocraft_doc::vector::Path> {
    if !shape_split::uses_legacy_outline(layer) {
        return None;
    }
    let LayerContent::Shape(sh) = &layer.content else { return None };
    let stroke_inside = sh.stroke.as_ref().is_none_or(|s| s.width <= 0.0 || s.align == photocraft_doc::vector::StrokeAlign::Inside);
    (sh.fill.is_some() && stroke_inside && !sh.path.is_empty() && !sh.path.inverted).then_some(&sh.path)
}

/// The shape a layer's effects are built from over `rect` (row-major): its content's alpha
/// (masks applied), completed for shapes with an [`effect_outline`] by the outline's coverage
/// where the fill is see-through. With `l` the alpha and `f` the fill's own opacity (the largest
/// alpha around), the shape is `l + (1 - f) × coverage`: Photoshop's own rasterization where the
/// fill is opaque (it can differ from ours by a fraction of a pixel: psd-tools shape-fx2), the
/// path where the fill fades out (psd-tools stroke-effects).
fn effect_shape<A: BufferAlloc>(layer: &Layer, rect: Rect, cx: &Ctx<A>) -> Result<Vec<f32>, A::Error> {
    let n = rect.width() as usize * rect.height() as usize;
    if let Some(group) = pdf_group::non_isolated(layer) {
        let backdrop = cx.backdrop_for(layer, rect)?;
        return Ok(pdf_group::prepare(layer, group, &backdrop, cx)?.actual_shape);
    }
    let Some(path) = effect_outline(layer).filter(|_| n > 0) else {
        return Ok(render_content(layer, rect, cx)?.map(|b| b.px.iter().map(|p| p[3]).collect()).unwrap_or_else(|| vec![0.0; n]));
    };
    // Unmasked: the masks scale the shape, they aren't the fill's transparency.
    let a: Vec<f32> = match layer.surface() {
        Some(s) => surface_to_buffer_with(s, rect, cx.alloc)?.px.iter().map(|p| p[3]).collect(),
        None => vec![0.0; n],
    };
    let cov = photocraft_vector::path_coverage(path, rect);
    let mv = mask_vals(layer, rect, cx);
    let (w, h) = (rect.width() as usize, rect.height() as usize);
    let mut out = vec![0.0; n];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            // A pixel the outline covers is inside, whatever the fill's opacity.
            let v = if cov[i] >= 1.0 - 1e-3 {
                1.0
            } else {
                let mut f = 0.0f32;
                for yy in y.saturating_sub(1)..(y + 2).min(h) {
                    for xx in x.saturating_sub(1)..(x + 2).min(w) {
                        f = f.max(a[yy * w + xx]);
                    }
                }
                (a[i] + (1.0 - f.min(1.0)) * cov[i]).clamp(0.0, 1.0)
            };
            out[i] = v * mask_k(&mv, i);
        }
    }
    Ok(out)
}

/// Cached shape pixels retain the native shape's ordinary stroke-effect behavior.
pub fn vector_effects(layer: &Layer) -> bool {
    matches!(layer.content, LayerContent::Shape(_)) || layer_cache_kind(layer) == Some(CacheKind::Shape)
}

/// The frame layer-effect gradients and linked patterns are laid out in, when it isn't the
/// layer's pixel bounds: a shape layer's path bounds, truncated to whole pixels. Its rendered
/// pixels can extend past the path (transparent anti-aliasing margin), which Photoshop ignores:
/// psd-tools shape-fx2's 45° overlay spans the 0.92–29.61 path as 0–29 (29 px, centred at 14.5),
/// not the 32 px of pixels.
pub fn paint_bounds(layer: &Layer) -> Option<Rect> {
    let LayerContent::Shape(sh) = &layer.content else { return vector_cache::cache_paint_bounds(layer) };
    let (x0, y0, x1, y1) = sh.path.control_bounds()?;
    let r = Rect::new(x0.floor() as i32, y0.floor() as i32, x1.floor() as i32, y1.floor() as i32);
    (!r.is_empty()).then_some(r)
}

/// The bounding box of a shape layer's vector content: its path control bounds plus stroke width.
pub fn shape_bounds(sh: &photocraft_doc::ShapeLayer) -> Option<Rect> {
    if sh.fill.is_none() && sh.stroke.as_ref().is_none_or(|s| s.width <= 0.0 || s.opacity <= 0.0) {
        return None;
    }
    let (x0, y0, x1, y1) = sh.path.control_bounds()?;
    let stroke_margin = sh.stroke.as_ref().filter(|s| s.opacity > 0.0).map_or(0.0, |s| s.width.ceil()) as i32;
    let r = Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32).inflate(stroke_margin);
    (!r.is_empty()).then_some(r)
}

/// The layer's effective mask over `rect` (row-major), read once per tile: the pixel mask
/// times the rasterized vector mask.
fn mask_vals<A>(layer: &Layer, rect: Rect, cx: &Ctx<A>) -> Option<Vec<f32>> {
    // Feathers blur across tiles: read the cached, canvas-wide combined mask.
    if masks::has_feather(layer)
        && let Some(s) = masks::combined_mask(layer, cx.canvas)
    {
        let mut v = Vec::new();
        s.read_region_into(rect, &mut v);
        return Some(v);
    }
    let vector = layer.vector_mask.as_ref().map(|vm| cx.vector_masks.values(vm, rect));
    let Some(m) = layer.mask.as_ref() else { return vector };
    let mut v = Vec::new();
    m.values_into(rect, &mut v);
    if let Some(vm) = vector {
        for (a, b) in v.iter_mut().zip(vm) {
            *a *= b;
        }
    }
    Some(v)
}

#[inline]
fn mask_k(m: &Option<Vec<f32>>, i: usize) -> f32 {
    m.as_ref().map_or(1.0, |v| v[i])
}

/// Render a layer's own content (no blending into the backdrop yet) into an isolated buffer.
/// Returns None for layers that operate on the backdrop (adjustments, pass-through groups).
fn render_content<A: BufferAlloc>(layer: &Layer, rect: Rect, cx: &Ctx<A>) -> Result<Option<Buffer>, A::Error> {
    fn contains(layer: &Layer, id: photocraft_doc::LayerId) -> bool {
        layer.id == id || matches!(&layer.content, LayerContent::Group(g) if g.children.iter().any(|l| contains(l, id)))
    }
    // Content rendering establishes an isolated boundary: suppression outside
    // it cannot change its pixels. Share that work between actual/counterfactual
    // passes, unless a capture or suppression anchor needs to execute inside it.
    let eligible = matches!(layer.content, LayerContent::Group(_))
        && !cx.capture.as_ref().is_some_and(|c| contains(layer, c.target))
        && !cx.counterfactual_root.is_some_and(|id| contains(layer, id));
    let memos = if eligible { cx.isolated_contents.as_slice() } else { &[] };
    let key = (!memos.is_empty()).then(|| (layers_identity(std::slice::from_ref(layer)), [rect.x0, rect.y0, rect.x1, rect.y1]));
    if let Some(key) = key {
        for memo in memos.iter().rev() {
            if let Some(entry) = memo.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|entry| entry.key == key) {
                return Ok(Some(cx.alloc.copy(&entry.buffer.buffer)?));
            }
        }
    }
    let mut buf = match &layer.content {
        LayerContent::Group(g) => {
            if let Some(buffer) = mosaic::render_with(layer, rect, 1.0, cx.alloc)? {
                buffer
            } else {
                let mut b = cx.alloc.transparent(rect)?;
                // The caller memo chain is captured above. Start a fresh
                // chain inside this isolation boundary and publish its complete
                // result back to every caller pair after rendering.
                let local = (cx.suppress_adjustments || !cx.isolated_contents.is_empty()).then(|| {
                    let mut local = cx.derived(false, cx.capture.clone());
                    local.isolated_contents.clear();
                    local
                });
                composite_stack(&g.children, &mut b, local.as_ref().unwrap_or(cx))?;
                b
            }
        }
        LayerContent::Fill(f) => match &layer.fill_cache {
            // Photoshop's own rendering, valid while the fill is unchanged.
            Some(c) if c.fill == *f => surface_to_buffer_with(&c.surface, rect, cx.alloc)?,
            _ => render_fill_with(f, rect, fill_frame(layer, cx.canvas), cx.patterns, cx.alloc)?,
        },
        LayerContent::Adjustment(_) => return Ok(None),
        _ => match layer.surface() {
            Some(s) => surface_to_buffer_with(s, rect, cx.alloc)?,
            None => cx.alloc.transparent(rect)?,
        },
    };
    if let Some(m) = mask_vals(layer, rect, cx) {
        for (p, k) in buf.px.iter_mut().zip(&m) {
            p[3] *= k;
        }
    }
    if let Some(key) = key {
        fn nodes(layer: &Layer) -> usize {
            1 + layer.children().map_or(0, |children| children.iter().map(nodes).sum::<usize>())
        }
        let nodes = nodes(layer);
        let mut shared: Option<std::sync::Arc<MemoBuffer>> = None;
        for memo in memos {
            let mut slot = memo.lock().unwrap_or_else(|e| e.into_inner());
            // Retain one heaviest subtree per active pair, publishing through
            // all intervening nonisolated scopes. Cheap siblings cannot evict
            // the heavy chain. Shared pixels cost at most one region per pair,
            // independent of sibling width.
            if slot.as_ref().is_none_or(|entry| nodes > entry.nodes) {
                *slot = None;
                let buffer = match &shared {
                    Some(buffer) => buffer.clone(),
                    None => {
                        let copy = cx.alloc.copy(&buf)?;
                        #[cfg(test)]
                        {
                            use std::sync::atomic::Ordering::Relaxed;
                            let bytes = buf.px.len() * std::mem::size_of::<[f32; 4]>();
                            let bytes = cx.memo_stats.bytes.fetch_add(bytes, Relaxed) + bytes;
                            cx.memo_stats.peak_bytes.fetch_max(bytes, Relaxed);
                        }
                        let buffer = std::sync::Arc::new(MemoBuffer {
                            buffer: copy,
                            #[cfg(test)]
                            stats: cx.memo_stats.clone(),
                        });
                        shared = Some(buffer.clone());
                        buffer
                    }
                };
                #[cfg(test)]
                {
                    use std::sync::atomic::Ordering::Relaxed;
                    let live = cx.memo_stats.live.fetch_add(1, Relaxed) + 1;
                    cx.memo_stats.peak.fetch_max(live, Relaxed);
                }
                *slot = Some(IsolatedContent {
                    key,
                    nodes,
                    buffer,
                    #[cfg(test)]
                    stats: cx.memo_stats.clone(),
                });
            }
        }
    }
    Ok(Some(buf))
}

/// The shape `layer`'s effect maps are built from over `rect` (row-major; for the GPU
/// compositor): its content's alpha (masks applied), joined with the [`effect_outline`] of a
/// filled shape. Zero for adjustment layers.
///
/// See also [`stroke_frame`].
pub fn layer_shape(doc: &Document, layer: &Layer, rect: Rect) -> Vec<f32> {
    let patterns = pattern::PreparedPatterns::new(&doc.patterns, pattern::PREPARED_PATTERN_BYTES);
    let cx = Ctx::for_doc(doc, &patterns);
    let Ok(shape) = effect_shape(layer, rect, &cx);
    shape
}

/// The frame a gradient stroke `st` of `layer` is laid out in (`effects::FxMaps::stroke_frame`),
/// from the layer's cached effect maps; `None` when `st` isn't a gradient stroke of the layer.
/// For the GPU compositor.
pub fn stroke_frame(doc: &Document, layer: &Layer, st: &photocraft_doc::StrokeFx) -> Option<Rect> {
    if !matches!(st.paint, photocraft_doc::FxPaint::Gradient(_)) || !effects::has_effects(layer) {
        return None;
    }
    let patterns = pattern::PreparedPatterns::new(&doc.patterns, pattern::PREPARED_PATTERN_BYTES);
    let cx = Ctx::for_doc(doc, &patterns);
    let Ok(maps) = effect_maps(layer, &cx);
    maps.stroke_frame(st)
}

pub fn surface_to_buffer(s: &Surface, rect: Rect) -> Buffer {
    let Ok(buffer) = surface_to_buffer_with(s, rect, &InfallibleBufferAlloc);
    buffer
}

fn surface_to_buffer_with<A: BufferAlloc>(s: &Surface, rect: Rect, alloc: &A) -> Result<Buffer, A::Error> {
    let mut buffer = alloc.transparent(rect)?;
    s.read_rgba_into(rect, &mut buffer.px);
    Ok(buffer)
}

/// The frame a fill layer's gradient is laid out in ("Align with layer", Photoshop's default):
/// the layer's bounds, i.e. the area its masks reveal: a hide-all pixel mask's painted area, or
/// the vector mask's path; otherwise the canvas.
pub fn fill_frame(layer: &Layer, canvas: Rect) -> Rect {
    let mut frame = canvas;
    // "Align with layer" off: the canvas (the Gradient tool's live gradients).
    if let LayerContent::Fill(Fill::Gradient { align: false, .. }) = &layer.content {
        return frame;
    }
    if let Some(m) = &layer.mask
        && m.enabled
        && m.surface.default_pixel().first().is_some_and(|v| *v <= 0.0)
    {
        let b = bounds::content_bounds(&m.surface).intersect(&canvas);
        if !b.is_empty() {
            frame = b;
        }
    }
    if let Some(vm) = &layer.vector_mask
        && vm.enabled
        && !vm.path.inverted
        && let Some((x0, y0, x1, y1)) = vm.path.control_bounds()
    {
        let b = Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32).intersect(&frame);
        if !b.is_empty() {
            frame = b;
        }
    }
    frame
}

/// A fill layer's content over `canvas`, laid out in the frame its masks give it (as the
/// compositor does) but without applying the masks: the pixels a PSD fill layer stores.
pub fn render_fill_content(layer: &Layer, f: &Fill, canvas: Rect, patterns: &[Pattern]) -> Buffer {
    let prepared = pattern::PreparedPatterns::new(patterns, pattern::PREPARED_PATTERN_BYTES);
    render_fill(f, canvas, fill_frame(layer, canvas), &prepared)
}

fn render_fill(f: &Fill, rect: Rect, canvas: Rect, patterns: &pattern::PreparedPatterns<'_>) -> Buffer {
    let Ok(buffer) = render_fill_with(f, rect, canvas, patterns, &InfallibleBufferAlloc);
    buffer
}

fn render_fill_with<A: BufferAlloc>(f: &Fill, rect: Rect, canvas: Rect, patterns: &pattern::PreparedPatterns<'_>, alloc: &A) -> Result<Buffer, A::Error> {
    match f {
        Fill::Solid(c) => {
            let rgb = c.to_rgb();
            alloc.filled(rect, [rgb[0], rgb[1], rgb[2], c.alpha])
        }
        // Gradient geometry relative to the layer's frame, independent of the render rect.
        Fill::Gradient { .. } => {
            let mut buffer = alloc.transparent(rect)?;
            gradient_fill::render_into(f, rect, canvas, &mut buffer.px);
            Ok(buffer)
        }
        // Laid out from the layer's frame when linked; transparent if the pattern is missing.
        Fill::Pattern { name, scale, id, angle, link, phase } => {
            let mut buffer = alloc.transparent(rect)?;
            if let Some(tile) = patterns.get(id, name) {
                pattern::render_into(&tile, &pattern::Placement::new(canvas, *link, *phase, *scale, *angle), rect, &mut buffer.px);
            }
            Ok(buffer)
        }
    }
}

/// `true` when a pixel-backed layer has nothing to contribute in `rect`:
/// no allocated tiles there, a transparent default, and no effects (which
/// could reach in from outside). Clipped layers depend on the base, so they
/// vanish with it.
fn empty_in(layer: &Layer, rect: Rect) -> bool {
    if effects::has_effects(layer) {
        // Effects reach at most `margin` beyond the layer's pixels (when it is transparent
        // outside them; a group's from its children with their effects): render tiles away from a
        // small text layer skip it entirely.
        let canvas = Rect::new(i32::MIN / 4, i32::MIN / 4, i32::MAX / 4, i32::MAX / 4);
        return transparent_outside(layer) && effect_source_bounds(layer, canvas).inflate(effects::margin(layer)).intersect(&rect).is_empty();
    }
    match &layer.content {
        LayerContent::Raster(_) | LayerContent::Text(_) | LayerContent::Shape(_) | LayerContent::Smart(_) | LayerContent::Symbol(_) => match layer.surface() {
            Some(s) => !s.has_tiles_in(rect) && s.default_pixel().last().is_some_and(|a| *a <= 0.0) && s.format().alpha,
            None => true,
        },
        _ => false,
    }
}

/// Blending Options › Channels as per-channel weights over display RGB (1 = the layer's result,
/// 0 = the backdrop's value kept), or `None` when every channel blends. RGB documents map R, G, B
/// directly and a grayscale document's single channel covers all three; other modes composite in
/// display RGB, where a restriction to their own channels has no exact equivalent, so it is
/// ignored there.
pub fn channel_weights(layer: &Layer, mode: photocraft_color::ColorMode) -> Option<[f32; 3]> {
    use photocraft_color::ColorMode as M;
    let x = layer.excluded_channels;
    if x == 0 {
        return None;
    }
    let keep = |bit: u32| if x & (1 << bit) != 0 { 0.0 } else { 1.0 };
    match mode {
        M::Rgb => Some([keep(0), keep(1), keep(2)]),
        M::Grayscale | M::Duotone => Some([keep(0); 3]),
        _ => None,
    }
    .filter(|w| w != &[1.0; 3])
}

/// Put back the backdrop's values in the channels a layer leaves out (`w` from
/// [`channel_weights`]); alpha stays the layer's result.
fn restore_channels(out: &mut Buffer, before: &Buffer, w: [f32; 3]) {
    for (p, b) in out.px.iter_mut().zip(&before.px) {
        for c in 0..3 {
            p[c] = b[c] + (p[c] - b[c]) * w[c];
        }
    }
}

/// Where `layer`'s composite (its pixels and effects; a group's visible children with theirs) can
/// be non-transparent, or `None` when it may draw anywhere (a surface with an opaque default
/// pixel). Outside it, compositing the layer leaves the backdrop unchanged in every blend mode.
/// Adjustment layers count as empty: they only change pixels already there (which is what an
/// isolated group needs; see [`change_bounds`] for the document-level question).
pub fn composite_bounds(layer: &Layer, canvas: Rect) -> Option<Rect> {
    if !transparent_outside(layer) {
        return None;
    }
    let own = match &layer.content {
        LayerContent::Group(g) if g.artboard.is_none() => {
            let mut acc = Rect::EMPTY;
            for c in g.children.iter().filter(|c| c.visible) {
                let b = composite_bounds(c, canvas)?;
                if !b.is_empty() {
                    acc = if acc.is_empty() { b } else { acc.union(&b) };
                }
            }
            acc
        }
        LayerContent::Adjustment(_) => Rect::EMPTY,
        _ => layer_bounds(layer, canvas),
    };
    if own.is_empty() {
        return Some(Rect::EMPTY);
    }
    let m = if effects::has_effects(layer) { effects::margin(layer) } else { 0 };
    Some(own.inflate(m).intersect(&canvas))
}

/// The document pixels that showing, hiding, moving or restyling `layer` can change, or `None`
/// for anywhere: an adjustment layer (and a pass-through group holding one) reaches everything
/// beneath it. Clipped layers above stay within their base's bounds, so they are covered too;
/// effects of groups around the layer can reach further (callers grow the rect by that reach).
pub fn change_bounds(layer: &Layer, canvas: Rect) -> Option<Rect> {
    fn reaches_below(l: &Layer) -> bool {
        match &l.content {
            // Clipped, it changes only its base's pixels.
            LayerContent::Adjustment(_) => !l.clipped,
            LayerContent::Group(g)
                if g.isolation == photocraft_doc::GroupIsolation::NonIsolated
                    || g.isolation == photocraft_doc::GroupIsolation::Auto && l.blend == BlendMode::PassThrough =>
            {
                g.children.iter().any(reaches_below)
            }
            _ => false,
        }
    }
    if matches!(layer.content, LayerContent::Adjustment(_)) || reaches_below(layer) {
        return None;
    }
    composite_bounds(layer, canvas)
}

/// Whether the layer's content is transparent outside its bounds (every surface it draws from
/// has a transparent default pixel), so its effects can't change pixels beyond its bounds grown
/// by their reach.
pub fn transparent_outside(layer: &Layer) -> bool {
    match &layer.content {
        LayerContent::Group(g) if g.isolation == photocraft_doc::GroupIsolation::NonIsolated && pdf_group::reaching_adjustment(&g.children) => false,
        LayerContent::Group(g) => g.children.iter().filter(|c| c.visible).all(transparent_outside),
        // Fill layers cover the canvas (their bounds); adjustments draw nothing of their own.
        LayerContent::Fill(_) | LayerContent::Adjustment(_) => true,
        _ => layer.surface().is_none_or(|s| s.format().alpha && s.default_pixel().last().is_some_and(|a| *a <= 0.0)),
    }
}

/// Whether `layer` replaces everything beneath it in its stack: a visible, unclipped fill layer
/// in Normal mode at full opacity and fill, without masks, effects, channel restrictions or Blend
/// If, whose fill is opaque everywhere (a solid colour, or a gradient whose colour and opacity
/// stops are all opaque). Normal blending at alpha 1 returns the layer's colour exactly, so the
/// layers below can be skipped (the live Gradient tool's preview recomposites the whole canvas on
/// every pointer move).
pub fn occludes_below(layer: &Layer, mode: photocraft_color::ColorMode) -> bool {
    let LayerContent::Fill(f) = &layer.content else { return false };
    let opaque = match f {
        Fill::Solid(c) => c.alpha >= 1.0,
        Fill::Gradient { stops, opacity_stops, .. } => {
            !stops.is_empty() && stops.iter().all(|(_, c)| c.alpha >= 1.0) && opacity_stops.iter().all(|(_, o)| *o >= 1.0)
        }
        Fill::Pattern { .. } => false,
    };
    // A cached render in use (a PSD's stored fill pixels) may not be opaque.
    let cached = layer.fill_cache.as_ref().is_some_and(|c| c.fill == *f);
    opaque
        && !cached
        && layer.visible
        && !layer.clipped
        && layer.blend == photocraft_color::BlendMode::Normal
        && layer.opacity >= 1.0
        && layer.fill_opacity >= 1.0
        && !layer.mask.as_ref().is_some_and(|m| m.enabled)
        && !layer.vector_mask.as_ref().is_some_and(|m| m.enabled)
        && !effects::has_effects(layer)
        && layer.excluded_channels == 0
        && !blend_if_active(layer, mode)
}

/// Whether Blending Options › Blend If changes how `layer` composites in a `mode` document.
/// RGB documents test Gray and R, G, B; grayscale (and duotone) documents their one channel.
/// Other modes composite in display RGB, where ranges over their own channels have no exact
/// equivalent, so (like channel restrictions) the setting round-trips but isn't applied there.
pub fn blend_if_active(layer: &Layer, mode: photocraft_color::ColorMode) -> bool {
    use photocraft_color::ColorMode as M;
    matches!(mode, M::Rgb | M::Grayscale | M::Duotone) && !layer.blend_if.is_default()
}

/// How much of a pixel shows through `layer`'s Blend If ranges, given the layer's own colour
/// (`this`, `None` where the layer has no content of its own there) and the colour beneath it
/// (`under`, `None` where nothing is beneath). Every range multiplies in.
fn blend_if_weight<A>(layer: &Layer, cx: &Ctx<A>, this: Option<[f32; 4]>, under: Option<[f32; 4]>) -> f32 {
    use photocraft_color::ColorMode as M;
    let bi = &layer.blend_if;
    // 8-bit RGB documents fade split points over both ends (upstream #14855); deeper documents
    // and the one-channel modes (not measured) keep the plain ramp.
    let levels = cx.depth == photocraft_color::SampleType::U8 && cx.mode == M::Rgb;
    let w = |r: photocraft_doc::BlendRange, v: f32| if levels { r.weight_8bit(v) } else { r.weight(v) };
    let mut k = 1.0;
    for (side, px) in [this, under].into_iter().enumerate() {
        let Some(p) = px else { continue };
        let v = |c: usize| p[c].clamp(0.0, 1.0) * 255.0;
        match cx.mode {
            // Gray is the colour channels' luma (Rec. 601 weights), then R, G, B.
            M::Rgb => {
                let gray = li_color::convert::rgb_to_gray([v(0), v(1), v(2)]);
                k *= w(bi.get(0)[side], gray);
                for c in 0..3 {
                    k *= w(bi.get(c + 1)[side], v(c));
                }
            }
            // One channel: the PSD spec marks the composite-gray entry irrelevant here, so the
            // channel's own entry carries the setting; both are honoured.
            _ => k *= w(bi.get(0)[side], v(0)) * w(bi.get(1)[side], v(0)),
        }
        if k <= 0.0 {
            return 0.0;
        }
    }
    k
}

/// Apply `layer`'s Blend If to a finished composite: `out` (the backdrop with the layer drawn)
/// is mixed back towards `before` (the backdrop without it) where the ranges hide the layer.
/// Mixing premultiplied colour by `k` equals compositing the layer at `k` × its alpha, since
/// every blend mode's source-over result is linear in the source alpha.
fn apply_blend_if<A: BufferAlloc>(
    layer: &Layer,
    before: &Buffer,
    out: &mut Buffer,
    cx: &Ctx<A>,
    mut coverage: Option<&mut [f32]>,
    own_override: Option<&Buffer>,
) -> Result<(), A::Error> {
    // "This Layer" is the layer's own colour. An adjustment layer (no content of its own) is
    // judged by its result at full strength, before Opacity and its mask mix it in.
    let isolated = match &layer.content {
        _ if own_override.is_some() => None,
        LayerContent::Adjustment(adj) => {
            let mut result = cx.alloc.copy(before)?;
            adjust::apply_depth_mode(adj, &mut result, cx.transfer, Some(cx.depth), cx.mode);
            Some(result)
        }
        _ => render_content(layer, out.rect, cx)?,
    };
    let own = own_override.or(isolated.as_ref());
    for (i, (p, b)) in out.px.iter_mut().zip(&before.px).enumerate() {
        let this = match own {
            Some(o) => Some(o.px[i]).filter(|q| q[3] > 0.0),
            None => Some(*p),
        };
        let under = Some(*b).filter(|q| q[3] > 0.0);
        let k = blend_if_weight(layer, cx, this, under);
        if let Some(coverage) = coverage.as_deref_mut() {
            coverage[i] *= k;
        }
        if k >= 1.0 {
            continue;
        }
        let a = b[3] + (p[3] - b[3]) * k;
        *p = if a > 0.0 {
            let c = |c: usize| ((b[c] * b[3] + (p[c] * p[3] - b[c] * b[3]) * k) / a).clamp(0.0, 1.0);
            [c(0), c(1), c(2), a]
        } else {
            [0.0; 4]
        };
    }
    Ok(())
}

/// Composite `layer` (plus its clipping group) onto `backdrop`, honouring its channel restrictions
/// and Blend If.
fn composite_layer_covered<A: BufferAlloc>(
    layer: &Layer,
    clipped: &[Layer],
    backdrop: &mut Buffer,
    cx: &Ctx<A>,
    coverage: Option<&mut [f32]>,
) -> Result<(), A::Error> {
    if cx.capture_done() || cx.capture_before(layer, backdrop, false)? {
        return Ok(());
    }
    let mut contribution = coverage.as_ref().map(|_| vec![0.0; backdrop.px.len()]);
    let w = channel_weights(layer, cx.mode);
    let blend_if = blend_if_active(layer, cx.mode);
    let before = if w.is_some() || blend_if { Some(cx.alloc.copy(backdrop)?) } else { None };
    let mut this_layer = None;
    composite_layer_any(layer, clipped, backdrop, cx, contribution.as_deref_mut(), &mut this_layer)?;
    if cx.capture_done() {
        return Ok(());
    }
    if let Some(before) = &before {
        if let Some(w) = w {
            restore_channels(backdrop, before, w);
        }
        if blend_if {
            apply_blend_if(layer, before, backdrop, cx, contribution.as_deref_mut(), this_layer.as_ref())?;
        }
    }
    if let (Some(coverage), Some(contribution)) = (coverage, contribution) {
        pdf_group::merge(coverage, &contribution);
    }
    Ok(())
}

fn composite_layer_any<A: BufferAlloc>(
    layer: &Layer,
    clipped: &[Layer],
    backdrop: &mut Buffer,
    cx: &Ctx<A>,
    coverage: Option<&mut [f32]>,
    this_layer: &mut Option<Buffer>,
) -> Result<(), A::Error> {
    if let LayerContent::Group(g) = &layer.content
        && let Some(ab) = &g.artboard
    {
        return composite_artboard(layer, ab, clipped, backdrop, cx, coverage, this_layer);
    }
    composite_layer_plain(layer, clipped, backdrop, cx, coverage, this_layer)
}

/// An artboard: its background and the group, composited only inside the board (contents and
/// effects outside it are clipped away; the backdrop there is untouched).
fn composite_artboard<A: BufferAlloc>(
    layer: &Layer,
    ab: &photocraft_doc::Artboard,
    clipped: &[Layer],
    backdrop: &mut Buffer,
    cx: &Ctx<A>,
    mut coverage: Option<&mut [f32]>,
    this_layer: &mut Option<Buffer>,
) -> Result<(), A::Error> {
    let board = ab.rect.intersect(&backdrop.rect);
    if board.is_empty() {
        return Ok(());
    }
    let (bw, w) = (board.width() as usize, backdrop.rect.width() as usize);
    let row0 = |y: i32| (y - backdrop.rect.y0) as usize * w + (board.x0 - backdrop.rect.x0) as usize;
    let mut sub = cx.alloc.transparent(board)?;
    for y in board.y0..board.y1 {
        let o = row0(y);
        let so = (y - board.y0) as usize * bw;
        sub.px[so..so + bw].copy_from_slice(&backdrop.px[o..o + bw]);
    }
    if let Some(bg) = ab.background.rgba() {
        blend_into(&mut sub, &cx.alloc.filled(board, bg)?, BlendMode::Normal, 1.0);
    }
    let mut sub_coverage = coverage.as_ref().map(|_| vec![0.0; sub.px.len()]);
    let mut sub_source = None;
    composite_layer_plain(layer, clipped, &mut sub, cx, sub_coverage.as_deref_mut(), &mut sub_source)?;
    if let Some(source) = &sub_source {
        let mut full = cx.alloc.transparent(backdrop.rect)?;
        for y in board.y0..board.y1 {
            let o = row0(y);
            let so = (y - board.y0) as usize * bw;
            full.px[o..o + bw].copy_from_slice(&source.px[so..so + bw]);
        }
        *this_layer = Some(full);
    }
    if let Some(sub_coverage) = &mut sub_coverage {
        let background = ab.background.rgba().map_or(0.0, |c| c[3]);
        for value in sub_coverage {
            *value = background + *value * (1.0 - background);
        }
    }
    for y in board.y0..board.y1 {
        let o = row0(y);
        let so = (y - board.y0) as usize * bw;
        backdrop.px[o..o + bw].copy_from_slice(&sub.px[so..so + bw]);
        if let (Some(dst), Some(src)) = (coverage.as_deref_mut(), sub_coverage.as_ref()) {
            pdf_group::merge(&mut dst[o..o + bw], &src[so..so + bw]);
        }
    }
    Ok(())
}

fn composite_layer_plain<A: BufferAlloc>(
    layer: &Layer,
    clipped: &[Layer],
    backdrop: &mut Buffer,
    cx: &Ctx<A>,
    mut coverage: Option<&mut [f32]>,
    this_layer: &mut Option<Buffer>,
) -> Result<(), A::Error> {
    #[cfg(test)]
    cx.layer_visits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let rect = backdrop.rect;
    if empty_in(layer, rect) {
        return Ok(());
    }
    let opacity = layer.opacity * layer.fill_opacity;
    let prepared_group = pdf_group::non_isolated(layer).map(|group| pdf_group::prepare(layer, group, backdrop, cx)).transpose()?;
    if cx.capture_done() {
        return Ok(());
    }
    if blend_if_active(layer, cx.mode) {
        *this_layer = prepared_group.as_ref().map(|group| cx.alloc.copy(&group.this_layer)).transpose()?;
    }
    let mut group_source = prepared_group.as_ref().map(|group| cx.alloc.copy(&group.paint)).transpose()?;
    let group_before = prepared_group.as_ref().filter(|g| g.has_residual()).map(|_| cx.alloc.copy(backdrop)).transpose()?;

    // Pass-through groups composite their children straight into the backdrop. Below 100% fill
    // Photoshop renders the group isolated, like Normal (psd-tools passthrough_fill_*: an
    // adjustment inside no longer reaches the layers beneath), and so it does for a group that
    // is the base of a clipping group and holds an adjustment layer (psd-tools
    // passthrough_clipping_mask_adjustment: an Exposure inside leaves the layers beneath alone),
    // while such a group's blend modes still reach the backdrop (passthrough_clipping_mask_blendmode).
    // A group with Blend If renders isolated too: an adjustment inside it no longer changes the
    // layers beneath.
    let clip_base_adjusts = clipped.iter().any(|c| c.visible)
        && matches!(&layer.content, LayerContent::Group(g) if g.children.iter().any(|c| c.visible && matches!(c.content, LayerContent::Adjustment(_))));
    if let LayerContent::Group(g) = &layer.content
        && g.isolation == photocraft_doc::GroupIsolation::Auto
        && layer.blend == BlendMode::PassThrough
        && layer.fill_opacity >= 1.0
        && !effects::has_effects(layer)
        && !clip_base_adjusts
        && !blend_if_active(layer, cx.mode)
    {
        let needs_mix = opacity < 1.0 || layer.mask.is_some() || layer.vector_mask.is_some();
        let has_clipped = clipped.iter().any(|c| c.visible);
        // Children can draw directly unless mixing or clipping needs the original backdrop.
        let before = if needs_mix || has_clipped { Some(cx.alloc.copy(backdrop)?) } else { None };
        composite_stack_covered(&g.children, backdrop, cx, coverage.as_deref_mut())?;
        if needs_mix && let Some(before) = &before {
            let mv = mask_vals(layer, rect, cx);
            for (i, (p, a)) in backdrop.px.iter_mut().zip(&before.px).enumerate() {
                let k = opacity * mask_k(&mv, i);
                if let Some(coverage) = coverage.as_deref_mut() {
                    coverage[i] *= k;
                }
                let b = *p;
                // Coverage mixes premultiplied colour; the stored buffer remains straight alpha.
                let wa = a[3] * (1.0 - k);
                let wb = b[3] * k;
                let alpha = wa + wb;
                *p = if alpha > 0.0 {
                    let c = |c: usize| (a[c] * wa + b[c] * wb) / alpha;
                    [c(0), c(1), c(2), alpha]
                } else {
                    [0.0; 4]
                };
            }
        }
        // Layers clipped to a pass-through group sit atop the group's
        // isolated rendering; their effect (isolated result with vs. without
        // them, each placed over the original backdrop) is added to the
        // pass-through result. Exact when the children blend Normal, close
        // otherwise (matches psd-tools clipping-mask3/4/5).
        if has_clipped && let (Some(before), Some(iso)) = (before, render_content(layer, rect, cx)?) {
            let mut clipped_iso = cx.alloc.copy(&iso)?;
            for c in clipped.iter().filter(|c| c.visible) {
                composite_atop(c, &mut clipped_iso, cx)?;
            }
            let mut without = cx.alloc.copy(&before)?;
            blend_into(&mut without, &iso, BlendMode::Normal, opacity);
            let mut with = before;
            blend_into(&mut with, &clipped_iso, BlendMode::Normal, opacity);
            // Float documents keep signed and above-white colour.
            let hdr = cx.depth == photocraft_color::SampleType::F32;
            for ((p, w), wo) in backdrop.px.iter_mut().zip(&with.px).zip(&without.px) {
                // Work premultiplied so transparent areas stay consistent.
                let pa = p[3];
                let mut pm = [p[0] * pa, p[1] * pa, p[2] * pa, pa];
                for c in 0..3 {
                    pm[c] += w[c] * w[3] - wo[c] * wo[3];
                }
                pm[3] += w[3] - wo[3];
                let a = pm[3].clamp(0.0, 1.0);
                *p = if a > 0.0 {
                    let c = |c: usize| if hdr { pm[c] / a } else { (pm[c] / a).clamp(0.0, 1.0) };
                    [c(0), c(1), c(2), a]
                } else {
                    [0.0; 4]
                };
            }
        }
        return Ok(());
    }

    // Adjustment layers transform the backdrop, then blend the result back in.
    if let LayerContent::Adjustment(adj) = &layer.content {
        if cx.suppress_adjustments {
            return Ok(());
        }
        let mut adjusted = cx.alloc.copy(backdrop)?;
        adjust::apply_depth_mode(adj, &mut adjusted, cx.transfer, Some(cx.depth), cx.mode);
        // Clipped layers onto an adjustment are uncommon; they composite atop the adjusted result.
        for c in clipped.iter().filter(|c| c.visible) {
            composite_atop(c, &mut adjusted, cx)?;
        }
        let mv = mask_vals(layer, rect, cx);
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let i = ((y - rect.y0) as usize) * rect.width() as usize + (x - rect.x0) as usize;
                let k = opacity * mask_k(&mv, i);
                if k <= 0.0 {
                    continue;
                }
                // Only `adjusted` has changed; this pixel's original backdrop is still in place.
                let b = backdrop.px[i];
                let a = adjusted.px[i];
                // Dissolve is a per-pixel choice, not a partial mix.
                if layer.blend == BlendMode::Dissolve {
                    if dissolve_noise(x, y) < k {
                        backdrop.px[i] = [a[0], a[1], a[2], b[3]];
                    }
                    continue;
                }
                let blended = blend::blend_rgb(layer.blend, [b[0], b[1], b[2]], [a[0], a[1], a[2]]);
                // `b·(1−k) + s·k`, not `b + (s − b)·k`: with a huge 32-bit backdrop the difference
                // would lose a small result to f32 rounding; full coverage keeps the blend exactly.
                let j = 1.0 - k;
                backdrop.px[i] = [b[0] * j + blended[0] * k, b[1] * j + blended[1] * k, b[2] * j + blended[2] * k, b[3]];
            }
        }
        return Ok(());
    }

    if effects::has_effects(layer) {
        // Neighbourhoods are already captured by the full-region effect maps;
        // content and effect application only need the output rectangle.
        // A stroked shape's vector stroke stays above its clipped layers and interior effects.
        let (mut content, vstroke) = match split_parts(layer, rect, cx)? {
            Some((fill, stroke, mask)) => (fill, Some((stroke, mask))),
            None => {
                let source = if group_source.is_some() { group_source.take() } else { render_content(layer, rect, cx)? };
                let Some(content) = source else { return Ok(()) };
                (content, None)
            }
        };
        if cx.capture_done() {
            return Ok(());
        }
        for c in clipped.iter().filter(|c| c.visible) {
            composite_atop(c, &mut content, cx)?;
        }
        let vstroke = vstroke.as_ref().map(|(s, m)| effects::VectorStroke { stroke: s, mask: m.as_deref() });
        let mut counter = prepared_group.as_ref().filter(|g| g.has_residual()).map(|_| cx.derived(true, cx.capture.clone()));
        if let Some(counter) = &mut counter {
            counter.counterfactual_root = cx.counterfactual_root.or(Some(layer.id));
        }
        let maps = effect_maps(layer, counter.as_ref().unwrap_or(cx))?;
        effects::composite_with_effects_prepared(
            layer,
            &content,
            backdrop,
            &maps,
            paint_bounds(layer).unwrap_or_else(|| layer_bounds(layer, cx.canvas)),
            cx.patterns,
            vstroke.as_ref().map(|s| effects::VectorStroke { stroke: s.stroke, mask: s.mask }),
            cx.alloc,
        )?;
        if let Some(coverage) = coverage.as_deref_mut() {
            // Effect opacity/coverage depends on prepared source geometry, not
            // the external backdrop color. This second pass extracts alpha
            // only; its isolated RGB never substitutes for the real composite.
            let mut alpha = cx.alloc.transparent(rect)?;
            effects::composite_with_effects_prepared(
                layer,
                &content,
                &mut alpha,
                &maps,
                paint_bounds(layer).unwrap_or_else(|| layer_bounds(layer, cx.canvas)),
                cx.patterns,
                vstroke.as_ref().map(|s| effects::VectorStroke { stroke: s.stroke, mask: s.mask }),
                cx.alloc,
            )?;
            pdf_group::add_source(coverage, &alpha, 1.0);
        }
        if let (Some(group), Some(before)) = (&prepared_group, &group_before) {
            group.apply_residual(layer, clipped, before, backdrop, coverage.as_deref_mut(), cx)?;
        }
        return Ok(());
    }
    // Photoshop draws a shape's vector stroke above its clipped layers, so the fill alone is
    // their base.
    if (split_layer_fill(layer) || clipped.iter().any(|c| c.visible))
        && let Some((mut content, stroke, mask)) = split_parts(layer, rect, cx)?
    {
        for c in clipped.iter().filter(|c| c.visible) {
            composite_atop(c, &mut content, cx)?;
        }
        merge_shape_stroke(&mut content, &stroke, &mask, layer.fill_opacity);
        if let Some(coverage) = coverage.as_deref_mut() {
            pdf_group::add_paint(coverage, &content, layer.opacity, layer.blend);
        }
        blend_into(backdrop, &content, layer.blend, layer.opacity);
        return Ok(());
    }
    let source = if group_source.is_some() { group_source } else { render_content(layer, rect, cx)? };
    let Some(mut content) = source else { return Ok(()) };
    if cx.capture_done() {
        return Ok(());
    }
    for c in clipped.iter().filter(|c| c.visible) {
        composite_atop(c, &mut content, cx)?;
    }
    if let Some(coverage) = coverage.as_deref_mut() {
        pdf_group::add_paint(coverage, &content, opacity, layer.blend);
    }
    blend_into_g(backdrop, &content, layer.blend, opacity, text_gamma(layer));
    if let (Some(group), Some(before)) = (&prepared_group, &group_before) {
        group.apply_residual(layer, clipped, before, backdrop, coverage, cx)?;
    }
    Ok(())
}

/// The coverage-mixing gamma of a layer: the text blending gamma
/// ([`psblend::set_text_gamma`], Photoshop's default 1.45) for type layers, else 1.
pub fn text_gamma(layer: &Layer) -> f32 {
    if matches!(layer.content, LayerContent::Text(_)) || layer_cache_kind(layer) == Some(CacheKind::PathText) { psblend::text_gamma() } else { 1.0 }
}

/// Whether the layer is a stroked shape whose Fill scales its interior only: the vector stroke
/// keeps its strength. An appearance stack's strokes are merged in its pixels and fade with them.
pub fn split_layer_fill(layer: &Layer) -> bool {
    layer.fill_opacity < 1.0 && layer.vector.appearance.is_none() && matches!(&layer.content, LayerContent::Shape(s) if s.stroke.is_some())
}

/// Lay a shape's vector stroke over its interior (`content`, at `fill` opacity); the mask
/// applies to both together.
fn merge_shape_stroke(content: &mut Buffer, stroke: &Buffer, mask: &Option<Vec<f32>>, fill: f32) {
    for (i, (p, s)) in content.px.iter_mut().zip(&stroke.px).enumerate() {
        p[3] *= fill;
        *p = psblend::composite(BlendMode::Normal, *p, *s, 1.0);
        p[3] *= mask_k(mask, i);
    }
}

/// A stroked shape layer's (fill, vector stroke, mask values) over `rect`; `None` for other
/// layers. Fill and stroke are unmasked: the mask applies to them together. Layer effects paint
/// the fill's interior effects beneath the vector stroke (psd-tools stroke-composite: a colour
/// overlay leaves the stroke, the stroke effect covers it).
fn split_parts<A: BufferAlloc>(layer: &Layer, rect: Rect, cx: &Ctx<A>) -> Result<Option<(Buffer, Buffer, Option<Vec<f32>>)>, A::Error> {
    let LayerContent::Shape(sh) = &layer.content else { return Ok(None) };
    if sh.stroke.is_none() {
        return Ok(None);
    }
    let Some((fs, ss)) = shape_split::split_layer(layer, cx.canvas, cx.depth) else { return Ok(None) };
    let (fill, stroke) = (surface_to_buffer_with(&fs, rect, cx.alloc)?, surface_to_buffer_with(&ss, rect, cx.alloc)?);
    Ok(Some((fill, stroke, mask_vals(layer, rect, cx))))
}

// Layer-effect map cache

/// Order-independent identity of a layer's pixels, masks, effects and (for groups) children.
/// Pixels are identified by their copy-on-write tile pointers. `pin` sees every tile hashed: a
/// cache entry keeps a [`std::sync::Weak`] to each, which reserves the tile's address (so no
/// other tile can reuse it and match the key) without keeping its pixels alive.
fn layer_identity(layer: &Layer, h: &mut std::collections::hash_map::DefaultHasher, pin: &mut dyn FnMut(&std::sync::Arc<photocraft_raster::Tile>)) {
    use std::hash::{Hash, Hasher};
    fn surface_fp(s: &Surface, pin: &mut dyn FnMut(&std::sync::Arc<photocraft_raster::Tile>)) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.format().hash(&mut h);
        s.revision().hash(&mut h);
        // Missing tiles read the default pixel, so tile identity alone is not pixel identity.
        for sample in s.default_pixel() {
            sample.to_bits().hash(&mut h);
        }
        let tiles = s.tiles().fold(s.tile_count() as u64, |acc, (c, t)| {
            pin(t);
            let mut x = (std::sync::Arc::as_ptr(t) as usize as u64) ^ ((c.tx as u64) << 40) ^ ((c.ty as u32 as u64) << 8);
            x = x.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            acc.wrapping_add(x ^ (x >> 29))
        });
        tiles.hash(&mut h);
        h.finish()
    }
    layer.id.0.hash(h);
    // The same display surface blends differently as Text than as Raster (`text_gamma`), so
    // rasterizing a text child must not reuse its group's maps.
    std::mem::discriminant(&layer.content).hash(h);
    layer.visible.hash(h);
    layer.clipped.hash(h);
    layer.blend.psd_key().hash(h);
    layer.excluded_channels.hash(h);
    format!("{:?}", layer.blend_if).hash(h);
    layer.opacity.to_bits().hash(h);
    layer.fill_opacity.to_bits().hash(h);
    match &layer.content {
        LayerContent::Group(g) => {
            for c in &g.children {
                layer_identity(c, h, pin);
            }
            format!("{:?}", g.artboard).hash(h);
            g.isolation.hash(h);
        }
        LayerContent::Fill(f) => {
            format!("{f:?}").hash(h);
            if let Some(cache) = layer.fill_cache.as_ref().filter(|cache| cache.fill == *f) {
                surface_fp(&cache.surface, pin).hash(h);
            }
        }
        LayerContent::Adjustment(a) => format!("{a:?}").hash(h),
        _ => layer.surface().map_or(0, |s| surface_fp(s, pin)).hash(h),
    }
    if let Some(m) = &layer.mask {
        (surface_fp(&m.surface, pin), m.enabled, m.density.to_bits(), m.feather.to_bits()).hash(h);
    }
    if let Some(vm) = &layer.vector_mask {
        format!("{vm:?}").hash(h);
    }
    format!("{:?}", layer.effects).hash(h);
    h.write_u8(0xfe);
}

fn layers_identity(layers: &[Layer]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for layer in layers {
        layer_identity(layer, &mut h, &mut |_| {});
    }
    h.finish()
}
struct FxEntry {
    maps: std::sync::Arc<effects::FxMaps>,
    /// The tiles the key identifies (see [`layer_identity`]): their addresses, not their pixels.
    _pin: Vec<std::sync::Weak<photocraft_raster::Tile>>,
    bytes: usize,
}

/// Global cache of effect maps (bounded by bytes), one slot per layer state. Slots are filled
/// with `set`, never `get_or_init`: nothing may block on a build (see `cached_effect_maps`).
type FxSlot = std::sync::Arc<std::sync::OnceLock<FxEntry>>;
struct FxCache {
    map: std::collections::HashMap<u64, FxSlot>,
    order: std::collections::VecDeque<u64>,
    bytes: usize,
}

/// Default effect-cache budget (Preferences › Performance can change it).
pub const DEFAULT_FX_CACHE_BUDGET: usize = 768 << 20;
static FX_CACHE_BUDGET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(DEFAULT_FX_CACHE_BUDGET);

/// Set the memory budget (bytes) of the layer-effect map cache; entries over it are evicted
/// oldest-first on the next build.
pub fn set_effect_cache_budget(bytes: usize) {
    FX_CACHE_BUDGET.store(bytes.max(1 << 20), std::sync::atomic::Ordering::Relaxed);
}

/// The current effect-cache budget in bytes.
pub fn effect_cache_budget() -> usize {
    FX_CACHE_BUDGET.load(std::sync::atomic::Ordering::Relaxed)
}

/// Bytes currently held by the effect-map cache.
pub fn effect_cache_bytes() -> usize {
    fx_cache().lock().unwrap_or_else(|e| e.into_inner()).bytes
}

/// Drop every cached effect map (Edit › Purge › All). Returns the bytes released.
pub fn purge_effect_cache() -> usize {
    let mut c = fx_cache().lock().unwrap_or_else(|e| e.into_inner());
    let freed = c.bytes;
    c.map.clear();
    c.order.clear();
    c.bytes = 0;
    freed
}

fn fx_cache() -> &'static std::sync::Mutex<FxCache> {
    static C: std::sync::OnceLock<std::sync::Mutex<FxCache>> = std::sync::OnceLock::new();
    C.get_or_init(|| std::sync::Mutex::new(FxCache { map: Default::default(), order: Default::default(), bytes: 0 }))
}

/// The layer's effect maps over its whole region (layer bounds grown by the effect reach, within
/// the canvas grown likewise), built once per layer state and shared by every tile.
fn effect_maps<A: BufferAlloc>(layer: &Layer, cx: &Ctx<A>) -> Result<std::sync::Arc<effects::FxMaps>, A::Error> {
    use std::hash::{Hash, Hasher};
    let m = effects::margin(layer);
    let region = effect_source_bounds(layer, cx.canvas).inflate(m).intersect(&cx.canvas.inflate(m));
    if std::env::var_os("PHOTOCRAFT_FX_NOCACHE").is_some() {
        let shape = if region.is_empty() { Vec::new() } else { effect_shape(layer, region, cx)? };
        return Ok(std::sync::Arc::new(effects::build_maps_prepared(layer, shape, region, &cx.light, &texture_ctx(layer, region, cx), cx.patterns)));
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    layer_identity(layer, &mut h, &mut |_| {});
    (cx.paint_key, cx.mode, cx.depth, cx.canvas, cx.suppress_adjustments, cx.counterfactual_root.map(|id| id.0)).hash(&mut h);
    if pdf_group::non_isolated(layer).is_some() {
        cx.backdrop_key.hash(&mut h);
    }
    (region.x0, region.y0, region.x1, region.y1).hash(&mut h);
    (cx.light.angle.to_bits(), cx.light.altitude.to_bits()).hash(&mut h);
    let key = h.finish();
    // Prepared for this render (see `prepare_effects`): no global lookup, no build.
    if let Some(m) = cx.fx_maps.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(m.clone());
    }
    let maps = cached_effect_maps(layer, region, key, cx)?;
    Ok(cx.fx_maps.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(maps).clone())
}

/// The layer's effect maps from the global cache, built on a miss.
///
/// Never waits for another thread's build (#276): this can run on a Rayon worker inside a tile,
/// and the build itself runs Rayon work. A worker waiting on that work may steal another tile of
/// the same layer; had it blocked on a once-init held further up its own stack, it would deadlock.
/// Instead a miss builds the maps here and the first finished build is kept. Renders build every
/// layer's maps before their parallel tiles (`prepare_effects`), so tiles rarely miss. A failed
/// build leaves the slot empty, so the next request builds again.
fn cached_effect_maps<A: BufferAlloc>(layer: &Layer, region: Rect, key: u64, cx: &Ctx<A>) -> Result<std::sync::Arc<effects::FxMaps>, A::Error> {
    let slot = {
        let mut c = fx_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = c.map.get(&key) {
            s.clone()
        } else {
            let s: FxSlot = Default::default();
            c.map.insert(key, s.clone());
            c.order.push_back(key);
            s
        }
    };
    let maps = match slot.get() {
        Some(e) => e.maps.clone(),
        None => {
            let shape: Vec<f32> = if region.is_empty() { Vec::new() } else { effect_shape(layer, region, cx)? };
            let maps = effects::build_maps_prepared(layer, shape, region, &cx.light, &texture_ctx(layer, region, cx), cx.patterns);
            let mut pin = Vec::new();
            layer_identity(layer, &mut std::collections::hash_map::DefaultHasher::new(), &mut |t| pin.push(std::sync::Arc::downgrade(t)));
            // The maps, plus what each reserved tile address keeps allocated.
            let bytes =
                maps.bytes().saturating_add(pin.len().saturating_mul(std::mem::size_of::<photocraft_raster::Tile>() + 2 * std::mem::size_of::<usize>()));
            let maps = std::sync::Arc::new(maps);
            if slot.set(FxEntry { maps: maps.clone(), _pin: pin, bytes }).is_ok() {
                // Counted exactly once, by the build that filled the slot, and only while the
                // slot is still cached (eviction may have dropped it meanwhile).
                let mut c = fx_cache().lock().unwrap_or_else(|e| e.into_inner());
                if c.map.get(&key).is_some_and(|s| std::sync::Arc::ptr_eq(s, &slot)) {
                    c.bytes += bytes;
                }
            }
            // A concurrent build that finished first wins, so every tile shares one map.
            slot.get().map_or(maps, |e| e.maps.clone())
        }
    };
    // Evict the oldest other entries over budget, then the current one if it alone exceeds it.
    let mut c = fx_cache().lock().unwrap_or_else(|e| e.into_inner());
    let budget = effect_cache_budget();
    while c.bytes > budget && c.order.len() > 1 {
        let Some(old) = c.order.pop_front() else { break };
        if old == key {
            c.order.push_back(old);
            continue;
        }
        if let Some(s) = c.map.remove(&old) {
            c.bytes = c.bytes.saturating_sub(s.get().map_or(0, |e| e.bytes));
        }
    }
    // The current entry alone over the budget: its callers hold the maps, the cache must not.
    if c.bytes > budget
        && let Some(s) = c.map.remove(&key)
    {
        c.order.retain(|k| *k != key);
        c.bytes = c.bytes.saturating_sub(s.get().map_or(0, |e| e.bytes));
    }
    Ok(maps)
}

fn texture_ctx<'a, A>(layer: &Layer, region: Rect, cx: &Ctx<'a, A>) -> effects::TextureCtx<'a> {
    let sb = paint_bounds(layer).unwrap_or_else(|| layer_bounds(layer, cx.canvas));
    effects::TextureCtx { rect: region, patterns: cx.patterns.source(), anchor: layer.effects.reference.unwrap_or((f64::from(sb.x0), f64::from(sb.y0))) }
}

/// Composite `layer` onto `base` restricted to the base's alpha (clipping mask semantics),
/// honouring its channel restrictions and Blend If.
fn composite_atop<A: BufferAlloc>(layer: &Layer, base: &mut Buffer, cx: &Ctx<A>) -> Result<(), A::Error> {
    if cx.capture_done() || cx.capture_before(layer, base, true)? {
        return Ok(());
    }
    let enabled = cx.suppress_adjustments.then(|| cx.derived(false, cx.capture.clone()));
    let cx = enabled.as_ref().unwrap_or(cx);
    if pdf_group::non_isolated(layer).is_some() {
        let mut opaque = cx.alloc.opaque_copy(base)?;
        composite_layer_covered(layer, &[], &mut opaque, cx, None)?;
        for (p, q) in base.px.iter_mut().zip(&opaque.px) {
            if p[3] > 0.0 {
                *p = [q[0], q[1], q[2], p[3]];
            }
        }
        return Ok(());
    }
    let w = channel_weights(layer, cx.mode);
    let blend_if = blend_if_active(layer, cx.mode);
    let before = if w.is_some() || blend_if { Some(cx.alloc.copy(base)?) } else { None };
    composite_atop_any(layer, base, cx)?;
    if let Some(before) = &before {
        if let Some(w) = w {
            restore_channels(base, before, w);
        }
        if blend_if {
            apply_blend_if(layer, before, base, cx, None, None)?;
        }
    }
    Ok(())
}

fn composite_atop_any<A: BufferAlloc>(layer: &Layer, base: &mut Buffer, cx: &Ctx<A>) -> Result<(), A::Error> {
    let rect = base.rect;

    if let LayerContent::Adjustment(adj) = &layer.content {
        let mut adjusted = cx.alloc.copy(base)?;
        adjust::apply_depth_mode(adj, &mut adjusted, cx.transfer, Some(cx.depth), cx.mode);
        let mv = mask_vals(layer, rect, cx);
        for (i, p) in base.px.iter_mut().enumerate() {
            let k = layer.opacity * layer.fill_opacity * mask_k(&mv, i);
            let a = adjusted.px[i];
            if layer.blend == BlendMode::Dissolve {
                let x = rect.x0 + (i % rect.width() as usize) as i32;
                let y = rect.y0 + (i / rect.width() as usize) as i32;
                if dissolve_noise(x, y) < k {
                    *p = [a[0], a[1], a[2], p[3]];
                }
                continue;
            }
            let bl = blend::blend_rgb(layer.blend, [p[0], p[1], p[2]], [a[0], a[1], a[2]]);
            for c in 0..3 {
                p[c] = p[c] * (1.0 - k) + bl[c] * k;
            }
        }
        return Ok(());
    }
    if effects::has_effects(layer) {
        // Effects of a clipped layer are clipped to the base too: render
        // them over the base (treated as opaque) and keep the base's alpha.
        // The full-region effect maps already capture their neighbourhoods.
        let (content, vstroke) = match split_parts(layer, rect, cx)? {
            Some((fill, stroke, mask)) => (fill, Some((stroke, mask))),
            None => {
                let Some(content) = render_content(layer, rect, cx)? else { return Ok(()) };
                (content, None)
            }
        };
        let vstroke = vstroke.as_ref().map(|(s, m)| effects::VectorStroke { stroke: s, mask: m.as_deref() });
        let mut opaque = cx.alloc.opaque_copy(base)?;
        let maps = effect_maps(layer, cx)?;
        effects::composite_with_effects_prepared(
            layer,
            &content,
            &mut opaque,
            &maps,
            paint_bounds(layer).unwrap_or_else(|| layer_bounds(layer, cx.canvas)),
            cx.patterns,
            vstroke,
            cx.alloc,
        )?;
        for (p, o) in base.px.iter_mut().zip(&opaque.px) {
            if p[3] > 0.0 {
                *p = [o[0], o[1], o[2], p[3]];
            }
        }
        return Ok(());
    }
    let (content, opacity) = if split_layer_fill(layer)
        && let Some((mut content, stroke, mask)) = split_parts(layer, rect, cx)?
    {
        merge_shape_stroke(&mut content, &stroke, &mask, layer.fill_opacity);
        (content, layer.opacity)
    } else {
        let Some(content) = render_content(layer, rect, cx)? else { return Ok(()) };
        (content, layer.opacity * layer.fill_opacity)
    };
    let gamma = text_gamma(layer);
    for (i, p) in base.px.iter_mut().enumerate() {
        let alpha = p[3];
        if alpha <= 0.0 {
            continue;
        }
        let s = content.px[i];
        // Dissolve picks the source or the base by its coverage; a partial mix would turn a
        // clipped fill gray.
        if layer.blend == BlendMode::Dissolve {
            let x = rect.x0 + (i % rect.width() as usize) as i32;
            let y = rect.y0 + (i / rect.width() as usize) as i32;
            if dissolve_noise(x, y) < s[3] * opacity {
                *p = [s[0], s[1], s[2], alpha];
            }
            continue;
        }
        // Blend as if the base were opaque, then keep the base's alpha.
        let r = blend::composite_gamma(layer.blend, [p[0], p[1], p[2], 1.0], s, opacity, gamma);
        *p = [r[0], r[1], r[2], alpha];
    }
    Ok(())
}

/// Blend an isolated layer buffer into the backdrop.
fn blend_into(backdrop: &mut Buffer, src: &Buffer, mode: BlendMode, opacity: f32) {
    blend_into_g(backdrop, src, mode, opacity, 1.0);
}

/// [`blend_into`] mixing coverage in a `gamma` space (type layers).
fn blend_into_g(backdrop: &mut Buffer, src: &Buffer, mode: BlendMode, opacity: f32, gamma: f32) {
    let rect = backdrop.rect;
    let w = rect.width() as i32;
    for (i, b) in backdrop.px.iter_mut().enumerate() {
        let mut s = src.px[i];
        if s[3] <= 0.0 {
            continue;
        }
        let mut mode = mode;
        if mode == BlendMode::Dissolve {
            let x = rect.x0 + (i as i32 % w);
            let y = rect.y0 + (i as i32 / w);
            s[3] = if dissolve_noise(x, y) < s[3] * opacity { 1.0 } else { 0.0 };
            mode = BlendMode::Normal;
            *b = blend::composite(mode, *b, s, 1.0);
            continue;
        }
        *b = blend::composite_gamma(mode, *b, s, opacity, gamma);
    }
}

#[cfg(test)]
mod stroke_tests;
#[cfg(test)]
mod tests;
