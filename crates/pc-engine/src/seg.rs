//! local-image: learned segmentation (`li-seg`) behind Select › Subject, Remove Background (the
//! subject model, BiRefNet or a custom one) and the Object Selection tool (SAM 2.1 for clicks and
//! boxes, else the subject model for a click). It is used when a model is installed (Settings ›
//! AI tools); otherwise those commands keep PhotoCraft's classical saliency + GrabCut.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use photocraft_algo::selection::{self as sel, Region};
use photocraft_doc::{AlphaChannel, ColorMode, Document, GlobalLight, Layer, LayerId, Pattern, SampleType, Surface};
use photocraft_geom::Rect;
use serde_json::Value;

/// Where segmentation models live: `<AI model folder>/segmentation/`.
pub fn models_dir() -> PathBuf {
    li_ai::AiSettings::cached_model_dir()
}

/// The installed model the commands would use, if any.
pub fn installed() -> Option<li_seg::InUse> {
    li_seg::Group::Subject.in_use(&models_dir())
}

/// The subject model `"engine"` asks for: `auto` (the installed one, if any), `classic` (none) or
/// `learned` (an error without a model). Any other value is an error.
pub fn requested_model(p: &Value) -> std::result::Result<Option<SubjectModel>, String> {
    match p.get("engine").and_then(Value::as_str).unwrap_or("auto") {
        "auto" => Ok(SubjectModel::current()),
        "classic" => Ok(None),
        "learned" => SubjectModel::current().map(Some).ok_or_else(|| "no selection model is installed (Edit › Preferences › Local AI…)".into()),
        other => Err(format!("unknown engine {other:?}: expected auto, classic or learned")),
    }
}

/// 8-bit RGBA of `layer` (or the composite with `all_layers`, or when it has no pixels).
fn rgba8(doc: &Document, layer: Option<LayerId>, all_layers: bool) -> (Rect, Vec<u8>) {
    let area = doc.bounds();
    let px: Vec<[u8; 4]> = match (all_layers, layer.and_then(|id| doc.layer(id)).and_then(|l| l.surface())) {
        (false, Some(surf)) => sel::rgba8_image(surf, area),
        _ => {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            photocraft_compose::render(doc, area).px.iter().map(|p| p.map(q)).collect()
        }
    };
    (area, px.into_flattened())
}

/// The pixels a model samples, by value: the layer's own surface, or everything the composite is
/// rendered from. Unchanged pixels share their tiles, so the comparison is cheap. Selection and
/// view changes don't touch it, so the next Object Selection click finds what the last one kept.
#[derive(PartialEq)]
enum PixelKey {
    Layer {
        area: Rect,
        surface: Surface,
    },
    Composite {
        area: Rect,
        layers: Vec<Layer>,
        channels: Vec<AlphaChannel>,
        patterns: Vec<Pattern>,
        mode: ColorMode,
        depth: SampleType,
        icc_profile: Option<Arc<Vec<u8>>>,
        global_light: GlobalLight,
        text_gamma: f32,
    },
}

impl PixelKey {
    fn new(doc: &Document, layer: Option<LayerId>, all_layers: bool) -> Self {
        let area = doc.bounds();
        match layer.and_then(|id| doc.layer(id)).and_then(|l| l.surface()).filter(|_| !all_layers) {
            Some(surface) => Self::Layer { area, surface: surface.clone() },
            None => Self::Composite {
                area,
                layers: doc.layers.clone(),
                channels: doc.channels.clone(),
                patterns: doc.patterns.clone(),
                mode: doc.mode,
                depth: doc.depth,
                icc_profile: doc.icc_profile.clone(),
                global_light: doc.global_light,
                text_gamma: photocraft_compose::psblend::text_gamma(),
            },
        }
    }
}

/// The pixels last sampled for SAM 2.1 and their hash. One entry, replaced when the pixels change.
type HashCache = Mutex<Option<(PixelKey, u64)>>;
static SAM_PIXELS: HashCache = Mutex::new(None);

/// The hash of `key`'s pixels: the kept one, or that of `build()`'s image, which is returned too.
fn pixel_hash(cache: &HashCache, key: PixelKey, build: impl FnOnce() -> (Rect, Vec<u8>)) -> (u64, Option<Vec<u8>>) {
    if let Some((_, hash)) = cache.lock().unwrap_or_else(PoisonError::into_inner).as_ref().filter(|(k, _)| *k == key) {
        return (*hash, None);
    }
    // The lock is not held while the composite renders.
    let (area, rgba) = build();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (area.width(), area.height(), &rgba).hash(&mut hasher);
    let hash = hasher.finish();
    *cache.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, hash));
    (hash, Some(rgba))
}

/// The subject model a command uses. It is resolved on the caller's thread when the command
/// starts (so a test's [`mock_subject_model_on_thread`] reaches the job's worker) and moved into
/// the job; the worker loads the model itself.
#[derive(Clone)]
pub struct SubjectModel(ModelKind);

#[derive(Clone)]
enum ModelKind {
    Installed(Box<li_seg::ModelSnapshot>),
    Mock(Arc<MockModel>),
}

impl ModelKind {
    fn is_current(&self) -> bool {
        match self {
            Self::Installed(snapshot) => snapshot.is_current(),
            Self::Mock(_) => true,
        }
    }
}

impl PartialEq for SubjectModel {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (ModelKind::Installed(a), ModelKind::Installed(b)) => a == b,
            (ModelKind::Mock(a), ModelKind::Mock(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl SubjectModel {
    /// The model the commands would use now (a test's mock on this thread first), if any.
    pub fn current() -> Option<Self> {
        if let Some(m) = MOCK.with(|m| m.borrow().clone()) {
            return Some(Self(ModelKind::Mock(m)));
        }
        li_seg::snapshot(li_seg::Group::Subject, &models_dir()).map(|snapshot| Self(ModelKind::Installed(Box::new(snapshot))))
    }

    /// Foreground probability (0–1) at the image's size, or `Ok(None)` when the model sees no clear
    /// subject. `Err` when `cancel` was set (the model stops at its next stage) or the model failed
    /// to load or run (logged): neither is an answer to remember for these pixels.
    fn predict(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> std::result::Result<Option<Vec<f32>>, NoAnswer> {
        match &self.0 {
            ModelKind::Installed(snapshot) => {
                let seg = match snapshot.segmenter() {
                    Ok(Some(seg)) => seg,
                    Ok(None) => return Err(NoAnswer),
                    Err(e) => return Err(failed("subject", &e)),
                };
                seg.predict_with_cancel(rgba, w, h, cancel).map_err(|e| if li_seg::is_cancelled(&e) { NoAnswer } else { failed("subject", &e) })
            }
            ModelKind::Mock(m) => m.predict(rgba, w, h, cancel).map_err(|_| NoAnswer),
        }
    }
}

/// A model run that gave no answer: cancelled, or the model failed.
struct NoAnswer;

fn failed(what: &str, e: &anyhow::Error) -> NoAnswer {
    log::warn!("The {what} model failed: {e:#}");
    NoAnswer
}

/// Headless-test stand-in for the subject model: counts its runs and can hold each run until a
/// gate opens (so a test can see the job pending, cancel it or edit the document meanwhile).
#[doc(hidden)]
pub struct MockModel {
    calls: AtomicUsize,
    gate: Option<Arc<AtomicBool>>,
    map: Box<dyn Fn(usize, usize) -> Option<Vec<f32>> + Send + Sync>,
}

impl MockModel {
    /// A model whose map for a `w`×`h` image is `map(w, h)` (row-major, 0–1; `None`: no clear
    /// subject); `gate` (if any) holds every run until it is set.
    pub fn new(gate: Option<Arc<AtomicBool>>, map: impl Fn(usize, usize) -> Option<Vec<f32>> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { calls: AtomicUsize::new(0), gate, map: Box::new(map) })
    }

    /// How many times the model ran.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn predict(&self, _rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> std::result::Result<Option<Vec<f32>>, lightcraft_sysmem::jobs::Cancelled> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.gate {
            // Bounded, so a failed test can't leave a worker spinning forever. Like the real
            // model, a cancel stops the run while it waits.
            let t = std::time::Instant::now();
            while !gate.load(Ordering::SeqCst) && !cancel.load(Ordering::Relaxed) && t.elapsed() < std::time::Duration::from_secs(60) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(lightcraft_sysmem::jobs::Cancelled);
        }
        Ok((self.map)(w, h))
    }
}

thread_local! {
    static MOCK: std::cell::RefCell<Option<Arc<MockModel>>> = const { std::cell::RefCell::new(None) };
}

/// Headless-test hook: commands started on this thread use `model` as the subject model
/// (`None` restores the installed one). Other threads (other tests) are unaffected.
#[doc(hidden)]
pub fn mock_subject_model_on_thread(model: Option<Arc<MockModel>>) {
    MOCK.with(|m| *m.borrow_mut() = model);
}

/// The tight region of the non-zero coverage in `prob` (over `area`).
pub fn region(area: Rect, prob: &[f32]) -> Option<Region> {
    let w = area.width() as usize;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (i, v) in prob.iter().enumerate() {
        if *v >= 1.0 / 255.0 {
            let (x, y) = (i % w, i / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
    }
    if x0 == usize::MAX {
        return None;
    }
    let bw = x1 - x0 + 1;
    let mut mask = Vec::with_capacity(bw * (y1 - y0 + 1));
    for y in y0..=y1 {
        mask.extend(prob[y * w + x0..=y * w + x1].iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
    }
    Some(Region { bbox: Rect::new(area.x0 + x0 as i32, area.y0 + y0 as i32, area.x0 + x1 as i32 + 1, area.y0 + y1 as i32 + 1), mask })
}

/// Select Subject with `model`; `None` too when `cancel` stopped the model.
pub fn subject_with(model: &SubjectModel, doc: &Document, layer: Option<LayerId>, all_layers: bool, cancel: &AtomicBool) -> Option<Region> {
    let p = probability_with(model, doc, layer, all_layers, cancel)?;
    region(p.0, &p.1)
}

/// What the Object Selection tool selects with, resolved on the caller's thread like
/// [`SubjectModel`]: SAM 2.1 (the models folder) when it is installed and no test's mock subject
/// model is set on this thread, else the subject model, for clicks only.
#[derive(Clone)]
pub enum ObjectModel {
    Sam(PathBuf),
    Subject(SubjectModel),
}

impl ObjectModel {
    /// The model the tool would use now, if any.
    pub fn current() -> Option<Self> {
        let dir = models_dir();
        if MOCK.with(|m| m.borrow().is_none()) && li_seg::Group::Objects.in_use(&dir).is_some() {
            return Some(Self::Sam(dir));
        }
        SubjectModel::current().map(Self::Subject)
    }
}

/// The object SAM 2.1 picks with `prompt` on the pixels the tool samples: the decoder's map cut
/// at one half. `Ok(None)`: nothing picked, or SAM 2.1 is not installed; `Err`: it cannot run here
/// (the reason), or `cancel` stopped it ([`li_seg::is_cancelled`]). The image is embedded once per
/// pixel state, so further clicks on the same pixels run only the decoder.
pub fn sam_object(
    models_dir: &Path,
    doc: &Document,
    layer: Option<LayerId>,
    all_layers: bool,
    prompt: li_seg::sam::Prompt,
    cancel: &AtomicBool,
) -> anyhow::Result<Option<Region>> {
    let area = doc.bounds();
    let (w, h) = (area.width() as usize, area.height() as usize);
    let build = || rgba8(doc, layer, all_layers);
    let (hash, built) = pixel_hash(&SAM_PIXELS, PixelKey::new(doc, layer, all_layers), build);
    // The embedding can be gone (unloaded while idle) though the pixels are still the same.
    let rgba = || built.unwrap_or_else(|| build().1);
    let Some(prob) = li_seg::sam::select(models_dir, hash, rgba, w, h, &[prompt], cancel)? else { return Ok(None) };
    let cut: Vec<f32> = prob.iter().map(|&v| if v >= 0.5 { 1.0 } else { 0.0 }).collect();
    Ok(region(area, &cut))
}

/// The object under document point `(x, y)` (an Object Selection click without SAM 2.1): the
/// connected part of `model`'s salient map around the click. Repeated clicks on the same pixels reuse the map; `None`
/// too when `cancel` stopped the model.
pub fn object_at_with(model: &SubjectModel, doc: &Document, layer: Option<LayerId>, all_layers: bool, x: i32, y: i32, cancel: &AtomicBool) -> Option<Region> {
    if !doc.bounds().contains(x, y) {
        return None;
    }
    let p = probability_with(model, doc, layer, all_layers, cancel)?;
    let (area, prob) = (p.0, &p.1);
    let (w, h) = (area.width() as usize, area.height() as usize);
    let obj = li_seg::object_at(prob, w, h, (x - area.x0) as usize, (y - area.y0) as usize)?;
    region(area, &obj)
}

/// What a subject probability map was computed from: the model and the sampled pixels.
#[derive(PartialEq)]
struct ProbKey {
    model: SubjectModel,
    pixels: PixelKey,
}

impl ProbKey {
    fn new(model: &SubjectModel, doc: &Document, layer: Option<LayerId>, all_layers: bool) -> Self {
        Self { model: model.clone(), pixels: PixelKey::new(doc, layer, all_layers) }
    }
}

/// A computed map (or "no clear subject"), shared by Quick Selection's prior, Object Selection's
/// clicks, Select Subject and Remove Background. One entry: a 24 MP map is about 96 MB.
type SubjectMap = Option<Arc<(Rect, Vec<f32>)>>;
type ProbCache = Mutex<Option<(ProbKey, SubjectMap)>>;
static PROBABILITY: ProbCache = Mutex::new(None);

/// The cached map for these pixels: `Some(map)` on a hit (the map itself may be `None`: the model
/// found no clear subject), `None` when the model would have to run.
pub fn cached_probability(model: &SubjectModel, doc: &Document, layer: Option<LayerId>, all_layers: bool) -> Option<SubjectMap> {
    if !model.0.is_current() {
        return None;
    }
    let key = ProbKey::new(model, doc, layer, all_layers);
    lookup(&key)
}

fn lookup(key: &ProbKey) -> Option<SubjectMap> {
    lookup_in(&PROBABILITY, key)
}

fn lookup_in(cache: &ProbCache, key: &ProbKey) -> Option<SubjectMap> {
    let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    cache.as_ref().filter(|(k, _)| k == key).map(|(_, v)| v.clone())
}

/// Foreground probability over the canvas from `model`: once per pixel state, later calls on the
/// same pixels reuse it. Runs the model on the calling thread (a job's worker); `cancel` (the job's
/// flag) stops the model at its next stage, and then nothing is cached and the result is `None`.
pub fn probability_with(model: &SubjectModel, doc: &Document, layer: Option<LayerId>, all_layers: bool, cancel: &AtomicBool) -> SubjectMap {
    if !model.0.is_current() {
        return None;
    }
    let key = ProbKey::new(model, doc, layer, all_layers);
    if let Some(hit) = lookup(&key) {
        return hit;
    }
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let (area, rgba) = rgba8(doc, layer, all_layers);
    let (w, h) = (area.width() as usize, area.height() as usize);
    let Ok(prob) = model.predict(&rgba, w, h, cancel) else { return None };
    if !model.0.is_current() {
        return None;
    }
    let map = prob.map(|prob| Arc::new((area, prob)));
    // The lock is not held while the model runs.
    *PROBABILITY.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, map.clone()));
    map
}

/// The sky model a command uses; like [`SubjectModel`] it is resolved on the caller's thread (so a
/// test's [`mock_sky_model_on_thread`] reaches the job's worker) and moved into the job.
#[derive(Clone)]
pub struct SkyModel(ModelKind);

impl SkyModel {
    /// The model the commands would use now (a test's mock on this thread first), if any.
    pub fn current() -> Option<Self> {
        if let Some(m) = SKY_MOCK.with(|m| m.borrow().clone()) {
            return Some(Self(ModelKind::Mock(m)));
        }
        li_seg::snapshot(li_seg::Group::Sky, &models_dir()).map(|snapshot| Self(ModelKind::Installed(Box::new(snapshot))))
    }
}

thread_local! {
    static SKY_MOCK: std::cell::RefCell<Option<Arc<MockModel>>> = const { std::cell::RefCell::new(None) };
}

/// Headless-test hook: commands started on this thread use `model` as the sky model (`None`
/// restores the installed one). Other threads (other tests) are unaffected.
#[doc(hidden)]
pub fn mock_sky_model_on_thread(model: Option<Arc<MockModel>>) {
    SKY_MOCK.with(|m| *m.borrow_mut() = model);
}

/// Sky probability over the canvas from `model` (resolved earlier, on the thread that started the
/// job). The scene model gives its matte at the canvas's size; a custom model's map has its edges
/// snapped to the image with a colour-guided filter (the model sees a 256–512 px copy). Stops the
/// model at its next stage once `cancel` (a job's flag) is set (then `None`).
pub fn sky_probability_with(model: &SkyModel, doc: &Document, layer: Option<LayerId>, all_layers: bool, cancel: &AtomicBool) -> Option<(Rect, Vec<f32>)> {
    let (area, rgba) = rgba8(doc, layer, all_layers);
    let (w, h) = (area.width() as usize, area.height() as usize);
    let matted =
        matches!(&model.0, ModelKind::Installed(snapshot) if matches!(snapshot.in_use(), li_seg::InUse::Official(spec) if spec.task == li_seg::Task::Scene));
    let prob = match &model.0 {
        ModelKind::Mock(mock) => mock.predict(&rgba, w, h, cancel).ok()??,
        ModelKind::Installed(snapshot) => {
            let seg = snapshot.segmenter().map_err(|e| failed("sky", &e)).ok()??;
            seg.predict_sky_with_cancel(&rgba, w, h, cancel)
                .map_err(|e| {
                    if !li_seg::is_cancelled(&e) {
                        failed("sky", &e);
                    }
                })
                .ok()?
        }
    };
    if !model.0.is_current() {
        return None;
    }
    if matted {
        return Some((area, prob));
    }
    let guide = photocraft_algo::segment::RgbImage {
        w,
        h,
        px: rgba.as_chunks::<4>().0.iter().map(|p| [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]).collect(),
    };
    let r = (w.max(h) / 160).clamp(2, 24);
    let refined = photocraft_algo::matting::guided_filter_color(&guide, &prob, r, 1e-3);
    Some((area, refined.into_iter().map(|v| v.clamp(0.0, 1.0)).collect()))
}

/// Shapes a probability map with Select › Sky's threshold (0–100, higher = stricter) and softness
/// (0–100, the width of the soft edge).
pub fn shape(prob: &mut [f32], threshold: f32, softness: f32) {
    let t = (threshold / 100.0).clamp(0.02, 0.98);
    let s = (softness / 100.0 * 0.5).clamp(0.01, 0.5);
    for v in prob.iter_mut() {
        *v = ((*v - (t - s / 2.0)) / s).clamp(0.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probability_cache_is_keyed_by_the_model_artifact() {
        let doc = Document::with_background(
            "identity",
            photocraft_doc::Size::new(4, 4),
            photocraft_doc::ColorMode::Rgb,
            photocraft_doc::SampleType::U8,
            photocraft_doc::Color::WHITE,
        );
        let root = std::env::temp_dir().join(format!("seg-probability-cache-{}-{}", std::process::id(), doc.id.0));
        let mut models = Vec::new();
        for name in ["first", "second"] {
            let dir = root.join(name);
            let custom = dir.join("segmentation/custom");
            std::fs::create_dir_all(&custom).unwrap();
            std::fs::write(custom.join("subject-same.onnx"), b"not an ONNX plan").unwrap();
            std::fs::write(custom.join("custom.txt"), "subject\tsubject-same.onnx\tSame\t32\tisnet\t1\t0\n").unwrap();
            models.push(SubjectModel(ModelKind::Installed(Box::new(li_seg::snapshot(li_seg::Group::Subject, &dir).unwrap()))));
        }
        // Use an isolated cache to avoid racing the process-wide cache in parallel tests.
        // No-subject entries matter too: a different artifact must not inherit a negative hit.
        let first = ProbKey::new(&models[0], &doc, None, true);
        let second = ProbKey::new(&models[1], &doc, None, true);
        let cache = Mutex::new(Some((first, None)));
        assert!(matches!(lookup_in(&cache, &ProbKey::new(&models[0], &doc, None, true)), Some(None)));
        assert!(lookup_in(&cache, &second).is_none());
        std::fs::write(root.join("first/segmentation/custom/subject-same.onnx"), b"changed").unwrap();
        assert!(cached_probability(&models[0], &doc, None, true).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sampled_pixels_are_built_and_hashed_once_until_they_change() {
        let mut doc = Document::with_background("pixels", photocraft_doc::Size::new(4, 4), ColorMode::Rgb, SampleType::U8, photocraft_doc::Color::WHITE);
        let background = Some(doc.layers[0].id);
        for (x, all_layers) in [(0, false), (1, true)] {
            let cache = Mutex::new(None);
            let builds = std::cell::Cell::new(0);
            let hash = |doc: &Document| {
                let build = || {
                    builds.set(builds.get() + 1);
                    rgba8(doc, background, all_layers)
                };
                pixel_hash(&cache, PixelKey::new(doc, background, all_layers), build).0
            };
            doc.selection = None;
            let first = hash(&doc);
            doc.selection = Some(Surface::with_default(photocraft_doc::PixelFormat::GRAY8, &[1.0]));
            assert_eq!((hash(&doc), builds.get()), (first, 1), "a selection changes no pixel");
            doc.layers[0].surface_mut().unwrap().write_pixel(x, 2, &[1.0, 0.0, 0.0, 1.0]);
            let painted = hash(&doc);
            assert_ne!(painted, first);
            assert_eq!((hash(&doc), builds.get()), (painted, 2));
        }
    }

    #[test]
    fn composite_key_follows_the_global_light() {
        let mut doc = Document::with_background("light", photocraft_doc::Size::new(4, 4), ColorMode::Rgb, SampleType::U8, photocraft_doc::Color::WHITE);
        let background = Some(doc.layers[0].id);
        let (layer, composite) = (PixelKey::new(&doc, background, false), PixelKey::new(&doc, None, true));
        doc.global_light.angle += 30.0;
        assert!(composite != PixelKey::new(&doc, None, true));
        assert!(layer == PixelKey::new(&doc, background, false), "a layer's own pixels have no light");
    }

    #[test]
    fn region_is_the_tight_box_of_the_coverage() {
        let area = Rect::new(10, 20, 15, 24);
        let mut p = vec![0.0f32; 5 * 4];
        p[5 + 1] = 1.0;
        p[2 * 5 + 3] = 0.5;
        let r = region(area, &p).unwrap();
        assert_eq!(r.bbox, Rect::new(11, 21, 14, 23));
        assert_eq!(r.mask, vec![255, 0, 0, 0, 0, 128]);
        assert!(region(area, &[0.0; 20]).is_none());
    }

    #[test]
    fn classic_engine_needs_no_model() {
        assert!(matches!(requested_model(&serde_json::json!({"engine": "classic"})), Ok(None)));
    }

    #[test]
    fn unknown_engine_is_refused() {
        assert!(requested_model(&serde_json::json!({"engine": "learnd"})).is_err());
    }
}
