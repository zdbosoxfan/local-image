use super::*;

fn session(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 100, "height": 80, "depth": depth})).unwrap();
    s
}

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

/// New pixel layer with an opaque red rectangle.
fn rect_layer(s: &mut Session, r: Rect) -> LayerId {
    let id = LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
    s.edit("paint", |doc, _| {
        doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(r, &[1.0, 0.0, 0.0, 1.0]);
        Ok(())
    })
    .unwrap();
    id
}

fn bounds(s: &Session, id: LayerId) -> Rect {
    layer_bounds(doc(s).layer(id).unwrap()).unwrap()
}

fn sel(s: &Session) -> Vec<LayerId> {
    selected(s)
}

fn damage(s: &Session) -> Option<Rect> {
    s.active().unwrap().last_damage
}

#[test]
fn group_preview_preserves_shape_cache_translation_identity() {
    use photocraft_doc::vector::{Path, ShapeLayer, ShapeStroke, Subpath};
    let mut d = Document::new("move", photocraft_geom::Size::new(300, 240), photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8);
    let mut sh = ShapeLayer {
        path: Path::new(vec![Subpath::polygon(&[(20.25, 30.5), (80.25, 30.5), (80.25, 70.5), (20.25, 70.5)])]),
        fill: Some(photocraft_doc::Fill::Solid(photocraft_color::Color::WHITE)),
        stroke: Some(ShapeStroke::default()),
        ..ShapeLayer::default()
    };
    sh.cache = Some(photocraft_vector::render_shape(&sh, d.pixel_format(), d.bounds()));
    let identity = sh.cache.as_ref().unwrap().translation_identity().0;
    let layer = Layer::new("shape", LayerContent::Shape(sh));
    let shape_id = layer.id;
    let group = Layer::group("group", vec![layer]);
    let group_id = group.id;
    d.layers.push(group);
    for (dx, dy) in [(37, 23), (-13, -7), (256, 256)] {
        let preview = moved(&d, &[group_id], dx, dy).unwrap();
        let LayerContent::Shape(sh) = &preview.layer(shape_id).unwrap().content else { panic!("shape") };
        assert_eq!(sh.cache.as_ref().unwrap().translation_identity(), (identity, i64::from(dx), i64::from(dy)));
    }
}

#[test]
fn moves_and_layer_props_report_only_their_area() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(10, 10, 20, 20));
    s.execute("layer.select", json!({"layer": a.0})).unwrap();
    s.execute("layer.translate", json!({"dx": 5, "dy": -3})).unwrap();
    assert_eq!(damage(&s), Some(Rect::new(10, 7, 25, 20)), "where the layer was and is");
    s.execute("layer.setProps", json!({"layer": a.0, "visible": false})).unwrap();
    assert_eq!(damage(&s), Some(Rect::new(15, 7, 25, 17)));
    s.execute("layer.setProps", json!({"layer": a.0, "opacity": 0.5, "blend": "Multiply"})).unwrap();
    assert_eq!(damage(&s), Some(Rect::new(15, 7, 25, 17)));
    // Clipping changes reach the layers around: everything.
    s.execute("layer.setProps", json!({"layer": a.0, "clipped": true})).unwrap();
    assert_eq!(damage(&s), None);
    // An adjustment layer changes everything beneath it.
    let adj = s.execute("layer.newAdjustmentLayer.invert", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setProps", json!({"layer": adj, "visible": false})).unwrap();
    assert_eq!(damage(&s), None);
    // The Background (opaque everywhere): everything.
    let bg = doc(&s).layers[0].id;
    s.execute("layer.setProps", json!({"layer": bg.0, "opacity": 0.5})).unwrap();
    let all = doc(&s).bounds();
    assert!(damage(&s).is_none_or(|r| r.contains_rect(&all)), "{:?}", damage(&s));
    // Bad params still fail cleanly.
    assert!(s.execute("layer.setProps", json!({"layer": 999_999, "visible": true})).is_err());
    assert!(s.execute("layer.translate", json!({"layer": 999_999, "dx": 1})).is_err());
}

/// Edits layer `id` as one step and returns the damage it reports.
fn edit_layer(s: &mut Session, id: LayerId, f: fn(&mut Layer)) -> Option<Rect> {
    s.edit("edit", |doc, _| {
        f(doc.layer_mut(id).unwrap());
        Ok(())
    })
    .unwrap();
    damage(s)
}

#[test]
fn edits_report_the_tiles_they_changed() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 600, "height": 300})).unwrap();
    let a = rect_layer(&mut s, Rect::new(0, 0, 600, 300));
    s.execute("select.rect", json!({"x": 300, "y": 20, "width": 30, "height": 30})).unwrap();
    assert_eq!(damage(&s), Some(Rect::EMPTY), "a selection changes no pixel");
    s.execute("edit.fill", json!({"contents": "color", "color": "#00ff00"})).unwrap();
    assert_eq!(damage(&s), Some(Rect::new(256, 0, 512, 256)), "the tile holding the selection");
    s.execute("select.deselect", json!({})).unwrap();
    assert_eq!(damage(&s), Some(Rect::EMPTY));
    assert_eq!(edit_layer(&mut s, a, |l| l.mask = Some(photocraft_doc::LayerMask::reveal_all())), None);
    let painted = edit_layer(&mut s, a, |l| l.mask.as_mut().unwrap().surface.fill_rect(Rect::new(520, 260, 530, 270), &[0.0]));
    assert_eq!(painted, Some(Rect::new(512, 256, 600, 300)), "the mask's tile, inside the canvas");
}

#[test]
fn edits_that_can_reach_past_their_tiles_report_no_bounds() {
    use photocraft_doc::{Effect, LayerMask, Surface};
    fn paint(l: &mut Layer) {
        l.surface_mut().unwrap().fill_rect(Rect::new(12, 12, 14, 14), &[0.0, 0.0, 1.0, 1.0]);
    }
    fn paint_mask(l: &mut Layer) {
        l.mask.as_mut().unwrap().surface.fill_rect(Rect::new(12, 12, 14, 14), &[0.5]);
    }
    type Edit = fn(&mut Layer);
    let cases: [(&str, Edit, Edit); 4] = [
        ("effects", |l| l.effects.items.push(Effect::default_drop_shadow()), paint),
        ("a feathered mask", |l| l.mask = Some(LayerMask { feather: 5.0, ..LayerMask::reveal_all() }), paint_mask),
        (
            "a fill laid out from its mask",
            |l| {
                l.content = LayerContent::Fill(photocraft_doc::Fill::Solid(photocraft_color::Color::WHITE));
                l.mask = Some(LayerMask::reveal_all());
            },
            paint_mask,
        ),
        (
            "another mask default",
            |l| l.mask = Some(LayerMask::reveal_all()),
            |l| {
                l.mask.as_mut().unwrap().surface = Surface::with_default(PixelFormat::GRAY8, &[0.0]);
                paint_mask(l);
            },
        ),
    ];
    for (name, setup, edit) in cases {
        let mut s = session(8);
        let a = rect_layer(&mut s, Rect::new(10, 10, 20, 20));
        edit_layer(&mut s, a, setup);
        assert_eq!(edit_layer(&mut s, a, edit), None, "{name}");
    }
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(10, 10, 20, 20));
    let g = LayerId(s.execute("layer.new.groupFromLayers", json!({})).unwrap()["layer"].as_u64().unwrap());
    edit_layer(&mut s, g, |l| l.effects.items.push(Effect::default_drop_shadow()));
    assert_eq!(edit_layer(&mut s, a, paint), None, "effects of the group around it");
}

#[test]
fn the_move_preview_matches_the_move() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(10, 10, 20, 20));
    let before = s.active().unwrap().doc.clone();
    let ids = move_targets(&before, &[a]);
    let shown = moved(&before, &ids, 7, 4).unwrap();
    s.execute("layer.translate", json!({"layer": a.0, "dx": 7, "dy": 4})).unwrap();
    assert_eq!(layer_bounds(shown.layer(a).unwrap()), Some(bounds(&s, a)));
    // Locked layers don't move in the preview either.
    let mut locked = (*before).clone();
    locked.layer_mut(a).unwrap().locks.position = true;
    assert!(moved(&locked, &ids, 1, 1).is_err());
    assert!(moved(&before, &[LayerId(999_999)], 1, 1).is_err());
}

fn select_all(s: &mut Session, ids: &[LayerId]) {
    s.execute("layer.select", json!({"layer": ids[0].0})).unwrap();
    for id in &ids[1..] {
        s.execute("layer.select", json!({"layer": id.0, "mode": "toggle"})).unwrap();
    }
}

#[test]
fn toggle_and_range_selection() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let b = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let c = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let d = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    assert_eq!(sel(&s), vec![d]);
    s.execute("layer.select", json!({"layer": b.0, "mode": "toggle"})).unwrap();
    assert_eq!(sel(&s), vec![b, d]);
    assert_eq!(s.active().unwrap().active_layer, Some(b));
    // Toggling the active layer off hands "active" to a remaining member.
    s.execute("layer.select", json!({"layer": b.0, "mode": "toggle"})).unwrap();
    assert_eq!(sel(&s), vec![d]);
    assert_eq!(s.active().unwrap().active_layer, Some(d));
    // The last selected layer can't be toggled off.
    s.execute("layer.select", json!({"layer": d.0, "mode": "toggle"})).unwrap();
    assert_eq!(sel(&s), vec![d]);
    // Range from the anchor (a) to c.
    s.execute("layer.select", json!({"layer": a.0})).unwrap();
    s.execute("layer.select", json!({"layer": c.0, "mode": "range"})).unwrap();
    assert_eq!(sel(&s), vec![a, b, c]);
    // A second ⇧-click re-ranges from the same anchor.
    s.execute("layer.select", json!({"layer": b.0, "mode": "range"})).unwrap();
    assert_eq!(sel(&s), vec![a, b]);
    assert!(s.execute("layer.select", json!({"layer": b.0, "mode": "bogus"})).is_err());
    // Selection changes are not edits.
    let history = s.active().unwrap().history.entries().len();
    s.execute("select.allLayers", json!({})).unwrap();
    assert_eq!(sel(&s), vec![a, b, c, d], "Select All Layers skips the locked Background");
    s.execute("select.deselectLayers", json!({})).unwrap();
    assert!(sel(&s).is_empty());
    assert_eq!(s.active().unwrap().history.entries().len(), history);
    assert!(!s.is_enabled("layer.align.topEdges"));
}

#[test]
fn find_layers_by_name() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let b = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    s.execute("layer.renameLayer", json!({"layer": a.0, "name": "Sky photo"})).unwrap();
    s.execute("layer.renameLayer", json!({"layer": b.0, "name": "Photo of sea"})).unwrap();
    assert_eq!(doc(&s).layer(a).unwrap().name, "Sky photo");
    let r = s.execute("select.findLayers", json!({"name": "PHOTO"})).unwrap();
    assert_eq!(r["selected"], json!([a.0, b.0]));
    assert!(s.execute("select.findLayers", json!({"name": "nothing"})).is_err());
    assert!(s.execute("layer.renameLayer", json!({})).is_err());
}

#[test]
fn align_each_edge() {
    for depth in [8, 16, 32] {
        let cases: [(&str, [Rect; 2]); 6] = [
            ("topEdges", [Rect::new(10, 5, 20, 15), Rect::new(40, 5, 50, 25)]),
            ("bottomEdges", [Rect::new(10, 20, 20, 30), Rect::new(40, 10, 50, 30)]),
            // Union 5..30: centre 17.5; half-pixel offsets round towards the top.
            ("verticalCenters", [Rect::new(10, 12, 20, 22), Rect::new(40, 7, 50, 27)]),
            ("leftEdges", [Rect::new(10, 5, 20, 15), Rect::new(10, 10, 50, 30)]),
            ("rightEdges", [Rect::new(40, 5, 50, 15), Rect::new(10, 10, 50, 30)]),
            ("horizontalCenters", [Rect::new(25, 5, 35, 15), Rect::new(10, 10, 50, 30)]),
        ];
        for (kind, want) in cases {
            let mut s = session(depth);
            let a = rect_layer(&mut s, Rect::new(10, 5, 20, 15));
            let b = rect_layer(&mut s, Rect::new(40, 10, 50, 30));
            // For the horizontal cases make b wide so it defines the target bounds.
            if !matches!(kind, "topEdges" | "bottomEdges" | "verticalCenters") {
                s.edit("wide", |doc, _| {
                    doc.layer_mut(b).unwrap().surface_mut().unwrap().fill_rect(Rect::new(10, 10, 50, 30), &[0.0, 1.0, 0.0, 1.0]);
                    Ok(())
                })
                .unwrap();
            }
            select_all(&mut s, &[a, b]);
            s.execute(&format!("layer.align.{kind}"), json!({})).unwrap();
            assert_eq!([bounds(&s, a), bounds(&s, b)], want, "{kind} at {depth}-bit");
            // Pixels moved, not just bounds.
            let r = want[0];
            assert_eq!(doc(&s).layer(a).unwrap().surface().unwrap().pixel(r.x0, r.y0)[..4], [1.0, 0.0, 0.0, 1.0]);
            // One undo restores the original positions.
            s.undo();
            assert_eq!(bounds(&s, a), Rect::new(10, 5, 20, 15));
        }
    }
}

#[test]
fn align_single_layer_to_selection() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let a = rect_layer(&mut s, Rect::new(10, 10, 20, 20));
        assert!(s.is_enabled("layer.align.leftEdges"), "one layer aligns to the canvas");
        s.execute("select.rect", json!({"x": 50, "y": 40, "width": 30, "height": 30})).unwrap();
        assert!(s.is_enabled("layer.align.leftEdges"));
        s.execute("layer.align.rightEdges", json!({})).unwrap();
        assert_eq!(bounds(&s, a), Rect::new(70, 10, 80, 20));
        s.execute("layer.align.verticalCenters", json!({})).unwrap();
        assert_eq!(bounds(&s, a), Rect::new(70, 50, 80, 60));
        s.execute("layer.align.topEdges", json!({"to": "canvas"})).unwrap();
        assert_eq!(bounds(&s, a), Rect::new(70, 0, 80, 10));
    }
}

#[test]
fn align_single_layer_to_canvas() {
    // Photoshop: a single selected layer with no active selection aligns to the canvas.
    let mut s = session(8); // 100 x 80
    let a = rect_layer(&mut s, Rect::new(10, 10, 20, 20)); // 10 x 10
    assert!(s.is_enabled("layer.align.horizontalCenters"));
    s.execute("layer.align.horizontalCenters", json!({})).unwrap();
    assert_eq!(bounds(&s, a), Rect::new(45, 10, 55, 20), "centred on the 100px-wide canvas");
    s.execute("layer.align.verticalCenters", json!({})).unwrap();
    assert_eq!(bounds(&s, a), Rect::new(45, 35, 55, 45), "centred on the 80px-tall canvas");
    s.execute("layer.align.leftEdges", json!({})).unwrap();
    assert_eq!(bounds(&s, a), Rect::new(0, 35, 10, 45), "left edge to the canvas");
}

#[test]
fn distribute_uneven_layers() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let a = rect_layer(&mut s, Rect::new(0, 0, 10, 10));
        let b = rect_layer(&mut s, Rect::new(12, 0, 32, 10)); // 20 wide
        let c = rect_layer(&mut s, Rect::new(70, 0, 100, 10)); // 30 wide
        select_all(&mut s, &[a, b, c]);
        // Undo targets the layers its state had when it was created (#495): reselect.
        assert!(s.is_enabled("layer.distribute.leftEdges"));
        s.execute("layer.distribute.leftEdges", json!({})).unwrap();
        assert_eq!(bounds(&s, b), Rect::new(35, 0, 55, 10), "left edges 0, 35, 70");
        s.undo();
        select_all(&mut s, &[a, b, c]);
        s.execute("layer.distribute.horizontalCenters", json!({})).unwrap();
        // centres 5 and 85 → middle centre 45
        assert_eq!(bounds(&s, b), Rect::new(35, 0, 55, 10));
        s.undo();
        select_all(&mut s, &[a, b, c]);
        s.execute("layer.distribute.rightEdges", json!({})).unwrap();
        // right edges 10 and 100 → 55
        assert_eq!(bounds(&s, b), Rect::new(35, 0, 55, 10));
        s.undo();
        select_all(&mut s, &[a, b, c]);
        s.execute("layer.distribute.horizontally", json!({})).unwrap();
        // span 100, widths 60 → gaps of 20: b at 30..50
        assert_eq!(bounds(&s, b), Rect::new(30, 0, 50, 10));
        assert_eq!(bounds(&s, a), Rect::new(0, 0, 10, 10));
        assert_eq!(bounds(&s, c), Rect::new(70, 0, 100, 10));
        s.undo();
        assert_eq!(bounds(&s, b), Rect::new(12, 0, 32, 10));
    }
    // Vertical: tall layers with uneven heights.
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 10, 10));
    let b = rect_layer(&mut s, Rect::new(0, 50, 10, 54));
    let c = rect_layer(&mut s, Rect::new(0, 60, 10, 80));
    select_all(&mut s, &[a, b, c]);
    s.execute("layer.distribute.vertically", json!({})).unwrap();
    // span 80, heights 34 → gaps 23: b at 33..37
    assert_eq!(bounds(&s, b), Rect::new(0, 33, 10, 37));
    s.undo();
    select_all(&mut s, &[a, b, c]);
    s.execute("layer.distribute.topEdges", json!({})).unwrap();
    assert_eq!(bounds(&s, b), Rect::new(0, 30, 10, 34));
    s.undo();
    select_all(&mut s, &[a, b, c]);
    s.execute("layer.distribute.bottomEdges", json!({})).unwrap();
    assert_eq!(bounds(&s, b), Rect::new(0, 41, 10, 45));
    s.undo();
    select_all(&mut s, &[a, b, c]);
    s.execute("layer.distribute.verticalCenters", json!({})).unwrap();
    // centres 5 and 70 → 37.5, b is 4 tall → top 35.5 → rounds to 36 (35 for ties down)
    let y0 = bounds(&s, b).y0;
    assert!((35..=36).contains(&y0), "{y0}");
    // Two layers can't be distributed.
    select_all(&mut s, &[a, b]);
    assert!(!s.is_enabled("layer.distribute.leftEdges"));
}

#[test]
fn merge_selected_into_top_most() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let a = rect_layer(&mut s, Rect::new(0, 0, 10, 10));
        let b = rect_layer(&mut s, Rect::new(20, 0, 30, 10));
        let c = rect_layer(&mut s, Rect::new(40, 0, 50, 10));
        s.execute("layer.renameLayer", json!({"layer": c.0, "name": "Top"})).unwrap();
        select_all(&mut s, &[a, c]);
        let before = doc(&s).layer_count();
        let original = s.active().unwrap().doc.clone();
        let m = LayerId(s.execute("layer.mergeLayers", json!({})).unwrap()["layer"].as_u64().unwrap());
        let d = doc(&s);
        assert_eq!(d.layer_count(), before - 1);
        let ml = d.layer(m).unwrap();
        assert_eq!(ml.name, "Top");
        assert_eq!(layer_bounds(ml).unwrap(), Rect::new(0, 0, 50, 10));
        assert_eq!(ml.surface().unwrap().pixel(5, 5)[..4], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(ml.surface().unwrap().pixel(25, 5)[3], 0.0, "b was not merged");
        assert!(d.layer(b).is_some() && d.layer(a).is_none());
        assert_eq!(d.layers.last().unwrap().id, m, "merged layer sits where the top-most was");
        assert_eq!(sel(&s), vec![m]);
        let merged = s.active().unwrap().doc.clone();
        assert!(s.undo());
        assert_eq!(s.active().unwrap().doc, original, "undo restores the complete document");
        assert_eq!(sel(&s), vec![a, c], "undo restores the merge's input selection");
        assert_eq!(s.active().unwrap().active_layer, Some(c));
        assert!(s.redo());
        assert_eq!(s.active().unwrap().doc, merged);
        assert_eq!(sel(&s), vec![m]);
        assert_eq!(s.active().unwrap().active_layer, Some(m));
        assert!(s.undo());
        assert_eq!(s.active().unwrap().doc, original);
        assert_eq!(sel(&s), vec![a, c]);
        // Explicitly select one layer for the separate Merge Down case.
        s.execute("layer.select", json!({"layer": c.0})).unwrap();
        s.execute("layer.mergeLayers", json!({})).unwrap();
        assert_eq!(doc(&s).layer_count(), before - 1);
        assert!(doc(&s).layer(a).is_some(), "the unselected bottom layer remains");
        assert!(doc(&s).layer(c).is_none(), "Merge Down consumes the selected upper layer");
        assert_eq!(layer_bounds(doc(&s).layer(b).unwrap()).unwrap(), Rect::new(20, 0, 50, 10));
    }
}

/// Merge Down over a styled layer keeps its style live, as in Photoshop: the glow that only
/// surrounded the lower layer surrounds the union of both layers' content.
#[test]
fn merging_down_keeps_the_lower_layers_style_live_on_the_union() {
    let probe = |s: &Session| photocraft_compose::render(doc(s), doc(s).bounds()).get(75, 26);
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let lower = rect_layer(&mut s, Rect::new(10, 10, 30, 30));
        let upper = rect_layer(&mut s, Rect::new(60, 20, 72, 32));
        s.execute("layer.layerStyle.outerGlow", json!({"layer": lower.0, "blend": "normal", "size": 6, "color": "#000000", "add": true})).unwrap();
        let before = probe(&s);
        assert!(before.iter().all(|v| *v > 0.9), "depth {depth}: the glow never reaches the probe before the merge: {before:?}");
        s.execute("layer.mergeDown", json!({"layer": upper.0})).unwrap();
        let merged = doc(&s).layer(lower).unwrap();
        assert!(doc(&s).layer(upper).is_none());
        assert_eq!(merged.effects.items.len(), 1);
        assert!(merged.effects.enabled && merged.effects.items.iter().all(photocraft_doc::Effect::enabled), "the style stays live on the merged layer");
        let after = probe(&s);
        assert!(
            after.iter().take(3).zip(&before).all(|(a, b)| *a < *b - 0.03),
            "depth {depth}: the glow re-applies to the merged union: {before:?} -> {after:?}"
        );
    }
}

fn set_fill(s: &mut Session, id: LayerId, fill: f32) {
    s.edit("fill", |doc, _| {
        doc.layer_mut(id).unwrap().fill_opacity = fill;
        Ok(())
    })
    .unwrap();
}

/// Merging onto a Fill 0% lower layer keeps the upper layer's ink in the pixels but invisible, and
/// only the live style, re-rendered around the union, shows.
#[test]
fn merging_down_inherits_the_lower_layers_fill_opacity() {
    let at = |s: &Session, x: i32, y: i32| photocraft_compose::render(doc(s), doc(s).bounds()).get(x, y);
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let lower = rect_layer(&mut s, Rect::new(10, 10, 30, 30));
        let upper = rect_layer(&mut s, Rect::new(60, 20, 72, 32));
        s.execute("layer.layerStyle.outerGlow", json!({"layer": lower.0, "blend": "normal", "size": 6, "color": "#000000", "add": true})).unwrap();
        set_fill(&mut s, lower, 0.0);
        let (before_ink, before_glow) = (at(&s, 66, 26), at(&s, 75, 26));
        s.execute("layer.mergeDown", json!({"layer": upper.0})).unwrap();
        let merged = doc(&s).layer(lower).unwrap();
        assert_eq!(merged.fill_opacity, 0.0, "depth {depth}: the fill inherits onto the merged layer");
        assert_eq!(merged.effects.items.len(), 1, "depth {depth}: the style stays live");
        let (after_ink, after_glow) = (at(&s, 66, 26), at(&s, 75, 26));
        assert!(after_ink.iter().take(3).all(|v| *v > 0.9), "depth {depth}: the inherited zero fill hides the union ink: {before_ink:?} -> {after_ink:?}");
        assert!(
            after_glow.iter().take(3).zip(&before_glow).all(|(a, b)| *a < *b - 0.03),
            "depth {depth}: the glow re-renders around the invisible union: {before_glow:?} -> {after_glow:?}"
        );
    }
}

/// Observed in Photoshop with one opaque and one half-transparent shape per layer: the bake
/// already applies the lower layer's Fill and the merged layer inherits it, so at Fill 50% the
/// lower shapes land on a quarter and an eighth while the upper ones stay at half and a quarter.
/// At Fill 0% nothing shows, and at Fill 100% the merge changes nothing visible.
#[test]
fn merging_down_applies_the_inherited_fill_to_the_baked_ink() {
    let alphas = |s: &Session| {
        let b = photocraft_compose::render(doc(s), doc(s).bounds());
        [(30, 30), (30, 80), (130, 30), (130, 80)].map(|(x, y)| b.get(x, y)[3])
    };
    let close = |got: &[f32; 4], want: [f32; 4]| got.iter().zip(&want).all(|(g, w)| (g - w).abs() < 0.01);
    let half = |s: &mut Session, id: LayerId, r: Rect| {
        s.edit("half", |doc, _| {
            doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(r, &[0.0, 0.0, 1.0, 0.5]);
            Ok(())
        })
        .unwrap();
    };
    let (all, top_only) = (Rect::new(10, 10, 150, 100), Rect::new(110, 10, 150, 100));
    // (Fill, alpha of [lower opaque, lower half, upper opaque, upper half] after the merge,
    //  the ink baked into the merged layer)
    let cases = [(1.0f32, [1.0, 0.5, 1.0, 0.5], all), (0.5, [0.25, 0.125, 0.5, 0.25], all), (0.0, [0.0; 4], top_only)];
    for (fill, want, baked) in cases {
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 160, "height": 120, "depth": depth, "background": "transparent"})).unwrap();
            let lower = rect_layer(&mut s, Rect::new(10, 10, 50, 50));
            let upper = rect_layer(&mut s, Rect::new(110, 10, 150, 50));
            half(&mut s, lower, Rect::new(10, 60, 50, 100));
            half(&mut s, upper, Rect::new(110, 60, 150, 100));
            set_fill(&mut s, lower, fill);
            let before = alphas(&s);
            assert!(
                close(&before, [fill, fill * 0.5, 1.0, 0.5]),
                "depth {depth}, fill {fill}: the lower layer's own fill attenuates it once before the merge: {before:?}"
            );
            let layers_before = doc(&s).layer_count();
            s.execute("layer.mergeDown", json!({"layer": upper.0})).unwrap();
            let merged = doc(&s).layer(lower).unwrap();
            assert!(doc(&s).layer(upper).is_none(), "depth {depth}, fill {fill}: the upper layer merged down");
            assert_eq!(doc(&s).layer_count(), layers_before - 1, "depth {depth}, fill {fill}: the merge took one layer");
            assert_eq!(merged.fill_opacity, fill, "depth {depth}, fill {fill}: the fill inherits onto the merged layer");
            assert_eq!(layer_bounds(merged).unwrap(), baked, "depth {depth}, fill {fill}: the merge bakes the visible pixels of both layers");
            let got = alphas(&s);
            assert!(close(&got, want), "depth {depth}, fill {fill}: the inherited fill applies to the baked ink again: {got:?}, want {want:?}");
            s.undo();
            assert_eq!(doc(&s).layer_count(), layers_before, "depth {depth}, fill {fill}: undo brings both layers back");
            assert!(doc(&s).layer(upper).is_some(), "depth {depth}, fill {fill}: undo restores the upper layer");
            assert_eq!(doc(&s).layer(lower).unwrap().fill_opacity, fill, "depth {depth}, fill {fill}: undo restores the fill");
            assert!(close(&alphas(&s), before), "depth {depth}, fill {fill}: undo restores the composite");
        }
    }
}

/// With the upper layer fully inside the lower one's shape, the union is the same shape, so the
/// merge is a pixel match: the style is neither lost nor applied twice, and Global Light follows
/// the document.
#[test]
fn merging_down_inside_the_shaped_layer_is_a_pixel_match() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let lower = rect_layer(&mut s, Rect::new(10, 10, 60, 60));
        let upper = rect_layer(&mut s, Rect::new(25, 25, 45, 45));
        s.edit("light", |doc, _| {
            doc.global_light = photocraft_doc::GlobalLight { angle: 20.0, altitude: 40.0 };
            Ok(())
        })
        .unwrap();
        s.execute("layer.layerStyle.dropShadow", json!({"layer": lower.0, "blend": "normal", "useGlobalLight": true, "angle": 120, "distance": 5, "spread": 0, "size": 0, "opacity": 100, "color": "#000000"})).unwrap();
        let before = photocraft_compose::render(doc(&s), doc(&s).bounds());
        s.execute("layer.mergeDown", json!({"layer": upper.0})).unwrap();
        assert!(!doc(&s).layer(lower).unwrap().effects.items.is_empty());
        let after = photocraft_compose::render(doc(&s), doc(&s).bounds());
        let worst = before.px.iter().flatten().zip(after.px.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst <= 1.5 / 255.0, "depth {depth}: merge down changed the composite (off by {worst})");
    }
}

#[test]
fn merging_layers_keeps_the_inks_of_a_cmyk_document_with_its_own_profile() {
    use photocraft_cms::synth::{CmykParams, cmyk_profile};
    use photocraft_color::{ColorMode, SampleType};
    let params = CmykParams { description: "Uncoated fixture".into(), tvi: [0.26, 0.26, 0.26, 0.3], grid_a2b: 5, grid_b2a: 9, ..Default::default() };
    let profile = cmyk_profile(&params).unwrap().to_bytes();
    let inks: [[f32; 5]; 2] = [[0.2, 0.4, 0.1, 0.8, 1.0], [0.7, 0.2, 0.3, 0.6, 1.0]];
    for (command, params) in [("layer.mergeLayers", json!({})), ("layer.mergeVisible", json!({})), ("image.duplicate", json!({"mergedOnly": true}))] {
        let mut d = Document::new("inks", photocraft_geom::Size::new(2, 1), ColorMode::Cmyk, SampleType::U8);
        d.icc_profile = Some(profile.clone());
        for (x, ink) in (0..).zip(&inks) {
            let mut l = Layer::raster(format!("Layer {x}"), d.pixel_format());
            l.surface_mut().unwrap().fill_rect(Rect::new(x, 0, 2, 1), ink);
            d.layers.push(l);
        }
        let ids: Vec<LayerId> = d.layers.iter().map(|l| l.id).collect();
        let mut s = Session::new();
        s.add_document(d, None);
        select_all(&mut s, &ids);
        s.execute(command, params).unwrap();
        let [merged] = &doc(&s).layers[..] else { panic!("{command} leaves one layer") };
        for (x, ink) in (0..).zip(&inks) {
            let got = merged.surface().unwrap().pixel(x, 0);
            assert!(got.iter().zip(ink).all(|(g, i)| (g - i).abs() <= 1.0 / 255.0), "{command} at {x}: {got:?}, painted {ink:?}");
        }
    }
}

#[test]
fn a_locked_group_locks_its_contents() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let g = s.execute("layer.new.groupFromLayers", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setProps", json!({"layer": g, "locked": true})).unwrap();
    s.execute("layer.select", json!({"layer": a.0})).unwrap();
    for (cmd, p) in [
        ("layer.translate", json!({"dx": 1})),
        ("paint.stroke", json!({"points": [[2, 2], [4, 4]]})),
        ("edit.fill", json!({"color": "#00ff00"})),
        ("edit.transform.flipHorizontal", json!({})),
    ] {
        assert!(s.execute(cmd, p).is_err(), "{cmd} edited a layer in a locked group");
    }
    // Unlocking the group releases its contents.
    s.execute("layer.setProps", json!({"layer": g, "locked": false})).unwrap();
    s.execute("layer.translate", json!({"dx": 1})).unwrap();
    assert_eq!(bounds(&s, a), Rect::new(1, 0, 6, 5));
}

#[test]
fn a_locked_group_keeps_a_grouped_background_locked() {
    let mut s = session(8);
    let bg = doc(&s).layers[0].id;
    s.execute("layer.select", json!({"layer": bg.0})).unwrap();
    let g = s.execute("layer.new.groupFromLayers", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setProps", json!({"layer": g, "locked": true})).unwrap();
    s.execute("layer.select", json!({"layer": bg.0})).unwrap();
    for (cmd, p) in [
        ("edit.transform.flipHorizontal", json!({})),
        ("edit.transform.warp", json!({"style": "flag", "bend": 50})),
        ("edit.puppetWarp", json!({"pins": [{"src": [30, 25], "dst": [36, 29]}]})),
    ] {
        let e = s.execute(cmd, p).unwrap_err().to_string();
        assert!(e.contains("locked"), "{cmd}: {e}");
        assert_eq!(doc(&s).layer(bg).unwrap().name, "Background", "{cmd}");
    }
}

#[test]
fn group_from_layers_preserves_order() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let b = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let c = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let d = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[c, a]);
    let g = LayerId(s.execute("layer.new.groupFromLayers", json!({"name": "Pair"})).unwrap()["layer"].as_u64().unwrap());
    let docu = doc(&s);
    let gl = docu.layer(g).unwrap();
    assert_eq!(gl.name, "Pair");
    assert_eq!(gl.children().unwrap().iter().map(|l| l.id).collect::<Vec<_>>(), vec![a, c]);
    // Root (bottom-to-top): Background, b, Pair (where c was), d.
    assert_eq!(docu.layers.iter().map(|l| l.id).skip(1).collect::<Vec<_>>(), vec![b, g, d]);
    assert_eq!(sel(&s), vec![g]);
    s.undo();
    assert_eq!(doc(&s).layers.len(), 5);
    // ⌘G with several selected groups them too.
    select_all(&mut s, &[b, d]);
    s.execute("layer.groupLayers", json!({})).unwrap();
    assert_eq!(doc(&s).layers.len(), 4);
}

#[test]
fn grouping_an_unknown_layer_names_that_layer() {
    let mut s = session(8);
    let err = s.execute("layer.groupLayers", json!({"layer": 999_999})).unwrap_err();
    assert!(matches!(err, EngineError::NoLayer(LayerId(999_999))), "{err}");
}

#[test]
fn grouping_is_capped_at_the_document_nesting_limit() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[a]);
    for _ in 0..photocraft_doc::MAX_GROUP_DEPTH {
        s.execute("layer.groupLayers", json!({})).unwrap();
    }
    assert_eq!(doc(&s).max_group_depth(), photocraft_doc::MAX_GROUP_DEPTH);
    // One more wrapping group would pass the cap: rejected, document untouched.
    let err = s.execute("layer.groupLayers", json!({})).unwrap_err();
    assert!(err.to_string().contains("deeper than 100"), "{err}");
    assert_eq!(doc(&s).max_group_depth(), photocraft_doc::MAX_GROUP_DEPTH);
    // The rejected call recorded no history step: undo still lands one grouping earlier.
    s.undo();
    assert_eq!(doc(&s).max_group_depth(), photocraft_doc::MAX_GROUP_DEPTH - 1);
}

#[test]
fn select_linked_layers_excludes_an_unlinked_active_layer() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let a = rect_layer(&mut s, Rect::new(0, 0, 10, 10));
        let b = rect_layer(&mut s, Rect::new(20, 20, 30, 30));
        let other = rect_layer(&mut s, Rect::new(50, 50, 60, 60));
        select_all(&mut s, &[a, b]);
        s.execute("layer.linkLayers", json!({})).unwrap();
        s.execute("layer.select", json!({"layer": a.0})).unwrap();
        s.execute("layer.select", json!({"layer": other.0, "mode": "toggle"})).unwrap();
        assert_eq!(sel(&s), vec![a, other]);
        assert_eq!(s.active().unwrap().active_layer, Some(other));
        let past = s.active().unwrap().history.past_len();
        let dirty = s.active().unwrap().is_dirty();

        let result = s.execute("layer.selectLinkedLayers", json!({})).unwrap();
        assert_eq!(sel(&s), vec![a, b]);
        assert_eq!(result["selected"], sel(&s).len());
        assert_eq!(s.active().unwrap().active_layer, Some(b));
        assert_eq!(s.active().unwrap().layer_anchor, Some(b));
        assert_eq!(s.active().unwrap().history.past_len(), past);
        assert_eq!(s.active().unwrap().is_dirty(), dirty);

        // A following multi-layer delete must leave the unrelated layer intact.
        s.execute("layer.delete", json!({})).unwrap();
        assert!(doc(&s).layer(a).is_none() && doc(&s).layer(b).is_none());
        assert!(doc(&s).layer(other).is_some());
        s.undo();
        assert!(doc(&s).layer(a).is_some() && doc(&s).layer(b).is_some());
        assert!(doc(&s).layer(other).is_some());
    }
}

#[test]
fn select_linked_layers_preserves_a_linked_active_layer() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let a = rect_layer(&mut s, Rect::new(0, 0, 10, 10));
        let b = rect_layer(&mut s, Rect::new(20, 20, 30, 30));
        select_all(&mut s, &[a, b]);
        s.execute("layer.linkLayers", json!({})).unwrap();
        for active in [a, b] {
            s.execute("layer.select", json!({"layer": active.0})).unwrap();
            let st = s.active_mut().unwrap();
            st.saved_revision = st.revision;
            let past = st.history.past_len();
            for _ in 0..2 {
                let result = s.execute("layer.selectLinkedLayers", json!({})).unwrap();
                assert_eq!(sel(&s), vec![a, b]);
                assert_eq!(result["selected"], sel(&s).len());
                assert_eq!(s.active().unwrap().active_layer, Some(active));
                assert_eq!(s.active().unwrap().layer_anchor, Some(active));
                assert_eq!(s.active().unwrap().history.past_len(), past);
                assert!(!s.active().unwrap().is_dirty());
            }
        }
    }
}

#[test]
fn select_linked_layers_requires_a_linked_selection() {
    let mut s = Session::new();
    assert!(!s.is_enabled("layer.selectLinkedLayers"));
    assert!(s.execute("layer.selectLinkedLayers", json!({})).is_err());
    let mut s = session(8);
    let before = sel(&s);
    assert!(!s.is_enabled("layer.selectLinkedLayers"));
    assert!(s.execute("layer.selectLinkedLayers", json!({})).is_err());
    assert_eq!(sel(&s), before);
}

#[test]
// The Alt-drag preview also handles stored u64::MAX link groups.
fn move_copy_linked_layers_is_atomic_and_has_one_journal_and_undo_step() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(10, 10, 20, 20));
    let b = rect_layer(&mut s, Rect::new(30, 10, 40, 20));
    select_all(&mut s, &[a, b]);
    s.execute("layer.linkLayers", json!({})).unwrap();
    s.execute("layer.select", json!({"layer": a.0})).unwrap();
    let mut before = doc(&s).clone();
    for id in [a, b] {
        before.layer_mut(id).unwrap().link_group = Some(u64::MAX);
    }
    let past = s.active().unwrap().history.past_len();
    let journal = s.journal.len();
    let (preview, copies, _) = duplicated_for_move(&before, &[a], Some(a)).unwrap();
    assert_eq!(copies.len(), 2);
    assert_eq!(s.active().unwrap().history.past_len(), past);
    assert_eq!(s.journal.len(), journal);
    assert_ne!(preview.layer(copies[0]).unwrap().link_group, before.layer(a).unwrap().link_group);
    s.execute("layer.translate", json!({"dx": 1, "dy": 3, "copy": true})).unwrap();
    let committed = sel(&s);
    assert_eq!(committed.len(), 2);
    assert_eq!(s.active().unwrap().history.past_len(), past + 1);
    assert_eq!(s.journal.len(), journal + 1);
    assert_eq!(doc(&s).layer(a).unwrap().surface(), before.layer(a).unwrap().surface());
    assert_eq!(doc(&s).layer(b).unwrap().surface(), before.layer(b).unwrap().surface());
    assert_eq!(doc(&s).layer(committed[0]).unwrap().surface().unwrap().content_bounds(), Rect::new(11, 13, 21, 23));
    assert!(s.undo());
    assert_eq!(doc(&s).layers.len(), before.layers.len());
    assert!(s.redo());
    assert_eq!(sel(&s), committed);
    s.edit("lock", |doc, _| {
        doc.layer_mut(committed[1]).unwrap().locks.position = true;
        Ok(())
    })
    .unwrap();
    let count = doc(&s).layers.len();
    let past = s.active().unwrap().history.past_len();
    assert!(s.execute("layer.translate", json!({"dx": 4, "copy": true})).is_err());
    assert_eq!(doc(&s).layers.len(), count, "a failed copy/move leaves no copies");
    assert_eq!(s.active().unwrap().history.past_len(), past);
}

#[test]
fn translate_rejects_offsets_that_would_wrap() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[a]);
    // 2^32 + 50 wrapped to `dx = 50` and 3e9 to a negative offset through `as i32`.
    for dx in [4_294_967_346_i64, 3_000_000_000_i64] {
        let err = s.execute("layer.translate", json!({"dx": dx, "dy": 0})).unwrap_err();
        assert!(err.to_string().contains("32-bit"), "{err}");
    }
    assert_eq!(bounds(&s, a), Rect::new(0, 0, 5, 5), "the layer never moved");
    // Large in-range offsets still work.
    s.execute("layer.translate", json!({"dx": -200_000, "dy": 200_000})).unwrap();
}

/// Moves that take a layer's pixels out near the ends of the 32-bit range work, and reading its
/// bounds there saturates instead of overflowing.
#[test]
fn moves_toward_the_coordinate_limits_do_not_overflow() {
    let mut s = session(8);
    let id = rect_layer(&mut s, Rect::new(10, 10, 20, 20));
    for d in [1 << 30, 1 << 30, i32::MAX, -(1 << 30)] {
        s.execute("layer.translate", json!({"layer": id.0, "dx": d, "dy": d})).unwrap();
        // Past the range the bounds saturate (and may read as empty); they never wrap.
        if let Some(b) = layer_bounds(doc(&s).layer(id).unwrap()) {
            assert!(b.x1 >= b.x0 && b.y1 >= b.y0 && b.x1 >= 0, "{b:?}");
        }
        s.execute("document.inspect", json!({})).unwrap();
    }
}

/// Plain layers carrying stored link groups, as a loaded `.pcraft` or PSD can hold (upstream
/// 0954b8c0, #961).
fn stored_groups(s: &mut Session, groups: &[Option<u64>]) -> Vec<LayerId> {
    let ids: Vec<LayerId> = groups.iter().map(|_| rect_layer(s, Rect::new(0, 0, 4, 4))).collect();
    s.edit("load groups", |doc, _| {
        for (id, g) in ids.iter().zip(groups) {
            doc.layer_mut(*id).unwrap().link_group = *g;
        }
        Ok(())
    })
    .unwrap();
    ids
}

fn group(s: &Session, id: LayerId) -> Option<u64> {
    doc(s).layer(id).unwrap().link_group
}

/// Links `ids`, then checks they share one group no other layer uses (#961).
fn link_fresh(s: &mut Session, ids: &[LayerId]) -> u64 {
    select_all(s, ids);
    let past = s.active().unwrap().history.past_len();
    assert_eq!(s.execute("layer.linkLayers", json!({})).unwrap()["linked"], true);
    assert_eq!(s.active().unwrap().history.past_len(), past + 1);
    let g = group(s, ids[0]).expect("linked");
    assert!(ids.iter().all(|id| group(s, *id) == Some(g)));
    let members = doc(s).walk().iter().filter(|(_, _, l)| l.link_group == Some(g)).count();
    assert_eq!(members, ids.len(), "group {g} is shared with unselected layers");
    g
}

#[test]
fn link_layers_beside_a_maximal_stored_group() {
    // The issue's repro: one layer stored at u64::MAX, link it with an unlinked one.
    let mut s = session(8);
    let ids = stored_groups(&mut s, &[Some(u64::MAX), None]);
    assert_ne!(link_fresh(&mut s, &ids), u64::MAX);
    // Unlink and relink the pair: with no groups left, numbering starts over at 1.
    assert_eq!(s.execute("layer.linkLayers", json!({})).unwrap()["linked"], false);
    assert!(ids.iter().all(|id| group(&s, *id).is_none()));
    assert_eq!(link_fresh(&mut s, &ids), 1);

    // Two other layers linked beside an untouched maximal pair.
    let mut s = session(8);
    let ids = stored_groups(&mut s, &[Some(u64::MAX), Some(u64::MAX), None, None]);
    let g = link_fresh(&mut s, &ids[2..]);
    assert_ne!(g, u64::MAX);
    assert_eq!((group(&s, ids[0]), group(&s, ids[1])), (Some(u64::MAX), Some(u64::MAX)));
}

#[test]
fn unlink_a_maximal_stored_group() {
    let mut s = session(8);
    let ids = stored_groups(&mut s, &[Some(u64::MAX), Some(u64::MAX), None]);
    select_all(&mut s, &ids[..2]);
    assert_eq!(s.execute("layer.linkLayers", json!({})).unwrap()["linked"], false);
    assert!(ids.iter().all(|id| group(&s, *id).is_none()));
    s.undo();
    assert_eq!((group(&s, ids[0]), group(&s, ids[1])), (Some(u64::MAX), Some(u64::MAX)));
    // Relinking all three gets a working group.
    link_fresh(&mut s, &ids);
}

#[test]
fn link_layers_when_every_group_is_huge() {
    // Unselected groups at the top of the range, including the 0 a wrapped id would join.
    let top = [u64::MAX, u64::MAX - 1, u64::MAX - 2, 0, 1, 2];
    let stored: Vec<Option<u64>> = top.iter().flat_map(|g| [Some(*g), Some(*g)]).chain([None, None, None, None]).collect();
    let mut s = session(8);
    let ids = stored_groups(&mut s, &stored);
    let n = top.len() * 2;
    let g = link_fresh(&mut s, &ids[n..n + 2]);
    assert!(!top.contains(&g), "{g} collides with a stored group");
    // A second link gets yet another group, and existing groups never change.
    let h = link_fresh(&mut s, &ids[n + 2..]);
    assert!(!top.contains(&h) && h != g);
    for (i, t) in top.iter().enumerate() {
        assert_eq!((group(&s, ids[2 * i]), group(&s, ids[2 * i + 1])), (Some(*t), Some(*t)));
    }
    // Moving a newly linked layer leaves the group-0 pair alone.
    assert_eq!(with_links(doc(&s), &[ids[n]]), vec![ids[n], ids[n + 1]]);
}

#[test]
fn link_layers_near_the_maximum() {
    // max + 1 still fits: the new group is u64::MAX itself.
    let mut s = session(8);
    let ids = stored_groups(&mut s, &[Some(u64::MAX - 1), Some(u64::MAX - 1), None, None, None, None]);
    assert_eq!(link_fresh(&mut s, &ids[2..4]), u64::MAX);
    // The next link no longer fits above the maximum and takes a free id instead.
    let g = link_fresh(&mut s, &ids[4..]);
    assert!(g != u64::MAX && g != u64::MAX - 1);
}

#[test]
fn link_layers_assigns_working_groups() {
    // Control: ordinary documents keep getting max + 1, starting at 1.
    let mut s = session(8);
    let ids = stored_groups(&mut s, &[None, None, None, None]);
    assert_eq!(link_fresh(&mut s, &ids[..2]), 1);
    assert_eq!(link_fresh(&mut s, &ids[2..]), 2);
    assert_eq!(s.execute("layer.linkLayers", json!({})).unwrap()["linked"], false);
    assert_eq!((group(&s, ids[2]), group(&s, ids[3])), (None, None));
    assert_eq!((group(&s, ids[0]), group(&s, ids[1])), (Some(1), Some(1)));
}

#[test]
fn unused_link_group_never_wraps() {
    let mut s = session(8);
    assert_eq!(unused_link_group(doc(&s)), Some(1));
    let with = |s: &mut Session, groups: &[u64]| {
        s.edit("groups", |d, _| {
            for l in &mut d.layers {
                l.link_group = None;
            }
            for g in groups {
                let mut l = Layer::raster("l", d.pixel_format());
                l.link_group = Some(*g);
                d.layers.push(l);
            }
            Ok(())
        })
        .unwrap();
    };
    with(&mut s, &[3, 7]);
    assert_eq!(unused_link_group(doc(&s)), Some(8));
    with(&mut s, &[u64::MAX - 1]);
    assert_eq!(unused_link_group(doc(&s)), Some(u64::MAX));
    with(&mut s, &[u64::MAX]);
    assert_eq!(unused_link_group(doc(&s)), Some(1));
    with(&mut s, &[0, 1, 2, 4, u64::MAX]);
    assert_eq!(unused_link_group(doc(&s)), Some(3));
}

#[test]
fn link_layers_never_reuses_a_group_when_the_largest_id_is_u64_max() {
    // Upstream 5049a1d0: a stored document can carry any id; `max + 1` once overflowed here.
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 10, 10));
    let b = rect_layer(&mut s, Rect::new(20, 20, 30, 30));
    let c = rect_layer(&mut s, Rect::new(50, 50, 60, 60));
    let d = rect_layer(&mut s, Rect::new(70, 70, 80, 80));
    let st = s.active_mut().unwrap();
    for id in [c, d] {
        std::sync::Arc::make_mut(&mut st.doc).layer_mut(id).unwrap().link_group = Some(u64::MAX);
    }
    select_all(&mut s, &[a, b]);
    assert_eq!(s.execute("layer.linkLayers", json!({})).unwrap()["linked"], true);
    let g = doc(&s).layer(a).unwrap().link_group;
    assert_eq!(g, Some(1));
    assert_eq!(doc(&s).layer(b).unwrap().link_group, g);
    for id in [c, d] {
        assert_eq!(doc(&s).layer(id).unwrap().link_group, Some(u64::MAX), "the existing group is untouched");
    }
}

#[test]
fn linked_layers_move_together_and_undo() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let a = rect_layer(&mut s, Rect::new(0, 0, 10, 10));
        let b = rect_layer(&mut s, Rect::new(20, 20, 30, 30));
        let c = rect_layer(&mut s, Rect::new(50, 50, 60, 60));
        assert!(!s.is_enabled("layer.linkLayers"));
        select_all(&mut s, &[a, b]);
        assert_eq!(s.execute("layer.linkLayers", json!({})).unwrap()["linked"], true);
        let g = doc(&s).layer(a).unwrap().link_group;
        assert!(g.is_some() && doc(&s).layer(b).unwrap().link_group == g);
        // Move only a: b follows, c stays.
        s.execute("layer.select", json!({"layer": a.0})).unwrap();
        s.execute("layer.translate", json!({"dx": 5, "dy": 3})).unwrap();
        assert_eq!(bounds(&s, a), Rect::new(5, 3, 15, 13));
        assert_eq!(bounds(&s, b), Rect::new(25, 23, 35, 33));
        assert_eq!(bounds(&s, c), Rect::new(50, 50, 60, 60));
        s.undo();
        assert_eq!(bounds(&s, a), Rect::new(0, 0, 10, 10));
        assert_eq!(bounds(&s, b), Rect::new(20, 20, 30, 30));
        // Select Linked Layers from just a.
        s.execute("layer.selectLinkedLayers", json!({})).unwrap();
        assert_eq!(sel(&s), vec![a, b]);
        // Multi-selection translate moves all selected (c added, unlinked).
        s.execute("layer.select", json!({"layer": c.0, "mode": "toggle"})).unwrap();
        s.execute("layer.translate", json!({"dx": -1, "dy": 0})).unwrap();
        assert_eq!(bounds(&s, c), Rect::new(49, 50, 59, 60));
        assert_eq!(bounds(&s, a), Rect::new(-1, 0, 9, 10));
        // Toggle: linking the same group again unlinks.
        select_all(&mut s, &[a, b]);
        assert_eq!(s.execute("layer.linkLayers", json!({})).unwrap()["linked"], false);
        assert!(doc(&s).layer(a).unwrap().link_group.is_none());
    }
}

#[test]
fn selection_pruned_after_delete_and_undo() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let b = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let c = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[a, c]);
    // Deleting one layer explicitly prunes it from the set.
    s.execute("layer.delete", json!({"layer": a.0})).unwrap();
    assert_eq!(sel(&s), vec![c]);
    s.undo();
    assert!(sel(&s).iter().all(|id| doc(&s).layer(*id).is_some()));
    // Deleting with several selected removes them all, then selects the layer below.
    select_all(&mut s, &[a, c]);
    s.execute("layer.delete", json!({})).unwrap();
    assert!(doc(&s).layer(a).is_none() && doc(&s).layer(c).is_none());
    assert_eq!(doc(&s).layer_count(), 2);
    assert_eq!(sel(&s).len(), 1);
    assert!(s.active().unwrap().selected_layers.iter().all(|id| doc(&s).layer(*id).is_some()));
    s.undo();
    assert_eq!(doc(&s).layer_count(), 4);
    let _ = b;
    // Redo then undo again keeps the set valid.
    s.redo();
    assert!(sel(&s).iter().all(|id| doc(&s).layer(*id).is_some()));
}

fn copies(r: &Value) -> Vec<LayerId> {
    r["layers"].as_array().unwrap().iter().map(|v| LayerId(v.as_u64().unwrap())).collect()
}

/// The copies of sibling layers keep their originals' order and sit as one block above the
/// topmost selected original, instead of each copy directly above its own original.
#[test]
fn duplicating_several_layers_stacks_the_copies_above_the_originals() {
    let mut s = session(8);
    let background = doc(&s).layers[0].id;
    let lower = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let upper = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[background, lower]);
    let copies = copies(&s.execute("layer.duplicate", json!({})).unwrap());
    assert_eq!(copies.len(), 2);
    let stack: Vec<LayerId> = doc(&s).layers.iter().map(|l| l.id).collect();
    assert_eq!(stack, vec![background, lower, copies[0], copies[1], upper], "the copies are a block above the originals");
    assert_eq!(sel(&s).len(), 2);
    assert!(sel(&s).iter().all(|id| copies.contains(id)));
    assert!(s.undo());
    assert_eq!(doc(&s).layers.iter().map(|l| l.id).collect::<Vec<_>>(), vec![background, lower, upper]);
}

/// Only siblings get one block of copies: a selected layer inside a group keeps its copy in that
/// group, directly above the original, even with a top-level layer selected too.
#[test]
fn duplicating_layers_from_different_parents_keeps_each_copy_in_its_group() {
    let mut s = session(8);
    let background = doc(&s).layers[0].id;
    let inner = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let gid = LayerId(s.execute("layer.groupLayers", json!({"layer": inner.0})).unwrap()["layer"].as_u64().unwrap());
    let outer = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[inner, outer]);
    let copies = copies(&s.execute("layer.duplicate", json!({})).unwrap());
    assert_eq!(copies.len(), 2);
    let children: Vec<LayerId> = doc(&s).layer(gid).unwrap().children().unwrap().iter().map(|l| l.id).collect();
    assert_eq!(children, vec![inner, copies[0]], "the grouped layer's copy stays in the group");
    let stack: Vec<LayerId> = doc(&s).layers.iter().map(|l| l.id).collect();
    assert_eq!(stack, vec![background, gid, outer, copies[1]], "the top-level layer's copy stays at the root");
    assert!(sel(&s).iter().all(|id| copies.contains(id)));
}

/// Sibling copies stack as one block inside their own group too, not only at the root.
#[test]
fn duplicating_nested_siblings_stacks_their_copies_above_them() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let b = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[a, b]);
    let gid = LayerId(s.execute("layer.groupLayers", json!({})).unwrap()["layer"].as_u64().unwrap());
    select_all(&mut s, &[a, b]);
    let copies = copies(&s.execute("layer.duplicate", json!({})).unwrap());
    assert_eq!(copies.len(), 2);
    let children: Vec<LayerId> = doc(&s).layer(gid).unwrap().children().unwrap().iter().map(|l| l.id).collect();
    assert_eq!(children, vec![a, b, copies[0], copies[1]], "the copies are one block above the originals inside the group");
}

/// A clipped layer copied without its base stays directly above its original, clipped to the same
/// base, rather than joining the block and clipping to an unrelated sibling.
#[test]
fn duplicating_a_clipped_layer_without_its_base_keeps_its_base() {
    let mut s = session(8);
    let background = doc(&s).layers[0].id;
    let base = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let clipped = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    s.execute("layer.setProps", json!({"layer": clipped.0, "clipped": true})).unwrap();
    let other = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    assert_eq!(clip_base(doc(&s), clipped), Some(base));
    select_all(&mut s, &[clipped, other]);
    let copies = copies(&s.execute("layer.duplicate", json!({})).unwrap());
    assert_eq!(copies.len(), 2);
    let stack: Vec<LayerId> = doc(&s).layers.iter().map(|l| l.id).collect();
    assert_eq!(stack, vec![background, base, clipped, copies[0], other, copies[1]], "each copy is above its original");
    assert_eq!(clip_base(doc(&s), copies[0]), Some(base), "the copy still clips to the original base");
}

#[test]
fn duplicate_hide_lock_and_reverse_selected() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let b = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let c = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[a, c]);
    let r = s.execute("layer.duplicate", json!({})).unwrap();
    assert_eq!(r["layers"].as_array().unwrap().len(), 2);
    assert_eq!(doc(&s).layer_count(), 6);
    assert_eq!(sel(&s).len(), 2);
    assert!(sel(&s).iter().all(|id| *id != a && *id != c));
    s.undo();
    select_all(&mut s, &[a, b]);
    s.execute("layer.hideLayers", json!({})).unwrap();
    assert!(!doc(&s).layer(a).unwrap().visible && !doc(&s).layer(b).unwrap().visible && doc(&s).layer(c).unwrap().visible);
    s.execute("layer.showLayers", json!({})).unwrap();
    assert!(doc(&s).layer(a).unwrap().visible);
    s.execute("layer.lockLayers", json!({})).unwrap();
    assert!(doc(&s).layer(a).unwrap().locks.all && doc(&s).layer(b).unwrap().locks.all);
    assert!(s.execute("layer.translate", json!({"dx": 1})).is_err(), "locked layers don't move");
    s.execute("layer.lockLayers", json!({})).unwrap();
    assert!(!doc(&s).layer(a).unwrap().locks.all);
    s.execute("layer.lockLayers", json!({"position": true})).unwrap();
    assert!(doc(&s).layer(b).unwrap().locks.position && !doc(&s).layer(c).unwrap().locks.position);
    // Reverse a, b, c.
    select_all(&mut s, &[a, b, c]);
    s.execute("layer.arrange.reverse", json!({})).unwrap();
    assert_eq!(doc(&s).layers.iter().skip(1).map(|l| l.id).collect::<Vec<_>>(), vec![c, b, a]);
    assert_eq!(s.active().unwrap().history.entries().last().map(|e| e.as_str()), Some("Reverse"));
}

#[test]
fn lock_layers_refuses_a_lock_that_is_not_a_bool() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[a]);
    let before = doc(&s).layer(a).unwrap().locks;
    let err = s.execute("layer.lockLayers", json!({"position": "yes"})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { .. }), "{err}");
    assert_eq!(doc(&s).layer(a).unwrap().locks, before, "no lock changes");
}

#[test]
fn inspect_reports_selection() {
    let mut s = session(8);
    let a = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    let b = rect_layer(&mut s, Rect::new(0, 0, 5, 5));
    select_all(&mut s, &[a, b]);
    let v = s.execute("document.inspect", json!({})).unwrap();
    assert_eq!(v["selectedLayers"], json!([a.0, b.0]));
    assert_eq!(v["layers"][0]["selected"], true);
}
