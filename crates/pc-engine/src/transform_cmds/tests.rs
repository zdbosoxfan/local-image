use super::*;

/// A 1 x 8 px column on a 256 x 256 canvas.
fn column_session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 256, "height": 256})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("paint", |doc, active| {
        let l = doc.layer_mut(active.unwrap()).unwrap();
        l.surface_mut().unwrap().fill_rect(Rect::new(100, 100, 101, 108), &[0.0, 1.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    s
}

fn opaque_green(s: &Session, x: i32, y: i32) -> bool {
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    (surf.sample_channel(x, y, 1) - 1.0).abs() < 1e-3 && (surf.sample_channel(x, y, 3) - 1.0).abs() < 1e-3
}

/// The "pixel stretch": scales far past 1000% are taken, and the stretched column stays
/// solid along its whole length.
#[test]
fn a_one_pixel_column_stretches_5000_percent() {
    let mut s = column_session();
    s.execute("edit.transform", json!({"quad": [[100, 100], [150, 100], [150, 108], [100, 108]]})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(100, 100, 150, 108));
    for x in [100, 101, 125, 149] {
        for y in 100..108 {
            assert!(opaque_green(&s, x, y), "({x}, {y})");
        }
    }
}

/// The technique as done in Photoshop: select a 1 px column of an image and stretch it across.
#[test]
fn a_selected_column_stretches_solid_over_the_image() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 256, "height": 256})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("paint", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        surf.fill_rect(Rect::new(0, 0, 256, 256), &[1.0, 0.0, 0.0, 1.0]);
        surf.fill_rect(Rect::new(10, 0, 11, 256), &[0.0, 1.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    s.execute("select.rect", json!({"x": 10, "y": 0, "width": 1, "height": 256})).unwrap();
    s.execute("edit.transform", json!({"quad": [[10, 0], [250, 0], [250, 256], [10, 256]]})).unwrap();
    for x in [10, 11, 100, 200, 249] {
        assert!(opaque_green(&s, x, 128), "x = {x}");
    }
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    assert!(surf.sample_channel(250, 128, 0) > 0.999 && surf.sample_channel(9, 128, 0) > 0.999, "the image either side is untouched");
}

/// Free Transform keeps pixels moved off the canvas, as Photoshop does: an 8 x 8 layer moved
/// three canvas widths right and back comes back whole.
#[test]
fn a_layer_moved_far_off_the_canvas_and_back_keeps_its_pixels() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("paint", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        for y in 0..8 {
            for x in 0..8 {
                surf.fill_rect(Rect::new(20 + x, 20 + y, 21 + x, 21 + y), &[x as f32 / 8.0, y as f32 / 8.0, 0.5, 1.0]);
            }
        }
        Ok(())
    })
    .unwrap();
    let pixels = |s: &Session| {
        let st = s.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        (0..8 * 8 * 4).map(|i| surf.sample_channel(20 + i / 4 % 8, 20 + i / 32, (i % 4) as usize)).collect::<Vec<_>>()
    };
    let before = pixels(&s);
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 192, 0]})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(212, 20, 220, 28));
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, -192, 0]})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(20, 20, 28, 28));
    assert_eq!(pixels(&s), before);
}

fn session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 100, "height": 100})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("paint", |doc, active| {
        let l = doc.layer_mut(active.unwrap()).unwrap();
        l.surface_mut().unwrap().fill_rect(Rect::new(10, 10, 30, 20), &[1.0, 0.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    s
}

fn active_bounds(s: &Session) -> Rect {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds()
}

#[test]
fn transform_multiple_layers_is_atomic_and_one_undo_step() {
    let mut s = session();
    let a = s.active().unwrap().active_layer.unwrap();
    s.execute("layer.duplicate", json!({})).unwrap();
    let b = s.active().unwrap().active_layer.unwrap();
    let before = s.active().unwrap().doc.clone();
    let steps = s.active().unwrap().history.past_len();
    let p = json!({"layers": [a.0, b.0], "matrix": [1, 0, 0, 1, 20, 10], "interpolation": "nearest"});
    s.execute("edit.transform", p.clone()).unwrap();
    assert_eq!(s.active().unwrap().history.past_len(), steps + 1);
    for id in [a, b] {
        assert_eq!(s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().content_bounds(), Rect::new(30, 20, 50, 30));
    }
    s.undo();
    assert_eq!(*s.active().unwrap().doc, *before);
    s.edit("lock", |d, _| {
        d.layer_mut(b).unwrap().locks.position = true;
        Ok(())
    })
    .unwrap();
    let locked = s.active().unwrap().doc.clone();
    assert!(s.execute("edit.transform", p).is_err());
    assert_eq!(*s.active().unwrap().doc, *locked, "failure rolls back every layer");
}

#[test]
fn concave_distort_draws_two_triangles_and_undoes() {
    let mut s = session();
    // The 20×10 red box with its bottom-right corner dragged inside: a concave quad.
    let quad = json!([[10, 10], [30, 10], [18, 14], [10, 20]]);
    let r = s.execute("edit.transform", json!({"quad": quad})).unwrap();
    assert_eq!(r["folded"], json!(true));
    let b = active_bounds(&s);
    // Only the anti-aliased edge (a sharp corner's filter reach) leaves the quad's box.
    assert!(b.x0 >= 7 && b.y0 >= 7 && b.x1 <= 33 && b.y1 <= 23, "nothing far outside the quad: {b:?}");
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    assert!(surf.pixel(13, 12)[3] > 0.9, "inside the quad");
    assert!(surf.pixel(26, 18)[3] < 0.1, "outside the dent");
    assert!(s.undo());
    assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20));
    // A bow-tie still draws.
    s.execute("edit.transform", json!({"quad": [[10, 10], [30, 20], [30, 10], [10, 20]]})).unwrap();
    assert!(!active_bounds(&s).is_empty());
}

#[test]
fn a_folded_distort_past_the_pixel_budget_is_refused() {
    // A concave quad two million pixels across, for the layer and for an unlinked mask alone.
    let quad = json!([[10, 10], [2_000_000, 10], [18, 14], [10, 2_000_000]]);
    let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
    for target in [json!("pixels"), json!("mask")] {
        let before = s.active().unwrap().doc.clone();
        let error = s.execute("edit.transform", json!({"rect": [10, 10, 30, 20], "quad": quad, "target": target})).unwrap_err().to_string();
        assert!(error.contains("not enough memory for transforming pixels"), "{target}: {error}");
        assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc), "{target}: the document is unchanged");
    }
}

#[test]
fn folded_distort_on_a_smart_object_becomes_a_warp() {
    let mut s = session();
    s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    s.execute("edit.transform", json!({"quad": [[10, 10], [30, 10], [18, 14], [10, 20]]})).unwrap();
    let st = s.active().unwrap();
    let LayerContent::Smart(sm) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("smart object expected") };
    assert!(sm.warp.is_some(), "kept as a re-renderable warp");
    let c = sm.cache.as_ref().unwrap();
    assert!(c.pixel(13, 12)[3] > 0.8 && c.pixel(26, 18)[3] < 0.2, "{:?} {:?}", c.pixel(13, 12), c.pixel(26, 18));
}

#[test]
fn ds2_transform_layers_uses_union_and_rejects_empty_requests() {
    let mut s = session();
    let a = s.active().unwrap().active_layer.unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    let b = s.active().unwrap().active_layer.unwrap();
    s.edit("paint second", |doc, _| {
        doc.layer_mut(b).unwrap().surface_mut().unwrap().fill_rect(Rect::new(50, 10, 70, 20), &[0.0, 1.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    let before = s.active().unwrap().doc.clone();
    for value in [json!([]), json!("bad"), json!([a.0, "bad"])] {
        assert!(s.execute("edit.transform", json!({"layers":value,"matrix":[1,0,0,1,5,0]})).is_err());
        assert_eq!(*s.active().unwrap().doc, *before);
    }
    let result = s.execute("edit.transform", json!({"layers":[a.0,b.0],"quad":[[10,10],[130,10],[130,20],[10,20]],"interpolation":"nearest"})).unwrap();
    assert_eq!(result["rect"], json!([10.0, 10.0, 70.0, 20.0]));
    assert_eq!(s.active().unwrap().doc.layer(a).unwrap().surface().unwrap().content_bounds(), Rect::new(10, 10, 50, 20));
    assert_eq!(s.active().unwrap().doc.layer(b).unwrap().surface().unwrap().content_bounds(), Rect::new(90, 10, 130, 20));
}

#[test]
fn unknown_interpolation_name_is_refused() {
    let mut s = session();
    let before = s.active().unwrap().doc.clone();
    for name in ["lanczos", "bicubicSharper"] {
        let result = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 5, 0], "interpolation": name}));
        assert!(result.is_err(), "{name}: {result:?}");
        assert_eq!(*s.active().unwrap().doc, *before);
    }
}

#[test]
fn ds2_single_layer_array_accepts_folded_quad_and_targets_named_layer() {
    let mut s = session();
    let a = s.active().unwrap().active_layer.unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    let other = s.active().unwrap().active_layer.unwrap();
    let result = s.execute("edit.transform", json!({"layers":[a.0],"quad":[[10,10],[30,10],[10,20],[30,20]]}));
    assert!(result.is_ok(), "{result:?}");
    assert!(s.active().unwrap().doc.layer(other).unwrap().surface().unwrap().content_bounds().is_empty());
}

/// The red block of [`session`] and a type layer beside it, both selected, the type active.
fn block_and_type_selected() -> (Session, LayerId, LayerId) {
    let mut s = session();
    let block = s.active().unwrap().active_layer.unwrap();
    let text = LayerId(s.execute("type.create", json!({"x": 50, "y": 70, "text": "Hi", "size": 20})).unwrap()["layer"].as_u64().unwrap());
    s.execute("layer.select", json!({"layer": block.0})).unwrap();
    s.execute("layer.select", json!({"layer": text.0, "mode": "add"})).unwrap();
    (s, block, text)
}

fn layer_bounds(s: &Session, id: LayerId) -> Rect {
    s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().content_bounds()
}

fn text_matrix(s: &Session, id: LayerId) -> [f64; 6] {
    let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("not a type layer") };
    t.transform.m
}

/// Upstream #6501: with several layers selected, Free Transform moved only the active one.
#[test]
fn free_transform_moves_every_selected_layer_in_one_step() {
    let (mut s, block, text) = block_and_type_selected();
    let m0 = text_matrix(&s, text);
    let steps = s.active().unwrap().history.past_len();
    let r = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 30, 40], "interpolation": "nearest"})).unwrap();
    assert_eq!(r["layers"], json!([block.0, text.0]));
    assert_eq!(layer_bounds(&s, block), Rect::new(40, 50, 60, 60));
    assert_eq!(text_matrix(&s, text)[4..], [m0[4] + 30.0, m0[5] + 40.0], "the type keeps its transform");
    assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "one history step");
    s.undo();
    assert_eq!((layer_bounds(&s, block), text_matrix(&s, text)), (Rect::new(10, 10, 30, 20), m0), "one Undo takes both back");
}

#[test]
fn the_background_stays_out_of_a_selection_of_several() {
    let (mut s, block, text) = block_and_type_selected();
    let bg = s.active().unwrap().doc.layers[0].id;
    let before = s.active().unwrap().doc.layer(bg).unwrap().clone();
    s.execute("layer.select", json!({"layer": bg.0, "mode": "add"})).unwrap();
    let r = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 3, 0], "interpolation": "nearest"})).unwrap();
    assert_eq!(r["layers"], json!([block.0, text.0]));
    assert_eq!(*s.active().unwrap().doc.layer(bg).unwrap(), before, "still the Background, unmoved");
}

#[test]
fn a_selection_limits_the_pixels_of_every_selected_layer() {
    let (mut s, block, text) = block_and_type_selected();
    let m0 = text_matrix(&s, text);
    // The left half of the block: only those pixels move; the type moves whole.
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 20, "height": 100})).unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50], "interpolation": "nearest"})).unwrap();
    let st = s.active().unwrap();
    let surf = st.doc.layer(block).unwrap().surface().unwrap();
    assert_eq!(surf.pixel(15, 15)[3], 0.0, "the selected part left");
    assert_eq!(surf.pixel(25, 15)[3], 1.0, "the rest stayed");
    assert_eq!(surf.pixel(15, 65)[3], 1.0, "and landed below");
    assert_eq!(text_matrix(&s, text)[5], m0[5] + 50.0);
}

/// Transform Again frames the selected layers together, so an empty active layer among them
/// no longer refuses with "nothing to transform".
#[test]
fn transform_again_repeats_on_the_selected_layers() {
    let mut s = session();
    let block = s.active().unwrap().active_layer.unwrap();
    s.execute("edit.transform", json!({"rect": [10, 10, 30, 20], "quad": [[20, 10], [40, 10], [40, 20], [20, 20]], "interpolation": "nearest"})).unwrap();
    let empty = LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
    s.execute("layer.select", json!({"layer": block.0})).unwrap();
    s.execute("layer.select", json!({"layer": empty.0, "mode": "add"})).unwrap();
    s.execute("edit.transform.again", json!({})).unwrap();
    assert_eq!(layer_bounds(&s, block), Rect::new(30, 10, 50, 20));
}

#[test]
fn scale_via_quad_and_undo() {
    let mut s = session();
    s.execute("edit.transform", json!({"quad": [[10, 10], [50, 10], [50, 30], [10, 30]]})).unwrap();
    let b = active_bounds(&s);
    assert!(b.width().abs_diff(40) <= 2 && b.height().abs_diff(20) <= 2, "{b:?}");
    s.undo();
    assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20));
}

#[test]
fn affine_matrix_and_perspective() {
    let mut s = session();
    // Translate by (40, 50).
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50]})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
    // Perspective: top edge narrower than the bottom.
    s.execute("edit.transform", json!({"quad": [[55, 60], [65, 60], [75, 70], [45, 70]]})).unwrap();
    let b = active_bounds(&s);
    assert!(b.x0 <= 46 && b.x1 >= 74, "{b:?}");
    assert!(s.execute("edit.transform", json!({"quad": [[0, 0], [0, 0], [0, 0], [0, 0]]})).is_err());
}

#[test]
fn a_linked_vector_mask_follows_a_perspective_transform() {
    let mut s = session();
    s.edit("mask", |doc, active| {
        let path = photocraft_vector::shapes::rect(10.0, 10.0, 20.0, 10.0);
        doc.layer_mut(active.unwrap()).unwrap().vector_mask = Some(photocraft_doc::VectorMask::new(path));
        Ok(())
    })
    .unwrap();
    // The mask frames the pixels exactly, so its corners go where the quad's do.
    let quad = [[12.0, 40.0], [52.0, 44.0], [46.0, 70.0], [10.0, 66.0]];
    s.execute("edit.transform", json!({ "quad": quad })).unwrap();
    let st = s.active().unwrap();
    let mask = st.doc.layer(st.active_layer.unwrap()).unwrap().vector_mask.as_ref().unwrap();
    let anchors: Vec<_> = mask.path.subpaths[0].knots.iter().map(|k| k.anchor).collect();
    for [x, y] in quad {
        assert!(anchors.iter().any(|a| (a.x - x).abs() < 1e-6 && (a.y - y).abs() < 1e-6), "no corner at ({x}, {y}): {anchors:?}");
    }
}

#[test]
fn background_becomes_layer_0() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 40, "height": 40})).unwrap();
    s.execute("edit.transform", json!({"quad": [[0, 0], [20, 0], [20, 20], [0, 20]]})).unwrap();
    let st = s.active().unwrap();
    let l = &st.doc.layers[0];
    assert_eq!(l.name, "Layer 0");
    assert!(l.surface().unwrap().format().alpha);
    assert_eq!(l.surface().unwrap().pixel(30, 30)[3], 0.0, "revealed area is transparent");
}

#[test]
fn with_selection_only_selected_pixels_move() {
    let mut s = session();
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50]})).unwrap();
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    assert_eq!(surf.pixel(15, 15)[3], 0.0, "lifted area is cleared");
    assert_eq!(surf.pixel(25, 15)[3], 1.0, "unselected part stays");
    assert_eq!(surf.pixel(15, 65)[3], 1.0, "moved pixels land");
    let sel = st.doc.selection.as_ref().unwrap().content_bounds();
    assert_eq!((sel.y0, sel.y1), (60, 70), "selection moves too");
}

/// A selection made from the layer's own soft edge (its transparency, or the moved pixels after
/// a move) lifts each edge pixel whole and leaves no ghost; an opaque pixel half selected still
/// splits half and half.
#[test]
fn soft_edges_selected_by_their_alpha_move_whole() {
    let mut s = session();
    s.edit("soft edge", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        for (x, a) in [(30, 0.75), (31, 0.5), (32, 0.25)] {
            surf.fill_rect(Rect::new(x, 10, x + 1, 20), &[1.0, 0.0, 0.0, a]);
        }
        let mut sel = Surface::new(PixelFormat::GRAY8);
        for (x, a) in [(30, 0.75), (31, 0.5), (32, 0.25)] {
            sel.fill_rect(Rect::new(x, 10, x + 1, 20), &[a]);
        }
        sel.fill_rect(Rect::new(10, 10, 20, 20), &[0.5]);
        doc.selection = Some(sel);
        Ok(())
    })
    .unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50], "interpolation": "nearest"})).unwrap();
    for (x, a) in [(30, 0.75), (31, 0.5), (32, 0.25)] {
        assert_eq!(alpha_at(&s, x, 15), 0.0, "x {x}: nothing left where it was");
        assert!((alpha_at(&s, x, 65) - a).abs() < 0.01, "x {x}: alpha {} where {a} moved", alpha_at(&s, x, 65));
    }
    assert!((alpha_at(&s, 15, 15) - 0.5).abs() < 0.01, "half the opaque pixel stays");
    assert!((alpha_at(&s, 15, 65) - 0.5).abs() < 0.01, "half the opaque pixel moves");
}

#[test]
fn type_layers_transform_as_vectors() {
    let mut s = session();
    let r = s.execute("type.create", json!({"x": 10, "y": 50, "text": "Hi", "size": 20})).unwrap();
    let id = r["layer"].as_u64().unwrap();
    let w0 = active_bounds(&s).width();
    s.execute("edit.transform", json!({"layer": id, "matrix": [2, 0, 0, 2, -10, -50]})).unwrap();
    let w1 = active_bounds(&s).width();
    assert!(w1 as f32 > w0 as f32 * 1.8, "{w0} → {w1}");
    let st = s.active().unwrap();
    let LayerContent::Text(t) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!() };
    assert!((t.transform.m[0] - 2.0).abs() < 1e-9);
    // Perspective on type is refused, like Photoshop.
    assert!(s.execute("edit.transform", json!({"layer": id, "quad": [[0, 0], [10, 0], [12, 10], [-2, 10]]})).is_err());
}

/// [`session`] plus a type layer at (10, 50) in a font that isn't installed, showing `pixels`
/// as a PSD brings them, set in the real font: a block the fallback face would never draw.
fn missing_font_type(pixels: Rect) -> (Session, LayerId) {
    let mut s = session();
    let r = s.execute("type.create", json!({"x": 10, "y": 50, "text": "Hi", "size": 20, "font": "No Such Font"})).unwrap();
    let id = LayerId(r["layer"].as_u64().unwrap());
    s.edit("psd pixels", |doc, _| {
        let LayerContent::Text(t) = &mut doc.layer_mut(id).unwrap().content else { panic!("not a type layer") };
        let mut c = Surface::new(t.cache.as_ref().unwrap().format());
        c.fill_rect(pixels, &[1.0, 0.0, 0.0, 1.0]);
        t.cache = Some(c);
        Ok(())
    })
    .unwrap();
    (s, id)
}

/// The pixels a type layer in a missing font shows are what moves, not the text set again in a
/// substitute font. It stays a type layer.
#[test]
fn a_type_layer_with_a_missing_font_transforms_its_pixels() {
    let (mut s, id) = missing_font_type(Rect::new(20, 30, 40, 40));
    s.execute("edit.transform", json!({"layer": id.0, "matrix": [1, 0, 0, 1, 25, 5]})).unwrap();
    let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("still a type layer") };
    assert!((t.transform.m[4] - 35.0).abs() < 1e-9 && (t.transform.m[5] - 55.0).abs() < 1e-9, "{:?}", t.transform);
    let c = t.cache.as_ref().unwrap();
    assert_eq!(c.content_bounds(), Rect::new(45, 35, 65, 45));
    assert!(c.pixel(55, 40)[0] > 0.99);
    let saved = photocraft_text::psd::parse_tysh(t.psd_raw.as_ref().unwrap()).unwrap().transform;
    assert!((saved.m[4] - 35.0).abs() < 1e-9 && (saved.m[5] - 55.0).abs() < 1e-9, "the saved TySh follows: {saved:?}");
}

/// Shrunk with the canvas it filled (Convert to Layers of a scaled smart object), a missing-font
/// type layer keeps its edge pixels opaque, as a pixel layer there does.
#[test]
fn a_missing_font_type_layer_shrunk_with_its_canvas_keeps_its_edge_opaque() {
    let canvas = Rect::new(0, 0, 40, 40);
    let (s, id) = missing_font_type(canvas);
    let mut l = s.active().unwrap().doc.layer(id).unwrap().clone();
    let half = Homography([0.5, 0., 0., 0., 0.5, 0., 0., 0., 1.]);
    transform_layer_in_canvas(&mut l, &half, Some(Affine { m: [0.5, 0., 0., 0.5, 0., 0.] }), Interp::Bicubic, canvas).unwrap();
    let LayerContent::Text(t) = &l.content else { panic!("still a type layer") };
    let c = t.cache.as_ref().unwrap();
    assert_eq!(c.content_bounds(), Rect::new(0, 0, 20, 20));
    for (x, y) in [(0, 0), (19, 0), (0, 19), (19, 19), (10, 0), (0, 10)] {
        assert!(c.pixel(x, y)[3] > 0.999, "{x},{y}: {:?}", c.pixel(x, y));
    }
}

/// The saved type record of a missing-font layer keeps what the file wrote (its layout and ink
/// boxes, measured with the real font); only its transform follows.
#[test]
fn a_missing_font_type_record_keeps_its_descriptors_through_a_transform() {
    let (mut s, id) = missing_font_type(Rect::new(20, 30, 40, 40));
    s.edit("psd record", |doc, _| {
        let dpi = doc.resolution_dpi;
        let LayerContent::Text(t) = &mut doc.layer_mut(id).unwrap().content else { panic!("not a type layer") };
        t.psd_raw = Some(std::sync::Arc::new(photocraft_text::psd::build_tysh(t, dpi, Some([-3.0, -61.0, 517.0, 19.0]))));
        Ok(())
    })
    .unwrap();
    let before = {
        let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("not a type layer") };
        photocraft_text::psd::parse_tysh(t.psd_raw.as_ref().unwrap()).unwrap()
    };
    s.execute("edit.transform", json!({"layer": id.0, "matrix": [1, 0, 0, 1, 25, 5]})).unwrap();
    let LayerContent::Text(t) = &s.active().unwrap().doc.layer(id).unwrap().content else { panic!("still a type layer") };
    let after = photocraft_text::psd::parse_tysh(t.psd_raw.as_ref().unwrap()).unwrap();
    assert_eq!(after.transform.m, t.transform.m, "the transform follows");
    assert!(after.text == before.text && after.warp == before.warp && after.bounds == before.bounds, "the descriptors are the file's");
}

#[test]
fn a_missing_font_type_layer_past_the_pixel_budget_is_refused_and_changes_nothing() {
    let (mut s, id) = missing_font_type(Rect::new(20, 30, 40, 40));
    let before = s.active().unwrap().doc.clone();
    let p = json!({"layer": id.0, "matrix": [1e5, 0, 0, 1e5, -2e6, -3e6]});
    let error = s.execute("edit.transform", p).unwrap_err().to_string();
    assert!(error.contains("not enough memory for transforming pixels"), "{error}");
    assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc), "the document is unchanged");
}

#[test]
fn shapes_move_and_transform_as_vectors() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 200, "height": 200})).unwrap();
    s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 40, 20], "fill": "#ff0000"})).unwrap();
    s.execute("layer.translate", json!({"dx": 30, "dy": 5})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(40, 15, 80, 35));
    s.execute("edit.transform", json!({"matrix": [2, 0, 0, 2, -40, -15]})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(40, 15, 120, 55));
    assert!(s.execute("edit.transform", json!({"quad": [[40, 15], [120, 15], [130, 55], [30, 55]]})).is_err());
}

#[test]
fn type_moves_with_the_move_command() {
    let mut s = session();
    s.execute("type.create", json!({"x": 10, "y": 50, "text": "Hi", "size": 20})).unwrap();
    let b0 = active_bounds(&s);
    s.execute("layer.translate", json!({"dx": 20, "dy": 10})).unwrap();
    let b1 = active_bounds(&s);
    assert_eq!((b1.x0 - b0.x0, b1.y0 - b0.y0), (20, 10));
}

// Layer masks and targets (#205)

/// `session()` plus a reveal-all mask with `hide` painted black (linked unless `linked` is false).
fn masked(hide: &[Rect], linked: bool) -> Session {
    let mut s = session();
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    s.edit("mask", |doc, active| {
        let m = doc.layer_mut(active.unwrap()).unwrap().mask.as_mut().unwrap();
        for r in hide {
            m.surface.fill_rect(*r, &[0.0]);
        }
        m.linked = linked;
        Ok(())
    })
    .unwrap();
    s
}

fn mask_at(s: &Session, x: i32, y: i32) -> f32 {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().mask.as_ref().unwrap().surface.sample_channel(x, y, 0)
}

fn alpha_at(s: &Session, x: i32, y: i32) -> f32 {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().pixel(x, y)[3]
}

#[test]
fn linked_raster_mask_moves_with_the_pixels() {
    let mut s = masked(&[Rect::new(10, 10, 20, 20)], true);
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50]})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
    assert!(mask_at(&s, 55, 65) < 0.01, "the hidden half moved with the pixels");
    assert!(mask_at(&s, 65, 65) > 0.99);
    assert!(mask_at(&s, 15, 15) > 0.99, "nothing hidden left behind");
}

#[test]
fn linked_mask_with_a_selection_moves_only_the_selected_region() {
    // The selection covers the left half of the red rect; the mask hides its left quarter
    // (selected) and its right quarter (not selected).
    let mut s = masked(&[Rect::new(10, 10, 15, 20), Rect::new(25, 10, 30, 20)], true);
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50]})).unwrap();
    // Moved pixels and their mask line up.
    assert_eq!(alpha_at(&s, 12, 65), 1.0);
    assert!(mask_at(&s, 12, 65) < 0.01, "selected hidden quarter moved");
    assert!(mask_at(&s, 17, 65) > 0.99, "selected visible quarter moved");
    // The vacated area reads as revealed (default), with transparent pixels.
    assert_eq!(alpha_at(&s, 12, 15), 0.0);
    assert!(mask_at(&s, 12, 15) > 0.99);
    // The unselected part of the mask stays, aligned with the unselected pixels.
    assert_eq!(alpha_at(&s, 27, 15), 1.0);
    assert!(mask_at(&s, 27, 15) < 0.01, "unselected mask stays put");
    assert!(mask_at(&s, 27, 65) > 0.99, "and isn't copied along");
    // Every pixel's mask value is where it was relative to the pixel.
    for (x, y) in [(11, 61), (14, 69), (15, 61), (19, 69)] {
        let want = if x < 15 { 0.0 } else { 1.0 };
        assert!((mask_at(&s, x, y) - want).abs() < 0.01, "({x},{y})");
    }
}

#[test]
fn unlinked_mask_stays_put() {
    let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50]})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
    assert!(mask_at(&s, 15, 15) < 0.01);
    assert!(mask_at(&s, 55, 65) > 0.99);
    // With a selection too.
    let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50]})).unwrap();
    assert!(mask_at(&s, 15, 15) < 0.01 && mask_at(&s, 15, 65) > 0.99);
}

#[test]
fn targeted_unlinked_mask_transforms_alone() {
    let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50], "target": "mask"})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20), "pixels untouched");
    assert!(mask_at(&s, 55, 65) < 0.01, "mask moved");
    assert!(mask_at(&s, 15, 15) > 0.99, "vacated area reads as the default");
    s.undo();
    assert!(mask_at(&s, 15, 15) < 0.01, "one undo step");
    // With a selection, only its part of the mask.
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 5, "height": 10})).unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 0, 50], "target": "mask"})).unwrap();
    assert!(mask_at(&s, 12, 65) < 0.01 && mask_at(&s, 12, 15) > 0.99);
    assert!(mask_at(&s, 17, 15) < 0.01, "unselected mask stays");
    assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20), "pixels untouched");
}

#[test]
fn targeted_linked_mask_moves_with_its_layer() {
    // Photoshop: a linked mask can't move without its layer.
    let mut s = masked(&[Rect::new(10, 10, 20, 20)], true);
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50], "target": "mask"})).unwrap();
    assert_eq!(active_bounds(&s), Rect::new(50, 60, 70, 70));
    assert!(mask_at(&s, 55, 65) < 0.01);
}

#[test]
fn targeted_alpha_channel_transforms_alone() {
    let mut s = session();
    s.execute("channel.new", json!({})).unwrap();
    s.edit("paint channel", |doc, _| {
        doc.channels[0].surface.fill_rect(Rect::new(10, 10, 20, 20), &[1.0]);
        Ok(())
    })
    .unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 40, 50], "target": {"channel": 0}})).unwrap();
    let st = s.active().unwrap();
    let ch = &st.doc.channels[0].surface;
    assert!(ch.sample_channel(55, 65, 0) > 0.99 && ch.sample_channel(15, 15, 0) < 0.01);
    assert_eq!(active_bounds(&s), Rect::new(10, 10, 30, 20), "layer untouched");
}

#[test]
fn transform_targets_fail_gracefully() {
    let mut s = session();
    let m = json!([1, 0, 0, 1, 5, 5]);
    assert!(s.execute("edit.transform", json!({"matrix": m, "target": "mask"})).is_err(), "no mask");
    assert!(s.execute("edit.transform", json!({"matrix": m, "target": {"channel": 9}})).is_err());
    assert!(s.execute("edit.transform", json!({"matrix": m, "target": "quickMask"})).is_err());
    // Unknown target shapes fall back to the pixels.
    s.execute("edit.transform", json!({"matrix": m, "target": 7})).unwrap();
    s.execute("edit.transform", json!({"matrix": m, "target": {"channel": "x"}})).unwrap();
    // Selections that miss the mask entirely transform nothing, without panicking.
    let mut s = masked(&[Rect::new(10, 10, 20, 20)], false);
    s.execute("select.rect", json!({"x": 80, "y": 80, "width": 5, "height": 5})).unwrap();
    let _ = s.execute("edit.transform", json!({"matrix": [1e9, 0, 0, 1e9, 0, 0], "target": "mask"}));
    let _ = s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 1e12, 0], "target": "mask"}));
}

#[test]
fn split_gray_selected_rejects_non_gray() {
    let s = Surface::new(PixelFormat::RGBA8);
    let mut sel = Surface::new(PixelFormat::GRAY8);
    sel.fill_rect(Rect::new(0, 0, 4, 4), &[1.0]);
    assert!(split_gray_selected(&s, &sel).is_none());
}

#[test]
fn dsfix_v026_symbol_linked_mask_moves_whole_with_selection() {
    use photocraft_doc::{LayerMask, SymbolId, SymbolInstance};
    let mut l = Layer::new("Symbol", LayerContent::Symbol(SymbolInstance { symbol: SymbolId(1), transform: Affine::IDENTITY, cache: None }));
    let mut mask = LayerMask::hide_all();
    mask.surface.fill_rect(Rect::new(10, 10, 20, 20), &[1.]);
    l.mask = Some(mask);
    let mut selection = Surface::new(PixelFormat::GRAY8);
    selection.fill_rect(Rect::new(10, 10, 15, 20), &[1.]);
    let a = Affine::translate(30., 0.);
    let h = Homography([1., 0., 30., 0., 1., 0., 0., 0., 1.]);
    transform_layer(Some(&selection), Locks::default(), &mut l, &h, Some(a), Interp::Nearest).unwrap();
    let m = &l.mask.as_ref().unwrap().surface;
    assert_eq!(m.sample_channel(42, 15, 0), 1.);
    assert_eq!(m.sample_channel(47, 15, 0), 1.);
    assert_eq!(m.sample_channel(17, 15, 0), 0.);
}

#[test]
fn tile_compositing_matches_dense_straight_alpha_and_shares_opaque_tiles() {
    use photocraft_color::{ColorMode, SampleType};
    use photocraft_geom::TileCoord;
    for mode in [ColorMode::Rgb, ColorMode::Grayscale, ColorMode::Cmyk, ColorMode::Lab] {
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let format = PixelFormat::new(mode, sample, true);
            for default_alpha in [0.0, 0.3] {
                let default = photocraft_raster::from_rgba(&format, [0.2, 0.4, 0.6, default_alpha]);
                let mut top = Surface::with_default(format, &default);
                let opaque = photocraft_raster::from_rgba(&format, [0.8, 0.2, 0.4, 1.0]);
                top.fill_rect(Rect::new(256, 0, 512, 256), &opaque);
                top.fill_rect(Rect::new(-5, -2, 3, 3), &photocraft_raster::from_rgba(&format, [0.3, 0.7, 0.1, 0.4]));
                let mut actual = Surface::new(format);
                actual.fill_rect(Rect::new(-10, -10, 260, 260), &photocraft_raster::from_rgba(&format, [0.2, 0.5, 0.9, 0.6]));
                let mut expected = actual.clone();
                let bounds = top.content_bounds();
                let channels = format.channels();
                let alpha = channels - 1;
                let pixels = top.read_region(bounds);
                let mut destination = expected.read_region(bounds);
                for (dst, src) in destination.chunks_exact_mut(channels).zip(pixels.chunks_exact(channels)) {
                    let output_alpha = src[alpha] + dst[alpha] * (1.0 - src[alpha]);
                    if output_alpha > 0.0 {
                        for channel in 0..alpha {
                            dst[channel] = (src[channel] * src[alpha] + dst[channel] * dst[alpha] * (1.0 - src[alpha])) / output_alpha;
                        }
                    }
                    dst[alpha] = output_alpha;
                }
                expected.write_region(bounds, &destination);
                composite_over(&mut actual, &top).unwrap();
                for (a, b) in actual.read_region(bounds).iter().zip(expected.read_region(bounds)) {
                    assert!((a - b).abs() <= 2e-6, "{mode:?}/{sample:?}: {a} vs {b}");
                }
                if default_alpha == 0.0 {
                    let coordinate = TileCoord { tx: 1, ty: 0 };
                    assert!(std::sync::Arc::ptr_eq(actual.tile(coordinate).unwrap(), top.tile(coordinate).unwrap()));
                }
            }
        }
    }
}

#[test]
fn compositing_allocation_failure_leaves_the_destination_unchanged() {
    let mut top = Surface::new(PixelFormat::RGBA8);
    top.fill_rect(Rect::new(0, 0, 2, 2), &[1.0, 0.0, 0.0, 0.5]);
    let mut destination = Surface::new(PixelFormat::RGBA8);
    let before = destination.clone();
    crate::allocation::fail_next_for_test();
    let error = composite_over(&mut destination, &top).unwrap_err();
    assert!(error.to_string().contains("not enough memory for compositing selected pixels"));
    assert_eq!(destination, before);
}
