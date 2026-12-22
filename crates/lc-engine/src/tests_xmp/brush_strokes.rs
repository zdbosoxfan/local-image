//! Brush strokes keep the way they cover (`by_stroke`) wherever a photo's settings go.

use lightcraft_develop::{BrushStroke, MaskShape};

use super::*;

/// The strokes of photo `id`'s first mask.
fn strokes(s: &Session, id: PhotoId) -> Vec<BrushStroke> {
    let d = s.develop_of(id).unwrap();
    let Some(MaskShape::Brush { strokes }) = d.masks.first().map(|m| &m.components[0].shape) else { return vec![] };
    strokes.clone()
}

fn library(dir: &Path, import: &Path) -> Session {
    let mut s = Session::new().with_fs();
    s.open_library(dir, false).unwrap();
    s.execute("library.import", &json!({"paths": [import.to_string_lossy()]})).unwrap();
    s
}

fn named(s: &Session, name: &str) -> PhotoId {
    s.catalog.photos().find(|p| p.file_name == name).unwrap().id
}

/// Painting on a mask with a stored stroke marks the new stroke only, and both stay as they are
/// through undo and redo, copy and paste, a preset, a virtual copy, a version, reopening the
/// library, and a sidecar read into another one.
#[test]
fn stored_and_new_strokes_stay_apart_wherever_the_settings_go() {
    let src = temp_dir("strokes-src");
    let (lib, other) = (temp_dir("strokes-lib"), temp_dir("strokes-other"));
    for (i, name) in ["a.png", "b.png", "c.png"].iter().enumerate() {
        write_png(&src.join(name), i as u8);
    }
    let mut s = library(&lib, &src);
    let [a, b, c] = ["a.png", "b.png", "c.png"].map(|n| named(&s, n));
    let select = |s: &mut Session, id: PhotoId| s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    select(&mut s, a);
    s.execute("mask.add", &json!({"kind": "brush"})).unwrap();
    let stored = json!({"kind": "brush", "strokes": [{"points": [{"x": 0.2, "y": 0.3}, {"x": 0.6, "y": 0.3}], "size": 0.05, "feather": 80.0,
                        "flow": 40.0, "density": 100.0, "erase": false, "auto_mask": false}]});
    let mask = s.active_mask.unwrap();
    s.execute("mask.update", &json!({"id": mask, "component": 0, "shape": stored})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"exposure": 1.0}})).unwrap();
    let before = strokes(&s, a);
    assert!(before.len() == 1 && !before[0].by_stroke);
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.6], [0.6, 0.6]], "flow": 40})).unwrap();
    let painted = strokes(&s, a);
    assert_eq!((painted[0].clone(), painted.len(), painted[1].by_stroke), (before[0].clone(), 2, true));

    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(strokes(&s, a), before);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(strokes(&s, a), painted);
    s.execute("version.create", &json!({})).unwrap();

    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    select(&mut s, b);
    s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(strokes(&s, b), painted, "pasted");
    select(&mut s, a);
    let preset = s.execute("preset.create", &json!({"name": "Strokes", "groups": ["masks"]})).unwrap()["id"].clone();
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    assert_eq!(strokes(&s, copy), painted, "virtual copy");
    select(&mut s, a);
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    select(&mut s, c);
    s.execute("preset.apply", &json!({"id": preset})).unwrap();
    assert_eq!(strokes(&s, c), painted, "preset");
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    for id in [a, b, c, copy] {
        assert_eq!(strokes(&s, id), painted, "photo {} reopened", id.0);
    }
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("mask.delete", &json!({"id": mask})).unwrap();
    assert!(strokes(&s, a).is_empty());
    s.execute("version.restore", &json!({"index": 0})).unwrap();
    assert_eq!(strokes(&s, a), painted, "version");
    drop(s);
    let s = library(&other, &src);
    assert_eq!(strokes(&s, named(&s, "a.png")), painted, "read from the sidecar");
    drop(s);
    for dir in [src, lib, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}
