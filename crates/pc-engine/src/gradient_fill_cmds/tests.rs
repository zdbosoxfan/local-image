use super::*;
use crate::Session;

fn session(depth: u32, background: &str) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 48, "height": 32, "depth": depth, "background": background})).unwrap();
    s
}

fn active_fill(s: &Session) -> Fill {
    let d = s.active().unwrap();
    match &d.doc.layer(d.active_layer.unwrap()).unwrap().content {
        LayerContent::Fill(f) => f.clone(),
        other => panic!("not a fill layer: {}", other.kind_name()),
    }
}

fn layer_count(s: &Session) -> usize {
    s.active().unwrap().doc.layers.len()
}

const STYLES: [&str; 5] = ["linear", "radial", "angle", "reflected", "diamond"];

#[test]
fn create_makes_a_canvas_aligned_fill_layer_with_the_drag_as_handles() {
    let mut s = session(8, "white");
    let r = s
        .execute(
            CREATE,
            json!({"from": [14, 16], "to": [34, 8], "style": "radial", "stops": [[0, "#ff0000"], [1, "#0000ff"]], "opacity": 50, "mode": "multiply"}),
        )
        .unwrap();
    assert_eq!(layer_count(&s), 2);
    let d = s.active().unwrap();
    let l = d.doc.layer(LayerId(r["layer"].as_u64().unwrap())).unwrap();
    assert_eq!(d.active_layer, Some(l.id));
    assert!(l.mask.is_none(), "no selection, no mask");
    assert_eq!(l.opacity, 0.5);
    assert_eq!(l.blend, photocraft_color::BlendMode::Multiply);
    let Fill::Gradient { style, align, dither, .. } = active_fill(&s) else { panic!() };
    assert_eq!(style, GradientStyle::Radial);
    assert!(!align && dither);
    let g = s.execute(GET, json!({})).unwrap();
    let (from, to) = (g["from"].as_array().unwrap(), g["to"].as_array().unwrap());
    for (v, want) in from.iter().chain(to).zip([14.0, 16.0, 34.0, 8.0]) {
        assert!((v.as_f64().unwrap() - want).abs() < 1e-3, "{g}");
    }
    // One undo step removes the layer.
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(layer_count(&s), 1);
}

#[test]
fn create_masks_the_layer_with_the_selection() {
    let mut s = session(8, "white");
    s.execute("select.rect", json!({"x": 4, "y": 4, "width": 10, "height": 8})).unwrap();
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    let d = s.active().unwrap();
    let l = d.doc.layer(d.active_layer.unwrap()).unwrap();
    let m = l.mask.as_ref().expect("selection becomes the mask");
    assert_eq!(m.value(5, 5), 1.0);
    assert_eq!(m.value(30, 20), 0.0);
    // Still laid out on the canvas, not the mask's bounds.
    assert_eq!(photocraft_compose::fill_frame(l, d.doc.bounds()), d.doc.bounds());
    // The composite outside the selection is the white background.
    let flat = photocraft_compose::flatten(&d.doc);
    assert_eq!(flat.px[20 * 48 + 30], [1.0, 1.0, 1.0, 1.0]);
}

fn add_layer(s: &mut Session, name: &str) -> LayerId {
    LayerId(s.execute("layer.new.layer", json!({"name": name})).unwrap()["layer"].as_u64().unwrap())
}

fn names(s: &Session) -> Vec<String> {
    s.active().unwrap().doc.layers.iter().map(|l| l.name.clone()).collect()
}

#[test]
fn an_empty_pixel_layer_becomes_the_gradient_fill_layer_in_place() {
    let mut s = session(8, "white");
    let top = add_layer(&mut s, "Top");
    let steps = s.active().unwrap().history.past_len();
    let r = s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    assert_eq!(r["layer"].as_u64(), Some(top.0));
    assert_eq!(names(&s), ["Background", "Top"], "the layer count and names do not change");
    let d = s.active().unwrap();
    assert_eq!(d.active_layer, Some(top));
    let l = d.doc.layer(top).unwrap();
    assert!(matches!(l.content, LayerContent::Fill(_)), "{}", l.content.kind_name());
    let m = l.mask.as_ref().expect("a white mask");
    assert_eq!((m.value(0, 0), m.value(47, 31)), (1.0, 1.0));
    assert_eq!(d.history.past_len(), steps + 1, "one history state");
    assert_eq!(d.history.undo_label(), Some("New Gradient Fill Layer"));
    // Undo restores the empty pixel layer.
    s.execute("edit.undo", json!({})).unwrap();
    let l = s.active().unwrap().doc.layer(top).unwrap();
    assert!(matches!(l.content, LayerContent::Raster(_)) && l.mask.is_none());
}

#[test]
fn a_layer_with_pixels_or_the_background_gets_a_new_layer_above() {
    let mut s = session(8, "white");
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    assert_eq!(names(&s), ["Background", "Gradient Fill 1"]);

    let mut s = session(8, "white");
    let top = add_layer(&mut s, "Top");
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    assert_eq!(names(&s), ["Background", "Top", "Gradient Fill 1"]);
    assert!(matches!(s.active().unwrap().doc.layer(top).unwrap().content, LayerContent::Raster(_)));
}

#[test]
fn a_hidden_or_locked_empty_layer_keeps_getting_a_new_layer() {
    for props in [json!({"visible": false}), json!({"locks": {"all": true}})] {
        let mut s = session(8, "white");
        let top = add_layer(&mut s, "Top");
        s.execute("layer.setProps", props.clone()).unwrap();
        s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
        assert_eq!(names(&s), ["Background", "Top", "Gradient Fill 1"], "{props}");
        assert!(matches!(s.active().unwrap().doc.layer(top).unwrap().content, LayerContent::Raster(_)), "{props}");
    }
}

#[test]
fn an_empty_layer_in_a_locked_or_hidden_group_keeps_getting_a_new_layer() {
    for mut props in [json!({"visible": false}), json!({"locks": {"all": true}})] {
        let mut s = session(8, "white");
        let top = add_layer(&mut s, "Top");
        props["layer"] = s.execute("layer.groupLayers", json!({})).unwrap()["layer"].clone();
        s.execute("layer.setProps", props.clone()).unwrap();
        assert!(convert_target(&s.active().unwrap().doc, Some(top)).is_none(), "{props}");
    }
}

#[test]
fn several_selected_layers_keep_getting_a_new_layer_above_the_active_one() {
    let mut s = session(8, "white");
    let lower = add_layer(&mut s, "Lower");
    let upper = add_layer(&mut s, "Upper");
    s.execute("layer.setProps", json!({"locks": {"all": true}})).unwrap();
    add_layer(&mut s, "Top");
    s.execute("layer.select", json!({"layer": upper.0})).unwrap();
    s.execute("layer.select", json!({"layer": lower.0, "mode": "add"})).unwrap();
    let d = s.active().unwrap();
    assert_eq!((d.active_layer, d.selected_layers()), (Some(lower), vec![lower, upper]));
    let r = s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    assert_eq!(names(&s), ["Background", "Lower", "Gradient Fill 1", "Upper", "Top"]);
    let fill = LayerId(r["layer"].as_u64().unwrap());
    let d = s.active().unwrap();
    assert_eq!((d.active_layer, d.selected_layers()), (Some(fill), vec![fill]), "the new layer is the only selected one");
    assert!(matches!(d.doc.layer(lower).unwrap().content, LayerContent::Raster(_)));
}

#[test]
fn the_converted_layer_keeps_its_link_effects_and_fill_opacity() {
    let mut s = session(8, "white");
    let top = add_layer(&mut s, "Top");
    s.edit("layer properties", |d, _| {
        let l = d.layer_mut(top).unwrap();
        l.link_group = Some(7);
        l.effects.enabled = true;
        l.effects.reference = Some((3.0, 4.0));
        l.fill_opacity = 0.5;
        Ok(())
    })
    .unwrap();
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    let l = s.active().unwrap().doc.layer(top).unwrap();
    assert!(matches!(l.content, LayerContent::Fill(_)));
    assert_eq!(l.link_group, Some(7));
    assert!(l.effects.enabled);
    assert_eq!(l.effects.reference, Some((3.0, 4.0)));
    assert_eq!(l.fill_opacity, 0.5);
}

#[test]
fn the_converted_layer_keeps_its_psd_id() {
    let mut s = session(8, "white");
    let top = add_layer(&mut s, "Top");
    s.edit("layer properties", |d, _| {
        d.layer_mut(top).unwrap().psd_id = Some(42);
        Ok(())
    })
    .unwrap();
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    let l = s.active().unwrap().doc.layer(top).unwrap();
    assert!(matches!(l.content, LayerContent::Fill(_)));
    assert_eq!(l.psd_id, Some(42), "the PSD layer id stays stable across round trips");
}

#[test]
fn with_a_selection_the_converted_layers_mask_is_the_selection() {
    let mut s = session(8, "white");
    let top = add_layer(&mut s, "Top");
    s.execute("select.rect", json!({"x": 4, "y": 4, "width": 10, "height": 8})).unwrap();
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    assert_eq!(names(&s), ["Background", "Top"]);
    let l = s.active().unwrap().doc.layer(top).unwrap();
    assert!(matches!(l.content, LayerContent::Fill(_)));
    let m = l.mask.as_ref().unwrap();
    assert_eq!((m.value(5, 5), m.value(30, 20)), (1.0, 0.0));
}

#[test]
fn the_converted_layer_keeps_the_psd_blocks_that_dont_describe_a_content_kind() {
    let mut s = session(8, "white");
    let top = add_layer(&mut s, "Top");
    s.edit("layer properties", |d, _| {
        let l = d.layer_mut(top).unwrap();
        for key in [b"lyvr", b"lnkE", b"lmfx", b"SoCo", b"TySh", b"vmsk", b"liVF"] {
            l.psd_blocks.push((*key, std::sync::Arc::new(vec![0, 0, 0, 16])));
        }
        Ok(())
    })
    .unwrap();
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    let l = s.active().unwrap().doc.layer(top).unwrap();
    assert!(matches!(l.content, LayerContent::Fill(_)));
    let keys: Vec<&[u8; 4]> = l.psd_blocks.iter().map(|(k, _)| k).collect();
    assert_eq!(keys, [b"lyvr", b"lnkE", b"lmfx"], "the layer version, link and effects blocks stay; the content-kind blocks go");
}

#[test]
fn a_video_layer_with_an_empty_current_frame_gets_a_new_layer_above() {
    let mut s = session(8, "white");
    let video = add_layer(&mut s, "Video");
    s.edit("video layer", |d, _| {
        let l = d.layer_mut(video).unwrap();
        let fmt = l.surface().unwrap().format();
        let mut painted = photocraft_raster::Surface::new(fmt);
        painted.fill_rect(Rect::new(4, 4, 12, 12), &[1.0, 0.0, 0.0, 1.0]);
        // The current frame (0) is empty; frame 1 holds pixels.
        l.video = Some(photocraft_doc::VideoData::new(vec![photocraft_raster::Surface::new(fmt), painted], 24.0));
        Ok(())
    })
    .unwrap();
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0]})).unwrap();
    assert_eq!(names(&s), ["Background", "Video", "Gradient Fill 1"], "a new layer above, not a conversion");
    let l = s.active().unwrap().doc.layer(video).unwrap();
    assert!(matches!(l.content, LayerContent::Raster(_)), "the video layer is still a pixel layer");
    assert_eq!(l.video.as_ref().unwrap().frames.len(), 2, "its frames are intact");
}

/// Pixel parity: a live gradient composites exactly like painting the same drag.
fn parity(depth: u32, background: &str, extra: Value, select: bool, tol: f32) {
    for style in STYLES {
        for (from, to) in [([10.0, 9.0], [34.0, 22.0]), ([30.0, 16.0], [22.0, 3.0])] {
            let mut p = json!({"from": from, "to": to, "style": style});
            for (k, v) in extra.as_object().unwrap() {
                p[k] = v.clone();
            }
            let run = |live: bool| {
                let mut s = session(depth, background);
                if background != "transparent" {
                    s.execute("layer.new.layer", json!({})).unwrap();
                }
                if select {
                    s.execute("select.rect", json!({"x": 6, "y": 3, "width": 30, "height": 22, "ellipse": true, "antiAlias": true})).unwrap();
                }
                // Linear and Reflected fill layers sample each pixel's top-left corner
                // (compose::effects::gradient_t, fitted on Photoshop's fills); the painted
                // gradient samples centres, so its drag is half a pixel further along.
                let mut p = p.clone();
                if !live && matches!(style, "linear" | "reflected") {
                    p["from"] = json!([from[0] + 0.5, from[1] + 0.5]);
                    p["to"] = json!([to[0] + 0.5, to[1] + 0.5]);
                }
                s.execute(if live { CREATE } else { "paint.gradient" }, p).unwrap();
                photocraft_compose::flatten(&s.active().unwrap().doc)
            };
            let (classic, live) = (run(false), run(true));
            let mut worst = 0.0f32;
            for (a, b) in classic.px.iter().zip(&live.px) {
                for c in 0..4 {
                    worst = worst.max((a[c] * a[3] - b[c] * b[3]).abs());
                }
            }
            assert!(worst <= tol, "{style} {from:?}->{to:?} {extra} select={select} depth={depth}: worst {worst}");
        }
    }
}

#[test]
fn live_gradient_renders_like_the_classic_gradient() {
    let stops = json!({"stops": [[0, "#ff2000"], [0.4, "#20c040"], [1, "#1010e0"]], "dither": false});
    parity(32, "transparent", stops.clone(), false, 1e-4);
    parity(8, "transparent", stops.clone(), false, 0.51 / 255.0);
    parity(8, "white", json!({"stops": [[0, "#ff2000"], [1, "#1010e0"]], "reverse": true, "dither": true}), true, 1.01 / 255.0);
    parity(16, "transparent", json!({"gradient": "Foreground to Transparent", "dither": true}), false, 1.01 / 255.0);
    parity(32, "transparent", json!({"gradient": "Black, White", "transparency": [[0, 65], [1, 0]], "dither": false}), false, 1e-4);
}

/// Issue #465: explicit `transparency` stops replace those of a preset or the current gradient.
#[test]
fn create_honours_explicit_transparency_stops() {
    for extra in [json!({"gradient": "Foreground to Transparent"}), json!({"gradient": "black, white"}), json!({})] {
        let mut s = session(8, "transparent");
        let mut p = json!({"from": [0, 0], "to": [48, 0], "transparency": [[1, 0], [0, 65]]});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        s.execute(CREATE, p).unwrap();
        let Fill::Gradient { opacity_stops, .. } = active_fill(&s) else { panic!("not a gradient fill") };
        assert_eq!(opacity_stops, vec![(0.0, 0.65), (1.0, 0.0)], "{extra}");
    }
}

#[test]
fn set_moves_handles_and_restyles_in_one_undo_step() {
    let mut s = session(8, "white");
    s.execute(CREATE, json!({"from": [4, 4], "to": [40, 4]})).unwrap();
    let before = active_fill(&s);
    let h0 = s.active().unwrap().history.past_len();
    let g = s.execute(SET, json!({"to": [20, 22]})).unwrap();
    assert!((g["to"][0].as_f64().unwrap() - 20.0).abs() < 1e-3 && (g["from"][0].as_f64().unwrap() - 4.0).abs() < 1e-3, "{g}");
    assert_eq!(s.active().unwrap().history.past_len(), h0 + 1);
    // Changing the style alone keeps the handles where they are.
    let g = s.execute(SET, json!({"style": "angle"})).unwrap();
    assert_eq!(g["style"], "angle");
    assert!((g["to"][1].as_f64().unwrap() - 22.0).abs() < 1e-3, "{g}");
    let g = s.execute(SET, json!({"angle": 45, "scale": 80, "offset": [10, -5], "reverse": true, "dither": false, "midpoints": [0.3]})).unwrap();
    assert_eq!(g["angle"], 45.0);
    assert!((g["scale"].as_f64().unwrap() - 80.0).abs() < 1e-3);
    assert_eq!(g["reverse"], true);
    // Each edit is one step: three undos restore the original.
    for _ in 0..3 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(active_fill(&s), before);
    // A no-op set adds no history.
    let h = s.active().unwrap().history.past_len();
    s.execute(SET, json!({})).unwrap();
    assert_eq!(s.active().unwrap().history.past_len(), h);
}

#[test]
fn stops_add_move_recolour_delete_and_midpoints() {
    let mut s = session(8, "white");
    s.execute(CREATE, json!({"from": [0, 0], "to": [48, 0], "stops": [[0, "#000000"], [1, "#ffffff"]], "dither": false})).unwrap();
    let stops = |s: &Session| match active_fill(s) {
        Fill::Gradient { stops, midpoints, opacity_stops, .. } => (stops, midpoints, opacity_stops),
        _ => panic!("not a gradient fill"),
    };
    // Add: the new stop takes the colour the gradient has there.
    let g = s.execute(STOP, json!({"action": "add", "location": 0.5})).unwrap();
    assert_eq!(g["stops"].as_array().unwrap().len(), 3);
    let (st, _, _) = stops(&s);
    assert!((st[1].1.c[0] - 0.5).abs() < 1e-3);
    s.execute(STOP, json!({"action": "color", "index": 1, "color": "#ff0000"})).unwrap();
    assert_eq!(stops(&s).0[1].1.to_rgb(), [1.0, 0.0, 0.0]);
    s.execute(STOP, json!({"action": "midpoint", "index": 0, "location": 0.25})).unwrap();
    assert_eq!(stops(&s).1, vec![0.25, 0.5]);
    // Moving a stop past another re-sorts them (the midpoint travels with its stop).
    s.execute(STOP, json!({"action": "move", "index": 0, "location": 0.75})).unwrap();
    let (st, mids, _) = stops(&s);
    assert_eq!(st.iter().map(|x| x.0).collect::<Vec<_>>(), vec![0.5, 0.75, 1.0]);
    assert_eq!(mids, vec![0.5, 0.25]);
    s.execute(STOP, json!({"action": "delete", "index": 2})).unwrap();
    assert_eq!(stops(&s).0.len(), 2);
    assert!(s.execute(STOP, json!({"action": "delete", "index": 0})).is_err(), "keeps 2 stops");
    // Opacity stops start from an opaque pair.
    s.execute(STOP, json!({"action": "opacity", "kind": "opacity", "index": 1, "opacity": 25})).unwrap();
    assert_eq!(stops(&s).2, vec![(0.0, 1.0), (1.0, 0.25)]);
    s.execute(STOP, json!({"action": "add", "kind": "opacity", "location": 0.5})).unwrap();
    assert!((stops(&s).2[1].1 - 0.625).abs() < 1e-4);
    // Each edit is one undo step.
    let n = s.active().unwrap().history.past_len();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active().unwrap().history.past_len() + 1, n);
    assert_eq!(stops(&s).2.len(), 2);
}

#[test]
fn preview_equals_the_committed_edit() {
    let mut s = session(8, "white");
    s.execute(CREATE, json!({"from": [4, 4], "to": [40, 20], "style": "diamond"})).unwrap();
    let d = s.active().unwrap();
    let l = d.doc.layer(d.active_layer.unwrap()).unwrap().clone();
    let LayerContent::Fill(f) = &l.content else { panic!() };
    let p = json!({"from": [10, 12], "to": [30, 2]});
    let preview = apply_set(&l, f, d.doc.bounds(), &p, [0.0; 4], [1.0; 4]).unwrap();
    s.execute(SET, p).unwrap();
    assert_eq!(active_fill(&s), preview);
}

#[test]
fn classic_gradient_still_paints_pixels() {
    let mut s = session(8, "white");
    s.execute("paint.gradient", json!({"from": [0, 0], "to": [48, 0], "colors": ["#000000", "#ffffff"], "dither": false})).unwrap();
    assert_eq!(layer_count(&s), 1, "no fill layer");
    let d = s.active().unwrap();
    let px = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().pixel(1, 5);
    assert!(px[0] < 0.1);
}

#[test]
fn commands_fail_gracefully() {
    let mut empty = Session::new();
    for id in [CREATE, SET, STOP, GET] {
        assert!(empty.execute(id, json!({"from": [0, 0], "to": [1, 1]})).is_err(), "{id} without a document");
    }
    let mut s = session(8, "white");
    // Not a gradient fill layer.
    for id in [SET, STOP, GET] {
        assert!(s.execute(id, json!({})).is_err(), "{id} on a pixel layer");
    }
    for p in [
        json!({}),
        json!({"from": [0, 0]}),
        json!({"from": [0], "to": [1, 1]}),
        json!({"from": [f64::MAX, 0], "to": [1, 1]}),
        json!({"from": ["a", 0], "to": [1, 1]}),
        json!({"from": [0, 0], "to": [1, 1], "style": "spiral"}),
        json!({"from": [0, 0], "to": [1, 1], "style": 3}),
        json!({"from": [0, 0], "to": [1, 1], "gradient": "No Such Preset"}),
        json!({"from": [0, 0], "to": [1, 1], "stops": []}),
        json!({"from": [0, 0], "to": [1, 1], "mode": "nonsense"}),
    ] {
        assert!(s.execute(CREATE, p.clone()).is_err(), "create {p}");
    }
    // A zero-length drag still makes a valid gradient.
    s.execute(CREATE, json!({"from": [3, 3], "to": [3, 3]})).unwrap();
    for p in [
        json!({"layer": 999_999}),
        json!({"from": [0]}),
        json!({"to": [1e30, 0]}),
        json!({"angle": "x"}),
        json!({"scale": 0}),
        json!({"scale": -5}),
        json!({"offset": [1]}),
        json!({"offset": ["a", "b"]}),
        json!({"reverse": 1}),
        json!({"stops": [[0, "#000000"]]}),
        json!({"stops": [[0, "#zzzzzz"], [1, "#ffffff"]]}),
        json!({"stops": [[0, [1, 2]], [1, "#ffffff"]]}),
        json!({"stops": "x"}),
        json!({"transparency": [[0]]}),
        json!({"midpoints": [0.5, 0.5, 0.5]}),
        json!({"midpoints": ["x"]}),
        json!({"style": "spiral"}),
        json!({"align": "no"}),
    ] {
        assert!(s.execute(SET, p.clone()).is_err(), "set {p}");
    }
    for p in [
        json!({}),
        json!({"action": "explode"}),
        json!({"action": "add"}),
        json!({"action": "move", "index": 99, "location": 0.5}),
        json!({"action": "delete", "index": 99}),
        json!({"action": "color", "index": 0}),
        json!({"action": "color", "index": 0, "color": 7}),
        json!({"action": "midpoint", "index": 1, "location": 0.5}),
        json!({"action": "midpoint", "index": 0}),
        json!({"action": "add", "kind": "sparkle", "location": 0.5}),
        json!({"action": "color", "kind": "opacity", "index": 0}),
        json!({"action": "opacity", "kind": "opacity", "index": 7, "opacity": 3}),
        json!({"action": "delete", "kind": "opacity", "index": 0}),
        json!({"action": "move", "index": -1, "location": 0.5}),
    ] {
        assert!(s.execute(STOP, p.clone()).is_err(), "stop {p}");
    }
    // Huge-but-finite values clamp instead of failing.
    s.execute(SET, json!({"scale": 1e30, "angle": 1e9, "offset": [1e4, -1e4]})).unwrap();
    let g = s.execute(GET, json!({})).unwrap();
    assert!(g["scale"].as_f64().unwrap().is_finite() && g["from"][0].as_f64().unwrap().is_finite());
    // Scale stays within Photoshop's 10–150 %, also for a handle dragged far away.
    assert!((g["scale"].as_f64().unwrap() - 150.0).abs() < 1e-3, "{g}");
    let g = s.execute(SET, json!({"from": [0, 0], "to": [1e6, 0]})).unwrap();
    assert!((g["scale"].as_f64().unwrap() - 150.0).abs() < 1e-3, "{g}");
    let g = s.execute(SET, json!({"scale": 1})).unwrap();
    assert!((g["scale"].as_f64().unwrap() - 10.0).abs() < 1e-3, "{g}");
}

#[test]
fn locked_gradient_rejects_edits_without_history() {
    let mut s = session(8, "white");
    s.execute(CREATE, json!({"from": [0, 0], "to": [16, 0], "stops": [[0, "#000000"], [1, "#ffffff"]]})).unwrap();
    s.execute("layer.lockLayers", json!({"all": true})).unwrap();
    let before = active_fill(&s);
    let history = s.active().unwrap().history.past_len();
    for (cmd, params) in [(SET, json!({"reverse": true})), (STOP, json!({"action": "color", "index": 0, "color": "#ff0000"}))] {
        assert!(s.execute(cmd, params).unwrap_err().to_string().contains("locked"));
        assert_eq!(active_fill(&s), before);
        assert_eq!(s.active().unwrap().history.past_len(), history);
    }
    s.execute("layer.lockLayers", json!({"all": false})).unwrap();
    s.execute(SET, json!({"reverse": true})).unwrap();
    assert_ne!(active_fill(&s), before);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(active_fill(&s), before);
}

#[test]
fn perceptual_create_preserves_an_editable_method_and_uses_oklab() {
    let mut s = session(32, "transparent");
    s.execute(CREATE, json!({"from":[0,0],"to":[48,0],"method":"perceptual","dither":false,"stops":[[0,"#000000"],[1,"#ffffff"]]})).unwrap();
    let fill = active_fill(&s);
    let c = gf::Ramp::new(&fill).unwrap().sample(0.5);
    assert!((c[0] - 0.388573).abs() < 2e-5, "OKLab black/white midpoint: {c:?}");
    assert_eq!(s.execute(GET, json!({})).unwrap()["method"], "perceptual");
}

#[test]
fn method_edits_preserve_stops_and_undo_redo_as_one_edit() {
    let mut s = session(32, "transparent");
    s.execute(CREATE, json!({"from":[0,0],"to":[48,0],"dither":false})).unwrap();
    assert_eq!(s.execute(GET, json!({})).unwrap()["method"], "classic");
    let before = s.active().unwrap().history.past_len();
    s.execute(SET, json!({"method":"Perceptual","reverse":true})).unwrap();
    assert_eq!(s.active().unwrap().history.past_len(), before + 1);
    assert_eq!(s.execute(GET, json!({})).unwrap()["method"], "perceptual");
    s.execute("edit.undo", json!({})).unwrap();
    let classic = s.execute(GET, json!({})).unwrap();
    assert_eq!(classic["method"], "classic");
    assert_eq!(classic["reverse"], false);
    s.execute("edit.redo", json!({})).unwrap();
    s.execute(STOP, json!({"action":"color","index":0,"color":"#ff0000"})).unwrap();
    assert_eq!(s.execute(GET, json!({})).unwrap()["method"], "perceptual");
    let fill = active_fill(&s);
    let history = s.active().unwrap().history.past_len();
    for value in [json!("linear"), json!("smooth"), json!("typo"), json!(42), Value::Null] {
        assert!(s.execute(SET, json!({"method":value,"reverse":false})).is_err());
        assert_eq!(active_fill(&s), fill);
        assert_eq!(s.active().unwrap().history.past_len(), history);
        assert!(s.execute(CREATE, json!({"from":[0,0],"to":[48,0],"method":value})).is_err());
        assert_eq!(s.active().unwrap().history.past_len(), history);
    }
}

#[test]
fn perceptual_destructive_paint_matches_live_colour_then_independent_opacity() {
    let explicit = json!({"method":"perceptual","stops":[[0,"#0000ff"],[1,"#ffff00"]],"transparency":[[0,90],[0.5,20],[1,70]],"dither":false,"reverse":true});
    parity(32, "transparent", explicit.clone(), false, 1.0 / 255.0);
    parity(8, "white", explicit, true, 2.0 / 255.0);
    parity(16, "transparent", json!({"method":"perceptual","gradient":"Foreground to Transparent","dither":true}), false, 2.0 / 255.0);
    let mut s = session(32, "transparent");
    let before = photocraft_compose::flatten(&s.active().unwrap().doc).px;
    let history = s.active().unwrap().history.past_len();
    assert!(s.execute("paint.gradient", json!({"from":[0,0],"to":[48,0],"method":"linear"})).is_err());
    assert_eq!(s.active().unwrap().history.past_len(), history);
    assert_eq!(photocraft_compose::flatten(&s.active().unwrap().doc).px, before);
    s.execute("paint.gradient", json!({"from":[0,0],"to":[48,0],"method":"perceptual","colors":["#0000ff","#ffff00"],"dither":false})).unwrap();
    assert_eq!(s.active().unwrap().history.past_len(), history + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(photocraft_compose::flatten(&s.active().unwrap().doc).px, before);
}

#[test]
fn shape_fill_and_stroke_methods_survive_describe_edit_and_copied_paint() {
    let mut s = session(32, "transparent");
    let paint = json!({"gradient":{"stops":[[0,"#0000ff"],[1,"#ffff00"]],"method":"perceptual"}});
    let created = s.execute("shape.create", json!({"rect":[2,2,40,24],"fill":paint,"stroke":{"width":2,"fill":paint}})).unwrap();
    assert_eq!(created["fill"]["gradient"]["method"], "perceptual");
    assert_eq!(created["stroke"]["fill"]["gradient"]["method"], "perceptual");
    let copy = created["fill"].clone();
    let second = s.execute("shape.create", json!({"rect":[4,4,32,20],"fill":copy})).unwrap();
    assert_eq!(second["fill"]["gradient"]["method"], "perceptual");
    s.execute("shape.edit", json!({"fill":{"gradient":{"stops":[[0,"#000000"],[1,"#ffffff"]]}}})).unwrap();
    assert_eq!(s.execute("shape.info", json!({})).unwrap()["fill"]["gradient"]["method"], "classic");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.execute("shape.info", json!({})).unwrap()["fill"]["gradient"]["method"], "perceptual");
    let before = s.execute("shape.info", json!({})).unwrap();
    let history = s.active().unwrap().history.past_len();
    assert!(s.execute("shape.edit", json!({"fill":{"gradient":{"method":"linear"}}})).is_err());
    assert_eq!(s.execute("shape.info", json!({})).unwrap(), before);
    assert_eq!(s.active().unwrap().history.past_len(), history);
}

#[test]
fn perceptual_paint_preserves_preset_name_resolution_and_current_fallback() {
    for method in ["classic", "perceptual"] {
        let render = |name: Option<&str>| {
            let mut s = session(32, "transparent");
            let before = photocraft_compose::flatten(&s.active().unwrap().doc).px;
            let history = s.active().unwrap().history.past_len();
            let mut params = json!({"from":[0,0],"to":[48,0],"method":method,"dither":false});
            if let Some(name) = name {
                params["gradient"] = json!(name);
            }
            s.execute("paint.gradient", params).unwrap();
            assert_eq!(s.active().unwrap().history.past_len(), history + 1);
            let rendered = photocraft_compose::flatten(&s.active().unwrap().doc).px;
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(photocraft_compose::flatten(&s.active().unwrap().doc).px, before);
            rendered
        };
        let named = render(Some("Foreground to Transparent"));
        assert!(named[24][0].abs() < 1e-6 && named[24][3] > 0.0);
        assert_eq!(render(Some(" Foreground to Transparent ")), named);
        assert_eq!(render(Some("")), render(None));
        assert_eq!(render(Some(" \t ")), render(None));
        let mut s = session(32, "transparent");
        let before = photocraft_compose::flatten(&s.active().unwrap().doc).px;
        let history = s.active().unwrap().history.past_len();
        assert!(s.execute("paint.gradient", json!({"from":[0,0],"to":[48,0],"method":method,"gradient":"foreground to transparent"})).is_err());
        assert_eq!(s.active().unwrap().history.past_len(), history);
        assert_eq!(photocraft_compose::flatten(&s.active().unwrap().doc).px, before);
    }
}

#[test]
fn perceptual_paint_bounds_source_lists_before_expansion_and_mutation() {
    use crate::presets::gradients::{GradientPreset, StopColor};
    #[derive(Clone, Copy, Debug)]
    enum Source {
        Explicit,
        Current,
        Named,
        Opacity,
        Combined,
    }
    let count = photocraft_vector::gradient_method::MAX_EXPANDED_STOPS + 1;
    for route in [Source::Explicit, Source::Current, Source::Named, Source::Opacity, Source::Combined] {
        let mut s = session(32, "transparent");
        let mut params = json!({"from":[0,0],"to":[48,0],"method":"perceptual","dither":false});
        let mut preset = GradientPreset::foreground_to_background();
        preset.name = "Oversized".into();
        match route {
            Source::Explicit => params["stops"] = json!(vec![json!([0.5, "#000000"]); count]),
            Source::Current | Source::Named => preset.stops = vec![(0.5, StopColor::Foreground); count],
            Source::Opacity => preset.opacity = vec![(0.5, 0.5); count],
            Source::Combined => {
                preset.stops = vec![(0.5, StopColor::Foreground); count - 1025];
                preset.opacity = vec![(0.5, 0.5); 1024];
            }
        }
        if matches!(route, Source::Named) {
            s.presets.gradients[0].items.push(preset);
            params["gradient"] = json!("Oversized");
        } else if !matches!(route, Source::Explicit) {
            s.presets.gradient = preset;
        }
        let before = photocraft_compose::flatten(&s.active().unwrap().doc).px;
        let history = s.active().unwrap().history.past_len();
        let error = s.execute("paint.gradient", params).expect_err("oversized source lists must be rejected");
        assert!(matches!(error, EngineError::BadParams { msg, .. } if msg.contains("source stops")), "{route:?}");
        assert_eq!(s.active().unwrap().history.past_len(), history, "{route:?}");
        assert_eq!(photocraft_compose::flatten(&s.active().unwrap().doc).px, before, "{route:?}");
    }
    let mut s = session(32, "transparent");
    let params = json!({"from":[0,0],"to":[48,0],"method":"perceptual","dither":false,"stops":vec![json!([0.5,"#000000"]); count - 3]});
    s.execute("paint.gradient", params).unwrap();
    let pixels = photocraft_compose::flatten(&s.active().unwrap().doc).px;
    assert!(pixels.iter().all(|pixel| *pixel == [0.0, 0.0, 0.0, 1.0]), "a bounded coincident ramp still paints");
}

#[test]
fn destructive_paint_accepts_two_thousand_colours_for_both_methods() {
    for method in ["classic", "perceptual"] {
        let mut s = session(32, "transparent");
        let history = s.active().unwrap().history.past_len();
        s.execute("paint.gradient", json!({"from":[0,0],"to":[48,0],"method":method,"dither":false,"colors":vec!["#000000"; 2000]})).unwrap();
        assert_eq!(s.active().unwrap().history.past_len(), history + 1);
        assert!(photocraft_compose::flatten(&s.active().unwrap().doc).px.iter().all(|pixel| *pixel == [0.0, 0.0, 0.0, 1.0]));
    }
}

#[test]
fn classic_shape_retains_source_acceptance_while_perceptual_is_bounded() {
    let count = photocraft_vector::gradient_method::MAX_EXPANDED_STOPS + 1;
    for stops in [vec![json!([0.5, "#000000"]); count], vec![json!([1e100, "#000000"]), json!([1, "#ffffff"])]] {
        let mut s = session(32, "transparent");
        let history = s.active().unwrap().history.past_len();
        let mut params = json!({"rect":[0,0,40,24],"fill":{"gradient":{"stops":stops,"method":"perceptual"}}});
        assert!(s.execute("shape.create", params.clone()).is_err());
        assert_eq!(s.active().unwrap().history.past_len(), history);
        params["fill"]["gradient"]["method"] = json!("classic");
        let created = s.execute("shape.create", params).expect("Classic shape gradients retain their existing input acceptance");
        assert_eq!(created["fill"]["gradient"]["method"], "classic");
        assert_eq!(created["fill"]["gradient"]["stops"].as_array().unwrap().len(), stops.len());
    }
}
