//! Photo Merge through the command layer: synthetic brackets / panorama views on disk → merged
//! DNG next to the sources → imported, selected, Auto Settings / auto crop applied.

use serde_json::json;

use crate::Session;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-merge-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn import(s: &mut Session, paths: Vec<String>) -> Vec<u64> {
    let r = s.execute("library.import", &json!({"paths": paths})).unwrap();
    r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect()
}

#[test]
fn hdr_merge_command_creates_and_imports_a_dng() {
    let dir = temp_dir("hdr");
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(480, 320, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    assert_eq!(ids.len(), 3);
    // preview: rendered PNG, nothing added
    let png = dir.join("preview.png");
    let pv = s.execute("merge.hdr", &json!({"ids": ids, "deghost": "medium", "preview": true, "showOverlay": true, "previewPath": png})).unwrap();
    assert!(png.exists() && pv["previewSize"][0].as_u64().unwrap() > 100, "{pv}");
    assert_eq!(s.catalog.photos().count(), 3);
    let ev: Vec<f64> = pv["ev"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert!((ev[0] + 2.0).abs() < 0.1 && (ev[2] - 2.0).abs() < 0.1, "{ev:?}");
    // full merge
    let r = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": true, "stack": true})).unwrap();
    let path = r["path"].as_str().unwrap();
    assert!(path.ends_with("IMG_0-HDR.dng"), "{path}");
    let id = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!((p.width, p.height), (480, 320));
    assert_eq!(p.kind, lightcraft_catalog::MediaKind::Raw);
    assert_eq!(s.selection.active, Some(id));
    let d = s.develop_of(id).unwrap();
    assert!(d.light.exposure != 0.0 || d.light.highlights != 0.0, "auto settings applied");
    let img = s.render_now(id, 256, 256).unwrap();
    assert_eq!(img.image.width, 256);
    // Create Stack: the result tops a collapsed stack of its sources, so the grid shows the result
    let st = s.catalog.stack_of(id).expect("merge result stacked").clone();
    assert_eq!(st.top(), id);
    assert_eq!(st.photos[1..].iter().map(|p| p.0).collect::<Vec<_>>(), ids);
    assert!(st.collapsed);
    assert_eq!(s.visible_cloned(), vec![id]);
    // the second merge doesn't overwrite the first
    let r2 = s.execute("merge.hdr", &json!({"ids": ids, "autoSettings": false})).unwrap();
    assert!(r2["path"].as_str().unwrap().ends_with("IMG_0-HDR-2.dng"));
    let id2 = lightcraft_catalog::PhotoId(r2["id"].as_u64().unwrap());
    assert!(s.catalog.stack_of(id2).is_none(), "no stack without the option");
    // the type filter finds merge results (and only them)
    s.execute("library.filter", &json!({"merged": "hdr"})).unwrap();
    let found: std::collections::HashSet<_> = s.catalog.query(&s.filter, &Default::default()).into_iter().collect();
    assert_eq!(found, [id, id2].into_iter().collect());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session with a three-shot HDR bracket on disk imported: the folder, the session and the ids.
fn bracket_session(tag: &str) -> (std::path::PathBuf, Session, Vec<u64>) {
    let dir = temp_dir(tag);
    let mut paths = Vec::new();
    for (i, b) in lightcraft_merge::synth::bracket_dngs(240, 160, &[-2.0, 0.0, 2.0]).unwrap().into_iter().enumerate() {
        let p = dir.join(format!("IMG_{i}.dng"));
        std::fs::write(&p, b).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    (dir, s, ids)
}

#[test]
fn a_repeated_hdr_merge_reuses_its_result() {
    let (dir, mut s, ids) = bracket_session("hdr-repeat");
    let options = json!({"ids": ids, "autoSettings": true, "stack": true});
    let first = s.execute("merge.hdr", &options).unwrap();
    assert_eq!(first["reused"], false);
    let id = lightcraft_catalog::PhotoId(first["id"].as_u64().unwrap());
    let path = first["path"].as_str().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.73})).unwrap();
    let edited = s.develop_of(id).unwrap();
    let stack = s.catalog.stack_of(id).unwrap().clone();
    let undo = s.undo.len();
    let bytes = std::fs::read(path).unwrap();
    // with the file in place, and with it gone: the same bytes are written under its name again
    for gone in [false, true] {
        if gone {
            std::fs::remove_file(path).unwrap();
        }
        let again = s.execute("merge.hdr", &options).unwrap();
        assert_eq!((&again["id"], &again["path"], &again["reused"]), (&first["id"], &first["path"], &json!(true)), "gone: {gone}");
        assert_eq!(std::fs::read(path).unwrap(), bytes, "gone: {gone}");
        assert!(!dir.join("IMG_0-HDR-2.dng").exists(), "the repeat left a file no photo uses");
        assert_eq!(s.catalog.photos().count(), 4);
        assert_eq!(s.selection.active, Some(id));
        assert_eq!(s.undo.len(), undo, "nothing to undo");
        assert_eq!(s.develop_of(id).unwrap(), edited, "edits kept");
        assert_eq!(s.catalog.stack_of(id), Some(&stack));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_repeated_hdr_merge_refuses_a_changed_or_deleted_result() {
    let (dir, mut s, ids) = bracket_session("hdr-stale");
    let options = json!({"ids": ids, "autoSettings": false});
    let first = s.execute("merge.hdr", &options).unwrap();
    let id = lightcraft_catalog::PhotoId(first["id"].as_u64().unwrap());
    let path = first["path"].as_str().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.73})).unwrap();
    let edited = s.develop_of(id).unwrap();

    let changed = std::fs::read(dir.join("IMG_0.dng")).unwrap();
    std::fs::write(path, &changed).unwrap();
    for (delete, problem) in [(false, "missing or changed"), (true, "Recently Deleted")] {
        if delete {
            s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
        }
        let undo = s.undo.len();
        let error = s.execute("merge.hdr", &options).unwrap_err().to_string();
        assert!(error.contains(problem), "{error}");
        assert_eq!(std::fs::read(path).unwrap(), changed, "{problem}");
        assert!(!dir.join("IMG_0-HDR-2.dng").exists(), "the refused merge left a file");
        assert_eq!(s.undo.len(), undo);
        assert_eq!(s.develop_of(id).unwrap(), edited);
        assert_eq!(s.catalog.photo(id).unwrap().deleted, delete);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn panorama_command_with_auto_crop() {
    let dir = temp_dir("pano");
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(480, 360, 420.0, &[-25.0, 0.0, 25.0]).unwrap().into_iter().enumerate() {
        let img = v.to_srgb8();
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("P_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids = import(&mut s, paths);
    let r = s.execute("merge.panorama", &json!({"ids": ids, "projection": "cylindrical", "autoCrop": true, "autoSettings": false})).unwrap();
    assert_eq!(r["projection"], "cylindrical");
    assert_eq!(r["used"].as_array().unwrap().len(), 3);
    let id = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(p.width > 800 && p.height > 300, "{}×{}", p.width, p.height);
    let crop = s.develop_of(id).unwrap().crop.geometry.rect;
    assert!(crop.width() < 1.0 && crop.width() * crop.height() > 0.5, "{crop:?}");
    // too few photos
    assert!(s.execute("merge.panorama", &json!({"ids": [ids[0]]})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The middle position has no features and the two around it overlap: the result names its photos,
/// every exposure of a bracket included, in the preview as in the merge.
#[test]
fn panorama_reports_omitted_source_photos() {
    for bracket in [1, 2] {
        let dir = temp_dir(&format!("omitted-{bracket}"));
        let mut images = lightcraft_merge::synth::pano_views(400, 300, 350.0, &[-15.0, 15.0]).unwrap();
        images.insert(1, li_raster::RgbFrame::from_fn(400, 300, |_, _| [0.2; 3]));
        let mut paths = Vec::new();
        for (i, image) in images.iter().enumerate() {
            for exposure in 0..bracket {
                let img = image.map(|p| p.map(|v| v * (1.0 + exposure as f32 * 0.1))).to_srgb8();
                let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
                let path = dir.join(format!("position-{i}-exposure-{exposure}.png"));
                std::fs::write(&path, png).unwrap();
                paths.push(path.to_string_lossy().to_string());
            }
        }
        let mut s = Session::new().with_fs();
        let ids = import(&mut s, paths.clone());
        let [first, middle, last] = [0, 1, 2].map(|i| &ids[i * bracket..(i + 1) * bracket]);
        let cmd = if bracket == 1 { "merge.panorama" } else { "merge.hdrPanorama" };
        for preview in [true, false] {
            let r = s.execute(cmd, &json!({"ids": ids, "bracket": bracket, "align": false, "autoSettings": false, "preview": preview})).unwrap();
            assert_eq!(r["used"], json!([first, last].concat()), "{r}");
            let omitted: Vec<_> =
                middle.iter().zip(&paths[bracket..]).map(|(id, path)| json!({"id": id, "path": path, "reason": "notRegistered"})).collect();
            assert_eq!(r["omitted"], json!(omitted));
            let pairs: Vec<_> = r["pairs"].as_array().unwrap().iter().map(|p| (p["a"].clone(), p["b"].clone(), p["status"].clone())).collect();
            assert_eq!(
                pairs,
                [
                    (json!(first), json!(middle), json!("insufficientMatches")),
                    (json!(first), json!(last), json!("accepted")),
                    (json!(middle), json!(last), json!("insufficientMatches")),
                ]
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A cancelled merge stops reading photos: a preview dropped by a slider drag must not decode every
/// photo first.
#[test]
fn a_cancelled_merge_reads_no_photos() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = temp_dir("cancel-reads");
    let mut paths = Vec::new();
    for (i, v) in lightcraft_merge::synth::pano_views(120, 90, 100.0, &[-20.0, 0.0, 20.0]).unwrap().into_iter().enumerate() {
        let img = v.to_srgb8();
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let p = dir.join(format!("C_{i}.png"));
        std::fs::write(&p, png).unwrap();
        paths.push(p.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    let ids: Vec<_> = import(&mut s, paths).into_iter().map(lightcraft_catalog::PhotoId).collect();
    let (kind, finish) = crate::merge::parse("merge.panorama", &json!({})).unwrap();
    let mut job = s.plan_merge(kind, finish, &ids, true).unwrap();
    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let (inner, counter) = (job.read.clone(), reads.clone());
    job.read = std::sync::Arc::new(move |path: &str| {
        counter.fetch_add(1, Ordering::Relaxed);
        inner(path)
    });
    let calls = AtomicUsize::new(0);
    let r = job.run(&|_, _| calls.fetch_add(1, Ordering::Relaxed) == 0);
    assert_eq!(r.err().as_deref(), Some("cancelled"));
    assert_eq!(reads.load(Ordering::Relaxed), 0, "nothing is read once cancelled");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pixelshift_command_rejects_ordinary_bursts_without_writing_output() {
    let dir = temp_dir("pixelshift-invalid");
    let mut paths = Vec::new();
    for (i, bytes) in lightcraft_merge::synth::bracket_dngs(48, 32, &[0.0, 0.0, 0.0, 0.0]).unwrap().into_iter().enumerate() {
        let path = dir.join(format!("shot{i}.dng"));
        std::fs::write(&path, bytes).unwrap();
        paths.push(path.to_string_lossy().to_string());
    }
    let mut session = Session::new().with_fs();
    let ids = import(&mut session, paths);
    let error = session.execute("merge.pixelShift", &json!({"ids": ids})).unwrap_err();
    assert!(error.to_string().contains("Pixel Shift capture information"), "{error}");
    assert_eq!(session.catalog.photos().count(), 4);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pixelshift_memory_estimate_scales_with_sensor_and_rejects_overflow() {
    let four = crate::merge::pixelshift_memory_bytes(8000, 5320, 4).unwrap();
    let sixteen = crate::merge::pixelshift_memory_bytes(8000, 5320, 16).unwrap();
    assert!(sixteen > 2 * four);
    assert_eq!((crate::merge::pixelshift_memory_bytes(4000, 2660, 4).unwrap() - (8 << 20)) * 4, four - (8 << 20));
    assert!(crate::merge::pixelshift_memory_bytes(usize::MAX, usize::MAX, 16).is_err());
    assert!(crate::merge::pixelshift_memory_bytes(8000, 5320, 3).is_err());
}
