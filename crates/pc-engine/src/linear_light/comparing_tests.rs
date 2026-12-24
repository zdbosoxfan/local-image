//! Tools that compare colours find in linear light what they find in the same picture at 8 bits.
use super::*;

const SIDE: u32 = 48;

fn select_disc(s: &mut Session, centre: [f64; 2], radius: [f64; 2]) {
    let angles = (0..32).map(|i| f64::from(i) * std::f64::consts::TAU / 32.0);
    let points: Vec<_> = angles.map(|a| [centre[0] + radius[0] * a.cos(), centre[1] + radius[1] * a.sin()]).collect();
    s.execute("select.lasso", json!({"points": points, "antiAlias": false})).unwrap();
}

/// A 48 px picture at 8 bits (`depth` 8) or converted to 32: a ramp from black to white with a red
/// disc on it.
fn picture(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": SIDE, "height": SIDE, "background": "white"})).unwrap();
    s.execute("paint.gradient", json!({"from": [0, 0], "to": [SIDE, 0], "colors": ["#000000", "#ffffff"], "dither": false})).unwrap();
    select_disc(&mut s, [24.0, 24.0], [10.0, 10.0]);
    s.execute("edit.fill", json!({"color": "#a02818"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    if depth == 32 {
        s.execute("image.mode.bits32", json!({})).unwrap();
        assert!(holds_linear_light(&s.active().unwrap().doc));
    }
    s
}

fn selection(s: &Session) -> Vec<f32> {
    let doc = &s.active().unwrap().doc;
    photocraft_algo::selection::mask_from_surface(doc.selection.as_ref(), doc.bounds())
}

/// Asserts that `read` finds the same in both pictures after `run`, and something but not all.
fn same_at_both_depths(what: &str, run: impl Fn(&mut Session), read: impl Fn(&Session) -> Vec<f32>) {
    let [at8, at32] = [8, 32].map(|depth| {
        let mut s = picture(depth);
        run(&mut s);
        read(&s)
    });
    assert!(at8.iter().any(|v| *v > 0.5) && at8.iter().any(|v| *v < 0.5), "{what} finds a part of the picture");
    let off = at8.iter().zip(&at32).filter(|(a, b)| (**a - **b).abs() > 0.02).count();
    assert_eq!(off, 0, "{what}: that many of {} pixels differ at 32 bits", at8.len());
}

#[test]
fn colour_selections_match() {
    let cases = [
        ("select.colorRange", json!({"color": "#808080", "fuzziness": 60})),
        ("select.colorRange", json!({"colors": ["#404040", "#a02818"], "fuzziness": 40})),
        ("select.colorRange", json!({"points": [[10, 4]], "subtractPoints": [[17, 4]], "fuzziness": 40})),
        ("select.colorRange", json!({"select": "shadows"})),
        ("select.colorRange", json!({"select": "midtones"})),
        ("select.colorRange", json!({"select": "reds", "sampleAllLayers": false})),
    ];
    for (cmd, params) in cases {
        same_at_both_depths(&format!("{cmd} {params}"), |s| drop(s.execute(cmd, params.clone()).unwrap()), selection);
    }
}

#[test]
fn colour_range_of_the_foreground_colour_matches() {
    let run = |s: &mut Session| {
        s.execute("tools.setColors", json!({"foreground": "#707070"})).unwrap();
        s.execute("select.colorRange", json!({})).unwrap();
    };
    same_at_both_depths("Color Range", run, selection);
}

#[test]
fn grow_and_similar_match() {
    for cmd in ["select.grow", "select.similar"] {
        let run = |s: &mut Session| {
            s.execute("select.rect", json!({"x": 8, "y": 2, "width": 3, "height": 3})).unwrap();
            s.execute(cmd, json!({"tolerance": 20})).unwrap();
        };
        same_at_both_depths(cmd, run, selection);
    }
}

#[test]
fn the_classical_selections_match() {
    let cases = [
        ("select.quick", json!({"points": [[20, 24], [28, 24]], "size": 6, "subjectAssist": false})),
        ("select.object", json!({"rect": [10, 10, 28, 28]})),
        ("select.subject", json!({"engine": "classic"})),
        ("select.focusArea", json!({})),
    ];
    for (cmd, params) in cases {
        same_at_both_depths(cmd, |s| drop(s.execute(cmd, params.clone()).unwrap()), selection);
    }
}

/// The samplers all these selections read.
#[test]
fn the_selection_samplers_read_encoded_colours() {
    let s = picture(32);
    let state = s.active().unwrap();
    let want = picture(8);
    let want = photocraft_compose::flatten(&want.active().unwrap().doc).px;
    for all_layers in [false, true] {
        let got = crate::smartselect_cmds::with_doc_sampler(&state.doc, state.active_layer, all_layers, |sampler, doc| sampler.rgba(doc.bounds()));
        let off = got.iter().zip(&want).map(|(g, w)| g.iter().zip(w).map(|(g, w)| (g - w).abs()).fold(0.0, f32::max)).fold(0.0, f32::max);
        assert!(off < 1e-3, "off by {off}, all layers: {all_layers}");
    }
}

#[test]
fn a_sky_and_the_objects_of_a_layer_match() {
    let scene = |depth: u32| {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 96, "height": 96, "background": "#203018"})).unwrap();
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 96, "height": 50})).unwrap();
        s.execute("paint.gradient", json!({"from": [0, 0], "to": [0, 50], "colors": ["#1c3a66", "#5a7898"], "dither": false})).unwrap();
        select_disc(&mut s, [48.0, 60.0], [14.0, 20.0]);
        s.execute("edit.fill", json!({"color": "#803020"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        if depth == 32 {
            s.execute("image.mode.bits32", json!({})).unwrap();
        }
        s
    };
    let sky = [8, 32].map(|depth| {
        let mut s = scene(depth);
        s.execute("select.sky", json!({"engine": "classic"})).unwrap();
        selection(&s)
    });
    let masked = [8, 32].map(|depth| {
        let mut s = scene(depth);
        s.execute("layer.maskAllObjects", json!({})).unwrap();
        let doc = &s.active().unwrap().doc;
        photocraft_algo::selection::mask_from_surface(doc.layers[0].mask.as_ref().map(|m| &m.surface), doc.bounds())
    });
    for (what, [at8, at32]) in [("the sky", sky), ("the objects", masked)] {
        assert!(at8.iter().any(|v| *v > 0.5), "{what} is found at 8 bits");
        let off = at8.iter().zip(&at32).filter(|(a, b)| (**a - **b).abs() > 0.05).count();
        assert_eq!(off, 0, "{what}: that many pixels differ at 32 bits");
    }
}

/// 1 for the pixels `run` left as they were, by the colour a picker shows.
fn untouched(s: &Session) -> Vec<f32> {
    let doc = &s.active().unwrap().doc;
    let before = picture(8);
    let before = picked_rgba8(&before.active().unwrap().doc, None, doc.bounds());
    let now = picked_rgba8(doc, None, doc.bounds());
    now.iter().zip(before).map(|(n, b)| f32::from(u8::from(n.iter().zip(b).all(|(n, b)| n.abs_diff(b) <= 1)))).collect()
}

#[test]
fn the_paint_bucket_fills_the_same_pixels() {
    for contents in [json!({"color": "#20c040"}), json!({"contents": "pattern", "pattern": "Bricks"})] {
        let run = |s: &mut Session| {
            let mut params = json!({"x": 10, "y": 4, "tolerance": 24, "antiAlias": false});
            params.as_object_mut().unwrap().extend(contents.as_object().unwrap().clone());
            s.execute("paint.bucket", params).unwrap();
        };
        same_at_both_depths(&format!("Paint Bucket {contents}"), run, untouched);
    }
}

#[test]
fn replace_color_changes_the_same_pixels() {
    let params = json!({"color": "#606060", "fuzziness": 40, "lightness": 100});
    same_at_both_depths("Replace Color", |s| drop(s.execute("image.adjustments.replaceColor", params.clone()).unwrap()), untouched);
}

#[test]
fn color_replacement_changes_the_same_pixels() {
    for sampling in ["once", "backgroundSwatch"] {
        let run = |s: &mut Session| {
            s.execute("tools.setColors", json!({"background": "#404040"})).unwrap();
            let params =
                json!({"points": [[10, 6]], "size": 200, "hardness": 1, "sampling": sampling, "tolerance": 12, "color": "#0000ff", "antiAlias": false});
            s.execute("paint.colorReplacement", params).unwrap();
        };
        same_at_both_depths(&format!("Color Replacement, {sampling}"), run, untouched);
    }
}

#[test]
fn the_background_eraser_erases_as_much() {
    let alpha = |s: &Session| photocraft_compose::flatten(&s.active().unwrap().doc).px.iter().map(|p| p[3]).collect();
    for (sampling, protect) in [("once", false), ("backgroundSwatch", false), ("once", true)] {
        let run = |s: &mut Session| {
            s.execute("tools.setColors", json!({"background": "#404040", "foreground": "#707070"})).unwrap();
            let params = json!({"points": [[10, 6]], "size": 24, "hardness": 1, "sampling": sampling, "tolerance": 20, "protectForegroundColor": protect});
            s.execute("paint.backgroundEraser", params).unwrap();
        };
        same_at_both_depths(&format!("Background Eraser, {sampling}, protect {protect}"), run, alpha);
    }
}

#[test]
fn trim_cuts_the_same_edge() {
    let width = |s: &Session| vec![s.active().unwrap().doc.size.width as f32, 0.0];
    same_at_both_depths("Trim", |s| drop(s.execute("image.trim", json!({"basedOn": "topLeft"})).unwrap()), width);
}

#[test]
fn the_pencil_erases_from_the_same_pixels() {
    let run = |s: &mut Session| {
        s.execute("tools.setColors", json!({"foreground": "#000000", "background": "#ffffff"})).unwrap();
        s.execute("paint.pencil", json!({"points": [[1.5, 6]], "size": 8, "autoErase": true})).unwrap();
    };
    let black = |s: &Session| photocraft_compose::flatten(&s.active().unwrap().doc).px.iter().map(|p| f32::from(p[0] < 1e-4)).collect();
    same_at_both_depths("Auto Erase", run, black);
}

#[test]
fn a_brush_defined_from_a_selection_paints_as_much() {
    let tip = |s: &Session| match &s.tools.brush.tip {
        photocraft_paint::TipShape::Sampled(tip) => tip.to_f32(),
        other => panic!("not a sampled tip: {other:?}"),
    };
    let run = |s: &mut Session| {
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 40, "height": 20, "antiAlias": false})).unwrap();
        s.execute("brush.defineFromSelection", json!({"name": "Ramp"})).unwrap();
    };
    same_at_both_depths("Define Brush", run, tip);
}
