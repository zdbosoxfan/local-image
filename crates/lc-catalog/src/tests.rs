use std::sync::Arc;

use lightcraft_develop::DevelopSettings;

use super::*;

fn photo(c: &mut Catalog, name: &str, date: &str) -> PhotoId {
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "JPEG", 6000, 4000, "2026-09-30T10:00:00");
    p.captured = Some(date.to_string());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

#[test]
fn apply_and_inverse_roundtrip() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01T10:00:00");
    let before = c.clone();
    let ops = vec![
        Op::SetRating { id: a, rating: 4 },
        Op::SetFlag { id: a, flag: Flag::Pick },
        Op::SetLabel { id: a, label: Some(ColorLabel::Red) },
        Op::SetDevelop {
            id: a,
            settings: Arc::new(DevelopSettings { treatment: lightcraft_develop::Treatment::Bw, ..Default::default() }),
            label: "B&W".into(),
            edited: Some("x".into()),
        },
    ];
    let mut invs = Vec::new();
    for op in ops {
        invs.push(c.apply(op).unwrap());
    }
    assert_eq!(c.photo(a).unwrap().rating, 4);
    for inv in invs.into_iter().rev() {
        c.apply(inv).unwrap();
    }
    assert_eq!(c.photos().collect::<Vec<_>>(), before.photos().collect::<Vec<_>>());
}

#[test]
fn invalid_ops_change_nothing() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01");
    let snap = c.to_snapshot();
    assert!(c.apply(Op::SetRating { id: a, rating: 9 }).is_err());
    assert!(c.apply(Op::SetRating { id: PhotoId(999), rating: 1 }).is_err());
    // batch with a failing op rolls back
    let r = c.apply(Op::Batch { ops: vec![Op::SetRating { id: a, rating: 2 }, Op::SetFlag { id: PhotoId(77), flag: Flag::Pick }] });
    assert!(r.is_err());
    assert_eq!(c.to_snapshot(), snap);
}

#[test]
fn albums_and_folders() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01");
    let f = c.alloc_album_id();
    c.apply(Op::AddAlbum {
        album: Album { id: f, name: "Trips".into(), parent: None, folder: true, photos: vec![], cover: None, smart: None, quick: false },
    })
    .unwrap();
    let al = c.alloc_album_id();
    c.apply(Op::AddAlbum {
        album: Album { id: al, name: "Alps".into(), parent: Some(f), folder: false, photos: vec![a], cover: None, smart: None, quick: false },
    })
    .unwrap();
    assert_eq!(c.albums_of(a), vec![al]);
    assert!(c.apply(Op::RemoveAlbum { id: f }).is_err(), "non-empty folder");
    assert!(c.apply(Op::SetAlbumPhotos { id: f, photos: vec![a] }).is_err(), "folders hold no photos");
    assert!(c.apply(Op::MoveAlbum { id: f, parent: Some(f) }).is_err());
    let del = c.delete_permanently_ops(a);
    let inv = c.apply(del).unwrap();
    assert!(c.photo(a).is_none() && c.album(al).unwrap().photos.is_empty());
    c.apply(inv).unwrap();
    assert!(c.photo(a).is_some() && c.album(al).unwrap().photos == vec![a]);
}

#[test]
fn deleting_several_photos_of_one_album_and_stack_permanently_leaves_nothing_dangling() {
    // Upstream LightCraft 0a474cc: per-photo op lists built against the unchanged catalog re-added the
    // first photo to the shared album and failed on the shared stack.
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01");
    let b = photo(&mut c, "b.jpg", "2026-04-02");
    let d = photo(&mut c, "d.jpg", "2026-04-03");
    let e = photo(&mut c, "e.jpg", "2026-04-04");
    let f = photo(&mut c, "f.jpg", "2026-04-05");
    let al = c.alloc_album_id();
    c.apply(Op::AddAlbum {
        album: Album { id: al, name: "Trip".into(), parent: None, folder: false, photos: vec![a, b, e], cover: None, smart: None, quick: false },
    })
    .unwrap();
    let st = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: st, photos: vec![a, b], collapsed: false } }).unwrap();
    let st2 = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: st2, photos: vec![d, e, f], collapsed: true } }).unwrap();
    let before = c.to_snapshot();
    // a duplicate id is harmless
    let inv = c.apply(c.delete_photos_permanently_ops(&[a, b, a])).unwrap();
    assert!(c.photo(a).is_none() && c.photo(b).is_none());
    assert_eq!(c.album(al).unwrap().photos, vec![e], "album keeps only the surviving photo");
    assert!(c.stack(st).is_none(), "the two-photo stack of deleted photos is gone");
    assert_eq!(c.stack(st2).unwrap().photos, vec![d, e, f], "an unrelated stack is untouched");
    c.apply(inv).unwrap();
    assert_eq!(c.to_snapshot(), before, "one undo restores photos, album and stack");
    // a three-photo stack loses two members at once: it dissolves instead of failing
    let inv = c.apply(c.delete_photos_permanently_ops(&[d, e])).unwrap();
    assert!(c.stack_of(f).is_none());
    assert!(c.stack(st2).is_none());
    assert_eq!(c.album(al).unwrap().photos, vec![a, b]);
    c.apply(inv).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

#[test]
fn filter_search_sort() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "beach.jpg", "2026-05-01T10:00:00");
    let b = photo(&mut c, "alps.jpg", "2026-04-01T10:00:00");
    let d = photo(&mut c, "city.jpg", "2025-12-24T10:00:00");
    c.apply(Op::SetRating { id: b, rating: 5 }).unwrap();
    c.apply(Op::SetFlag { id: d, flag: Flag::Reject }).unwrap();
    let mut m = c.photo(a).unwrap().meta.clone();
    m.keywords = vec!["ocean".into(), "summer".into()];
    m.iso = Some(1600);
    c.apply(Op::SetMeta { id: a, meta: Box::new(m) }).unwrap();

    let all = c.query(&Filter::default(), &Sort::default());
    assert_eq!(all, vec![a, b, d], "newest first");
    let asc = c.query(&Filter::default(), &Sort { key: SortKey::FileName, ascending: true, ..Default::default() });
    assert_eq!(asc, vec![b, a, d]);
    assert_eq!(c.query(&Filter { rating: 4, ..Default::default() }, &Sort::default()), vec![b]);
    assert_eq!(c.query(&Filter { flag: Some(Flag::Reject), ..Default::default() }, &Sort::default()), vec![d]);
    assert_eq!(c.query(&Filter { text: "summer".into(), ..Default::default() }, &Sort::default()), vec![a]);
    assert_eq!(c.query(&Filter { text: "iso:>800".into(), ..Default::default() }, &Sort::default()), vec![a]);
    assert_eq!(c.query(&Filter { text: "date:2025".into(), ..Default::default() }, &Sort::default()), vec![d]);
    assert_eq!(c.query(&Filter { date: Some("2026-04".into()), ..Default::default() }, &Sort::default()), vec![b]);
    c.apply(Op::SetDeleted { id: d, deleted: true, deleted_at: None }).unwrap();
    assert_eq!(c.query(&Filter::default(), &Sort::default()).len(), 2);
    assert_eq!(c.query(&Filter { deleted: true, ..Default::default() }, &Sort::default()), vec![d]);
    let g = c.date_groups();
    assert_eq!(g[0].year, "2026");
    assert_eq!(g[0].count, 2);
    assert_eq!(g[0].months.iter().map(|m| m.1).sum::<usize>(), 2);
    assert_eq!(g[0].days.iter().map(|d| d.1).sum::<usize>(), 2);
    assert!(g[0].days.iter().all(|(d, _)| d.len() == 10 && d.starts_with("2026")));
    assert!(g[0].days.windows(2).all(|w| w[0].0 > w[1].0), "newest first");
    assert_eq!(c.keywords(), vec![("ocean".to_string(), 1), ("summer".to_string(), 1)]);
}

/// `>=` and `<=` in a fielded token compare inclusively; they used to read the `=` as part of the
/// number, so `rating:>=3` or `iso:<=400` matched no photo.
#[test]
fn search_tokens_compare_inclusively() {
    let mut c = Catalog::new();
    let two = photo(&mut c, "two.jpg", "2026-05-01T10:00:00");
    let three = photo(&mut c, "three.jpg", "2026-05-02T10:00:00");
    let four = photo(&mut c, "four.jpg", "2026-05-03T10:00:00");
    for (id, rating, iso) in [(two, 2, 200), (three, 3, 400), (four, 4, 800)] {
        c.apply(Op::SetRating { id, rating }).unwrap();
        let mut m = c.photo(id).unwrap().meta.clone();
        m.iso = Some(iso);
        m.aperture = Some(2.8);
        c.apply(Op::SetMeta { id, meta: Box::new(m) }).unwrap();
    }
    let q = |t: &str| {
        let mut ids = c.query(&Filter { text: t.into(), ..Default::default() }, &Sort::default());
        ids.sort();
        ids
    };
    assert_eq!(q("rating:>=3"), vec![three, four]);
    assert_eq!(q("stars:<=3"), vec![two, three]);
    assert_eq!(q("iso:>=400"), vec![three, four]);
    assert_eq!(q("iso:<=400"), vec![two, three]);
    assert_eq!(q("f:>=2.8"), vec![two, three, four], "f32 field counts its own value");
    assert!(q("f:>=2.9").is_empty());
    assert_eq!(q("rating:>3"), vec![four], "strict comparisons are unchanged");
    assert_eq!(q("rating:=3"), vec![three]);
    assert_eq!(q("rating:3"), vec![three]);
    assert!(q("rating:>=").is_empty(), "an operator without a number matches nothing");
    assert!(q("rating:=>3").is_empty(), "not an operator");
}

#[test]
fn snapshot_and_log_replay() {
    let mut c = Catalog::new();
    let snap0 = c.to_snapshot();
    let mut log = String::new();
    let a = c.alloc_photo_id();
    let ops = vec![
        Op::AddPhoto { photo: Box::new(Photo::new(a, Source::File { path: "/x/a.jpg".into() }, "a.jpg", "JPEG", 10, 10, "t")) },
        Op::SetRating { id: a, rating: 3 },
        Op::SetFlag { id: a, flag: Flag::Pick },
    ];
    for op in ops {
        log.push_str(&Catalog::op_to_log_line(&op));
        c.apply(op).unwrap();
    }
    let mut r = Catalog::from_snapshot(&snap0).unwrap();
    // torn last line is tolerated
    let torn = format!("{log}{{\"op\":\"setRat");
    assert_eq!(r.replay(&torn).unwrap(), 3);
    assert_eq!(r.to_snapshot(), c.to_snapshot());
    assert!(Catalog::from_snapshot("{nope").is_err());
}

proptest::proptest! {
    #[test]
    fn random_ops_undo_to_start(ratings in proptest::collection::vec((0usize..3, 0u8..6, 0u8..3), 1..40)) {
        let mut c = Catalog::new();
        let ids: Vec<PhotoId> = (0..3).map(|i| photo(&mut c, &format!("p{i}.jpg"), "2026-01-01")).collect();
        let start = c.to_snapshot();
        let mut invs = Vec::new();
        for (i, r, f) in ratings {
            let op = if f == 0 { Op::SetRating { id: ids[i], rating: r } } else { Op::SetFlag { id: ids[i], flag: [Flag::None, Flag::Pick, Flag::Reject][f as usize] } };
            if let Ok(inv) = c.apply(op) { invs.push(inv); }
        }
        for inv in invs.into_iter().rev() { c.apply(inv).unwrap(); }
        proptest::prop_assert_eq!(c.to_snapshot(), start);
    }
}

#[test]
fn smart_albums_update_live() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01T10:00:00");
    let b = photo(&mut c, "b.jpg", "2026-05-02T10:00:00");
    let z = photo(&mut c, "z.jpg", "2025-12-31T10:00:00");
    let id = c.alloc_album_id();
    let rules = Filter { rating: 3, date_from: Some("2026-01-01".into()), date_to: Some("2026-04".into()), ..Default::default() };
    c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(rules)), ..Album::new(id, "Good spring") } }).unwrap();
    assert!(c.album_photos(id).is_empty());
    for p in [a, b, z] {
        c.apply(Op::SetRating { id: p, rating: 4 }).unwrap();
    }
    // b is after the range, z before it
    assert_eq!(c.album_photos(id), vec![a]);
    assert_eq!(c.album_count(id), 1);
    assert_eq!(c.albums_of(a), vec![id]);
    // via the album filter (what the grid uses)
    assert_eq!(c.query(&Filter { album: Some(id), ..Default::default() }, &Sort::default()), vec![a]);
    // deleted photos drop out
    c.apply(Op::SetDeleted { id: a, deleted: true, deleted_at: None }).unwrap();
    assert!(c.album_photos(id).is_empty());
    c.apply(Op::SetDeleted { id: a, deleted: false, deleted_at: None }).unwrap();
    // change the rules; inverse restores
    let inv = c.apply(Op::SetAlbumRules { id, rules: Box::new(Filter { rating: 4, rating_op: RatingOp::Exactly, ..Default::default() }) }).unwrap();
    assert_eq!(c.album_photos(id), vec![a, b, z]);
    c.apply(inv).unwrap();
    assert_eq!(c.album_photos(id), vec![a]);
    // smart albums hold no photos and can't nest smart rules
    assert!(c.apply(Op::SetAlbumPhotos { id, photos: vec![b] }).is_err());
    let id2 = c.alloc_album_id();
    let bad = Filter { album: Some(id), ..Default::default() };
    assert!(c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(bad)), ..Album::new(id2, "x") } }).is_err());
    assert!(c.apply(Op::SetAlbumRules { id, rules: Box::new(Filter { deleted: true, ..Default::default() }) }).is_err());
    // rules on a manual album are rejected
    let manual = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(manual, "m") }).unwrap();
    assert!(c.apply(Op::SetAlbumRules { id: manual, rules: Box::new(Filter::default()) }).is_err());
    // a smart album may narrow a manual album
    c.apply(Op::SetAlbumPhotos { id: manual, photos: vec![b, z] }).unwrap();
    c.apply(Op::SetAlbumRules { id, rules: Box::new(Filter { album: Some(manual), lens: Some(String::new()), ..Default::default() }) }).unwrap();
    assert_eq!(c.album_photos(id), vec![b, z]);
    // persisted in snapshots
    let back = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert_eq!(back.album_photos(id), vec![b, z]);
    assert!(Filter { rating: 3, keyword: Some("sea".into()), ..Default::default() }.describe().contains("rating ≥ 3, keyword sea"));
}

#[test]
fn capture_times_display_like_the_info_panel() {
    use crate::dates::display_time;
    assert_eq!(display_time("2022-03-30T10:11:11"), "March 30, 2022 at 10:11:11 AM");
    assert_eq!(display_time("2022-03-30T22:05:01.5-04:00"), "March 30, 2022 at 10:05:01 PM");
    assert_eq!(display_time("2022-01-02T00:00:00"), "January 2, 2022 at 12:00:00 AM");
    assert_eq!(display_time("2022-07-04"), "July 4, 2022");
    assert_eq!(display_time("someday"), "someday");
}

#[test]
fn folder_paths() {
    use crate::query::in_folder;
    assert!(in_folder("/a/b/c.jpg", "/a/b", false));
    assert!(in_folder("/a/b/c.jpg", "/a/b/", false));
    assert!(!in_folder("/a/b/x/c.jpg", "/a/b", false));
    assert!(in_folder("/a/b/x/c.jpg", "/a/b", true));
    assert!(!in_folder("/a/bc/d.jpg", "/a/b", true), "a sibling with the same prefix");
    assert!(in_folder("C:\\Pics\\a.jpg", "C:\\Pics", false));
}

#[test]
fn merge_results_are_recognised() {
    use crate::query::merged_kind;
    assert_eq!(merged_kind("IMG_1-HDR.dng"), Some("hdr"));
    assert_eq!(merged_kind("IMG_1-Pano.dng"), Some("panorama"));
    assert_eq!(merged_kind("IMG_1-HDR-Pano.dng"), Some("hdrPanorama"));
    assert_eq!(merged_kind("IMG_1-HDR-2.dng"), Some("hdr"), "a second merge of the same photo");
    assert_eq!(merged_kind("hdr.jpg"), None);
    assert_eq!(merged_kind("panorama.jpg"), None);
}

/// Preview-only raws (an undecodable raw variant shown from its embedded JPEG): the reason is
/// stored with the photo, old catalogs without it still load, and Reload's op sets / clears it
/// with an exact inverse that survives serialisation (the journal).
#[test]
fn preview_only_survives_serde_and_set_content_undo() {
    let mut c = Catalog::new();
    let a = c.alloc_photo_id();
    let mut p = Photo::new(a, Source::File { path: "/x/DSC_0001.NEF".into() }, "DSC_0001.NEF", "NEF", 6000, 4000, "2026-10-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.preview_only = Some("Nikon Huffman-compressed NEF".into());
    assert!(!p.develops_raw());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    // the catalog round-trips it
    let back: Catalog = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
    assert_eq!(back.photo(a).unwrap().preview_only.as_deref(), Some("Nikon Huffman-compressed NEF"));
    // an older catalog (no field) loads as decodable
    let mut v = serde_json::to_value(&c).unwrap();
    let photos = v["photos"].as_object_mut().unwrap();
    let ph = photos.values_mut().next().unwrap();
    ph.as_object_mut().unwrap().remove("preview_only").expect("serialised when set");
    let old: Catalog = serde_json::from_value(v).unwrap();
    assert_eq!(old.photo(a).unwrap().preview_only, None);
    assert!(old.photo(a).unwrap().develops_raw());
    // Reload: the file decodes now → cleared; undo (through the journal's JSON) restores it
    let op = Op::SetContent { id: a, width: 6016, height: 4000, file_size: 1, content_hash: None, preview_only: None };
    let inv = c.apply(op).unwrap();
    assert!(c.photo(a).unwrap().develops_raw());
    let inv: Op = serde_json::from_str(&serde_json::to_string(&inv).unwrap()).unwrap();
    c.apply(inv).unwrap();
    assert_eq!(c.photo(a).unwrap().preview_only.as_deref(), Some("Nikon Huffman-compressed NEF"));
    assert_eq!(c.photo(a).unwrap().width, 6000);
}

/// Equivalent spellings of one folder (separators, trailing or doubled separators, `.`/`..`,
/// drive-letter case, verbatim and UNC prefixes) share an identity; different folders don't.
#[test]
fn folder_identity_ignores_spelling() {
    use crate::query::{folder_key, folder_within};
    let same = |a: &str, b: &str| assert_eq!(folder_key(a), folder_key(b), "{a} vs {b}");
    let differ = |a: &str, b: &str| assert_ne!(folder_key(a), folder_key(b), "{a} vs {b}");
    for (a, b) in [
        ("D:/Example/Photos", "D:\\Example\\Photos"),
        ("D:/Example/Photos", "d:\\Example\\Photos\\"),
        ("D:\\Example/Photos", "D:/Example//Photos/."),
        ("D:/Example/Photos", "D:/Example/Other/../Photos"),
        ("D:/Example/Photos", "\\\\?\\D:\\Example\\Photos"),
        ("\\\\server\\share\\Photos", "//server/share/Photos/"),
        ("\\\\?\\UNC\\server\\share\\Photos", "//server/share/Photos"),
        ("/home/me/Photos", "/home/me/Photos/"),
        ("/home/me/Photos", "/home//me/./Photos"),
        ("/", "//"),
        ("C:\\", "c:/"),
    ] {
        same(a, b);
    }
    differ("D:/Example/Photos", "D:/Example/Photos2");
    differ("D:/Example/Photos", "E:/Example/Photos");
    differ("/home/me/Photos", "/home/me");
    assert_eq!(folder_key("/a/../../b"), "/b", "`..` stops at the root");
    assert!(folder_within("D:\\Example\\Photos\\2026", "D:/Example/Photos/"));
    assert!(folder_within("D:/Example/Photos", "d:\\Example\\Photos"));
    assert!(!folder_within("D:/Example/Photos2", "D:/Example/Photos"));
    assert!(folder_within("/a/b", "/"));
    assert!(folder_within("C:\\x", "c:\\"));
}

/// People come from named *face* regions: counted once per photo, case-insensitive, most photos
/// first; pets and unnamed faces are not people; the `person` filter and `person:` token match.
#[test]
fn people_from_named_face_regions() {
    use lightcraft_meta::{Rect, Region, RegionKind};
    let region = |name: Option<&str>, kind: RegionKind| Region {
        rect: Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 },
        kind,
        name: name.map(str::to_string),
        description: None,
        auto: false,
    };
    let mut c = Catalog::new();
    let mut add = |name: &str, regions: Vec<Region>| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "JPEG", 6000, 4000, "2026-09-30T10:00:00");
        p.meta.regions = regions;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let a = add(
        "a.jpg",
        vec![region(Some("Jane Doe"), RegionKind::Face), region(Some("jane doe"), RegionKind::Face), region(Some("Rex"), RegionKind::Pet)],
    );
    let b =
        add("b.jpg", vec![region(Some("JANE DOE"), RegionKind::Face), region(Some("John Roe"), RegionKind::Face), region(None, RegionKind::Face)]);
    let big = Rect { x0: 0.2, y0: 0.2, x1: 0.8, y1: 0.8 };
    let d = add("d.jpg", vec![Region { rect: big, ..region(Some("John Roe"), RegionKind::Face) }]);
    let e = add("e.jpg", vec![region(Some("Sam"), RegionKind::Face)]);
    add("f.jpg", vec![]);
    let people = c.people();
    let summary: Vec<(&str, usize)> = people.iter().map(|p| (p.name.as_str(), p.count)).collect();
    assert_eq!(summary, vec![("Jane Doe", 2), ("John Roe", 2), ("Sam", 1)], "once per photo, pets and unnamed faces left out");
    // the picture is the person's largest face; ties go to the lower photo id
    assert_eq!((people[0].photo, people[0].face), (a, Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 }));
    assert_eq!((people[1].photo, people[1].face), (d, big), "the larger face wins over an earlier, smaller one");

    let q = |f: Filter| c.query(&f, &Sort::default());
    assert_eq!(q(Filter { person: Some("jane doe".into()), ..Default::default() }).len(), 2);
    let mut got = q(Filter { person: Some("John Roe".into()), ..Default::default() });
    got.sort();
    assert_eq!(got, vec![b, d]);
    assert!(q(Filter { person: Some("Rex".into()), ..Default::default() }).is_empty(), "a pet is not a person");
    assert_eq!(q(Filter { text: "person:SAM".into(), ..Default::default() }), vec![e], "the search token finds a person, any case");
    assert!(q(Filter { person: Some("Jane Doe".into()), ..Default::default() }).contains(&a));

    // other filters narrow who is offered (so picking a person never ends in an empty grid); the
    // `person` filter itself does not
    c.apply(Op::SetRating { id: b, rating: 3 }).unwrap();
    let names = |f: Filter| c.people_in(&f).into_iter().map(|p| (p.name, p.count)).collect::<Vec<_>>();
    let rated = Filter { rating: 1, ..Default::default() };
    assert_eq!(
        names(rated.clone()),
        vec![("JANE DOE".to_string(), 1), ("John Roe".to_string(), 1)],
        "only the rated photo's people, counted within it, spelled as first seen there"
    );
    assert_eq!(
        names(Filter { person: Some("Sam".into()), ..rated }),
        names(Filter { rating: 1, ..Default::default() }),
        "the person filter is ignored"
    );
    assert_eq!(names(Filter { rating: 5, ..Default::default() }), vec![], "nobody in the filtered photos");
}

/// Most photos have no regions: the field is left out of the catalog JSON then, and a catalog written
/// before regions existed (no `regions` key) reads with none.
#[test]
fn empty_regions_are_not_serialized_and_default_when_missing() {
    let m = Meta { keywords: vec!["k".into()], ..Default::default() };
    let v = serde_json::to_value(&m).unwrap();
    assert!(v.get("regions").is_none(), "{v}");
    let back: Meta = serde_json::from_value(v).unwrap();
    assert!(back.regions.is_empty());
    let mut with = m.clone();
    with.regions.push(lightcraft_meta::Region {
        rect: lightcraft_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 },
        kind: lightcraft_meta::RegionKind::Face,
        name: Some("A".into()),
        description: None,
        auto: false,
    });
    let back: Meta = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
    assert_eq!(back, with);
}

// random sort: Given a seed, the order is a stable, reproducible shuffle of the matching photos

fn many(c: &mut Catalog, n: usize) -> Vec<PhotoId> {
    (0..n).map(|i| photo(c, &format!("p{i:03}.jpg"), &format!("2026-04-{:02}T10:00:00", i % 28 + 1))).collect()
}

fn random(seed: u64) -> Sort {
    Sort { key: SortKey::Random, seed, ..Default::default() }
}

#[test]
fn random_sort_is_a_reproducible_permutation() {
    let mut c = Catalog::new();
    let ids = many(&mut c, 50);
    let a = c.query(&Filter::default(), &random(7));
    assert_eq!(a, c.query(&Filter::default(), &random(7)), "same seed, same order");
    let mut sorted = a.clone();
    sorted.sort();
    let mut all = ids.clone();
    all.sort();
    assert_eq!(sorted, all, "every photo exactly once");
    assert_ne!(a, c.query(&Filter::default(), &random(8)), "another seed, another order");
    assert_ne!(a, c.query(&Filter::default(), &Sort::default()), "not just the date order");
}

#[test]
fn random_sort_keeps_the_relative_order_when_the_set_changes() {
    let mut c = Catalog::new();
    let ids = many(&mut c, 30);
    let before = c.query(&Filter::default(), &random(3));
    let added = photo(&mut c, "new.jpg", "2026-05-01T10:00:00");
    c.apply(Op::SetRating { id: ids[0], rating: 5 }).unwrap();
    let after: Vec<PhotoId> = c.query(&Filter::default(), &random(3)).into_iter().filter(|id| *id != added).collect();
    assert_eq!(after, before, "adding a photo or editing metadata must not reshuffle the others");
}

#[test]
fn random_sort_respects_the_filter_and_handles_tiny_sets() {
    let mut c = Catalog::new();
    assert!(c.query(&Filter::default(), &random(1)).is_empty());
    let ids = many(&mut c, 10);
    c.apply(Op::SetRating { id: ids[4], rating: 5 }).unwrap();
    assert_eq!(c.query(&Filter { rating: 5, ..Default::default() }, &random(1)), vec![ids[4]]);
}

#[test]
fn random_sort_direction_reverses_and_serde_defaults_hold() {
    let mut c = Catalog::new();
    many(&mut c, 20);
    let desc = c.query(&Filter::default(), &Sort { ascending: false, ..random(5) });
    let mut asc = c.query(&Filter::default(), &Sort { ascending: true, ..random(5) });
    asc.reverse();
    assert_eq!(desc, asc);
    // saved sorts from before the seed existed still load
    let old: Sort = serde_json::from_str(r#"{"key":"fileName","ascending":true}"#).unwrap();
    assert_eq!(old.seed, 0);
    assert_eq!(serde_json::from_str::<Sort>(r#"{"key":"random","seed":9}"#).unwrap(), Sort { key: SortKey::Random, seed: 9, ..Default::default() });
}

#[test]
fn random_sort_has_no_date_headers() {
    let mut c = Catalog::new();
    let ids = many(&mut c, 5);
    assert!(c.date_runs(&ids, SortKey::Random, GroupBy::Day).is_empty());
}

#[test]
fn person_rules_use_stable_ids_any_all_names_and_negative_ops() {
    let mut cat = Catalog::new();
    let id = cat.alloc_photo_id();
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "people.jpg", "JPEG", 100, 100, "2026-10-09");
    p.meta.person_ids = vec![7, 9];
    p.meta.regions.push(lightcraft_meta::Region {
        rect: lightcraft_meta::Rect::UNIT,
        kind: lightcraft_meta::RegionKind::Face,
        name: Some("Jane Doe".into()),
        description: None,
        auto: false,
    });
    let rule = |op: &str, value: serde_json::Value| Rule::Field { field: "person".into(), op: op.into(), value };
    assert!(rules::FIELDS.iter().any(|f| f.0 == "person"));
    for (op, value, expected) in [
        ("is", serde_json::json!([7, 11]), true),
        ("allOf", serde_json::json!([7, 9]), true),
        ("allOf", serde_json::json!([7, 11]), false),
        ("isNot", serde_json::json!(11), true),
        ("isNot", serde_json::json!(7), false),
        ("is", serde_json::json!("jane doe"), true),
        ("contains", serde_json::json!("Jane"), true),
        ("isNot", serde_json::json!("John"), true),
        ("isEmpty", serde_json::Value::Null, false),
    ] {
        assert_eq!(rule(op, value).matches(&p, &cat), expected, "{op}");
    }
    let old: Meta = serde_json::from_str("{}").unwrap();
    assert!(old.person_ids.is_empty());
    assert!(serde_json::to_value(old).unwrap().get("person_ids").is_none());
}

#[test]
fn people_filter_any_everyone_and_filter_defaults() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "jane.jpg", "2026-10-09");
    let b = photo(&mut c, "john.jpg", "2026-10-09");
    let both = photo(&mut c, "together.jpg", "2026-10-09");
    for (id, people) in [(a, vec![1]), (b, vec![2]), (both, vec![1, 2])] {
        let mut meta = c.photo(id).unwrap().meta.clone();
        meta.person_ids = people;
        c.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let mut f = Filter { person_ids: vec![1, 2], ..Default::default() };
    assert_eq!(c.query(&f, &Default::default()).len(), 3);
    f.people_everyone = true;
    assert_eq!(c.query(&f, &Default::default()), vec![both]);
    let old: Filter = serde_json::from_value(serde_json::json!({})).unwrap();
    assert!(old.person_ids.is_empty());
    assert!(!old.people_everyone);
    let saved = serde_json::to_value(&f).unwrap();
    let loaded: Filter = serde_json::from_value(saved).unwrap();
    assert_eq!(loaded, f);
}

#[test]
fn creator_snapshot_survives_inverse_ops_and_single_creator_defaults() {
    let mut catalog = Catalog::new();
    let id = photo(&mut catalog, "creators.jpg", "2026-01-01");
    let multiple = Meta { creator: "Ann; Bob".into(), creators: vec!["Ann".into(), "Bob".into()], ..Default::default() };
    catalog.apply(Op::SetMeta { id, meta: Box::new(multiple.clone()) }).unwrap();
    let reopened = Catalog::from_snapshot(&catalog.to_snapshot()).unwrap();
    assert_eq!(reopened.photo(id).unwrap().meta.creators, multiple.creators);
    let mut edited = multiple.clone();
    edited.creator = "Someone else".into(); // defensive SetMeta must discard this carried snapshot
    let undo = catalog.apply(Op::SetMeta { id, meta: Box::new(edited) }).unwrap();
    assert!(catalog.photo(id).unwrap().meta.creators.is_empty());
    let redo = catalog.apply(undo).unwrap();
    assert_eq!(catalog.photo(id).unwrap().meta, multiple);
    catalog.apply(redo).unwrap();
    assert!(catalog.photo(id).unwrap().meta.creators.is_empty());
    let mut back = catalog.photo(id).unwrap().meta.clone();
    back.creator = "Ann; Bob".into();
    catalog.apply(Op::SetMeta { id, meta: Box::new(back) }).unwrap();
    assert!(catalog.photo(id).unwrap().meta.creators.is_empty(), "old snapshot must not revive after edit-away/edit-back");
    let single: Meta = serde_json::from_value(serde_json::json!({"creator":"Ann; Bob"})).unwrap();
    assert_eq!(single.creator, "Ann; Bob");
    assert!(single.creators.is_empty());
    let serialized = serde_json::to_value(&single).unwrap();
    assert!(serialized.get("creators").is_none());
    let reopened: Meta = serde_json::from_value(serde_json::to_value(&multiple).unwrap()).unwrap();
    assert_eq!(reopened, multiple);
}

/// A long `only` list (Find Similar hits) is looked up as a set: it selects what scanning the
/// list does, with ids repeated, missing from the catalog or deleted, and with other rules.
#[test]
fn long_only_lists_select_what_a_scan_selects() {
    let mut c = Catalog::new();
    let ids: Vec<PhotoId> = (0..200).map(|i| photo(&mut c, &format!("{i}.jpg"), "2026-04-01T10:00:00")).collect();
    for (i, &id) in ids.iter().enumerate() {
        c.apply(Op::SetRating { id, rating: (i % 6) as u8 }).unwrap();
    }
    c.apply(Op::SetDeleted { id: ids[3], deleted: true, deleted_at: None }).unwrap();
    let mut only: Vec<PhotoId> = ids.iter().copied().step_by(3).collect();
    only.extend_from_within(..);
    only.push(PhotoId(999_999));
    let scan = |only: &[PhotoId]| -> Vec<PhotoId> {
        let mut v: Vec<PhotoId> = c.photos().filter(|p| !p.deleted && p.rating >= 3 && only.contains(&p.id)).map(|p| p.id).collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        v
    };
    let query = |only: &[PhotoId]| c.query(&Filter { only: only.to_vec(), rating: 3, ..Default::default() }, &Sort::default());
    assert!(only.len() > 16);
    assert_eq!(query(&only), scan(&only));
    assert!(!scan(&only).is_empty());
    assert_eq!(query(&only[..5]), scan(&only[..5]));
    assert!(query(&[PhotoId(999_999); 40]).is_empty());
}

/// A captured time that is not ASCII (another catalog's capture time is copied verbatim) is
/// left out of the date groups instead of panicking on a char boundary.
#[test]
fn date_groups_ignores_a_non_ascii_captured() {
    let mut c = Catalog::new();
    photo(&mut c, "ok.jpg", "2026-05-01T10:00:00");
    photo(&mut c, "bad.jpg", "日本語日本語");
    let g = c.date_groups();
    assert_eq!(g.len(), 1, "the one well-formed date still groups");
    assert_eq!((g[0].year.as_str(), g[0].count), ("2026", 1));
    assert_eq!(g[0].days.iter().map(|d| d.1).sum::<usize>(), 1);
}

/// A batch that succeeded inside a batch that fails is taken back by its inverse, which is a batch
/// too. When that inverse cannot go through as a whole (it puts the stack back before the photo the
/// stack holds), its ops are taken back one by one, so the photo is not lost with the stack.
#[test]
fn the_inverse_of_a_nested_batch_is_taken_back_op_by_op() {
    let mut c = Catalog::new();
    let ids = ["a.jpg", "b.jpg"].map(|name| photo(&mut c, name, "2026-01-01T10:00:00"));
    let stack = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: stack, photos: ids.to_vec(), collapsed: false } }).unwrap();
    let before = c.clone();
    // the inner batch goes through (the photo goes, then its stack); the outer one fails after it
    let inner = Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }] };
    c.apply(Op::Batch { ops: vec![inner, Op::SetRating { id: PhotoId(9_999), rating: 1 }] }).unwrap_err();
    assert_eq!(c.photos().collect::<Vec<_>>(), before.photos().collect::<Vec<_>>());
}

/// A Lightroom made in another language names its default colour labels in that language and keeps
/// those names in its sidecars (`Rot`, `Rouge`, `Roja`, `Rossa`), so they stand for the colours too;
/// a custom name still comes first, and a name no table has stays no label.
#[test]
fn lightroom_default_label_names_in_other_languages_stand_for_their_colours() {
    let mut c = Catalog::new();
    for (name, label) in [
        ("Rot", ColorLabel::Red),
        ("Jaune", ColorLabel::Yellow),
        ("Grün", ColorLabel::Green),
        ("Azul", ColorLabel::Blue),
        ("Púrpura", ColorLabel::Purple),
        ("Rossa", ColorLabel::Red),
        ("gialla", ColorLabel::Yellow),
        ("VIOLET", ColorLabel::Purple),
    ] {
        assert_eq!(c.label_from_name(name), Some(label), "{name}");
    }
    assert_eq!(c.label_from_name("Orange"), None);
    c.apply(Op::SetLabelName { label: ColorLabel::Blue, name: Some("Rot".into()) }).unwrap();
    assert_eq!(c.label_from_name("Rot"), Some(ColorLabel::Blue), "a custom name comes first");
}

/// A batch that fails, and whose rollback fails halfway, says so and hands out what is left of the rollback.
#[test]
fn a_batch_that_cannot_be_rolled_back_whole_hands_out_what_is_left_of_the_rollback() {
    let mut c = Catalog::new();
    let ids = ["a.jpg", "b.jpg"].map(|name| photo(&mut c, name, "2026-01-01T10:00:00"));
    let stack = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: stack, photos: ids.to_vec(), collapsed: false } }).unwrap();
    let before = c.to_snapshot();
    let missing = PhotoId(9_999);
    // the photo goes, then its stack, then an op fails: putting the stack back needs the photo, which comes later
    let torn = |fail: Op| Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }, fail] };
    let fail = Op::SetRating { id: missing, rating: 1 };

    let revision = c.revision;
    let e = c.apply(torn(fail.clone())).unwrap_err();
    assert_eq!(c.revision, revision + 1, "the catalog changed, so what is derived from its revision is out of date");
    let CatalogError::PartlyApplied { cause, remaining } = e else { panic!("expected a partly applied batch, got {e:?}") };
    assert_eq!(*cause, CatalogError::NoPhoto(missing));
    assert_ne!(c.to_snapshot(), before, "the rollback went only part of the way");
    // what is left finishes the rollback
    c.apply(*remaining).unwrap();
    assert_eq!(c.to_snapshot(), before);

    // a batch in a batch: what the inner one could not take back is taken back by the outer one's rollback, when it can
    let nested = Op::Batch { ops: vec![Op::SetRating { id: ids[1], rating: 5 }, torn(fail.clone())] };
    assert_eq!(c.apply(nested), Err(CatalogError::NoPhoto(missing)));
    assert_eq!(c.to_snapshot(), before);

    // an op that fails plainly is not partly applied
    assert_eq!(c.apply(fail), Err(CatalogError::NoPhoto(missing)));
    assert_eq!(c.to_snapshot(), before);
}
