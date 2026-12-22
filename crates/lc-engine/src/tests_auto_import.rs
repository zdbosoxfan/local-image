//! Auto Import: settings that can't be saved, and copies the destination can't take.

use serde_json::json;

use crate::Session;
use crate::tests_import::{ids, temp_dir, write_png};

/// Settings that can't be saved are not used either: the next arrival is imported as saved.
#[test]
fn a_failed_auto_import_save_keeps_the_previous_settings_for_the_next_arrival() {
    let root = temp_dir("auto-settings-save");
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    write_png(&watch.join("arrival.png"), 3);
    let mut s = Session::new().with_fs();
    s.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    s.open_library(&lib, false).unwrap();
    let saved = s.execute("library.autoImport", &json!({"folder": watch, "copy": true, "album": "Tethered"})).unwrap();
    // a folder where the settings file goes: nothing can be written there
    let prefs = lib.join("prefs.json");
    std::fs::remove_file(&prefs).unwrap();
    std::fs::create_dir(&prefs).unwrap();
    let update = json!({"copy": false, "album": "Trips"});
    assert!(s.execute("library.autoImport", &update).is_err());
    std::fs::remove_dir(&prefs).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    let report = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(ids(&report, "imported"), 1, "{report}");
    assert!(s.catalog.albums().any(|a| a.name == "Tethered") && !s.catalog.albums().any(|a| a.name == "Trips"));
    assert!(lib.join("Originals").join("2026").join("2026-01-14").join("arrival.png").is_file(), "copied, as saved");
    assert_eq!(s.execute("library.autoImport", &json!({})).unwrap(), saved);
    assert_eq!(s.execute("library.autoImport", &update).unwrap()["album"], "Trips");
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}

/// A watched file whose copy fails is reported and copied by a later scan, whether the scan imports
/// it or its caller does; a file that can't be read as a photo is reported once.
#[test]
fn auto_import_reports_and_retries_only_the_files_it_could_not_place() {
    for worker in [false, true] {
        let root = temp_dir(if worker { "auto-placement-task" } else { "auto-placement" });
        let (lib, watch) = (root.join("Library"), root.join("Watch"));
        let file = watch.join("arrival.png");
        write_png(&file, 3);
        std::fs::write(watch.join("unreadable.png"), "not an image").unwrap();
        let mut s = Session::new().with_fs();
        s.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
        s.open_library(&lib, false).unwrap();
        s.execute("library.autoImport", &json!({"folder": watch, "copy": true})).unwrap();
        // a file where the year's folder goes: the copy has nowhere to go
        let blocked = lib.join("Originals").join("2026");
        std::fs::create_dir_all(lib.join("Originals")).unwrap();
        std::fs::write(&blocked, "occupied").unwrap();
        let scan = |s: &mut Session| {
            let r = s.execute("library.autoImportScan", &json!({"start": !worker})).unwrap();
            if let Some(params) = r.get("import") { s.execute("library.import", params).unwrap() } else { r }
        };
        assert_eq!(ids(&scan(&mut s), "imported"), 0);
        let first = scan(&mut s);
        let failed = first["failed"].as_array().unwrap();
        assert!(failed.iter().any(|entry| entry[0] == json!(file)), "{first}");
        assert!(failed.iter().any(|entry| entry[0] == json!(watch.join("unreadable.png"))), "{first}");
        assert!(file.is_file());
        std::fs::remove_file(&blocked).unwrap();
        let again = scan(&mut s);
        assert_eq!(ids(&again, "imported"), 1, "{again}");
        assert!(again["failed"].as_array().is_none_or(Vec::is_empty), "{again}");
        assert!(blocked.join("2026-01-14").join("arrival.png").is_file());
        assert!(s.execute("library.autoImportScan", &json!({"start": false})).unwrap().get("import").is_none());
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}
