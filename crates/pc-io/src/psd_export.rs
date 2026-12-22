//! [`Document`] → PSD/PSB.

use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Document, Layer, LayerContent, LayerMask};
use photocraft_psd::file::{GlobalLayerMask, LayerInfoPlacement};
use photocraft_psd::layer::{BlendingRanges, ChannelData, LayerFlags, LayerInfo, LayerMask as PsdMask, MaskData, MaskParameters};
use photocraft_psd::resources::{ImageResource, ResolutionInfo, ids, version_info_resource};
use photocraft_psd::{
    BlendMode as PsdBlend, ColorMode as PsdMode, Compression, Header, ImageData, LayerRecord, PsdFile, Rect as PsdRect, SectionType, TaggedBlock, Version,
};
use photocraft_raster::Surface;

use crate::adjust_map;
use crate::blocks;
use crate::pixels::{deinterleave, encode_be, psd_depth};
use crate::psd_import::REGENERATED;
use crate::vector_map::fallback;

/// The largest file written as PSD: past it, the document is saved as PSB (Large Document Format),
/// as Photoshop does.
const PSD_MAX_FILE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
/// Room kept under [`PSD_MAX_FILE_SIZE`] for what the save adds after the conversion (the image
/// preview resource, a few KB).
const PSD_SAVE_HEADROOM: u64 = 1024 * 1024;
/// How many times larger than the tiles holding its pixels a layer's box must be to count as
/// sparse ([`gather_refused`]).
const SPARSE_GATHER_FACTOR: u64 = 8;
/// Layer record flag Photoshop reads to show the saved effects as an editable style.
const LAYER_HAS_EFFECTS: u8 = 1 << 5;

/// Options for [`document_to_psd_with`].
#[derive(Debug, Clone)]
pub struct PsdExportOptions {
    /// Write PSB even when the document fits PSD limits.
    pub force_psb: bool,
    /// Matte the merged image against white where it is translucent, as Photoshop does
    /// (`false` keeps straight colour under the alpha: for containers that store the composite
    /// with its own alpha, such as a layered TIFF).
    pub merged_matte: bool,
    /// Compression of the merged image (32-bit float documents are always written raw).
    pub merged_compression: Compression,
    /// Read and embed the files linked smart objects name. On by default; automation turns it
    /// off, since a stored path is document data rather than a granted file: such a layer is
    /// then written as pixels, with a warning.
    pub read_linked_files: bool,
}

impl Default for PsdExportOptions {
    fn default() -> Self {
        PsdExportOptions { force_psb: false, merged_matte: true, merged_compression: Compression::Rle, read_linked_files: true }
    }
}

struct Ex {
    fmt: PixelFormat,
    /// Document resolution (for generated type-layer data).
    dpi: f32,
    /// Whether linked files may be read and embedded ([`PsdExportOptions::read_linked_files`]).
    read_linked_files: bool,
    /// Character/paragraph styles written into every type layer's engine data.
    text_styles: photocraft_doc::TextStyles,
    mask_fmt: PixelFormat,
    cc: usize,
    cmyk: bool,
    version: Version,
    next_id: u32,
    /// Ids already taken by layers and generated dividers.
    used_ids: std::collections::HashSet<u32>,
    /// PSD ids assigned to document layers (kept from `psd_id` when unique).
    layer_ids: std::collections::HashMap<photocraft_doc::LayerId, u32>,
    canvas: photocraft_geom::Rect,
    memory_budget: u64,
    records: Vec<LayerRecord>,
    warnings: Vec<String>,
    generation_remaining: usize,
    /// Guides (artboard blocks list the guides inside each board).
    guides: photocraft_doc::Guides,
    /// Layer comps to regenerate into each layer's `cmls`; None = preserved data still matches.
    comps: Option<(Vec<photocraft_doc::LayerComp>, Option<photocraft_doc::LayerComp>)>,
    /// Smart objects: embedded files and filter caches for the global blocks.
    smart: SmartOut,
    /// The document's patterns, which Pattern Fill layers are rendered from.
    patterns: Vec<photocraft_doc::Pattern>,
    /// The layer written as Photoshop's Background (see [`psd_background`]).
    background: Option<photocraft_doc::LayerId>,
}

/// The layer Photoshop should open as its Background: the bottom top-level layer when it is a
/// locked (transparency and position), unclipped, unmasked raster that is opaque over the whole
/// canvas at full opacity and Normal, as a Background always is. Photoshop recognises a
/// Background by the bottom layer having no transparency channel; with one written, re-exported
/// files reopened with their Background as an ordinary layer.
fn psd_background(doc: &Document) -> Option<photocraft_doc::LayerId> {
    let l = doc.layers.first()?;
    let LayerContent::Raster(s) = &l.content else { return None };
    let locked = l.locks.transparency && l.locks.position;
    let plain = !l.clipped && l.mask.is_none() && l.vector_mask.is_none() && l.opacity >= 1.0 && l.fill_opacity >= 1.0;
    if !(locked && plain && l.blend == photocraft_doc::BlendMode::Normal) {
        return None;
    }
    let canvas = doc.bounds();
    (!canvas.is_empty() && s.content_bounds() == canvas && crate::psd_import::opaque_within(s, canvas)).then_some(l.id)
}

/// How deep embedded documents are exported inside each other before a smart object is written
/// as pixels instead.
const MAX_NESTING: u32 = 8;

/// An embedded smart-object source as written to `lnk2`.
#[derive(Clone, Debug)]
struct Source {
    uuid: String,
    /// Pixel size of the source document.
    size: (f64, f64),
    dpi: f64,
}

/// Smart-object state collected while emitting layers, written into the global blocks at the end.
#[derive(Default)]
struct SmartOut {
    /// Nesting depth of this export (embedded documents are exported recursively).
    depth: u32,
    /// The document's preserved global blocks (embedded files and filter caches from PSD import).
    globals: Vec<photocraft_doc::PsdGlobalBlock>,
    /// uuids of the files in the preserved linked-layer blocks.
    known: std::collections::HashSet<String>,
    /// uuids the layers reference.
    used: std::collections::HashSet<String>,
    /// Unreferenced preserved files may be dropped (every smart layer's file id is known).
    prune_ok: bool,
    /// Files to embed.
    add: Vec<crate::linked::LinkedFile>,
    /// Sources converted so far, by content hash and whether they were read from a link (`Err` =
    /// can't be embedded).
    converted: std::collections::HashMap<([u8; 32], bool), Result<Source, String>>,
    /// Embedded documents decoded while converting them, by uuid (for the filter caches).
    docs: std::collections::HashMap<String, Document>,
    /// Source composites (document pixel format, source space) by uuid; `None` = unreadable.
    composites: std::collections::HashMap<String, Option<(std::sync::Arc<Surface>, photocraft_geom::Rect)>>,
    /// Preserved `FEid` items (by placed id).
    old_fx: Vec<photocraft_psd::filter_effects::FilterEffectsItem>,
    /// Placed ids whose preserved `FEid` item stays.
    keep_fx: std::collections::HashSet<String>,
    /// Regenerated `FEid` items.
    new_fx: Vec<photocraft_psd::filter_effects::FilterEffectsItem>,
    /// The unfiltered pixels of each smart object whose filter mask shows: its layer record holds
    /// the filtered pixels without the mask, as Photoshop's do (`compose::filter_mask`).
    unfiltered: std::collections::HashMap<photocraft_doc::LayerId, Surface>,
}

/// Whether a smart object's filter mask shows: enabled over at least one visible, enabled filter.
fn masked(sm: &photocraft_doc::SmartObject) -> bool {
    sm.filter_mask.as_ref().is_some_and(|m| m.enabled) && sm.filters_enabled && sm.smart_filters.iter().any(|f| f.visible)
}

/// `FEid` data padded to 4 bytes inside the block length: Photoshop counts the padding in the
/// length and can't open a file whose `FEid` is padded outside it.
fn padded_fx(fx: &photocraft_psd::filter_effects::FilterEffects) -> Vec<u8> {
    let mut d = fx.to_bytes();
    d.resize(d.len().next_multiple_of(4), 0);
    d
}

const LINK_KEYS: [&[u8; 4]; 4] = [b"lnk2", b"lnk3", b"lnkD", b"lnkE"];
const FX_KEYS: [&[u8; 4]; 2] = [b"FEid", b"FXid"];

impl SmartOut {
    fn new(doc: &Document, depth: u32) -> Self {
        let globals = doc.metadata.psd_global_blocks.clone();
        let known = globals.iter().filter(|(_, k, _)| LINK_KEYS.contains(&k)).flat_map(|(_, _, d)| crate::linked::block_uuids(d)).collect();
        let old_fx = globals
            .iter()
            .filter(|(_, k, _)| FX_KEYS.contains(&k))
            .filter_map(|(_, _, d)| photocraft_psd::filter_effects::FilterEffects::parse(d).ok())
            .flat_map(|fx| fx.items)
            .collect();
        SmartOut { depth, globals, known, prune_ok: true, old_fx, ..Default::default() }
    }

    /// The document's global blocks with the linked-layer files and filter caches brought up to
    /// date: unreferenced files dropped (when every reference is known), new files appended,
    /// filter caches kept or regenerated per smart object. Unchanged blocks stay byte-identical.
    fn finish(&self, blocks: Vec<photocraft_doc::PsdGlobalBlock>) -> Vec<photocraft_doc::PsdGlobalBlock> {
        use std::sync::Arc;
        let keep = |u: &str| !self.prune_ok || self.used.contains(u);
        let mut out = Vec::with_capacity(blocks.len() + 2);
        let mut added = false;
        let mut fx_placed = false;
        for (sig, key, data) in blocks {
            if LINK_KEYS.contains(&&key) {
                let add: &[crate::linked::LinkedFile] = if !added && &key == b"lnk2" { &self.add } else { &[] };
                added |= &key == b"lnk2";
                match crate::linked::rebuild_block(&data, &keep, add) {
                    None => out.push((sig, key, data)),
                    Some(d) if d.is_empty() => {}
                    Some(d) => out.push((sig, key, Arc::new(d))),
                }
            } else if FX_KEYS.contains(&&key) {
                let Ok(mut fx) = photocraft_psd::filter_effects::FilterEffects::parse(&data) else {
                    out.push((sig, key, data));
                    continue;
                };
                let before = fx.items.len();
                fx.items.retain(|i| self.keep_fx.contains(&i.id));
                let fresh = !fx_placed && !self.new_fx.is_empty();
                if fresh {
                    fx.items.extend(self.new_fx.iter().cloned());
                    fx_placed = true;
                }
                if fx.items.len() == before && !fresh {
                    out.push((sig, key, data));
                } else if !fx.items.is_empty() {
                    out.push((sig, key, Arc::new(padded_fx(&fx))));
                }
            } else {
                out.push((sig, key, data));
            }
        }
        if !added && !self.add.is_empty() {
            let data: Vec<u8> = self.add.iter().flat_map(crate::linked::encode_linked_file).collect();
            out.push((*b"8BIM", *b"lnk2", Arc::new(data)));
        }
        if !fx_placed && !self.new_fx.is_empty() {
            let fx = photocraft_psd::filter_effects::FilterEffects { version: 3, items: self.new_fx.clone() };
            out.push((*b"8BIM", *b"FEid", Arc::new(padded_fx(&fx))));
            if !out.iter().any(|(_, k, _)| k == b"FMsk") {
                // Filter mask overlay: RGB red at 50 %, Photoshop's default.
                out.push((*b"8BIM", *b"FMsk", Arc::new(vec![0, 0, 255, 255, 0, 0, 0, 0, 0, 0, 0, 50])));
            }
        }
        out
    }
}

/// The source size of a smart object whose file we can't decode: its rendered bounds taken back
/// through the inverse transform (the source's top-left is the origin).
fn size_from_layer(sm: &photocraft_doc::SmartObject) -> (f64, f64) {
    let r = sm.cache.as_ref().map(Surface::content_bounds).filter(|r| !r.is_empty());
    let (Some(r), Some(inv)) = (r, sm.transform.inverse()) else { return (1.0, 1.0) };
    let [a, b, c, d, e, f] = inv.m;
    let (mut w, mut h) = (1.0f64, 1.0f64);
    for (x, y) in [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)] {
        let (x, y) = (f64::from(x), f64::from(y));
        w = w.max((a * x + c * y + e).round());
        h = h.max((b * x + d * y + f).round());
    }
    (w, h)
}

fn upsert(raw: &mut Vec<([u8; 4], Vec<u8>)>, key: &[u8; 4], data: Vec<u8>, before: Option<&[u8; 4]>) {
    if let Some(e) = raw.iter_mut().find(|(k, _)| k == key) {
        e.1 = data;
        return;
    }
    match before.and_then(|b| raw.iter().position(|(k, _)| k == b)) {
        Some(i) => raw.insert(i, (*key, data)),
        None => raw.push((*key, data)),
    }
}

/// Whether the samples of `r` in `s` are too sparse to gather. A PSD layer record is one dense
/// rectangle, so a few pixels far apart (content moved far off the canvas, or a crafted
/// document) make a box of mostly nothing that cannot be gathered and copied into channel planes.
fn sparse_gather(s: &Surface, r: photocraft_geom::Rect, budget: u64, canvas: photocraft_geom::Rect) -> bool {
    let bpp = s.format().bytes_per_pixel() as u64;
    let bytes = |r: photocraft_geom::Rect| u64::from(r.width()).saturating_mul(u64::from(r.height())).saturating_mul(bpp);
    let tile = u64::from(photocraft_geom::TILE_SIZE.unsigned_abs()).pow(2);
    let held = (s.tile_count() as u64).saturating_mul(tile).saturating_mul(bpp);
    gather_refused(bytes(r), held, budget, bytes(canvas))
}

/// Refuse sparse rectangles larger than the canvas whose staging and planes exceed the budget.
/// The merged image already spans the canvas; dense layers already hold their full area in tiles.
fn gather_refused(boxed: u64, held: u64, budget: u64, canvas: u64) -> bool {
    boxed > held.saturating_mul(SPARSE_GATHER_FACTOR) && boxed > (budget / 2).max(canvas)
}

fn psd_mode(m: ColorMode) -> PsdMode {
    match m {
        ColorMode::Grayscale => PsdMode::Grayscale,
        ColorMode::Cmyk => PsdMode::Cmyk,
        ColorMode::Lab => PsdMode::Lab,
        _ => PsdMode::Rgb,
    }
}

fn to_psd_rect(r: photocraft_geom::Rect) -> PsdRect {
    PsdRect { top: r.y0, left: r.x0, bottom: r.y1, right: r.x1 }
}

/// A 0..1 value as the byte PSD stores it, clamped: a mask density, a layer opacity. A value that
/// is not a number counts as full, so a layer whose opacity arrived broken is saved visible: `as
/// u8` alone turns NaN into 0, which hides it.
fn q255(v: f32) -> u8 {
    if v.is_nan() {
        return 255;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

impl Ex {
    fn compression(&self) -> Compression {
        if self.fmt.sample == SampleType::F32 { Compression::ZipPrediction } else { Compression::Rle }
    }

    /// One channel, compressed, else raw. An error when even raw encoding fails: writing the
    /// plane anyway would store a channel the reader rejects, so the layer would reopen empty
    /// without a warning.
    fn encode(&self, id: i16, plane: &[u8], w: usize, h: usize) -> Result<ChannelData, String> {
        let depth = psd_depth(self.fmt.sample);
        // Photoshop writes empty layer/mask channels as just the raw compression code.
        // A ZIP stream for a zero-sized channel makes readers try to decompress an
        // invalid image extent (notably psd-tools for 32-bit adjustment layers).
        let compression = if w == 0 || h == 0 { Compression::Raw } else { self.compression() };
        ChannelData::encode(id, compression, plane, w, h, depth, self.version)
            .or_else(|_| ChannelData::encode(id, Compression::Raw, plane, w, h, depth, self.version))
            .map_err(|e| e.to_string())
    }

    fn empty_channels(&self) -> Vec<ChannelData> {
        // A zero-sized channel is just its compression code: there is no plane to encode.
        (-1..self.cc as i16).map(|id| ChannelData::new(id, Some(Compression::Raw), Vec::new())).collect()
    }

    /// `stored` is the rect the layer was read with (see `Layer::psd_rect`): kept while the
    /// pixels fit inside it, so margins of untouched pixels aren't cropped on resave.
    fn pixel_channels(&mut self, s: &Surface, stored: Option<photocraft_geom::Rect>, name: &str) -> (PsdRect, Vec<ChannelData>) {
        let s = if s.format() != self.fmt {
            self.warnings.push(format!("layer \"{name}\": pixels converted from {:?} to {:?}", s.format(), self.fmt));
            s.convert(self.fmt)
        } else {
            s.clone()
        };
        let content = s.content_bounds();
        if content.is_empty() {
            return (PsdRect::default(), self.empty_channels());
        }
        // A stored rect too large to gather (a crafted record around a few pixels) is not reused.
        let r = stored.filter(|k| k.contains_rect(&content) && !sparse_gather(&s, *k, self.memory_budget, self.canvas)).unwrap_or(content);
        if sparse_gather(&s, r, self.memory_budget, self.canvas) {
            self.warnings.push(format!(
                "layer \"{name}\": its pixels are scattered over {}×{} px, too large to write: saved without its pixels (delete the stray pixels far from the rest and save again)",
                r.width(),
                r.height()
            ));
            return (PsdRect::default(), self.empty_channels());
        }
        let mut bytes = s.to_interleaved(r);
        if self.fmt.mode == ColorMode::Lab && self.fmt.sample == SampleType::U16 {
            crate::pixels::lab16_chroma(&mut bytes, self.cc + 1, false);
        }
        let mut invert = vec![self.cmyk; self.cc];
        invert.push(false);
        let planes = deinterleave(&bytes, self.cc + 1, self.fmt.sample, &invert);
        drop(bytes);
        let (w, h) = (r.width() as usize, r.height() as usize);
        // Alpha (-1) first, then the colour channels; each compressed on its own thread.
        let order: Vec<(i16, &Vec<u8>)> =
            std::iter::once((-1, &planes[self.cc])).chain(planes.iter().take(self.cc).enumerate().map(|(c, p)| (c as i16, p))).collect();
        let ch = crate::pixels::par_map(order, |(id, plane)| self.encode(id, plane, w, h));
        match ch.into_iter().collect::<Result<Vec<_>, _>>() {
            Ok(ch) => (to_psd_rect(r), ch),
            Err(e) => {
                self.warnings.push(format!("layer \"{name}\": its pixels could not be encoded ({e}): saved without its pixels"));
                (PsdRect::default(), self.empty_channels())
            }
        }
    }

    fn mask(&mut self, m: &LayerMask, vector: Option<(f32, f32)>, name: &str) -> Result<(MaskData, ChannelData), String> {
        let s = if m.surface.format() != self.mask_fmt { m.surface.convert(self.mask_fmt) } else { m.surface.clone() };
        let default = s.default_pixel().first().copied().unwrap_or(0.0);
        let mut r = s.content_bounds();
        if !r.is_empty() && sparse_gather(&s, r, self.memory_budget, self.canvas) {
            self.warnings.push(format!(
                "layer \"{name}\": its mask's painted pixels are scattered over {}×{} px, too large to write: saved as an empty mask",
                r.width(),
                r.height()
            ));
            r = photocraft_geom::Rect::EMPTY;
        }
        let (w, h) = (r.width() as usize, r.height() as usize);
        let plane = if r.is_empty() { Vec::new() } else { deinterleave(&s.to_interleaved(r), 1, self.mask_fmt.sample, &[false]).remove(0) };
        let mut flags = 0u8;
        if !m.linked {
            flags |= PsdMask::FLAG_RELATIVE;
        }
        if !m.enabled {
            flags |= PsdMask::FLAG_DISABLED;
        }
        let parameters = mask_parameters(Some((m.density, m.feather)), vector);
        if parameters.is_some() {
            flags |= PsdMask::FLAG_PARAMETERS;
        }
        let pm = PsdMask {
            rect: if r.is_empty() { PsdRect::default() } else { to_psd_rect(r) },
            default_color: q255(default),
            flags,
            trailing: if parameters.is_none() { vec![0, 0] } else { Vec::new() },
            parameters,
            real: None,
            real_first: true,
        };
        Ok((MaskData::Mask(pm), self.encode(-2, &plane, w, h)?))
    }

    /// Ids for section dividers: above every layer id, wrapping past `u32::MAX` to the lowest
    /// unused id, so no id is handed out twice.
    fn fresh_id(&mut self) -> u32 {
        loop {
            self.next_id = self.next_id.wrapping_add(1).max(1);
            if self.used_ids.insert(self.next_id) {
                return self.next_id;
            }
        }
    }

    fn layer_id(&mut self, l: &Layer) -> u32 {
        match self.layer_ids.get(&l.id) {
            Some(id) => *id,
            None => self.fresh_id(),
        }
    }

    fn record(&mut self, l: &Layer, extra: Vec<TaggedBlock>, pixels: Option<&Surface>) -> LayerRecord {
        let id = self.layer_id(l);
        // A Background has no transparency channel, so a margin past the canvas would turn opaque.
        let stored = l.psd_rect.filter(|_| self.background != Some(l.id));
        let (rect, mut channels) = match pixels {
            Some(s) => self.pixel_channels(s, stored, &l.name),
            None => (PsdRect::default(), self.empty_channels()),
        };
        let mut mask = MaskData::None;
        // Vector mask density/feather live in the mask parameters, with or without a user mask.
        let vector = l.vector_mask.as_ref().map(|vm| (vm.density, vm.feather));
        let user = l.mask.as_ref().and_then(|m| {
            self.mask(m, vector, &l.name)
                .map_err(|e| self.warnings.push(format!("layer \"{}\": its layer mask could not be encoded ({e}): saved without it", l.name)))
                .ok()
        });
        if let Some((md, ch)) = user {
            mask = md;
            channels.push(ch);
        } else if let Some(parameters) = mask_parameters(None, vector) {
            // Parameters only: no user mask channel, so nothing hides on re-import.
            mask = MaskData::Mask(PsdMask {
                rect: PsdRect::default(),
                default_color: 255,
                flags: PsdMask::FLAG_PARAMETERS,
                parameters: Some(parameters),
                real: None,
                trailing: Vec::new(),
                real_first: true,
            });
        }
        // A Background carries no transparency channel: that is how Photoshop tells it apart.
        if self.background == Some(l.id) {
            channels.retain(|c| c.id != -1);
        }
        // As Photoshop writes them: bit 4 is meaningful, and set for layers whose pixels do not
        // show (adjustment layers and shapes). A shape with its own vector mask is written as
        // plain pixels (see `content_blocks`), which do show.
        let mut flags = LayerFlags(LayerFlags::BIT4_USEFUL);
        let vector_shape = matches!(l.content, LayerContent::Shape(_)) && l.vector_mask.is_none();
        if vector_shape || matches!(l.content, LayerContent::Adjustment(_)) {
            flags.0 |= LayerFlags::PIXEL_DATA_IRRELEVANT;
        }
        flags.set_hidden(!l.visible);
        flags.set_transparency_protected(l.locks.transparency);
        let mut blocks = vec![TaggedBlock::unicode_name(&l.name), TaggedBlock::layer_id(id)];
        let lspf = blocks::lspf_from_locks(&l.locks);
        if lspf != 0 {
            blocks.push(TaggedBlock::protection(lspf));
        }
        if l.label != photocraft_doc::LabelColor::None {
            blocks.push(TaggedBlock::sheet_color(blocks::label_index(l.label)));
        }
        blocks.push(TaggedBlock::fill_opacity(q255(l.fill_opacity)));
        // Effects: the original lfx2 while the effects are unchanged (or
        // could not be decoded at all); otherwise regenerated.
        let fx = &l.effects;
        let multi = extra.iter().any(|b| &b.key == b"lmfx");
        // An unedited style read from `lrFX` is written as that block alone: a generated `lfx2`
        // would supersede it on reopen and lose the effects the import skips (bevels).
        let legacy_only = fx.psd_raw.is_none() && !multi && extra.iter().any(|b| &b.key == b"lrFX");
        let lfx2 = match effects_unchanged(l) {
            _ if legacy_only => None,
            Some(true) | None if fx.psd_raw.is_some() => fx.psd_raw.as_ref().map(|r| r.to_vec()),
            _ => (!fx.items.is_empty()).then(|| {
                let mut data = crate::effects_map::write_lfx2(fx.enabled, &fx.items);
                // Photoshop counts the padding to 4 bytes in a layer block's length.
                data.resize(data.len().next_multiple_of(4), 0);
                data
            }),
        };
        if lfx2.is_some() || multi {
            flags.0 |= LAYER_HAS_EFFECTS;
        }
        if let Some(d) = lfx2 {
            let key = if l.is_group() { *b"lfxs" } else { *b"lfx2" };
            blocks.push(TaggedBlock::new(key, d));
        }
        blocks.extend(extra);
        // Layer-level blocks keep their pad byte inside the length, as Photoshop writes them:
        // readers such as psd-tools do not skip a pad after an odd length, so a regenerated
        // odd-length `lfx2` misaligned every block after it (#200). This includes preserved
        // blocks from other writers that stored the pad outside the length: the bytes on disk
        // stay the same (payload, then that pad byte) and only the length covers the pad.
        // Photoshop-authored blocks are already padded inside their length, so they are kept
        // byte for byte.
        for b in &mut blocks {
            if b.data.len() % 2 == 1 && b.padding.is_none() {
                b.data.push(0);
            }
        }
        let mut record = LayerRecord {
            rect,
            channels,
            blend_mode: PsdBlend::from_key(l.blend.psd_key()),
            opacity: q255(l.opacity),
            clipping: u8::from(l.clipped),
            flags,
            filler: 0,
            mask,
            blending_ranges: crate::blocks::ranges_from_blend_if(&l.blend_if, self.cc),
            name: legacy_name(&l.name),
            blocks,
            extra_trailing: Vec::new(),
        };
        // Include provenance before binding editable controls to the standard record.
        if let Err(warning) = crate::psd_generation::attach(l, &mut record, &mut self.generation_remaining) {
            self.warnings.push(warning);
        }
        if let Err(warning) = crate::psd_editable::attach(l, &mut record) {
            self.warnings.push(warning);
        }
        record
    }

    /// Content blocks for `l`: preserved raw blocks (with `psd_raw`
    /// overrides) plus regenerated adjustment/fill blocks. A preserved
    /// adjustment or fill block is reused verbatim while it still decodes to
    /// the layer's current parameters; otherwise it is regenerated.
    fn content_blocks(&mut self, l: &Layer, cache: Option<&Surface>) -> Vec<TaggedBlock> {
        let mut raw: Vec<([u8; 4], Vec<u8>)> = l.psd_blocks.iter().filter(|(k, _)| !REGENERATED.contains(&k)).map(|(k, d)| (*k, d.to_vec())).collect();
        let cached_proxy = matches!(l.content, LayerContent::Raster(_)) && fallback::cache_matches(l);
        if !matches!(l.content, LayerContent::Raster(_)) && !fallback::needs_cache(l) {
            // A later conversion to an ordinary editable layer leaves the cache-only contract.
            raw.retain(|(k, _)| k != &fallback::CACHE_KEY);
        }
        if matches!(l.content, LayerContent::Raster(_)) && raw.iter().any(|(k, d)| k == &fallback::CACHE_KEY && fallback::is_cache_block(d)) && !cached_proxy {
            // A raster edit invalidates the former vector proxy; unrelated raw blocks survive.
            let marker = fallback::refreshed_cache_block(l);
            raw.retain(|(k, _)| k != &fallback::CACHE_KEY && !fallback::proxy_key(k));
            if let Some(marker) = marker {
                raw.push((fallback::CACHE_KEY, marker));
            }
        }
        // A stale multi-effects block would override the regenerated lfx2.
        if effects_unchanged(l) == Some(false) {
            raw.retain(|(k, _)| k != b"lmfx");
        }
        // A stale legacy block would be read back once no `lfx2` is written (Clear Layer Style).
        if !legacy_effects_current(l) {
            raw.retain(|(k, _)| k != b"lrFX");
        }
        let mut regenerated: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        // `keys` is in the importer's priority order (`psd_raw` came from the first key present),
        // not file order: Photoshop writes `PlLd` before `SoLd`, and overwriting the first match
        // in file order put `soLD` data under the `PlLd` key (#200).
        let set_principal = |raw: &mut Vec<([u8; 4], Vec<u8>)>, keys: &[&[u8; 4]], data: Option<&std::sync::Arc<Vec<u8>>>| {
            let Some(d) = data else { return };
            match keys.iter().find_map(|k| raw.iter().position(|(rk, _)| rk == *k)) {
                Some(i) => raw[i].1 = d.to_vec(),
                None => raw.push((*keys[0], d.to_vec())),
            }
        };
        let fill_rule = |raw: &mut Vec<([u8; 4], Vec<u8>)>, regenerated: &mut Vec<([u8; 4], Vec<u8>)>, f: &photocraft_doc::Fill| {
            let keep = raw.iter().any(|(k, d)| matches!(k, b"SoCo" | b"GdFl" | b"PtFl") && blocks::parse_fill(k, d).as_ref() == Some(f));
            if !keep {
                raw.retain(|(k, _)| !matches!(k, b"SoCo" | b"GdFl" | b"PtFl"));
                // Photoshop pads layer-level blocks to a multiple of 4 inside the length (every
                // one in its own files is). A fill descriptor of 2 mod 4 bytes, as a pattern
                // name of the wrong length gives, left the record's extra data unaligned.
                let (key, mut data) = blocks::write_fill(f);
                data.resize(data.len().next_multiple_of(4), 0);
                regenerated.push((key, data));
            }
        };
        match &l.content {
            LayerContent::Adjustment(a) => {
                let channels = match self.fmt.mode {
                    ColorMode::Rgb => adjust_map::Channels::Rgb,
                    ColorMode::Grayscale => adjust_map::Channels::Gray,
                    ColorMode::Cmyk => adjust_map::Channels::Cmyk,
                    ColorMode::Lab => adjust_map::Channels::Lab,
                    _ => adjust_map::Channels::Other,
                };
                let cged = raw.iter().find(|(k, _)| k == b"CgEd").map(|(_, d)| d.clone());
                let keep = raw.iter().any(|(k, d)| adjust_map::ADJUSTMENT_KEYS.contains(&k) && adjust_map::parse(k, d, cged.as_deref(), channels) == *a);
                if !keep {
                    raw.retain(|(k, _)| !adjust_map::ADJUSTMENT_KEYS.contains(&k) && k != b"CgEd");
                    let w = adjust_map::write(a);
                    if w.is_empty() {
                        self.warnings.push(format!("layer \"{}\": {} adjustment is not yet written to PSD", l.name, a.label()));
                    }
                    regenerated.extend(w);
                }
            }
            LayerContent::Fill(f) => fill_rule(&mut raw, &mut regenerated, f),
            LayerContent::Shape(sh) => {
                let mirror = fallback::shape_mirror(l, sh);
                let sh = &mirror;
                // Photoshop CS6 and later keep a shape's fill in `vscg` alone, and `shape_blocks`
                // rewrites that block when the fill changes. A standalone fill block an earlier
                // save left beside it is dropped: it would go stale once the fill changes.
                let in_vscg = raw.iter().any(|(k, d)| k == b"vscg" && crate::vector_map::fill_from_vscg(d).is_some());
                if in_vscg {
                    raw.retain(|(k, _)| !matches!(k, b"SoCo" | b"GdFl" | b"PtFl"));
                } else if let Some(f) = &sh.fill {
                    fill_rule(&mut raw, &mut regenerated, f);
                }
                if l.vector.appearance.is_some() && sh.fill.is_none() {
                    // Explicit stack paint-off is an edit, even when an imported fill was
                    // undecodable. Do not let the legacy raw-preservation exception re-enable it.
                    upsert(&mut raw, b"vstk", crate::vector_map::vstk_bytes(sh.stroke.as_ref(), false, self.dpi), None);
                }
                let (w, h) = (self.canvas.width(), self.canvas.height());
                crate::vector_map::shape_blocks(sh, &mut raw, w, h, self.dpi);
                if l.vector_mask.is_some() {
                    // A shape's geometry already occupies PSD's sole vector-mask slot. Write
                    // the separately clipped pixels as an ordinary raster layer, so other PSD
                    // readers cannot regenerate the unmasked shape from its fill/proxy blocks.
                    raw.retain(|(key, _)| !fallback::proxy_key(key));
                    regenerated.retain(|(key, _)| !fallback::proxy_key(key));
                }
            }
            LayerContent::Text(t) => {
                if l.vector.on_path.is_some() {
                    // An ordinary TySh would advertise unrelated straight-line editable type.
                    raw.retain(|(k, _)| !matches!(k, b"TySh" | b"Txt2" | b"tySh"));
                } else {
                    // Text layers without PSD data (created here) get a generated TySh.
                    let generated = t.psd_raw.is_none().then(|| std::sync::Arc::new(photocraft_text::psd::build_tysh(t, self.dpi, None)));
                    let src = t.psd_raw.as_ref().or(generated.as_ref());
                    // Character/paragraph style sheets from the document's styles.
                    let styled = src.and_then(|d| crate::text_styles_map::export_tysh(d, t, &self.text_styles, self.dpi)).map(std::sync::Arc::new);
                    set_principal(&mut raw, &[b"TySh"], styled.as_ref().or(src));
                    if !raw.iter().any(|(k, _)| k == b"TySh") {
                        self.warnings.push(format!("layer \"{}\": text layer written as pixels (no TySh data)", l.name));
                    }
                }
            }
            LayerContent::Smart(sm) => {
                let parsed = sm.psd_raw.as_deref().and_then(|d| crate::smart_map::parse_sold(d));
                if sm.psd_raw.is_some() && parsed.is_none() {
                    // Placed-layer data we don't parse (`PlLd` only): kept verbatim.
                    self.smart.prune_ok = false;
                    set_principal(&mut raw, smart_keys(sm.psd_raw.as_deref().map(Vec::as_slice)), sm.psd_raw.as_ref());
                } else {
                    self.smart_blocks(l, sm, parsed, &mut raw);
                }
            }
            LayerContent::Symbol(_) => {
                // Instances export their prepared cache, never stale placed/type/shape identity.
                raw.retain(|(k, _)| !fallback::proxy_key(k) && !matches!(k, b"TySh" | b"Txt2" | b"SoLd" | b"SoLE" | b"PlLd"));
            }
            LayerContent::Raster(_) | LayerContent::Group(_) => {}
        }
        // Effects reference point: written from the field (in place, keeping block order).
        match l.effects.reference {
            Some((x, y)) => {
                let data: Vec<u8> = x.to_be_bytes().into_iter().chain(y.to_be_bytes()).collect();
                match raw.iter_mut().find(|(k, _)| k == b"fxrp") {
                    Some(e) => e.1 = data,
                    None => raw.push((*b"fxrp", data)),
                }
            }
            None => raw.retain(|(k, _)| k != b"fxrp"),
        }
        // Advanced Blending channel restrictions: written from the field (in place).
        match crate::blocks::brst_data(l.excluded_channels) {
            Some(data) => match raw.iter_mut().find(|(k, _)| k == b"brst") {
                Some(e) => e.1 = data,
                None => raw.push((*b"brst", data)),
            },
            None => raw.retain(|(k, _)| k != b"brst"),
        }
        let cached_shape_proxy = cached_proxy && raw.iter().any(|(k, d)| k == &fallback::CACHE_KEY && fallback::cache_has_shape_proxy(d));
        if !matches!(l.content, LayerContent::Shape(_)) && !cached_shape_proxy {
            self.vector_mask_block(l, &mut raw);
        }
        if let Some(cache) = cache {
            let kind = match l.content {
                LayerContent::Shape(_) => fallback::CacheKind::Shape,
                LayerContent::Text(_) => fallback::CacheKind::PathText,
                _ => fallback::CacheKind::Raster,
            };
            upsert(
                &mut raw,
                &fallback::CACHE_KEY,
                fallback::cache_block(cache, kind, kind == fallback::CacheKind::Shape && l.vector_mask.is_none(), photocraft_compose::paint_bounds(l)),
                None,
            );
        }
        crate::comps_map::artboard_block(&self.guides, l, &mut raw);
        if let Some((comps, last)) = &self.comps {
            // Ids are assigned to every layer before emitting.
            let id = self.layer_ids.get(&l.id).copied().unwrap_or(0);
            crate::comps_map::set_cmls(&mut raw, crate::comps_map::write_cmls(comps, last.as_ref(), l, id));
        }
        regenerated.into_iter().chain(raw).map(|(k, d)| TaggedBlock::new(k, d)).collect()
    }

    /// Keeps, regenerates or removes the `vmsk`/`vsms` block of a non-shape layer.
    fn vector_mask_block(&mut self, l: &Layer, raw: &mut Vec<([u8; 4], Vec<u8>)>) {
        let (w, h) = (self.canvas.width(), self.canvas.height());
        let pos = raw.iter().position(|(k, _)| k == b"vsms" || k == b"vmsk");
        match (&l.vector_mask, pos) {
            (None, Some(_)) => raw.retain(|(k, _)| k != b"vsms" && k != b"vmsk"),
            (None, None) => {}
            (Some(vm), Some(i)) if crate::vector_map::vector_mask_block_matches(&raw[i].1, vm, w, h) => {}
            (Some(vm), pos) => {
                let data = crate::vector_map::vector_mask_bytes(vm, w, h);
                match pos {
                    Some(i) => raw[i].1 = data,
                    None => raw.push((*b"vmsk", data)),
                }
            }
        }
    }

    /// Placed-layer blocks (`PlLd` + `SoLd`) of a smart object, its embedded file (`lnk2`) and
    /// filter cache (`FEid`). An imported placed layer that nothing changed is written verbatim;
    /// otherwise the blocks are regenerated (from the imported descriptor where the source is
    /// the same). Without a source that can be embedded the layer is written as pixels.
    fn smart_blocks(&mut self, l: &Layer, sm: &photocraft_doc::SmartObject, template: Option<crate::smart_map::Placed>, raw: &mut Vec<([u8; 4], Vec<u8>)>) {
        use crate::smart_map::{FilterStack, PlacedSpec, filter_fx, plld_bytes, sold_bytes, uuid_from};
        let src = match self.smart_source(sm, template.as_ref()) {
            Ok(s) => s,
            Err(e) => {
                raw.retain(|(k, _)| !matches!(k, b"SoLd" | b"PlLd" | b"SoLE"));
                self.warnings.push(format!("layer \"{}\": smart object written as pixels ({e})", l.name));
                return;
            }
        };
        self.smart.used.insert(src.uuid.clone());
        // local-image: a Develop layer's develop goes first, as a Camera Raw Filter carrying its link
        let mut filters = sm.smart_filters.clone();
        if let Some(link) = &sm.develop {
            filters.insert(0, crate::smart_map::develop_layer_filter(link));
        }
        let stack = FilterStack {
            // the develop alone is never switched off
            enabled: sm.filters_enabled || (sm.develop.is_some() && sm.smart_filters.is_empty()),
            filters,
            mask_enabled: sm.filter_mask.as_ref().is_none_or(|m| m.enabled),
            mask_linked: sm.filter_mask.as_ref().is_some_and(|m| m.linked),
        };
        let same_source = template.as_ref().filter(|t| t.idnt == src.uuid);
        if let (Some(t), Some(data)) = (same_source, sm.psd_raw.as_ref())
            && self.placed_unchanged(t, data, sm, &stack)
        {
            let keys: &[&[u8; 4]] = if raw.iter().any(|(k, _)| k == b"SoLd") { &[b"SoLd"] } else { &[b"SoLE", b"SoLd"] };
            match keys.iter().find_map(|k| raw.iter().position(|(rk, _)| rk == *k)) {
                Some(i) => raw[i].1 = data.to_vec(),
                None => raw.push((*b"SoLd", data.to_vec())),
            }
            if !stack.filters.is_empty() {
                self.smart.keep_fx.insert(t.placed.clone());
                if masked(sm)
                    && let Some(base) = self.smart.old_fx.iter().find(|i| i.id == t.placed).and_then(|i| crate::smart_map::unfiltered_from_item(i, self.fmt))
                {
                    self.smart.unfiltered.insert(l.id, base);
                }
            }
            return;
        }
        let placed = match same_source {
            Some(t) if !t.placed.is_empty() => t.placed.clone(),
            _ => uuid_from(format!("{}:{}", src.uuid, l.id.0).as_bytes()),
        };
        let size = same_source.and_then(|t| crate::smart_map::stored_size(&t.descriptor)).unwrap_or(src.size);
        let size = if size.0 > 0.0 && size.1 > 0.0 { size } else { size_from_layer(sm) };
        let mut warnings = Vec::new();
        let fx = (!stack.filters.is_empty()).then(|| filter_fx(&stack, &l.name, &mut warnings));
        let spec = PlacedSpec {
            idnt: &src.uuid,
            placed: &placed,
            transform: sm.transform,
            perspective: sm.perspective,
            size,
            dpi: src.dpi,
            warp: sm.warp.as_ref(),
            filter_fx: fx,
        };
        let sold = sold_bytes(same_source.map(|t| &t.descriptor), &spec, &mut warnings);
        let plld = plld_bytes(&spec, &mut warnings);
        warnings.dedup();
        let key = if same_source.is_some() && raw.iter().any(|(k, _)| k == b"SoLE") && !raw.iter().any(|(k, _)| k == b"SoLd") { *b"SoLE" } else { *b"SoLd" };
        raw.retain(|(k, _)| k == &key || !matches!(k, b"SoLd" | b"SoLE"));
        upsert(raw, b"PlLd", plld, Some(&key));
        upsert(raw, &key, sold, None);
        if !stack.filters.is_empty() {
            let bounds = sm.cache.as_ref().map_or(self.canvas, |c| c.content_bounds().union(&self.canvas));
            let item = match (sm.stack_mode, self.source_composite(&src.uuid)) {
                (None, Some((img, img_bounds))) => {
                    let unfiltered = match &sm.perspective {
                        Some(p) => {
                            photocraft_algo::warp::place_source_projective(&img, img_bounds, &photocraft_algo::transform::Homography(*p), sm.warp.as_ref())
                        }
                        None => photocraft_algo::warp::place_source(&img, img_bounds, &sm.transform, sm.warp.as_ref()),
                    };
                    let item = crate::smart_map::feid_item(&placed, &unfiltered, sm.filter_mask.as_ref(), bounds, self.fmt);
                    if item.is_some() && masked(sm) {
                        self.smart.unfiltered.insert(l.id, if unfiltered.format() == self.fmt { unfiltered } else { unfiltered.convert(self.fmt) });
                    }
                    item
                }
                _ => None,
            };
            match item {
                Some(i) => self.smart.new_fx.push(i),
                // Without the unfiltered pixels Photoshop re-renders from the source itself; only
                // the filter mask has nowhere to go.
                None if sm.filter_mask.is_some() => self.warnings.push(format!("layer \"{}\": the smart filter mask was not written to PSD", l.name)),
                None => {}
            }
        }
        self.warnings.extend(warnings.into_iter().map(|w| if w.starts_with("layer ") { w } else { format!("layer \"{}\": {w}", l.name) }));
    }

    /// Whether an imported placed layer still says what the smart object is: transform, warp,
    /// filter stack and filter mask as stored.
    fn placed_unchanged(&self, t: &crate::smart_map::Placed, data: &[u8], sm: &photocraft_doc::SmartObject, stack: &crate::smart_map::FilterStack) -> bool {
        if t.transform != sm.transform || blocks::parse_placed_warp(b"SoLd", data) != sm.warp || t.stack.clone().unwrap_or_default() != *stack {
            return false;
        }
        if stack.filters.is_empty() {
            return true;
        }
        let old = self.smart.old_fx.iter().find(|i| i.id == t.placed);
        let mask = old.map(|i| crate::smart_map::mask_from_item(i, self.mask_fmt.sample, stack));
        match mask {
            Some(Ok(m)) => m == sm.filter_mask,
            Some(Err(_)) => false,
            None => sm.filter_mask.is_none(),
        }
    }

    /// The composite of the source `uuid` (an embedded file of this export or of the imported
    /// document) in the document's pixel format, its top-left at the origin; decoded once.
    fn source_composite(&mut self, uuid: &str) -> Option<(std::sync::Arc<Surface>, photocraft_geom::Rect)> {
        if let Some(c) = self.smart.composites.get(uuid) {
            return c.clone();
        }
        let doc = match self.smart.docs.get(uuid) {
            Some(d) => Some(d.clone()),
            None => {
                let file = self.smart.add.iter().find(|f| f.uuid == uuid).cloned().or_else(|| {
                    let meta = photocraft_doc::Metadata { psd_global_blocks: self.smart.globals.clone(), ..Default::default() };
                    crate::linked::find_linked_file(&meta, uuid)
                });
                file.and_then(|f| crate::import(&f.file_name, &f.bytes).ok()).map(|r| r.document)
            }
        };
        let c = doc.map(|d| {
            let mut s = Surface::new(self.fmt);
            let fmt = self.fmt;
            let _ = photocraft_compose::render_bands(&d, d.bounds(), 0, |band| -> Result<(), ()> {
                let mut vals = Vec::with_capacity(band.px.len() * fmt.channels());
                let mut v = [0.0f32; 5];
                for p in &band.px {
                    let n = photocraft_raster::from_rgba_into(&fmt, *p, &mut v);
                    vals.extend_from_slice(&v[..n]);
                }
                s.write_region(band.rect, &vals);
                Ok(())
            });
            s.prune();
            (std::sync::Arc::new(s), d.bounds())
        });
        self.smart.composites.insert(uuid.to_string(), c.clone());
        c
    }

    /// Adds `bytes` as an embedded file (converted to PSB when it is a `.pcraft` bundle), once
    /// per distinct content. `linked`: the bytes were read from a path the document names, so
    /// only a file Local Image can open is embedded (a link to a text or settings file is written
    /// as pixels instead).
    fn embed(&mut self, file_name: &str, bytes: &[u8], linked: bool) -> Result<Source, String> {
        let key = (*blake3::hash(bytes).as_bytes(), linked);
        if let Some(r) = self.smart.converted.get(&key) {
            return r.clone();
        }
        let r = self.convert_source(file_name, bytes, linked);
        self.smart.converted.insert(key, r.clone());
        r
    }

    fn convert_source(&mut self, file_name: &str, bytes: &[u8], linked: bool) -> Result<Source, String> {
        let (name, data, size, dpi, nested) = if photocraft_format::is_pcraft(bytes) {
            if self.smart.depth >= MAX_NESTING {
                return Err(format!("smart objects nest more than {MAX_NESTING} deep"));
            }
            let doc = photocraft_format::load_from_bytes(bytes).map_err(|e| format!("its contents can't be read: {e}"))?;
            let opts = PsdExportOptions { force_psb: true, read_linked_files: self.read_linked_files, ..Default::default() };
            let (file, warnings) = document_to_psd_nested(&doc, &opts, self.smart.depth + 1, self.memory_budget);
            let data = file.to_bytes().map_err(|e| format!("its contents can't be written: {e}"))?;
            let stem = file_name.rsplit_once('.').map_or(file_name, |(a, _)| a);
            self.warnings.extend(warnings.into_iter().map(|w| format!("smart object {stem}: {w}")));
            let size = (f64::from(doc.size.width), f64::from(doc.size.height));
            (format!("{stem}.psb"), data, size, f64::from(doc.resolution_dpi), Some(doc))
        } else {
            // Embedded formats we can't decode (vector PDF/AI...) are kept; their size comes from the
            // layer. A linked file we can't decode is not embedded.
            let (size, dpi) = match source_geometry(file_name, bytes) {
                Ok(geometry) => geometry,
                Err(e) if linked => return Err(format!("the linked file {file_name} is not an image Local Image can open: {e}")),
                Err(_) => ((0.0, 0.0), f64::from(self.dpi)),
            };
            (file_name.to_string(), bytes.to_vec(), size, dpi, None)
        };
        let uuid = crate::smart_map::uuid_from(&data);
        if let Some(d) = nested {
            self.smart.docs.insert(uuid.clone(), d);
        }
        if !self.smart.known.contains(&uuid) && !self.smart.add.iter().any(|f| f.uuid == uuid) {
            self.smart.add.push(crate::linked::LinkedFile { uuid: uuid.clone(), file_name: name, bytes: data });
        }
        Ok(Source { uuid, size, dpi })
    }

    /// Pixels for a fill layer, including the vector path that PSD shape caches already apply.
    fn fill_pixels(&self, l: &Layer, f: &photocraft_doc::Fill) -> Surface {
        let mut s = if let Some(c) = &l.fill_cache
            && c.fill == *f
        {
            c.surface.clone()
        } else {
            let buf = photocraft_compose::render_fill_content(l, f, self.canvas, &self.patterns);
            let mut s = Surface::new(self.fmt);
            let vals: Vec<f32> = buf.px.iter().flat_map(|p| photocraft_raster::from_rgba(&self.fmt, *p)).collect();
            s.write_region(self.canvas, &vals);
            s
        };
        if let Some(mask) = l.vector_mask.as_ref().filter(|mask| mask.enabled) {
            // Density and feather stay in the mask parameters; the pixel mask stays separate.
            let geometry = photocraft_vector::CompiledVectorMask::new(&photocraft_doc::VectorMask { density: 1.0, ..mask.clone() });
            let format = PixelFormat { alpha: true, ..s.format() };
            if s.format() != format {
                s = s.convert(format);
            }
            let bounds = s.content_bounds().intersect(&self.canvas);
            let mut pixels = Vec::new();
            for y in (bounds.y0..bounds.y1).step_by(photocraft_geom::TILE_SIZE as usize) {
                let band = photocraft_geom::Rect::new(bounds.x0, y, bounds.x1, y.saturating_add(photocraft_geom::TILE_SIZE).min(bounds.y1));
                s.read_region_into(band, &mut pixels);
                for (pixel, coverage) in pixels.chunks_exact_mut(format.channels()).zip(geometry.render(band)) {
                    pixel[format.channels() - 1] *= coverage;
                }
                s.write_region(band, &pixels);
            }
        }
        s.prune();
        s
    }

    fn emit(&mut self, layers: &[Layer]) {
        for l in layers {
            let cache = fallback::needs_cache(l).then(|| fallback::bounded_cache(l, self.canvas)).flatten();
            let extra = self.content_blocks(l, cache.as_ref());
            match &l.content {
                LayerContent::Group(g) => {
                    let id = self.fresh_id();
                    self.records.push(LayerRecord {
                        channels: self.empty_channels(),
                        blending_ranges: BlendingRanges::full(self.cc),
                        name: b"</Layer group>".to_vec(),
                        blocks: vec![
                            TaggedBlock::unicode_name("</Layer group>"),
                            TaggedBlock::layer_id(id),
                            TaggedBlock::section_divider(SectionType::BoundingDivider, None, None),
                        ],
                        ..Default::default()
                    });
                    self.emit(&g.children);
                    let normalized =
                        (g.isolation == photocraft_doc::GroupIsolation::Isolated && l.blend == photocraft_doc::BlendMode::PassThrough).then(|| {
                            let mut layer = l.clone();
                            layer.blend = photocraft_doc::BlendMode::Normal;
                            layer
                        });
                    let l = normalized.as_ref().unwrap_or(l);
                    let kind = if g.expanded { SectionType::OpenFolder } else { SectionType::ClosedFolder };
                    let lsct = TaggedBlock::section_divider(kind, Some(PsdBlend::from_key(l.blend.psd_key())), None);
                    let r = self.record(l, std::iter::once(lsct).chain(extra).collect(), None);
                    self.records.push(r);
                }
                LayerContent::Raster(s) => {
                    let r = self.record(l, extra, Some(s));
                    self.records.push(r);
                }
                LayerContent::Adjustment(_) => {
                    let r = self.record(l, extra, None);
                    self.records.push(r);
                }
                LayerContent::Fill(f) => {
                    let px = self.fill_pixels(l, f);
                    let r = self.record(l, extra, Some(&px));
                    self.records.push(r);
                }
                LayerContent::Text(t) => {
                    let r = self.record(l, extra, cache.as_ref().or(t.cache.as_ref()));
                    self.records.push(r);
                }
                LayerContent::Shape(sh) => {
                    let r = self.record(l, extra, cache.as_ref().or(sh.cache.as_ref()));
                    self.records.push(r);
                }
                LayerContent::Smart(sm) => {
                    let unmixed = match (self.smart.unfiltered.get(&l.id), sm.cache.as_ref(), sm.filter_mask.as_ref()) {
                        (Some(base), Some(cache), Some(mask)) if masked(sm) => Some(photocraft_compose::filter_mask::unmix(base, cache, mask)),
                        _ => None,
                    };
                    let r = self.record(l, extra, unmixed.as_ref().or(sm.cache.as_ref()));
                    self.records.push(r);
                }
                LayerContent::Symbol(s) => {
                    let r = self.record(l, extra, cache.as_ref().or(s.cache.as_ref()));
                    self.records.push(r);
                }
            }
        }
    }
}

/// Whether the layer's effects still equal what its preserved `lmfx`/`lfx2`
/// decodes to. `None` when there is nothing preserved or it can't be decoded.
/// Block keys a smart object's `psd_raw` may be written under, in priority order. The data says
/// which it is: `PlLd` holds a `plcL` structure, `SoLd`/`SoLE` a `soLD` one (Adobe PSD spec,
/// "Placed Layer" and "Placed Layer Data"). Writing one under the other's key makes the block
/// unreadable.
fn smart_keys(data: Option<&[u8]>) -> &'static [&'static [u8; 4]] {
    match data.and_then(|d| d.get(..4)) {
        Some(b"plcL") => &[b"PlLd"],
        Some(b"soLD") => &[b"SoLd", b"SoLE"],
        _ => &[b"SoLd", b"PlLd", b"SoLE"],
    }
}

fn effects_unchanged(l: &Layer) -> Option<bool> {
    let src = l.psd_blocks.iter().find(|(k, _)| k == b"lmfx").map(|(_, d)| d.clone()).or_else(|| l.effects.psd_raw.clone())?;
    let (m, items) = crate::effects_map::parse_lfx2(&src)?;
    Some(m == l.effects.enabled && items == l.effects.items)
}

/// Whether a preserved legacy `lrFX` may be written back: the layer's effects are still the ones
/// read with it, judged by the preserved `lmfx`/`lfx2` when there is one, else by the `lrFX` itself
/// (one that can't be decoded gave the layer no effects). Groups never read their effects from it,
/// so theirs stays until they have a style.
fn legacy_effects_current(l: &Layer) -> bool {
    let Some((_, legacy)) = l.psd_blocks.iter().find(|(k, _)| k == b"lrFX") else { return true };
    let fx = &l.effects;
    let modern = fx.psd_raw.is_some() || l.psd_blocks.iter().any(|(k, _)| k == b"lmfx");
    if l.is_group() {
        return !modern && fx.items.is_empty();
    }
    if modern {
        return effects_unchanged(l) != Some(false);
    }
    crate::effects_map::parse_lrfx(legacy).map_or(fx.items.is_empty(), |(enabled, items)| enabled == fx.enabled && items == fx.items)
}

fn cmyk_of(fmt: &PixelFormat) -> bool {
    fmt.mode == ColorMode::Cmyk
}

/// The merged image's planes (colour channels, then alpha), big-endian, matted against white
/// when `matte`; with whether any pixel needs the alpha channel and whether any is below 1.
fn merged_planes(doc: &Document, fmt: &PixelFormat, cmyk: bool, matte: bool) -> (Vec<u8>, bool, bool) {
    let sample = fmt.sample;
    let cc = fmt.mode.color_channels();
    let bps = sample.bytes();
    let n = doc.size.area() as usize;
    let plane = n * bps;
    let mut planes = vec![0u8; plane * (cc + 1)];
    let (mut has_alpha, mut translucent) = (false, false);
    let white = photocraft_raster::from_rgba(fmt, [1.0, 1.0, 1.0, 1.0]);
    let canvas = doc.bounds();
    let w = canvas.width() as usize;
    let space = photocraft_compose::cmyk_space(doc);
    let lab16 = fmt.mode == ColorMode::Lab && sample == SampleType::U16;
    let _ = photocraft_compose::render_bands(doc, canvas, 0, |band| -> Result<(), ()> {
        // Retain alpha whenever it differs from opaque at the stored precision.
        has_alpha |= band.px.iter().any(|p| match sample {
            SampleType::U8 => q255(p[3]) < 255,
            SampleType::U16 => (p[3].clamp(0.0, 1.0) * 65535.0 + 0.5) as u16 != u16::MAX,
            SampleType::F32 => p[3] != 1.0,
        });
        translucent |= band.px.iter().any(|p| p[3] < 1.0);
        let start = (band.rect.y0 - canvas.y0) as usize * w;
        // Converted and encoded on all cores, then copied into each plane.
        let parts = crate::pixels::par_map(crate::pixels::bands(band.px.len()), |range| {
            // The composite came through the document's CMYK profile: convert back through it too.
            photocraft_color::convert::with_cmyk_space(space.as_ref(), || {
                let mut out: Vec<Vec<u8>> = vec![Vec::with_capacity(range.len() * bps); cc + 1];
                let mut v = [0.0f32; 5];
                for p in &band.px[range.clone()] {
                    photocraft_raster::from_rgba_into(fmt, *p, &mut v);
                    for c in 0..=cc {
                        // Matte against white like Photoshop (see `pixels::matte`).
                        let m = if c < cc && matte { crate::pixels::matte(v[c], v[cc], white[c]) } else { v[c] };
                        let x = if cmyk && c < cc { 1.0 - m } else { m };
                        // 16-bit Lab a*/b* use Photoshop's 0..65280 scale (`pixels::lab16_chroma`).
                        let x = if lab16 && (c == 1 || c == 2) { x * (crate::pixels::LAB16_CHROMA_MAX / 65535.0) } else { x };
                        encode_be(x, sample, &mut out[c]);
                    }
                }
                (range.start, out)
            })
        });
        for (at, part) in parts {
            for (c, src) in part.iter().enumerate() {
                let o = c * plane + (start + at) * bps;
                planes[o..o + src.len()].copy_from_slice(src);
            }
        }
        Ok(())
    });
    (planes, has_alpha, translucent)
}

/// Converts a document to a PSD file model (see [`document_to_psd_with`]).
pub fn document_to_psd(doc: &Document) -> PsdFile {
    document_to_psd_with(doc, &PsdExportOptions::default()).0
}

/// Converts a document to a PSD/PSB file model, returning warnings about
/// anything that could not be represented. The merged composite is rendered
/// with `photocraft_compose::flatten`.
pub fn document_to_psd_with(doc: &Document, opts: &PsdExportOptions) -> (PsdFile, Vec<String>) {
    document_to_psd_nested(doc, opts, 0, lightcraft_sysmem::profile().memory_budget())
}

/// The signature a kept tagged block is written with. `8B64` exists only in PSB files: a PSD
/// with an `8B64` block (kept from a PSB source, e.g. its global `FMsk` or `cinf`) is refused by
/// Photoshop as "not compatible with this version" (measured upstream in Photoshop 27.11).
fn block_signature(sig: [u8; 4], version: Version) -> [u8; 4] {
    if version == Version::Psd && sig == *b"8B64" { *b"8BIM" } else { sig }
}

/// The version a document is encoded as: PSB when asked for or past PSD's 30000 px; otherwise
/// PSD, which [`fit_psd_size`] turns into PSB once the encoded file proves too large.
pub(crate) fn psd_version(doc: &Document, force_psb: bool) -> Version {
    let exceeds_dimensions = doc.size.width > 30_000 || doc.size.height > 30_000;
    if force_psb || exceeds_dimensions { Version::Psb } else { Version::Psd }
}

/// Keeps an encoded PSD whose file fits `limit` (less [`PSD_SAVE_HEADROOM`]) and turns a larger
/// one into PSB. The decision is made on the exact length of the file as it will be written, not
/// on the raw pixel size: RLE usually packs the channels far below it. Promoting re-encodes
/// nothing (only the RLE row-count tables widen, see [`PsdFile::promote_to_psb`]).
/// Returns a warning when the version changed or could not be changed.
pub(crate) fn fit_psd_size(file: &mut PsdFile, limit: u64) -> Option<String> {
    if file.written_version().is_psb() {
        return None;
    }
    // A length that cannot be computed (it overflows) cannot fit either.
    if file.encoded_len().is_ok_and(|len| len.saturating_add(PSD_SAVE_HEADROOM) <= limit) {
        return None;
    }
    match file.promote_to_psb() {
        Ok(()) => {
            // The layer info padding depends on the version.
            pad_layer_info(file);
            Some("encoded size exceeds 2 GB; written as PSB".into())
        }
        Err(e) => Some(format!("encoded size exceeds 2 GB, but the file could not be written as PSB: {e}")),
    }
}

/// Photoshop pads the layer info to 4 bytes (an even pad misaligns readers after a global
/// `Lr16`/`Lr32` block, #200). In a global block the length is the exact data length and the
/// padding follows the block: readers that check that length exactly (Unity's PSD Importer)
/// reject it otherwise. A length that cannot be computed keeps the even default.
fn pad_layer_info(file: &mut PsdFile) {
    let padded = file.pad_layer_info_to(4);
    if let Some(info) = &mut file.layer_info {
        match (&mut file.layer_info_placement, padded) {
            (LayerInfoPlacement::GlobalBlock { padding, .. }, Ok(())) => *padding = info.padding.replace(Vec::new()),
            (_, Ok(())) => {}
            (_, Err(_)) => info.padding = None,
        }
    }
}

/// [`document_to_psd_with`] for a document embedded `depth` smart objects deep.
fn document_to_psd_nested(doc: &Document, opts: &PsdExportOptions, depth: u32, memory_budget: u64) -> (PsdFile, Vec<String>) {
    document_to_psd_sized(doc, opts, depth, memory_budget, PSD_MAX_FILE_SIZE)
}

/// [`document_to_psd_nested`] with the largest file kept as PSD (lowered by tests).
fn document_to_psd_sized(doc: &Document, opts: &PsdExportOptions, depth: u32, memory_budget: u64, size_limit: u64) -> (PsdFile, Vec<String>) {
    let mut compatible = doc.clone();
    compatible.normalize_legacy_groups();
    let doc = &compatible;
    if doc.walk().iter().any(|(_, _, l)| matches!(&l.content, LayerContent::Group(g) if g.isolation == photocraft_doc::GroupIsolation::NonIsolated)) {
        // Photoshop cannot encode isolation independently from the outer blend.
        // Flatten the complete detached document with its actual backdrop,
        // never a backdrop-dependent subtree against transparency.
        let surface = photocraft_compose::flatten_to_surface(doc, doc.pixel_format(), None);
        let mut flat = doc.clone();
        flat.layers = vec![Layer::new("PDF group composition", LayerContent::Raster(surface))];
        flat.layer_comps.clear();
        flat.last_document_state = None;
        flat.last_applied_comp = None;
        let (file, mut warnings) = document_to_psd_sized(&flat, opts, depth, memory_budget, size_limit);
        warnings.push("Independent PDF group isolation cannot be represented as PSD layers; the complete document was flattened with its backdrop. The native document is unchanged.".into());
        return (file, warnings);
    }
    if doc.mode == ColorMode::Multichannel {
        return crate::multichannel_map::document_to_psd(doc, opts.force_psb, size_limit);
    }
    let fmt = doc.pixel_format();
    let sample = fmt.sample;
    let cc = fmt.mode.color_channels();
    let big = doc.size.width > 30_000 || doc.size.height > 30_000;
    let version = psd_version(doc, opts.force_psb);
    let mut ex = Ex {
        fmt,
        dpi: doc.resolution_dpi,
        read_linked_files: opts.read_linked_files,
        text_styles: doc.text_styles.clone(),
        mask_fmt: PixelFormat::new(ColorMode::Grayscale, sample, false),
        cc,
        cmyk: fmt.mode == ColorMode::Cmyk,
        version,
        next_id: 0,
        used_ids: Default::default(),
        layer_ids: Default::default(),
        canvas: doc.bounds(),
        memory_budget,
        records: Vec::new(),
        warnings: Vec::new(),
        generation_remaining: crate::psd_generation::DOCUMENT_BYTES,
        guides: doc.guides.clone(),
        comps: (!crate::comps_map::comps_unchanged(doc)).then(|| (doc.layer_comps.clone(), doc.last_document_state.clone())),
        smart: SmartOut::new(doc, depth),
        patterns: doc.patterns.clone(),
        background: psd_background(doc),
    };
    if big && !opts.force_psb {
        ex.warnings.push("document exceeds 30000 px; written as PSB".into());
    }
    if fmt.mode != doc.mode {
        ex.warnings.push(format!("{:?} document written as {:?}", doc.mode, fmt.mode));
    }
    if let Some(notice) = fallback::LossCollector::document(doc).notice() {
        ex.warnings.push(notice);
    }
    // Assign layer ids up front (stable across round trips): keep unique
    // `psd_id`s, number the rest after them; dividers come after all.
    {
        let walk = doc.walk();
        let mut used = std::collections::HashSet::new();
        for (_, _, l) in &walk {
            if let Some(id) = l.psd_id
                && used.insert(id)
            {
                ex.layer_ids.insert(l.id, id);
            }
        }
        let mut next = 1u32;
        for (_, _, l) in &walk {
            if let std::collections::hash_map::Entry::Vacant(e) = ex.layer_ids.entry(l.id) {
                while used.contains(&next) {
                    next += 1;
                }
                used.insert(next);
                e.insert(next);
            }
        }
        ex.next_id = used.iter().copied().max().unwrap_or(0);
        ex.used_ids = used;
    }
    let space = photocraft_compose::cmyk_space(doc);
    photocraft_color::convert::with_cmyk_space(space.as_ref(), || ex.emit(&doc.layers));

    // Merged composite, rendered and encoded in bands (no full-size float composite). Matting
    // against white only changes pixels with alpha < 1; if some are slightly translucent but all
    // round to opaque (so no alpha channel is written), encode once more without the matte.
    let (mut planes, has_alpha, translucent) = merged_planes(doc, &fmt, cmyk_of(&fmt), opts.merged_matte);
    if !has_alpha && translucent && opts.merged_matte {
        planes = merged_planes(doc, &fmt, cmyk_of(&fmt), false).0;
    }
    let n = doc.size.area() as usize;
    if !has_alpha {
        planes.truncate(cc * n * sample.bytes());
    }
    let canvas = doc.bounds();
    let max_extra = 56 - cc - usize::from(has_alpha);
    if doc.channels.len() > max_extra {
        ex.warnings.push(format!("only {max_extra} alpha channels fit in PSD; the rest were dropped"));
    }
    let mut extra: Vec<_> = doc.channels.iter().take(max_extra).collect();
    // Saved in Quick Mask mode: the mask is written as the last extra channel and flagged by
    // resource 1022 (quick mask info: channel id, initially-empty flag), as Photoshop does.
    let quick_mask_id = match &doc.quick_mask {
        Some(q) if extra.len() < max_extra => {
            extra.push(q);
            Some((cc + usize::from(has_alpha) + extra.len() - 1) as u16)
        }
        Some(_) => {
            ex.warnings.push("Quick Mask was dropped because the PSD channel limit was reached".into());
            None
        }
        None => None,
    };
    for a in &extra {
        let s = if a.surface.format() != ex.mask_fmt { a.surface.convert(ex.mask_fmt) } else { a.surface.clone() };
        let bytes = s.to_interleaved(canvas);
        planes.extend(deinterleave(&bytes, 1, sample, &[false]).remove(0));
    }
    let channels = (cc + usize::from(has_alpha) + extra.len()) as u16;
    let header = Header::new(version, doc.size.width, doc.size.height, channels, psd_depth(sample), psd_mode(fmt.mode));
    let mcomp = if sample == SampleType::F32 { Compression::Raw } else { opts.merged_compression };
    let image_data = ImageData::encode(mcomp, &planes, &header)
        .or_else(|_| ImageData::encode(Compression::Raw, &planes, &header))
        .unwrap_or_else(|_| ImageData::new(Compression::Raw, planes));

    // Resources.
    let mut resources = vec![
        ImageResource::new(ids::RESOLUTION_INFO, ResolutionInfo::from_dpi(f64::from(doc.resolution_dpi)).to_bytes()),
        ImageResource::new(ids::GLOBAL_ANGLE, (doc.global_light.angle.round() as i32).to_be_bytes().to_vec()),
        ImageResource::new(ids::GLOBAL_ALTITUDE, (doc.global_light.altitude.round() as i32).to_be_bytes().to_vec()),
    ];
    if let Some(icc) = &doc.icc_profile {
        resources.push(ImageResource::new(ids::ICC_PROFILE, icc.to_vec()));
    }
    if !doc.guides.horizontal.is_empty() || !doc.guides.vertical.is_empty() {
        resources.push(ImageResource::new(1032, guides_resource(doc)));
    }
    if !extra.is_empty() {
        // One entry per extra channel, the merged transparency included: one short, Photoshop
        // refuses the file ("unexpected end-of-file").
        let names: Vec<&str> = has_alpha.then_some("Transparency").into_iter().chain(extra.iter().map(|a| a.name.as_str())).collect();
        resources.push(ImageResource::new(1006, pascal_names_resource(&names)));
        resources.push(ImageResource::new(1045, unicode_names_resource(&names)));
        let display = crate::channel_map::display_info(&extra, has_alpha);
        resources.push(ImageResource::new(crate::channel_map::DISPLAY_INFO, display));
    }
    if let Some(id) = quick_mask_id {
        let mut data = id.to_be_bytes().to_vec();
        data.push(0);
        resources.push(ImageResource::new(crate::channel_map::QUICK_MASK_INFO, data));
    }
    resources.extend(path_resources(doc, &mut ex.warnings));
    if let Some(groups) = link_group_resource(&doc.layers) {
        resources.push(ImageResource::new(ids::LAYER_GROUP_INFO, groups));
    }
    if let Some(x) = &doc.metadata.xmp {
        // The pixels are saved as they are shown: never let a reader rotate them again.
        resources.push(ImageResource::new(ids::XMP, lightcraft_meta::upright_xmp(x).as_bytes().to_vec()));
    }
    if let Some(e) = &doc.metadata.exif {
        resources.push(ImageResource::new(ids::EXIF, lightcraft_tiff::exif::upright(e).into_owned()));
    }
    let mut global_blocks = Vec::new();
    for (sig, key, data) in &ex.smart.finish(crate::annotations_map::export_blocks(doc, crate::pattern_map::export_global_blocks(doc))) {
        // A kept (unreadable) layer block would sit beside the one written for the layers.
        if !ex.records.is_empty() && matches!(key, b"Layr" | b"Lr16" | b"Lr32") {
            continue;
        }
        // The signature follows the final version, set once the file is sized (end of this function).
        let block = global_block(*sig, *key, data);
        // A kept marker describes the opened composite and would reinterpret the first alpha channel.
        if !has_alpha && matches!(&block.key, b"MTrn" | b"Mtrn" | b"Mt16" | b"Mt32") {
            continue;
        }
        global_blocks.push(block);
    }
    let comps_resource = ex.comps.is_some().then(|| crate::comps_map::write_comps_resource(doc));
    let (slices_resource, slices_warning) = crate::slices_map::export_resource(doc, &ex.layer_ids);
    if let Some(warning) = slices_warning {
        ex.warnings.push(warning);
    }
    for (id, name, data) in &doc.metadata.psd_resources {
        // Layer comps: the preserved list while unchanged, else regenerated (or dropped) below.
        if *id == crate::comps_map::LAYER_COMPS && comps_resource.is_some() {
            continue;
        }
        // Slices: the preserved resource while unchanged, else regenerated (or dropped) below.
        if *id == crate::slices_map::SLICES && slices_resource.is_some() {
            continue;
        }
        if !keep_imported_resource(doc, *id, data) {
            continue;
        }
        let mut r = ImageResource::new(*id, data.to_vec());
        r.name = legacy_name(name);
        resources.push(r);
    }
    if let Some(data) = crate::annotations_map::fresh_scale_resource(doc) {
        resources.push(ImageResource::new(crate::annotations_map::MEASUREMENT_SCALE, data));
    }
    if let Some(Some(data)) = comps_resource {
        resources.push(ImageResource::new(crate::comps_map::LAYER_COMPS, data));
    }
    if let Some(Some(data)) = slices_resource {
        resources.push(ImageResource::new(crate::slices_map::SLICES, data));
    }
    resources.push(version_info_resource(true));

    let has_layers = !ex.records.is_empty();
    // Photoshop writes a merged-transparency marker (`Mtrn`, `Mt16`, `Mt32`) before the layer
    // block and won't open a file whose `Lr16`/`Lr32` comes first: the layer block goes right
    // after the last kept marker, else first.
    let index = global_blocks.iter().rposition(|b| matches!(&b.key, b"MTrn" | b"Mtrn" | b"Mt16" | b"Mt32")).map_or(0, |i| i + 1);
    let placement = match (has_layers, sample) {
        (true, SampleType::U16) => LayerInfoPlacement::GlobalBlock { index, signature: *b"8BIM", key: *b"Lr16", padding: None },
        (true, SampleType::F32) => LayerInfoPlacement::GlobalBlock { index, signature: *b"8BIM", key: *b"Lr32", padding: None },
        _ => LayerInfoPlacement::Section,
    };
    let records = std::mem::take(&mut ex.records);
    let layer_info = has_layers.then_some(LayerInfo { merged_alpha: has_alpha, layers: records, padding: None });
    // 32-bit files carry Photoshop's HDR toning records as Color Mode Data; Photoshop will not
    // open a 32-bit file without them (#291).
    let color_mode_data = photocraft_psd::hdr::color_mode_data_for_depth(header.depth);
    let mut file = PsdFile {
        header,
        color_mode_data,
        resources,
        layer_info,
        layer_info_placement: placement,
        global_layer_mask: (has_layers || !global_blocks.is_empty()).then(GlobalLayerMask::default),
        global_blocks,
        layer_mask_trailing: Vec::new(),
        image_data,
        write_as_psb: false,
    };
    pad_layer_info(&mut file);
    ex.warnings.extend(fit_psd_size(&mut file, size_limit));
    let version = file.written_version();
    for block in &mut file.global_blocks {
        block.signature = block_signature(block.signature, version);
    }
    (file, ex.warnings)
}

/// PSD mask parameters for a user mask's and a vector mask's (density, feather); `None` when
/// every value is the default (density 1, feather 0).
fn mask_parameters(user: Option<(f32, f32)>, vector: Option<(f32, f32)>) -> Option<MaskParameters> {
    let density = |v: Option<(f32, f32)>| v.and_then(|(d, _)| (d < 1.0).then(|| q255(d)));
    let feather = |v: Option<(f32, f32)>| v.and_then(|(_, f)| (f != 0.0).then_some(f64::from(f)));
    let p =
        MaskParameters { flags: 0, user_density: density(user), user_feather: feather(user), vector_density: density(vector), vector_feather: feather(vector) };
    let flags = u8::from(p.user_density.is_some())
        | u8::from(p.user_feather.is_some()) << 1
        | u8::from(p.vector_density.is_some()) << 2
        | u8::from(p.vector_feather.is_some()) << 3;
    (flags != 0).then_some(MaskParameters { flags, ..p })
}

mod resources;
use resources::link_group_resource;
pub(crate) use resources::{global_block, guides_resource, keep_imported_resource, legacy_name, pascal_names_resource, path_resources, unicode_names_resource};

mod linked_source;
use linked_source::source_geometry;

#[cfg(test)]
mod tests;
