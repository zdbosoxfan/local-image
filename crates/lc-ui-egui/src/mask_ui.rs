//! The Masking panel's UI state (`UiState::mask`): the tool in hand and what it adds to, the brush
//! mode, the overlay state to restore when the tool goes down, retries of model-made shapes, and
//! the hooks the panel, the photo and the model status share ([`take_tool`], [`put_down`],
//! [`overlay_on_landed`], [`overlay_off_for_look`]); the person a People part is of while one is
//! picked ([`Choosing`]); and the app's side of model-made shapes: landed and failed runs,
//! retries, the Landscape find, and the models they need.

use li_seg::landscape::{Class, Offer};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{MaskOp, MaskShape};
use lightcraft_geom::Point;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::LightcraftApp;
use crate::panels::masking::add::AddTo;

/// Automatic retries of a model-made shape before its row shows it failed for good.
pub const MASK_TRIES: u8 = 3;

/// A mask tool that can be in hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    None,
    Brush,
    Linear,
    Radial,
    Object,
    SkyPick,
    ColorPick,
    /// The people outlined on the photo: a click picks the one a People part is of.
    Person,
}

impl Tool {
    const NAMES: [(Tool, &'static str); 8] = [
        (Tool::None, ""),
        (Tool::Brush, "brush"),
        (Tool::Linear, "linear"),
        (Tool::Radial, "radial"),
        (Tool::Object, "object"),
        (Tool::SkyPick, "skyPick"),
        (Tool::ColorPick, "colorRange"),
        (Tool::Person, "person"),
    ];

    /// The tool's name in `UiState::tool`.
    pub fn as_str(self) -> &'static str {
        Self::NAMES.iter().find(|(t, _)| *t == self).map_or("", |(_, name)| name)
    }

    /// The mask tool `UiState::tool` names (`None` for another tool, or none).
    pub fn of(name: &str) -> Tool {
        Self::NAMES.iter().find(|(_, n)| *n == name).map_or(Tool::None, |(t, _)| *t)
    }
}

/// What the brush does: add to the mask, subtract from the shapes above its component, or erase
/// its own strokes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BrushMode {
    #[default]
    Add,
    Subtract,
    Erase,
}

// Settings written before the three modes hold `brushErase: true|false`.
impl<'de> Deserialize<'de> for BrushMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Erase(bool),
            Mode(String),
        }
        Ok(match Stored::deserialize(d)? {
            Stored::Erase(true) => BrushMode::Erase,
            Stored::Erase(false) => BrushMode::Add,
            Stored::Mode(m) => match m.as_str() {
                "subtract" => BrushMode::Subtract,
                "erase" => BrushMode::Erase,
                _ => BrushMode::Add,
            },
        })
    }
}

/// A tool in hand on the photo.
#[derive(Clone, Debug, PartialEq)]
pub struct Placing {
    pub tool: Tool,
    pub mask: u32,
    /// The shape being added to (Object, Pick Sky); `None` until it exists.
    pub component: Option<usize>,
    /// Where the pointer went down (normalized).
    pub press: Option<Point>,
    /// The press travelled far enough to be a box.
    pub boxed: bool,
    /// The brush's Add strokes make and paint an Intersect brush (Add Shape › Brush on Intersect).
    pub intersect: bool,
}

/// What picking a person makes.
#[derive(Clone, Debug, PartialEq)]
pub enum PersonFor {
    /// A new People part of `phrase`, into mask `mask` by `op` (`None`: a new mask).
    Part { phrase: String, mask: Option<u32>, op: MaskOp },
    /// The person of People component `comp` of mask `mask`.
    Component { mask: u32, comp: usize },
}

/// A person to be picked on photo `photo`, as Greycard's chooser has it: `ask` holds the people
/// there (`None` while they are being found).
#[derive(Clone, Debug, PartialEq)]
pub struct Choosing {
    pub photo: PhotoId,
    pub of: PersonFor,
    pub ask: Option<lightcraft_engine::quickseg::PeopleAsk>,
}

/// A model-made shape whose run failed, known by its photo, mask and the shape itself, so it
/// follows its component when others are deleted, duplicated or moved.
#[derive(Clone, Debug, PartialEq)]
pub struct Tried {
    pub photo: PhotoId,
    pub mask: u32,
    pub shape: MaskShape,
    /// Automatic retries made since the first failure.
    pub tries: u8,
    /// Failed for good: its row offers a retry.
    pub failed: bool,
}

impl Tried {
    fn of(&self, photo: PhotoId, mask: u32, shape: &MaskShape) -> bool {
        (self.photo, self.mask) == (photo, mask) && self.shape == *shape
    }
}

/// "Use this person on all N pictures", offered under People component `comp` of mask `mask` on
/// `photo` once a person was picked for it after a paste or a sync; `count` counts `photo` too.
#[derive(Clone, Debug, PartialEq)]
pub struct UseOnAll {
    pub photo: PhotoId,
    pub mask: u32,
    pub comp: usize,
    pub count: usize,
}

/// The Landscape find an Add Shape menu (or Continue in the model dialog) started on a photo.
#[derive(Clone, Debug)]
pub struct LandscapeFind {
    pub photo: PhotoId,
    /// Where the class chosen goes: where Landscape was chosen, in a menu or before the download.
    pub(crate) to: AddTo,
    /// What it found, the largest first; `None` while it runs.
    pub offers: Option<Vec<Offer>>,
    /// Asked open until the offers' submenu shows (a menu opened this frame shows it from the next).
    pub open: bool,
    /// The last pass an Add Shape menu drew the Landscape row on (`None`: started by Continue in
    /// the model dialog, and the Masking panel's Add Shape menu has not shown it yet): a find
    /// whose menu closed is let go.
    pub seen: Option<u64>,
    /// The mask New Mask made for what Continue found for a new mask: let go with no class
    /// chosen, it is taken back.
    pub made: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MaskUi {
    #[serde(skip)]
    pub placing: Option<Placing>,
    /// The op of the next shape added (Add / Subtract / Intersect).
    #[serde(skip)]
    pub next_op: MaskOp,
    #[serde(alias = "brushErase")]
    pub brush_mode: BrushMode,
    /// A mask New Mask made and nothing changed since.
    #[serde(skip)]
    pub fresh_mask: Option<u32>,
    #[serde(skip)]
    pub chosen_component: Option<usize>,
    /// The photo and mask `chosen_component` was chosen on.
    #[serde(skip)]
    pub chosen_for: Option<(PhotoId, u32)>,
    /// The list row under the pointer: the overlay shows its mask.
    #[serde(skip)]
    pub hover_mask: Option<u32>,
    /// The pointer is on that row's dot: no hover overlay.
    #[serde(skip)]
    pub hover_dot: bool,
    /// The overlay state to restore when the tool in hand goes down.
    #[serde(skip)]
    pub overlay_kept: Option<bool>,
    /// Model-made shapes whose runs failed.
    #[serde(skip)]
    pub tried: Vec<Tried>,
    /// A People part waiting for its person.
    #[serde(skip)]
    pub choosing: Option<Choosing>,
    #[serde(skip)]
    pub use_on_all: Option<UseOnAll>,
    #[serde(skip)]
    pub landscape: Option<LandscapeFind>,
    pub list_folded: bool,
}

impl MaskUi {
    /// The failed run kept for `shape` in mask `mask` on `photo`.
    pub fn tried(&self, photo: PhotoId, mask: u32, shape: &MaskShape) -> Option<&Tried> {
        self.tried.iter().find(|t| t.of(photo, mask, shape))
    }

    pub fn forget_tried(&mut self, photo: PhotoId, mask: u32, shape: &MaskShape) {
        self.tried.retain(|t| !t.of(photo, mask, shape));
    }
}

/// Put `tool` in hand on component `component` of mask `mask`: the overlay turns on, and its
/// state is kept to restore when the tool goes down.
pub fn take_tool(app: &mut LightcraftApp, tool: Tool, mask: u32, component: Option<usize>) {
    let kept = app.ui.mask.placing.as_ref().and(app.ui.mask.overlay_kept).unwrap_or(app.ui.mask_overlay);
    app.ui.mask.overlay_kept = Some(kept);
    app.ui.mask_overlay = true;
    app.ui.mask.placing = Some(Placing { tool, mask, component, press: None, boxed: false, intersect: false });
    app.ui.tool = tool.as_str().to_string();
}

/// Put the tool in hand down: the overlay goes back to how it was, and a person waited for is let
/// go. Nothing it placed is taken back; Esc's `mask_tools::tool_down` does that.
pub fn put_down(app: &mut LightcraftApp) {
    app.ui.mask.choosing = None;
    let Some(placing) = app.ui.mask.placing.take() else { return };
    if let Some(kept) = app.ui.mask.overlay_kept.take() {
        app.ui.mask_overlay = kept;
    }
    if Tool::of(&app.ui.tool) == placing.tool {
        app.ui.tool.clear();
    }
}

/// The chosen component belongs to the mask it was chosen on: once another mask or photo is
/// chosen (in any panel, or by a command), none is chosen until one is.
pub fn follow_chosen_mask(app: &mut LightcraftApp) {
    let now = app.session.active().zip(app.session.active_mask);
    if app.ui.mask.chosen_for != now {
        app.ui.mask.chosen_component = None;
        app.ui.mask.chosen_for = now;
    }
}

/// Whether a mask tool is in hand, or a person is waited for: Esc, Enter, another panel, mask or
/// component put it down with `tool_down`.
pub fn held(app: &LightcraftApp) -> bool {
    Tool::of(&app.ui.tool) != Tool::None || app.ui.mask.choosing.is_some()
}

/// A model-made shape the user asked for has its selection: show it.
pub fn overlay_on_landed(app: &mut LightcraftApp) {
    if app.ui.mask.placing.is_none() {
        app.ui.mask_overlay = true;
    }
}

/// A slider of the mask's look moved: hide the overlay so the look shows (a tool in hand keeps
/// it, and restores the state it kept).
pub fn overlay_off_for_look(app: &mut LightcraftApp) {
    if app.ui.mask.placing.is_some() {
        app.ui.mask.overlay_kept = Some(false);
    } else {
        app.ui.mask_overlay = false;
    }
}

impl LightcraftApp {
    /// Model-made mask shapes whose run ended: the overlay shows a selection the user asked for,
    /// the status line says how it went, and a failed run waits for a retry (at most
    /// [`MASK_TRIES`], then its row offers one).
    pub fn ai_masks_ran(
        &mut self,
        ctx: &egui::Context,
        landed: Vec<lightcraft_engine::quickseg::Landed>,
        failed: Vec<lightcraft_engine::quickseg::Failed>,
    ) {
        let active = self.session.active();
        for l in landed {
            // (the shape that ran has its selection now: a failure kept for it is no longer in the mask)
            if let Some(d) = self.session.develop_of(l.photo) {
                let shapes: Vec<&MaskShape> = d.masks.iter().filter(|m| m.id == l.mask).flat_map(|m| &m.components).map(|c| &c.shape).collect();
                self.ui.mask.tried.retain(|t| (t.photo, t.mask) != (l.photo, l.mask) || shapes.contains(&&t.shape));
            }
            if let Some(ask) = l.ask.filter(|_| Some(l.photo) == active) {
                crate::panels::masking::people::asked(self, ctx, l.mask, l.comp, ask);
                continue;
            }
            if !l.asked || Some(l.photo) != active {
                continue;
            }
            let text = if l.empty {
                li_i18n::library::t("No {name} found in this photo.").replace("{name}", &l.name.to_lowercase())
            } else {
                overlay_on_landed(self);
                // (the CPU is the fallback: said as slower)
                let found = match l.provider.as_deref() {
                    Some("CPU") => "{name} found on {provider} in {secs} s (on CPU, slower)",
                    _ => "{name} found on {provider} in {secs} s",
                };
                match (&l.provider, l.secs) {
                    (Some(provider), Some(secs)) => {
                        li_i18n::library::t(found).replace("{name}", &l.name).replace("{provider}", provider).replace("{secs}", &format!("{secs:.1}"))
                    }
                    _ => li_i18n::library::t("{name} found.").replace("{name}", &l.name),
                }
            };
            crate::panels::ai_status::say(self, ctx, text, if l.empty { 6.0 } else { 2.0 });
        }
        for f in failed {
            // retried on the next change to the photo's settings, not on one made before it failed
            if Some(f.photo) == active {
                self.ai_status.seen = self.session.develop_of(f.photo);
            }
            let d = self.session.develop_of(f.photo).unwrap_or_default();
            let Some(shape) = d.masks.iter().find(|m| m.id == f.mask).and_then(|m| m.components.get(f.comp)).map(|c| &c.shape) else { continue };
            match self.ui.mask.tried.iter_mut().find(|t| t.of(f.photo, f.mask, shape)) {
                Some(t) if t.tries >= MASK_TRIES => t.failed = true,
                Some(_) => {}
                // the first failure is said once; the retries are quiet
                None => {
                    self.ui.mask.tried.push(Tried { photo: f.photo, mask: f.mask, shape: shape.clone(), tries: 0, failed: false });
                    let text = li_i18n::library::t("Mask: {message}").replace("{message}", &f.message);
                    crate::panels::ai_status::tell_failed(self, ctx, text, 6.0);
                }
            }
        }
    }

    /// Ask again for the active photo's shapes whose model run failed, once its settings changed
    /// (one retry each time, at most [`MASK_TRIES`]). Another photo's are forgotten.
    pub(crate) fn retry_failed_masks(&mut self, ctx: &egui::Context) {
        let Some(id) = self.session.active() else { return };
        self.ui.mask.tried.retain(|t| t.photo == id);
        let settings = self.session.develop_of(id);
        let changed = !matches!((&self.ai_status.seen, &settings), (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b));
        self.ai_status.seen = settings;
        let running = self.session.enhance.running_for(id).any(|j| j.kind == lightcraft_engine::enhance::JobKind::Masks);
        if !changed || running {
            return;
        }
        let d = self.ai_status.seen.clone().unwrap_or_default();
        let due: Vec<(u32, MaskShape, Option<usize>)> = self
            .ui
            .mask
            .tried
            .iter()
            .filter(|t| t.tries < MASK_TRIES && !t.failed)
            .map(|t| {
                (t.mask, t.shape.clone(), d.masks.iter().find(|m| m.id == t.mask).and_then(|m| m.components.iter().position(|c| c.shape == t.shape)))
            })
            .collect();
        for (mask, shape, comp) in due {
            if comp.is_some_and(|k| self.run("mask.retry", serde_json::json!({"id": mask, "component": k})).is_ok()) {
                if let Some(t) = self.ui.mask.tried.iter_mut().find(|t| t.of(id, mask, &shape)) {
                    t.tries += 1;
                }
            } else {
                // the shape is gone, or has its selection now
                self.ui.mask.forget_tried(id, mask, &shape);
            }
        }
        self.make_declined_masks(ctx);
    }

    /// The active photo's shapes added without their model (Not Now) are made once it is there
    /// (one whose run failed since is the retries' to ask for). One refused has failed for good:
    /// the status line says why, and its row offers a retry.
    pub(crate) fn make_declined_masks(&mut self, ctx: &egui::Context) {
        let Some(id) = self.session.active() else { return };
        let Some(d) = self.session.develop_of(id) else { return };
        let mut due = Vec::new();
        for m in &d.masks {
            for (k, c) in m.components.iter().enumerate() {
                let kind = lightcraft_develop::kind_of(&c.shape).id;
                if lightcraft_engine::quickseg::declined(&c.shape)
                    && self.ui.mask.tried(id, m.id, &c.shape).is_none()
                    && self.missing_model(kind).is_none()
                {
                    due.push((m.id, k, c.shape.clone()));
                }
            }
        }
        for (mask, k, shape) in due {
            if let Err(e) = self.run("mask.retry", serde_json::json!({"id": mask, "component": k})) {
                self.ui.mask.tried.push(Tried { photo: id, mask, shape, tries: MASK_TRIES, failed: true });
                crate::panels::ai_status::tell_failed(self, ctx, li_i18n::library::t("Mask: {message}").replace("{message}", &e), 6.0);
            }
        }
    }

    /// Find what the Landscape menu offers on the active photo, for a class to go `to` (`seen`: the
    /// pass the menu that asked was drawn on): at once when this look was found before, else when
    /// [`LightcraftApp::landscape_poll`] has the offer.
    pub(crate) fn find_landscape(&mut self, to: AddTo, seen: Option<u64>) -> Result<(), String> {
        let photo = self.session.active().ok_or("no active photo")?;
        let r = self.run("mask.landscape.find", serde_json::json!({}))?;
        let offers = r["offers"].as_array().map(|list| list.iter().filter_map(offer_of).collect());
        self.ui.mask.landscape = Some(LandscapeFind { photo, to, offers, open: true, seen, made: None });
        Ok(())
    }

    /// Each frame, after the AI jobs were polled: the find's offer lands (`offers`); a find whose
    /// menu closed, that ended without an offer (it failed or was stopped) or is of another photo
    /// is let go, with the mask made for it; when nothing was found the status line says so and
    /// no menu opens. What a find Continue started found opens in the Masking panel's Add Shape
    /// menu; for a new mask, New Mask first makes the mask, and the class chosen is its first shape.
    pub fn landscape_poll(&mut self, ctx: &egui::Context, offers: Option<lightcraft_engine::quickseg::Offers>) {
        let Some(f) = self.ui.mask.landscape.as_mut() else { return };
        if f.offers.is_none()
            && let Some(o) = offers.filter(|o| o.photo == f.photo)
        {
            f.offers = Some(o.offers);
        }
        let f = f.clone();
        let closed = f.seen.is_some_and(|seen| seen + 1 < ctx.cumulative_pass_nr());
        // (a job that ended keeps its result until it is taken, which a slider drag holds back)
        let ended = f.offers.is_none()
            && !self.session.enhance.jobs().iter().any(|j| j.photo == f.photo && j.kind == lightcraft_engine::enhance::JobKind::Masks);
        let shown = Some(f.photo) == self.session.active();
        if closed || ended || !shown {
            self.ui.mask.landscape = None;
            if let Some(id) = f.made.filter(|id| self.ui.mask.fresh_mask == Some(*id)) {
                self.ui.mask.fresh_mask = None;
                let _ = self.run("mask.discardFresh", serde_json::json!({"id": id, "photo": f.photo}));
            }
        } else if f.offers.as_ref().is_some_and(Vec::is_empty) {
            self.ui.mask.landscape = None;
            egui::Popup::close_all(ctx);
            let text = li_i18n::library::t("No water, foliage, mountain, building or sky found in this photo.");
            crate::panels::ai_status::tell(self, ctx, text, 6.0);
        } else if f.offers.is_some()
            && f.seen.is_none()
            && f.to == AddTo::NewMask
            && self.ui.right == crate::state::RightPanel::Masking
            && !self.ui.fullscreen
        {
            let made = crate::panels::masking::list::empty_mask(self, ctx);
            match self.ui.mask.landscape.as_mut() {
                Some(f) if made.is_some() => {
                    f.to = AddTo::Mask(MaskOp::Add);
                    f.made = made;
                }
                _ => self.ui.mask.landscape = None,
            }
        }
    }

    /// What `ai.model.status` says of on-device model `model` (`Null` when it is unknown).
    pub fn model_status(&mut self, model: &str) -> serde_json::Value {
        self.session.execute("ai.model.status", &serde_json::json!({"model": model})).map(|r| r["models"][0].clone()).unwrap_or_default()
    }

    /// The model shapes of `kind` need that isn't on this computer (a custom model counts as
    /// there), if any.
    pub fn missing_model(&self, kind: &str) -> Option<&'static li_seg::ModelSpec> {
        let required = lightcraft_develop::mask_kind::kind(kind)?.models.required;
        let group = li_seg::Group::ALL.into_iter().filter(|g| required.contains(&g.key())).find(|g| self.session.cpu_estimate(*g).is_none())?;
        Some(match (group, self.session.quick_seg_dir.as_deref()) {
            (li_seg::Group::Subject, Some(dir)) => li_seg::subject::spec_for(dir),
            _ => group.official(),
        })
    }

    /// Before a shape of `kind` is made (`op`: new|add|subtract|intersect; `None` when nothing is
    /// made afterwards, as for Pick Object): true when its model is missing, and the dialog
    /// offering it is open instead, to make the shape afterwards.
    pub fn model_gate(&mut self, kind: &str, op: Option<&str>) -> bool {
        let Some(spec) = self.missing_model(kind) else { return false };
        self.offer_model_download(spec.id, op.map(|op| (kind, op)));
        true
    }

    /// Add shape `p` (its kind and parameters) by `op`: a new mask ("new"), else a component of
    /// the chosen mask combined by it (add|subtract|intersect).
    pub(crate) fn add_by_op(&mut self, mut p: Value, op: &str) -> Result<Value, String> {
        if op == "new" {
            return self.run("mask.add", p);
        }
        p["op"] = serde_json::json!(op);
        self.run("mask.addComponent", p)
    }

    /// Make the shape the model dialog held back (`op`: new|add|subtract|intersect): a shape
    /// made at once is added, an Object selection starts, Landscape starts its find, and a People
    /// `part` finds its person. Refused, with the reason, when the model would take too long on
    /// the CPU.
    pub fn make_held_shape(&mut self, kind: &str, op: &str, part: Option<&str>) -> Result<Value, String> {
        let Some(k) = lightcraft_develop::mask_kind::kind(kind) else { return Ok(Value::Null) };
        let groups = li_seg::Group::ALL.into_iter().filter(|g| k.models.required.contains(&g.key()));
        if let Some(e) = groups.filter_map(|g| self.session.cpu_estimate(g)).find(|e| !e.allowed()) {
            return Err(e.label());
        }
        if kind == "object" {
            return crate::panels::masking::begin_object(self, op);
        }
        let to = AddTo::named(op)?;
        // what it finds opens in the Masking panel's Add Shape menu, wherever Landscape was asked for
        if kind == "landscape" {
            self.find_landscape(to, None)?;
            self.ui.right = crate::state::RightPanel::Masking;
            self.ui.view = crate::state::ViewMode::Detail;
            self.ui.fullscreen = false;
            if let AddTo::Mask(op) = to {
                self.ui.mask.next_op = op;
            }
            return Ok(Value::Null);
        }
        if let Some(phrase) = part.filter(|_| kind == "people") {
            let (mask, op) = match to {
                AddTo::NewMask => (None, MaskOp::Add),
                AddTo::Mask(op) => (self.session.active_mask, op),
            };
            return crate::panels::masking::people::part(self, phrase, mask, op).map(|()| Value::Null);
        }
        match k.making {
            lightcraft_develop::mask_kind::Making::AtOnce => self.add_by_op(serde_json::json!({"kind": kind}), op),
            _ => Ok(Value::Null),
        }
    }
}

/// One offer in `mask.landscape.find`'s reply.
fn offer_of(o: &Value) -> Option<Offer> {
    Some(Offer { class: Class::of_key(o["class"].as_str()?)?, share: o["share"].as_f64()? as f32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_map_to_the_tool_names() {
        for (tool, name) in Tool::NAMES {
            assert_eq!((tool.as_str(), Tool::of(name)), (name, tool));
        }
        assert_eq!(Tool::of("wbPicker"), Tool::None);
    }

    /// Settings written with the two-mode brush load into the three modes.
    #[test]
    fn the_brush_mode_reads_the_old_erase_switch() {
        let read = |json: &str| serde_json::from_str::<MaskUi>(json).unwrap().brush_mode;
        assert_eq!(read(r#"{"brushErase": true}"#), BrushMode::Erase);
        assert_eq!(read(r#"{"brushErase": false}"#), BrushMode::Add);
        assert_eq!(read(r#"{"brushMode": "subtract"}"#), BrushMode::Subtract);
        let ui = MaskUi { brush_mode: BrushMode::Erase, ..Default::default() };
        assert_eq!(serde_json::to_value(&ui).unwrap(), serde_json::json!({"brushMode": "erase", "listFolded": false}));
    }
}
