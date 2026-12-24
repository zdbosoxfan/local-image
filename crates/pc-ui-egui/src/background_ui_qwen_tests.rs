//! Remove Background with Qwen Image 2.1, against the mock ComfyUI.

use image::{Rgba, RgbaImage};
use li_ai::mock::MockComfy;

use super::*;
use crate::ai_ui::{EngineStatus, TEST_STATUS};

const REASON: &str = "Download the Qwen Image 2.1 files first.";
const COMMAND: &str = "layer.removeBackground";

/// A mock ComfyUI the app is connected to, with or without Qwen Image 2.1, and an on-device model
/// that looks installed. Nothing here may run the on-device model.
struct Comfy {
    server: MockComfy,
    _ready: Ready,
}
impl Comfy {
    fn new(has_qwen: bool) -> Self {
        let _ready = Ready::new();
        MATTE.with(|m| *m.borrow_mut() = None);
        let server = MockComfy::start().unwrap();
        li_ai::set_service_override(Some(server.host().into()));
        let mut status = EngineStatus { checked: true, connected: true, host: server.host().into(), ..Default::default() };
        for p in li_ai::catalog::presets_for(ModelId::Qwen) {
            // One precision is enough.
            let ready = has_qwen && p.variant == "bf16";
            status.presets.insert(p.id(), if ready { Ok(()) } else { Err(REASON.into()) });
        }
        TEST_STATUS.with(|s| *s.borrow_mut() = Some(status));
        Self { server, _ready }
    }
    fn runs(&self) -> usize {
        self.server.prompts().len()
    }
}
impl Drop for Comfy {
    fn drop(&mut self) {
        li_ai::set_service_override(None);
    }
}

/// A subject on a plain background, with values 8 bits cannot hold.
fn subject(depth: SampleType) -> PhotocraftApp {
    let mut doc = Document::with_background("Photo", Size::new(96, 64), ColorMode::Rgb, depth, Color::WHITE);
    doc.layers[0].name = "Photo".into();
    doc.layers[0].locks = Default::default();
    let bounds = doc.bounds();
    let channels = doc.layers[0].surface().unwrap().channels();
    let data: Vec<f32> = (0..96 * 64)
        .flat_map(|i| {
            let inside = (30..66).contains(&(i % 96)) && (16..48).contains(&(i / 96));
            let px = if inside { [0.912_345, 0.312_345, 0.212_345, 1.0] } else { [0.112_345, 0.212_345, 0.312_345, 1.0] };
            px.into_iter().take(channels)
        })
        .collect();
    doc.layers[0].surface_mut().unwrap().write_region(bounds, &data);
    let mut s = photocraft_engine::Session::new();
    s.add_document(doc, None);
    PhotocraftApp::new(s, crate::Services::default())
}

fn doc(app: &PhotocraftApp) -> Document {
    (*app.session.active().unwrap().doc).clone()
}

fn invoke(app: &mut PhotocraftApp) -> Result<Value, String> {
    crate::menus::invoke(app, &egui::Context::default(), COMMAND, json!({}))
}

fn menu_item(app: &PhotocraftApp) -> li_commands::menu::MenuItem {
    crate::menus::menu_items(app).into_iter().find(|i| i.id == COMMAND).unwrap()
}

fn assert_cut_out(layer: &photocraft_doc::Layer) {
    let mask = layer.mask.as_ref().unwrap();
    assert!(mask.value(48, 32) > 0.99 && mask.value(3, 3) < 0.01, "{} {}", mask.value(48, 32), mask.value(3, 3));
}

#[test]
fn a_qwen_mask_keeps_every_pixel_at_every_depth_and_undoes_once() {
    let comfy = Comfy::new(true);
    for (i, depth) in [SampleType::U8, SampleType::U16, SampleType::F32].into_iter().enumerate() {
        let mut app = subject(depth);
        let before = doc(&app);
        let history = app.session.active().unwrap().history.past_len();
        run(&mut app, None).unwrap();
        assert_eq!(comfy.runs(), i + 1);
        let after = doc(&app);
        assert_eq!(after.layers[0].surface(), before.layers[0].surface(), "{depth:?}");
        assert_cut_out(&after.layers[0]);
        assert_eq!(app.session.active().unwrap().history.past_len(), history + 1);
        app.session.undo();
        assert_eq!(doc(&app), before);
    }
}

#[test]
fn a_result_without_a_cutout_is_an_error_and_changes_nothing() {
    let comfy = Comfy::new(true);
    for (alpha, error) in [(255, "no transparency"), (0, "empty")] {
        let mut app = subject(SampleType::U8);
        let before = doc(&app);
        let history = app.session.active().unwrap().history.past_len();
        let mut png = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(96, 64, Rgba([9, 9, 9, alpha])).write_to(&mut png, image::ImageFormat::Png).unwrap();
        comfy.server.queue_outputs(vec![png.into_inner(); 3]);
        let e = run(&mut app, None).unwrap_err();
        assert!(e.contains(error), "{e}");
        assert_eq!(doc(&app), before);
        assert_eq!(app.session.active().unwrap().history.past_len(), history);
    }
}

#[test]
fn stopping_a_qwen_removal_leaves_the_document_as_it_was() {
    let comfy = Comfy::new(true);
    comfy.server.delay_ms.store(30_000, Ordering::SeqCst);
    let mut app = subject(SampleType::U8);
    app.background_jobs = true;
    let before = doc(&app);
    assert_eq!(run(&mut app, None).unwrap()["pending"], true);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while comfy.runs() == 0 {
        assert!(std::time::Instant::now() < deadline, "the layer reaches ComfyUI");
        std::thread::sleep(Duration::from_millis(5));
    }
    let jobs = crate::ai_ui::ai_jobs(&app);
    assert_eq!(jobs.len(), 1);
    crate::ai_ui::stop_generation(&mut app, &jobs);
    app.session.join_cancelled_jobs();
    app.session.poll_jobs();
    assert!(!app.session.has_jobs());
    assert_eq!(doc(&app), before);
}

/// Automatic uses Qwen only while ComfyUI can run it. A pick stays, also when it cannot run.
#[test]
fn automatic_follows_comfyui_and_a_pick_stays() {
    let load = |v: Value| serde_json::from_value::<AiOptions>(v).unwrap();
    let with = |model: &str| load(json!({ "cutout_model": model }));
    for (has_qwen, automatic) in [(true, Engine::Qwen), (false, Engine::OnDevice)] {
        let _comfy = Comfy::new(has_qwen);
        // New settings, those of the retired engine choice, and a value from a later version.
        for ai in [AiOptions::default(), load(json!({"cutout_engine": "qwen-bf16"})), with("something-new")] {
            assert_eq!((engine(&ai), model_key(&ai)), (automatic, AUTO));
        }
        for (key, pick) in [(DEVICE, Engine::OnDevice), (QWEN, Engine::Qwen)] {
            let ai = with(key);
            assert_eq!((engine(&ai), model_key(&ai)), (pick, key));
            assert_eq!(load(serde_json::to_value(&ai).unwrap()), ai);
        }
        TEST_STATUS.with(|s| s.borrow_mut().as_mut().unwrap().connected = false);
        assert_eq!(engine(&AiOptions::default()), Engine::OnDevice);
        assert_eq!(engine(&with(QWEN)), Engine::Qwen);
    }
}

#[test]
fn a_picked_qwen_that_cannot_run_says_why_and_runs_nothing() {
    let comfy = Comfy::new(false);
    let mut h = harness();
    h.state_mut().ui.ai.cutout_model = QWEN.into();
    h.run_steps(4);
    let area = properties_rect(&h);
    in_rect(&h, REASON, area);
    let at = in_rect(&h, "Remove Background", area);
    assert!(h.query_all_by_label("Remove Background").find(|n| n.rect().contains(at)).unwrap().accesskit_node().is_disabled());
    let before = doc(h.state());
    let item = menu_item(h.state());
    assert_eq!((item.enabled, item.tooltip.as_deref()), (false, Some(REASON)));
    assert_eq!(run(h.state_mut(), None).unwrap_err(), REASON);
    assert_eq!(invoke(h.state_mut()).unwrap_err(), REASON);
    assert_eq!(doc(h.state()), before);
    assert_eq!(comfy.runs(), 0);
}

/// The menu runs the same model as the button and makes the layer mask it always made.
#[test]
fn the_menu_command_follows_the_model() {
    let comfy = Comfy::new(true);
    let mut app = subject(SampleType::U8);
    app.ui.ai.cutout_output = "white".into();
    let item = menu_item(&app);
    assert!(item.enabled && item.tooltip.unwrap().contains("Qwen Image 2.1 · ComfyUI"));
    invoke(&mut app).unwrap();
    assert_eq!(comfy.runs(), 1);
    assert_eq!(doc(&app).layers.len(), 1);
    assert_cut_out(&doc(&app).layers[0]);
    assert_eq!(app.ui.ai.cutout_output, "white");
    app.session.undo();

    // Qwen cannot take a smart object, which the on-device command can.
    app.run("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    assert_eq!(menu_qwen(&app), None);
    app.ui.ai.cutout_model = QWEN.into();
    let why = menu_qwen(&app).unwrap().unwrap_err();
    assert!(why.contains("needs a pixel layer"), "{why}");
    assert!(!menu_item(&app).enabled);
    assert_eq!(invoke(&mut app).unwrap_err(), why);
    app.ui.ai.cutout_model = DEVICE.into();
    assert_eq!(menu_qwen(&app), None);
    assert_eq!(comfy.runs(), 1);
}

/// Without Qwen Image 2.1 there is no model to choose; with it every surface names what will run.
#[test]
fn the_model_choice_appears_with_qwen_and_is_shared() {
    let comfy = Comfy::new(false);
    let mut h = harness();
    assert!(h.query_by_value("Automatic").is_none());
    assert!(h.query_by_label_contains(model().label).is_some());
    drop(comfy);
    let _comfy = Comfy::new(true);
    h.state_mut().ui.tool = Tool::AiCutout;
    h.run_steps(4);
    let toolbar = Rect::from_min_max(Pos2::ZERO, egui::pos2(3200.0, 80.0));
    for area in [properties_rect(&h), toolbar] {
        in_rect(&h, &qwen_line(), area);
        in_rect(&h, "Automatic", area);
    }
    let area = properties_rect(&h);
    choose(&mut h, "Automatic", "On this computer", area);
    assert_eq!(h.state().ui.ai.cutout_model, DEVICE);
    in_rect(&h, "On this computer", toolbar);
    assert!(h.query_by_label(&qwen_line()).is_none());
    h.state_mut().ui.tool = Tool::Move;
    h.run_steps(4);
    let at = h.get_by_label("Background removal options").rect().center();
    click(&mut h, at);
    let at = h.get_by_label("Qwen 2.1 on ComfyUI").rect().center();
    click(&mut h, at);
    assert_eq!(h.state().ui.ai.cutout_model, QWEN);
}

/// Pixels being moved land first, as before any other command, and the removal sees them there.
#[test]
fn a_removal_keeps_pixels_that_are_being_moved() {
    let _comfy = Comfy::new(true);
    let floating = || {
        let mut app = subject(SampleType::U8);
        app.run("select.rect", json!({"x": 30, "y": 16, "width": 36, "height": 32})).unwrap();
        app.run("select.float", json!({"dx": 8, "dy": 4})).unwrap();
        app
    };
    let mut control = floating();
    let start = doc(&control);
    control.run("select.drop", json!({})).unwrap();
    let moved = doc(&control).layers[0].surface().cloned();
    assert_ne!(moved.as_ref(), start.layers[0].surface());
    for (menu, background) in [(true, false), (true, true), (false, false)] {
        let mut app = floating();
        app.background_jobs = background;
        let history = app.session.active().unwrap().history.past_len();
        if menu { invoke(&mut app) } else { run(&mut app, None) }.unwrap();
        land(&mut app);
        let after = doc(&app);
        assert_eq!(after.layers[0].surface(), moved.as_ref(), "menu {menu}, background {background}");
        assert!(after.layers[0].mask.is_some());
        assert_eq!(app.session.active().unwrap().history.past_len(), history + 2);
        app.session.undo();
        assert_eq!(doc(&app).layers[0].surface(), moved.as_ref());
        app.session.undo();
        assert_eq!(doc(&app).layers[0].surface(), start.layers[0].surface());
    }
}

/// Lets a removal that runs in the background finish.
fn land(app: &mut PhotocraftApp) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while app.session.has_jobs() {
        assert!(std::time::Instant::now() < deadline, "the removal ends");
        crate::jobs_ui::tick(app, &egui::Context::default());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An action recorded from the menu replays the engine's command, which runs on this computer.
#[test]
fn a_recorded_menu_removal_replays_on_this_computer() {
    let comfy = Comfy::new(true);
    for (i, background) in [false, true].into_iter().enumerate() {
        let disc = photocraft_engine::seg::MockModel::new(None, |w, h| {
            Some((0..w * h).map(|i| f32::from((30..66).contains(&(i % w)) && (h / 4..h * 3 / 4).contains(&(i / w)))).collect())
        });
        photocraft_engine::seg::mock_subject_model_on_thread(Some(disc.clone()));
        let mut app = subject(SampleType::U8);
        app.background_jobs = background;
        app.run("actions.record", json!({"name": "Cut out"})).unwrap();
        invoke(&mut app).unwrap();
        land(&mut app);
        assert_eq!(app.run("actions.stop", json!({})).unwrap()["steps"], 1, "background {background}");
        assert_eq!(app.session.journal.last(), Some(&(COMMAND.to_owned(), json!({}))));
        app.session.undo();
        assert!(doc(&app).layers[0].mask.is_none());
        app.background_jobs = false;
        app.run("actions.play", json!({"action": "Cut out"})).unwrap();
        assert!(doc(&app).layers[0].mask.is_some());
        assert_eq!((comfy.runs(), disc.calls()), (i + 1, 1));
    }
    photocraft_engine::seg::mock_subject_model_on_thread(None);
}

/// A subject model finds something in an empty layer too, so ComfyUI is not asked.
#[test]
fn an_empty_layer_is_refused_before_comfyui_is_asked() {
    let comfy = Comfy::new(true);
    let mut app = subject(SampleType::U8);
    app.run("layer.new.layer", json!({})).unwrap();
    let before = doc(&app);
    for error in [invoke(&mut app).unwrap_err(), run(&mut app, None).unwrap_err()] {
        assert!(error.contains("the layer is empty"), "{error}");
    }
    assert_eq!(doc(&app), before);
    assert_eq!(comfy.runs(), 0);
}

/// Three results that all keep half of the background, so that no run gives a clean cutout.
fn queue_doubtful(comfy: &Comfy) {
    let mut png = std::io::Cursor::new(Vec::new());
    RgbaImage::from_fn(96, 64, |x, _| Rgba([9, 9, 9, [128, 255, 0][x as usize / 32]])).write_to(&mut png, image::ImageFormat::Png).unwrap();
    comfy.server.queue_outputs(vec![png.into_inner(); 3]);
}

/// `subject` in the first tab and in view, with a second photo beside it.
fn two_photos(background: bool) -> PhotocraftApp {
    let mut app = subject(SampleType::U8);
    app.background_jobs = background;
    let mut other = doc(&subject(SampleType::U8));
    other.name = "Other".into();
    app.session.add_document(other, None);
    app.session.set_active(0);
    app
}

fn notice_titles(app: &PhotocraftApp) -> Vec<&str> {
    app.ui.notices.iter().map(|n| n.title.as_str()).collect()
}

/// A cutout that is still not clean after every run is kept, with a notice that names its document,
/// whichever one is in view by then; a clean one has none.
#[test]
fn a_doubtful_removal_lands_with_a_notice() {
    let comfy = Comfy::new(true);
    for background in [false, true] {
        let mut app = two_photos(background);
        run(&mut app, None).unwrap();
        land(&mut app);
        assert!(app.ui.notices.is_empty());
        app.session.undo();
        queue_doubtful(&comfy);
        run(&mut app, None).unwrap();
        app.session.set_active(1);
        land(&mut app);
        assert_eq!(notice_titles(&app), ["The cutout in Photo may be incomplete."], "background {background}");
        assert!(doc(&app).layers[0].mask.is_none());
        app.session.set_active(0);
        assert!(doc(&app).layers[0].mask.is_some());
    }
    assert_eq!(comfy.runs(), 2 * (1 + 3));
}

/// The next removal on a document takes away the notice about its earlier cutout, and no other.
/// That holds for the on-device menu command too, which the notice suggests.
#[test]
fn another_removal_takes_the_documents_earlier_notice_away() {
    let comfy = Comfy::new(true);
    let half = photocraft_engine::seg::MockModel::new(None, |w, h| Some((0..w * h).map(|i| f32::from(i % w < w / 2)).collect()));
    photocraft_engine::seg::mock_subject_model_on_thread(Some(half.clone()));
    for (background, on_device) in [(false, false), (true, false), (false, true)] {
        let mut app = two_photos(background);
        for i in [0, 1] {
            app.session.set_active(i);
            queue_doubtful(&comfy);
            run(&mut app, None).unwrap();
            land(&mut app);
        }
        assert_eq!(app.ui.notices.len(), 2, "background {background}");
        app.session.set_active(0);
        if on_device {
            app.ui.ai.cutout_model = DEVICE.into();
            invoke(&mut app).unwrap();
        } else {
            run(&mut app, None).unwrap();
        }
        // In the background it goes when the removal starts.
        assert_eq!(notice_titles(&app), ["The cutout in Other may be incomplete."], "background {background}, on device {on_device}");
        land(&mut app);
        assert_eq!(notice_titles(&app), ["The cutout in Other may be incomplete."], "background {background}, on device {on_device}");
    }
    photocraft_engine::seg::mock_subject_model_on_thread(None);
    assert_eq!(half.calls(), 1);
}
