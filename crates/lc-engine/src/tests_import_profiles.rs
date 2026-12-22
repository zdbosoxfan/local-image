//! Import of .cube LUTs as creative profiles: into the library or the session only, with the
//! inputs it can't use reported.

use std::path::PathBuf;

use serde_json::json;

use crate::Session;
use crate::tests_import::temp_dir;

/// LUT profiles: a .cube imports as a creative profile (into the library), renders differently
/// (Amount 0 = no change), is listed in the profile browser and comes back with the library.
#[test]
fn cube_luts_become_profiles() {
    let src = temp_dir("cubesrc");
    let lib = temp_dir("cubelib");
    // a warm look: red up, blue down
    let n = 9;
    let mut cube = String::from("TITLE \"Warm Test\"\nLUT_3D_SIZE 9\n");
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let f = |v: usize| v as f32 / (n - 1) as f32;
                cube.push_str(&format!("{} {} {}\n", (f(r) * 1.15).min(1.0), f(g), f(b) * 0.8));
            }
        }
    }
    std::fs::create_dir_all(src.join("Film Looks")).unwrap();
    std::fs::write(src.join("Film Looks/warm.cube"), &cube).unwrap();
    std::fs::write(src.join("Film Looks/broken.cube"), "LUT_3D_SIZE 4\n0 0 0\n").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((r["imported"].as_array().unwrap().len(), r["failed"].as_array().unwrap().len()), (1, 1), "{r}");
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    assert_eq!((r["imported"][0]["name"].as_str(), r["imported"][0]["group"].as_str()), (Some("Warm Test"), Some("Film Looks")));
    let menu = s.profile_menu();
    assert!(menu["groups"].as_array().unwrap().iter().any(|g| g["name"] == "Film Looks"), "{menu}");
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let base = s.render_now(photo, 48, 32).unwrap().image;
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    let warm = s.render_now(photo, 48, 32).unwrap().image;
    let mean = |img: &li_raster::Rgba8, k: usize| img.data.iter().map(|p| p[k] as f64).sum::<f64>() / img.data.len() as f64;
    assert!(
        mean(&warm, 0) > mean(&base, 0) && mean(&warm, 2) < mean(&base, 2),
        "warmer: R {} → {}, B {} → {}",
        mean(&base, 0),
        mean(&warm, 0),
        mean(&base, 2),
        mean(&warm, 2)
    );
    s.execute("develop.profile", &json!({"id": id, "amount": 0})).unwrap();
    assert_eq!(s.render_now(photo, 48, 32).unwrap().image.data, base.data, "Amount 0 = the photo as it was");
    s.execute("profile.favorite", &json!({"id": id})).unwrap();
    // the library keeps it, and its place in Favorites and Recent
    drop(s);
    lightcraft_pipeline::lut::unregister(&id);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.lut_profiles.iter().any(|p| p.id == id));
    assert_eq!(s.profile_favorites, [id.as_str()]);
    assert_eq!(s.profile_recent, [id.as_str()]);
    assert!(lightcraft_pipeline::lut::get(&id).is_some(), "registered again on open");
    s.execute("profile.deleteImported", &json!({"id": id})).unwrap();
    assert!(lightcraft_pipeline::lut::get(&id).is_none());
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A library moved to another folder keeps its imported LUTs: they are found in its own Profiles
/// folder and still render. A LUT whose file is gone is kept in the list but refused by
/// `develop.profile`, instead of rendering as no profile.
#[test]
fn cube_profiles_follow_a_moved_library() {
    let src = temp_dir("cubemovesrc");
    let old = temp_dir("cubemovelib");
    let new = old.with_extension("moved");
    let _ = std::fs::remove_dir_all(&new);
    let mut cube = String::from("TITLE \"Move Test\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                // red up, blue down
                cube.push_str(&format!("{} {g} {}\n", (r as f32 * 0.6 + 0.4), b as f32 * 0.25));
            }
        }
    }
    std::fs::create_dir_all(src.join("Move Looks")).unwrap();
    std::fs::write(src.join("Move Looks/move.cube"), &cube).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&old, true).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let photo = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    s.execute("develop.profile", &json!({"id": id, "amount": 100})).unwrap();
    s.persist().unwrap();
    s.close_library().unwrap();
    drop(s);
    // a new process: nothing registered until the library is opened
    lightcraft_pipeline::lut::unregister(&id);
    std::fs::rename(&old, &new).unwrap();

    let mut s = Session::new().with_fs();
    s.open_library(&new, false).unwrap();
    assert!(lightcraft_pipeline::lut::get(&id).is_some(), "the LUT is found in the moved library");
    let file = s.lut_profiles.iter().find(|p| p.id == id).map(|p| PathBuf::from(&p.file)).unwrap();
    assert!(file.starts_with(&new), "the saved path follows the library: {}", file.display());
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let looked = s.render_now(photo, 48, 32).unwrap().image;
    s.execute("develop.profile", &json!({"id": id, "amount": 0})).unwrap();
    let plain = s.render_now(photo, 48, 32).unwrap().image;
    assert_ne!(looked.data, plain.data, "the photo still renders with its LUT");
    s.close_library().unwrap();
    drop(s);

    // the copy is gone: the entry stays, but choosing it is refused rather than rendering as no profile
    lightcraft_pipeline::lut::unregister(&id);
    std::fs::remove_file(&file).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&new, false).unwrap();
    assert!(s.lut_profiles.iter().any(|p| p.id == id), "the entry is kept");
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    let err = s.execute("develop.profile", &json!({"id": id})).unwrap_err();
    assert!(err.to_string().contains("missing or damaged"), "{err}");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&new);
}

/// Profile import names every input it can't use in `failed` (a file that doesn't parse, a
/// corrupt zip, a FIFO) instead of dropping it or waiting on it, still reads a named file without
/// a LUT extension as .cube, and without a library on disk the imported LUT lives only in the
/// session: no copy is written to the temp folder.
#[test]
fn profile_import_reports_unusable_inputs_and_writes_no_temp_copy() {
    let src = temp_dir("cubebad");
    std::fs::create_dir_all(src.join("Looks")).unwrap();
    let mut cube = String::from("TITLE \"Session Only\"\nLUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{r} {g} {b}\n"));
            }
        }
    }
    std::fs::write(src.join("Looks/good.cube"), &cube).unwrap();
    std::fs::write(src.join("Looks/binary.cube"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
    std::fs::write(src.join("bundle.zip"), b"not a zip").unwrap();
    std::fs::write(src.join("look.txt"), &cube).unwrap();
    let mut s = Session::new().with_fs();
    let paths = [src.join("Looks"), src.join("bundle.zip"), src.join("look.txt")].map(|p| p.to_string_lossy().into_owned());
    let r = s.execute("profile.import", &json!({ "paths": paths })).unwrap();
    let mut failed: Vec<&str> = r["failed"].as_array().unwrap().iter().filter_map(|f| f[0].as_str()).collect();
    failed.sort_unstable();
    assert_eq!(failed, ["binary", "bundle"], "{r}");
    let ids: Vec<String> = r["imported"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids.len(), 2, "good.cube and look.txt: {r}");
    for id in &ids {
        assert!(lightcraft_pipeline::lut::get(id).is_some(), "usable in this session");
        let file = &s.lut_profiles.iter().find(|p| &p.id == id).unwrap().file;
        assert!(file.is_empty(), "no copy written without a library: {file}");
    }
    // (a test session holds the GPU test lock: the import below runs in its own)
    drop(s);
    #[cfg(unix)]
    {
        let fifo = src.join("pipe.cube");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let path = fifo.to_string_lossy().into_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let r = Session::new().with_fs().execute("profile.import", &json!({"paths": [path]}));
            tx.send(r.map(|r| r["failed"].clone()).map_err(|e| e.to_string()))
        });
        let failed = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("a FIFO is refused, not waited on").unwrap();
        assert_eq!(failed[0][0], "pipe", "{failed}");
    }
    for id in &ids {
        lightcraft_pipeline::lut::unregister(id);
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Importing a LUT that is already imported (same name, group and table) returns the profile
/// there is, with no second entry or copy, also from a file without a TITLE line named like the
/// title; a changed table under the same title is a new profile.
#[test]
fn cube_imported_twice_is_one_profile() {
    let src = temp_dir("cubetwice");
    let lib = temp_dir("cubetwicelib");
    let untitled = |red: f32| {
        let mut c = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    c.push_str(&format!("{} {g} {b}\n", r as f32 * red));
                }
            }
        }
        c
    };
    let cube = |red: f32| format!("TITLE \"Twice Test\"\n{}", untitled(red));
    std::fs::create_dir_all(src.join("Twice Looks")).unwrap();
    std::fs::write(src.join("Twice Looks/look.cube"), cube(1.0)).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, true).unwrap();
    let import = |s: &mut Session| s.execute("profile.import", &json!({"paths": [src.join("Twice Looks").to_string_lossy()]})).unwrap();
    let copies = || {
        std::fs::read_dir(lib.join("Profiles"))
            .unwrap()
            .filter(|e| e.as_ref().is_ok_and(|e| e.path().extension().is_some_and(|x| x == "cube")))
            .count()
    };
    let first = import(&mut s);
    let id = first["imported"][0]["id"].as_str().unwrap().to_string();
    let again = import(&mut s);
    assert_eq!(again["imported"][0]["id"], id.as_str(), "the profile there is: {again}");
    assert_eq!(again["imported"][0]["existing"], true, "{again}");
    // the same table in a file without a TITLE line, named like the title, in a folder of the same name
    let bare = src.join("bare/Twice Looks");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::write(bare.join("Twice Test.cube"), untitled(1.0)).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [bare.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"][0]["id"], id.as_str(), "the profile there is: {r}");
    assert_eq!(s.lut_profiles.len(), 1, "one entry: {:?}", s.lut_profiles);
    assert_eq!(copies(), 1, "one copy in Profiles/");
    // a different table under the same title and group is another profile
    std::fs::write(src.join("Twice Looks/look.cube"), cube(0.5)).unwrap();
    let changed = import(&mut s);
    let other = changed["imported"][0]["id"].as_str().unwrap().to_string();
    assert_ne!(other, id, "{changed}");
    assert_eq!((s.lut_profiles.len(), copies()), (2, 2));
    drop(s);
    lightcraft_pipeline::lut::unregister(&id);
    lightcraft_pipeline::lut::unregister(&other);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A library opened again in the same process after its LUT's copy is gone keeps the profile's
/// entry, but not the LUT that was loaded before.
#[test]
fn a_reopened_library_does_not_keep_a_lut_whose_file_is_gone() {
    let src = temp_dir("cubegone");
    let lib = temp_dir("cubegonelib");
    let cube = src.join("Gone Test.cube");
    std::fs::write(&cube, "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s.execute("profile.import", &json!({"paths": [cube.to_string_lossy()]})).unwrap();
    let id = r["imported"][0]["id"].as_str().unwrap().to_string();
    let file = s.lut_profiles.iter().find(|p| p.id == id).unwrap().file.clone();
    s.close_library().unwrap();
    drop(s);
    assert!(lightcraft_pipeline::lut::get(&id).is_some(), "still in the registry");
    std::fs::remove_file(&file).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.lut_profiles.iter().any(|p| p.id == id), "the entry is kept");
    assert!(lightcraft_pipeline::lut::get(&id).is_none(), "the LUT loaded before is not");
    drop(s);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}
