use crate::Session;
use serde_json::json;

fn session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 20, "height": 20})).unwrap();
    s
}

#[test]
fn locked_text_rejects_edits_without_history() {
    let mut s = session();
    s.execute("type.create", json!({"x": 5, "y": 5, "text": "a", "size": 12})).unwrap();
    s.execute("layer.setProps", json!({"locked": true})).unwrap();
    let before = s.active().unwrap().doc.clone();
    let history = s.active().unwrap().history.past_len();
    assert!(s.execute("type.edit", json!({"text": "b"})).unwrap_err().to_string().contains("locked"));
    assert_eq!(s.active().unwrap().history.past_len(), history);
    assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
    s.execute("layer.setProps", json!({"locked": false})).unwrap();
    s.execute("type.edit", json!({"text": "b"})).unwrap();
    let st = s.active().unwrap();
    let photocraft_doc::LayerContent::Text(t) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("expected text") };
    assert_eq!(t.text, "b");
}

#[test]
fn locked_text_rejects_every_text_edit_without_history() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 300, "height": 100})).unwrap();
    let id = s.execute("type.create", json!({"x": 10, "y": 50, "text": "Teh", "size": 12})).unwrap()["layer"].as_u64().unwrap();
    // A second, unlocked type layer keeps the commands enabled.
    s.execute("type.create", json!({"x": 10, "y": 90, "text": "zzz", "size": 12})).unwrap();
    let found = s.execute("edit.findAndReplaceText", json!({"find": "Teh", "action": "find"})).unwrap();
    assert_eq!(found["found"]["layer"].as_u64(), Some(id));
    s.execute("layer.setProps", json!({"layer": id, "locked": true})).unwrap();
    let text = |s: &Session| match &s.active().unwrap().doc.layer(photocraft_doc::LayerId(id)).unwrap().content {
        photocraft_doc::LayerContent::Text(t) => t.text.clone(),
        _ => panic!("expected text"),
    };
    let history = s.active().unwrap().history.past_len();
    for (cmd, params) in [
        ("type.insertText", json!({"layer": id, "text": "b"})),
        ("edit.checkSpelling", json!({"action": "change", "layer": id, "start": 0, "end": 3, "word": "Teh", "replace": "The"})),
        ("type.pasteLoremIpsum", json!({"layer": id})),
        ("edit.findAndReplaceText", json!({"find": "Teh", "replace": "x", "action": "change"})),
    ] {
        let result = s.execute(cmd, params);
        assert!(result.as_ref().is_err_and(|e| e.to_string().contains("locked")), "{cmd}: {result:?}");
        assert_eq!(text(&s), "Teh", "{cmd}");
        assert_eq!(s.active().unwrap().history.past_len(), history, "{cmd}");
    }
}

#[test]
fn all_lock_blocks_mask_painting_but_pixel_lock_permits_it() {
    let mut s = session();
    s.execute("layer.new.layer", json!({})).unwrap();
    let id = s.active().unwrap().active_layer.unwrap();
    s.edit("Mask", |doc, _| {
        doc.layer_mut(id).unwrap().mask = Some(photocraft_doc::LayerMask::reveal_all());
        Ok(())
    })
    .unwrap();
    let stroke = json!({"points": [[5, 5]], "size": 4, "hardness": 1.0, "color": "#000000", "target": "mask"});
    s.execute("layer.setProps", json!({"locks": {"all": true}})).unwrap();
    let history = s.active().unwrap().history.past_len();
    assert!(s.execute("paint.stroke", stroke.clone()).unwrap_err().to_string().contains("locked"));
    assert_eq!(s.active().unwrap().history.past_len(), history);
    let mask_value = |s: &Session| s.active().unwrap().doc.layer(id).unwrap().mask.as_ref().unwrap().surface.pixel(5, 5)[0];
    assert!(mask_value(&s) > 0.99);
    s.execute("layer.setProps", json!({"locks": {"all": false, "pixels": true}})).unwrap();
    s.execute("paint.stroke", stroke).unwrap();
    assert!(mask_value(&s) < 0.01);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(mask_value(&s) > 0.99);
}

#[test]
fn quick_mask_invert_includes_unstored_black() {
    for depth in [8, 16, 32] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 20, "height": 20, "depth": depth})).unwrap();
        s.execute("select.rect", json!({"x": 5, "y": 5, "width": 10, "height": 10})).unwrap();
        s.execute("select.editInQuickMaskMode", json!({"on": true})).unwrap();
        s.execute("image.adjustments.invert", json!({"target": "quickMask"})).unwrap();
        let st = s.active().unwrap();
        let mask = &st.doc.quick_mask.as_ref().unwrap().surface;
        assert!(mask.sample_channel(8, 8, 0) < 0.01);
        assert!(mask.sample_channel(1, 1, 0) > 0.99);
        s.execute("select.editInQuickMaskMode", json!({"on": false})).unwrap();
        let selection = s.active().unwrap().doc.selection.as_ref().unwrap();
        assert!(selection.sample_channel(8, 8, 0) < 0.01);
        assert!(selection.sample_channel(1, 1, 0) > 0.99);
        s.execute("select.deselect", json!({})).unwrap();
        s.execute("channel.new", json!({"fill": "black"})).unwrap();
        s.execute("image.adjustments.invert", json!({"target": {"channel": 0}})).unwrap();
        assert!(s.active().unwrap().doc.channels[0].surface.sample_channel(1, 1, 0) > 0.99);
        s.undo();
        assert!(s.active().unwrap().doc.channels[0].surface.sample_channel(1, 1, 0) < 0.01);
    }
}

#[test]
fn oversized_image_resampling_preserves_document_and_history() {
    let mut s = session();
    let before = s.active().unwrap().doc.clone();
    let history = s.active().unwrap().history.past_len();
    let err = s.execute("image.imageSize", json!({"width": 300000, "height": 300000})).unwrap_err();
    assert!(err.to_string().contains("megapixels"));
    assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
    assert_eq!(s.active().unwrap().history.past_len(), history);
    s.execute("image.imageSize", json!({"width": 300000, "height": 300000, "resample": "none", "resolution": 300})).unwrap();
    assert_eq!(s.active().unwrap().doc.size, before.size);
    s.execute("image.imageSize", json!({"width": 40, "height": 40})).unwrap();
    assert_eq!(s.active().unwrap().doc.size, photocraft_doc::Size::new(40, 40));
}

#[test]
fn removing_indexed_transparency_restores_stored_pixels() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 16, "height": 16, "background": "#ff0000"})).unwrap();
    s.execute("image.mode.indexedColor", json!({"palette": "exact", "colors": 2, "forced": "none", "dither": "none"})).unwrap();
    s.execute("image.mode.colorTable", json!({"transparent": 0})).unwrap();
    let pixel = |s: &mut Session| s.execute("document.pixel", json!({"x": 5, "y": 8})).unwrap();
    assert_eq!(pixel(&mut s), json!([0.0, 0.0, 0.0, 0.0]));
    s.execute("image.mode.colorTable", json!({"transparent": null})).unwrap();
    assert_eq!(pixel(&mut s), json!([1.0, 0.0, 0.0, 1.0]));
    s.undo();
    assert_eq!(pixel(&mut s), json!([0.0, 0.0, 0.0, 0.0]));
}

#[test]
fn script_browse_explains_unsupported_photoshop_formats() {
    let mut s = session();
    for ext in ["js", "jsx", "JSX", "jsxbin", "psjs", "ccjs"] {
        let err = s.execute("file.scripts.browse", json!({"name": format!("hello.{ext}"), "script": "alert(1);"})).unwrap_err();
        assert!(err.to_string().contains("not Photoshop ExtendScript"));
        assert!(err.to_string().contains("JSON"));
    }
    let result = s.execute("file.scripts.browse", json!({"name": "new.json", "script": "[[\"file.new\", {\"width\":8, \"height\":8}]]"})).unwrap();
    assert_eq!(result["ok"], true);
}

#[test]
fn copied_styles_keep_blend_if_channels_and_group_blending() {
    let mut s = session();
    let a = s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute(
        "layer.layerStyle.blendingOptions",
        json!({"layer": a, "blendIf": [{"channel": "gray", "underlying": [0, 128]}, {"channel": "red", "thisLayer": [10, 200]}]}),
    )
    .unwrap();
    s.execute("layer.setProps", json!({"layer": a, "channels": [true, false, true]})).unwrap();
    s.execute("layer.layerStyle.copyLayerStyle", json!({"layer": a})).unwrap();
    s.execute("layer.layerStyle.pasteLayerStyle", json!({"layer": b})).unwrap();
    let doc = &s.active().unwrap().doc;
    let source = doc.layer(photocraft_doc::LayerId(a)).unwrap().clone();
    let pasted = doc.layer(photocraft_doc::LayerId(b)).unwrap();
    assert_eq!(pasted.blend_if, source.blend_if);
    assert_eq!(pasted.excluded_channels, source.excluded_channels);
    s.execute("file.new", json!({"width": 20, "height": 20, "mode": "cmyk"})).unwrap();
    s.execute("layer.layerStyle.pasteLayerStyle", json!({})).unwrap();
    let st = s.active().unwrap();
    let pasted = st.doc.layer(st.active_layer.unwrap()).unwrap();
    assert_eq!(pasted.blend_if.get(0), source.blend_if.get(0));
    assert_eq!(pasted.blend_if.ranges.len(), 1);
    assert_eq!(pasted.excluded_channels, 0);
    let pixel = s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.new.group", json!({})).unwrap();
    s.execute("layer.layerStyle.copyLayerStyle", json!({})).unwrap();
    s.execute("layer.layerStyle.pasteLayerStyle", json!({"layer": pixel})).unwrap();
    assert_eq!(s.active().unwrap().doc.layer(photocraft_doc::LayerId(pixel)).unwrap().blend, photocraft_color::BlendMode::Normal);
}

#[test]
fn pixel_lock_clears_and_holds_off_transparency_lock() {
    let mut s = session();
    s.execute("layer.new.layer", json!({})).unwrap();
    let locks = |s: &Session| {
        let st = s.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().locks
    };
    for command in ["layer.setProps", "layer.lockLayers"] {
        for params in [json!({"pixels": false}), json!({"transparency": true}), json!({"pixels": true}), json!({"transparency": true})] {
            let p = if command == "layer.setProps" { json!({"locks": params}) } else { params };
            s.execute(command, p).unwrap();
        }
        assert!(locks(&s).pixels && !locks(&s).transparency);
    }
}

#[test]
fn background_becomes_layer_zero_when_blending_changes() {
    for params in [json!({"opacity": 0.5}), json!({"fill": 0.5}), json!({"blend": "Multiply"})] {
        let mut s = session();
        s.execute("layer.setProps", params).unwrap();
        let st = s.active().unwrap();
        let l = st.doc.layer(st.active_layer.unwrap()).unwrap();
        assert_eq!(l.name, "Layer 0");
        assert!(!l.locks.position && !l.locks.transparency);
    }
}

#[test]
fn object_selection_explains_empty_active_layers() {
    let mut s = session();
    s.execute("layer.new.layer", json!({})).unwrap();
    for params in [json!({"rect": [0, 0, 20, 20]}), json!({"point": [5, 5]})] {
        let error = s.execute("select.object", params).unwrap_err().to_string();
        assert!(error.contains("active layer is empty") && error.contains("sampleAllLayers"), "{error}");
        assert!(s.active().unwrap().doc.selection.is_none());
    }
}

#[test]
fn refining_a_mask_preserves_metadata_and_explicit_target() {
    let mut s = session();
    let id = s.active().unwrap().active_layer.unwrap();
    s.edit("Mask", |doc, _| {
        let mut mask = photocraft_doc::LayerMask::hide_all();
        mask.surface.fill_rect(photocraft_geom::Rect::new(0, 0, 10, 20), &[1.0]);
        mask.density = 0.75;
        mask.feather = 3.5;
        mask.linked = false;
        mask.enabled = false;
        doc.layer_mut(id).unwrap().mask = Some(mask);
        Ok(())
    })
    .unwrap();
    s.execute("select.rect", json!({"x": 10, "y": 0, "width": 10, "height": 20})).unwrap();
    s.execute("select.refineEdge", json!({"target": "mask", "output": "layerMask", "radius": 0})).unwrap();
    let l = s.active().unwrap().doc.layer(id).unwrap();
    let m = l.mask.as_ref().unwrap();
    assert_eq!((m.density, m.feather, m.linked, m.enabled), (0.75, 3.5, false, false));
    assert!(m.surface.sample_channel(2, 10, 0) > 0.9);
    assert!(m.surface.sample_channel(18, 10, 0) < 0.1);
    assert_eq!(l.name, "Layer 0");
}

#[test]
fn history_reads_locked_source_pixels_but_rejects_locked_destinations() {
    for (cmd, params) in
        [("edit.fill", json!({"contents": "history", "state": 1})), ("paint.historyBrush", json!({"points": [[8, 8]], "size": 4, "hardness": 100, "state": 1}))]
    {
        let mut s = session();
        s.execute("layer.lockLayers", json!({"pixels": true})).unwrap();
        s.execute("layer.lockLayers", json!({"pixels": false})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        s.execute(cmd, params.clone()).unwrap();
        let pixel = s.execute("document.pixel", json!({"x": 8, "y": 8})).unwrap();
        assert!(pixel.as_array().unwrap().iter().all(|v| v.as_f64().unwrap() > 0.99), "{pixel}");
        s.execute("layer.lockLayers", json!({"pixels": true})).unwrap();
        let history = s.active().unwrap().history.past_len();
        assert!(s.execute(cmd, params).is_err());
        assert_eq!(s.active().unwrap().history.past_len(), history);
    }
}

#[test]
fn failed_copy_preserves_existing_clipboard_and_history() {
    let mut s = session();
    s.execute("edit.copy", json!({})).unwrap();
    let clip = s.clipboard.clone().unwrap();
    let before = s.active().unwrap().doc.clone();
    let history = s.active().unwrap().history.past_len();
    crate::allocation::fail_next_for_test();
    assert!(s.execute("edit.copy", json!({})).unwrap_err().to_string().contains("not enough memory"));
    assert_eq!(s.clipboard.as_ref().unwrap().surface, clip.surface);
    assert_eq!(s.clipboard.as_ref().unwrap().bounds, clip.bounds);
    assert_eq!(s.active().unwrap().history.past_len(), history);
    assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
}

#[test]
fn fill_keys_recolor_editable_text_and_respect_locks() {
    let mut s = session();
    s.tools.foreground = [1.0, 0.0, 0.0, 1.0];
    s.tools.background = [0.0, 0.0, 1.0, 1.0];
    s.execute("type.create", json!({"x": 1, "y": 5, "text": "Hello", "size": 4, "color": "#000000"})).unwrap();
    let colors = |s: &Session| {
        let st = s.active().unwrap();
        let photocraft_doc::LayerContent::Text(t) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("expected editable text") };
        t.char_runs().iter().map(|r| r.style.color.to_rgb()).collect::<Vec<_>>()
    };
    s.execute("edit.fillForeground", json!({})).unwrap();
    assert_eq!(colors(&s), [[1.0, 0.0, 0.0]]);
    s.execute("edit.fillBackgroundPreserve", json!({})).unwrap();
    assert_eq!(colors(&s), [[0.0, 0.0, 1.0]]);
    s.undo();
    assert_eq!(colors(&s), [[1.0, 0.0, 0.0]]);
    s.execute("layer.lockLayers", json!({"pixels": true})).unwrap();
    assert!(s.execute("edit.fillBackground", json!({})).unwrap_err().to_string().contains("locked"));
    assert_eq!(colors(&s), [[1.0, 0.0, 0.0]]);
}

#[test]
fn merge_layers_retains_off_canvas_pixels() {
    let mut s = session();
    let mut ids = Vec::new();
    for area in [photocraft_geom::Rect::new(-20, -10, 5, 5), photocraft_geom::Rect::new(15, 15, 40, 40)] {
        let id = photocraft_doc::LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
        s.edit("Paint", |doc, _| {
            doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(area, &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        ids.push(id);
    }
    s.execute("layer.select", json!({"layer": ids[0].0})).unwrap();
    s.execute("layer.select", json!({"layer": ids[1].0, "mode": "add"})).unwrap();
    s.execute("layer.mergeLayers", json!({})).unwrap();
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    assert_eq!(surf.content_bounds(), photocraft_geom::Rect::new(-20, -10, 40, 40));
    assert_eq!(surf.rgba(-10, -5)[3], 1.0);
    assert_eq!(surf.rgba(30, 30)[3], 1.0);
}

#[test]
fn merging_layers_too_far_apart_is_refused_without_change() {
    let mut s = session();
    let mut ids = Vec::new();
    for area in [photocraft_geom::Rect::new(0, 0, 4, 4), photocraft_geom::Rect::new(900_000, 1_200, 900_004, 1_204)] {
        let id = photocraft_doc::LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
        s.edit("Paint", |doc, _| {
            doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(area, &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        ids.push(id);
    }
    s.execute("layer.select", json!({"layer": ids[0].0})).unwrap();
    s.execute("layer.select", json!({"layer": ids[1].0, "mode": "add"})).unwrap();
    let before = s.active().unwrap().doc.clone();
    let history = s.active().unwrap().history.past_len();
    let error = s.execute("layer.mergeLayers", json!({})).unwrap_err().to_string();
    assert!(error.contains("not enough memory for merging layers"), "{error}");
    assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
    assert_eq!(s.active().unwrap().history.past_len(), history);
}

fn two_painted_layers(s: &mut Session, areas: [photocraft_geom::Rect; 2]) -> [photocraft_doc::LayerId; 2] {
    areas.map(|area| {
        let id = photocraft_doc::LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
        s.edit("Paint", |doc, _| {
            doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(area, &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        id
    })
}

#[test]
fn merge_down_of_layers_too_far_apart_is_refused_without_change() {
    let mut s = session();
    let ids = two_painted_layers(&mut s, [photocraft_geom::Rect::new(0, 0, 4, 4), photocraft_geom::Rect::new(900_000, 1_200, 900_004, 1_204)]);
    s.execute("layer.select", json!({"layer": ids[1].0})).unwrap();
    let before = s.active().unwrap().doc.clone();
    let history = s.active().unwrap().history.past_len();
    let error = s.execute("layer.mergeDown", json!({})).unwrap_err().to_string();
    assert!(error.contains("not enough memory for merging down"), "{error}");
    assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
    assert_eq!(s.active().unwrap().history.past_len(), history);
}

#[test]
fn merge_down_keeps_pixels_of_both_layers_including_off_canvas() {
    let mut s = session();
    let ids = two_painted_layers(&mut s, [photocraft_geom::Rect::new(-20, -10, -15, -5), photocraft_geom::Rect::new(15, 15, 40, 40)]);
    s.execute("layer.select", json!({"layer": ids[1].0})).unwrap();
    s.execute("layer.mergeDown", json!({})).unwrap();
    let st = s.active().unwrap();
    assert_eq!(st.active_layer, Some(ids[0]));
    assert!(st.doc.layer(ids[1]).is_none());
    let surf = st.doc.layer(ids[0]).unwrap().surface().unwrap();
    assert_eq!(surf.content_bounds(), photocraft_geom::Rect::new(-20, -10, 40, 40));
    assert_eq!(surf.rgba(-18, -8), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(surf.rgba(30, 30), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(surf.rgba(0, 0)[3], 0.0);
}

#[test]
fn merging_clipped_layers_keeps_the_image() {
    use photocraft_geom::Rect;
    for command in ["layer.mergeDown", "layer.mergeLayers"] {
        let mut s = session();
        let mut painted = |area: Rect, color: [f32; 4]| {
            let id = s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap();
            s.edit("Paint", |doc, _| {
                doc.layer_mut(photocraft_doc::LayerId(id)).unwrap().surface_mut().unwrap().fill_rect(area, &color);
                Ok(())
            })
            .unwrap();
            id
        };
        // Both clipped layers are wider than their base, and the upper one's shadow also falls on
        // the base below them, where neither has pixels.
        painted(Rect::new(4, 4, 16, 16), [1.0, 0.0, 0.0, 1.0]);
        let lower = painted(Rect::new(0, 0, 20, 10), [0.0, 1.0, 0.0, 1.0]);
        let upper = painted(Rect::new(10, 2, 20, 8), [0.0, 0.0, 1.0, 1.0]);
        for id in [lower, upper] {
            s.execute("layer.setProps", json!({"layer": id, "clipped": true})).unwrap();
        }
        s.execute("layer.layerStyle.globalLight", json!({"angle": 45})).unwrap();
        s.execute("layer.layerStyle.dropShadow", json!({"layer": upper, "distance": 5, "size": 2})).unwrap();
        s.execute("layer.select", json!({"layer": upper})).unwrap();
        if command == "layer.mergeLayers" {
            s.execute("layer.select", json!({"layer": lower, "mode": "add"})).unwrap();
        }
        let before = photocraft_compose::flatten(&s.active().unwrap().doc);
        s.execute(command, json!({})).unwrap();
        let after = photocraft_compose::flatten(&s.active().unwrap().doc);
        // The blended shadow is stored at the document's 8 bits.
        let worst = before.px.iter().flatten().zip(after.px.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst <= 1.0 / 255.0, "{command} changed the image by {worst}");
    }
}

#[test]
fn multiple_layers_align_to_active_selection() {
    let mut s = session();
    let mut ids = Vec::new();
    for x in [0, 8] {
        let id = s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap();
        s.execute("select.rect", json!({"x": x, "y": 0, "width": 4, "height": 4})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        ids.push(id);
    }
    s.execute("select.rect", json!({"x": 15, "y": 0, "width": 5, "height": 10})).unwrap();
    s.execute("layer.select", json!({"layer": ids[0]})).unwrap();
    s.execute("layer.select", json!({"layer": ids[1], "mode": "add"})).unwrap();
    s.execute("layer.align.leftEdges", json!({})).unwrap();
    for id in ids {
        assert_eq!(s.active().unwrap().doc.layer(photocraft_doc::LayerId(id)).unwrap().surface().unwrap().content_bounds().x0, 15);
    }
}

#[test]
fn smart_filter_masks_follow_canvas_geometry() {
    for (command, params, x, y) in [
        ("image.imageSize", json!({"width": 40, "height": 40, "resample": "nearest"}), 12, 10),
        ("image.canvasSize", json!({"width": 40, "height": 20, "anchor": "right", "extensionColor": "transparent"}), 25, 5),
        ("image.crop", json!({"x": 4, "y": 0, "width": 16, "height": 20}), 1, 5),
    ] {
        let mut s = session();
        s.execute("filter.convertForSmartFilters", json!({})).unwrap();
        s.edit("Filter mask", |doc, active| {
            let photocraft_doc::LayerContent::Smart(sm) = &mut doc.layer_mut(active.unwrap()).unwrap().content else { panic!("expected smart object") };
            let mut mask = photocraft_doc::LayerMask::hide_all();
            mask.surface.fill_rect(photocraft_geom::Rect::new(0, 0, 10, 20), &[1.0]);
            sm.filter_mask = Some(mask);
            Ok(())
        })
        .unwrap();
        s.execute(command, params).unwrap();
        let st = s.active().unwrap();
        let photocraft_doc::LayerContent::Smart(sm) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("expected smart object") };
        assert!(sm.filter_mask.as_ref().unwrap().surface.sample_channel(x, y, 0) > 0.9, "{command}");
    }
}

#[test]
fn curves_on_masks_use_gray_levels_in_lab_and_cmyk_documents() {
    for mode in ["lab", "cmyk"] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 20, "height": 20, "mode": mode})).unwrap();
        s.execute("layer.layerMask.revealAll", json!({})).unwrap();
        s.edit("Mask", |doc, active| {
            let bounds = doc.bounds();
            doc.layer_mut(active.unwrap()).unwrap().mask.as_mut().unwrap().surface.fill_rect(bounds, &[0.25]);
            Ok(())
        })
        .unwrap();
        s.execute("image.adjustments.curves", json!({"target": "mask", "points": [[0, 255], [255, 0]]})).unwrap();
        let st = s.active().unwrap();
        let mask = &st.doc.layer(st.active_layer.unwrap()).unwrap().mask.as_ref().unwrap().surface;
        assert!((mask.sample_channel(5, 5, 0) - 0.75).abs() < 0.02);
    }
}

#[test]
fn opacity_and_fill_reject_out_of_range_values_without_mutation() {
    let mut s = session();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("layer.setProps", json!({"opacity": 0.55, "fill": 0.4})).unwrap();
    let before = s.active().unwrap().doc.clone();
    let history = s.active().unwrap().history.past_len();
    for key in ["opacity", "fill"] {
        for value in [json!(55), json!(-0.1), json!("55"), json!(null)] {
            let error = s.execute("layer.setProps", json!({key: value})).unwrap_err().to_string();
            assert!(error.contains("0..1"), "{error}");
            assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
            assert_eq!(s.active().unwrap().history.past_len(), history);
        }
    }
}

#[test]
fn undo_restores_an_explicitly_empty_layer_target() {
    let mut s = session();
    s.execute("select.deselectLayers", json!({})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    let created = s.active().unwrap().active_layer;
    s.undo();
    let st = s.active().unwrap();
    assert!(st.active_layer.is_none());
    assert!(st.selected_layers.is_empty());
    assert!(st.layer_anchor.is_none());
    s.redo();
    assert_eq!(s.active().unwrap().active_layer, created);
}

#[test]
fn fibers_fills_an_empty_layer_within_the_selection() {
    let mut s = session();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("select.rect", json!({"x": 2, "y": 3, "width": 12, "height": 10})).unwrap();
    s.execute("filter.render.fibers", json!({"seed": 1})).unwrap();
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    assert_eq!(surf.content_bounds(), photocraft_geom::Rect::new(2, 3, 14, 13));
    assert!(surf.rgba(5, 5)[3] > 0.99);
    assert_eq!(surf.rgba(0, 0)[3], 0.0);
}

#[test]
fn failed_clear_allocation_keeps_pixels_and_history() {
    let mut s = session();
    let before = s.active().unwrap().doc.clone();
    let history = s.active().unwrap().history.past_len();
    crate::allocation::fail_next_for_test();
    assert!(s.execute("edit.clear", json!({})).unwrap_err().to_string().contains("not enough memory"));
    assert_eq!(s.active().unwrap().history.past_len(), history);
    assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
}

#[test]
fn default_grayscale_conversion_matches_dot_gain_twenty_percent() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 4, "height": 1, "background": "white"})).unwrap();
    s.edit("Paint", |doc, _| {
        let surf = doc.layers[0].surface_mut().unwrap();
        for (x, c) in [[64.0, 64.0, 64.0], [128.0, 128.0, 128.0], [192.0, 192.0, 192.0], [255.0, 0.0, 0.0]].into_iter().enumerate() {
            surf.fill_rect(photocraft_geom::Rect::new(x as i32, 0, x as i32 + 1, 1), &[c[0] / 255.0, c[1] / 255.0, c[2] / 255.0, 1.0]);
        }
        Ok(())
    })
    .unwrap();
    s.execute("image.mode.grayscale", json!({})).unwrap();
    let surf = s.active().unwrap().doc.layers[0].surface().unwrap();
    for (x, want) in [46.0, 105.0, 177.0, 107.0].into_iter().enumerate() {
        let got = surf.pixel(x as i32, 0)[0] * 255.0;
        assert!((got - want).abs() <= 1.5, "{x}: {got} vs {want}");
    }
}

#[test]
fn oversized_transform_preserves_layers_selection_and_history() {
    for selection in [false, true] {
        let mut s = session();
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        if selection {
            s.execute("select.all", json!({})).unwrap();
        }
        let before = s.active().unwrap().doc.clone();
        let history = s.active().unwrap().history.past_len();
        let params = json!({"matrix": [30000, 0, 0, 30000, 0, 0]});
        let error = s.execute("edit.transform", params.clone()).unwrap_err().to_string();
        assert!(error.contains("not enough memory for transforming pixels"), "{error}");
        assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
        assert_eq!(s.active().unwrap().history.past_len(), history);
        if selection {
            assert!(s.execute("select.transformSelection", params).unwrap_err().to_string().contains("transformed selection"));
            assert!(std::sync::Arc::ptr_eq(&before, &s.active().unwrap().doc));
        }
        if selection {
            s.execute("select.deselect", json!({})).unwrap();
        }
        s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 900000, -900000], "interpolation": "nearest"})).unwrap();
        let st = s.active().unwrap();
        assert_eq!(
            st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds(),
            photocraft_geom::Rect::new(900000, -900000, 900020, -899980)
        );
    }
}
