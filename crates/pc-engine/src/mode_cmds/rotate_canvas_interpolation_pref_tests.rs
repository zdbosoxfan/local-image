//! Image Rotation › Arbitrary resamples with Preferences › General › Image Interpolation when the
//! `interpolation` param is absent; an explicit param still wins. A 400×300 white Background with a
//! green square (x 174..274, y 100..260) turns 30° clockwise. The square's left edge crosses row
//! y=230 at x≈218, inside the scanned window 205..236, and nothing else does: nearest leaves that
//! row pure white and pure green, bilinear and bicubic put soft pixels there.

use super::{Session, json};
use crate::prefs::Interpolation;

fn green_edge_doc() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 400, "height": 300, "depth": 8, "mode": "rgb", "background": "white"})).unwrap();
    s.execute("select.rect", json!({"x": 174, "y": 100, "width": 100, "height": 160, "antiAlias": false})).unwrap();
    s.execute("edit.fill", json!({"color": "#00ff00"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    s
}

/// The Background's pixels x0..x1 of row y, as 8-bit triples.
fn row(s: &Session, y: i32, x0: i32, x1: i32) -> Vec<[u8; 3]> {
    let surf = s.active().unwrap().doc.layers[0].surface().unwrap();
    (x0..x1)
        .map(|x| {
            let c = surf.rgba(x, y);
            [c[0], c[1], c[2]].map(|v| (v * 255.0).round() as u8)
        })
        .collect()
}

/// Every Background pixel, row-major.
fn snapshot(s: &Session) -> Vec<[u8; 3]> {
    let size = s.active().unwrap().doc.size;
    (0..size.height as i32).flat_map(|y| row(s, y, 0, size.width as i32)).collect()
}

fn is_white(p: &[u8; 3]) -> bool {
    p.iter().all(|v| *v >= 250)
}

fn is_green(p: &[u8; 3]) -> bool {
    p[0] <= 5 && p[1] >= 250 && p[2] <= 5
}

/// Pixels neither white nor green: soft (resampled) edge pixels.
fn soft(r: &[[u8; 3]]) -> usize {
    r.iter().filter(|p| !is_white(p) && !is_green(p)).count()
}

/// The edge row after a 30° turn with the preference set to `pref` and no `interpolation` param.
fn rotate_with_pref(pref: Interpolation) -> Vec<[u8; 3]> {
    let mut s = green_edge_doc();
    s.edit_prefs(|p| p.general.image_interpolation = pref);
    s.execute("image.rotation.arbitrary", json!({"angle": 30})).unwrap();
    row(&s, 230, 205, 236)
}

/// The edge row after a 30° turn with an explicit param on default preferences.
fn rotate_with_param(tag: &str) -> Vec<[u8; 3]> {
    let mut s = green_edge_doc();
    s.execute("image.rotation.arbitrary", json!({"angle": 30, "interpolation": tag})).unwrap();
    row(&s, 230, 205, 236)
}

#[test]
fn absent_param_uses_the_nearest_neighbor_preference() {
    let r = rotate_with_pref(Interpolation::Nearest);
    assert!(r.iter().any(is_white) && r.iter().any(is_green), "the edge must cross the scanned row: {r:?}");
    assert_eq!(soft(&r), 0, "Nearest Neighbor gives hard edges");
    assert_eq!(r, rotate_with_param("nearest"), "the preference acts as the `nearest` param does");
}

#[test]
fn absent_param_uses_the_bilinear_preference() {
    let r = rotate_with_pref(Interpolation::Bilinear);
    assert!(soft(&r) > 0, "Bilinear gives soft edges");
    assert_eq!(r, rotate_with_param("bilinear"), "the preference acts as the `bilinear` param does");
    assert_ne!(r, rotate_with_param("bicubic"), "the preference is not ignored");
}

#[test]
fn absent_param_with_any_other_preference_is_bicubic() {
    let bicubic = rotate_with_param("bicubic");
    assert!(soft(&bicubic) > 0, "Bicubic gives soft edges");
    for pref in
        [Interpolation::Bicubic, Interpolation::BicubicAutomatic, Interpolation::BicubicSmoother, Interpolation::BicubicSharper, Interpolation::PreserveDetails]
    {
        assert_eq!(rotate_with_pref(pref), bicubic, "{pref:?}");
    }
}

#[test]
fn explicit_interpolation_param_beats_the_preference() {
    let mut s = green_edge_doc();
    s.edit_prefs(|p| p.general.image_interpolation = Interpolation::Nearest);
    s.execute("image.rotation.arbitrary", json!({"angle": 30, "interpolation": "bicubic"})).unwrap();
    assert!(soft(&row(&s, 230, 205, 236)) > 0, "scripts and actions keep their param");

    let mut s = green_edge_doc();
    s.edit_prefs(|p| p.general.image_interpolation = Interpolation::Bicubic);
    s.execute("image.rotation.arbitrary", json!({"angle": 30, "interpolation": "nearest"})).unwrap();
    assert_eq!(soft(&row(&s, 230, 205, 236)), 0, "a `nearest` param still gives hard edges");
}

#[test]
fn rotated_crop_and_straighten_ignore_the_interpolation_preference() {
    for setup in ["crop", "straighten"] {
        let mut a = green_edge_doc();
        let mut b = green_edge_doc();
        b.edit_prefs(|p| p.general.image_interpolation = Interpolation::Nearest);
        for s in [&mut a, &mut b] {
            if setup == "crop" {
                s.execute("image.crop", json!({"x": 50, "y": 40, "width": 300, "height": 200, "angle": 30})).unwrap();
            } else {
                s.execute("image.analysis.rulerTool", json!({"start": [100.0, 250.0], "end": [300.0, 150.0]})).unwrap();
                s.execute("image.analysis.straightenLayer", json!({"crop": true})).unwrap();
            }
        }
        assert_eq!(snapshot(&a), snapshot(&b), "{setup} is bicubic with the preference set");
        assert!(soft(&snapshot(&a)) > 0, "{setup} keeps its soft (bicubic) edge");
    }
}
