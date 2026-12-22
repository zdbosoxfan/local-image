//! LightCraft's egui frontend: a Lightroom-style UI over `lightcraft-engine`.
//!
//! The UI is thin: every action goes through [`LightcraftApp::run`], which handles UI commands
//! (views, panels, zoom — see [`menus::ui_commands`]) and forwards everything else to the engine.
//! The same entry point serves menus, shortcuts, buttons and the control channel ([`control`]).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![expect(
    clippy::allow_attributes_without_reason,
    clippy::let_underscore_must_use,
    clippy::map_err_ignore,
    reason = "baseline 2026-10-25: unreviewed"
)]
#![cfg_attr(test, expect(clippy::unused_result_ok, reason = "baseline 2026-10-25: unreviewed"))]

mod auto_settings;
mod color_icons;
pub mod control;
mod crop_tools;
pub mod export_task;
pub mod file_dialog;
pub mod headless;
pub mod icons;
pub mod import;
mod keep_awake;
#[cfg(test)]
mod keymap_tests;
pub mod library_labels;
mod library_safety_ui;
pub mod links;
pub mod mask_ui;
pub mod menubar;
pub mod menus;
pub mod merge;
pub mod panels;
pub mod people_task;
pub mod proof_sheet;
pub mod render;
pub mod shortcuts;
pub mod smart_sort_keys;
pub mod smart_sort_task;
pub mod space_hand;
pub mod state;
pub mod tasks;
pub mod theme;
#[cfg(test)]
mod tool_icon_tests;
mod unfinished_edits;
pub mod vectorize_handoff;
pub mod widgets;

#[cfg(test)]
mod tests_ai;
#[cfg(test)]
mod tests_ai_masks;
#[cfg(test)]
mod tests_curve;
#[cfg(test)]
mod tests_develop_a;
#[cfg(test)]
mod tests_develop_c;
#[cfg(test)]
mod tests_develop_view;
#[cfg(test)]
mod tests_dialogs;
#[cfg(test)]
mod tests_doc_layers;
#[cfg(test)]
mod tests_grid;
#[cfg(test)]
mod tests_host_composite;
#[cfg(test)]
mod tests_i18n;
#[cfg(test)]
mod tests_lenscorr;
#[cfg(test)]
mod tests_library_problem;
#[cfg(test)]
mod tests_masking;
#[cfg(test)]
mod tests_masking_canvas;
#[cfg(test)]
mod tests_offline;
#[cfg(test)]
mod tests_panels;
#[cfg(test)]
mod tests_people;
#[cfg(test)]
mod tests_preset_import;
#[cfg(test)]
mod tests_quit_unsaved;
#[cfg(test)]
mod tests_scroll;
#[cfg(test)]
mod tests_slider_speed;
#[cfg(test)]
mod tests_smart_sort;
#[cfg(test)]
mod tests_space_hand;
#[cfg(test)]
mod tests_switch_library;
#[cfg(test)]
mod tests_text_field_saves;
#[cfg(test)]
mod tests_unsaved;

use std::sync::mpsc::{Receiver, Sender};

use lightcraft_engine::Session;
use serde_json::Value;

pub use control::{ControlRequest, ControlResponse};
pub use file_dialog::{FileDialogAnswer, FileDialogFn, FileDialogReply, FileDialogRequest};
pub use keep_awake::KeepAwakeFn;
pub use state::UiState;

pub type WriteFn = Box<dyn FnMut(&str, &[u8]) -> Result<(), String>>;
/// A writer other threads can use (background export).
pub type SharedWrite = std::sync::Arc<dyn Fn(&str, &[u8]) -> Result<(), String> + Send + Sync>;
pub type PngEncode = Box<dyn Fn(&li_raster::Rgba8) -> Vec<u8>>;
/// Reveal a file in the system file manager (Finder / Explorer / the folder on Linux).
pub type RevealFn = Box<dyn FnMut(&str) -> Result<(), String>>;
/// Open a URL in the user's browser.
pub type OpenUrlFn = Box<dyn FnMut(&str) -> Result<(), String>>;
/// Open a file in an application: `app` = "" for the host's own editor (Edit In), or
/// [`SYSTEM_DEFAULT_APP`].
pub type OpenWithFn = Box<dyn FnMut(&str, &str) -> Result<(), String>>;
/// The `app` an [`OpenWithFn`] gets for the system's default application (After Export with no
/// application given). It can't be typed as an application name.
pub const SYSTEM_DEFAULT_APP: &str = "\0system-default";
/// Something the host does with the session (web: back up or restore the library in browser
/// storage); the work may finish asynchronously.
pub type HostAction = Box<dyn FnMut(&mut Session) -> Result<Value, String>>;

/// Platform services injected by the host app (desktop or web).
#[derive(Default)]
pub struct Services {
    /// Show an open, save or folder dialog without waiting for it (see [`file_dialog`]): photos,
    /// presets, track logs, export destinations and every folder picker (desktop only).
    pub file_dialog: Option<FileDialogFn>,
    /// Move a source file into the recoverable system Trash.
    pub trash_file: Option<Box<dyn FnMut(&str) -> Result<(), String>>>,
    pub write: Option<WriteFn>,
    /// Thread-safe writer: with it, UI-started exports run in the background (desktop only).
    pub write_shared: Option<SharedWrite>,
    /// PNG encoder (the host links an image encoder; the UI crate stays codec-free).
    pub png: Option<PngEncode>,
    /// Show a file in the system file manager (desktop only).
    pub reveal: Option<RevealFn>,
    /// Host bridge; UI stays independent of li-ai and its downloader.
    pub download_models: Option<Box<dyn Fn(&str, bool) -> Result<(), String>>>,
    pub model_download_status: Option<Box<dyn Fn(&str) -> ModelDownloadStatus>>,
    /// Presence state from the host; no download is triggered by querying it.
    pub model_installed: Option<Box<dyn Fn(&str) -> bool>>,
    /// Open a web link in the browser (Help menu, About dialog).
    pub open_url: Option<OpenUrlFn>,
    /// Open a file in an external editor (Edit in External Editor; desktop only).
    pub open_with: Option<OpenWithFn>,
    /// File ▸ Back Up Library…: save the whole library (catalog and originals) as one file the
    /// user keeps (web only: there the library lives in browser storage, which the browser may
    /// clear; on the desktop it is a folder backed up like any other).
    pub backup_library: Option<HostAction>,
    /// File ▸ Restore Library from Backup… (web only; keeps the current library).
    pub restore_library: Option<HostAction>,
    /// local-image: the layers of a layered document (PSD, layered TIFF, `.pcraft`) for the
    /// read-only Layers list ([`panels::doc_layers`]); the host reads them (this crate has no
    /// layered-document reader). Runs on a worker thread.
    pub doc_layers: Option<panels::doc_layers::DocLayersFn>,
    /// Keep the system from sleeping or slowing the app down while a long job runs (macOS idle
    /// sleep and App Nap).
    pub keep_awake: Option<KeepAwakeFn>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Perf {
    /// Layout of the last frame ([`LightcraftApp::ui`], including commands run from widgets).
    pub frame_ms: f64,
    /// Per-frame logic before layout ([`LightcraftApp::logic`]: control channel, shortcuts,
    /// render polling, pending catalog persistence).
    pub logic_ms: f64,
    /// The whole update of the last frame: logic + layout.
    pub update_ms: f64,
    /// The slowest whole update since start.
    pub max_update_ms: f64,
    pub fps: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ModelDownloadStatus {
    pub running: bool,
    pub done: u64,
    pub total: u64,
    pub error: Option<String>,
}

#[cfg(test)]
mod gpu_test_support;

pub struct LightcraftApp {
    /// Per-catalog-revision caches of library-wide results the panels show every frame
    /// (expensive on big libraries).
    pub caches: Caches,
    pub session: Session,
    pub ui: UiState,
    /// Runtime host colours; the host remains the sole persisted theme authority.
    host_theme: Option<theme::Tokens>,
    pub services: Services,
    pub renderer: render::Renderer,
    pub perf: Perf,
    /// macOS: the host draws the traffic lights over our top bar.
    pub integrated_titlebar: bool,
    /// The host installed a native menu bar (no in-window menus then).
    pub native_menu: bool,
    /// Hosted menus live in the shared title row, independently of native menu handling.
    pub hosted_menus: bool,
    pub shared_shortcuts: bool,
    pub open_shared_shortcuts: bool,
    /// The host owns the read-only update worker/window.
    pub open_shared_updates: bool,
    /// Open the host's shared AI preferences from Library or Develop, on this section
    /// (`ai.connection`, `ai.tools`…).
    pub open_shared_ai: Option<String>,
    /// Hosted Preferences request (legacy command/tab ids are unchanged).
    pub open_shared_preferences: Option<String>,
    /// Legacy language commands update the shared Interface preference when hosted.
    pub open_shared_language: Option<li_i18n::Lang>,
    pub host_modal: bool,
    /// Runtime mirror of the host's single persisted shortcut authority.
    pub shortcut_overrides: std::collections::BTreeMap<String, String>,
    /// Shortcuts the native menu bar currently handles (`Cmd+Z`, `G`…): the egui shortcut handler
    /// leaves them alone so nothing fires twice.
    pub native_shortcuts: std::collections::HashSet<String>,
    /// A text field had the keyboard at the end of the last frame. egui drops the focus as Esc
    /// arrives, before the shortcuts are read, so this is how Esc there stays the field's own.
    pub text_focus: bool,
    /// The host is [`headless::Headless`] (it answers viewport screenshot commands itself).
    pub headless_host: bool,
    /// Warnings to show one at a time (damaged settings files…, issue #103).
    pub notices: Vec<String>,
    /// Quitting was stopped because changes couldn't be saved: the prompt's text.
    pub quit_prompt: Option<String>,
    /// Quit Anyway was chosen: the window may close with unsaved changes.
    pub quit_confirmed: bool,
    control_rx: Option<Receiver<ControlRequest>>,
    pending_screenshots: Vec<PendingShot>,
    screenshot_token: u64,
    /// Offscreen context for headless screenshots of the windowed app.
    shadow: Option<headless::HeadlessView>,
    /// Synthetic input events (from the control channel) injected one step per frame.
    pub synthetic: Vec<egui::Event>,
    /// Modifiers announced for synthetic input (held from a button down to its release).
    synthetic_mods: egui::Modifiers,
    /// Clear `synthetic_mods` on the next frame.
    synthetic_mods_release: bool,
    styled: bool,
    /// The language the installed fonts were built for: the CJK fallback order follows the UI
    /// language's script, so switching language reinstalls them.
    font_language: li_i18n::Lang,
    fonts_ready: bool,
    last_time: f64,
    /// Rect of the photo canvas and the displayed image (screen points) from the last frame.
    pub canvas_rect: Option<egui::Rect>,
    pub image_rect: Option<egui::Rect>,
    /// Scroll offsets (points) of the photo grid (vertical) and the filmstrip (horizontal) as
    /// drawn last (`ui.inspect` → `scroll`).
    pub grid_scroll: Option<f32>,
    pub film_scroll: Option<f32>,
    /// Widget registry from the last frame (automation ids → rects).
    pub widgets: Vec<(String, egui::Rect)>,
    /// In-progress on-canvas gesture (brush stroke points, gradient drag…).
    pub gesture: Option<panels::detail::Gesture>,
    /// Space is held over a tool on the photo: the view's hand has the pointer ([`space_hand`]).
    pub space_hand: Option<space_hand::SpaceHand>,
    /// What the loupe drew last frame: photo and source ("render", "cached", "embedded", "small",
    /// "thumb", "none").
    pub loupe_shown: Option<(lightcraft_catalog::PhotoId, &'static str)>,
    /// Photo Merge dialog previews and background merges.
    pub merge: merge::MergeState,
    /// An import in progress (the import review dialog's batches).
    pub import: Option<import::ImportTask>,
    pub(crate) import_preview_queue: std::collections::VecDeque<(u64, String, Vec<u64>)>,
    /// A folder scan in progress (feeds the import review).
    pub scan: Option<import::ScanTask>,
    /// A background export in progress.
    pub export: Option<export_task::ExportTask>,
    /// What `services.keep_awake` was last told.
    kept_awake: bool,
    pub smart_sort: Option<smart_sort_task::SmartSortTask>,
    pub people_task: Option<people_task::PeopleTask>,
    pub people_images: people_task::SeedImages,
    /// Background file-system work of other commands (Find Missing Photos, auto import…).
    pub tasks: tasks::Tasks,
    /// The files of the last finished background export (`ui.inspect` → `export.last`).
    pub last_export_result: Option<Value>,
    /// The look the loupe shows while the pointer rests on a preset or profile (set by the
    /// panels each frame; nothing is committed, no history entry).
    pub hover_preview: Option<HoverPreview>,
    /// What the Masking panel's status line says of the AI mask runs.
    pub ai_status: panels::ai_status::Status,
    /// The window is in full screen (as last reported by the host, or as last requested).
    pub window_is_fullscreen: bool,
    /// The GPU preference last applied, to apply Settings changes once.
    gpu_applied: Option<bool>,
    /// The memory budget setting last applied (MB, 0 = automatic).
    memory_applied: Option<u32>,
    /// The library failed to open at launch: the blocking window, then the temporary-session
    /// banner (issue #100). Cleared once a library opens.
    pub library_problem: Option<panels::library_problem::LibraryProblem>,
    /// local-image: the host installed the fonts (a superset of ours, with the same family
    /// names): never replace them.
    pub host_fonts: bool,
    /// local-image: a host session in Develop (Compositing's Camera Raw Filter): banner, OK/Cancel.
    pub host_session: Option<panels::host_session::HostSession>,
    /// local-image: photos being edited in Compositing, shown as their unsaved composite in the
    /// Library's loupe and grid (the host sets them; [`panels::host_composite`]).
    pub host_composites: std::collections::HashMap<lightcraft_catalog::PhotoId, panels::host_composite::HostComposite>,
    /// local-image: "Open in Compositing" was clicked on such a photo: the host shows its document.
    pub host_composite_open: Option<lightcraft_catalog::PhotoId>,
    /// The file dialog in progress, and the action waiting on it (see [`file_dialog`]).
    pub(crate) file_dialog: Option<file_dialog::Pending>,
    /// A path chosen for a widget: (its key, the path) (see [`LightcraftApp::ask_into`]).
    pub(crate) chosen: Option<(String, String)>,
    // Rust drops fields in declaration order. Keep this last: renderer pools must stop and
    // join their workers before we wait for compilation/queue idle, including in headless tests.
    _gpu_exit: GpuExit,
    #[cfg(test)]
    _gpu_test: gpu_test_support::Guard,
}

struct GpuExit;

impl Drop for GpuExit {
    fn drop(&mut self) {
        if !lightcraft_engine::gpu::quiesce(std::time::Duration::from_secs(120)) {
            log::error!("GPU initialization/work did not finish before Library shutdown");
        }
    }
}

impl LightcraftApp {
    pub fn new(mut session: Session, services: Services) -> Self {
        #[cfg(test)]
        let gpu_test = gpu_test_support::lock();
        // AI mask requests run on the model's worker; frames apply their results (never wait)
        session.segmenter.background = true;
        // so does Auto white balance that a paste or sync brings to undecoded photos (`tasks`)
        session.defer_auto_wb = true;
        Self {
            session,
            ui: UiState::default(),
            host_theme: None,
            services,
            renderer: render::Renderer::default(),
            perf: Perf::default(),
            caches: Caches::default(),
            integrated_titlebar: false,
            native_menu: false,
            hosted_menus: false,
            shared_shortcuts: false,
            open_shared_shortcuts: false,
            open_shared_updates: false,
            open_shared_ai: None,
            open_shared_preferences: None,
            open_shared_language: None,
            host_modal: false,
            shortcut_overrides: Default::default(),
            native_shortcuts: Default::default(),
            text_focus: false,
            headless_host: false,
            notices: vec![],
            quit_prompt: None,
            quit_confirmed: false,
            control_rx: None,
            pending_screenshots: vec![],
            screenshot_token: 0,
            shadow: None,
            synthetic: vec![],
            synthetic_mods: egui::Modifiers::NONE,
            synthetic_mods_release: false,
            styled: false,
            font_language: li_i18n::Lang::En,
            fonts_ready: false,
            last_time: 0.0,
            canvas_rect: None,
            image_rect: None,
            grid_scroll: None,
            film_scroll: None,
            widgets: vec![],
            gesture: None,
            space_hand: None,
            loupe_shown: None,
            merge: merge::MergeState::default(),
            import: None,
            import_preview_queue: Default::default(),
            scan: None,
            export: None,
            kept_awake: false,
            smart_sort: None,
            people_task: None,
            people_images: Default::default(),
            tasks: Default::default(),
            last_export_result: None,
            hover_preview: None,
            ai_status: Default::default(),
            window_is_fullscreen: false,
            gpu_applied: None,
            memory_applied: None,
            library_problem: None,
            host_fonts: false,
            host_session: None,
            host_composites: Default::default(),
            host_composite_open: None,
            file_dialog: None,
            chosen: None,
            _gpu_exit: GpuExit,
            #[cfg(test)]
            _gpu_test: gpu_test,
        }
    }

    /// local-image: work that must go on while the host shows another mode: renders, merges,
    /// imports, exports and other background tasks, library saves, and the quit check.
    pub fn background_tick(&mut self, ctx: &egui::Context) {
        self.save_edits_left_behind(ctx);
        if !self.styled {
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) && !panels::notices::may_close(self) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.renderer.poll(ctx, &mut self.session);
        merge::poll(self, ctx);
        import::poll_scan(self, ctx);
        import::tick(self, ctx);
        tasks::poll(self, ctx);
        panels::enhance::poll(self, ctx);
        export_task::poll(self, ctx);
        smart_sort_task::poll(self, ctx);
        people_task::poll(self, ctx);
        keep_awake::sync(self, ctx);
        self.session.persist_if_dirty();
    }

    /// Supply runtime colours before first initialization or the next restyle.
    pub fn set_host_theme(&mut self, tokens: theme::Tokens) {
        self.host_theme = Some(tokens);
    }

    /// Re-apply the host palette, or the standalone Library default.
    pub fn restyle(&self, ctx: &egui::Context) {
        theme::apply_tokens(ctx, self.host_theme.unwrap_or_default());
    }

    /// local-image: whether quitting would lose library changes (asks nothing).
    pub fn has_unsaved(&self) -> bool {
        self.session.unsaved().is_some()
    }

    pub fn with_control(mut self, rx: Receiver<ControlRequest>) -> Self {
        self.control_rx = Some(rx);
        // keep CPU copies of photo textures so `ui.screenshot {"headless": true}` can draw them
        self.renderer.keep_pixels = true;
        self
    }

    /// Run a UI or engine command by id. The single entry point for every frontend path.
    pub fn run(&mut self, id: &str, params: Value) -> Result<Value, String> {
        if let Some(r) = menus::run_ui_command(self, id, &params) {
            return r;
        }
        let r = self.session.execute(id, &params).map_err(|e| e.to_string());
        if r.is_ok() && id == "library.toggleFilters" {
            self.ui.search = self.session.filter.text.clone();
        }
        // These answer Ok even when no sidecar could be written or read; `failed` lists the photos.
        if let Ok(v) = &r
            && matches!(id, "photo.saveMetadataToFile" | "photo.readMetadataFromFile")
            && let Some(failed) = v["failed"].as_array()
            && let Some(first) = failed.first()
        {
            let mut text = li_i18n::library::t(lightcraft_engine::find_command(id).map_or(id, |c| c.label)).to_string();
            text += &li_i18n::tr_format!(" · {} failed: {}", failed.len(), first["error"].as_str().unwrap_or("error"));
            let ctx = self.tasks.repaint.clone().unwrap_or_default();
            self.toast_error(&ctx, text);
        }
        if let Err(e) = &r {
            log::warn!("{id}: {e}");
            self.ui.status = e.clone();
        }
        r
    }

    /// Show a transient toast at the bottom of the canvas (like the reference app's HUD).
    /// Advance a running slideshow (wrapping around at the end).
    fn slideshow_tick(&mut self, ctx: &egui::Context) {
        let Some((interval, due, paused)) = self.ui.slideshow else { return };
        if !self.ui.fullscreen {
            self.ui.slideshow = None;
            return;
        }
        if paused {
            return;
        }
        let now = ctx.input(|i| i.time);
        if now >= due {
            let vis = self.session.visible_cloned();
            if let Some(cur) = self.session.active()
                && !vis.is_empty()
            {
                let i = vis.iter().position(|x| *x == cur).map_or(0, |i| (i + 1) % vis.len());
                let _ = self.run("library.select", serde_json::json!({"ids": [vis[i].0]}));
            }
            self.ui.slideshow = Some((interval, now + interval, false));
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((due - now).clamp(0.05, interval)));
    }

    /// Announce the start and end of a Build Previews run.
    fn preview_build_status(&mut self, ctx: &egui::Context) {
        use std::sync::atomic::Ordering;
        let Some(b) = self.session.preview_build.clone() else { return };
        // Import/restore feedback must remain readable when the queued preview
        // builder starts in the same frame. Announce its current state afterward.
        let now = ctx.input(|i| i.time);
        if let Some((_, until)) = &self.ui.toast
            && *until > now
        {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(*until - now));
            return;
        }
        let key = std::sync::Arc::as_ptr(&b) as usize;
        if b.finished.load(Ordering::Relaxed) {
            if self.ui.preview_build_seen != Some((key, true)) {
                self.ui.preview_build_seen = Some((key, true));
                let (done, failed) = (b.done.load(Ordering::Relaxed), b.failed.load(Ordering::Relaxed));
                let plural = if done == 1 { "" } else { "s" };
                let mut msg = match (b.error(), b.what) {
                    (Some(e), what) => format!("{}: {e}", if what.is_empty() { "previews" } else { what }),
                    (None, "") => format!("Previews ready for {done} photo{plural}"),
                    (None, what) => format!("Done ({what}): {done} photo{plural}"),
                };
                if failed > 0 {
                    msg.push_str(&format!(" · {failed} couldn't be rendered"));
                }
                self.toast(ctx, msg);
            }
        } else {
            if self.ui.preview_build_seen != Some((key, false)) {
                self.ui.preview_build_seen = Some((key, false));
                let msg = match b.what {
                    "" => format!("Building previews for {} photos…", b.total),
                    what => format!("Working on {what} for {} photos…", b.total),
                };
                self.toast(ctx, msg);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    /// Announce when saving the library starts failing (changes then live only in memory and are
    /// retried) and when it works again; the top bar's cloud icon shows the state meanwhile.
    fn save_status(&mut self, ctx: &egui::Context) {
        let unsaved = self.session.unsaved().map(|(n, e)| (n, e.to_string()));
        match (unsaved, self.ui.unsaved_seen) {
            (Some((n, e)), false) => {
                self.ui.unsaved_seen = true;
                let what = if n == 1 { "1 change".to_string() } else { format!("{n} changes") };
                self.toast_error(ctx, format!("{what} saved in memory but not written to disk: {e} — Local Image will retry"));
            }
            (None, true) => {
                self.ui.unsaved_seen = false;
                self.toast(ctx, "Library saved");
            }
            (Some(_), true) => ctx.request_repaint_after(std::time::Duration::from_secs(2)), // retry
            (None, false) => {}
        }
    }

    pub fn toast(&mut self, ctx: &egui::Context, text: impl Into<String>) {
        self.toast_for(ctx, text, 1.4);
    }

    /// A toast that stays `secs` seconds (messages that say where to look or what to do next).
    pub fn toast_for(&mut self, ctx: &egui::Context, text: impl Into<String>, secs: f64) {
        let t = ctx.input(|i| i.time);
        let text = text.into();
        self.ui.toast_history.observe(self.ui.toast.as_ref());
        self.ui.toast_history.post(text.clone(), t + secs, false);
        self.ui.toast = Some((text, t + secs));
    }

    /// AI masks: apply finished Object requests and show their errors; retry the shapes whose
    /// model run failed once the photo's settings change; say once how a model download the app
    /// started ended, when its dialog is closed. Never waits for the model.
    fn ai_mask_poll(&mut self, ctx: &egui::Context) {
        let polled = self.session.segment_poll();
        if polled.changed {
            ctx.request_repaint();
        }
        if let Some(e) = polled.messages.into_iter().last() {
            self.ai_error(ctx, e, None);
        }
        let seg = &self.session.segmenter;
        if seg.busy() || seg.pending_clicks().is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        self.retry_failed_masks(ctx);
        let Some(model) = self.ui.model_downloading else { return };
        let status = self.model_status(model);
        let download = &status["download"];
        if download["running"] == true {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        self.ui.model_downloading = None;
        if matches!(self.ui.dialog, Some(state::Dialog::ModelDownload { .. })) {
            return;
        }
        let label = status["label"].as_str().unwrap_or(model);
        let say = |text: &str| li_i18n::library::t(text).replace("{label}", label);
        match download["error"].as_str() {
            Some("Cancelled") => self.toast(ctx, say("The {label} download stopped.")),
            Some(e) => self.toast_error(ctx, say("The {label} download failed: {error}").replace("{error}", e)),
            None if status["installed"] == true => {
                self.toast(ctx, say("{label} is ready"));
                self.make_declined_masks(ctx);
            }
            None => {}
        }
    }

    /// An AI mask error: when the Object model isn't installed, the dialog that offers to download
    /// it (`then`: the AI mask to start afterwards); otherwise a toast.
    pub fn ai_error(&mut self, ctx: &egui::Context, e: impl Into<String>, then: Option<(&str, &str)>) {
        let e = e.into();
        if e.starts_with(lightcraft_engine::segment::NOT_INSTALLED) {
            self.offer_model_download(li_seg::Group::Objects.official().id, then);
        } else {
            self.toast_error(ctx, e);
        }
    }

    /// Open the dialog offering on-device model `model`'s download (never downloads by itself).
    pub fn offer_model_download(&mut self, model: &str, then: Option<(&str, &str)>) {
        if self.ui.dialog.is_none() || matches!(self.ui.dialog, Some(state::Dialog::ModelDownload { .. })) {
            self.ui.dialog = Some(state::Dialog::ModelDownload {
                model: model.into(),
                then: then.map(|(k, o)| (k.to_string(), o.to_string())),
                part: None,
                error: None,
            });
        }
    }

    /// A toast for an error the user has to read and act on (stays 6 s).
    pub fn toast_error(&mut self, ctx: &egui::Context, text: impl Into<String>) {
        let t = ctx.input(|i| i.time);
        let text = text.into();
        self.ui.toast_history.observe(self.ui.toast.as_ref());
        self.ui.toast_history.post(text.clone(), t + 6.0, true);
        self.ui.toast = Some((text, t + 6.0));
    }

    fn drain_control(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.control_rx.take() else { return };
        while let Ok(req) = rx.try_recv() {
            let reply = req.reply.clone();
            match control::handle(self, ctx, &req) {
                control::Outcome::Done(v) => {
                    let _ = reply.send(v);
                }
                control::Outcome::Screenshot { path, headless } => {
                    self.screenshot_token += 1;
                    let now = now_ms();
                    self.pending_screenshots.push(PendingShot {
                        token: self.screenshot_token,
                        path,
                        reply,
                        headless: headless && !self.headless_host,
                        not_before: now + 120.0,
                        deadline: now + SCREENSHOT_SETTLE_MS,
                        frames: 0,
                        sent_at: None,
                    });
                }
            }
        }
        self.control_rx = Some(rx);
    }

    /// Advance pending screenshots: wait (≥ 3 frames, ≥ 120 ms) until no renders are in flight
    /// (or a timeout), then capture — via the host's compositor, or headlessly
    /// ([`Self::headless_screenshot`]) when asked or when the compositor delivers nothing.
    fn issue_screenshots(&mut self, ctx: &egui::Context) {
        if self.pending_screenshots.is_empty() {
            return;
        }
        let now = now_ms();
        let busy = self.renderer.in_flight() > 0 || self.merge.busy();
        let mut shots = std::mem::take(&mut self.pending_screenshots);
        let mut shadow_ticked = false;
        shots.retain_mut(|s| {
            if let Some(sent) = s.sent_at {
                if now - sent < SCREENSHOT_FALLBACK_MS || self.headless_host {
                    return true;
                }
                // The compositor delivered nothing (display asleep, window occluded): go headless.
                log::warn!("ui.screenshot: no frame from the compositor after {SCREENSHOT_FALLBACK_MS} ms; rendering headlessly");
                s.sent_at = None;
                s.headless = true;
                s.deadline = now + SCREENSHOT_SETTLE_MS;
            }
            s.frames += 1;
            let ready = now >= s.not_before && s.frames >= 3 && (!busy || now > s.deadline);
            if s.headless {
                // The shadow frame requests the renders the UI needs, even while the window shows nothing.
                let img = if ready || !shadow_ticked { self.headless_screenshot(ctx, ready) } else { None };
                shadow_ticked = true;
                if let Some(img) = img {
                    let _ = s.reply.send(control::save_screenshot(self, &img, s.path.as_deref()));
                    return false;
                }
                true
            } else {
                if ready {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(s.token)));
                    s.sent_at = Some(now);
                }
                true
            }
        });
        shots.append(&mut self.pending_screenshots);
        self.pending_screenshots = shots;
        if !self.pending_screenshots.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    /// Draw the UI into an offscreen context at the window's size; with `capture`, rasterize it
    /// on the CPU (photo textures come from the renderer's CPU copies).
    pub fn headless_screenshot(&mut self, main: &egui::Context, capture: bool) -> Option<egui::ColorImage> {
        let mut view = self.shadow.take().unwrap_or_default();
        let size = main.input(|i| i.content_rect()).size();
        let size = if size.x >= 1.0 && size.y >= 1.0 { size } else { egui::vec2(1600.0, 1000.0) };
        let ppp = main.pixels_per_point();
        let time = main.input(|i| i.time);
        if view.frames() == 0 {
            // warm-up pass: activates our fonts (pending font definitions live in `Memory`, which
            // is replaced below)
            view.run(headless::HeadlessView::raw_input(size, ppp, time, vec![]), |_| {});
        }
        // same scroll offsets, open sections, style… as the window
        let memory = main.memory(|m| m.clone());
        view.ctx.memory_mut(|m| *m = memory);
        self.restyle(&view.ctx);
        // the window's own keys are read after this frame
        let text_focus = self.text_focus;
        view.run(headless::HeadlessView::raw_input(size, ppp, time, vec![]), |ui| self.ui(ui));
        self.text_focus = text_focus;
        let img = capture.then(|| {
            let mut tex = self.renderer.cpu_textures();
            if let (Some((t, ..)), Some(px)) = (&self.merge.preview, &self.merge.preview_pixels) {
                tex.insert(t.id(), li_testkit::softpaint::CpuTexture::linear(px.clone()));
            }
            view.paint(&tex)
        });
        self.shadow = Some(view);
        img
    }

    fn collect_screenshots(&mut self, ctx: &egui::Context) {
        if self.pending_screenshots.is_empty() {
            return;
        }
        let events: Vec<_> = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Screenshot { user_data, image, .. } => {
                        let token = user_data.data.as_ref().and_then(|d| d.downcast_ref::<u64>()).copied()?;
                        Some((token, image.clone()))
                    }
                    _ => None,
                })
                .collect()
        });
        for (token, image) in events {
            if let Some(i) = self.pending_screenshots.iter().position(|s| s.token == token) {
                let s = self.pending_screenshots.remove(i);
                let _ = s.reply.send(control::save_screenshot(self, &image, s.path.as_deref()));
            }
        }
    }

    /// Per-frame logic before layout (control channel, renders, shortcuts, drops).
    pub fn logic(&mut self, ctx: &egui::Context) {
        self.session.resolve_active_mask();
        let photo = self.session.active();
        if self.ui.layer_ui_photo != photo {
            self.ui.layer_ui_photo = photo;
            self.ui.layer_bar_focus = false;
            self.ui.renaming_mask = None;
            self.ui.renaming_component = None;
            self.ui.deleting_layer = None;
            self.ui.pending_mask_shape = None;
            self.ui.pending_mask_origin = None;
            self.ui.dragging_layer = None;
        }
        self.poll_file_dialog(ctx);
        if self.host_modal {
            self.background_tick(ctx);
            return;
        }
        if self.ui.view != crate::state::ViewMode::Detail && self.ui.before_after == crate::state::BeforeAfter::Original {
            self.ui.before_after = crate::state::BeforeAfter::Off;
        }
        li_i18n::set_current(self.ui.language);
        shortcuts::publish_labels(self, ctx);
        let t0 = now_ms();
        panels::library_problem::logic(self);
        self.logic_inner(ctx);
        self.perf.logic_ms = now_ms() - t0;
    }

    fn logic_inner(&mut self, ctx: &egui::Context) {
        if !self.styled {
            if self.host_session.is_none() {
                self.ui.empty_library_startup(self.session.catalog.is_empty());
            }
            if !self.host_fonts {
                theme::install_fonts(ctx);
            }
            self.restyle(ctx);
            // File → Add from Device lists cards scanned in the background: show hot-plugs
            let repaint = ctx.clone();
            lightcraft_engine::devices::on_change(move || repaint.request_repaint());
            // "is the original there?" (grid, Info panel, Missing Photos) answers from a cache a
            // worker fills: a sleeping NAS or a dropped share never stalls a frame
            let repaint = ctx.clone();
            self.session.media.availability.run_in_background(std::sync::Arc::new(move || repaint.request_repaint()));
            self.styled = true;
            self.font_language = self.ui.language;
        } else if self.font_language != self.ui.language {
            // Shared Han characters take the active language's forms (Japanese faces for 日本語,
            // the Simplified Chinese face for 简体中文): rebuild the fallback order.
            if !self.host_fonts {
                theme::install_fonts(ctx);
            }
            self.font_language = self.ui.language;
        } else {
            self.fonts_ready = true;
        }
        panels::notices::logic(self);
        self.save_edits_left_behind(ctx);
        // closing the window (or Quit) with changes only in memory: retry, else ask first
        if ctx.input(|i| i.viewport().close_requested()) && !panels::notices::may_close(self) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let now = ctx.input(|i| i.time);
        let dt = now - self.last_time;
        if dt > 0.0 {
            self.perf.fps = self.perf.fps * 0.9 + (1.0 / dt).min(240.0) * 0.1;
        }
        self.last_time = now;
        self.drain_control(ctx);
        if self.ui.dragging_control.is_some() && self.session.interaction.is_none() {
            // Selection, Undo or Cancel may finish the interaction through a command while
            // the pointer is still held. Do not carry that gesture into another photo.
            self.ui.dragging_control = None;
            self.ui.alt_preview = false;
            ctx.stop_dragging();
        }
        self.apply_settings(ctx);
        if !self.synthetic.is_empty() {
            ctx.request_repaint();
        }
        self.renderer.poll(ctx, &mut self.session);
        merge::poll(self, ctx);
        import::poll_scan(self, ctx);
        import::tick(self, ctx);
        tasks::poll(self, ctx);
        panels::enhance::poll(self, ctx);
        export_task::poll(self, ctx);
        people_task::poll(self, ctx);
        keep_awake::sync(self, ctx);
        self.preview_build_status(ctx);
        self.save_status(ctx);
        self.slideshow_tick(ctx);
        // back from an external editor: pick up the files it saved
        let focused = ctx.input(|i| i.focused);
        if focused && !self.ui.was_focused && !self.ui.external_edits.is_empty() {
            let ids = self.ui.external_edits.clone();
            if let Ok(r) = self.session.execute("photo.reload", &serde_json::json!({"ids": ids}))
                && r["reloaded"].as_array().is_some_and(|a| !a.is_empty())
            {
                self.toast(ctx, "Updated the edits saved in the external editor");
            }
        }
        self.ui.was_focused = focused;
        // auto import: list the watched folder every few seconds (on a worker thread: it may be on
        // a network share), then import what's new like any import (also on a worker thread)
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(folder) = self.session.import_defaults.auto_folder.clone() {
            const LABEL: &str = "Auto Import";
            let now = ctx.input(|i| i.time);
            if now - self.ui.auto_import_at >= 3.0 && self.import.is_none() && self.scan.is_none() && !self.tasks.is_running(LABEL) {
                self.ui.auto_import_at = now;
                let work = move || lightcraft_engine::cmd::library::list_auto_import_folder(&folder);
                let done = |app: &mut LightcraftApp, _ctx: &egui::Context, listing| import::auto_listed(app, listing);
                if let Err(e) = tasks::spawn(self, LABEL, work, done) {
                    log::warn!("{e}");
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(3));
        }
        self.session.persist_if_dirty();
        self.collect_screenshots(ctx);
        self.issue_screenshots(ctx);
        if self.fonts_ready {
            panels::host_session::keys(self, ctx);
            // (Enter / Esc apply or drop the Remove tool's AI draft before they mean Done / Back)
            panels::detail::remove_draft_keys(self, ctx);
            shortcuts::handle(self, ctx);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dropped: Vec<String> =
                ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_string_lossy().to_string()).filter(|p| !p.is_empty()).collect());
            // preset files import as presets, everything else as photos (a photo's own XMP sidecar
            // dropped with it is read by the import, not added as a preset)
            let (presets, photos) = split_presets(dropped);
            if !presets.is_empty() {
                let _ = self.run("file.importPresets", serde_json::json!({"paths": presets}));
            }
            // read and added on a worker thread (dropped folders can be large, or on a slow drive)
            if !photos.is_empty()
                && let Err(e) = import::open(self, photos)
            {
                self.toast(ctx, e);
            }
        }
    }

    /// Apply settings that act outside the UI state: GPU rendering and window full screen.
    fn apply_settings(&mut self, ctx: &egui::Context) {
        if self.gpu_applied != Some(self.ui.settings.gpu) {
            self.gpu_applied = Some(self.ui.settings.gpu);
            // `app.gpu` is a synchronous diagnostic query: it creates the device. Applying a
            // preference must only flip the flag here, leaving initialization to the worker.
            lightcraft_engine::gpu::set_enabled(self.ui.settings.gpu);
            // GPU device + kernels off the UI thread, once the window is up and only when GPU
            // rendering is on: a broken driver must not keep the window from appearing (issue #136)
            if self.ui.settings.gpu {
                lightcraft_engine::gpu::warm_up();
            }
        }
        let mb = self.ui.settings.memory_mb;
        // automatic at startup: leave the engine's default alone
        if self.memory_applied != Some(mb) && (mb > 0 || self.memory_applied.is_some()) {
            let mb = if mb == 0 { (lightcraft_engine::memory::default_budget() >> 20) as u32 } else { mb };
            let _ = self.session.execute("app.memoryBudget", &serde_json::json!({"mb": mb}));
        }
        self.memory_applied = Some(mb);
        if let Some(fs) = ctx.input(|i| i.viewport().fullscreen) {
            self.window_is_fullscreen = fs;
        }
        if let Some(on) = self.ui.window_fullscreen.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
            self.window_is_fullscreen = on;
        }
    }

    /// Inject synthetic events (pointer events one per frame; key sequences up to the release).
    pub fn raw_input_hook(&mut self, raw: &mut egui::RawInput) {
        // the frame after a synthetic release / key: modifiers back up
        if std::mem::take(&mut self.synthetic_mods_release) && self.synthetic_mods != egui::Modifiers::NONE {
            self.synthetic_mods = egui::Modifiers::NONE;
            raw.events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
        }
        if self.synthetic.is_empty() {
            return;
        }
        let pointer =
            |e: &egui::Event| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::MouseWheel { .. });
        let n = if pointer(&self.synthetic[0]) {
            1
        } else {
            // a key sequence up to its release; a key held down (no release yet) stops before the
            // pointer events that follow, which then still come one per frame
            let release = self.synthetic.iter().position(|e| matches!(e, egui::Event::Key { pressed: false, .. })).map(|i| i + 1);
            let next_pointer = self.synthetic.iter().position(pointer);
            match (release, next_pointer) {
                (Some(r), Some(q)) => r.min(q),
                (r, q) => r.or(q).unwrap_or(self.synthetic.len()),
            }
        };
        if let Some(egui::Event::PointerMoved(p) | egui::Event::PointerButton { pos: p, .. }) = self.synthetic.first() {
            raw.events.push(egui::Event::PointerMoved(*p));
        }
        // egui's `input.modifiers` follow `ModifiersChanged` events, not the modifiers carried by
        // pointer/key events: announce the injected events' modifiers (held from button down to
        // the frame after up), so ⌥-drag, ⇧-click … work through the control channel
        let carried = self.synthetic[..n].iter().find_map(|e| match e {
            egui::Event::PointerButton { pressed, modifiers, .. } => Some((*modifiers, !pressed)),
            egui::Event::Key { modifiers, .. } => Some((*modifiers, true)),
            _ => None,
        });
        if let Some((m, ends)) = carried {
            if m != self.synthetic_mods {
                self.synthetic_mods = m;
                raw.events.push(egui::Event::ModifiersChanged(m));
            }
            self.synthetic_mods_release = ends;
        }
        raw.events.extend(self.synthetic.drain(..n));
    }

    /// Frame timings once layout is done (`t0`: when layout started).
    fn end_frame(&mut self, t0: f64) {
        self.perf.frame_ms = now_ms() - t0;
        self.perf.update_ms = self.perf.logic_ms + self.perf.frame_ms;
        self.perf.max_update_ms = self.perf.max_update_ms.max(self.perf.update_ms);
    }

    fn finish_slider_if_released(&mut self, ctx: &egui::Context) {
        // The dragged widget may disappear (panel closed, photo switched, focus lost). It then
        // cannot report drag_stopped, but the session must still leave draft mode and commit.
        if self.ui.dragging_control.is_some() && ctx.input(|i| !i.pointer.primary_down() || !i.focused) {
            let _ = self.run("develop.endInteraction", serde_json::json!({}));
            self.ui.dragging_control = None;
            self.ui.alt_preview = false;
            ctx.request_repaint();
        }
    }

    /// Lay out the whole window.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        // The host reconciles the application's shared Interface preference before painting.
        // Standalone Library retains its own setting; an embedded view must not overwrite it.
        if !self.hosted_menus {
            li_ui_kit::color_icons::set_enabled(ui.ctx(), self.ui.settings.color_tool_icons);
        }
        li_i18n::set_current(self.ui.language);
        let ctx = ui.ctx().clone();
        if !self.fonts_ready {
            ctx.request_repaint();
            return;
        }
        let t0 = now_ms();
        if self.host_modal {
            ui.disable();
        }
        if !self.host_modal && std::mem::take(&mut self.ui.quit) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // panels set it again this frame while the pointer rests on a preset or profile
        self.hover_preview = None;
        mask_ui::follow_chosen_mask(self);
        if !self.host_modal {
            self.ai_mask_poll(&ctx);
        }
        panels::develop_tools::upright_poll(self, &ctx);
        if self.ui.fullscreen {
            // full-screen preview: the photo alone on black
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(egui::Color32::BLACK)).show(ui, |ui| panels::detail::show(self, ui));
            panels::second::show(self, &ctx);
            if !self.host_modal {
                panels::notices::show(self, &ctx);
                panels::dialogs::show(self, &ctx);
                panels::people_workspace::overlay(self, &ctx);
                panels::library_problem::show(self, &ctx);
            }
            panels::toast(self, &ctx);
            self.widgets = widgets::take_registry(&ctx);
            self.text_focus = ctx.text_edit_focused();
            self.finish_slider_if_released(&ctx);
            self.end_frame(t0);
            return;
        }
        // Order matters: earlier panels take the full edge (top bar spans the window; the tool strip,
        // right panels and left panel run to the bottom; the bottom bar sits between them).
        // a host session (Camera Raw Filter) replaces the Library's chrome with its banner
        let session = self.host_session.is_some();
        if session {
            panels::host_session::banner(self, ui);
        } else {
            panels::topbar::show(self, ui);
        }
        panels::library_problem::banner(self, ui);
        panels::strip::show(self, ui);
        if self.host_modal {
            ui.disable();
        }
        if self.ui.right != state::RightPanel::None {
            panels::right::show(self, ui);
        }
        if self.ui.presets {
            panels::presets::show(self, ui);
        }
        if self.ui.left_panel && !session {
            panels::left::show(self, ui);
        }
        if !session {
            panels::bottombar::show(self, ui);
        }
        let t = theme::Tokens::get(&ctx);
        let bg = if matches!(self.ui.view, state::ViewMode::Detail | state::ViewMode::Compare | state::ViewMode::Survey | state::ViewMode::Reference)
        {
            t.canvas
        } else {
            t.grid_bg
        };
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| match self.ui.view {
            state::ViewMode::PhotoGrid | state::ViewMode::SquareGrid => panels::grid::show(self, ui),
            state::ViewMode::Detail => panels::detail::show(self, ui),
            state::ViewMode::Compare => panels::compare::show_compare(self, ui),
            state::ViewMode::Survey => panels::compare::show_survey(self, ui),
            state::ViewMode::Reference => panels::compare::show_reference(self, ui),
            state::ViewMode::People => panels::people::show(self, ui),
        });
        self.paint_lights_out(&ctx);
        panels::second::show(self, &ctx);
        if !self.host_modal {
            panels::notices::show(self, &ctx);
            panels::dialogs::show(self, &ctx);
            panels::people_workspace::overlay(self, &ctx);
            panels::library_problem::show(self, &ctx);
            import::progress(self, &ctx);
            import::scan_progress(self, &ctx);
            tasks::progress(self, &ctx);
        }
        smart_sort_task::poll(self, &ctx);
        if !self.host_modal {
            panels::grid::drag_feedback(self, &ctx);
        }
        panels::toast(self, &ctx);
        self.widgets = widgets::take_registry(&ctx);
        self.text_focus = ctx.text_edit_focused();
        self.finish_slider_if_released(&ctx);
        self.end_frame(t0);
    }
}

/// How long a screenshot waits for in-flight renders.
const SCREENSHOT_SETTLE_MS: f64 = 3000.0;
/// How long a windowed screenshot waits for the compositor before falling back to headless.
const SCREENSHOT_FALLBACK_MS: f64 = 2000.0;

/// A `ui.screenshot` request in progress.
struct PendingShot {
    token: u64,
    path: Option<String>,
    reply: Sender<ControlResponse>,
    headless: bool,
    not_before: f64,
    deadline: f64,
    frames: u32,
    /// When the viewport screenshot command went out.
    sent_at: Option<f64>,
}

/// Wall-clock milliseconds since the Unix epoch (`web-time` maps to `Date.now()` on the web).
pub fn now_ms() -> f64 {
    use web_time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// A temporary look for the loupe (hovering a preset or profile).
#[derive(Clone, Debug, PartialEq)]
pub struct HoverPreview {
    /// What is previewed (e.g. "Preset: Warm Glow").
    pub label: String,
    /// The photo's settings with the look applied.
    pub settings: lightcraft_develop::DevelopSettings,
}

pub use lightcraft_pipeline::is_bw;

/// Files dropped on the window that are presets rather than photos.
pub fn is_preset_file(path: &str) -> bool {
    let ext = std::path::Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    ["lcpreset", "lrtemplate", "xmp", "zip", "cube", "3dl", "look", "lmp", "mplumpack"].contains(&ext.as_str())
}

/// Formats routed through the shared LUT profile importer rather than the preset parser.
pub(crate) fn is_lut_file(path: &str) -> bool {
    std::path::Path::new(path).extension().is_some_and(|extension| ["cube", "3dl", "look"].iter().any(|kind| extension.eq_ignore_ascii_case(kind)))
}

/// Splits dropped files into presets and everything else. An `.xmp` dropped next to a photo with the
/// same name (`IMG_1.xmp` or `IMG_1.CR2.xmp` beside `IMG_1.CR2`) is that photo's sidecar, not a preset,
/// and is left out (the import reads it beside the photo). Ported from upstream LightCraft 2c85203.
pub fn split_presets(dropped: Vec<String>) -> (Vec<String>, Vec<String>) {
    let path = |p: &str| std::path::Path::new(p).to_path_buf();
    let lower = |s: Option<&std::ffi::OsStr>| s.map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let dir_of = |p: &str| path(p).parent().map(|d| d.to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem_of = |p: &str| lower(path(p).file_stem());
    let name_of = |p: &str| lower(path(p).file_name());
    let is_xmp = |p: &str| path(p).extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
    let photo_names: std::collections::HashSet<(String, String)> =
        dropped.iter().filter(|p| !is_preset_file(p)).flat_map(|p| [(dir_of(p), stem_of(p)), (dir_of(p), name_of(p))]).collect();
    let (mut presets, mut photos) = (Vec::new(), Vec::new());
    for p in dropped {
        if !is_preset_file(&p) {
            photos.push(p);
        } else if is_xmp(&p) && photo_names.contains(&(dir_of(&p), stem_of(&p))) {
            // a photo's sidecar travels with the photo
        } else {
            presets.push(p);
        }
    }
    (presets, photos)
}

#[cfg(test)]
mod drop_tests {
    #[test]
    fn photo_sidecars_are_not_presets() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let dropped = v(&["/a/IMG_1.CR2", "/a/IMG_1.xmp", "/a/IMG_2.jpg", "/a/IMG_2.jpg.XMP", "/a/Look.xmp", "/b/IMG_1.xmp"]);
        let (presets, photos) = super::split_presets(dropped);
        assert_eq!(photos, v(&["/a/IMG_1.CR2", "/a/IMG_2.jpg"]));
        assert_eq!(presets, v(&["/a/Look.xmp", "/b/IMG_1.xmp"]));
    }

    #[test]
    fn dropped_presets_are_told_apart_from_photos() {
        for p in [
            "/a/Look.lrtemplate",
            "/a/b.XMP",
            "/a/pack.zip",
            "/a/x.lcpreset",
            "/a/Magic Hour.mplumpack",
            "/a/Pop.lmp",
            "/a/Bundle.LMP",
            "/a/Warm.cube",
            "/a/Drone.3DL",
            "/a/Final.LOOK",
        ] {
            assert!(super::is_preset_file(p), "{p}");
        }
        for p in ["/a/IMG_1.CR2", "/a/b.dng", "/a/c.jpg", "/a/folder"] {
            assert!(!super::is_preset_file(p), "{p}");
        }
    }
}

/// Results recomputed only when the catalog (or their inputs) change; a live edit counts once it ends.
#[derive(Default)]
pub struct Caches {
    keyword_tree: Option<(u64, std::sync::Arc<Vec<lightcraft_catalog::KeywordNode>>)>,
    people: Option<(u64, lightcraft_catalog::Filter, std::sync::Arc<Vec<lightcraft_catalog::Person>>)>,
    imported_people: Option<(u64, std::sync::Arc<Vec<lightcraft_catalog::Person>>, std::sync::Arc<Vec<lightcraft_catalog::Person>>)>,
    suggestions: Option<(u64, std::sync::Arc<Vec<String>>)>,
    /// The Merge Keywords dialog's own [`Caches::suggestions`]: the Keywords panel behind it asks on
    /// the same frames for other keywords, and in one entry each would throw out the other's.
    merge_suggestions: Option<(u64, std::sync::Arc<Vec<String>>)>,
    /// The count an open dialog shows ([`Caches::dialog_count`]).
    dialog_count: Option<(u64, usize)>,
    /// How often a dialog's count was recomputed (tests check that unchanged frames don't).
    pub dialog_count_scans: usize,
    counts: Option<(u64, LibraryCounts)>,
    date_groups: Option<(u64, std::sync::Arc<Vec<lightcraft_catalog::DateGroup>>)>,
    filter_values: Option<(u64, std::sync::Arc<FilterValues>)>,
    album_counts: Option<AlbumCounts>,
    /// A count running off the UI thread; the counts above are shown until it is done.
    album_recount: Option<AlbumRecount>,
    /// How often the album counts were recomputed (tests check that unchanged frames don't).
    pub album_count_scans: usize,
    /// The grid's date runs, layout and indexes (by the visible list's generation).
    pub grid: panels::grid::GridCache,
    /// What the grid did on its frames (benchmarks and tests check unchanged frames stay cheap).
    pub grid_stats: panels::grid::GridStats,
}

type AlbumCountMap = std::sync::Arc<std::collections::HashMap<lightcraft_catalog::AlbumId, usize>>;

/// The albums' counts as the sidebar shows them ([`Caches::album_counts`]).
struct AlbumCounts {
    /// The library they are of ([`lightcraft_engine::Session::library_generation`]).
    library: u64,
    /// [`key_of`] what they were counted from.
    key: u64,
    counts: AlbumCountMap,
}

/// A count on a worker thread ([`Caches::album_counts`]).
struct AlbumRecount {
    library: u64,
    key: u64,
    /// Set once the count ends: `None` when it failed.
    counted: std::sync::Arc<std::sync::OnceLock<Option<AlbumCountMap>>>,
}

/// The left panel's counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct LibraryCounts {
    pub total: usize,
    pub picks: usize,
    pub deleted: usize,
}

/// The values the filter bar's pickers offer.
#[derive(Clone, Debug, Default)]
pub struct FilterValues {
    pub cameras: Vec<String>,
    pub lenses: Vec<String>,
    pub keywords: Vec<String>,
}

pub(crate) fn key_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(parts)
}

/// The keyword suggestions kept in `slot`, looked up again when the catalog or the question changes.
fn suggestions_in(
    slot: &mut Option<(u64, std::sync::Arc<Vec<String>>)>,
    cat: &lightcraft_catalog::Catalog,
    current: &[String],
    prefix: &str,
    n: usize,
) -> std::sync::Arc<Vec<String>> {
    let k = key_of((cat.settled_revision(), current, prefix, n));
    match slot {
        Some((h, v)) if *h == k => v.clone(),
        _ => {
            let v = std::sync::Arc::new(cat.keyword_suggestions(current, prefix, n));
            *slot = Some((k, v.clone()));
            v
        }
    }
}

impl Caches {
    /// The library's keyword tree.
    pub fn keyword_tree(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<Vec<lightcraft_catalog::KeywordNode>> {
        match &self.keyword_tree {
            Some((r, t)) if *r == cat.settled_revision() => t.clone(),
            _ => {
                let t = std::sync::Arc::new(cat.keyword_tree());
                self.keyword_tree = Some((cat.settled_revision(), t.clone()));
                t
            }
        }
    }
    /// The people named on faces among the photos the filter lets through (its own `person` aside),
    /// with photo counts.
    pub fn people(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        filter: &lightcraft_catalog::Filter,
    ) -> std::sync::Arc<Vec<lightcraft_catalog::Person>> {
        let key = lightcraft_catalog::Filter { person: None, ..filter.clone() };
        match &self.people {
            Some((r, f, t)) if *r == cat.settled_revision() && *f == key => t.clone(),
            _ => {
                let t = std::sync::Arc::new(cat.people_in(&key));
                self.people = Some((cat.settled_revision(), key, t.clone()));
                t
            }
        }
    }
    /// Imported names that have no recognized identity. Identity commits advance catalog revision.
    pub fn imported_people(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        filter: &lightcraft_catalog::Filter,
        data: &lightcraft_engine::smart_sort::people::PeopleData,
    ) -> std::sync::Arc<Vec<lightcraft_catalog::Person>> {
        let source = self.people(cat, filter);
        if let Some((revision, cached_source, imported)) = &self.imported_people
            && *revision == cat.settled_revision()
            && std::sync::Arc::ptr_eq(cached_source, &source)
        {
            return imported.clone();
        }
        let known: std::collections::HashSet<_> = data.people.iter().map(|p| p.name.to_ascii_lowercase()).collect();
        let imported: std::sync::Arc<Vec<lightcraft_catalog::Person>> =
            std::sync::Arc::new(source.iter().filter(|p| !known.contains(&p.name.to_ascii_lowercase())).cloned().collect());
        self.imported_people = Some((cat.settled_revision(), source, imported.clone()));
        imported
    }
    /// All Photos / Picks / Recently Deleted counts.
    pub fn counts(&mut self, cat: &lightcraft_catalog::Catalog) -> LibraryCounts {
        if let Some((r, c)) = self.counts
            && r == cat.settled_revision()
        {
            return c;
        }
        let mut c = LibraryCounts::default();
        for p in cat.photos() {
            if p.in_library() {
                c.total += 1;
                if p.flag == lightcraft_catalog::Flag::Pick {
                    c.picks += 1;
                }
            } else if p.deleted && !p.local {
                c.deleted += 1;
            }
        }
        self.counts = Some((cat.settled_revision(), c));
        c
    }
    /// The By Date tree.
    pub fn date_groups(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<Vec<lightcraft_catalog::DateGroup>> {
        match &self.date_groups {
            Some((r, g)) if *r == cat.settled_revision() => g.clone(),
            _ => {
                let g = std::sync::Arc::new(cat.date_groups());
                self.date_groups = Some((cat.settled_revision(), g.clone()));
                g
            }
        }
    }
    /// Cameras, lenses and keywords in the library (filter bar pickers).
    pub fn filter_values(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<FilterValues> {
        match &self.filter_values {
            Some((r, v)) if *r == cat.settled_revision() => v.clone(),
            _ => {
                use std::collections::HashSet;
                // the distinct spellings are few, so only they are copied and sorted
                let (mut cameras, mut lenses) = (HashSet::new(), HashSet::new());
                for p in cat.photos().filter(|p| p.in_library()) {
                    for (names, name) in [(&mut cameras, &p.meta.camera), (&mut lenses, &p.meta.lens)] {
                        if !name.trim().is_empty() {
                            names.insert(name.as_str());
                        }
                    }
                }
                let sorted = |names: HashSet<&str>| {
                    let mut v: Vec<String> = names.into_iter().map(str::to_string).collect();
                    // by lowercase, then exact spelling: case variants stay together
                    v.sort_by_cached_key(|s| (s.to_lowercase(), s.clone()));
                    v
                };
                let v = std::sync::Arc::new(FilterValues {
                    cameras: sorted(cameras),
                    lenses: sorted(lenses),
                    keywords: cat.keywords().into_iter().map(|(k, _)| k).collect(),
                });
                self.filter_values = Some((cat.settled_revision(), v.clone()));
                v
            }
        }
    }
    /// Keyword suggestions for a photo with `current` keywords and the typed `prefix`.
    pub fn suggestions(&mut self, cat: &lightcraft_catalog::Catalog, current: &[String], prefix: &str, n: usize) -> std::sync::Arc<Vec<String>> {
        suggestions_in(&mut self.suggestions, cat, current, prefix, n)
    }
    /// What the Merge Keywords dialog offers to merge the keywords `from` into.
    pub(crate) fn merge_suggestions(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        from: &[String],
        prefix: &str,
        n: usize,
    ) -> std::sync::Arc<Vec<String>> {
        suggestions_in(&mut self.merge_suggestions, cat, from, prefix, n)
    }
    /// A count an open dialog shows (photos a filter matches, photos with a keyword): `count` runs
    /// again only when the catalog or `what` (what is counted) changes, not every frame.
    pub(crate) fn dialog_count(&mut self, cat: &lightcraft_catalog::Catalog, what: impl std::hash::Hash, count: impl FnOnce() -> usize) -> usize {
        let k = key_of((cat.settled_revision(), what));
        if let Some((h, n)) = self.dialog_count
            && h == k
        {
            return n;
        }
        let n = count();
        self.dialog_count_scans += 1;
        self.dialog_count = Some((k, n));
        n
    }
    /// Every album's photo count for the sidebar, in the library `library`
    /// ([`lightcraft_engine::Session::library_generation`]). Recounted when the catalog changes (photos, metadata,
    /// album rules all bump its settled revision) and — only while some smart album has an "in the last…" rule — when `now`
    /// (the session clock, ISO) enters a new minute, so such counts follow the clock without rescanning every frame.
    ///
    /// A smart album evaluates its rules on every photo, seconds in a large library, so the count runs on a worker
    /// thread. Until it is done (`ctx` then repaints) the counts shown before stay: none the first time, and none of
    /// another library.
    pub fn album_counts(&mut self, cat: &lightcraft_catalog::Catalog, library: u64, now: &str, ctx: &egui::Context) -> AlbumCountMap {
        let relative = cat.albums().any(|a| a.smart.as_ref().is_some_and(|f| f.depends_on_now()));
        let minute = if relative { now.get(..16).unwrap_or(now) } else { "" };
        let key = key_of((library, cat.settled_revision(), minute));
        self.collect_album_recount(library);
        // album ids start again in every library: another one's counts would show on this one's albums
        if self.album_counts.as_ref().is_some_and(|c| c.library != library) {
            self.album_counts = None;
        }
        if self.album_recount.is_none() && self.album_counts.as_ref().is_none_or(|c| c.key != key) {
            if relative {
                // "in the last N days" counts back from the session clock, as in the grid
                lightcraft_catalog::rules::set_now(Some(now.to_string()));
            }
            self.recount_albums(cat, library, key, now, ctx);
        }
        self.album_counts.as_ref().map(|c| c.counts.clone()).unwrap_or_default()
    }

    /// Whether a count for [`Self::album_counts`] is running.
    pub(crate) fn album_recount_running(&self) -> bool {
        self.album_recount.as_ref().is_some_and(|job| job.counted.get().is_none())
    }

    fn recount_albums(&mut self, cat: &lightcraft_catalog::Catalog, library: u64, key: u64, now: &str, ctx: &egui::Context) {
        self.album_count_scans += 1;
        let counted = std::sync::Arc::new(std::sync::OnceLock::new());
        self.album_recount = Some(AlbumRecount { library, key, counted: counted.clone() });
        // (cheap: the copy shares the photos)
        let (cat, now, ctx, out) = (cat.clone(), now.to_string(), ctx.clone(), counted.clone());
        let work = move || {
            let counts = lightcraft_engine::guard::catch("Counting the albums' photos", || -> AlbumCountMap {
                // the rules' clock is per thread
                lightcraft_catalog::rules::set_now(Some(now));
                std::sync::Arc::new(cat.albums().map(|a| (a.id, cat.album_count(a.id))).collect())
            });
            out.get_or_init(|| counts.ok());
            ctx.request_repaint();
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(e) = std::thread::Builder::new().name("lc-album-counts".into()).spawn(work) {
            log::error!("album counts: could not start a thread ({e})");
            counted.get_or_init(|| None);
        }
        #[cfg(target_arch = "wasm32")]
        work();
    }

    /// Show the worker's count once it is done; a count of another library is let go. One that failed (logged) leaves
    /// the counts shown before, and isn't tried again until something changes.
    fn collect_album_recount(&mut self, library: u64) {
        let Some(job) = self.album_recount.take_if(|job| job.library != library || job.counted.get().is_some()) else { return };
        if job.library != library {
            return;
        }
        let before = self.album_counts.take().filter(|c| c.library == library).map(|c| c.counts);
        let counts = job.counted.get().and_then(Option::clone).or(before).unwrap_or_default();
        self.album_counts = Some(AlbumCounts { library, key: job.key, counts });
    }
}

#[cfg(test)]
mod cache_tests {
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
}

impl LightcraftApp {
    fn paint_lights_out(&self, ctx: &egui::Context) {
        if self.ui.lights_out == 0 || self.ui.dialog.is_some() {
            return;
        }
        let screen = ctx.content_rect();
        let photo = self.canvas_rect.unwrap_or(screen).intersect(screen);
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("lights-out")));
        let fill = egui::Color32::from_black_alpha(if self.ui.lights_out == 1 { 190 } else { 255 });
        for rect in [
            egui::Rect::from_min_max(screen.min, egui::pos2(screen.right(), photo.top())),
            egui::Rect::from_min_max(egui::pos2(screen.left(), photo.bottom()), screen.max),
            egui::Rect::from_min_max(egui::pos2(screen.left(), photo.top()), egui::pos2(photo.left(), photo.bottom())),
            egui::Rect::from_min_max(egui::pos2(photo.right(), photo.top()), egui::pos2(screen.right(), photo.bottom())),
        ] {
            painter.rect_filled(rect, 0., fill);
        }
    }
}

impl Services {
    pub fn has_folder_picker(&self) -> bool {
        self.file_dialog.is_some()
    }
}

#[cfg(test)]
mod tests_library_export_theme;

#[cfg(test)]
mod tests_library_navigation;

#[cfg(test)]
mod shared_shell_tests;

#[cfg(test)]
mod tests_updates;

#[cfg(test)]
mod tests_lrc_ux;

#[cfg(test)]
mod tests_camera_data;

#[cfg(test)]
mod library_safety_tests;
