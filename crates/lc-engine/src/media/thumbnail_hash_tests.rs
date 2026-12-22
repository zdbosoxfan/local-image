use super::*;
use lightcraft_catalog::Op;

fn session() -> crate::Session {
    let mut s = crate::Session::new();
    let p = Photo::new(PhotoId(1), Source::File { path: "hash-fixture.jpg".into() }, "fixture.jpg", "JPEG", 6000, 4000, "2026-01-01");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s
}
#[test]
fn hashes_match_uncached_keys_and_are_not_recomputed_for_sizes_metadata_or_before() {
    let mut s = session();
    for edge in [256, 384, 512, 256] {
        let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
        let b = thumb_bucket(edge);
        // Independent original formula: never asks the new hash cache for expected values.
        let settings = p.develop.hash64();
        let content = Hasher128::new().str(&content_key(&p)).finish().0 as u64;
        let expected = settings
            ^ ((b as u64) << 40)
            ^ ((b as u64) << 20)
            ^ 1
            ^ p.id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ content.rotate_left(17)
            ^ crate::dcp_profiles::cache_key();
        let disk = Hasher128::new()
            .str(&content_key(&p))
            .u64(settings)
            .u64(b as u64)
            .u64(RENDER_CACHE_VERSION)
            .u64(crate::camera_profiles::cache_key())
            .finish();
        let job = s.thumb_job(p.id, edge).unwrap();
        assert_eq!(job.key, expected);
        assert_eq!(job.cache.unwrap().1, disk);
    }
    let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
    let view = Hasher128::new()
        .str(&content_key(&p))
        .str("view")
        .u64(p.develop.hash64())
        .u64(1)
        .u64(RENDER_CACHE_VERSION)
        .u64(crate::camera_profiles::cache_key())
        .finish();
    assert_eq!(s.loupe_job(p.id, 2560, 2560, true).unwrap().view_cache.unwrap().1, view);
    s.catalog.apply(Op::SetRating { id: PhotoId(1), rating: 4 }).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    s.render_job(PhotoId(1), 256, 256, true, true).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    assert_eq!(s.media.settings_hashes.computations, 1);
    let mut edit = DevelopSettings::default();
    edit.light.exposure = 1.0;
    let undo = s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    s.thumb_job(PhotoId(1), 384).unwrap();
    assert_eq!(s.media.settings_hashes.computations, 2);
    s.catalog.apply(undo).unwrap();
    s.thumb_job(PhotoId(1), 256).unwrap();
    assert_eq!(s.media.settings_hashes.computations, 3);
}
#[test]
fn hash_cache_is_bounded_weak_and_shared_settings_remain_independent() {
    let mut hashes = SettingsHashes::default();
    let shared = Arc::new(DevelopSettings::default());
    for id in 1..=SETTINGS_HASH_ENTRIES as u64 * 3 {
        assert_eq!(hashes.get(PhotoId(id), &shared), shared.hash64());
    }
    assert_eq!(hashes.entries.len(), SETTINGS_HASH_ENTRIES);
    assert_eq!(hashes.order.len(), SETTINGS_HASH_ENTRIES);
    assert_eq!(Arc::strong_count(&shared), 1);
    let mut edit = (*shared).clone();
    edit.light.exposure = 1.0;
    let edit = Arc::new(edit);
    let a = PhotoId(10000);
    let b = PhotoId(10001);
    let initial = hashes.get(a, &shared);
    assert_eq!(hashes.get(b, &shared), initial);
    assert_ne!(hashes.get(a, &edit), initial);
    assert_eq!(hashes.get(b, &shared), initial);
    let mut s = session();
    s.thumb_job(PhotoId(1), 256).unwrap();
    s.media.clear_sources();
    assert!(s.media.settings_hashes.entries.is_empty());
    assert!(s.media.settings_hashes.order.is_empty());
}
#[test]
fn source_from_before_content_reload_is_not_accepted() {
    let mut s = session();
    s.media.file_loader = Some(Arc::new(|_, _| Ok((RgbFrame::new(8, 8), SourceInfo::default()))));
    let old = s.thumb_job(PhotoId(1), 256).unwrap().run();
    assert!(old.loaded.is_some());
    s.catalog
        .apply(Op::SetContent {
            id: PhotoId(1),
            width: 6000,
            height: 4000,
            file_size: 99,
            content_hash: Some("replacement".into()),
            preview_only: None,
        })
        .unwrap();
    s.media.forget(PhotoId(1));
    s.accept(&old);
    assert_eq!(s.media.source_usage().0, 0);
}

/// A raw imported on the relative white balance scale (6500 / 0 meaning as shot) still looks as the
/// camera rendered it, whether or not its as-shot white has been read since: the numbers As Shot
/// stores don't change how it renders. The grid shows the camera's JPEG first.
#[test]
fn as_shot_on_the_old_relative_scale_keeps_the_camera_thumbnail() {
    for as_shot in [None, Some((3109.0, 2.0))] {
        let mut s = crate::Session::new();
        s.media.preview_loader =
            Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })));
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "IMG_1370.CR3".into() }, "IMG_1370.CR3", "CR3", 6000, 4000, "2026-10-01");
        raw.kind = MediaKind::Raw;
        raw.as_shot_wb = as_shot;
        raw.develop = Arc::new(DevelopSettings::for_raw(6500.0, 0.0));
        assert!(crate::import::has_import_look(&raw), "as-shot white {as_shot:?}");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw.clone()) }).unwrap();
        let job = s.thumb_job(PhotoId(1), 256).unwrap();
        assert!(s.quick_thumb_job(&job).is_some(), "as-shot white {as_shot:?}");
        let mut custom = (*raw.develop).clone();
        custom.wb.mode = lightcraft_develop::WbMode::Custom;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(custom), label: "wb".into(), edited: None }).unwrap();
        let job = s.thumb_job(PhotoId(1), 256).unwrap();
        assert!(s.quick_thumb_job(&job).is_none(), "a white balance of one's own is rendered");
    }
}
