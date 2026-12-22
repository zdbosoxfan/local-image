use photocraft_cms::{Builtin, Transform};
use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Document, Layer, LayerContent, LayerId, MAX_GROUP_DEPTH, Pattern};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::Session;

/// Document 0 (`w`×`h`, `depth`) with a red 10×10 square at (4, 6) on layer "paint" above the
/// Background, and document 1 (60×50, 8-bit RGB). Document 0 is active.
fn two_docs(w: u32, h: u32, depth: u32) -> (Session, LayerId) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": w, "height": h, "depth": depth})).unwrap();
    let paint = LayerId(s.execute("layer.new.layer", json!({"name": "paint"})).unwrap()["layer"].as_u64().unwrap());
    s.execute("select.rect", json!({"x": 4, "y": 6, "width": 10, "height": 10})).unwrap();
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    s.execute("file.new", json!({"width": 60, "height": 50})).unwrap();
    s.set_active(0);
    (s, paint)
}

fn doc(s: &Session, i: usize) -> &Document {
    &s.documents()[i].doc
}

fn copied(r: &Value) -> LayerId {
    LayerId(r["layers"][0].as_u64().unwrap())
}

#[test]
fn selection_only_copy_preserves_source_and_soft_coverage_across_documents() {
    for depth in [8, 16, 32] {
        let (mut s, paint) = two_docs(40, 30, depth);
        s.execute("select.rect", json!({"x": 7, "y": 8, "width": 3, "height": 4})).unwrap();
        std::sync::Arc::make_mut(&mut s.active_mut().unwrap().doc).selection.as_mut().unwrap().write_pixel(7, 8, &[0.5]);
        let before = doc(&s, 0).clone();
        let r = s.execute("layer.copyToDocument", json!({"source": 0, "document": 1, "layers": [paint.0], "selectionOnly": true, "offset": [10, 5]})).unwrap();
        let id = copied(&r);
        assert_eq!(bounds(&s, 1, id), Rect::new(17, 13, 20, 17));
        assert_eq!(*doc(&s, 0), before);
        let pixel = doc(&s, 1).layer(id).unwrap().surface().unwrap().rgba(17, 13);
        assert_eq!(&pixel[..3], &[1.0, 0.0, 0.0]);
        assert!((pixel[3] - 0.5).abs() <= 1.0 / 255.0, "soft selection coverage survives depth conversion");
        assert!(s.undo());
        assert_eq!(doc(&s, 1).layers.len(), 1);
        assert_eq!(*doc(&s, 0), before);
    }
}

#[test]
fn selection_only_copy_rejects_missing_selection_and_wrong_parameter_type() {
    let (mut s, _) = two_docs(40, 30, 8);
    for option in [json!(true), json!("yes")] {
        assert!(s.execute("layer.copyToDocument", json!({"document": 1, "selectionOnly": option})).is_err());
        assert_eq!(doc(&s, 1).layers.len(), 1);
    }
}

fn bounds(s: &Session, i: usize, id: LayerId) -> Rect {
    crate::layer_multi_cmds::layer_bounds(doc(s, i).layer(id).unwrap()).unwrap()
}

#[test]
fn copies_the_selected_layers_above_the_destinations_active_layer_in_one_step() {
    let (mut s, paint) = two_docs(40, 30, 8);
    let source_before = doc(&s, 0).clone();
    let r = s.execute("layer.copyToDocument", json!({"document": 1})).unwrap();
    assert_eq!(r["document"], 1);
    assert_eq!(s.active_index(), Some(1), "the destination becomes the active document");
    let d = doc(&s, 1);
    let id = copied(&r);
    assert_ne!(id, paint, "a copy has its own id");
    assert_eq!(d.layers.len(), 2);
    assert_eq!(d.layers[1].id, id, "above the Background, the destination's active layer");
    assert_eq!(d.layers[1].name, "paint");
    assert_eq!(s.active().unwrap().active_layer, Some(id));
    assert_eq!(bounds(&s, 1, id), Rect::new(4, 6, 14, 16), "same canvas position by default");
    assert_eq!(d.layers[1].surface().unwrap().read_region(Rect::new(5, 7, 6, 8)), vec![1.0, 0.0, 0.0, 1.0]);
    assert_eq!(*doc(&s, 0), source_before, "the source is untouched");
    // One history step in the destination.
    assert!(s.undo());
    assert_eq!(doc(&s, 1).layers.len(), 1);
}

#[test]
fn converts_to_the_destinations_depth_and_colour_mode() {
    for depth in [8, 16, 32] {
        let (mut s, _) = two_docs(40, 30, depth);
        s.set_active(1);
        s.execute("image.mode.grayscale", json!({})).unwrap();
        s.execute("image.mode.bits16", json!({})).unwrap();
        s.set_active(0);
        let r = s.execute("layer.copyToDocument", json!({"document": 1})).unwrap();
        let id = copied(&r);
        let surf = doc(&s, 1).layer(id).unwrap().surface().unwrap();
        assert_eq!(surf.format(), PixelFormat::new(ColorMode::Grayscale, SampleType::U16, true), "from {depth}-bit RGB");
        let px = surf.read_region(Rect::new(5, 7, 6, 8));
        assert!(px[0] > 0.1 && px[0] < 0.9 && px[1] == 1.0, "red as a mid grey, opaque: {px:?}");
    }
}

#[test]
fn a_layer_copied_into_an_untagged_document_lands_in_its_space() {
    // Both documents are made under the default settings, so the destination stays untagged.
    let (mut s, paint) = two_docs(40, 30, 8);
    s.execute("edit.assignProfile", json!({"profile": "srgb"})).unwrap();
    let v = [0.9, 0.2, 0.2];
    s.edit("block", |doc, _| {
        doc.layer_mut(paint).unwrap().surface_mut().unwrap().fill_rect(Rect::new(4, 6, 14, 16), &[v[0], v[1], v[2], 1.0]);
        Ok(())
    })
    .unwrap();
    s.execute("edit.colorSettings", json!({"workingRgb": "prophoto-compat"})).unwrap();
    let id = copied(&s.execute("layer.copyToDocument", json!({"document": 1, "layers": [paint.0]})).unwrap());
    assert!(doc(&s, 1).icc_profile.is_none(), "the destination is still untagged");
    let px = doc(&s, 1).layer(id).unwrap().surface().unwrap().pixel(5, 7);
    // It keeps its look, so it is re-encoded into the space the destination is shown in.
    let mut want = [0.0f32; 3];
    let (working, settings) = (s.color.working(ColorMode::Rgb), &s.color.settings);
    Transform::new(Builtin::Srgb.profile(), &working, settings.intent(), settings.bpc).unwrap().eval(&v, &mut want).unwrap();
    assert!((0..3).all(|c| (px[c] - want[c]).abs() <= 2.0 / 255.0), "the copy landed as {px:?}, not in the destination's space ({want:?})");
    assert!((0..3).any(|c| (px[c] - v[c]).abs() > 8.0 / 255.0), "the fixture must tell a raw copy from a re-encoded one: {px:?} vs {v:?}");
}

#[test]
fn places_the_copies_centred_on_the_canvas_on_a_point_or_offset() {
    let (mut s, paint) = two_docs(40, 30, 8);
    let place = |s: &mut Session, p: Value| {
        s.set_active(0);
        let mut p = p;
        p["document"] = json!(1);
        p["layers"] = json!([paint.0]);
        let r = s.execute("layer.copyToDocument", p).unwrap();
        bounds(s, 1, copied(&r))
    };
    assert_eq!(place(&mut s, json!({"center": true})), Rect::new(25, 20, 35, 30));
    assert_eq!(place(&mut s, json!({"at": [10.0, 40.0]})), Rect::new(5, 35, 15, 45));
    assert_eq!(place(&mut s, json!({"offset": [-4, 20]})), Rect::new(0, 26, 10, 36));
    assert_eq!(doc(&s, 1).layers.len(), 4);
}

/// The 10×10 square at x 4..14 keeps x ≥ 9 (or x < 7) visible; the pixels its mask hides don't
/// count towards the centre.
#[test]
fn a_centred_copy_centres_the_part_its_mask_shows() {
    let shown = |keep: Value, mask: Option<Value>| {
        let (mut s, paint) = two_docs(40, 30, 8);
        s.execute("select.rect", keep).unwrap();
        s.execute("layer.layerMask.revealSelection", json!({"layer": paint.0})).unwrap();
        if let Some(m) = mask {
            s.execute("layer.layerMask.enabled", m).unwrap();
        }
        let r = s.execute("layer.copyToDocument", json!({"document": 1, "layers": [paint.0], "center": true})).unwrap();
        bounds(&s, 1, copied(&r))
    };
    let right = json!({"x": 9, "y": 0, "width": 31, "height": 30});
    // Visible x 9..14 (5 px) centred on the 60-wide canvas: 27.5..32.5, rounded to 28..33.
    assert_eq!(shown(right.clone(), None), Rect::new(23, 20, 33, 30), "the unmasked square sits 5 px left of its visible part");
    // Visible x 4..7 (3 px) centred: 28.5..31.5, rounded to 29..32.
    assert_eq!(shown(json!({"x": 0, "y": 0, "width": 7, "height": 30}), None), Rect::new(29, 20, 39, 30));
    // A disabled mask hides nothing, so the whole square is centred.
    assert_eq!(shown(right, Some(json!({"enabled": false}))), Rect::new(25, 20, 35, 30));
}

/// A second square at x 30..34 sits outside the mask, and the mask's opening (x 0..20) also covers
/// empty pixels right of the first square: neither pulls the centre right.
#[test]
fn a_centred_copy_ignores_empty_pixels_the_mask_reveals() {
    let (mut s, paint) = two_docs(40, 30, 8);
    s.execute("select.rect", json!({"x": 30, "y": 6, "width": 4, "height": 10})).unwrap();
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 20, "height": 30})).unwrap();
    s.execute("layer.layerMask.revealSelection", json!({"layer": paint.0})).unwrap();
    let r = s.execute("layer.copyToDocument", json!({"document": 1, "layers": [paint.0], "center": true})).unwrap();
    // The shown square (x 4..14, y 6..16) lands centred on the 60×50 canvas: dx 21, dy 14.
    assert_eq!(bounds(&s, 1, copied(&r)), Rect::new(25, 20, 55, 30));
}

/// A feathered mask shows pixels as far out as the compositor carries its blur (three sigmas and
/// two pixels): a 3 px feather shows the whole square (x 4..14) through an opening that starts
/// inside it (x 9) or just past it (x 15).
#[test]
fn a_feathered_masks_shown_part_reaches_as_far_as_its_blur() {
    for x in [9, 15] {
        let (mut s, paint) = two_docs(40, 30, 8);
        s.execute("select.rect", json!({"x": x, "y": 0, "width": 40 - x, "height": 30})).unwrap();
        s.execute("layer.layerMask.revealSelection", json!({"layer": paint.0})).unwrap();
        s.edit("feather", |d, _| {
            d.layer_mut(paint).and_then(|l| l.mask.as_mut()).expect("mask").feather = 3.0;
            Ok(())
        })
        .unwrap();
        let r = s.execute("layer.copyToDocument", json!({"document": 1, "layers": [paint.0], "center": true})).unwrap();
        assert_eq!(bounds(&s, 1, copied(&r)), Rect::new(25, 20, 35, 30), "opening at x {x}");
    }
}

#[test]
fn a_copied_background_is_an_ordinary_layer_and_several_layers_keep_their_order() {
    let (mut s, paint) = two_docs(40, 30, 8);
    let bg = doc(&s, 0).layers[0].id;
    let r = s.execute("layer.copyToDocument", json!({"document": 1, "layers": [paint.0, bg]})).unwrap();
    let d = doc(&s, 1);
    let names: Vec<&str> = d.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Background", "Layer 1", "paint"]);
    assert!(!d.layers[1].locks.transparency && !d.layers[1].locks.position);
    assert_eq!(r["layers"].as_array().unwrap().len(), 2);
    assert_eq!(s.active().unwrap().selected_layers().len(), 2, "the copies are selected");
}

#[test]
fn the_sources_patterns_come_along_once() {
    let (mut s, _) = two_docs(40, 30, 8);
    let mut tile = Surface::new(PixelFormat::new(ColorMode::Rgb, SampleType::U8, true));
    tile.fill_rect(Rect::new(0, 0, 2, 2), &[0.0, 1.0, 0.0, 1.0]);
    let pat = Pattern::new("dots", tile, 2, 2);
    s.edit("add pattern", |d, _| {
        d.patterns.push(pat.clone());
        Ok(())
    })
    .unwrap();
    s.execute("layer.copyToDocument", json!({"document": 1})).unwrap();
    assert_eq!(doc(&s, 1).patterns.iter().filter(|p| p.id == pat.id).count(), 1);
    s.set_active(0);
    s.execute("layer.copyToDocument", json!({"document": 1})).unwrap();
    assert_eq!(doc(&s, 1).patterns.iter().filter(|p| p.id == pat.id).count(), 1, "not twice");
}

#[test]
fn a_pasted_style_brings_its_pattern_to_the_other_document() {
    let (mut s, paint) = two_docs(40, 30, 8);
    let mut tile = Surface::new(PixelFormat::new(ColorMode::Rgb, SampleType::U8, true));
    tile.fill_rect(Rect::new(0, 0, 2, 2), &[0.0, 1.0, 0.0, 1.0]);
    let pat = Pattern::new("dots", tile, 2, 2);
    s.edit("add pattern", |d, _| {
        d.patterns.push(pat.clone());
        Ok(())
    })
    .unwrap();
    s.execute("layer.layerStyle.patternOverlay", json!({"pattern": pat.id})).unwrap();
    s.execute("layer.layerStyle.copyLayerStyle", json!({"layer": paint.0})).unwrap();
    s.set_active(1);
    s.execute("layer.new.layer", json!({})).unwrap();
    assert!(!doc(&s, 1).patterns.iter().any(|p| p.id == pat.id));
    for _ in 0..2 {
        s.execute("layer.layerStyle.pasteLayerStyle", json!({})).unwrap();
        assert_eq!(doc(&s, 1).patterns.iter().filter(|p| p.id == pat.id).count(), 1, "once, also on a second paste");
    }
}

#[test]
fn bad_params_and_states_fail_without_changing_anything() {
    let (mut s, _) = two_docs(40, 30, 8);
    let cmd = "layer.copyToDocument";
    for p in [
        json!({}),
        json!({"document": 0}),
        json!({"document": 7}),
        json!({"document": -1}),
        json!({"document": "1"}),
        json!({"document": 1, "source": 9}),
        json!({"document": 1, "layers": [999_999]}),
        json!({"document": 1, "layers": "all"}),
        json!({"document": 1, "layers": []}),
        json!({"document": 1, "at": [1.0]}),
        json!({"document": 1, "at": [f64::MAX, 0.0]}),
        json!({"document": 1, "offset": ["a", 2]}),
        Value::Null,
    ] {
        assert!(s.execute(cmd, p.clone()).is_err(), "{p}");
        assert_eq!(s.active_index(), Some(0), "{p}: the source stays active");
        assert_eq!(doc(&s, 1).layers.len(), 1, "{p}");
    }
    // An Indexed destination has no layers to add to.
    s.set_active(1);
    s.edit("indexed", |d, _| {
        d.mode = ColorMode::Indexed;
        Ok(())
    })
    .unwrap();
    s.set_active(0);
    assert!(s.execute(cmd, json!({"document": 1})).is_err());
    // A single open document: nothing to copy to.
    s.close(1).unwrap();
    assert!(!s.is_enabled(cmd));
}

#[test]
fn a_copied_group_cannot_nest_the_destination_past_the_group_depth_limit() {
    let (mut s, paint) = two_docs(40, 30, 8);
    // A group in the source, and a destination whose active layer sits at the deepest legal level.
    s.execute("layer.groupLayers", json!({"layer": paint.0})).unwrap();
    let group = s.active().unwrap().active_layer.unwrap();
    s.set_active(1);
    let mut inner = None;
    s.edit("nest", |doc, active| {
        let mut l = Layer::raster("deep", doc.pixel_format());
        inner = Some(l.id);
        for _ in 0..MAX_GROUP_DEPTH {
            l = Layer::group("g", vec![l]);
        }
        doc.layers.push(l);
        *active = inner;
        Ok(())
    })
    .unwrap();
    s.set_active(0);
    let before = doc(&s, 1).clone();
    let e = s.execute("layer.copyToDocument", json!({"document": 1, "layers": [group.0]})).unwrap_err();
    assert!(e.to_string().contains("deeper than"), "{e}");
    assert_eq!(*doc(&s, 1), before, "nothing was copied");
    assert_eq!(s.active_index(), Some(0), "the source stays active");
}

/// Red 20×20 rectangles with drop shadows at x = `xs`, y = 20, on a new transparent
/// `width`×`height` 8-bit document, grouped when there are several. Returns the shape ids.
fn shapes_doc(s: &mut Session, width: u32, height: u32, xs: &[i64]) -> Vec<LayerId> {
    s.execute("file.new", json!({"width": width, "height": height, "background": "transparent"})).unwrap();
    let mut ids = Vec::new();
    for x in xs {
        s.execute("shape.create", json!({"kind": "rect", "rect": [x, 20, 20, 20], "fill": "#ff0000"})).unwrap();
        s.execute("layer.layerStyle.dropShadow", json!({"size": 4, "distance": 3})).unwrap();
        ids.push(s.active().unwrap().active_layer.unwrap());
    }
    if ids.len() > 1 {
        s.active_mut().unwrap().selected_layers = ids.clone();
        s.execute("layer.groupLayers", json!({})).unwrap();
    }
    ids
}

/// Every shape of the active document has a non-empty cache rendered for its canvas and depth.
fn assert_shapes_render_for_the_canvas(s: &Session, count: usize, what: &str) {
    let st = s.active().unwrap();
    let shapes: Vec<_> =
        st.doc.walk().into_iter().filter_map(|(_, _, layer)| if let LayerContent::Shape(shape) = &layer.content { Some(shape) } else { None }).collect();
    assert_eq!(shapes.len(), count, "{what}");
    for shape in shapes {
        let cache = shape.cache.as_ref().unwrap_or_else(|| panic!("{what}: no cache"));
        assert_eq!(cache.format().sample, st.doc.depth, "{what}");
        assert!(!cache.content_bounds().is_empty(), "{what}: the cache is clipped to the source's canvas");
        let fresh = photocraft_vector::render_shape(shape, st.doc.pixel_format(), st.doc.bounds());
        assert!(*cache == fresh, "{what}: the cache differs from a fresh render on the destination");
    }
}

#[test]
fn a_shape_group_centred_on_a_larger_document_renders_on_its_canvas() {
    for depth in [8, 16] {
        let mut s = Session::new();
        shapes_doc(&mut s, 100, 100, &[10, 50]);
        s.execute("file.new", json!({"width": 800, "height": 600, "depth": depth})).unwrap();
        s.execute("layer.copyToDocument", json!({"source": 0, "document": 1, "center": true})).unwrap();
        let st = s.active().unwrap();
        let group = st.doc.layer(st.active_layer.unwrap()).unwrap();
        assert!(!crate::transform_cmds::transform_bounds(&st.doc, group).is_empty(), "{depth}-bit: Free Transform has bounds");
        assert_eq!(group.children().unwrap().len(), 2);
        for child in group.children().unwrap() {
            let LayerContent::Shape(shape) = &child.content else { panic!("shape") };
            assert!(shape.cache.as_ref().unwrap().content_bounds().x0 > 100, "{depth}-bit: beyond the source's canvas");
        }
        assert_shapes_render_for_the_canvas(&s, 2, &format!("{depth}-bit"));
        let before = s.active().unwrap().doc.clone();
        s.execute("layer.translate", json!({"dx": 10, "dy": 10})).unwrap();
        assert_ne!(s.active().unwrap().doc, before);
        assert!(s.undo());
        assert_eq!(s.active().unwrap().doc, before);
    }
}

#[test]
fn a_shape_kept_in_place_on_a_larger_document_is_not_cut_at_the_sources_edge() {
    let mut s = Session::new();
    // 90..110 across: the source's canvas ends at 100.
    shapes_doc(&mut s, 100, 100, &[90]);
    s.execute("file.new", json!({"width": 800, "height": 600, "depth": 16})).unwrap();
    let r = s.execute("layer.copyToDocument", json!({"source": 0, "document": 1})).unwrap();
    assert_eq!(r["offset"], json!([0, 0]));
    assert_shapes_render_for_the_canvas(&s, 1, "in place");
    let st = s.active().unwrap();
    let LayerContent::Shape(shape) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("shape") };
    assert!(shape.cache.as_ref().unwrap().content_bounds().x1 > 100, "the part past the source's edge shows");
}

#[test]
fn moved_type_renders_at_the_destinations_depth() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 100, "height": 100, "background": "transparent"})).unwrap();
    s.execute("type.create", json!({"x": 10, "y": 30, "text": "Hello", "size": 12, "color": "#000000"})).unwrap();
    s.execute("file.new", json!({"width": 800, "height": 600, "depth": 16})).unwrap();
    s.execute("layer.copyToDocument", json!({"source": 0, "document": 1, "center": true})).unwrap();
    let st = s.active().unwrap();
    let LayerContent::Text(t) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("type") };
    let cache = t.cache.as_ref().unwrap();
    assert_eq!(cache.format().sample, st.doc.depth, "re-rendered for the 16-bit destination");
    assert!(cache.content_bounds().x0 > 100, "centred beyond the source's canvas");
}

#[test]
fn shapes_copied_to_a_smaller_document_are_placed_by_their_source_bounds() {
    for x in [90, 700] {
        for grouped in [false, true] {
            for missing_cache in [false, true] {
                for depth in [8, 16] {
                    for at in [None, Some([40, 60])] {
                        let what = format!("x={x}, grouped={grouped}, cache missing={missing_cache}, depth={depth}, at={at:?}");
                        let mut s = Session::new();
                        let xs: &[i64] = if grouped { &[x, x + 30] } else { &[x] };
                        let ids = shapes_doc(&mut s, 800, 600, xs);
                        if missing_cache {
                            s.edit("drop cached shapes", |doc, _| {
                                for id in &ids {
                                    let LayerContent::Shape(shape) = &mut doc.layer_mut(*id).unwrap().content else { panic!("shape") };
                                    shape.cache = None;
                                }
                                Ok(())
                            })
                            .unwrap();
                        }
                        s.execute("file.new", json!({"width": 100, "height": 100, "depth": depth, "background": "transparent"})).unwrap();
                        let before = s.active().unwrap().doc.clone();
                        let mut params = json!({"source": 0, "document": 1, "center": true});
                        if let Some(at) = at {
                            params["center"] = json!(false);
                            params["at"] = json!(at);
                        }
                        let result = s.execute("layer.copyToDocument", params).unwrap();
                        let target = at.unwrap_or([50, 50]);
                        let dx = target[0] - (x + if grouped { 25 } else { 10 });
                        let dy = target[1] - 30;
                        assert_eq!(result["offset"], json!([dx, dy]), "{what}");
                        assert_shapes_render_for_the_canvas(&s, xs.len(), &what);
                        let after = s.active().unwrap().doc.clone();
                        assert!(s.undo());
                        assert_eq!(s.active().unwrap().doc, before, "{what}");
                        assert!(s.redo());
                        assert_eq!(s.active().unwrap().doc, after, "{what}");
                    }
                }
            }
        }
    }
}

/// A smart object imported from a PSD can still be opened after its layer is copied to another
/// document, and after undo and redo there.
#[test]
fn layers_copied_to_another_document_keep_psd_embedded_sources() {
    let contents = |s: &Session, i: usize, id: LayerId| {
        let LayerContent::Smart(sm) = &doc(s, i).layer(id).unwrap().content else { panic!("smart object") };
        crate::smart_cmds::source_bytes(&doc(s, i).metadata, &sm.source).map(|(_, bytes)| bytes)
    };
    for depth in [8, 16] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 8, "height": 6, "depth": depth})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        let psd = photocraft_io::export(doc(&s, 0), "psd", &Default::default()).unwrap().bytes;
        let mut s = Session::new();
        s.add_document(photocraft_io::import("placed.psd", &psd).unwrap().document, None);
        let original = doc(&s, 0).layers.last().unwrap().id;
        let expected = contents(&s, 0, original);
        assert!(expected.is_some());
        s.execute("file.new", json!({"width": 8, "height": 6, "depth": depth})).unwrap();
        let r = s.execute("layer.copyToDocument", json!({"source": 0, "document": 1, "layers": [original.0]})).unwrap();
        let id = copied(&r);
        assert_eq!(contents(&s, 1, id), expected, "depth {depth}");
        assert!(s.undo());
        assert!(s.redo());
        assert_eq!(contents(&s, 1, id), expected, "depth {depth}, after redo");
        s.execute("layer.smartObjects.editContents", json!({"layer": id.0})).unwrap();
        assert_eq!(photocraft_compose::flatten(&s.active().unwrap().doc).px[0], [1.0, 0.0, 0.0, 1.0]);
    }
}
