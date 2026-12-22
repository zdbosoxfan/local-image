//! Smart Objects and Smart Filters: Layer › Smart Objects, Layer › Smart Filter and
//! Filter › Convert for Smart Filters.
//!
//! A smart object keeps its **source** (embedded file bytes, or a linked path) plus a
//! `transform` and a stack of smart filters; its `cache` is the rendered appearance the
//! compositors draw. The engine owns re-rendering (compose stays a pure function of the
//! document):
//!
//! ```text
//! source bytes ──decode + composite (cached by content hash)──► source image (source pixels)
//!              ──transform (exact shift, or bicubic warp)──────► placed (document pixels)
//!              ──each visible smart filter, blended (blend/opacity)──► filtered
//!              ──filter mask mix (unfiltered ↔ filtered)───────► cache
//! ```
//!
//! Converting a layer embeds it as an in-memory `.pcraft` bundle of a nested document (exactly
//! lossless, layered, any depth/model). PSD placed layers keep their source in the preserved
//! global `lnk2` block (found by uuid), and keep Photoshop's rendering until something changes,
//! so an unedited PSD still round-trips byte for byte. PSD export (`photocraft_io::smart_map`)
//! writes every smart object back as one: its source embedded in `lnk2` (a `.pcraft` source as a
//! PSB), its smart filters in `filterFX` and its filter mask in `FEid`.

use std::sync::{Arc, Mutex};

use photocraft_algo::resample::translate_surface;
use photocraft_algo::transform::{Homography, Interp};
use photocraft_cms::{Intent, Profile, Transform};
use photocraft_color::{BlendMode, ColorMode, PixelFormat};
use photocraft_doc::{DocId, Document, Layer, LayerContent, LayerId, LayerMask, Metadata, SmartObject, SmartSource};
use photocraft_geom::{Affine, Rect, Size};
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, blend_from_str, layer_param};
use crate::distort_cmds::{PERSPECTIVE, PERSPECTIVE_SMART};
use crate::{EngineError, Result, Session};

/// An open Edit Contents document and the smart object it updates when saved or closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SmartLink {
    pub child: DocId,
    pub parent: DocId,
    pub layer: LayerId,
}

/// PSD placed-layer keys that describe the smart object's source; stale once we change it.
const PLACED_KEYS: [&[u8; 4]; 3] = [b"SoLd", b"PlLd", b"SoLE"];

/// Command id of a Photoshop smart filter PhotoCraft does not implement (kept verbatim from PSD).
pub use photocraft_io::smart_map::UNSUPPORTED_FILTER;

fn other(msg: impl Into<String>) -> EngineError {
    EngineError::Other(msg.into())
}

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

// Source encoding / decoding

/// Encodes a document as embedded smart-object contents: an in-memory `.pcraft` bundle.
pub fn encode_source(doc: &Document) -> Result<Vec<u8>> {
    photocraft_format::save_to_bytes(doc, &Default::default()).map_err(|e| other(format!("can't encode smart object contents: {e}")))
}

/// Decodes smart-object contents (a `.pcraft` bundle, PSD/PSB, or any flat image format).
pub fn decode_source(file_name: &str, bytes: &[u8]) -> Result<Document> {
    photocraft_io::import(file_name, bytes).map(|r| r.document).map_err(|e| {
        let ext = std::path::Path::new(file_name).extension().and_then(|e| e.to_str()).unwrap_or_default();
        let artwork = bytes.starts_with(b"%PDF-") || bytes.starts_with(b"%!PS") || ["ai", "pdf", "eps"].iter().any(|k| ext.eq_ignore_ascii_case(k));
        let reason = if artwork {
            "AI, PDF and EPS artwork can't be opened as contents; replace the contents with a PNG, PSD or .pcraft file".to_string()
        } else {
            e.to_string()
        };
        other(format!("can't read smart object contents \"{file_name}\": {reason}"))
    })
}

fn base_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

static APPROVED_LINKS: Mutex<std::collections::BTreeSet<String>> = Mutex::new(std::collections::BTreeSet::new());
/// Explicit Place Linked / Relink grants disk access for this process only.
pub(crate) fn approve_link(path: &str) -> Result<()> {
    photocraft_format::read::validate_path(std::path::Path::new(path)).map_err(|e| other(e.to_string()))?;
    APPROVED_LINKS.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_string());
    Ok(())
}

fn read_file(path: &str) -> Option<Vec<u8>> {
    if path.is_empty() { None } else { photocraft_format::read_file(std::path::Path::new(path)).ok() }
}

/// The source file of a smart object: embedded bytes, the PSD's embedded linked-layer data (PSD
/// import keeps the placed layer's uuid as the path), or a linked file on disk.
pub fn source_bytes(meta: &Metadata, src: &SmartSource) -> Option<(String, Arc<Vec<u8>>)> {
    match src {
        SmartSource::Embedded { file_name, bytes } => Some((file_name.clone(), bytes.clone())),
        SmartSource::Linked { path } => {
            if let Some(f) = photocraft_io::linked::find_linked_file(meta, path) {
                return Some((f.file_name, Arc::new(f.bytes)));
            }
            if !APPROVED_LINKS.lock().unwrap_or_else(|e| e.into_inner()).contains(path) {
                return None;
            }
            read_file(path).map(|b| (base_name(path), Arc::new(b)))
        }
    }
}

/// A decoded, composited source in its own pixel space (`bounds` starts at the origin).
#[derive(Clone, Debug)]
pub struct SourceImage {
    pub surface: Arc<Surface>,
    pub bounds: Rect,
}

type CacheKey = ([u8; 32], PixelFormat, u64);

struct CacheEntry {
    key: CacheKey,
    image: SourceImage,
    decodes: u32,
    /// The surface's real tile bytes, counted once when it is cached.
    bytes: usize,
}

/// Decoded source composites by content hash, most recent last. Re-filtering or re-transforming
/// a smart object never decodes its contents again.
static SOURCE_CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());
const CACHE_ENTRIES: usize = 32;
/// Accounted tile bytes; a source larger than this on its own isn't kept.
const CACHE_BYTES: usize = 1 << 30;

fn cache() -> std::sync::MutexGuard<'static, Vec<CacheEntry>> {
    SOURCE_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn cache_key(bytes: &[u8], fmt: PixelFormat, profile: &Profile) -> CacheKey {
    (*blake3::hash(bytes).as_bytes(), fmt, profile.content_hash())
}

fn cache_get(key: &CacheKey) -> Option<SourceImage> {
    let mut c = cache();
    let i = c.iter().position(|e| e.key == *key)?;
    let e = c.remove(i);
    let img = e.image.clone();
    c.push(e);
    Some(img)
}

fn cache_put(key: CacheKey, image: SourceImage) {
    cache_put_within(key, image, CACHE_BYTES);
}

/// [`cache_put`] with `limit` as the byte budget.
fn cache_put_within(key: CacheKey, image: SourceImage, limit: usize) {
    let bytes = surface_bytes(&image.surface);
    let mut c = cache();
    let decodes = match c.iter().position(|e| e.key == key) {
        Some(i) => c.remove(i).decodes + 1,
        None => 1,
    };
    if bytes > limit {
        return;
    }
    c.push(CacheEntry { key, image, decodes, bytes });
    while c.len() > CACHE_ENTRIES || c.iter().map(|e| e.bytes).sum::<usize>() > limit {
        c.remove(0);
    }
}

/// Bytes a surface holds: its default pixel and every tile. Tiles shared with a document are
/// charged anyway, since the cache is what keeps them alive once the document moves on.
fn surface_bytes(s: &Surface) -> usize {
    s.tiles().fold(s.default_bytes().len(), |n, (_, t)| n.saturating_add(t.bytes().len()))
}

/// How many times these contents were decoded at this pixel format (0 = never / evicted).
pub fn source_decode_count(bytes: &[u8], fmt: PixelFormat) -> u32 {
    let key = cache_key(bytes, fmt, &crate::color_cmds::working_profile(fmt.mode));
    cache().iter().find(|e| e.key == key).map_or(0, |e| e.decodes)
}

/// Bytes held by cached source composites.
pub fn source_cache_bytes() -> usize {
    cache().iter().map(|e| e.bytes).sum()
}

/// Drops every cached source composite (Edit › Purge › All, closing a document with smart
/// objects). Returns the bytes released.
pub fn purge_source_cache() -> usize {
    let mut c = cache();
    let freed = c.iter().map(|e| e.bytes).sum();
    c.clear();
    freed
}

/// How composited straight RGBA reaches `fmt` in `target`: copied as is between the same RGB
/// colours (`None`), else through a colour transform.
fn source_transform(fmt: PixelFormat, source: &Profile, target: &Profile) -> Result<Option<Transform>> {
    if target.color_space != crate::color_cmds::mode_space(fmt.mode) {
        return Err(other("smart-object destination profile does not match its pixel format"));
    }
    if fmt.mode == ColorMode::Rgb && source.same_colors(target) {
        return Ok(None);
    }
    let transform =
        Transform::new(source, target, Intent::RelativeColorimetric, true).map_err(|error| other(format!("smart-object colour conversion failed: {error}")))?;
    if transform.inputs() != 3 || transform.outputs() != fmt.mode.color_channels() {
        return Err(other("smart-object colour conversion has an unsupported channel layout"));
    }
    Ok(Some(transform))
}

/// Writes `buf` into `surface` through `transform`; `data` is scratch reused between calls.
fn write_converted(surface: &mut Surface, buf: &photocraft_compose::Buffer, transform: Option<&Transform>, data: &mut Vec<f32>) -> Result<()> {
    let fmt = surface.format();
    let n = fmt.channels();
    data.clear();
    data.resize(buf.px.len() * n, 0.0);
    match transform {
        // Keep exact same-space HDR/negative values, and quantize only when storing
        // into the destination surface. Alpha is coverage, not a colour channel.
        None => {
            for (pixel, out) in buf.px.iter().zip(data.chunks_exact_mut(n)) {
                out[..3].copy_from_slice(&pixel[..3]);
                if fmt.alpha {
                    out[3] = pixel[3];
                }
            }
        }
        Some(transform) => transform
            .convert_f32(buf.px.as_flattened(), 4, data.as_mut_slice(), n, fmt.alpha)
            .map_err(|error| other(format!("smart-object colour conversion failed: {error}")))?,
    }
    if !buf.rect.is_empty() {
        surface.write_region(buf.rect, data.as_slice());
    }
    Ok(())
}

fn buffer_to_surface(buf: &photocraft_compose::Buffer, fmt: PixelFormat, source: &Profile, target: &Profile) -> Result<Surface> {
    let transform = source_transform(fmt, source, target)?;
    let mut surface = Surface::new(fmt);
    write_converted(&mut surface, buf, transform.as_ref(), &mut Vec::new())?;
    surface.prune();
    Ok(surface)
}

/// Most pixels one block of [`flattened_surface`] composites at a time.
const SOURCE_BLOCK_PIXELS: u64 = 1 << 20;

/// Width and height of a block of [`flattened_surface`] for a `width`-pixel source: whole tiles,
/// the full width (up to [`SOURCE_BLOCK_PIXELS`] over one row of tiles) and as many rows of tiles
/// as fit, so a very wide source never composites more than the budget at once.
fn source_block_size(width: u32) -> (i32, i32) {
    let tile = photocraft_geom::TILE_SIZE.unsigned_abs() as u64;
    let across = u64::from(width.max(1)).div_ceil(tile) * tile;
    let bw = across.min((SOURCE_BLOCK_PIXELS / tile / tile).max(1) * tile);
    let bh = (SOURCE_BLOCK_PIXELS / bw / tile).max(1) * tile;
    (i32::try_from(bw).unwrap_or(photocraft_geom::TILE_SIZE), i32::try_from(bh).unwrap_or(photocraft_geom::TILE_SIZE))
}

/// `doc`'s composite in `fmt` and `target`, rendered and converted a block at a time, so neither
/// a full-size float composite (16 bytes a pixel) nor its converted copy is ever held.
fn flattened_surface(doc: &Document, fmt: PixelFormat, target: &Profile) -> Result<Surface> {
    let b = doc.bounds();
    // `render` gives an empty buffer past this, which would cache an empty source.
    if u64::from(b.width()) * u64::from(b.height()) > photocraft_compose::MAX_RENDER_PIXELS {
        return Err(other(format!("the smart object's {}×{} contents are too large to render", b.width(), b.height())));
    }
    let transform = source_transform(fmt, &crate::color_cmds::composite_profile(doc), target)?;
    let tile = photocraft_geom::TILE_SIZE;
    let (bw, bh) = source_block_size(b.width());
    let mut surface = Surface::new(fmt);
    let mut data = Vec::new();
    // On the tile grid even if the bounds aren't, so no tile is split between two blocks.
    let mut y = b.y0 - b.y0.rem_euclid(tile);
    while y < b.y1 {
        let y1 = y.saturating_add(bh);
        let mut x = b.x0 - b.x0.rem_euclid(tile);
        while x < b.x1 {
            let x1 = x.saturating_add(bw);
            let block = Rect::new(x, y, x1, y1).intersect(&b);
            if !block.is_empty() {
                write_converted(&mut surface, &photocraft_compose::render(doc, block), transform.as_ref(), &mut data)?;
            }
            x = x1;
        }
        y = y1;
    }
    surface.prune();
    Ok(surface)
}

/// Decode/composite into the destination profile. A cache hit from another profile
/// cannot be reused merely because the channel model and bit depth happen to match.
pub fn source_image_in_profile(file_name: &str, bytes: &[u8], fmt: PixelFormat, target: &Profile) -> Result<SourceImage> {
    let key = cache_key(bytes, fmt, target);
    if let Some(image) = cache_get(&key) {
        return Ok(image);
    }
    let doc = decode_source(file_name, bytes)?;
    let projected = crate::vector_integration::project_for_output(&doc)?;
    let surface = source_surface(&projected, fmt, target)?;
    let image = SourceImage { surface: Arc::new(surface), bounds: doc.bounds() };
    cache_put(key, image.clone());
    Ok(image)
}

fn developed_image_in_profile(file_name: &str, bytes: &[u8], fmt: PixelFormat, settings: &Value, target: &Profile) -> Result<SourceImage> {
    let mut hash = blake3::Hasher::new();
    hash.update(bytes);
    hash.update(b"\0develop\0");
    hash.update(settings.to_string().as_bytes());
    let key = (*hash.finalize().as_bytes(), fmt, target.content_hash());
    if let Some(image) = cache_get(&key) {
        return Ok(image);
    }
    let doc = crate::develop_layer_cmds::developed_doc(file_name, bytes, settings)?;
    let surface = source_surface(&doc, fmt, target)?;
    let image = SourceImage { surface: Arc::new(surface), bounds: doc.bounds() };
    cache_put(key, image.clone());
    Ok(image)
}

/// A plain raster crosses directly into `target`; anything else is flattened first.
fn source_surface(doc: &Document, fmt: PixelFormat, target: &Profile) -> Result<Surface> {
    plain_image_surface(doc, fmt, target)?.map_or_else(|| flattened_surface(doc, fmt, target), Ok)
}

/// A plain raster can cross directly between device profiles. Going through an
/// RGB composite first would clip out-of-sRGB Lab/CMYK colours unnecessarily.
fn plain_image_surface(doc: &Document, fmt: PixelFormat, target: &Profile) -> Result<Option<Surface>> {
    let Some(surface) = plain_layer_surface(doc, doc.pixel_format()) else {
        return Ok(None);
    };
    if target.color_space != crate::color_cmds::mode_space(fmt.mode) {
        return Err(other("smart-object destination profile does not match its pixel format"));
    }
    let pixels = crate::edit_cmds::Clip {
        surface: photocraft_algo::resample::crop_surface(&surface, doc.bounds()),
        bounds: doc.bounds(),
        profile: crate::color_cmds::document_profile(doc),
        source: None,
    };
    // Reuse the bounded per-tile device conversion, without touching session clipboard state.
    let surface = pixels.converted(target, PixelFormat { alpha: true, ..fmt }, Intent::RelativeColorimetric, true)?;
    Ok(Some(if fmt.alpha { surface } else { surface.convert(fmt) }))
}

/// A developed photo is one plain, opaque raster layer: in the document's own pixel format its
/// composite is that layer's pixels. Taking them skips flattening and converting back (about
/// 0.5 s of each re-develop of a 21 MP raw).
fn plain_layer_surface(doc: &Document, fmt: PixelFormat) -> Option<Surface> {
    // Spot channels contribute a separate backdrop even with one plain raster.
    if doc.mode == ColorMode::Multichannel {
        return None;
    }
    let [l] = doc.layers.as_slice() else { return None };
    let LayerContent::Raster(s) = &l.content else { return None };
    let plain = l.visible
        && l.opacity == 1.0
        && l.fill_opacity == 1.0
        && l.blend == photocraft_doc::BlendMode::Normal
        && l.mask.is_none()
        && l.vector_mask.is_none()
        && !photocraft_compose::effects::has_effects(l)
        && l.excluded_channels == 0
        && l.blend_if == photocraft_doc::BlendIf::default()
        && s.format() == fmt
        && doc.pixel_format() == fmt
        && fmt.alpha
        && s.default_pixel().last() == Some(&0.0);
    plain.then(|| s.clone())
}

/// Layer › Smart Objects › Stack Mode: the source's layers (or, when it holds a single group, the
/// group's layers) combined per pixel with `mode`. Cached like [`source_image_in_profile`], keyed by mode.
pub fn stack_image_in_profile(file_name: &str, bytes: &[u8], fmt: PixelFormat, mode: photocraft_doc::StackMode, target: &Profile) -> Result<SourceImage> {
    use photocraft_algo::stack::Stat;
    let mut key = cache_key(bytes, fmt, target);
    key.0 = *blake3::hash(&[&key.0[..], b"stack:", mode.id().as_bytes()].concat()).as_bytes();
    if let Some(img) = cache_get(&key) {
        return Ok(img);
    }
    let doc = decode_source(file_name, bytes)?;
    let doc = crate::vector_integration::project_for_output(&doc)?;
    let mut frame_doc = doc.clone();
    frame_doc.layers.clear();
    let layers: &[Layer] = match doc.layers.as_slice() {
        [only] if only.is_group() => only.children().unwrap_or_default(),
        all => all,
    };
    let bounds = doc.bounds();
    let frames: Vec<Vec<[f32; 4]>> = layers
        .iter()
        .filter(|l| l.visible)
        .map(|l| {
            let mut one = l.clone();
            one.blend = BlendMode::Normal;
            one.clipped = false;
            // Layer-only rendering otherwise loses the document's ICC/pattern/symbol context.
            frame_doc.layers.clear();
            frame_doc.layers.push(one);
            photocraft_compose::render(&frame_doc, bounds).px
        })
        .collect();
    if frames.is_empty() {
        return Err(EngineError::Other("the smart object's contents have no visible layers".into()));
    }
    let stat = match mode {
        photocraft_doc::StackMode::Entropy => Stat::Entropy,
        photocraft_doc::StackMode::Kurtosis => Stat::Kurtosis,
        photocraft_doc::StackMode::Maximum => Stat::Maximum,
        photocraft_doc::StackMode::Mean => Stat::Mean,
        photocraft_doc::StackMode::Median => Stat::Median,
        photocraft_doc::StackMode::Minimum => Stat::Minimum,
        photocraft_doc::StackMode::Range => Stat::Range,
        photocraft_doc::StackMode::Skewness => Stat::Skewness,
        photocraft_doc::StackMode::StandardDeviation => Stat::StandardDeviation,
        photocraft_doc::StackMode::Summation => Stat::Summation,
        photocraft_doc::StackMode::Variance => Stat::Variance,
    };
    let buf = photocraft_compose::Buffer { rect: bounds, px: photocraft_algo::stack::combine(&frames, stat) };
    let img = SourceImage { surface: Arc::new(buffer_to_surface(&buf, fmt, &crate::color_cmds::composite_profile(&doc), target)?), bounds };
    cache_put(key, img.clone());
    Ok(img)
}

// Rendering

/// `top` blended over `base` with `mode` at `opacity` (a smart filter's blending options).
fn blend_surfaces(base: &Surface, top: &Surface, mode: BlendMode, opacity: f32) -> Surface {
    let fmt = base.format();
    let area = base.content_bounds().union(&top.content_bounds());
    let mut out = base.clone();
    if area.is_empty() {
        return out;
    }
    let n = fmt.channels();
    let (b, t) = (base.read_region(area), top.read_region(area));
    let mut o = vec![0.0f32; b.len()];
    for ((bp, tp), op) in b.chunks_exact(n).zip(t.chunks_exact(n)).zip(o.chunks_exact_mut(n)) {
        let rgba = photocraft_color::blend::composite(mode, photocraft_raster::to_rgba(&fmt, bp), photocraft_raster::to_rgba(&fmt, tp), opacity);
        photocraft_raster::from_rgba_into(&fmt, rgba, op);
    }
    out.write_region(area, &o);
    out.prune();
    out
}

/// Runs the smart filter stack on the placed (unfiltered) content in a document whose RGB profile
/// is `profile` (the Camera Raw Filter converts through it; `None` = sRGB). `Err` when the
/// requesting session's gate denies a stored filter (see [`crate::filters::apply_filter_to_surface_in`]).
pub(crate) fn apply_smart_filters_in(placed: &Surface, sm: &SmartObject, canvas: Rect, profile: Option<&photocraft_cms::Profile>) -> Result<Surface> {
    if !sm.filters_enabled || !sm.smart_filters.iter().any(|f| f.visible) {
        return Ok(placed.clone());
    }
    let mut cur = placed.clone();
    // Edge pixels repeat at the canvas ∪ placed-content edge, as for layer filters.
    let extent = canvas.union(&placed.content_bounds());
    for f in sm.smart_filters.iter().filter(|f| f.visible) {
        // Unknown ids (e.g. Photoshop filters we don't implement) leave the pixels alone.
        let Some(out) = crate::filters::apply_filter_to_surface_in(&f.command, &f.params, &cur, canvas, None, extent, profile)? else { continue };
        cur = if f.blend == BlendMode::Normal && f.opacity >= 1.0 { out } else { blend_surfaces(&cur, &out, f.blend, f.opacity.clamp(0.0, 1.0)) };
    }
    Ok(match sm.filter_mask.as_ref().filter(|m| m.enabled) {
        Some(m) => photocraft_compose::filter_mask::mix(placed, &cur, m),
        None => cur,
    })
}

/// Stored filters can come from a file or another layer: checks them all against the session's
/// gate, before the source is decoded.
fn authorize_filters(sm: &SmartObject) -> Result<()> {
    for f in sm.smart_filters.iter().filter(|f| sm.filters_enabled && f.visible) {
        crate::jobs::authorize_render_command(&f.command, &f.params)?;
    }
    Ok(())
}

/// Renders a smart object from its source. `Ok(None)` when the source is unavailable (a missing
/// linked file, or a PSD placed layer without embedded data): callers keep the existing cache.
pub fn render(doc: &Document, sm: &SmartObject) -> Result<Option<Surface>> {
    authorize_filters(sm)?;
    let Some((name, bytes)) = source_bytes(&doc.metadata, &sm.source) else { return Ok(None) };
    render_image(doc, sm, &source_image(doc, sm, &name, &bytes)?).map(Some)
}

/// Places the decoded source `img` and runs the smart filters over it.
fn render_image(doc: &Document, sm: &SmartObject, img: &SourceImage) -> Result<Surface> {
    // Through the warp (source space) and the transform in one pass; whole-pixel moves are exact.
    let placed = match &sm.perspective {
        Some(p) => photocraft_algo::warp::place_source_projective(&img.surface, img.bounds, &Homography(*p), sm.warp.as_ref()),
        None => photocraft_algo::warp::place_source(&img.surface, img.bounds, &sm.transform, sm.warp.as_ref()),
    };
    let profile = sm
        .smart_filters
        .iter()
        .any(|f| f.command == crate::develop_filter_cmds::DEVELOP || f.command == crate::lens_cmds::RAW)
        .then(|| crate::color_cmds::composite_profile(doc));
    let cmyk = photocraft_compose::cmyk_space(doc);
    photocraft_color::convert::with_cmyk_space(cmyk.as_ref(), || apply_smart_filters_in(&placed, sm, doc.bounds(), profile.as_deref()))
}

/// Decodes a smart object's source as it renders: developed, stacked or composited, in the
/// document's profile.
fn source_image(doc: &Document, sm: &SmartObject, name: &str, bytes: &[u8]) -> Result<SourceImage> {
    let target = crate::color_cmds::document_profile(doc);
    match (&sm.develop, sm.stack_mode) {
        (Some(d), _) => developed_image_in_profile(name, bytes, doc.pixel_format(), &d.settings, &target),
        (None, Some(mode)) => stack_image_in_profile(name, bytes, doc.pixel_format(), mode, &target),
        (None, None) => source_image_in_profile(name, bytes, doc.pixel_format(), &target),
    }
}

/// The contents' own box in source pixels. `Ok(None)` when the source is unavailable.
fn source_box(doc: &Document, sm: &SmartObject) -> Result<Option<Rect>> {
    let Some((name, bytes)) = source_bytes(&doc.metadata, &sm.source) else { return Ok(None) };
    Ok(Some(source_image(doc, sm, &name, &bytes)?.bounds))
}

/// The smart object's pixels below smart filter `index` (the input that filter edits): the placed
/// source and the filters under it, without the filter mask. `Ok(None)` when the source is
/// unavailable.
pub fn render_below_filter(doc: &Document, sm: &SmartObject, index: usize) -> Result<Option<Surface>> {
    let mut below = sm.clone();
    below.smart_filters.truncate(index);
    below.filter_mask = None;
    render(doc, &below)
}

/// Re-renders smart layer `l` (which lives in `doc`) in place. Returns false if its source is
/// unavailable (the cache is then left alone).
pub fn refresh_layer(doc: &Document, l: &mut Layer) -> Result<bool> {
    let LayerContent::Smart(sm) = &mut l.content else { return Ok(false) };
    match render(doc, sm)? {
        Some(px) => {
            sm.cache = Some(px);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Re-renders the smart object `id` of `doc`.
pub fn refresh(doc: &mut Document, id: LayerId) -> Result<bool> {
    let mut l = doc.layer(id).cloned().ok_or(EngineError::NoLayer(id))?;
    if !matches!(l.content, LayerContent::Smart(_)) {
        return Err(other("the layer is not a smart object"));
    }
    let ok = refresh_layer(doc, &mut l)?;
    if ok && let Some(dst) = doc.layer_mut(id) {
        dst.content = l.content;
    }
    Ok(ok)
}

fn refresh_or_fail(doc: &mut Document, id: LayerId) -> Result<()> {
    require_source(refresh(doc, id)?)
}

/// The size to record for a linked source whose contents' box is `bounds`. A developed source has
/// none: its settings can crop it while the file stays the same.
pub(crate) fn linked_size(sm: &SmartObject, bounds: Rect) -> Option<Size> {
    (matches!(sm.source, SmartSource::Linked { .. }) && sm.develop.is_none() && !bounds.is_empty()).then(|| bounds.size())
}

/// Re-renders the smart object `id` after its source changed and records a linked source's size.
/// With `recentre`, an unscaled object whose source has another size than the recorded one keeps
/// its centre. The size and the pixels come from one read, so they describe the same file.
/// Returns false if the source is unavailable.
fn refresh_source(doc: &mut Document, id: LayerId, recentre: bool) -> Result<bool> {
    let mut sm = smart(doc, id)?.clone();
    authorize_filters(&sm)?;
    let Some((name, bytes)) = source_bytes(&doc.metadata, &sm.source) else { return Ok(false) };
    let img = source_image(doc, &sm, &name, &bytes)?;
    let size = linked_size(&sm, img.bounds);
    if recentre
        && sm.warp.is_none()
        && sm.perspective.is_none()
        && sm.transform.m[..4] == [1.0, 0.0, 0.0, 1.0]
        && let (Some(old), Some(new)) = (sm.source_size, size)
    {
        sm.transform.m[4] += (f64::from(old.width) - f64::from(new.width)) / 2.0;
        sm.transform.m[5] += (f64::from(old.height) - f64::from(new.height)) / 2.0;
    }
    sm.cache = Some(render_image(doc, &sm, &img)?);
    sm.source_size = size;
    *smart_mut(doc, id)? = sm;
    Ok(true)
}

fn refresh_source_or_fail(doc: &mut Document, id: LayerId, recentre: bool) -> Result<()> {
    require_source(refresh_source(doc, id, recentre)?)
}

fn require_source(refreshed: bool) -> Result<()> {
    if refreshed { Ok(()) } else { Err(other("the smart object's contents are unavailable (missing linked file?), so it can't be re-rendered")) }
}

fn smart(doc: &Document, id: LayerId) -> Result<&SmartObject> {
    match &doc.layer(id).ok_or(EngineError::NoLayer(id))?.content {
        LayerContent::Smart(sm) => Ok(sm),
        _ => Err(other("the layer is not a smart object")),
    }
}

fn smart_mut(doc: &mut Document, id: LayerId) -> Result<&mut SmartObject> {
    match &mut doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?.content {
        LayerContent::Smart(sm) => Ok(sm),
        _ => Err(other("the layer is not a smart object")),
    }
}

fn mask_from_selection(sel: &Surface) -> LayerMask {
    LayerMask { surface: sel.clone(), enabled: true, linked: true, density: 1.0, feather: 0.0 }
}

/// Appends a smart filter (from a `filter.*` command) and re-renders. A selection becomes the
/// filter mask, as in Photoshop. Without a renderable source the filter is applied to the cached
/// pixels (and still recorded).
pub(crate) fn add_smart_filter(doc: &mut Document, id: LayerId, sf: photocraft_doc::SmartFilter, selection: Option<&Surface>) -> Result<()> {
    let canvas = doc.bounds();
    let renderable = source_bytes(&doc.metadata, &smart(doc, id)?.source).is_some();
    let profile = crate::color_cmds::composite_profile(doc);
    let sm = smart_mut(doc, id)?;
    if renderable {
        refuse_kept_filter(sm, None)?;
        if let Some(sel) = selection
            && sm.filter_mask.is_none()
        {
            sm.filter_mask = Some(mask_from_selection(sel));
        }
        sm.smart_filters.push(sf);
        return refresh_or_fail(doc, id);
    }
    let bounds = selection.map(Surface::content_bounds).filter(|b| !b.is_empty()).unwrap_or(canvas);
    let cache = sm.cache.as_ref().ok_or_else(|| other("smart object has no pixels"))?;
    let out = crate::filters::apply_filter_to_surface_in(&sf.command, &sf.params, cache, bounds, selection, canvas, Some(&profile))?
        .ok_or_else(|| other(format!("unknown filter {}", sf.command)))?;
    sm.cache = Some(out);
    sm.smart_filters.push(sf);
    Ok(())
}

/// Rounds float noise off a composed transform (scale 0.1 then 10 should be exactly 1), so
/// repeated transforms land back on exact, lossless placements.
pub(crate) fn snap_affine(a: Affine) -> Affine {
    Affine { m: a.m.map(|v| if (v - v.round()).abs() < 1e-9 { v.round() } else { v }) }
}

/// Where the smart object's source pixels land in the document: its projective map (Distort,
/// Perspective) or its affine transform.
pub fn placement(sm: &SmartObject) -> Homography {
    sm.perspective.map(Homography).unwrap_or_else(|| affine_homography(&sm.transform))
}

pub(crate) fn affine_homography(a: &Affine) -> Homography {
    let [a, b, c, d, e, f] = a.m;
    Homography([a, c, e, b, d, f, 0.0, 0.0, 1.0])
}

/// Sets where the source lands. An affine map is stored exactly in `transform` (no
/// `perspective`); a projective one in `perspective`, with `transform` its affine approximation at
/// the source origin (for code that only needs scale and position).
pub(crate) fn set_placement(sm: &mut SmartObject, h: Homography) {
    let m = h.0;
    let n = if m[8].abs() > 1e-12 { m.map(|v| v / m[8]) } else { m };
    if n[6].abs() < 1e-12 && n[7].abs() < 1e-12 {
        sm.transform = snap_affine(Affine { m: [n[0], n[3], n[1], n[4], n[2], n[5]] });
        sm.perspective = None;
        return;
    }
    let h = Homography(n);
    let (o, x, y) = (h.apply(0.0, 0.0), h.apply(1.0, 0.0), h.apply(0.0, 1.0));
    sm.transform = Affine { m: [x.0 - o.0, x.1 - o.1, y.0 - o.0, y.1 - o.1, o.0, o.1] };
    sm.perspective = Some(n);
}

/// Composes `a` (document → document) onto the smart object's placement.
pub(crate) fn transform_placement(sm: &mut SmartObject, a: &Affine) {
    match sm.perspective {
        None => sm.transform = snap_affine(a.mul(&sm.transform)),
        Some(_) => set_placement(sm, affine_homography(a).mul(&placement(sm))),
    }
}

/// Layer › Smart Objects › Reset Transform: the placement goes back to 100 % of the current
/// contents' own size with rotation, skew, Distort and Perspective cleared, centred where the
/// object sits now. Photoshop resets the *transform*, so the Warp (kept in source space) and the
/// smart filters stay as they are.
fn reset_transform(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let sm = smart(&st.doc, id)?;
    // 100 % maps the contents' own box one-to-one onto the document.
    let b = source_box(&st.doc, sm)?.ok_or_else(|| other("the smart object's contents are unavailable"))?;
    let (cx, cy) = ((f64::from(b.x0) + f64::from(b.x1)) / 2.0, (f64::from(b.y0) + f64::from(b.y1)) / 2.0);
    let old = placement(sm);
    let (dx, dy) = old.apply(cx, cy);
    let to = Affine { m: [1.0, 0.0, 0.0, 1.0, dx - cx, dy - cy] };
    let new = affine_homography(&to);
    // Everything the accumulated transform moved the pixels by, so a linked mask and the Smart
    // Filter mask follow the placement back as they do under Free Transform.
    let rel = new.mul(&old.inverse().ok_or_else(|| other("the smart object has a degenerate transform"))?);
    if ![dx, dy, cx, cy].iter().all(|v| v.is_finite()) || !rel.0.iter().all(|v| v.is_finite()) {
        return Err(other("the smart object's placement is not a usable transform"));
    }
    s.edit("Reset Transform", |doc, _| {
        let group = crate::transform_cmds::group_locks(doc, id);
        let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
        // The step from a Distorted placement to an axis-aligned one is not affine.
        crate::transform_cmds::transform_layer(None, group, l, &rel, None, Interp::Bicubic)?;
        // `new ∘ old⁻¹ ∘ old` only lands on the reset map to within float noise, and could leave a
        // Distort placement behind as a nearly affine one: store the exact map before rendering.
        if let LayerContent::Smart(sm) = &mut l.content {
            set_placement(sm, new);
            sm.source_size = linked_size(sm, b);
        }
        let snapshot = doc.clone();
        if let Some(l) = doc.layer_mut(id) {
            crate::transform_cmds::refresh_text(&snapshot, l)?;
        }
        Ok(json!({"layer": id.0, "transform": to.m}))
    })
}

/// Moves a smart object by whole pixels without re-rendering.
pub(crate) fn shift_smart(sm: &mut SmartObject, dx: i32, dy: i32) {
    transform_placement(sm, &Affine::translate(dx as f64, dy as f64));
    if let Some(c) = &mut sm.cache {
        *c = crate::layer_multi_cmds::shift_surface(c, dx, dy);
    }
    if let Some(m) = &mut sm.filter_mask {
        m.surface = crate::layer_multi_cmds::shift_surface(&m.surface, dx, dy);
    }
}

/// Forget PSD placed-layer data that no longer describes the smart object (its source changed):
/// PSD export then writes fresh placed-layer blocks and embeds the new source.
fn detach_psd(l: &mut Layer) {
    if let LayerContent::Smart(sm) = &mut l.content {
        sm.psd_raw = None;
    }
    l.psd_blocks.retain(|(k, _)| !PLACED_KEYS.contains(&k));
}

// Conversion

#[path = "smart_cmds/resources.rs"]
mod resources;

/// Moves a layer (any kind) by whole pixels without re-rendering anything.
fn shift_layer(l: &mut Layer, dx: i32, dy: i32) {
    if dx == 0 && dy == 0 {
        return;
    }
    let a = Affine::translate(dx as f64, dy as f64);
    let mv = |s: &Surface| translate_surface(s, dx, dy);
    if let Some(m) = &mut l.mask {
        m.surface = mv(&m.surface);
    }
    if let Some(vm) = &mut l.vector_mask {
        vm.path = vm.path.transform(&a);
    }
    if let Some(fc) = &mut l.fill_cache {
        fc.surface = mv(&fc.surface);
    }
    match &mut l.content {
        LayerContent::Raster(s) => *s = mv(s),
        LayerContent::Text(t) => {
            t.transform = a.mul(&t.transform);
            if let Some(c) = &mut t.cache {
                *c = mv(c);
            }
        }
        LayerContent::Shape(sh) => {
            crate::vector_cmds::transform_shape(sh, &a);
            if let Some(c) = &mut sh.cache {
                *c = mv(c);
            }
        }
        LayerContent::Smart(sm) => shift_smart(sm, dx, dy),
        LayerContent::Symbol(s) => {
            s.transform = a.mul(&s.transform);
            s.cache = s.cache.as_ref().map(mv);
        }
        LayerContent::Group(g) => g.children.iter_mut().for_each(|c| shift_layer(c, dx, dy)),
        LayerContent::Adjustment(_) | LayerContent::Fill(_) => {}
    }
}

fn subtree_bounds(l: &Layer, canvas: Rect) -> Rect {
    match &l.content {
        LayerContent::Group(g) => g.children.iter().map(|c| subtree_bounds(c, canvas)).fold(Rect::EMPTY, |a, b| a.union(&b)),
        LayerContent::Adjustment(_) | LayerContent::Fill(_) => canvas,
        _ => l.surface().map_or(Rect::EMPTY, Surface::content_bounds),
    }
}

fn any_layer(l: &Layer, f: &dyn Fn(&Layer) -> bool) -> bool {
    f(l) || l.children().is_some_and(|c| c.iter().any(|c| any_layer(c, f)))
}

/// Builds the smart-object layer replacing `l` in `doc`: the layer (with its mask, effects and
/// fill opacity) becomes a nested document cropped to its rendered bounds; visibility, opacity,
/// blend mode, clipping and label stay on the smart layer. The cache is the exact composite, so
/// the document looks the same before and after. Editable vector/type and canvas-relative
/// paint retain the original canvas coordinate frame and native resources inside the source.
pub fn layer_to_smart(doc: &Document, l: &Layer) -> Result<Layer> {
    let canvas = doc.bounds();
    let background = l.name == "Background" && l.locks.position;
    let mut inner = l.clone();
    inner.visible = true;
    inner.opacity = 1.0;
    inner.clipped = false;
    inner.locks = Default::default();
    if !(inner.is_group() && inner.blend == BlendMode::PassThrough) {
        inner.blend = BlendMode::Normal;
    }
    if background {
        inner.name = "Layer 0".into();
    }
    let mut sub = Document::new(format!("{}.pcraft", l.name), doc.size, doc.mode, doc.depth);
    sub.resolution_dpi = doc.resolution_dpi;
    sub.icc_profile = doc.icc_profile.clone();
    sub.global_light = doc.global_light;
    sub.layers = vec![inner];
    resources::inherit(doc, &mut sub)?;
    if any_layer(l, &|x| matches!(x.content, LayerContent::Smart(_)))
        || sub.symbols.iter().flat_map(|master| &master.layers).any(|layer| any_layer(layer, &|x| matches!(x.content, LayerContent::Smart(_))))
    {
        // Nested PSD placed layers, including those inside symbol masters,
        // resolve their embedded UUID sources through this document context.
        sub.metadata.psd_global_blocks = doc.metadata.psd_global_blocks.clone();
    }
    let keep_canvas = resources::keep_canvas(l);

    let has_fx = any_layer(l, &|x| x.effects.enabled && !x.effects.items.is_empty());
    let region = if keep_canvas { canvas } else { subtree_bounds(l, canvas).union(&canvas).inflate(if has_fx { 256 } else { 0 }) };
    let projected = crate::vector_integration::project_for_output(&sub)?;
    let buf = photocraft_compose::render(&projected, region);
    let w = region.width() as usize;
    let mut b = Rect::EMPTY;
    for (i, p) in buf.px.iter().enumerate() {
        if p[3] > 0.0 {
            let (x, y) = (region.x0 + (i % w) as i32, region.y0 + (i / w) as i32);
            b = b.union(&Rect::new(x, y, x + 1, y + 1));
        }
    }
    if b.is_empty() {
        return Err(other("the layer is empty, so there is nothing to convert"));
    }
    if keep_canvas {
        b = canvas;
    }
    let fmt = doc.pixel_format();
    let target = crate::color_cmds::document_profile(doc);
    let mut cache = match plain_layer_surface(&projected, fmt) {
        Some(surface) => surface,
        None => buffer_to_surface(&buf, fmt, &crate::color_cmds::composite_profile(&sub), &target)?,
    };
    cache = photocraft_algo::resample::crop_surface(&cache, b);
    cache.prune();

    shift_layer(&mut sub.layers[0], -b.x0, -b.y0);
    sub.size = Size::new(b.width(), b.height());
    let bytes = encode_source(&sub)?;
    // Seed the decode cache with the composite we already have.
    cache_put(cache_key(&bytes, fmt, &target), SourceImage { surface: Arc::new(translate_surface(&cache, -b.x0, -b.y0)), bounds: sub.bounds() });

    let source = SmartSource::Embedded { file_name: sub.name.clone(), bytes: Arc::new(bytes) };
    let mut out = Layer::new(
        if background { "Layer 0".to_string() } else { l.name.clone() },
        LayerContent::Smart(SmartObject::new(source, Affine::translate(b.x0 as f64, b.y0 as f64), Some(cache))),
    );
    out.visible = l.visible;
    out.opacity = l.opacity;
    out.blend = if l.blend == BlendMode::PassThrough { BlendMode::Normal } else { l.blend };
    out.clipped = l.clipped;
    out.label = l.label;
    if !background {
        out.locks = l.locks;
    }
    Ok(out)
}

fn convert(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    s.edit("Convert to Smart Object", |doc, active| {
        let l = doc.layer(id).ok_or(EngineError::NoLayer(id))?;
        let so = layer_to_smart(doc, l)?;
        let new_id = so.id;
        let path = doc.path_of(id).ok_or(EngineError::NoLayer(id))?;
        *doc.layer_at_mut(&path).ok_or(EngineError::NoLayer(id))? = so;
        *active = Some(new_id);
        Ok(json!({"layer": new_id.0}))
    })
}

// Contents

fn via_copy(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    s.edit("New Smart Object via Copy", |doc, active| {
        let src = doc.layer(id).ok_or(EngineError::NoLayer(id))?;
        let mut copy = src.duplicate();
        copy.name = format!("{} copy", src.name);
        if let LayerContent::Smart(sm) = &mut copy.content {
            if let Some((to_old, to_new)) = replace_fit::psd_units_fit(doc, sm) {
                replace_fit::compose_fit(sm, &to_old, &to_new);
            }
            // Independent contents: resolve to embedded bytes and drop the shared PSD uuid.
            if let Some((file_name, bytes)) = source_bytes(&doc.metadata, &sm.source) {
                sm.source = SmartSource::Embedded { file_name, bytes };
                sm.source_size = None;
            }
        } else {
            return Err(other("the layer is not a smart object"));
        }
        detach_psd(&mut copy);
        let new_id = doc.insert_above(Some(id), copy);
        *active = Some(new_id);
        Ok(json!({"layer": new_id.0}))
    })
}

fn path_param<'a>(cmd: &str, p: &'a Value) -> Result<&'a str> {
    p.get("path").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| bad(cmd, "pass `path`"))
}

/// Swaps a smart object's source, keeping its filters, and re-renders. `fit` puts other artwork
/// into the frame the old contents filled; a new reference to the same artwork keeps the transform.
fn set_source(
    s: &mut Session,
    p: &Value,
    label: &str,
    keep_psd: bool,
    fit: bool,
    make: impl FnOnce(&Metadata, &SmartSource) -> Result<SmartSource>,
) -> Result<Value> {
    let id = layer_param(s, p)?;
    s.edit(label, |doc, _| {
        if !keep_psd {
            replace_fit::restate_psd_placement(doc, id)?;
        }
        let frame = if fit { replace_fit::contents_frame(doc, smart(doc, id)?) } else { None };
        let new = make(&doc.metadata, &smart(doc, id)?.source)?;
        let previous_source = crate::develop_layer_cmds::source_of(smart(doc, id)?).map(str::to_owned);
        let keeps_origin = keep_psd || p.get("path").and_then(Value::as_str) == previous_source.as_deref();
        let sm = smart_mut(doc, id)?;
        sm.source = new;
        if !keeps_origin && let Some(link) = sm.develop.as_mut() {
            link.library = None;
            link.photo = None;
            link.source = None;
        }
        if !keep_psd {
            detach_psd(doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?);
        }
        let warnings = if fit { replace_fit::fit_contents(doc, id, frame)? } else { Vec::new() };
        refresh_source_or_fail(doc, id, false)?;
        Ok(json!({"layer": id.0, "warnings": warnings}))
    })
}

fn replace_contents(s: &mut Session, p: &Value) -> Result<Value> {
    let path = path_param("layer.smartObjects.replaceContents", p)?.to_string();
    let bytes = photocraft_format::read_file(std::path::Path::new(&path)).map_err(|e| other(format!("can't read {path}: {e}")))?;
    let name = base_name(&path);
    decode_source(&name, &bytes)?; // fail before touching the document
    set_source(s, p, "Replace Contents", false, true, |_, _| Ok(SmartSource::Embedded { file_name: name, bytes: Arc::new(bytes) }))
}

/// Gives smart object `id` `source` as its contents, placed by `transform`; its smart filters
/// re-render over them. The warp, Distort/Perspective, stack mode and develop settings belonged to
/// the old contents and are cleared: any of them would move or resize the new ones.
pub(crate) fn replace_placed_contents(doc: &mut Document, id: LayerId, source: SmartSource, transform: Affine) -> Result<()> {
    let sm = smart_mut(doc, id)?;
    sm.source = source;
    sm.transform = transform;
    sm.perspective = None;
    sm.warp = None;
    sm.stack_mode = None;
    sm.develop = None;
    detach_psd(doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?);
    refresh_source_or_fail(doc, id, false)
}

/// Writes the smart object's file as it is. To a path with another extension (a `.png` for
/// `.psb` or `.pcraft` contents) the contents are opened and exported in that format instead.
fn export_contents(s: &mut Session, p: &Value) -> Result<Value> {
    let path = path_param("layer.smartObjects.exportContents", p)?;
    let id = layer_param(s, p)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let (name, bytes) = source_bytes(&st.doc.metadata, &smart(&st.doc, id)?.source).ok_or_else(|| other("the smart object's contents are unavailable"))?;
    let ext = |f: &str| {
        let e = std::path::Path::new(f).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        e.map(|e| match e.as_str() {
            "jpeg" => "jpg".to_string(),
            "tiff" => "tif".to_string(),
            _ => e,
        })
    };
    if ext(path).is_none() || ext(path) == ext(&name) {
        crate::file_cmds::write_file(path, &bytes)?;
        return Ok(json!({"path": path, "fileName": name, "bytes": bytes.len(), "converted": false}));
    }
    let contents = decode_source(&name, &bytes)?;
    // An untrusted session's stored paths are document data: a PSD of the contents embeds none
    // of the files their own linked smart objects name.
    let opts = photocraft_io::ExportOptions { read_linked_files: !crate::jobs::authorization_installed(), ..Default::default() };
    let r = photocraft_io::export(&contents, path, &opts).map_err(|e| other(format!("can't export the contents as {}: {e}", base_name(path))))?;
    crate::file_cmds::write_file(path, &r.bytes)?;
    Ok(json!({"path": path, "fileName": name, "bytes": r.bytes.len(), "converted": true, "warnings": r.warnings}))
}

fn edit_contents(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let parent = st.doc.id;
    let (name, bytes) = source_bytes(&st.doc.metadata, &smart(&st.doc, id)?.source).ok_or_else(|| other("the smart object's contents are unavailable"))?;
    let mut child = decode_source(&name, &bytes)?;
    // Bundles keep their document id; each open copy needs its own.
    child.id = DocId::fresh();
    child.name = name;
    let index = s.add_document(child, None);
    // Admission may replace an ID already owned by another open document.
    let child_id = s.documents().get(index).ok_or(EngineError::NoDocument)?.doc.id;
    s.smart_links.retain(|l| l.child != child_id);
    s.smart_links.push(SmartLink { child: child_id, parent, layer: id });
    Ok(json!({"document": index, "parentLayer": id.0}))
}

/// Writes an Edit Contents document back into its parent smart object (one undoable step in the
/// parent) and marks it saved. Returns false if `index` isn't an Edit Contents document.
pub fn commit_child(s: &mut Session, index: usize) -> Result<bool> {
    let Some(st) = s.docs.get(index) else { return Ok(false) };
    let child = st.doc.clone();
    let Some(link) = s.smart_links.iter().find(|l| l.child == child.id).copied() else { return Ok(false) };
    let parent = s.docs.iter().position(|d| d.doc.id == link.parent).ok_or_else(|| other("the smart object's document was closed"))?;
    let bytes = Arc::new(encode_source(&child)?);
    let prev = s.active;
    s.active = Some(parent);
    let r = s.edit("Edit Contents", |doc, _| {
        replace_fit::restate_psd_placement(doc, link.layer)?;
        let sm = smart_mut(doc, link.layer)?;
        let stem = match &sm.source {
            SmartSource::Embedded { file_name, .. } => file_name.rsplit_once('.').map_or(file_name.as_str(), |(a, _)| a).to_string(),
            SmartSource::Linked { .. } => child.name.rsplit_once('.').map_or(child.name.as_str(), |(a, _)| a).to_string(),
        };
        sm.source = SmartSource::Embedded { file_name: format!("{stem}.pcraft"), bytes: bytes.clone() };
        detach_psd(doc.layer_mut(link.layer).ok_or(EngineError::NoLayer(link.layer))?);
        refresh_source_or_fail(doc, link.layer, false)
    });
    s.active = prev;
    r?;
    if let Some(st) = s.docs.get_mut(index) {
        st.saved_revision = st.revision;
    }
    Ok(true)
}

/// An edited Edit Contents document updates its parent; afterwards it is clean, so closing it
/// can't be refused. Commands that close several documents call this on each first.
pub(crate) fn commit_if_edited(s: &mut Session, index: usize) -> Result<()> {
    let Some(st) = s.docs.get(index) else { return Ok(()) };
    if st.is_dirty() && s.smart_links.iter().any(|l| l.child == st.doc.id) {
        commit_child(s, index)?;
    }
    Ok(())
}

/// Called before a document closes: an edited Edit Contents document updates its parent. If that
/// fails the close is refused, so the edits stay open instead of being lost.
pub(crate) fn on_close(s: &mut Session, index: usize, discard: bool) -> Result<()> {
    let Some(id) = s.docs.get(index).map(|st| st.doc.id) else { return Ok(()) };
    if !discard {
        commit_if_edited(s, index)?;
    }
    s.smart_links.retain(|l| l.child != id && l.parent != id);
    // Decoded sources are shared by content hash across documents, so the closing document's
    // can't be told apart: drop them all. Other documents decode again on their next re-render.
    if s.docs.get(index).is_some_and(|st| st.doc.walk().iter().any(|(_, _, l)| matches!(l.content, LayerContent::Smart(_)))) {
        purge_source_cache();
    }
    Ok(())
}

fn is_smart_child(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    if s.smart_links.iter().any(|l| l.child == d.doc.id) { Ok(()) } else { Err("this document isn't smart object contents".into()) }
}

fn update_all(s: &mut Session) -> Result<Value> {
    let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
    let embedded = photocraft_io::linked::embedded_uuids(&doc.metadata);
    let ids: Vec<LayerId> = doc
        .walk()
        .into_iter()
        .filter(|(_, _, l)| matches!(&l.content, LayerContent::Smart(sm) if matches!(&sm.source, SmartSource::Linked { path } if !embedded.contains(path))))
        .map(|(_, _, l)| l.id)
        .collect();
    let mut updated = Vec::new();
    s.edit("Update All Modified Content", |doc, _| {
        for id in &ids {
            if refresh_source(doc, *id, true)? {
                updated.push(id.0);
            }
        }
        Ok(())
    })?;
    Ok(json!({"updated": updated}))
}

// Smart filter editing

fn edit_filters(s: &mut Session, p: &Value, label: &str, f: impl FnOnce(&mut SmartObject) -> Result<()>) -> Result<Value> {
    edit_filters_excluding(s, p, label, |sm| {
        f(sm)?;
        Ok(None)
    })
}

/// [`edit_filters`] for an edit that may remove a filter: `f` returns the index it removed.
fn edit_filters_excluding(s: &mut Session, p: &Value, label: &str, f: impl FnOnce(&mut SmartObject) -> Result<Option<usize>>) -> Result<Value> {
    let id = layer_param(s, p)?;
    s.edit(label, |doc, _| {
        let sm = smart_mut(doc, id)?;
        let current = sm.clone();
        let removed = f(sm)?;
        if !sm.smart_filters.is_empty() {
            refuse_kept_filter(&current, removed)?;
        }
        refresh_or_fail(doc, id)?;
        Ok(json!({"layer": id.0}))
    })
}

/// Refuses to re-render `sm` while it shows a filter this build can't apply, other than the one at
/// `removed`: that filter's effect is only in the cached pixels the file came with, so a re-render
/// would lose it for good.
pub(crate) fn refuse_kept_filter(sm: &SmartObject, removed: Option<usize>) -> Result<()> {
    let mut shown = sm.smart_filters.iter().enumerate().filter(|(i, f)| sm.filters_enabled && f.visible && Some(*i) != removed);
    let Some((_, f)) = shown.find(|(_, f)| crate::commands::find(&f.command).is_none()) else { return Ok(()) };
    let name = f.params.get("name").and_then(Value::as_str).unwrap_or(&f.command);
    Err(other(format!("the {name} smart filter is not supported, so changing the smart filters would lose its effect; delete it first")))
}

fn filter_index(cmd: &str, p: &Value, sm: &SmartObject) -> Result<usize> {
    let n = sm.smart_filters.len();
    if n == 0 {
        return Err(other("the smart object has no smart filters"));
    }
    match p.get("index") {
        None => Ok(n - 1),
        Some(v) => v.as_u64().map(|i| i as usize).filter(|i| *i < n).ok_or_else(|| bad(cmd, format!("`index` must be 0..{n} (0 = bottom filter)"))),
    }
}

fn set_filter_visible(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.smartFilter.setVisible";
    edit_filters(s, p, "Smart Filter Visibility", |sm| {
        let i = filter_index(CMD, p, sm)?;
        let f = &mut sm.smart_filters[i];
        f.visible = p.get("visible").and_then(Value::as_bool).unwrap_or(!f.visible);
        Ok(())
    })
}

fn set_filter_params(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.smartFilter.setParams";
    let new = p.get("params").cloned().ok_or_else(|| bad(CMD, "pass `params` (merged into the filter's parameters, or replacing them with `replace`)"))?;
    // An editor holding all of a filter's settings replaces them, so a key it removed stops applying.
    let replace = p.get("replace").and_then(Value::as_bool).unwrap_or(false);
    let authorize = s.authorize;
    let new_map = {
        let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
        let sm = smart(doc, layer_param(s, p)?)?;
        let f = &sm.smart_filters[filter_index(CMD, p, sm)?];
        if f.command == "filter.distort.displace" && (crate::filters_ext::map_path(&new).is_some() || crate::filters_ext::map_document(&new).is_some()) {
            let request = crate::filters_ext::displace_request(&new);
            if let Some(gate) = authorize {
                gate(&f.command, &request)?;
            }
            let mut fp = crate::filters::params_for(&f.command, &request).ok_or_else(|| bad(CMD, "unreadable Displace settings"))?;
            crate::filters_ext::resolve_for_embedding(s, &mut fp, &request)?;
            match fp {
                photocraft_algo::FilterParams::Displace { map, .. } => map,
                _ => None,
            }
        } else {
            None
        }
    };
    edit_filters(s, p, "Edit Smart Filter", |sm| {
        let i = filter_index(CMD, p, sm)?;
        let f = &mut sm.smart_filters[i];
        if crate::commands::find(&f.command).is_none() {
            return Err(bad(CMD, "this smart filter isn't implemented in PhotoCraft: it is kept as is (it can only be deleted)"));
        }
        if replace {
            f.params = new;
        } else {
            match (&mut f.params, new) {
                (Value::Object(old), Value::Object(n)) => old.extend(n),
                (slot, n) => *slot = n,
            }
        }
        // The request alone can't be trusted: authorize the filter's command with the complete
        // merged params, including paths already stored in the document, before re-rendering.
        if let Some(gate) = authorize {
            gate(&f.command, &f.params)?;
        }
        if f.command == "filter.distort.displace" {
            if let Some(map) = &new_map {
                f.params = photocraft_io::smart_map::displace_embed_map(&f.params, map)
                    .ok_or_else(|| EngineError::Other(crate::filters_ext::DISPLACE_EMBED_LIMIT.into()))?;
            } else {
                crate::filters_ext::displace_settle(&mut f.params)?;
            }
        }
        Ok(())
    })
}

fn blending_options(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.smartFilter.blendingOptions";
    let blend = match p.get("blend").and_then(Value::as_str) {
        Some(b) => Some(blend_from_str(b).filter(|m| *m != BlendMode::PassThrough).ok_or_else(|| bad(CMD, format!("unknown blend mode `{b}`")))?),
        None => None,
    };
    let opacity = p.get("opacity").and_then(Value::as_f64).map(|o| if o > 1.0 { o / 100.0 } else { o } as f32);
    edit_filters(s, p, "Smart Filter Blending Options", |sm| {
        let i = filter_index(CMD, p, sm)?;
        let f = &mut sm.smart_filters[i];
        if let Some(b) = blend {
            f.blend = b;
        }
        if let Some(o) = opacity {
            f.opacity = o.clamp(0.0, 1.0);
        }
        Ok(())
    })
}

fn delete_filter(s: &mut Session, p: &Value) -> Result<Value> {
    edit_filters_excluding(s, p, "Delete Smart Filter", |sm| {
        let i = filter_index("layer.smartFilter.delete", p, sm)?;
        sm.smart_filters.remove(i);
        Ok(Some(i))
    })
}

fn move_filter(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.smartFilter.move";
    edit_filters(s, p, "Move Smart Filter", |sm| {
        let i = filter_index(CMD, p, sm)?;
        let n = sm.smart_filters.len();
        let to = p.get("to").and_then(Value::as_u64).map(|t| t as usize).filter(|t| *t < n).ok_or_else(|| bad(CMD, format!("`to` must be 0..{n}")))?;
        let f = sm.smart_filters.remove(i);
        sm.smart_filters.insert(to, f);
        Ok(())
    })
}

// Enablement

/// Whether smart-filter, contents, layer-effect or Perspective Warp command `spec` can run with `p`:
/// its precondition is checked on an explicit `"layer"` of the active document (the layer it then
/// edits) rather than on the active layer, which stays active (#466). `None` for other commands or
/// without that target.
pub(crate) fn target_enabled(s: &mut Session, spec: &CommandSpec, p: &Value) -> Option<std::result::Result<(), String>> {
    let targeted = spec.id.starts_with("layer.smartFilter.")
        || crate::layer_style::sets_effects(spec.id)
        || matches!(spec.id, PERSPECTIVE | PERSPECTIVE_SMART | "layer.smartObjects.editContents" | "layer.smartObjects.convertToLayers");
    if !targeted {
        return None;
    }
    let target = LayerId(p.get("layer")?.as_u64()?);
    let d = s.active_mut()?;
    d.doc.layer(target)?;
    let active = d.active_layer.replace(target);
    let r = (spec.enabled)(s);
    if let Some(d) = s.active_mut() {
        d.active_layer = active;
    }
    Some(r)
}

fn active_smart(s: &Session) -> std::result::Result<&SmartObject, String> {
    let d = s.active().ok_or("no document open")?;
    let id = d.active_layer.ok_or("no active layer")?;
    match &d.doc.layer(id).ok_or("no active layer")?.content {
        LayerContent::Smart(sm) => Ok(sm),
        other => Err(format!("the active layer is a {} layer, not a smart object", other.kind_name())),
    }
}
fn has_smart(s: &Session) -> std::result::Result<(), String> {
    active_smart(s).map(|_| ())
}
/// A file embedded in an opened PSD is embedded, though PSD import keeps its uuid as a `Linked` path.
fn has_linked(s: &Session) -> std::result::Result<(), String> {
    let source = &active_smart(s)?.source;
    let meta = &s.active().ok_or("no document open")?.doc.metadata;
    if photocraft_io::linked::is_embedded(meta, source) { Err("the smart object is embedded".into()) } else { Ok(()) }
}
fn has_smart_filters(s: &Session) -> std::result::Result<(), String> {
    if active_smart(s)?.smart_filters.is_empty() { Err("the smart object has no smart filters".into()) } else { Ok(()) }
}
fn has_filter_mask(s: &Session) -> std::result::Result<(), String> {
    active_smart(s)?.filter_mask.as_ref().map(|_| ()).ok_or_else(|| "the smart object has no filter mask".into())
}
fn convertible(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    let id = d.active_layer.ok_or("no active layer")?;
    d.doc.layer(id).map(|_| ()).ok_or_else(|| "no active layer".into())
}
fn not_smart(s: &Session) -> std::result::Result<(), String> {
    convertible(s)?;
    if active_smart(s).is_ok() { Err("the layer is already a smart object".into()) } else { Ok(()) }
}

macro_rules! spec {
    ($id:literal, $label:literal, $menu:expr, $params:literal, $en:expr, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: $menu, shortcut: None, params: $params, enabled: $en, run: $run, journal: true }
    };
}

const SO: &[&str] = &["Layer", "Smart Objects"];
const SF: &[&str] = &["Layer", "Smart Filter"];

pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!("layer.smartObjects.convertToSmartObject", "Convert to Smart Object", SO, r##"{"layer":id?}"##, convertible, convert),
        spec!("filter.convertForSmartFilters", "Convert for Smart Filters", &["Filter"], r##"{"layer":id?}"##, not_smart, convert),
        spec!("layer.smartObjects.newSmartObjectViaCopy", "New Smart Object via Copy", SO, r##"{"layer":id?}"##, has_smart, via_copy),
        spec!("layer.smartObjects.rasterize", "Rasterize", SO, r##"{"layer":id?}"##, has_smart, |s, p| s.execute("layer.rasterize.smartObject", p.clone())),
        spec!(
            "layer.smartObjects.editContents",
            "Edit Contents",
            SO,
            r##"{"layer":id?} → opens the contents as a new document; saving (layer.smartObjects.saveContents) or closing it updates the smart object"##,
            has_smart,
            edit_contents
        ),
        spec!(
            "layer.smartObjects.resetTransform",
            "Reset Transform",
            SO,
            r##"{"layer":id?} (the placement returns to 100 % of the current contents' own size, rotation, skew, Distort and Perspective cleared, centred where the object is; the Warp and the smart filters stay; one undo step)"##,
            has_smart,
            reset_transform
        ),
        spec!("layer.smartObjects.saveContents", "Save Contents", &[], "{} (in an Edit Contents document)", is_smart_child, |s, _| {
            let i = s.active_index().ok_or(EngineError::NoDocument)?;
            Ok(json!({"updated": commit_child(s, i)?}))
        }),
        spec!(
            "layer.smartObjects.replaceContents",
            "Replace Contents…",
            SO,
            r##"{"layer":id?,"path":str} → {layer, warnings} (the new contents and any warp fill the old contents' frame, which keeps its position, rotation and size; warnings say when that frame couldn't be measured or the contents were stretched to its shape)"##,
            has_smart,
            replace_contents
        ),
        spec!("layer.smartObjects.exportContents", "Export Contents…", SO, r##"{"layer":id?,"path":str}"##, has_smart, export_contents),
        spec!("layer.smartObjects.relinkToFile", "Relink to File…", SO, r##"{"layer":id?,"path":str}"##, has_smart, |s, p| {
            let path = path_param("layer.smartObjects.relinkToFile", p)?.to_string();
            approve_link(&path)?;
            set_source(s, p, "Relink to File", false, false, |_, _| Ok(SmartSource::Linked { path }))
        }),
        spec!("layer.smartObjects.updateModifiedContent", "Update Modified Content", SO, r##"{"layer":id?}"##, has_linked, |s, p| {
            let id = layer_param(s, p)?;
            s.edit("Update Modified Content", |doc, _| refresh_source_or_fail(doc, id, true))?;
            Ok(json!({"layer": id.0}))
        }),
        spec!(
            "layer.smartObjects.updateAllModifiedContent",
            "Update All Modified Content",
            SO,
            "{}",
            |s| s.active().map(|_| ()).ok_or_else(|| "no document open".into()),
            |s, _| update_all(s)
        ),
        spec!(
            "layer.smartObjects.convertToLayers",
            "Convert to Layers",
            SO,
            r##"{"layer":id?} (contents unpacked at the placement: one layer, or a group named after the smart object; smart filters are discarded)"##,
            has_smart,
            unpack::convert_to_layers
        ),
        spec!("layer.smartObjects.convertToEmbedded", "Convert to Embedded", SO, r##"{"layer":id?}"##, has_linked, |s, p| {
            set_source(s, p, "Convert to Embedded", true, false, |meta, src| {
                let (file_name, bytes) = source_bytes(meta, src).ok_or_else(|| other("the linked file can't be read"))?;
                Ok(SmartSource::Embedded { file_name, bytes })
            })
        }),
        spec!(
            "layer.smartObjects.convertToLinked",
            "Convert to Linked…",
            SO,
            r##"{"layer":id?,"path":str} (writes the contents there)"##,
            has_smart,
            |s, p| {
                let path = path_param("layer.smartObjects.convertToLinked", p)?.to_string();
                set_source(s, p, "Convert to Linked", false, false, |meta, src| {
                    let (_, bytes) = source_bytes(meta, src).ok_or_else(|| other("the smart object's contents are unavailable"))?;
                    crate::file_cmds::write_file(&path, &bytes)?;
                    approve_link(&path)?;
                    Ok(SmartSource::Linked { path })
                })
            }
        ),
        // Smart filters
        spec!(
            "layer.smartFilter.disableSmartFilters",
            "Disable Smart Filters",
            SF,
            r##"{"layer":id?,"enabled":bool? (default: toggle)}"##,
            has_smart_filters,
            |s, p| {
                edit_filters(s, p, "Disable Smart Filters", |sm| {
                    sm.filters_enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(!sm.filters_enabled);
                    Ok(())
                })
            }
        ),
        spec!("layer.smartFilter.deleteFilterMask", "Delete Filter Mask", SF, r##"{"layer":id?}"##, has_filter_mask, |s, p| {
            edit_filters(s, p, "Delete Filter Mask", |sm| {
                sm.filter_mask = None;
                Ok(())
            })
        }),
        spec!(
            "layer.smartFilter.disableFilterMask",
            "Disable Filter Mask",
            SF,
            r##"{"layer":id?,"enabled":bool? (default: toggle)}"##,
            has_filter_mask,
            |s, p| {
                edit_filters(s, p, "Disable Filter Mask", |sm| {
                    if let Some(m) = &mut sm.filter_mask {
                        m.enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(!m.enabled);
                    }
                    Ok(())
                })
            }
        ),
        spec!(
            "layer.smartFilter.blendingOptions",
            "Blending Options…",
            SF,
            r##"{"layer":id?,"index":u32? (0 = bottom; default top),"blend":str?,"opacity":0..1?}"##,
            has_smart_filters,
            blending_options
        ),
        spec!("layer.smartFilter.clearSmartFilters", "Clear Smart Filters", SF, r##"{"layer":id?}"##, has_smart_filters, |s, p| {
            edit_filters(s, p, "Clear Smart Filters", |sm| {
                sm.smart_filters.clear();
                sm.filter_mask = None;
                Ok(())
            })
        }),
        spec!(
            "layer.smartFilter.setVisible",
            "Show/Hide Smart Filter",
            &[],
            r##"{"layer":id?,"index":u32?,"visible":bool? (default: toggle)}"##,
            has_smart_filters,
            set_filter_visible
        ),
        spec!(
            "layer.smartFilter.setParams",
            "Edit Smart Filter",
            &[],
            r##"{"layer":id?,"index":u32?,"params":{…} (merged),"replace":bool=false (params replace the stored ones instead)}"##,
            has_smart_filters,
            set_filter_params
        ),
        spec!("layer.smartFilter.delete", "Delete Smart Filter", &[], r##"{"layer":id?,"index":u32?}"##, has_smart_filters, delete_filter),
        spec!("layer.smartFilter.move", "Move Smart Filter", &[], r##"{"layer":id?,"index":u32?,"to":u32}"##, has_smart_filters, move_filter),
    ]
}

mod replace_fit;
mod unpack;

#[cfg(test)]
mod psd_embedded_kind_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod update_modified_size_tests;

#[cfg(test)]
mod link_approval_tests {
    use super::*;
    #[test]
    fn loaded_link_needs_explicit_relink_before_reading() {
        let path = std::env::temp_dir().join(format!("li-untrusted-link-{}.png", std::process::id()));
        std::fs::write(&path, [1, 2, 3]).unwrap();
        let path = path.to_string_lossy().to_string();
        let source = SmartSource::Linked { path: path.clone() };
        assert!(source_bytes(&Metadata::default(), &source).is_none());
        approve_link(&path).unwrap();
        assert!(source_bytes(&Metadata::default(), &source).is_some());
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod colour_tests;
