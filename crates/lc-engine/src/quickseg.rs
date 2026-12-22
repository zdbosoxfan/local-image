//! local-image: quick **Subject**, **Background**, **Sky**, **Landscape** and **Depth** masks from
//! small models that need no AI server (`li-seg`: BiRefNet lite for the subject, EoMT-S for the sky
//! and the landscape's parts, Depth Anything V2 Small for depth, or a custom model for any but the
//! landscape), and **People** (parts of people) from Greycard's SAM 3 export on ONNX Runtime
//! (`li_seg::sam3`). The model looks at the photo as developed, uncropped, without masks and
//! before Remove (as SAM 2.1 does for Object masks), once, when the mask is added; the result is
//! stored in the mask as a [`SegMask`] (resolution-independent logits), so renders and exports
//! never run the model and the mask stays put when the photo is cropped later. A shape made
//! without its model selects nothing (People, Landscape, Depth) or keeps the classical estimate
//! (Subject, Background and Sky in older documents).

use li_raster::resample::Filter;
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{MaskShape, SegMask};

use crate::Session;

pub mod people;
pub use people::{Face, PeopleAsk, PersonRan, UseOnAll};
mod landscape;
pub use landscape::{Found, Offers};
/// A model's download size as On-device Tools writes it ("24 MB", "1.0 GB").
pub use li_ai::download::human_bytes;

/// Long edge of the photo the quick models see.
const INPUT_EDGE: usize = 1024;
/// Long edge of the photo a Sky's or a Landscape part's matte is made from: the preview the scene
/// model and the matte's trimap work at, so the colour-line edge keeps branches and treetops.
const MATTE_INPUT_EDGE: usize = 2048;
/// Side of the stored logit grid for depth maps (their model resolves no finer) and People parts.
const GRID: usize = 256;
/// Side of the stored logit grid for Sky and Landscape mattes: the finest a stored grid may be.
const MATTE_GRID: usize = lightcraft_develop::segmask::MAX_SIDE;
/// Side of the stored logit grid for subject maps (their 1024 px models resolve twice as fine).
const SUBJECT_GRID: usize = 512;
/// Long edge of the photo the iris, the lips and the teeth are cropped from.
const SMALL_PART_EDGE: usize = 4096;

/// A model's selection: the whole-photo grid and zoomed-in patches over small parts.
pub(crate) type Selection = (SegMask, Vec<SegMask>);

/// What a model run made of a shape.
pub(crate) enum Ran {
    /// No model serves its function any more.
    Nothing,
    /// Its selection, and for a People shape of one person that person's pick as it stands now.
    Selected(Selection, Option<lightcraft_develop::PersonPick>),
    /// A People shape whose person is not settled on this photo, and the people the run found
    /// there (kept, so a click in the chooser picks among them).
    Asks(PeopleAsk, Option<people::Seen>),
}

/// Refine Edges (0..100) of a new mask a model made: its edges follow the photo's instead of the
/// stored grid's (masks already in documents keep theirs).
pub const MODEL_EDGE_REFINE: f64 = 30.0;

/// Whether `shape` holds a segmentation a model made: its kind needs a model
/// ([`lightcraft_develop::MaskKind::models`]) and the shape holds the result.
pub fn is_model_mask(shape: &MaskShape) -> bool {
    held_seg(shape).is_some_and(|seg| *seg != SegMask::nothing()) && !lightcraft_develop::kind_of(shape).models.required.is_empty()
}

/// The edge refinement a new mask of the model-made `shape` starts with: [`MODEL_EDGE_REFINE`],
/// except none for a People or Describe shape made only of zoomed-in patches (small parts), whose
/// tiny parts the edge filter would wash out.
pub fn model_refine(shape: &MaskShape) -> f64 {
    match shape {
        MaskShape::People { seg: Some(seg), detail, .. } | MaskShape::Prompt { seg: Some(seg), detail, .. }
            if !detail.is_empty() && selects_nothing(seg) =>
        {
            0.0
        }
        _ => MODEL_EDGE_REFINE,
    }
}

/// Whether `shape` was added without its model (Not Now): it selects nothing, and is made once
/// the model is there (`mask.retry`, a paste or a sync).
pub fn declined(shape: &MaskShape) -> bool {
    held_seg(shape).is_some_and(|seg| *seg == SegMask::nothing())
}

/// The segmentation `shape` holds.
fn held_seg(shape: &MaskShape) -> Option<&SegMask> {
    match shape {
        MaskShape::Subject { seg }
        | MaskShape::Background { seg }
        | MaskShape::Sky { seg, .. }
        | MaskShape::Landscape { seg, .. }
        | MaskShape::DepthRange { seg, .. }
        | MaskShape::Object { seg, .. }
        | MaskShape::Prompt { seg, .. }
        | MaskShape::People { seg, .. } => seg.as_ref(),
        _ => None,
    }
}

/// What a quick model made of a mask shape.
#[derive(Clone, Debug, PartialEq)]
pub enum Quick {
    /// Not a quick-model shape, or no model is installed: the classical estimate stays.
    Nothing,
    /// The shape holds the model's segmentation.
    Filled,
    /// The model failed or was refused (why); the classical estimate stays.
    Failed(String),
    /// A People shape whose person is not settled on this photo, with the people the run found
    /// there: it selects nothing until one is picked.
    Asks(PeopleAsk, Option<people::Seen>),
}

/// The function a quick model serves.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Subject,
    Sky,
    Landscape(li_seg::landscape::Part),
    Depth,
    /// People and parts of them, by name (SAM 3).
    Parts,
}

impl Kind {
    /// What makes `shape`'s selection, while it has none (or was added without its model).
    fn of(shape: &MaskShape) -> Option<Kind> {
        if held_seg(shape).is_some() && !declined(shape) {
            return None;
        }
        match shape {
            MaskShape::Subject { .. } | MaskShape::Background { .. } => Some(Kind::Subject),
            MaskShape::Sky { .. } => Some(Kind::Sky),
            MaskShape::Landscape { class, .. } => li_seg::landscape::Part::of_key(class).map(Kind::Landscape),
            MaskShape::DepthRange { .. } => Some(Kind::Depth),
            MaskShape::Prompt { .. } | MaskShape::People { .. } => Some(Kind::Parts),
            _ => None,
        }
    }

    /// Long edge of the photo the run renders.
    fn input_edge(self) -> usize {
        match self {
            Kind::Sky | Kind::Landscape(_) => MATTE_INPUT_EDGE,
            _ => INPUT_EDGE,
        }
    }

    /// Side of the grid its whole-photo selection is stored on.
    fn grid(self) -> usize {
        match self {
            Kind::Subject => SUBJECT_GRID,
            Kind::Sky | Kind::Landscape(_) => MATTE_GRID,
            Kind::Depth | Kind::Parts => GRID,
        }
    }

    fn group(self) -> li_seg::Group {
        match self {
            Kind::Subject => li_seg::Group::Subject,
            Kind::Sky | Kind::Landscape(_) => li_seg::Group::Sky,
            Kind::Depth => li_seg::Group::Depth,
            Kind::Parts => li_seg::Group::People,
        }
    }
}

/// The uncropped coordinate system of a model's mask. A stored automatic Upright solve
/// completes the same mapping; crop and tone edits do not move these mask coordinates.
pub(crate) fn mask_geometry(s: &lightcraft_develop::DevelopSettings) -> String {
    let mut geometry = s.geometry.clone();
    if matches!(
        geometry.upright,
        lightcraft_develop::Upright::Auto
            | lightcraft_develop::Upright::Level
            | lightcraft_develop::Upright::Vertical
            | lightcraft_develop::Upright::Full
    ) {
        geometry.upright_transform = None;
    }
    lightcraft_preview::Hasher128::new()
        .str(&format!(
            "{:?}",
            (s.orientation, s.section_enabled("optics"), &s.optics, &s.lens_db, &s.lens_profile, s.section_enabled("geometry"), geometry)
        ))
        .finish()
        .to_string()
}

/// What answers a model run: the models in a folder, or in tests the [`TestMasker`].
#[derive(Clone)]
pub(crate) enum Model {
    Dir(std::path::PathBuf),
    #[cfg(any(test, feature = "test-masker"))]
    Test(TestMasker),
}

impl Model {
    /// The provider a run that started at `started` finished on, and how long it took (the test
    /// masker: "test" and 0.01 s). Asked on the thread that ran it.
    fn ran(&self, started: std::time::Instant) -> (Option<String>, Option<f32>) {
        match self {
            Model::Dir(_) => (li_seg::take_provider().map(str::to_owned), Some(started.elapsed().as_secs_f32())),
            #[cfg(any(test, feature = "test-masker"))]
            Model::Test(_) => (Some("test".into()), Some(0.01)),
        }
    }
}

/// A quick-model run prepared on the session's thread; [`QuickRun::run`] does the work anywhere.
pub(crate) struct QuickRun {
    photo: PhotoId,
    /// The photo's look ([`Session::segment_key`]) the run sees.
    key: Option<u64>,
    geometry: String,
    source: String,
    raw: u64,
    shape: MaskShape,
    kind: Kind,
    invert: bool,
    model: Model,
    render: crate::media::RenderJob,
    /// The photo rendered large, for the small parts a People or Describe shape names.
    detail_render: Option<crate::media::RenderJob>,
    /// A Sky's or a Landscape's: the Landscape find of this look, which it is made from.
    found: Option<std::sync::Arc<Found>>,
}

/// Quick-model runs in the background take turns: each holds a model and a rendered photo.
static QUICK_TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl QuickRun {
    /// Has `shape`, and the run's copy of it, keep drawing `seg` until the run's selection lands
    /// and replaces it (a run [`Made::Again`]).
    pub(crate) fn keep_drawn(&mut self, shape: &mut MaskShape, seg: SegMask) {
        if put_seg(shape, seg) {
            self.shape = shape.clone();
        }
    }

    /// Renders the photo and runs the model: what it made of the shape ([`Ran`]). `cancel` stops
    /// the model at its next stage.
    fn run(self, cancel: &std::sync::atomic::AtomicBool) -> Result<Ran, String> {
        let dir = match &self.model {
            Model::Dir(dir) => dir.clone(),
            #[cfg(any(test, feature = "test-masker"))]
            Model::Test(masker) => {
                return Ok(match masker.run(&self.shape, self.kind, self.invert, &self.source, self.found.is_some())? {
                    Ran::Asks(ask, _) => {
                        Ran::Asks(ask, self.key.map(|key| people::Seen { photo: self.photo, key, aspect: 1.0, people: masker.people() }))
                    }
                    ran => ran,
                });
            }
        };
        let model = match self.kind {
            Kind::Subject => li_seg::shared(&dir),
            Kind::Sky | Kind::Landscape(_) => li_seg::shared_sky(&dir),
            Kind::Depth => li_seg::shared_depth(&dir),
            Kind::Parts => return self.run_parts(&dir, cancel),
        };
        let Some(model) = model.map_err(|e| format!("{e:#}"))? else { return Ok(Ran::Nothing) };
        if let Some(labels) = self.found.as_ref().and_then(|f| f.labels.as_deref()) {
            let prob = match self.kind {
                Kind::Landscape(part) => model.landscape_part(labels, part, cancel),
                _ => model.sky_of(labels, &sky_picks(&self.shape), cancel),
            }
            .map_err(|e| format!("{e:#}"))?;
            let (w, h) = labels.size();
            return Ok(Ran::Selected((to_segmask(&prob, w, h, self.invert, self.kind.grid()), vec![]), None));
        }
        let img = self.render.run().rendered?.image;
        let (w, h) = (img.width, img.height);
        let rgba: Vec<u8> = img.data.iter().flatten().copied().collect();
        let prob = match self.kind {
            // stored as distance (0 = nearest), the scale the depth range reads
            Kind::Depth => model.predict_depth_with_cancel(&rgba, w, h, cancel).map(|near| near.iter().map(|n| 1.0 - n).collect()),
            Kind::Sky => model.predict_sky_picked(&rgba, w, h, &sky_picks(&self.shape), cancel),
            Kind::Landscape(part) => model.predict_landscape_with_cancel(&rgba, w, h, part, cancel),
            // No clear subject: an empty subject (a full background).
            _ => model.predict_with_cancel(&rgba, w, h, cancel).map(|p| p.unwrap_or_else(|| vec![0.0; w * h])),
        }
        .map_err(|e| format!("{e:#}"))?;
        Ok(Ran::Selected((to_segmask(&prob, w, h, self.invert, self.kind.grid()), vec![]), None))
    }

    /// People and Describe: everything the parts name, on SAM 3's own grid (the photo stretched
    /// to its square, as stored masks are), and the small parts (the iris, the lips, the teeth)
    /// in one zoomed-in patch from the crop cascade; of the person a People shape's pick is,
    /// settled on this photo ([`people::person_for`]), or of everyone without one. A People part
    /// found nowhere selects nothing; a description that matches nothing is an error.
    fn run_parts(self, dir: &std::path::Path, cancel: &std::sync::atomic::AtomicBool) -> Result<Ran, String> {
        // (the description, for the error when it matches nothing)
        let (phrases, described, pick) = match &self.shape {
            MaskShape::Prompt { text, .. } => (li_seg::sam3::phrases(text)?, Some(text.as_str()), None),
            MaskShape::People { parts, pick, .. } => (parts.iter().filter_map(|p| li_seg::sam3::phrase_of(p)).collect(), None, pick.as_ref()),
            _ => return Ok(Ran::Nothing),
        };
        let model = li_seg::sam3::shared(dir).map_err(|e| format!("{e:#}"))?;
        let (small, whole): (Vec<&str>, Vec<&str>) =
            phrases.into_iter().partition(|p| li_seg::sam3::crops::route(p) != li_seg::sam3::crops::Route::Whole);
        let seen = if whole.is_empty() && pick.is_none() {
            None
        } else {
            let img = self.render.run().rendered?.image;
            let rgba: Vec<u8> = img.data.iter().flatten().copied().collect();
            Some((model.see(&rgba, img.width, img.height, cancel).map_err(|e| format!("{e:#}"))?, img.height as f32 / img.width.max(1) as f32))
        };
        let who = match (pick, &seen) {
            (Some(pick), Some((seen, aspect))) => {
                let everyone = model.people(seen, cancel).map_err(|e| format!("{e:#}"))?;
                match people::person_for(pick, &self.source, &everyone.people, *aspect) {
                    Ok((i, pick)) => Some((everyone, i, pick)),
                    Err(ask) => {
                        let seen = self.key.map(|key| people::Seen { photo: self.photo, key, aspect: *aspect, people: everyone.people });
                        return Ok(Ran::Asks(ask, seen));
                    }
                }
            }
            _ => None,
        };
        let seg = match &seen {
            Some((seen, _)) if !whole.is_empty() => {
                model.find(seen, &whole, who.as_ref().map(|(all, i, _)| (all, *i)), cancel).map_err(|e| format!("{e:#}"))?
            }
            _ => None,
        };
        let detail = match self.detail_render {
            Some(job) if !small.is_empty() => {
                let img = job.run().rendered?.image;
                let rgba: Vec<u8> = img.data.iter().flatten().copied().collect();
                let person = who.as_ref().map(|(all, i, _)| &all.people[*i]);
                let mut pieces = Vec::new();
                for phrase in small {
                    pieces.extend(model.find_small(&rgba, img.width, img.height, phrase, person, cancel).map_err(|e| format!("{e:#}"))?);
                }
                patch(&pieces, (img.width, img.height)).into_iter().collect()
            }
            _ => vec![],
        };
        let side = li_seg::sam3::MASK;
        match (seg, described) {
            (None, Some(text)) if detail.is_empty() => Err(format!("nothing matching “{text}” was found in this photo")),
            (seg, _) => Ok(Ran::Selected(
                (seg.map_or_else(|| to_segmask(&[0.0], 1, 1, false, 1), |prob| to_segmask(&prob, side, side, false, side)), detail),
                who.map(|(_, _, pick)| pick),
            )),
        }
    }
}

/// Crop-cascade pieces of a photo of `size` (pixels) as one zoomed-in patch over the box that
/// holds them all, at most [`lightcraft_develop::segmask::MAX_SIDE`] a side; `None` without pieces.
fn patch(pieces: &[li_seg::sam3::crops::Piece], size: (usize, usize)) -> Option<SegMask> {
    use li_seg::sam3::crops::{Piece, Rect};
    let first = pieces.first()?.rect;
    let b =
        pieces.iter().fold(first, |b, p| Rect { x0: b.x0.min(p.rect.x0), y0: b.y0.min(p.rect.y0), x1: b.x1.max(p.rect.x1), y1: b.y1.max(p.rect.y1) });
    let side = b.width().max(b.height()).clamp(1, lightcraft_develop::segmask::MAX_SIDE);
    let shifted: Vec<Piece> = pieces
        .iter()
        .map(|p| Piece { rect: Rect { x0: p.rect.x0 - b.x0, y0: p.rect.y0 - b.y0, x1: p.rect.x1 - b.x0, y1: p.rect.y1 - b.y0 }, ..p.clone() })
        .collect();
    let prob = li_seg::sam3::crops::draw(&shifted, (b.width(), b.height()), (side, side));
    let logits: Vec<f32> = prob.iter().map(|p| p.clamp(1e-6, 1.0 - 1e-6)).map(|p| (p / (1.0 - p)).ln()).collect();
    let (w, h) = (size.0 as f64, size.1 as f64);
    Some(SegMask::from_logits_in(side, &logits, [b.x0 as f64 / w, b.y0 as f64 / h, b.x1 as f64 / w, b.y1 as f64 / h]))
}

/// A Sky shape's Pick Sky clicks, for the sky model: (point, adds sky).
fn sky_picks(shape: &MaskShape) -> Vec<([f32; 2], bool)> {
    let MaskShape::Sky { hint, exclude, .. } = shape else { return vec![] };
    let at = |p: &lightcraft_geom::Point| [p.x as f32, p.y as f32];
    hint.iter().map(|p| (at(p), true)).chain(exclude.iter().map(|p| (at(p), false))).collect()
}

/// Gives a People or Describe shape its zoomed-in patches, and a People shape its person as the
/// run found them (a fresh pick takes their signature).
fn fill_detail(shape: &mut MaskShape, patches: Vec<SegMask>, found: Option<lightcraft_develop::PersonPick>) {
    if let MaskShape::People { detail, .. } | MaskShape::Prompt { detail, .. } = shape {
        *detail = patches;
    }
    if let (MaskShape::People { pick, .. }, Some(found)) = (shape, found) {
        *pick = Some(found);
    }
}

/// Fills `shape`'s segmentation with `seg`, when it is still the quick-model shape it was (without
/// a selection, or added without its model).
fn fill(shape: &mut MaskShape, seg: SegMask) -> bool {
    held_seg(shape).is_none_or(|s| *s == SegMask::nothing()) && put_seg(shape, seg)
}

/// Gives a quick-model shape the selection `seg`, in place of the one it holds.
fn put_seg(shape: &mut MaskShape, seg: SegMask) -> bool {
    match shape {
        MaskShape::Subject { seg: s }
        | MaskShape::Background { seg: s }
        | MaskShape::Sky { seg: s, .. }
        | MaskShape::Landscape { seg: s, .. }
        | MaskShape::DepthRange { seg: s, .. }
        | MaskShape::Prompt { seg: s, .. }
        | MaskShape::People { seg: s, .. } => {
            *s = Some(seg);
            true
        }
        _ => false,
    }
}

/// A model-made shape whose selection arrived from a background run.
#[derive(Clone, Debug, PartialEq)]
pub struct Landed {
    pub photo: PhotoId,
    pub mask: u32,
    pub comp: usize,
    /// What the shape selects, for messages: its part ("Hair"), class ("Water") or kind ("Subject").
    pub name: String,
    /// The execution provider the model ran on ("WebGPU", "CPU"…), when known.
    pub provider: Option<String>,
    /// How long the run took.
    pub secs: Option<f32>,
    /// The user asked for it now (a new shape or a retry), not a recompute after a paste or sync.
    pub asked: bool,
    /// The model found nothing: the shape selects nothing.
    pub empty: bool,
    /// A People shape whose person is not settled on this photo: who to pick from.
    pub ask: Option<PeopleAsk>,
}

/// A model-made shape whose background run failed.
#[derive(Clone, Debug, PartialEq)]
pub struct Failed {
    pub photo: PhotoId,
    pub mask: u32,
    pub comp: usize,
    pub message: String,
}

/// Whether `seg` selects nothing anywhere (a model found nothing).
pub fn selects_nothing(seg: &SegMask) -> bool {
    seg.logits().is_some_and(|l| l.iter().all(|v| *v <= 0.0))
}

/// Whether `shape` is a sky the model found none of: it is not added.
pub(crate) fn no_sky(shape: &MaskShape) -> bool {
    matches!(shape, MaskShape::Sky { seg: Some(seg), .. } if selects_nothing(seg))
}

/// Whether `f` is the run of a new Sky (no Pick Sky clicks) that found no sky: the shape is taken
/// out again when it lands, as [`no_sky`] keeps it from being added when the run is made at once.
fn no_sky_found(f: &crate::enhance::MaskFill) -> bool {
    matches!(f.made, Made::NewMask | Made::NewShape)
        && matches!(&f.shape, MaskShape::Sky { seg: None, hint, exclude } if hint.is_empty() && exclude.is_empty())
        && matches!(&f.seg, Ok(Some(seg)) if selects_nothing(seg))
}

/// What `shape` selects, for messages: a People part by its label, a landscape class, else
/// the kind.
pub fn shape_name(shape: &MaskShape) -> String {
    match shape {
        MaskShape::People { parts, .. } => parts.iter().map(|p| li_seg::sam3::label_of(p).unwrap_or(p)).collect::<Vec<_>>().join(", "),
        MaskShape::Landscape { class, .. } => li_seg::landscape::label_of(class).unwrap_or(class).to_string(),
        _ => lightcraft_develop::kind_of(shape).label.to_string(),
    }
}

/// Why a background quick-model run was made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Made {
    /// `mask.add` made the mask for the shape: a new Sky that finds no sky takes it out with it.
    NewMask,
    /// The shape was added to a mask that was there before: a new Sky that finds no sky goes,
    /// its mask stays.
    NewShape,
    /// The user asked for the shape's selection again (a retry, a Pick Sky click, a part or
    /// person changed): the shape stays, whatever is found.
    Again,
    /// A paste, a sync or a preset brought the shape: it is made for this photo, unasked.
    Carried,
}

impl Made {
    /// The user asked for it now: it is reported when it lands, and a mask of one shape takes
    /// the default Refine Edges of a model mask.
    pub fn asked(self) -> bool {
        self != Made::Carried
    }
}

/// The undo step that fills masks a quick model made in the background.
pub const QUICK_LABEL: &str = "AI Mask";

/// See [`Session::quick_start`].
pub(crate) enum QuickStart {
    Now(Quick),
    Later(Box<QuickRun>),
}

impl QuickStart {
    /// What the command reports about it (`aiWarning`: the model failed, the mask uses the
    /// classical estimate; `aiPending`: the model runs in the background).
    pub(crate) fn report(&self, out: &mut serde_json::Value) {
        match self {
            QuickStart::Now(Quick::Failed(why)) => out["aiWarning"] = serde_json::json!(format!("{why}; the mask uses its estimate")),
            QuickStart::Now(Quick::Asks(ask, _)) => out["ask"] = serde_json::json!(ask),
            QuickStart::Later(_) => out["aiPending"] = serde_json::json!(true),
            QuickStart::Now(_) => {}
        }
    }
}

impl Session {
    /// Keeps the ask a run made here and now of component `comp` of mask `mask` on photo `id`, for
    /// the shape the component holds.
    pub(crate) fn note_ask(&mut self, id: PhotoId, (mask, comp): (u32, usize), quick: &QuickStart) {
        let (QuickStart::Now(Quick::Asks(ask, seen)), Some(d)) = (quick, self.develop_of(id)) else { return };
        if let Some(c) = d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)) {
            self.keep_ask(id, &c.shape, ask.clone(), seen.clone());
        }
    }

    /// Recompute only incoming AI selections on this photo. Existing target masks stay intact.
    /// In background mode the quick models run as one job and fill the masks when it is done, and
    /// Object selections are found on the SAM 2.1 worker.
    pub(crate) fn refresh_transferred_masks(&mut self, id: PhotoId, settings: &mut lightcraft_develop::DevelopSettings, first: usize) {
        let input_settings = settings.clone();
        let mut later = Vec::new();
        for mask in settings.masks.iter_mut().skip(first) {
            for (index, component) in mask.components.iter_mut().enumerate() {
                let shape = &mut component.shape;
                // A transferred selection does not fit this photo: computed again, or left empty.
                if let MaskShape::Prompt { text, seg, detail, .. } = shape {
                    *seg = None;
                    detail.clear();
                    if let Err(why) = self.parts_ready(text) {
                        log::warn!("{QUICK_LABEL}: {why}");
                        continue;
                    }
                }
                if self.segmenter.background {
                    if let Some(run) = self.quick_run(id, shape, Some(&input_settings)) {
                        later.push((mask.id, index, run));
                    }
                } else {
                    match self.quick_segment_with_settings(id, shape, Some(&input_settings)) {
                        Quick::Failed(why) => log::warn!("{QUICK_LABEL}: {why}"),
                        Quick::Asks(ask, seen) => self.keep_ask(id, shape, ask, seen),
                        Quick::Nothing | Quick::Filled => {}
                    }
                }
                // A failed recompute leaves the selection empty: the source photo's does not fit this one.
                let MaskShape::Object { hint, exclude, boxes, seg, detail, .. } = shape else { continue };
                *seg = None;
                detail.clear();
                if hint.is_empty() && boxes.is_empty() {
                    continue;
                }
                let done = if self.segmenter.background {
                    let picks = crate::segment::PendingClicks {
                        photo: id,
                        mask: mask.id,
                        comp: index,
                        hint: hint.clone(),
                        exclude: exclude.clone(),
                        boxes: boxes.clone(),
                    };
                    self.segment_transferred_later(picks, &input_settings)
                } else {
                    self.segment_clicks(id, Some(&input_settings), &crate::segment::clicks_of(hint, exclude), boxes).map(|s| *seg = Some(s))
                };
                if let Err(why) = done {
                    log::warn!("{QUICK_LABEL}: {why}");
                }
            }
        }
        self.quick_segment_later(id, later, Made::Carried);
    }

    /// [`Session::transfer_settings`] for Paste and Sync: the sections `partial` replaces are
    /// switched on.
    pub(crate) fn paste_settings(
        &mut self,
        id: PhotoId,
        current: &lightcraft_develop::DevelopSettings,
        partial: &serde_json::Value,
    ) -> lightcraft_develop::DevelopSettings {
        let mut current = current.clone();
        lightcraft_develop::presets::enable_replaced_sections(&mut current, partial);
        self.transfer_settings(id, &current, partial)
    }

    pub(crate) fn transfer_settings(
        &mut self,
        id: PhotoId,
        current: &lightcraft_develop::DevelopSettings,
        partial: &serde_json::Value,
    ) -> lightcraft_develop::DevelopSettings {
        let mut partial = partial.clone();
        if let Some(object) = partial.as_object_mut() {
            lightcraft_develop::presets::strip_photo_bound(object);
        }
        let mut settings = lightcraft_develop::apply_partial(current, &partial, 1.0);
        self.resolve_transferred_wb(id, &partial, &mut settings);
        if partial.get("masks").is_some() {
            self.refresh_transferred_masks(id, &mut settings, 0);
        }
        if partial.get("geometry").is_some() {
            self.queue_upright(id, &settings);
        }
        settings
    }

    /// Fills a Subject / Background / Sky / Depth Range shape's segmentation from the quick
    /// models when one is installed, here and now (other shapes, or no model: unchanged).
    pub fn quick_segment(&mut self, id: PhotoId, shape: &mut MaskShape) -> Quick {
        let settings = self.segment_key(id).map(|(_, settings)| settings);
        self.quick_segment_with_settings(id, shape, settings.as_ref())
    }

    pub(crate) fn quick_segment_with_settings(
        &mut self,
        id: PhotoId,
        shape: &mut MaskShape,
        settings: Option<&lightcraft_develop::DevelopSettings>,
    ) -> Quick {
        let Some(run) = self.quick_run(id, shape, settings) else { return Quick::Nothing };
        match run.run(&std::sync::atomic::AtomicBool::new(false)) {
            Ok(Ran::Selected((seg, detail), found)) => {
                if fill(shape, seg) {
                    fill_detail(shape, detail, found);
                }
                Quick::Filled
            }
            Ok(Ran::Asks(ask, seen)) => Quick::Asks(ask, seen),
            Ok(Ran::Nothing) => Quick::Nothing,
            Err(why) => {
                log::warn!("{QUICK_LABEL}: {why}");
                Quick::Failed(why)
            }
        }
    }

    /// How a new shape of `mask.add` / `mask.addComponent` gets its segmentation: here and now, or
    /// (in background mode, as the app runs) later as a job, leaving the command's thread free.
    pub(crate) fn quick_start(&mut self, id: PhotoId, shape: &mut MaskShape) -> QuickStart {
        if !self.segmenter.background {
            return QuickStart::Now(self.quick_segment(id, shape));
        }
        let settings = self.segment_key(id).map(|(_, settings)| settings);
        self.quick_run(id, shape, settings.as_ref()).map_or(QuickStart::Now(Quick::Nothing), |run| QuickStart::Later(Box::new(run)))
    }

    /// The quick-model run that would fill `shape` (`None`: not such a shape, no model installed
    /// for it, or the photo can't be rendered).
    pub(crate) fn quick_run(&mut self, id: PhotoId, shape: &MaskShape, settings: Option<&lightcraft_develop::DevelopSettings>) -> Option<QuickRun> {
        let kind = Kind::of(shape)?;
        let model = self.quick_model(kind.group())?;
        let mut settings = settings?.clone();
        settings.masks.clear();
        settings.spots.clear();
        let key = self.look_key(id, &settings);
        let found = self.landscape.clone().filter(|f| matches!(kind, Kind::Sky | Kind::Landscape(_)) && Some(f.key) == key);
        let render = self.preview_job(id, kind.input_edge(), kind.input_edge(), false, &settings)?;
        let phrases: Vec<&str> = match shape {
            MaskShape::People { parts, .. } => parts.iter().filter_map(|p| li_seg::sam3::phrase_of(p)).collect(),
            MaskShape::Prompt { text, .. } => li_seg::sam3::phrases(text).unwrap_or_default(),
            _ => vec![],
        };
        let detail_render = phrases
            .iter()
            .any(|p| li_seg::sam3::crops::route(p) != li_seg::sam3::crops::Route::Whole)
            .then(|| self.preview_job(id, SMALL_PART_EDGE, SMALL_PART_EDGE, false, &settings))
            .flatten();
        let p = self.catalog.photo(id)?;
        Some(QuickRun {
            photo: id,
            key,
            geometry: mask_geometry(&settings),
            source: crate::enhance::source_hash(p),
            raw: crate::enhance::denoise::source_options(&settings, p.develops_raw()),
            shape: shape.clone(),
            kind,
            invert: matches!(shape, MaskShape::Background { .. }),
            model,
            render,
            detail_render,
            found,
        })
    }

    /// Whether the people model can find the parts `text` names now: they are parts of its
    /// table, and it is installed (or the test masker answers). Why not, for the user.
    pub(crate) fn parts_ready(&self, text: &str) -> Result<(), String> {
        #[cfg(any(test, feature = "test-masker"))]
        if self.test_masker.is_some() {
            return li_seg::sam3::phrases(text).map(drop);
        }
        let dir = self.quick_seg_dir.as_deref().ok_or("no model folder is set for SAM 3")?;
        li_seg::sam3::ready(dir, text).map(drop)
    }

    /// What answers runs of the models of `group`: the test masker when one is set, else the
    /// model folder when a model for it is installed.
    fn quick_model(&self, group: li_seg::Group) -> Option<Model> {
        #[cfg(any(test, feature = "test-masker"))]
        if let Some(masker) = &self.test_masker {
            return Some(Model::Test(masker.clone()));
        }
        let dir = self.quick_seg_dir.clone()?;
        li_seg::available(group, &dir).then_some(Model::Dir(dir))
    }

    /// The CPU estimate of the model that serves `group` (`None`: none installed), as the
    /// Masking panel shows it and admits a run by.
    pub fn cpu_estimate(&self, group: li_seg::Group) -> Option<li_seg::estimate::Estimate> {
        #[cfg(any(test, feature = "test-masker"))]
        if let Some(masker) = &self.test_masker {
            let seconds = if masker.slow_cpu { 2.0 * li_seg::estimate::REFUSE_SECONDS } else { 0.1 };
            return Some(li_seg::estimate::Estimate { seconds, measured: true });
        }
        Some(group.in_use(self.quick_seg_dir.as_deref()?)?.cpu_estimate())
    }

    /// Runs `runs` (component `.1` of mask `.0` on photo `id`) as one background job, after any
    /// other quick-model job; the session fills the masks when it is done ([`QUICK_LABEL`]). The
    /// job's target names the shapes ([`crate::enhance::Target::Shapes`]).
    /// `made`: why ([`crate::enhance::MaskFill::made`]).
    pub(crate) fn quick_segment_later(&mut self, id: PhotoId, runs: Vec<(u32, usize, QuickRun)>, made: Made) {
        if runs.is_empty() {
            return;
        }
        let shapes = runs.iter().map(|(mask, comp, _)| (*mask, *comp)).collect();
        let work: crate::enhance::Work = Box::new(move |ctl| {
            ctl.report(0.0, "Waiting for the AI model");
            let _turn = QUICK_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let total = runs.len();
            let mut fills = Vec::with_capacity(total);
            for (i, (mask, comp, run)) in runs.into_iter().enumerate() {
                ctl.check()?;
                ctl.report(i as f32 / total as f32, "Finding the mask");
                let started = std::time::Instant::now();
                li_seg::take_provider();
                let (geometry, source, raw, shape, model) = (run.geometry.clone(), run.source.clone(), run.raw, run.shape.clone(), run.model.clone());
                let (seg, detail, person) = match run.run(ctl.cancel_flag()) {
                    Ok(Ran::Selected((seg, detail), found)) => (Ok(Some(seg)), detail, found.map(PersonRan::Found)),
                    Ok(Ran::Asks(ask, seen)) => (Ok(None), vec![], Some(PersonRan::Asks(ask, seen))),
                    Ok(Ran::Nothing) => (Ok(None), vec![], None),
                    Err(why) => (Err(why), vec![], None),
                };
                let (provider, secs) = model.ran(started);
                fills.push(crate::enhance::MaskFill { geometry, source, raw, shape, mask, comp, seg, detail, person, provider, secs, made });
            }
            Ok(crate::enhance::Outcome::Masks(fills))
        });
        self.enhance.spawn_target(id, crate::enhance::JobKind::Masks, QUICK_LABEL, false, work, crate::enhance::Target::Shapes(shapes));
    }

    /// Fills the masks of photo `id` that a background quick job made, as
    /// [`Session::apply_mask_fills`] does, and says which shapes got their selection and which
    /// runs failed.
    pub(crate) fn land_mask_fills(&mut self, id: PhotoId, fills: Vec<crate::enhance::MaskFill>) -> (bool, Vec<String>, Vec<Landed>, Vec<Failed>) {
        let failures: Vec<(u32, usize, MaskShape, String)> = fills
            .iter()
            .filter_map(|f| match &f.seg {
                Err(why) if why != crate::enhance::CANCELLED => Some((f.mask, f.comp, f.shape.clone(), why.clone())),
                _ => None,
            })
            .collect();
        let made: Vec<(u32, usize, bool, SegMask, bool, Option<String>, Option<f32>)> = fills
            .iter()
            .filter_map(|f| {
                f.seg
                    .as_ref()
                    .ok()
                    .cloned()
                    .flatten()
                    .map(|seg| (f.mask, f.comp, f.made.asked(), seg, f.detail.is_empty(), f.provider.clone(), f.secs))
            })
            .collect();
        let before = self.develop_of(id).unwrap_or_default();
        let fits = self.fill_fits(id);
        // (made for the photo as it is now, its shape as it was)
        let unchanged = |f: &crate::enhance::MaskFill| {
            fits(f) && before.masks.iter().find(|m| m.id == f.mask).and_then(|m| m.components.get(f.comp)).is_some_and(|c| c.shape == f.shape)
        };
        // (whose person is not settled here: they select nothing, and ask)
        let mut asks = Vec::new();
        for f in fills.iter().filter(|f| unchanged(f)) {
            let Some(PersonRan::Asks(ask, seen)) = &f.person else { continue };
            self.keep_ask(id, &f.shape, ask.clone(), seen.clone());
            let (provider, secs, asked) = (f.provider.clone(), f.secs, f.made.asked());
            asks.push(Landed {
                photo: id,
                mask: f.mask,
                comp: f.comp,
                name: shape_name(&f.shape),
                provider,
                secs,
                asked,
                empty: true,
                ask: Some(ask.clone()),
            });
        }
        let no_sky: Vec<(u32, usize)> = fills.iter().filter(|f| no_sky_found(f) && unchanged(f)).map(|f| (f.mask, f.comp)).collect();
        let (changed, errors) = self.apply_mask_fills(id, fills);
        let d = self.develop_of(id).unwrap_or_default();
        let shape_at = |mask: u32, comp: usize| d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).map(|c| &c.shape);
        // (a shape changed or removed meanwhile is not the one that failed)
        let failed = failures
            .into_iter()
            .filter(|(mask, comp, shape, _)| shape_at(*mask, *comp) == Some(shape))
            .map(|(mask, comp, _, message)| Failed { photo: id, mask, comp, message })
            .collect();
        let landed = made
            .into_iter()
            .filter_map(|(mask, comp, asked, seg, no_detail, provider, secs)| {
                let shape = shape_at(mask, comp)?;
                if held_seg(shape) != Some(&seg) {
                    return None;
                }
                let empty = selects_nothing(&seg) && no_detail;
                Some(Landed { photo: id, mask, comp, name: shape_name(shape), provider, secs, asked, empty, ask: None })
            })
            .chain(no_sky.into_iter().map(|(mask, comp)| Landed {
                photo: id,
                mask,
                comp,
                name: shape_name(&MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] }),
                provider: None,
                secs: None,
                asked: true,
                empty: true,
                ask: None,
            }))
            .chain(asks)
            .collect();
        (changed, errors, landed, failed)
    }

    /// Whether a background fill was made from photo `id` as it is now: its source, raw decoding
    /// and geometry.
    fn fill_fits(&self, id: PhotoId) -> impl Fn(&crate::enhance::MaskFill) -> bool + use<> {
        let d = self.develop_of(id).unwrap_or_default();
        let photo = self.catalog.photo(id);
        let source = photo.map(|p| crate::enhance::source_hash(p));
        let raw = crate::enhance::denoise::source_options(&d, photo.is_some_and(|p| p.develops_raw()));
        let geometry = mask_geometry(&d);
        move |f| source.as_ref() == Some(&f.source) && raw == f.raw && geometry == f.geometry
    }

    /// Fills the masks of photo `id` that a background quick job made, on the masks as they are
    /// now (a mask removed or changed meanwhile is left alone). The models' errors.
    pub(crate) fn apply_mask_fills(&mut self, id: PhotoId, fills: Vec<crate::enhance::MaskFill>) -> (bool, Vec<String>) {
        let Some(d) = self.develop_of(id) else { return (false, vec![]) };
        let fits = self.fill_fits(id);
        let mut d = (*d).clone();
        let (mut changed, mut errors) = (false, Vec::new());
        let mut no_sky = Vec::new();
        for f in fills {
            if !fits(&f) {
                continue;
            }
            if no_sky_found(&f) {
                if d.masks.iter().find(|m| m.id == f.mask).and_then(|m| m.components.get(f.comp)).is_some_and(|c| c.shape == f.shape) {
                    no_sky.push((f.mask, f.comp, f.made == Made::NewMask));
                }
                continue;
            }
            let Some(m) = d.masks.iter_mut().find(|m| m.id == f.mask) else { continue };
            let single = m.components.len() == 1;
            let Some(c) = m.components.get_mut(f.comp) else { continue };
            // A depth map is independent of its selected distance band.
            let depth = matches!((&c.shape, &f.shape), (MaskShape::DepthRange { seg: None, .. }, MaskShape::DepthRange { seg: None, .. }));
            if c.shape != f.shape && !depth {
                continue;
            }
            let found = match f.person {
                Some(PersonRan::Found(pick)) => Some(pick),
                _ => None,
            };
            match f.seg {
                Ok(Some(seg)) => {
                    // (a shape made again drew its old selection until now)
                    let filled = if f.made == Made::Again { put_seg(&mut c.shape, seg) } else { fill(&mut c.shape, seg) };
                    if filled {
                        fill_detail(&mut c.shape, f.detail, found);
                        changed = true;
                        let refine = model_refine(&c.shape);
                        if f.made.asked() && single && m.refine == 0.0 {
                            m.refine = refine;
                        }
                    }
                }
                Ok(None) => {}
                Err(why) if why == crate::enhance::CANCELLED => {}
                Err(why) => errors.push(format!("{why}; the mask keeps its estimate")),
            }
        }
        // a new sky with none in the photo goes (the mask made for it too, when it was the only shape)
        no_sky.sort_by_key(|&(_, comp, _)| std::cmp::Reverse(comp));
        for (mask, comp, own_mask) in no_sky {
            let Some(i) = d.masks.iter().position(|m| m.id == mask) else { continue };
            d.masks[i].components.remove(comp);
            if own_mask && d.masks[i].components.is_empty() {
                d.masks.remove(i);
                if self.active_mask == Some(mask) {
                    self.active_mask = None;
                }
            }
            changed = true;
        }
        if changed && let Err(e) = self.set_develop(id, d, QUICK_LABEL) {
            errors.push(e.to_string());
            changed = false;
        }
        (changed, errors)
    }
}

/// Answers model runs at once and the same way every time, for tests without the models:
/// Subject a centred ellipse (Background its complement), Sky the top third (with a disc added
/// round each Pick Sky click that adds and taken out round each that removes), an Object
/// ([`TestMasker::object`]) discs round its clicks and its boxes, a landscape part the
/// bottom third, Depth a ramp from far at the top to near at the bottom, and a part of people a
/// disc in the centre, except "shoes", which is found nowhere. With `people`, those are the
/// people on every photo and a part is a disc on each one's face, or on the person a shape's pick
/// settles on ([`people::person_for`]). The Landscape find offers foliage (40 %), the sky (a
/// third) and a building (9 %). `fail` makes the next run fail; `slow_cpu` makes every CPU
/// estimate too slow to admit ([`Session::cpu_estimate`]); `no_sky` finds no sky and
/// `no_landscape` no part of the landscape; `scene_runs` counts the scene model's runs: the finds,
/// and the Sky and Landscape shapes not made from a find's labels; `object_looks` holds the
/// [`Session::segment_key`] each Object selection was made for, in turn.
#[cfg(any(test, feature = "test-masker"))]
#[derive(Clone, Debug, Default)]
pub struct TestMasker {
    pub fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub slow_cpu: bool,
    /// The photo has no sky: Sky selects only what Pick Sky clicks add.
    pub no_sky: bool,
    /// The people on every photo.
    pub people: std::sync::Arc<std::sync::Mutex<Vec<TestPerson>>>,
    pub no_landscape: bool,
    pub scene_runs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub object_looks: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
}

/// A person the test masker finds: their face box (normalized x0, y0, x1, y1, on a square photo)
/// and the colour of their clothes, which they are known by.
#[cfg(any(test, feature = "test-masker"))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TestPerson {
    pub face: [f32; 4],
    pub clothes: [u8; 3],
}

#[cfg(any(test, feature = "test-masker"))]
impl TestMasker {
    /// The people on every photo: each face's body runs from it to the bottom, half a face wider
    /// each side; their signature reads skin over their clothes.
    pub(crate) fn people(&self) -> Vec<li_seg::sam3::people::Person> {
        use li_seg::sam3::people::{Band, Person, Signature, lab};
        let side = li_seg::sam3::MASK;
        let people = self.people.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        people
            .iter()
            .map(|p| {
                let [x0, y0, x1, y1] = p.face;
                let (fw, fh) = (x1 - x0, y1 - y0);
                let body = (0..side * side)
                    .map(|i| {
                        let (x, y) = (((i % side) as f32 + 0.5) / side as f32, ((i / side) as f32 + 0.5) / side as f32);
                        if (x0 - fw / 2.0..x1 + fw / 2.0).contains(&x) && y >= y0 { 0.95 } else { 0.02 }
                    })
                    .collect();
                let band = |rgb| Band { mean: lab(rgb), std: [2.0; 3], fill: 0.8 };
                let signature = Signature::colors([band([220, 180, 150]), band(p.clothes), band(p.clothes)], fw.hypot(fh) / 2f32.sqrt())
                    .expect("a test person's colours and face size are finite");
                Person { face: p.face, body: Some(body), signature, at: [(x0 + x1) / 2.0, (y0 + y1) / 2.0] }
            })
            .collect()
    }

    /// `labelled`: a Sky or Landscape shape made from a find's labels.
    fn run(&self, shape: &MaskShape, kind: Kind, invert: bool, picture: &str, labelled: bool) -> Result<Ran, String> {
        const SIDE: usize = 64;
        if self.fail.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err("the test masker failed".into());
        }
        if matches!(kind, Kind::Sky | Kind::Landscape(_)) && !labelled {
            self.scene_runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let people = self.people();
        let (centres, found) = match shape {
            MaskShape::People { pick: Some(pick), .. } => match people::person_for(pick, picture, &people, 1.0) {
                Ok((i, pick)) => (vec![people[i].at], Some(pick)),
                Err(ask) => return Ok(Ran::Asks(ask, None)),
            },
            _ if people.is_empty() => (vec![[0.5, 0.5]], None),
            _ => (people.iter().map(|p| p.at).collect(), None),
        };
        let map = |f: &dyn Fn(f32, f32) -> f32| -> Vec<f32> {
            (0..SIDE * SIDE).map(|i| f(((i % SIDE) as f32 + 0.5) / SIDE as f32, ((i / SIDE) as f32 + 0.5) / SIDE as f32)).collect()
        };
        let inside = |yes: bool| if yes { 0.95 } else { 0.05 };
        let shoes = matches!(shape, MaskShape::People { parts, .. } if parts.iter().any(|p| p == "shoes"));
        let small = matches!(shape, MaskShape::People { parts, .. } if parts.iter().any(|p| li_seg::sam3::crops::route(p) != li_seg::sam3::crops::Route::Whole));
        if small {
            // the small part a patch over the centre, the whole photo's grid empty
            let patch = SegMask::from_logits_in(
                SIDE,
                &map(&|x, y| inside((x - 0.5).hypot(y - 0.5) < 0.3)).iter().map(|p| (p / (1.0 - p)).ln()).collect::<Vec<_>>(),
                [0.45, 0.45, 0.55, 0.55],
            );
            return Ok(Ran::Selected((to_segmask(&[0.0], 1, 1, false, 1), vec![patch]), found));
        }
        let prob = match kind {
            Kind::Subject => map(&|x, y| inside(((x - 0.5) / 0.3).powi(2) + ((y - 0.5) / 0.35).powi(2) < 1.0)),
            Kind::Sky => {
                let picks = sky_picks(shape);
                let near = |x: f32, y: f32, want: bool| picks.iter().any(|(p, adds)| *adds == want && (x - p[0]).hypot(y - p[1]) < 0.05);
                map(&|x, y| inside(((y < 1.0 / 3.0 && !self.no_sky) || near(x, y, true)) && !near(x, y, false)))
            }
            Kind::Landscape(_) => map(&|_, y| inside(y > 2.0 / 3.0)),
            Kind::Depth => map(&|_, y| 1.0 - y),
            Kind::Parts => map(&|x, y| inside(!shoes && centres.iter().any(|c| (x - c[0]).hypot(y - c[1]) < 0.15))),
        };
        Ok(Ran::Selected((to_segmask(&prob, SIDE, SIDE, invert, SIDE), vec![]), found))
    }

    /// What the Landscape find offers, the largest first, as the model's labels do.
    fn landscape(&self) -> Result<Vec<li_seg::landscape::Offer>, String> {
        use li_seg::landscape::{Class, Offer, Part};
        if self.fail.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err("the test masker failed".into());
        }
        self.scene_runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let offer = |class, share, found: bool| found.then_some(Offer { class, share });
        Ok([
            offer(Class::Part(Part::Foliage), 0.4, !self.no_landscape),
            offer(Class::Sky, 1.0 / 3.0, !self.no_sky),
            offer(Class::Part(Part::Building), 0.09, !self.no_landscape),
        ]
        .into_iter()
        .flatten()
        .collect())
    }

    /// An Object selection: a disc of radius 0.05 around each click that includes and inside
    /// each box, less a disc around each click that excludes.
    pub(crate) fn object(&self, prompts: &[li_seg::sam::Prompt]) -> SegMask {
        use li_seg::sam::Prompt;
        const SIDE: usize = 64;
        let near = |x: f32, y: f32, px: f32, py: f32| (x - px).hypot(y - py) < 0.05;
        let prob: Vec<f32> = (0..SIDE * SIDE)
            .map(|i| {
                let (x, y) = (((i % SIDE) as f32 + 0.5) / SIDE as f32, ((i / SIDE) as f32 + 0.5) / SIDE as f32);
                let has = |want: bool| {
                    prompts.iter().any(|p| match *p {
                        Prompt::Point { x: px, y: py, positive } => positive == want && near(x, y, px, py),
                        Prompt::Box { x0, y0, x1, y1 } => want && (x0..=x1).contains(&x) && (y0..=y1).contains(&y),
                    })
                };
                if has(true) && !has(false) { 0.95 } else { 0.05 }
            })
            .collect();
        to_segmask(&prob, SIDE, SIDE, false, SIDE)
    }
}

/// A `w × h` probability map as a `side`² logit grid over the whole photo (`invert`: 1 − p). The
/// probabilities are area-averaged into the grid's cells before they become logits, so a thin
/// structure keeps its share of a cell instead of being sampled in or out.
pub fn to_segmask(prob: &[f32], w: usize, h: usize, invert: bool, side: usize) -> SegMask {
    let grid = li_raster::GrayFrame { width: w, height: h, data: prob.to_vec() }.resize(side, side, Filter::Box);
    let logits: Vec<f32> = grid
        .data
        .iter()
        .map(|p| {
            let p = if invert { 1.0 - p } else { *p }.clamp(1e-6, 1.0 - 1e-6);
            (p / (1.0 - p)).ln()
        })
        .collect();
    SegMask::from_logits(side, &logits)
}

#[cfg(test)]
mod tests;
