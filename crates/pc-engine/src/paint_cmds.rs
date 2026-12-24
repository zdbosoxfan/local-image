//! Paint helpers: Paint Bucket and Gradient tool.

use photocraft_algo::paint::{GradientShape, bucket_fill_src, paint_gradient};
use serde_json::{Value, json};

use crate::channel_cmds::{Target, target_of};
use crate::commands::{CommandSpec, blend_from_str, color_param, parse_color};
use crate::linear_light::{Tones, picked_surface};
use crate::presets::gradients;
use crate::{EngineError, Result, Session};

fn f(p: &Value, k: &str, d: f32) -> f32 {
    p.get(k).and_then(Value::as_f64).map_or(d, |v| v as f32)
}
fn b(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}
/// The `colors` list of a gradient, evenly spaced; a malformed entry is refused.
fn spaced_colors(cmd: &str, colors: &[Value]) -> Result<Vec<(f32, [f32; 4])>> {
    let n = colors.len();
    colors
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let c = parse_color(c).ok_or_else(|| EngineError::BadParams { cmd: cmd.into(), msg: format!("bad colour in `colors`: {c}") })?;
            Ok((if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 }, c))
        })
        .collect()
}
fn point(p: &Value, k: &str) -> Option<(f32, f32)> {
    let a = p.get(k)?.as_array()?;
    Some((a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32))
}

fn bucket(s: &mut Session, p: &Value) -> Result<Value> {
    let c = crate::linear_light::paint_color(s, p, color_param("paint.bucket", p, "color", s.tools.foreground)?);
    let (x, y) = (f(p, "x", 0.0).floor() as i32, f(p, "y", 0.0).floor() as i32);
    let (tol, contiguous, aa, opacity) = (f(p, "tolerance", 32.0), b(p, "contiguous", true), b(p, "antiAlias", true), f(p, "opacity", 100.0) / 100.0);
    // Fill source: foreground colour (default) or a pattern (the Paint Bucket "Fill" dropdown).
    let source = p.get("contents").or_else(|| p.get("source")).and_then(Value::as_str).unwrap_or("foreground");
    let pattern = if source == "pattern" {
        let pat = crate::pattern_cmds::resolve_param(s, "paint.bucket", p)?;
        let tile = photocraft_compose::pattern::Tile::new(&pat)
            .ok_or_else(|| EngineError::BadParams { cmd: "paint.bucket".into(), msg: "the pattern is empty or too large to paint".into() })?;
        let (scale, angle, _, phase) = crate::pattern_cmds::placement(p);
        Some((tile, scale, angle, phase))
    } else {
        None
    };
    let filled = s.edit("Paint Bucket", |doc, active| {
        let area = doc.bounds();
        let sel = doc.selection.clone();
        let tones = Tones::picked_target(doc, p);
        let (surf, _) = crate::channel_cmds::target_surface(doc, *active, p)?;
        let img = picked_surface(tones.as_ref(), surf, area);
        let ok = if let Some((tile, scale, angle, phase)) = &pattern {
            // Render the pattern over the canvas once, then sample it at each filled pixel.
            let place = photocraft_compose::pattern::Placement::new(photocraft_geom::Rect::EMPTY, false, *phase, *scale, *angle);
            let rendered = photocraft_compose::pattern::render(tile, &place, area);
            let w = area.width() as usize;
            bucket_fill_src(surf, img, area, (x, y), tol, contiguous, aa, opacity, sel.as_ref(), |px, py| {
                rendered[(py - area.y0) as usize * w + (px - area.x0) as usize]
            })
        } else {
            bucket_fill_src(surf, img, area, (x, y), tol, contiguous, aa, opacity, sel.as_ref(), |_, _| c)
        };
        surf.prune();
        Ok(ok)
    })?;
    Ok(json!({ "filled": filled }))
}

/// Photoshop's alert for a Classic gradient in an Indexed Color document.
const GRADIENT_INDEXED_ERROR: &str =
    "Could not use the gradient tool because it does not work with Indexed Color images (convert image to RGB Color mode to edit).";

fn gradient(s: &mut Session, p: &Value) -> Result<Value> {
    // Only pixels are refused: a mask, alpha channel or Quick Mask takes the gradient.
    if target_of(p) == Target::Pixels && s.active().is_some_and(|st| st.doc.mode == photocraft_color::ColorMode::Indexed) {
        return Err(EngineError::Other(GRADIENT_INDEXED_ERROR.into()));
    }
    let method = crate::gradient_fill_cmds::method_param("paint.gradient", p)?.unwrap_or_default();
    let from = point(p, "from").ok_or_else(|| EngineError::BadParams { cmd: "paint.gradient".into(), msg: "missing from".into() })?;
    let to = point(p, "to").ok_or_else(|| EngineError::BadParams { cmd: "paint.gradient".into(), msg: "missing to".into() })?;
    let shape = match p.get("style").and_then(Value::as_str).unwrap_or("linear") {
        "radial" => GradientShape::Radial,
        "angle" => GradientShape::Angle,
        "reflected" => GradientShape::Reflected,
        "diamond" => GradientShape::Diamond,
        _ => GradientShape::Linear,
    };
    let (fg, bg) = (s.tools.foreground, s.tools.background);
    // A preset (`gradient`), explicit `stops`, or the current gradient (Gradients panel); the
    // shorthand `colors` list spaces its colours evenly. Explicit `transparency` applies to all.
    let stops: Vec<(f32, [f32; 4])> = if method == photocraft_doc::GradientMethod::Perceptual {
        perceptual_stops(s, p)?
    } else {
        match gradients::tool_stops(s, p)? {
            Some(st) => st,
            None => {
                let cs = match p.get("colors").and_then(Value::as_array) {
                    Some(a) => spaced_colors("paint.gradient", a)?,
                    None => vec![(0.0, fg), (1.0, bg)],
                };
                let cs = cs.into_iter().map(|(t, c)| (t, crate::linear_light::paint_color(s, p, c))).collect();
                gradients::apply_opacity(cs, &gradients::transparency_param(p, "paint.gradient")?.unwrap_or_default())
            }
        }
    };
    let reverse = b(p, "reverse", false);
    let opacity = f(p, "opacity", 100.0) / 100.0;
    let blend = p.get("mode").and_then(Value::as_str).and_then(blend_from_str).unwrap_or(photocraft_color::BlendMode::Normal);
    // Photoshop dithers gradients by default (reduces banding). In linear light an 8-bit step is
    // visible grain in the shadows.
    let linear = target_of(p) == Target::Pixels && s.active().is_some_and(|st| crate::linear_light::holds_linear_light(&st.doc));
    let dither = b(p, "dither", true) && !linear;
    s.edit("Gradient", |doc, active| {
        let sel = doc.selection.clone();
        let area = sel.as_ref().map(|m| m.content_bounds()).filter(|r| !r.is_empty()).unwrap_or_else(|| doc.bounds()).intersect(&doc.bounds());
        let (surf, _) = crate::channel_cmds::target_surface(doc, *active, p)?;
        paint_gradient(surf, area, from, to, shape, &stops, reverse, opacity, blend, dither, sel.as_ref());
        Ok(())
    })?;
    Ok(Value::Null)
}

fn perceptual_stops(s: &Session, p: &Value) -> Result<Vec<(f32, [f32; 4])>> {
    use photocraft_doc::GradientMethod;
    use photocraft_vector::gradient_method::{MAX_EXPANDED_STOPS, hard_stop_samples, refine_samples, sample_limits, sample_stops};
    const CMD: &str = "paint.gradient";
    // Leave room for both endpoints in the shared expansion budget.
    const MAX_SOURCE_STOPS: usize = MAX_EXPANDED_STOPS - 2;
    let bad = |msg: &str| EngineError::BadParams { cmd: CMD.into(), msg: msg.into() };
    let check_source = |colors: usize, opacity: usize| {
        if colors.saturating_add(opacity) > MAX_SOURCE_STOPS {
            Err(bad(&format!("too many gradient source stops (max {MAX_SOURCE_STOPS} colour and opacity stops combined)")))
        } else {
            Ok(())
        }
    };
    let requested_opacity = p.get("transparency").and_then(Value::as_array);
    let opacity_count = requested_opacity.map_or(0, Vec::len);
    let prepare_preset = |preset: &gradients::GradientPreset| {
        let colors = if preset.stops.is_empty() { 2 } else { preset.stops.len() };
        check_source(colors, preset.opacity.len())?;
        if let Some(opacity) = requested_opacity {
            check_source(colors, opacity.len())?;
        }
        preset.clone().with_transparency(p, CMD)
    };
    let (fg, bg) = (s.tools.foreground, s.tools.background);
    let (stops, opacity) = if let Some(colors) = p.get("colors").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        check_source(colors.len(), opacity_count)?;
        let opacity = gradients::transparency_param(p, CMD)?.unwrap_or_default();
        (spaced_colors(CMD, colors)?, opacity)
    } else {
        let preset = match gradients::tool_preset(s, p)? {
            Some(preset) => prepare_preset(preset)?,
            None => {
                let colors = p.get("stops").and_then(Value::as_array).map_or(0, Vec::len);
                check_source(colors, opacity_count)?;
                gradients::GradientPreset::from_params("Custom", p, CMD)?
            }
        };
        let (colors, opacity) = preset.fill_stops(fg, bg);
        (
            colors
                .into_iter()
                .map(|(t, c)| {
                    let rgb = c.to_rgb();
                    (t, [rgb[0], rgb[1], rgb[2], c.alpha])
                })
                .collect::<Vec<_>>(),
            opacity,
        )
    };
    let stops: Vec<_> = stops.into_iter().map(|(t, c)| (t, crate::linear_light::paint_color(s, p, c))).collect();
    if stops.iter().any(|(t, c)| !t.is_finite() || c.iter().any(|v| !v.is_finite())) {
        return Err(bad("gradient positions and colours must be finite"));
    }
    let mut positions = vec![0.0_f32, 1.0];
    positions.extend(stops.iter().map(|s| s.0));
    positions.extend(opacity.iter().map(|s| s.0));
    let hard = stops
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0)
        .map(|pair| pair[0].0)
        .chain(opacity.windows(2).filter(|pair| pair[0].0 == pair[1].0).map(|pair| pair[0].0));
    let samples = hard_stop_samples(positions, hard);
    let at = |t: f32, side: i8| {
        if side == 0 {
            sample_stops(GradientMethod::Perceptual, &stops, &[], &opacity, t)
        } else {
            let (left, right) = sample_limits(GradientMethod::Perceptual, &stops, &[], &opacity, t);
            if side < 0 { left } else { right }
        }
    };
    Ok(refine_samples(samples, at).map_err(bad)?.into_iter().map(|(t, side)| (t, at(t, side))).collect())
}

/// Paint helper command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "paint.bucket",
            label: "Paint Bucket",
            menu: &[],
            shortcut: None,
            params: r##"{"x":px,"y":px,"tolerance":0..255=32,"contiguous":bool=true,"antiAlias":bool=true,"contents":"foreground|pattern"="foreground","color":"#rrggbb"=foreground,"pattern":id|name (contents=pattern),"scale":%=100,"angle":deg,"opacity":1..100=100,"target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target}"##,
            enabled: crate::commands::has_paintable,
            run: bucket,
            journal: true,
        },
        CommandSpec {
            id: "paint.gradient",
            label: "Gradient",
            menu: &[],
            shortcut: None,
            params: r##"{"from":[x,y],"to":[x,y],"method":"classic|perceptual"?,"style":"linear|radial|angle|reflected|diamond"="linear","colors":["#rrggbb",…]? (evenly spaced),"gradient":preset name?,"stops":[[t,"#rrggbb"|"foreground"|"background"],…]?,"transparency":[[t,0..100],…]? (default: the current gradient, see gradient.presets.select),"reverse":bool=false,"dither":bool=true,"opacity":1..100=100,"mode":"normal|multiply|…"="normal","target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target}"##,
            enabled: crate::commands::has_paintable,
            run: gradient,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::{Color, ColorMode, SampleType};
    use photocraft_doc::{ColorTable, Document, Size};
    use photocraft_geom::Rect;

    fn session() -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 20, "height": 10})).unwrap();
        s
    }

    fn px(s: &Session, x: i32, y: i32) -> Vec<f32> {
        let d = s.active().unwrap();
        d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().pixel(x, y)
    }

    #[test]
    fn bucket_fill_contiguous() {
        let mut s = session();
        s.edit("wall", |doc, _| {
            doc.layers[0].surface_mut().unwrap().fill_rect(Rect::new(10, 0, 11, 10), &[0.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("paint.bucket", json!({"x": 2, "y": 2, "color": "#ff0000", "antiAlias": false})).unwrap();
        assert_eq!(px(&s, 5, 5), vec![1.0, 0.0, 0.0, 1.0]);
        assert_eq!(px(&s, 15, 5), vec![1.0, 1.0, 1.0, 1.0]);
        s.execute("paint.bucket", json!({"x": 2, "y": 2, "color": "#0000ff", "contiguous": false, "antiAlias": false, "tolerance": 0})).unwrap();
        assert_eq!(px(&s, 5, 5), vec![0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn bucket_fills_with_a_pattern() {
        // Paint Bucket with contents="pattern" flood-fills the region with a pattern, not a colour.
        let mut s = session();
        s.edit("wall", |doc, _| {
            doc.layers[0].surface_mut().unwrap().fill_rect(Rect::new(10, 0, 11, 10), &[0.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("paint.bucket", json!({"x": 2, "y": 2, "contents": "pattern", "pattern": "Diagonal Lines", "antiAlias": false, "tolerance": 0})).unwrap();
        // The filled region (left of the wall) now carries the pattern's light/dark variation,
        // while the wall and the region past it are untouched.
        let left: Vec<[f32; 4]> = (0..10)
            .map(|x| {
                let p = px(&s, x, 0);
                [p[0], p[1], p[2], p[3]]
            })
            .collect();
        assert!(left.iter().any(|p| p[0] < 0.3) && left.iter().any(|p| p[0] > 0.9), "pattern varies in the fill: {left:?}");
        assert_eq!(px(&s, 15, 5), vec![1.0, 1.0, 1.0, 1.0], "region past the wall untouched");
    }

    #[test]
    fn gradient_tool_with_selection_and_reverse() {
        let mut s = session();
        s.execute("paint.gradient", json!({"from": [0, 0], "to": [20, 0], "colors": ["#000000", "#ffffff"]})).unwrap();
        assert!(px(&s, 0, 5)[0] < 0.05 && px(&s, 19, 5)[0] > 0.95);
        s.execute("paint.gradient", json!({"from": [0, 0], "to": [20, 0], "colors": ["#000000", "#ffffff"], "reverse": true})).unwrap();
        assert!(px(&s, 0, 5)[0] > 0.95);
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 5, "height": 10})).unwrap();
        s.execute("paint.gradient", json!({"from": [0, 0], "to": [0, 10], "colors": ["#ff0000"]})).unwrap();
        assert_eq!(px(&s, 2, 5)[..3], [1.0, 0.0, 0.0]);
        assert!(px(&s, 10, 5)[1] > 0.4, "outside the selection untouched");
        assert!(s.execute("paint.gradient", json!({"from": [0, 0]})).is_err());
    }

    #[test]
    fn gradient_dither_breaks_banding() {
        // A flat gradient (same colour both ends) is perfectly smooth with dither off, and gains
        // per-pixel noise with dither on (which breaks 8-bit banding).
        let run = |dither: bool| {
            let mut s = session();
            s.execute("paint.gradient", json!({"from": [0, 0], "to": [19, 0], "colors": [[0.5, 0.5, 0.5, 1.0], [0.5, 0.5, 0.5, 1.0]], "dither": dither}))
                .unwrap();
            (0..19).map(|x| px(&s, x, 5)[0]).collect::<Vec<f32>>()
        };
        let smooth = run(false);
        assert!(smooth.iter().all(|&v| v == smooth[0]), "no dither: perfectly flat");
        let noisy = run(true);
        assert!(noisy.windows(2).any(|w| w[0] != w[1]), "dither: per-pixel variation");
    }

    /// A white 64 x 32 Indexed Color document with a black and white palette.
    fn indexed_session() -> Session {
        let mut s = Session::new();
        let mut doc = Document::with_background("idx", Size::new(64, 32), ColorMode::Indexed, SampleType::U8, Color::WHITE);
        doc.color_table = Some(ColorTable { colors: vec![[0, 0, 0], [255, 255, 255]], transparent: None });
        s.add_document(doc, None);
        s
    }

    #[test]
    fn gradient_refuses_indexed_before_param_validation_and_leaves_the_document_unchanged() {
        let mut s = indexed_session();
        let before = s.active().unwrap().doc.clone();
        let steps = s.active().unwrap().history.past_len();
        // The refusal comes before the missing `from` and `to` are reported.
        for params in [json!({}), json!({"from": [0, 16], "to": [64, 16], "colors": ["#000000", "#ffffff"]})] {
            let err = s.execute("paint.gradient", params.clone()).unwrap_err().to_string();
            assert_eq!(err, GRADIENT_INDEXED_ERROR, "{params}");
        }
        let st = s.active().unwrap();
        assert_eq!(st.doc.layers[0].surface(), before.layers[0].surface(), "no pixels written");
        assert_eq!(st.history.past_len(), steps, "no History state added");
    }

    #[test]
    fn a_mask_target_in_an_indexed_document_takes_the_gradient() {
        let mut s = indexed_session();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("layer.layerMask.revealAll", json!({})).unwrap();
        let steps = s.active().unwrap().history.past_len();
        let params = json!({"from": [0, 16], "to": [64, 16], "colors": ["#000000", "#ffffff"], "dither": false, "target": "mask"});
        s.execute("paint.gradient", params).unwrap();
        assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "one History state");
    }

    #[test]
    fn gradient_paints_in_every_other_colour_mode() {
        for mode in [ColorMode::Rgb, ColorMode::Grayscale, ColorMode::Cmyk, ColorMode::Lab, ColorMode::Bitmap, ColorMode::Duotone, ColorMode::Multichannel] {
            let mut s = Session::new();
            s.add_document(Document::with_background("t", Size::new(32, 16), mode, SampleType::U8, Color::WHITE), None);
            let steps = s.active().unwrap().history.past_len();
            s.execute("paint.gradient", json!({"from": [0, 8], "to": [32, 8], "colors": ["#000000", "#ffffff"]})).unwrap_or_else(|e| panic!("{mode:?}: {e}"));
            assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "{mode:?}: painted one History state");
        }
        // Incomplete params in an RGB document still fail on the missing params.
        let err = session().execute("paint.gradient", json!({})).unwrap_err().to_string();
        assert_eq!(err, "invalid parameters for `paint.gradient`: missing from");
    }
}
