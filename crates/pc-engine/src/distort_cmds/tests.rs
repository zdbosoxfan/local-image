use super::*;

/// 80×60 document, a new layer with a patterned 50×30 block at (10, 10).
fn session(depth: u64) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 80, "height": 60, "depth": depth})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("paint", |doc, active| {
        let l = doc.layer_mut(active.unwrap()).unwrap();
        let surf = l.surface_mut().unwrap();
        for y in 10..40 {
            for x in 10..60 {
                let v = ((x / 3 + y / 3) % 2) as f32;
                surf.write_pixel(x, y, &[v, 1.0 - v, (x as f32) / 80.0, 1.0]);
            }
        }
        Ok(())
    })
    .unwrap();
    s
}

fn active_surface(s: &Session) -> Surface {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().clone()
}

fn worst(a: &Surface, b: &Surface, r: Rect) -> f32 {
    a.read_region(r).iter().zip(b.read_region(r)).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

fn smart(s: &Session) -> photocraft_doc::SmartObject {
    let st = s.active().unwrap();
    match &st.doc.layer(st.active_layer.unwrap()).unwrap().content {
        LayerContent::Smart(sm) => sm.clone(),
        _ => panic!("not smart"),
    }
}

#[test]
fn liquify_identity_stroke_displacement_reconstruct_and_undo() {
    for depth in [8u64, 16, 32] {
        let mut s = session(depth);
        let before = active_surface(&s);
        let r = s.execute(LIQUIFY, json!({})).unwrap();
        assert_eq!(r["changed"], false);
        let r = s.execute(LIQUIFY, json!({"strokes": [{"tool": "forwardWarp", "size": 30, "pressure": 0, "points": [[30, 25], [45, 25]]}]})).unwrap();
        assert_eq!(r["changed"], false, "zero pressure is a no-op");
        let hist = s.active().unwrap().history.past_len();
        let stroke = json!({"tool": "forwardWarp", "size": 30, "points": [[30, 25], [42, 25]]});
        let r = s.execute(LIQUIFY, json!({"strokes": [stroke]})).unwrap();
        assert_eq!(r["changed"], true);
        assert!(r["maxDisplacement"].as_f64().unwrap() > 4.0);
        assert_eq!(s.active().unwrap().history.past_len(), hist + 1, "one history step");
        let after = active_surface(&s);
        // The pattern moved right: the output at (42, 25) shows what was a few px to the left.
        let d = (0..12).map(|k| worst_px(&after.pixel(42, 25), &before.pixel(42 - k, 25))).enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap().0;
        assert!(d >= 3, "{depth}: displaced by {d}");
        assert_ne!(after, before);
        // Reconstruct All in the same stroke list restores the original.
        let mut s2 = session(depth);
        s2.execute(LIQUIFY, json!({"strokes": [stroke, {"tool": "reconstructAll", "amount": 100}]})).unwrap();
        assert!(worst(&active_surface(&s2), &before, Rect::new(0, 0, 80, 60)) <= 1.0 / 255.0);
        s.undo();
        assert_eq!(active_surface(&s), before);
        assert!(s.execute(LIQUIFY, json!({"strokes": [{"tool": "melt", "points": [[1, 1]]}]})).is_err());
        assert!(s.execute(LIQUIFY, json!({"strokes": [{"points": [[1]]}]})).is_err());
        assert!(s.execute(LIQUIFY, json!({"strokes": [], "meshSize": 0})).is_err());
    }
}

fn worst_px(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

#[test]
fn liquify_respects_the_selection() {
    let mut s = session(8);
    let before = active_surface(&s);
    s.execute("select.all", json!({})).ok();
    s.edit("sel", |doc, _| {
        let mut sel = Surface::new(PixelFormat::GRAY8);
        sel.fill_rect(Rect::new(0, 0, 35, 60), &[1.0]);
        doc.selection = Some(sel);
        Ok(())
    })
    .unwrap();
    s.execute(LIQUIFY, json!({"strokes": [{"tool": "bloat", "size": 60, "points": [[35, 25], [35, 25], [35, 25], [35, 25]]}]})).unwrap();
    let after = active_surface(&s);
    assert_eq!(after.read_region(Rect::new(36, 0, 80, 60)), before.read_region(Rect::new(36, 0, 80, 60)), "unselected pixels stay");
    assert_ne!(after.read_region(Rect::new(10, 10, 35, 40)), before.read_region(Rect::new(10, 10, 35, 40)));
}

#[test]
fn liquify_elapsed_time_is_wasm_safe() {
    let mut s = session(8);
    let r = s.execute(LIQUIFY, json!({"strokes": [{"tool": "forwardWarp", "size": 30, "points": [[30, 25], [42, 25]]}]})).unwrap();
    assert_eq!(r["changed"], true);
    let ms = r["ms"].as_f64().unwrap();
    assert!(ms.is_finite() && ms >= 0.0);
    #[cfg(target_arch = "wasm32")]
    assert_eq!(ms, 0.0, "the web build uses the wasm-safe stopwatch fallback");
}

#[test]
fn puppet_identity_translation_and_undo() {
    for depth in [8u64, 16, 32] {
        let mut s = session(depth);
        let before = active_surface(&s);
        assert_eq!(s.execute(PUPPET, json!({})).unwrap()["changed"], false);
        assert_eq!(s.execute(PUPPET, json!({"pins": [{"src": [20, 20], "dst": [20, 20]}]})).unwrap()["changed"], false);
        s.execute(PUPPET, json!({"pins": [{"src": [30, 25], "dst": [36, 29]}], "mode": "rigid", "interpolation": "bilinear"})).unwrap();
        let after = active_surface(&s);
        assert_eq!(after.content_bounds(), Rect::new(16, 14, 66, 44), "{depth}");
        assert!(
            worst(&after.convert(before.format()), &photocraft_algo::resample::translate_surface(&before, 6, 4), Rect::new(16, 14, 66, 44)) <= 1.0 / 255.0,
            "{depth}"
        );
        s.undo();
        assert_eq!(active_surface(&s), before);
        assert!(s.execute(PUPPET, json!({"pins": [{"src": [1, 1]}]})).is_err());
        assert!(s.execute(PUPPET, json!({"pins": [], "mode": "wobbly"})).is_err());
        assert!(s.execute(PUPPET, json!({"pins": [], "density": "lots"})).is_err());
    }
}

#[test]
fn puppet_with_an_expansion_that_empties_the_mesh_keeps_the_layer() {
    // Upstream 64db46f5 (#951): a pinned warp over an empty mesh panicked in the solver; it must
    // not erase the layer either (the rasterizer keeps only pixels inside the mesh).
    let mut s = session(8);
    let before = active_surface(&s);
    s.execute(PUPPET, json!({"pins": [{"src": [30, 25], "dst": [36, 29]}], "expansion": -200})).unwrap();
    assert_eq!(active_surface(&s).read_region(Rect::new(0, 0, 80, 60)), before.read_region(Rect::new(0, 0, 80, 60)));
}

#[test]
fn puppet_refuses_pins_that_stretch_the_content_too_far() {
    // Upstream 3f7d8afc (#1019): a pin dragged to (2^20, 2^20) stretched the mesh over ~17.6
    // million tiles, and the renderer allocated bookkeeping for every one before drawing anything.
    let far = json!({"pins": [{"src": [20, 20], "dst": [20, 20]}, {"src": [50, 30], "dst": [1048576, 1048576]}]});
    let full = Rect::new(0, 0, 80, 60);
    for depth in [8u64, 16, 32] {
        for selected in [false, true] {
            let mut s = session(depth);
            if selected {
                s.execute("select.rect", json!({"x": 10, "y": 10, "width": 30, "height": 30})).unwrap();
            }
            let (before, past) = (active_surface(&s), s.active().unwrap().history.past_len());
            let err = s.execute(PUPPET, far.clone()).unwrap_err();
            assert!(err.to_string().contains("too far"), "{depth} {selected}: {err}");
            assert_eq!(active_surface(&s).read_region(full), before.read_region(full), "{depth} {selected}: layer unchanged");
            assert_eq!(s.active().unwrap().history.past_len(), past, "{depth} {selected}: no history step");
        }
        // Controls: a rigid move still moves the content, and a pin 4000 px out (well inside the
        // budget) still warps.
        let mut s = session(depth);
        s.execute(PUPPET, json!({"pins": [{"src": [20, 20], "dst": [30, 25]}, {"src": [50, 30], "dst": [60, 35]}], "mode": "rigid"})).unwrap();
        assert_eq!(active_surface(&s).content_bounds(), Rect::new(20, 15, 70, 45), "{depth}");
        let mut s = session(depth);
        s.execute(PUPPET, json!({"pins": [{"src": [20, 20], "dst": [20, 20]}, {"src": [50, 30], "dst": [4050, 4030]}]})).unwrap();
        assert!(active_surface(&s).content_bounds().x1 > 1000, "{depth}");
    }
    // A smart object stores the filter; a warp too far to render leaves its pixels as they were.
    let mut s = session(8);
    s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    let before = active_surface(&s);
    s.execute(PUPPET_SMART, far).unwrap();
    assert_eq!(smart(&s).smart_filters.len(), 1);
    assert_eq!(active_surface(&s), before);
}

#[test]
fn puppet_two_pins_bend_the_block() {
    let mut s = session(8);
    // Hold the left end, lift the right end: the right side rises, the left stays.
    s.execute(PUPPET, json!({"pins": [{"src": [15, 25], "dst": [15, 25]}, {"src": [55, 25], "dst": [55, 10]}], "mode": "normal", "density": "more"})).unwrap();
    let after = active_surface(&s);
    assert!(after.pixel(12, 25)[3] > 0.5, "the held end stays");
    assert!(after.content_bounds().y0 < 6, "{:?}", after.content_bounds());
}

#[test]
fn perspective_identity_known_homography_and_mask() {
    for depth in [8u64, 16, 32] {
        let mut s = session(depth);
        let before = active_surface(&s);
        let q = [[10.0, 10.0], [60.0, 10.0], [60.0, 40.0], [10.0, 40.0]];
        let r = s.execute(PERSPECTIVE, json!({"planes": [{"src": q, "dst": q}]})).unwrap();
        assert_eq!(r["changed"], false);
        // Shift the whole quad by (5, 3): a pure translation of the layer.
        let d = q.map(|p| [p[0] + 5.0, p[1] + 3.0]);
        s.execute(PERSPECTIVE, json!({"planes": [{"src": q, "dst": d}], "interpolation": "bilinear"})).unwrap();
        let after = active_surface(&s);
        assert_eq!(after.content_bounds(), Rect::new(15, 13, 65, 43));
        assert!(
            worst(&after.convert(before.format()), &photocraft_algo::resample::translate_surface(&before, 5, 3), Rect::new(15, 13, 65, 43)) <= 1.0 / 255.0,
            "{depth}"
        );
        s.undo();
        assert_eq!(active_surface(&s), before);
    }
    // A keystone: corners land where asked.
    let mut s = session(8);
    let q = [[10.0, 10.0], [60.0, 10.0], [60.0, 40.0], [10.0, 40.0]];
    let d = [[20.0, 10.0], [50.0, 10.0], [70.0, 50.0], [0.0, 50.0]];
    s.execute("layer.layerMask.revealAll", json!({})).ok();
    s.execute(PERSPECTIVE, json!({"planes": [{"src": q, "dst": d}]})).unwrap();
    let after = active_surface(&s);
    let b = after.content_bounds();
    assert!(b.x0 <= 1 && b.x1 >= 69 && b.y1 >= 49 && b.y0 >= 9, "{b:?}");
    assert!(after.pixel(15, 12)[3] < 0.1, "the top narrowed");
    assert!(s.execute(PERSPECTIVE, json!({})).is_err());
    assert!(s.execute(PERSPECTIVE, json!({"planes": [{"src": [[0, 0], [0, 0], [0, 0], [0, 0]], "dst": [[0, 0], [0, 0], [0, 0], [0, 0]]}]})).is_err());
    assert!(s.execute(PERSPECTIVE, json!({"planes": [{"src": q, "dst": d}], "straighten": "sideways"})).is_err());
}

#[test]
fn smart_objects_store_distortions_as_smart_filters_losslessly() {
    for depth in [8u64, 16, 32] {
        let mut s = session(depth);
        s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        let original = active_surface(&s);
        assert!(s.is_enabled(PUPPET_SMART) && s.is_enabled(PERSPECTIVE_SMART));
        s.execute(LIQUIFY, json!({"strokes": [{"tool": "twirlCw", "size": 40, "points": [[35, 25], [35, 25], [35, 25]]}]})).unwrap();
        let liq = active_surface(&s);
        assert_ne!(liq, original);
        s.execute(PUPPET_SMART, json!({"pins": [{"src": [30, 25], "dst": [34, 25]}], "mode": "rigid"})).unwrap();
        let q = [[10.0, 10.0], [60.0, 10.0], [60.0, 40.0], [10.0, 40.0]];
        s.execute(PERSPECTIVE_SMART, json!({"planes": [{"src": q, "dst": [[12.0, 10.0], [58.0, 10.0], [60.0, 40.0], [10.0, 40.0]]}]})).unwrap();
        let sm = smart(&s);
        let ids: Vec<&str> = sm.smart_filters.iter().map(|f| f.command.as_str()).collect();
        assert_eq!(ids, [LIQUIFY, PUPPET_SMART, PERSPECTIVE_SMART]);
        // Deleting the top two filters re-renders exactly the liquified state; deleting all
        // gives back the original pixels (nothing accumulated).
        s.execute("layer.smartFilter.delete", json!({})).unwrap();
        s.execute("layer.smartFilter.delete", json!({})).unwrap();
        assert_eq!(active_surface(&s), liq, "{depth}");
        s.execute("layer.smartFilter.delete", json!({})).unwrap();
        assert_eq!(active_surface(&s), original, "{depth}");
        s.undo();
        assert_eq!(active_surface(&s), liq);
    }
}

#[test]
fn enabled_states() {
    let mut s = session(8);
    assert!(s.is_enabled(LIQUIFY) && s.is_enabled(PUPPET) && s.is_enabled(PERSPECTIVE));
    assert!(!s.is_enabled(PUPPET_SMART) && !s.is_enabled(PERSPECTIVE_SMART));
    s.execute("layer.newAdjustmentLayer.invert", json!({})).unwrap();
    assert!(!s.is_enabled(PUPPET) && !s.is_enabled(PERSPECTIVE));
    let mut empty = Session::new();
    assert!(!empty.is_enabled(LIQUIFY));
    assert!(empty.execute(PUPPET, json!({"pins": []})).is_err());
}

#[test]
fn background_layer_is_floated_by_geometric_warps() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 40, "height": 30, "depth": 8})).unwrap();
    s.execute(PUPPET, json!({"pins": [{"src": [20, 15], "dst": [25, 15]}], "mode": "rigid"})).unwrap();
    let st = s.active().unwrap();
    let l = st.doc.layer(st.active_layer.unwrap()).unwrap();
    assert_eq!(l.name, "Layer 0");
    assert!(l.surface().unwrap().format().alpha);
    assert!(l.surface().unwrap().pixel(2, 15)[3] < 0.01, "exposed area is transparent");
}

fn mask_at(s: &Session, x: i32, y: i32) -> f32 {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().mask.as_ref().unwrap().surface.sample_channel(x, y, 0)
}

/// [`session`] with a reveal-all mask that hides the stripes `stripes` (x ranges, y 10..40).
fn masked_session(depth: u64, stripes: &[(i32, i32)]) -> Session {
    let mut s = session(depth);
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    s.edit("mask", |doc, active| {
        let m = doc.layer_mut(active.unwrap()).unwrap().mask.as_mut().unwrap();
        for &(x0, x1) in stripes {
            m.surface.fill_rect(Rect::new(x0, 10, x1, 40), &[0.0]);
        }
        Ok(())
    })
    .unwrap();
    s
}

#[test]
fn puppet_moves_a_linked_mask_with_the_pixels() {
    // A one-pin rigid warp moves the block by (6, 4); the stripe the linked mask hides (x 20..24)
    // must move with it.
    for depth in [8u64, 16, 32] {
        let mut s = masked_session(depth, &[(20, 24)]);
        let before = s.active().unwrap().doc.clone();
        s.execute(PUPPET, json!({"pins": [{"src": [30, 25], "dst": [36, 29]}], "mode": "rigid", "interpolation": "bilinear"})).unwrap();
        for y in [16, 30, 42] {
            assert!(mask_at(&s, 27, y) < 0.01, "{depth}: the stripe moved to x 26..30 (y {y})");
            assert!(mask_at(&s, 21, y) > 0.99, "{depth}: and left x 20..24 (y {y})");
        }
        assert!(mask_at(&s, 27, 12) > 0.99, "{depth}: and down by 4");
        // Pixels and mask still line up: the same layer pixel is hidden as before the warp.
        let was = before.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().pixel(21, 26);
        assert!(worst_px(&active_surface(&s).pixel(27, 30), &was) <= 1.0 / 255.0, "{depth}");
        s.undo();
        assert!(mask_at(&s, 21, 30) < 0.01 && mask_at(&s, 27, 30) > 0.99, "{depth}: undo puts the mask back");
    }
}

#[test]
fn puppet_leaves_an_unlinked_mask_in_place() {
    let mut s = masked_session(8, &[(20, 24)]);
    s.execute("layer.layerMask.linked", json!({"linked": false})).unwrap();
    s.execute(PUPPET, json!({"pins": [{"src": [30, 25], "dst": [36, 29]}], "mode": "rigid"})).unwrap();
    assert!(mask_at(&s, 21, 30) < 0.01 && mask_at(&s, 27, 30) > 0.99);
    assert_eq!(active_surface(&s).content_bounds(), Rect::new(16, 14, 66, 44), "the pixels still moved");
}

#[test]
fn puppet_with_a_selection_moves_only_the_selected_part_of_a_linked_mask() {
    // The selection lifts the block's left part (x 10..30): the stripe hidden there moves with
    // it, the one outside (x 40..44) stays over its pixels.
    let mut s = masked_session(8, &[(20, 24), (40, 44)]);
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 30, "height": 60})).unwrap();
    s.execute(PUPPET, json!({"pins": [{"src": [20, 25], "dst": [26, 29]}], "mode": "rigid"})).unwrap();
    assert!(mask_at(&s, 27, 30) < 0.01 && mask_at(&s, 21, 30) > 0.99, "the selected stripe moved");
    assert!(mask_at(&s, 41, 30) < 0.01 && mask_at(&s, 45, 30) > 0.99, "the other stayed");
    assert_eq!(active_surface(&s).pixel(41, 30)[3], 1.0, "over its pixels");
}

#[test]
fn perspective_warps_the_whole_layer_and_its_mask_whatever_the_selection() {
    // The linked mask hides a stripe inside the selection (x 12..16) and one outside it (x 40..44).
    let warp = |selected: bool| {
        let mut s = masked_session(8, &[(12, 16), (40, 44)]);
        if selected {
            s.execute("select.rect", json!({"x": 0, "y": 0, "width": 30, "height": 60})).unwrap();
        }
        let q = [[0.0, 0.0], [30.0, 0.0], [30.0, 60.0], [0.0, 60.0]];
        let d = q.map(|p| [p[0] + 4.0, p[1]]);
        s.execute(PERSPECTIVE, json!({"planes": [{"src": q, "dst": d}], "interpolation": "bilinear"})).unwrap();
        s
    };
    let (selected, whole) = (warp(true), warp(false));
    assert!(selected.active().unwrap().doc.selection.is_some(), "the selection stays");
    let mask = |s: &Session| {
        let st = s.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().mask.as_ref().unwrap().surface.clone()
    };
    let all = Rect::new(-10, -10, 100, 70);
    assert_eq!(active_surface(&selected).read_region(all), active_surface(&whole).read_region(all), "the pixels outside the selection warp too");
    assert_eq!(mask(&selected).read_region(all), mask(&whole).read_region(all), "the whole linked mask warps");
    assert!(mask_at(&selected, 47, 25) < 0.01 && mask_at(&selected, 43, 25) > 0.99, "the unselected stripe moved");
}

#[test]
fn perspective_warp_is_unavailable_on_a_smart_object_with_a_selection() {
    let q = [[10.0, 10.0], [60.0, 10.0], [60.0, 40.0], [10.0, 40.0]];
    let planes = json!([{"src": q, "dst": [[12.0, 10.0], [58.0, 10.0], [60.0, 40.0], [10.0, 40.0]]}]);
    let mut s = session(8);
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 30, "height": 60})).unwrap();
    assert!(s.is_enabled(PERSPECTIVE), "a pixel layer warps whatever the selection");
    s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 30, "height": 60})).unwrap();
    let layer = s.active().unwrap().active_layer.unwrap();
    assert!(!s.is_enabled(PERSPECTIVE) && !s.is_enabled(PERSPECTIVE_SMART));
    let steps = s.active().unwrap().history.past_len();
    for (cmd, p) in [
        (PERSPECTIVE, json!({"planes": planes, "layer": layer.0})),
        (PERSPECTIVE_SMART, json!({"planes": planes})),
        (PERSPECTIVE_SMART, json!({"planes": planes, "layer": layer.0})),
    ] {
        assert!(s.execute(cmd, p.clone()).is_err(), "{cmd} {p}");
    }
    assert!(smart(&s).smart_filters.is_empty());
    assert_eq!(s.active().unwrap().history.past_len(), steps, "no history step");
    let background = s.active().unwrap().doc.layers[0].id;
    s.execute(PERSPECTIVE, json!({"planes": planes, "layer": background.0})).unwrap();
    assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "a named pixel layer warps");
    assert_eq!(s.active().unwrap().active_layer, Some(layer), "the smart object stays active");
    s.execute("select.deselect", json!({})).unwrap();
    assert!(s.is_enabled(PERSPECTIVE) && s.is_enabled(PERSPECTIVE_SMART));
    s.execute(PERSPECTIVE_SMART, json!({"planes": planes})).unwrap();
    assert_eq!(smart(&s).smart_filters.len(), 1);
}

#[test]
fn unreadable_stored_warps_fail_the_render_instead_of_dropping_the_filter() {
    let mut s = session(8);
    s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    let q = [[10.0, 10.0], [60.0, 10.0], [60.0, 40.0], [10.0, 40.0]];
    let planes = json!([{"src": q, "dst": [[12.0, 10.0], [58.0, 10.0], [60.0, 40.0], [10.0, 40.0]]}]);
    s.execute(PERSPECTIVE_SMART, json!({"planes": planes})).unwrap();
    let placed = active_surface(&s);
    let canvas = Rect::new(0, 0, 80, 60);
    let render = |command: &str, params: Value| {
        let mut sm = smart(&s);
        sm.smart_filters[0].command = command.into();
        sm.smart_filters[0].params = params;
        crate::smart_cmds::apply_smart_filters_in(&placed, &sm, canvas, None)
    };
    // A stored name in another case still warps.
    let warped = render(PERSPECTIVE_SMART, json!({"planes": planes, "interpolation": "Bilinear"})).unwrap();
    assert_ne!(warped, placed);
    let ring: Vec<[f64; 2]> =
        (0..1025).map(|k| f64::from(k) * std::f64::consts::TAU / 1025.0).map(|a| [40.0 + 20.0 * a.cos(), 30.0 + 20.0 * a.sin()]).collect();
    for (command, params) in [
        (PERSPECTIVE_SMART, json!({"planes": planes, "interpolation": "lanczos"})),
        (PUPPET_SMART, json!({"pins": [{"src": [30, 25], "dst": [34, 25]}], "mode": "rigid", "interpolation": "lanczos"})),
        (crate::cage_cmds::CAGE, json!({"cage": ring, "target": ring})),
    ] {
        let r = render(command, params);
        assert!(matches!(r, Err(EngineError::BadParams { .. })), "{command}: {r:?}");
    }
}

/// An opaque red square amid clear pixels, stored white in one surface and black in the other.
fn white_and_black_clear_squares() -> [Surface; 2] {
    [1.0, 0.0].map(|v| {
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(0, 0, 32, 32), &[v, v, v, 0.0]);
        s.fill_rect(Rect::new(12, 12, 20, 20), &[1.0, 0.0, 0.0, 1.0]);
        s
    })
}

fn assert_alike(a: &Surface, b: &Surface, what: &str) {
    for y in -16..48 {
        for x in -16..48 {
            let [pa, pb] = [a, b].map(|s| {
                let p = s.pixel(x, y);
                [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]]
            });
            assert!(worst_px(&pa, &pb) <= 1e-4, "{what} ({x}, {y}): {pa:?} vs {pb:?}");
        }
    }
}

#[test]
fn perspective_warps_white_and_black_clear_pixels_alike() {
    let [white, black] = white_and_black_clear_squares();
    assert_eq!(white.content_bounds(), Rect::new(0, 0, 32, 32));
    let planes = [Plane { src: [[0.0, 0.0], [32.0, 0.0], [32.0, 32.0], [0.0, 32.0]], dst: [[4.0, 2.0], [28.0, 6.0], [34.0, 30.0], [-2.0, 26.0]] }];
    for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
        assert_alike(&perspective_surface(&white, &planes, interp), &perspective_surface(&black, &planes, interp), &format!("{interp:?}"));
    }
}

#[test]
fn puppet_warps_white_and_black_clear_pixels_alike() {
    let [white, black] = white_and_black_clear_squares();
    let w = puppet_params(PUPPET, &json!({"pins": [{"src": [16, 16], "dst": [20, 12]}, {"src": [12, 12], "dst": [12, 12]}], "density": "more"})).unwrap();
    for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
        let [a, b] = [&white, &black].map(|s| puppet_surface(s, &w, interp).expect("within the size limit"));
        assert_alike(&a, &b, &format!("{interp:?}"));
    }
}

#[test]
fn puppet_command_warps_white_and_black_clear_pixels_alike() {
    let pins = json!({"pins": [{"src": [16, 16], "dst": [20, 12]}, {"src": [12, 12], "dst": [12, 12]}], "density": "more"});
    let run = |clear: f32| {
        let mut s = session(8);
        s.edit("paint", |doc, active| {
            let l = doc.layer_mut(active.unwrap()).unwrap();
            let surf = l.surface_mut().unwrap();
            surf.fill_rect(Rect::new(0, 0, 32, 32), &[clear, clear, clear, 0.0]);
            surf.fill_rect(Rect::new(12, 12, 20, 20), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        let r = s.execute(PUPPET, pins.clone()).unwrap();
        assert_eq!(r["changed"], true);
        active_surface(&s)
    };
    assert_alike(&run(1.0), &run(0.0), "puppet command");
}

/// Starts `cmd` as the UI does (`Session::start`) and waits for its background job; returns the
/// command's result.
fn run_as_job(s: &mut Session, cmd: &str, p: Value) -> Value {
    let crate::jobs::Started::Job(id) = s.start(cmd, p).unwrap() else { panic!("{cmd} ran inline") };
    s.wait_job(id).unwrap()
}

#[test]
fn puppet_warp_job_moves_a_linked_mask_with_the_pixels() {
    // The layer's warp hands the moved mask to the mask step on the worker too.
    for depth in [8u64, 16, 32] {
        let mut s = masked_session(depth, &[(20, 24)]);
        let before = s.active().unwrap().doc.clone();
        let steps = s.active().unwrap().history.past_len();
        run_as_job(&mut s, PUPPET, json!({"pins": [{"src": [30, 25], "dst": [36, 29]}], "mode": "rigid", "interpolation": "bilinear"}));
        assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "{depth}: one undo step");
        for y in [16, 30, 42] {
            assert!(mask_at(&s, 27, y) < 0.01, "{depth}: the stripe moved to x 26..30 (y {y})");
            assert!(mask_at(&s, 21, y) > 0.99, "{depth}: and left x 20..24 (y {y})");
        }
        let was = before.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().pixel(21, 26);
        assert!(worst_px(&active_surface(&s).pixel(27, 30), &was) <= 1.0 / 255.0, "{depth}");
        s.undo();
        assert!(mask_at(&s, 21, 30) < 0.01 && mask_at(&s, 27, 30) > 0.99, "{depth}: undo puts the mask back");
    }
}

#[test]
fn liquify_job_on_a_smart_object_adds_its_smart_filter() {
    let mut s = session(8);
    s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    let original = active_surface(&s);
    let steps = s.active().unwrap().history.past_len();
    let p = json!({"strokes": [{"tool": "twirlCw", "size": 40, "points": [[35, 25], [35, 25], [35, 25]]}]});
    let r = run_as_job(&mut s, LIQUIFY, p.clone());
    assert_eq!(r["changed"], true, "{r}");
    let sm = smart(&s);
    assert_eq!(sm.smart_filters.len(), 1);
    assert_eq!(sm.smart_filters[0].command, LIQUIFY);
    assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "one undo step");
    // The same render as the synchronous command.
    let mut inline = session(8);
    inline.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    let inline_r = inline.execute(LIQUIFY, p).unwrap();
    assert_eq!(active_surface(&s), active_surface(&inline));
    assert_ne!(active_surface(&s), original);
    // The field's largest displacement comes back on a smart object too, measured on the worker.
    assert!(r["maxDisplacement"].as_f64().is_some_and(|m| m > 0.0), "{r}");
    assert_eq!(r["maxDisplacement"], inline_r["maxDisplacement"], "{r} vs {inline_r}");
}

#[test]
fn liquify_that_displaces_nothing_leaves_no_history_step() {
    // Zero pressure moves nothing: no undo step, inline or as a background job, and the layer
    // and document stay as they were.
    let p = json!({"strokes": [{"tool": "forwardWarp", "size": 30, "pressure": 0, "points": [[30, 25], [45, 25]]}]});
    for threaded in [false, true] {
        let mut s = session(8);
        let doc = s.active().unwrap().doc.clone();
        let steps = s.active().unwrap().history.past_len();
        let r = if threaded { run_as_job(&mut s, LIQUIFY, p.clone()) } else { s.execute(LIQUIFY, p.clone()).unwrap() };
        assert_eq!(r["changed"], false, "threaded {threaded}: {r}");
        assert_eq!(r["maxDisplacement"], 0.0, "threaded {threaded}: {r}");
        assert_eq!(s.active().unwrap().history.past_len(), steps, "threaded {threaded}: no history step");
        assert!(Arc::ptr_eq(&s.active().unwrap().doc, &doc), "threaded {threaded}: the document was not replaced");
    }
}

#[test]
fn a_target_that_cannot_be_warped_is_refused_before_a_job_starts() {
    let mut s = session(8);
    let pixels = s.active().unwrap().active_layer.unwrap();
    s.execute("layer.newAdjustmentLayer.invert", json!({})).unwrap();
    let invert = s.active().unwrap().active_layer.unwrap();
    s.execute("layer.select", json!({"layer": pixels.0})).unwrap();
    s.execute("layer.setProps", json!({"layer": pixels.0, "locked": true})).unwrap();
    let pins = json!([{"src": [30, 25], "dst": [36, 29]}]);
    for (layer, reason) in [(pixels.0, "is locked"), (invert.0, "needs a pixel layer"), (999_999, "no such layer")] {
        let e = s.start(PUPPET, json!({"pins": pins, "layer": layer})).unwrap_err().to_string();
        assert!(e.contains(reason), "{layer}: {e}");
        assert!(!s.has_jobs(), "{layer}: no job");
    }
}
