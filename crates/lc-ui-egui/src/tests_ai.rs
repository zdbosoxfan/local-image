//! Headless tests of AI in Develop: the Remove tool's AI mode (brush, lasso, Regenerate, undo)
//! with a mock AI engine.

use std::sync::Arc;
use std::time::Duration;

use lightcraft_engine::enhance::{AiHost, RemoveEngine, RemoveRequest, RemoveResult};
use lightcraft_sysmem::JobCtl;
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const JOB: Duration = Duration::from_secs(300);

/// Paints the masked area magenta.
struct Mock;

impl AiHost for Mock {
    fn remove_engines(&self) -> Vec<RemoveEngine> {
        vec![RemoveEngine { key: "mock".into(), label: "Mock Engine".into(), problem: None, on_device: false }]
    }
    fn remove(&self, req: &RemoveRequest, _: &JobCtl) -> Result<RemoveResult, String> {
        let rgb = req.rgb.iter().zip(&req.mask).map(|(c, m)| if *m > 127 { [0.98, 0.0, 0.98] } else { *c }).collect();
        Ok(RemoveResult { rgb, alpha: req.mask.iter().map(|m| if *m > 127 { 255 } else { 0 }).collect() })
    }
}

/// An engine that can't run now (the AI engine is off).
struct Down;

impl AiHost for Down {
    fn remove_engines(&self) -> Vec<RemoveEngine> {
        vec![RemoveEngine { key: "down".into(), label: "Down Engine".into(), problem: Some("The AI engine isn't running.".into()), on_device: false }]
    }
    fn remove(&self, _: &RemoveRequest, _: &JobCtl) -> Result<RemoveResult, String> {
        Err("The AI engine isn't running.".into())
    }
}

/// Automatic while it picks the on-device engine, whose model isn't downloaded.
struct NoModel;

impl AiHost for NoModel {
    fn remove_engines(&self) -> Vec<RemoveEngine> {
        vec![RemoveEngine { key: "auto".into(), label: "Automatic".into(), problem: Some("Download AI Remove first.".into()), on_device: true }]
    }
    fn remove(&self, _: &RemoveRequest, _: &JobCtl) -> Result<RemoveResult, String> {
        Err("Download AI Remove first.".into())
    }
}

fn app() -> Headless {
    app_with(Arc::new(Mock))
}

fn app_with(host: Arc<dyn AiHost>) -> Headless {
    let mut session = lightcraft_engine::Session::with_demo();
    session.enhance.host = Some(host);
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

fn spots(h: &Headless) -> Vec<lightcraft_develop::Spot> {
    let id = h.app.session.active().expect("active photo");
    h.app.session.develop_of(id).unwrap_or_default().spots.clone()
}

#[test]
fn ai_remove_by_brush_and_lasso() {
    let mut h = app();
    exec(&mut h, "panel.remove", json!({}));
    click(&mut h, "button:removeMode-ai");
    assert_eq!(h.app.ui.tool, "ai");
    h.step();
    assert_eq!(h.app.ui.remove_engine, "mock", "the ready engine is chosen");
    let w = h.request("ui.widgets", json!({"filter": "button:remove"}), T);
    for id in ["button:removeAiEngine", "button:removeBrush", "button:removeLasso"] {
        assert!(w["result"].as_array().unwrap().iter().any(|x| x["id"] == id), "{id} in {w}");
    }
    // brush a removal: it waits for Remove, then runs in the background and lands as one AI
    // spot, selected
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.52, "y": 0.5}, {"kind": "up", "x": 0.52, "y": 0.5}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(h.app.ui.remove_draft.is_some() && h.app.session.enhance.jobs().is_empty() && spots(&h).is_empty(), "nothing runs yet");
    click(&mut h, "button:removeDraftApply");
    assert!(h.app.ui.remove_draft.is_none());
    assert!(h.step_until(JOB, |h| spots(h).len() == 1), "the removal arrives");
    let sp = spots(&h)[0].clone();
    assert!(sp.is_ai() && sp.patch.is_some());
    assert_eq!(sp.patch.as_ref().unwrap().engine, "mock");
    assert_eq!(h.app.session.active_spot, Some(0));
    // the selected AI removal offers Regenerate: a new seed, still one spot
    h.step();
    click(&mut h, "button:spotRegenerate");
    let seed = sp.patch.as_ref().unwrap().seed;
    assert!(h.step_until(JOB, |h| spots(h)[0].patch.as_ref().is_some_and(|p| p.seed != seed)), "regenerated");
    assert_eq!(spots(&h).len(), 1);
    // dragging it doesn't move it (its pixels were made for that place)
    let at = sp.points[0];
    let _ = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": at.x, "y": at.y}, {"kind": "drag", "x": at.x + 0.01, "y": at.y}, {"kind": "drag", "x": 0.2, "y": 0.2}, {"kind": "up", "x": 0.2, "y": 0.2}]}),
        T,
    );
    assert_eq!(spots(&h)[0].points, sp.points);
    // a lasso
    click(&mut h, "button:removeLasso");
    assert!(h.app.ui.remove_lasso);
    let r = h.request(
        "ui.pointer",
        json!({"events": [
            {"kind": "down", "x": 0.2, "y": 0.6}, {"kind": "drag", "x": 0.3, "y": 0.6}, {"kind": "drag", "x": 0.3, "y": 0.75},
            {"kind": "drag", "x": 0.2, "y": 0.75}, {"kind": "up", "x": 0.2, "y": 0.75}
        ]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert_eq!(spots(&h).len(), 1, "the lasso waits for Remove");
    // Enter removes it
    h.request("ui.key", json!({"key": "Enter"}), T);
    assert!(h.step_until(JOB, |h| spots(h).len() == 2), "the lasso removal arrives");
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Remove, "Enter removed the draft, it didn't close the tool");
    let lasso = spots(&h)[1].clone();
    assert!(lasso.is_ai() && lasso.polygon.len() >= 3 && lasso.points.is_empty(), "{lasso:?}");
    // undo takes the lasso removal away, as one step
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(spots(&h).len(), 1);
}

fn widget(h: &mut Headless, id: &str) -> bool {
    let w = h.request("ui.widgets", json!({"filter": id}), T);
    w["result"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == id))
}

fn brush(h: &mut Headless, from: (f64, f64), to: (f64, f64), alt: bool) {
    let r = h.request(
        "ui.pointer",
        json!({"alt": alt, "events": [
            {"kind": "down", "x": from.0, "y": from.1}, {"kind": "drag", "x": (from.0 + to.0) / 2.0, "y": (from.1 + to.1) / 2.0},
            {"kind": "drag", "x": to.0, "y": to.1}, {"kind": "up", "x": to.0, "y": to.1}
        ]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
}

/// Lightroom's generative Remove: strokes gather until Remove (button or Enter); Cancel (button or
/// Esc), another tool or another photo drops them; nothing runs before.
#[test]
fn ai_remove_waits_for_confirmation() {
    let mut h = app();
    exec(&mut h, "panel.remove", json!({}));
    click(&mut h, "button:removeMode-ai");
    let no_job = |h: &Headless| h.app.session.enhance.jobs().is_empty() && spots(h).is_empty();
    // two strokes make one draft, shown with Remove / Cancel on the photo and in the panel
    brush(&mut h, (0.3, 0.3), (0.35, 0.3), false);
    let first = h.app.ui.remove_draft.as_ref().map(|d| d.points.len()).expect("a draft");
    brush(&mut h, (0.6, 0.6), (0.65, 0.6), false);
    let both = h.app.ui.remove_draft.as_ref().map(|d| d.points.len()).unwrap();
    assert!(both > first, "{first} → {both}");
    assert!(no_job(&h), "releasing starts nothing");
    for id in ["button:removeDraftApply", "button:removeDraftCancel", "button:removePanelApply", "button:removePanelCancel"] {
        assert!(widget(&mut h, id), "{id}");
    }
    // ⌥ takes the second stroke away again
    brush(&mut h, (0.6, 0.6), (0.65, 0.6), true);
    assert_eq!(h.app.ui.remove_draft.as_ref().map(|d| d.points.len()), Some(first));
    // Esc in a text field is the field's own
    click(&mut h, "field:search");
    h.request("ui.key", json!({"key": "Escape"}), T);
    h.settle(T);
    assert!(h.app.ui.remove_draft.is_some(), "Esc in the search field dropped the draft");
    // Esc drops it (and doesn't leave the photo)
    h.request("ui.key", json!({"key": "Escape"}), T);
    h.settle(T);
    assert!(h.app.ui.remove_draft.is_none() && no_job(&h));
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
    // the panel's Cancel drops it
    brush(&mut h, (0.3, 0.3), (0.35, 0.3), false);
    click(&mut h, "button:removePanelCancel");
    assert!(h.app.ui.remove_draft.is_none() && no_job(&h));
    // another tool or another photo drops it
    brush(&mut h, (0.3, 0.3), (0.35, 0.3), false);
    click(&mut h, "button:removeMode-heal");
    h.step();
    assert!(h.app.ui.remove_draft.is_none() && no_job(&h));
    click(&mut h, "button:removeMode-ai");
    brush(&mut h, (0.3, 0.3), (0.35, 0.3), false);
    exec(&mut h, "library.next", json!({}));
    h.step();
    assert!(h.app.ui.remove_draft.is_none() && no_job(&h));
    // a stroke and a lasso, removed together by the panel's Remove: one AI removal
    brush(&mut h, (0.3, 0.3), (0.35, 0.3), false);
    click(&mut h, "button:removeLasso");
    let r = h.request(
        "ui.pointer",
        json!({"events": [
            {"kind": "down", "x": 0.6, "y": 0.6}, {"kind": "drag", "x": 0.7, "y": 0.6}, {"kind": "drag", "x": 0.7, "y": 0.7},
            {"kind": "drag", "x": 0.6, "y": 0.7}, {"kind": "up", "x": 0.6, "y": 0.7}
        ]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(no_job(&h));
    click(&mut h, "button:removePanelApply");
    assert!(h.step_until(JOB, |h| spots(h).len() == 1), "the removal arrives");
    let sp = spots(&h)[0].clone();
    assert!(sp.is_ai() && !sp.points.is_empty() && sp.polygon.len() >= 3, "{sp:?}");
}

/// A removal that can't start (the engine is off) keeps what was painted.
#[test]
fn ai_remove_keeps_the_painted_area_when_it_cannot_start() {
    let mut h = app_with(Arc::new(Down));
    exec(&mut h, "panel.remove", json!({}));
    click(&mut h, "button:removeMode-ai");
    brush(&mut h, (0.3, 0.3), (0.35, 0.3), false);
    let painted = h.app.ui.remove_draft.clone().expect("a draft");
    h.request("ui.key", json!({"key": "Enter"}), T);
    h.settle(T);
    assert_eq!(h.app.ui.remove_draft, Some(painted), "the painted area survives the error");
    assert!(h.app.session.enhance.jobs().is_empty() && spots(&h).is_empty());
}

/// An engine that can't run offers the hosted Local AI setup next to its problem.
#[test]
fn ai_remove_problem_opens_local_ai_setup() {
    let mut h = app_with(Arc::new(Down));
    h.app.hosted_menus = true;
    exec(&mut h, "panel.remove", json!({}));
    click(&mut h, "button:removeMode-ai");
    h.step();
    click(&mut h, "button:removeSetUpAI");
    h.step();
    assert_eq!(h.app.open_shared_ai.as_deref(), Some("ai.connection"));
}

/// An engine that runs on this computer opens On-device Tools, where its model is downloaded.
#[test]
fn ai_remove_on_device_problem_opens_on_device_tools() {
    let mut h = app_with(Arc::new(NoModel));
    h.app.hosted_menus = true;
    exec(&mut h, "panel.remove", json!({}));
    click(&mut h, "button:removeMode-ai");
    h.step();
    click(&mut h, "button:removeSetUpAI");
    h.step();
    assert_eq!(h.app.open_shared_ai.as_deref(), Some("ai.tools"));
}

/// After an AI removal the Heal brush works over it: the brush keeps its own size, the old spot
/// is deselected and only its pin grabs, and its outline (the "ghost" of the stroke) isn't drawn
/// unless it is selected or hovered.
#[test]
fn heal_over_an_ai_removal_makes_a_new_heal_spot() {
    let mut h = app();
    // a small photo (a file the loader makes up), so the heal runs in a moment
    let id = {
        use lightcraft_catalog::{Op, Photo, Source};
        let s = &mut h.app.session;
        s.media.file_loader = Some(Arc::new(|_, _| {
            let img = li_raster::RgbFrame::from_fn(360, 240, |x, y| [0.2 + 0.1 * (((x + y) / 4) % 2) as f32, 0.25, 0.3]);
            Ok((img, lightcraft_pipeline::SourceInfo::default()))
        }));
        let id = s.catalog.alloc_photo_id();
        let now = (s.clock)();
        let mut p = Photo::new(id, Source::File { path: "/synthetic/small.tif".into() }, "small.tif", "TIFF", 360, 240, &now);
        p.content_hash = Some("synthetic-small".into());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    exec(&mut h, "library.select", json!({"ids": [id.0]}));
    h.settle(T);
    exec(&mut h, "panel.remove", json!({}));
    click(&mut h, "button:removeMode-ai");
    h.app.ui.remove_size = 0.08;
    brush(&mut h, (0.5, 0.5), (0.52, 0.5), false);
    h.request("ui.key", json!({"key": "Enter"}), T);
    assert!(h.step_until(JOB, |h| spots(h).len() == 1), "the removal arrives");
    h.settle(T);
    assert_eq!(h.app.session.active_spot, Some(0));
    let ai_points = spots(&h)[0].points.clone();
    assert!(widget(&mut h, "spotOutline:0"), "the selected removal shows its outline");
    // a smaller brush stays smaller while the AI removal is selected
    h.app.ui.remove_size = 0.01;
    h.settle(T);
    assert_eq!(h.app.ui.remove_size, 0.01, "an AI spot's size isn't copied into the brush");
    // Heal: the AI removal is deselected; with the pointer elsewhere only its pin shows
    click(&mut h, "button:removeMode-heal");
    assert_eq!(h.app.session.active_spot, None);
    h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.9, "y": 0.9}]}), T);
    h.settle(T);
    assert!(!widget(&mut h, "spotOutline:0"), "no ghost of the AI stroke");
    assert!(widget(&mut h, "spotPin:0"));
    // a heal stroke starting inside the removed area (away from its pin) heals, at the heal size
    brush(&mut h, (0.56, 0.5), (0.58, 0.5), false);
    let jobs: Vec<String> = h.app.session.enhance.jobs().iter().map(|j| j.json().to_string()).collect();
    let ok = h.step_until(T, |h| spots(h).len() == 2);
    assert!(ok, "the heal arrives: jobs {jobs:?}, active spot {:?}, toast {:?}", h.app.session.active_spot, h.app.ui.toast);
    let sp = spots(&h);
    assert_eq!(sp[0].points, ai_points, "the AI removal didn't move");
    let heal = &sp[1];
    assert!(heal.is_ai() && heal.patch.as_ref().is_some_and(|p| p.engine == "local"), "a content-aware heal: {heal:?}");
    assert!((heal.size - 0.01).abs() < 1e-6, "at the heal brush size: {}", heal.size);
    assert_eq!(h.app.session.undo.last().map(|u| u.label.clone()).as_deref(), Some("Heal"));
}

#[test]
fn masking_alt_preview_ends_with_the_drag() {
    use lightcraft_pipeline::Overlay;
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.detail.sharpen_amount = 80.0;
    app.ui.right = crate::state::RightPanel::Edit;
    app.ui.dragging_control = Some("detail.sharpenMasking".into());
    app.ui.alt_preview = true;
    assert_eq!(crate::panels::detail::view_overlay(&app, &d), Overlay::SharpenMask);
    app.ui.dragging_control = None;
    assert_eq!(crate::panels::detail::view_overlay(&app, &d), Overlay::None);
    app.ui.dragging_control = Some("detail.sharpenMasking".into());
    app.ui.fullscreen = true;
    assert_eq!(crate::panels::detail::view_overlay(&app, &d), Overlay::None);
}

#[test]
fn ai_denoise_raw_model_picks_a_greycard_tier_for_raws_only() {
    use lightcraft_develop::RawDenoiser;
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200., 1800.], 1.);
    assert_eq!(h.request("ui.set", json!({"view":"detail","right":"edit","leftPanel":false}), T)["ok"], true);
    for key in ["light", "color", "effects", "optics", "raw", "geometry"] {
        if h.app.ui.section_open(key) {
            h.app.ui.toggle_section(key);
        }
    }
    if !h.app.ui.section_open("detail") {
        h.app.ui.toggle_section("detail");
    }
    h.step();
    let id = h.app.session.active().unwrap();
    assert_eq!(h.app.session.develop_of(id).unwrap().enhance.raw_denoiser, RawDenoiser::RawNind);
    click(&mut h, "button:rawDenoiser");
    h.step();
    click(&mut h, "button:rawDenoiserGreycard Best");
    h.step();
    assert_eq!(h.app.session.develop_of(id).unwrap().enhance.raw_denoiser, RawDenoiser::GreycardBest);
    click(&mut h, "button:denoiseModel");
    h.step();
    click(&mut h, "button:denoiseModelRGB");
    h.step();
    h.step();
    assert!(!widget(&mut h, "button:rawDenoiser"), "the RGB family has no raw model");
}

#[test]
fn ai_denoise_ui_clicks_model_preview_apply_and_drags_strength() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut session = lightcraft_engine::Session::with_demo();
    let counter = calls.clone();
    session.enhance.denoiser = Some(Arc::new(move |pixels, _, _, progress| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        for i in 0..5 {
            if !progress(i, 5) {
                return Err(lightcraft_engine::enhance::CANCELLED.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(vec![[0.15, 0.2, 0.25]; pixels.len()])
    }));
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200., 1800.], 1.);
    assert_eq!(h.request("ui.set", json!({"view":"detail","right":"edit","leftPanel":false}), T)["ok"], true);
    for key in ["light", "color", "effects", "optics", "raw", "geometry"] {
        if h.app.ui.section_open(key) {
            h.app.ui.toggle_section(key);
        }
    }
    if !h.app.ui.section_open("detail") {
        h.app.ui.toggle_section("detail");
    }
    h.step();
    click(&mut h, "button:denoiseModel");
    h.step();
    click(&mut h, "button:denoiseModelRGB");
    h.step();
    let id = h.app.session.active().unwrap();
    assert_eq!(h.app.session.develop_of(id).unwrap().enhance.denoise_model, lightcraft_develop::DenoiseModel::Rgb);
    click(&mut h, "button:denoisePreview");
    assert!(h.step_until(JOB, |h| h.app.session.develop_of(id).unwrap().enhance.ai.is_some_and(|a| a.preview)));
    h.step();
    let rect = h.app.widgets.iter().find(|(id, _)| id == "slider:enhance.denoise").unwrap().1;
    let r = h.request("ui.drag", json!({"x":rect.center().x,"y":rect.center().y,"toX":rect.left()+12.,"toY":rect.center().y,"steps":5}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.session.develop_of(id).unwrap().enhance.denoise < 90.);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "strength reuses pixels");
    click(&mut h, "button:denoiseApply");
    assert!(h.step_until(JOB, |h| h.app.session.develop_of(id).unwrap().enhance.ai.is_some_and(|a| !a.preview)));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    let path = std::env::temp_dir().join(format!("li-denoise-ui-{}.tiff", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let selected = path.clone();
    h.app.services.file_dialog = Some(crate::file_dialog::choosing(selected.to_string_lossy()));
    h.step();
    click(&mut h, "button:denoiseNewFile");
    assert!(h.step_until(JOB, |_| path.is_file()));
    assert!(!std::fs::read(&path).unwrap().is_empty());
    std::fs::remove_file(path).unwrap();
    exec(&mut h, "edit.undo", json!({}));
    assert!(h.app.session.develop_of(id).unwrap().enhance.ai.unwrap().preview);
}

#[test]
#[ignore = "RTX 5090, a raw and the denoise model cache; see docs/GPU-VALIDATION.md"]
fn ai_denoise_real_app_preview_and_strength_latency() {
    use std::time::Instant;
    let file = std::env::var("LOCAL_IMAGE_DENOISE_RAW").expect("set raw path");
    let dir = std::env::var_os("LOCAL_IMAGE_DENOISE_MODELS").expect("set model-test directory");
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.quick_seg_dir = Some(dir.into());
    session.execute("library.import", &json!({"paths":[file]})).unwrap();
    let id = session.active().unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200., 1200.], 1.);
    h.request("ui.set", json!({"view":"detail","right":"edit","leftPanel":false}), T);
    for key in ["light", "color", "effects", "optics", "raw", "geometry"] {
        if h.app.ui.section_open(key) {
            h.app.ui.toggle_section(key);
        }
    }
    if !h.app.ui.section_open("detail") {
        h.app.ui.toggle_section("detail");
    }
    h.settle(JOB);
    let start = Instant::now();
    click(&mut h, "button:denoisePreview");
    let click_ms = start.elapsed().as_secs_f64() * 1000.;
    assert!(h.step_until(Duration::from_secs(600), |h| h.app.session.develop_of(id).unwrap().enhance.ai.is_some()));
    let preview_s = start.elapsed().as_secs_f64();
    h.settle(JOB);
    let rect = h.app.widgets.iter().find(|(id, _)| id == "slider:enhance.denoise").unwrap().1;
    let mut timings = Vec::new();
    let mut renders = Vec::new();
    for i in 0..6 {
        let x = rect.left() + rect.width() * (0.2 + i as f32 * 0.1);
        let start = Instant::now();
        let r = h.request("ui.drag", json!({"x":x,"y":rect.center().y,"toX":x+8.,"toY":rect.center().y,"steps":1}), T);
        assert_eq!(r["ok"], true);
        timings.push(start.elapsed().as_secs_f64() * 1000.);
        h.settle(JOB);
        renders.push(start.elapsed().as_secs_f64() * 1000.);
    }
    eprintln!(
        "AI Denoise real app: click {click_ms:.2}ms preview job {preview_s:.3}s strength drags {timings:?} settled render ms {renders:?} adapter {:?}",
        lightcraft_engine::gpu::adapter_name()
    );
    li_testkit::gpu::assert_adapter(&li_gpu::device::current().expect("shared GPU device").adapter.get_info());
}

/// Actual headless app gestures exercise both automatic tools and patch opacity without an AI host.
#[test]
fn heal_and_remove_ui_drag_use_one_local_patch_workflow() {
    use lightcraft_catalog::{Op, Photo, Source};
    use std::time::Instant;
    let mut session = lightcraft_engine::Session::new();
    session.media.file_loader = Some(Arc::new(|_, _| {
        let img = li_raster::RgbFrame::from_fn(64, 48, |x, y| {
            if x.abs_diff(32) < 3 && y.abs_diff(24) < 3 { [0.01; 3] } else { [0.25 + ((x + y) % 4) as f32 * 0.03; 3] }
        });
        Ok((img, lightcraft_pipeline::SourceInfo::default()))
    }));
    let id = session.catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: "/synthetic/ui.tif".into() }, "ui.tif", "TIFF", 64, 48, "2026-10-14");
    photo.content_hash = Some("ui-fixture".into());
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    session.execute("library.select", &json!({"ids":[id.0]})).unwrap();
    let mut h = Headless::new(LightcraftApp::new(session, Services::default()), [1200., 800.], 1.);
    assert_eq!(h.request("ui.set", json!({"view":"detail"}), T)["ok"], true);
    exec(&mut h, "panel.remove", json!({}));
    for (index, mode) in ["heal", "remove"].into_iter().enumerate() {
        click(&mut h, &format!("button:removeMode-{mode}"));
        h.app.ui.remove_size = 0.07;
        h.app.ui.remove_feather = 40.;
        let start = Instant::now();
        let x = 0.5 + index as f64 * 0.1;
        let response = h.request(
            "ui.pointer",
            json!({"events":[
                {"kind":"down","x":x,"y":0.5}, {"kind":"drag","x":x+0.03,"y":0.5},
                {"kind":"up","x":x+0.03,"y":0.5}
            ]}),
            T,
        );
        let gesture_ms = start.elapsed().as_secs_f64() * 1000.;
        assert_eq!(response["ok"], true, "{response}");
        assert!(h.app.ui.remove_draft.is_none());
        assert!(h.step_until(T, |h| spots(h).len() == index + 1));
        let arrival_ms = start.elapsed().as_secs_f64() * 1000.;
        let sp = spots(&h)[index].clone();
        assert!(sp.is_ai() && sp.patch.as_ref().is_some_and(|p| p.engine == "local"));
        assert_eq!(sp.source_offset, None);
        assert_eq!(h.app.session.active_spot, Some(index));
        assert_eq!(h.app.session.undo.last().unwrap().label, "Heal");
        h.settle(T);
        let rect = h.app.widgets.iter().find(|(id, _)| id == "slider:ui.removeOpacity").map(|(_, r)| *r);
        let rect = rect.expect("selected patch opacity slider");
        let drag = Instant::now();
        let response = h.request(
            "ui.drag",
            json!({"x":rect.center().x,"y":rect.center().y,"toX":rect.left()+rect.width()*0.25,"toY":rect.center().y,"steps":3}),
            T,
        );
        let opacity_ms = drag.elapsed().as_secs_f64() * 1000.;
        assert_eq!(response["ok"], true, "{response}");
        assert!(spots(&h)[index].opacity < 100.);
        assert_eq!(spots(&h)[index].patch, sp.patch, "opacity reuses the stored solution");
        eprintln!(
            "{mode}: brush gesture {gesture_ms:.2} ms, patch arrival {arrival_ms:.2} ms, opacity drag {opacity_ms:.2} ms, render adapter {:?}",
            lightcraft_engine::gpu::adapter_name()
        );
        exec(&mut h, "spot.select", json!({"index":null}));
        h.step();
    }
    // The owner's AI Remove interaction remains brush -> adjust -> confirm.
    h.app.session.enhance.host = Some(Arc::new(Mock));
    click(&mut h, "button:removeMode-ai");
    brush(&mut h, (0.2, 0.2), (0.25, 0.2), false);
    assert!(h.app.ui.remove_draft.is_some());
    assert!(h.app.session.enhance.jobs().is_empty());
    assert_eq!(spots(&h).len(), 2);
    click(&mut h, "button:removeDraftCancel");
    assert!(h.app.ui.remove_draft.is_none());
}
