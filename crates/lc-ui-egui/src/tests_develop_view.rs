//! The Develop loupe at true pixel scale (100% of the frame it shows, a full-resolution render
//! when zoomed in) and slider resets to the photo's own defaults.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egui::{Rect, pos2, vec2};
use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use lightcraft_engine::media::{RenderJob, RenderResult, SourceLevel};
use lightcraft_pipeline::geometry::Frame;
use serde_json::json;

use crate::LightcraftApp;
use crate::headless::Headless;
use crate::panels::detail::before_view::stand_in_shows;
use crate::panels::detail::{fit_rect, native_px, pixel_rect};
use crate::render::Slot;
use crate::state::{BeforeAfter, ViewMode, Zoom};

const T: Duration = Duration::from_secs(40);

#[test]
fn percent_zoom_counts_the_pixels_of_the_cropped_and_rotated_frame() {
    let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(4000.0, 3000.0));
    let at_100 = |s: &DevelopSettings| {
        let frame = Frame::new(6000, 4000, s, true);
        fit_rect(area, frame.aspect() as f32, Zoom::Percent(100), native_px(&frame), 1.0, (0.5, 0.5)).size()
    };
    assert_eq!(at_100(&DevelopSettings::default()), vec2(6000.0, 4000.0));
    let mut cropped = DevelopSettings::default();
    cropped.crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 0.0, 0.5, 1.0);
    assert_eq!(at_100(&cropped), vec2(3000.0, 4000.0), "the left half at its own pixels, not twice its size");
    let rotated = DevelopSettings { orientation: lightcraft_geom::Orientation::Rotate90, ..Default::default() };
    assert_eq!(at_100(&rotated), vec2(4000.0, 6000.0), "rotated: 4000 across, not 6000");
    let frame = Frame::new(6000, 4000, &DevelopSettings::default(), true);
    assert_eq!(fit_rect(area, 1.5, Zoom::Percent(200), native_px(&frame), 2.0, (0.5, 0.5)).size(), vec2(6000.0, 4000.0), "HiDPI: points, not pixels");
}

type Shared<T> = std::rc::Rc<std::cell::RefCell<Vec<T>>>;

/// Collects the jobs the UI asks for without running them; hands back the results put in `.1`.
/// Takes the loupe's full-size renders, as the GPU does.
#[derive(Clone, Default)]
struct Capture(Shared<(Slot, RenderJob)>, Shared<(Slot, RenderResult, f64)>);
impl crate::render::RenderOffload for Capture {
    fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
        self.0.borrow_mut().push((slot, job));
        None
    }
    fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
        std::mem::take(&mut *self.1.borrow_mut())
    }
    fn full_size(&self) -> bool {
        true
    }
}

impl Capture {
    fn last(&self, slot: Slot) -> Option<RenderJob> {
        self.0.borrow().iter().rev().find(|(s, _)| *s == slot).map(|(_, j)| j.clone())
    }

    /// Finish the last job asked for `slot` (rendered small unless `full`: what is drawn depends
    /// on the job, not on the pixels).
    fn finish(&self, h: &mut Headless, slot: Slot, full: bool) {
        let job = self.last(slot).expect("a job to finish");
        let job = if full {
            job
        } else {
            RenderJob { request: lightcraft_engine::pipeline::RenderRequest { max_w: 64, max_h: 64, ..job.request.clone() }, ..job }
        };
        self.1.borrow_mut().push((slot, job.run(), 1.0));
        h.step();
        h.step();
    }
}

/// A Develop loupe (1600 × 1000 points at `ppp`) on an A1-sized photo (8640 × 5760, `settings`),
/// rendering through `Capture`.
fn loupe(settings: DevelopSettings, zoom: Zoom, ppp: f32) -> (Headless, Capture) {
    loupe_of([8640, 5760], [864, 576], settings, zoom, ppp)
}

/// A Develop loupe on a photo `size` pixels large whose original decodes to `source` pixels.
fn loupe_of(size: [u32; 2], source: [usize; 2], settings: DevelopSettings, zoom: Zoom, ppp: f32) -> (Headless, Capture) {
    let mut session = lightcraft_engine::Session::new();
    session.media.file_loader =
        Some(Arc::new(move |_: &str, _| Ok((li_raster::RgbFrame::filled(source[0], source[1], [0.2, 0.3, 0.4]), Default::default()))));
    let mut p = Photo::new(PhotoId(1), Source::File { path: "a1.tif".into() }, "a1.tif", "TIFF", size[0], size[1], "2026-10-24");
    p.develop = Arc::new(settings);
    loupe_on(session, p, zoom, ppp)
}

/// A Develop loupe on photo `p`, added to `session`.
fn loupe_on(mut session: lightcraft_engine::Session, p: Photo, zoom: Zoom, ppp: f32) -> (Headless, Capture) {
    let id = p.id;
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    session.selection = lightcraft_engine::Selection::single(id);
    let mut app = LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::Detail;
    app.ui.right = crate::state::RightPanel::Edit;
    app.ui.left_panel = false;
    app.ui.filmstrip = false;
    app.ui.zoom = zoom;
    if !app.ui.section_open("light") {
        app.ui.toggle_section("light");
    }
    let work = Capture::default();
    app.renderer.set_offload(Box::new(work.clone()));
    let mut h = Headless::new(app, [1600.0, 1000.0], ppp);
    for _ in 0..3 {
        h.step();
    }
    (h, work)
}

#[test]
fn a_zoomed_in_loupe_renders_the_frame_at_its_native_pixels() {
    let (mut h, work) = loupe(DevelopSettings::default(), Zoom::Percent(100), 1.0);
    let main = work.last(Slot::Main).expect("the loupe render");
    assert!(main.request.max_w.max(main.request.max_h) <= 2560, "the loupe render keeps its preview size");
    assert!(work.last(Slot::Detail).is_none(), "the 1:1 render waits for the loupe render of the photo");
    work.finish(&mut h, Slot::Main, false);
    let detail = work.last(Slot::Detail).expect("a 1:1 render");
    assert_eq!((detail.request.max_w, detail.request.max_h), (8640, 5760), "one output pixel per screen pixel at 100%");
    assert_eq!(detail.level, SourceLevel::Full, "demosaiced from the original, not binned");
    assert_eq!(detail.request.quality, lightcraft_engine::pipeline::Quality::Full);
    assert!(detail.view_cache.is_none() && detail.cache.is_none(), "a 1:1 render never replaces the cached previews");

    // a drag draws Main's drafts; the 1:1 render waits for the release
    work.0.borrow_mut().clear();
    h.app.session.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    h.app.session.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    h.step();
    assert!(work.last(Slot::Main).is_some_and(|j| j.request.quality == lightcraft_engine::pipeline::Quality::Draft));
    assert!(work.last(Slot::Detail).is_none(), "no 1:1 render during a drag");
    h.app.session.execute("develop.endInteraction", &json!({})).unwrap();
    h.step();
    work.finish(&mut h, Slot::Main, false);
    assert!(work.last(Slot::Detail).is_some_and(|j| j.settings.light.exposure == 0.5), "the release renders 1:1 again");
}

#[test]
fn the_1_to_1_render_is_drawn_once_it_is_current() {
    let (mut h, work) = loupe(DevelopSettings::default(), Zoom::Percent(100), 1.0);
    work.finish(&mut h, Slot::Main, false);
    work.finish(&mut h, Slot::Detail, false);
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "detail")));
    h.app.session.execute("develop.set", &json!({"control": "light.exposure", "value": 0.3})).unwrap();
    h.step();
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "detail")), "the 1:1 view holds while the loupe render has only the old edit");
    assert!(!h.app.renderer.is_pending(Slot::Detail), "no 1:1 render of the old settings is waited for");
    work.finish(&mut h, Slot::Main, false);
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "render")), "the loupe render with the edit shows until the new 1:1 render is in");
    assert!(work.last(Slot::Detail).is_some_and(|j| j.settings.light.exposure == 0.3));
}

/// A value field left open in the panel has the keys only until the pointer comes onto the
/// photo: then a rating key rates the photo instead of going to the field.
#[test]
fn the_pointer_on_the_photo_takes_the_keys_back_from_a_panel_field() {
    let (mut h, _work) = loupe(DevelopSettings::default(), Zoom::Fit, 1.0);
    let rating = |h: &Headless| h.app.session.catalog.photo(PhotoId(1)).unwrap().rating;
    let r = h.request("ui.clickWidget", json!({"id": "value:light.exposure"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let key = |h: &mut Headless| {
        let r = h.request("ui.key", json!({"key": "3"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    };
    key(&mut h);
    assert_eq!(rating(&h), 0, "the open field has the keys");
    let c = h.app.canvas_rect.unwrap().center();
    let r = h.request("ui.move", json!({"x": c.x, "y": c.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.view.ctx.memory(|m| m.focused()).is_none());
    key(&mut h);
    assert_eq!(rating(&h), 3);
}

/// On a wide-gamut monitor the 1:1 view is drawn over a loupe render made in the monitor's space,
/// so it is made in that space too and shows the same colours: a green inside Display P3 but
/// outside sRGB is not clipped to sRGB when the 1:1 view lands.
#[test]
fn the_1_to_1_render_shows_the_loupe_renders_colours_on_a_wide_gamut_monitor() {
    let mut session = lightcraft_engine::Session::new();
    session.media.file_loader = Some(Arc::new(|_: &str, _| Ok((li_raster::RgbFrame::filled(864, 576, [0.10, 0.45, 0.05]), Default::default()))));
    let p = Photo::new(PhotoId(1), Source::File { path: "a1.tif".into() }, "a1.tif", "TIFF", 8640, 5760, "2026-10-24");
    let (mut h, work) = loupe_on(session, p, Zoom::Percent(100), 1.0);
    let mut color = photocraft_engine::color_cmds::ColorState::default();
    color.settings.monitor_profile = "display-p3".into();
    h.app.renderer.set_display(color.srgb_preview_display().unwrap());
    h.app.renderer.keep_pixels = true;
    h.step();
    work.finish(&mut h, Slot::Main, false);
    let (main, detail) = (work.last(Slot::Main).unwrap(), work.last(Slot::Detail).expect("a 1:1 render"));
    assert_eq!(main.request.space, lightcraft_pipeline::OutputSpace::DisplayP3);
    assert_eq!(detail.request.space, main.request.space, "the 1:1 view is made in the loupe render's space");
    work.finish(&mut h, Slot::Detail, false);
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "detail")), "and drawn once it is current");
    assert!(!h.app.renderer.is_pending(Slot::Detail), "nothing is waited for or cancelled");
    let centre = |slot: Slot| {
        let px = h.app.renderer.textures[&slot].pixels.clone().unwrap();
        px.pixels[px.size[1] / 2 * px.size[0] + px.size[0] / 2].to_array()
    };
    let (shown, loupe) = (centre(Slot::Detail), centre(Slot::Main));
    assert!(shown.iter().zip(loupe).all(|(a, b)| a.abs_diff(b) <= 1), "the 1:1 view {shown:?} shows the loupe render's {loupe:?}");
}

#[test]
fn a_cropped_frame_renders_1_to_1_at_its_own_size_and_fit_never_does() {
    let mut cropped = DevelopSettings::default();
    cropped.crop.geometry.rect = lightcraft_geom::Rect::new(0.25, 0.25, 0.75, 0.75);
    let (mut h, work) = loupe(cropped, Zoom::Percent(100), 1.0);
    work.finish(&mut h, Slot::Main, false);
    let detail = work.last(Slot::Detail).expect("a 1:1 render");
    assert_eq!((detail.request.max_w, detail.request.max_h), (4320, 2880), "the crop's own pixels");
    let (_h, work) = loupe(DevelopSettings::default(), Zoom::Fit, 2.0);
    assert!(work.last(Slot::Detail).is_none(), "Fit keeps the preview size the settings ask for");
}

/// A crop smaller than the loupe render: 1728 × 1152 of an 8640 × 5760 frame fits the loupe's
/// 2560 px render, but that render's binned preview source has only 512 pixels across it.
#[test]
fn a_small_crop_at_100_percent_is_rendered_from_the_original() {
    let mut cropped = DevelopSettings::default();
    cropped.crop.geometry.rect = lightcraft_geom::Rect::new(0.4, 0.4, 0.6, 0.6);
    let (mut h, work) = loupe(cropped, Zoom::Percent(100), 1.0);
    let main = work.last(Slot::Main).unwrap();
    assert_eq!((main.request.max_w, main.request.max_h, main.level), (1728, 1152, SourceLevel::Preview));
    work.finish(&mut h, Slot::Main, false);
    let detail = work.last(Slot::Detail).expect("a 1:1 render of the crop from the original");
    assert_eq!((detail.request.max_w, detail.request.max_h, detail.level), (1728, 1152, SourceLevel::Full));
    work.finish(&mut h, Slot::Detail, false);
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "detail")));
}

#[test]
fn soft_proofing_and_before_views_skip_the_1_to_1_render() {
    let (mut h, work) = loupe(DevelopSettings::default(), Zoom::Percent(100), 1.0);
    work.finish(&mut h, Slot::Main, false);
    assert!(work.last(Slot::Detail).is_some());
    for before in [BeforeAfter::Original, BeforeAfter::SideBySide] {
        work.0.borrow_mut().clear();
        h.app.ui.before_after = before;
        h.step();
        assert!(work.last(Slot::Detail).is_none(), "{before:?}");
    }
    h.app.ui.before_after = BeforeAfter::Off;
    h.app.ui.soft_proof = true;
    work.0.borrow_mut().clear();
    h.step();
    work.finish(&mut h, Slot::Main, false);
    assert!(work.last(Slot::Detail).is_none(), "a soft proof renders on the CPU: no 1:1 render");
}

/// The 1:1 render is drawn texel for physical pixel: its rect starts on the pixel grid and spans
/// exactly its own pixels (at 200%, two screen pixels each), sampled without blending neighbours,
/// also for a crop whose aspect leaves the frame a fraction of a pixel off its rendered size.
#[test]
fn the_1_to_1_render_is_drawn_pixel_for_pixel() {
    let mut cropped = DevelopSettings::default();
    cropped.crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 0.0, 0.7777, 0.9);
    for (ppp, zoom, scale, settings) in [
        (1.0, 100, 1.0, DevelopSettings::default()),
        (2.0, 100, 1.0, DevelopSettings::default()),
        (1.0, 200, 2.0, DevelopSettings::default()),
        (1.0, 100, 1.0, cropped),
    ] {
        let (mut h, work) = loupe_of([3000, 2000], [3000, 2000], settings, Zoom::Percent(zoom), ppp);
        h.app.ui.settings.preview_edge = 1600;
        // a click away from the centre: the frame's corner falls between pixels
        h.app.ui.pan = (0.3701, 0.6103);
        h.step();
        work.finish(&mut h, Slot::Main, false);
        work.finish(&mut h, Slot::Detail, true);
        let case = format!("{ppp}x {zoom}% {:?}", h.app.image_rect);
        assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "detail")), "{case}");
        let tex = h.app.renderer.textures.get(&Slot::Detail).unwrap();
        let (id, size) = (tex.id(), tex.size);
        let meta = h.view.ctx.tex_manager().read().meta(id).map(|m| m.options);
        assert_eq!(meta.map(|o| o.magnification), Some(egui::TextureFilter::Nearest), "{case}: texels are not blended");
        let drawn = drawn_rect(&h, id).expect("the 1:1 texture is drawn");
        let px = |v: f32| v * ppp;
        assert!([drawn.min.x, drawn.min.y].iter().all(|v| (px(*v) - px(*v).round()).abs() < 1e-3), "{case}: on the pixel grid: {drawn:?}");
        let want = [size[0] as f32 * scale, size[1] as f32 * scale];
        assert!((px(drawn.width()) - want[0]).abs() < 1e-2 && (px(drawn.height()) - want[1]).abs() < 1e-2, "{case}: {drawn:?} for {size:?}");
    }
}

/// A photo no larger than the loupe render: past 100% that render enlarges it, so the 1:1 render
/// shows its own pixels unblended there too. At 100% and Fit the loupe render is enough.
#[test]
fn a_small_photo_past_100_percent_shows_its_own_pixels() {
    let small = |zoom| loupe_of([1500, 1000], [1500, 1000], DevelopSettings::default(), zoom, 1.0);
    for zoom in [200, 400] {
        let (mut h, work) = small(Zoom::Percent(zoom));
        work.finish(&mut h, Slot::Main, false);
        let detail = work.last(Slot::Detail).expect("a 1:1 render");
        assert_eq!((detail.request.max_w, detail.request.max_h), (1500, 1000), "{zoom}%");
        work.finish(&mut h, Slot::Detail, true);
        assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "detail")), "{zoom}%");
        let id = h.app.renderer.textures.get(&Slot::Detail).unwrap().id();
        let magnification = h.view.ctx.tex_manager().read().meta(id).map(|m| m.options.magnification);
        assert_eq!(magnification, Some(egui::TextureFilter::Nearest), "{zoom}%: texels are not blended");
    }
    for zoom in [Zoom::Percent(100), Zoom::Fit] {
        let (mut h, work) = small(zoom);
        work.finish(&mut h, Slot::Main, false);
        assert!(work.last(Slot::Detail).is_none(), "{zoom:?}");
    }
}

/// The bounds of what is drawn with texture `id` in the last frame.
fn drawn_rect(h: &Headless, id: egui::TextureId) -> Option<Rect> {
    h.view.shapes().iter().find_map(|c| match &c.shape {
        egui::epaint::Shape::Mesh(m) if m.texture_id == id => {
            Some(m.vertices.iter().fold(Rect::NOTHING, |r, v| r.union(Rect::from_min_max(v.pos, v.pos))))
        }
        _ => None,
    })
}

/// The before/after wipe draws its Before half against the after view where that is drawn on the
/// pixel grid, so the halves stay in register; the canvas the overlays and tools map to is the
/// same rect.
#[test]
fn a_split_wipe_keeps_both_halves_and_the_overlays_in_register() {
    for (before_after, half) in [(BeforeAfter::Split, 0), (BeforeAfter::SplitTopBottom, 1)] {
        let (mut h, work) = loupe_of([3000, 2000], [3000, 2000], DevelopSettings::default(), Zoom::Percent(50), 1.0);
        h.app.ui.settings.preview_edge = 1600;
        h.app.ui.pan = (0.3701, 0.6103);
        h.app.ui.before_after = before_after;
        h.step();
        work.finish(&mut h, Slot::Main, true);
        work.finish(&mut h, Slot::Before, true);
        let tex = |slot| h.app.renderer.textures.get(&slot).unwrap().id();
        let after = drawn_rect(&h, tex(Slot::Main)).expect("the after view is drawn");
        let before = drawn_rect(&h, tex(Slot::Before)).expect("the before half is drawn");
        let case = format!("{before_after:?}: after {after:?}, before {before:?}");
        assert!((after.min.x - after.min.x.round()).abs() < 1e-3, "{case}: the after view is on the pixel grid");
        assert!((before.min - after.min).length() < 1e-3, "{case}");
        let mid = if half == 0 {
            (before.max.x - after.center().x, before.max.y - after.max.y)
        } else {
            (before.max.x - after.max.x, before.max.y - after.center().y)
        };
        assert!(mid.0.abs() < 1e-3 && mid.1.abs() < 1e-3, "{case}: the before half ends at the after view's middle");
        let canvas = h.app.widgets.iter().find(|(w, _)| w == "canvas:image").map(|(_, r)| *r);
        assert!(canvas.is_some_and(|c| (c.min - after.min).length() < 1e-3 && (c.max - after.max).length() < 1e-3), "{case}: canvas {canvas:?}");
    }
}

/// Settings with an edit that a Before view must not show.
fn brighter() -> DevelopSettings {
    let mut edited = DevelopSettings::default();
    edited.light.exposure = 1.5;
    edited
}

/// The part of the canvas a Before view has to itself in `mode`, at Fit (a wipe's line crosses the
/// middle of the photo).
fn before_area(h: &Headless, mode: BeforeAfter) -> Rect {
    let mut area = h.app.canvas_rect.unwrap();
    let photo = h.app.widgets.iter().find(|(w, _)| w == "canvas:image").unwrap().1;
    match mode {
        BeforeAfter::SideBySide => area.max.x = area.center().x,
        BeforeAfter::TopBottom => area.max.y = area.center().y,
        BeforeAfter::Split => area.max.x = photo.center().x,
        BeforeAfter::SplitTopBottom => area.max.y = photo.center().y,
        BeforeAfter::Off | BeforeAfter::Original => {}
    }
    area
}

/// Whether the last frame says `text` within `area`.
fn says(h: &Headless, text: &str, area: Rect) -> bool {
    h.view
        .shapes()
        .iter()
        .any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == text && area.contains(t.visual_bounding_rect().center())))
}

/// Until the Before render of a photo arrives, its preview and thumbnail (which show the current,
/// edited settings) don't stand in for it, so switching photos with Before on never flashes the
/// edits first. They still stand in for the After view, and for Before when the photo's settings are
/// its before settings (nothing to tell apart).
#[test]
fn an_edited_photo_shows_no_edited_stand_in_for_before() {
    let (mut h, _work) = loupe_of([600, 400], [600, 400], DevelopSettings::default(), Zoom::Fit, 1.0);
    let id = PhotoId(1);
    h.app.session.execute("beforeAfter.setBefore", &json!({"source": "current"})).unwrap();
    assert!(stand_in_shows(&h.app, id, Slot::Before), "settings = before settings: the stand-in looks the same");
    h.app.session.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
    assert!(!stand_in_shows(&h.app, id, Slot::Before), "edited: the stand-in would show the edits");
    assert!(stand_in_shows(&h.app, id, Slot::Main), "the After view still uses the stand-in");
    assert!(stand_in_shows(&h.app, id, Slot::Preview));
}

/// What stands in for the Before view is a thumbnail rendered from the photo as it is, never one
/// kept from an older state of the photo, even once its settings match the before settings again.
/// Each case is edited in the grid, which asks for the new thumbnail at once, and in the loupe, where
/// nothing does and only the photo it was rendered from tells that its pixels are older. The After
/// view keeps its stand-in.
#[test]
fn the_before_view_stands_in_only_pixels_of_its_settings() {
    let id = PhotoId(1);
    let set_exposure = |h: &mut Headless, value: f32| {
        h.app.session.execute("develop.set", &json!({"control": "light.exposure", "value": value})).unwrap();
    };
    for case in ["unedited", "edited", "Before set to the edited state", "edit taken back"] {
        for view in [ViewMode::PhotoGrid, ViewMode::Detail] {
            let at = format!("{case}, in {view:?}");
            let settings = if case == "edit taken back" { brighter() } else { DevelopSettings::default() };
            let (mut h, work) = loupe_of([600, 400], [600, 400], settings, Zoom::Fit, 1.0);
            // the grid gets the thumbnail of the photo as it is; no later render finishes
            h.app.ui.view = ViewMode::PhotoGrid;
            assert!(h.step_until(T, |_| work.last(Slot::Thumb(id)).is_some()), "{at}: the grid asks for the thumbnail");
            work.finish(&mut h, Slot::Thumb(id), false);
            h.app.ui.view = view;
            h.step();
            match case {
                "edited" => set_exposure(&mut h, 1.5),
                "Before set to the edited state" => {
                    set_exposure(&mut h, 1.5);
                    h.app.session.execute("beforeAfter.setBefore", &json!({"source": "current"})).unwrap();
                }
                "edit taken back" => set_exposure(&mut h, 0.0),
                _ => {}
            }
            h.step();
            let photo = h.app.session.catalog.photo(id).unwrap();
            assert_eq!(*photo.develop == h.app.session.before_settings(photo), case != "edited", "{at}: settings against the before settings");
            assert!(h.app.renderer.thumb(id).is_some(), "{at}: a thumbnail is there that could stand in");

            h.app.ui.view = ViewMode::Detail;
            h.app.ui.before_after = BeforeAfter::Original;
            h.step();
            let shown = if case == "unedited" { "thumb" } else { "none" };
            assert_eq!(h.app.loupe_shown, Some((id, shown)), "{at}: what shows for Before");
            h.app.ui.before_after = BeforeAfter::Off;
            h.step();
            assert_ne!(h.app.loupe_shown, Some((id, "none")), "{at}: the After view keeps its stand-in");
        }
    }
}

/// With no stand-in for an edited photo's Before view, the view says why it is empty while its
/// render is on its way, as the After view does, instead of a blank frame.
#[test]
fn an_empty_before_view_says_it_is_rendering() {
    let (mut h, work) = loupe_of([600, 400], [600, 400], brighter(), Zoom::Fit, 1.0);
    h.app.ui.before_after = BeforeAfter::Original;
    h.step();
    let area = before_area(&h, BeforeAfter::Original);
    assert!(says(&h, "Rendering…", area), "the empty Before view says it is rendering");
    work.finish(&mut h, Slot::Before, false);
    assert!(!says(&h, "Rendering…", area), "gone once the render lands");
}

/// A Before render that fails while the After one succeeds shows its error in the Before pane, and
/// no edited stand-in takes its place; in the wipes, on the Before side of the line. There and in the
/// Before view alone, the photo opens fine, so the error comes without the "can't be opened" heading.
#[test]
fn a_failed_before_render_says_so_in_its_pane() {
    const ERROR: &str = "the test's Before render fails";
    for mode in [BeforeAfter::SideBySide, BeforeAfter::TopBottom, BeforeAfter::Split, BeforeAfter::SplitTopBottom, BeforeAfter::Original] {
        let (mut h, work) = loupe_of([600, 400], [600, 400], brighter(), Zoom::Fit, 1.0);
        h.app.ui.before_after = mode;
        h.step();
        work.finish(&mut h, Slot::Main, false);
        let job = work.last(Slot::Before).expect("a Before render");
        work.1.borrow_mut().push((Slot::Before, RenderResult { rendered: Err(ERROR.into()), ..job.cancelled() }, 1.0));
        h.step();
        h.step();
        assert!(says(&h, ERROR, before_area(&h, mode)), "{mode:?}: the Before pane shows its error");
        let canvas = h.app.canvas_rect.unwrap();
        assert!(!says(&h, "This photo can't be opened", canvas), "{mode:?}: no \"can't be opened\" for a photo that opens");
    }
}

/// A wipe's After view stays on its side of the line, and its Before side follows the Before view's
/// rule: with the Before render of an edited photo on its way, it shows no pixels and says it is
/// rendering, until the render lands there.
#[test]
fn a_wipe_shows_no_edits_on_its_before_side() {
    for mode in [BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
        let (mut h, work) = loupe_of([600, 400], [600, 400], brighter(), Zoom::Fit, 1.0);
        h.app.ui.before_after = mode;
        h.step();
        work.finish(&mut h, Slot::Main, false);
        assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "render")), "{mode:?}: the After view has its render");
        let side = before_area(&h, mode);
        // whether the Before render, or any other texture of the renderer, shows on the Before side
        let on_side = |h: &Headless, before: bool| {
            let textures = h.app.renderer.textures.iter().filter(|(slot, _)| (**slot == Slot::Before) == before);
            let ids: Vec<egui::TextureId> = textures.map(|(_, t)| t.id()).collect();
            h.view.shapes().iter().any(|c| match &c.shape {
                egui::epaint::Shape::Mesh(m) if ids.contains(&m.texture_id) => {
                    let shown = m.calc_bounds().intersect(c.clip_rect).intersect(side);
                    shown.width() > 0.5 && shown.height() > 0.5
                }
                _ => false,
            })
        };
        assert!(!on_side(&h, false), "{mode:?}: no edited pixels on the Before side");
        assert!(says(&h, "Rendering…", side), "{mode:?}: the Before side says it is rendering");
        work.finish(&mut h, Slot::Before, false);
        assert!(on_side(&h, true), "{mode:?}: the Before render shows on its side");
        assert!(!says(&h, "Rendering…", side), "{mode:?}: and the Before side no longer says it is rendering");
    }
}

/// A photo with a smart preview at `dir` (dark) whose original at `original` decodes nothing.
fn behind_a_smart_preview(dir: &std::path::Path, original: &std::path::Path) -> (lightcraft_engine::Session, Photo) {
    let mut session = lightcraft_engine::Session::new();
    session.media.file_loader = Some(Arc::new(|_: &str, _| Err("the share is not responding".into())));
    session.media.smart_dir = Some(dir.to_path_buf());
    let p = Photo::new(PhotoId(1), Source::File { path: original.to_string_lossy().into() }, "a1.tif", "TIFF", 3000, 2000, "2026-10-24");
    let dark = lightcraft_engine::media::DecodedSource::new(Arc::new(li_raster::RgbFrame::filled(600, 400, [0.05; 3])), None);
    let proxy = lightcraft_engine::smart::encode_source(&dark).unwrap();
    std::fs::write(dir.join(lightcraft_engine::smart::file_name(&p)), proxy).unwrap();
    (session, p)
}

/// The loupe at 100% never shows a smart preview as the 1:1 view: no 1:1 render of an original
/// known to be offline, and one whose original can't be read fails and leaves the loupe render.
#[test]
fn a_smart_preview_is_never_shown_as_the_1_to_1_view() {
    let dir = std::env::temp_dir().join(format!("lc-ui-proxy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let (session, p) = behind_a_smart_preview(&dir, &dir.join("offline.tif"));
    let (mut h, work) = loupe_on(session, p, Zoom::Percent(100), 1.0);
    work.finish(&mut h, Slot::Main, false);
    h.step();
    assert!(work.last(Slot::Detail).is_none(), "an offline original gets no 1:1 render");
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "render")));

    let unreadable = dir.join("unreadable.tif");
    std::fs::write(&unreadable, b"").unwrap();
    let (session, p) = behind_a_smart_preview(&dir, &unreadable);
    let (mut h, work) = loupe_on(session, p, Zoom::Percent(100), 1.0);
    work.finish(&mut h, Slot::Main, false);
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "render")), "the loupe shows the smart preview");
    work.finish(&mut h, Slot::Detail, false);
    h.step();
    assert!(h.app.renderer.failure(Slot::Detail).is_some(), "the 1:1 render of an unreadable original fails");
    assert_eq!(h.app.loupe_shown, Some((PhotoId(1), "render")), "and the loupe keeps its render");
    assert_eq!(h.app.session.media.usage().2.count, 0, "nothing is kept as the original");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pixel_rects_need_a_whole_number_of_pixels_per_texel() {
    let img = Rect::from_min_size(pos2(10.3, 20.6), vec2(1500.2, 1000.1));
    let r = pixel_rect(img, [3000, 2000], 2.0).unwrap();
    assert_eq!((r.min, r.size()), (pos2(10.5, 20.5), vec2(1500.0, 1000.0)));
    assert!(pixel_rect(img, [2400, 1600], 2.0).is_none(), "1.25 pixels per texel is resampled");
    assert_eq!(pixel_rect(img, [1500, 1000], 2.0).unwrap().size(), vec2(1500.0, 1000.0), "two pixels per texel");
}

/// A raw as import leaves it (measured as-shot white balance, raw sharpening and colour noise
/// reduction), shown in Develop with the Basic and Detail panels open.
fn raw_in_develop() -> Headless {
    let mut session = lightcraft_engine::Session::new();
    let id = PhotoId(1);
    let mut p = Photo::new(id, Source::File { path: "a1.arw".into() }, "a1.arw", "ARW", 600, 400, "2026-10-24");
    p.kind = lightcraft_catalog::MediaKind::Raw;
    p.measured_wb = true;
    p.as_shot_wb = Some((5200.0, 4.0));
    p.develop = Arc::new(p.camera_defaults());
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    session.selection = lightcraft_engine::Selection::single(id);
    let mut app = LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::Detail;
    app.ui.right = crate::state::RightPanel::Edit;
    app.ui.left_panel = false;
    app.renderer.set_offload(Box::new(Capture::default()));
    for section in ["light", "detail"] {
        if !app.ui.section_open(section) {
            app.ui.toggle_section(section);
        }
    }
    let mut h = Headless::new(app, [1400.0, 2400.0], 1.0);
    for _ in 0..3 {
        h.step();
    }
    h
}

fn double_click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id, "count": 2}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    // a second double-click right after would count as a triple click
    for _ in 0..60 {
        h.step();
    }
}

#[test]
fn double_clicking_a_slider_returns_it_to_the_photos_own_default() {
    let mut h = raw_in_develop();
    let develop = |h: &Headless| (*h.app.session.develop_of(PhotoId(1)).unwrap()).clone();
    h.app.session.execute("develop.set", &json!({"values": {"detail.sharpenAmount": 90, "wb.temp": 3000}})).unwrap();
    h.step();
    double_click(&mut h, "slider:detail.sharpenAmount");
    assert_eq!(develop(&h).detail.sharpen_amount, 40.0, "the raw default, not 0");
    double_click(&mut h, "slider:wb.temp");
    let wb = develop(&h).wb;
    assert_eq!((wb.mode, wb.temp, wb.tint), (lightcraft_develop::WbMode::AsShot, 5200.0, 4.0), "As Shot, not 6500 K Custom");
}

/// Detail view of p1 with an Upright Sync to p2 and p3 running: their analysis waits until the
/// returned flag is set.
fn held_upright_sync() -> (Headless, Arc<AtomicBool>) {
    let release = Arc::new(AtomicBool::new(false));
    let held = release.clone();
    let mut session = lightcraft_engine::Session::new();
    session.media.file_loader = Some(Arc::new(move |path: &str, _| {
        let t0 = std::time::Instant::now();
        while path != "p1.tif" && !held.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok((li_raster::RgbFrame::filled(96, 64, [0.2, 0.3, 0.4]), Default::default()))
    }));
    for id in [PhotoId(1), PhotoId(2), PhotoId(3)] {
        let name = format!("p{}.tif", id.0);
        let p = Photo::new(id, Source::File { path: name.clone() }, &name, "TIFF", 96, 64, "2026-10-24");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [1, 2, 3], "active": 1})).unwrap();
    let mut app = LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::Detail;
    app.ui.right = crate::state::RightPanel::Edit;
    app.renderer.set_offload(Box::new(Capture::default()));
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    h.app.session.execute("geometry.upright", &json!({"mode": "vertical"})).unwrap();
    h.app.session.execute("develop.sync", &json!({"groups": ["geometry"]})).unwrap();
    h.step();
    h.step();
    (h, release)
}

/// While the background Upright analysis of a Sync runs, its progress (and Cancel) is atop the
/// right panel whichever tool is open, and a toast announces it as it starts.
#[test]
fn a_running_upright_analysis_shows_atop_any_panel() {
    let (mut h, release) = held_upright_sync();
    let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
    assert!(toast.starts_with("Upright 0/2"), "announced: {toast:?}");
    assert!(h.app.widgets.iter().any(|(w, _)| w == "progress:upright"), "progress atop the Edit panel");
    assert!(h.app.widgets.iter().any(|(w, _)| w == "button:uprightCancel"), "with its Cancel button");
    release.store(true, Ordering::Relaxed);
    let stored =
        h.step_until(T, |h| [PhotoId(2), PhotoId(3)].iter().all(|id| h.app.session.develop_of(*id).unwrap().geometry.upright_transform.is_some()));
    assert!(stored);
    h.step();
    assert_eq!(h.app.ui.toast.as_ref().map(|toast| toast.0.as_str()), Some(li_i18n::library::t("Upright complete")));
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "progress:upright"), "gone once stored");
}

/// Tab reaches the running analysis's Cancel button and Space cancels the job.
#[test]
fn keyboard_cancel_stops_a_running_upright_analysis() {
    let (mut h, release) = held_upright_sync();
    let job = h.app.session.upright.jobs().last().expect("the Sync started an analysis").clone();
    let cancel_focused = |h: &Headless| {
        let cancel = h.app.widgets.iter().rev().find(|(w, _)| w == "button:uprightCancel").expect("Cancel is on screen").1;
        let focused = h.view.ctx.memory(|memory| memory.focused());
        focused.and_then(|id| h.view.ctx.read_response(id)).is_some_and(|response| response.rect == cancel)
    };
    for _ in 0..256 {
        if cancel_focused(&h) {
            break;
        }
        let r = h.request("ui.key", json!({"key": "tab"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    assert!(cancel_focused(&h), "Tab reaches Cancel");
    let r = h.request("ui.key", json!({"key": "space"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(job.cancel.load(Ordering::Relaxed), "keyboard Cancel reaches the running analysis");
    release.store(true, Ordering::Relaxed);
    assert!(h.step_until(T, |h| !h.app.session.upright.busy()));
}

/// Sync gives the other photos the Upright mode at once; the frame loop stores each one's own
/// analysis when the background job is done, as one undo step with the Sync.
#[test]
fn the_frame_loop_stores_synced_upright_analyses() {
    let mut session = lightcraft_engine::Session::new();
    session.media.file_loader = Some(Arc::new(|_: &str, _| Ok((li_raster::RgbFrame::filled(96, 64, [0.2, 0.3, 0.4]), Default::default()))));
    for id in [PhotoId(1), PhotoId(2)] {
        let name = format!("p{}.tif", id.0);
        let p = Photo::new(id, Source::File { path: name.clone() }, &name, "TIFF", 96, 64, "2026-10-24");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    session.execute("library.select", &json!({"ids": [1, 2], "active": 1})).unwrap();
    let mut app = LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::Detail;
    app.renderer.set_offload(Box::new(Capture::default()));
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    h.app.session.execute("geometry.upright", &json!({"mode": "vertical"})).unwrap();
    let steps = h.app.session.undo.len();
    h.app.session.execute("develop.sync", &json!({"groups": ["geometry"]})).unwrap();
    assert!(h.app.session.develop_of(PhotoId(2)).unwrap().upright_unsolved());
    let stored = h.step_until(T, |h| h.app.session.develop_of(PhotoId(2)).unwrap().geometry.upright_transform.is_some());
    assert!(stored, "the analysis is stored by the frame loop");
    assert_eq!(h.app.session.undo.len(), steps + 1, "with the Sync, as one step");
}
