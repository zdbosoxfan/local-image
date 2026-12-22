//! AI masks: Object selections from clicks and boxes, made by SAM 2.1 (`li_seg::sam`, Hiera
//! small, the onnx-community export) on ONNX Runtime, in every build.
//!
//! **Nothing requires the model.** The user downloads it from Preferences › AI › On-device Tools
//! or when the Masking panel offers it (`ai.model.download`). Without it, Object requests fail with a clear
//! "not installed" error; renders and exports never touch it (stored segmentations are plain
//! data in the develop settings).
//!
//! The model sees the photo as developed, uncropped and without masks, at 1024 px — the frame
//! mask coordinates live in — so a stored segmentation lines up with the photo at any size. The
//! photo is embedded once for its key (the photo and every edit that changes its pixels); each
//! click or box after that runs only the decoder. Requests run on one worker thread
//! ([`worker`]); the session talks to it over channels and never waits on a lock. With
//! [`Segmenter::background`] (the desktop app) commands return at once and
//! [`Session::segment_poll`] applies the results; without it (CLI, MCP, tests) they wait.

mod worker;

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, MaskShape, SegMask};
use lightcraft_geom::Point;

use crate::Session;
use crate::quickseg::{Model, mask_geometry};

/// Long edge of the image the model sees.
pub const INPUT_EDGE: usize = 1024;
/// How errors about a missing model start (the UI offers the download on it).
pub const NOT_INSTALLED: &str = "The Object Selection model (SAM 2.1) is not installed";
/// Longest a waiting command (CLI, MCP) waits for the model.
const WAIT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Most clicks and boxes one Object selection takes.
pub const MAX_CLICKS: usize = 64;
/// Side of the stored grid of an Object selection (the decoder's own).
const GRID: usize = 256;

/// One click of an Object selection (normalized image coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Click {
    pub at: Point,
    pub include: bool,
}

/// The model's prompts for `clicks` and `boxes` (two opposite corners each).
fn prompts(clicks: &[Click], boxes: &[[Point; 2]]) -> Vec<li_seg::sam::Prompt> {
    let at = |v: f64| v as f32;
    clicks
        .iter()
        .map(|c| li_seg::sam::Prompt::Point { x: at(c.at.x), y: at(c.at.y), positive: c.include })
        .chain(boxes.iter().map(|[a, b]| li_seg::sam::Prompt::Box {
            x0: at(a.x.min(b.x)),
            y0: at(a.y.min(b.y)),
            x1: at(a.x.max(b.x)),
            y1: at(a.y.max(b.y)),
        }))
        .collect()
}

/// What a request's result is for (how [`Session::segment_poll`] applies it).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tag {
    /// A command waiting for the result itself.
    Wait,
    /// Load the model and embed the photo ahead of the first click.
    Prepare,
    /// Object clicks and boxes on component `comp` of mask `mask`. `live`: a box still being
    /// dragged; the last result of a drag ends its one undo step. `geometry`: the photo's
    /// [`mask_geometry`] the points were picked in.
    Clicks { photo: PhotoId, mask: u32, comp: usize, hint: Vec<Point>, exclude: Vec<Point>, boxes: Vec<[Point; 2]>, live: bool, geometry: String },
    /// An Object's clicks and boxes pasted, synced or applied from a preset onto their photo:
    /// filled in while the component still holds them and nothing selected.
    Transferred(PendingClicks),
}

/// Object clicks and boxes sent to the worker and not applied yet (background mode): further
/// clicks add to these, and the loupe shows them.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingClicks {
    pub photo: PhotoId,
    pub mask: u32,
    pub comp: usize,
    pub hint: Vec<Point>,
    pub exclude: Vec<Point>,
    pub boxes: Vec<[Point; 2]>,
}

/// What [`Session::segment_poll`] did.
#[derive(Debug, Default)]
pub struct Polled {
    /// A mask changed.
    pub changed: bool,
    /// Errors and notices from background work, for the user.
    pub messages: Vec<String>,
}

/// Object requests in flight and the worker that runs them.
pub struct Segmenter {
    /// Run requests in the background and apply them in [`Session::segment_poll`] (the
    /// desktop app); otherwise commands wait for their result (CLI, MCP, tests).
    pub background: bool,
    /// The clicks on their way, and the photo's [`mask_geometry`] they were picked in.
    pending: Option<(PendingClicks, String)>,
    /// The component whose last box is still being dragged (`mask.objectBox {live: true}`).
    live_box: Option<(PhotoId, u32, usize)>,
    messages: Vec<String>,
    worker: worker::Worker,
    results: (std::sync::mpsc::Sender<worker::Outcome>, std::sync::mpsc::Receiver<worker::Outcome>),
}

impl Default for Segmenter {
    fn default() -> Self {
        Segmenter {
            background: false,
            pending: None,
            live_box: None,
            messages: Vec::new(),
            worker: worker::Worker::default(),
            results: std::sync::mpsc::channel(),
        }
    }
}

impl Segmenter {
    /// Whether requests are queued or running (loading, embedding the photo, a click…).
    pub fn busy(&self) -> bool {
        self.worker.pending() > 0
    }

    /// Whether the slow part runs now: loading the model or embedding a photo.
    pub fn analyzing(&self) -> bool {
        self.worker.encoding()
    }

    /// Clicks waiting for their segmentation.
    pub fn pending_clicks(&self) -> Option<&PendingClicks> {
        self.pending.as_ref().map(|(picks, _)| picks)
    }

    /// Whether a box for `at` takes the place of the last of `boxes`: the box still being dragged.
    pub(crate) fn replaces_live_box(&self, at: (PhotoId, u32, usize), boxes: &[[Point; 2]]) -> bool {
        self.live_box == Some(at) && !boxes.is_empty()
    }

    /// Where a box of component (`photo`, `mask`, `comp`) goes in `boxes`: it replaces the last
    /// one while that is still being dragged, else it is added. `live`: this box is still being
    /// dragged.
    pub(crate) fn place_box(&mut self, at: (PhotoId, u32, usize), boxes: &mut Vec<[Point; 2]>, new: [Point; 2], live: bool) {
        if self.replaces_live_box(at, boxes) {
            boxes.pop();
        }
        boxes.push(new);
        self.live_box = live.then_some(at);
    }
}

/// Mix `v` into a 64-bit hash.
fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0100_0000_01b3).rotate_left(29)
}

pub(crate) fn clicks_of(include: &[Point], exclude: &[Point]) -> Vec<Click> {
    include.iter().map(|p| Click { at: *p, include: true }).chain(exclude.iter().map(|p| Click { at: *p, include: false })).collect()
}

impl Session {
    /// The key and settings of photo `id` as the model sees it: its look without masks and before
    /// Remove ([`lightcraft_develop::SegMask`]), uncropped.
    pub(crate) fn segment_key(&self, id: PhotoId) -> Option<(u64, DevelopSettings)> {
        self.segment_key_with(id, &self.catalog.photo(id)?.develop)
    }

    /// [`Session::segment_key`] of photo `id` developed with `settings` instead of its own.
    fn segment_key_with(&self, id: PhotoId, settings: &DevelopSettings) -> Option<(u64, DevelopSettings)> {
        let mut d = settings.clone();
        d.masks.clear();
        d.spots.clear();
        Some((self.look_key(id, &d)?, d))
    }

    /// The key of photo `id` seen with settings `d` (its masks and Remove left out): what the
    /// models' kept results of a photo are known by.
    pub(crate) fn look_key(&self, id: PhotoId, d: &DevelopSettings) -> Option<u64> {
        let content = crate::media::content_key(self.catalog.photo(id)?);
        let mut h = mix(0xcbf2_9ce4_8422_2325, d.hash64());
        h = mix(h, id.0);
        for b in content.bytes() {
            h = mix(h, u64::from(b));
        }
        Some(h)
    }

    /// What answers Object requests: the test masker when one is set, else the model folder
    /// when SAM 2.1 is installed there; otherwise why not, for the user.
    pub(crate) fn object_model(&self) -> Result<Model, String> {
        #[cfg(any(test, feature = "test-masker"))]
        if let Some(masker) = &self.test_masker {
            return Ok(Model::Test(masker.clone()));
        }
        let dir = self.quick_seg_dir.clone().ok_or("no model folder is set for Object Selection")?;
        if li_seg::installed_bytes(&dir, li_seg::Group::Objects.official()).is_none() {
            return Err(format!("{NOT_INSTALLED}: download it in Preferences › AI › On-device Tools, or when the Masking panel offers it."));
        }
        Ok(Model::Dir(dir))
    }

    /// Whether Object requests can run: why not, for the user (no model folder, or SAM 2.1 is
    /// not installed in it).
    pub fn object_ready(&self) -> Result<(), String> {
        self.object_model().map(drop)
    }

    /// A worker request about photo `id` as developed with `settings` (`None`: its own). The render
    /// job for its model input goes along; the worker runs it only when it doesn't hold the photo
    /// already.
    fn segment_job(
        &mut self,
        id: PhotoId,
        settings: Option<&DevelopSettings>,
        kind: worker::Kind,
        tag: Tag,
        reply: std::sync::mpsc::Sender<worker::Outcome>,
    ) -> Result<worker::Job, String> {
        let model = self.object_model()?;
        let seen = match settings {
            Some(settings) => self.segment_key_with(id, settings),
            None => self.segment_key(id),
        };
        let (key, d) = seen.ok_or("no such photo")?;
        let p = self.catalog.photo(id).ok_or("no such photo")?;
        let missing = match &p.source {
            lightcraft_catalog::Source::File { path } if !std::path::Path::new(path).exists() => Some(path.clone()),
            _ => None,
        };
        let render = self.preview_job(id, INPUT_EDGE, INPUT_EDGE, false, &d).ok_or("no such photo")?;
        Ok(worker::Job { model, key, render: Some(render), missing, kind, tag, reply })
    }

    /// Send a request and wait for its result (CLI, MCP, tests; or when not in background mode).
    fn segment_wait(&mut self, id: PhotoId, settings: Option<&DevelopSettings>, kind: worker::Kind) -> Result<Option<SegMask>, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let job = self.segment_job(id, settings, kind, Tag::Wait, tx)?;
        self.segmenter.worker.submit(job)?;
        match rx.recv_timeout(WAIT) {
            Ok(o) => o.result,
            Err(_) => Err("the AI model took too long; try again".into()),
        }
    }

    /// Send a request whose result [`Session::segment_poll`] applies.
    fn segment_queue(&mut self, id: PhotoId, settings: Option<&DevelopSettings>, kind: worker::Kind, tag: Tag) -> Result<(), String> {
        let reply = self.segmenter.results.0.clone();
        let job = self.segment_job(id, settings, kind, tag, reply)?;
        self.segmenter.worker.submit(job)
    }

    /// Start preparing photo `id` for Object masks (load the model, embed the image), so the
    /// first click is fast. In background mode it returns at once.
    pub fn segment_prepare(&mut self, id: PhotoId) -> Result<(), String> {
        if self.segmenter.background {
            return self.segment_queue(id, None, worker::Kind::Prepare, Tag::Prepare);
        }
        self.segment_wait(id, None, worker::Kind::Prepare).map(drop)
    }

    /// Segment the object `clicks` and `boxes` pick on photo `id` as developed with `settings`
    /// (`None`: its own), waiting for the model.
    pub fn segment_clicks(
        &mut self,
        id: PhotoId,
        settings: Option<&DevelopSettings>,
        clicks: &[Click],
        boxes: &[[Point; 2]],
    ) -> Result<SegMask, String> {
        self.object_model()?;
        if boxes.is_empty() && !clicks.iter().any(|c| c.include) {
            return Err("click the object to include it first".into());
        }
        self.segment_wait(id, settings, worker::Kind::Prompts(prompts(clicks, boxes)))?.ok_or_else(|| "nothing was selected".to_string())
    }

    /// Whether the points of photo `id`'s masks are still in `geometry` ([`mask_geometry`]): it was
    /// not turned and its geometry and lens corrections are the same.
    fn in_geometry(&self, id: PhotoId, geometry: &str) -> bool {
        self.develop_of(id).is_some_and(|d| mask_geometry(&d) == geometry)
    }

    /// The clicks and boxes on their way for component `at` (photo, mask, component) that a
    /// further one builds on: none once the photo's geometry changed, as they will be dropped.
    pub(crate) fn picks_to_build_on(&self, at: (PhotoId, u32, usize)) -> Option<&PendingClicks> {
        let (picks, geometry) = self.segmenter.pending.as_ref()?;
        ((picks.photo, picks.mask, picks.comp) == at && self.in_geometry(picks.photo, geometry)).then_some(picks)
    }

    /// Background mode: queue Object clicks and boxes for component `comp` of mask `mask`; the
    /// result (clicks, boxes and segmentation, one undo step) is applied by
    /// [`Session::segment_poll`]. `live`: a box still being dragged.
    pub(crate) fn segment_clicks_later(
        &mut self,
        id: PhotoId,
        at: (u32, usize),
        hint: Vec<Point>,
        exclude: Vec<Point>,
        boxes: Vec<[Point; 2]>,
        live: bool,
    ) -> Result<(), String> {
        self.object_model()?;
        if hint.is_empty() && boxes.is_empty() {
            return Err("click the object to include it first".into());
        }
        let (mask, comp) = at;
        let develop = self.develop_of(id).ok_or("no such photo")?;
        let geometry = mask_geometry(&develop);
        let kind = worker::Kind::Prompts(prompts(&clicks_of(&hint, &exclude), &boxes));
        let tag = Tag::Clicks {
            photo: id,
            mask,
            comp,
            hint: hint.clone(),
            exclude: exclude.clone(),
            boxes: boxes.clone(),
            live,
            geometry: geometry.clone(),
        };
        self.segment_queue(id, None, kind, tag)?;
        self.segmenter.pending = Some((PendingClicks { photo: id, mask, comp, hint, exclude, boxes }, geometry));
        Ok(())
    }

    /// Background mode: queue the Object `picks` pasted, synced or applied from a preset with the
    /// photo's incoming `settings`; the selection is filled in by [`Session::segment_poll`] (one
    /// "AI Mask" step), so the app's thread never waits for the model.
    pub(crate) fn segment_transferred_later(&mut self, picks: PendingClicks, settings: &DevelopSettings) -> Result<(), String> {
        self.object_model()?;
        let kind = worker::Kind::Prompts(prompts(&clicks_of(&picks.hint, &picks.exclude), &picks.boxes));
        self.segment_queue(picks.photo, Some(settings), kind, Tag::Transferred(picks))
    }

    /// Apply finished background requests (to masks that haven't changed since) and collect
    /// their messages. Cheap when nothing is pending: call it every frame.
    pub fn segment_poll(&mut self) -> Polled {
        let mut polled = Polled { messages: std::mem::take(&mut self.segmenter.messages), ..Default::default() };
        // (before draining: a worker that is idle now has sent everything)
        let idle = !self.segmenter.busy();
        let done: Vec<worker::Outcome> = self.segmenter.results.1.try_iter().collect();
        for o in done {
            self.apply_segment_outcome(o, &mut polled);
        }
        // clicks whose request was lost (the worker restarted) aren't pending forever
        if idle {
            self.segmenter.pending = None;
        }
        polled
    }

    fn apply_segment_outcome(&mut self, o: worker::Outcome, polled: &mut Polled) {
        if o.superseded {
            return;
        }
        match o.tag {
            Tag::Wait => {}
            Tag::Prepare => {
                if let Err(e) = o.result {
                    polled.messages.push(e);
                }
            }
            Tag::Clicks { photo, mask, comp, hint, exclude, boxes, live, geometry } => {
                let latest = (PendingClicks { photo, mask, comp, hint, exclude, boxes }, geometry);
                if self.segmenter.pending.as_ref() != Some(&latest) {
                    return; // newer clicks are on their way
                }
                self.segmenter.pending = None;
                let (picks, geometry) = latest;
                let applied = match o.result {
                    // the points name other places on the photo as it is now
                    Ok(Some(_)) if !self.in_geometry(photo, &geometry) => Ok(()),
                    Ok(Some(seg)) => self.set_object(photo, (mask, comp), picks, seg).map(|()| polled.changed = true).map_err(|e| e.to_string()),
                    Ok(None) => Ok(()),
                    Err(e) => Err(e),
                };
                if !live && self.interaction.as_ref().is_some_and(|i| i.photo == photo && i.label == OBJECT_LABEL) {
                    // the dragged box's last result: its one undo step
                    if let Err(e) = self.end_interaction() {
                        polled.messages.push(e.to_string());
                    }
                }
                if let Err(e) = applied {
                    polled.messages.push(e);
                }
            }
            Tag::Transferred(picks) => {
                let filled = o.result.and_then(|seg| match seg {
                    Some(seg) => self.fill_transferred(picks, seg).map_err(|e| e.to_string()),
                    None => Ok(false),
                });
                match filled {
                    Ok(filled) => polled.changed |= filled,
                    // as when the recompute waited: the source photo's selection does not fit, so it stays empty
                    Err(e) => log::warn!("{}: {e}", crate::quickseg::QUICK_LABEL),
                }
            }
        }
    }

    /// Fill a transferred Object with `seg` when its component still holds `picks` and nothing
    /// selected. Whether it did.
    fn fill_transferred(&mut self, picks: PendingClicks, seg: SegMask) -> crate::Result<bool> {
        let Some(d) = self.develop_of(picks.photo) else { return Ok(false) };
        let mut d = (*d).clone();
        let Some(c) = d.masks.iter_mut().find(|m| m.id == picks.mask).and_then(|m| m.components.get_mut(picks.comp)) else { return Ok(false) };
        match &mut c.shape {
            MaskShape::Object { hint, exclude, boxes, seg: s @ None, .. }
                if *hint == picks.hint && *exclude == picks.exclude && *boxes == picks.boxes =>
            {
                *s = Some(seg);
            }
            _ => return Ok(false),
        }
        self.set_develop(picks.photo, d, crate::quickseg::QUICK_LABEL)?;
        Ok(true)
    }

    /// Component `comp` of mask `mask` on photo `id` becomes the Object `picks` and `seg` select
    /// (its edge kept; zoomed-in passes from an older model dropped).
    pub(crate) fn set_object(&mut self, id: PhotoId, (mask, comp): (u32, usize), picks: PendingClicks, seg: SegMask) -> crate::Result<()> {
        let Some(d) = self.develop_of(id) else { return Ok(()) };
        let mut d = (*d).clone();
        let Some(c) = d.masks.iter_mut().find(|m| m.id == mask).and_then(|m| m.components.get_mut(comp)) else { return Ok(()) };
        let MaskShape::Object { edge, .. } = c.shape else { return Ok(()) };
        c.shape = MaskShape::Object { hint: picks.hint, exclude: picks.exclude, boxes: picks.boxes, seg: Some(seg), detail: vec![], edge };
        self.set_develop(id, d, OBJECT_LABEL)
    }
}

/// The undo step of an Object click or box.
pub(crate) const OBJECT_LABEL: &str = "Object Mask";
