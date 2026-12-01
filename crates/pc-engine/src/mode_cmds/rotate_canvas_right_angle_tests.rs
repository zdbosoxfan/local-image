//! Image Rotation › Arbitrary by a right angle turns pixels exactly, matching the dedicated
//! 90° and 180° commands at every depth, translucent pixels included.

use super::{Document, Session, json, rotate_doc};
use photocraft_algo::transform::Interp;
use photocraft_doc::Size;
use photocraft_geom::Rect;

const ARBITRARY: &str = "image.rotation.arbitrary";
const CW: &str = "image.imageRotation.90cw";
const CCW: &str = "image.imageRotation.90ccw";
const HALF: &str = "image.imageRotation.180";

fn session(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 400, "height": 300, "depth": depth, "background": "white"})).unwrap();
    s.execute("tools.setColors", json!({"background": "#ff00ff"})).unwrap();
    s.execute("layer.new.layer", json!({"name": "Top"})).unwrap();
    s.edit("Fixture", |doc, active| {
        let background = doc.layers[0].surface_mut().unwrap();
        let blue = photocraft_raster::from_rgba(&background.format(), [0.0, 0.0, 1.0, 1.0]);
        background.fill_rect(Rect::new(396, 297, 400, 300), &blue);
        let top = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let green = photocraft_raster::from_rgba(&top.format(), [0.0, 1.0, 0.0, 1.0]);
        top.fill_rect(Rect::new(175, 125, 225, 175), &green);
        let translucent = photocraft_raster::from_rgba(&top.format(), [0.15432, 0.891, 1.0, 0.63654]);
        top.fill_rect(Rect::new(175, 125, 182, 130), &translucent);
        Ok(())
    })
    .unwrap();
    s
}

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

#[test]
fn arbitrary_right_angles_match_the_dedicated_rotation_commands() {
    for depth in [8, 16, 32] {
        for (angle, direction, standard) in
            [(90, "cw", CW), (-90, "cw", CCW), (90, "ccw", CCW), (270, "cw", CCW), (180, "cw", HALF), (450, "cw", CW), (-450, "ccw", CW)]
        {
            let mut arbitrary = session(depth);
            let mut exact = session(depth);
            let params = json!({"angle": angle, "direction": direction});
            let steps = arbitrary.active().unwrap().history.past_len();
            let result = arbitrary.execute(ARBITRARY, params.clone()).unwrap();
            exact.execute(standard, json!({})).unwrap();

            let (actual, expected) = (doc(&arbitrary), doc(&exact));
            assert_eq!(result, json!({"width": expected.size.width, "height": expected.size.height}), "{depth} bpc {params}");
            assert_eq!(actual.size, if standard == HALF { Size::new(400, 300) } else { Size::new(300, 400) });
            assert_eq!(
                actual.layers[1].surface().unwrap().content_bounds(),
                if standard == HALF { Rect::new(175, 125, 225, 175) } else { Rect::new(125, 175, 175, 225) },
                "{depth} bpc {params}"
            );
            assert_eq!(actual.layers.len(), expected.layers.len());
            for (got, want) in actual.layers.iter().zip(&expected.layers) {
                let (got, want) = (got.surface().unwrap(), want.surface().unwrap());
                assert_eq!(got.content_bounds(), want.content_bounds(), "{depth} bpc {params}");
                assert!(got.read_region(actual.bounds()) == want.read_region(expected.bounds()), "pixel data differs at {depth} bpc for {params}");
            }
            if standard == HALF {
                assert_eq!(actual.layers[0].surface().unwrap().rgba(0, 0), [0.0, 0.0, 1.0, 1.0]);
            }
            let history = &arbitrary.active().unwrap().history;
            assert_eq!(history.past_len(), steps + 1);
            assert_eq!(history.undo_label(), Some("Rotate Canvas"));
        }
    }
}

#[test]
fn arbitrary_right_angle_clears_guides_and_selection_and_keeps_count_points() {
    let mut s = session(8);
    s.execute("view.newGuide", json!({"orientation": "vertical", "position": 20})).unwrap();
    s.execute("select.rect", json!({"x": 175, "y": 125, "width": 50, "height": 50})).unwrap();
    s.execute("count.add", json!({"x": 10, "y": 20})).unwrap();
    let before = doc(&s).clone();

    s.execute(ARBITRARY, json!({"angle": 90})).unwrap();
    assert!(doc(&s).selection.is_none());
    assert!(doc(&s).guides.horizontal.is_empty() && doc(&s).guides.vertical.is_empty());
    assert_eq!(doc(&s).measurement.count_groups.len(), before.measurement.count_groups.len());
    assert!(s.undo());
    assert_eq!(doc(&s).guides, before.guides);
    assert_eq!(doc(&s).selection, before.selection);
    assert_eq!(doc(&s).size, before.size);
}

#[test]
fn artboard_right_angle_keeps_the_resampling_path() {
    let mut arbitrary = session(8);
    let mut resampled = session(8);
    for s in [&mut arbitrary, &mut resampled] {
        s.execute("layer.new.artboard", json!({"rect": [0, 0, 100, 80]})).unwrap();
        assert!(doc(s).has_artboards());
    }
    arbitrary.execute(ARBITRARY, json!({"angle": 90})).unwrap();
    let bg = resampled.tools.background;
    resampled
        .edit("Rotate Canvas", |doc, _| {
            rotate_doc(doc, 90.0, Interp::Bicubic, bg)?;
            doc.selection = None;
            Ok(())
        })
        .unwrap();
    let (actual, legacy) = (doc(&arbitrary), doc(&resampled));
    assert_eq!(actual.size, legacy.size);
    let (actual_layers, legacy_layers) = (actual.walk(), legacy.walk());
    assert_eq!(actual_layers.len(), legacy_layers.len());
    for ((actual_path, _, actual), (legacy_path, _, legacy)) in actual_layers.into_iter().zip(legacy_layers) {
        assert_eq!(actual_path, legacy_path);
        assert_eq!(actual.artboard().map(|board| board.rect), legacy.artboard().map(|board| board.rect));
        assert!(actual.surface() == legacy.surface(), "the artboard path changed the pixels of {}", actual.name);
    }
}
