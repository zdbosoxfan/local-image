//! Image › Adjustments beyond the per-pixel adjustment-layer kinds:
//!
//! * parameter parsing for Selective Color and Color Lookup (both also adjustment layers; their
//!   commands are generated with the other kinds in `commands.rs`),
//! * the destructive-only adjustments: Shadows/Highlights, Replace Color, Match Color and HDR
//!   Toning (maths in `photocraft_algo::tone`).
//!
//! Destructive adjustments convert the target (layer pixels, or a targeted alpha channel /
//! Quick Mask) to straight RGBA, so every colour model and bit depth is handled, and blend the
//! result through the selection like the other Image › Adjustments commands.

use photocraft_algo::tone::{self, HdrToning, MatchColor, ShadowsHighlights};
use photocraft_doc::{Adjustment, Document, Layer, LayerContent, Rect};
use photocraft_raster::{Surface, from_rgba_into, to_rgba};
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::linear_light::{Tones, picked_pixels, store_like};
use crate::{EngineError, Result, Session};

/// Built-in Color Lookup looks `(id, label)`.
pub use li_color::lutfile::BUILTIN as LOOKS;

/// Selective Color range keys in storage order.
pub const RANGES: [&str; 9] = ["reds", "yellows", "greens", "cyans", "blues", "magentas", "whites", "neutrals", "blacks"];

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

fn num(p: &Value, key: &str, default: f32) -> f32 {
    p.get(key).and_then(Value::as_f64).map_or(default, |v| v as f32)
}

/// Selective Color from params. Accepts per-range arrays (`"reds":[c,m,y,k]` in percent) and the
/// dialog's single-range form (`"colors":"reds","cyan":…,"magenta":…,"yellow":…,"black":…`);
/// `"method":"relative|absolute"`. Unspecified ranges keep `base`'s values.
pub fn selective_from_params(p: &Value, base: Option<&Adjustment>) -> Adjustment {
    let (mut relative, mut adj) = match base {
        Some(Adjustment::SelectiveColor { relative, adjustments }) => (*relative, *adjustments),
        _ => (true, [[0.0; 4]; 9]),
    };
    if let Some(m) = p.get("method").and_then(Value::as_str) {
        relative = m != "absolute";
    }
    if let Some(b) = p.get("relative").and_then(Value::as_bool) {
        relative = b;
    }
    for (i, key) in RANGES.iter().enumerate() {
        if let Some(a) = p.get(*key).and_then(Value::as_array) {
            for (k, v) in a.iter().take(4).enumerate() {
                adj[i][k] = (v.as_f64().unwrap_or(0.0) as f32).clamp(-100.0, 100.0);
            }
        }
    }
    let range = p.get("colors").and_then(Value::as_str).and_then(|c| RANGES.iter().position(|r| *r == c));
    if let Some(i) = range {
        for (k, key) in ["cyan", "magenta", "yellow", "black"].iter().enumerate() {
            if let Some(v) = p.get(*key).and_then(Value::as_f64) {
                adj[i][k] = (v as f32).clamp(-100.0, 100.0);
            }
        }
    }
    Adjustment::SelectiveColor { relative, adjustments: adj }
}

/// Color Lookup from params: `"lut"` (a built-in look id or `"none"`), `"file"` (a .cube / .3dl /
/// .look path, native only) or `"data"` (the file's text, with `"fileName"` naming its format),
/// `"interpolation":"trilinear|tetrahedral"`, `"dither":bool`. The table is embedded in the
/// layer, as Photoshop does. Unspecified fields keep `base`'s values.
pub fn lookup_from_params(p: &Value, base: Option<&Adjustment>) -> Result<Adjustment> {
    const CMD: &str = "colorLookup";
    let (mut name, mut lut, mut size, mut tetrahedral, mut dither, mut domain) = match base {
        Some(Adjustment::ColorLookup { name, lut, size, tetrahedral, dither, domain }) => (name.clone(), lut.clone(), *size, *tetrahedral, *dither, *domain),
        _ => (String::new(), None, 0, true, false, None),
    };
    let mut loaded: Option<(li_color::lutfile::LutFile, String, Option<photocraft_doc::LutDomain>)> = None;
    if let Some(id) = p.get("lut").and_then(Value::as_str) {
        if id == "none" || id.is_empty() {
            name.clear();
            lut = None;
            size = 0;
            domain = None;
        } else {
            let f = li_color::lutfile::builtin(id).ok_or_else(|| bad(CMD, format!("unknown look `{id}` (built-ins: {})", builtin_ids())))?;
            let label = f.title.clone();
            loaded = Some((f, label, None));
        }
    }
    if let Some(text) = p.get("data").and_then(Value::as_str) {
        let file_name = p.get("fileName").and_then(Value::as_str).unwrap_or("lut.cube");
        let f = li_color::lutfile::parse_with_domain(file_name, text.as_bytes()).map_err(|e| bad(CMD, e.0))?;
        loaded = Some((f.lut, base_name(file_name), lut_domain(f.domain_min, f.domain_max)));
    }
    if let Some(path) = p.get("file").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        let bytes = read_file(path).ok_or_else(|| bad(CMD, format!("can't read {path}")))?;
        let f = li_color::lutfile::parse_with_domain(path, &bytes).map_err(|e| bad(CMD, format!("{path}: {}", e.0)))?;
        loaded = Some((f.lut, base_name(path), lut_domain(f.domain_min, f.domain_max)));
    }
    if let Some((f, label, input_domain)) = loaded {
        if !(2..=li_color::lutfile::MAX_SIZE).contains(&f.size) {
            return Err(bad(CMD, format!("unsupported LUT size {}", f.size)));
        }
        domain = input_domain;
        name = label;
        size = f.size as u32;
        lut = Some(std::sync::Arc::new(f.data));
    }
    if let Some(i) = p.get("interpolation").and_then(Value::as_str) {
        tetrahedral = i == "tetrahedral";
    }
    if let Some(b) = p.get("tetrahedral").and_then(Value::as_bool) {
        tetrahedral = b;
    }
    if let Some(b) = p.get("dither").and_then(Value::as_bool) {
        dither = b;
    }
    Ok(Adjustment::ColorLookup { name, lut, size, tetrahedral, dither, domain })
}

fn lut_domain(min: [f32; 3], max: [f32; 3]) -> Option<photocraft_doc::LutDomain> {
    (min != [0.0; 3] || max != [1.0; 3]).then_some(photocraft_doc::LutDomain { min, max })
}

fn builtin_ids() -> String {
    li_color::lutfile::BUILTIN.iter().map(|b| b.0).collect::<Vec<_>>().join(", ")
}

fn base_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

#[cfg(not(target_arch = "wasm32"))]
fn read_file(path: &str) -> Option<Vec<u8>> {
    // The bounded reader: a device or an oversized file is refused instead of filling memory.
    crate::file_cmds::read_file(path).ok()
}
#[cfg(target_arch = "wasm32")]
fn read_file(_: &str) -> Option<Vec<u8>> {
    None
}

/// `layer.setAdjustment` for the kinds edited one range / option at a time: params merge into the
/// current values; a call with no parameters resets to defaults.
pub fn update_adjustment(existing: &Adjustment, p: &Value) -> Option<Result<Adjustment>> {
    let empty = p.as_object().is_none_or(|o| o.keys().all(|k| matches!(k.as_str(), "layer" | "coalesce" | "__kind")));
    match existing {
        Adjustment::SelectiveColor { .. } => Some(Ok(selective_from_params(p, (!empty).then_some(existing)))),
        Adjustment::ColorLookup { .. } => Some(lookup_from_params(p, (!empty).then_some(existing))),
        _ => None,
    }
}

// Destructive helpers

/// Runs `f` on the target surface's content as straight RGBA (`w × h` = content bounds), blending
/// the result through the selection.
fn process_surface(surf: &mut Surface, selection: Option<&Surface>, f: &mut dyn FnMut(&mut Vec<[f32; 4]>, Rect)) -> Result<()> {
    let r = surf.content_bounds();
    if r.is_empty() {
        return Ok(());
    }
    let fmt = surf.format();
    let n = fmt.channels();
    // The content bounds span the gaps between distant tiles. Held at once: the native read and
    // the blended output (`n` f32 each), and the edited and original RGBA.
    crate::allocation::check_dense(r, (n as u64).saturating_mul(8).saturating_add(32), "this adjustment")?;
    let raw = surf.read_region(r);
    let mut px: Vec<[f32; 4]> = raw.chunks_exact(n).map(|q| to_rgba(&fmt, q)).collect();
    let orig = px.clone();
    let w = r.width() as usize;
    f(&mut px, r);
    let mut out = Vec::with_capacity(raw.len());
    for (i, (a, o)) in px.iter().zip(&orig).enumerate() {
        let k = selection.map_or(1.0, |sel| sel.sample_channel(r.x0 + (i % w) as i32, r.y0 + (i / w) as i32, 0));
        // `o·(1−k) + a·k` keeps the edit exact at full coverage, even over huge 32-bit values
        // whose difference from it would round the edit away.
        let mixed: [f32; 4] = std::array::from_fn(|c| o[c] * (1.0 - k) + a[c] * k);
        let mut enc = [0.0f32; 8];
        let m = from_rgba_into(&fmt, mixed, &mut enc);
        out.extend_from_slice(&enc[..m]);
    }
    surf.write_region(r, &out);
    Ok(())
}

/// One history step running `f` on the active pixel layer (or targeted channel or layer mask).
fn rgba_edit(s: &mut Session, label: &str, p: &Value, mut f: impl FnMut(&mut Vec<[f32; 4]>, Rect)) -> Result<Value> {
    let id = crate::commands::layer_param(s, &Value::Null).ok();
    if crate::channel_cmds::target_of(p) != crate::channel_cmds::Target::Pixels {
        return s.edit(label, |doc, _| {
            let sel = doc.selection.clone();
            if let Some(surf) = crate::channel_cmds::channel_surface_for_filter(doc, id, p)? {
                process_surface(surf, sel.as_ref(), &mut f)?;
                surf.prune();
            }
            Ok(Value::Null)
        });
    }
    let id = id.ok_or_else(|| EngineError::Other("no active layer".into()))?;
    s.edit(label, |doc, _| {
        let sel = doc.selection.clone();
        let surf = crate::commands::paint_surface(doc, id, &Value::Null)?;
        process_surface(surf, sel.as_ref(), &mut f)?;
        Ok(Value::Null)
    })
}

fn has_pixels(s: &Session) -> std::result::Result<(), String> {
    if crate::channel_cmds::edits_channel(s) {
        return Ok(());
    }
    let d = s.active().ok_or("no document open")?;
    let l = d.active_layer.and_then(|id| d.doc.layer(id)).ok_or("no active layer")?;
    if matches!(l.content, LayerContent::Raster(_)) { Ok(()) } else { Err(format!("active layer is a {} layer, not a pixel layer", l.content.kind_name())) }
}

pub(crate) const HUE_SATURATION_ID: &str = "image.adjustments.hueSaturation";
const HUE_SATURATION_UNAVAILABLE: &str = "The command \"Hue/Saturation\" is not currently available.";
const HUE_SATURATION_EMPTY: &str = "Could not complete the Hue/Saturation command because the active layer is empty.";

/// Hue/Saturation's precondition for the target the Channels panel picks.
pub(crate) fn hue_saturation_enabled(s: &Session) -> std::result::Result<(), String> {
    hue_saturation_enabled_with(s, &crate::channel_cmds::inject_target(s, HUE_SATURATION_ID, Value::Null))
}

/// Hue/Saturation's precondition for a call with `p` (its target filled in): Photoshop greys it on
/// a layer mask, on a hidden pixel layer and in Multichannel documents.
pub(crate) fn hue_saturation_enabled_with(s: &Session, p: &Value) -> std::result::Result<(), String> {
    use crate::channel_cmds::Target;
    let refused = match crate::channel_cmds::target_of(p) {
        Target::Mask => true,
        Target::Pixels => {
            s.active().is_some_and(|d| d.doc.mode == photocraft_color::ColorMode::Multichannel)
                || crate::active_layer_of(s).is_ok_and(|l| !l.visible && matches!(l.content, LayerContent::Raster(_)))
        }
        Target::Alpha(_) | Target::QuickMask => false,
    };
    if refused { Err(HUE_SATURATION_UNAVAILABLE.into()) } else { has_pixels(s) }
}

/// Hue/Saturation on an empty pixel layer is an error, not a history step that changes nothing.
pub(crate) fn refuse_empty_hue_saturation(s: &Session, p: &Value) -> Result<()> {
    if crate::channel_cmds::target_of(p) == crate::channel_cmds::Target::Pixels
        && crate::active_layer_of(s).is_ok_and(|l| crate::layer_multi_cmds::layer_bounds(l).is_none())
    {
        return Err(EngineError::Other(HUE_SATURATION_EMPTY.into()));
    }
    Ok(())
}

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}

// Commands

/// Image › Adjustments run as a smart filter (`image.adjustments.<kind>` recorded on a smart
/// object): the adjustment applied to a copy of `surf`. `None` for kinds or params it can't run.
pub(crate) fn adjust_as_filter(kind: &str, p: &Value, surf: &Surface) -> Result<Option<Surface>> {
    let mut out = surf.clone();
    if kind == "shadowsHighlights" {
        let sh = shadows_highlights_params(p);
        process_surface(&mut out, None, &mut |px, r| tone::shadows_highlights(px, r.width() as usize, r.height() as usize, &sh))?;
    } else {
        let mode = surf.format().mode;
        let Ok(adj) = crate::adjust_params::from_params(kind, p, None, mode) else { return Ok(None) };
        if crate::pixels::adjust_surface(&mut out, &adj, None, mode).is_err() {
            return Ok(None);
        }
    }
    out.prune();
    Ok(Some(out))
}

fn shadows_highlights(s: &mut Session, p: &Value) -> Result<Value> {
    let sh = shadows_highlights_params(p);
    rgba_edit(s, "Shadows/Highlights", p, |px, r| tone::shadows_highlights(px, r.width() as usize, r.height() as usize, &sh))
}

fn shadows_highlights_params(p: &Value) -> ShadowsHighlights {
    let d = ShadowsHighlights::default();
    ShadowsHighlights {
        shadow_amount: num(p, "shadowAmount", d.shadow_amount).clamp(0.0, 100.0),
        shadow_tone: num(p, "shadowTone", d.shadow_tone).clamp(0.0, 100.0),
        shadow_radius: num(p, "shadowRadius", d.shadow_radius).clamp(0.0, 2500.0),
        highlight_amount: num(p, "highlightAmount", d.highlight_amount).clamp(0.0, 100.0),
        highlight_tone: num(p, "highlightTone", d.highlight_tone).clamp(0.0, 100.0),
        highlight_radius: num(p, "highlightRadius", d.highlight_radius).clamp(0.0, 2500.0),
        color: num(p, "color", d.color).clamp(-100.0, 100.0),
        midtone: num(p, "midtone", d.midtone).clamp(-100.0, 100.0),
        black_clip: num(p, "blackClip", d.black_clip).clamp(0.0, 50.0),
        white_clip: num(p, "whiteClip", d.white_clip).clamp(0.0, 50.0),
    }
}

fn replace_color(s: &mut Session, p: &Value) -> Result<Value> {
    let [r, g, b, _] = crate::commands::color_param("adjust.replaceColor", p, "color", s.tools.foreground)?;
    let tones = s.active().and_then(|d| Tones::picked_target(&d.doc, p));
    let fuzz = num(p, "fuzziness", 40.0).clamp(0.0, 200.0);
    let (h, sat, l) = (num(p, "hue", 0.0).clamp(-180.0, 180.0), num(p, "saturation", 0.0).clamp(-100.0, 100.0), num(p, "lightness", 0.0).clamp(-100.0, 100.0));
    rgba_edit(s, "Replace Color", p, |px, _| {
        let mask = photocraft_algo::selection::color_range(&picked_pixels(tones.as_ref(), px), [r, g, b], fuzz);
        tone::shift_masked(px, &mask, h, sat, l);
    })
}

/// Straight RGBA pixels and an optional coverage mask for a document's layer (or its composite).
/// Pixels plus an optional coverage mask.
type Sample = (Vec<[f32; 4]>, Option<Vec<f32>>);

fn stats_pixels(doc: &Document, layer: Option<u64>, use_selection: bool) -> Result<Sample> {
    let area = doc.bounds();
    // Held at once over the whole canvas: straight RGBA and, with the selection, its coverage.
    let mask_bytes = if use_selection && doc.selection.is_some() { 4 } else { 0 };
    crate::allocation::check_dense(area, 16 + mask_bytes, "reading the image's colours")?;
    let px: Vec<[f32; 4]> = match layer {
        Some(id) => {
            let l = doc.layer(photocraft_doc::LayerId(id)).ok_or(EngineError::NoLayer(photocraft_doc::LayerId(id)))?;
            photocraft_compose::render_layer(l, area).px
        }
        None => photocraft_compose::flatten(doc).px,
    };
    let mask = doc.selection.as_ref().filter(|_| use_selection).map(|sel| photocraft_algo::selection::mask_from_surface(Some(sel), area));
    Ok((px, mask))
}

fn match_color(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "image.adjustments.matchColor";
    let o = MatchColor {
        luminance: num(p, "luminance", 100.0).clamp(1.0, 200.0),
        intensity: num(p, "intensity", 100.0).clamp(1.0, 200.0),
        fade: num(p, "fade", 0.0).clamp(0.0, 100.0),
        neutralize: p.get("neutralize").and_then(Value::as_bool).unwrap_or(false),
    };
    let source = match p.get("source").and_then(Value::as_i64) {
        Some(i) if i >= 0 => {
            let d = s.documents().get(i as usize).ok_or_else(|| bad(CMD, format!("no document {i}")))?;
            let layer = p.get("sourceLayer").and_then(Value::as_u64);
            let (mut px, mask) = stats_pixels(&d.doc, layer, p.get("useSelectionInSource").and_then(Value::as_bool).unwrap_or(false))?;
            store_like(&d.doc, s.active().map(|d| &*d.doc), px.as_flattened_mut(), 4, 3);
            Some(tone::lab_stats(&px, mask.as_deref()).ok_or_else(|| bad(CMD, "the source has no opaque pixels"))?)
        }
        _ => None,
    };
    // Source "None" with default options matches the image to its own statistics: a no-op, as in
    // Photoshop (Neutralize / Luminance / Color Intensity still act).
    // Target statistics: the layer itself, restricted to the selection when asked.
    let target_sel = p.get("useSelectionInTarget").and_then(Value::as_bool).unwrap_or(false);
    let sel = s.active().and_then(|d| d.doc.selection.clone());
    rgba_edit(s, "Match Color", p, |px, r| {
        let mask: Option<Vec<f32>> = sel.as_ref().filter(|_| target_sel).map(|sel| photocraft_algo::selection::mask_from_surface(Some(sel), r));
        let Some(target) = tone::lab_stats(px, mask.as_deref()) else {
            return;
        };
        tone::match_color(px, &target, source.as_ref(), &o);
    })
}

fn hdr_toning(s: &mut Session, p: &Value) -> Result<Value> {
    let d = HdrToning::default();
    let curve: Vec<(f32, f32)> = p
        .get("curve")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| Some((v.get(0)?.as_f64()? as f32 / 255.0, v.get(1)?.as_f64()? as f32 / 255.0))).collect())
        .unwrap_or_default();
    let h = HdrToning {
        radius: num(p, "radius", d.radius).clamp(1.0, 500.0),
        strength: num(p, "strength", d.strength).clamp(0.1, 4.0),
        gamma: num(p, "gamma", d.gamma).clamp(0.1, 2.0),
        exposure: num(p, "exposure", d.exposure).clamp(-5.0, 5.0),
        detail: num(p, "detail", d.detail).clamp(-100.0, 300.0),
        shadow: num(p, "shadow", d.shadow).clamp(-100.0, 100.0),
        highlight: num(p, "highlight", d.highlight).clamp(-100.0, 100.0),
        vibrance: num(p, "vibrance", d.vibrance).clamp(-100.0, 100.0),
        saturation: num(p, "saturation", d.saturation).clamp(-100.0, 100.0),
        curve,
    };
    // Like Photoshop, HDR Toning flattens the image first (one history step).
    s.edit("HDR Toning", |doc, active| {
        let buf = photocraft_compose::flatten(doc).over_background([1.0, 1.0, 1.0]);
        let (w, hgt) = (buf.rect.width() as usize, buf.rect.height() as usize);
        let mut px = buf.px;
        tone::hdr_toning(&mut px, w, hgt, &h);
        let fmt = doc.pixel_format();
        let data: Vec<f32> = px.iter().flat_map(|q| photocraft_raster::from_rgba(&fmt, *q)).collect();
        let mut bg = Layer::raster("Background", fmt);
        bg.locks.transparency = true;
        crate::pixels_mut(&mut bg)?.write_region(doc.bounds(), &data);
        *active = Some(bg.id);
        doc.layers = vec![bg];
        doc.selection = None;
        Ok(())
    })?;
    Ok(Value::Null)
}

/// The Color Lookup built-ins (id, label) for UIs and agents.
fn list_looks(_: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!(li_color::lutfile::BUILTIN.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>()))
}

macro_rules! spec {
    ($id:literal, $label:literal, [$($m:literal),*], $params:literal, $en:expr, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: None, params: $params, enabled: $en, run: $run, journal: true }
    };
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!(
            "image.adjustments.shadowsHighlights",
            "Shadows/Highlights…",
            ["Image", "Adjustments"],
            r##"{"shadowAmount":0..100=35,"shadowTone":0..100=50,"shadowRadius":0..2500=30,"highlightAmount":0..100=0,"highlightTone":0..100=50,"highlightRadius":0..2500=30,"color":-100..100=20,"midtone":-100..100=0,"blackClip":0..50=0.01,"whiteClip":0..50=0.01}"##,
            has_pixels,
            shadows_highlights
        ),
        spec!(
            "image.adjustments.replaceColor",
            "Replace Color…",
            ["Image", "Adjustments"],
            r##"{"color":json,"fuzziness":0..200=40,"hue":-180..180=0,"saturation":-100..100=0,"lightness":-100..100=0} (color: "#rrggbb", default the foreground colour)"##,
            has_pixels,
            replace_color
        ),
        spec!(
            "image.adjustments.matchColor",
            "Match Color…",
            ["Image", "Adjustments"],
            r##"{"source":doc,"sourceLayer":json,"luminance":1..200=100,"intensity":1..200=100,"fade":0..100=0,"neutralize":bool=false,"useSelectionInSource":bool=false,"useSelectionInTarget":bool=false} (source: document index; sourceLayer: layer id, default the merged image)"##,
            has_pixels,
            match_color
        ),
        spec!(
            "image.adjustments.hdrToning",
            "HDR Toning…",
            ["Image", "Adjustments"],
            r##"{"radius":1..500=30,"strength":0.1..4=0.5,"gamma":0.1..2=1,"exposure":-5..5=0,"detail":-100..300=30,"shadow":-100..100=0,"highlight":-100..100=0,"vibrance":-100..100=0,"saturation":-100..100=20,"curve":[[in,out],…] 0..255} (flattens the image; `shadow` is accepted and has no effect yet)"##,
            has_doc,
            hdr_toning
        ),
        CommandSpec {
            id: "image.adjustments.blackWhite.auto",
            label: "Black & White Auto",
            menu: &[],
            shortcut: None,
            params: r##"{"layer":id?} → {"reds","yellows","greens","cyans","blues","magentas"} (%: the Auto mix for the image a Black & White adjustment layer sees, or for a pixel layer's own pixels; nothing changes)"##,
            enabled: has_doc,
            run: black_white_auto,
            journal: false,
        },
        CommandSpec {
            id: "image.adjustments.colorLookup.list",
            label: "List Color Lookup Looks",
            menu: &[],
            shortcut: None,
            params: "{}",
            enabled: |_| Ok(()),
            run: list_looks,
            journal: false,
        },
    ]
}

/// At most this many pixels are sampled for [`auto_black_white`].
const AUTO_BW_SAMPLES: usize = 1 << 16;
/// Grey levels [`auto_black_white`] tells apart.
const AUTO_BW_BINS: usize = 32;

/// Black & White's Auto: the colour weights (%, in [`crate::adjust_params::HUE_RANGES`] order)
/// that spread the image's greys over the most grey levels. Our own search, not Photoshop's: from
/// the default mix, each weight in turn steps through 0..=150 % to the value that most raises the
/// entropy of the greys' histogram ([`AUTO_BW_BINS`] levels), less a pull back towards the
/// default, until a pass changes nothing. So colours the default mix turns into the same grey are
/// told apart, with the mildest change that does it; colours the image lacks keep their default
/// weight.
pub fn auto_black_white(px: &[[f32; 3]]) -> [f32; 6] {
    let defaults = crate::adjust_params::BW_DEFAULTS;
    let score = |w: &[f32; 6]| -> f32 {
        if px.is_empty() {
            return 0.0;
        }
        let mut bins = [0u32; AUTO_BW_BINS];
        for c in px {
            let g = photocraft_compose::adjust::black_white_gray(*c, w).clamp(0.0, 1.0);
            if let Some(b) = bins.get_mut(((g * AUTO_BW_BINS as f32) as usize).min(AUTO_BW_BINS - 1)) {
                *b += 1;
            }
        }
        let n = px.len() as f32;
        let entropy: f32 = bins.iter().filter(|&&k| k > 0).map(|&k| k as f32 / n).map(|q| -q * q.log2()).sum();
        let pull: f32 = w.iter().zip(defaults).map(|(v, d)| (v - d).abs()).sum::<f32>() / 100.0;
        entropy - 0.05 * pull
    };
    let mut w = defaults;
    let mut best = score(&w);
    for _ in 0..4 {
        let mut changed = false;
        for k in 0..6 {
            for step in 0..=15 {
                let mut t = w;
                t[k] = step as f32 * 10.0;
                let s = score(&t);
                if s > best + 1e-6 {
                    (best, w, changed) = (s, t, true);
                }
            }
        }
        if !changed {
            break;
        }
    }
    w
}

/// Hides `id` and everything composited above it. Returns whether `id` is in `layers`.
fn hide_from(layers: &mut [Layer], id: photocraft_doc::LayerId) -> bool {
    let mut found = false;
    for l in layers.iter_mut() {
        if found || l.id == id {
            found = true;
            l.visible = false;
        } else if l.children_mut().is_some_and(|c| hide_from(c, id)) {
            found = true;
        }
    }
    found
}

/// `image.adjustments.blackWhite.auto`: [`auto_black_white`] for `layer` (default the active one):
/// the composite of what lies below a Black & White adjustment layer (what it adjusts), or a pixel
/// layer's own pixels (what Image › Adjustments › Black & White changes).
fn black_white_auto(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "image.adjustments.blackWhite.auto";
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let id = match p.get("layer") {
        None | Some(Value::Null) => st.active_layer.ok_or_else(|| EngineError::Other("no active layer".into()))?,
        Some(v) => photocraft_doc::LayerId(v.as_u64().ok_or_else(|| bad(cmd, "`layer` must be a layer id"))?),
    };
    let layer = st.doc.layer(id).ok_or(EngineError::NoLayer(id))?;
    let area = st.doc.bounds();
    let rgba: Vec<[f32; 4]> = match &layer.content {
        LayerContent::Adjustment(_) => {
            let mut below = (*st.doc).clone();
            hide_from(&mut below.layers, id);
            photocraft_compose::render(&below, area).px
        }
        _ => {
            let surf = layer.surface().ok_or_else(|| EngineError::Other(format!("layer \"{}\" has no pixels", layer.name)))?;
            let fmt = surf.format();
            surf.read_region(area).chunks_exact(fmt.channels()).map(|c| to_rgba(&fmt, c)).collect()
        }
    };
    let covered = || rgba.iter().filter(|c| c[3] > 0.0);
    let stride = covered().count().div_ceil(AUTO_BW_SAMPLES).max(1);
    let px: Vec<[f32; 3]> = covered().step_by(stride).map(|c| [c[0], c[1], c[2]]).collect();
    let w = auto_black_white(&px);
    Ok(Value::Object(crate::adjust_params::HUE_RANGES.iter().zip(w).map(|(k, v)| ((*k).to_string(), json!(v))).collect()))
}

#[cfg(test)]
mod tests;
