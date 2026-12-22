//! The capture time in sidecars: one edited here is the sidecar's too, undone as well.

use serde_json::json;

use super::{only, temp_dir, write_png};
use crate::Session;

/// Undoing Edit Capture Time on a photo that had no capture time takes the date out of the sidecar
/// again (the capture time is LightCraft's once edited, as an edited position is), so Read
/// Metadata from File doesn't bring the undone time back.
#[test]
fn undoing_edit_capture_time_takes_it_out_of_the_sidecar_with_auto_write_on() {
    let src = temp_dir("capture-time-undo");
    write_png(&src.join("scan.png"), 7);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: None }).unwrap();
    s.execute("photo.setCaptureTime", &json!({"ids": [id.0], "time": "1987-06-05T04:03:02"})).unwrap();
    let sidecar = src.join("scan.xmp");
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("1987-06-05"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().captured, None);
    let xmp = std::fs::read_to_string(&sidecar).unwrap();
    assert!(!xmp.contains("1987-06-05"), "the undone time left the sidecar: {xmp}");
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().captured, None, "not brought back by a re-read");
    let _ = std::fs::remove_dir_all(&src);
}
