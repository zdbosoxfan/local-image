use lightcraft_catalog::PhotoId;
use lightcraft_preview::ContentId;
use serde_json::json;

use crate::Session;
use crate::media::{ProbeInfo, content_key, refreshed_hash};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-import-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(seed: u8) -> Vec<u8> {
    let (w, h) = (40usize, 24usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 6) as u8, (i / w * 9) as u8, seed, 255]).collect();
    let img = li_raster::Rgba8 { width: w, height: h, data };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

fn probe(b3: &str) -> ProbeInfo {
    ProbeInfo { content_hash: Some(b3.into()), ..Default::default() }
}

#[test]
fn refresh_rules_keep_suffixes() {
    let b3 = ContentId::of(b"bytes").to_string();
    let other = ContentId::of(b"other bytes").to_string();
    // unchanged: the probe's own string, or the same identity with a suffix
    assert_eq!(refreshed_hash(Some(&b3), &probe(&b3)), Some(b3.clone()));
    assert_eq!(refreshed_hash(Some(&format!("{b3}:dup7")), &probe(&b3)), Some(format!("{b3}:dup7")));
    // changed files: the fresh identity
    assert_eq!(refreshed_hash(Some(&b3), &probe(&other)), Some(other.clone()));
    assert_eq!(refreshed_hash(Some(&format!("{b3}:dup7")), &probe(&other)), Some(other.clone()));
    assert_eq!(refreshed_hash(None, &probe(&b3)), Some(b3.clone()));
    // hosts' own strings: exact comparison
    assert_eq!(refreshed_hash(Some("abc"), &probe("changed")), Some("changed".into()));
    assert_eq!(refreshed_hash(Some("abc"), &ProbeInfo::default()), None);
}

/// Duplicates are caught by BLAKE3 (scan and import), Reload of an unchanged file keeps its
/// identity and link key, Find Missing finds a renamed file by content, and a real change on
/// disk gets a new identity.
#[test]
fn blake3_identity_finds_duplicates_reload_and_missing() {
    let dir = temp_dir("blake3");
    let (a, bytes) = (dir.join("a.png"), png(1));
    std::fs::write(&a, &bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let b3 = ContentId::of(&bytes).to_string();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash.as_deref(), Some(b3.as_str()), "new imports: BLAKE3");
    let links = content_key(s.catalog.photo(id).unwrap());
    assert_eq!(links, b3);

    // duplicates: Review Import and the import itself
    let b = dir.join("b.png");
    std::fs::write(&b, &bytes).unwrap();
    let c = crate::import::scan(&mut s, &[b.to_string_lossy().to_string()]);
    assert_eq!((c[0].duplicate.as_deref(), c[0].existing), (Some("content"), Some(id.0)), "{c:?}");
    let r = s.execute("library.import", &json!({"paths": [b.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"], json!([]), "{r}");
    assert_eq!((r["duplicates"][0]["reason"].as_str(), r["duplicates"][0]["existing"].as_u64()), (Some("content"), Some(id.0)), "{r}");

    // Reload of the unchanged file: nothing changes, links keep their key
    assert_eq!(s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap()["reloaded"], json!([]), "stable");
    assert_eq!(content_key(s.catalog.photo(id).unwrap()), links, "no link lost");
    assert_eq!(s.catalog.len(), 1);

    // Find Missing: a renamed file is found by content
    let moved = dir.join("moved");
    std::fs::create_dir_all(&moved).unwrap();
    std::fs::write(moved.join("renamed.png"), &bytes).unwrap();
    let lost = crate::cmd::missing::FindCandidate {
        id: PhotoId(id.0),
        path: dir.join("gone.png").to_string_lossy().into(),
        size: bytes.len() as u64,
        hash: Some(b3.clone()),
    };
    let plan = crate::cmd::missing::plan_find_missing(&[lost], &moved.to_string_lossy()).unwrap();
    assert_eq!(plan.found.first().map(|f| f.by), Some(crate::cmd::missing::MatchBy::Content), "{plan:?}");

    // a real change: a plain new identity
    let changed = png(2);
    std::fs::write(&a, &changed).unwrap();
    s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, Some(ContentId::of(&changed).to_string()));
    let _ = std::fs::remove_dir_all(&dir);
}
