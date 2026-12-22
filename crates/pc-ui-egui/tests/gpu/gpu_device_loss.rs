//! A lost wgpu device must not take the app down (#243): the GPU canvas stops issuing GPU work,
//! the app falls back to the CPU canvas for the rest of the session with a notice, and the
//! documents stay. Recoverable compute errors keep the window device alive to display CPU
//! uploads while acceleration waits for retry. Both an injected loss and a real
//! `Device::destroy()` are covered. Fails when there is no GPU adapter.

use eframe::egui_wgpu::RenderState;
use li_gpu::health::Fault;
use photocraft_color::{Color, ColorMode, SampleType};
use photocraft_doc::{Document, Size};
use photocraft_ui_egui::gpu_canvas::{self, GpuCanvas};
use photocraft_ui_egui::{PhotocraftApp, gpu_status};
use serde_json::json;

/// Concurrent wgpu devices in one process crash on some drivers (see `canvas_16f.rs`).
use crate::gpu_lock;

fn render_state() -> RenderState {
    egui_kittest::wgpu::create_render_state(gpu_canvas::wgpu_setup(), Default::default())
}

fn doc() -> Document {
    Document::with_background("t", Size::new(300, 200), ColorMode::Rgb, SampleType::U8, Color::rgba(0.2, 0.5, 0.8, 1.0))
}

#[test]
fn injected_loss_stops_gpu_work_without_panicking() {
    let _gpu = gpu_lock();
    let rs = render_state();
    let g = GpuCanvas::new(&rs);
    let d = doc();
    let key = d.id.0;
    let first = g.refresh(key, &d, None, None);
    assert_ne!(first.kind, "lost");
    assert!(g.fault().is_none());
    g.health().mark(Fault::Lost("test".into()));
    // Every entry point is a no-op or an error now.
    let r = g.refresh(key, &d, None, None);
    assert_eq!(r.kind, "lost");
    assert!(r.fallback.as_deref().unwrap_or("").contains("GPU device lost"));
    assert!(g.composite(&d, d.bounds(), false).is_err());
    assert!(!g.upload_rect(key, [0, 0], [1, 1], &[0; 4]));
    g.upload_full(key, [1, 1], &[0; 4]);
    g.set_display_lut(key, 0, 2, Some(&[0; 32]));
    assert!(g.read_texels(key).is_none());
    g.release();
    assert!(!g.has(key, [300, 200]));
}

#[test]
fn destroyed_device_falls_back_without_panicking() {
    let _gpu = gpu_lock();
    let rs = render_state();
    let g = GpuCanvas::new(&rs);
    let d = doc();
    let key = d.id.0;
    g.refresh(key, &d, None, None);
    rs.device.destroy();
    // The next refreshes run into the destroyed device: errors are recorded, nothing panics.
    let mut d2 = d.clone();
    d2.layers[0].opacity = 0.5;
    for _ in 0..3 {
        let r = g.refresh(key, &d2, Some(photocraft_geom::Rect::new(0, 0, 50, 50)), None);
        if r.kind == "lost" {
            break;
        }
    }
    assert!(g.read_texels(key).is_none() || g.fault().is_some());
    assert!(g.fault().is_some(), "device loss not detected");
    assert_eq!(g.refresh(key, &d2, None, None).kind, "lost");
}

#[test]
fn app_switches_to_the_cpu_canvas_and_keeps_the_documents() {
    let _gpu = gpu_lock();
    let rs = render_state();
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), photocraft_ui_egui::Services::default());
    app.set_wgpu(rs);
    app.run("file.new", json!({"width": 320, "height": 240})).unwrap();
    app.sync_views();
    assert!(app.gpu_active());
    assert_eq!(app.perf.gpu_info.canvas, "gpu");
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1000.0, 700.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            app.check_gpu(&ctx);
            egui::CentralPanel::default().show(ui, |ui| photocraft_ui_egui::canvas::document_area(app, ui));
            app.check_gpu(&ctx);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, photocraft_ui_egui::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    assert!(h.state().gpu_active(), "GPU canvas in use before the loss");
    // The device is lost (e.g. the OS killed a huge submission).
    h.state().gpu_health().unwrap().mark(Fault::Lost("killed by the OS".into()));
    h.run_steps(3);
    let app = h.state();
    assert!(!app.gpu_active(), "still on the GPU canvas");
    assert_eq!(app.session.documents().len(), 1, "document kept");
    assert_eq!(app.ui.status, gpu_status::LOST_MESSAGE);
    assert!(app.ui.status_error);
    assert!(app.ui.gpu_fallback_notice.as_deref().unwrap_or("").contains("killed by the OS"));
    assert!(app.ui.notices.is_empty(), "one recovery warning, no duplicate notice");
    assert!(app.perf.gpu_info.lost.as_deref().unwrap_or("").contains("killed by the OS"));
    assert_eq!(app.perf.gpu_info.canvas, "cpu");
    // The CPU path draws the document: a refresh after the loss is a CPU one.
    assert!(matches!(app.perf.last_refresh, "full" | "rect"), "{}", app.perf.last_refresh);
    // Editing keeps working.
    h.state_mut().run("layer.new.layer", json!({})).unwrap();
    h.run_steps(2);
    assert_eq!(h.state().session.active().map(|d| d.doc.layers.len()), Some(2));
    // The perf output carries the state for agents.
    let perf = serde_json::to_value(&h.state().perf).unwrap();
    assert_eq!(perf["gpuInfo"]["canvas"], "cpu");
}

#[test]
fn a_window_with_the_cpu_canvas_reports_its_loss_on_the_shared_device() {
    let _gpu = gpu_lock();
    let rs = render_state();
    let shared = li_gpu::install_window(&rs.instance, &rs.adapter, &rs.device, &rs.queue);
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), photocraft_ui_egui::Services::default());
    app.watch_window_device(&rs);
    assert!(app.destroy_window_device());
    gpu_status::check_window(&mut app, &egui::Context::default());
    assert!(app.window_lost());
    assert!(shared.health.device_lost(), "the desktop app restarts from this flag");
}

#[test]
fn started_hook_runs_once_after_the_first_frames() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), photocraft_ui_egui::Services::default());
    let runs = std::rc::Rc::new(std::cell::Cell::new(0));
    let r = runs.clone();
    app.on_started(move |_| r.set(r.get() + 1));
    let ctx = egui::Context::default();
    for frame in 1..=2 {
        app.frame = frame;
        app.check_gpu(&ctx);
        assert_eq!(runs.get(), 0, "too early (frame {frame})");
    }
    for frame in 3..=6 {
        app.frame = frame;
        app.check_gpu(&ctx);
        assert_eq!(runs.get(), 1, "runs once (frame {frame})");
    }
}

#[test]
fn system_info_lists_the_graphics_state() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), photocraft_ui_egui::Services::default());
    app.perf.gpu_info.adapter = "Test GPU".into();
    app.perf.gpu_info.backend = "dx12".into();
    app.perf.gpu_info.preference = "auto".into();
    app.perf.gpu_info.selected = "dx12".into();
    app.perf.gpu_info.fallback = Some("the previous start didn't finish on vulkan; using dx12".into());
    let lines = gpu_status::system_info(&app);
    let text = lines.join("\n");
    for want in ["Graphics adapter: Test GPU", "Backend: dx12", "Selected at launch: dx12", "Fallback: the previous start", "Image compositor: CPU"] {
        assert!(text.contains(want), "{want} missing from\n{text}");
    }
    let v = gpu_status::system_info_json(&app);
    assert_eq!(v["gpu"]["adapter"], "Test GPU");
}

#[test]
fn single_validation_error_retries_on_cpu_and_recovers_gpu() {
    let _gpu = gpu_lock();
    let rs = render_state();
    let g = GpuCanvas::new(&rs);
    let d = doc();
    let key = d.id.0;
    assert_eq!(g.refresh(key, &d, None, None).kind, "gpu-full");
    g.health()
        .uncaptured(&eframe::wgpu::Error::Validation { source: Box::new(std::io::Error::other("test")), description: "injected validation error".into() });
    assert!(g.fault().is_none());
    assert!(g.recover_transient_errors());
    let retried = g.refresh(key, &d, None, None);
    assert_eq!(retried.kind, "full");
    assert!(retried.fallback.as_deref().unwrap().contains("paused for recovery; using the CPU compositor"));
    assert!(g.fault().is_none());
    assert!(g.health().can_present(), "CPU uploads remain visible during backoff");
    assert!(!g.health().can_render(), "acceleration remains paused during backoff");
    assert_eq!(g.refresh(key, &d, None, None).kind, "full", "backoff keeps compute on CPU");
    std::thread::sleep(std::time::Duration::from_millis(4100));
    // The shell calls this admission check before refreshing a production canvas.
    g.resume_compute_after_backoff();
    assert!(g.health().can_render());
    assert_eq!(g.refresh(key, &d, None, None).kind, "full", "the invalidated refresh is retried once on CPU");
    assert_eq!(g.refresh(key, &d, None, None).kind, "gpu-full", "automatic retry after backoff");
    assert!(!g.recover_transient_errors());
    let (_, _, pixels) = g.read_texels(key).unwrap();
    assert!((pixels[0][0] - 0.2).abs() < 1.0 / 255.0);
}

#[test]
fn validation_errors_in_three_frames_pause_compute_and_keep_the_canvas() {
    let _gpu = gpu_lock();
    let rs = render_state();
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
    app.set_wgpu(rs);
    app.run("file.new", json!({"width": 32, "height": 32})).unwrap();
    let health = app.gpu_health().unwrap().clone();
    for frame in 0..3 {
        app.frame = frame;
        app.check_gpu(&egui::Context::default());
        health
            .uncaptured(&eframe::wgpu::Error::Validation { source: Box::new(std::io::Error::other("test")), description: "injected validation error".into() });
        app.check_gpu(&egui::Context::default());
        assert!(app.gpu_active(), "recoverable compute errors retain the window device");
    }
    assert_eq!(health.strikes(), 3);
    assert!(matches!(health.fault(), Some(Fault::Error(_))));
    assert!(!health.can_render());
    assert!(health.can_present());
    assert_eq!(app.session.documents().len(), 1);
    assert!(app.ui.gpu_fallback_notice.is_none(), "only terminal device loss requires the recovery notice");
    health.retry_now();
    app.check_gpu(&egui::Context::default());
    assert!(app.gpu_active());
    assert!(health.can_render());
    assert!(health.fault().is_none());
    assert!(app.gpu_health().unwrap().can_render(), "the shell observes retry on the same health flag");
}
