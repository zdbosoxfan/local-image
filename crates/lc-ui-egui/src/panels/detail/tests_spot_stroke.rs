//! The Remove tool's brush stroke: points are recorded at a spacing, not one per frame.

use std::time::Duration;

use egui::pos2;
use serde_json::json;

use super::adds_point;
use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(40);

fn clone_tool() -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.view = ViewMode::Detail;
    app.ui.right = RightPanel::Remove;
    app.ui.tool = "clone".into();
    app.ui.remove_size = 0.04;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    assert!(h.settle(T));
    h
}

fn pointer(h: &mut Headless, kind: &str, x: f64, y: f64) {
    let r = h.request("ui.pointer", json!({"events": [{"kind": kind, "x": x, "y": y}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn spots(h: &Headless) -> Vec<lightcraft_develop::Spot> {
    h.app.session.develop_of(h.app.session.active().expect("active photo")).unwrap_or_default().spots.clone()
}

#[test]
fn a_brushed_stroke_stores_points_at_a_spacing_and_ignores_a_held_pointer() {
    let mut h = clone_tool();
    pointer(&mut h, "down", 0.3, 0.5);
    // 40 frames of 0.002 of the photo's width each, with a point every r/4 (0.01 of the long edge)
    for i in 1..=40 {
        pointer(&mut h, "drag", 0.3 + 0.002 * f64::from(i), 0.5);
    }
    // held still for a while: no point per frame
    for _ in 0..15 {
        pointer(&mut h, "drag", 0.38, 0.5);
    }
    pointer(&mut h, "up", 0.38, 0.5);
    let s = spots(&h);
    assert_eq!(s.len(), 1, "one spot");
    let p = &s[0].points;
    assert!((3..=12).contains(&p.len()), "a stroke of eight spacings is a handful of points, got {}", p.len());
    assert!((p[0].x - 0.3).abs() < 0.02, "starts where the button went down: {:?}", p[0]);
    // within r/8 of the release: 0.005 of the long edge, up to 0.0075 of the width of a 2:3 portrait photo
    let end = p[p.len() - 1];
    assert!((end.x - 0.38).abs() < 0.008 && (end.y - 0.5).abs() < 0.003, "reaches where the pointer was released: {end:?}");
}

#[test]
fn a_click_is_still_a_single_point_spot() {
    let mut h = clone_tool();
    pointer(&mut h, "down", 0.6, 0.4);
    pointer(&mut h, "up", 0.6, 0.4);
    let s = spots(&h);
    assert_eq!((s.len(), s[0].points.len()), (1, 1));
}

#[test]
fn a_stroke_adds_points_a_quarter_radius_apart() {
    let (last, r) = (pos2(100.0, 100.0), 40.0);
    let at = |dx: f32| pos2(100.0 + dx, 100.0);
    assert!(!adds_point(last, last, r, false), "stationary");
    assert!(!adds_point(last, at(9.0), r, false), "closer than r/4");
    assert!(adds_point(last, at(10.0), r, false));
    // a small brush still needs 2 points of movement
    assert!(!adds_point(last, at(1.5), 4.0, false));
    assert!(adds_point(last, at(2.0), 4.0, false));
    // the release reaches where the pointer is once it moved r/8
    assert!(!adds_point(last, at(4.9), r, true));
    assert!(adds_point(last, at(5.0), r, true));
    assert!(!adds_point(last, last, r, true));
}
