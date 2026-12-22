//! Saving under an open Free Transform box: the file holds what the canvas shows.

use std::cell::RefCell;
use std::rc::Rc;

use photocraft_doc::{Document, LayerContent};
use serde_json::json;

use super::{begin, rotate_about_pivot};
use crate::PhotocraftApp;

/// The PSD files the app wrote.
type Written = Rc<RefCell<Vec<Vec<u8>>>>;

/// A reopened `smart.psd` holding a smart object made of a shape and a type layer, with its Free
/// Transform box open and turned by 25 degrees.
fn app_with_pending_rotation() -> (PhotocraftApp, Written) {
    let mut s = photocraft_engine::Session::new();
    s.execute("file.new", json!({"width": 96, "height": 64})).unwrap();
    let shape = s.execute("shape.create", json!({"kind": "rect", "rect": [8, 6, 45, 30], "fill": "#ae6325"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("type.create", json!({"text": "Hi", "size": 16, "x": 12, "y": 25})).unwrap();
    s.execute("layer.select", json!({"layer": shape, "mode": "add"})).unwrap();
    s.execute("layer.groupLayers", json!({})).unwrap();
    s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    s.execute("edit.transform", json!({"matrix": [1, 0, 0, 1, 12, 8]})).unwrap();
    let bytes = photocraft_io::export(&s.active().unwrap().doc, "psd", &Default::default()).unwrap().bytes;

    let written = Written::default();
    let capture = written.clone();
    let services = crate::Services {
        export: Some(std::sync::Arc::new(|doc, _, _| {
            photocraft_io::export(doc, "psd", &Default::default()).map(|out| (out.bytes, out.warnings)).map_err(|e| e.to_string())
        })),
        write: Some(Box::new(move |_, bytes| {
            capture.borrow_mut().push(bytes.to_vec());
            Ok(())
        })),
        ..Default::default()
    };
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
    let doc = photocraft_io::import("smart.psd", &bytes).unwrap().document;
    let layer = doc.layers.iter().find(|l| matches!(l.content, LayerContent::Smart(_))).unwrap().id;
    app.session.add_document(doc, Some("smart.psd".into()));
    app.sync_views();
    app.run("layer.select", json!({"layer": layer.0})).unwrap();
    begin(&mut app, &egui::Context::default()).unwrap();
    rotate_about_pivot(&mut app, 25_f64.to_radians());
    (app, written)
}

fn placement(doc: &Document) -> photocraft_geom::Affine {
    doc.layers
        .iter()
        .find_map(|l| match &l.content {
            LayerContent::Smart(sm) => Some(sm.transform),
            _ => None,
        })
        .unwrap()
}

#[test]
fn saving_a_reopened_smart_object_keeps_the_pending_rotation() {
    let (mut app, written) = app_with_pending_rotation();
    crate::menus::invoke(&mut app, &egui::Context::default(), "file.save", json!({})).unwrap();
    let writes = written.borrow();
    assert_eq!(writes.len(), 1);
    let after = placement(&photocraft_io::import("smart.psd", &writes[0]).unwrap().document);
    assert!((after.m[1] - 25_f64.to_radians().sin()).abs() < 1e-9, "{after:?}");
    assert!(app.ui.transform.is_none());
    assert!(!app.session.active().unwrap().is_dirty());
}

/// A script's authorization covers the save, not the transform: it is told to finish the box.
#[test]
fn automation_saves_are_refused_under_a_pending_transform() {
    let (mut app, written) = app_with_pending_rotation();
    let ctx = egui::Context::default();
    app.automation_input = true;
    for id in ["file.save", "file.saveAs", "file.saveACopy"] {
        let refused = crate::menus::invoke(&mut app, &ctx, id, json!({"path": "copy.psd"})).unwrap_err();
        assert_eq!(refused, "Commit or cancel the transform first", "{id}");
    }
    assert!(written.borrow().is_empty());
    assert!(app.ui.transform.is_some(), "the box stays open");
}
