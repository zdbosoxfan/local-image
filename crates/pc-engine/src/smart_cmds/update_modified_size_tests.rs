//! A linked file whose canvas changed size: where the updated smart object lands.

use std::path::PathBuf;

use super::*;

const UPDATE: &str = "layer.smartObjects.updateModifiedContent";
const UPDATE_ALL: &str = "layer.smartObjects.updateAllModifiedContent";
const BEFORE: Rect = Rect::new(150, 120, 250, 180);
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// A linked PNG in the temp folder, removed when the test ends.
struct SourceFile(PathBuf);

impl SourceFile {
    fn new(test: &str) -> Self {
        Self(std::env::temp_dir().join(format!("photocraft-linked-size-{}-{test}.png", std::process::id())))
    }

    /// Writes a synthetic image with this canvas and opaque pixel bounds.
    fn write(&self, size: Size, opaque: Rect, color: [f32; 4]) {
        let mut source = Document::new("source", size, ColorMode::Rgb, photocraft_color::SampleType::U8);
        let mut layer = Layer::raster("Pixels", source.pixel_format());
        layer.surface_mut().unwrap().fill_rect(opaque, &color);
        source.layers.push(layer);
        let png = photocraft_io::export(&source, "source.png", &Default::default()).unwrap();
        std::fs::write(&self.0, png.bytes).unwrap();
    }

    /// A 400 × 300 document with this file linked at its centre at `scale` percent.
    fn place(&self, scale: u32) -> (Session, LayerId) {
        let mut session = Session::new();
        session.execute("file.new", json!({"width": 400, "height": 300})).unwrap();
        let placed = session.execute("file.placeLinked", json!({"path": self.0, "center": [200, 150], "scale": scale})).unwrap();
        (session, LayerId(placed["layer"].as_u64().unwrap()))
    }
}

impl Drop for SourceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn object(session: &Session, id: LayerId) -> &SmartObject {
    smart(&session.active().unwrap().doc, id).unwrap()
}

fn cache(session: &Session, id: LayerId) -> &Surface {
    object(session, id).cache.as_ref().unwrap()
}

fn check_changed_size(command: &str, size: Size, expected: Rect) {
    let file = SourceFile::new(command);
    file.write(Size::new(100, 60), Rect::new(0, 0, 100, 60), RED);
    let (mut session, id) = file.place(100);
    assert_eq!(cache(&session, id).content_bounds(), BEFORE);
    let steps = session.active().unwrap().history.past_len();
    file.write(size, Rect::from_size(size), BLUE);
    let result = session.execute(command, if command == UPDATE { json!({"layer": id.0}) } else { json!({}) }).unwrap();
    if command == UPDATE {
        assert_eq!(result["layer"], id.0);
    } else {
        assert_eq!(result["updated"], json!([id.0]));
    }

    assert_eq!(cache(&session, id).content_bounds(), expected, "{command}");
    assert_eq!(cache(&session, id).rgba(200, 150), BLUE);
    assert_eq!(session.active().unwrap().history.past_len(), steps + 1);
    assert!(session.undo());
    assert_eq!(cache(&session, id).content_bounds(), BEFORE);
    assert_eq!(cache(&session, id).rgba(200, 150), RED);
}

#[test]
fn update_modified_content_centres_a_smaller_source() {
    check_changed_size(UPDATE, Size::new(80, 80), Rect::new(160, 110, 240, 190));
}

#[test]
fn update_all_centres_an_oversize_source_without_fitting_to_the_document() {
    check_changed_size(UPDATE_ALL, Size::new(1000, 800), Rect::new(-300, -250, 700, 550));
}

#[test]
fn same_size_update_keeps_placement_when_the_visible_bounds_change() {
    let file = SourceFile::new("same-size");
    let size = Size::new(100, 60);
    file.write(size, Rect::new(10, 10, 20, 20), RED);
    let (mut session, id) = file.place(100);
    let before = placement(object(&session, id)).0;
    file.write(size, Rect::new(30, 20, 50, 30), BLUE);
    session.execute(UPDATE, json!({"layer": id.0})).unwrap();
    assert_eq!(placement(object(&session, id)).0, before);
    assert_eq!(cache(&session, id).content_bounds(), Rect::new(180, 140, 200, 150));
}

#[test]
fn a_scaled_object_keeps_its_existing_transform_when_the_source_size_changes() {
    let file = SourceFile::new("scaled");
    file.write(Size::new(100, 60), Rect::new(0, 0, 100, 60), RED);
    let (mut session, id) = file.place(50);
    let before = placement(object(&session, id)).0;
    file.write(Size::new(80, 80), Rect::new(0, 0, 80, 80), BLUE);
    session.execute(UPDATE, json!({"layer": id.0})).unwrap();
    assert_eq!(placement(object(&session, id)).0, before);
    assert_eq!(cache(&session, id).rgba(200, 150), BLUE);
}

#[test]
fn saved_source_geometry_centres_an_odd_sized_replacement_after_reopen() {
    let file = SourceFile::new("reopened");
    let old = Size::new(100, 60);
    file.write(old, Rect::new(10, 10, 20, 20), RED);
    let (session, _) = file.place(100);
    let bundle = photocraft_format::save_to_bytes(&session.active().unwrap().doc, &Default::default()).unwrap();
    let reopened = photocraft_format::load_from_bytes(&bundle).unwrap();
    let mut session = Session::new();
    let id = reopened.layers.last().unwrap().id;
    session.add_document(reopened, None);

    let odd = Size::new(81, 79);
    assert_eq!(object(&session, id).source_size, Some(old));
    file.write(odd, Rect::from_size(odd), BLUE);
    session.execute(UPDATE, json!({"layer": id.0})).unwrap();
    assert_eq!(object(&session, id).source_size, Some(odd));
    assert_eq!(object(&session, id).transform.m, [1.0, 0.0, 0.0, 1.0, 159.5, 110.5]);
    assert_eq!(cache(&session, id).rgba(200, 150), BLUE);
}

#[test]
fn a_legacy_object_keeps_its_origin_until_a_successful_update_seeds_the_source_size() {
    let file = SourceFile::new("legacy");
    let old = Size::new(100, 60);
    file.write(old, Rect::from_size(old), RED);
    let (mut session, id) = file.place(100);
    session
        .edit("Clear source size", |doc, _| {
            smart_mut(doc, id)?.source_size = None;
            Ok(())
        })
        .unwrap();
    let first = Size::new(80, 80);
    file.write(first, Rect::from_size(first), BLUE);
    session.execute(UPDATE, json!({"layer": id.0})).unwrap();
    assert_eq!(object(&session, id).source_size, Some(first));
    assert_eq!(cache(&session, id).content_bounds(), Rect::new(150, 120, 230, 200));

    let second = Size::new(60, 60);
    file.write(second, Rect::from_size(second), GREEN);
    session.execute(UPDATE, json!({"layer": id.0})).unwrap();
    assert_eq!(cache(&session, id).content_bounds(), Rect::new(160, 130, 220, 190));
}

#[test]
fn an_unreadable_replacement_keeps_the_source_size_placement_and_pixels() {
    let file = SourceFile::new("unreadable");
    let old = Size::new(100, 60);
    file.write(old, Rect::from_size(old), RED);
    let (mut session, id) = file.place(100);
    let placed = object(&session, id).clone();
    let steps = session.active().unwrap().history.past_len();
    std::fs::write(&file.0, b"incomplete file").unwrap();
    assert!(session.execute(UPDATE, json!({"layer": id.0})).is_err());
    assert_eq!(object(&session, id), &placed);
    assert_eq!(session.active().unwrap().history.past_len(), steps);
}

#[test]
fn a_copy_that_embeds_its_source_keeps_link_size_only_on_the_original() {
    let file = SourceFile::new("copy");
    let size = Size::new(100, 60);
    file.write(size, Rect::from_size(size), RED);
    let (mut session, id) = file.place(100);
    let result = session.execute("layer.smartObjects.newSmartObjectViaCopy", json!({"layer": id.0})).unwrap();
    let copy = object(&session, LayerId(result["layer"].as_u64().unwrap()));
    assert!(matches!(copy.source, SmartSource::Embedded { .. }));
    assert_eq!(copy.source_size, None);
    assert_eq!(object(&session, id).source_size, Some(size));
}

#[test]
fn resetting_transform_records_the_size_it_rerendered_before_the_next_update() {
    let file = SourceFile::new("reset");
    let original = Size::new(100, 60);
    file.write(original, Rect::from_size(original), RED);
    let (mut session, id) = file.place(50);

    let changed = Size::new(80, 84);
    file.write(changed, Rect::from_size(changed), BLUE);
    session.execute("layer.smartObjects.resetTransform", json!({"layer": id.0})).unwrap();
    assert_eq!(object(&session, id).source_size, Some(changed));
    let bounds = cache(&session, id).content_bounds();
    let transform = object(&session, id).transform;

    session.execute(UPDATE, json!({"layer": id.0})).unwrap();
    assert_eq!(object(&session, id).transform, transform);
    assert_eq!(cache(&session, id).content_bounds(), bounds);
}
