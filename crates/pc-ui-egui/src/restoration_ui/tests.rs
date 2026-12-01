use super::*;
use egui::{Event, Modifiers, PointerButton};
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};
use image::Rgba;
use serde_json::json;

// Reuse the existing CPU mesh painter so the compact modal artifact needs no GPU or inference.
/// The shared CPU kittest renderer (`li-testkit`): no GPU or window.
fn cpu_renderer() -> li_testkit::SoftpaintRenderer {
    li_testkit::SoftpaintRenderer::with_clear_from(|ctx: &egui::Context| crate::theme::Tokens::get(ctx).canvas)
}

fn harness() -> Harness<'static, PhotocraftApp> {
    harness_at(vec2(1200.0, 850.0), 1.0)
}

fn harness_at(size: egui::Vec2, ppp: f32) -> Harness<'static, PhotocraftApp> {
    let mut session = photocraft_engine::Session::new();
    session.execute("file.new", json!({"width": 64, "height": 48})).unwrap();
    session.execute("edit.fill", json!({"color": "#334455"})).unwrap();
    let mut h = Harness::builder().with_size(size).with_pixels_per_point(ppp).with_max_steps(64).renderer(cpu_renderer()).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        PhotocraftApp::new(session, crate::Services::default())
    });
    let mut settings = li_ai::AiSettings::default();
    settings.model_directory = installed_models().to_string_lossy().into();
    let backend = &mut h.state_mut().restoration.backend;
    backend.settings = Some(settings);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    backend.ack_file = Some(std::env::temp_dir().join(format!("li-restoration-acks-{}-{stamp}.json", std::process::id())));
    h.run_steps(4);
    h
}

/// A model folder where both local Restore pins count as installed: sparse files of the
/// pinned size, so the dialog's readiness check is the real one and nothing is downloaded.
fn installed_models() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/restoration-ui-models");
        for pin in [li_seg::restoration::DD_COLOR, li_seg::restoration::SCRATCHES] {
            if !pin.installed(&dir) {
                let path = pin.path(&dir);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let staged = path.with_extension(format!("{}.part", std::process::id()));
                std::fs::File::create(&staged).unwrap().set_len(pin.bytes).unwrap();
                std::fs::rename(staged, path).unwrap();
            }
        }
        dir
    })
    .clone()
}

/// The model file the next Import Restore model… dialog picks.
fn will_pick(h: &mut Harness<'_, PhotocraftApp>, path: std::path::PathBuf) {
    let path = path.to_string_lossy().into_owned();
    h.state_mut().services.file_dialog = Some(crate::file_dialog::answering(move |request| {
        assert_eq!(request, crate::ai_ui::onnx_request());
        Some(crate::FileDialogAnswer::Paths(vec![path.clone()]))
    }));
}

fn open_menu(h: &mut Harness<'_, PhotocraftApp>) {
    h.get_by_label("Filter").click();
    h.run_steps(3);
    h.get_by_label("AI ⏵").hover();
    h.run_steps(4);
    h.get_by_label("Restore…").click();
    h.run_steps(4);
    assert!(h.state().restoration.open);
}

/// Clicks Preview with `make` answering on the worker in place of the models, and waits.
fn run_preview(h: &mut Harness<'_, PhotocraftApp>, make: impl Fn() -> Preview + Send + Sync + 'static) {
    h.state_mut().restoration.backend.preview = Some(Arc::new(move || Ok(make())));
    h.run_steps(1);
    h.get_by_label("Preview restoration").click();
    h.run_steps(1);
    let start = Instant::now();
    while h.state().restoration.pending.is_some() {
        assert!(start.elapsed() < Duration::from_secs(10), "preview worker finishes");
        std::thread::sleep(Duration::from_millis(5));
        h.run_steps(1);
    }
    h.run_steps(2);
}

fn inject(h: &mut Harness<'_, PhotocraftApp>) {
    run_preview(h, || Preview::Image(RgbaImage::from_pixel(64, 48, Rgba([180, 100, 70, 128]))));
    assert!(h.state().restoration.result.is_some(), "preview button must run");
}

#[test]
fn restoration_ui_menu_task_preview_split_apply_and_one_undo() {
    let mut h = harness();
    open_menu(&mut h);
    let before = h.state().session.active().unwrap().doc.clone();
    let history = h.state().session.active().unwrap().history.past_len();
    h.get_by_label("Clean up scan").click();
    h.run_steps(2);
    assert_eq!(h.state().restoration.task, Task::Scan);
    inject(&mut h);
    assert_eq!(h.state().session.active().unwrap().doc, before, "preview edits no pixels");
    let rect = h.get_by_label("Before / after split").rect();
    let a = egui::pos2(rect.left() + 20.0, rect.center().y);
    let b = egui::pos2(rect.left() + 90.0, rect.center().y);
    h.hover_at(a);
    h.step();
    h.event(Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.event(Event::PointerMoved(b));
    h.step();
    h.event(Event::PointerButton { pos: b, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    assert_ne!(h.state().restoration.split, 0.5, "drag actually changes the split");
    h.get_by_label("Apply as new layer").click();
    h.run_steps(3);
    let d = h.state().session.active().unwrap();
    assert_eq!(d.doc.layers.len(), before.layers.len() + 1);
    assert_eq!(d.history.past_len(), history + 1);
    assert_eq!(d.doc.layers[0].content, before.layers[0].content, "source pixels stay untouched");
    assert!(!d.doc.layers[0].visible, "the original composite must not double partially transparent output");
    let applied = photocraft_engine::ai_cmds::flatten_rgba(&d.doc).unwrap();
    assert_eq!(applied.get_pixel(10, 10).0, [180, 100, 70, 128]);
    assert_eq!(d.doc.layer(d.active_layer.unwrap()).unwrap().name, "Restoration: Clean up scan");
    assert!(!h.state().restoration.open);
    h.state_mut().run("edit.undo", json!({})).unwrap();
    assert_eq!(h.state().session.active().unwrap().doc, before);
    h.state_mut().run("edit.redo", json!({})).unwrap();
    assert_eq!(h.state().session.active().unwrap().doc.layers.len(), before.layers.len() + 1);
}

#[test]
fn restoration_modal_first_menu_click_stays_under_pointer_at_fractional_scales() {
    for size in [vec2(760., 480.), vec2(1200., 850.)] {
        for ppp in [1.0, 1.25, 2.0] {
            let mut h = harness_at(size, ppp);
            open_menu(&mut h);
            let target = h.get_by_label("Clean up scan").rect();
            let point = target.center();
            let cancel = h.get_by_label("Cancel").rect();
            let modal = h.ctx.memory(|m| m.area_rect(egui::Id::new("restoration-dialog"))).unwrap();
            assert!(h.ctx.content_rect().contains_rect(modal), "{size:?} / {ppp}: modal is reachable");
            for (phase, event) in [
                ("hover", Event::PointerMoved(point)),
                ("down", Event::PointerButton { pos: point, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }),
                ("up", Event::PointerButton { pos: point, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }),
            ] {
                h.event(event);
                h.step();
                let current = h.get_by_label("Clean up scan").rect();
                assert_eq!(current.top(), target.top(), "{size:?} / {ppp} / {phase}: task row cannot move under the first click");
                assert!(current.contains(point), "{size:?} / {ppp} / {phase}: original click point remains inside the task");
                assert_eq!(h.get_by_label("Cancel").rect(), cancel, "{size:?} / {ppp} / {phase}: footer remains stationary");
                assert_eq!(h.ctx.layer_id_at(point), Some(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("restoration-dialog"))));
            }
            assert_eq!(h.state().restoration.task, Task::Scan, "a single first click selects the task");
            h.get_by_label("Cancel").click();
            h.run_steps(2);
            assert!(!h.state().restoration.open);
        }
    }
}

#[test]
fn restoration_ui_four_curated_tasks_cancel_and_browser() {
    let mut h = harness();
    open_menu(&mut h);
    for task in TASKS {
        h.get_by_label(caption(task)).click();
        h.run_steps(2);
        assert_eq!(h.state().restoration.task, task);
    }
    assert!(h.query_by_label("Denoise").is_none());
    assert!(h.query_by_label("Old-photo preset").is_none());
    h.get_by_label("Colourise").click();
    h.run_steps(2);
    inject(&mut h);
    h.get_by_label("Cancel").click();
    h.run_steps(2);
    assert!(!h.state().restoration.open);
    assert_eq!(h.state().session.active().unwrap().doc.layers.len(), 1);
    open_menu(&mut h);
    h.get_by_label("Fix JPEG artefacts").click();
    h.run_steps(2);
    h.get_by_label("Install restoration models…").click();
    h.run_steps(3);
    assert!(crate::model_browser::is_open());
    assert_eq!(crate::model_browser::showing(), (false, Some("restoration".into())));
    assert!(h.get_all_by_label("FBCNN · JPEG cleanup").count() > 0);
    assert!(h.get_all_by_label("SCUNet-real · Scan cleanup").count() > 0);
    crate::model_browser::close();
}

#[test]
fn restoration_ui_detected_mask_review_requires_remove_confirmation() {
    let mut h = harness();
    h.state_mut().ui.ai.remove_immediately = true;
    open_menu(&mut h);
    h.get_by_label("Repair old photo").click();
    h.run_steps(2);
    h.get_by_label("Colourise after repair").click();
    h.run_steps(2);
    let before = h.state().session.active().unwrap().doc.clone();
    run_preview(&mut h, || Preview::Mask(GrayImage::from_fn(64, 48, |x, y| image::Luma([if x == 25 && y > 10 && y < 40 { 255 } else { 0 }]))));
    assert!(h.state().restoration.mask.is_some());
    h.get_by_label("Review scratches in AI Remove").click();
    h.run_steps(3);
    assert!(!h.state().restoration.open);
    assert!(h.state().ai_remove.is_some());
    assert_eq!(h.state().session.active().unwrap().doc, before);
    assert!(crate::ai_ui::ai_jobs(h.state()).is_empty());
    assert!(h.get_all_by_label("Remove").count() > 0);
    h.get_all_by_label("Cancel").next().unwrap().click();
    h.run_steps(3);
    assert!(h.state().ai_remove.is_none());
    assert_eq!(h.state().session.active().unwrap().doc, before);
}

#[test]
fn restoration_ui_discards_preview_when_document_or_task_changes() {
    let mut h = harness();
    open_menu(&mut h);
    inject(&mut h);
    h.get_by_label("Colourise").click();
    h.run_steps(2);
    assert!(h.state().restoration.result.is_none());
    inject(&mut h);
    h.state_mut().run("edit.fill", json!({"color": "#999999"})).unwrap();
    assert!(apply(h.state_mut()).unwrap_err().contains("changed"));
    h.run_steps(3);
    assert!(h.state().restoration.result.is_none());
    inject(&mut h);
    h.state_mut().run("file.new", json!({"width": 24, "height": 16})).unwrap();
    h.run_steps(3);
    assert!(h.state().restoration.result.is_none());
    assert_eq!(h.state().restoration.source.as_ref().unwrap().dimensions(), (24, 16));
}

#[test]
fn restoration_ui_byo_selection_requires_persisted_acknowledgement() {
    let mut h = harness();
    let ack_path = h.state().restoration.backend.ack_path();
    struct AckCleanup(std::path::PathBuf);
    impl Drop for AckCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = AckCleanup(ack_path.clone());
    open_menu(&mut h);
    let mut info = li_ai::comfy::ObjectInfo(li_ai::mock::object_info());
    info.0["UpscaleModelLoader"]["input"]["required"]["model_name"] = json!([["LED_model.pth", "SUPIR_LED.pth", "HYPIR.pth"]]);
    let models = byo::detect(&info, &[]);
    assert_eq!(models.len(), 1);
    h.state_mut().restoration.byo_models = models;
    h.state_mut().restoration.byo_host = "test-host".into();
    h.get_by_label("Bring your own model").click();
    h.run_steps(3);
    h.get_by_label("LED · LED_model.pth").click();
    h.run_steps(3);
    let model = h.state().restoration.selected_byo.clone().unwrap();
    assert!(!h.state().restoration.acks.contains(&model, "test-host"));
    assert!(h.query_by_label(byo::NOTICE).is_some());
    h.get_by_label("I have read the licence and understand the commercial-use restrictions").click();
    h.run_steps(3);
    assert!(byo::Acknowledgements::load(&ack_path).contains(&model, "test-host"));
    h.get_by_label("Bring your own model").click();
    h.run_steps(3);
    inject(&mut h);
    h.get_by_label("Apply as new layer").click();
    h.run_steps(3);
    assert_eq!(h.state().session.active().unwrap().doc.layers.last().unwrap().name, "Restoration: LED");
    std::fs::remove_file(ack_path).unwrap();
}

/// Opt-in real GPU and ComfyUI UI-path timing. No desktop window is created.
#[test]
#[ignore = "requires pinned restoration downloads and idle real RTX 5090 ComfyUI"]
fn restoration_ui_real_5090_preview_apply_speed() {
    let _lock = crate::ai_ui::AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let model_dir = std::env::var("LOCAL_IMAGE_RESTORATION_MODELS").expect("set test model directory");
    let host = std::env::var("LOCAL_IMAGE_RESTORATION_COMFY").unwrap_or_else(|_| "127.0.0.1:8188".into());
    li_ai::set_service_override(Some(host.clone()));
    let mut settings = li_ai::AiSettings::load();
    settings.model_directory = model_dir;
    settings.comfy_port = host.rsplit(':').next().unwrap().parse().unwrap();
    settings.comfy_host = "127.0.0.1".into();
    let rs = egui_kittest::wgpu::create_render_state(crate::gpu_canvas::wgpu_setup(), eframe::egui_wgpu::RendererOptions::PREDICTABLE);
    let gpu = rs.adapter.get_info();
    assert_ne!(gpu.device_type, eframe::wgpu::DeviceType::Cpu, "real GPU required");
    assert!(gpu.name.contains("5090"), "RTX 5090 required: {gpu:?}");
    eprintln!("Restoration preview GPU: {gpu:?}");
    let mut session = photocraft_engine::Session::new();
    session.execute("file.new", json!({"width": 256, "height": 192})).unwrap();
    session.execute("edit.fill", json!({"color": "#667799"})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1200.0, 850.0))
        .with_max_steps(64)
        .renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(rs))
        .build_eframe(move |cc| {
            PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
            PhotocraftApp::new(session, crate::Services::default())
        });
    h.state_mut().restoration.backend.settings = Some(settings);
    h.run_steps(4);
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/restoration-ui");
    std::fs::create_dir_all(&dir).unwrap();
    for task in [Task::Jpeg, Task::Scan] {
        open_menu(&mut h);
        h.get_by_label(caption(task)).click();
        h.run_steps(2);
        let started = Instant::now();
        h.get_by_label("Preview restoration").click();
        h.run_steps(2);
        while h.state().restoration.pending.is_some() {
            assert!(started.elapsed() < Duration::from_secs(180));
            std::thread::sleep(Duration::from_millis(30));
            h.run_steps(1);
        }
        assert!(h.state().restoration.result.is_some(), "{}", h.state().restoration.message);
        h.run_steps(3);
        let ready = started.elapsed();
        let frame_start = Instant::now();
        for _ in 0..10 {
            h.run_steps(1);
            h.render().unwrap();
        }
        let frame_ms = frame_start.elapsed().as_secs_f64() * 100.0;
        // Force an actual wgpu render, including the before/after textures.
        h.render().unwrap().save(dir.join(format!("{:?}.png", task))).unwrap();
        let history = h.state().session.active().unwrap().history.past_len();
        let apply_start = Instant::now();
        h.get_by_label("Apply as new layer").click();
        h.run_steps(3);
        assert_eq!(h.state().session.active().unwrap().history.past_len(), history + 1);
        eprintln!(
            "RESTORATION_UI {:?} preview_ms={:.2} frame_ms={:.2} apply_ms={:.2}",
            task,
            ready.as_secs_f64() * 1000.0,
            frame_ms,
            apply_start.elapsed().as_secs_f64() * 1000.0
        );
        h.state_mut().run("edit.undo", json!({})).unwrap();
        h.run_steps(2);
    }
    li_ai::set_service_override(None);
}

/// End-to-end native worker + actual RTX 5090 egui rendering + actual existing AI Remove.
/// Uses NASA's public-domain astronaut, approved ONNX pins and already installed fill models.
#[test]
#[ignore = "requires prepared exports, NASA fixture and idle real RTX 5090 ComfyUI"]
fn restoration_ui_local_real_5090_colourise_and_repair() {
    let _lock = crate::ai_ui::AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let exports = std::path::PathBuf::from(std::env::var("LOCAL_IMAGE_RESTORE_EXPORTS").expect("export folder"));
    let dir = exports.join("ui-installed");
    let host = std::env::var("LOCAL_IMAGE_RESTORATION_COMFY").unwrap_or("127.0.0.1:8188".into());
    li_ai::set_service_override(Some(host.clone()));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            li_ai::set_service_override(None);
            crate::ai_ui::TEST_STATUS.with(|s| *s.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    let stats = li_ai::service().client.system_stats().unwrap();
    assert!(stats["devices"][0]["name"].as_str().unwrap().contains("5090"), "{stats}");
    assert!(li_ai::service().client.queue_state().unwrap()["queue_running"].as_array().unwrap().is_empty());
    let mut config = li_ai::AiSettings::load();
    config.model_directory = dir.to_string_lossy().into();
    let rs = egui_kittest::wgpu::create_render_state(crate::gpu_canvas::wgpu_setup(), eframe::egui_wgpu::RendererOptions::PREDICTABLE);
    let gpu = rs.adapter.get_info();
    assert_ne!(gpu.device_type, eframe::wgpu::DeviceType::Cpu);
    assert!(gpu.name.contains("5090"), "{gpu:?}");
    eprintln!("RESTORE_UI_GPU {gpu:?}");
    let input = image::open(exports.join("astronaut.png")).unwrap().to_rgba8();
    let mut input = image::imageops::resize(&input, 257, 193, image::imageops::FilterType::CatmullRom);
    for (x, y, p) in input.enumerate_pixels_mut() {
        let gray = ((u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])) / 3) as u8;
        *p = image::Rgba([gray, gray, gray, if x == 0 && y == 0 { 128 } else { 255 }]);
    }
    for y in 15..180 {
        for x in 80..84 {
            *input.get_pixel_mut(x, y) = image::Rgba([245, 245, 245, 255]);
        }
    }
    let mut session = photocraft_engine::Session::new();
    session.execute("file.new", json!({"width":257,"height":193})).unwrap();
    session
        .edit("NASA public-domain fixture", |doc, active| {
            let layer = photocraft_engine::ai_cmds::layer_from_rgba(doc, "NASA astronaut", &input, 0, 0)?;
            doc.layers.clear();
            let id = doc.insert_above(None, layer);
            *active = Some(id);
            Ok(())
        })
        .unwrap();
    let mut h =
        Harness::builder().with_size(vec2(1200., 850.)).with_max_steps(64).renderer(egui_kittest::wgpu::WgpuTestRenderer::from_render_state(rs)).build_eframe(
            move |cc| {
                PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
                PhotocraftApp::new(session, crate::Services::default())
            },
        );
    h.state_mut().restoration.backend.settings = Some(config);
    h.run_steps(4);
    let before = h.state().session.active().unwrap().doc.clone();
    for task in [Task::Colourise, Task::OldPhoto] {
        open_menu(&mut h);
        h.get_by_label(caption(task)).click();
        h.run_steps(2);
        let pin = local_pin(task).unwrap();
        will_pick(&mut h, exports.join(pin.file));
        h.get_by_label("Import Restore model…").click();
        h.run_steps(2);
        let import_started = Instant::now();
        while h.state().restoration.pending.is_some() {
            assert!(import_started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(20));
            h.run_steps(1);
        }
        assert!(pin.installed(&dir), "{}", h.state().restoration.message);
        if task == Task::OldPhoto {
            h.get_by_label("Colourise after repair").click();
            h.run_steps(2);
        }
        let start = Instant::now();
        h.get_by_label("Preview restoration").click();
        h.run_steps(2);
        let mut frames = Vec::new();
        while h.state().restoration.pending.is_some() {
            assert!(start.elapsed() < Duration::from_secs(90));
            let frame = Instant::now();
            h.run_steps(1);
            h.render().unwrap();
            frames.push(frame.elapsed().as_secs_f64() * 1000.);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(h.state().restoration.result.is_some(), "{}", h.state().restoration.message);
        frames.sort_by(f64::total_cmp);
        eprintln!("RESTORE_UI {:?} preview_ms={:.2} running_frame_median_ms={:.2}", task, start.elapsed().as_secs_f64() * 1000., frames[frames.len() / 2]);
        h.run_steps(3);
        h.render().unwrap().save(exports.join(format!("ui-{task:?}.png"))).unwrap();
        if task == Task::Colourise {
            let history = h.state().session.active().unwrap().history.past_len();
            let start = Instant::now();
            h.get_by_label("Apply as new layer").click();
            h.run_steps(3);
            eprintln!("RESTORE_UI colourise_apply_ms={:.2}", start.elapsed().as_secs_f64() * 1000.);
            assert_eq!(h.state().session.active().unwrap().history.past_len(), history + 1);
            assert_eq!(photocraft_engine::ai_cmds::flatten_rgba(&h.state().session.active().unwrap().doc).unwrap().get_pixel(0, 0)[3], 128);
            h.state_mut().run("edit.undo", json!({})).unwrap();
            h.run_steps(2);
            assert_eq!(h.state().session.active().unwrap().doc, before);
        } else {
            let history = h.state().session.active().unwrap().history.past_len();
            h.state_mut().ui.ai.remove_immediately = true;
            h.get_by_label("Review scratches in AI Remove").click();
            h.run_steps(3);
            assert!(h.state().ai_remove.is_some());
            assert_eq!(h.state().session.active().unwrap().doc, before);
            assert!(li_ai::service().client.queue_state().unwrap()["queue_running"].as_array().unwrap().is_empty(), "mask review must not submit a fill");
            // Use actual Comfy model/node readiness, not fake inference.
            let info = li_ai::service().client.object_info().unwrap();
            let status = li_ai::catalog::availability(li_ai::catalog::preset(li_ai::ModelId::KleinRemove, "bf16").unwrap(), &info);
            assert!(status.available, "{}", status.reason);
            crate::ai_ui::TEST_STATUS.with(|s| {
                *s.borrow_mut() = Some(crate::ai_ui::EngineStatus {
                    checked: true,
                    connected: true,
                    presets: [(format!("{}:bf16", li_ai::ModelId::KleinRemove.key()), Ok(()))].into(),
                    ..Default::default()
                })
            });
            h.state_mut().background_jobs = true;
            h.run_steps(2);
            // The official model misses part of this synthetic line. Review is an actual
            // editable mask, so exercise a real canvas drag to include that missed part.
            h.get_by_label("Remove immediately on release").click();
            h.run_steps(2);
            h.get_all_by_label("Keep painting").next().unwrap().click();
            h.run_steps(2);
            h.state_mut().session.tools.brush.size = 10.0;
            h.state_mut().session.tools.brush.hardness = 1.0;
            let xf = crate::canvas::ViewXform::active(h.state()).unwrap();
            let a = xf.to_screen(82.0, 15.0);
            let b = xf.to_screen(82.0, 180.0);
            h.hover_at(a);
            h.step();
            h.event(Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
            h.step();
            h.event(Event::PointerMoved(b));
            h.step();
            h.event(Event::PointerButton { pos: b, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
            h.run_steps(3);
            assert!(h.state().ai_remove.is_some());
            assert!(crate::ai_ui::ai_jobs(h.state()).is_empty(), "review drag must wait for confirmation");
            h.render().unwrap().save(exports.join("ui-reviewed-mask.png")).unwrap();
            let start = Instant::now();
            h.get_all_by_label("Remove").next().unwrap().click();
            h.run_steps(3);
            while !crate::ai_ui::ai_jobs(h.state()).is_empty() {
                assert!(start.elapsed() < Duration::from_secs(240));
                h.run_steps(1);
                h.render().unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(h.state().session.active().unwrap().history.past_len(), history + 1, "{}", h.state().ui.status);
            assert!(h.state().restoration.open, "successful repair opens optional Colourise");
            assert_eq!(h.state().restoration.task, Task::Colourise);
            eprintln!("RESTORE_UI confirmed_fill_ms={:.2}", start.elapsed().as_secs_f64() * 1000.);
            let repaired = photocraft_engine::ai_cmds::flatten_rgba(&h.state().session.active().unwrap().doc).unwrap();
            repaired.save(exports.join("repaired.png")).unwrap();
            let changed = (15..180).flat_map(|y| (80..84).map(move |x| (x, y))).filter(|&(x, y)| repaired.get_pixel(x, y).0[..3] != [245, 245, 245]).count();
            assert!(changed > 330, "reviewed mask must repair most of the injected scratch: {changed}/660");
            eprintln!("RESTORE_UI reviewed_scratch_changed={changed}/660");
            let optional = Instant::now();
            while h.state().restoration.pending.is_some() {
                assert!(optional.elapsed() < Duration::from_secs(90));
                h.run_steps(1);
                h.render().unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(h.state().restoration.result.is_some(), "{}", h.state().restoration.message);
            h.state().restoration.result.as_ref().unwrap().save(exports.join("repaired-colourised-preview.png")).unwrap();
            eprintln!("RESTORE_UI optional_colourise_ms={:.2}", optional.elapsed().as_secs_f64() * 1000.0);
            h.state_mut().run("edit.undo", json!({})).unwrap();
            assert_eq!(h.state().session.active().unwrap().doc, before);
        }
    }
}

#[test]
fn restoration_repair_followup_requires_success_and_same_active_document() {
    use photocraft_engine::jobs::{JobEvent, JobId, JobOutcome};
    let mut h = harness();
    let doc = h.state().session.active().unwrap().doc.id.0;
    for outcome in [JobOutcome::Failed("fill failed".into()), JobOutcome::Cancelled] {
        h.state_mut().restoration.repair = Some((JobId(42), doc));
        repair_finished(h.state_mut(), &JobEvent { id: JobId(42), command: "ai.remove".into(), label: "AI Remove".into(), document: None, outcome });
        assert!(!h.state().restoration.open);
        assert!(h.state().restoration.repair.is_none());
    }
    h.state_mut().restoration.repair = Some((JobId(42), doc));
    h.state_mut().run("file.new", json!({"width":10,"height":10})).unwrap();
    repair_finished(
        h.state_mut(),
        &JobEvent { id: JobId(42), command: "ai.remove".into(), label: "AI Remove".into(), document: None, outcome: JobOutcome::Done(json!({})) },
    );
    assert!(!h.state().restoration.open, "finished repair cannot open another document's preview");
}

#[test]
fn restoration_ui_import_rejects_unpinned_file_without_document_edits() {
    let mut h = harness();
    let before = h.state().session.active().unwrap().doc.clone();
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/restore-import-rejection");
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("wrong.onnx");
    std::fs::write(&bad, b"not a model").unwrap();
    open_menu(&mut h);
    h.get_by_label("Colourise").click();
    h.run_steps(2);
    will_pick(&mut h, bad);
    h.get_by_label("Import Restore model…").click();
    h.run_steps(2);
    let start = Instant::now();
    while h.state().restoration.pending.is_some() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
        h.run_steps(1);
    }
    assert!(h.state().restoration.message.contains("size mismatch"));
    assert_eq!(h.state().session.active().unwrap().doc, before);
    std::fs::remove_dir_all(dir).unwrap();
}

fn click_at(h: &mut Harness<'_, PhotocraftApp>, point: egui::Pos2) {
    h.hover_at(point);
    h.event(Event::PointerButton { pos: point, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.event(Event::PointerButton { pos: point, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
}

#[test]
fn restoration_modal_owns_first_frame_pointer_keys_and_contextual_overlay() {
    let mut h = harness();
    h.state_mut().run("layer.new.layer", json!({"name":"Restore target"})).unwrap();
    h.state_mut().run("edit.fill", json!({"color":"#223344"})).unwrap();
    h.run_steps(3);
    let bar = h.ctx.memory(|m| m.area_rect(egui::Id::new("li-context-bar"))).expect("real contextual bar before the modal");
    assert!(h.query_all_by_label("Select Subject").any(|node| bar.contains(node.rect().center())));
    h.key_press(egui::Key::B);
    h.run_steps(2);
    let doc = h.state().session.active().unwrap().doc.clone();
    let view = h.state().ui.views[0].clone();
    let center = h.state().last_canvas_rect.center();
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "ai.restore", json!({})).unwrap();
    // Before any previous-frame modal layer exists, raw canvas input must already be blocked.
    click_at(&mut h, center);
    assert!(h.state().restoration.open);
    assert!(!h.query_all_by_label("Select Subject").any(|node| bar.contains(node.rect().center())), "contextual bar is absent while the modal owns the canvas");
    assert_eq!(h.ctx.memory(|m| m.top_modal_layer()).unwrap().id, egui::Id::new("restoration-dialog"));
    for key in [egui::Key::Delete, egui::Key::Backspace, egui::Key::Tab, egui::Key::V] {
        h.key_press(key);
        h.run_steps(2);
    }
    let outside = egui::pos2(h.state().last_canvas_rect.left() + 4., h.state().last_canvas_rect.top() + 4.);
    h.hover_at(outside);
    h.event(Event::PointerButton { pos: outside, button: PointerButton::Middle, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.event(Event::PointerMoved(outside + vec2(40., 25.)));
    h.run_steps(1);
    h.event(Event::PointerButton { pos: outside + vec2(40., 25.), button: PointerButton::Middle, pressed: false, modifiers: Modifiers::NONE });
    h.event(Event::Zoom(2.0));
    h.run_steps(2);
    assert_eq!(h.state().ui.views[0], view, "underlying navigation is inert");
    assert!(!h.state().ui.view.panels_hidden, "modal owns Tab");
    assert_eq!(h.state().ui.tool, crate::state::Tool::Brush);
    assert!(Arc::ptr_eq(&h.state().session.active().unwrap().doc, &doc));
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(!h.state().restoration.open);
    assert!(Arc::ptr_eq(&h.state().session.active().unwrap().doc, &doc));
}

#[test]
fn restoration_modal_actions_stay_reachable_at_compact_fractional_scales() {
    for ppp in [1.0, 1.25, 2.0] {
        let mut h = harness_at(vec2(760., 480.), ppp);
        open(h.state_mut());
        h.run_steps(4);
        inject(&mut h);
        let modal = h.ctx.memory(|m| m.area_rect(egui::Id::new("restoration-dialog"))).unwrap();
        assert!(h.ctx.content_rect().contains_rect(modal), "{ppp}: {modal:?}");
        if ppp == 1.25 {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/restoration-ux");
            std::fs::create_dir_all(&dir).unwrap();
            h.render().unwrap().save(dir.join("restore-compact-125.png")).unwrap();
        }
        h.get_by_label("Before / after split").scroll_to_me();
        h.run_steps(3);
        for label in ["Preview restoration", "Apply as new layer", "Cancel"] {
            assert!(modal.contains_rect(h.get_by_label(label).rect()), "{ppp}: {label} is clipped");
        }
        click_at(&mut h, egui::pos2(4., 240.));
        assert!(h.state().restoration.open, "backdrop clicks never discard preview");
        assert!(h.state().restoration.result.is_some());
        h.get_by_label("Apply as new layer").click();
        h.run_steps(3);
        assert!(!h.state().restoration.open);
        assert_eq!(h.state().session.active().unwrap().doc.layers.len(), 2);
    }
}

#[test]
fn restoration_modal_blocks_direct_node_delete_without_discarding_selection() {
    let mut h = harness();
    h.state_mut().run("path.set", json!({"name":"work","path":{"subpaths":[{"closed":true,"knots":[[8,8],[50,8],[50,40],[8,40]]}]}})).unwrap();
    h.key_press(egui::Key::A);
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::SHIFT, egui::Key::A);
    h.run_steps(3);
    assert_eq!(h.state().ui.tool, crate::state::Tool::DirectSelection);
    let point = crate::canvas::ViewXform::active(h.state()).unwrap().to_screen(8., 8.);
    click_at(&mut h, point);
    assert!(!h.state().ui.direct_selection.anchors.is_empty());
    let anchors = h.state().ui.direct_selection.anchors.clone();
    let doc = h.state().session.active().unwrap().doc.clone();
    open_menu(&mut h);
    h.key_press(egui::Key::Delete);
    h.run_steps(2);
    h.key_press(egui::Key::Backspace);
    h.run_steps(2);
    assert!(Arc::ptr_eq(&h.state().session.active().unwrap().doc, &doc));
    assert_eq!(h.state().ui.direct_selection.anchors, anchors);
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(!h.state().restoration.open, "Restore owns Escape before direct-selection handler");
    assert_eq!(h.state().ui.direct_selection.anchors, anchors);
    assert!(Arc::ptr_eq(&h.state().session.active().unwrap().doc, &doc));
}

#[test]
fn restoration_model_browser_is_a_modal_child_and_escape_returns_to_preview() {
    let mut h = harness();
    open_menu(&mut h);
    inject(&mut h);
    let result = h.state().restoration.result.clone();
    h.get_by_label("Install restoration models…").click();
    h.run_steps(4);
    assert!(crate::model_browser::is_open());
    assert_eq!(h.ctx.memory(|m| m.top_modal_layer()).unwrap().id, egui::Id::new("restoration-model-browser"));
    h.get_by_label("FBCNN · JPEG cleanup");
    h.key_press(egui::Key::Escape);
    h.run_steps(4);
    assert!(!crate::model_browser::is_open());
    assert!(h.state().restoration.open);
    assert_eq!(h.state().restoration.result, result);
    h.get_by_label("Apply as new layer");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(!h.state().restoration.open);
}

#[test]
fn restoration_escape_cancels_its_preview_without_cancelling_an_unrelated_job() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut h = harness();
    let gate = Arc::new(AtomicBool::new(false));
    let worker = gate.clone();
    let job = h
        .state_mut()
        .session
        .start_job(
            "test.restore-owner",
            json!({}),
            "Unrelated background work",
            false,
            move |ctx| {
                let end = Instant::now() + Duration::from_secs(10);
                while !worker.load(Ordering::SeqCst) {
                    ctx.check()?;
                    if Instant::now() >= end {
                        return Err(photocraft_engine::EngineError::Other("fixture deadline".into()));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Ok(())
            },
            |_, ()| Ok(json!({"done":true})),
        )
        .unwrap();
    let photocraft_engine::jobs::Started::Job(job) = job else { panic!("worker") };
    open_menu(&mut h);
    let ctl = li_ai::JobControl::new();
    h.state_mut().restoration.ctl = Some(ctl.clone());
    h.state_mut().restoration.pending = Some(Arc::new(Mutex::new(None)));
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(ctl.is_cancelled());
    assert!(!h.state().restoration.open);
    assert!(h.state().session.job(job).is_some(), "modal Escape cannot cancel unrelated work");
    gate.store(true, Ordering::SeqCst);
    let end = Instant::now() + Duration::from_secs(10);
    while h.state().session.has_jobs() {
        assert!(Instant::now() < end);
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn restoration_checkpoint_popup_owns_escape_without_cancelling_vector_brush_preview() {
    use egui_kittest::kittest::By;
    for (size, ppp) in [(vec2(1200., 850.), 1.), (vec2(760., 480.), 1.25)] {
        let mut h = harness_at(size, ppp);
        h.get_by_label("Vector persona").click();
        h.run_steps(3);
        h.get_by_label("Vector Brush Tool").scroll_to_me();
        h.run_steps(3);
        h.get_by_label("Vector Brush Tool").click();
        h.run_steps(3);
        {
            let app = h.state_mut();
            app.vector_brush.pointer(&mut app.session, crate::canvas::ToolEvent::Down { x: 8., y: 8., pressure: 1. }).unwrap();
            app.vector_brush.pointer(&mut app.session, crate::canvas::ToolEvent::Move { x: 35., y: 25., pressure: 1. }).unwrap();
        }
        let draft = h.state().vector_brush.preview().unwrap().document.clone();
        let doc = h.state().session.active().unwrap().doc.clone();
        open(h.state_mut());
        let model = byo::Model {
            kind: byo::Kind::StableSr,
            file: "fixture-stablesr.ckpt".into(),
            folder: "upscale_models".into(),
            adapter: Some(byo::Adapter::StableSr),
            reason: String::new(),
        };
        let acks = h.state().restoration.backend.ack_path();
        let host = h.state().restoration.byo_host.clone();
        h.state_mut().restoration.acks.acknowledge(&model, &host, &acks).unwrap();
        h.state_mut().restoration.byo_models = vec![model.clone()];
        h.state_mut().restoration.selected_byo = Some(model);
        h.state_mut().restoration.checkpoints = vec!["fixture-a.safetensors".into(), "fixture-b.safetensors".into()];
        h.state_mut().restoration.checkpoint = "fixture-a.safetensors".into();
        h.run_steps(3);
        inject(&mut h);
        std::fs::remove_file(acks).unwrap();
        h.get_by_label("Bring your own model").click();
        h.run_steps(3);
        let combo = By::new().role(egui::accesskit::Role::ComboBox).value("fixture-a.safetensors");
        h.get(combo.clone()).scroll_to_me();
        h.run_steps(3);
        h.get(combo).click();
        h.run_steps(3);
        assert!(egui::Popup::is_any_open(&h.ctx));
        h.get_by_label("fixture-b.safetensors");
        let preview = h.state().restoration.result.clone();
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        assert!(!egui::Popup::is_any_open(&h.ctx), "Escape must reach the checkpoint popup");
        assert!(h.state().restoration.open);
        assert_eq!(h.state().restoration.result, preview);
        assert_eq!(h.state().restoration.checkpoint, "fixture-a.safetensors");
        assert!(h.state().vector_brush.active());
        assert!(Arc::ptr_eq(&h.state().vector_brush.preview().unwrap().document, &draft));
        assert!(Arc::ptr_eq(&h.state().session.active().unwrap().doc, &doc));
        // Modal ownership must not suspend stale-source cleanup.
        h.state_mut()
            .session
            .edit("External source update", |doc, _| {
                doc.name = "Changed".into();
                Ok(())
            })
            .unwrap();
        h.run_steps(2);
        assert!(!h.state().vector_brush.active());
        assert!(h.state().vector_brush.preview().is_none());
    }
}

#[test]
fn restoration_install_confirmation_escape_closes_only_the_top_modal_at_compact_size() {
    // Local default AI settings: with the machine's saved remote server the card offers "Install on server".
    let backend = li_ai::settings::StoreBackend { load: Arc::new(|| Ok(None)), save: Arc::new(|_| panic!("the fixture must not save AI settings")) };
    li_ai::settings::with_store_backend(backend, || {
        for ppp in [1., 1.25, 2.] {
            let mut h = harness_at(vec2(760., 480.), ppp);
            open(h.state_mut());
            h.run_steps(3);
            inject(&mut h);
            let preview = h.state().restoration.result.clone();
            h.get_by_label("Install restoration models…").click();
            h.run_steps(4);
            let browser: egui::Rect = h.ctx.data(|d| d.get_temp(egui::Id::new("restoration-model-browser-rect"))).unwrap();
            assert!(h.ctx.content_rect().contains_rect(browser), "{ppp}: child {browser:?}");
            let _plan = crate::model_browser::test_install_plan(li_ai::browser::Plan {
                files: vec![],
                present: vec!["fixture-local-model".into()],
                license: "Fixture licence".into(),
                license_url: None,
                gated: false,
            });
            h.run_steps(1);
            h.get_all_by_label("Install").next().expect("actual model card install control").scroll_to_me();
            h.run_steps(3);
            h.get_all_by_label("Install").next().unwrap().click();
            h.run_steps(3);
            assert_eq!(h.ctx.memory(|m| m.top_modal_layer()).unwrap().id, egui::Id::new("browser-confirm"));
            let confirm: egui::Rect = h.ctx.data(|d| d.get_temp(egui::Id::new("browser-confirm-rect"))).unwrap();
            assert!(h.ctx.content_rect().contains_rect(confirm), "{ppp}: confirmation {confirm:?}");
            assert!(confirm.contains_rect(h.get_by_label("Cancel").rect()));
            h.key_press(egui::Key::Escape);
            h.run_steps(3);
            assert!(crate::model_browser::is_open());
            assert!(h.state().restoration.open);
            assert_eq!(h.state().restoration.result, preview);
            assert_eq!(h.ctx.memory(|m| m.top_modal_layer()).unwrap().id, egui::Id::new("restoration-model-browser"));
            h.key_press(egui::Key::Escape);
            h.run_steps(3);
            assert!(!crate::model_browser::is_open());
            assert!(h.state().restoration.open);
            assert_eq!(h.state().restoration.result, preview);
            h.key_press(egui::Key::Escape);
            h.run_steps(3);
            assert!(!h.state().restoration.open);
        }
    });
}

#[test]
fn restoration_cpu_estimate_is_visible_before_preview_click() {
    let mut h = harness();
    open_menu(&mut h);
    h.get_by_label("Colourise").click();
    h.run_steps(2);
    assert_eq!(h.state().restoration.task, Task::Colourise);
    let notice = li_seg::restoration::cpu_estimate(li_seg::restoration::Kind::Colourise, 64, 48).unwrap().label();
    h.get_by_label(&notice);
    assert!(h.state().restoration.pending.is_none(), "estimate precedes inference");
    inject(&mut h);
    assert!(h.state().restoration.result.is_some());
}

#[test]
#[ignore = "power/CPU-estimate shared widgets visual QA at both widths/themes/scales"]
fn gpu_resources_shared_widgets_theme_width_screenshots() {
    for (theme, name) in [(crate::theme::ThemeKind::Pro, "dark"), (crate::theme::ThemeKind::StudioLight, "light")] {
        for width in [250.0, 400.0] {
            for scale in [1.0, 1.5] {
                let mut first = true;
                let mut full_speed = false;
                let mut h = Harness::builder().with_size(vec2(width, 260.0)).with_pixels_per_point(scale).renderer(cpu_renderer()).build_ui(move |ui| {
                    if first {
                        PhotocraftApp::setup_context(ui.ctx(), theme);
                        first = false;
                        ui.ctx().request_repaint();
                        return;
                    }
                    ui.set_width(ui.available_width());
                    widgets::checkbox(ui, &mut full_speed, "Keep full speed on battery");
                    widgets::cpu_estimate(ui, li_seg::estimate::Estimate { seconds: 25.0, measured: false });
                    widgets::cpu_batch_estimate(ui, li_seg::estimate::Estimate { seconds: 360.0, measured: true });
                    widgets::primary_button(ui, "Preview restoration", 0.0);
                });
                h.run_steps(4);
                h.get_by_label("Keep full speed on battery").click();
                h.run_steps(2);
                let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gpu-resources-ui");
                std::fs::create_dir_all(&root).unwrap();
                h.render().unwrap().save(root.join(format!("{name}-{width}-{scale}.png"))).unwrap();
            }
        }
    }
}

#[test]
fn restoration_preview_stays_disabled_until_the_task_model_is_installed() {
    let mut h = harness();
    let mut settings = li_ai::AiSettings::default();
    settings.model_directory = std::env::temp_dir().join(format!("li-restoration-no-models-{}", std::process::id())).to_string_lossy().into();
    h.state_mut().restoration.backend.settings = Some(settings);
    h.state_mut().restoration.backend.preview = Some(Arc::new(|| Ok(Preview::Image(RgbaImage::new(64, 48)))));
    open_menu(&mut h);
    h.get_by_label("Colourise").click();
    h.run_steps(2);
    assert!(h.get_by_label("Preview restoration").accesskit_node().is_disabled(), "Colourise cannot preview before its model is installed");
}
