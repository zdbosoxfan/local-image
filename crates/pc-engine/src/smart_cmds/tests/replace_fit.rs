//! Replace Contents puts the new contents, and any warp, into the frame the old ones filled.

use super::*;
use crate::smart_cmds::replace_fit::contents_frame;
use photocraft_geom::warp::{BezierMesh, Warp, WarpStyle};
use photocraft_io::smart_map::{PlacedSpec, sold_bytes};

/// Artwork a PSD can embed but that has no decoder here.
const AI: &[u8] = b"%PDF-1.7\nillustrator artwork";
/// Where 20 × 10 px contents placed at (4, 6) stand in the document.
const FRAME: [[f64; 2]; 4] = [[4.0, 6.0], [24.0, 6.0], [24.0, 16.0], [4.0, 16.0]];

/// A document whose active layer "Topper" is a smart object with `.ai` contents. When `measured`,
/// its PSD placed layer records them as 20 × 10 px.
fn artwork_session(transform: Affine, measured: bool) -> (Session, LayerId) {
    let mut s = session(8);
    let mut sm = SmartObject::new(SmartSource::Embedded { file_name: "Logo.ai".into(), bytes: Arc::new(AI.to_vec()) }, transform, None);
    if measured {
        let spec =
            PlacedSpec { idnt: "contents", placed: "instance", transform, perspective: None, size: (20.0, 10.0), dpi: 72.0, warp: None, filter_fx: None };
        sm.psd_raw = Some(Arc::new(sold_bytes(None, &spec, &mut Vec::new())));
    }
    let layer = Layer::new("Topper", LayerContent::Smart(sm));
    let id = layer.id;
    s.edit("artwork", |doc, active| {
        doc.layers.push(layer);
        *active = Some(id);
        Ok(())
    })
    .unwrap();
    (s, id)
}

fn edit_smart(s: &mut Session, id: LayerId, f: impl FnOnce(&mut SmartObject)) {
    s.edit("setup", |doc, _| {
        f(smart_mut(doc, id)?);
        Ok(())
    })
    .unwrap();
}

/// Opens `doc` in a new session with its smart object active.
fn reopen(doc: Document) -> Session {
    let mut s = Session::new();
    s.add_document(doc, None);
    let id = s.active().unwrap().doc.walk().into_iter().find(|(_, _, l)| matches!(l.content, LayerContent::Smart(_))).unwrap().2.id;
    s.select_layer(id).unwrap();
    s
}

/// The active smart object's frame in the document, clockwise from its top-left corner.
fn corners(s: &Session) -> [[f64; 2]; 4] {
    let sm = active_smart(s);
    let [x0, y0, x1, y1] = contents_frame(&s.active().unwrap().doc, &sm).unwrap();
    let h = placement(&sm);
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| h.apply(x, y).into())
}

/// The corners and edge midpoints of the active smart object's warp box, warped and placed.
fn warped_outline(s: &Session) -> Vec<[f64; 2]> {
    let sm = active_smart(s);
    let w = sm.warp.as_ref().unwrap();
    let [x0, y0, x1, y1] = w.bounds;
    let (mx, my) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let h = placement(&sm);
    [(x0, y0), (mx, y0), (x1, y0), (x1, my), (x1, y1), (mx, y1), (x0, y1), (x0, my)]
        .into_iter()
        .map(|(x, y)| {
            let (u, v) = w.map(x, y);
            h.apply(u, v).into()
        })
        .collect()
}

fn assert_near(got: &[[f64; 2]], want: &[[f64; 2]], tolerance: f64) {
    let near = got.iter().flatten().zip(want.iter().flatten()).all(|(a, b)| (a - b).abs() < tolerance);
    assert!(got.len() == want.len() && near, "{got:?}, expected {want:?}");
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pcraft-replace-fit-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes an opaque `w` × `h` px PNG as `name` in `dir` and replaces the active contents with it.
fn replace(s: &mut Session, dir: &std::path::Path, name: &str, w: u32, h: u32) -> Value {
    let red = photocraft_color::Color::rgba(1.0, 0.0, 0.0, 1.0);
    let doc = Document::with_background(name, Size::new(w, h), ColorMode::Rgb, photocraft_color::SampleType::U8, red);
    let path = dir.join(name);
    std::fs::write(&path, photocraft_io::export(&doc, "png", &Default::default()).unwrap().bytes).unwrap();
    s.execute("layer.smartObjects.replaceContents", json!({"path": path.to_str().unwrap()})).unwrap()
}

#[test]
fn larger_contents_are_scaled_into_the_frame() {
    let dir = temp_dir("larger");
    let (mut s, _) = artwork_session(Affine::translate(4.0, 6.0), true);
    assert_eq!(corners(&s), FRAME);
    let r = replace(&mut s, &dir, "wide.png", 40, 20);
    assert_eq!(r["warnings"], json!([]));
    assert_eq!(active_smart(&s).transform.m, [0.5, 0.0, 0.0, 0.5, 4.0, 6.0]);
    assert_near(&corners(&s), &FRAME, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_rotated_and_skewed_frame_is_kept() {
    let dir = temp_dir("rotated");
    let (mut s, _) = artwork_session(Affine { m: [2.0, 0.5, -0.25, 1.5, 4.0, 6.0] }, true);
    let before = corners(&s);
    replace(&mut s, &dir, "wide.png", 40, 20);
    assert_near(&corners(&s), &before, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_perspective_frame_is_kept_and_stays_projective() {
    let dir = temp_dir("perspective");
    let (mut s, id) = artwork_session(Affine::translate(4.0, 6.0), true);
    edit_smart(&mut s, id, |sm| sm.perspective = Some([1.0, 0.0, 4.0, 0.25, 1.0, 6.0, 0.002, 0.0, 1.0]));
    let before = corners(&s);
    replace(&mut s, &dir, "wide.png", 40, 20);
    assert!(active_smart(&s).perspective.is_some());
    assert_near(&corners(&s), &before, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn contents_of_another_shape_are_stretched_and_reported() {
    let dir = temp_dir("shape");
    let (mut s, _) = artwork_session(Affine::translate(4.0, 6.0), true);
    let r = replace(&mut s, &dir, "square.png", 20, 20);
    assert_eq!(
        r["warnings"],
        json!(["layer \"Topper\": the new contents are 20 × 20 px and the frame they replace is 20 × 10 px, so they are stretched to fill the frame"])
    );
    assert_eq!(active_smart(&s).transform.m, [1.0, 0.0, 0.0, 0.5, 4.0, 6.0]);
    assert_near(&corners(&s), &FRAME, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn repeated_replacements_fill_the_same_frame() {
    let dir = temp_dir("chain");
    let (mut s, _) = artwork_session(Affine::translate(4.0, 6.0), true);
    for (name, w, h) in [("square.png", 20, 20), ("wide.png", 40, 20), ("same.png", 20, 10), ("tall.png", 10, 40)] {
        replace(&mut s, &dir, name, w, h);
        assert_near(&corners(&s), &FRAME, 1e-9);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_frame_survives_a_pcraft_save_and_reopen() {
    let dir = temp_dir("pcraft");
    let (mut s, _) = artwork_session(Affine::translate(4.0, 6.0), true);
    replace(&mut s, &dir, "square.png", 20, 20);
    let saved = encode_source(&s.active().unwrap().doc).unwrap();
    let mut s = reopen(decode_source("Topper.pcraft", &saved).unwrap());
    assert_near(&corners(&s), &FRAME, 1e-9);
    replace(&mut s, &dir, "wide.png", 40, 20);
    assert_near(&corners(&s), &FRAME, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_frame_survives_a_psd_save_and_reopen() {
    let dir = temp_dir("psd");
    let mut s = session(8);
    paint(&mut s);
    convert(&mut s);
    let original = corners(&s);
    assert_eq!(original, [[-6.0, 5.0], [40.0, 5.0], [40.0, 38.0], [-6.0, 38.0]]);
    replace(&mut s, &dir, "square.png", 8, 8);
    let saved = photocraft_io::export(&s.active().unwrap().doc, "psd", &Default::default()).unwrap().bytes;
    let mut s = reopen(photocraft_io::import("topper.psd", &saved).unwrap().document);
    assert_near(&corners(&s), &original, 0.5);
    replace(&mut s, &dir, "wide.png", 92, 66);
    assert_near(&corners(&s), &original, 0.5);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn contents_of_the_same_size_leave_the_placement_alone() {
    let dir = temp_dir("same");
    let placed_at = Affine { m: [0.1, 0.2, -0.3, 0.7, 4.0, 6.0] };
    let (mut s, _) = artwork_session(placed_at, true);
    let r = replace(&mut s, &dir, "same.png", 20, 10);
    assert_eq!(r["warnings"], json!([]));
    assert_eq!(active_smart(&s).transform, placed_at);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_frame_that_cannot_be_measured_keeps_the_transform_and_says_so() {
    let dir = temp_dir("unmeasured");
    let (mut s, _) = artwork_session(Affine::translate(4.0, 6.0), false);
    let r = replace(&mut s, &dir, "wide.png", 40, 20);
    assert_eq!(
        r["warnings"],
        json!(["layer \"Topper\": the frame of the replaced contents could not be measured, so its transform was kept: the new contents may not fit it"])
    );
    assert_eq!(active_smart(&s).transform, Affine::translate(4.0, 6.0));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_custom_warp_follows_the_new_contents() {
    let dir = temp_dir("warp-custom");
    let (mut s, id) = artwork_session(Affine::translate(4.0, 6.0), true);
    let bow = BezierMesh::fit(&|u, v| [20.0 * u, 10.0 * v + 6.0 * u * (1.0 - u)], vec![0.0, 0.5, 1.0], vec![0.0, 0.5, 1.0]);
    edit_smart(&mut s, id, |sm| sm.warp = Some(Warp::custom(bow, [0.0, 0.0, 20.0, 10.0])));
    let before = warped_outline(&s);
    let r = replace(&mut s, &dir, "wide.png", 40, 20);
    assert_eq!(r["warnings"], json!([]));
    let warp = active_smart(&s).warp.unwrap();
    assert_eq!((warp.style, warp.bounds), (WarpStyle::Custom, [0.0, 0.0, 40.0, 20.0]));
    assert_near(&warped_outline(&s), &before, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A warp made on part of the contents (its box is the painted area, not the whole source) keeps
/// covering that part.
#[test]
fn a_warp_over_part_of_the_contents_stays_on_that_part() {
    let dir = temp_dir("warp-part");
    let (mut s, id) = artwork_session(Affine::translate(4.0, 6.0), true);
    edit_smart(&mut s, id, |sm| sm.warp = Some(Warp::preset(WarpStyle::Arc, 50.0, [4.0, 2.0, 16.0, 8.0])));
    let before = warped_outline(&s);
    replace(&mut s, &dir, "wide.png", 40, 20);
    assert_eq!(active_smart(&s).warp.unwrap().bounds, [8.0, 4.0, 32.0, 16.0]);
    assert_near(&warped_outline(&s), &before, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_preset_warp_stays_a_preset_when_the_shape_matches() {
    let dir = temp_dir("warp-preset");
    let (mut s, id) = artwork_session(Affine::translate(4.0, 6.0), true);
    edit_smart(&mut s, id, |sm| sm.warp = Some(Warp::preset(WarpStyle::Arc, 50.0, [0.0, 0.0, 20.0, 10.0])));
    let before = warped_outline(&s);
    replace(&mut s, &dir, "wide.png", 40, 20);
    assert_eq!(active_smart(&s).warp.unwrap(), Warp::preset(WarpStyle::Arc, 50.0, [0.0, 0.0, 40.0, 20.0]));
    assert_near(&warped_outline(&s), &before, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// One bend percentage would measure the wrong axis after a stretch.
#[test]
fn a_preset_warp_becomes_a_mesh_when_the_contents_are_stretched() {
    let dir = temp_dir("warp-stretch");
    let (mut s, id) = artwork_session(Affine::translate(4.0, 6.0), true);
    edit_smart(&mut s, id, |sm| sm.warp = Some(Warp::preset(WarpStyle::Arc, 50.0, [0.0, 0.0, 20.0, 10.0])));
    let before = warped_outline(&s);
    replace(&mut s, &dir, "square.png", 20, 20);
    let warp = active_smart(&s).warp.unwrap();
    assert_eq!((warp.style, warp.bounds), (WarpStyle::Custom, [0.0, 0.0, 20.0, 20.0]));
    assert_near(&warped_outline(&s), &before, 1e-9);
    assert_near(&corners(&s), &FRAME, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ai_artwork_is_refused_with_a_way_forward() {
    let dir = temp_dir("refused");
    let path = dir.join("edited.ai");
    std::fs::write(&path, AI).unwrap();
    let (mut s, _) = artwork_session(Affine::translate(4.0, 6.0), true);
    let before = s.active().unwrap().doc.clone();
    let err = s.execute("layer.smartObjects.replaceContents", json!({"path": path.to_str().unwrap()})).unwrap_err().to_string();
    assert!(err.contains("replace the contents with a PNG, PSD or .pcraft file"), "{err}");
    assert!(!err.contains("unrecognized image format"), "{err}");
    assert_eq!(s.active().unwrap().doc, before);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_readable_file_named_like_artwork_still_replaces() {
    let dir = temp_dir("misnamed");
    let (mut s, _) = artwork_session(Affine::translate(4.0, 6.0), true);
    let r = replace(&mut s, &dir, "a-png.pdf", 40, 20);
    assert_eq!(r["warnings"], json!([]));
    assert_near(&corners(&s), &FRAME, 1e-9);
    std::fs::remove_dir_all(&dir).unwrap();
}
