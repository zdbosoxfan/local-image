use super::*;

/// Upstream lightcraft #3837: with a filter active, the info overlay starts below the loupe's
/// filter pill instead of under it; the full-screen preview has no pill and keeps the usual top.
#[test]
fn the_info_overlay_starts_below_the_filter_pill() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let first = h.app.session.visible_cloned()[0];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0], "active": first.0}}), t);
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.app.ui.info_overlay = crate::state::InfoOverlay::Basic;
    h.settle(SETTLE);
    let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let overlay_top = |h: &Headless| rect(h, "canvas:infoOverlay").expect("the overlay").top() - h.app.canvas_rect.expect("the loupe").top();
    assert!(rect(&h, "loupe:filters").is_none(), "no filter, no pill");
    assert_eq!(overlay_top(&h), 12.0);
    let name = h.app.session.catalog.photo(first).expect("the photo").file_name.clone();
    h.request("engine.execute", json!({"command": "library.filter", "params": {"text": name}}), t);
    h.settle(SETTLE);
    let pill = rect(&h, "loupe:filters").expect("the search shows the pill");
    let overlay = rect(&h, "canvas:infoOverlay").expect("the overlay");
    assert!(overlay.top() >= pill.bottom(), "the file name starts below the pill: {overlay:?} {pill:?}");
    h.app.ui.fullscreen = true;
    h.settle(SETTLE);
    assert!(rect(&h, "loupe:filters").is_none(), "the full-screen preview has no pill");
    assert_eq!(overlay_top(&h), 12.0);
}
