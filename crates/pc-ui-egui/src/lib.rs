//! Photocraft's first UI shell, built on egui/eframe.
//!
//! This crate is deliberately thin. Every action goes through
//! [`photocraft_engine::Session::execute`], and all UI state lives in [`state::UiState`] (plain
//! data). The [`control`] module exposes both to automation, so agents can drive and inspect every
//! part of the interface.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![expect(clippy::allow_attributes_without_reason, clippy::let_underscore_must_use, clippy::map_err_ignore, reason = "baseline 2026-10-25: unreviewed")]
#![cfg_attr(test, expect(clippy::unused_result_ok, reason = "baseline 2026-10-25: unreviewed"))]

// `tl!("Image Size…")` (translate a literal into the current UI language) for every module.
#[macro_use]
extern crate li_i18n;

/// local-image: the app's modules, as in Lightroom's module picker: **Library** (browse, rate,
/// organise), **Develop** (raw and photo development, masks) and **Compositing** (this editor:
/// layers, retouching, AI tools). The host shows one at a time; the switch sits in the title bar
/// (⌘⌥1 / ⌘⌥2 / ⌘⌥3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Module {
    Library,
    Develop,
    Compositing,
}

impl Module {
    pub const ALL: [Module; 3] = [Module::Library, Module::Develop, Module::Compositing];

    pub fn label(self) -> &'static str {
        match self {
            Module::Library => "Library",
            Module::Develop => "Develop",
            Module::Compositing => "Compositing",
        }
    }

    pub fn tip(self) -> &'static str {
        match self {
            Module::Library => "Browse, rate and organise your photos",
            Module::Develop => "Develop photos: light, colour, detail, masks, AI selections and removal",
            Module::Compositing => "Layers, retouching, compositing and every AI tool",
        }
    }

    /// The module's shortcut digit (⌘⌥1…3, Ctrl+Alt+1…3).
    pub fn digit(self) -> u8 {
        match self {
            Module::Library => 1,
            Module::Develop => 2,
            Module::Compositing => 3,
        }
    }

    pub fn key(self) -> egui::Key {
        match self {
            Module::Library => egui::Key::Num1,
            Module::Develop => egui::Key::Num2,
            Module::Compositing => egui::Key::Num3,
        }
    }
}

pub mod actions;
#[path = "vector_packages/anchor_tools.rs"]
pub mod anchor_tools;
#[path = "vector_packages/blend.rs"]
pub mod blend;
#[path = "vector_packages/blob_eraser.rs"]
pub mod blob_eraser;
#[path = "vector_packages/clip_compound.rs"]
pub mod clip_compound;
#[path = "vector_packages/library_vectorize.rs"]
pub mod library_vectorize;
#[path = "vector_packages/recolor.rs"]
pub mod recolor;
#[path = "vector_packages/repeat.rs"]
pub mod repeat;
#[path = "vector_packages/swatches_doc.rs"]
pub mod swatches_doc;
#[path = "vector_packages/symbols.rs"]
pub mod symbols;
#[path = "vector_packages/trace_dialog.rs"]
pub mod trace_dialog;
pub mod updates_ui;
#[path = "vector_packages/width.rs"]
pub mod width;
// local-image: Local Image's AI tools, Generate panel and filmstrip.
pub mod adjust_dialog;
pub mod adjust_editors;
pub mod adjust_preview;
pub mod adjust_ui;
#[cfg(test)]
extern crate self as photocraft_ui_egui;

mod ai_remove_ui;
pub mod ai_ui;
pub mod analysis_ui;
pub mod artboard_ui;
mod automation_preview;
mod background_ui;
mod brand;
pub mod brush_panel;
pub mod brush_picker;
pub mod brush_preview;
pub mod brush_resize;
pub mod brush_sections;
pub mod brushes_tab;
mod camera_raw_detail_ui;
mod camera_raw_preview_ui;
mod camera_raw_scope_ui;
pub mod camera_raw_ui;
mod restoration_ui;
// local-image: Edit › Transform › Cage on the canvas.
pub mod attributions;
pub mod cage_ui;
pub mod canvas;
pub mod canvas_tool_menu;
pub mod channel_view;
pub mod channels_panel;
pub mod chrome_ui;
pub mod cjk_fonts;
pub mod color_picker_ui;
pub mod color_range_ui;
pub mod command_feedback;
pub mod comps_ui;
pub mod context_bar;
pub mod control;
pub mod crop_ui;
pub mod develop_filter_ui;
pub mod develop_layer;
#[cfg(not(target_arch = "wasm32"))]
pub mod dialog_filter;
pub mod dialogs;
pub mod direct_select;
pub mod discard_ui;
pub mod disk_change_prompt;
pub mod distort_ui;
pub mod doc_props_ui;
pub mod dock;
pub mod enable_rules;
pub mod eraser_ui;
pub mod export_dialog;
pub mod file_dialog;
pub mod file_open;
pub mod file_ui;
pub mod fill_ui;
pub mod filmstrip_ui;
pub mod filter_dialog;
pub mod gallery_ui;
pub mod generate_ui;
mod import_worker;
pub mod perspective_crop_ui;
// local-image: the Model Browser.
mod clipboard_ui;
mod color_icons;
pub mod gpu_canvas;
pub mod gpu_status;
pub mod gradient_ui;
pub mod hold_keys;
#[cfg(test)]
mod i18n_live_tests;
#[cfg(test)]
mod i18n_tests;
pub mod icons;
mod image_processor_ui;
pub mod jobs_ui;
pub mod lasso_ui;
pub mod layer_menu_ui;
pub mod layer_pick_ui;
pub mod layer_props_ui;
mod layer_reveal;
pub mod layer_row_ui;
pub mod layer_style;
mod layer_transfer;
pub mod layer_tree_ui;
pub mod levels_clipping;
pub mod links;
pub mod liquify_ui;
pub mod magnetic_lasso_ui;
pub mod mask_thumbs_ui;
pub mod menu_catalog;
pub mod menu_nav;
pub mod menus;
pub mod model_browser;
pub mod model_setup;
pub mod monitor_status;
mod move_fast;
mod move_input;
pub mod move_mods;
pub mod move_ui;
pub mod native_menu;
pub mod new_doc_ui;
pub mod notices;
mod opacity_keys;
pub mod outline;
pub mod overwrite_original;
pub mod paint_mouse;
pub mod palette;
pub mod panels;
pub mod parity;
pub mod patch_preview;
pub mod perspective_ui;
pub mod plugin_ui;
pub mod point_curve;
pub mod prefs_ui;
pub mod preset_files_ui;
pub mod preset_panels;
mod preview_key;
mod save_worker;
// local-image: Preferences › Tools › Pen pressure curve.
pub mod keymaps;
pub mod pressure_curve_ui;
pub mod props_layout;
pub mod proxy;
pub mod puppet_ui;
pub mod quick_pick;
pub mod rasterize_prompt;
pub mod retouch_ui;
mod rgb_histogram;
pub mod rulers;
pub mod scrollbars;
pub mod shortcut_dispatch;
pub mod shortcuts;
mod sizing;
pub mod slice_ui;
pub mod smart_ui;
pub mod snap_ui;
pub mod state;
pub mod stroke_constraint;
pub mod stroke_trail;
pub mod stylus;
mod tab_strip;
pub mod theme;
pub mod tiff_options_ui;
mod timeline_ui;
mod titlebar;
pub mod tone;
pub mod tool_feedback;
pub mod tool_tips;
pub mod toolsets_ui;
pub mod transform_tex;
pub mod transform_tool;
pub mod type_panels_ui;
pub mod type_tool;
mod variables_ui;
pub mod vector_ui;
pub mod view_camera;
pub mod view_cmds;
pub mod wheel_nav;
pub mod wide_angle_ui;
pub mod widgets;
pub mod work_area;
pub mod workspace_ui;
pub mod zoom_tool;

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};

use photocraft_doc::{DocId, Document};
use photocraft_engine::Session;
use serde_json::Value;

pub use control::{ControlRequest, ControlResponse};
pub use file_dialog::{FileDialogAnswer, FileDialogFn, FileDialogReply, FileDialogRequest, FileDialogSpec, Pick};
pub use file_open::OsEvent;
pub use state::{Tool, UiState};

/// Decode a file: (document, warnings about anything approximated or dropped).
pub type ImportFn = Box<dyn Fn(&str, &[u8]) -> Result<(Document, Vec<String>), String>>;
/// Encoder settings chosen in Export As (the file format comes from the name's extension).
#[derive(Clone, Debug, PartialEq)]
pub struct ExportSettings {
    /// JPEG quality 1–100 (None = codec default).
    pub jpeg_quality: Option<u8>,
    /// JPEG chroma sampling: `true` is 4:2:0, `false` keeps full 4:4:4 colour detail.
    pub jpeg_chroma_subsampling: bool,
    /// WebP: lossless (VP8L) rather than lossy (VP8 at [`Self::webp_quality`]).
    pub webp_lossless: bool,
    /// Lossy WebP quality 1–100 (None = codec default).
    pub webp_quality: Option<u8>,
    /// TIFF: keep the layers (Photoshop layer data); `false` is "Discard Layers and Save a Copy".
    pub tiff_layers: bool,
    /// TIFF Options › Image Compression.
    pub tiff_compression: photocraft_codecs::TiffCompression,
    /// TIFF Options › Save Transparency (`None`: kept; see
    /// [`photocraft_io::ExportOptions::tiff_transparency`]).
    pub tiff_transparency: Option<bool>,
    /// TIFF Options › Save Image Pyramid.
    pub tiff_pyramid: bool,
    /// Whether PSD, PSB and layered TIFF saves may embed linked sources.
    pub read_linked_files: bool,
    /// Embed the document's whole XMP packet. `true` by default (Save As keeps the metadata);
    /// Export As starts at Metadata: None, since the packet can carry the text of every type
    /// layer and one id per placed document (#647).
    pub xmp_all: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        ExportSettings {
            jpeg_quality: None,
            jpeg_chroma_subsampling: true,
            webp_lossless: true,
            webp_quality: None,
            tiff_layers: true,
            tiff_compression: photocraft_codecs::TiffCompression::Deflate,
            tiff_transparency: None,
            tiff_pyramid: false,
            read_linked_files: true,
            xmp_all: true,
        }
    }
}

/// Encode a document: (file bytes, warnings about anything approximated or dropped).
/// May run on a background export-preview worker.
pub type ExportFn = std::sync::Arc<dyn Fn(&Document, &str, &ExportSettings) -> Result<(Vec<u8>, Vec<String>), String> + Send + Sync>;
/// Prepared off-thread; the main thread rechecks authority and current source/history state
/// before publication. The snapshot is exactly the document encoded, including frozen links.
pub struct PreparedSave {
    pub write: PreparedWrite,
    pub original: Option<std::sync::Arc<Vec<u8>>>,
    pub snapshot: std::sync::Arc<Document>,
    pub warnings: Vec<String>,
}
pub type PrepareSaveFn =
    std::sync::Arc<dyn Fn(std::sync::Arc<Document>, &str, &ExportSettings, &lightcraft_sysmem::Interrupt<'_>) -> Result<PreparedSave, String> + Send + Sync>;

/// Encoding and source bytes are prepared before the editor allocates its history
/// preservation plan. Only commit may copy to Trash and replace the file.
pub struct PreparedOverwrite {
    pub original: std::sync::Arc<Vec<u8>>,
    pub commit: Box<dyn FnOnce() -> Result<Vec<String>, String>>,
}
pub type OverwriteFn = Box<dyn FnMut(&Document, &str, u8) -> Result<PreparedOverwrite, String>>;
pub type WriteFn = Box<dyn FnMut(&str, &[u8]) -> Result<(), String>>;
/// What a file on disk looked like when a document last read or wrote it: File › Save asks
/// before replacing a file another app changed since (see `disk_change_prompt`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}
/// The [`FileStamp`] of the file at a path, `None` when it can't be read.
pub type FileStampFn = Box<dyn Fn(&str) -> Option<FileStamp>>;
/// A prepared native write. Dropping this token abandons/removes its staging file.
/// Consume the commit only after the UI rechecks cancellation and captured document state.
pub struct PreparedWrite {
    pub commit: Box<dyn FnOnce() -> Result<(), String> + Send>,
}
/// Background staging for ordinary user-chosen exports. Automation must retain its
/// separately capability-scoped writer; this hook grants no automation authority.
pub type StageWriteFn = std::sync::Arc<dyn Fn(&str, &[u8], &lightcraft_sysmem::jobs::Interrupt<'_>) -> Result<PreparedWrite, String> + Send + Sync>;

/// Read bytes through the desktop control session's authorized read root.
pub type AutomationReadFn = Box<dyn FnMut(&str) -> Result<(String, Vec<u8>), String>>;
pub type AutomationSourceRead = std::sync::Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;
/// A staged Library view: paths came only from the read capability. The scan worker and
/// subsequent media reads retain that capability rather than reopening ambient paths.
pub struct AutomationBrowse {
    pub root: String,
    pub root_aliases: Vec<String>,
    pub folder: String,
    pub files: Vec<String>,
    pub read: AutomationSourceRead,
}
pub type AutomationBrowseFn = Box<dyn FnMut(&str) -> Result<AutomationBrowse, String>>;
/// Write bytes through the desktop control session's authorized write root.
pub type AutomationWriteFn = Box<dyn FnMut(&str, &[u8]) -> Result<(), String>>;
/// Reject engine commands which still perform ambient filesystem I/O.
pub type AutomationCommandFn = Box<dyn Fn(&str, &Value) -> Result<(), String>>;
/// Open a URL in the system browser (native) — reliable cross-platform, unlike `ctx.open_url`.
pub type OpenUrlFn = Box<dyn Fn(&str) -> Result<(), String>>;
pub type EncodePngFn = Box<dyn Fn(u32, u32, &[u8]) -> Result<Vec<u8>, String>>;
/// Put an RGBA8 image (width, height, pixels) on the OS clipboard.
pub type ClipboardSetFn = Box<dyn FnMut(u32, u32, &[u8]) -> Result<(), String>>;
/// Read an RGBA8 image from the OS clipboard.
pub type ClipboardGetFn = Box<dyn FnMut() -> Option<(u32, u32, Vec<u8>)>>;
/// Shared queue of (file name, bytes) delivered asynchronously.
pub type Inbox = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>;
/// Read the saved preferences text (`None` when there is none yet).
pub type LoadTextFn = Box<dyn FnMut() -> Option<String>>;
/// Checked preferences read: I/O and encoding errors are distinct from a missing file.
pub type LoadPrefsFn = Box<dyn FnMut() -> Result<Option<String>, PrefsLoadError>>;
/// An unreadable file has unknown contents and must be reloaded before merging edits.
/// Damaged readable bytes may use defaults, provided the save service preserves them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrefsLoadError {
    Unreadable(String),
    Damaged(String),
}
impl std::fmt::Display for PrefsLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(message) | Self::Damaged(message) => f.write_str(message),
        }
    }
}
/// Original preference bytes preserved by a native host before repairing the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefsRecoveryNotice {
    pub backup_path: String,
    pub reason: String,
}
/// Persist the preferences text. Native hosts must refuse to replace unreadable source
/// files and durably preserve damaged bytes before writing repaired preferences.
pub type SaveTextFn = Box<dyn FnMut(&str) -> Result<(), String>>;
/// Autosave a document snapshot for crash recovery: (snapshot, revision, original path).
pub type AutosaveFn = Box<dyn FnMut(&std::sync::Arc<Document>, u64, Option<&str>) -> Result<(), String>>;
/// Poll finished background autosave writes: (document id, revision, result).
pub type AutosaveResultsFn = Box<dyn FnMut() -> Vec<(u64, u64, Result<(), String>)>>;
/// Drop the recovery data of a document (by `DocId` value) once it is saved or closed.
pub type DiscardAutosaveFn = Box<dyn FnMut(u64)>;
/// Load recoverable documents left by a previous session. Their recovery data stays until the
/// documents are saved or closed.
pub type RecoverFn = Box<dyn FnMut() -> Vec<Recovered>>;
/// A recovered document (by `DocId` value, once open) takes over its recovery entry (by key):
/// its autosaves replace the entry, and saving or closing it drops the entry.
pub type AdoptAutosaveFn = Box<dyn FnMut(u64, &str)>;

/// A document [`RecoverFn`] found.
pub struct Recovered {
    /// The recovery entry it was loaded from (see [`AdoptAutosaveFn`]).
    pub key: String,
    /// Where the user last saved it, if anywhere.
    pub path: Option<String>,
    pub doc: Document,
}
/// Append text to a file (History Log).
pub type AppendTextFn = Box<dyn FnMut(&str, &str) -> Result<(), String>>;
/// Requests from the operating system since the last call (see [`OsEvent`]).
pub type OsEventsFn = Box<dyn FnMut() -> Vec<OsEvent>>;
/// Where the OS pointer is now, in egui points within the window; `None` when unknown.
pub type CursorPosFn = Box<dyn FnMut(&egui::Context) -> Option<egui::Pos2>>;

/// Platform services injected by the app binary (file dialogs, codecs), keeping this crate free of
/// I/O dependencies.
#[derive(Default)]
pub struct Services {
    /// Optional contained native PDF image renderer; safe to clone into an import worker.
    pub pdf_raster: Option<crate::pdf_raster::Service>,
    /// Decode a file's bytes into a document (PSD, PNG, JPEG, …).
    pub import: Option<ImportFn>,
    /// Encode a document for a file name (format chosen by extension).
    pub export: Option<ExportFn>,
    /// Optional native snapshot encoding/staging service for ordinary interactive saves.
    pub prepare_save: Option<PrepareSaveFn>,
    pub overwrite_original: Option<OverwriteFn>,
    /// Show an Open, Save or folder dialog without waiting for it (see `file_dialog`): File ›
    /// Open, Place, Save As, Export, the commands that read a file, and the folder pickers.
    pub file_dialog: Option<FileDialogFn>,
    /// Write bytes to a path (native) or trigger a download (web).
    pub write: Option<WriteFn>,
    /// Size and modification time of a file (native); `None` on the web, where Save never
    /// writes back to a file.
    pub file_stamp: Option<FileStampFn>,
    /// Optional background staging with a small final publication step.
    pub stage_write: Option<StageWriteFn>,
    /// File access used only by control/MCP requests. Interactive dialogs keep
    /// using `file_dialog` and `write` with the user's authority.
    pub automation_read: Option<AutomationReadFn>,
    pub automation_browse: Option<AutomationBrowseFn>,
    pub automation_write: Option<AutomationWriteFn>,
    /// The folders `automation_read` and `automation_write` paths are relative to, when known.
    pub automation_read_root: Option<String>,
    pub automation_write_root: Option<String>,
    pub automation_command: Option<AutomationCommandFn>,
    /// Same policy as [`Self::automation_command`], as a function pointer the engine calls for
    /// each step of `actions.play`. Installed on the session only while a control request or
    /// an automation-driven [`PhotocraftApp::run`] runs, so a local play of a recorded `file.*` step still works.
    pub automation_authorize: Option<fn(&str, &serde_json::Value) -> photocraft_engine::Result<()>>,
    /// Encode an RGBA8 image as PNG (used for screenshots and `ui.render`).
    pub encode_png: Option<EncodePngFn>,
    /// Open a URL in the system browser (native). Falls back to `ctx.open_url` (web) when unset.
    pub open_url: Option<OpenUrlFn>,
    /// Files delivered asynchronously (web file pickers, drag-and-drop): drained every frame.
    pub inbox: Option<Inbox>,
    /// OS clipboard images: copies go out, screenshots and images from other apps come in.
    pub clipboard_set_image: Option<ClipboardSetFn>,
    pub clipboard_get_image: Option<ClipboardGetFn>,
    /// Copied file paths are decoded on an import worker after explicit Paste.
    pub clipboard_get_files: Option<Box<dyn FnMut() -> Vec<String>>>,
    /// Preferences persistence: the platform config directory on native, browser storage on
    /// the web (see `prefs_ui`).
    pub load_prefs: Option<LoadTextFn>,
    /// Preferred when present; legacy/web hosts may continue using `load_prefs`.
    pub load_prefs_checked: Option<LoadPrefsFn>,
    /// Persisted recovery location, shown until explicitly dismissed by the user.
    pub prefs_recovery: Option<Box<dyn FnMut() -> Option<PrefsRecoveryNotice>>>,
    pub save_prefs: Option<SaveTextFn>,
    /// The native window is connected directly to a Wayland compositor.
    pub is_wayland: bool,
    /// Crash-recovery autosave (Preferences › File Handling) and recovery at launch.
    pub autosave: Option<AutosaveFn>,
    /// Write outcomes of queued autosaves. `None` for services whose `autosave` reports
    /// completion on return (tests, the web).
    pub autosave_results: Option<AutosaveResultsFn>,
    /// Finish every queued crash-recovery autosave and wait for it, with outcomes like
    /// `autosave_results`. For a session that ends without asking: the window's graphics device
    /// was lost (see `gpu_status::check_window`).
    pub flush_autosaves: Option<AutosaveResultsFn>,
    pub discard_autosave: Option<DiscardAutosaveFn>,
    /// At native shutdown, finish requested recovery deletion after any in-flight writer.
    /// Interactive closes remain asynchronous.
    pub finish_autosave_cleanup: Option<Box<dyn FnMut()>>,
    pub recover: Option<RecoverFn>,
    pub adopt_autosave: Option<AdoptAutosaveFn>,
    /// History Log text file output.
    pub append_text: Option<AppendTextFn>,
    /// OS requests (macOS open-documents / quit Apple events), polled every frame.
    pub os_events: Option<OsEventsFn>,
    /// The pointer position read from the OS (desktop): winit 0.30's file drops carry none, and
    /// the window gets no pointer events during an OS drag (see `file_open::DropTarget`).
    pub cursor_pos: Option<CursorPosFn>,
    /// The persistent brush preset store, loading in the background (desktop; see
    /// `photocraft_engine::preset_store`). Attached to the session once it arrives; without
    /// one, brush presets are session-only (web, tests).
    pub preset_store: Option<std::sync::mpsc::Receiver<photocraft_engine::preset_store::Opened>>,
    /// Reads the displays and their ICC profiles in the background (desktop macOS/Linux; see
    /// `monitor_status`). Without one, the canvas uses the profile chosen in Color Settings, or sRGB.
    pub read_displays: Option<monitor_status::ReadDisplaysFn>,
    /// Native Wayland does not expose window positions; winit supplies the root output name.
    pub display_topology: Option<std::sync::Arc<dyn Fn() -> u64 + Send + Sync>>,
    pub current_display_name: Option<std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// The macOS menu bar, when the desktop app installed one; the in-window menus are hidden then.
    pub native_menu: Option<native_menu::NativeMenu>,
}

pub struct PhotocraftApp {
    pub session: Session,
    pub updates: updates_ui::State,
    pub vector_runtime: vector_integration::State,
    pub shared_tools: crate::shared_tools::State,
    pub constructive_state: crate::constructive::State,
    pub width_state: crate::width::State,
    pub vector_brush: crate::vector_brush::State,
    pub envelope_state: crate::envelope::State,
    pub vector_transform_tools: crate::vector_transform_tools::State,
    pub clip_compound_state: crate::clip_compound::State,
    pub blob_eraser: crate::blob_eraser::State,
    pub mesh_state: crate::mesh::State,
    pub svg_import: crate::vector_packages::svg_import::State,
    pub pdf_import: crate::pdf_import::State,
    pub affinity_import: crate::vector_packages::affinity::State,
    pub trace_dialog: crate::trace_dialog::State,
    pub library_vectorize: crate::library_vectorize::State,

    pub ui: UiState,
    pub services: Services,
    /// Canvas caches per (document, display): CPU textures hold monitor values; the GPU
    /// canvas state is shared (`canvas::GPU_OUTPUT`).
    canvases: HashMap<(DocId, u32), canvas::CanvasCache>,
    /// Display profile readings (#569).
    monitors: monitor_status::State,
    checker: Option<egui::TextureHandle>,
    drag: Option<canvas::Drag>,
    /// Brush/Eraser stroke being drawn, rendered by the engine (see `canvas::LiveStroke`).
    live_stroke: Option<canvas::LiveStroke>,
    /// Footprint trail of a retouching drag (see `stroke_trail`).
    trail: Option<stroke_trail::Trail>,
    ai_remove: Option<ai_remove_ui::Pending>,
    restoration: restoration_ui::Runtime,
    draft_refine: generate_ui::draft_refine::Runtime,
    /// Move tool drag shown live (`move_ui`).
    pub(crate) move_preview: Option<move_ui::MovePreview>,
    pub(crate) move_fast: Option<move_fast::FastMove>,
    /// Patch Tool drag: the healed document at the pointer (`patch_preview`).
    pub(crate) patch_preview: Option<patch_preview::PatchPreview>,
    /// The pixels a Magnetic Lasso border follows (`magnetic_lasso_ui`).
    pub(crate) magnetic: magnetic_lasso_ui::Runtime,
    /// The next tool `Down` is a right-button drag that erases (see `paint_mouse`).
    secondary_erase: bool,
    /// While a batch of recovered pointer samples is replayed, defer the live-stroke update to one
    /// call for the whole frame (see `canvas::canvas_view`).
    defer_live_stroke: bool,
    /// End of the last painting stroke: ⇧-click draws a straight line from it (#178).
    last_stroke_end: Option<(DocId, [f64; 3])>,
    /// Control+Alt-drag brush resize in progress (`brush_resize`, #231).
    pub(crate) brush_resize: Option<brush_resize::Resize>,
    /// A ⌘⌥⌃-click layer pick is in progress; its drag and release are swallowed (`quick_pick`).
    pub(crate) quick_pick: bool,
    /// The next tool `Down` is an Alt+right-drag that resizes the brush (#297). `tool_event`
    /// takes it on every event, so a press another handler consumes can't leave it set.
    pub(crate) brush_resize_armed: bool,
    /// This press began with ⌥ (Alt) held on a painting tool, so it samples colours instead of
    /// painting until it is released (`canvas::alt_eyedropper`, #417).
    pub(crate) alt_sampling: bool,
    /// The first digit of a two-digit opacity typed on the number keys (`opacity_keys`, #352).
    pub(crate) opacity_keys: opacity_keys::Pending,
    control_rx: Option<Receiver<ControlRequest>>,
    pending_screenshots: Vec<(u64, Option<String>, Sender<ControlResponse>)>,
    /// Screenshots not yet requested from the viewport: (token, earliest time in ms, frames seen).
    queued_screenshots: Vec<(u64, f64, u32)>,
    /// Control replies waiting for queued synthetic input to be processed.
    input_waiters: Vec<Sender<ControlResponse>>,
    /// Live (uncommitted) adjustment edit shown on canvas while a slider is dragged.
    pub live_adjust: Option<(photocraft_doc::LayerId, Value)>,
    /// Frames rendered (for tests and the status bar).
    pub frame: u64,
    /// Apply theme on first frame.
    styled: bool,
    /// Whether the window uses an integrated (transparent) macOS title bar.
    pub integrated_titlebar: bool,
    /// Windows and Linux: the window has no OS decorations and the app's top bar is the title bar
    /// (caption buttons, window dragging and edge resizing, `titlebar`).
    pub custom_titlebar: bool,
    /// local-image: the host shows its modes (Library | Editor) in the title bar.
    pub host_modes: bool,
    /// Host pages use this editor's Preferences shell. The app installs the renderer only during
    /// UI drawing; cached values also let keyboard/menu commands open it during logic.
    pub host_preferences: Option<Box<dyn prefs_ui::HostPreferencesPages>>,
    pub host_preferences_pages: &'static [(&'static str, &'static str)],
    pub host_preferences_values: Value,
    /// local-image: the Library mode was asked for (the title bar's switch); the host takes it.
    /// local-image: a module the user picked in the title bar (Library, Develop, Compositing); the
    /// host switches to it.
    pub switch_module: Option<Module>,
    /// local-image: a folder for the Library to show the next time it is on screen (Open Folder…,
    /// the filmstrip's Review in Library).
    pub browse_in_library: Option<String>,
    pub automation_browse: Option<AutomationBrowse>,
    /// local-image: a Develop layer was double-clicked: the host shows Develop on this Library photo.
    pub develop_request: Option<develop_layer::LibraryOrigin>,
    /// local-image: files written by Save / Save As since the host last looked (the host takes
    /// them): the Library adds a document that came from one of its photos, stacked on top of
    /// that photo, and reloads a file it already has (see [`develop_layer::LibrarySave`]).
    pub library_saves: Vec<develop_layer::LibrarySave>,
    /// local-image: raw files File › Open, Open Recent, drops, the filmstrip and launch arguments
    /// asked to open, while the host takes them (`Some`): it opens a raw its Library has with
    /// that photo's Develop settings, and any other with [`open_path_here`](Self::open_path_here).
    /// `None`: raws open here, at camera defaults.
    pub raw_opens: Option<Vec<String>>,
    pub library_save_sources: develop_layer::LibrarySaveSources,
    /// local-image: Filter › Camera Raw Filter… sessions in the Library's Develop module (the host
    /// takes `develop_filter.request`), and the prompts around them.
    pub develop_filter: develop_filter_ui::State,
    /// local-image: the module the host shows (kept up to date by the host).
    pub current_module: Module,
    fonts_ready: bool,
    /// Screen rect of the main canvas last frame (for overlays and the navigator).
    pub last_canvas_rect: egui::Rect,
    /// The document area showing the active document's canvas last frame (not the tabs, the
    /// start screen or an opening file's card): files dropped here are placed as layers.
    pub(crate) drop_canvas_rect: Option<egui::Rect>,
    /// The document tab strip last frame: a drop there opens the file at the slot under it.
    pub(crate) tab_strip: Option<canvas::TabStrip>,
    /// Files dropped on the canvas still to place, one Free Transform at a time.
    pub(crate) drop_places: std::collections::VecDeque<egui::DroppedFileHandle>,
    /// The document each of `ui.views` belongs to, as of the last [`Self::sync_views`].
    view_docs: Vec<DocId>,
    pub fps: f32,
    pub(crate) last_frame_time: f64,
    thumbs: HashMap<(photocraft_doc::LayerId, u8), (u64, egui::TextureHandle)>,
    /// Snapshots whose live layer/mask keys were last used to prune thumbnail handles.
    thumb_documents: Vec<(DocId, std::sync::Weak<Document>)>,
    /// Navigator resources belong to open documents, not egui's process-lifetime temp map.
    pub(crate) navigator_textures: HashMap<DocId, canvas::NavigatorTexture>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) navigator_jobs: HashMap<DocId, canvas::NavigatorJob>,
    /// Content bounds cached per (key, revision): scanning a 36 MP layer every frame cost ~77 ms.
    bounds_cache: HashMap<u64, (u64, photocraft_geom::Rect)>,
    /// Downsampled proxy of the active document for live previews: (doc, revision, k, proxy).
    pub(crate) proxy: Option<(DocId, u64, u32, std::sync::Arc<Document>)>,
    /// Key of the preview currently uploaded to the GPU (doc, params hash).
    pub(crate) proxy_uploaded: Option<(DocId, u64)>,
    /// Selection outline cache: (doc, revision, segments).
    /// Live filter preview (proxy document with the filter applied).
    pub(crate) filter_preview: Option<filter_dialog::FilterPreview>,
    /// Select › Color Range dialog preview (proxy document + mask / image textures).
    pub(crate) color_range: Option<color_range_ui::Preview>,
    /// Image › Adjustments dialog preview through a temporary clipped adjustment layer.
    pub(crate) adjust_preview: Option<adjust_preview::AdjustPreview>,
    /// The Levels dialog's Alt-drag clipping display over the canvas.
    pub(crate) levels_clipping: Option<levels_clipping::Cache>,
    /// Synthetic input events queued by automation (`ui.click`, `ui.key`, …), injected next frame.
    pub(crate) synthetic: Vec<egui::Event>,
    /// True only while a frame is processing synthetic automation input. It
    /// makes shortcut- and dialog-triggered commands pass the same policy as
    /// direct control calls.
    pub(crate) automation_input: bool,
    /// The dialogs open when this frame's synthetic input began, to tell which ones it reached.
    pub(crate) automation_pass_dialogs: Vec<state::Dialog>,
    /// Open dialogs a control request or synthetic input opened or edited: their live previews
    /// pass the automation policy as confirming them would (`automation_preview`).
    pub(crate) automation_dialogs: Vec<u64>,
    /// Levels/Curves histogram cache: (document, adjustment layer, revision it is valid for).
    pub(crate) tone_hist: Option<(DocId, photocraft_doc::LayerId, u64, std::sync::Arc<tone::Histograms>)>,
    /// Histogram panel cache: (document, revision, computed at ms, counted pixels, histograms).
    pub(crate) doc_hist: Option<(DocId, u64, f64, u64, std::sync::Arc<tone::Histograms>)>,
    /// Free Transform preview (document without the moving pixels + their texture).
    pub(crate) transform_preview: Option<transform_tool::TransformPreview>,
    /// Move-tool ⇧/⌥ drag state (move_mods).
    pub(crate) move_mods: move_mods::MoveDrag,
    /// Live Layer Style dialog preview: (key over revision + style fields, preview or validation error).
    pub(crate) style_preview: Option<(u64, Result<std::sync::Arc<Document>, String>)>,
    /// Liquify dialog, Puppet Warp and Perspective Warp sessions (distort_ui).
    pub(crate) distort: distort_ui::Distort,
    /// Gradient tool live-mode drags and previews (gradient_ui).
    pub(crate) gradient: gradient_ui::LiveGradient,
    /// Filter › Camera Raw Filter dialog (camera_raw_ui).
    pub(crate) camera_raw: Option<camera_raw_ui::CameraRawDialog>,
    /// Filter › Adaptive Wide Angle dialog (wide_angle_ui).
    pub(crate) wide_angle: Option<wide_angle_ui::WideAngleDialog>,
    /// Signature of the image we last put on the OS clipboard (to tell ours from other apps').
    os_clip_sig: Option<u64>,
    /// The session clipboard currently holds an image imported from the OS clipboard: it has no
    /// original position, so Paste centres it (see `menus` "edit.paste").
    pub(crate) clip_external: bool,
    /// The OS clipboard was already read for the paste in flight (Edit › Paste positions it first),
    /// so `run` doesn't read it a second time.
    pub(crate) clip_read_for_paste: bool,
    /// Pointer position over the canvas (document px), for the Info panel and status bar.
    pub(crate) hover_doc: Option<[f64; 2]>,
    /// Info panel sample cache: ((x, y, revision), composite RGBA).
    info_sample: Option<((i32, i32, u64), [f32; 4])>,
    /// Guide being dragged (from a ruler or with the Move tool).
    pub(crate) guide_drag: Option<rulers::GuideDrag>,
    /// Crop tool gesture in progress (see `crop_ui`).
    pub(crate) crop: crop_ui::CropState,
    /// Type tool layout cache: ((doc, revision, layer), layout).
    pub(crate) type_layout: Option<((u64, u64, u64), std::sync::Arc<photocraft_text::TextLayout>)>,
    /// Text-on-path layout cache, keyed like `type_layout`.
    pub(crate) type_path_layout: Option<((u64, u64, u64), std::sync::Arc<photocraft_text::on_path::PathLayout>)>,
    /// Channel thumbnails for one document snapshot; view-only revisions reuse their pixels.
    channel_thumbs: Option<(DocId, std::sync::Weak<Document>, bool, Vec<egui::TextureHandle>)>,
    /// Channels panel overlays / channel views drawn over the canvas, per document id.
    pub(crate) channel_views: HashMap<u64, channel_view::Cache>,
    /// Selection outline keyed by (document, mask identity × step × visible region).
    pub(crate) outline_cache: Option<(DocId, u64, std::sync::Arc<Vec<outline::Segment>>)>,
    /// GPU canvas renderer, when running on the wgpu backend (see [`Self::set_wgpu`]). Dropped
    /// for the rest of the session when the device is lost (see `gpu_status`).
    gpu: Option<gpu_canvas::GpuCanvas>,
    /// The device the window itself draws with, and its health flag: the shared device's, with the
    /// GPU canvas or without (see `gpu_status::check_window`).
    window_device: Option<(eframe::wgpu::Device, li_gpu::health::DeviceHealth)>,
    /// That device was lost: frames draw nothing and the app closes once its work is saved.
    window_lost: bool,
    /// When (in `egui::InputState::time`) to try saving unsaved work for recovery again after a
    /// failed attempt; the app closes only once it succeeded.
    window_recovery_retry: Option<f64>,
    /// When (in `egui::InputState::time`) to save unsaved work for recovery after a panic in GPU
    /// work (see `gpu_status`); `None` when nothing is due.
    gpu_panic_recovery: Option<f64>,
    /// Failed attempts at that save; it is given up after `gpu_status::PANIC_RECOVERY_ATTEMPTS`.
    gpu_panic_attempts: u32,
    /// Run once the first frames have rendered (see [`Self::on_started`]).
    started: Option<gpu_status::StartedHook>,
    /// Frame and canvas-upload timings (exposed via `ui.inspect`).
    pub perf: gpu_canvas::Perf,
    /// Preferences, autosave and snapping runtime state (see `prefs_ui`, `snap_ui`).
    pub(crate) prefs_rt: prefs_ui::Runtime,
    /// Close, Revert or Exit parked behind the unsaved-changes prompt (see `discard_ui`).
    pub(crate) discard: Option<discard_ui::Prompt>,
    /// The Open or Save dialog in progress, and the action waiting on it (see `file_dialog`).
    pub(crate) file_dialog: Option<file_dialog::Pending>,
    /// A Save As or Save a Copy to a TIFF parked behind the TIFF Options prompt (see `tiff_options_ui`).
    pub(crate) tiff_options: Option<tiff_options_ui::Prompt>,
    /// The last TIFF Options compression and pyramid answer, where the next prompt starts. Session-only.
    pub(crate) tiff_remembered: tiff_options_ui::Remembered,
    pub(crate) pending_save: Option<save_worker::Pending>,
    /// Each document's own file as it was when the document was opened from it or saved to it
    /// (see [`FileStamp`]).
    pub(crate) disk_stamps: HashMap<photocraft_doc::DocId, (String, FileStamp)>,
    pub overwrite_prompt: Option<overwrite_original::Prompt>,
    /// Set once the user has agreed to quit, so the resulting close request goes through.
    pub(crate) allow_close: bool,
    /// Pen pressure/tilt from the platform (see `stylus`).
    pub stylus: stylus::Stylus,
    /// Run long commands and file opens as background jobs with progress and Cancel (#210; see
    /// `jobs_ui`). The desktop app turns it on; off (the default), everything runs inline as
    /// before, which tests and scripts rely on.
    pub background_jobs: bool,
    /// Background job bookkeeping: opening tabs, control replies waiting on a job.
    pub jobs: jobs_ui::JobsUi,
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    live_tokens: theme::live::LiveTokens,
}

impl PhotocraftApp {
    pub fn new(session: Session, services: Services) -> Self {
        let mut app = Self {
            session,
            vector_runtime: Default::default(),
            shared_tools: Default::default(),
            constructive_state: Default::default(),
            width_state: Default::default(),
            vector_brush: Default::default(),
            envelope_state: Default::default(),
            vector_transform_tools: Default::default(),
            clip_compound_state: Default::default(),
            blob_eraser: Default::default(),
            mesh_state: Default::default(),
            svg_import: Default::default(),
            pdf_import: Default::default(),
            affinity_import: Default::default(),
            trace_dialog: Default::default(),
            library_vectorize: Default::default(),

            ui: UiState::default(),
            services,
            canvases: HashMap::new(),
            monitors: Default::default(),
            checker: None,
            drag: None,
            live_stroke: None,
            trail: None,
            ai_remove: None,
            restoration: Default::default(),
            draft_refine: Default::default(),
            move_preview: None,
            move_fast: None,
            patch_preview: None,
            magnetic: Default::default(),
            secondary_erase: false,
            defer_live_stroke: false,
            last_stroke_end: None,
            brush_resize: None,
            quick_pick: false,
            brush_resize_armed: false,
            alt_sampling: false,
            opacity_keys: None,
            control_rx: None,
            pending_screenshots: Vec::new(),
            queued_screenshots: Vec::new(),
            input_waiters: Vec::new(),
            live_adjust: None,
            frame: 0,
            styled: false,
            integrated_titlebar: false,
            custom_titlebar: false,
            host_modes: false,
            host_preferences: None,
            host_preferences_pages: &[],
            host_preferences_values: Value::Null,
            switch_module: None,
            browse_in_library: None,
            automation_browse: None,
            develop_request: None,
            library_saves: Vec::new(),
            raw_opens: None,
            library_save_sources: Default::default(),
            develop_filter: Default::default(),
            current_module: Module::Compositing,
            fonts_ready: false,
            last_canvas_rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0)),
            drop_canvas_rect: None,
            tab_strip: None,
            drop_places: Default::default(),
            view_docs: Vec::new(),
            fps: 0.0,
            last_frame_time: 0.0,
            thumbs: HashMap::new(),
            thumb_documents: Vec::new(),
            navigator_textures: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            navigator_jobs: HashMap::new(),
            bounds_cache: HashMap::new(),
            proxy: None,
            proxy_uploaded: None,
            outline_cache: None,
            filter_preview: None,
            color_range: None,
            adjust_preview: None,
            levels_clipping: None,
            synthetic: Vec::new(),
            automation_input: false,
            automation_pass_dialogs: Vec::new(),
            automation_dialogs: Vec::new(),
            channel_thumbs: None,
            channel_views: HashMap::new(),
            type_layout: None,
            type_path_layout: None,
            guide_drag: None,
            crop: Default::default(),
            hover_doc: None,
            info_sample: None,
            os_clip_sig: None,
            clip_external: false,
            clip_read_for_paste: false,
            transform_preview: None,
            move_mods: Default::default(),
            style_preview: None,
            distort: Default::default(),
            gradient: Default::default(),
            camera_raw: None,
            wide_angle: None,
            tone_hist: None,
            doc_hist: None,
            gpu: None,
            window_device: None,
            window_lost: false,
            window_recovery_retry: None,
            gpu_panic_recovery: None,
            gpu_panic_attempts: 0,
            started: None,
            perf: Default::default(),
            prefs_rt: Default::default(),
            updates: Default::default(),
            discard: None,
            tiff_options: None,
            tiff_remembered: Default::default(),
            pending_save: None,
            file_dialog: None,
            disk_stamps: HashMap::new(),
            overwrite_prompt: None,
            allow_close: false,
            stylus: Default::default(),
            background_jobs: false,
            jobs: Default::default(),
            #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
            live_tokens: theme::live::LiveTokens::from_env(),
        };
        // Saved preferences (and recovered documents) are in place before the first frame.
        prefs_ui::load(&mut app);
        let persona = app.session.prefs().toolbar.persona;
        if let Some(tool) =
            Tool::from_name(app.session.prefs().toolbar.last_tool(persona)).filter(|t| photocraft_engine::toolsets::supports(&format!("{t:?}"), persona))
        {
            app.ui.tool = tool;
        }
        notices::wayland_file_drop_guidance(&mut app);
        // File › Scripts › Script Events Manager: "Start Application".
        photocraft_engine::automate_cmds::fire_event(&mut app.session, "startApplication");
        app
    }

    /// Draw the document canvas on the GPU (custom WGSL shader) instead of via egui textures.
    /// Call from the app creator with `cc.wgpu_render_state`; without it the CPU path is used.
    pub fn set_wgpu(&mut self, rs: eframe::egui_wgpu::RenderState) {
        // Preferences › Performance › cache tile size (PHOTOCRAFT_GPU_TILE still overrides).
        let tile = self.session.prefs().performance.cache_tile_size;
        // Escaped driver/setup panics must leave the session and CPU canvas alive.
        self.perf.gpu_info.set_adapter(&rs.adapter.get_info());
        self.perf.gpu_info.output_depth = if rs.target_format == eframe::wgpu::TextureFormat::Rgb10a2Unorm { 10 } else { 8 };
        self.perf.gpu_info.output_note = if self.services.is_wayland {
            if self.perf.gpu_info.output_depth == 10 {
                "native Wayland; panel depth is controlled by the compositor"
            } else {
                "dithered 8-bit fallback; panel depth is controlled by the compositor"
            }
        } else if cfg!(target_os = "linux") {
            "X11 / XWayland uses 8-bit output"
        } else {
            "panel depth is controlled by the OS"
        }
        .into();
        let gpu = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gpu_canvas::GpuCanvas::with_tile(&rs, Some(tile)))) {
            Ok(gpu) => gpu,
            Err(payload) => {
                let detail = payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_string()))
                    .unwrap_or_else(|| "GPU canvas initialization failed".into());
                self.perf.gpu_info.canvas = "cpu".into();
                self.perf.gpu_info.fallback = Some(detail.clone());
                gpu_status::queue_fallback_notice(self, detail);
                self.watch_window_device(&rs);
                return;
            }
        };
        self.perf.gpu_info.canvas = "gpu".into();
        self.window_device = Some((rs.device.clone(), gpu.health().clone()));
        self.gpu = Some(gpu);
        self.prefs_rt.gpu_style = None;
    }

    /// Whether the document canvas currently draws on the GPU (false on the CPU path, and after
    /// the device was lost).
    pub fn gpu_active(&self) -> bool {
        self.gpu.is_some()
    }

    /// Read back the production canvas texture for offscreen acceptance/diagnostics.
    pub fn read_canvas_texels(&self, key: u64) -> Option<(eframe::wgpu::TextureFormat, [u32; 2], Vec<[f32; 4]>)> {
        self.gpu.as_ref()?.read_texels(key)
    }

    /// The GPU canvas's device health flag (tests inject faults through it).
    pub fn gpu_health(&self) -> Option<li_gpu::health::DeviceHealth> {
        self.gpu.as_ref().map(|g| g.health().clone())
    }

    /// Watch the device the window draws with when the GPU canvas doesn't (the CPU canvas), so
    /// its loss is handled like the GPU canvas's (see `gpu_status::check_window`). Uses the shared
    /// device's health: a device has one lost callback, and the desktop app reads that flag too.
    pub fn watch_window_device(&mut self, rs: &eframe::egui_wgpu::RenderState) {
        let shared = li_gpu::install_window(&rs.instance, &rs.adapter, &rs.device, &rs.queue);
        self.window_device = Some((rs.device.clone(), shared.health.clone()));
    }

    /// Whether the window's graphics device was lost, so the app saves its documents for
    /// recovery and closes once they are saved.
    pub fn window_lost(&self) -> bool {
        self.window_lost
    }

    /// Destroy the window's graphics device, as a driver reset does (`ui.gpu.simulateLoss`
    /// with `destroy`, tests). Returns whether there was one.
    pub fn destroy_window_device(&mut self) -> bool {
        self.window_device.as_ref().map(|(device, _)| device.destroy()).is_some()
    }

    /// Cached Move viewport targets and view uniforms, for GPU resource diagnostics.
    pub fn gpu_move_resources(&self) -> (usize, usize) {
        self.gpu.as_ref().map_or((0, 0), |g| g.move_resources())
    }

    /// Run `hook` once the app has rendered its first frames (and a document opened at launch
    /// has drawn): the desktop app clears its crash-safe GPU startup marker there.
    pub fn on_started(&mut self, hook: impl FnOnce(&mut PhotocraftApp) + 'static) {
        self.started = Some(Box::new(hook));
    }

    /// Per-frame GPU health check (called from `logic`; tests call it directly): falls back to
    /// the CPU canvas after a device loss and runs the started hook.
    pub fn check_gpu(&mut self, ctx: &egui::Context) {
        gpu_status::check(self, ctx);
    }

    /// Attach a control channel (requests arrive from a transport thread: TCP, stdin, tests).
    pub fn with_control(mut self, rx: Receiver<ControlRequest>) -> Self {
        self.control_rx = Some(rx);
        self
    }

    /// Run an engine command, reporting errors in the status bar.
    pub fn run(&mut self, id: &str, params: Value) -> Result<Value, String> {
        // Automation input also gates every step a command runs on its behalf (`actions.play`).
        let gate = if self.automation_input && self.session.authorize.is_none() { self.services.automation_authorize } else { None };
        if gate.is_some() {
            self.session.authorize = gate;
        }
        let result = self.run_command(id, params);
        if gate.is_some() {
            self.session.authorize = None;
        }
        result
    }

    fn run_command(&mut self, id: &str, params: Value) -> Result<Value, String> {
        let clip_read = std::mem::take(&mut self.clip_read_for_paste);
        if self.automation_input
            && let Some(authorize) = self.services.automation_command.as_ref()
        {
            authorize(id, &params)?;
        }
        if let Some(r) = transform_tool::intercept(self, id) {
            return r;
        }
        if crop_ui::holds_history(self, id) {
            return Err("Commit or cancel the crop first".into());
        }
        if matches!(id, "edit.paste" | "edit.pasteSpecial.pasteInPlace" | "edit.pasteSpecial.pasteSeamless" | "file.newFromClipboard") {
            let files =
                self.services.clipboard_get_files.as_mut().and_then(|f| std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()).unwrap_or_default();
            if !files.is_empty() {
                return self.paste_files(id, params, files);
            }
        }
        let t0 = gpu_canvas::now_ms();
        // The OS clipboard is read only on an explicit paste, never in the background (privacy, CPU).
        if matches!(id, "edit.paste" | "edit.pasteSpecial.pasteInPlace" | "edit.pasteSpecial.pasteSeamless" | "file.newFromClipboard") {
            if !clip_read {
                self.import_os_clipboard();
            }
            if self.session.clipboard.is_none() && self.services.clipboard_get_image.is_some() {
                // Enabled on the strength of the OS clipboard, which held no image: a quiet no-op.
                self.ui.status = "Nothing to paste: the clipboard holds no image".into();
                self.ui.status_error = false;
                return Ok(serde_json::json!({"pasted": false}));
            }
        }
        if !self.automation_input
            && let Some(fields) = clipboard_ui::request(&self.session, id, &params)
        {
            return Ok(clipboard_ui::open(self, fields));
        }
        let suppress_events = self.automation_input && self.session.prefs().script_events.enabled;
        if suppress_events {
            self.session.edit_prefs(|prefs| prefs.script_events.enabled = false);
        }
        // A draft Pen path belongs to the current document, not the one about to be created.
        if id == "file.new" {
            vector_ui::finish_pen_drafts(self);
        }
        // Long commands become background jobs when enabled (`jobs_ui`); the rest run inline.
        let params = self.with_mask_target(id, params);
        let created_mask = matches!(
            id,
            "layer.layerMask.revealAll"
                | "layer.layerMask.hideAll"
                | "layer.layerMask.revealSelection"
                | "layer.layerMask.hideSelection"
                | "layer.layerMask.fromTransparency"
        )
        .then(|| {
            self.session.active().and_then(|state| {
                let layer = params.get("layer").and_then(Value::as_u64).map(photocraft_doc::LayerId).or(state.active_layer)?;
                Some((state.doc.id, state.active_layer, layer))
            })
        })
        .flatten();
        let r = jobs_ui::run(self, id, params);
        self.perf.last_command = id.to_string();
        self.perf.command_ms = gpu_canvas::now_ms() - t0;
        match &r {
            Ok(_) => {
                // The newly requested mask is the next painting target. A script callback
                // that changed document/selection keeps its own UI target instead.
                if let Some((doc, previous_layer, layer)) = created_mask
                    && let Some(state) = self.session.active()
                    && state.doc.id == doc
                    && state.active_layer == previous_layer
                    && let Some(masked) = state.doc.layer(layer).filter(|layer| layer.mask.is_some())
                {
                    let name = masked.name.clone();
                    if self.session.select_layer(layer).is_ok() {
                        self.ui.mask_target = true;
                        self.ui.vector_mask_target = false;
                        self.ui.status = format!("Layer mask selected: {name}");
                        self.ui.status_error = false;
                    }
                }
                self.sync_views();
                if self.ui.status_error {
                    self.ui.status.clear();
                    self.ui.status_error = false;
                }
            }
            Err(e) => {
                crate::command_feedback::report(self, e.clone());
            }
        }
        if r.is_ok() && matches!(id, "edit.copy" | "edit.cut" | "edit.copyMerged") {
            self.clip_external = false;
            self.export_os_clipboard();
        }
        if suppress_events {
            self.session.edit_prefs(|prefs| prefs.script_events.enabled = true);
        }
        r
    }

    /// Keep one view per document, in tab order: a view and its windows stay with their document
    /// when tabs move (`document.move`) or close.
    pub fn sync_views(&mut self) {
        crate::lasso_ui::cancel_stale(self);
        crate::canvas::polygon_cancel_stale(self);
        let ids: Vec<DocId> = self.session.documents().iter().map(|d| d.doc.id).collect();
        // Where the document of view `i` is now. Views not tracked yet keep their index.
        let now = |i: usize| match self.view_docs.get(i) {
            Some(id) => ids.iter().position(|d| d == id),
            None => (i < ids.len()).then_some(i),
        };
        let mut views: Vec<Option<state::View>> = ids.iter().map(|_| None).collect();
        for (i, v) in std::mem::take(&mut self.ui.views).into_iter().enumerate() {
            if let Some(slot) = now(i).and_then(|to| views.get_mut(to)) {
                *slot = Some(v);
            }
        }
        self.ui.views = views.into_iter().map(Option::unwrap_or_default).collect();
        self.ui.windows.retain_mut(|w| now(w.document).map(|d| w.document = d).is_some());
        self.view_docs = ids;
        self.prune_thumbs();
        self.sync_mask_targets();
        // Channel-view textures outlive a hidden view (cheap re-show), not their document.
        if !self.channel_views.is_empty() {
            let docs = self.session.documents();
            self.channel_views.retain(|id, _| docs.iter().any(|d| d.doc.id.0 == *id));
        }
        // Commands may close and reopen a preserved-ID document before the next repaint.
        canvas::retain_gpu_documents(self);
    }

    /// Record `path` as the most-recently-opened file (File › Open Recent): de-duplicated, newest
    /// first, capped at Preferences › File Handling › Recent File List Contains. The list lives in
    /// the preferences (`fileHandling.recentFiles`), so it survives a restart; `ui.recent_files`
    /// mirrors it for the menus and the Home screen.
    pub fn push_recent(&mut self, path: &str) {
        let cap = self.recent_cap();
        let mut r = self.session.prefs().file_handling.recent_files.clone();
        r.retain(|p| p != path);
        r.insert(0, path.to_string());
        r.truncate(cap);
        self.ui.recent_files = r.clone();
        self.session.prefs.edit(|p| p.file_handling.recent_files = r);
    }

    /// File › Open Recent › Clear Recent File List.
    pub fn clear_recent(&mut self) {
        self.ui.recent_files.clear();
        self.session.prefs.edit(|p| p.file_handling.recent_files.clear());
    }

    /// How many recent files to remember ("Recent File List Contains", 0–100).
    pub fn recent_cap(&self) -> usize {
        self.session.prefs().file_handling.recent_file_count.min(100) as usize
    }

    /// Mirror the stored recent-file list into the UI state (after loading the preferences, or
    /// when the Preferences dialog or an agent changes the list or its length). Cheap enough to
    /// run every frame: a slice comparison of at most 100 paths, no allocation unless it changed.
    pub fn sync_recent(&mut self) {
        let cap = self.recent_cap();
        let stored = &self.session.prefs().file_handling.recent_files;
        let want = stored.get(..cap.min(stored.len())).unwrap_or_default();
        if self.ui.recent_files.as_slice() != want {
            self.ui.recent_files = want.to_vec();
        }
    }

    /// Open a file's bytes as a new document named `name`; returns the import warnings (also
    /// shown to the user). Files from disk go through [`open_file`](Self::open_file), which also
    /// remembers the path. Brush and gradient files go to the preset libraries instead.
    pub fn open_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<Vec<String>, String> {
        if let Some(r) = preset_files_ui::open(self, name, bytes) {
            return r.map(|()| Vec::new());
        }
        if crate::pdf_import::offer(self, name, bytes)? {
            return Ok(Vec::new());
        }
        let name = &self.open_name(name);
        // Decoded on a worker: a tab with progress appears now, the document when it's ready
        // (warnings are shown then).
        if self.background_jobs {
            jobs_ui::start_open(self, name, None, jobs_ui::bytes(bytes))?;
            return Ok(Vec::new());
        }
        let (doc, mut warnings) =
            if let Some(vector) = photocraft_engine::vector_integration::read_vector_file(name, bytes, &std::sync::atomic::AtomicBool::new(false)) {
                let result = vector.map_err(|e| e.to_string())?;
                (result.document, result.warnings)
            } else {
                let import = self.services.import.as_ref().ok_or("no importer configured")?;
                import(name, bytes)?
            };
        // Edit › Color Settings policies apply on open; mismatches can ask what to do.
        // No path yet: a bare name isn't a location to save back to (`open_file` sets the path).
        let photo = crate::toolsets_ui::persona::contains_photo(&doc) && !photocraft_engine::vector_integration::is_native_vector_file(bytes);
        let (index, color) = self.session.open_document_deferred(doc, None);
        let document = self.session.documents()[index].doc.id;
        if let Some(error) = color.get("error").and_then(Value::as_str) {
            warnings.push(li_i18n::fmt(tl!("Colour conversion was not applied: {error}"), &[("error", error)]));
        }
        let color_target = prefs_ui::mismatch_target(&self.session);
        self.sync_views();
        let opened = li_i18n::fmt(tl!("Opened {name}"), &[("name", name)]);
        self.ui.status = opened.clone();
        self.ui.status_error = false;
        notices::io_warnings(self, &opened, &warnings);
        // Script events bound to "Open Document".
        photocraft_engine::automate_cmds::document_opened(&mut self.session);
        self.sync_views();
        if photo {
            crate::toolsets_ui::persona::photo_admitted(self, document);
        }
        let ask = color.get("ask").and_then(Value::as_bool) == Some(true);
        if ask
            && (color.get("mismatch").and_then(Value::as_bool) == Some(true) || color.get("missing").is_some())
            && let Some(target) = color_target
        {
            prefs_ui::open_mismatch_for(self, &color, target);
        }
        Ok(warnings)
    }

    /// Open bytes supplied by an authenticated automation client without
    /// invoking user-configured script-event paths outside the granted root.
    /// Returns the import warnings (also shown to the user). Brush and gradient
    /// files go to the preset libraries, as for interactive opens.
    pub fn open_automation_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<Vec<String>, String> {
        let events_enabled = self.session.prefs().script_events.enabled;
        if events_enabled {
            self.session.edit_prefs(|prefs| prefs.script_events.enabled = false);
        }
        let result = match preset_files_ui::open(self, name, bytes) {
            Some(r) => r.map(|()| Vec::new()),
            None => self.import_automation_document(name, bytes),
        };
        if events_enabled {
            self.session.edit_prefs(|prefs| prefs.script_events.enabled = true);
        }
        result
    }

    /// The document half of [`open_automation_bytes`](Self::open_automation_bytes): no script
    /// events and no Color Settings policy (which may read user-configured profile paths).
    fn import_automation_document(&mut self, name: &str, bytes: &[u8]) -> Result<Vec<String>, String> {
        let import = self.services.import.as_ref().ok_or("no importer configured")?;
        let (doc, warnings) = import(name, bytes)?;
        // The caller records the path it read from.
        self.session.add_document(doc, None);
        self.sync_views();
        let opened = li_i18n::fmt(tl!("Opened {name}"), &[("name", name)]);
        self.ui.status = opened.clone();
        self.ui.status_error = false;
        notices::io_warnings(self, &opened, &warnings);
        Ok(warnings)
    }

    /// Save the active document to `path`, or to a path chosen in the save dialog (which
    /// continues once it is answered, see `file_dialog`). Returns `{"path", "warnings"}` (the
    /// export warnings are also shown to the user), with the job of a save still running.
    pub fn save_as(&mut self, path: Option<String>) -> Result<Value, String> {
        transform_tool::commit_for_save(self)?;
        photocraft_engine::float_cmds::drop_floating(&mut self.session).map_err(|e| e.to_string())?;
        // Edit Contents documents save back into their smart object.
        if path.is_none() && self.session.is_enabled("layer.smartObjects.saveContents") {
            self.run("layer.smartObjects.saveContents", serde_json::json!({}))?;
            return Ok(serde_json::json!({"path": "smart object", "warnings": []}));
        }
        if self.pending_save.is_some() {
            return Err("A save is already running; wait for it to finish or finish cancelling".into());
        }
        if let Some(path) = path {
            return self.save_to(path);
        }
        let st = self.session.active().ok_or("no document")?;
        // Documents are named after their file ("cat.png"): suggest "cat.psd", not "cat.png.psd".
        // local-image: a photo from the Library is suggested beside its original, as
        // "<name>-Edit.psd" (Photoshop's Edit In from Lightroom).
        let suggested = st
            .path
            .clone()
            .filter(|p| photocraft_engine::file_cmds::saves_in_place(p) || tiff_options_ui::is_tiff_path(p))
            .or_else(|| develop_layer::library_original(self).map(|(_, original)| develop_layer::edit_path(&original)))
            .unwrap_or_else(|| {
                let name = st.path.as_deref().unwrap_or(&st.doc.name);
                std::path::Path::new(name).with_extension("psd").to_string_lossy().into_owned()
            });
        let doc = st.doc.id;
        self.pick_save(&suggested, move |app, path| {
            app.refocus(doc)?;
            app.save_to(path)
        })
    }

    /// [`Self::save_as`] once the path is known.
    fn save_to(&mut self, path: String) -> Result<Value, String> {
        // A TIFF asks for TIFF Options (compression, pyramid, transparency, layers); the save
        // continues from the prompt.
        if tiff_options_ui::wants_prompt(self, &path) {
            tiff_options_ui::park(self, path.clone(), None);
            return Ok(serde_json::json!({"path": path, "warnings": []}));
        }
        let (path, warnings) = self.write_document(path, &ExportSettings::default())?;
        Ok(save_worker::response(self, path, warnings))
    }

    /// Encodes the active document with `settings` and writes it to `path`. Formats that preserve
    /// the document adopt the path and saved revision; flat copies keep the working document.
    /// Returns the path and the export warnings (also shown to the user).
    pub(crate) fn write_document(&mut self, path: String, settings: &ExportSettings) -> Result<(String, Vec<String>), String> {
        if self.pending_save.is_some() {
            return Err("A save is already running; wait for it to finish or finish cancelling".into());
        }
        transform_tool::commit_for_save(self)?;
        photocraft_engine::float_cmds::drop_floating(&mut self.session).map_err(|e| e.to_string())?;
        if save_worker::enabled(self) {
            return save_worker::begin(self, path, settings);
        }
        // Save scripts may activate/close another tab. The handoff belongs to the
        // document being encoded, not whichever tab those scripts leave active.
        let mut saved_photo = develop_layer::active_photo(self);
        let mut saved_origin = develop_layer::active_origin(self);
        let st = self.session.active().ok_or("no document")?;
        let source_reset = save_worker::source_reset(self, &path, saved_origin.as_ref())?;
        if let Some(reset) = &source_reset {
            saved_origin = Some(reset.origin.clone());
            saved_photo = Some(reset.origin.photo);
        }
        if source_reset.is_some() && self.services.prepare_save.is_none() {
            return Err("Replacing a Library source requires the native source-preserving save service".into());
        }
        let preserves_document = save_worker::preserves(&st.doc, &path, settings);
        let snapshot = save_worker::reset_snapshot(st.doc.clone(), source_reset.as_ref());
        let warnings = if let Some(prepare) = &self.services.prepare_save {
            let prepared = prepare(snapshot, &path, settings, &lightcraft_sysmem::jobs::Interrupt::NONE)?;
            save_worker::check_source_reset(&self.library_save_sources, source_reset.as_ref())?;
            let preservation =
                prepared.original.as_ref().map(|bytes| self.session.prepare_source_overwrite(&path, bytes.clone())).transpose().map_err(|e| e.to_string())?;
            (prepared.write.commit)()?;
            if let Some(plan) = preservation {
                plan.publish(&mut self.session);
            }
            prepared.warnings
        } else {
            let export = self.services.export.as_ref().ok_or("no exporter configured")?;
            let (bytes, warnings) = export(&snapshot, &path, settings)?;
            let write = self.services.write.as_mut().ok_or("no writer configured")?;
            write(&path, &bytes)?;
            warnings
        };
        if let Some(saver) = self.session.active().map(|state| state.doc.id) {
            self.detach_others_from_file(&path, saver);
        }
        save_worker::acknowledge_reset(&mut self.session, source_reset.as_ref());
        if preserves_document && let Some(st) = self.session.active_mut() {
            st.path = Some(path.clone());
            st.saved_revision = st.revision;
        }
        if let Some(doc) = self.session.active().map(|st| st.doc.id) {
            disk_change_prompt::wrote(self, doc, &path, preserves_document);
        }
        self.ui.status = if preserves_document { format!("Saved {path}") } else { li_i18n::fmt(tl!("Saved a copy to {path}"), &[("path", &path)]) };
        // "Save Document" script events and File › Generate › Image Assets.
        if preserves_document
            && let Some(i) = self.session.active_index()
            && let Some(r) = photocraft_engine::automate_cmds::document_saved(&mut self.session, i)
        {
            self.ui.status = format!("Saved {path}; {} image assets in {}", r["files"].as_array().map_or(0, Vec::len), r["dir"].as_str().unwrap_or(""));
        }
        self.ui.status_error = false;
        let save_detail = self.ui.status.clone();
        let notice = notices::file_result(self, "Saved", &path, &warnings);
        notices::complete_file_result(self, Some(notice), format!("Saved {}", file_open::display_name(&path)), save_detail, false);
        // local-image: the Library picks the file up (adds it stacked on its photo, or reloads it).
        if self.host_modes {
            self.library_saves.push(develop_layer::LibrarySave {
                notice: Some(notice),
                origin: saved_origin,
                path: path.clone(),
                photo: saved_photo,
                show: false,
                overwritten: false,
                source_reset,
            });
        }
        self.sync_views();
        Ok((path, warnings))
    }

    /// Save through the control session's capability-scoped writer. No file
    /// picker or ambient writer is reachable from this path. Returns the path
    /// written and the export warnings (also shown to the user).
    pub fn save_automation(&mut self, path: Option<String>) -> Result<(String, Vec<String>), String> {
        if self.pending_save.is_some() {
            return Err("A save is already running; wait for it to finish".into());
        }
        transform_tool::commit_for_save(self)?;
        photocraft_engine::float_cmds::drop_floating(&mut self.session).map_err(|e| e.to_string())?;
        let state = self.session.active().ok_or("no document")?;
        // As File › Save: without `path` only a layered file is written back (#416).
        let target = path
            .or_else(|| state.path.clone().filter(|p| photocraft_engine::file_cmds::saves_in_place(p)))
            .ok_or("pass `path`: a save without one writes back only to the document's own PSD, PSB or .pcraft file")?;
        let root = self.services.automation_write_root.as_deref();
        let target = file_open::automation_request_path(root, &target);
        let own = file_open::automation_disk_path(root, &target);
        let export = self.services.export.as_ref().ok_or("no exporter configured")?;
        let settings = ExportSettings { read_linked_files: false, ..Default::default() };
        let (bytes, warnings) = export(&state.doc, &target, &settings)?;
        let preserves_document = save_worker::preserves(&state.doc, &target, &settings);
        let write = self.services.automation_write.as_mut().ok_or("automation write authority is not configured")?;
        write(&target, &bytes)?;
        if let Some(saver) = self.session.active().map(|state| state.doc.id) {
            // A tab opened from a separate read root is still known by its request path.
            for path in [&own, &target] {
                self.detach_others_from_file(path, saver);
            }
            if preserves_document && let Some(state) = self.session.active_mut() {
                state.path = Some(own.clone());
                state.saved_revision = state.revision;
            }
            disk_change_prompt::wrote(self, saver, &own, preserves_document);
        }
        self.ui.status = format!("Saved {target}");
        self.ui.status_error = false;
        notices::io_warnings(self, &format!("Saved {}", file_open::display_name(&target)), &warnings);
        self.sync_views();
        Ok((target, warnings))
    }

    fn drain_control(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.control_rx.take() else { return };
        while let Ok(req) = rx.try_recv() {
            let reply = req.reply.clone();
            match control::handle(self, ctx, &req) {
                control::Outcome::Done(v) => {
                    let _ = reply.send(v);
                }
                control::Outcome::AfterInput => self.input_waiters.push(reply),
                control::Outcome::AfterJob(job) => self.jobs.waiters.push((job, reply)),
                control::Outcome::Screenshot { token, path } => {
                    // Wait out egui's fade animations (~83 ms) and a few rendered frames first.
                    let settle = ctx.global_style().animation_time as f64 * 2000.0 + 60.0;
                    self.queued_screenshots.push((token, gpu_canvas::now_ms() + settle, 0));
                    self.pending_screenshots.push((token, path, reply));
                }
            }
        }
        self.control_rx = Some(rx);
    }

    fn issue_screenshots(&mut self, ctx: &egui::Context) {
        let now = gpu_canvas::now_ms();
        self.queued_screenshots.retain_mut(|(token, at, frames)| {
            *frames += 1;
            if now >= *at && *frames >= 3 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(*token)));
                false
            } else {
                true
            }
        });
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
            if let Some(i) = self.pending_screenshots.iter().position(|(t, _, _)| *t == token) {
                let (_, path, reply) = self.pending_screenshots.remove(i);
                let r = control::save_screenshot(self, &image, path.as_deref());
                let _ = reply.send(r);
            }
        }
    }
}

impl eframe::App for PhotocraftApp {
    fn on_exit(&mut self) {
        prefs_ui::cleanup_on_exit(self);
        // Stop the ComfyUI we started (a user-started one is left running).
        #[cfg(not(target_arch = "wasm32"))]
        if ai_ui::shutdown_engine() {
            log::info!("stopped the AI engine (ComfyUI) Local Image started");
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.resource_policy_tick(ctx);
        li_i18n::set_current(li_i18n::Lang::from_pref(&self.session.prefs().interface.language));
        if !self.styled {
            Self::setup_context(ctx, self.ui.theme);
            self.styled = true;
        } else {
            self.fonts_ready = true;
        }
        self.frame += 1;
        let now = ctx.input(|i| i.time);
        let dt = (now - self.last_frame_time) as f32;
        if dt > 0.0 {
            self.fps = self.fps * 0.9 + (1.0 / dt).min(240.0) * 0.1;
        }
        self.last_frame_time = now;
        self.sync_views();
        self.check_gpu(ctx);
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        if self.live_tokens.poll(ctx, self.ui.theme) {
            self.checker = None;
        }
        self.drain_control(ctx);
        native_menu::run(self, ctx);
        if self.ui.text_edit.is_some() && !self.ui.tool.is_type() {
            type_tool::commit(self);
        }
        // So does selecting another layer or document by any route.
        type_tool::end_if_left(self);
        if self.ui.pen.is_some() && self.ui.tool != state::Tool::Pen {
            vector_ui::pen_commit(self, false);
        }
        transform_tool::end_if_left(self);
        self.collect_screenshots(ctx);
        self.issue_screenshots(ctx);
        prefs_ui::tick(self, ctx);
        updates_ui::tick(self, ctx);
        monitor_status::poll(self, ctx);
        // Control requests and persisted preferences can change the language in this frame.
        crate::theme::sync_language(ctx, &self.session.prefs().interface.language);
        // A window bigger than its display (1440 × 900 on 1366 × 768) runs under the taskbar:
        // maximize it into the work area once (#315).
        work_area::fit_window(ctx);
        discard_ui::guard_window_close(self, ctx);
        // Background jobs: apply finished ones, keep frames coming, Esc cancels (before the
        // shortcuts see Esc).
        let restoration_modal = restoration_ui::is_open(self);
        restoration_ui::handle_keys(self, ctx);
        canvas::rotate_view::handle_keys(self, ctx);
        if restoration_modal {
            // Poll jobs without letting their global Escape handler steal modal input.
            jobs_ui::tick_background(self, ctx);
        } else {
            ai_remove_ui::keys(self, ctx);
            jobs_ui::tick(self, ctx);
        }
        crate::toolsets_ui::persona::frame(self, ctx);
        shortcuts::handle(self, ctx);
        crate::vector_integration::frame(self, ctx);
        let arrived: Vec<(String, Vec<u8>)> =
            self.services.inbox.as_ref().map(|q| std::mem::take(&mut *q.lock().unwrap_or_else(|e| e.into_inner()))).unwrap_or_default();
        for (name, bytes) in arrived {
            if let Err(e) = self.open_bytes(&name, &bytes) {
                self.open_failed(&name, &e);
            }
        }
        // Finder double-click / Open With / Dock drops (macOS open-documents events).
        self.drain_os_events(ctx);
        // While files are dragged over the window it gets no pointer events: keep frames coming so
        // the tab strip can follow the pointer.
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            ctx.request_repaint();
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            let at = self.services.cursor_pos.as_mut().and_then(|f| f(ctx));
            let dropped = crate::panels::swatches_panel::route_drops(self, ctx, dropped, at.or_else(|| ctx.pointer_latest_pos()));
            self.open_dropped(ctx, dropped, at);
        }
        self.place_next_dropped(ctx);
        // The control transport wakes the UI on arrival (ctx.request_repaint); only poll while a
        // screenshot is pending. (Polling every 50 ms here made idle apps render at 20 fps.)
        if !self.pending_screenshots.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        // Control requests, native menus and shortcuts in this frame may have asked for a file.
        self.poll_file_dialog(ctx);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // Native menu key equivalents become the key presses they were (see `native_menu`).
        if let Some(menu) = self.services.native_menu.as_mut() {
            menu.raw_input(raw_input);
        }
        shortcuts::clipboard_keys(ctx, ctx.text_edit_focused() || self.ui.text_edit.is_some(), raw_input);
        raw_input.events.extend(self.take_synthetic_step());
        let pen_down = self.stylus.pen_contacts.observe(&raw_input.events);
        stylus::pen_hold_is_no_right_click(ctx, pen_down);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        li_i18n::set_current(li_i18n::Lang::from_pref(&self.session.prefs().interface.language));
        // Fonts registered via set_fonts only take effect next frame; named families would panic now.
        if !self.fonts_ready {
            ctx.request_repaint();
            automation_preview::finish_input(self);
            return;
        }
        let t0 = gpu_canvas::now_ms();
        // View › Screen Mode › Full Screen Mode: only the image, on black (F or Esc returns).
        let chrome = !self.ui.view.hides_chrome();
        let panels = self.ui.view.panels_visible();
        if !chrome && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            let _ = menus::invoke(self, &ctx, "view.screenMode.standard", serde_json::json!({}));
        }
        if chrome {
            panels::title_bar(self, ui);
        }
        if panels && self.ui.panels.options_bar {
            panels::options_bar(self, ui);
        }
        if chrome && self.ui.panels.status_bar {
            panels::status_bar(self, ui);
        }
        if chrome {
            notices::panel(self, ui);
        }
        if panels && self.ui.panels.toolbar {
            panels::toolbar(self, ui);
        }
        if panels {
            panels::right_dock(self, ui);
        }
        // The filmstrip keeps pending navigation/save maintenance alive while hidden.
        filmstrip_ui::panel(self, ui);
        crate::symbols::frame(self, &ctx);
        let t = theme::Tokens::get(&ctx);
        let backdrop = if chrome { prefs_ui::pasteboard_color(self).unwrap_or(t.canvas) } else { egui::Color32::BLACK };
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(backdrop)).show(ui, |ui| {
            canvas::document_area(self, ui);
        });
        if panels {
            panels::properties_window(self, &ctx);
            panels::floating_panels(self, &ctx);
            brush_panel::window(self, &ctx);
            preset_panels::windows(self, &ctx);
        }
        ai_remove_ui::show(self, &ctx);
        restoration_ui::show(self, &ctx);
        context_bar::show(self, &ctx);
        type_panels_ui::windows(self, &ctx);
        analysis_ui::windows(self, &ctx);
        timeline_ui::windows(self, &ctx);
        workspace_ui::windows(self, &ctx);
        palette::show(self, &ctx);
        dialogs::show(self, &ctx);
        updates_ui::show(self, &ctx);
        // AI resource browsers/confirmations are children of Preferences and Restore.
        ai_ui::windows(self, &ctx);
        jobs_ui::dialog(self, &ctx);
        discard_ui::show(self, &ctx);
        tiff_options_ui::show(self, &ctx);
        overwrite_original::show(self, &ctx);
        distort_ui::show(self, &ctx);
        camera_raw_ui::show(self, &ctx);
        develop_filter_ui::show(self, &ctx);
        wide_angle_ui::show(self, &ctx);
        canvas::extra_windows(self, &ctx);
        notices::show(self, &ctx);
        gpu_status::show_fallback(self, &ctx);
        if self.titlebar_modal_drag(chrome) {
            titlebar::modal_drag_overlay(&ctx);
        }
        if self.custom_titlebar {
            titlebar::resize_zones(ui);
        }
        // A device lost while drawing this frame: switch to the CPU canvas before the next one.
        gpu_status::check(self, &ctx);
        automation_preview::finish_input(self);
        native_menu::sync(self, &ctx);
        self.perf.frame(gpu_canvas::now_ms() - t0);
        // Synthetic input is injected one press/release step per frame: keep frames coming until
        // the queue is empty, then release control replies waiting on it.
        if !self.synthetic.is_empty() {
            ctx.request_repaint();
        } else if !self.input_waiters.is_empty() {
            for w in self.input_waiters.drain(..) {
                let _ = w.send(serde_json::json!({"ok": true, "result": null}));
            }
        }
        // A menu or dialog can start a filter after `jobs_ui::tick` ran in this frame. Keep
        // polling it even when the platform would otherwise put the event loop to sleep.
        jobs_ui::keep_polling(self, &ctx);
        // Menus and buttons in this frame may have asked for a file dialog.
        self.poll_file_dialog(&ctx);
        // Last, after everything drawn this frame: a lost window device can't draw it.
        gpu_status::check_window(self, &ctx);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_dropped(f: &(dyn egui::DroppedFile + Send + Sync)) -> Result<Vec<u8>, String> {
    f.bytes()
}

/// On the web, dropped-file bytes arrive asynchronously; the web shell handles drops itself.
#[cfg(target_arch = "wasm32")]
fn read_dropped(_f: &dyn egui::DroppedFile) -> Result<Vec<u8>, String> {
    Err("drag-and-drop on the web is handled by the page; use File → Open".into())
}

impl PhotocraftApp {
    /// `params` aimed at the active layer's mask (`"target":"mask"`) when the Layers panel targets
    /// it and command `id` edits the target (adjustments, filters, fills) without naming one:
    /// ⌘I then inverts the mask, as in Photoshop (#780). A targeted alpha channel or Quick Mask
    /// mode wins, as the engine routes those itself.
    pub fn with_mask_target(&self, id: &str, params: Value) -> Value {
        if !self.ui.mask_target || !photocraft_engine::channel_cmds::follows_target(id) || params.get("target").is_some() {
            return params;
        }
        let Some(st) = self.session.active() else { return params };
        let composite = st.channel_view.target == photocraft_engine::channel_cmds::ChannelTarget::Composite && st.doc.quick_mask.is_none();
        if !composite || st.active_layer.and_then(|id| st.doc.layer(id)).is_none_or(|l| l.mask.is_none()) {
            return params;
        }
        match params {
            Value::Object(mut m) => {
                m.insert("target".into(), Value::from("mask"));
                Value::Object(m)
            }
            _ => serde_json::json!({ "target": "mask" }),
        }
    }

    /// Viewing a layer mask (#196) targets it; a vector-mask target needs a vector mask on the
    /// active layer (a shape layer's path is its content, not a mask).
    fn sync_mask_targets(&mut self) {
        let Some(st) = self.session.active() else {
            self.ui.mask_target = false;
            self.ui.vector_mask_target = false;
            return;
        };
        if st.active_layer.and_then(|id| st.doc.layer(id)).is_none_or(|layer| layer.mask.is_none()) {
            self.ui.mask_target = false;
            if self.ui.status.starts_with("Layer mask selected:") {
                self.ui.status = "Layer pixels selected".into();
            }
        }
        if photocraft_engine::mask_view_cmds::current(st).is_some() {
            self.ui.mask_target = true;
            self.ui.vector_mask_target = false;
        }
        if self.ui.vector_mask_target && !mask_thumbs_ui::has_vector_mask(st) {
            self.ui.vector_mask_target = false;
        }
    }

    fn prune_thumbs(&mut self) {
        let documents = self.session.documents();
        if self.thumb_documents.len() == documents.len()
            && self.thumb_documents.iter().zip(documents).all(|((id, snapshot), st)| *id == st.doc.id && snapshot.ptr_eq(&std::sync::Arc::downgrade(&st.doc)))
        {
            return;
        }
        // Check snapshots every sync, but walk the layer tree only after it changes. A Weak
        // tracks replacement (including undo and preserved-ID reopen) without retaining pixels.
        if !self.thumbs.is_empty() {
            let mut live = std::collections::HashSet::new();
            let mut pending: Vec<_> = documents.iter().flat_map(|st| &st.doc.layers).collect();
            while let Some(layer) = pending.pop() {
                live.insert((layer.id, mask_thumbs_ui::THUMB_LAYER));
                if layer.mask.is_some() {
                    live.insert((layer.id, mask_thumbs_ui::THUMB_MASK));
                }
                if layer.vector_mask.is_some() {
                    live.insert((layer.id, mask_thumbs_ui::THUMB_VECTOR));
                }
                if let Some(children) = layer.children() {
                    pending.extend(children);
                }
            }
            // Native files can restore IDs: retain the union across all open documents, rather
            // than deleting an ID just because one document containing it was closed.
            self.thumbs.retain(|key, _| live.contains(key));
        }
        self.thumb_documents = documents.iter().map(|st| (st.doc.id, std::sync::Arc::downgrade(&st.doc))).collect();
    }

    pub fn set_theme(&mut self, ctx: &egui::Context, kind: theme::ThemeKind) {
        self.ui.theme = kind;
        theme::apply(ctx, kind);
        self.checker = None;
    }

    /// Cached 64px thumbnail of a pixel-ish layer, laid out in document space.
    pub fn layer_thumb(&mut self, ctx: &egui::Context, doc: &Document, layer: &photocraft_doc::Layer) -> egui::TextureId {
        // Surface revisions keep unrelated edits (e.g. painting another layer) from rebuilding
        // this thumbnail, without inspecting every COW tile each frame.
        let rev = layer.surface().map_or(0, surface_fingerprint) ^ (doc.size.width as u64) << 40 ^ (doc.size.height as u64) << 20;
        let key = (layer.id, mask_thumbs_ui::THUMB_LAYER);
        if let Some((r, tex)) = self.thumbs.get(&key)
            && *r == rev
        {
            return tex.id();
        }
        let mut px = [0.0f32; 8];
        let img = thumb_image(doc, 64, |x, y| {
            let Some(s) = layer.surface() else { return [0.0; 4] };
            let n = s.channels();
            s.read_pixel(x, y, &mut px[..n]);
            photocraft_raster::to_rgba(&s.format(), &px[..n])
        });
        self.store_thumb(ctx, key, rev, img)
    }

    pub fn mask_thumb(&mut self, ctx: &egui::Context, doc: &Document, id: photocraft_doc::LayerId, mask: &photocraft_doc::LayerMask) -> egui::TextureId {
        let rev = surface_fingerprint(&mask.surface) ^ (doc.size.width as u64) << 40 ^ (doc.size.height as u64) << 20;
        let key = (id, mask_thumbs_ui::THUMB_MASK);
        if let Some((r, tex)) = self.thumbs.get(&key)
            && *r == rev
        {
            return tex.id();
        }
        let mut v = [0.0f32; 1];
        let img = thumb_image(doc, 64, |x, y| {
            mask.surface.read_pixel(x, y, &mut v);
            [v[0], v[0], v[0], 1.0]
        });
        self.store_thumb(ctx, key, rev, img)
    }

    fn store_thumb(&mut self, ctx: &egui::Context, key: (photocraft_doc::LayerId, u8), rev: u64, img: egui::ColorImage) -> egui::TextureId {
        match self.thumbs.get_mut(&key) {
            Some((r, tex)) => {
                tex.set(img, egui::TextureOptions::LINEAR);
                *r = rev;
                tex.id()
            }
            None => {
                let tex = ctx.load_texture(format!("thumb-{}-{}", key.0.0, key.1), img, egui::TextureOptions::LINEAR);
                let id = tex.id();
                self.thumbs.insert(key, (rev, tex));
                id
            }
        }
    }
}

/// Constant-time identity of a surface's pixels (including format and default pixel).
pub fn surface_fingerprint(s: &photocraft_raster::Surface) -> u64 {
    s.revision()
}

/// Square thumbnail of the canvas area, letterboxed, sampling `f(x, y)` in document space.
fn thumb_image(doc: &Document, side: usize, mut f: impl FnMut(i32, i32) -> [f32; 4]) -> egui::ColorImage {
    let (w, h) = (doc.size.width.max(1) as f32, doc.size.height.max(1) as f32);
    let scale = w.max(h) / side as f32;
    let (ox, oy) = ((side as f32 - w / scale) / 2.0, (side as f32 - h / scale) / 2.0);
    let mut px = vec![egui::Color32::TRANSPARENT; side * side];
    for ty in 0..side {
        for tx in 0..side {
            let dx = (tx as f32 - ox + 0.5) * scale;
            let dy = (ty as f32 - oy + 0.5) * scale;
            if dx < 0.0 || dy < 0.0 || dx >= w || dy >= h {
                continue;
            }
            let c = f(dx as i32, dy as i32);
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            px[ty * side + tx] = egui::Color32::from_rgba_unmultiplied(q(c[0]), q(c[1]), q(c[2]), q(c[3]));
        }
    }
    egui::ColorImage::new([side, side], px)
}

impl PhotocraftApp {
    /// Next step of queued synthetic input (automation): events up to and including the first
    /// release, so egui sees press and release in separate frames. Hosts that don't call
    /// `raw_input_hook` (offscreen harnesses) feed these to their input themselves.
    pub fn take_synthetic_step(&mut self) -> Vec<egui::Event> {
        let n = self
            .synthetic
            .iter()
            .position(|e| matches!(e, egui::Event::PointerButton { pressed: false, .. } | egui::Event::Key { pressed: false, .. }))
            .map_or(self.synthetic.len(), |i| i + 1);
        let events: Vec<_> = self.synthetic.drain(..n).collect();
        if !events.is_empty() && !self.automation_input {
            self.automation_pass_dialogs = self.ui.dialogs.clone();
            self.automation_input = true;
        }
        events
    }

    /// Install fonts, image loaders and the theme. Call from the app creator when possible so the
    /// very first frame renders; otherwise `logic` does it and the first frame is skipped.
    pub fn setup_context(ctx: &egui::Context, kind: theme::ThemeKind) {
        theme::install_fonts(ctx);
        egui_extras::install_image_loaders(ctx);
        theme::apply(ctx, kind);
        // egui's own ⌘+ / ⌘- / ⌘0 scale the whole interface; Local Image zooms the canvas instead
        // (shortcuts.rs), like Photoshop.
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
    }
}

impl PhotocraftApp {
    /// local-image: re-apply the editor's visuals (the host switches between two themes).
    pub fn restyle(&self, ctx: &egui::Context) {
        theme::apply(ctx, self.ui.theme);
    }

    /// local-image: work that goes on while the host shows another mode: finished background
    /// jobs are applied.
    fn resource_policy_tick(&self, ctx: &egui::Context) {
        lightcraft_sysmem::power::set_full_speed(self.session.prefs().performance.system.full_speed_on_battery);
        ai_ui::watch_resources(ctx);
        if let Some(gpu) = &self.gpu {
            gpu.resume_compute_after_backoff();
        }
        if lightcraft_sysmem::gpu::pressured()
            && let Some(gpu) = &self.gpu
            && let Some(budget) = gpu.memory_budget()
        {
            let reduced = lightcraft_sysmem::gpu::cache_budget(budget);
            if reduced < budget {
                gpu.set_memory_budget(reduced);
            }
        }
    }

    pub fn background_tick(&mut self, ctx: &egui::Context) {
        self.resource_policy_tick(ctx);
        if !self.styled {
            return;
        }
        jobs_ui::tick_background(self, ctx);
        prefs_ui::persist_background(self, ctx);
        updates_ui::tick(self, ctx);
        // local-image: the control channel keeps answering while another module is shown
        // (screenshots capture the whole window; `app.module` switches modules).
        self.collect_screenshots(ctx);
        self.drain_control(ctx);
        self.issue_screenshots(ctx);
        if !self.queued_screenshots.is_empty() || !self.pending_screenshots.is_empty() {
            ctx.request_repaint();
        }
        // A save or export started from another module may be waiting on its file dialog.
        self.poll_file_dialog(ctx);
    }

    /// local-image: whether any open document has unsaved changes.
    pub fn has_unsaved(&self) -> bool {
        !self.allow_close && self.session.documents().iter().any(|d| d.is_dirty())
    }

    /// Cached `Surface::content_bounds` keyed by an id and the surface's tile identity.
    pub fn cached_bounds(&mut self, key: u64, surface: &photocraft_raster::Surface) -> photocraft_geom::Rect {
        let rev = surface_fingerprint(surface);
        if let Some((r, b)) = self.bounds_cache.get(&key)
            && *r == rev
        {
            return *b;
        }
        let b = surface.content_bounds();
        if self.bounds_cache.len() > 256 {
            self.bounds_cache.clear();
        }
        self.bounds_cache.insert(key, (rev, b));
        b
    }
}

impl PhotocraftApp {
    /// Zoom of the active document's main view (screen points per document pixel).
    pub fn current_zoom(&self) -> f32 {
        self.session.active_index().and_then(|i| self.ui.views.get(i)).map_or(1.0, |v| v.zoom)
    }
}

impl PhotocraftApp {
    /// Channels panel thumbnails of the active document snapshot: the composite,
    /// each colour channel (when there is more than one), each alpha channel, then the Quick Mask.
    pub fn channel_thumbs(&mut self, ctx: &egui::Context) -> Vec<egui::TextureId> {
        let Some(st) = self.session.active() else {
            self.channel_thumbs = None;
            return Vec::new();
        };
        let (id, doc) = (st.doc.id, st.doc.clone());
        // View-only commands bump revision without changing pixels. Keeping a Weak pins allocation
        // identity against address reuse without retaining the document's pixel data.
        let snapshot = std::sync::Arc::downgrade(&doc);
        let show_color = self.session.prefs().interface.show_channels_in_color;
        if !matches!(&self.channel_thumbs, Some((d, old, in_color, _)) if *d == id && old.ptr_eq(&snapshot) && *in_color == show_color) {
            let comp = photocraft_compose::thumbnail(&doc, 56);
            let (w, h) = (comp.width as usize, comp.height as usize);
            let side = w.max(h);
            let make = |f: &dyn Fn(&[u8]) -> egui::Color32, name: &str| {
                let mut px = vec![egui::Color32::TRANSPARENT; side * side];
                let (ox, oy) = ((side - w) / 2, (side - h) / 2);
                for y in 0..h {
                    for x in 0..w {
                        let o = (y * w + x) * 4;
                        px[(y + oy) * side + x + ox] = f(&comp.pixels[o..o + 4]);
                    }
                }
                ctx.load_texture(format!("chan-{name}"), egui::ColorImage::new([side, side], px), egui::TextureOptions::LINEAR)
            };
            let fmt = doc.pixel_format();
            let colors = fmt.mode.color_channels();
            let mut texs = vec![make(&|p| egui::Color32::from_rgb(p[0], p[1], p[2]), "composite")];
            if colors > 1 {
                for k in 0..colors {
                    let cmyk = fmt.mode == photocraft_doc::ColorMode::Cmyk;
                    texs.push(make(
                        &|p| {
                            let rgba = [p[0], p[1], p[2], 255].map(|v| f32::from(v) / 255.0);
                            let x = photocraft_raster::from_rgba(&fmt, rgba)[k];
                            let g = if cmyk { 1.0 - x } else { x };
                            channel_view::thumb_tint(fmt.mode, k, (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8, show_color)
                        },
                        &format!("c{k}"),
                    ));
                }
            }
            // Alpha channels and the Quick Mask, sampled at thumbnail resolution.
            let (dw, dh) = (doc.size.width.max(1) as f32, doc.size.height.max(1) as f32);
            for (i, ch) in doc.channels.iter().chain(doc.quick_mask.as_ref()).enumerate() {
                let mut px = vec![egui::Color32::TRANSPARENT; side * side];
                let (ox, oy) = ((side - w) / 2, (side - h) / 2);
                for y in 0..h {
                    for x in 0..w {
                        let sx = ((x as f32 + 0.5) * dw / w as f32) as i32;
                        let sy = ((y as f32 + 0.5) * dh / h as f32) as i32;
                        let v = ch.surface.sample_channel(sx, sy, 0);
                        px[(y + oy) * side + x + ox] = egui::Color32::from_gray((v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                    }
                }
                texs.push(ctx.load_texture(format!("chan-a{i}"), egui::ColorImage::new([side, side], px), egui::TextureOptions::LINEAR));
            }
            self.channel_thumbs = Some((id, snapshot, show_color, texs));
        }
        self.channel_thumbs.as_ref().map(|(_, _, _, t)| t.iter().map(|t| t.id()).collect()).unwrap_or_default()
    }
}

fn clip_signature(w: u32, h: u32, px: &[u8]) -> u64 {
    let mut sig = (w as u64) << 32 | h as u64;
    for b in px.iter().step_by(997) {
        sig = sig.rotate_left(5) ^ *b as u64;
    }
    sig
}

impl PhotocraftApp {
    /// Mirror the session clipboard onto the OS clipboard (RGBA8).
    fn export_os_clipboard(&mut self) {
        let (Some(set), Some(clip)) = (self.services.clipboard_set_image.as_mut(), self.session.clipboard.as_ref()) else { return };
        let b = clip.bounds;
        if b.is_empty() {
            return;
        }
        let mut px = vec![[0u8; 4]; b.width() as usize * b.height() as usize];
        let surface = match clip.srgb() {
            Ok(surface) => surface,
            Err(error) => {
                self.ui.status = format!("Copied inside Local Image; OS clipboard export failed: {error}");
                self.ui.status_error = true;
                return;
            }
        };
        surface.read_rgba8_into(b, &mut px);
        let bytes: Vec<u8> = px.into_iter().flatten().collect();
        if set(b.width(), b.height(), &bytes).is_ok() {
            self.os_clip_sig = Some(clip_signature(b.width(), b.height(), &bytes));
        }
    }

    /// If the OS clipboard holds an image that isn't the one we put there, make it the session
    /// clipboard (so ⌘V pastes screenshots and images copied in other apps, like Photoshop).
    /// Returns true when a new external image was imported.
    fn paste_files(&mut self, id: &str, params: serde_json::Value, files: Vec<String>) -> Result<serde_json::Value, String> {
        // A paste requested with no document means "create a document", even
        // if another file is opened before this asynchronous decode completes.
        let command = if self.session.active().is_none() { "file.newFromClipboard" } else { id }.to_string();
        let ask_colour = !self.automation_input;
        let clipboard_before = clipboard_ui::clipboard(&self.session);
        let lock = self.session.active().is_some() && id != "file.newFromClipboard";
        let started = self
            .session
            .start_job(
                "clipboard.import",
                serde_json::json!({}),
                "Paste",
                lock,
                move |ctx| {
                    // The first file that failed to read or decode explains an empty result.
                    let mut failure = None;
                    for path in files.into_iter().take(256) {
                        ctx.check()?;
                        let file = std::path::Path::new(&path);
                        let note = |e: &dyn std::fmt::Display| format!("Couldn't paste {}: {e}", file_open::display_name(&path));
                        let bytes = match photocraft_format::read_file(file) {
                            Ok(bytes) => bytes,
                            Err(e) => {
                                failure.get_or_insert_with(|| note(&e));
                                continue;
                            }
                        };
                        if photocraft_codecs::detect(&bytes) == Some(photocraft_codecs::Format::Tga)
                            && !file.extension().is_some_and(|e| e.eq_ignore_ascii_case("tga"))
                        {
                            continue;
                        }
                        let imported = match photocraft_io::import(&path, &bytes) {
                            Ok(imported) => imported,
                            Err(e) => {
                                failure.get_or_insert_with(|| note(&e));
                                continue;
                            }
                        };
                        ctx.check()?;
                        return photocraft_engine::edit_cmds::Clip::from_document_checked(&imported.document, || Ok(ctx.check()?));
                    }
                    Err(photocraft_engine::EngineError::Other(failure.unwrap_or_else(|| "The copied files contain no readable image".into())))
                },
                move |session, clip| {
                    if clipboard_ui::clipboard(session) != clipboard_before {
                        return Err(photocraft_engine::EngineError::Other("The clipboard changed while the file was loading; paste again".into()));
                    }
                    session.clipboard = Some(clip);
                    if ask_colour && let Some(fields) = clipboard_ui::request(session, &command, &params) {
                        return Ok(serde_json::json!({"clipboardPrompt":fields}));
                    }
                    session.execute(&command, params)
                },
            )
            .map_err(|e| e.to_string())?;
        Ok(match started {
            photocraft_engine::jobs::Started::Done(v) => match v.get("clipboardPrompt") {
                Some(fields) => clipboard_ui::open(self, fields.clone()),
                None => v,
            },
            photocraft_engine::jobs::Started::Job(job) => {
                self.jobs.last_started = Some(job);
                serde_json::json!({"job":job.0,"pending":true})
            }
        })
    }
    pub(crate) fn import_os_clipboard(&mut self) -> bool {
        let Some(get) = self.services.clipboard_get_image.as_mut() else { return false };
        let Some((w, h, bytes)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(get)).ok().flatten() else { return false };
        let length = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
        if w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32 || length.is_none_or(|n| n > 128 << 20 || n != bytes.len()) {
            return false;
        }
        let sig = clip_signature(w, h, &bytes);
        if self.os_clip_sig == Some(sig) && self.session.clipboard.is_some() {
            return false;
        }
        let r = photocraft_geom::Rect::new(0, 0, w as i32, h as i32);
        let mut surface = photocraft_raster::Surface::from_interleaved(photocraft_color::PixelFormat::RGBA8, r, &bytes);
        surface.prune();
        self.session.clipboard = Some(photocraft_engine::edit_cmds::Clip::new(surface, r));
        self.os_clip_sig = Some(sig);
        self.clip_external = true;
        true
    }
}

#[cfg(test)]
mod tool_icon_sheet;

#[cfg(test)]
mod tool_icon_tests;

#[cfg(test)]
mod input_tests;

#[cfg(test)]
mod pencil_tests;

#[cfg(test)]
mod transform_undo_tests;

#[cfg(test)]
mod move_auto_select_tests;

#[cfg(test)]
mod canvas_test_support;

#[cfg(test)]
mod marquee_tests;

#[cfg(test)]
mod stamp_tests;

#[cfg(test)]
mod polygon_lasso_tests;

#[cfg(test)]
mod clipboard_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn copied_file_paste_decodes_on_a_cancellable_job() {
        let path = std::env::temp_dir().join(format!("li-clipboard-worker-{}.ppm", std::process::id()));
        std::fs::write(&path, b"P6\n1 1\n255\n\xff\0\0").unwrap();
        let text = path.to_string_lossy().to_string();
        let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_files: Some(Box::new(move || vec![text.clone()])), ..Default::default() });
        app.session.execute("file.new", serde_json::json!({"width":16,"height":16})).unwrap();
        let before = app.session.active().unwrap().doc.layer_count();
        let value = app.run("edit.paste", serde_json::json!({})).unwrap();
        assert_eq!(value["pending"], true);
        assert_eq!(app.session.active().unwrap().doc.layer_count(), before);
        let id = photocraft_engine::jobs::JobId(value["job"].as_u64().unwrap());
        app.session.cancel_job(id);
        app.session.join_cancelled_jobs();
        assert_eq!(app.session.active().unwrap().doc.layer_count(), before);
        let value = app.run("edit.paste", serde_json::json!({})).unwrap();
        app.session.wait_job(photocraft_engine::jobs::JobId(value["job"].as_u64().unwrap())).unwrap();
        assert_eq!(app.session.active().unwrap().doc.layer_count(), before + 1);
        assert!(app.session.undo());
        assert_eq!(app.session.active().unwrap().doc.layer_count(), before);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn os_clipboard_bridge() {
        let os: OsClip = Arc::default();
        let (a, b) = (os.clone(), os.clone());
        let services = Services {
            clipboard_set_image: Some(Box::new(move |w: u32, h: u32, px: &[u8]| {
                *a.lock().unwrap() = Some((w, h, px.to_vec()));
                Ok(())
            })),
            clipboard_get_image: Some(Box::new(move || b.lock().unwrap().clone())),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(Session::new(), services);
        app.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
        app.sync_views();
        app.run("select.rect", serde_json::json!({"x": 0, "y": 0, "width": 8, "height": 4})).unwrap();
        app.run("edit.copy", serde_json::json!({})).unwrap();
        let (w, h, px) = os.lock().unwrap().clone().unwrap();
        assert_eq!((w, h, px.len()), (8, 4, 8 * 4 * 4));
        // Our own image comes back unchanged (no re-import, keeps the original position).
        assert!(!app.import_os_clipboard());
        // Another app puts a 3×2 red image on the clipboard: ⌘V pastes it.
        *os.lock().unwrap() = Some((3, 2, [255u8, 0, 0, 255].repeat(6)));
        app.run("edit.paste", serde_json::json!({})).unwrap();
        let st = app.session.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        assert_eq!(surf.content_bounds().width(), 3);
    }

    type OsClip = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

    /// An app whose OS clipboard is `os`, counting every read in `reads`.
    fn app_with_os_clipboard(os: &OsClip, reads: &Arc<std::sync::atomic::AtomicUsize>) -> PhotocraftApp {
        let (b, n) = (os.clone(), reads.clone());
        let get = move || {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            b.lock().unwrap().clone()
        };
        let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_image: Some(Box::new(get)), ..Default::default() });
        app.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
        app.sync_views();
        app
    }

    /// Paste is enabled from the clipboard service alone (no read); the explicit paste imports
    /// the OS image, once, and centres it in the view like Photoshop does for foreign clipboard
    /// content.
    #[test]
    fn external_clipboard_enables_and_centres_paste() {
        let (os, reads) = (OsClip::default(), Arc::default());
        let mut app = app_with_os_clipboard(&os, &reads);
        *os.lock().unwrap() = Some((4, 4, [255u8, 0, 0, 255].repeat(16)));
        assert!(app.session.clipboard.is_none());
        assert!(crate::menus::is_enabled(&app, "edit.paste"));
        assert!(crate::menus::is_enabled(&app, "edit.pasteSpecial.pasteInPlace"));
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0, "enablement never reads the clipboard");
        app.ui.views[0].center = [40.0, 20.0];
        let r = crate::menus::invoke(&mut app, &egui::Context::default(), "edit.paste", serde_json::json!({})).unwrap();
        assert_eq!(r["offset"], serde_json::json!([38, 18]), "external image is centred in the view: {r}");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1, "one read per explicit paste");
        // Without a clipboard service Paste greys until something is copied in the app.
        let mut plain = PhotocraftApp::new(Session::new(), Services::default());
        plain.session.execute("file.new", serde_json::json!({"width": 8, "height": 8})).unwrap();
        assert!(!crate::menus::is_enabled(&plain, "edit.paste"));
    }

    /// #368: an image copied in another app opens as a document of its own, from File › New
    /// from Clipboard or from Paste with nothing open.
    #[test]
    fn os_clipboard_image_becomes_a_new_document() {
        let (os, reads) = (OsClip::default(), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let (b, n) = (os.clone(), Arc::clone(&reads));
        let get = move || {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            b.lock().unwrap().clone()
        };
        let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_image: Some(Box::new(get)), ..Default::default() });
        let ctx = egui::Context::default();
        // Listed right after File › New…, enabled without reading the clipboard.
        let items = crate::menus::menu_items(&app);
        let at = items.iter().position(|i| i.id == "file.new").unwrap();
        assert_eq!(items[at + 1].id, "file.newFromClipboard");
        assert!(items[at + 1].enabled && crate::menus::is_enabled(&app, "edit.paste"));
        assert!(!crate::menus::is_enabled(&app, "edit.pasteSpecial.pasteInPlace"), "Paste in Place needs a document");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
        // An empty clipboard is a quiet no-op.
        let r = crate::menus::invoke(&mut app, &ctx, "file.newFromClipboard", serde_json::json!({})).unwrap();
        assert_eq!(r["pasted"], serde_json::json!(false));
        assert!(app.session.documents().is_empty() && !app.ui.status_error);
        // Paste with nothing open makes the document.
        *os.lock().unwrap() = Some((5, 3, [0u8, 0, 255, 255].repeat(15)));
        crate::menus::invoke(&mut app, &ctx, "edit.paste", serde_json::json!({})).unwrap();
        let d = &app.session.active().unwrap().doc;
        assert_eq!((d.size.width, d.size.height, d.layers.len()), (5, 3, 1));
        assert_eq!(app.ui.views.len(), 1, "the new document has a view");
        // New from Clipboard with a document open adds another.
        crate::menus::invoke(&mut app, &ctx, "file.newFromClipboard", serde_json::json!({})).unwrap();
        assert_eq!(app.session.documents().len(), 2);
    }

    #[test]
    fn pasting_an_empty_or_non_image_os_clipboard_is_a_quiet_no_op() {
        let (os, reads) = (OsClip::default(), Arc::default());
        let mut app = app_with_os_clipboard(&os, &reads);
        let layers = app.session.active().unwrap().doc.layers.len();
        let r = crate::menus::invoke(&mut app, &egui::Context::default(), "edit.paste", serde_json::json!({})).unwrap();
        assert_eq!(r["pasted"], serde_json::json!(false));
        assert_eq!(app.run("edit.pasteSpecial.pasteInPlace", serde_json::json!({})).unwrap()["pasted"], serde_json::json!(false));
        assert_eq!(app.session.active().unwrap().doc.layers.len(), layers);
        assert!(!app.ui.status_error && !app.ui.status.is_empty());
    }

    #[test]
    fn idle_frames_never_read_the_os_clipboard() {
        let (os, reads) = (OsClip::default(), Arc::<std::sync::atomic::AtomicUsize>::default());
        *os.lock().unwrap() = Some((4, 4, [255u8, 0, 0, 255].repeat(16)));
        let (b, n) = (os.clone(), reads.clone());
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(move |cc| {
            PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
            let get = move || {
                n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                b.lock().unwrap().clone()
            };
            let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_image: Some(Box::new(get)), ..Default::default() });
            app.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
            app
        });
        for _ in 0..20 {
            h.step();
        }
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0, "the OS clipboard is read only on an explicit paste");
        assert!(h.state().session.clipboard.is_none());
    }
}

#[path = "vector_packages/frame_compose.rs"]
pub mod frame_compose;

#[path = "vector_packages/brushes.rs"]
pub mod vector_brush;

#[path = "vector_packages/envelope.rs"]
pub mod envelope;

#[path = "vector_packages/path_commands.rs"]
pub mod object_path;

#[path = "vector_packages/isolation.rs"]
pub mod isolation;
#[path = "vector_packages/live_paint.rs"]
pub mod live_paint;
#[path = "vector_packages/view_modes.rs"]
pub mod view_modes;

#[path = "vector_packages/styles_panel.rs"]
pub mod graphic_styles;
#[path = "vector_packages/eyedropper.rs"]
pub mod vector_eyedropper;

#[path = "vector_packages/distort_tools.rs"]
pub mod distort_tools;
#[path = "vector_packages/transform_tools.rs"]
pub mod vector_transform_tools;

#[path = "vector_packages/measure.rs"]
pub mod measure;

#[path = "vector_packages/path_effects.rs"]
pub mod path_effects;

#[path = "vector_packages/mesh.rs"]
pub mod mesh;

#[path = "vector_packages/fill_stroke_proxy.rs"]
pub mod fill_stroke_proxy;

pub mod shared_tools;
pub mod vector_packages;

#[path = "vector_packages/constructive.rs"]
pub mod constructive;

#[path = "vector_packages/pdf_import.rs"]
pub mod pdf_import;
pub mod pdf_raster;

pub mod vector_integration;

#[cfg(test)]
pub(crate) mod gpu_test_support;

#[cfg(test)]
mod hotfix_critical_tests;

#[cfg(test)]
mod bugfix_save_tests;

#[cfg(test)]
mod deferred_colour_tests;

#[cfg(test)]
mod panel_visibility_tests;

#[cfg(test)]
mod reasons_ux_tests;

#[cfg(test)]
mod widget_tests;
