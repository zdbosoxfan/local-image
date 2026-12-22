use std::time::Duration;

use egui::{Pos2, vec2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(40);

/// The crop tool on a demo photo cropped to `rect`.
fn crop_tool(rect: [f64; 4]) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.view = ViewMode::Detail;
    app.ui.right = RightPanel::Crop;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    request(&mut h, "engine.execute", json!({"command": "crop.set", "params": {"rect": rect}}));
    assert!(h.settle(T));
    h
}

fn request(h: &mut Headless, method: &str, params: Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{r}");
}

fn corner(h: &Headless, i: usize) -> Pos2 {
    let id = format!("cropHandle:{i}");
    h.app.widgets.iter().rev().find(|(w, _)| *w == id).expect("a corner handle").1.center()
}

/// Press at the first of `path` (screen points) and move through the others, button held.
fn drag(h: &mut Headless, path: &[Pos2]) {
    let img = h.app.image_rect.expect("the photo on screen");
    let events: Vec<Value> = path
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let kind = if i == 0 { "down" } else { "drag" };
            json!({"kind": kind, "x": (p.x - img.left()) / img.width(), "y": (p.y - img.top()) / img.height()})
        })
        .collect();
    request(h, "ui.pointer", json!({"events": events}));
}

fn angle(h: &Headless) -> f64 {
    let id = h.app.session.active().expect("a photo");
    h.app.session.develop_of(id).expect("its settings").crop.geometry.angle
}

/// The box turns by the pointer's travel about its own centre, not about the photo's.
#[test]
fn the_rotation_pivots_on_the_box_centre() {
    // well left of the photo's centre, so the two pivots cannot agree
    let mut h = crop_tool([0.05, 0.3, 0.45, 0.7]);
    let centre = corner(&h, 0).lerp(corner(&h, 2), 0.5);
    let radius = h.app.image_rect.expect("the photo on screen").width() * 0.3;
    let at = |deg: f32| centre + vec2(deg.to_radians().cos(), deg.to_radians().sin()) * radius;
    // the first move begins the gesture, so the turn is measured from there
    drag(&mut h, &[at(14.0), at(6.0), at(-25.0)]);
    // the straighten angle corrects the turn, so it comes out negated
    assert!((angle(&h) - 31.0).abs() < 0.01, "the pointer turned -31° about the box centre, the crop angle is {}", angle(&h));
}

/// Left of the box the pointer's angle wraps at ±180°: a drag past there turns the box by its short
/// travel, not by most of a circle the other way (which ends on a 45° stop).
#[test]
fn a_drag_past_the_left_of_the_box_turns_by_its_own_travel() {
    for (from, to) in [(0, 3), (3, 0)] {
        let mut h = crop_tool([0.25, 0.25, 0.75, 0.75]);
        let centre = corner(&h, 0).lerp(corner(&h, 2), 0.5);
        // left of the edge handle: outside the box, so this rotates rather than resizes
        let along = |t: f32| corner(&h, from).lerp(corner(&h, to), t) - vec2(20.0, 0.0);
        let (press, begin, end) = (along(0.4), along(0.45), along(0.6));
        let below_left = |p: Pos2| ((p.y - centre.y) / (centre.x - p.x)).atan().to_degrees();
        let want = f64::from(below_left(end) - below_left(begin));
        drag(&mut h, &[press, begin, end]);
        assert!((angle(&h) - want).abs() < 0.01, "from corner {from} towards {to}: {}°, the pointer turned {want}°", angle(&h));
    }
}
