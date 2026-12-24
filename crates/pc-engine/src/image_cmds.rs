//! Image menu: Image Size, Canvas Size, Crop, Trim, Mode (colour model and
//! bit depth) conversions, Duplicate.

use li_raster::resample::Resample;
use photocraft_algo::resample::{crop_surface, resize_surface_in_canvas, translate_surface};
use photocraft_color::{ColorMode, SampleType};
use photocraft_doc::{Document, Effect, Effects, FxPaint, Layer, LayerContent, Size};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}

/// Applies `f` to every pixel surface of a layer tree: content (raster or
/// cached text/shape/smart pixels), fill caches, and (if `masks`) masks.
pub(crate) fn for_each_surface(layers: &mut [Layer], masks: bool, f: &mut dyn FnMut(&mut Surface, bool)) {
    for l in layers {
        if masks && let Some(m) = &mut l.mask {
            f(&mut m.surface, true);
        }
        if let Some(fc) = &mut l.fill_cache {
            f(&mut fc.surface, false);
        }
        match &mut l.content {
            LayerContent::Raster(s) => f(s, false),
            LayerContent::Text(t) => {
                if let Some(c) = &mut t.cache {
                    f(c, false)
                }
            }
            LayerContent::Shape(sh) => {
                if let Some(c) = &mut sh.cache {
                    f(c, false)
                }
            }
            LayerContent::Smart(sm) => {
                if let Some(c) = &mut sm.cache {
                    f(c, false)
                }
                if masks && let Some(mask) = &mut sm.filter_mask {
                    f(&mut mask.surface, true);
                }
            }
            LayerContent::Symbol(s) => {
                if let Some(cache) = &mut s.cache {
                    f(cache, false);
                }
            }
            LayerContent::Group(g) => for_each_surface(&mut g.children, masks, f),
            _ => {}
        }
    }
}

/// Converts every pixel surface of a layer tree (masks included) to `depth`.
pub(crate) fn convert_layers_depth(layers: &mut [Layer], depth: SampleType) {
    for_each_surface(layers, true, &mut |surf, _| {
        let f = surf.format().with_sample(depth);
        *surf = surf.convert(f);
    });
}

/// [`convert_layers_depth`] for the layers and symbols of `doc`, which becomes a document of `depth`.
pub(crate) fn convert_trees_depth(doc: &mut Document, depth: SampleType) {
    if doc.depth != depth {
        convert_layers_depth(&mut doc.layers, depth);
        doc.symbols.iter_mut().for_each(|def| convert_layers_depth(&mut def.layers, depth));
        doc.depth = depth;
    }
}

pub(crate) fn for_each_layer(layers: &mut [Layer], f: &mut dyn FnMut(&mut Layer)) {
    for l in layers {
        f(l);
        if let Some(ch) = l.children_mut() {
            for_each_layer(ch, f);
        }
    }
}

/// Forgets the PSD layer-record rects of a layer tree: a change that moves or rescales the pixels
/// other than by a plain shift leaves them in a coordinate system the document no longer uses.
pub(crate) fn clear_psd_rects(layers: &mut [Layer]) {
    for_each_layer(layers, &mut |l| l.psd_rect = None);
}

pub(crate) fn scale_effects(fx: &mut Effects, k: f32) {
    for e in &mut fx.items {
        match e {
            Effect::DropShadow(s) | Effect::InnerShadow(s) => {
                s.distance *= k;
                s.size *= k;
            }
            Effect::OuterGlow(g) | Effect::InnerGlow(g) => g.size *= k,
            Effect::Stroke(s) => s.size *= k,
            Effect::Satin(s) => {
                s.distance *= k;
                s.size *= k;
            }
            Effect::BevelEmboss(b) => {
                b.size *= k;
                b.soften *= k;
            }
            Effect::PatternOverlay { scale, .. } => *scale *= k,
            Effect::GradientOverlay { .. } | Effect::ColorOverlay { .. } => {}
        }
        if let Effect::Stroke(s) = e
            && let FxPaint::Pattern { scale, .. } = &mut s.paint
        {
            *scale *= k;
        }
    }
    // Effects changed: the preserved PSD block no longer applies.
    if k != 1.0 {
        fx.psd_raw = None;
    }
}

fn parse_resample(s: &str) -> Option<Resample> {
    Some(match s {
        "none" => return None,
        "nearest" | "nearestNeighbor" => Resample::Nearest,
        "bilinear" => Resample::Bilinear,
        "lanczos" => Resample::Lanczos,
        "preserveDetails" => Resample::PreserveDetails,
        // local-image: real Smoother/Sharper kernels (they used to fall through to plain bicubic).
        "bicubicSmoother" => Resample::BicubicSmoother,
        "bicubicSharper" => Resample::BicubicSharper,
        _ => Resample::Bicubic,
    })
}

/// "bicubicAutomatic": Smoother when enlarging, Sharper when reducing (Photoshop's rule).
fn auto_resample(r: Option<&str>, enlarging: bool) -> Option<Resample> {
    match r {
        Some("bicubicAutomatic") | Some("automatic") => Some(if enlarging { Resample::BicubicSmoother } else { Resample::BicubicSharper }),
        r => parse_resample(r.unwrap_or("bicubic")),
    }
}

/// The largest raster Image Size resamples to: the decoders' default allocation budget.
pub(crate) const MAX_RESAMPLE_BYTES: u64 = if cfg!(target_pointer_width = "64") { 8 << 30 } else { 2 << 30 };

/// Image → Image Size.
fn image_size(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let (ow, oh) = (d.doc.size.width, d.doc.size.height);
    let pw = p.get("width").and_then(Value::as_f64);
    let ph = p.get("height").and_then(Value::as_f64);
    // Missing dimension keeps the aspect ratio.
    let (nw, nh) = match (pw, ph) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, w * oh as f64 / ow.max(1) as f64),
        (None, Some(h)) => (h * ow as f64 / oh.max(1) as f64, h),
        (None, None) => (ow as f64, oh as f64),
    };
    let (nw, nh) = (nw.round().clamp(1.0, 300_000.0) as u32, nh.round().clamp(1.0, 300_000.0) as u32);
    let resample = auto_resample(p.get("resample").and_then(Value::as_str), u64::from(nw) * u64::from(nh) > u64::from(ow) * u64::from(oh));
    let pixel_bytes = d.doc.pixel_format().bytes_per_pixel().max(1) as u64;
    let bytes = u64::from(nw).saturating_mul(u64::from(nh)).saturating_mul(pixel_bytes);
    if resample.is_some() && (nw, nh) != (ow, oh) && bytes > MAX_RESAMPLE_BYTES {
        return Err(bad(
            "image.imageSize",
            format!(
                "{nw} x {nh} px exceeds the {} megapixels resampling limit at this bit depth. Choose a smaller size, or turn Resample off to change only the resolution",
                MAX_RESAMPLE_BYTES / pixel_bytes / 1_000_000
            ),
        ));
    }
    let dpi = p.get("resolution").and_then(Value::as_f64).map(|v| v as f32);
    s.edit("Image Size", |doc, _| {
        if let Some(r) = dpi {
            doc.resolution_dpi = r.clamp(1.0, 10_000.0);
        }
        let Some(filter) = resample else { return Ok(()) };
        let (sx, sy) = (nw as f64 / ow.max(1) as f64, nh as f64 / oh.max(1) as f64);
        if (sx - 1.0).abs() < 1e-12 && (sy - 1.0).abs() < 1e-12 {
            return Ok(());
        }
        check_hidden_resample_budget("image.imageSize", doc, sx, sy)?;
        // Content that reaches the canvas edge keeps it: a Background stays opaque to the border.
        let canvas = Rect::new(0, 0, ow as i32, oh as i32);
        for_each_surface(&mut doc.layers, true, &mut |surf, is_mask| {
            *surf = resize_surface_in_canvas(surf, sx, sy, if is_mask { Resample::Bilinear } else { filter }, canvas);
        });
        let k = ((sx + sy) / 2.0) as f32;
        for_each_layer(&mut doc.layers, &mut |l| {
            l.psd_rect = None;
            scale_effects(&mut l.effects, k);
            // Image Size scales document pixels, independently of the vector edit preference.
            if let LayerContent::Shape(sh) = &mut l.content
                && let Some(stroke) = &mut sh.stroke
            {
                stroke.width *= k;
            }
            if let Some(appearance) = &mut l.vector.appearance {
                for item in &mut appearance.items {
                    if let photocraft_doc::vector_design::appearance::AppearanceItem::Stroke(stroke) = item {
                        stroke.base.width *= k;
                        if let Some(profile) = &mut stroke.profile {
                            for point in &mut profile.points {
                                point.left *= f64::from(k);
                                point.right *= f64::from(k);
                            }
                        }
                    }
                }
            }
            if let Some(photocraft_doc::vector_design::live::LiveGroup::LivePaint(spec)) = &mut l.vector.live {
                for edge in &mut spec.edges {
                    if let Some(stroke) = &mut edge.stroke {
                        stroke.width *= k;
                    }
                }
            }
        });
        for ch in doc.channels.iter_mut().chain(doc.quick_mask.as_mut()) {
            ch.surface = resize_surface_in_canvas(&ch.surface, sx, sy, Resample::Bilinear, canvas);
        }
        if let Some(sel) = &doc.selection {
            doc.selection = Some(resize_surface_in_canvas(sel, sx, sy, Resample::Bilinear, canvas));
        }
        // Vector geometry, guides and marks scale with the pixels; vectors re-render sharp.
        crate::canvas_geom::transform_geometry(doc, &photocraft_geom::Affine { m: [sx, 0.0, 0.0, sy, 0.0, 0.0] })?;
        doc.size = Size::new(nw, nh);
        crate::canvas_geom::refresh(doc, crate::canvas_geom::Refresh::All)?;
        Ok(())
    })?;
    Ok(json!({ "width": nw, "height": nh }))
}

/// The new canvas is budgeted before Image Size starts, but every surface's pixels outside the
/// canvas (a crop that didn't delete them, a layer moved off the canvas) are scaled too: refuse
/// when the largest surface would grow past the budget, at its own bytes per pixel.
fn check_hidden_resample_budget(cmd: &str, doc: &mut Document, sx: f64, sy: f64) -> Result<()> {
    let canvas = doc.bounds();
    let bytes = |(w, h, bpp): (u32, u32, u64)| u64::from(w).saturating_mul(u64::from(h)).saturating_mul(bpp);
    let mut largest = (0u32, 0u32, 1u64);
    let mut visit = |surf: &Surface| {
        let r = surf.content_bounds();
        // What lies within the canvas scales to within the new canvas, already budgeted.
        if r.is_empty() || canvas.union(&r) == canvas {
            return;
        }
        // The output's extent, as `resize_surface_in_canvas` lays it out.
        let side = |a: i32, b: i32, k: f64| ((f64::from(b) * k).ceil() - (f64::from(a) * k).floor()).clamp(0.0, f64::from(u32::MAX)) as u32;
        let next = (side(r.x0, r.x1, sx), side(r.y0, r.y1, sy), surf.format().bytes_per_pixel().max(1) as u64);
        if bytes(next) > bytes(largest) {
            largest = next;
        }
    };
    for_each_surface(&mut doc.layers, true, &mut |surf, _| visit(surf));
    for ch in doc.channels.iter().chain(doc.quick_mask.as_ref()) {
        visit(&ch.surface);
    }
    if let Some(sel) = &doc.selection {
        visit(sel);
    }
    if bytes(largest) <= MAX_RESAMPLE_BYTES {
        return Ok(());
    }
    let (w, h, bpp) = largest;
    Err(bad(
        cmd,
        format!(
            "{w} x {h} px is {} megapixels; resampling at this bit depth is limited to {} megapixels. The pixels outside the canvas are resampled too: choose a smaller size, or delete them first (Crop with Delete Cropped Pixels)",
            u64::from(w) * u64::from(h) / 1_000_000,
            MAX_RESAMPLE_BYTES / bpp / 1_000_000
        ),
    ))
}

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

/// Moves every surface, channel, selection and guide by `(dx, dy)`.
///
/// Fails, before moving anything, when some pixels would land outside the i32 coordinate
/// range: the surface copy saturates its target rectangle there, which no longer matches
/// the pixel data and panics (upstream 0c2c268c, #959).
pub(crate) fn translate_doc(doc: &mut Document, cmd: &str, dx: i32, dy: i32) -> Result<()> {
    if dx == 0 && dy == 0 {
        return Ok(());
    }
    let fits = |r: Rect| {
        r.is_empty() || (r.x0.checked_add(dx).is_some() && r.x1.checked_add(dx).is_some() && r.y0.checked_add(dy).is_some() && r.y1.checked_add(dy).is_some())
    };
    let mut ok = true;
    for_each_surface(&mut doc.layers, true, &mut |surf, _| ok = ok && fits(surf.content_bounds()));
    for_each_layer(&mut doc.layers, &mut |l| {
        if let Some(video) = &l.video {
            ok = ok && video.frames.iter().all(|frame| fits(frame.content_bounds()));
        }
    });
    ok = ok
        && doc.channels.iter().chain(doc.quick_mask.as_ref()).all(|ch| fits(ch.surface.content_bounds()))
        && doc.selection.as_ref().is_none_or(|sel| fits(sel.content_bounds()));
    if !ok {
        return Err(bad(cmd, format!("moving the document by ({dx}, {dy}) would push its pixels outside the 32-bit coordinate range")));
    }
    for_each_surface(&mut doc.layers, true, &mut |surf, _| *surf = translate_surface(surf, dx, dy));
    for_each_layer(&mut doc.layers, &mut |l| {
        // The stored PSD rect moves with the pixels it was read around.
        l.psd_rect = l.psd_rect.map(|r| r.translate(dx, dy));
        if let Some(video) = &mut l.video {
            for frame in &mut video.frames {
                *frame = translate_surface(frame, dx, dy);
            }
        }
    });
    for ch in doc.channels.iter_mut().chain(doc.quick_mask.as_mut()) {
        ch.surface = translate_surface(&ch.surface, dx, dy);
    }
    if let Some(sel) = &doc.selection {
        doc.selection = Some(translate_surface(sel, dx, dy));
    }
    // Type, shapes, smart objects, vector masks, paths, guides, slices, notes… (caches above
    // are already translated exactly, so nothing needs re-rendering for the move itself).
    crate::canvas_geom::transform_geometry(doc, &photocraft_geom::Affine::translate(f64::from(dx), f64::from(dy)))
}

/// Crops the document to `r` (in current document coordinates).
/// Crops `doc` to `r`, deleting the pixels outside (Perspective Crop's last step).
pub(crate) fn crop_to(doc: &mut Document, r: Rect) -> Result<()> {
    crop_doc(doc, "image.perspectiveCrop", r, true)
}

/// Crops editable pixel data, preserving type and smart-object caches for later movement.
fn delete_cropped_pixels(layers: &mut [Layer], r: Rect) {
    for_each_layer(layers, &mut |l| {
        if let Some(cache) = &mut l.fill_cache {
            cache.surface = crop_surface(&cache.surface, r);
        }
        if let Some(video) = &mut l.video {
            for frame in &mut video.frames {
                *frame = crop_surface(frame, r);
            }
        }
        if let LayerContent::Raster(surface) = &mut l.content {
            *surface = crop_surface(surface, r);
        }
    });
}

fn crop_doc(doc: &mut Document, cmd: &str, r: Rect, delete_pixels: bool) -> Result<()> {
    // The origin moves to (0, 0); `-i32::MIN` has no i32 value (upstream 0c2c268c, #959).
    let (Some(dx), Some(dy)) = (r.x0.checked_neg(), r.y0.checked_neg()) else {
        return Err(bad(cmd, format!("the crop origin ({}, {}) can't be moved to (0, 0) within the 32-bit coordinate range", r.x0, r.y0)));
    };
    if delete_pixels {
        delete_cropped_pixels(&mut doc.layers, r);
    }
    translate_doc(doc, cmd, dx, dy)?;
    doc.size = Size::new(r.width(), r.height());
    crate::canvas_geom::refresh(doc, crate::canvas_geom::Refresh::Shapes)
}

fn anchor_factors(a: &str) -> (f64, f64) {
    let x = if a.contains("Left") || a == "left" {
        0.0
    } else if a.contains("Right") || a == "right" {
        1.0
    } else {
        0.5
    };
    let y = if a.starts_with("top") {
        0.0
    } else if a.starts_with("bottom") {
        1.0
    } else {
        0.5
    };
    (x, y)
}

/// Fills the Background's `canvas` with `px`, keeping the pixels it holds inside the `old` canvas.
/// `canvas` starts at the origin.
pub(crate) fn fill_background_extension(surf: &mut Surface, canvas: Rect, old: Rect, px: &[f32]) {
    // Filled around the pixels that stay, which can be too many to read back whole. With none to
    // keep (`Rect::EMPTY`, at the origin) the area below them is all of the canvas.
    let keep = surf.content_bounds().intersect(&old).intersect(&canvas);
    for added in [
        Rect::new(canvas.x0, canvas.y0, canvas.x1, keep.y0),
        Rect::new(canvas.x0, keep.y1, canvas.x1, canvas.y1),
        Rect::new(canvas.x0, keep.y0, keep.x0, keep.y1),
        Rect::new(keep.x1, keep.y0, canvas.x1, keep.y1),
    ] {
        surf.fill_rect(added, px);
    }
}

/// The Canvas Size extension colour: a keyword or a colour (see [`crate::commands::color_param`]).
fn extension_color(s: &Session, p: &Value) -> Result<[f32; 4]> {
    Ok(match p.get("extensionColor").map_or(Some("background"), Value::as_str) {
        Some("background") => s.tools.background,
        Some("foreground") => s.tools.foreground,
        Some("white") => [1.0; 4],
        Some("black") => [0.0, 0.0, 0.0, 1.0],
        Some("transparent") => [0.0; 4],
        _ => crate::commands::color_param("image.canvasSize", p, "extensionColor", s.tools.background)?,
    })
}

/// Image → Canvas Size.
fn canvas_size(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let (ow, oh) = (d.doc.size.width as f64, d.doc.size.height as f64);
    let relative = p.get("relative").and_then(Value::as_bool).unwrap_or(false);
    let w = p.get("width").and_then(Value::as_f64).unwrap_or(if relative { 0.0 } else { ow });
    let h = p.get("height").and_then(Value::as_f64).unwrap_or(if relative { 0.0 } else { oh });
    let (nw, nh) = if relative { (ow + w, oh + h) } else { (w, h) };
    let (nw, nh) = (nw.round().clamp(1.0, 300_000.0) as u32, nh.round().clamp(1.0, 300_000.0) as u32);
    let (ax, ay) = anchor_factors(p.get("anchor").and_then(Value::as_str).unwrap_or("center"));
    // An odd change on a centred axis drops the half pixel toward zero, as Photoshop does.
    let dx = ((nw as f64 - ow) * ax).trunc() as i32;
    let dy = ((nh as f64 - oh) * ay).trunc() as i32;
    let ext = crate::linear_light::stored_color(&s.active().ok_or(EngineError::NoDocument)?.doc, extension_color(s, p)?);
    s.edit("Canvas Size", |doc, _| {
        translate_doc(doc, "image.canvasSize", dx, dy)?;
        // As in Photoshop, a Canvas Size that changes the size drops the selection.
        if (nw, nh) != (ow as u32, oh as u32) {
            doc.selection = None;
        }
        doc.size = Size::new(nw, nh);
        crate::canvas_geom::refresh(doc, crate::canvas_geom::Refresh::Shapes)?;
        let canvas = doc.bounds();
        let old = Rect::from_xywh(dx, dy, ow as u32, oh as u32);
        // A shrink cuts the Background to the new canvas, so a later grow fills the whole new area
        // with the extension colour. Normal layers keep their pixels past the canvas.
        if (nw < ow as u32 || nh < oh as u32)
            && doc.mode != ColorMode::Indexed
            && !doc.has_artboards()
            && let Some(bg) = doc.layers.first_mut()
            && crate::extra_cmds::is_background(bg)
            && let LayerContent::Raster(surf) = &mut bg.content
        {
            *surf = crop_surface(surf, canvas);
        }
        // The locked Background layer is extended with the extension colour.
        if ext[3] > 0.0
            && let Some(bg) = doc.layers.first_mut()
            && bg.name == "Background"
            && bg.locks.transparency
            && let LayerContent::Raster(surf) = &mut bg.content
        {
            let px = photocraft_raster::from_rgba(&surf.format(), ext);
            fill_background_extension(surf, canvas, old, &px);
        }
        Ok(())
    })?;
    Ok(json!({ "width": nw, "height": nh, "offset": [dx, dy] }))
}

/// Image → Crop (to the selection bounds).
/// The largest side an explicit crop may give the canvas (the `file.new` and Canvas Size limit).
const MAX_CROP_SIDE: i32 = 300_000;

fn crop(s: &mut Session, p: &Value) -> Result<Value> {
    crop_with(s, p, false)
}

/// Image › Reveal All's crop: as `image.crop` with Delete Cropped Pixels off, but the Background
/// stays a Background.
pub(crate) fn crop_keeping_background(s: &mut Session, p: &Value) -> Result<Value> {
    crop_with(s, p, true)
}

/// A crop with Delete Cropped Pixels off turns the Background into a normal layer ("Layer 0"), as
/// in Photoshop: it keeps the pixels past the canvas, and an extension is transparent.
fn unlock_background_for_crop(doc: &mut Document) {
    if let Some(bg) = doc.layers.first_mut() {
        crate::eraser_cmds::unlock_background(bg);
    }
}

fn crop_with(s: &mut Session, p: &Value, keep_background: bool) -> Result<Value> {
    let delete = p.get("deleteCroppedPixels").and_then(Value::as_bool).unwrap_or(true);
    let unlock = !delete && !keep_background;
    // Values beyond i32 would wrap through the narrowing casts into a rectangle unrelated to
    // the numbers passed; reject them (see `commands::int_i32`).
    let explicit = match (
        crate::commands::int_i32("image.crop", p, "x")?,
        crate::commands::int_i32("image.crop", p, "y")?,
        crate::commands::int_i32("image.crop", p, "width")?,
        crate::commands::int_i32("image.crop", p, "height")?,
    ) {
        (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => {
            // Upstream fd74419a (#960): the new canvas size: refuse what File › New, Image Size and
            // Canvas Size won't make, before anything changes. Unbounded, a following full-canvas
            // flatten (Trim, Duplicate Merged) aborted on allocation.
            if w > MAX_CROP_SIDE || h > MAX_CROP_SIDE {
                return Err(bad("image.crop", format!("{w} x {h} exceeds the {MAX_CROP_SIDE} px limit per side")));
            }
            // A far edge past i32::MAX used to saturate, silently cropping less than asked (#959).
            let end = |o: i32, len: i32, ko: &str, kl: &str| {
                o.checked_add(len)
                    .ok_or_else(|| bad("image.crop", format!("`{ko}` + `{kl}` = {} is outside the 32-bit coordinate range", i64::from(o) + i64::from(len))))
            };
            Some(Rect::new(x, y, end(x, w, "x", "width")?, end(y, h, "y", "height")?))
        }
        _ => None,
    };
    // An explicit rectangle (the Crop tool) may extend past the canvas; a selection crop is clamped.
    let r = explicit
        .or_else(|| s.active().and_then(|d| d.doc.selection.as_ref().map(|sel| sel.content_bounds().intersect(&d.doc.bounds()))))
        .unwrap_or(Rect::EMPTY);
    if r.is_empty() {
        return Err(EngineError::Other("nothing to crop: pass x/y/width/height or make a selection".into()));
    }
    // local-image: Straighten. `angle` (degrees, clockwise) tilts the frame on the image; the
    // image is rotated the other way about the frame so the frame comes out upright.
    let angle = p.get("angle").and_then(Value::as_f64).unwrap_or(0.0);
    if !angle.is_finite() || angle.abs() > 45.0 {
        return Err(EngineError::BadParams { cmd: "image.crop".into(), msg: "angle must be within ±45°".into() });
    }
    if angle.abs() > 1e-3 {
        let bg = s.tools.background;
        let interp =
            photocraft_algo::transform::Interp::parse(p.get("interpolation").and_then(Value::as_str).unwrap_or("bicubic")).map_err(|e| bad("image.crop", e))?;
        let mut out = r;
        s.edit("Crop", |doc, _| {
            // Unlocked first, the Background turns like the other layers: transparent corners.
            if unlock {
                unlock_background_for_crop(doc);
            }
            let (_, a) = crate::mode_cmds::rotate_doc(doc, -angle, interp, bg)?;
            let (cx, cy) = ((f64::from(r.x0) + f64::from(r.x1)) / 2.0, (f64::from(r.y0) + f64::from(r.y1)) / 2.0);
            let (nx, ny) = (a.m[0] * cx + a.m[2] * cy + a.m[4], a.m[1] * cx + a.m[3] * cy + a.m[5]);
            let (w, h) = (r.width(), r.height());
            let x0 = (nx - f64::from(w) / 2.0).round() as i32;
            let y0 = (ny - f64::from(h) / 2.0).round() as i32;
            out = Rect::new(x0, y0, x0.saturating_add(w as i32), y0.saturating_add(h as i32));
            crop_doc(doc, "image.crop", out, delete)?;
            doc.selection = None;
            Ok(())
        })?;
        return Ok(json!({ "x": out.x0, "y": out.y0, "width": out.width(), "height": out.height(), "angle": angle }));
    }
    s.edit("Crop", |doc, _| {
        if unlock {
            unlock_background_for_crop(doc);
        }
        crop_doc(doc, "image.crop", r, delete)?;
        doc.selection = None;
        Ok(())
    })?;
    Ok(json!({ "x": r.x0, "y": r.y0, "width": r.width(), "height": r.height() }))
}

/// Refuses a canvas past the compositor's render limit (which flattens to nothing).
fn check_render_limit(doc: &Document, op: &str) -> Result<()> {
    let bounds = doc.bounds();
    if u64::from(bounds.width()) * u64::from(bounds.height()) > photocraft_compose::MAX_RENDER_PIXELS {
        return Err(EngineError::Other(format!("the document is too large to {op}")));
    }
    Ok(())
}

/// Image → Trim.
fn trim(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let canvas = d.doc.bounds();
    check_render_limit(&d.doc, "trim")?;
    let buf = photocraft_compose::flatten(&d.doc);
    let px = crate::linear_light::picked_pixels(crate::linear_light::Tones::picked(&d.doc).as_ref(), &buf.px);
    let based = p.get("basedOn").and_then(Value::as_str).unwrap_or("transparent");
    let w = canvas.width() as usize;
    let reference = match based {
        "topLeft" => Some(px[0]),
        "bottomRight" => px.last().copied(),
        _ => None,
    };
    // Transparency is judged on the image as stored at its depth: alpha under half a step rounds to 0.
    let half_step = match d.doc.depth {
        SampleType::U8 => Some(0.5 / 255.0),
        SampleType::U16 => Some(0.5 / 65535.0),
        SampleType::F32 => None,
    };
    let differs = |q: [f32; 4]| match reference {
        None => half_step.map_or(q[3] > 0.0, |h| q[3] >= h),
        Some(r) => (0..4).any(|c| (q[c] * q[3] - r[c] * r[3]).abs() > 0.5 / 255.0 || (c == 3 && (q[3] - r[3]).abs() > 0.5 / 255.0)),
    };
    let mut b = Rect::EMPTY;
    for (i, q) in px.iter().enumerate() {
        if differs(*q) {
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            b = if b.is_empty() { Rect::new(x, y, x + 1, y + 1) } else { b.union(&Rect::new(x, y, x + 1, y + 1)) };
        }
    }
    if b.is_empty() {
        return Err(EngineError::Other("nothing to trim to".into()));
    }
    let side = |k: &str| p.get(k).and_then(Value::as_bool).unwrap_or(true);
    let r = Rect::new(
        if side("left") { b.x0 } else { canvas.x0 },
        if side("top") { b.y0 } else { canvas.y0 },
        if side("right") { b.x1 } else { canvas.x1 },
        if side("bottom") { b.y1 } else { canvas.y1 },
    );
    s.edit("Trim", |doc, _| {
        crop_doc(doc, "image.trim", r, true)?;
        Ok(())
    })?;
    Ok(json!({ "x": r.x0, "y": r.y0, "width": r.width(), "height": r.height() }))
}

/// Image → Mode → colour model, through the CMS (see [`crate::color_cmds::convert_mode`]).
fn convert_mode(s: &mut Session, mode: ColorMode, p: &Value) -> Result<Value> {
    crate::color_cmds::convert_mode(s, mode, p)
}

/// Image → Mode → 8/16/32 Bits/Channel.
fn convert_depth(s: &mut Session, depth: SampleType) -> Result<Value> {
    let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
    if doc.depth == depth {
        // History::record clears redo even when an edit closure leaves the document unchanged.
        return Ok(Value::Null);
    }
    let profile = s.color.document_profile(doc);
    s.edit("Bit Depth", |doc, _| {
        if doc.depth == SampleType::F32 {
            crate::linear_light::encode_document(doc, depth);
        }
        convert_trees_depth(doc, depth);
        for ch in doc.channels.iter_mut().chain(doc.quick_mask.as_mut()) {
            let f = ch.surface.format().with_sample(depth);
            ch.surface = ch.surface.convert(f);
        }
        if depth == SampleType::F32 { crate::linear_light::decode_document(doc, &profile) } else { Ok(()) }
    })?;
    Ok(Value::Null)
}

/// Image → Duplicate.
fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let mut doc = (*d.doc).clone();
    // As in Photoshop, the copy starts without a selection; the source keeps its own.
    doc.selection = None;
    doc.id = photocraft_doc::DocId::fresh();
    doc.name = p.get("name").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("{} copy", d.doc.name));
    if p.get("mergedOnly").and_then(Value::as_bool).unwrap_or(false) {
        check_render_limit(&doc, "duplicate merged")?;
        let surf = photocraft_compose::flatten_to_surface(&doc, doc.pixel_format(), None);
        doc.layers = vec![Layer::new("Background", LayerContent::Raster(surf))];
        // Variables drove template layers that no longer exist: drop the whole binding set.
        doc.variables = photocraft_doc::Variables::default();
    }
    let mut ids = std::collections::HashMap::new();
    for_each_layer(&mut doc.layers, &mut |l| {
        let fresh = photocraft_doc::LayerId::fresh();
        ids.insert(l.id, fresh);
        l.id = fresh;
    });
    // Variable definitions follow their layers. A target that was already deleted is left as is,
    // so it stays a missing-layer skip rather than driving an unrelated layer.
    for def in &mut doc.variables.defs {
        if let Some(&fresh) = ids.get(&def.layer) {
            def.layer = fresh;
        }
    }
    let name = doc.name.clone();
    let index = s.add_unsaved_document(doc);
    if let Some(st) = s.active_mut() {
        st.history.set_current_label("Duplicate Image");
    }
    Ok(json!({ "document": index, "name": name }))
}

macro_rules! spec {
    ($id:literal, $label:literal, [$($m:literal),*], $params:literal, $en:expr, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: None, params: $params, enabled: $en, run: $run, journal: true }
    };
}

/// Image menu command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!(
            "image.imageSize",
            "Image Size…",
            ["Image"],
            r##"{"width":px,"height":px,"resolution":ppi,"resample":"bicubic|bilinear|nearest|lanczos|preserveDetails|none"="bicubic"}"##,
            has_doc,
            image_size
        ),
        spec!(
            "image.canvasSize",
            "Canvas Size…",
            ["Image"],
            r##"{"width":px,"height":px,"relative":bool=false,"anchor":"topLeft|top|topRight|left|center|right|bottomLeft|bottom|bottomRight"="center","extensionColor":"background|foreground|white|black|transparent|#rrggbb"="background"}"##,
            has_doc,
            canvas_size
        ),
        spec!(
            "image.crop",
            "Crop",
            ["Image"],
            r##"{"x":px,"y":px,"width":px,"height":px,"angle":-45..45=0 (straighten: the frame's clockwise tilt on the image),"deleteCroppedPixels":bool=true (false keeps the pixels past the frame and turns the Background into Layer 0)}"##,
            has_doc,
            crop
        ),
        spec!(
            "image.trim",
            "Trim…",
            ["Image"],
            r##"{"basedOn":"transparent|topLeft|bottomRight"="transparent","top":bool=true,"bottom":bool=true,"left":bool=true,"right":bool=true}"##,
            has_doc,
            trim
        ),
        spec!(
            "image.mode.rgb",
            "RGB Color",
            ["Image", "Mode"],
            r##"{"profile":"<builtin id>|working|/path/to/profile.icc"=working,"intent":"perceptual|relative|saturation|absolute"="relative","bpc":bool=true}"##,
            has_doc,
            |s, p| convert_mode(s, ColorMode::Rgb, p)
        ),
        spec!(
            "image.mode.grayscale",
            "Grayscale",
            ["Image", "Mode"],
            r##"{"profile":"<builtin id>|working|/path/to/profile.icc"=working,"intent":"perceptual|relative|saturation|absolute"="relative","bpc":bool=true}"##,
            has_doc,
            |s, p| convert_mode(s, ColorMode::Grayscale, p)
        ),
        spec!(
            "image.mode.cmyk",
            "CMYK Color",
            ["Image", "Mode"],
            r##"{"profile":"<builtin id>|working|/path/to/profile.icc"=working,"intent":"perceptual|relative|saturation|absolute"="relative","bpc":bool=true}"##,
            has_doc,
            |s, p| convert_mode(s, ColorMode::Cmyk, p)
        ),
        spec!(
            "image.mode.lab",
            "Lab Color",
            ["Image", "Mode"],
            r##"{"profile":"<builtin id>|working|/path/to/profile.icc"=working,"intent":"perceptual|relative|saturation|absolute"="relative","bpc":bool=true}"##,
            has_doc,
            |s, p| convert_mode(s, ColorMode::Lab, p)
        ),
        spec!("image.mode.bits8", "8 Bits/Channel", ["Image", "Mode"], "{}", has_doc, |s, _| convert_depth(s, SampleType::U8)),
        spec!("image.mode.bits16", "16 Bits/Channel", ["Image", "Mode"], "{}", has_doc, |s, _| convert_depth(s, SampleType::U16)),
        spec!("image.mode.bits32", "32 Bits/Channel", ["Image", "Mode"], "{}", has_doc, |s, _| convert_depth(s, SampleType::F32)),
        spec!("image.duplicate", "Duplicate…", ["Image"], r##"{"name":str,"mergedOnly":bool=false}"##, has_doc, duplicate),
    ]
}

#[cfg(test)]
mod canvas_size_background_crop_tests;

#[cfg(test)]
mod duplicate_history_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_doc::LayerId;

    /// A document with `photo`, `badge` and `title` layers and one variable bound to each.
    fn variables_scene(png: &str) -> (Session, [LayerId; 3]) {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 64, "height": 48})).unwrap();
        let ids = s
            .edit("setup", |doc, _| {
                let fmt = doc.pixel_format();
                let mut photo = Layer::raster("photo", fmt);
                photo.surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(0, 0, 64, 48), &photocraft_raster::from_rgba(&fmt, [0.5, 0.5, 0.5, 1.0]));
                let badge = Layer::raster("badge", fmt);
                let title = Layer::new("title", LayerContent::Text(photocraft_doc::TextLayer { text: "Old".into(), ..Default::default() }));
                let ids = [photo.id, badge.id, title.id];
                doc.layers.extend([photo, badge, title]);
                Ok(ids)
            })
            .unwrap();
        let [photo, badge, title] = ids;
        s.execute(
            "image.variables.define",
            json!({"defs": [
                {"name": "showBadge", "layer": badge.0, "type": "visibility"},
                {"name": "headline", "layer": title.0, "type": "textReplacement"},
                {"name": "photo", "layer": photo.0, "type": "pixelReplacement", "method": "conform"},
            ]}),
        )
        .unwrap();
        s.execute(
            "image.variables.dataSets",
            json!({"dataSets": [{"name": "A", "values": [
                {"variable": "showBadge", "kind": "visibility", "value": false},
                {"variable": "headline", "kind": "text", "value": "Hello"},
                {"variable": "photo", "kind": "pixels", "value": png},
            ]}]}),
        )
        .unwrap();
        (s, ids)
    }

    fn layer_named(s: &Session, name: &str) -> LayerId {
        s.active().unwrap().doc.walk().into_iter().find(|(_, _, l)| l.name == name).unwrap().2.id
    }

    /// Upstream 57d48803 (#4969): a duplicated document's variables drive the copied layers, the
    /// source keeps its own bindings, and a dangling target is not rewritten.
    #[test]
    fn duplicated_documents_keep_variables_targeting_the_copied_layers() {
        let dir = std::env::temp_dir().join(format!("pc-dup-vars-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let red = photocraft_doc::Document::with_background(
            "red",
            photocraft_doc::Size::new(4, 4),
            photocraft_doc::ColorMode::Rgb,
            photocraft_doc::SampleType::U8,
            photocraft_doc::Color::rgb(1.0, 0.0, 0.0),
        );
        let png = dir.join("replacement.png").to_string_lossy().into_owned();
        std::fs::write(&png, photocraft_io::export(&red, "png", &photocraft_io::ExportOptions::default()).unwrap().bytes).unwrap();

        for command in ["image.duplicate", "history.newDocument"] {
            let (mut s, [photo, badge, title]) = variables_scene(&png);
            s.execute(command, json!({})).unwrap();
            let (new_photo, new_badge, new_title) = (layer_named(&s, "photo"), layer_named(&s, "badge"), layer_named(&s, "title"));
            assert_ne!(new_photo, photo, "{command}: layers get new identities");
            let targets: Vec<LayerId> = s.active().unwrap().doc.variables.defs.iter().map(|d| d.layer).collect();
            assert_eq!(targets, vec![new_badge, new_title, new_photo], "{command}: variable defs follow their layers");

            s.execute("image.applyDataSet", json!({"name": "A"})).unwrap();
            let doc = &s.active().unwrap().doc;
            assert!(!doc.layer(new_badge).unwrap().visible, "{command}: visibility drives the copy");
            match &doc.layer(new_title).unwrap().content {
                LayerContent::Text(t) => assert_eq!(t.text, "Hello", "{command}: text drives the copy"),
                _ => panic!("not a text layer"),
            }
            let px = doc.layer(new_photo).unwrap().surface().unwrap().pixel(0, 0);
            assert!(px[0] > 0.9 && px[1] < 0.1, "{command}: pixel replacement drives the copy: {px:?}");

            s.set_active(0);
            let src = &s.active().unwrap().doc;
            assert_eq!(src.variables.defs.iter().map(|d| d.layer).collect::<Vec<_>>(), vec![badge, title, photo], "{command}: source defs untouched");
            assert!(src.layer(badge).unwrap().visible);
        }

        let (mut s, _) = variables_scene(&png);
        let missing = LayerId(u64::MAX);
        s.edit("Break one def", |doc, _| {
            doc.variables.defs.iter_mut().find(|d| d.name == "showBadge").unwrap().layer = missing;
            Ok(())
        })
        .unwrap();
        s.execute("image.duplicate", json!({})).unwrap();
        let defs = &s.active().unwrap().doc.variables.defs;
        assert_eq!(defs.iter().find(|d| d.name == "showBadge").unwrap().layer, missing, "a deleted target is not rewritten");
        assert_eq!(defs.iter().find(|d| d.name == "photo").unwrap().layer, layer_named(&s, "photo"), "live targets still remap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Upstream 57d48803: a merged-only copy has none of the template layers its variables drove.
    #[test]
    fn merged_only_duplicate_drops_variables_for_removed_layers() {
        let (mut s, _) = variables_scene("unused.png");
        s.execute("image.duplicate", json!({"mergedOnly": true})).unwrap();
        let d = &s.active().unwrap().doc;
        assert_eq!(d.layers.len(), 1);
        assert!(d.variables.defs.is_empty() && d.variables.data_sets.is_empty());
        assert_eq!(d.variables.active, None);
        s.set_active(0);
        assert_eq!(s.active().unwrap().doc.variables.defs.len(), 3, "the original keeps its variables");
    }

    #[test]
    fn straightened_crop_comes_out_upright_and_undoes() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 200, "height": 100})).unwrap();
        let r = s.execute("image.crop", json!({"x": 50, "y": 25, "width": 100, "height": 50, "angle": 10})).unwrap();
        let d = &s.active().unwrap().doc;
        assert_eq!((d.size.width, d.size.height), (100, 50));
        assert_eq!(r["angle"], 10.0);
        s.execute("edit.undo", json!({})).unwrap();
        let d = &s.active().unwrap().doc;
        assert_eq!((d.size.width, d.size.height), (200, 100));
        assert!(s.execute("image.crop", json!({"x": 0, "y": 0, "width": 10, "height": 10, "angle": 60})).is_err());
    }

    #[test]
    fn dsfix_rotated_crop_has_large_positive_center_without_overflow() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width":2,"height":2})).unwrap();
        let out = s.execute("image.crop", json!({"x":1_100_000_000,"y":1_100_000_000,"width":2,"height":2,"angle":1})).unwrap();
        assert!(out["x"].as_i64().unwrap() > 1_000_000_000);
        assert!(out["y"].as_i64().unwrap() > 1_000_000_000);
        assert_eq!(s.active().unwrap().doc.size.width, 2);
    }

    #[test]
    fn crop_rejects_rectangles_that_would_wrap() {
        let mut s = session();
        // 2^32 + 100 wrapped to `x = 100` through the narrowing casts: a crop rectangle
        // somewhere unrelated to the numbers passed.
        let err = s.execute("image.crop", json!({"x": 4_294_967_396_i64, "y": 0, "width": 10, "height": 10})).unwrap_err();
        assert!(err.to_string().contains("32-bit"), "{err}");
        // In-range rectangles past the canvas still work (clamped by the crop itself).
        s.execute("image.crop", json!({"x": -10, "y": -10, "width": 1000, "height": 1000})).unwrap();
    }

    /// Upstream 0c2c268c (#959): a crop whose translation to the origin can't be represented in
    /// i32 is rejected before anything changes: `-i32::MIN` overflowed the negation in
    /// `crop_doc`, `x + width` past i32::MAX silently shortened the crop, and an origin one past
    /// i32::MIN moved the layer pixels beyond i32::MAX (a length-mismatch panic).
    #[test]
    fn crop_rejects_origins_that_cannot_move_to_zero() {
        const MIN: i64 = i32::MIN as i64;
        const MAX: i64 = i32::MAX as i64;
        let cases = [
            json!({"x": MIN, "y": 0, "width": 1, "height": 1}),
            json!({"x": 0, "y": MIN, "width": 1, "height": 1}),
            json!({"x": MIN, "y": MIN, "width": 1, "height": 1}),
            json!({"x": MIN, "y": 0, "width": 1, "height": 1, "deleteCroppedPixels": false}),
            json!({"x": MAX - 5, "y": 0, "width": 10, "height": 1}),
            json!({"x": 0, "y": MAX - 5, "width": 1, "height": 10}),
            json!({"x": MIN + 1, "y": 0, "width": 1, "height": 1, "deleteCroppedPixels": false}),
            json!({"x": 0, "y": MIN + 1, "width": 1, "height": 1, "deleteCroppedPixels": false}),
        ];
        for p in cases {
            let mut s = session();
            let before = s.active().unwrap().doc.clone();
            let (rev, steps) = (s.active().unwrap().revision, s.active().unwrap().history.past_len());
            let err = s.execute("image.crop", p.clone()).unwrap_err();
            assert!(matches!(err, EngineError::BadParams { .. }), "{p}: {err}");
            assert!(err.to_string().contains("32-bit"), "{p}: {err}");
            let st = s.active().unwrap();
            assert!(std::sync::Arc::ptr_eq(&st.doc, &before), "{p}: document changed");
            assert_eq!(st.doc.size, Size::new(40, 20), "{p}");
            assert_eq!(st.doc.layers[1].surface().unwrap().content_bounds(), Rect::new(10, 5, 20, 15), "{p}");
            assert_eq!((st.revision, st.history.past_len()), (rev, steps), "{p}: history step recorded");
        }
        // Control: a legal negative origin past the canvas still crops (and extends) the canvas.
        let mut s = session();
        s.execute("image.crop", json!({"x": -10, "y": -5, "width": 60, "height": 30})).unwrap();
        assert_eq!(doc(&s).size, Size::new(60, 30));
        assert_eq!(doc(&s).layers[1].surface().unwrap().pixel(20, 10), vec![1.0, 0.0, 0.0, 1.0]);
        // A far-off crop that deletes the (non-overlapping) pixels has nothing left to move.
        let mut s = session();
        s.execute("image.crop", json!({"x": MIN + 1, "y": 0, "width": 1, "height": 1})).unwrap();
        assert_eq!(doc(&s).size, Size::new(1, 1));
    }

    #[test]
    fn crop_refuses_a_canvas_side_past_the_new_document_limit() {
        // Upstream fd74419a (#960): an unbounded explicit crop left a canvas that a later Trim or
        // Duplicate Merged could only abort on allocating.
        for (w, h) in [(100_000_000, 100_000_000), (300_001, 10), (10, 300_001)] {
            let mut s = session();
            let (size, past) = (doc(&s).size, s.active().unwrap().history.past_len());
            let err = s.execute("image.crop", json!({"x": 0, "y": 0, "width": w, "height": h})).unwrap_err();
            assert!(err.to_string().contains("300000 px limit"), "{w} x {h}: {err}");
            assert_eq!((doc(&s).size, s.active().unwrap().history.past_len()), (size, past), "{w} x {h}: nothing changed");
        }
        // At the limit it still extends the canvas (the tiles stay lazy).
        let mut s = session();
        s.execute("image.crop", json!({"x": 0, "y": 0, "width": 300_000, "height": 2})).unwrap();
        assert_eq!(doc(&s).size, Size::new(300_000, 2));
    }

    fn session() -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 40, "height": 20})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            let l = doc.layer_mut(active.unwrap()).unwrap();
            l.surface_mut().unwrap().fill_rect(Rect::new(10, 5, 20, 15), &[1.0, 0.0, 0.0, 1.0]);
            l.mask = Some(photocraft_doc::LayerMask::reveal_all());
            l.effects.items.push(Effect::default_drop_shadow());
            Ok(())
        })
        .unwrap();
        s
    }

    fn doc(s: &Session) -> &Document {
        &s.active().unwrap().doc
    }

    #[test]
    fn image_size_scales_everything() {
        for resample in ["bicubic", "bilinear", "nearest", "lanczos", "preserveDetails"] {
            let mut s = session();
            s.execute("image.imageSize", json!({"width": 80, "resample": resample})).unwrap();
            let d = doc(&s);
            assert_eq!(d.size, Size::new(80, 40), "{resample}");
            let l = &d.layers[1];
            let b = l.surface().unwrap().content_bounds();
            assert!((b.x0 - 20).abs() <= 1 && (b.x1 - 40).abs() <= 1, "{resample} {b:?}");
            let Effect::DropShadow(sh) = &l.effects.items[0] else { panic!() };
            assert_eq!(sh.distance, 10.0);
            assert_eq!(l.mask.as_ref().unwrap().surface.default_pixel(), vec![1.0]);
        }
    }

    /// The canvas border stays opaque after Image Size (it used to fade into transparency, so a
    /// Background or a 200 % export got a translucent frame), and a full selection stays full.
    #[test]
    fn image_size_keeps_canvas_edges_opaque() {
        for depth in [8, 16, 32] {
            for (w, resample) in [(60, "bicubic"), (41, "lanczos"), (15, "bilinear"), (77, "preserveDetails")] {
                let mut s = Session::new();
                s.execute("file.new", json!({"width": 30, "height": 20, "depth": depth, "background": "#336699"})).unwrap();
                s.execute("select.all", json!({})).unwrap();
                s.execute("image.imageSize", json!({"width": w, "resample": resample})).unwrap();
                let d = doc(&s);
                let flat = photocraft_compose::flatten(d);
                let (w, h) = (flat.rect.width() as usize, flat.rect.height() as usize);
                let mid = flat.px[(h / 2) * w + w / 2];
                assert!((mid[3] - 1.0).abs() < 1e-3, "{depth} {resample}: {mid:?}");
                for p in &flat.px {
                    let off = p.iter().zip(mid).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                    assert!(off < 0.01, "{depth} {resample} {w}: {p:?} vs {mid:?}");
                }
                let sel = d.selection.as_ref().unwrap();
                let (x1, y1) = (d.size.width as i32 - 1, d.size.height as i32 - 1);
                for (x, y) in [(0, 0), (x1, 0), (0, y1), (x1, y1)] {
                    assert!(sel.pixel(x, y)[0] > 0.99, "{depth} {resample}: selection at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn resolution_only_change() {
        let mut s = session();
        s.execute("image.imageSize", json!({"resolution": 300, "resample": "none", "width": 999})).unwrap();
        assert_eq!(doc(&s).size, Size::new(40, 20));
        assert_eq!(doc(&s).resolution_dpi, 300.0);
    }

    #[test]
    fn canvas_size_anchors_and_extends_background() {
        let mut s = session();
        s.execute("image.canvasSize", json!({"width": 60, "height": 30, "anchor": "topLeft", "extensionColor": "#00ff00"})).unwrap();
        let d = doc(&s);
        assert_eq!(d.size, Size::new(60, 30));
        assert_eq!(d.layers[1].surface().unwrap().content_bounds(), Rect::new(10, 5, 20, 15));
        let bg = d.layers[0].surface().unwrap();
        assert_eq!(bg.pixel(50, 25), vec![0.0, 1.0, 0.0, 1.0]);
        assert_eq!(bg.pixel(5, 5), vec![1.0, 1.0, 1.0, 1.0]);
        let mut s = session();
        s.execute("image.canvasSize", json!({"width": 20, "height": 10, "relative": true, "anchor": "center"})).unwrap();
        assert_eq!(doc(&s).layers[1].surface().unwrap().content_bounds(), Rect::new(20, 10, 30, 20));
    }

    /// The Background's own pixels stay without being read back whole, here 40 gigapixels.
    #[test]
    fn the_largest_canvas_extends_a_large_background() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 200_000, "height": 200_000, "mode": "gray"})).unwrap();
        s.execute("image.canvasSize", json!({"width": 300_000, "height": 300_000, "anchor": "topLeft", "extensionColor": "black"})).unwrap();
        let d = doc(&s);
        assert_eq!(d.size, Size::new(300_000, 300_000));
        let bg = d.layers[0].surface().unwrap();
        for (x, y) in [(0, 0), (150_000, 150_000), (199_999, 199_999)] {
            assert_eq!(bg.rgba(x, y), [1.0; 4], "({x}, {y})");
        }
        for (x, y) in [(200_000, 0), (0, 200_000), (200_000, 200_000), (299_999, 299_999)] {
            assert_eq!(bg.rgba(x, y), [0.0, 0.0, 0.0, 1.0], "({x}, {y})");
        }
    }

    /// An odd size change on a centred anchor drops the half pixel toward zero, both growing
    /// and shrinking, so the layers stay where they were.
    #[test]
    fn canvas_size_centred_odd_change_truncates_the_half_pixel() {
        for (w, h) in [(41, 21), (39, 19)] {
            let mut s = session();
            let r = s.execute("image.canvasSize", json!({"width": w, "height": h, "anchor": "center"})).unwrap();
            assert_eq!(doc(&s).size, Size::new(w, h));
            assert_eq!(doc(&s).layers[1].surface().unwrap().content_bounds(), Rect::new(10, 5, 20, 15), "{w}x{h}: {r}");
        }
    }

    /// As in Photoshop: a Canvas Size that changes the size drops the selection inside its one
    /// history step, and Image › Duplicate's copy starts without one.
    #[test]
    fn canvas_size_and_duplicate_drop_the_selection() {
        let mut s = session();
        s.execute("select.rect", json!({"x": 5, "y": 2, "width": 20, "height": 10})).unwrap();
        let before = doc(&s).selection.clone();
        s.execute("image.canvasSize", json!({"width": 40, "height": 20})).unwrap();
        assert!(doc(&s).selection == before, "an unchanged size keeps the selection");
        let past = s.active().unwrap().history.past_len();
        s.execute("image.canvasSize", json!({"width": 60, "height": 30})).unwrap();
        assert!(doc(&s).selection.is_none());
        assert_eq!(s.active().unwrap().history.past_len(), past + 1);
        assert!(s.undo());
        assert!(before.is_some() && doc(&s).selection == before, "undo restores the selection");
        for merged in [false, true] {
            s.set_active(0);
            s.execute("image.duplicate", json!({"mergedOnly": merged})).unwrap();
            assert!(doc(&s).selection.is_none(), "merged {merged}");
            s.set_active(0);
            assert!(doc(&s).selection == before, "the source keeps its selection");
        }
    }

    /// Type in a font that isn't installed keeps its own pixels, resampled, through Image Size
    /// instead of re-rendering in a substitute face. Type in an installed font still re-renders.
    #[test]
    fn image_size_keeps_the_pixels_of_type_in_a_missing_font() {
        for (font, kept) in [("No Such Font 8860", true), ("", false)] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 100, "height": 100})).unwrap();
            let cache = s
                .edit("type", |doc, active| {
                    let mut t = photocraft_doc::TextLayer { text: "Hello!".into(), font_family: font.into(), size_pt: 26.0, ..Default::default() };
                    t.transform = photocraft_geom::Affine::translate(10.0, 60.0);
                    // Deliberately not what the text engine would draw, so a re-render shows.
                    let fmt = doc.pixel_format();
                    let mut cache = Surface::new(fmt);
                    cache.fill_rect(Rect::new(10, 20, 90, 60), &photocraft_raster::from_rgba(&fmt, [0.4, 0.2, 0.6, 1.0]));
                    t.cache = Some(cache.clone());
                    *active = Some(doc.insert_above(None, Layer::new("Hello!", LayerContent::Text(t))));
                    Ok(cache)
                })
                .unwrap();
            s.execute("image.imageSize", json!({"width": 50, "height": 50, "resample": "bilinear"})).unwrap();
            let LayerContent::Text(t) = &doc(&s).layers.last().unwrap().content else { panic!("type layer") };
            let resampled = resize_surface_in_canvas(&cache, 0.5, 0.5, Resample::Bilinear, Rect::from_xywh(0, 0, 100, 100));
            assert_eq!(t.cache.as_ref() == Some(&resampled), kept, "font {font:?}");
        }
    }

    #[test]
    fn crop_to_selection_and_trim() {
        let mut s = session();
        assert!(s.execute("image.crop", json!({})).is_err(), "no selection, no rect");
        s.execute("select.rect", json!({"x": 5, "y": 2, "width": 20, "height": 10})).unwrap();
        s.execute("image.crop", json!({})).unwrap();
        let d = doc(&s);
        assert_eq!(d.size, Size::new(20, 10));
        assert!(d.selection.is_none());
        assert_eq!(d.layers[1].surface().unwrap().content_bounds(), Rect::new(5, 3, 15, 10));
        // Trim transparent: hide the background, trim to the red square.
        let mut s = session();
        s.execute("layer.setProps", json!({"layer": doc(&s).layers[0].id.0, "visible": false})).unwrap();
        s.execute("image.trim", json!({"basedOn": "transparent"})).unwrap();
        // The red square (10×10) plus its drop shadow (distance 5, size 5).
        let size = doc(&s).size;
        assert!(size.width > 10 && size.width < 30 && size.height > 10 && size.height < 25, "{size:?}");
    }

    #[test]
    fn crop_to_explicit_rect_can_extend_canvas() {
        let mut s = session();
        s.execute("image.crop", json!({"x": 10, "y": 5, "width": 10, "height": 10})).unwrap();
        assert_eq!(doc(&s).size, Size::new(10, 10));
        assert_eq!(doc(&s).layers[1].surface().unwrap().pixel(0, 0), vec![1.0, 0.0, 0.0, 1.0]);
        let mut s = session();
        s.execute("image.crop", json!({"x": -10, "y": 0, "width": 60, "height": 20})).unwrap();
        assert_eq!(doc(&s).size, Size::new(60, 20));
        assert_eq!(doc(&s).layers[1].surface().unwrap().pixel(20, 5), vec![1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn trim_based_on_top_left_colour() {
        let mut s = session();
        s.edit("no fx", |doc, _| {
            doc.layers[1].effects.items.clear();
            Ok(())
        })
        .unwrap();
        s.execute("image.trim", json!({"basedOn": "topLeft"})).unwrap();
        assert_eq!(doc(&s).size, Size::new(10, 10));
    }

    #[test]
    fn mode_and_depth_conversions() {
        let mut s = session();
        s.execute("image.mode.grayscale", json!({})).unwrap();
        assert_eq!(doc(&s).mode, ColorMode::Grayscale);
        assert_eq!(doc(&s).layers[1].surface().unwrap().format().mode, ColorMode::Grayscale);
        s.execute("image.mode.bits16", json!({})).unwrap();
        assert_eq!(doc(&s).depth, SampleType::U16);
        assert_eq!(doc(&s).layers[1].surface().unwrap().format().sample, SampleType::U16);
        assert_eq!(doc(&s).layers[1].mask.as_ref().unwrap().surface.format().sample, SampleType::U16);
        s.execute("image.mode.cmyk", json!({})).unwrap();
        s.execute("image.mode.bits32", json!({})).unwrap();
        s.execute("image.mode.lab", json!({})).unwrap();
        s.execute("image.mode.rgb", json!({})).unwrap();
        s.execute("image.mode.bits8", json!({})).unwrap();
        let d = doc(&s);
        assert_eq!((d.mode, d.depth), (ColorMode::Rgb, SampleType::U8));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(doc(&s).depth, SampleType::F32);
        let revision = s.active().unwrap().revision;
        s.execute("image.mode.bits32", json!({})).unwrap();
        assert_eq!(s.active().unwrap().revision, revision, "an unchanged bit depth must preserve the history branch");
        assert!(s.redo(), "selecting the current depth must not discard the undone conversion");
        assert_eq!(doc(&s).depth, SampleType::U8);
    }

    #[test]
    fn duplicate_document() {
        let mut s = session();
        let r = s.execute("image.duplicate", json!({"mergedOnly": true})).unwrap();
        assert_eq!(r["document"], json!(1));
        assert_eq!(s.documents().len(), 2);
        assert_eq!(doc(&s).layers.len(), 1);
        assert!(doc(&s).name.ends_with("copy"));
    }

    /// A layer's stored PSD rect follows a crop and is dropped by a resample, so a later save never
    /// reuses a rect in an old coordinate system.
    #[test]
    fn stored_psd_rect_follows_a_crop_and_is_dropped_by_a_resize() {
        let stored = Rect::new(0, 0, 40, 20);
        let mut s = session();
        s.edit("psd rect", |doc, active| {
            doc.layer_mut(active.unwrap()).unwrap().psd_rect = Some(stored);
            Ok(())
        })
        .unwrap();
        s.execute("image.crop", json!({"x": 5, "y": 2, "width": 20, "height": 10})).unwrap();
        assert_eq!(doc(&s).layers[1].psd_rect, Some(Rect::new(-5, -2, 35, 18)));
        s.execute("image.imageSize", json!({"width": 10, "height": 5})).unwrap();
        assert_eq!(doc(&s).layers[1].psd_rect, None);
    }

    #[test]
    fn delete_cropped_pixels_crops_stored_video_frames() {
        for delete in [false, true] {
            let mut s = session();
            s.edit("video", |doc, active| {
                let l = doc.layer_mut(active.unwrap()).unwrap();
                let red = l.surface().unwrap().clone();
                let mut blue = red.clone();
                blue.fill_rect(Rect::new(0, 0, 40, 20), &[0.0, 0.0, 1.0, 1.0]);
                l.video = Some(photocraft_doc::VideoData::new(vec![red, blue], 24.0));
                doc.timeline = Some(photocraft_doc::Timeline::new(2, 24.0));
                Ok(())
            })
            .unwrap();
            let before = doc(&s).layers[1].video.as_ref().unwrap().frames.clone();
            s.execute("image.crop", json!({"x": 15, "y": 0, "width": 25, "height": 20, "deleteCroppedPixels": delete})).unwrap();
            assert_eq!(doc(&s).size, Size::new(25, 20));
            let v = doc(&s).layers[1].video.as_ref().unwrap();
            assert_eq!(v.frames.len(), 2);
            assert_eq!(v.frames[0].content_bounds(), Rect::new(if delete { 0 } else { -5 }, 5, 5, 15));
            assert_eq!(v.frames[0].pixel(2, 10), vec![1.0, 0.0, 0.0, 1.0]);
            let blue_bounds = Rect::new(if delete { 0 } else { -15 }, 0, 25, 20);
            assert_eq!(v.frames[1].content_bounds(), blue_bounds);
            assert_eq!(v.frames[1].pixel(24, 19), vec![0.0, 0.0, 1.0, 1.0]);
            s.execute("timeline.setFrame", json!({"frame": 1})).unwrap();
            assert_eq!(doc(&s).layers[1].surface().unwrap().content_bounds(), blue_bounds, "scrubbing preserves the crop");
            assert!(s.undo());
            let restored = &doc(&s).layers[1].video.as_ref().unwrap().frames;
            for (got, want) in restored.iter().zip(&before) {
                assert!(got == want, "undo restores the stored frame pixels");
            }
        }
    }

    #[test]
    fn delete_cropped_pixels_keeps_type_and_smart_objects_whole() {
        let mut s = session();
        s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        s.execute("type.create", json!({"x": 10, "y": 15, "text": "Hi", "size": 12})).unwrap();
        let bounds = |s: &Session| -> Vec<Rect> { doc(s).layers[1..].iter().map(|l| l.surface().unwrap().content_bounds()).collect() };
        let before = bounds(&s);
        assert!(before.iter().all(|b| b.x0 < 15 && b.x1 > 15), "both cross the crop edge: {before:?}");
        s.execute("image.crop", json!({"x": 15, "y": 0, "width": 25, "height": 20})).unwrap();
        assert!(matches!(doc(&s).layers[1].content, LayerContent::Smart(_)) && matches!(doc(&s).layers[2].content, LayerContent::Text(_)));
        assert_eq!(bounds(&s), before.iter().map(|b| b.translate(-15, 0)).collect::<Vec<_>>());
    }

    /// As in Photoshop, a crop with Delete Cropped Pixels off turns the Background into "Layer 0",
    /// straight or turned, in the crop's one step: it keeps its pixels past the frame and an
    /// extension is transparent. Reveal All keeps the Background.
    #[test]
    fn crop_with_delete_off_turns_the_background_into_layer_0() {
        for angle in [0.0, 10.0] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 40, "height": 40})).unwrap();
            let past = s.active().unwrap().history.past_len();
            s.execute("image.crop", json!({"x": -10, "y": 0, "width": 30, "height": 20, "angle": angle, "deleteCroppedPixels": false})).unwrap();
            let l = &doc(&s).layers[0];
            assert_eq!((l.name.as_str(), l.locks.transparency, l.locks.position), ("Layer 0", false, false), "{angle}");
            assert_eq!(s.active().unwrap().history.past_len(), past + 1, "{angle}");
            if angle == 0.0 {
                let surf = l.surface().unwrap();
                assert_eq!(surf.pixel(2, 5)[3], 0.0, "the extension is transparent");
                assert_eq!(surf.content_bounds(), Rect::new(0, 0, 40, 40).translate(10, 0), "the hidden pixels stay");
            }
        }
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 40, "height": 40})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            let l = doc.layer_mut(active.unwrap()).unwrap();
            l.surface_mut().unwrap().fill_rect(Rect::new(-5, 0, 10, 10), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("image.revealAll", json!({})).unwrap();
        assert_eq!(doc(&s).layers[0].name, "Background");
    }

    /// Image Size resamples the pixels outside the canvas as well. After a non-deleting crop to
    /// 10 px, 20000 px (400 MP, within the budget) scales the hidden 100 px Background x2000.
    #[test]
    fn image_size_budgets_the_hidden_pixels_it_resamples() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 100, "height": 100})).unwrap();
        s.execute("image.crop", json!({"x": 0, "y": 0, "width": 10, "height": 10, "deleteCroppedPixels": false})).unwrap();
        let past = s.active().unwrap().history.past_len();
        let err = s.execute("image.imageSize", json!({"width": 20000, "height": 20000})).unwrap_err().to_string();
        assert!(err.contains("200000 x 200000 px is 40000 megapixels"), "{err}");
        assert_eq!((doc(&s).size, s.active().unwrap().history.past_len()), (Size::new(10, 10), past));
    }

    #[test]
    fn trim_transparent_drops_alpha_that_rounds_to_zero_at_the_depth() {
        // A faint pixel at (0, 0) on a 40 % layer: one alpha step × 0.4 rounds to 0 at 8 and 16 bits,
        // so Trim keeps only the opaque square. 1/255 is about 103 steps at 16 bits, and any alpha
        // is content at 32 bits: kept.
        for (depth, faint, keeps) in [(8, 1.0 / 255.0, false), (16, 1.0 / 65535.0, false), (16, 1.0 / 255.0, true), (32, 1.0 / 65535.0, true)] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 100, "height": 100, "depth": depth, "background": "transparent"})).unwrap();
            s.edit("paint", |doc, _| {
                let surf = doc.layers[0].surface_mut().unwrap();
                surf.fill_rect(Rect::new(40, 40, 50, 50), &[1.0, 0.0, 0.0, 1.0]);
                surf.fill_rect(Rect::new(0, 0, 1, 1), &[1.0, 0.0, 0.0, faint]);
                Ok(())
            })
            .unwrap();
            s.execute("layer.setProps", json!({"layer": doc(&s).layers[0].id.0, "opacity": 0.4})).unwrap();
            let r = s.execute("image.trim", json!({"basedOn": "transparent"})).unwrap();
            let want = if keeps { json!({"x": 0, "y": 0, "width": 50, "height": 50}) } else { json!({"x": 40, "y": 40, "width": 10, "height": 10}) };
            assert_eq!(r, want, "{depth}-bit, faint alpha {faint}");
        }
    }

    #[test]
    fn trim_and_duplicate_merged_refuse_documents_past_the_render_limit() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 40000, "height": 30000, "background": "transparent"})).unwrap();
        let (bounds, rev, docs) = (doc(&s).bounds(), s.active().unwrap().revision, s.documents().len());
        let err = s.execute("image.trim", json!({"basedOn": "topLeft"})).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");
        let err = s.execute("image.duplicate", json!({"mergedOnly": true})).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");
        assert_eq!((doc(&s).bounds(), s.active().unwrap().revision, s.documents().len()), (bounds, rev, docs));
    }
}
