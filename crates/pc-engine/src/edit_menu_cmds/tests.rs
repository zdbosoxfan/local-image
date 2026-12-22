use super::*;
use photocraft_doc::vector::Subpath;

fn session(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 64, "height": 48, "depth": depth, "background": "white"})).unwrap();
    s
}

fn px(s: &Session, x: i32, y: i32) -> Vec<f32> {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().pixel(x, y)
}

fn active(s: &Session) -> &Layer {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap()
}

/// Purge All empties process-wide caches: tests that purge, or need a cache filled, take turns.
static PURGE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn fade_blends_last_step_at_all_depths() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        assert!(!s.is_enabled("edit.fade"), "nothing to fade yet");
        s.execute("edit.fill", json!({"color": "#000000"})).unwrap();
        assert!(s.is_enabled("edit.fade"));
        let undo_steps = s.active().unwrap().history.past_len();
        s.execute("edit.fade", json!({"opacity": 25})).unwrap();
        let v = px(&s, 5, 5);
        assert!((v[0] - 0.75).abs() < 0.01, "depth {depth}: {v:?}");
        // One history step, labelled after the faded command, and Fade can't repeat.
        assert_eq!(s.active().unwrap().history.past_len(), undo_steps + 1);
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Fade Fill"));
        assert!(!s.is_enabled("edit.fade"));
        s.undo();
        assert_eq!(px(&s, 5, 5)[0], 0.0);
    }
}

#[test]
fn fade_with_blend_mode_and_invalidation() {
    let mut s = session(8);
    s.execute("edit.fill", json!({"color": "#808080"})).unwrap();
    s.execute("image.adjustments.invert", json!({})).unwrap();
    // Difference of grey and inverted grey at 100%: |0.502 − 0.498| ≈ 0.
    s.execute("edit.fade", json!({"opacity": 100, "mode": "difference"})).unwrap();
    assert!(px(&s, 1, 1)[0] < 0.02);
    // Any other edit in between disables Fade.
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    assert!(!s.is_enabled("edit.fade"));
    assert!(s.execute("edit.fade", json!({})).is_err());
    // Queries don't.
    s.execute("edit.fill", json!({"color": "#00ff00"})).unwrap();
    s.execute("document.inspect", json!({})).unwrap();
    assert!(s.is_enabled("edit.fade"));
    assert!(s.execute("edit.fade", json!({"mode": "nonsense"})).is_err());
}

#[test]
fn purge_commands() {
    let _purging = PURGE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut s = session(8);
    assert!(!s.is_enabled("edit.purge.undo"));
    assert!(s.is_enabled("edit.purge.videoCache"));
    s.execute("edit.fill", json!({"color": "#000000"})).unwrap();
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    let r = s.execute("edit.purge.undo", json!({})).unwrap();
    assert_eq!(r["purged"][0], "undo");
    assert!(r["bytes"].as_u64().unwrap() > 0);
    // One step left to undo (the black fill is gone from history).
    assert!(s.undo());
    assert!(!s.undo());
    s.execute("select.all", json!({})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.is_enabled("edit.purge.clipboard"));
    s.execute("edit.purge.clipboard", json!({})).unwrap();
    assert!(s.clipboard.is_none());
    assert!(!s.is_enabled("edit.purge.clipboard"));
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    s.execute("edit.fill", json!({"color": "#000000"})).unwrap();
    s.execute("edit.purge.histories", json!({})).unwrap();
    assert!(s.documents().iter().all(|d| !d.history.can_undo()));
    assert!(!s.is_enabled("edit.purge.histories"));
    assert_eq!(s.execute("edit.purge.videoCache", json!({})).unwrap()["bytes"], 0);
    let _ = s.execute("edit.purge.all", json!({}));
}

#[test]
fn purge_all_releases_the_shape_stroke_cache() {
    let _purging = PURGE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use photocraft_doc::vector::{ShapeLayer, ShapeStroke};
    let shape = ShapeLayer {
        path: Path::new(vec![Subpath::polygon(&[(4.0, 4.0), (40.0, 4.0), (40.0, 30.0), (4.0, 30.0)])]),
        fill: Some(photocraft_doc::Fill::Solid(photocraft_color::Color::WHITE)),
        stroke: Some(ShapeStroke { width: 3.0, ..ShapeStroke::default() }),
        live: None,
        cache: None,
        psd_raw: None,
    };
    photocraft_compose::shape_split::split(&shape, Rect::new(0, 0, 64, 48), photocraft_color::SampleType::U8).expect("stroked");
    let mut s = Session::new();
    assert!(s.is_enabled("edit.purge.all"), "a cached split is something to purge");
    let r = s.execute("edit.purge.all", json!({})).unwrap();
    assert!(r["purged"].as_array().unwrap().contains(&json!("shape stroke cache")), "{r}");
}

/// White canvas with vertical black stripes, a red blob to remove, and a selection around it.
fn blob_session(depth: u32) -> Session {
    let mut s = session(depth);
    s.edit("stripes", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        for x in (0..64).step_by(8) {
            surf.fill_rect(Rect::new(x, 0, x + 3, 48), &[0.0, 0.0, 0.0, 1.0]);
        }
        surf.fill_rect(Rect::new(28, 18, 36, 28), &[1.0, 0.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    s.execute("select.rect", json!({"x": 26, "y": 16, "width": 12, "height": 14})).unwrap();
    s
}

#[test]
fn content_aware_fill_huge_area_neither_panics_nor_wraps() {
    let mut s = blob_session(8);
    // `[1e30, 0, 1e30, 10]` overflowed the i32 additions in the area parser (a debug-build
    // panic, a garbage sampling window in release); the additions saturate now, so the area lies
    // wholly right of the canvas: nothing to sample, which is an error, not a black fill (#6532).
    let before = s.active().unwrap().doc.clone();
    let past = s.active().unwrap().history.past_len();
    let err = s.execute("edit.contentAwareFill", json!({"sampling": "custom", "area": [1e30, 0.0, 1e30, 10.0], "colorAdaptation": "none"})).unwrap_err();
    assert!(err.to_string().contains("nothing to sample from"), "{err}");
    let st = s.active().unwrap();
    assert!(std::sync::Arc::ptr_eq(&before, &st.doc), "the document changed");
    assert_eq!(st.history.past_len(), past, "a history step was recorded");
    // A malformed area names the problem instead of silently falling back.
    for area in [json!([0.0, 0.0, null, 10.0]), json!([0.0, 0.0, 10.0]), json!("nope")] {
        let err = s.execute("edit.contentAwareFill", json!({"sampling": "custom", "area": area})).unwrap_err();
        assert!(err.to_string().contains("`area`"), "{err}");
    }
}

/// #6532: a sampling area with no pixels outside the fill area is refused instead of filling it
/// black, and leaves the document untouched; any margin past the selection fills.
#[test]
fn content_aware_fill_with_nothing_to_sample_is_refused() {
    let mut s = blob_session(8);
    let before = px(&s, 30, 22);
    let revision = s.active().unwrap().revision;
    for p in [json!({"sampling": "rectangular", "margin": 0}), json!({"sampling": "custom", "area": [28, 18, 4, 4]})] {
        let e = s.execute("edit.contentAwareFill", p.clone()).unwrap_err().to_string();
        assert!(e.contains("nothing to sample from"), "{p}: {e}");
        assert_eq!(px(&s, 30, 22), before, "{p}: nothing was filled");
        assert_eq!(s.active().unwrap().revision, revision, "{p}: no history step");
    }
    s.execute("edit.contentAwareFill", json!({"sampling": "rectangular", "margin": 1})).unwrap();
    assert_ne!(px(&s, 30, 22), before, "the red blob is filled from around the selection");
}

/// `blob_session` with the canvas declared as `size` and a sparse selection of `rects`, as a
/// loaded `.pcraft` can hold (#963). Nothing here allocates more than a few tiles.
fn huge_selection(size: (u32, u32), rects: &[Rect]) -> Session {
    let mut s = blob_session(8);
    let st = s.active_mut().unwrap();
    let doc = std::sync::Arc::make_mut(&mut st.doc);
    doc.size = photocraft_geom::Size::new(size.0, size.1);
    let mut sel = Surface::new(PixelFormat::GRAY8);
    for r in rects {
        sel.fill_rect(*r, &[1.0]);
    }
    doc.selection = Some(sel);
    s
}

/// A sampling window too large to read, or whose margin overflows, is the size error: no panic,
/// no huge allocation, the document and history untouched (upstream 3ac39e1e, #963).
#[test]
fn content_aware_fill_huge_window_is_an_error() {
    // Largest extent whose `ext * 3` still fits in i32.
    const EDGE: i32 = i32::MAX / 3;
    let max = i32::MAX;
    let big = (2_000_000_000, 2_000_000_000);
    let dot = Rect::new(0, 0, 1, 1);
    let cases = [
        ("auto, wide, just above", big, vec![dot, Rect::new(EDGE, 0, EDGE + 1, 1)], json!({})),
        ("auto, tall, just above", big, vec![dot, Rect::new(0, EDGE, 1, EDGE + 1)], json!({})),
        ("auto, wide, just below", big, vec![dot, Rect::new(EDGE - 1, 0, EDGE, 1)], json!({})),
        (
            "auto, extreme coordinates",
            (max as u32, max as u32),
            vec![Rect::new(i32::MIN, i32::MIN, i32::MIN + 1, i32::MIN + 1), dot, Rect::new(max - 2, max - 2, max - 1, max - 1)],
            json!({}),
        ),
        (
            "rectangular, small selection",
            (300_000, 300_000),
            vec![Rect::new(150_000, 150_000, 150_001, 150_001)],
            json!({"sampling": "rectangular", "margin": 100_000}),
        ),
        ("rectangular, huge extent", big, vec![dot, Rect::new(EDGE + 1, 0, EDGE + 2, 1)], json!({"sampling": "rectangular"})),
        ("custom, whole canvas", big, vec![dot], json!({"sampling": "custom", "area": [0, 0, 2_000_000_000, 2_000_000_000]})),
    ];
    for (name, size, rects, p) in cases {
        let mut s = huge_selection(size, &rects);
        let before = s.active().unwrap().doc.clone();
        let past = s.active().unwrap().history.past_len();
        let err = s.execute("edit.contentAwareFill", p).expect_err(name).to_string();
        assert!(err.contains("too large for Content-Aware fill"), "{name}: {err}");
        let st = s.active().unwrap();
        assert!(std::sync::Arc::ptr_eq(&before, &st.doc), "{name}: the document changed");
        assert_eq!(st.history.past_len(), past, "{name}: a history step was recorded");
    }
    // Control: an ordinary selection still fills.
    let mut s = huge_selection((64, 48), &[Rect::new(26, 16, 38, 30)]);
    let r = s.execute("edit.contentAwareFill", json!({"colorAdaptation": "none"})).unwrap();
    assert!(r["filled"].as_u64().unwrap() > 100);
}

#[test]
fn content_aware_fill_removes_object_at_all_depths() {
    for depth in [8, 16, 32] {
        let mut s = blob_session(depth);
        assert!(s.is_enabled("edit.contentAwareFill"));
        let r = s.execute("edit.contentAwareFill", json!({"colorAdaptation": "none"})).unwrap();
        assert!(r["filled"].as_u64().unwrap() > 100);
        for (x, y) in [(30, 20), (33, 25)] {
            let v = px(&s, x, y);
            assert!(!(v[0] > 0.9 && v[1] < 0.1), "depth {depth}: red left at ({x},{y}): {v:?}");
        }
        // Outside the selection untouched.
        assert_eq!(px(&s, 1, 1)[0], 0.0);
        assert_eq!(px(&s, 4, 1)[0], 1.0);
        s.undo();
        assert_eq!(px(&s, 30, 20)[1], 0.0, "undo restores the blob");
    }
}

#[test]
fn content_aware_fill_outputs_and_sampling() {
    let mut s = blob_session(8);
    let base = s.active().unwrap().active_layer.unwrap();
    let r = s.execute("edit.contentAwareFill", json!({"output": "new", "sampling": "rectangular", "margin": 12})).unwrap();
    let nid = LayerId(r["layer"].as_u64().unwrap());
    assert_ne!(nid, base);
    // The new layer holds only the fill.
    let l = s.active().unwrap().doc.layer(nid).unwrap();
    let b = l.surface().unwrap().content_bounds();
    assert!(Rect::new(26, 16, 38, 30).contains_rect(&b), "{b:?}");
    s.undo();
    let r = s.execute("edit.contentAwareFill", json!({"output": "duplicate", "sampling": "custom", "area": [0, 0, 20, 48], "mirror": true})).unwrap();
    assert_eq!(s.active().unwrap().doc.layer(LayerId(r["layer"].as_u64().unwrap())).unwrap().name, "Background copy");
    assert!(s.execute("edit.contentAwareFill", json!({"sampling": "custom"})).is_err());
    assert!(s.execute("edit.contentAwareFill", json!({"output": "elsewhere"})).is_err());
    s.execute("select.deselect", json!({})).unwrap();
    assert!(!s.is_enabled("edit.contentAwareFill"));
}

#[test]
fn content_aware_fill_adds_no_layer_to_a_locked_group() {
    for lock in ["all", "pixels"] {
        let mut s = blob_session(8);
        let source = s.active().unwrap().active_layer.unwrap();
        s.execute("layer.groupLayers", json!({"name": "G"})).unwrap();
        s.execute("layer.lockLayers", json!({lock: true})).unwrap();
        s.execute("layer.select", json!({"layer": source.0})).unwrap();
        let before = s.active().unwrap().doc.clone();
        let refusal = s.execute("edit.contentAwareFill", json!({"output": "new"})).unwrap_err().to_string();
        assert!(refusal.contains("group is locked"), "{lock}: {refusal}");
        assert_eq!(*s.active().unwrap().doc, *before, "{lock}: the document is unchanged");
    }
}

/// On a layer that isn't pixels (a shape here; a Develop Smart Object from the Library behaves
/// the same), Content-Aware Fill samples what shows and fills a new layer above it.
#[test]
fn content_aware_fill_on_a_non_pixel_layer_fills_a_new_layer_from_the_composite() {
    let mut s = blob_session(8);
    let shape = s.execute("shape.create", json!({"kind": "rect", "rect": [50, 2, 10, 10], "fill": "#00ff00"})).unwrap()["layer"].as_u64().unwrap();
    assert!(s.is_enabled("edit.contentAwareFill"));
    let r = s.execute("edit.contentAwareFill", json!({"colorAdaptation": "none"})).unwrap();
    let nid = LayerId(r["layer"].as_u64().unwrap());
    assert_ne!(nid.0, shape);
    let st = s.active().unwrap();
    assert_eq!(st.active_layer, Some(nid));
    let order: Vec<LayerId> = st.doc.walk().into_iter().map(|(_, _, l)| l.id).collect();
    assert_eq!(order.iter().position(|l| *l == nid), order.iter().position(|l| l.0 == shape).map(|i| i + 1), "right above the shape");
    let l = st.doc.layer(nid).unwrap();
    assert!(matches!(l.content, LayerContent::Raster(_)));
    for (x, y) in [(30, 20), (33, 25)] {
        let v = l.surface().unwrap().pixel(x, y);
        assert!(v[3] > 0.9 && !(v[0] > 0.9 && v[1] < 0.1), "({x},{y}) holds the fill, not the blob: {v:?}");
    }
    assert_eq!(l.surface().unwrap().pixel(2, 2)[3], 0.0, "only the selection is filled");
    // The shape is untouched.
    assert!(matches!(st.doc.layer(LayerId(shape)).unwrap().content, LayerContent::Shape(_)));
}

#[test]
fn content_aware_scale_keeps_subject() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            surf.fill_rect(Rect::new(0, 0, 64, 48), &[0.5, 0.5, 0.5, 1.0]);
            for x in 20..26 {
                let c = if x % 2 == 0 { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 1.0] };
                surf.fill_rect(Rect::new(x, 0, x + 1, 48), &c);
            }
            Ok(())
        })
        .unwrap();
        let r = s.execute("edit.contentAwareScale", json!({"width": 40})).unwrap();
        assert_eq!(r["to"], json!([40, 48]));
        let surf = active(&s).surface().unwrap();
        assert_eq!(surf.content_bounds(), Rect::new(0, 0, 40, 48), "depth {depth}");
        let striped = (0..40).filter(|x| {
            let p = surf.pixel(*x, 10);
            p[1] < 0.05 && (p[0] > 0.95 || p[2] > 0.95)
        });
        assert_eq!(striped.count(), 6, "depth {depth}: the striped subject survives");
        s.undo();
        assert_eq!(active(&s).surface().unwrap().content_bounds().width(), 64);
    }
}

#[test]
fn content_aware_scale_params() {
    let mut s = session(8);
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("paint", |doc, active| {
        doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(0, 0, 32, 32), &[0.8, 0.6, 0.5, 1.0]);
        Ok(())
    })
    .unwrap();
    let r = s.execute("edit.contentAwareScale", json!({"scaleX": 150, "scaleY": 50, "amount": 50, "protectSkinTones": true})).unwrap();
    assert_eq!(r["to"], json!([48, 16]));
    assert!(s.execute("edit.contentAwareScale", json!({"width": 0})).is_err());
    assert!(s.execute("edit.contentAwareScale", json!({"protect": "no such channel"})).is_err());
}

#[test]
fn content_aware_scale_enlarges_a_one_pixel_line() {
    // A 1 px wide (or tall) layer has no seam to spare, so enlarging it used to return the line
    // unchanged and crash or write a short buffer. The line's single column (row) is repeated.
    for (line, params, to) in [
        (Rect::new(10, 0, 11, 48), json!({"width": 5}), [5, 48]),
        (Rect::new(10, 0, 11, 48), json!({"width": 6, "height": 30}), [6, 30]),
        (Rect::new(0, 7, 64, 8), json!({"height": 4}), [64, 4]),
        (Rect::new(0, 7, 64, 8), json!({"width": 20, "height": 3}), [20, 3]),
    ] {
        let mut s = session(8);
        s.execute("layer.new.layer", json!({})).unwrap();
        s.edit("paint", |doc, active| {
            doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(line, &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        let r = s.execute("edit.contentAwareScale", params.clone()).unwrap();
        assert_eq!(r["to"], json!(to), "{params}");
        let b = active(&s).surface().unwrap().content_bounds();
        assert_eq!([b.width(), b.height()], to, "{params}");
        assert_eq!(px(&s, b.x0 + b.width() as i32 - 1, b.y0 + b.height() as i32 - 1), vec![1.0, 0.0, 0.0, 1.0], "{params}");
    }
}

fn square_path(x: f64, y: f64, w: f64) -> Path {
    Path::new(vec![Subpath::polygon(&[(x, y), (x + w, y), (x + w, y + w), (x, y + w)])])
}

#[test]
fn define_custom_shape_and_preset_manager() {
    let mut s = session(8);
    assert!(!s.is_enabled("edit.defineCustomShape"));
    s.edit("path", |doc, _| {
        doc.work_path = Some(square_path(4.0, 4.0, 10.0));
        Ok(())
    })
    .unwrap();
    s.execute("edit.defineCustomShape", json!({"name": "Box"})).unwrap();
    s.execute("edit.defineCustomShape", json!({})).unwrap();
    assert_eq!(custom_shapes(&s).len(), 2);
    assert_eq!(custom_shapes(&s)[1].name, "Shape 2");
    let list = s.execute("edit.presets.presetManager", json!({})).unwrap();
    assert_eq!(list["customShapes"], json!(["Box", "Shape 2"]));
    assert!(list["brushes"].as_array().unwrap().len() > 3);
    s.execute("edit.presets.presetManager", json!({"action": "rename", "kind": "customShapes", "name": "Shape 2", "newName": "Star"})).unwrap();
    s.execute("edit.presets.presetManager", json!({"action": "move", "kind": "customShapes", "index": 1, "to": 0})).unwrap();
    assert_eq!(custom_shapes(&s)[0].name, "Star");
    s.execute("edit.presets.presetManager", json!({"action": "delete", "kind": "customShapes", "name": "Box"})).unwrap();
    assert_eq!(custom_shapes(&s).len(), 1);
    assert!(s.execute("edit.presets.presetManager", json!({"action": "delete", "kind": "gradients", "index": 0})).is_err());
    // The pattern library (Edit › Define Pattern) is managed here too.
    let n = list["patterns"].as_array().unwrap().len();
    assert!(n > 0);
    s.execute("edit.presets.presetManager", json!({"action": "rename", "kind": "patterns", "index": 0, "newName": "First"})).unwrap();
    s.execute("edit.presets.presetManager", json!({"action": "delete", "kind": "patterns", "name": "First"})).unwrap();
    assert_eq!(s.patterns.items.len(), n - 1);
    // Export → import into a fresh session.
    s.execute("brush.presets.save", json!({"name": "Mine"})).unwrap();
    let out = s.execute("edit.presets.exportImportPresets", json!({"action": "export"})).unwrap();
    assert_eq!(out["brushes"], 1, "built-ins are not exported by default");
    let mut t = Session::new();
    let r = t.execute("edit.presets.exportImportPresets", json!({"action": "import", "data": out["data"].to_string()})).unwrap();
    assert_eq!((r["brushes"].as_u64(), r["customShapes"].as_u64()), (Some(1), Some(1)));
    assert!(t.tools.presets.iter().any(|b| b.name == "Mine"));
    assert_eq!(custom_shapes(&t)[0].path, custom_shapes(&s)[0].path);
    assert!(t.execute("edit.presets.exportImportPresets", json!({"action": "import", "data": {"format": "other"}})).is_err());
}

#[test]
fn an_export_import_round_trip_keeps_two_shapes_of_one_name() {
    let mut s = session(8);
    for (name, at) in [("Star", 10.0), ("Other", 40.0)] {
        s.edit("path", |doc, _| {
            doc.work_path = Some(square_path(at, at, 10.0));
            Ok(())
        })
        .unwrap();
        s.execute("edit.defineCustomShape", json!({"name": name})).unwrap();
    }
    s.execute("edit.presets.presetManager", json!({"action": "rename", "kind": "customShapes", "name": "Other", "newName": "Star"})).unwrap();
    let exported = s.execute("edit.presets.exportImportPresets", json!({"action": "export", "kinds": ["customShapes"]})).unwrap();
    let mut t = Session::new();
    // Importing again replaces each by position.
    for round in ["added", "replaced"] {
        t.execute("edit.presets.exportImportPresets", json!({"action": "import", "data": exported["data"]})).unwrap();
        let shapes: Vec<_> = custom_shapes(&t).iter().map(|c| (c.name.as_str(), c.path.clone())).collect();
        assert_eq!(shapes, [("Star", square_path(10.0, 10.0, 10.0)), ("Star", square_path(40.0, 40.0, 10.0))], "{round}");
    }
}

#[test]
fn define_brush_preset_wraps_define_from_selection() {
    let mut s = session(8);
    assert!(!s.is_enabled("edit.defineBrushPreset"));
    s.execute("edit.fill", json!({"color": "#000000"})).unwrap();
    s.execute("select.rect", json!({"x": 2, "y": 2, "width": 10, "height": 10})).unwrap();
    s.execute("edit.defineBrushPreset", json!({})).unwrap();
    assert!(s.tools.presets.iter().any(|b| b.name == "Sampled Brush 1"));
}

#[test]
fn find_matches_cases() {
    assert_eq!(find_matches("Cat cat CAT", "cat", false, false), vec![(0, 3), (4, 7), (8, 11)]);
    assert_eq!(find_matches("Cat cat CAT", "cat", true, false), vec![(4, 7)]);
    assert_eq!(find_matches("cat catalog bobcat", "cat", false, true), vec![(0, 3)]);
    assert_eq!(find_matches("Straße STRASSE", "straße", false, false), vec![(0, 7)]);
    assert!(find_matches("abc", "", false, false).is_empty());
}

#[test]
fn find_and_replace_across_type_layers() {
    let mut s = session(8);
    assert!(!s.is_enabled("edit.findAndReplaceText"));
    s.execute("type.create", json!({"text": "Hello world", "x": 4, "y": 20, "size": 12})).unwrap();
    s.execute("type.create", json!({"text": "world peace, World", "x": 4, "y": 40, "size": 12})).unwrap();
    let r = s.execute("edit.findAndReplaceText", json!({"find": "world", "replace": "planet"})).unwrap();
    assert_eq!((r["count"].as_u64(), r["layers"].as_u64()), (Some(3), Some(2)));
    let texts: Vec<String> = s
        .active()
        .unwrap()
        .doc
        .walk()
        .into_iter()
        .filter_map(|(_, _, l)| match &l.content {
            LayerContent::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&"Hello planet".to_string()), "{texts:?}");
    assert!(texts.contains(&"planet peace, planet".to_string()), "{texts:?}");
    s.undo();
    // Step through matches: case-sensitive finds only lower-case "world".
    let f1 = s.execute("edit.findAndReplaceText", json!({"find": "world", "action": "find", "caseSensitive": true})).unwrap();
    assert_eq!(f1["found"]["text"], "world");
    let f2 = s.execute("edit.findAndReplaceText", json!({"find": "world", "action": "changeFind", "replace": "Earth", "caseSensitive": true})).unwrap();
    assert!(f2["changed"].is_object());
    assert_eq!(f2["found"]["text"], "world");
    assert_ne!(f2["found"]["layer"], f2["changed"]["layer"]);
    assert!(s.execute("edit.findAndReplaceText", json!({"find": ""})).is_err());
}

#[test]
fn find_in_the_active_layer_finds_nothing_when_it_is_not_type() {
    // #703: `allLayers: false` with a raster layer active leaves nothing to search.
    let mut s = session(8);
    let id = s.execute("type.create", json!({"text": "abc def", "x": 2, "y": 12})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.new.layer", json!({"name": "raster"})).unwrap();
    let steps = s.active().unwrap().history.entries().len();
    for action in ["find", "change", "changeFind"] {
        for forward in [true, false] {
            let r =
                s.execute("edit.findAndReplaceText", json!({"find": "abc", "replace": "x", "allLayers": false, "action": action, "forward": forward})).unwrap();
            assert!(r["found"].is_null() && r["changed"].is_null(), "{action} {forward}: {r}");
        }
    }
    let r = s.execute("edit.findAndReplaceText", json!({"find": "abc", "replace": "x", "allLayers": false})).unwrap();
    assert_eq!(r["count"].as_u64(), Some(0));
    assert_eq!(s.active().unwrap().history.entries().len(), steps);
    // With the type layer active, the same search finds it.
    s.execute("layer.select", json!({"layer": id})).unwrap();
    let r = s.execute("edit.findAndReplaceText", json!({"find": "abc", "allLayers": false, "action": "find"})).unwrap();
    assert_eq!((r["found"]["layer"].as_u64(), r["found"]["text"].as_str()), (Some(id), Some("abc")));
}

/// Two type layers reading "cat" in document X, a match found in X, then a copy of X (same layer
/// ids and text) opened as document Y and made active. Returns the session, the indices of X and
/// Y, the layer X's match is on and the other type layer.
fn found_in_x_then_copy_opened() -> (Session, usize, usize, LayerId, LayerId) {
    let mut s = session(8);
    let mut type_layer = |y: i32| LayerId(s.execute("type.create", json!({"text": "cat", "x": 2, "y": y})).unwrap()["layer"].as_u64().unwrap());
    let (t1, t2) = (type_layer(12), type_layer(30));
    let x = s.active_index().unwrap();
    let f = s.execute("edit.findAndReplaceText", json!({"find": "cat", "action": "find"})).unwrap();
    let hit = LayerId(f["found"]["layer"].as_u64().unwrap());
    let other = if hit == t1 { t2 } else { t1 };
    let copy = (*s.active().unwrap().doc).clone();
    let y = s.add_document(copy, None);
    assert_ne!(s.documents()[x].doc.id, s.documents()[y].doc.id);
    (s, x, y, hit, other)
}

fn text_in(s: &Session, doc: usize, id: LayerId) -> &str {
    match &s.documents()[doc].doc.layer(id).unwrap().content {
        LayerContent::Text(t) => &t.text,
        _ => "",
    }
}

#[test]
fn change_in_another_document_does_not_reuse_the_remembered_match() {
    let (mut s, x, y, hit, other) = found_in_x_then_copy_opened();
    let steps = s.active().unwrap().history.past_len();
    let c = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "change"})).unwrap();
    assert!(c["changed"].is_null(), "{c}");
    assert_eq!((text_in(&s, y, hit), text_in(&s, y, other)), ("cat", "cat"));
    assert_eq!((text_in(&s, x, hit), text_in(&s, x, other)), ("cat", "cat"));
    assert_eq!(s.active().unwrap().history.past_len(), steps);
}

#[test]
fn change_find_in_another_document_starts_a_fresh_search_there() {
    let (mut s, x, y, hit, other) = found_in_x_then_copy_opened();
    let cf = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "changeFind"})).unwrap();
    assert!(cf["changed"].is_null(), "{cf}");
    assert_eq!(cf["found"]["layer"].as_u64(), Some(hit.0), "a new round starts at Y's top type layer: {cf}");
    assert_eq!((text_in(&s, y, hit), text_in(&s, y, other)), ("cat", "cat"));
    // The match now remembered is Y's own: Change replaces it there.
    let c = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "change"})).unwrap();
    assert_eq!(c["changed"]["layer"].as_u64(), Some(hit.0), "{c}");
    assert_eq!((text_in(&s, y, hit), text_in(&s, y, other)), ("dog", "cat"));
    assert_eq!((text_in(&s, x, hit), text_in(&s, x, other)), ("cat", "cat"));
}

#[test]
fn change_back_in_the_document_the_match_was_found_in_still_replaces_it() {
    let (mut s, x, y, hit, other) = found_in_x_then_copy_opened();
    assert!(s.set_active(x));
    let c = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "change"})).unwrap();
    assert_eq!(c["changed"]["layer"].as_u64(), Some(hit.0), "{c}");
    assert_eq!((text_in(&s, x, hit), text_in(&s, x, other)), ("dog", "cat"));
    assert_eq!((text_in(&s, y, hit), text_in(&s, y, other)), ("cat", "cat"));
}

#[test]
fn find_and_replace_change_needs_a_match_remembered_for_the_same_search() {
    let mut s = session(8);
    let id = LayerId(s.execute("type.create", json!({"text": "cat Cat", "x": 2, "y": 12})).unwrap()["layer"].as_u64().unwrap());
    let text = |s: &Session| match &s.active().unwrap().doc.layer(id).unwrap().content {
        LayerContent::Text(t) => t.text.clone(),
        _ => String::new(),
    };
    // Change with nothing found yet replaces nothing and does not move on to a match.
    let r = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "change"})).unwrap();
    assert!(r["changed"].is_null() && r["found"].is_null(), "{r}");
    assert!(s.edit_state.find_cursor.is_none());
    // A match found by one search is not another search's match.
    let f = s.execute("edit.findAndReplaceText", json!({"find": "cat", "action": "find"})).unwrap();
    assert_eq!(f["found"]["text"], "cat");
    let steps = s.active().unwrap().history.entries().len();
    let r = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "change", "caseSensitive": true})).unwrap();
    assert!(r["changed"].is_null(), "{r}");
    assert_eq!(text(&s), "cat Cat");
    assert_eq!(s.active().unwrap().history.entries().len(), steps);
    // Found by the same search, Change replaces it; a second Change in a row does nothing.
    s.execute("edit.findAndReplaceText", json!({"find": "cat", "action": "find"})).unwrap();
    let r = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "change"})).unwrap();
    assert!(r["changed"].is_object(), "{r}");
    let r = s.execute("edit.findAndReplaceText", json!({"find": "cat", "replace": "dog", "action": "change"})).unwrap();
    assert!(r["changed"].is_null() && r["found"].is_null(), "{r}");
    assert_eq!(text(&s), "dog Cat");
}

#[test]
fn fade_allocation_failure_keeps_document_and_history() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        s.execute("edit.fill", json!({"color": "#000000"})).unwrap();
        let before = s.active().unwrap().doc.clone();
        let entries = s.active().unwrap().history.entries();
        crate::allocation::fail_next_for_test();
        let result = s.execute("edit.fade", json!({"opacity": 25}));
        let _ = crate::allocation::capacity::<u8>(0, "reset failpoint");
        assert!(result.unwrap_err().to_string().contains("not enough memory"));
        assert_eq!(*s.active().unwrap().doc, *before);
        assert_eq!(s.active().unwrap().history.entries(), entries);
        assert!(s.is_enabled("edit.fade"));
        s.execute("edit.fade", json!({"opacity": 25})).unwrap();
        assert!(s.undo());
        assert_eq!(*s.active().unwrap().doc, *before);
    }
}

#[test]
fn empty_layer_content_aware_fill_samples_visible_pixels() {
    let mut s = blob_session(8);
    s.execute("layer.new.layer", json!({})).unwrap();
    let id = s.active().unwrap().active_layer;
    assert_eq!(px(&s, 30, 20)[3], 0.0);
    s.execute("edit.contentAwareFill", json!({"colorAdaptation": "none"})).unwrap();
    assert_eq!(s.active().unwrap().active_layer, id);
    assert!(px(&s, 30, 20)[3] > 0.5);
    assert_eq!(px(&s, 20, 20)[3], 0.0, "pixels outside the selection stay empty");
    s.undo();
    let steps = s.active().unwrap().history.past_len();
    let missed = s.execute("edit.contentAwareFill", json!({"sampleAllLayers": false, "colorAdaptation": "none"})).unwrap_err().to_string();
    assert!(missed.contains("nothing to sample from"), "{missed}");
    assert_eq!(s.active().unwrap().history.past_len(), steps);
    assert_eq!(px(&s, 30, 20)[3], 0.0, "sampling an empty layer leaves it untouched");
}

/// A transparent layer with an opaque blue left side, a selected hole at its edge and an opaque
/// blue island to the right of the hole.
fn transparency_fill_session(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 96, "height": 64, "depth": depth, "background": "transparent"})).unwrap();
    s.edit("paint", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        surf.fill_rect(Rect::new(0, 0, 46, 64), &[0.16, 0.51, 0.78, 1.0]);
        surf.fill_rect(Rect::new(33, 24, 46, 40), &[0.0; 4]);
        surf.fill_rect(Rect::new(65, 22, 73, 30), &[0.16, 0.51, 0.78, 1.0]);
        Ok(())
    })
    .unwrap();
    s.execute("select.rect", json!({"x": 33, "y": 24, "width": 13, "height": 16})).unwrap();
    s
}

#[test]
fn content_aware_fill_ignores_transparent_samples() {
    for depth in [8, 16, 32] {
        for p in [
            json!({"sampling": "custom", "area": [20, 12, 60, 40], "mirror": true, "scale": true, "rotationAdaptation": "low"}),
            json!({"sampling": "rectangular"}),
            json!({"sampling": "auto"}),
            // A small opaque patch competes with a wide expanse of transparent patches.
            json!({"sampling": "custom", "area": [30, 21, 50, 22], "colorAdaptation": "veryHigh"}),
            // A three-pixel rim is the only opaque donor; it cannot supply a full patch.
            json!({"sampling": "custom", "area": [30, 21, 30, 22]}),
            json!({"sampling": "custom", "area": [30, 21, 30, 22], "mirror": true}),
        ] {
            let mut s = transparency_fill_session(depth);
            assert_eq!(s.execute("edit.contentAwareFill", p.clone()).unwrap()["filled"], 208);
            let surf = active(&s).surface().unwrap();
            for y in 24..40 {
                for x in 33..46 {
                    let v = surf.rgba(x, y);
                    assert_eq!(v[3], 1.0, "depth {depth}, {p}: ({x},{y}) {v:?}");
                    assert!(v[2] > 0.5 && v[2] > v[0], "depth {depth}, {p}: ({x},{y}) {v:?}");
                }
            }
            assert_eq!(surf.rgba(46, 30)[3], 0.0, "outside the selection");
            assert_eq!(surf.rgba(32, 30)[3], 1.0, "original opaque pixels");
            s.undo();
            assert_eq!(px(&s, 45, 30)[3], 0.0);
        }
    }
}

#[test]
fn content_aware_fill_rejects_a_transparent_sampling_area() {
    let mut s = transparency_fill_session(8);
    let st = s.active().unwrap();
    let before = (st.doc.clone(), st.history.past_len());
    let err = s.execute("edit.contentAwareFill", json!({"sampling": "custom", "area": [78, 25, 10, 10]})).unwrap_err().to_string();
    assert!(err.contains("nothing to sample from"), "{err}");
    let st = s.active().unwrap();
    assert!(std::sync::Arc::ptr_eq(&st.doc, &before.0));
    assert_eq!(st.history.past_len(), before.1);
}

/// A single selected sample, even when translucent, is sufficient for the fallback.
#[test]
fn content_aware_fill_keeps_translucent_samples() {
    let mut s = transparency_fill_session(32);
    s.edit("paint donor", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        surf.fill_rect(Rect::new(50, 30, 51, 31), &[0.2, 0.4, 0.6, 0.01]);
        Ok(())
    })
    .unwrap();
    s.execute("edit.contentAwareFill", json!({"sampling": "custom", "area": [50, 30, 2, 1]})).unwrap();
    assert_eq!(px(&s, 39, 30), [0.2, 0.4, 0.6, 0.01]);
    assert_eq!(px(&s, 51, 30)[3], 0.0);
}

/// The last channel of an RGB layer without alpha is blue, and zero blue is still a donor.
#[test]
fn content_aware_fill_respects_formats_without_alpha() {
    let mut s = transparency_fill_session(8);
    s.edit("paint opaque RGB", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        *surf = surf.convert(PixelFormat { alpha: false, ..surf.format() });
        surf.fill_rect(Rect::new(0, 0, 96, 64), &[1.0, 0.0, 0.0]);
        Ok(())
    })
    .unwrap();
    s.execute("edit.contentAwareFill", json!({"sampling": "custom", "area": [0, 0, 20, 20]})).unwrap();
    assert_eq!(active(&s).surface().unwrap().rgba(39, 30), [1.0, 0.0, 0.0, 1.0]);
}
