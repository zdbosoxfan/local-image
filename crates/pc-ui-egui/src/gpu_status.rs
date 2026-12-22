//! GPU health in the shell (#243, #4): recoverable errors pause GPU compute while the existing
//! canvas presents CPU-composited textures, then compute resumes on the same device after backoff.
//! A lost device or a panic in GPU work drops the GPU canvas, and every document keeps drawing
//! through the CPU compositor and egui textures for the rest of the session, with a recovery
//! warning. Also runs the desktop app's "started" hook once the first frames have rendered (the
//! crash-safe startup marker), and provides the Help › System Info text (including the monitor
//! profile in use).

use serde_json::json;

use crate::PhotocraftApp;

/// Notice title when the device was lost.
pub const LOST_MESSAGE: &str = "GPU device was lost; using the CPU renderer.";
/// Notice title when the device reported an error (out of memory, validation, internal).
pub const ERROR_MESSAGE: &str = "GPU error; using the CPU renderer.";
/// Frames after which startup counts as done even if a document never drew.
const STARTED_MAX_FRAMES: u64 = 120;

/// Hook run once the app has rendered its first frames (see [`PhotocraftApp::on_started`]).
pub type StartedHook = Box<dyn FnOnce(&mut PhotocraftApp)>;

/// Per-frame check: switch to the CPU canvas when the GPU device was lost or GPU work panicked, and
/// run the started hook.
pub fn check(app: &mut PhotocraftApp, ctx: &egui::Context) {
    recover_after_panic(app, ctx);
    // A frame boundary for the error strikes (`li_gpu::health`): recoverable errors invalidate
    // cached GPU results and pause compute; only device loss or a panic drops the GPU canvas.
    if let Some(g) = &app.gpu {
        g.begin_frame(app.frame);
    }
    if app.gpu.as_ref().is_some_and(|g| g.recover_transient_errors()) {
        app.canvases.clear();
        app.proxy_uploaded = None;
        ctx.request_repaint();
    }
    let fault = app.gpu.as_ref().and_then(|g| {
        let fault = g.fault()?;
        // A `Lost` fault can be recorded without a real loss (an error's text, a simulated loss) and
        // must not make a panic skip its save, so the device decides.
        Some(match g.health().panicked() {
            Some(detail) if !g.health().device_lost() => li_gpu::Fault::Panicked(detail),
            _ => fault,
        })
    });
    if let Some(fault) = fault {
        fall_back(app, &fault);
        // The window can still be drawn, so the app stays open, but the CPU canvas runs the same
        // compositor: save unsaved work now, in case the bug takes the process down next. A device
        // that is lost, now or on a later frame, takes the loss path in `check_window` instead.
        if matches!(fault, li_gpu::Fault::Panicked(_)) {
            app.gpu_panic_recovery = Some(0.0);
            app.gpu_panic_attempts = 0;
            recover_after_panic(app, ctx);
        }
        ctx.request_repaint();
    }
    if app.started.is_some() {
        // Frames 1–2 set up fonts; by frame 3 the window has presented, and a document open at
        // launch has drawn its canvas (or the GPU path was abandoned).
        let drawn = app.session.documents().is_empty() || !app.perf.last_refresh.is_empty() || app.gpu.is_none();
        if app.frame >= 3 && (drawn || app.frame >= STARTED_MAX_FRAMES) {
            if let Some(hook) = app.started.take() {
                hook(app);
            }
        } else {
            ctx.request_repaint();
        }
    }
}

/// End-of-frame check of the device the window itself draws with. Once wgpu reports it
/// lost (a driver reset, for example after the PC slept), egui-wgpu can't draw another frame: one
/// with shapes panics creating its staging buffers, and one without leaves a frozen window
/// whose close button opens an unsaved-changes prompt nobody can see. So this frame and every later
/// one draw nothing; the first writes every unsaved document to crash recovery, waits for the
/// writes, and closes the app without asking once all of them are saved. The desktop app then starts
/// again by itself and reopens the documents. If a write fails (a full disk, say) the app stays open with the documents in
/// memory and tries again every [`RECOVERY_RETRY_SECS`]: closing would lose them.
pub fn check_window(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some((device, health)) = app.window_device.as_ref() else { return };
    // A loss while the app sat idle or the PC slept is noticed here, before the next frame.
    health.probe(device);
    if !health.device_lost() {
        return;
    }
    ctx.graphics_mut(|g| *g = Default::default());
    let now = ctx.input(|i| i.time);
    if !app.window_lost {
        app.window_lost = true;
        let reason = health.fault().map_or_else(|| "GPU device lost".to_string(), |f| f.to_string());
        log::error!("{reason}: the window can't be drawn any more; saving unsaved documents for recovery and closing");
    } else {
        match app.window_recovery_retry {
            // Saved, and the close is on its way.
            None => return,
            Some(at) if now < at => {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64((at - now).max(0.0)));
                return;
            }
            Some(_) => {}
        }
    }
    match save_for_recovery(app) {
        Ok(()) => {
            app.window_recovery_retry = None;
            app.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        Err(e) => {
            log::error!("{e}; keeping the documents open and trying again in {RECOVERY_RETRY_SECS} s");
            app.window_recovery_retry = Some(now + RECOVERY_RETRY_SECS);
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(RECOVERY_RETRY_SECS));
        }
    }
}

/// Save unsaved work for recovery after a panic in GPU work, once it is due
/// (`gpu_panic_recovery`), without closing: the window can still draw. A host without crash-recovery
/// autosave (the web build) has nowhere to save to and says nothing; a save that fails is reported
/// once and tried again every [`RECOVERY_RETRY_SECS`], up to [`PANIC_RECOVERY_ATTEMPTS`] times. Once
/// the window's device is lost, `check_window` saves.
fn recover_after_panic(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some(at) = app.gpu_panic_recovery else { return };
    let now = ctx.input(|i| i.time);
    if now < at {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((at - now).max(0.0)));
        return;
    }
    if app.window_lost || app.services.autosave.is_none() {
        app.gpu_panic_recovery = None;
        return;
    }
    match save_for_recovery(app) {
        Ok(()) => {
            log::info!("unsaved documents saved for recovery after a panic in GPU work");
            app.gpu_panic_recovery = None;
        }
        Err(e) => {
            app.gpu_panic_attempts += 1;
            log::error!("{e} (after a panic in GPU work; attempt {} of {PANIC_RECOVERY_ATTEMPTS})", app.gpu_panic_attempts);
            if app.gpu_panic_attempts == 1 {
                let title = tl!("Local Image could not save your unsaved work for recovery after a graphics error; save it yourself.");
                crate::notices::post(app, title, vec![e], true, None);
            }
            if app.gpu_panic_attempts >= PANIC_RECOVERY_ATTEMPTS {
                app.gpu_panic_recovery = None;
            } else {
                app.gpu_panic_recovery = Some(now + RECOVERY_RETRY_SECS);
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(RECOVERY_RETRY_SECS));
            }
        }
    }
}

/// How many times the recovery save after a panic in GPU work is tried before it is left to the
/// user: each attempt queues every unsaved document again and waits for the writes on this thread.
const PANIC_RECOVERY_ATTEMPTS: u32 = 3;

/// Seconds between attempts to save unsaved work for recovery after the window's device was lost
/// or GPU work panicked.
pub const RECOVERY_RETRY_SECS: f64 = 2.0;

/// Write every document with unsaved changes to crash recovery, whatever the autosave timer and
/// preference, and wait until the writes finished (see `Services::flush_autosaves`). `Ok` only when
/// each of them is known to be on disk.
fn save_for_recovery(app: &mut PhotocraftApp) -> Result<(), String> {
    let jobs: Vec<_> = app.session.documents().iter().filter(|d| d.is_dirty()).map(|d| (d.doc.clone(), d.revision, d.path.clone())).collect();
    if jobs.is_empty() {
        return Ok(());
    }
    // (document id, why) for each document not known to be saved.
    let mut failed: Vec<(u64, String)> = Vec::new();
    let Some(save) = app.services.autosave.as_mut() else { return Err("no crash-recovery autosave".into()) };
    for (doc, revision, path) in &jobs {
        if let Err(e) = save(doc, *revision, path.as_deref()) {
            failed.push((doc.id.0, format!("{}: {e}", doc.name)));
        }
    }
    // Without a flush, only a service whose `autosave` reports the finished write can confirm it.
    let outcomes = match app.services.flush_autosaves.as_mut() {
        Some(flush) => flush(),
        None if app.services.autosave_results.is_none() => Vec::new(),
        None => return Err("crash-recovery autosaves can't be waited for".into()),
    };
    let confirm = app.services.flush_autosaves.is_some();
    for (doc, revision, _) in &jobs {
        if failed.iter().any(|(id, _)| *id == doc.id.0) {
            continue;
        }
        // The writer skips to the newest queued snapshot, so a later revision confirms this one.
        let mine: Vec<_> = outcomes.iter().filter(|(id, written, _)| *id == doc.id.0 && written >= revision).collect();
        if let Some((.., Err(e))) = mine.iter().find(|(.., outcome)| outcome.is_err()) {
            failed.push((doc.id.0, format!("{}: {e}", doc.name)));
        } else if confirm && mine.is_empty() {
            failed.push((doc.id.0, format!("{}: the write wasn't confirmed", doc.name)));
        } else {
            log::info!("{} (revision {revision}) saved for recovery", doc.name);
        }
    }
    let failed: Vec<_> = failed.into_iter().map(|(_, why)| why).collect();
    if failed.is_empty() { Ok(()) } else { Err(format!("couldn't save for recovery: {}", failed.join("; "))) }
}

/// Drop the GPU canvas after `fault`: free its resources, send every view through the CPU
/// path, record why, and tell the user. Documents are untouched.
pub fn fall_back(app: &mut PhotocraftApp, fault: &li_gpu::health::Fault) {
    let Some(gpu) = app.gpu.take() else { return };
    log::error!("{fault}; using the CPU renderer for the rest of the session");
    gpu.release();
    // Canvas caches pointed at GPU textures: rebuild them as egui textures.
    app.canvases.clear();
    app.proxy_uploaded = None;
    app.prefs_rt.gpu_style = None;
    app.perf.gpu = false;
    app.perf.gpu_fallback = Some(fault.to_string());
    app.perf.gpu_info.canvas = "cpu".into();
    app.perf.gpu_info.lost = Some(fault.to_string());
    let title = if fault.is_lost() { LOST_MESSAGE } else { ERROR_MESSAGE };
    queue_fallback_notice(app, fault.to_string());
    app.ui.status = title.to_string();
    app.ui.status_error = true;
}

/// Help › System Info: version, platform and the graphics state.
pub fn system_info(app: &PhotocraftApp) -> Vec<String> {
    let mut v = vec![
        format!("Local Image {}", photocraft_engine::build_info::long_version()),
        format!("Platform: {} {}", std::env::consts::OS, std::env::consts::ARCH),
    ];
    v.extend(app.perf.gpu_info.lines());
    v.extend(crate::monitor_status::summary_lines(app));
    v
}

/// The `help.systemInfo` result: the same facts as JSON.
pub fn system_info_json(app: &PhotocraftApp) -> serde_json::Value {
    json!({
        "version": photocraft_engine::build_info::long_version(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "gpu": app.perf.gpu_info,
        "monitor": app.session.color.monitor_status(),
        "displays": app.session.color.display_statuses(),
        "lines": system_info(app),
    })
}

/// Queue the same recovery warning for startup and runtime failures.
pub fn queue_fallback_notice(app: &mut PhotocraftApp, reason: impl Into<String>) {
    app.ui.gpu_fallback_notice = Some(reason.into());
}

/// Run the started hook now if it hasn't run (a host showing another module, whose frames don't
/// go through [`check`]).
pub fn finish_startup(app: &mut PhotocraftApp) {
    if let Some(hook) = app.started.take() {
        hook(app);
    }
}

/// The status bar's (and the Library title bar's) CPU-mode indicator: shown while GPU
/// acceleration is off because of a failure, with the reason and Retry GPU in its popup.
pub fn status_pill(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let Some(reason) = app.perf.gpu_info.failure().map(str::to_owned) else { return };
    let t = crate::theme::Tokens::get(ui.ctx());
    let text = tl!("CPU mode");
    let galley = ui.painter().layout_no_wrap(text.to_owned(), egui::FontId::proportional(11.5), t.warning);
    let size = egui::vec2(galley.size().x + 26.0, 18.0);
    let (r, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 9.0, t.hover);
    }
    ui.painter().circle_filled(egui::pos2(r.left() + 10.0, r.center().y), 3.5, t.warning);
    ui.painter().galley(egui::pos2(r.left() + 18.0, r.center().y - galley.size().y / 2.0), galley, t.warning);
    let resp = resp.on_hover_text(tl!("GPU acceleration is off after a graphics failure."));
    let mut retry = false;
    egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_max_width(360.0);
        ui.label(egui::RichText::new(tl!("GPU acceleration is off after a graphics failure.")).color(t.warning));
        ui.collapsing(tl!("Details"), |ui| {
            ui.label(&reason);
        });
        ui.label(tl!("Retry GPU requires a restart. Save your work first."));
        if crate::widgets::secondary_button(ui, tl!("Retry GPU"), 120.0).clicked() {
            retry = true;
            ui.close();
        }
    });
    if retry && let Err(error) = choose_recovery(app, true) {
        crate::notices::error(app, error);
    }
}

/// Store the next-launch choice without restarting or risking unsaved documents.
fn choose_recovery(app: &mut PhotocraftApp, retry: bool) -> Result<(), String> {
    let previous = app.session.prefs().performance.clone();
    app.run(
        "prefs.set",
        json!({"values": {
            "performance.renderingMode": if retry { "gpu" } else { "cpu" },
            "performance.gpuBackend": "auto"
        }}),
    )?;
    if let Err(error) = crate::prefs_ui::save_preferences(app) {
        // A later save must not store the choice whose own save failed.
        app.session.edit_prefs(|prefs| prefs.performance = previous);
        return Err(error);
    }
    app.ui.gpu_fallback_notice = None;
    if !retry {
        app.perf.gpu_info.recovery = None;
        app.perf.gpu_info.lost = None;
    }
    if retry {
        crate::notices::post(
            app,
            "GPU retry scheduled",
            vec!["Save your work and restart Local Image to retry GPU acceleration. CPU rendering remains active for this session.".into()],
            false,
            None,
        );
    }
    Ok(())
}

/// Recovery is an explicit choice; the CPU document renderer stays active while the user works.
pub fn show_fallback(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some(reason) = app.ui.gpu_fallback_notice.clone() else { return };
    let t = crate::theme::Tokens::get(ctx);
    let mut choice = None;
    egui::Window::new(tl!("Switched to CPU rendering"))
        .id(egui::Id::new("gpu-fallback-warning"))
        .collapsible(false)
        .resizable(false)
        .default_width(440.0)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(egui::RichText::new(tl!("GPU acceleration could not continue. Your documents are unchanged.")).color(t.warning));
            ui.label(tl!("Local Image is using the CPU image compositor. The window may still use your graphics adapter."));
            ui.collapsing(tl!("Details"), |ui| {
                ui.label(&reason);
            });
            ui.label(tl!("Retry GPU requires a restart. Save your work first."));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                use crate::widgets::{ButtonRole, DialogButton};
                let buttons =
                    [DialogButton::new(ButtonRole::Default, tl!("Keep Using CPU"), 150.0), DialogButton::new(ButtonRole::Alternate, tl!("Retry GPU"), 120.0)];
                if let Some(role) = crate::widgets::dialog_buttons(ui, &buttons) {
                    choice = Some(role == ButtonRole::Alternate);
                }
            });
        });
    if let Some(retry) = choice
        && let Err(error) = choose_recovery(app, retry)
    {
        crate::notices::error(app, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_warning_keeps_reason_in_inspectable_state() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        queue_fallback_notice(&mut app, "device unavailable");
        let state = serde_json::to_value(&app.ui).unwrap();
        assert_eq!(state["gpu_fallback_notice"], "device unavailable");
        assert_eq!(crate::control::inspect(&app, &egui::Context::default())["gpuFallbackNotice"], "device unavailable");
    }

    #[test]
    fn failed_preference_save_keeps_recovery_warning_open() {
        let services = crate::Services { save_prefs: Some(Box::new(|_| Err("disk full".into()))), ..Default::default() };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        queue_fallback_notice(&mut app, "GPU fault");
        assert!(choose_recovery(&mut app, true).is_err());
        assert_eq!(app.ui.gpu_fallback_notice.as_deref(), Some("GPU fault"));
        assert!(app.ui.notices.is_empty());
    }

    #[test]
    fn failed_retry_save_restores_the_previous_preferences() {
        let services = crate::Services { save_prefs: Some(Box::new(|_| Err("disk full".into()))), ..Default::default() };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        app.run("prefs.set", json!({"values": {"performance.renderingMode": "cpu", "performance.gpuBackend": "vulkan"}})).unwrap();
        let before = app.session.prefs().performance.clone();
        queue_fallback_notice(&mut app, "GPU fault");
        assert_eq!(choose_recovery(&mut app, true), Err("disk full".into()));
        assert_eq!(app.session.prefs().performance, before);
    }

    #[test]
    fn cpu_mode_after_a_failure_stays_visible() {
        let mut info = crate::gpu_canvas::GpuInfo { canvas: "cpu".into(), ..Default::default() };
        assert_eq!(info.failure(), None, "CPU chosen by the user: nothing to report");
        info.recovery = Some("WGPU error: No suitable graphics adapter found".into());
        assert_eq!(info.failure(), Some("WGPU error: No suitable graphics adapter found"));
        assert!(info.lines().iter().any(|l| l.contains("No suitable graphics adapter")));
        info.canvas = "gpu".into();
        assert_eq!(info.failure(), None);
        // The status bar draws the indicator without panicking, in both chrome styles.
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.perf.gpu_info = crate::gpu_canvas::GpuInfo { canvas: "cpu".into(), recovery: Some("driver hang".into()), ..Default::default() };
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| status_pill(&mut app, ui));
        output.textures_delta.clear();
    }

    type Saves = std::rc::Rc<std::cell::RefCell<Vec<(u64, u64)>>>;

    /// An app on the GPU canvas with one unsaved document, and the (document, revision) pairs its
    /// crash-recovery autosave wrote.
    fn app_with_unsaved_work() -> (PhotocraftApp, eframe::egui_wgpu::RenderState, Saves) {
        let rs = egui_kittest::wgpu::create_render_state(crate::gpu_canvas::wgpu_setup(), Default::default());
        let saved = Saves::default();
        let (saves, flushed) = (saved.clone(), saved.clone());
        let services = crate::Services {
            autosave: Some(Box::new(move |doc, revision, _| {
                saves.borrow_mut().push((doc.id.0, revision));
                Ok(())
            })),
            flush_autosaves: Some(Box::new(move || flushed.borrow().iter().map(|&(id, revision)| (id, revision, Ok(()))).collect())),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        app.set_wgpu(rs.clone());
        app.run("file.new", json!({"width": 64, "height": 48})).unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        (app, rs, saved)
    }

    /// The open document and its revision, which is unsaved.
    fn unsaved(app: &PhotocraftApp) -> (u64, u64) {
        app.session.active().filter(|d| d.is_dirty()).map(|d| (d.doc.id.0, d.revision)).expect("an unsaved document")
    }

    /// A panic inside an upload, as a bug in the CPU work around the write raises it.
    fn panic_in_upload(app: &PhotocraftApp, message: &'static str) {
        let rgba = vec![255u8; 8 * 8 * 4];
        let gpu = app.gpu.as_ref().expect("a GPU canvas");
        gpu.upload_full(1, [8, 8], &rgba);
        crate::gpu_canvas::test_hooks::arm_upload_panic(message);
        assert!(!gpu.upload_rect(1, [0, 0], [8, 8], &rgba));
    }

    /// A panic in the work around an upload on a working device keeps the window open, drops to the
    /// CPU canvas and saves unsaved work for recovery, even when its text names a lost device.
    #[test]
    fn a_panicking_upload_saves_unsaved_work_for_recovery_and_keeps_the_window_open() {
        let _gate = crate::gpu_test_support::lock();
        for message in ["index out of bounds: the len is 4 but the index is 9", "Error in Queue::write_texture: Parent device is lost"] {
            let (mut app, _rs, saved) = app_with_unsaved_work();
            panic_in_upload(&app, message);
            let ctx = egui::Context::default();
            check(&mut app, &ctx);
            check_window(&mut app, &ctx);
            assert!(!app.gpu_active(), "{message}: the CPU canvas draws now");
            assert_eq!(app.perf.gpu_info.lost, Some(format!("GPU work panicked: {message}")));
            assert_eq!(*saved.borrow(), [unsaved(&app)], "{message}: saved for recovery once");
            assert!(app.ui.notices.is_empty(), "{message}: the save succeeded");
            assert!(!app.window_lost() && !app.allow_close, "{message}: the window is not closed for it");
            li_gpu::device::release_window();
        }
    }

    /// A panic whose text names no loss, on a device that really is lost, is a loss: the device is
    /// asked, and the recovery save and close of the loss path run.
    #[test]
    fn a_panic_on_a_destroyed_device_takes_the_loss_path() {
        let _gate = crate::gpu_test_support::lock();
        let (mut app, rs, saved) = app_with_unsaved_work();
        let gpu = app.gpu.clone().expect("a GPU canvas");
        let rgba = vec![255u8; 8 * 8 * 4];
        gpu.upload_full(1, [8, 8], &rgba);
        assert!(gpu.health().wait(&rs.device, None));
        // Destroyed, and not polled yet: wgpu has not reported the loss to the health flag.
        rs.device.destroy();
        assert!(gpu.fault().is_none(), "the loss is not known yet");
        crate::gpu_canvas::test_hooks::arm_upload_panic("something unrelated panicked");
        assert!(!gpu.upload_rect(1, [0, 0], [8, 8], &rgba));
        assert!(gpu.health().device_lost(), "the device was asked");
        let ctx = egui::Context::default();
        check(&mut app, &ctx);
        check_window(&mut app, &ctx);
        assert!(app.window_lost() && app.allow_close, "the loss path saves and closes");
        assert_eq!(*saved.borrow(), [unsaved(&app)], "saved for recovery");
        li_gpu::device::release_window();
    }

    /// The panic is kept when an error was recorded before it and another one after it.
    #[test]
    fn a_panic_survives_other_faults_and_still_saves_for_recovery() {
        let _gate = crate::gpu_test_support::lock();
        let (mut app, _rs, saved) = app_with_unsaved_work();
        let health = app.gpu_health().expect("health");
        health.mark(li_gpu::Fault::Error("Validation Error".into()));
        health.note_panic(&"boom".to_string(), None);
        health.mark(li_gpu::Fault::Error("Out of Memory".into()));
        check(&mut app, &egui::Context::default());
        assert_eq!(app.perf.gpu_info.lost.as_deref(), Some("GPU work panicked: boom"));
        assert_eq!(*saved.borrow(), [unsaved(&app)], "saved for recovery");
        li_gpu::device::release_window();
    }

    /// A host without crash-recovery autosave (the web build) has nowhere to save to and says
    /// nothing.
    #[test]
    fn a_panic_without_an_autosave_service_shows_no_error() {
        let _gate = crate::gpu_test_support::lock();
        let (mut app, _rs, saved) = app_with_unsaved_work();
        app.services.autosave = None;
        app.services.flush_autosaves = None;
        panic_in_upload(&app, "boom");
        check(&mut app, &egui::Context::default());
        assert!(!app.gpu_active() && app.gpu_panic_recovery.is_none(), "on the CPU canvas, nothing pending");
        assert!(app.ui.notices.is_empty(), "no error notice");
        assert!(saved.borrow().is_empty());
        li_gpu::device::release_window();
    }

    /// A configured save that fails is tried again until it works.
    #[test]
    fn a_failed_recovery_save_after_a_panic_is_tried_again() {
        let _gate = crate::gpu_test_support::lock();
        let (mut app, _rs, saved) = app_with_unsaved_work();
        let saves = saved.clone();
        let mut failed = false;
        app.services.autosave = Some(Box::new(move |doc, revision, _| {
            if !std::mem::replace(&mut failed, true) {
                return Err("disk full".into());
            }
            saves.borrow_mut().push((doc.id.0, revision));
            Ok(())
        }));
        panic_in_upload(&app, "boom");
        let ctx = egui::Context::default();
        check(&mut app, &ctx);
        assert!(app.gpu_panic_recovery.is_some() && saved.borrow().is_empty(), "the failed save is scheduled again");
        assert_eq!(app.ui.notices.len(), 1, "the first failure is said once");
        assert!(!app.window_lost() && !app.allow_close);
        // Due now: the second attempt works.
        app.gpu_panic_recovery = Some(0.0);
        check(&mut app, &ctx);
        assert!(app.gpu_panic_recovery.is_none(), "saved");
        assert_eq!(*saved.borrow(), [unsaved(&app)]);
        li_gpu::device::release_window();
    }

    /// A save that keeps failing is reported once and given up after [`PANIC_RECOVERY_ATTEMPTS`].
    #[test]
    fn a_recovery_save_that_keeps_failing_is_reported_once_and_given_up() {
        let _gate = crate::gpu_test_support::lock();
        let (mut app, _rs, _) = app_with_unsaved_work();
        let attempts = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = attempts.clone();
        app.services.autosave = Some(Box::new(move |_, _, _| {
            count.set(count.get() + 1);
            Err("disk full".into())
        }));
        panic_in_upload(&app, "boom");
        let ctx = egui::Context::default();
        check(&mut app, &ctx);
        for _ in 0..PANIC_RECOVERY_ATTEMPTS + 2 {
            if app.gpu_panic_recovery.is_some() {
                app.gpu_panic_recovery = Some(0.0);
            }
            check(&mut app, &ctx);
        }
        assert_eq!(attempts.get(), PANIC_RECOVERY_ATTEMPTS, "stops after the attempts");
        assert!(app.gpu_panic_recovery.is_none());
        assert_eq!(app.ui.notices.len(), 1, "said once, not on every attempt");
        li_gpu::device::release_window();
    }

    /// A `Lost` fault recorded without a real loss (an error's text, a simulated loss) doesn't make a
    /// recorded panic skip its save: the device decides.
    #[test]
    fn a_panic_then_a_loss_text_on_a_healthy_device_still_saves_for_recovery() {
        let _gate = crate::gpu_test_support::lock();
        let (mut app, _rs, saved) = app_with_unsaved_work();
        let health = app.gpu_health().expect("health");
        health.note_panic(&"boom".to_string(), None);
        health.mark(li_gpu::Fault::Lost("simulated (the text of an uncaptured error)".into()));
        assert!(!health.device_lost());
        let ctx = egui::Context::default();
        check(&mut app, &ctx);
        check_window(&mut app, &ctx);
        assert_eq!(*saved.borrow(), [unsaved(&app)], "saved for recovery");
        assert!(!app.window_lost() && !app.allow_close, "the window stays open");
        li_gpu::device::release_window();
    }

    /// A panic inside the compositor's refresh is a panic like the others: saved for recovery, the
    /// window kept, not a lost device.
    #[test]
    fn a_compositor_refresh_panic_is_saved_not_lost() {
        let _gate = crate::gpu_test_support::lock();
        let (mut app, _rs, saved) = app_with_unsaved_work();
        let doc = app.session.active().expect("a document").doc.clone();
        crate::gpu_canvas::test_hooks::arm_refresh_panic("index out of bounds in the compositor");
        let gpu = app.gpu.clone().expect("a GPU canvas");
        assert!(gpu.composite(&doc, doc.bounds(), false).is_err());
        assert_eq!(gpu.health().panicked().as_deref(), Some("index out of bounds in the compositor"));
        assert!(!gpu.health().device_lost());
        let ctx = egui::Context::default();
        check(&mut app, &ctx);
        check_window(&mut app, &ctx);
        assert_eq!(app.perf.gpu_info.lost.as_deref(), Some("GPU work panicked: index out of bounds in the compositor"));
        assert_eq!(*saved.borrow(), [unsaved(&app)], "saved for recovery");
        assert!(!app.window_lost() && !app.allow_close);
        li_gpu::device::release_window();
    }

    #[test]
    fn recovery_choices_save_next_launch_mode_without_restarting() {
        let saves = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = saves.clone();
        let services = crate::Services {
            save_prefs: Some(Box::new(move |_| {
                count.set(count.get() + 1);
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        app.perf.gpu_info.canvas = "cpu".into();
        app.perf.gpu_info.recovery = Some("startup failure".into());
        app.perf.gpu_info.lost = Some("device unavailable".into());
        queue_fallback_notice(&mut app, "device unavailable");
        choose_recovery(&mut app, false).unwrap();
        assert_eq!(app.perf.gpu_info.failure(), None, "Keep Using CPU acknowledges the displayed recovery reason");
        assert_eq!(app.session.prefs().performance.rendering_mode, photocraft_engine::prefs::RenderingMode::Cpu);
        assert_eq!(app.session.prefs().get("performance.renderingMode"), Some(json!("cpu")));
        assert!(app.ui.gpu_fallback_notice.is_none());
        crate::prefs_ui::tick(&mut app, &egui::Context::default());
        assert_eq!(saves.get(), 1, "recovery choice writes once");
        choose_recovery(&mut app, true).unwrap();
        assert_eq!(app.session.prefs().performance.rendering_mode, photocraft_engine::prefs::RenderingMode::Gpu);
        assert_eq!(app.session.prefs().get("performance.renderingMode"), Some(json!("gpu")));
        assert!(app.gpu.is_none());
        crate::prefs_ui::tick(&mut app, &egui::Context::default());
        assert_eq!(saves.get(), 2, "retry choice writes once");
    }
}
