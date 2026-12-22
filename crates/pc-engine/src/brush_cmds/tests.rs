use super::*;

thread_local! {
    /// A dab-area budget (pixels) for this thread's strokes, so a short stroke can use it up.
    pub(super) static DAB_AREA_BUDGET: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn session(w: u32, h: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": w, "height": h, "background": "transparent"})).unwrap();
    s
}

fn surface(s: &Session) -> Surface {
    let d = s.active().unwrap();
    d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().clone()
}

fn rgba(s: &Session, x: i32, y: i32) -> [f32; 4] {
    surface(s).rgba(x, y)
}

fn same_pixels(a: &Surface, b: &Surface, r: Rect) -> bool {
    (r.y0..r.y1).all(|y| (r.x0..r.x1).all(|x| a.pixel(x, y) == b.pixel(x, y)))
}

#[test]
fn stroke_backwards_compatible() {
    let mut s = session(80, 40);
    let r = s.execute("paint.stroke", json!({"points": [[4, 20], [60, 20]], "size": 6, "color": "#0000ff"})).unwrap();
    assert_eq!(r["damage"].as_array().unwrap().len(), 4);
    assert_eq!(rgba(&s, 30, 20), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(rgba(&s, 30, 30)[3], 0.0);
    // [x, y, pressure] with the default pressure-size brush: light pressure → thinner line.
    s.execute("paint.stroke", json!({"points": [[4, 5, 0.2], [60, 5, 0.2]], "size": 10})).unwrap();
    assert!(rgba(&s, 30, 5)[3] > 0.9 && rgba(&s, 30, 8)[3] < 0.01);
}

#[test]
fn stroke_accepts_full_points_brush_and_preset() {
    let mut s = session(200, 100);
    // 7-tuples plus a brush object with tilt-driven angle on a flat tip.
    let brush = json!({"size": 30, "roundness": 0.2, "pressureSize": false, "spacing": 0.1,
        "shapeDynamics": {"enabled": true, "angle": {"control": "penTilt"}}});
    s.execute("paint.stroke", json!({"points": [[50, 50, 1, 0, -45, 0, 0], [52, 50, 1, 0, -45, 0, 16]], "brush": brush})).unwrap();
    // Tilt up gives a 180° horizontal long axis, across the pen's lean.
    assert!(rgba(&s, 40, 50)[3] > 0.9 && rgba(&s, 60, 50)[3] > 0.9);
    assert!(rgba(&s, 50, 40)[3] < 0.01 && rgba(&s, 50, 60)[3] < 0.01);
    // Object points.
    s.execute("paint.stroke", json!({"points": [{"x": 150, "y": 20}, {"x": 180, "y": 20, "pressure": 1.0}], "size": 4, "brush": {"pressureSize": false}}))
        .unwrap();
    assert!(rgba(&s, 165, 20)[3] > 0.9);
    // Presets by name.
    s.execute("paint.stroke", json!({"points": [[20, 80], [120, 80]], "preset": "Hard Round"})).unwrap();
    assert!(rgba(&s, 70, 80)[3] > 0.99);
    assert!(s.execute("paint.stroke", json!({"points": [[1, 1]], "preset": "Nope"})).is_err());
    assert!(s.execute("paint.stroke", json!({"points": [[1, 1]], "brush": {"size": "big"}})).is_err());
}

#[test]
fn paint_commands_bound_hostile_time_and_reject_oversized_brushes() {
    let mut s = session(32, 32);
    let timed = s.execute(
        "paint.stroke",
        json!({
            "points": [[16, 16, 1, 0, 0, 0, 0], [16, 16, 1, 0, 0, 0, 1.7976931348623157e308]],
            "brush": {"buildUp": true, "buildUpRate": 1000, "size": 4, "pressureSize": false}
        }),
    );
    assert!(timed.is_ok(), "the bounded airbrush catch-up should still commit: {timed:?}");

    for command in ["paint.stroke", "paint.pencil"] {
        let result = s.execute(command, json!({"points": [[8, 8]], "size": 1e30}));
        assert!(result.is_err(), "{command} must reject an oversized brush before rasterizing");
    }
    let result = s.execute("paint.stroke", json!({"points": [[8, 8]], "brush": {"dualBrush": {"enabled": true, "size": 1e30}}}));
    assert!(result.is_err(), "enabled dual brush dimensions are bounded too");

    s.execute("tools.setBrush", json!({"size": 5000})).expect("the shared brush limit is accepted");
    assert!(s.execute("tools.setBrush", json!({"size": 5001})).is_err(), "tools.setBrush must reject sizes above the shared limit");
    assert_eq!(s.tools.brush.size, 5000.0, "a rejected brush update must not change the session brush");
}

#[test]
fn replay_is_deterministic() {
    let params = json!({"points": [[10, 50], [60, 30, 0.7], [120, 60, 0.9], [180, 40]], "preset": "Spatter", "color": "#ff8800"});
    let run = || {
        let mut s = session(200, 100);
        s.execute("paint.stroke", params.clone()).unwrap();
        s.execute("tools.setBrush", json!({"preset": "Confetti"})).unwrap();
        s.execute("paint.stroke", json!({"points": [[10, 80], [190, 80]]})).unwrap();
        s
    };
    let (a, b) = (run(), run());
    let r = Rect::new(0, 0, 200, 100);
    assert!(same_pixels(&surface(&a), &surface(&b), r));
    // Replaying the journal into a fresh session reproduces the pixels.
    let mut c = session(200, 100);
    for (id, p) in a.journal.iter().skip(1) {
        c.execute(id, p.clone()).unwrap();
    }
    assert!(same_pixels(&surface(&a), &surface(&c), r));
    // A different explicit seed changes the scatter.
    let mut d = session(200, 100);
    let mut p2 = params.clone();
    p2["seed"] = json!(12345);
    d.execute("paint.stroke", p2).unwrap();
    let mut e = session(200, 100);
    e.execute("paint.stroke", params).unwrap();
    assert!(!same_pixels(&surface(&d), &surface(&e), r));
}

#[test]
fn pencil_is_aliased_and_auto_erases() {
    let mut s = session(60, 30);
    s.execute("paint.pencil", json!({"points": [[5, 10.3], [50, 10.3]], "size": 5, "color": "#000000"})).unwrap();
    let surf = surface(&s);
    for y in 0..30 {
        for x in 0..60 {
            let a = surf.rgba(x, y)[3];
            assert!(a == 0.0 || a == 1.0);
        }
    }
    s.execute("tools.setColors", json!({"foreground": "#000000", "background": "#ffffff"})).unwrap();
    // Starting on a foreground pixel: paints background.
    s.execute("paint.pencil", json!({"points": [[20, 10], [20, 25]], "size": 3, "autoErase": true})).unwrap();
    assert_eq!(rgba(&s, 20, 22), [1.0, 1.0, 1.0, 1.0]);
    // Starting elsewhere: paints foreground.
    s.execute("paint.pencil", json!({"points": [[40, 25], [40, 28]], "size": 3, "autoErase": true})).unwrap();
    assert_eq!(rgba(&s, 40, 26), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn mixer_brush_reservoir_and_cleaning() {
    // The load lasts for a length of stroke (390 px at the lowest Load), so the stroke is longer.
    let mut s = session(800, 30);
    s.execute("tools.setColors", json!({"foreground": "#ff0000"})).unwrap();
    s.execute(
        "paint.mixerBrush",
        json!({"points": [[5, 15], [795, 15]], "size": 8, "wet": 0, "load": 0, "mix": 0, "brush": {"pressureSize": false, "spacing": 0.25}}),
    )
    .unwrap();
    assert!(rgba(&s, 10, 15)[3] > 0.95 && rgba(&s, 790, 15)[3] < 0.5, "low load dries out");
    assert!(s.tools.mixer.pickup.is_none(), "cleaned after stroke");
    // Wet, not cleaned: the pickup persists into the session.
    s.execute("paint.mixerBrush", json!({"points": [[5, 5], [100, 5]], "size": 8, "wet": 100, "mix": 80, "cleanAfterStroke": false})).unwrap();
    assert!(s.tools.mixer.pickup.is_some());
    // Sample All Layers path runs.
    s.execute("paint.mixerBrush", json!({"points": [[5, 25], [50, 25]], "size": 6, "sampleAllLayers": true})).unwrap();
}

#[test]
fn color_replacement_modes() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 60, "height": 40, "background": "#33993f"})).unwrap();
    s.execute("tools.setColors", json!({"foreground": "#ff0000"})).unwrap();
    let before = rgba(&s, 30, 20);
    s.execute("paint.colorReplacement", json!({"points": [[10, 20], [50, 20]], "size": 20, "mode": "color", "tolerance": 20})).unwrap();
    let c = rgba(&s, 30, 20);
    let lum = |c: [f32; 4]| photocraft_color::blend::lum([c[0], c[1], c[2]]);
    assert!(c[0] > c[1], "{c:?}");
    assert!((lum(c) - lum(before)).abs() < 0.02);
    s.execute("paint.colorReplacement", json!({"points": [[10, 5], [50, 5]], "size": 6, "mode": "luminosity", "sampling": "once", "limits": "discontiguous"}))
        .unwrap();
    assert!((lum(rgba(&s, 30, 5)) - 0.3).abs() < 0.02);
    assert!(s.execute("paint.colorReplacement", json!({"points": [[1, 1]], "mode": "bogus"})).is_err());
}

#[test]
fn presets_save_load_delete_round_trip() {
    let mut s = session(10, 10);
    let n0 = s.execute("brush.presets.list", json!({})).unwrap()["presets"].as_array().unwrap().len();
    assert!(n0 >= 12);
    s.execute("brush.presets.save", json!({"name": "Mine", "brush": {"size": 77, "scattering": {"enabled": true, "count": 3}}})).unwrap();
    let list = s.execute("brush.presets.list", json!({"full": true})).unwrap();
    let mine = list["presets"].as_array().unwrap().iter().find(|p| p["name"] == "Mine").unwrap().clone();
    assert_eq!(mine["brush"]["size"], 77.0);
    assert_eq!(mine["brush"]["scattering"]["count"], 3);
    // Round trip: select it, read it back.
    let b = s.execute("tools.setBrush", json!({"preset": "mine"})).unwrap();
    assert_eq!(b["size"], 77.0);
    let back: BrushSettings = serde_json::from_value(s.execute("brush.get", json!({})).unwrap()).unwrap();
    assert_eq!(back, s.tools.brush);
    // Overwrite, then delete.
    s.execute("brush.presets.save", json!({"name": "Mine"})).unwrap();
    assert_eq!(s.tools.presets.len(), n0 + 1);
    s.execute("brush.presets.delete", json!({"name": "Mine"})).unwrap();
    assert_eq!(s.tools.presets.len(), n0);
    assert!(s.execute("brush.presets.delete", json!({"name": "Mine"})).is_err());
    assert!(s.execute("brush.presets.save", json!({})).is_err());
}

#[test]
fn preset_names_longer_than_rename_allows_are_refused() {
    let mut s = session(40, 40);
    s.edit("setup", |doc, active| {
        doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(10, 12, 16, 16), &[0.0, 0.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    s.execute("select.rect", json!({"x": 5, "y": 5, "width": 20, "height": 20})).unwrap();
    let before = s.tools.presets.clone();
    let long = "x".repeat(crate::brush_preset_cmds::MAX_NAME + 1);
    assert!(s.execute("brush.presets.save", json!({"name": long})).is_err());
    assert!(s.execute("brush.defineFromSelection", json!({"name": long})).is_err());
    assert_eq!(s.tools.presets, before);
    let longest = "x".repeat(crate::brush_preset_cmds::MAX_NAME);
    s.execute("brush.presets.save", json!({"name": longest})).unwrap();
    s.execute("brush.presets.rename", json!({"name": longest, "newName": "Short"})).unwrap();
}

#[test]
fn set_brush_merges_fields() {
    let mut s = session(10, 10);
    s.execute("tools.setBrush", json!({"size": 55, "shapeDynamics": {"enabled": true, "size": {"jitter": 0.5}}})).unwrap();
    s.execute("tools.setBrush", json!({"shapeDynamics": {"angle": {"jitter": 0.25}}})).unwrap();
    let b = &s.tools.brush;
    assert_eq!(b.size, 55.0);
    assert!(b.shape_dynamics.enabled && b.shape_dynamics.size.jitter == 0.5 && b.shape_dynamics.angle.jitter == 0.25);
    s.execute("tools.setBrush", json!({"reset": true})).unwrap();
    assert_eq!(s.tools.brush, BrushSettings::default());
    // Protect texture carries the pattern across textured presets.
    s.execute("tools.setBrush", json!({"preset": "Chalk", "protectTexture": true})).unwrap();
    let chalk_pattern = s.tools.brush.texture.pattern.clone();
    s.execute("tools.setBrush", json!({"preset": "Canvas Texture"})).unwrap();
    assert_eq!(s.tools.brush.texture.pattern, chalk_pattern);
}

#[test]
fn set_brush_keeps_untouched_bitmaps_and_replaces_touched_ones() {
    let tile = |w, h, k: u32| GrayTile::from_fn(w, h, move |x, y| ((x * k + y) % 5) as f32 / 4.0);
    let base = BrushSettings {
        tip: TipShape::Sampled(tile(900, 700, 3)),
        dual_brush: photocraft_paint::DualBrush { tip: TipShape::Sampled(tile(30, 20, 2)), ..Default::default() },
        texture: photocraft_paint::Texture { pattern: photocraft_paint::Pattern::Tile(tile(64, 64, 1)), ..Default::default() },
        ..Default::default()
    };
    let cmd = "tools.setBrush";
    // Untouched bitmaps survive any patch that doesn't name them.
    for patch in [json!({"size": 12}), json!({"dualBrush": {"size": 9}}), json!({"texture": {"depth": 0.5}}), json!({})] {
        let b = merge_brush(&base, &patch, cmd).unwrap();
        assert_eq!((&b.tip, &b.dual_brush.tip, &b.texture.pattern), (&base.tip, &base.dual_brush.tip, &base.texture.pattern), "{patch}");
    }
    let b = merge_brush(&base, &json!({"size": 12, "dualBrush": {"size": 9}}), cmd).unwrap();
    assert_eq!((b.size, b.dual_brush.size), (12.0, 9.0));
    // Named ones are replaced.
    let b = merge_brush(
        &base,
        &json!({"tip": "round", "dualBrush": {"tip": "round"}, "texture": {"pattern": {"procedural": {"style": "dots", "size": 32, "seed": 2}}}}),
        cmd,
    )
    .unwrap();
    assert_eq!((&b.tip, &b.dual_brush.tip), (&TipShape::Round, &TipShape::Round));
    assert!(matches!(b.texture.pattern, photocraft_paint::Pattern::Procedural { size: 32, .. }));
    // A section replaced by a non-object is an error, not a silently kept bitmap.
    assert!(merge_brush(&base, &json!({"dualBrush": 3}), cmd).is_err());
    assert!(merge_brush(&base, &json!(null), cmd).is_err());
    // Speed: a panel edit on a big imported tip doesn't base64 the tip.
    let big = BrushSettings { tip: TipShape::Sampled(tile(2500, 2500, 7)), ..Default::default() };
    let t0 = std::time::Instant::now();
    for i in 0..10 {
        merge_brush(&big, &json!({"size": 10 + i}), cmd).unwrap();
    }
    let ms = t0.elapsed().as_secs_f64() * 100.0;
    eprintln!("merge_brush on a 2500 px tip: {ms:.2} ms per edit");
}

#[test]
fn define_brush_from_selection() {
    let mut s = session(40, 40);
    assert!(s.execute("brush.defineFromSelection", json!({"name": "Blob"})).is_err(), "needs a selection");
    // A black 6×4 block inside a larger selection.
    s.edit("setup", |doc, active| {
        doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(10, 12, 16, 16), &[0.0, 0.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    s.execute("select.rect", json!({"x": 5, "y": 5, "width": 20, "height": 20})).unwrap();
    let r = s.execute("brush.defineFromSelection", json!({"name": "Blob"})).unwrap();
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(6), Some(4)));
    assert_eq!(s.tools.brush.size, 6.0);
    assert!(matches!(&s.tools.brush.tip, TipShape::Sampled(t) if t.width == 6 && t.height == 4 && t.get(0, 0) == 1.0));
    assert!(s.tools.presets.iter().any(|p| p.name == "Blob"));
    // Paint with it.
    s.execute("select.deselect", json!({})).unwrap();
    s.execute("paint.stroke", json!({"points": [[30, 32]], "color": "#ff0000"})).unwrap();
    assert!(rgba(&s, 30, 32)[3] > 0.9);
}

#[test]
fn works_on_cmyk_and_16_bit() {
    for (mode, depth) in [("cmyk", 8), ("rgb", 16), ("grayscale", 32)] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 60, "height": 30, "mode": mode, "depth": depth})).unwrap();
        s.execute("paint.stroke", json!({"points": [[5, 15], [55, 15]], "preset": "Chalk", "color": "#000000"})).unwrap();
        s.execute("paint.pencil", json!({"points": [[5, 5], [55, 5]], "size": 2, "color": "#000000"})).unwrap();
        assert!(rgba(&s, 30, 5)[0] < 0.2, "{mode}/{depth}: {:?}", rgba(&s, 30, 5));
    }
}

#[test]
fn brush_blend_mode_multiply() {
    // Painting with a blend mode (options-bar "Mode"): blue × yellow = black (Multiply).
    let fill = |s: &mut Session| {
        s.edit("bg", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(0, 0, 40, 40), &[1.0, 1.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    };
    let mut s = session(40, 40);
    fill(&mut s);
    s.execute("paint.stroke", json!({"points": [[5, 20], [35, 20]], "size": 12, "color": "#0000ff", "mode": "multiply", "brush": {"hardness": 1.0}})).unwrap();
    let c = rgba(&s, 20, 20);
    assert!(c[0] < 0.1 && c[1] < 0.1 && c[2] < 0.1, "multiply blue×yellow ≈ black: {c:?}");
    // Normal mode paints opaque blue at the same spot.
    let mut s2 = session(40, 40);
    fill(&mut s2);
    s2.execute("paint.stroke", json!({"points": [[5, 20], [35, 20]], "size": 12, "color": "#0000ff", "brush": {"hardness": 1.0}})).unwrap();
    let n = rgba(&s2, 20, 20);
    assert!(n[2] > 0.9 && n[0] < 0.1, "normal paints blue: {n:?}");
}

#[test]
fn eraser_on_background_layer_paints_the_background_colour() {
    // Issue #15: erasing the Background layer (locked transparency) must paint the background
    // colour, not silently do nothing (opacity can't be removed there).
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 20, "height": 20, "background": "white"})).unwrap();
    s.execute("tools.setColors", json!({"background": "#ff0000"})).unwrap();
    s.execute("paint.stroke", json!({"points": [[2, 10], [18, 10]], "size": 8, "erase": true, "brush": {"hardness": 1.0}})).unwrap();
    let st = s.active().unwrap();
    let c = st.doc.layers[0].surface().unwrap().rgba(10, 10);
    assert!(c[0] > 0.9 && c[1] < 0.1 && c[2] < 0.1 && c[3] > 0.99, "erased to opaque background red: {c:?}");
    // A corner the stroke didn't touch stays white.
    let w = st.doc.layers[0].surface().unwrap().rgba(10, 2);
    assert!(w[0] > 0.9 && w[1] > 0.9 && w[2] > 0.9, "untouched stays white: {w:?}");
}

#[test]
fn live_stroke_matches_the_committed_stroke() {
    // The canvas previews strokes with `LiveStroke`; it must show what `paint.stroke` commits
    // (soft edge, scatter seed), not a stand-in.
    let mut s = session(200, 100);
    let pts = [[10.0, 50.0, 1.0], [60.0, 30.0, 0.7], [120.0, 60.0, 0.9], [180.0, 40.0, 1.0]];
    let p = json!({"points": [pts[0]], "preset": "Spatter", "brush": {"hardness": 0.0}, "smoothing": 0.0, "target": "pixels"});
    let mut live = LiveStroke::begin(&s, &p).unwrap();
    for c in pts[1..].chunks(2) {
        let sp: Vec<StrokePoint> = c.iter().map(|q| StrokePoint::new(q[0], q[1], q[2] as f32)).collect();
        assert!(!live.push(&sp).unwrap().is_empty());
    }
    let mut commit = p.clone();
    commit["points"] = json!(pts);
    commit["seed"] = json!(live.seed);
    s.execute("paint.stroke", commit).unwrap();
    let shown = live.doc.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().clone();
    assert!(same_pixels(&shown, &surface(&s), Rect::new(0, 0, 200, 100)));
    assert!((0..100).any(|y| (0..200).any(|x| (0.05..0.95).contains(&shown.rgba(x, y)[3]))), "soft edge previewed");
    // Bad input is an error, not a panic.
    assert!(LiveStroke::begin(&s, &json!({"points": []})).is_err());
    assert!(LiveStroke::begin(&s, &json!({"points": [[1, 1]], "target": {"channel": 9}})).is_err());
    assert!(LiveStroke::begin(&Session::new(), &json!({"points": [[1, 1]]})).is_err());
}

#[test]
fn a_stroke_cut_short_by_the_dab_area_budget_says_so() {
    // About 40 dabs of a hard 20 px brush fit; a 380 px line at 25 % spacing needs about 76.
    DAB_AREA_BUDGET.set(Some(20_000));
    let line = |to: f64| json!({"points": [[10, 50], [to, 50]], "brush": {"size": 20, "hardness": 1.0, "spacing": 0.25}});
    let mut s = session(400, 100);
    let short = s.execute("paint.stroke", line(40.0)).unwrap();
    assert!(short.get("warnings").is_none(), "{short}");
    let r = s.execute("paint.stroke", line(390.0)).unwrap();
    assert_eq!(r["warnings"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(rgba(&s, 100, 50)[3] > 0.99 && rgba(&s, 380, 50)[3] == 0.0, "the first dabs paint, the rest do not");
    // The same when the commit reuses the live stroke's pixels.
    let mut s = session(400, 100);
    let mut p = line(390.0);
    let live = LiveStroke::begin(&s, &p).unwrap();
    p["seed"] = json!(live.seed);
    s.prepare_live_commit(live);
    let reused = s.execute("paint.stroke", p).unwrap();
    assert_eq!(s.live_commits_reused(), 1);
    assert_eq!(reused, r);
}

#[test]
fn stroke_coordinate_validation_keeps_the_existing_bounds() {
    let edges = [StrokePoint::new(-MAX_COORD, MAX_COORD, 1.0), StrokePoint::new(MAX_COORD, -MAX_COORD, 1.0)];
    assert!(check_coords(&edges, "paint.stroke").is_ok());
    assert!(check_coords(&[], "paint.stroke").is_ok(), "an empty live update is allowed");
    for (x, y) in [(MAX_COORD + 1.0, 0.0), (0.0, -MAX_COORD - 1.0), (f64::NAN, 0.0), (0.0, f64::INFINITY)] {
        assert!(check_coords(&[StrokePoint::new(x, y, 1.0)], "paint.stroke").is_err());
    }
    // The command parser still rejects empty strokes and shares the same inclusive boundary.
    assert!(parse_points(&json!({"points": []}), "paint.stroke").is_err());
    assert!(parse_points(&json!({"points": [[MAX_COORD, -MAX_COORD]]}), "paint.stroke").is_ok());
}

#[test]
fn live_brush_and_pencil_reject_invalid_batches_without_changing_the_preview() {
    // Upstream c88dbd26.
    for depth in [8, 16, 32] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 32, "height": 32, "depth": depth, "background": "transparent"})).unwrap();
        let st = s.active().unwrap();
        let (doc, revision, history) = (st.doc.clone(), st.revision, st.history.past_len());
        let id = st.active_layer.unwrap();
        for (cmd, erase) in [("paint.stroke", false), ("paint.stroke", true), ("paint.pencil", false)] {
            let p = json!({"points": [[8, 16]], "size": 4, "erase": erase, "seed": 7});
            let mut live = LiveStroke::begin_with(&s, cmd, &p).unwrap();
            let mut control = LiveStroke::begin_with(&s, cmd, &p).unwrap();
            // NaN first: on an unguarded renderer this fails without starting the enormous segment.
            for (x, y) in [(f64::NAN, 16.0), (16.0, f64::NAN), (f64::INFINITY, 16.0), (16.0, f64::NEG_INFINITY), (1e300, 16.0), (16.0, -MAX_COORD - 1.0)] {
                let shown = live.doc.clone();
                let bounds = live.bounds();
                let batch = [StrokePoint::new(12.0, 18.0, 1.0), StrokePoint::new(x, y, 1.0)];
                let err = live.push(&batch).unwrap_err();
                assert!(matches!(err, EngineError::BadParams { cmd: ref actual, ref msg }
                    if actual == cmd && msg.contains("point coordinates must be finite")));
                assert!(std::sync::Arc::ptr_eq(&shown, &live.doc), "reject the whole batch before touching the preview");
                assert_eq!(live.bounds(), bounds);
            }
            // A rejected batch must not advance the renderer; resuming is identical to never
            // receiving it. Ordinary off-canvas points remain valid too.
            let next = [StrokePoint::new(-4.0, 16.0, 1.0), StrokePoint::new(24.0, 16.0, 1.0)];
            assert_eq!(live.push(&next).unwrap(), control.push(&next).unwrap());
            assert_eq!(live.bounds(), control.bounds());
            let (got, want) = (live.doc.layer(id).unwrap().surface().unwrap(), control.doc.layer(id).unwrap().surface().unwrap());
            assert!(same_pixels(got, want, live.bounds()));
            assert_eq!(got.content_bounds(), want.content_bounds());
        }
        let st = s.active().unwrap();
        assert!(std::sync::Arc::ptr_eq(&doc, &st.doc));
        assert_eq!((st.revision, st.history.past_len()), (revision, history));
    }
}

#[test]
fn live_pencil_matches_the_committed_pencil_and_auto_erases() {
    let mut s = session(80, 40);
    s.execute("tools.setColors", json!({"foreground": "#000000", "background": "#ffffff"})).unwrap();
    // A soft, low-flow session brush: the Pencil is still hard, aliased and full flow.
    s.execute("tools.setBrush", json!({"brush": {"size": 3, "hardness": 0.0, "flow": 0.3}})).unwrap();
    let pts = [[5.0, 5.0, 1.0], [30.2, 17.7, 0.6], [70.0, 33.0, 1.0]];
    for (auto, start) in [(false, pts[0]), (true, [30.4, 17.2, 1.0])] {
        let p = json!({"points": [start], "autoErase": auto, "smoothing": 0.0});
        let mut live = LiveStroke::begin_with(&s, "paint.pencil", &p).unwrap();
        let rest: Vec<StrokePoint> = pts.iter().map(|q| StrokePoint::new(q[0], q[1], q[2] as f32)).collect();
        live.push(&rest).unwrap();
        let mut commit = p.clone();
        let mut all = vec![start];
        all.extend(pts);
        commit["points"] = json!(all);
        commit["seed"] = json!(live.seed);
        s.execute("paint.pencil", commit).unwrap();
        let shown = live.doc.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().clone();
        assert!(same_pixels(&shown, &surface(&s), Rect::new(0, 0, 80, 40)), "auto erase {auto}");
        for y in 0..40 {
            for x in 0..80 {
                let a = shown.rgba(x, y)[3];
                assert!(a == 0.0 || a == 1.0, "partial alpha {a} at ({x},{y})");
            }
        }
    }
    // The second stroke started on the first one's black: Auto Erase painted white.
    assert_eq!(rgba(&s, 70, 33), [1.0, 1.0, 1.0, 1.0]);
    // Only the Brush and the Pencil stroke live.
    assert!(LiveStroke::begin_with(&s, "paint.mixerBrush", &json!({"points": [[1, 1]]})).is_err());
    assert!(LiveStroke::begin_with(&s, "paint.pencil", &json!({"points": "none"})).is_err());
}

#[test]
fn live_stroke_equals_the_commit_at_every_zoom_with_smoothing() {
    // #189: the preview while dragging must be the committed stroke (within 1/255), with a soft
    // brush on an opaque Background with content, at any zoom (the smoothing string scales with
    // it), with smoothing on, pressure, 8 and 16 bits, and points fed one pointer move at a time.
    let pts: Vec<[f64; 3]> = (0..40)
        .map(|i| {
            let t = f64::from(i) / 39.0;
            [40.0 + 120.0 * t, 60.0 + 30.0 * (t * 7.0).sin(), 0.3 + 0.7 * t]
        })
        .collect();
    for depth in [8, 16] {
        for zoom in [0.25, 1.0, 4.0, 16.0] {
            for (amount, pulled) in [(0.1, false), (0.5, false), (0.3, true)] {
                let mut s = Session::new();
                s.execute("file.new", json!({"width": 200, "height": 120, "depth": depth, "background": "white"})).unwrap();
                s.execute("edit.fill", json!({"color": "#1a2550"})).unwrap();
                s.execute("paint.stroke", json!({"points": [[20, 20], [180, 100]], "size": 8, "hardness": 1.0, "color": "#ffffff"})).unwrap();
                s.tools.foreground = [0.0, 0.0, 0.0, 1.0];
                let brush = json!({"size": 40, "hardness": 0.0, "pressureSize": true, "smoothing": {"amount": amount, "pulledString": pulled}});
                let p = json!({"points": [pts[0]], "brush": brush, "zoom": zoom, "target": "pixels"});
                let mut live = LiveStroke::begin(&s, &p).unwrap();
                for q in &pts[1..] {
                    live.push(&[StrokePoint::new(q[0], q[1], q[2] as f32)]).unwrap();
                }
                let mut commit = p.clone();
                commit["points"] = json!(pts);
                commit["seed"] = json!(live.seed);
                s.execute("paint.stroke", commit).unwrap();
                let shown = live.doc.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().clone();
                let done = surface(&s);
                let worst = (0..120).flat_map(|y| (0..200).map(move |x| (x, y))).map(|(x, y)| {
                    let (a, b) = (shown.rgba(x, y), done.rgba(x, y));
                    (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, f32::max)
                });
                let worst = worst.fold(0.0f32, f32::max);
                let label = format!("depth {depth}, zoom {zoom}, smoothing {amount} (pulled string {pulled})");
                assert!(worst <= 1.0 / 255.0, "{label}: preview differs from the commit by {worst}");
                // Not two blank canvases: the soft stroke is there, edge included.
                assert!(done.rgba(40, 60)[0] < 0.1 && (0.05..0.9).contains(&done.rgba(40, 60 - 14)[2]), "{label}: soft stroke");
            }
        }
    }
}

#[test]
fn new_brush_controls_round_trip_through_set_brush() {
    let mut s = session(40, 40);
    let patch = json!({
        "spacingEnabled": false,
        "shapeDynamics": {"tiltScale": 1.5, "brushProjection": true},
        "transfer": {"wetness": {"jitter": 0.3, "control": "penPressure"}, "mix": {"jitter": 0.6, "minimum": 0.2}},
        "locks": {"shapeDynamics": true, "texture": true, "noise": true},
        "mixer": {"wet": 0.8, "load": 0.25, "mix": 0.4, "flow": 0.9, "sampleAllLayers": true},
    });
    s.execute("tools.setBrush", json!({ "brush": patch })).unwrap();
    let b = &s.tools.brush;
    assert!(!b.spacing_enabled && b.shape_dynamics.brush_projection && b.shape_dynamics.tilt_scale == 1.5);
    assert_eq!(b.transfer.wetness.control, photocraft_paint::Control::PenPressure);
    assert_eq!((b.transfer.mix.jitter, b.transfer.mix.minimum), (0.6, 0.2));
    assert!(b.locks.shape_dynamics && b.locks.texture && b.locks.noise && !b.locks.scattering);
    assert_eq!((b.mixer.wet, b.mixer.load, b.mixer.mix, b.mixer.flow, b.mixer.sample_all_layers), (0.8, 0.25, 0.4, 0.9, true));
    // brush.get reports them, and a fresh session gets the same brush from the reported JSON.
    let got = s.execute("brush.get", json!({})).unwrap();
    for (path, want) in [
        ("/spacingEnabled", json!(false)),
        ("/shapeDynamics/tiltScale", json!(1.5)),
        ("/shapeDynamics/brushProjection", json!(true)),
        ("/transfer/wetness/control", json!("penPressure")),
        ("/locks/texture", json!(true)),
        ("/mixer/sampleAllLayers", json!(true)),
        ("/mixer/load", json!(0.25)),
    ] {
        assert_eq!(got.pointer(path), Some(&want), "{path}");
    }
    let mut t = session(40, 40);
    t.execute("tools.setBrush", json!({ "brush": got })).unwrap();
    assert_eq!(t.tools.brush, s.tools.brush);
    // Locked sections survive picking a preset through the command.
    s.execute("tools.setBrush", json!({"preset": "Chalk"})).unwrap();
    assert!(s.tools.brush.shape_dynamics.brush_projection && s.tools.brush.locks.texture);
    // Wrong types are errors and leave the brush alone.
    let before = s.tools.brush.clone();
    for bad in
        [json!({"spacingEnabled": 3}), json!({"locks": {"texture": "yes"}}), json!({"mixer": {"wet": "wet"}}), json!({"shapeDynamics": {"tiltScale": []}})]
    {
        assert!(s.execute("tools.setBrush", json!({ "brush": bad })).is_err());
    }
    assert_eq!(s.tools.brush, before);
}

#[test]
fn mixer_brush_uses_the_brush_mixer_settings() {
    // The load lasts for a length of stroke (390 px at the lowest Load), so the stroke is longer.
    let mut s = session(800, 30);
    s.execute("tools.setColors", json!({"foreground": "#ff0000"})).unwrap();
    // No wet/load params: the brush's Mixer settings (a dry brush with 0 % Load) apply.
    s.execute("tools.setBrush", json!({"brush": {"pressureSize": false, "spacing": 0.25, "mixer": {"wet": 0, "load": 0, "mix": 0}}})).unwrap();
    s.execute("paint.mixerBrush", json!({"points": [[5, 15], [795, 15]], "size": 8})).unwrap();
    assert!(rgba(&s, 10, 15)[3] > 0.95 && rgba(&s, 790, 15)[3] < 0.5, "the brush's 0 % Load dries out");
    // A param still overrides the brush.
    s.execute("paint.mixerBrush", json!({"points": [[5, 5], [795, 5]], "size": 8, "load": 100})).unwrap();
    assert!(rgba(&s, 790, 5)[3] > 0.95);
}

#[test]
fn coalesced_set_brush_calls_journal_once_per_gesture() {
    let mut s = session(20, 20);
    let n = s.journal.len();
    for k in 1..=10 {
        s.execute("tools.setBrush", json!({"brush": {"opacity": k as f32 / 20.0}, "coalesce": "bar:1"})).unwrap();
        s.execute("brush.get", json!({})).unwrap();
    }
    s.execute("tools.setBrush", json!({"brush": {"shapeDynamics": {"tiltScale": 0.5}}, "coalesce": "bar:1"})).unwrap();
    assert_eq!(s.journal.len(), n + 1, "one gesture, one entry");
    let (id, p) = s.journal.last().unwrap();
    assert_eq!(id, "tools.setBrush");
    assert_eq!(p["brush"], json!({"opacity": 0.5, "shapeDynamics": {"tiltScale": 0.5}}));
    // A new gesture is a new entry; so is an uncoalesced call.
    s.execute("tools.setBrush", json!({"brush": {"flow": 0.5}, "coalesce": "bar:2"})).unwrap();
    s.execute("tools.setBrush", json!({"brush": {"flow": 0.4}, "coalesce": "bar:2"})).unwrap();
    s.execute("tools.setBrush", json!({"brush": {"size": 33}})).unwrap();
    assert_eq!(s.journal.len(), n + 3);
    // Another command in between ends the gesture.
    s.execute("tools.setBrush", json!({"brush": {"size": 34}, "coalesce": "bar:3"})).unwrap();
    s.execute("paint.stroke", json!({"points": [[2, 2], [10, 10]]})).unwrap();
    s.execute("tools.setBrush", json!({"brush": {"size": 35}, "coalesce": "bar:3"})).unwrap();
    assert_eq!(s.journal.len(), n + 6);
    // Replay gives the same brush.
    let mut t = session(20, 20);
    for (id, p) in s.journal.iter().skip(1) {
        t.execute(id, p.clone()).unwrap();
    }
    assert_eq!(t.tools.brush, s.tools.brush);
}

/// local-image: the Behind and Clear painting modes (Photoshop's, listed after Dissolve).
#[test]
fn behind_and_clear_modes() {
    let mut s = session(80, 40);
    s.execute("paint.stroke", json!({"points": [[4, 20], [36, 20]], "size": 8, "color": "#ff0000"})).unwrap();
    // Behind: the red stays on top, the blue only lands where the layer was transparent.
    s.execute("paint.stroke", json!({"points": [[4, 20], [70, 20]], "size": 8, "color": "#0000ff", "mode": "behind"})).unwrap();
    assert_eq!(rgba(&s, 20, 20), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(rgba(&s, 60, 20), [0.0, 0.0, 1.0, 1.0]);
    // Clear: erases to transparency like the Eraser.
    s.execute("paint.stroke", json!({"points": [[10, 20], [30, 20]], "size": 8, "mode": "clear"})).unwrap();
    assert_eq!(rgba(&s, 20, 20)[3], 0.0);
    // The brush's own painting mode works the same way.
    s.tools.brush.paint_mode = photocraft_paint::brush::PaintMode::Behind;
    s.execute("paint.stroke", json!({"points": [[50, 5], [70, 5]], "size": 4, "color": "#00ff00"})).unwrap();
    assert_eq!(rgba(&s, 60, 5), [0.0, 1.0, 0.0, 1.0]);
}

/// Every pixel of every layer, bit for bit (`f32::to_bits`), over the document.
fn layer_bits(s: &Session) -> Vec<u32> {
    let d = &s.active().unwrap().doc;
    let b = d.bounds();
    let mut out = Vec::new();
    for (_, _, l) in d.walk() {
        if let Some(surf) = l.surface() {
            out.extend(surf.read_region(b).iter().map(|v| v.to_bits()));
        }
        if let Some(m) = &l.mask {
            out.extend(m.surface.read_region(b).iter().map(|v| v.to_bits()));
        }
    }
    out
}

/// A document with content to paint over: an opaque fill, a stroke and a soft gap.
fn painted_session(depth: u32, selection: bool) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 260, "height": 180, "depth": depth, "background": "white"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.fill", json!({"color": "#3a6090"})).unwrap();
    s.execute("paint.stroke", json!({"points": [[10, 10], [250, 170]], "size": 30, "hardness": 0.0, "erase": true})).unwrap();
    s.execute("tools.setColors", json!({"foreground": "#d04020", "background": "#20e060"})).unwrap();
    if selection {
        s.execute("select.rect", json!({"x": 30, "y": 20, "width": 180, "height": 120, "ellipse": true, "feather": 6})).unwrap();
    }
    s
}

#[test]
fn committing_a_live_stroke_reuses_its_pixels_bit_for_bit() {
    // Mouse-up hands the live stroke to the commit (`Session::prepare_live_commit`) instead of
    // rendering the whole stroke again: the document, damage rect, history and undo must be
    // exactly what rendering it from its points gives, for many brushes, at 8 and 16 bits.
    let pts: Vec<[f64; 3]> = (0..320)
        .map(|i| {
            let t = f64::from(i) / 319.0;
            [20.0 + 220.0 * t + (t * 31.0).sin() * 6.0, 90.0 + 60.0 * (t * 9.0).sin(), 0.25 + 0.75 * (t * 5.0).cos().abs()]
        })
        .collect();
    let cases: Vec<(&str, &str, Value, bool)> = vec![
        ("hard round", "paint.stroke", json!({"brush": {"size": 18, "hardness": 1.0, "spacing": 0.1}}), false),
        (
            "soft round, smoothing, pressure",
            "paint.stroke",
            json!({"brush": {"size": 40, "hardness": 0.0, "pressureSize": true, "smoothing": {"amount": 0.45}}}),
            false,
        ),
        (
            "textured dual",
            "paint.stroke",
            json!({"brush": {
                "size": 65, "hardness": 0.2,
                "texture": {"enabled": true, "eachTip": true, "pattern": {"tile": {"width": 2, "height": 2, "data": [0.0, 0.6, 0.3, 1.0]}}},
                "dualBrush": {"enabled": true, "size": 42, "hardness": 0.4}
            }}),
            false,
        ),
        ("spatter preset", "paint.stroke", json!({"preset": "Spatter", "zoom": 0.5}), false),
        (
            "scatter, dual brush, colour dynamics, wet edges, noise",
            "paint.stroke",
            json!({"brush": {"size": 26, "hardness": 0.4, "scattering": {"enabled": true}, "dualBrush": {"enabled": true, "size": 12}, "colorDynamics": {"enabled": true, "hueJitter": 0.3}, "wetEdges": true, "noise": true}}),
            false,
        ),
        (
            "multiply at 50%, in a feathered selection",
            "paint.stroke",
            json!({"mode": "multiply", "opacity": 0.5, "brush": {"size": 30, "hardness": 0.7}}),
            true,
        ),
        ("dissolve", "paint.stroke", json!({"mode": "dissolve", "brush": {"size": 22, "hardness": 0.2}}), false),
        ("eraser", "paint.stroke", json!({"erase": true, "brush": {"size": 34, "hardness": 0.3, "pressureOpacity": true}}), false),
        ("pencil", "paint.pencil", json!({"size": 7}), false),
        ("pencil with auto erase", "paint.pencil", json!({"size": 5, "autoErase": true}), false),
        ("layer mask", "paint.stroke", json!({"target": "mask", "brush": {"size": 28, "hardness": 0.5}}), false),
        (
            "symmetry, soft round with smoothing",
            "paint.stroke",
            json!({"__symmetry": true, "brush": {"size": 36, "hardness": 0.1, "smoothing": {"amount": 0.3}}}),
            false,
        ),
        ("symmetry, spatter, in a selection", "paint.stroke", json!({"__symmetry": true, "preset": "Spatter"}), true),
        ("symmetry, pencil", "paint.pencil", json!({"__symmetry": true, "size": 4}), false),
    ];
    for depth in [8, 16, 32] {
        for (label, cmd, extra, selection) in &cases {
            let label = format!("{label} ({depth}-bit)");
            let (mut live_s, mut replay) = (painted_session(depth, *selection), painted_session(depth, *selection));
            let mut extra = extra.clone();
            let symmetric = extra.as_object_mut().and_then(|o| o.remove("__symmetry")).is_some();
            for s in [&mut live_s, &mut replay] {
                if extra.get("target").and_then(Value::as_str) == Some("mask") {
                    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
                }
                if symmetric {
                    s.execute("path.set", json!({"name": "work", "path": {"subpaths": [{"closed": false, "knots": [[130, 0], [130, 180]]}]}})).unwrap();
                    s.execute("paint.symmetryFromPath", json!({"name": "work"})).unwrap();
                }
            }
            let before = layer_bits(&live_s);
            let mut p = extra.clone();
            p["points"] = json!([pts[0]]);
            p["freehand"] = json!(true);
            let mut live = LiveStroke::begin_with(&live_s, cmd, &p).unwrap();
            // Pointer moves of varying sizes, like the canvas feeds them.
            let document_ptr = std::sync::Arc::as_ptr(&live.doc);
            let mut i = 1;
            let mut n = 1;
            while i < pts.len() {
                let end = (i + n).min(pts.len());
                let sp: Vec<StrokePoint> = pts[i..end].iter().map(|q| StrokePoint::new(q[0], q[1], q[2] as f32)).collect();
                live.push(&sp).unwrap();
                assert_eq!(document_ptr, std::sync::Arc::as_ptr(&live.doc), "{label}: document cloned per push");
                i = end;
                n = n % 5 + 1;
            }
            p["points"] = json!(pts);
            p["seed"] = json!(live.seed);
            live_s.prepare_live_commit(live);
            let a = live_s.execute(cmd, p.clone()).unwrap();
            assert_eq!(live_s.live_commits_reused(), 1, "{label}: the commit rendered the stroke again");
            let b = replay.execute(cmd, p).unwrap();
            assert_eq!(replay.live_commits_reused(), 0);
            assert_eq!(a, b, "{label}: damage");
            let (da, db) = (live_s.active().unwrap(), replay.active().unwrap());
            assert_eq!(da.last_damage, db.last_damage, "{label}");
            assert_eq!(da.history.entries(), db.history.entries(), "{label}: history");
            let painted = layer_bits(&live_s);
            assert_ne!(painted, before, "{label}: nothing painted");
            assert!(painted == layer_bits(&replay), "{label}: committed pixels differ from rendering the stroke");
            // Undo and redo are the same too.
            live_s.execute("edit.undo", json!({})).unwrap();
            assert!(layer_bits(&live_s) == before, "{label}: undo");
            live_s.execute("edit.redo", json!({})).unwrap();
            assert!(layer_bits(&live_s) == painted, "{label}: redo");
        }
    }
}

#[test]
fn a_live_stroke_that_is_not_the_commit_is_not_reused() {
    let pts = [[20.0, 20.0, 1.0], [120.0, 80.0, 1.0], [200.0, 40.0, 1.0]];
    let p = json!({"points": [pts[0]], "size": 20});
    let stroke = |s: &Session| {
        let mut live = LiveStroke::begin(s, &p).unwrap();
        live.push(&pts[1..].iter().map(|q| StrokePoint::new(q[0], q[1], 1.0)).collect::<Vec<_>>()).unwrap();
        live
    };
    let commit = |seed: u64, points: &[[f64; 3]]| json!({"points": points, "size": 20, "seed": seed});
    // Different points, a different brush, or an edit in between: rendered from the points.
    let mut s = painted_session(8, false);
    let live = stroke(&s);
    let seed = live.seed;
    s.prepare_live_commit(live);
    s.execute("paint.stroke", commit(seed, &pts[..2])).unwrap();
    let mut s2 = painted_session(8, false);
    let live = stroke(&s2);
    s2.prepare_live_commit(live);
    s2.execute("tools.setColors", json!({"foreground": "#00ff00"})).unwrap();
    s2.execute("paint.stroke", commit(seed, &pts)).unwrap();
    let mut s3 = painted_session(8, false);
    let live = stroke(&s3);
    s3.execute("edit.fill", json!({"color": "#ffffff"})).unwrap();
    s3.prepare_live_commit(live);
    s3.execute("paint.stroke", commit(seed, &pts)).unwrap();
    assert_eq!(s.live_commits_reused() + s2.live_commits_reused() + s3.live_commits_reused(), 0);
    // The stroke the commit replays is the committed one.
    let mut fresh = painted_session(8, false);
    fresh.execute("paint.stroke", commit(seed, &pts[..2])).unwrap();
    assert!(layer_bits(&s) == layer_bits(&fresh));
}

/// A Scatter amount beyond the 1000 % maximum (the issue's 1e38, just above the maximum, or one
/// that only fits as infinity) is rejected naming the value, before the session brush changes, by
/// `tools.setBrush` and by a stroke's own brush patch; the maximum itself and an ordinary amount
/// above 100 % still paint (upstream 7fec6e94, #977).
#[test]
fn out_of_range_scatter_is_rejected_and_the_maximum_still_paints() {
    let new = || {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 32, "height": 32})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s
    };
    let scatter = |j: f64| json!({"scattering": {"enabled": true, "bothAxes": true, "scatter": {"jitter": j}}});
    let dual = |j: f64| json!({"dualBrush": {"enabled": true, "bothAxes": true, "size": 6, "scatter": j}});
    let stroke = json!({"points": [[10, 10]]});
    for (j, shown) in [(1e38, "1e38"), (10.01, "10.01"), (1e39, "inf"), (-1.0, "-1.0")] {
        for (patch, what) in [(scatter(j), "scatter"), (dual(j), "dual brush scatter")] {
            let mut s = new();
            let before = s.tools.brush.clone();
            let err = s.execute("tools.setBrush", json!({ "brush": patch.clone() })).unwrap_err();
            let msg = err.to_string();
            assert!(matches!(err, EngineError::BadParams { .. }) && msg.contains(what) && msg.contains(shown), "{j}: {msg}");
            assert_eq!(s.tools.brush, before, "a rejected scatter must not change the session brush");
            let (doc, revision) = (s.active().unwrap().doc.clone(), s.active().unwrap().revision);
            let err = paint_stroke(&mut s, &json!({"points": [[10, 10]], "brush": patch})).unwrap_err();
            assert!(matches!(err, EngineError::BadParams { .. }) && err.to_string().contains(shown), "{j}: {err}");
            assert!(std::sync::Arc::ptr_eq(&doc, &s.active().unwrap().doc) && s.active().unwrap().revision == revision);
        }
    }
    // The issue's repro, end to end: a stroke after the rejected update still paints normally.
    let mut s = new();
    assert!(s.execute("tools.setBrush", json!({ "brush": scatter(1e38) })).is_err());
    assert!(s.execute("paint.stroke", stroke.clone()).is_ok());
    // The maximum (1000 %) is accepted and paints a finite, well-formed dab.
    for patch in [scatter(10.0), dual(10.0)] {
        let mut s = new();
        s.execute("tools.setBrush", json!({ "brush": patch })).unwrap();
        let r = s.execute("paint.stroke", stroke.clone()).unwrap();
        let d: Vec<i64> = r["damage"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
        assert!(d[0].abs() < 1000 && d[1].abs() < 1000 && d[2] > 0 && d[3] > 0, "{r}");
    }
    // A scattered soft tip damages its full shoulder, beyond the nominal radius.
    let mut s = new();
    s.execute("tools.setBrush", json!({ "brush": scatter(2.0) })).unwrap();
    assert_eq!(s.execute("paint.stroke", stroke).unwrap(), json!({"damage": [15, 12, 27, 27]}));
}

#[test]
fn bigbrush_parallel_pixels_equal_serial_at_one_and_four_cores() {
    let cases = [
        json!({"size":90,"hardness":0.0,"pressureSize":false}),
        json!({"size":90,"hardness":1.0}),
        json!({"size":90,"hardness":0.0,"pressureSize":true,"pressureOpacity":true}),
        json!({"size":90,"hardness":0.3,"wetEdges":true,"noise":true}),
        json!({"size":90,"hardness":0.4,"colorDynamics":{"enabled":true,"hueJitter":0.3}}),
        json!({"size":90,"texture":{"enabled":true,"eachTip":true,"pattern":{"tile":{"width":2,"height":2,"data":[0.2,0.8,0.4,1.0]}}},"dualBrush":{"enabled":true,"size":70}}),
        json!({"size":90,"texture":{"enabled":true,"eachTip":false,"pattern":{"tile":{"width":2,"height":2,"data":[0.2,0.8,0.4,1.0]}}},"dualBrush":{"enabled":true,"size":70}}),
        json!({"size":90,"tip":TipShape::Sampled(photocraft_paint::procedural::chalk_tip(16,42)),"wetEdges":true,"dualBrush":{"enabled":true,"size":70,"tip":TipShape::Sampled(photocraft_paint::procedural::bristle_tip(16,7))}}),
    ];
    for budget in [1, 4] {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(budget).build().unwrap();
        for depth in [8, 16, 32] {
            for (case, brush) in cases.iter().enumerate() {
                let mut s = painted_session(depth, true);
                if case == cases.len() - 1 {
                    s.execute("path.set", json!({"name":"work","path":{"subpaths":[{"closed":false,"knots":[[130,0],[130,180]]}]}})).unwrap();
                    s.execute("paint.symmetryFromPath", json!({"name":"work"})).unwrap();
                }
                let p = json!({"brush":brush,"freehand":true,"erase":case == 2,"points":[[20,20,1.0]],"seed":42});
                let mut serial = LiveStroke::begin_unpainted(&s, "paint.stroke", &p).unwrap();
                let mut parallel = LiveStroke::begin_unpainted(&s, "paint.stroke", &p).unwrap();
                parallel.set_worker_budget(budget);
                for (x, y, pressure) in [(20.0, 20.0, 1.0), (80.0, 140.0, 0.6), (180.0, 40.0, 0.1), (60.0, -15.0, 0.8), (-35.0, 85.0, 0.2)] {
                    let mut point = StrokePoint::new(x, y, pressure);
                    point.tilt_x = 25.0;
                    point.rotation = 40.0;
                    serial.push(&[point]).unwrap();
                    pool.install(|| parallel.push(&[point])).unwrap();
                    let id = s.active().unwrap().active_layer.unwrap();
                    let a = serial.doc.layer(id).unwrap().surface().unwrap();
                    let b = parallel.doc.layer(id).unwrap().surface().unwrap();
                    let region = a.tile_bounds().union(&b.tile_bounds());
                    let av: Vec<_> = a.read_region(region).into_iter().map(f32::to_bits).collect();
                    let bv: Vec<_> = b.read_region(region).into_iter().map(f32::to_bits).collect();
                    assert!(av == bv, "{budget} cores, depth {depth}, brush {case}, at {x},{y}");
                }
            }
        }
    }
}

#[test]
fn bigbrush_ready_commit_keeps_original_target_when_active_layer_changes() {
    let mut s = painted_session(8, false);
    let paint = s.active().unwrap().active_layer.unwrap();
    let group = s
        .edit("Group", |doc, _| {
            let layer = photocraft_doc::Layer::group("Group", Vec::new());
            let id = layer.id;
            doc.layers.push(layer);
            Ok(id)
        })
        .unwrap();
    let p = json!({"points":[[40,40],[100,80]],"layer":paint.0,"seed":42});
    let live = LiveStroke::begin(&s, &p).unwrap();
    s.active_mut().unwrap().active_layer = Some(group);
    assert!(!s.is_enabled("paint.stroke"));
    s.prepare_live_commit(live);
    s.execute("paint.stroke", p).unwrap();
    assert_eq!(s.live_commits_reused(), 1);
    assert_eq!(s.active().unwrap().active_layer, Some(group));
}

#[test]
fn define_brush_from_selection_survives_allocation_failure() {
    // An allocation failure must be an error that leaves the brush, presets, history and
    // document untouched, never a panic or an OOM abort.
    let mut s = session(40, 40);
    s.execute("select.rect", json!({"x": 5, "y": 5, "width": 20, "height": 20})).unwrap();
    let brush_before = s.tools.brush.clone();
    let presets_before = s.tools.presets.clone();
    let history_before = s.active().unwrap().history.past_len();
    let doc_before = s.active().unwrap().doc.clone();
    crate::allocation::fail_next_for_test();
    let result = s.execute("brush.defineFromSelection", json!({"name": "Blob"}));
    let _ = crate::allocation::capacity::<u8>(0, "reset failpoint");
    assert!(result.unwrap_err().to_string().contains("not enough memory"));
    assert_eq!(s.tools.brush, brush_before, "the current brush is unchanged");
    assert_eq!(s.tools.presets, presets_before, "the preset list is unchanged");
    assert_eq!(s.active().unwrap().history.past_len(), history_before, "no history step was recorded");
    assert_eq!(*s.active().unwrap().doc, *doc_before);
}

#[test]
fn resizing_a_brush_resizes_its_enabled_secondary_tip() {
    let mut s = session(64, 64);
    s.execute("tools.setBrush", json!({"size": 40, "dualBrush": {"enabled": true, "size": 12}})).unwrap();
    s.execute("tools.setBrush", json!({"size": 80})).unwrap();
    assert_eq!((s.tools.brush.size, s.tools.brush.dual_brush.size), (80.0, 24.0));

    s.execute("tools.setBrush", json!({"brush": {"size": 20}})).unwrap();
    assert_eq!((s.tools.brush.size, s.tools.brush.dual_brush.size), (20.0, 6.0));

    // Editing both diameters in the same patch is an explicit secondary-tip size.
    s.execute("tools.setBrush", json!({"size": 40, "dualBrush": {"size": 18}})).unwrap();
    assert_eq!((s.tools.brush.size, s.tools.brush.dual_brush.size), (40.0, 18.0));
    s.execute("tools.setBrush", json!({"dualBrush": {"size": 9}})).unwrap();
    assert_eq!(s.tools.brush.dual_brush.size, 9.0);

    // The stroke-level size override must use the same proportional dimensions.
    let for_stroke = resolve_brush(&s, &json!({"size": 80, "points": [[10, 10]]}), "paint.stroke").unwrap();
    assert_eq!((for_stroke.size, for_stroke.dual_brush.size), (80.0, 18.0));
    assert_eq!((s.tools.brush.size, s.tools.brush.dual_brush.size), (40.0, 9.0));
}

#[test]
fn paint_commands_reject_a_colour_too_large_for_32_bits() {
    for (command, key) in [("paint.stroke", "color"), ("paint.stroke", "background"), ("paint.pencil", "color"), ("paint.mixerBrush", "color")] {
        let mut s = session(32, 32);
        let (doc, revision) = (s.active().unwrap().doc.clone(), s.active().unwrap().revision);
        let mut params = json!({"points": [[4, 16], [28, 16]], "size": 6});
        params[key] = json!([1e39, 0, 0]);
        let err = s.execute(command, params).unwrap_err();
        assert!(matches!(err, EngineError::BadParams { .. }) && err.to_string().contains(key), "{command} {key}: {err}");
        assert!(std::sync::Arc::ptr_eq(&doc, &s.active().unwrap().doc) && s.active().unwrap().revision == revision, "{command} {key} painted");
    }
}
