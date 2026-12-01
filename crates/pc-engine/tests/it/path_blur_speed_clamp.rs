//! Regression tests for issue #708: `filter.blurGallery.pathBlur` clamps the
//! scalar `speed`, but each entry of the documented `paths` array is
//! deserialized without a clamp. A huge finite speed saturates the
//! float-to-i32 cast in the halo and the `+ 1` overflows, which the dispatch
//! turns into an internal-error panic. The command must clamp like the scalar
//! path does and blur normally.

use photocraft_engine::Session;
use serde_json::json;

fn path_blur(speed: f64) -> Result<serde_json::Value, photocraft_engine::EngineError> {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 16, "height": 16, "background": "#808080"})).unwrap();
    s.execute("filter.blurGallery.pathBlur", json!({"paths": [{"points": [[0.2, 0.5], [0.8, 0.5]], "speed": speed}]}))
}

#[test]
fn path_blur_huge_entry_speed_does_not_panic() {
    // On main this comes back as a caught panic ("internal error" style)
    // from overflow in the halo radius. After the clamp it must succeed.
    let r = path_blur(1.0e20);
    assert!(r.is_ok(), "huge entry speed must clamp, got error: {r:?}");
}

#[test]
fn path_blur_negative_entry_speed_does_not_panic() {
    let r = path_blur(-1.0e20);
    assert!(r.is_ok(), "huge negative entry speed must clamp, got error: {r:?}");
}

fn row(s: &mut Session) -> Vec<Vec<f32>> {
    (0..16).map(|x| serde_json::from_value(s.execute("document.pixel", json!({"x": x, "y": 8})).unwrap()).unwrap()).collect()
}

#[test]
fn path_blur_normal_entry_speed_still_blurs() {
    // A vertical edge across the horizontal path: a working blur smears it.
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 16, "height": 16, "background": "#202020"})).unwrap();
    s.execute("select.rect", json!({"x": 8, "y": 0, "width": 8, "height": 16})).unwrap();
    s.execute("edit.fill", json!({"contents": "color", "color": "#e0e0e0"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    let before = row(&mut s);
    s.execute("filter.blurGallery.pathBlur", json!({"paths": [{"points": [[0.2, 0.5], [0.8, 0.5]], "speed": 120.0}]})).expect("in-range speed must succeed");
    assert_ne!(row(&mut s), before, "an in-range entry speed must blur the edge");
}
