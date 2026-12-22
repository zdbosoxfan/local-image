//! local-image: Perspective Crop (Photoshop's tool, C group): four corners drawn on the image
//! become the edges of the new canvas, so a document, sign or façade photographed at an angle
//! comes out square. Every layer is resampled through the same homography (the Background stays a
//! Background); masks, channels and the selection follow.

use photocraft_algo::transform::{Homography, Interp, quad_free_size};
use photocraft_doc::{LayerContent, Size};
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, MAX_NEW_DIMENSION};
use crate::{EngineError, Result, Session};

const CMD: &str = "image.perspectiveCrop";

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: CMD.into(), msg: msg.into() }
}

/// `quad`: four `[x, y]` corners, clockwise from top-left.
fn quad(p: &Value) -> Result<[[f64; 2]; 4]> {
    let arr = p.get("quad").and_then(Value::as_array).ok_or_else(|| bad("missing `quad` (four [x, y] corners, clockwise from top-left)"))?;
    if arr.len() != 4 {
        return Err(bad("`quad` needs exactly four corners"));
    }
    let mut q = [[0.0; 2]; 4];
    for (i, c) in arr.iter().enumerate() {
        let (Some(x), Some(y)) = (c.get(0).and_then(Value::as_f64), c.get(1).and_then(Value::as_f64)) else {
            return Err(bad("each corner is [x, y]"));
        };
        if !(x.is_finite() && y.is_finite() && x.abs() < 1e6 && y.abs() < 1e6) {
            return Err(bad("corners must be finite"));
        }
        q[i] = [x, y];
    }
    // Convex and clockwise (on screen): every turn has the same sign.
    let cross = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
    let turns: Vec<f64> = (0..4).map(|i| cross(q[i], q[(i + 1) % 4], q[(i + 2) % 4])).collect();
    if !(turns.iter().all(|t| *t > 1e-6) || turns.iter().all(|t| *t < -1e-6)) {
        return Err(bad("the corners must form a convex shape"));
    }
    Ok(q)
}

/// The rectangle the quad shows in perspective to a camera aimed at the centre of a `doc`-sized
/// image ([`quad_free_size`]).
fn free_size(q: &[[f64; 2]; 4], doc: Size) -> (f64, f64) {
    quad_free_size(q, [f64::from(doc.width) / 2.0, f64::from(doc.height) / 2.0])
}

/// The output size when none is given: the free size in whole pixels.
pub fn output_size(q: &[[f64; 2]; 4], doc: Size) -> (u32, u32) {
    let (w, h) = free_size(q, doc);
    ((w.round() as u32).max(1), (h.round() as u32).max(1))
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let q = quad(p)?;
    let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
    let side = |k: &str| match p.get(k) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|v| v.fract() == 0.0 && (1.0..=f64::from(MAX_NEW_DIMENSION)).contains(v))
            .map(Some)
            .ok_or_else(|| bad(format!("`{k}` must be a whole number of pixels from 1 to {MAX_NEW_DIMENSION}"))),
    };
    // One side alone keeps the free size's proportions.
    let (fw, fh) = free_size(&q, doc.size);
    let (w, h) = match (side("width")?, side("height")?) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, w * fh / fw),
        (None, Some(h)) => (h * fw / fh, h),
        (None, None) => (fw, fh),
    };
    let pixels = |k: &str, v: f64| {
        let v = v.round().max(1.0);
        if v > f64::from(MAX_NEW_DIMENSION) {
            return Err(bad(format!("the corners give a {k} over {MAX_NEW_DIMENSION} px; set `width` and `height`")));
        }
        Ok(v as u32)
    };
    let (w, h) = (pixels("width", w)?, pixels("height", h)?);
    let canvas = Rect::new(0, 0, w as i32, h as i32);
    crate::allocation::check_dense(canvas, doc.pixel_format().bytes_per_pixel() as u64, "Perspective Crop")?;
    let interp = match Interp::parse(p.get("interpolation").and_then(Value::as_str).unwrap_or("bicubic")).map_err(bad)? {
        Interp::Bilinear => Interp::BilinearAveraged,
        other => other,
    };
    // Output rectangle → quad, inverted: the image's quad onto the new canvas.
    let to_quad = Homography::rect_to_quad([0.0, 0.0, f64::from(w), f64::from(h)], q).ok_or_else(|| bad("the corners don't make a usable shape"))?;
    let hm = to_quad.inverse().ok_or_else(|| bad("the corners don't make a usable shape"))?;
    let bg = s.tools.background;
    s.edit("Perspective Crop", |doc, _| {
        // The canvas before the crop, whose edges the layers' edge pixels repeat.
        let old_canvas = doc.bounds();
        doc.size = Size::new(w, h);
        let fmt = doc.pixel_format();
        for l in doc.layers.iter_mut() {
            let background = l.name == "Background" && l.locks.position && matches!(l.content, LayerContent::Raster(_));
            if background && let Some(surf) = l.surface_mut() {
                let src = surf.content_bounds();
                let warped = photocraft_algo::transform::warp_surface_clipped(surf, src, &hm, interp, canvas, Some(old_canvas));
                let mut base = photocraft_raster::Surface::new(fmt);
                base.fill_rect(canvas, &photocraft_raster::from_rgba(&fmt, bg));
                crate::transform_cmds::composite_over(&mut base, &warped)?;
                base.prune();
                *surf = base;
                if let Some(m) = l.mask.as_mut() {
                    m.surface = crate::transform_cmds::warp_gray(&m.surface, &hm, interp);
                }
            } else {
                let locks = l.locks;
                l.locks.position = false;
                l.locks.all = false;
                crate::transform_cmds::transform_layer_in_canvas(l, &hm, None, interp, old_canvas)?;
                l.locks = locks;
            }
        }
        for ch in doc.channels.iter_mut().chain(doc.quick_mask.as_mut()) {
            ch.surface = crate::transform_cmds::warp_gray(&ch.surface, &hm, interp);
        }
        doc.selection = None;
        crate::canvas_geom::refresh(doc, crate::canvas_geom::Refresh::All)?;
        doc.guides = Default::default();
        crate::image_cmds::crop_to(doc, canvas)?;
        Ok(())
    })?;
    Ok(json!({ "width": w, "height": h }))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Perspective Crop",
        menu: &[],
        shortcut: None,
        params: r##"{"quad":[[x,y]×4] (clockwise from top-left),"width":px?,"height":px? (one alone keeps the proportions),"interpolation":"bicubic|bilinear|nearest"="bicubic"} → {width,height}"##,
        enabled: |s| s.active().map(|_| ()).ok_or_else(|| "no document open".into()),
        run,
        journal: true,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tilted_square_comes_out_square() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 200, "height": 160, "fill": "white"})).unwrap();
        // A red quadrilateral drawn in perspective.
        let q = [[40.0, 30.0], [160.0, 50.0], [150.0, 140.0], [50.0, 120.0]];
        s.execute("select.polygon", json!({"points": q})).ok();
        let r = s.execute("image.perspectiveCrop", json!({"quad": q})).unwrap();
        let (w, h) = (r["width"].as_u64().unwrap(), r["height"].as_u64().unwrap());
        assert_eq!((w, h), {
            let (a, b) = output_size(&q, Size::new(200, 160));
            (a as u64, b as u64)
        });
        let d = &s.active().unwrap().doc;
        assert_eq!((d.size.width as u64, d.size.height as u64), (w, h));
        assert!(s.undo());
        assert_eq!(s.active().unwrap().doc.size.width, 200);
        // Bad shapes are refused.
        assert!(s.execute("image.perspectiveCrop", json!({"quad": [[0, 0], [10, 10], [0, 10], [10, 0]]})).is_err());
        assert!(s.execute("image.perspectiveCrop", json!({"quad": [[0, 0], [10, 0]]})).is_err());
    }

    /// With no size given the canvas is the rectangle the quad shows in perspective, larger than
    /// this skewed quad's own edges (661 x 375 as their means).
    #[test]
    fn a_free_crop_takes_the_perspective_size() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 800, "height": 500, "fill": "white"})).unwrap();
        let q = [[100.0, 50.0], [700.0, 80.0], [760.0, 450.0], [40.0, 420.0]];
        let r = s.execute("image.perspectiveCrop", json!({"quad": q})).unwrap();
        let (w, h) = (r["width"].as_u64().unwrap(), r["height"].as_u64().unwrap());
        assert!(w.abs_diff(732) <= 1 && h.abs_diff(588) <= 1, "{w} x {h}, want 732 x 588 within 1 px");
    }

    /// With only a width or only a height, the other side follows the free size's proportions.
    #[test]
    fn one_side_alone_keeps_the_free_size_proportions() {
        let skewed = json!([[100, 50], [700, 80], [760, 450], [40, 420]]);
        let rectangle = json!([[100, 50], [700, 50], [700, 450], [100, 450]]);
        for (q, side, px, want, off) in [
            (&skewed, "width", 400, (400, 321), 1),
            (&skewed, "height", 300, (374, 300), 1),
            (&rectangle, "width", 300, (300, 200), 0),
            (&rectangle, "height", 100, (150, 100), 0),
        ] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 800, "height": 500, "fill": "white"})).unwrap();
            s.execute(CMD, json!({"quad": q, side: px})).unwrap();
            let size = s.active().unwrap().doc.size;
            assert!(size.width.abs_diff(want.0) <= off && size.height.abs_diff(want.1) <= off, "{side} {px}: {size:?}, want {want:?}");
        }
    }

    /// #7557: a quad low on a strongly converging photo (its horizon crosses the canvas, with the
    /// canvas centre beyond it) is cropped, not left blank in the background colour.
    #[test]
    fn a_quad_below_a_horizon_across_the_canvas_keeps_its_content() {
        use photocraft_color::{Color, ColorMode, SampleType};
        let doc = photocraft_doc::Document::with_background("red", Size::new(100, 100), ColorMode::Rgb, SampleType::U8, Color::rgb(1.0, 0.0, 0.0));
        let mut s = Session::new();
        s.add_document(doc, None);
        s.execute(CMD, json!({"quad": [[40, 70], [60, 70], [90, 95], [10, 95]], "width": 50, "height": 39})).unwrap();
        let px = s.active().unwrap().doc.layers[0].surface().unwrap().rgba(25, 20);
        assert_eq!(px, [1.0, 0.0, 0.0, 1.0]);
    }

    /// A 1 px line anywhere in the 4 px an output pixel covers counts for a quarter of it, on the
    /// Background and on other layers.
    #[test]
    fn a_bilinear_reduction_averages_the_pixels_it_covers() {
        use photocraft_color::{Color, ColorMode, SampleType};
        let gray = 64.0 / 255.0;
        for line in 0..16 {
            let mut doc = photocraft_doc::Document::with_background("line", Size::new(16, 16), ColorMode::Rgb, SampleType::U8, Color::rgb(gray, gray, gray));
            let background = doc.layers[0].surface_mut().unwrap();
            background.fill_rect(Rect::new(line, 0, line + 1, 16), &vec![1.0; background.channels()]);
            let copy = background.clone();
            let mut layer = photocraft_doc::Layer::raster("Layer 1", copy.format());
            *layer.surface_mut().unwrap() = copy;
            doc.layers.push(layer);
            let mut s = Session::new();
            s.add_document(doc, None);
            s.execute(CMD, json!({"quad": [[0, 0], [16, 0], [16, 16], [0, 16]], "width": 4, "height": 4, "interpolation": "bilinear"})).unwrap();
            for layer in &s.active().unwrap().doc.layers {
                for x in 0..4 {
                    let want = if x == line / 4 { 112.0 } else { 64.0 };
                    let px = layer.surface().unwrap().rgba(x, 1);
                    assert!((px[0] * 255.0 - want).abs() <= 1.0 && px[3] == 1.0, "{} line {line}, column {x}: {px:?}", layer.name);
                }
            }
        }
    }

    /// Crops a 256 x 256 document, `paint` in grey 64 on an opaque layer over a grey 64 Background,
    /// and gives both layers' pixels.
    fn crop_grey(paint: Rect, quad: [[f64; 2]; 4], w: u32, h: u32) -> [photocraft_raster::Surface; 2] {
        use photocraft_color::{Color, ColorMode, SampleType};
        let grey = 64.0 / 255.0;
        let mut doc = photocraft_doc::Document::with_background("grey", Size::new(256, 256), ColorMode::Rgb, SampleType::U8, Color::rgb(grey, grey, grey));
        let mut layer = photocraft_doc::Layer::raster("Paint", doc.pixel_format());
        layer.surface_mut().unwrap().fill_rect(paint, &photocraft_raster::from_rgba(&doc.pixel_format(), [grey, grey, grey, 1.0]));
        doc.layers.push(layer);
        let mut s = Session::new();
        s.add_document(doc, None);
        s.execute(CMD, json!({"quad": quad, "width": w, "height": h})).unwrap();
        [0, 1].map(|i| s.active().unwrap().doc.layers[i].surface().unwrap().clone())
    }

    fn rgba8(s: &photocraft_raster::Surface, x: i32, y: i32) -> [u32; 4] {
        s.rgba(x, y).map(|v| (v * 255.0).round() as u32)
    }

    const CANVAS: [[f64; 2]; 4] = [[0.0, 0.0], [256.0, 0.0], [256.0, 256.0], [0.0, 256.0]];
    const PAST_CANVAS: [[f64; 2]; 4] = [[-64.0, -64.0], [320.0, -64.0], [320.0, 320.0], [-64.0, 320.0]];

    /// A quad on the canvas edges leaves nothing outside the image, so no pixel loses colour or
    /// opacity, whatever the reduction.
    #[test]
    fn a_crop_up_to_the_canvas_edges_keeps_their_colour_and_opacity() {
        let three_edges = [[0.0, 0.0], [256.0, 0.0], [256.0, 192.0], [0.0, 192.0]];
        let inside = [[8.0, 8.0], [248.0, 8.0], [248.0, 248.0], [8.0, 248.0]];
        let mid_edges = [[0.0, 128.0], [128.0, 0.0], [256.0, 128.0], [128.0, 256.0]];
        for (quad, w, h) in
            [(CANVAS, 64, 64), (CANVAS, 128, 128), (CANVAS, 256, 256), (CANVAS, 512, 512), (three_edges, 64, 48), (inside, 64, 64), (mid_edges, 64, 64)]
        {
            for (surf, layer) in crop_grey(Rect::new(0, 0, 256, 256), quad, w, h).iter().zip(["Background", "Paint"]) {
                for (x, y) in (0..h as i32).flat_map(|y| (0..w as i32).map(move |x| (x, y))) {
                    assert_eq!(rgba8(surf, x, y), [64, 64, 64, 255], "{layer}, {quad:?} to {w} x {h}, at ({x}, {y})");
                }
            }
        }
    }

    /// Past the canvas the background colour shows on the Background and nothing on a layer.
    #[test]
    fn a_crop_past_the_canvas_edges_is_empty_there() {
        let [background, paint] = crop_grey(Rect::new(0, 0, 256, 256), PAST_CANVAS, 64, 64);
        assert_eq!([rgba8(&background, 0, 0), rgba8(&background, 16, 16)], [[255; 4], [64, 64, 64, 255]]);
        assert_eq!([rgba8(&paint, 0, 0), rgba8(&paint, 16, 16)], [[0; 4], [64, 64, 64, 255]]);
    }

    /// A layer that reaches past the canvas ends at its own edge, which fades instead of repeating.
    #[test]
    fn a_layer_past_the_canvas_keeps_its_own_faded_edge() {
        let [_, paint] = crop_grey(Rect::new(-64, -64, 320, 320), PAST_CANVAS, 64, 64);
        for i in 0..64 {
            for (x, y) in [(i, 0), (i, 63), (0, i), (63, i)] {
                assert!(rgba8(&paint, x, y)[3] < 255, "({x}, {y}): {:?}", rgba8(&paint, x, y));
            }
        }
        assert_eq!(rgba8(&paint, 32, 32), [64, 64, 64, 255]);
    }

    /// A size that is not a whole number of pixels within the canvas limit, or one past the dense
    /// working-memory budget (given or worked out from the corners), is refused before the document
    /// changes.
    #[test]
    fn oversized_or_invalid_output_sizes_are_refused_without_changing_the_document() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 200, "height": 160, "background": "white"})).unwrap();
        let rev = s.active().unwrap().revision;
        let q = json!([[40, 30], [160, 50], [150, 140], [50, 120]]);
        for (k, v) in [("width", json!(300_001)), ("height", json!(0)), ("width", json!(64.5)), ("width", json!("64"))] {
            assert!(s.execute(CMD, json!({"quad": q, k: v})).is_err(), "{k}: {v}");
        }
        let err = s.execute(CMD, json!({"quad": q, "width": 300_000, "height": 300_000})).unwrap_err().to_string();
        assert!(err.contains("working memory"), "{err}");
        let wide = json!([[-900_000, -10], [900_000, -10], [900_000, 10], [-900_000, 10]]);
        let err = s.execute(CMD, json!({"quad": wide})).unwrap_err().to_string();
        assert!(err.contains("the corners give a width over"), "{err}");
        assert_eq!(s.active().unwrap().revision, rev);
        assert_eq!(s.active().unwrap().doc.size, Size::new(200, 160));
    }
}
