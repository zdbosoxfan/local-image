//! GPS in sidecars: a position set or cleared here is the sidecar's too; another app's stays.

use std::path::Path;

use serde_json::json;

use super::{only, temp_dir, write_png};
use crate::Session;

/// A position set in LightCraft is written to the sidecar as EXIF GPS in XMP; clearing it, or
/// undoing the edit that set it, removes it from the sidecar.
#[test]
fn a_position_set_here_is_written_to_the_sidecar_and_clearing_or_undoing_takes_it_out() {
    let src = temp_dir("geotag");
    let lib = temp_dir("geotag-lib");
    write_png(&src.join("g.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let sidecar = src.join("g.xmp");
    let gps_in = |p: &Path| std::fs::read_to_string(p).ok().and_then(|x| lightcraft_meta::parse_xmp(&x).ok()).and_then(|m| m.metadata.gps);
    s.execute("photo.setMeta", &json!({"gps": [-33.8568, 151.2153]})).unwrap();
    let g = gps_in(&sidecar).expect("GPS written to the sidecar");
    assert!((g.latitude + 33.8568).abs() < 1e-5 && (g.longitude - 151.2153).abs() < 1e-5, "{g:?}");
    s.execute("photo.setMeta", &json!({"gps": null})).unwrap();
    assert!(sidecar.is_file());
    assert!(gps_in(&sidecar).is_none(), "removed from the sidecar");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(gps_in(&sidecar).is_some_and(|g| (g.latitude + 33.8568).abs() < 1e-5), "undo writes it back");
    // undoing the edit that set it takes the position out of the sidecar again
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(id).unwrap().meta.gps.is_none());
    assert!(gps_in(&sidecar).is_none(), "an undone position leaves no GPS in the sidecar");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A photo whose position LightCraft never touched keeps another app's sidecar GPS when its
/// sidecar is rewritten; and photo ids are per library, so a position set in one library doesn't
/// make the same id's photo in the next one claim its sidecar's GPS.
#[test]
fn foreign_sidecar_gps_stays_for_photos_never_positioned_here() {
    let src_a = temp_dir("geotag-a");
    let src_b = temp_dir("geotag-b");
    let (lib_a, lib_b) = (temp_dir("geotag-lib-a"), temp_dir("geotag-lib-b"));
    write_png(&src_a.join("a.png"), 3);
    write_png(&src_b.join("b.png"), 4);
    let mut s = Session::new().with_fs();
    s.open_library(&lib_a, false).unwrap();
    s.execute("library.import", &json!({"paths": [src_a.to_string_lossy()]})).unwrap();
    let id_a = only(&s);
    s.execute("library.select", &json!({"ids": [id_a.0]})).unwrap();
    s.execute("photo.setMeta", &json!({"gps": [10.0, 20.0]})).unwrap();
    s.open_library(&lib_b, false).unwrap();
    s.execute("library.import", &json!({"paths": [src_b.to_string_lossy()]})).unwrap();
    let id_b = only(&s);
    assert_eq!(id_a, id_b, "the test needs the same id in both libraries");
    assert!(s.catalog.photo(id_b).unwrap().meta.gps.is_none());
    // another app put a position in the new photo's sidecar
    let foreign = lightcraft_meta::Metadata {
        gps: Some(lightcraft_meta::Gps { latitude: -33.8568, longitude: 151.2153, altitude: None }),
        ..Default::default()
    };
    let sidecar = src_b.join("b.xmp");
    std::fs::write(&sidecar, lightcraft_meta::write_xmp(&foreign, None)).unwrap();
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.execute("library.select", &json!({"ids": [id_b.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    let back = lightcraft_meta::parse_xmp(&std::fs::read_to_string(&sidecar).unwrap()).unwrap();
    assert_eq!(back.metadata.rating, Some(3), "the sidecar was written");
    let g = back.metadata.gps.expect("the other app's GPS stays");
    assert!((g.latitude + 33.8568).abs() < 1e-5, "{g:?}");
    for d in [src_a, src_b, lib_a, lib_b] {
        let _ = std::fs::remove_dir_all(d);
    }
}
