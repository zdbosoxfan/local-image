//! A Free Transform box turned by exactly 90° or 180° commits on whole pixels: the layer keeps its
//! size, with no extra empty row or column from float noise on the box corners.

use serde_json::json;

use super::{begin, commit, rotate_about_pivot, whole_if_noise};
use crate::PhotocraftApp;
use photocraft_geom::Rect;

/// An 800 × 600 document at `depth` with a red 300 × 200 pixel layer at 100,100.
fn app(depth: u32) -> PhotocraftApp {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 800, "height": 600, "depth": depth})).unwrap();
    app.sync_views();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(Rect::new(100, 100, 400, 300), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    app
}

#[test]
fn quarter_and_half_turns_commit_on_whole_pixels() {
    use std::f64::consts::{FRAC_PI_2, PI};
    for depth in [8, 16] {
        for (angle, expected) in [(FRAC_PI_2, Rect::new(150, 50, 350, 350)), (-FRAC_PI_2, Rect::new(150, 50, 350, 350)), (PI, Rect::new(100, 100, 400, 300))] {
            let mut app = app(depth);
            begin(&mut app, &egui::Context::default()).unwrap();
            rotate_about_pivot(&mut app, angle);
            commit(&mut app);
            let st = app.session.active().unwrap();
            let bounds = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds();
            assert_eq!(bounds, expected, "{depth} bit, {angle} rad");
        }
    }
}

#[test]
fn only_float_noise_is_rounded() {
    assert_eq!(whole_if_noise(150.0 - 1e-13), 150.0);
    assert_eq!(whole_if_noise(100.25), 100.25);
}
