use lightcraft_catalog::{Album, AlbumId, Catalog, Filter, Op, Photo, PhotoId, RuleSet, Source};

fn photo(id: u64, captured: &str, rating: u8) -> Op {
    let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
    p.captured = Some(captured.into());
    p.rating = rating;
    Op::AddPhoto { photo: Box::new(p) }
}

fn smart(id: u64, rules: serde_json::Value) -> Op {
    let mut a = Album::new(AlbumId(id), format!("smart {id}"));
    let rules: RuleSet = serde_json::from_value(rules).unwrap();
    a.smart = Some(Box::new(Filter { rule_set: Some(rules), ..Default::default() }));
    Op::AddAlbum { album: a }
}

/// The filter bar's pickers offer each spelling once, case variants together in a fixed order.
#[test]
fn filter_values_list_each_spelling_once() {
    let mut cat = Catalog::default();
    for (i, name) in ["a", "A", " ", "b", "a"].into_iter().enumerate() {
        let mut p = Photo::new(PhotoId(i as u64 + 1), Source::Demo { scene: 0 }, "p.jpg", "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.meta.camera = name.into();
        p.meta.lens = name.into();
        cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let v = super::Caches::default().filter_values(&cat);
    assert_eq!(v.cameras, ["A", "a", "b"]);
    assert_eq!(v.lenses, ["A", "a", "b"]);
}

/// [`super::Caches::album_counts`] of library `library` once the counts it started are done and taken.
fn counted_in(c: &mut super::Caches, cat: &Catalog, library: u64, now: &str) -> super::AlbumCountMap {
    let ctx = egui::Context::default();
    let t0 = std::time::Instant::now();
    loop {
        let shown = c.album_counts(cat, library, now, &ctx);
        if c.album_recount.is_none() {
            return shown;
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn counted(c: &mut super::Caches, cat: &Catalog, now: &str) -> super::AlbumCountMap {
    counted_in(c, cat, 0, now)
}

fn rated_at_least(rating: u8) -> Box<Filter> {
    let rules = serde_json::from_value(serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": rating}]})).unwrap();
    Box::new(Filter { rule_set: Some(rules), ..Default::default() })
}

/// Smart-album counts: unchanged frames reuse them; metadata and rule changes and (for
/// "in the last…" rules) the clock crossing into a new minute recompute them.
#[test]
fn smart_album_counts_are_cached_until_something_changes() {
    let mut cat = Catalog::default();
    let mut c = super::Caches::default();
    for (i, d) in ["2026-09-30T11:59:30", "2026-09-29T08:00:00", "2026-01-01T08:00:00"].iter().enumerate() {
        cat.apply(photo(i as u64 + 1, d, if i == 0 { 5 } else { 1 })).unwrap();
    }
    cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
    cat.apply(smart(11, serde_json::json!({"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}))).unwrap();
    let now = "2026-09-30T12:00:00";
    let n = counted(&mut c, &cat, now);
    assert_eq!((n[&AlbumId(10)], n[&AlbumId(11)]), (1, 1));
    assert_eq!(c.album_count_scans, 1);
    for _ in 0..10 {
        counted(&mut c, &cat, "2026-09-30T12:00:40");
    }
    assert_eq!(c.album_count_scans, 1, "unchanged frames in the same minute don't rescan");
    // metadata change
    cat.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
    assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 2);
    // rule change
    let rs: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 5}]})).unwrap();
    cat.apply(Op::SetAlbumRules { id: AlbumId(10), rules: Box::new(Filter { rule_set: Some(rs), ..Default::default() }) }).unwrap();
    assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 1);
    // an hour later the 11:59:30 photo has left "in the last hour", with no catalog change
    assert_eq!(counted(&mut c, &cat, "2026-09-30T13:00:10")[&AlbumId(11)], 0);
    assert_eq!(c.album_count_scans, 4);
    lightcraft_catalog::rules::set_now(None);
}

/// Without "in the last…" rules the clock never causes a rescan.
#[test]
fn absolute_rules_ignore_the_clock() {
    let mut cat = Catalog::default();
    let mut c = super::Caches::default();
    cat.apply(photo(1, "2026-09-30T11:59:30", 5)).unwrap();
    cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
    counted(&mut c, &cat, "2026-09-30T12:00:00");
    counted(&mut c, &cat, "2027-01-01T00:00:00");
    assert_eq!(c.album_count_scans, 1);
}

/// Counting takes seconds in a large library: it runs off the UI thread, and the sidebar keeps the counts it
/// showed until the new ones are ready.
#[test]
fn albums_are_counted_in_the_background_and_the_counts_shown_stay_meanwhile() {
    let mut cat = Catalog::default();
    let mut c = super::Caches::default();
    for i in 0..3u64 {
        cat.apply(photo(i + 1, "2026-09-30T11:00:00", if i == 0 { 5 } else { 1 })).unwrap();
    }
    cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
    let now = "2026-09-30T12:00:00";
    assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 1);
    cat.apply(Op::SetAlbumRules { id: AlbumId(10), rules: rated_at_least(1) }).unwrap();
    let ctx = egui::Context::default();
    assert_eq!(c.album_counts(&cat, 0, now, &ctx)[&AlbumId(10)], 1, "the frame after the change shows the counts it had");
    assert!(c.album_recount.is_some(), "and the albums are counted elsewhere");
    // done counting is said whether or not a frame has taken the count yet (a folded Albums section takes none)
    let t0 = std::time::Instant::now();
    while c.album_recount_running() {
        assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count ends");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // a photo rated meanwhile: that count is shown while the albums are counted again
    cat.apply(Op::SetRating { id: PhotoId(3), rating: 0 }).unwrap();
    assert_eq!(c.album_counts(&cat, 0, now, &ctx)[&AlbumId(10)], 3, "three photos rated at least 1");
    assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 2, "then one not");
    // the first time there is nothing to show yet: no count, rather than a wrong one
    let mut fresh = super::Caches::default();
    assert!(fresh.album_counts(&cat, 0, now, &ctx).get(&AlbumId(10)).is_none());
    assert_eq!(counted(&mut fresh, &cat, now)[&AlbumId(10)], 2);
}

/// Album ids start again in every library: once another library is open, the albums of the one before never lend
/// it their counts, nor does a count of that library still running when it closed.
#[test]
fn another_library_never_shows_the_counts_of_the_one_before() {
    let library = |rated: &[u8]| {
        let mut cat = Catalog::default();
        for (i, r) in rated.iter().enumerate() {
            cat.apply(photo(i as u64 + 1, "2026-09-30T11:00:00", *r)).unwrap();
        }
        cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
        cat
    };
    let (mut first, second) = (library(&[5, 1, 1]), library(&[5, 5, 1]));
    let (mut c, ctx, now) = (super::Caches::default(), egui::Context::default(), "2026-09-30T12:00:00");
    assert_eq!(counted_in(&mut c, &first, 1, now)[&AlbumId(10)], 1);
    assert!(c.album_counts(&second, 2, now, &ctx).get(&AlbumId(10)).is_none(), "nothing until its own are counted");
    assert_eq!(counted_in(&mut c, &second, 2, now)[&AlbumId(10)], 2);
    // a count of the first library under way when the second opens is let go
    let mut c = super::Caches::default();
    assert_eq!(counted_in(&mut c, &first, 1, now)[&AlbumId(10)], 1);
    first.apply(Op::SetAlbumRules { id: AlbumId(10), rules: rated_at_least(1) }).unwrap();
    assert_eq!(c.album_counts(&first, 1, now, &ctx)[&AlbumId(10)], 1);
    assert!(c.album_recount.is_some(), "the first library is being counted");
    assert_eq!(counted_in(&mut c, &second, 2, now)[&AlbumId(10)], 2, "the second library's own count");
}
