//! Linear light in 32-bit documents.
//!
//! The document's profile says how its samples are stored: a profile with linear tone curves means
//! linear light, any other profile (or none) means encoded values. Image › Mode › 32 Bits/Channel
//! decodes RGB and Grayscale colour samples and tags the document with the linear variant of its
//! profile; leaving 32 bits encodes them again and restores the profile they came from. Masks,
//! alpha and alpha channels hold coverage and are never decoded.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use photocraft_algo::selection::rgba8_image;
pub(crate) use photocraft_cms::linear::is_linear;
use photocraft_cms::linear::{curves, encoded_profile, encoding_curves};
use photocraft_cms::{Builtin, ColorSpace, Curve, Intent, Profile};
use photocraft_color::{Color, ColorMode, SampleType, read_sample, write_sample};
use photocraft_doc::text_styles::StyleAttrs;
use photocraft_doc::vector_design::{appearance::AppearanceItem, live::LiveGroup};
use photocraft_doc::{Artboard, ArtboardBackground, Document, Layer, LayerContent, LayerId, Pattern, TextStyles};
use photocraft_geom::Rect;
use photocraft_raster::{Surface, Tile};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

mod parameters;

pub(crate) use parameters::picked_layers;
pub use parameters::{adjustment_from_params, adjustment_params, picked_filter, stored_filter};

use crate::channel_cmds::{ChanRef, Target, target_of};
use crate::color_cmds::{composite_profile, convert_document_from, document_profile, fill_colors, layer_colors, linear_variant};
use crate::image_cmds::{convert_trees_depth, for_each_layer, for_each_surface};
use crate::{Result, Session};

/// Whether `doc` stores linear light. Only a tag says so.
pub fn holds_linear_light(doc: &Document) -> bool {
    has_tone(doc.mode) && doc.icc_profile.is_some() && is_linear(&document_profile(doc))
}

fn has_tone(mode: ColorMode) -> bool {
    matches!(mode, ColorMode::Rgb | ColorMode::Grayscale)
}

/// The profile `doc` holds linear light in, if it does.
fn linear_tag(doc: &Document) -> Option<Arc<Profile>> {
    holds_linear_light(doc).then(|| document_profile(doc))
}

/// What a sample of a colour channel becomes.
pub(crate) type Tone<'a> = &'a (dyn Fn(usize, f32) -> f32 + Sync);

/// The way from one kind of colour samples, linear light or encoded, to the other.
pub(crate) struct Tones {
    curves: [Curve; 3],
    decode: bool,
}

impl Tones {
    /// Between two ways of storing colours, each given by the linear profile it holds light in, or
    /// `None` for encoded values. `None` when the samples need no change.
    fn between(from: Option<&Profile>, to: Option<&Profile>) -> Option<Tones> {
        match (from, to) {
            (None, Some(linear)) => Some(Tones { curves: encoding_curves(linear), decode: true }),
            (Some(linear), None) => Some(Tones { curves: encoding_curves(linear), decode: false }),
            _ => None,
        }
    }

    /// From what `doc` stores to what a picker shows, which every comparison of colours is made for.
    pub(crate) fn picked(doc: &Document) -> Option<Tones> {
        Tones::between(linear_tag(doc).as_deref(), None)
    }

    /// [`picked`](Self::picked) for the target of a paint command's `p`: a mask, an alpha channel
    /// and the Quick Mask hold coverage.
    pub(crate) fn picked_target(doc: &Document, p: &Value) -> Option<Tones> {
        Tones::picked(doc).filter(|_| target_of(p) == Target::Pixels)
    }

    /// Runs `f` with the function for the samples, made once for all of them.
    pub(crate) fn with<R>(&self, f: impl FnOnce(Tone) -> R) -> R {
        if self.decode {
            return f(&|channel, v| self.curves[channel].eval64(f64::from(v)) as f32);
        }
        let inverse = self.curves.each_ref().map(|c| c.inverse64_many());
        f(&|channel, v| inverse[channel](f64::from(v)) as f32)
    }

    /// Turns interleaved samples in place, the first `colors` of every `channels` a colour.
    fn map(&self, samples: &mut [f32], channels: usize, colors: usize) {
        self.with(|f| {
            samples.par_chunks_exact_mut(channels).for_each(|pixel| {
                for (channel, v) in pixel[..colors].iter_mut().enumerate() {
                    // The numbers of a fourth ink are read like the third's.
                    *v = f(channel.min(2), *v);
                }
            });
        });
    }
}

/// Runs `f` with the function of `tones`, if there is one.
pub(crate) fn with_tone<R>(tones: Option<&Tones>, f: impl FnOnce(Option<Tone>) -> R) -> R {
    match tones {
        Some(tones) => tones.with(|tone| f(Some(tone))),
        None => f(None),
    }
}

/// `profile` for linear samples: linear sRGB for sRGB, else its [`linear_variant`]. `None` when
/// it has no tone curves to leave out, only lookup tables.
pub(crate) fn linear_profile(profile: &Profile) -> Option<Profile> {
    if profile.same_colors(Builtin::Srgb.profile()) {
        return Some(Builtin::LinearSrgb.profile().clone());
    }
    profile.is_matrix_shaper().then(|| linear_variant(profile).ok())?
}

/// Decodes the colour samples of a 32-bit `doc`, whose samples are encoded in `profile`, and tags
/// it with the linear variant of that profile. A profile that is linear already only becomes the
/// tag of the samples it describes.
pub(crate) fn decode_document(doc: &mut Document, profile: &Arc<Profile>) -> Result<()> {
    if !has_tone(doc.mode) || is_linear(profile) {
        return Ok(());
    }
    let Some(linear) = linear_profile(profile) else {
        // Only lookup tables describe these colours, so there are no curves to take off.
        let gray = doc.mode == ColorMode::Grayscale;
        let linear = if gray { photocraft_cms::builtin::linear_gray() } else { Builtin::LinearSrgb.profile() };
        return convert_document_from(doc, profile, linear, Intent::RelativeColorimetric, true);
    };
    // sRGB's many copies differ in their sampled curves, not in the colours they mean.
    let encoded = if profile.same_colors(Builtin::Srgb.profile()) { Builtin::Srgb.profile() } else { profile };
    Tones { curves: curves(encoded), decode: true }.with(|f| map_document(doc, SampleType::F32, f));
    doc.icc_profile = Some(linear.to_bytes());
    Ok(())
}

/// Encodes the colour samples of a `doc` that holds linear light, stores them at `depth`, and tags
/// it with the encoded profile. A document of encoded samples is left alone.
pub(crate) fn encode_document(doc: &mut Document, depth: SampleType) {
    if let Some(linear) = linear_tag(doc)
        && let Some(tones) = Tones::between(Some(&linear), None)
    {
        tones.with(|f| map_document(doc, depth, f));
        // The layers are 32-bit now, whatever they were.
        doc.depth = SampleType::F32;
        convert_trees_depth(doc, depth);
        doc.icc_profile = Some(encoded_profile(&linear).to_bytes());
    }
}

/// `doc` flattened to one 32-bit layer without a matte, in its own space, or in the RGB it shows
/// when its mode has no tone curves.
pub(crate) fn flattened_float(doc: &Document) -> Result<Document> {
    let (mode, icc) = if has_tone(doc.mode) { (doc.mode, doc.icc_profile.clone()) } else { (ColorMode::Rgb, Some(composite_profile(doc).to_bytes())) };
    let mut flat = Document::new(&doc.name, doc.size, mode, SampleType::F32);
    flat.resolution_dpi = doc.resolution_dpi;
    flat.icc_profile = icc;
    flat.metadata = doc.metadata.clone();
    let mut layer = Layer::raster("Background", flat.pixel_format());
    *crate::pixels_mut(&mut layer)? = crate::file_cmds::flattened_checked(doc, flat.pixel_format(), "flattening")?;
    flat.layers.push(layer);
    Ok(flat)
}

/// `doc` for an output that writes its numbers as they are (paper, a page of a PDF, a palette):
/// linear light is flattened in its own space and encoded; encoded documents pass unchanged.
pub(crate) fn encoded_for_output(doc: Document) -> Result<Document> {
    if !holds_linear_light(&doc) {
        return Ok(doc);
    }
    let mut flat = flattened_float(&doc)?;
    encode_document(&mut flat, SampleType::F32);
    Ok(flat)
}

/// Merges a `doc` that holds linear light into one encoded layer, for a mode that reads its numbers
/// as inks or palette colours.
pub(crate) fn merge_encoded(doc: &mut Document, active: &mut Option<LayerId>) -> Result<()> {
    if holds_linear_light(doc) {
        doc.layers = flattened_float(doc)?.layers;
        *active = doc.layers.first().map(|l| l.id);
        encode_document(doc, doc.depth);
    }
    Ok(())
}

/// 8-bit RGBA of `area` of `surface`, a layer of `doc` (`None`: of the composite), in the values a
/// picker shows. Selection tolerances and the models are made for those.
pub(crate) fn picked_rgba8(doc: &Document, surface: Option<&Surface>, area: Rect) -> Vec<[u8; 4]> {
    let tones = Tones::picked(doc);
    match surface {
        Some(surface) => picked_surface(tones.as_ref(), surface, area),
        None => bytes(&picked_pixels(tones.as_ref(), &photocraft_compose::render(doc, area).px)),
    }
}

/// [`picked_rgba8`] of a surface whose samples go through `tones`.
pub(crate) fn picked_surface(tones: Option<&Tones>, surface: &Surface, area: Rect) -> Vec<[u8; 4]> {
    if tones.is_none() {
        return rgba8_image(surface, area);
    }
    let mut px = vec![[0.0; 4]; area.width() as usize * area.height() as usize];
    surface.read_rgba_into(area, &mut px);
    bytes(&picked_pixels(tones, &px))
}

fn bytes(px: &[[f32; 4]]) -> Vec<[u8; 4]> {
    px.iter().map(|p| p.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)).collect()
}

/// RGBA pixels with their colours through `tones`.
pub(crate) fn picked_pixels<'a>(tones: Option<&Tones>, px: &'a [[f32; 4]]) -> Cow<'a, [[f32; 4]]> {
    let Some(tones) = tones else { return Cow::Borrowed(px) };
    let mut px = px.to_vec();
    tones.map(px.as_flattened_mut(), 4, 3);
    Cow::Owned(px)
}

/// `source` for pixels that go into `target` without a profile conversion: linear light or
/// encoded, as `target` stores its own.
pub(crate) fn toned_like(source: Document, target: &Document) -> Result<Document> {
    toned(source, holds_linear_light(target))
}

/// `source`, flattened when it has to be decoded to linear light (`linear`) or encoded. Modes
/// without tone curves are decoded as the RGB they show.
pub(crate) fn toned(source: Document, linear: bool) -> Result<Document> {
    if holds_linear_light(&source) == linear {
        return Ok(source);
    }
    let mut flat = flattened_float(&source)?;
    if holds_linear_light(&flat) {
        encode_document(&mut flat, SampleType::F32);
    } else {
        let profile = document_profile(&flat);
        decode_document(&mut flat, &profile)?;
    }
    Ok(flat)
}

/// Turns interleaved samples `doc` stores, the first `colors` of every `channels` a colour, into
/// what `like` stores for them, or into encoded values (`None`).
pub(crate) fn store_like(doc: &Document, like: Option<&Document>, samples: &mut [f32], channels: usize, colors: usize) {
    let to = like.and_then(linear_tag);
    if let Some(tones) = Tones::between(linear_tag(doc).as_deref(), to.as_deref()) {
        tones.map(samples, channels, colors);
    }
}

/// Coverage (an alpha channel, a mask) that becomes the colours of `doc`: it shows as the grey it is
/// as a channel. One plane for every colour channel when they differ from the coverage.
pub(crate) fn stored_coverage(doc: &Document, coverage: Vec<f32>) -> Vec<Vec<f32>> {
    let Some(tones) = Tones::between(None, linear_tag(doc).as_deref()) else { return vec![coverage] };
    tones.with(|f| (0..doc.mode.color_channels()).map(|channel| coverage.par_iter().map(|v| f(channel, *v)).collect()).collect())
}

/// The profile of a grayscale document that takes the samples of colour channel `channel` of `doc`
/// as they are, when they are linear light: encoded, they get the channel's own numbers back.
pub(crate) fn channel_profile(doc: &Document, channel: ChanRef) -> Option<Arc<Vec<u8>>> {
    let channel = match channel {
        ChanRef::Composite => 0,
        ChanRef::Color(k) => k,
        _ => return None,
    };
    let linear = linear_tag(doc)?;
    if linear.color_space == ColorSpace::Gray {
        return doc.icc_profile.clone();
    }
    let sgray = Builtin::SGray.profile();
    let mut gray = sgray.clone();
    gray.gray_trc = Some(encoding_curves(&linear)[channel].clone());
    gray.description = format!("{} (one channel)", linear.description);
    let gray = gray.with_encoded_bytes();
    let gray = if gray.same_colors(sgray) { sgray } else { &gray };
    linear_variant(gray).ok().map(|p| p.to_bytes())
}

/// Turns colours picked on screen (a swatch, a picker or hex value: encoded) into the numbers
/// `doc` stores, so painting with one shows that colour.
pub fn storing(doc: &Document) -> impl Fn(&mut Color) + use<> {
    let gray = doc.mode == ColorMode::Grayscale;
    let tones = Tones::between(None, linear_tag(doc).as_deref());
    move |c| {
        if let Some(tones) = &tones {
            tones.with(|f| map_color(c, gray, f));
        }
    }
}

/// Turns colours `doc` stores into what a picker shows: the inverse of [`storing`].
pub fn picking(doc: &Document) -> impl Fn(&mut Color) + use<> {
    let gray = doc.mode == ColorMode::Grayscale;
    let tones = Tones::between(linear_tag(doc).as_deref(), None);
    move |c| {
        if let Some(tones) = &tones {
            tones.with(|f| map_color(c, gray, f));
        }
    }
}

/// `map` ([`storing`] or [`picking`]) for one RGBA colour.
pub fn through(map: impl Fn(&mut Color), [r, g, b, a]: [f32; 4]) -> [f32; 4] {
    let mut c = Color::rgba(r, g, b, a);
    map(&mut c);
    let [r, g, b] = c.to_rgb();
    [r, g, b, a]
}

/// [`storing`] for one RGBA colour.
pub fn stored_color(doc: &Document, rgba: [f32; 4]) -> [f32; 4] {
    through(storing(doc), rgba)
}

/// [`picking`] for one RGBA colour.
pub fn picked_color(doc: &Document, rgba: [f32; 4]) -> [f32; 4] {
    through(picking(doc), rgba)
}

/// A picked colour as the target of a paint command's `p` in the active document stores it. A
/// mask, an alpha channel and the Quick Mask take its values as coverage.
pub(crate) fn paint_color(s: &Session, p: &Value, rgba: [f32; 4]) -> [f32; 4] {
    match s.active() {
        Some(d) if target_of(p) == Target::Pixels => stored_color(&d.doc, rgba),
        _ => rgba,
    }
}

/// Applies `f` to every colour value of `doc`: pixels and caches, the colours of fills, type,
/// shapes and effects, and what [`map_unprofiled`] covers.
fn map_document(doc: &mut Document, depth: SampleType, f: Tone) {
    let gray = doc.mode == ColorMode::Grayscale;
    for layers in layer_trees(doc) {
        for_each_surface(layers, false, &mut |surface, _| map_surface(surface, f));
        for_each_layer(layers, &mut |layer| {
            let mut mapped = false;
            layer_colors(layer, &mut |c| {
                map_color(c, gray, f);
                mapped = true;
            });
            if mapped {
                forget_psd_colors(layer);
            }
        });
    }
    map_unprofiled(doc, depth, gray, f);
}

/// The document's layers and those of every symbol master.
fn layer_trees(doc: &mut Document) -> impl Iterator<Item = &mut Vec<Layer>> {
    std::iter::once(&mut doc.layers).chain(doc.symbols.iter_mut().map(|s| &mut s.layers))
}

/// Before `doc` becomes a document of `profile`: carries the colours that a profile conversion
/// leaves as they are from linear light to encoded values or back.
pub(crate) fn carry_tones(doc: &mut Document, profile: &Profile) {
    let from = linear_tag(doc);
    let to = is_linear(profile).then_some(profile);
    if let Some(tones) = Tones::between(from.as_deref(), to) {
        let linear = from.as_deref().or(to);
        let gray = linear.is_some_and(|p| p.color_space == ColorSpace::Gray);
        let depth = if to.is_some() { SampleType::F32 } else { doc.depth };
        tones.with(|f| map_unprofiled(doc, depth, gray, f));
    }
}

/// Applies `f` to the colour values of `doc` that a profile conversion does not reach: video
/// frames, the colours of [`unprofiled_colors`], swatches, type styles and patterns. Frames and
/// patterns keep their own depth in a document, so they are stored at `depth`.
fn map_unprofiled(doc: &mut Document, depth: SampleType, gray: bool, f: Tone) {
    for layers in layer_trees(doc) {
        for_each_layer(layers, &mut |layer| {
            for frame in layer.video.iter_mut().flat_map(|v| &mut v.frames) {
                map_own_surface(frame, depth, f);
            }
            let mut mapped = false;
            unprofiled_colors(layer, &mut |c| {
                map_color(c, gray, f);
                mapped = true;
            });
            if mapped {
                forget_psd_colors(layer);
            }
        });
    }
    for swatch in &mut doc.swatches.swatches {
        fill_colors(&mut swatch.paint, &mut |c| map_color(c, gray, f));
    }
    text_style_colors(&mut doc.text_styles, &|c| map_color(c, gray, f));
    doc.patterns.iter_mut().for_each(|p| map_own_surface(&mut p.surface, depth, f));
}

/// Applies `f` to the colour of every named type style that sets one.
pub(crate) fn text_style_colors(styles: &mut TextStyles, f: &impl Fn(&mut Color)) {
    let TextStyles { character, paragraph, basic, .. } = styles;
    let characters = character.iter_mut().map(|style| &mut style.attrs);
    let paragraphs = paragraph.iter_mut().chain([basic]).map(|style| &mut style.char_attrs);
    characters.chain(paragraphs).for_each(|attrs| attrs_color(attrs, f));
}

/// Applies `f` to the colour a set of character attributes holds, if it does.
pub(crate) fn attrs_color(attrs: &mut StyleAttrs, f: &impl Fn(&mut Color)) {
    if let Some(value) = attrs.get_mut("color")
        && let Ok(mut color) = Color::deserialize(&*value)
    {
        f(&mut color);
        *value = json!(color);
    }
}

/// A library pattern (its pixels are encoded) as `doc` stores it.
pub(crate) fn stored_pattern(doc: &Document, mut pattern: Pattern) -> Pattern {
    if let Some(tones) = Tones::between(None, linear_tag(doc).as_deref()) {
        tones.with(|f| map_own_surface(&mut pattern.surface, SampleType::F32, f));
    }
    pattern
}

/// A pattern as `doc` stores it, the way the library keeps one: the inverse of [`stored_pattern`].
pub(crate) fn picked_pattern(doc: &Document, mut pattern: Pattern) -> Pattern {
    if let Some(tones) = Tones::between(linear_tag(doc).as_deref(), None) {
        tones.with(|f| map_own_surface(&mut pattern.surface, SampleType::F32, f));
    }
    pattern
}

/// `surface`, the pixels of a layer of `doc`, with encoded colours, for a view that draws them
/// itself instead of through the canvas's display conversion.
pub fn encoded_surface<'a>(doc: &Document, surface: &'a Surface) -> Cow<'a, Surface> {
    let Some(tones) = Tones::picked(doc) else { return Cow::Borrowed(surface) };
    let mut surface = surface.clone();
    tones.with(|f| map_own_surface(&mut surface, SampleType::F32, f));
    Cow::Owned(surface)
}

/// Applies `f` to the colours of a surface that keeps its own format in a document, and stores it
/// at `depth`. Ink and palette modes have no tone curve.
fn map_own_surface(surface: &mut Surface, depth: SampleType, f: Tone) {
    if has_tone(surface.format().mode) {
        map_surface(surface, f);
        *surface = surface.convert(surface.format().with_sample(depth));
    }
}

/// Makes `surface` 32-bit float and applies `f` to its colour samples, not to its alpha.
fn map_surface(surface: &mut Surface, f: Tone) {
    let format = surface.format().with_sample(SampleType::F32);
    if surface.format() != format {
        *surface = surface.convert(format);
    }
    let (channels, colors) = (format.channels(), format.mode.color_channels());
    let map = |samples: &mut [u8]| {
        for i in (0..samples.len() / 4).filter(|i| i % channels < colors) {
            let v = read_sample(samples, SampleType::F32, i);
            write_sample(samples, SampleType::F32, i, f(i % channels, v));
        }
    };
    let mut default = surface.default_bytes().to_vec();
    map(&mut default);
    // Coordinates that share a tile (a solid fill) keep sharing its mapped one.
    let unique: HashMap<*const Tile, &Arc<Tile>> = surface.tiles().map(|(_, t)| (Arc::as_ptr(t), t)).collect();
    let mapped: Vec<Arc<Tile>> = unique
        .values()
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|tile| {
            let mut tile = Tile::clone(tile);
            map(tile.bytes_mut());
            Arc::new(tile)
        })
        .collect();
    let mapped: HashMap<*const Tile, Arc<Tile>> = unique.keys().copied().zip(mapped).collect();
    let tiles: Vec<_> = surface.tiles().map(|(at, t)| (*at, mapped[&Arc::as_ptr(t)].clone())).collect();
    let mut out = Surface::with_default(format, &photocraft_raster::decode_pixel(&format, &default));
    out.put_tiles(tiles);
    *surface = out;
}

fn map_color(c: &mut Color, gray: bool, f: Tone) {
    let rgb = c.to_rgb();
    *c = if gray && c.mode == ColorMode::Grayscale {
        Color { alpha: c.alpha, ..Color::gray(f(0, c.c[0])) }
    } else if gray {
        let v = f(0, li_color::convert::rgb_to_gray(rgb));
        Color::rgba(v, v, v, c.alpha)
    } else {
        Color::rgba(f(0, rgb[0]), f(1, rgb[1]), f(2, rgb[2]), c.alpha)
    };
}

/// Applies `f` to the colours of `layer` itself, not of a group's children, that are not among its
/// [`layer_colors`].
fn unprofiled_colors(layer: &mut Layer, f: &mut impl FnMut(&mut Color)) {
    parameters::recorded_colors(layer, f);
    if let LayerContent::Group(group) = &mut layer.content
        && let Some(Artboard { background: ArtboardBackground::Custom(c), .. }) = &mut group.artboard
    {
        f(c);
    }
    for item in layer.vector.appearance.iter_mut().flat_map(|a| &mut a.items) {
        match item {
            AppearanceItem::Fill(fill) => fill_colors(&mut fill.paint, f),
            AppearanceItem::Stroke(stroke) => fill_colors(&mut stroke.base.paint, f),
            AppearanceItem::Mesh(mesh) => {
                for rgba in mesh.paint.points.iter_mut().map(|p| &mut p.rgba) {
                    let mut c = Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
                    f(&mut c);
                    let [r, g, b] = c.to_rgb();
                    *rgba = [r, g, b, c.alpha];
                }
            }
        }
    }
    if let Some(LiveGroup::LivePaint(paint)) = &mut layer.vector.live {
        paint.faces.iter_mut().filter_map(|face| face.paint.as_mut()).for_each(|p| fill_colors(p, f));
        paint.edges.iter_mut().filter_map(|edge| edge.stroke.as_mut()).for_each(|s| fill_colors(&mut s.paint, f));
    }
}

/// Drops the preserved PSD blocks that still describe `layer`'s colours as they were.
fn forget_psd_colors(layer: &mut Layer) {
    layer.effects.psd_raw = None;
    match &mut layer.content {
        LayerContent::Text(text) => text.psd_raw = None,
        LayerContent::Shape(shape) => shape.psd_raw = None,
        _ => {}
    }
    layer.psd_blocks.retain(|(key, _)| !matches!(key, b"SoCo" | b"GdFl" | b"vscg" | b"vstk"));
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod painting_tests;

#[cfg(test)]
mod output_tests;

#[cfg(test)]
mod pattern_tests;

#[cfg(test)]
mod transfer_tests;

#[cfg(test)]
mod comparing_tests;

#[cfg(test)]
mod recorded_colour_tests;
