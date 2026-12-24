//! The Photocraft engine façade: open documents, history, and the command registry.
//!
//! Every user-visible action is a command with a stable id (Photoshop-style, such as
//! `layer.newAdjustmentLayer.invert`) and JSON parameters. Every frontend goes through the same
//! [`Session::execute`] entry point: the egui UI, the CLI, the remote-control channel and the MCP
//! server. This is what makes the UI swappable and the app fully scriptable.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![expect(clippy::allow_attributes_without_reason, clippy::let_underscore_must_use, clippy::map_err_ignore, reason = "baseline 2026-10-25: unreviewed")]
#![cfg_attr(test, expect(clippy::unused_result_ok, reason = "baseline 2026-10-25: unreviewed"))]

pub mod actions_cmds;
pub mod adjust_cmds;
pub mod adjust_params;
// local-image: Local Image AI commands (ComfyUI via li-ai).
pub mod ai_cmds;
pub mod align_cmds;
mod allocation;
pub mod analysis_cmds;
pub mod artboard_cmds;
pub mod automate_cmds;
pub mod batch;
pub mod batch_io;
pub mod brush_cmds;
pub mod brush_key_cmds;
pub mod brush_preset_cmds;
pub mod build_info;
// local-image: Edit › Transform › Cage.
pub mod cage_cmds;
mod canvas_geom;
pub mod channel_cmds;
pub mod color_cmds;
pub mod comps_cmds;
pub mod cutout_cmds;
pub mod develop_filter_cmds;
pub mod develop_layer_cmds;
pub mod display_color;
pub mod distort_cmds;
pub mod edit_cmds;
pub mod edit_menu_cmds;
pub mod eraser_cmds;
pub mod extra_cmds;
pub mod file_cmds;
pub mod fill_cmds;
pub mod fill_key_cmds;
pub mod filters;
pub mod filters_ext;
pub mod float_cmds;
mod frame_cmds;
pub mod frequency_separation_cmds;
pub mod fx_view_cmds;
pub mod gallery_cmds;
pub mod gradient_fill_cmds;
pub mod group_view_cmds;
pub mod history_cmds;
pub mod image_cmds;
pub mod inspect;
pub mod jobs;
pub mod layer_copy_cmds;
pub mod layer_menu_cmds;
pub mod layer_multi_cmds;
pub mod layer_nav_cmds;
pub mod layer_style;
pub mod lens_cmds;
pub mod linear_light;
pub mod magnetic_cmds;
pub mod mask_view_cmds;
pub mod mode_cmds;
pub mod multichannel_cmds;
pub mod notes_cmds;
pub mod paint_cmds;
mod path_edit_cmds;
pub mod pathops_cmds;
pub mod pattern_cmds;
pub mod perspective_crop_cmds;
pub mod photo_cmds;
pub mod pick_cmds;
mod pixels;
pub mod plugin_cmds;
pub mod prefs;
pub mod preset_import_cmds;
pub mod preset_store;
pub mod presets;
pub mod print_cmds;
pub mod proof_sim;
// local-image: the Red Eye tool.
pub mod redeye_cmds;
pub mod render_cmds;
pub mod retouch_cmds;
// local-image: Edit › Paste Special › Paste Seamless.
pub mod seamless_cmds;
// local-image: learned subject segmentation.
pub mod seg;
pub mod select_extra_cmds;
pub mod selection_cmds;
pub mod slice_cmds;
pub mod smart_cmds;
pub mod smartselect_cmds;
pub mod snap;
pub mod stamp_cmds;
pub mod symmetry_cmds;
mod timeline_cmds;
pub mod toolsets;
pub mod transform_cmds;
mod trap_cmds;
pub mod type_caret_cmds;
pub mod type_cmds;
pub mod type_extra_cmds;
pub mod type_spell_cmds;
pub mod type_styles_cmds;
mod variables_cmds;
pub mod vector_api;
pub mod vector_cmds;
pub mod vector_packages;
pub mod vectorize_cmds;
mod video_cmds;
pub mod vp_cmds;
pub mod warp_cmds;
pub mod web_cmds;
mod wia_cmds;

use std::sync::Arc;

use photocraft_doc::{Document, LayerId};
use photocraft_ops::{History, LayerTarget};
use serde_json::Value;

pub use commands::{CommandSpec, command_specs};
pub use photocraft_doc as doc;
pub use photocraft_paint as paint;
pub use photocraft_paint::BrushSettings;

pub mod cmd;

pub use cmd as commands;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    #[error("command `{0}` is not available right now: {1}")]
    Disabled(String, String),
    #[error("invalid parameters for `{cmd}`: {msg}")]
    BadParams { cmd: String, msg: String },
    #[error("no active document")]
    NoDocument,
    #[error("no such layer {0:?}")]
    NoLayer(LayerId),
    #[error("{0}")]
    Other(String),
    /// A background job was cancelled (see [`jobs`]); nothing changed.
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, EngineError>;

impl From<photocraft_raster::AllocationError> for EngineError {
    fn from(error: photocraft_raster::AllocationError) -> Self {
        Self::Other(format!("not enough memory for this operation ({error}); the document was not changed"))
    }
}

impl From<photocraft_compose::RenderBandsError<EngineError>> for EngineError {
    fn from(error: photocraft_compose::RenderBandsError<EngineError>) -> Self {
        match error {
            photocraft_compose::RenderBandsError::Allocation(error) => error.into(),
            photocraft_compose::RenderBandsError::Sink(error) => error,
        }
    }
}

/// The pixels of a raster layer (typically one a command just created), as an error instead
/// of a panic if the layer has none.
pub(crate) fn pixels_mut(l: &mut photocraft_doc::Layer) -> Result<&mut photocraft_raster::Surface> {
    let id = l.id;
    l.surface_mut().ok_or_else(|| EngineError::Other(format!("layer {id:?} has no pixels")))
}

/// The active document's active layer, for `enabled` predicates.
pub(crate) fn active_layer_of(s: &Session) -> std::result::Result<&photocraft_doc::Layer, String> {
    let d = s.active().ok_or("no document open")?;
    d.active_layer.and_then(|id| d.doc.layer(id)).ok_or_else(|| "no active layer".into())
}

/// Per-document editing state.
#[derive(Clone, Debug)]
pub struct DocState {
    pub vector_selection: vector_packages::selection::Memory,
    pub vector_selection_scope: vector_packages::selection::Scope,
    pub vector_isolation: vector_packages::isolation::State,
    pub vector_view: vector_packages::isolation::ViewState,
    pub doc: Arc<Document>,
    pub history: History,
    /// The primary ("key") layer: what single-layer commands act on. Always a member of
    /// `selected_layers` when set.
    pub active_layer: Option<LayerId>,
    /// Every selected layer in the Layers panel (⌘/⇧-click), in selection order. Like
    /// `active_layer`, selecting is not a history step, but undo and redo restore the layers each
    /// state targeted when it was created; see [`DocState::selected_layers`].
    pub selected_layers: Vec<LayerId>,
    /// Anchor of ⇧-click range selection (the last plainly or ⌘-clicked layer).
    pub layer_anchor: Option<LayerId>,
    pub path: Option<String>,
    /// Increments on every change; UIs re-render when it moves.
    pub revision: u64,
    pub saved_revision: u64,
    /// Area changed by the latest revision (None = assume everything changed).
    pub last_damage: Option<photocraft_geom::Rect>,
    /// Coalescing key of the latest history step (see [`Session::execute`]'s `coalesce` param).
    pub coalesce: Option<String>,
    /// Channels panel: targeted channel and eye toggles (view state, not history).
    pub channel_view: channel_cmds::ChannelView,
    /// Select › Isolate Layers: the Layers panel lists only these layers (empty = off; view state).
    pub isolated_layers: Vec<LayerId>,
    /// Painting symmetry axis made from the selected path (tool state, not document pixels).
    pub symmetry_path: Option<symmetry_cmds::SymmetryAxis>,
    /// local-image: History panel snapshots (view state; not saved with the file).
    pub snapshots: Vec<history_cmds::Snapshot>,
    /// The document as opened: the History Brush's default source, kept when the history drops
    /// its opening state.
    pub(crate) opened: Arc<Document>,
    /// Layers panel: layers whose effects list is collapsed under their row (the fx triangle;
    /// view state, not history). Effects lists start open.
    pub fx_collapsed: Vec<LayerId>,
    /// ⌥-click on a layer's eye (`layer.showOnly`): the layer shown alone and every layer's
    /// visibility before, so the next ⌥-click restores it (view state, not history).
    pub show_only: Option<(LayerId, Vec<(LayerId, bool)>)>,
    /// A floating selection (`select.float`): the cut piece and where it floats, until dropped
    /// (view state: the document is unchanged until `select.drop`).
    pub floating: Option<float_cmds::Floating>,
}

/// The documents that outlive the history's states: the one as opened and the History panel
/// snapshots.
pub(crate) fn kept_documents<'a>(opened: &'a Document, snapshots: &'a [history_cmds::Snapshot]) -> Vec<&'a Document> {
    std::iter::once(opened).chain(snapshots.iter().map(|s| &*s.doc)).collect()
}

impl DocState {
    /// Trim the history to its budget, counting the allocations only the document as opened and
    /// the History panel snapshots hold against it too. Returns how many states were dropped.
    pub fn trim_history(&mut self) -> usize {
        self.history.trim_with(&self.doc, &kept_documents(&self.opened, &self.snapshots))
    }

    /// Backing bytes of the document, those only its history holds and those only the document as
    /// opened and its History panel snapshots hold.
    pub fn memory_bytes(&self) -> usize {
        let kept = kept_documents(&self.opened, &self.snapshots);
        self.history.pixel_bytes(&self.doc).saturating_add(self.history.extra_bytes(&self.doc, &kept))
    }

    pub fn new(doc: Document, path: Option<String>) -> Self {
        let doc = Arc::new(doc);
        let active_layer = doc.top_layer();
        let mut history = History::default();
        history.set_current_layers(LayerTarget { active: active_layer, selected: active_layer.into_iter().collect() });
        Self {
            vector_selection: Default::default(),
            vector_selection_scope: Default::default(),
            vector_isolation: Default::default(),
            vector_view: Default::default(),
            opened: doc.clone(),
            doc,
            history,
            active_layer,
            selected_layers: active_layer.into_iter().collect(),
            layer_anchor: active_layer,
            path,
            revision: 1,
            saved_revision: 1,
            last_damage: None,
            coalesce: None,
            channel_view: Default::default(),
            isolated_layers: Vec::new(),
            symmetry_path: None,
            snapshots: Vec::new(),
            fx_collapsed: Vec::new(),
            show_only: None,
            floating: None,
        }
    }
    /// The selected layers in bottom-to-top document order, always including the active layer.
    /// Robust against stale state: ids no longer in the document are skipped, and if the active
    /// layer was changed without updating the set, the selection is just the active layer.
    pub fn selected_layers(&self) -> Vec<LayerId> {
        let Some(active) = self.active_layer else { return Vec::new() };
        let set: &[LayerId] = if self.selected_layers.contains(&active) { &self.selected_layers } else { std::slice::from_ref(&active) };
        let members = (set.len() > 8).then(|| set.iter().copied().collect::<std::collections::HashSet<_>>());
        fn collect(layers: &[photocraft_doc::Layer], set: &[LayerId], members: Option<&std::collections::HashSet<LayerId>>, out: &mut Vec<LayerId>) {
            for layer in layers {
                if members.map_or_else(|| set.contains(&layer.id), |ids| ids.contains(&layer.id)) {
                    out.push(layer.id);
                }
                if let Some(children) = layer.children() {
                    collect(children, set, members, out);
                }
            }
        }
        let mut out = Vec::with_capacity(set.len());
        collect(&self.doc.layers, set, members.as_ref(), &mut out);
        out
    }
    pub fn is_layer_selected(&self, id: LayerId) -> bool {
        self.active_layer == Some(id) || (self.active_layer.is_some_and(|a| self.selected_layers.contains(&a)) && self.selected_layers.contains(&id))
    }
    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision || crate::float_cmds::floating(self).is_some_and(|f| f.offset != (0, 0))
    }
    /// The targeted layers, as history stores them with each state.
    fn layer_target(&self) -> LayerTarget {
        LayerTarget { active: self.active_layer, selected: self.selected_layers.clone() }
    }
}

/// App-wide tool state that commands read (foreground colour, brush…).
#[derive(Clone, Debug)]
pub struct ToolState {
    pub foreground: [f32; 4],
    pub background: [f32; 4],
    pub brush: photocraft_paint::BrushSettings,
    /// Brush presets (built-ins plus user presets; see `brush.presets.*`).
    pub presets: Vec<photocraft_paint::BrushPreset>,
    /// Bumped whenever `presets` changes ([`Session::brush_presets_changed`]); the preset store
    /// syncs when it moves.
    pub presets_rev: u64,
    /// Mixer Brush paint carried between strokes.
    pub mixer: photocraft_paint::mixer::MixerState,
    /// The coalescing key of the running `tools.setBrush` gesture and the brush before it, so the
    /// gesture journals as one call ([`brush_cmds::coalesce_journal`]).
    pub brush_gesture: Option<(String, photocraft_paint::BrushSettings)>,
}

impl Default for ToolState {
    fn default() -> Self {
        Self {
            foreground: [0.0, 0.0, 0.0, 1.0],
            background: [1.0, 1.0, 1.0, 1.0],
            // Photoshop's Brush tool starts at 10 % Smoothing.
            brush: photocraft_paint::BrushSettings {
                smoothing: photocraft_paint::brush::Smoothing { amount: 0.1, ..Default::default() },
                ..Default::default()
            },
            presets: photocraft_paint::presets::builtin(),
            presets_rev: 0,
            mixer: Default::default(),
            brush_gesture: None,
        }
    }
}

/// Effects and blending options copied between layers.
#[derive(Clone, Debug)]
pub struct CopiedStyle {
    pub effects: photocraft_doc::Effects,
    pub blend: photocraft_color::BlendMode,
    pub fill: f32,
    pub blend_if: photocraft_doc::BlendIf,
    pub excluded_channels: u32,
    pub mode: photocraft_color::ColorMode,
    /// The patterns the effects use; pasting adds the ones the target document lacks.
    pub patterns: Vec<photocraft_doc::Pattern>,
}

#[derive(Default)]
pub struct Session {
    /// Captured insertion policy for the active vector drawing gesture; never persisted.
    pub vector_insertion: Option<vector_integration::Insertion>,
    docs: Vec<DocState>,
    active: Option<usize>,
    pub tools: ToolState,
    /// Log of executed commands (for action recording and debugging).
    pub journal: Vec<(String, Value)>,
    /// Coalescing key of the command being executed.
    coalesce_request: Option<String>,
    /// Pixels copied with Edit › Copy / Cut (shared by all documents, like Photoshop).
    pub clipboard: Option<edit_cmds::Clip>,
    /// Copied effects, blend mode, fill opacity, Blend If and channel restrictions.
    pub style_clipboard: Option<CopiedStyle>,
    /// Shape path context menu: copied vector fill and stroke styles.
    pub path_fill_clipboard: Option<photocraft_doc::Fill>,
    pub path_stroke_clipboard: Option<photocraft_doc::ShapeStroke>,
    /// Colour management: proofing state, monitor profile, display transforms.
    pub color: color_cmds::ColorState,
    /// Open Edit Contents documents and the smart objects they update.
    pub smart_links: Vec<smart_cmds::SmartLink>,
    /// Type › Save Default Type Styles: character and paragraph style new type layers start from.
    pub type_defaults: Option<(photocraft_doc::text::CharStyle, photocraft_doc::text::ParagraphStyle)>,
    /// Quick Mask Options (colour, opacity, colour indicates) used when entering Quick Mask.
    pub quick_mask_options: channel_cmds::QuickMaskOptions,
    /// Colour channel the running command may change (a single colour channel is targeted).
    color_restrict: Option<usize>,
    /// Edit › Preferences, keyboard shortcuts, menu and toolbar customisation (see `prefs`).
    pub prefs: prefs::PrefsStore,
    /// Edit menu state: Fade source, custom shape library (see `edit_menu_cmds`).
    pub edit_state: edit_menu_cmds::EditState,
    /// The pattern library (Window › Patterns; see `pattern.*`).
    pub patterns: pattern_cmds::PatternLibrary,
    /// Image › Analysis: Measurement Log and Select Data Points (see `analysis_cmds`).
    pub analysis: analysis_cmds::AnalysisState,
    /// Window › Gradients, Patterns (groups), Styles, Shapes, Tool Presets and Clone Source.
    pub presets: presets::PresetState,
    /// File menu state: Lock Slices, Image Assets, last Print / Save for Web settings, script
    /// event log (see `automate_cmds`).
    pub file_menu: automate_cmds::FileMenuState,
    /// Persistent brush preset store (desktop only; `None` keeps presets session-only, as in
    /// headless and test sessions). See `preset_store`. The same store holds the Actions list.
    pub preset_store: Option<preset_store::PresetStore>,
    /// Window › Actions. The list persists with the preset store when one is attached.
    pub actions: actions_cmds::ActionState,
    /// Gate for every command the session runs, including the ones a command runs on its own
    /// behalf and `actions.play` steps. Untrusted sessions (MCP, the control channel) install
    /// the same check a top-level request sees. `None` runs everything, which is what a local
    /// UI and `local-image-cli run` do.
    pub authorize: Option<fn(&str, &serde_json::Value) -> Result<()>>,
    /// Background jobs (see [`jobs`]).
    jobs: jobs::Jobs,
    /// A finished live stroke for the next `paint.stroke` / `paint.pencil` (see
    /// [`Session::prepare_live_commit`]), and how many commits reused one.
    live_commit: Option<brush_cmds::LiveStroke>,
    live_commits_reused: u64,
}

/// Move item `i` of `v` to position `to`, clamped to the end. Returns where it went; `None` when
/// `i` is out of range.
pub fn move_item<T>(v: &mut Vec<T>, i: usize, to: usize) -> Option<usize> {
    if i >= v.len() {
        return None;
    }
    let x = v.remove(i);
    let to = to.min(v.len());
    v.insert(to, x);
    Some(to)
}

impl Session {
    pub fn new() -> Self {
        vector_integration::initialize();
        Self::default()
    }

    /// Hand the live stroke the canvas showed while it was drawn to the `paint.stroke` /
    /// `paint.pencil` that commits it: when that command's document, target, brush, params and
    /// points are exactly the ones the live stroke rendered, it takes the live stroke's pixels
    /// instead of rendering the whole stroke again (the pixels are the same: a stroke renders
    /// identically however its points are chunked). Anything else and the command renders as
    /// usual. History, the journal and the damage rect are the same either way.
    pub fn prepare_live_commit(&mut self, live: brush_cmds::LiveStroke) {
        self.live_commit = Some(live);
    }

    /// Drop a live stroke [`Session::prepare_live_commit`] handed over that no command took.
    pub fn discard_live_commit(&mut self) {
        self.live_commit = None;
    }

    /// Stroke commits that reused their live stroke's pixels (see
    /// [`Session::prepare_live_commit`]).
    pub fn live_commits_reused(&self) -> u64 {
        self.live_commits_reused
    }

    pub fn documents(&self) -> &[DocState] {
        &self.docs
    }
    pub fn active_index(&self) -> Option<usize> {
        self.active
    }
    pub fn active(&self) -> Option<&DocState> {
        self.active.and_then(|i| self.docs.get(i))
    }
    pub fn active_mut(&mut self) -> Option<&mut DocState> {
        self.active.and_then(|i| self.docs.get_mut(i))
    }
    pub fn set_active(&mut self, index: usize) -> bool {
        if index < self.docs.len() {
            self.active = Some(index);
            true
        } else {
            false
        }
    }

    /// Move the document at `from` to tab position `to` (clamped to the last), keeping the active
    /// document active. Returns its new index; `None` when `from` is out of range.
    pub fn move_document(&mut self, from: usize, to: usize) -> Option<usize> {
        let active = self.active().map(|d| d.doc.id);
        let to = move_item(&mut self.docs, from, to)?;
        self.active = active.and_then(|id| self.docs.iter().position(|d| d.doc.id == id));
        Some(to)
    }

    /// Add a document (from File → New, an import, etc.) and make it active.
    /// Preserve its identity unless an open document or a picked clone source already owns it.
    /// Identity-dependent callers must read the admitted document at the returned index.
    pub fn add_document(&mut self, mut doc: Document, path: Option<String>) -> usize {
        vector_integration::initialize();
        // Persisted IDs can overlap the allocator, so check every replacement too. A saved copy
        // can carry a closed clone source's ID: it gets another, so that source stays closed.
        while self.docs.iter().any(|st| st.doc.id == doc.id) || self.presets.clone.slots.iter().any(|slot| slot.document == Some(doc.id)) {
            doc.id = photocraft_doc::DocId::fresh();
        }
        let mut st = DocState::new(doc, path);
        st.history.max_states = self.prefs.get().performance.history_states.max(1) as usize;
        st.history.max_bytes = self.prefs.get().performance.history_limit_bytes(lightcraft_sysmem::profile());
        self.docs.push(st);
        let i = self.docs.len() - 1;
        self.active = Some(i);
        i
    }

    /// [`Self::add_document`] for a result that exists nowhere on disk (a merge, a copy, an
    /// enhanced image): it starts unsaved, so closing it asks first and autosave keeps it.
    pub(crate) fn add_unsaved_document(&mut self, doc: Document) -> usize {
        let i = self.add_document(doc, None);
        self.docs[i].saved_revision = 0;
        i
    }

    /// Closes the document at `index`; None if there is none. Edited Edit Contents that can't
    /// update their smart object refuse the close with that error and stay open.
    pub fn close(&mut self, index: usize) -> Result<Option<DocState>> {
        self.close_with_discard(index, false)
    }

    /// An explicit Don't Save decision must not publish a Smart Object child's edits. Without it,
    /// edited Edit Contents that can't update their smart object refuse the close and stay open.
    pub fn close_with_discard(&mut self, index: usize, discard: bool) -> Result<Option<DocState>> {
        if index >= self.docs.len() {
            return Ok(None);
        }
        smart_cmds::on_close(self, index, discard)?;
        if let Some(id) = self.docs.get(index).map(|d| d.doc.id) {
            self.cancel_jobs_on(id);
        }
        let d = self.docs.remove(index);
        self.active = if self.docs.is_empty() { None } else { Some(index.min(self.docs.len() - 1)) };
        Ok(Some(d))
    }

    /// Run a command by id with JSON params. Returns a JSON result.
    ///
    /// Any command accepts an optional `"coalesce": "<key>"` param: consecutive edits with the same
    /// key (and no other edit, undo or redo in between) share one history step, like Photoshop's
    /// single "Edit Type Layer" step for a whole typing session or one step per slider drag.
    ///
    /// Runs synchronously, including job-capable commands (see [`jobs`]; [`Session::start`] runs
    /// those in the background).
    pub fn execute(&mut self, id: &str, params: Value) -> Result<Value> {
        vector_integration::initialize();
        match self.dispatch(id, params, false)? {
            jobs::Started::Done(v) => Ok(v),
            // Not reached: inline dispatch never starts a job. Waiting is still correct.
            jobs::Started::Job(j) => self.wait_job(j),
        }
    }

    /// Is the command currently runnable? (drives menu enablement)
    pub fn is_enabled(&self, id: &str) -> bool {
        self.is_enabled_with(id, &Value::Null)
    }

    /// [`Self::is_enabled`] for a call with `params`: their `"target"` can enable a command, as a
    /// targeted layer mask enables Image › Adjustments › Invert on an adjustment layer (#780).
    pub fn is_enabled_with(&self, id: &str, params: &Value) -> bool {
        self.disabled_reason_with(id, params).is_none()
    }

    /// Why the command can't run now (None = it can): its own precondition, or a background job
    /// running on the active document.
    pub fn disabled_reason(&self, id: &str) -> Option<String> {
        self.disabled_reason_with(id, &Value::Null)
    }

    /// [`Self::disabled_reason`] for a call with `params`.
    pub fn disabled_reason_with(&self, id: &str, params: &Value) -> Option<String> {
        let Some(s) = commands::find(id) else { return Some(format!("unknown command `{id}`")) };
        self.precondition(s, &channel_cmds::inject_target(self, id, params.clone())).err().or_else(|| self.job_conflict(id, s.journal))
    }

    /// The command's own precondition for a call with `params` (their target filled in).
    fn precondition(&self, spec: &commands::CommandSpec, params: &Value) -> std::result::Result<(), String> {
        if matches!(spec.id, "layer.vectorize" | "layer.vectorize.preview") {
            return vectorize_cmds::enabled_with(self, params);
        }
        if spec.id == "channel.split" {
            return channel_cmds::split_enabled(self, params);
        }
        if spec.id == adjust_cmds::HUE_SATURATION_ID {
            return adjust_cmds::hue_saturation_enabled_with(self, params);
        }
        channel_cmds::mask_target_enabled(self, spec.id, params).unwrap_or_else(|| (spec.enabled)(self))
    }

    /// Apply an undoable edit to the active document.
    pub fn edit<R>(&mut self, label: &str, f: impl FnOnce(&mut Document, &mut Option<LayerId>) -> Result<R>) -> Result<R> {
        // Every mutation path (transforms, warps, linked-file refresh) re-renders smart objects
        // through here; the session's gate must reach the stored filters those renders run.
        let _authorization = jobs::AuthorizationScope::enter(self.authorize);
        let restrict = self.color_restrict;
        let st = self.active_mut().ok_or(EngineError::NoDocument)?;
        let before = st.doc.clone();
        let mut doc = (*before).clone();
        let mut active = st.active_layer;
        let r = f(&mut doc, &mut active)?;
        if let (Some(k), Some(id)) = (restrict, active) {
            channel_cmds::restrict_to_color(&before, &mut doc, id, k);
        }
        vector_integration::maintain_metadata(&mut doc)?;
        let damage = layer_multi_cmds::step_damage(&before, &doc);
        // Preserve the current non-editing selection as the undo target.
        st.history.set_current_layers(st.layer_target());
        st.doc = Arc::new(doc);
        st.active_layer = active;
        fix_selection(st);
        channel_cmds::fix_view(st);
        let key = self.coalesce_request.clone();
        let st = self.active_mut().ok_or(EngineError::NoDocument)?;
        let layers = st.layer_target();
        if key.is_none() || st.coalesce != key || !st.history.can_undo() {
            st.history.record(label, before, layers);
            st.trim_history();
        } else {
            st.history.set_current_layers(layers);
        }
        st.coalesce = key;
        st.revision += 1;
        st.last_damage = damage;
        Ok(r)
    }

    /// Replace the active document's active layer without creating a history step.
    pub fn select_layer(&mut self, id: LayerId) -> Result<()> {
        let st = self.active_mut().ok_or(EngineError::NoDocument)?;
        if st.doc.layer(id).is_none() {
            return Err(EngineError::NoLayer(id));
        }
        st.active_layer = Some(id);
        st.selected_layers = vec![id];
        st.layer_anchor = Some(id);
        // Selecting a layer is not an edit: keep a clean document clean.
        let clean = st.saved_revision == st.revision;
        st.revision += 1;
        if clean {
            st.saved_revision = st.revision;
        }
        st.last_damage = Some(photocraft_geom::Rect::EMPTY);
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        // A background job is computing from the current state: it must not move under it.
        if self.active_job().is_some() {
            return false;
        }
        let Some(st) = self.active_mut() else { return false };
        st.coalesce = None;
        match st.history.undo(st.doc.clone()) {
            Some((d, layers)) => {
                st.doc = d;
                restore_target(st, layers);
                st.revision += 1;
                st.last_damage = None;
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        if self.active_job().is_some() {
            return false;
        }
        let Some(st) = self.active_mut() else { return false };
        st.coalesce = None;
        match st.history.redo(st.doc.clone()) {
            Some((d, layers)) => {
                st.doc = d;
                restore_target(st, layers);
                st.revision += 1;
                st.last_damage = None;
                true
            }
            None => false,
        }
    }
}

/// Undo / redo: target the layers the restored state targeted, as far as they still exist.
fn restore_target(st: &mut DocState, layers: LayerTarget) {
    if layers.active.is_none() && layers.selected.is_empty() {
        st.active_layer = None;
        st.layer_anchor = None;
        fix_selection(st);
        channel_cmds::fix_view(st);
        return;
    }
    if layers.active.is_some_and(|id| st.doc.layer(id).is_some()) {
        st.active_layer = layers.active;
        st.selected_layers = layers.selected;
    }
    fix_active(st);
}

fn fix_active(st: &mut DocState) {
    if st.active_layer.is_none_or(|id| st.doc.layer(id).is_none()) {
        st.active_layer = st.doc.top_layer();
    }
    fix_selection(st);
    channel_cmds::fix_view(st);
}

/// Keep the layer selection valid after the document or the active layer changed: drop deleted
/// layers, and collapse to the active layer when a command made a non-member active. The Layers
/// panel's isolation drops deleted layers too, so it ends when its last isolated layer went.
pub(crate) fn fix_selection(st: &mut DocState) {
    st.isolated_layers.retain(|id| st.doc.layer(*id).is_some());
    let Some(active) = st.active_layer else {
        st.selected_layers.clear();
        return;
    };
    if !st.selected_layers.contains(&active) {
        st.selected_layers = vec![active];
    } else {
        let live: std::collections::HashSet<LayerId> = st.doc.walk().into_iter().map(|(_, _, l)| l.id).collect();
        st.selected_layers.retain(|id| live.contains(id));
        let mut seen = std::collections::HashSet::new();
        st.selected_layers.retain(|id| seen.insert(*id));
    }
    if st.layer_anchor.is_some_and(|a| !st.selected_layers.contains(&a)) {
        st.layer_anchor = Some(active);
    }
}

#[cfg(test)]
mod tests;

pub mod vector_toolbar_layout;

pub mod shared_tools;

pub mod vector_integration;

#[cfg(test)]
mod gpu_test_support;

#[cfg(test)]
mod dense_budget_tests;

#[cfg(test)]
mod vector_live_editability_tests;

#[cfg(test)]
mod layer_command_tests;
