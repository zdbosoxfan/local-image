//! Commands that expand a layer into dense buffers over its content bounds (or the canvas) refuse,
//! before allocating, when those buffers would pass the working budget: a few distant tiles in a
//! small document, or a huge empty canvas, would otherwise ask for terabytes. So do commands whose
//! new layer would fill a canvas past the budget for one layer.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use photocraft_doc::{LayerId, LayerMask};
use photocraft_geom::Rect;
use serde_json::json;

use crate::Session;

/// A small document whose active layer holds two 10 px blocks two billion pixels apart: two
/// stored tiles, trillions of pixels of content bounds.
fn sparse_session() -> (Session, LayerId) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    let id = LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
    let doc = Arc::make_mut(&mut s.active_mut().unwrap().doc);
    let surf = doc.layer_mut(id).unwrap().surface_mut().unwrap();
    let px = vec![1.0; surf.channels()];
    surf.fill_rect(Rect::new(0, 0, 10, 10), &px);
    surf.fill_rect(Rect::new(2_000_000_000, 2_000_000_000, 2_000_000_010, 2_000_000_010), &px);
    (s, id)
}

fn refused(s: &mut Session, cmd: &str, p: serde_json::Value) {
    let before = s.active().unwrap().doc.clone();
    let e = s.execute(cmd, p).unwrap_err().to_string();
    assert!(e.contains("working memory"), "{cmd}: {e}");
    assert!(Arc::ptr_eq(&before, &s.active().unwrap().doc), "{cmd} left the document as it was");
}

#[test]
fn apply_layer_mask_over_distant_tiles_is_refused() {
    let (mut s, id) = sparse_session();
    Arc::make_mut(&mut s.active_mut().unwrap().doc).layer_mut(id).unwrap().mask = Some(LayerMask::reveal_all());
    refused(&mut s, "layer.layerMask.apply", json!({"layer": id.0}));
}

#[test]
fn shadows_highlights_over_distant_tiles_is_refused() {
    let (mut s, id) = sparse_session();
    refused(&mut s, "image.adjustments.shadowsHighlights", json!({"layer": id.0}));
}

#[test]
fn multichannel_on_a_huge_empty_canvas_is_refused() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 40_000, "height": 30_000, "background": "transparent"})).unwrap();
    refused(&mut s, "image.mode.multichannel", json!({}));
}

/// A document of `mode` on the largest canvas, with two empty pixel layers; the upper one is active.
fn largest_canvas(mode: &str) -> (Session, [LayerId; 2]) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 300_000, "height": 300_000, "mode": mode, "background": "transparent"})).unwrap();
    let lower = s.active().unwrap().active_layer.unwrap();
    let upper = LayerId(s.execute("layer.new.layer", json!({})).unwrap()["layer"].as_u64().unwrap());
    (s, [lower, upper])
}

fn select_both(s: &mut Session, [lower, upper]: [LayerId; 2]) {
    s.execute("layer.select", json!({"layer": lower.0})).unwrap();
    s.execute("layer.select", json!({"layer": upper.0, "mode": "add"})).unwrap();
}

#[test]
fn whole_canvas_renders_refuse_the_largest_canvas() {
    for cmd in ["layer.flattenImage", "layer.mergeVisible", "layer.stampVisible", "layer.stampDown", "image.mode.indexedColor"] {
        refused(&mut largest_canvas("rgb").0, cmd, json!({}));
    }
    refused(&mut largest_canvas("gray").0, "image.mode.bitmap", json!({}));
    refused(&mut largest_canvas("rgb").0, "file.print", json!({"dryRun": true}));
    // Stamp Down with several layers selected stamps only those, as a new layer.
    let (mut s, ids) = largest_canvas("rgb");
    select_both(&mut s, ids);
    refused(&mut s, "layer.stampDown", json!({}));
}

#[test]
fn match_color_from_the_largest_canvas_is_refused() {
    let (mut s, [lower, _]) = largest_canvas("rgb");
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    refused(&mut s, "image.adjustments.matchColor", json!({"source": 0}));
    refused(&mut s, "image.adjustments.matchColor", json!({"source": 0, "sourceLayer": lower.0}));
}

/// 30000 px a side is within the compositor's render limit, but not at four floats a pixel.
#[test]
fn indexed_color_past_the_memory_budget_is_refused() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 30_000, "height": 30_000, "background": "transparent"})).unwrap();
    refused(&mut s, "image.mode.indexedColor", json!({}));
}

#[test]
fn small_layers_on_the_largest_canvas_still_merge() {
    for cmd in ["layer.mergeDown", "layer.mergeLayers"] {
        let (mut s, ids) = largest_canvas("rgb");
        for (id, x) in ids.into_iter().zip([10, 30]) {
            let doc = Arc::make_mut(&mut s.active_mut().unwrap().doc);
            doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(Rect::new(x, x, x + 10, x + 10), &[1.0; 4]);
        }
        if cmd == "layer.mergeLayers" {
            select_both(&mut s, ids);
        }
        s.execute(cmd, json!({})).unwrap();
        let st = s.active().unwrap();
        assert_eq!(st.doc.layers.len(), 1, "{cmd}");
        let merged = st.doc.layers[0].surface().unwrap();
        assert_eq!([merged.rgba(15, 15)[3], merged.rgba(25, 25)[3], merged.rgba(35, 35)[3]], [1.0, 0.0, 1.0], "{cmd}");
    }
}
