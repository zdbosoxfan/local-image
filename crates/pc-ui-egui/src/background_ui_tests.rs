use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egui::{Event, Modifiers, PointerButton, Pos2, Rect};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use photocraft_doc::{Color, ColorMode, SampleType, Size};
use photocraft_engine::cutout_cmds::{BackgroundOutput, apply_output};
use photocraft_geom::Rect as ImageRect;
use photocraft_raster::Surface;

use super::*;
use crate::state::Tool;

thread_local! {
    /// Stands in for the installed on-device model, which tests must not depend on.
    pub(super) static MODEL_READY: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static MATTE: RefCell<Option<Surface>> = const { RefCell::new(None) };
    /// While set and false, the injected removal waits for it.
    static GATE: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    static REQUESTS: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
}

/// Inject only the model's matte; the real shared engine output still edits the document.
/// This makes UI clicks and requests testable without installed models.
pub(super) fn injected_work(
    app: &PhotocraftApp,
    cmd: &str,
    p: &Value,
) -> Option<impl FnOnce(&mut Document, &JobCtl) -> photocraft_engine::Result<LayerId> + Send + 'static> {
    let matte = MATTE.with(|m| m.borrow().clone())?;
    let gate = GATE.with(|g| g.borrow().clone());
    REQUESTS.with(|r| r.borrow_mut().push((cmd.to_owned(), p.clone())));
    let id = p["layer"].as_u64().map(LayerId).or(app.session.active()?.active_layer)?;
    let output = BackgroundOutput::from_params(p, cmd).unwrap();
    Some(move |doc: &mut Document, ctx: &JobCtl| {
        while gate.as_ref().is_some_and(|open| !open.load(Ordering::Relaxed)) {
            ctx.check()?;
            std::thread::sleep(Duration::from_millis(1));
        }
        apply_output(doc, id, matte, &output, ctx)
    })
}

/// Holds the AI test lock, with the engine status and the model readiness stood in for.
struct Ready {
    _lock: std::sync::MutexGuard<'static, ()>,
}
impl Ready {
    fn new() -> Self {
        let lock = crate::ai_ui::AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let st = crate::ai_ui::EngineStatus { checked: true, connected: true, ..Default::default() };
        crate::ai_ui::TEST_STATUS.with(|s| *s.borrow_mut() = Some(st));
        MODEL_READY.with(|r| r.set(Some(true)));
        let mut matte = Surface::new(photocraft_color::PixelFormat::GRAY8);
        matte.write_region(ImageRect::new(2, 1, 8, 5), &[1.0; 24]);
        MATTE.with(|m| *m.borrow_mut() = Some(matte));
        REQUESTS.with(|r| r.borrow_mut().clear());
        Self { _lock: lock }
    }
}
impl Drop for Ready {
    fn drop(&mut self) {
        crate::ai_ui::TEST_STATUS.with(|s| *s.borrow_mut() = None);
        MODEL_READY.with(|r| r.set(None));
        MATTE.with(|m| *m.borrow_mut() = None);
        GATE.with(|g| *g.borrow_mut() = None);
        REQUESTS.with(|r| r.borrow_mut().clear());
    }
}

fn app() -> PhotocraftApp {
    let mut doc = Document::with_background("Photo", Size::new(12, 8), ColorMode::Rgb, SampleType::F32, Color::WHITE);
    doc.layers[0].name = "Photo".into();
    doc.layers[0].locks = Default::default();
    let data: Vec<_> = (0..96).flat_map(|i| [i as f32 / 96.0, 0.2, 0.7, 1.0]).collect();
    let bounds = doc.bounds();
    doc.layers[0].surface_mut().unwrap().write_region(bounds, &data);
    let mut s = photocraft_engine::Session::new();
    s.add_document(doc, None);
    let mut app = PhotocraftApp::new(s, crate::Services::default());
    app.ui.tool = Tool::Move;
    for group in
        [crate::dock::Group::Color, crate::dock::Group::Character, crate::dock::Group::Navigator, crate::dock::Group::History, crate::dock::Group::Layers]
    {
        app.ui.dock.set_collapsed(group, true);
    }
    app.ui.dock.heights.insert(crate::dock::Group::Properties, 700.0);
    app
}

fn harness() -> Harness<'static, PhotocraftApp> {
    let app = app();
    let mut h = Harness::builder().with_size(vec2(3200.0, 1100.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        app
    });
    h.run_steps(6);
    h
}

fn click(h: &mut Harness<'_, PhotocraftApp>, at: Pos2) {
    h.hover_at(at);
    h.step();
    h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(4);
}

fn properties_rect(h: &Harness<'_, PhotocraftApp>) -> Rect {
    let headers = crate::props_layout::sections_drawn(&h.ctx);
    let start = headers.iter().find(|(n, _)| n == "Remove Background").unwrap().1;
    let end = headers.iter().find(|(n, _)| n == "Quick Actions").unwrap().1;
    Rect::from_min_max(start.left_bottom(), end.right_top())
}

fn in_rect(h: &Harness<'_, PhotocraftApp>, label: &str, area: Rect) -> Pos2 {
    h.query_all_by_label(label)
        .chain(h.query_all_by_value(label))
        .map(|n| n.rect())
        .find(|r| area.contains(r.center()))
        .unwrap_or_else(|| panic!("missing {label} in {area:?}"))
        .center()
}

fn choose(h: &mut Harness<'_, PhotocraftApp>, old: &str, new: &str, area: Rect) {
    let at = in_rect(h, old, area);
    click(h, at);
    let at = h
        .query_all_by_label(new)
        .map(|n| n.rect())
        .find(|r| h.ctx.layer_id_at(r.center()).is_some_and(|l| l.order == egui::Order::Foreground))
        .expect("dropdown option")
        .center();
    click(h, at);
}

#[test]
fn background_ui_properties_clicks_every_output_and_undoes_once() {
    let _ready = Ready::new();
    for (key, label) in OUTPUTS {
        let mut h = harness();
        if key != "mask" {
            let area = properties_rect(&h);
            choose(&mut h, "Layer mask", label, area);
        }
        assert_eq!(h.state().ui.ai.cutout_output, key);
        let before = h.state().session.active().unwrap().doc.clone();
        let id = before.layers[0].id;
        let history = h.state().session.active().unwrap().history.past_len();
        let at = in_rect(&h, "Remove Background", properties_rect(&h));
        click(&mut h, at);
        let (cmd, p) = REQUESTS.with(|r| r.borrow().last().unwrap().clone());
        assert_eq!(cmd, "layer.removeBackground");
        assert_eq!(p["output"], key);
        assert_eq!(p["layer"], id.0);
        let s = &h.state().session;
        let st = s.active().unwrap();
        assert_eq!(st.history.past_len(), history + 1);
        let layer = st.doc.layer(st.active_layer.unwrap()).unwrap();
        if key == "transparent" {
            assert!(layer.mask.is_none());
            assert_eq!(layer.surface().unwrap().rgba(0, 0)[3], 0.0);
            assert_eq!(layer.surface().unwrap().rgba(3, 2)[3], 1.0);
        } else {
            assert_eq!(layer.mask.as_ref().unwrap().value(0, 0), 0.0);
            assert_eq!(layer.mask.as_ref().unwrap().value(3, 2), 1.0);
        }
        assert_eq!(st.doc.layers.len(), if matches!(key, "mask" | "transparent") { 1 } else { 2 });
        if key == "newLayer" {
            assert!(!st.doc.layer(id).unwrap().visible);
        }
        h.state_mut().session.undo();
        assert_eq!(h.state().session.active().unwrap().doc, before);
    }
}

/// The click returns while the removal still runs; it then lands as one undo step, or, stopped
/// from the status bar's job list, leaves the document as it was.
#[test]
fn background_ui_removal_runs_in_the_background_and_can_be_stopped() {
    let _ready = Ready::new();
    for stop in [false, true] {
        let gate = Arc::new(AtomicBool::new(false));
        GATE.with(|g| *g.borrow_mut() = Some(gate.clone()));
        let mut h = harness();
        h.state_mut().background_jobs = true;
        let before = h.state().session.active().unwrap().doc.clone();
        let history = h.state().session.active().unwrap().history.past_len();
        let at = in_rect(&h, "Remove Background", properties_rect(&h));
        click(&mut h, at);
        let jobs = crate::ai_ui::ai_jobs(h.state());
        let [job] = jobs[..] else { panic!("one removal is running: {jobs:?}") };
        assert_eq!(h.state().session.active().unwrap().doc, before);
        assert!(!can_remove(h.state()), "a second removal waits for the first");
        if stop {
            crate::ai_ui::stop_generation(h.state_mut(), &[job]);
        }
        gate.store(true, Ordering::Relaxed);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while h.state().session.has_jobs() {
            assert!(std::time::Instant::now() < deadline, "the removal ends");
            h.step();
        }
        h.state_mut().session.join_cancelled_jobs();
        h.run_steps(2);
        let st = h.state().session.active().unwrap();
        if stop {
            assert_eq!(st.doc, before);
            assert_eq!(st.history.past_len(), history);
        } else {
            assert_eq!(st.history.past_len(), history + 1);
            let mask = st.doc.layers[0].mask.as_ref().unwrap();
            assert_eq!((mask.value(0, 0), mask.value(3, 2)), (0.0, 1.0));
            h.state_mut().session.undo();
            assert_eq!(h.state().session.active().unwrap().doc, before);
        }
    }
}

#[test]
fn background_ui_surfaces_share_settings_and_requests() {
    let _ready = Ready::new();
    let mut h = harness();
    h.state_mut().ui.tool = Tool::AiCutout;
    h.run_steps(4);
    let area = properties_rect(&h);
    choose(&mut h, "Layer mask", "White background", area);
    let toolbar = Rect::from_min_max(Pos2::ZERO, egui::pos2(3200.0, 80.0));
    in_rect(&h, "White background", toolbar);
    // Changing the options bar immediately updates Properties.
    choose(&mut h, "White background", "Blur background", toolbar);
    assert_eq!(h.state().ui.ai.cutout_output, "blur");
    in_rect(&h, "Blur background", properties_rect(&h));
    h.state_mut().ui.tool = Tool::Move;
    h.run_steps(4);
    let at = h.get_by_label("Background removal options").rect().center();
    click(&mut h, at);
    let at = h.get_by_label("Cutout on a new layer").rect().center();
    click(&mut h, at);
    assert_eq!(h.state().ui.ai.cutout_output, "newLayer");
    in_rect(&h, "Cutout on a new layer", properties_rect(&h));
    h.key_press(egui::Key::Escape);
    h.run_steps(4);
    let bar = h.ctx.memory(|m| m.area_rect(egui::Id::new("li-context-bar"))).unwrap();
    let at = in_rect(&h, "Remove Background", bar);
    click(&mut h, at);
    let (_, p) = REQUESTS.with(|r| r.borrow().last().unwrap().clone());
    assert_eq!(p["output"], "newLayer");
    let st = h.state().session.active().unwrap();
    assert_eq!(st.doc.layers.len(), 2);
    assert!(!st.doc.layers[0].visible);
    assert!(st.doc.layers[1].mask.is_some());
    h.state_mut().session.undo();
    h.state_mut().ui.tool = Tool::AiCutout;
    h.run_steps(4);
    in_rect(&h, "Cutout on a new layer", toolbar);
    let at = in_rect(&h, "Remove Background", toolbar);
    click(&mut h, at);
    let (_, p) = REQUESTS.with(|r| r.borrow().last().unwrap().clone());
    assert_eq!(p["output"], "newLayer");
    assert_eq!(h.state().session.active().unwrap().doc.layers.len(), 2);
}

#[test]
fn background_ui_colour_picker_and_blur_drag_reach_the_request() {
    let _ready = Ready::new();
    let mut h = harness();
    let area = properties_rect(&h);
    choose(&mut h, "Layer mask", "Colour background", area);
    let at = in_rect(&h, "Background colour", properties_rect(&h));
    click(&mut h, at);
    let picker = h
        .ctx
        .memory(|m| {
            m.areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|l| l.order == egui::Order::Foreground && l.id != egui::Id::new("li-context-bar"))
                .find_map(|l| m.area_rect(l.id))
        })
        .unwrap();
    click(&mut h, picker.min + vec2(60.0, picker.height() * 0.3));
    assert_ne!(h.state().ui.ai.cutout_color, [1.0; 3]);
    h.key_press(egui::Key::Escape);
    h.run_steps(4);
    let at = in_rect(&h, "Remove Background", properties_rect(&h));
    click(&mut h, at);
    let p = REQUESTS.with(|r| r.borrow().last().unwrap().1.clone());
    assert_eq!(p["color"], json!(h.state().ui.ai.cutout_color));
    let area = properties_rect(&h);
    choose(&mut h, "Colour background", "Blur background", area);
    let at = in_rect(&h, "Background blur amount", properties_rect(&h));
    let before = h.state().ui.ai.cutout_blur;
    h.hover_at(at);
    h.step();
    h.event(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    for i in 1..=5 {
        h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: at + vec2(25.0, 0.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(4);
    assert!(h.state().ui.ai.cutout_blur > before);
    let at = in_rect(&h, "Remove Background", properties_rect(&h));
    click(&mut h, at);
    let p = REQUESTS.with(|r| r.borrow().last().unwrap().1.clone());
    assert_eq!(p["amount"], json!(h.state().ui.ai.cutout_blur));
}

#[test]
fn background_ui_unready_model_disables_removal_and_sections_collapse() {
    MODEL_READY.with(|r| r.set(Some(false)));
    let mut h = harness();
    let disabled = |h: &Harness<'_, PhotocraftApp>, area: Rect| {
        let at = in_rect(h, "Remove Background", area);
        h.query_all_by_label("Remove Background").find(|n| n.rect().contains(at)).unwrap().accesskit_node().is_disabled()
    };
    assert!(disabled(&h, properties_rect(&h)));
    let header = crate::props_layout::sections_drawn(&h.ctx).into_iter().find(|(n, _)| n == "Remove Background").unwrap().1;
    click(&mut h, header.center());
    assert_eq!(h.ctx.data(|d| d.get_temp::<bool>(egui::Id::new(("props-section", "remove-background")))), Some(false));
    assert!(h.query_by_value("Layer mask").is_none());
    h.state_mut().ui.tool = Tool::AiCutout;
    h.run_steps(4);
    let toolbar = Rect::from_min_max(Pos2::ZERO, egui::pos2(3200.0, 80.0));
    assert!(disabled(&h, toolbar));
    MODEL_READY.with(|r| r.set(None));
}

#[test]
fn background_ui_background_and_studio_properties_offer_removal() {
    let _ready = Ready::new();
    for theme in [crate::theme::ThemeKind::ProMedium, crate::theme::ThemeKind::Studio] {
        for background in [false, true] {
            let mut h = harness();
            if background {
                h.state_mut()
                    .session
                    .edit("Background", |doc, _| {
                        doc.layers[0].name = "Background".into();
                        doc.layers[0].locks.transparency = true;
                        doc.layers[0].locks.position = true;
                        Ok(())
                    })
                    .unwrap();
                h.ctx.data_mut(|d| {
                    for id in ["canvas", "rulers", "guides"] {
                        d.insert_temp(egui::Id::new(("doc-props-section", id)), false);
                    }
                });
            }
            let ctx = h.ctx.clone();
            h.state_mut().set_theme(&ctx, theme);
            h.run_steps(6);
            let header = crate::props_layout::sections_drawn(&h.ctx)
                .into_iter()
                .find(|(n, _)| n == "Remove Background")
                .expect("section in Studio and document Properties")
                .1;
            let at = h.query_all_by_label("Remove Background").map(|n| n.rect()).find(|r| r.top() > header.bottom()).unwrap().center();
            click(&mut h, at);
            let st = h.state().session.active().unwrap();
            assert!(st.doc.layers[0].mask.is_some());
            assert!(!st.doc.layers[0].locks.transparency || !background);
        }
    }
}

#[test]
fn background_ui_requests_keep_output_parameters() {
    let mut ai = crate::ai_ui::AiOptions { cutout_color: [0.2, 0.3, 0.4], cutout_blur: 23.0, ..Default::default() };
    for (output, _) in OUTPUTS {
        ai.cutout_output = output.into();
        let (cmd, p) = request(&ai, Some(7));
        assert_eq!(cmd, "layer.removeBackground");
        assert_eq!(p["engine"], "learned");
        assert_eq!(p["output"], output);
        assert_eq!(p["layer"], 7);
        assert_eq!(p.get("color").cloned(), if output == "color" { Some(json!(ai.cutout_color)) } else { None });
        assert_eq!(p.get("amount").cloned(), if output == "blur" { Some(json!(ai.cutout_blur)) } else { None });
    }
}

#[test]
fn background_ui_old_settings_load_and_new_settings_roundtrip() {
    let ai: crate::ai_ui::AiOptions = serde_json::from_value(json!({"cutout_engine":"qwen-bf16","cutout_hint":"dog"})).unwrap();
    assert_eq!(ai.cutout_output, "mask");
    assert_eq!(ai.cutout_blur, 12.0);
    assert_eq!(ai.cutout_color, [1.0; 3]);
    let ai = crate::ai_ui::AiOptions { cutout_output: "color".into(), cutout_color: [0.1, 0.2, 0.3], ..ai };
    assert_eq!(serde_json::from_value::<crate::ai_ui::AiOptions>(serde_json::to_value(&ai).unwrap()).unwrap(), ai);
}

#[test]
fn background_ui_option_defaults() {
    let options: crate::ai_ui::AiOptions = serde_json::from_value(json!({})).unwrap();
    assert!(options.cutout_refine);
    assert!(!options.cutout_decontaminate);
}

/// Preferences saved with the Fast / Better Quality choice load, and every one of them runs the
/// Subject function's model, with no tier in the request.
#[test]
fn background_ui_old_tier_settings_load_and_run_the_subject_model() {
    for engine in ["fast", "better", "qwen-bf16"] {
        let ai: crate::ai_ui::AiOptions = serde_json::from_value(json!({"cutout_engine": engine, "cutout_output": "white"})).unwrap();
        assert_eq!(ai.cutout_output, "white", "{engine}");
        let (_, p) = request(&ai, None);
        assert!(p.get("tier").is_none(), "{engine}");
        assert!(serde_json::to_value(&ai).unwrap().get("cutout_engine").is_none(), "{engine} is not saved again");
    }
    assert_eq!(model().group, Some(li_seg::Group::Subject));
}

#[test]
fn background_ui_batch_binds_the_saved_options() {
    let _ready = Ready::new();
    let mut h = harness();
    crate::generate_ui::open_batch();
    h.run_steps(6);
    // Batch and Properties both bind to exactly the same saved AiOptions.
    let batch_area =
        h.query_all_by_label("Remove Backgrounds").map(|n| n.rect()).max_by(|a, b| (a.width() * a.height()).total_cmp(&(b.width() * b.height()))).unwrap();
    let at = h.query_all_by_label(EDGE_REFINEMENT.0).map(|n| n.rect()).find(|r| batch_area.contains(r.center())).unwrap().center();
    click(&mut h, at);
    assert!(!h.state().ui.ai.cutout_refine);
    let at = h.query_all_by_label(COLOUR_CLEANUP.0).map(|n| n.rect()).find(|r| batch_area.contains(r.center())).unwrap().center();
    click(&mut h, at);
    assert!(h.state().ui.ai.cutout_decontaminate);
    let at = h.get_by_label("Close window").rect().center();
    click(&mut h, at);
    assert!(!h.state().ui.ai.cutout_refine && h.state().ui.ai.cutout_decontaminate);
    let options = h.state().ui.ai.clone();
    let roundtrip: crate::ai_ui::AiOptions = serde_json::from_value(serde_json::to_value(&options).unwrap()).unwrap();
    assert_eq!(roundtrip, options);
}

#[test]
#[ignore = "opt-in real app cutout timing, LOCAL_IMAGE_SEG_MODELS, LOCAL_IMAGE_ORT_DYLIB and BGREMOVE_PHOTO"]
fn background_ui_real_app_timing() {
    let path = std::path::PathBuf::from(std::env::var_os("BGREMOVE_PHOTO").expect("BGREMOVE_PHOTO"));
    let image = photocraft_engine::ai_cmds::file_rgba_srgb(&path).unwrap();
    let mut times = Vec::new();
    for _ in 0..3 {
        let mut doc = Document::new("Timing", Size::new(image.width(), image.height()), ColorMode::Rgb, SampleType::U8);
        let layer = photocraft_engine::ai_cmds::layer_from_rgba(&doc, "Photo", &image, 0, 0).unwrap();
        let id = doc.insert_above(None, layer);
        let start = std::time::Instant::now();
        apply_cutout(&mut doc, id, &crate::ai_ui::AiOptions::default(), &JobCtl::new()).unwrap();
        times.push(start.elapsed().as_secs_f64());
        assert!(doc.layer(id).unwrap().mask.is_some());
    }
    println!("REAL_APP {} seconds={times:?}", model().id);
}

#[test]
fn background_ui_shared_field_labels_have_existing_translations() {
    for language in li_i18n::Lang::ALL.into_iter().filter(|l| l.complete_menus()) {
        for label in [EDGE_REFINEMENT.0, COLOUR_CLEANUP.0] {
            assert!(li_i18n::has(language, label), "{}: {label}", language.code());
        }
    }
}

#[path = "background_ui_qwen_tests.rs"]
mod qwen;
