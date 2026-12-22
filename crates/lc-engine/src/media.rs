//! Source proxies and render jobs.
//!
//! Sources are decoded (or generated) once per level and cached in memory LRUs: `Thumb` (≤ 512 px
//! long edge) for the grid and filmstrip, `Preview` (≤ 2560 px) for the loupe, `Full` (native
//! resolution, the last one only) for exports larger than a preview. A [`RenderJob`] is
//! self-contained and `Send`: frontends run it on a worker thread; if the source wasn't cached yet
//! the job loads it and hands it back in the [`RenderResult`] so the cache can keep it.
//!
//! Rendered thumbnails are cached too ([`lightcraft_preview::PreviewCache`]: memory LRU, plus a
//! disk cache in the library's `thumbs/` folder), keyed by the photo's content hash, the develop
//! settings hash, the size and [`RENDER_CACHE_VERSION`] — so reopening a library shows its grid
//! without decoding a single original, and an edit simply produces a new key.
//!
//! Opening a photo shows something at once ([`QuickJob`]): the loupe's last render for the current
//! settings (kept in the same cache under a size-independent "view" key), else the camera's
//! embedded JPEG for an unedited raw, else a thumbnail-level render — while the real render is
//! prepared. Grid thumbnails of unedited raws likewise start from the embedded preview.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use li_raster::{RgbFrame, Rgba8};
use lightcraft_catalog::{MediaKind, Photo, PhotoId, Source};
use lightcraft_develop::{DevelopSettings, Upright};
use lightcraft_geom::Homography;
use lightcraft_pipeline::{Quality, RenderRequest, Rendered, SourceInfo, StageCache};
use lightcraft_preview::{Hash128, Hasher128, Lru, PreviewCache};
use serde::{Deserialize, Serialize};

const SETTINGS_HASH_ENTRIES: usize = 1024;

#[derive(Default)]
struct SettingsHashes {
    entries: HashMap<PhotoId, (Weak<DevelopSettings>, u64)>,
    order: VecDeque<PhotoId>,
    #[cfg(test)]
    computations: usize,
}

impl SettingsHashes {
    fn get(&mut self, id: PhotoId, settings: &Arc<DevelopSettings>) -> u64 {
        if let Some((old, hash)) = self.entries.get(&id)
            && old.as_ptr() == Arc::as_ptr(settings)
        {
            return *hash;
        }
        let hash = settings.hash64();
        #[cfg(test)]
        {
            self.computations += 1;
        }
        if !self.entries.contains_key(&id) {
            if self.entries.len() >= SETTINGS_HASH_ENTRIES
                && let Some(oldest) = self.order.pop_front()
            {
                self.entries.remove(&oldest);
            }
            self.order.push_back(id);
        }
        self.entries.insert(id, (Arc::downgrade(settings), hash));
        hash
    }
}

/// Bump when the pipeline's output changes, to invalidate cached thumbnails.
// 26: Raw Processing defaults to Inpaint Opposed. `hash64` leaves `raw` out at its default, so a
// raw that never picked a mode keeps its old settings hash while it now renders differently.
// 27: the default Look is Profile Curve (now named DCP Curve), not Soft Film. `hash64` leaves
// `look` out at its default, so a raw with a picked DCP that carries a curve keeps its hash while it
// now renders differently.
// The Camera look follows a DNG's own profile curve under Automatic.
// 28: a raw whose JPEG fits no camera look keeps its camera profile's colour.
// 29: a fitted camera look matrix whose rows aren't led by their own channel is refused.
// 30: a camera look matrix that tinted grey is fitted with grey kept neutral.
// 31: a camera look keeps a small subject's colour in a mostly neutral photo.
// 32: Sony's downsized (M / S) raws convert from the white their samples were balanced to.
// 33: Basic and Color switched off are left out of the render. The switches were in the settings
// before, so such a photo keeps its hash while it now renders differently.
// Color Range layers select by the photo's own colours, not the finished image's below them.
// 34: a Paint Overlay vignette settles on its own tone instead of rendering as Color Priority.
// 35: the Camera look's chroma curve no longer darkens a channel as a colour brightens.
pub const RENDER_CACHE_VERSION: u64 = 35;

/// Thumbnails render at one of these long edges (so window/cell size changes reuse the cache).
pub const THUMB_SIZES: [usize; 4] = [128, 256, 384, 512];

pub fn thumb_bucket(long_edge: usize) -> usize {
    THUMB_SIZES.iter().copied().find(|s| *s >= long_edge).unwrap_or(512)
}

/// Memory budgets.
const THUMB_SOURCE_BYTES: usize = 384 << 20;
const RENDERED_MEM_BYTES: usize = 128 << 20;
/// Disk budget for the thumbnail cache of a small library (the automatic one grows with the library).
pub const DISK_CACHE_BYTES: u64 = 2 << 30;
/// The largest automatic one: the disk also has photos to hold.
const MAX_AUTO_DISK_CACHE_BYTES: u64 = 8 << 30;
/// Estimated size of one photo's grid thumbnail and built preview: 1.5 MiB with a 2048 px preview, here at 2560 px.
const DISK_CACHE_PER_PHOTO: u64 = (3 << 19) * (2560 * 2560) / (2048 * 2048);

/// The automatic disk budget for a library of `photos`: the first of the sizes Settings offers from 2 to 8 GB that has
/// room for the previews of all of them, else 8 GB.
pub(crate) fn default_disk_cache_bytes(photos: usize) -> u64 {
    (photos as u64).saturating_mul(DISK_CACHE_PER_PHOTO).clamp(DISK_CACHE_BYTES, MAX_AUTO_DISK_CACHE_BYTES).next_power_of_two()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceLevel {
    Thumb,
    Preview,
    /// The original at its native resolution (exports larger than a preview).
    Full,
}

impl SourceLevel {
    pub fn max_edge(self) -> usize {
        match self {
            SourceLevel::Thumb => 512,
            SourceLevel::Preview => 2560,
            SourceLevel::Full => usize::MAX,
        }
    }
    /// Smallest level that can serve an output of `long_edge` pixels.
    pub fn for_size(long_edge: usize) -> SourceLevel {
        match long_edge {
            0..=520 => SourceLevel::Thumb,
            521..=2560 => SourceLevel::Preview,
            _ => SourceLevel::Full,
        }
    }
}

/// Decodes a file into a linear Rec.2020 image no larger than `max_edge` (set by the app).
pub type FileLoader = Arc<dyn Fn(&str, usize) -> Result<(RgbFrame, SourceInfo), String> + Send + Sync>;

/// [`FileLoader`] decoding raw files with non-default options (a photo's Raw Processing settings,
/// [`crate::files::RawOptions`]).
pub type FileLoaderWith = Arc<dyn Fn(&str, usize, &crate::files::RawOptions) -> Result<(RgbFrame, SourceInfo), String> + Send + Sync>;

/// A raw file's embedded (camera-rendered) preview as display sRGB, oriented, no larger than
/// `max_edge` (set by the app). `None`: no usable preview.
pub type PreviewLoader = Arc<dyn Fn(&str, usize) -> Option<Rgba8> + Send + Sync>;

/// Pixels and the source interpretation learned while decoding; they must be cached together.
#[derive(Clone)]
pub struct DecodedSource {
    pub image: Arc<RgbFrame>,
    pub info: Option<SourceInfo>,
    /// A smart preview's stored camera tone curve: the one decoder fact its pixels need that the
    /// catalog's header facts lack (used when `info` is `None`).
    pub camera_tone: Option<lightcraft_pipeline::tone::CameraTone>,
    /// The raw decoding it was made with (the defaults for anything not decoded from raw data).
    pub raw: crate::files::RawOptions,
    /// A smart preview standing in for an original that could not be read: at most
    /// [`SourceLevel::Preview`] pixels, never the original's own.
    pub proxy: bool,
}

impl DecodedSource {
    pub fn new(image: Arc<RgbFrame>, info: Option<SourceInfo>) -> Self {
        DecodedSource { image, info, camera_tone: None, raw: Default::default(), proxy: false }
    }

    /// What to render these pixels against: the decoder's facts, else `header` (the catalog's)
    /// with any stored camera tone curve. The lens database's correction always comes from
    /// `header` (it follows the settings, not the file), and so does the catalog's focal length
    /// when the decoder has none.
    pub fn info_or(&self, header: SourceInfo) -> SourceInfo {
        let mut i = self.info.clone().unwrap_or(SourceInfo { camera_tone: self.camera_tone.or(header.camera_tone), ..header });
        i.lens_db = header.lens_db;
        i.lcp = header.lcp;
        i.focal_35mm = i.focal_35mm.or(header.focal_35mm);
        if let Some(lcp) = &mut i.lcp {
            lcp.exif_orientation = i.source_orientation;
        }
        i
    }
}

#[derive(Clone)]
pub enum SourceRef {
    Loaded(Box<DecodedSource>),
    Demo {
        scene: Box<lightcraft_scenes::Scene>,
        max_edge: usize,
    },
    File {
        path: String,
        max_edge: usize,
        loader: Option<FileLoader>,
        /// The photo's smart preview, used when the original can't be read (offline drive). The
        /// UI thread never checks whether the original is there; the render worker finds out.
        fallback: Option<std::path::PathBuf>,
    },
    /// A smart preview standing in for a missing original.
    Smart {
        path: std::path::PathBuf,
    },
    /// A raw file decoded with non-default Raw Processing options.
    RawFile {
        path: String,
        max_edge: usize,
        opts: crate::files::RawOptions,
        loader: FileLoaderWith,
        fallback: Option<std::path::PathBuf>,
        /// The photo's cached source decoded with these options at another white balance: what a
        /// draft render shows while the white balance is dragged ([`RenderJob::draft`]).
        stand_in: Option<Box<DecodedSource>>,
    },
}

impl SourceRef {
    /// Whether this is an offline original's smart preview rather than the original.
    pub fn is_proxy(&self) -> bool {
        match self {
            SourceRef::Smart { .. } => true,
            SourceRef::Loaded(s) => s.proxy,
            _ => false,
        }
    }

    pub fn load(&self) -> Result<Arc<RgbFrame>, String> {
        self.load_source().map(|s| s.image)
    }

    pub fn load_source(&self) -> Result<DecodedSource, String> {
        let image = match self {
            SourceRef::Loaded(a) => return Ok((**a).clone()),
            SourceRef::Demo { scene, max_edge } => crate::demo::scene_pixels(scene, *max_edge),
            SourceRef::File { path, max_edge, loader, fallback } => {
                let r = match loader {
                    Some(l) => l(path, *max_edge).map(|(image, info)| DecodedSource::new(Arc::new(image), Some(info))),
                    None => Err(format!("no decoder available for {path}")),
                };
                // An offline original renders from its smart preview (no decoder facts: header ones).
                return match (r, fallback) {
                    #[cfg(not(target_arch = "wasm32"))]
                    (Err(e), Some(sp)) if crate::smart::is_valid(sp) => crate::smart::load(sp).map_err(|e2| format!("{e}; smart preview: {e2}")),
                    (r, _) => r,
                };
            }
            SourceRef::RawFile { path, max_edge, opts, loader, fallback, .. } => {
                let r = loader(path, *max_edge, opts)
                    .map(|(image, info)| DecodedSource { raw: *opts, ..DecodedSource::new(Arc::new(image), Some(info)) });
                return match (r, fallback) {
                    #[cfg(not(target_arch = "wasm32"))]
                    (Err(e), Some(sp)) if crate::smart::is_valid(sp) => crate::smart::load(sp).map_err(|e2| format!("{e}; smart preview: {e2}")),
                    (r, _) => r,
                };
            }
            #[cfg(not(target_arch = "wasm32"))]
            SourceRef::Smart { path } => return crate::smart::load(path),
            #[cfg(target_arch = "wasm32")]
            SourceRef::Smart { .. } => return Err("smart previews are not available here".into()),
        };
        Ok(DecodedSource::new(image, None))
    }
}

pub struct MediaCache {
    settings_hashes: SettingsHashes,
    /// Decoded thumbnail-level sources (LRU by bytes).
    thumbs: Lru<PhotoId, DecodedSource>,
    /// Decoded preview-level sources with their last use ([`lightcraft_preview::next_tick`]).
    previews: Vec<(PhotoId, DecodedSource, u64)>,
    /// The last full-resolution original (exports; one at a time: ~300 MB at 24 MP).
    full: Option<(PhotoId, DecodedSource, u64)>,
    /// How many previews to keep (LRU).
    pub preview_capacity: usize,
    /// Bytes all decoded sources and rendered previews in memory may take together (the cache
    /// share of [`crate::memory::budget`]); the least recently used entry of any of them goes first.
    budget: usize,
    pub file_loader: Option<FileLoader>,
    /// Decodes raw files with non-default options (set with `file_loader` by the app).
    pub file_loader_with: Option<FileLoaderWith>,
    pub file_probe: Option<FileProbe>,
    pub preview_loader: Option<PreviewLoader>,
    /// Reads a photo file's bytes (Photo Merge); `None` = the local file system.
    pub file_bytes: Option<crate::merge::ByteReader>,
    /// The library's smart previews folder (originals offline: render from the proxy).
    pub smart_dir: Option<std::path::PathBuf>,
    /// Whether originals (and smart previews) are on disk: cached and checked off the UI thread
    /// in the app (see [`crate::availability`]).
    pub availability: crate::availability::Availability,
    scenes: Vec<lightcraft_scenes::Scene>,
    /// Rendered thumbnails (memory, plus disk once a library is attached).
    pub rendered: Arc<PreviewCache>,
}

impl Default for MediaCache {
    fn default() -> Self {
        let budget = crate::memory::cache_share(crate::memory::budget());
        MediaCache {
            settings_hashes: SettingsHashes::default(),
            thumbs: Lru::new(THUMB_SOURCE_BYTES.min(budget)),
            previews: Vec::new(),
            full: None,
            preview_capacity: 0,
            budget,
            file_loader: None,
            file_loader_with: None,
            file_probe: None,
            preview_loader: None,
            file_bytes: None,
            smart_dir: None,
            availability: Default::default(),
            scenes: Vec::new(),
            rendered: Arc::new(PreviewCache::memory(rendered_budget(budget))),
        }
    }
}

/// Memory for rendered previews out of the cache share.
fn rendered_budget(share: usize) -> usize {
    RENDERED_MEM_BYTES.min(share / 4)
}

fn source_bytes(img: &RgbFrame) -> usize {
    img.data.len() * 12 + 64 + std::mem::size_of::<SourceInfo>()
}

impl MediaCache {
    /// Keep rendered thumbnails on disk in `dir` as well. The cache this replaces is retired
    /// (its files stay): render jobs still holding it can't write through it any more, even
    /// into a directory a later clear emptied (`dir` may be the same one).
    pub fn attach_disk_cache(&mut self, dir: &std::path::Path, disk_bytes: u64) {
        self.rendered.retire();
        self.rendered = Arc::new(PreviewCache::with_disk(rendered_budget(self.budget), dir, disk_bytes));
    }

    /// Change the disk budget of the cache in `dir`: in place when that cache is attached (its
    /// thumbnails are keyed by content, so they and the textures shown from them stay valid,
    /// and the same cache object keeps its generation), else attach it.
    pub fn set_disk_cache_bytes(&mut self, dir: &std::path::Path, disk_bytes: u64) {
        match self.rendered.disk().filter(|d| d.dir() == dir) {
            Some(d) => d.set_budget(disk_bytes),
            None => self.attach_disk_cache(dir, disk_bytes),
        }
    }

    /// Forget every decoded source (photo ids changed meaning, e.g. another library was opened).
    pub fn clear_sources(&mut self) {
        self.settings_hashes = SettingsHashes::default();
        self.thumbs = Lru::new(THUMB_SOURCE_BYTES.min(self.budget));
        self.previews.clear();
        self.full = None;
    }

    /// Bytes the caches may hold together.
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Change the bytes the caches may hold together, evicting at once if needed.
    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes;
        self.thumbs.set_budget(THUMB_SOURCE_BYTES.min(bytes));
        self.rendered.set_mem_budget(rendered_budget(bytes));
        self.enforce_budget();
    }

    /// Bytes held by decoded sources and rendered previews in memory.
    pub fn held(&self) -> usize {
        let (t, p, f) = self.usage();
        t.bytes + p.bytes + f.bytes + self.rendered.mem_usage().1
    }

    /// Evict least recently used entries across the source caches and the rendered previews
    /// until they fit the budget. The newest preview-level source (the photo on screen, or the
    /// one just decoded) is never evicted here.
    pub fn enforce_budget(&mut self) {
        let mut held = self.held();
        while held > self.budget {
            let newest_preview = self.previews.iter().map(|e| e.2).max();
            let candidates = [
                self.thumbs.oldest_tick().map(|t| (t, 0)),
                self.previews.iter().filter(|e| Some(e.2) != newest_preview).map(|e| e.2).min().map(|t| (t, 1)),
                self.full.as_ref().map(|e| (e.2, 2)),
                self.rendered.oldest_tick().map(|t| (t, 3)),
            ];
            let Some((tick, which)) = candidates.into_iter().flatten().min() else { break };
            let freed = match which {
                0 => self.thumbs.pop_oldest(),
                1 => self.previews.iter().position(|e| e.2 == tick).map(|i| source_bytes(&self.previews.remove(i).1.image)),
                2 => self.full.take().map(|e| source_bytes(&e.1.image)),
                _ => self.rendered.evict_oldest(),
            };
            match freed {
                Some(b) if b > 0 => held = held.saturating_sub(b),
                _ => break,
            }
        }
    }

    pub fn get(&mut self, id: PhotoId, level: SourceLevel) -> Option<Arc<RgbFrame>> {
        self.get_source(id, level).map(|s| s.image)
    }

    fn get_source(&mut self, id: PhotoId, level: SourceLevel) -> Option<DecodedSource> {
        self.cached_source(id, level).filter(|s| s.proxy || s.raw.is_default())
    }

    /// The photo's cached source at `level`, whatever it was decoded with.
    fn cached_source(&mut self, id: PhotoId, level: SourceLevel) -> Option<DecodedSource> {
        match level {
            SourceLevel::Thumb => self.thumbs.get(&id).cloned(),
            SourceLevel::Preview => self.previews.iter_mut().find(|e| e.0 == id).map(|e| {
                e.2 = lightcraft_preview::next_tick();
                e.1.clone()
            }),
            SourceLevel::Full => self.full.as_mut().filter(|e| e.0 == id).map(|e| {
                e.2 = lightcraft_preview::next_tick();
                e.1.clone()
            }),
        }
    }

    /// The facts of photo `id`'s cached sources: the decoder's when one has them, else `header`
    /// (with a smart preview's stored camera tone curve).
    fn source_facts(&self, id: PhotoId, header: SourceInfo) -> SourceInfo {
        let cached = || {
            self.thumbs
                .peek(&id)
                .into_iter()
                .chain(self.previews.iter().filter(|e| e.0 == id).map(|e| &e.1))
                .chain(self.full.iter().filter(|e| e.0 == id).map(|e| &e.1))
        };
        match cached().find(|s| s.info.is_some()).or_else(|| cached().next()) {
            Some(s) => s.info_or(header),
            None => header,
        }
    }

    pub fn insert(&mut self, id: PhotoId, level: SourceLevel, img: Arc<RgbFrame>) {
        self.insert_source(id, level, DecodedSource::new(img, None));
    }

    fn insert_source(&mut self, id: PhotoId, level: SourceLevel, img: DecodedSource) {
        let tick = lightcraft_preview::next_tick();
        match level {
            SourceLevel::Thumb => {
                let cost = source_bytes(&img.image);
                self.thumbs.insert(id, img, cost);
            }
            SourceLevel::Preview => {
                self.previews.retain(|e| e.0 != id);
                self.previews.push((id, img, tick));
                let cap = if self.preview_capacity == 0 { 4 } else { self.preview_capacity };
                while self.previews.len() > cap {
                    let oldest = self.previews.iter().enumerate().min_by_key(|(_, e)| e.2).map(|(i, _)| i).unwrap_or(0);
                    self.previews.remove(oldest);
                }
            }
            // a proxy kept as the original would stand in for it in every later 1:1 render and
            // export, even once the original can be read again
            SourceLevel::Full if img.proxy => return,
            SourceLevel::Full => self.full = Some((id, img, tick)),
        }
        self.enforce_budget();
    }

    /// Forget a photo's decoded sources (e.g. after its file changed).
    pub fn forget(&mut self, id: PhotoId) {
        self.thumbs.remove(&id);
        self.previews.retain(|e| e.0 != id);
        if self.full.as_ref().is_some_and(|e| e.0 == id) {
            self.full = None;
        }
    }

    /// (decoded thumbnail sources, bytes).
    pub fn source_usage(&self) -> (usize, usize) {
        (self.thumbs.len(), self.thumbs.cost())
    }

    /// Decoded sources held: (thumbnail level, preview level, full size).
    pub fn usage(&self) -> (crate::memory::Usage, crate::memory::Usage, crate::memory::Usage) {
        use crate::memory::Usage;
        let previews = Usage::new(self.previews.len(), self.previews.iter().map(|e| source_bytes(&e.1.image)).sum());
        let full = self.full.as_ref().map(|e| Usage::new(1, source_bytes(&e.1.image))).unwrap_or_default();
        (Usage::new(self.thumbs.len(), self.thumbs.cost()), previews, full)
    }

    pub fn source_ref(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        // a raw decoded with the photo's Raw Processing options; a smart preview serves any
        let opts = crate::files::RawOptions::of_source(p.develops_raw(), &p.develop);
        let cached = self.cached_source(p.id, level);
        if let Some(a) = cached.as_ref().filter(|a| a.proxy || a.raw == opts) {
            return SourceRef::Loaded(Box::new(a.clone()));
        }
        let stand_in = cached.filter(|a| crate::files::RawOptions { white: opts.white, ..a.raw } == opts).map(Box::new);
        let r = self.source_ref_default(p, level);
        match (r, &self.file_loader_with) {
            (SourceRef::File { path, max_edge, fallback, .. }, Some(l)) if !opts.is_default() => {
                SourceRef::RawFile { path, max_edge, opts, loader: l.clone(), fallback, stand_in }
            }
            (r, _) => r,
        }
    }

    fn source_ref_default(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        // Procedural scenes have a nominal size: "full" is that size, not unbounded.
        let max_edge = level.max_edge().min(match (&p.source, level) {
            (Source::Demo { .. }, SourceLevel::Full) => p.width.max(p.height).max(1) as usize,
            _ => usize::MAX,
        });
        // the original is offline: its smart preview, when there is one. Only cached answers are
        // used here (no file-system call on the UI thread in the app); an original not known to
        // be offline is tried first and its smart preview is the render worker's fallback.
        #[cfg(not(target_arch = "wasm32"))]
        if let (Source::File { path }, Some(dir)) = (&p.source, &self.smart_dir) {
            let sp = dir.join(crate::smart::file_name(p));
            // (a proxy cut short fails to load, like the offline original; the worker's fallback
            // in `SourceRef::load` only uses a proxy that passes `smart::is_valid`)
            if self.availability.is_offline(path) && self.availability.exists(&sp.to_string_lossy()) == Some(true) {
                return SourceRef::Smart { path: sp };
            }
            let mut r = self.origin_ref(&p.source, max_edge);
            if let SourceRef::File { fallback, .. } = &mut r {
                *fallback = Some(sp);
            }
            return r;
        }
        self.origin_ref(&p.source, max_edge)
    }

    /// How to load `origin` at most `max_edge` pixels long, ignoring decoded sources in memory (a
    /// render worker in another wasm instance builds its sources from this).
    pub fn origin_ref(&mut self, origin: &Source, max_edge: usize) -> SourceRef {
        match origin {
            Source::Demo { scene } => {
                if self.scenes.is_empty() {
                    self.scenes = lightcraft_scenes::demo_library();
                }
                match self.scenes.iter().find(|s| s.id == *scene) {
                    Some(s) => SourceRef::Demo { scene: Box::new(s.clone()), max_edge },
                    None => SourceRef::File { path: format!("demo:{scene}"), max_edge, loader: None, fallback: None },
                }
            }
            Source::File { path } => SourceRef::File { path: path.clone(), max_edge, loader: self.file_loader.clone(), fallback: None },
        }
    }
}

/// Everything needed to render one photo, detached from the session.
#[derive(Clone)]
pub struct RenderJob {
    /// Assigned by a frontend to distinguish late completions, even for an identical render key.
    pub request_id: u64,
    pub cache_generation: u64,
    /// Content identity for validating a decoded source returned after a reload.
    pub source_key: Option<Hash128>,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub source: SourceRef,
    /// Where the photo's pixels come from (for executors that can't share `source`, e.g. a web
    /// worker).
    pub origin: Source,
    pub info: SourceInfo,
    /// The photo develops from raw data ([`Photo::develops_raw`]): its Raw Processing decodes the
    /// source, so its AI Denoise result is matched against it ([`crate::enhance::for_render`]).
    pub develops_raw: bool,
    pub settings: Arc<DevelopSettings>,
    pub request: RenderRequest,
    /// Identifies the result for caching: hash of settings + request.
    pub key: u64,
    /// Rendered-thumbnail cache and this job's key in it.
    pub cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// Intermediate results of this view's previous renders (set by the frontend for the loupe):
    /// slider drags then only redo the stages the changed setting feeds.
    pub stages: Option<Arc<StageCache>>,
    /// Keep a full-quality result here as the photo's view preview ([`crate::Session::loupe_job`]).
    pub view_cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// The photo's preview-level source, for a full-size render whose settings name an automatic
    /// Upright mode without its transform: analysed from it, as the loupe's render and the Upright
    /// command analyse it, so the keystone is the same at every size.
    pub upright_source: Option<SourceRef>,
}

pub struct RenderResult {
    pub request_id: u64,
    pub source_key: Option<Hash128>,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub key: u64,
    pub rendered: Result<Rendered, String>,
    /// A source that was loaded by this job (to be inserted into the cache).
    pub loaded: Option<DecodedSource>,
    /// Set for a [`QuickJob`]'s stand-in: where the image came from.
    pub quick: Option<QuickSource>,
    /// Proof pixels already encoded for this monitor (skip a second display conversion).
    pub proof_monitor: Option<u64>,
}

impl RenderJob {
    /// Render at draft quality (interactive drags). Gets its own result key. A raw whose white
    /// balance moved renders from its source at the earlier white, which differs little but in its
    /// clipped highlights, instead of decoding the file again on every step of the drag.
    pub fn draft(mut self) -> Self {
        if self.request.quality != Quality::Draft {
            self.request.quality = Quality::Draft;
            self.key ^= 0x9e37_79b9_7f4a_7c15;
        }
        if let SourceRef::RawFile { stand_in, .. } = &mut self.source
            && let Some(source) = stand_in.take()
        {
            self.source = SourceRef::Loaded(source);
        }
        self
    }

    /// Draw a diagnostic overlay over the result (e.g. Point Color's visualized range). Gets its
    /// own result key.
    pub fn with_overlay(mut self, overlay: lightcraft_pipeline::Overlay) -> Self {
        if self.request.overlay != overlay {
            self.key ^= self.request.overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
            self.request.overlay = overlay;
            self.key ^= overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        // a diagnostic view (visualized range / spots) must never become the photo's cached preview
        if overlay != lightcraft_pipeline::Overlay::None {
            self.view_cache = None;
        }
        self
    }

    /// Soft-proof the result (see [`lightcraft_pipeline::Proof`]). Gets its own result key and is
    /// never kept as the photo's cached preview.
    pub fn with_proof(mut self, proof: Option<lightcraft_pipeline::Proof>) -> Self {
        if self.request.proof != proof {
            let k = |p: &Option<lightcraft_pipeline::Proof>| p.as_ref().map_or(0, |p| p.key()).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
            self.key ^= k(&self.request.proof) ^ k(&proof);
            self.request.proof = proof;
        }
        if self.request.proof.is_some() {
            self.view_cache = None;
            self.cache = None;
        }
        self
    }

    /// Render a job built for sRGB into `space` instead (a view on a wide-gamut monitor). Gets its
    /// own result key, and its view preview is kept under that space's view key
    /// ([`QuickJob::with_space`] finds it); thumbnails are sRGB, so it never enters their cache.
    pub fn with_space(mut self, space: lightcraft_pipeline::OutputSpace) -> Self {
        if self.request.space == space {
            return self;
        }
        let k = |s: lightcraft_pipeline::OutputSpace| (s as u64 + 1).wrapping_mul(0xa076_1d64_78bd_642f);
        self.key ^= k(self.request.space) ^ k(space);
        self.view_cache = match self.view_cache.take() {
            Some((cache, key)) if self.request.space == lightcraft_pipeline::OutputSpace::Srgb => Some((cache, view_key_in(key, space))),
            _ => None,
        };
        self.request.space = space;
        self.cache = None;
        self
    }

    /// This job's result when it is given up before it runs (superseded or cancelled).
    pub fn cancelled(&self) -> RenderResult {
        RenderResult {
            request_id: self.request_id,
            source_key: self.source_key,
            photo: self.photo,
            level: self.level,
            key: self.key,
            rendered: Err("cancelled".into()),
            loaded: None,
            quick: None,
            proof_monitor: None,
        }
    }

    /// Why this job renders on the CPU even with a GPU: its settings or request keep [`develop`] off
    /// the GPU, or it is a thumbnail (cached jobs run side by side on the CPU). `None`: the GPU takes
    /// it when there is one.
    pub fn cpu_only(&self) -> Option<&'static str> {
        if self.cache.is_some() {
            return Some("thumbnails render on the CPU");
        }
        cpu_only(&self.settings, &self.request)
    }

    /// Reuse `stages` across this view's renders.
    pub fn with_stages(mut self, stages: Arc<StageCache>) -> Self {
        self.stages = Some(stages);
        self
    }

    pub fn run(self) -> RenderResult {
        let (request_id, photo, key) = (self.request_id, self.photo, self.key);
        let (source_key, level) = (self.source_key, self.level);
        match crate::guard::catch("Preview render", || self.run_inner()) {
            Ok(result) => result,
            Err(error) => {
                RenderResult { request_id, photo, key, source_key, level, rendered: Err(error), loaded: None, quick: None, proof_monitor: None }
            }
        }
    }
    fn run_inner(self) -> RenderResult {
        if let Some(proof) = &self.request.proof
            && let Err(error) = proof.try_params(self.request.space)
        {
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Err(format!("Cannot soft-proof selected profiles: {error}")),
                loaded: None,
                quick: None,
                proof_monitor: None,
            };
        }

        if let Some((cache, key)) = &self.cache
            && let Some(img) = cache.get_at(self.cache_generation, *key)
        {
            let image = Arc::unwrap_or_clone(img);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Ok(Rendered::stand_in(image)),
                loaded: None,
                quick: None,
                proof_monitor: None,
            };
        }
        let was_loaded = matches!(self.source, SourceRef::Loaded(_));
        match self.source.load_source() {
            Ok(source) => {
                let info = source.info_or(self.info.clone());
                // local-image: exclude AI patches of other
                // photos left out (see `enhance::for_render`)
                let (src, settings) = crate::enhance::for_render(&source.image, &self.settings, self.source_key, self.develops_raw);
                let settings = match &self.upright_source {
                    Some(preview) if settings.upright_unsolved() => match upright_from(preview, &self.info, &settings, settings.geometry.upright) {
                        Ok(h) => {
                            let mut solved = (*settings).clone();
                            solved.geometry.upright_transform = Some(h);
                            Arc::new(solved)
                        }
                        Err(e) => {
                            log::warn!("Upright analysis of photo {} from its preview source failed ({e}); solved from the original", self.photo.0);
                            settings
                        }
                    },
                    _ => settings,
                };
                // Thumbnails (many small jobs side by side) stay on the CPU; views and exports use
                // the GPU when there is one.
                let gpu = self.cache.is_none();
                if let Err(e) = lightcraft_pipeline::check_mask_budget(&src, &info, &settings, &self.request) {
                    return RenderResult {
                        request_id: self.request_id,
                        source_key: self.source_key,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered: Err(e),
                        loaded: None,
                        quick: None,
                        proof_monitor: None,
                    };
                }
                let rendered = develop(&src, &info, &settings, &self.request, self.stages.as_deref(), gpu);
                if let Some((cache, key)) = &self.cache {
                    cache.put_at(self.cache_generation, *key, Arc::new(rendered.image.clone()));
                }
                if let Some((cache, key)) = &self.view_cache
                    && self.request.quality == Quality::Full
                    && !rendered.on_gpu()
                {
                    cache.put_deferred_at(self.cache_generation, *key, Arc::new(rendered.image.clone()));
                }
                RenderResult {
                    request_id: self.request_id,
                    source_key: self.source_key,
                    photo: self.photo,
                    level: self.level,
                    key: self.key,
                    rendered: Ok(rendered),
                    loaded: (!was_loaded).then_some(source),
                    quick: None,
                    proof_monitor: self.request.proof.as_ref().and_then(|p| p.monitor.as_ref()).map(lightcraft_pipeline::ProofProfile::key),
                }
            }
            Err(e) => RenderResult {
                request_id: self.request_id,
                source_key: self.source_key,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Err(e),
                loaded: None,
                quick: None,
                proof_monitor: None,
            },
        }
    }
}

/// Render `src`: on the GPU when `gpu` is set and a GPU is available (`lightcraft_gpu`), else on
/// the CPU, reusing `stages` either way. Both produce the same image within 1–3 LSB;
/// `LIGHTCRAFT_GPU=0` or [`lightcraft_gpu::set_enabled`] forces the CPU.
pub fn develop(src: &Arc<RgbFrame>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, stages: Option<&StageCache>, gpu: bool) -> Rendered {
    if gpu {
        let cpu_reason = if let Some(reason) = cpu_only(s, req) {
            reason.to_string()
        } else if let Some(r) = lightcraft_gpu::render(src, info, s, req, stages) {
            log_develop_backend(&format!("GPU: {}", lightcraft_gpu::adapter_name().unwrap_or_default()));
            return r;
        } else {
            lightcraft_gpu::unavailable_reason().or_else(lightcraft_gpu::last_fallback).unwrap_or_else(|| "GPU render unavailable".into())
        };
        log_develop_backend(&format!("CPU: {cpu_reason}"));
    }
    lightcraft_sysmem::power::compute(|| match stages {
        Some(st) => lightcraft_pipeline::render_cached(src, info, s, req, st),
        None => lightcraft_pipeline::render(src, info, s, req),
    })
}

/// local-image: [`develop`] of a photo's original outside the Library (a Compositing Develop
/// layer) as a Library render shows it: its AI Denoise result mixed in and AI patches made from
/// other photos left out ([`crate::enhance::for_render`]). `content_key` is the photo's
/// [`content_key`]; `info.raw` says whether `src` was decoded from raw data.
pub fn develop_original(src: &Arc<RgbFrame>, info: &SourceInfo, s: &DevelopSettings, content_key: &str, req: &RenderRequest) -> Rendered {
    let source = Hasher128::new().str(content_key).finish();
    let (src, settings) = crate::enhance::for_render(src, &Arc::new(s.clone()), Some(source), info.raw);
    develop(&src, info, &settings, req, None, true)
}

/// Why [`develop`] renders `s` for `req` on the CPU even with a GPU (`None`: the GPU takes it).
pub(crate) fn cpu_only(s: &DevelopSettings, req: &RenderRequest) -> Option<&'static str> {
    if lightcraft_pipeline::lut::is_lut_profile(&s.profile.id) {
        Some("the selected LUT profile requires CPU processing")
    } else if req.proof.is_some() {
        Some("soft proofing requires CPU processing")
    } else {
        None
    }
}

/// The automatic Upright transform for `mode` of a photo with settings `s`, analysed from its
/// preview-level source `preview` against its header facts `header`. The one analysis the Upright
/// command, the background analysis after Paste or Sync, and every render of settings that name a
/// mode without its transform (the loupe's, 1:1, exports) solve, so the keystone is the same at
/// every size.
pub(crate) fn upright_from(preview: &SourceRef, header: &SourceInfo, s: &DevelopSettings, mode: Upright) -> Result<Homography, String> {
    upright_noted_from(preview, header, s, mode).map(|(h, _)| h)
}

/// [`upright_from`] and, when `mode` corrects less than it asks for, why
/// ([`lightcraft_pipeline::upright::shortfall`]).
pub(crate) fn upright_noted_from(
    preview: &SourceRef,
    header: &SourceInfo,
    s: &DevelopSettings,
    mode: Upright,
) -> Result<(Homography, Option<&'static str>), String> {
    let source = preview.load_source()?;
    let info = source.info_or(header.clone());
    Ok(lightcraft_pipeline::upright::auto_transform_noted(&source.image, &info, s, mode))
}

/// Working memory of rendering a photo `size` pixels large from its original at `out` pixels: its
/// raw data (about 2 B/px) and the render ([`crate::export::render_cost`]). What a full-size view
/// reserves from the heavy-job permits, so it never stacks with exports and preview builds.
pub fn full_render_cost(size: (usize, usize), out: (usize, usize)) -> u64 {
    (size.0 as u64).saturating_mul(size.1 as u64).saturating_mul(2) + crate::export::render_cost(size, out, lightcraft_pipeline::OutputDepth::U8)
}

#[cfg(test)]
thread_local! { static USED_GPU: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(test)]
pub(crate) fn develop_used_gpu() -> bool {
    USED_GPU.with(std::cell::Cell::get)
}

/// Log the backend actually used, including host-side refusals that never enter the GPU crate.
/// Emit changes only: a slider must not flood the app log with a line for every preview step.
fn log_develop_backend(backend: &str) {
    #[cfg(test)]
    USED_GPU.with(|c| c.set(backend.starts_with("GPU:")));
    static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != backend {
        log::info!("Develop render backend: {backend}");
        backend.clone_into(&mut last);
    }
}

/// Where a [`QuickJob`]'s stand-in image came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuickSource {
    /// The photo's own develop render for its current settings (cached view or thumbnail render).
    Cached,
    /// The camera's embedded JPEG (unedited raws).
    Embedded,
    /// A thumbnail-level develop render made for the occasion.
    Small,
}

/// Something to show *now* for a photo while its real render is prepared. Tried in order: cached
/// renders, the embedded preview of an unedited raw, a thumbnail-level render.
#[derive(Clone)]
pub struct QuickJob {
    pub request_id: u64,
    pub photo: PhotoId,
    pub key: u64,
    /// Cached renders to try first, in order: (cache, key).
    pub cached: Vec<(Arc<PreviewCache>, Hash128)>,
    /// Embedded preview of an unedited raw: (path, loader, max edge).
    pub embedded: Option<(String, PreviewLoader, usize)>,
    /// Last resort: run this thumbnail job.
    pub small: Option<Box<RenderJob>>,
}

/// The view-preview key of a render in `space`, from the photo's sRGB one (which sRGB keeps).
fn view_key_in(key: Hash128, space: lightcraft_pipeline::OutputSpace) -> Hash128 {
    match space {
        lightcraft_pipeline::OutputSpace::Srgb => key,
        _ => Hasher128::new().update(&key.0.to_le_bytes()).str("space").u64(space as u64).finish(),
    }
}

impl QuickJob {
    /// The stand-in of a view rendered in `space` ([`RenderJob::with_space`]): only the view
    /// preview cached in that space counts as [`QuickSource::Cached`]; the embedded preview and
    /// the thumbnail render stay sRGB.
    pub fn with_space(mut self, space: lightcraft_pipeline::OutputSpace) -> Self {
        for (_, key) in &mut self.cached {
            *key = view_key_in(*key, space);
        }
        self
    }

    pub fn run(self) -> RenderResult {
        let (request_id, photo, key) = (self.request_id, self.photo, self.key);
        match crate::guard::catch("Preview render", || self.run_inner()) {
            Ok(result) => result,
            Err(error) => RenderResult {
                request_id,
                photo,
                key,
                source_key: None,
                level: SourceLevel::Thumb,
                rendered: Err(error),
                loaded: None,
                quick: None,
                proof_monitor: None,
            },
        }
    }
    fn run_inner(self) -> RenderResult {
        let (photo, key) = (self.photo, self.key);
        let request_id = self.request_id;
        let done = |rendered: Result<Rendered, String>, quick| RenderResult {
            request_id,
            source_key: None,
            photo,
            level: SourceLevel::Thumb,
            key,
            rendered,
            loaded: None,
            quick,
            proof_monitor: None,
        };
        let rendered = |image: Rgba8| Ok(Rendered::stand_in(image));
        for (cache, k) in &self.cached {
            if let Some(img) = cache.get(*k) {
                return done(rendered(Arc::unwrap_or_clone(img)), Some(QuickSource::Cached));
            }
        }
        if let Some((path, loader, edge)) = &self.embedded
            && let Some(image) = loader(path, *edge)
        {
            return done(rendered(image), Some(QuickSource::Embedded));
        }
        if let Some(job) = self.small {
            let r = job.run();
            return RenderResult { request_id, key, quick: Some(QuickSource::Small), ..r };
        }
        done(Err("no quick preview".into()), None)
    }
}

/// What identifies a photo's pixels for caching and for what is linked to them (faces, smart
/// sort results, AI patches, smart previews): its content hash, else its source.
pub fn content_key(p: &Photo) -> String {
    match (&p.content_hash, &p.source) {
        (Some(h), _) => h.clone(),
        (None, Source::Demo { scene }) => format!("demo:{scene}"),
        (None, Source::File { path }) => format!("file:{path}:{}", p.file_size),
    }
}

/// Identity of a render of photo `id` (whose pixels hash to `content`) with settings hashing to
/// `settings_hash`, fitting `max_w × max_h` from `level`. The photo and its content are part of
/// it: two photos with the same settings and size must not share a result (a view slot showing
/// photo A would otherwise look current for photo B), and a file changed on disk (Reload)
/// renders afresh.
fn job_key(settings_hash: u64, max_w: usize, max_h: usize, apply_crop: bool, level: SourceLevel, id: PhotoId, content: u64) -> u64 {
    settings_hash
        ^ ((max_w as u64) << 40)
        ^ ((max_h as u64) << 20)
        ^ (apply_crop as u64)
        ^ (level as u64) << 60
        ^ id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ content.rotate_left(17)
        ^ crate::dcp_profiles::cache_key()
}

// content identity
//
// `Photo::content_hash` holds the file's BLAKE3 identity ([`lightcraft_preview::ContentId::of`],
// 64 hex), possibly with a `:suffix` (`:dup7`, a Duplicate's own identity), or a host's own string.

/// The content hash to store for a photo whose file a fresh probe (`info`) just read: the stored
/// one when the bytes are the same (the probe's string, or the same identity with a `:suffix`),
/// else the probe's.
pub fn refreshed_hash(stored: Option<&str>, info: &ProbeInfo) -> Option<String> {
    let (Some(stored), Some(fresh)) = (stored, info.content_hash.as_deref()) else {
        return info.content_hash.clone();
    };
    let head = stored.split_once(':').map_or(stored, |(h, _)| h);
    Some(if stored == fresh || head == fresh { stored } else { fresh }.to_string())
}

/// [`source_info`] with what the settings `s` add to it (the lens database's correction).
pub fn job_info(p: &Photo, s: &DevelopSettings) -> SourceInfo {
    SourceInfo { lens_db: crate::lens_db::for_photo(p, s), lcp: crate::dcp_profiles::lens_for_photo(p, s), ..source_info(p) }
}

pub fn source_info(p: &Photo) -> SourceInfo {
    // Procedural demo scenes are scene-referred HDR (like raw files): use the filmic tone map.
    if matches!(p.source, Source::Demo { .. }) {
        return SourceInfo { raw: true, ..Default::default() };
    }
    // A raw shown from its embedded preview is a rendered (display-referred) JPEG: relative white
    // balance and the display tone curve, like any other rendered file.
    if p.develops_raw() {
        let (temp, tint) = if p.relative_wb() { (6500.0, 0.0) } else { p.as_shot_wb.unwrap_or((5500.0, 0.0)) };
        SourceInfo {
            raw: true,
            as_shot_temp: temp,
            as_shot_tint: tint,
            lens: p.embedded_lens,
            sony_lens: crate::files::sony_lens(p.meta.sony.as_ref()),
            relative_wb: p.relative_wb(),
            focal_35mm: focal_35mm(p),
            ..Default::default()
        }
    } else {
        SourceInfo { focal_35mm: focal_35mm(p), ..Default::default() }
    }
}

/// The photo's 35 mm-equivalent focal length: as recorded, else its focal length times the camera's
/// crop factor from the lens database (catalog entries without the recorded value).
fn focal_35mm(p: &Photo) -> Option<f64> {
    if let Some(f) = p.meta.focal_35mm.filter(|f| f.is_finite() && *f > 0.0) {
        return Some(f64::from(f));
    }
    let focal = f64::from(p.meta.focal_mm.filter(|f| f.is_finite() && *f > 0.0)?);
    Some(focal * camera_crop_factor(&p.meta.camera)?)
}

/// The lens database's crop factor for an EXIF camera name, looked up once per camera.
fn camera_crop_factor(camera: &str) -> Option<f64> {
    static FACTORS: std::sync::Mutex<std::collections::BTreeMap<String, Option<f64>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let mut known = FACTORS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = known.get(camera) {
        return *f;
    }
    let f = crate::lens_db::database().and_then(|db| crate::lens_db::find_camera(db, camera)).map(|c| f64::from(c.crop_factor)).filter(|c| *c > 0.0);
    known.insert(camera.to_string(), f);
    f
}

impl crate::Session {
    /// Build a render job for `id` fitting `max_w × max_h`. `before` renders the unedited look.
    pub fn render_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, before: bool, apply_crop: bool) -> Option<RenderJob> {
        self.build_job(id, max_w, max_h, before, apply_crop, None)
    }

    /// A grid/filmstrip thumbnail job: the long edge is rounded up to one of [`THUMB_SIZES`]
    /// (≥ `long_edge`) and the result comes from / goes to the thumbnail cache (memory + disk).
    pub fn thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        let b = thumb_bucket(long_edge);
        self.build_job(id, b, b, false, true, Some(b))
    }

    fn build_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        before: bool,
        apply_crop: bool,
        thumb_bucket: Option<usize>,
    ) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        let level = SourceLevel::for_size(max_w.max(max_h));
        let source = self.media.source_ref(&p, level);
        let settings = if before { Arc::new(self.before_settings(&p)) } else { p.develop.clone() };
        let upright_source = (level == SourceLevel::Full && settings.upright_unsolved()).then(|| self.media.source_ref(&p, SourceLevel::Preview));
        let request = RenderRequest { apply_crop, ..RenderRequest::fit(max_w, max_h) };
        let content_key = content_key(&p);
        let source_key = Hasher128::new().str(&content_key).finish();
        let content = source_key.0 as u64;
        // Temporary "before" settings must not replace the photo's cached develop hash.
        let settings_hash = if before { settings.hash64() } else { self.media.settings_hashes.get(id, &settings) };
        let key = job_key(settings_hash, max_w, max_h, apply_crop, level, id, content);
        let cache = thumb_bucket.map(|b| {
            let k = Hasher128::new()
                .str(&content_key)
                .u64(settings_hash)
                .u64(b as u64)
                .u64(RENDER_CACHE_VERSION)
                .u64(crate::camera_profiles::cache_key())
                .finish();
            (self.media.rendered.clone(), k)
        });
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: Some(source_key),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: job_info(&p, &settings),
            develops_raw: p.develops_raw(),
            settings,
            request,
            key,
            cache,
            stages: None,
            view_cache: None,
            upright_source,
        })
    }

    /// A render of `id` with `settings` in place of its own, fitting `max_w × max_h` (the loupe's
    /// temporary preview while hovering a preset or profile; nothing is committed or cached).
    pub fn preview_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool, settings: &DevelopSettings) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        job.settings = Arc::new(settings.clone());
        let mut photo = (**self.catalog.photo(id)?).clone();
        photo.develop = job.settings.clone();
        job.source = self.media.source_ref(&photo, job.level);
        job.info = job_info(&photo, settings);
        job.upright_source =
            (job.level == SourceLevel::Full && settings.upright_unsolved()).then(|| self.media.source_ref(&photo, SourceLevel::Preview));
        let content = job.source_key.map_or(0, |k| k.0 as u64);
        job.key = job_key(settings.hash64(), max_w, max_h, apply_crop, job.level, id, content);
        Some(job)
    }

    /// Cache key of a variant thumbnail ([`Self::variant_job`]).
    pub fn variant_key(p: &Photo, settings: &DevelopSettings, edge: usize) -> Hash128 {
        Hasher128::new()
            .str(&content_key(p))
            .str("variant")
            .u64(settings.hash64())
            .u64(edge as u64)
            .u64(RENDER_CACHE_VERSION)
            .u64(crate::camera_profiles::cache_key())
            .finish()
    }

    /// A thumbnail of `id` rendered with `settings` instead of its own (profile and preset
    /// browsers): from the thumbnail-level source, long edge `edge` (≤ 512), cropped. The result
    /// is cached (memory + the library's disk cache) under the photo's content and the settings
    /// hash, so a variant renders once; `key` is derived from the same hash, so a frontend can
    /// keep one texture per variant.
    pub fn variant_job(&mut self, id: PhotoId, settings: &DevelopSettings, edge: usize) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        let edge = edge.clamp(16, SourceLevel::Thumb.max_edge());
        let level = SourceLevel::Thumb;
        let source = self.media.source_ref(&p, level);
        let ck = Self::variant_key(&p, settings, edge);
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: Some(Hasher128::new().str(&content_key(&p)).finish()),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: job_info(&p, settings),
            develops_raw: p.develops_raw(),
            settings: Arc::new(settings.clone()),
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            key: (ck.0 as u64) ^ ((ck.0 >> 64) as u64),
            cache: Some((self.media.rendered.clone(), ck)),
            stages: None,
            view_cache: None,
            upright_source: None,
        })
    }

    /// A square close-up of `face` (normalized, in the photo's upright frame) for a People card: the
    /// photo's own look with its crop replaced by a square around the face (room for hair and chin),
    /// `edge` pixels across (≤ 512). The source level is the smallest that keeps the face sharp, up
    /// to the preview. Cached like [`Self::variant_job`], and `key` likewise follows the content.
    pub fn face_job(&mut self, id: PhotoId, face: lightcraft_geom::Rect, edge: usize) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        // `face` is on the upright (EXIF-oriented) photo; the crop below is in the frame after the
        // user's Rotate Left/Right, so carry the box (and the photo's size) over to it.
        let orient = p.develop.orientation;
        let face = orient.map_norm_rect(face);
        let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
        let (w, h) = if orient.swaps_axes() { (h, w) } else { (w, h) };
        let side = ((face.x1 - face.x0) * w).max((face.y1 - face.y0) * h) * 1.7;
        // finite, within the photo, and never wider than its short side (so the clamps below are valid)
        let side = if side.is_finite() { side.clamp(1.0, w.min(h)) } else { w.min(h) };
        let (cx, cy) = ((face.x0 + face.x1) / 2.0 * w, (face.y0 + face.y1) / 2.0 * h);
        let (cx, cy) = (if cx.is_finite() { cx } else { w / 2.0 }, if cy.is_finite() { cy } else { h / 2.0 });
        let (x0, y0) = (cx.clamp(side / 2.0, w - side / 2.0) - side / 2.0, cy.clamp(side / 2.0, h - side / 2.0) - side / 2.0);
        let rect = lightcraft_geom::Rect { x0: x0 / w, y0: y0 / h, x1: (x0 + side) / w, y1: (y0 + side) / h };
        let mut settings = (*p.develop).clone();
        settings.crop = lightcraft_develop::Crop { geometry: lightcraft_geom::CropGeometry { rect, angle: 0.0 }, ..Default::default() };
        let edge = edge.clamp(16, SourceLevel::Thumb.max_edge());
        // pixels along the long edge that leave `edge` across the crop
        let needed = (edge as f64 * w.max(h) / side).ceil().min(SourceLevel::Preview.max_edge() as f64);
        let level = SourceLevel::for_size(needed as usize);
        let source = self.media.source_ref(&p, level);
        let ck = Self::variant_key(&p, &settings, edge);
        Some(RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: Some(Hasher128::new().str(&content_key(&p)).finish()),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: job_info(&p, &settings),
            develops_raw: p.develops_raw(),
            settings: Arc::new(settings),
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            key: (ck.0 as u64) ^ ((ck.0 >> 64) as u64),
            cache: Some((self.media.rendered.clone(), ck)),
            stages: None,
            view_cache: None,
            upright_source: None,
        })
    }

    /// Size-independent cache key of a photo's view render (loupe) for its current settings.
    /// `large`: the larger view Build 1:1 Previews keeps apart, so a loupe render never replaces it.
    fn view_key(p: &Photo, settings_hash: u64, apply_crop: bool, large: bool) -> Hash128 {
        Hasher128::new()
            .str(&content_key(p))
            .str(if large { "view-1:1" } else { "view" })
            .u64(settings_hash)
            .u64(apply_crop as u64)
            .u64(RENDER_CACHE_VERSION)
            .u64(crate::camera_profiles::cache_key())
            .finish()
    }

    /// The loupe's render job: like [`Self::render_job`], and a full-quality result is kept as the
    /// photo's view preview (memory, and disk with a library) for [`Self::quick_view_job`].
    pub fn loupe_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        let p = self.catalog.photo(id)?;
        let settings_hash = self.media.settings_hashes.get(id, &p.develop);
        job.view_cache = Some((self.media.rendered.clone(), Self::view_key(p, settings_hash, apply_crop, false)));
        Some(job)
    }

    /// A view preview of `id` built ahead of viewing, `edge` pixels long (`large`: Build 1:1
    /// Previews), and where it is kept: the job never writes it itself (see
    /// [`PreviewCache::put_ahead_at`]).
    pub(crate) fn built_view_job(&mut self, id: PhotoId, edge: usize, large: bool) -> Option<(RenderJob, (Arc<PreviewCache>, Hash128))> {
        let job = self.render_job(id, edge, edge, false, true)?;
        let p = self.catalog.photo(id)?;
        let settings_hash = self.media.settings_hashes.get(id, &p.develop);
        let key = Self::view_key(p, settings_hash, true, large);
        Some((job, (self.media.rendered.clone(), key)))
    }

    /// The embedded preview of an unedited raw (path, loader), when the app installed a loader.
    fn embedded_of(&self, p: &Photo) -> Option<(String, PreviewLoader)> {
        match (&p.source, &self.media.preview_loader) {
            (Source::File { path }, Some(l)) if p.kind == MediaKind::Raw && crate::import::has_import_look(p) => Some((path.clone(), l.clone())),
            _ => None,
        }
    }

    /// Something to show in the loupe right away for `id` (see [`QuickJob`]): its cached view
    /// render, else the embedded preview of an unedited raw, else a cached or fresh thumbnail.
    pub fn quick_view_job(&mut self, id: PhotoId, max_edge: usize, apply_crop: bool) -> Option<QuickJob> {
        let p = self.catalog.photo(id)?.clone();
        let small = self.thumb_job(id, THUMB_SIZES[THUMB_SIZES.len() - 1])?;
        let settings_hash = self.media.settings_hashes.get(id, &p.develop);
        // (the thumbnail job itself starts with the cached thumbnail, after the sharper embedded
        // preview); a view built ahead by Build 1:1 Previews when the loupe has none yet
        let cached = vec![
            (self.media.rendered.clone(), Self::view_key(&p, settings_hash, apply_crop, false)),
            (self.media.rendered.clone(), Self::view_key(&p, settings_hash, apply_crop, true)),
        ];
        let h = Hasher128::new().str(&content_key(&p)).str("quick").u64(settings_hash).u64(apply_crop as u64).finish();
        let key = h.0 as u64;
        let embedded = self.embedded_of(&p).map(|(path, l)| (path, l, max_edge.clamp(1, SourceLevel::Preview.max_edge())));
        Some(QuickJob { request_id: 0, photo: id, key, cached, embedded, small: apply_crop.then(|| Box::new(small)) })
    }

    /// A first grid thumbnail for an unedited raw: the cached render for `job` (the real
    /// thumbnail job, from [`Self::thumb_job`]) if there is one — then the result carries
    /// [`QuickSource::Cached`] and `job.key` and is final — else its embedded preview. `None` for
    /// other photos (render them directly).
    pub fn quick_thumb_job(&mut self, job: &RenderJob) -> Option<QuickJob> {
        let p = self.catalog.photo(job.photo)?.clone();
        let (path, l) = self.embedded_of(&p)?;
        let edge = job.request.max_w.max(job.request.max_h);
        Some(QuickJob {
            request_id: 0,
            photo: job.photo,
            key: job.key,
            cached: job.cache.clone().into_iter().collect(),
            embedded: Some((path, l, edge)),
            small: None,
        })
    }

    /// Accept a finished job's loaded source into the cache.
    pub fn accept(&mut self, r: &RenderResult) {
        if let Some(src) = &r.loaded
            && r.source_key.is_none_or(|key| self.catalog.photo(r.photo).is_some_and(|p| Hasher128::new().str(&content_key(p)).finish() == key))
        {
            self.media.insert_source(r.photo, r.level, src.clone());
        }
    }

    /// Synchronous render (CLI, MCP, tests).
    pub fn render_now(&mut self, id: PhotoId, max_w: usize, max_h: usize) -> Result<Rendered, String> {
        lightcraft_pipeline::check_output_size(max_w, max_h)?;
        let job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        let r = job.run();
        self.accept(&r);
        r.rendered
    }

    /// Synchronous render for export: like [`Self::render_now`], into colour space `space` with
    /// sample format `depth`.
    pub fn render_export(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lightcraft_pipeline::OutputSpace,
        depth: lightcraft_pipeline::OutputDepth,
    ) -> Result<Rendered, String> {
        let r = self.export_job(id, max_w, max_h, space, depth)?.run();
        self.accept(&r);
        r.rendered
    }

    /// The job [`Self::render_export`] runs, to run elsewhere (e.g. a background export thread).
    pub fn export_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lightcraft_pipeline::OutputSpace,
        depth: lightcraft_pipeline::OutputDepth,
    ) -> Result<RenderJob, String> {
        lightcraft_pipeline::check_output_size(max_w, max_h)?;
        if self.develop_of(id).is_some_and(|d| d.enhance.denoise > 0.0 && d.enhance.ai.is_some_and(|a| a.preview)) {
            return Err("Run Apply AI Denoise at full resolution before exporting the preview result.".into());
        }
        let mut job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        // Final exports use original source geometry and detail even at small output
        // sizes. Preview dimensions are rounded independently (4096x4 -> 2560x3),
        // so fitting that proxy can change both aspect ratio and requested size.
        self.at_full_level(&mut job);
        job.request.space = space;
        job.request.depth = depth;
        job.key ^= (space as u64 + 1).wrapping_mul(0xa076_1d64_78bd_642f) ^ (depth as u64 + 1).wrapping_mul(0xe703_7ed1_a0b4_28db);
        Ok(job)
    }

    /// The loupe's 1:1 render of `id` fitting `max_w × max_h`: like [`Self::render_job`], always
    /// from the original at its native resolution (never a binned preview, whatever the size: a
    /// crop at 100% needs the crop's own pixels) and never kept in the preview caches. An original
    /// that can't be read fails it rather than falling back to its smart preview: a proxy enlarged
    /// to full size is no 1:1 view.
    pub fn detail_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        self.at_full_level(&mut job);
        if let SourceRef::File { fallback, .. } | SourceRef::RawFile { fallback, .. } = &mut job.source {
            *fallback = None;
        }
        Some(job)
    }

    /// Render `job` from its photo's original at native resolution (an offline original keeps its
    /// smart preview fallback), with the job key that level gets.
    fn at_full_level(&mut self, job: &mut RenderJob) {
        let Some(photo) = self.catalog.photo(job.photo).cloned() else { return };
        job.source = self.media.source_ref(&photo, SourceLevel::Full);
        job.key ^= ((job.level as u64) ^ (SourceLevel::Full as u64)) << 60;
        job.level = SourceLevel::Full;
        if job.upright_source.is_none() && job.settings.upright_unsolved() {
            job.upright_source = Some(self.media.source_ref(&photo, SourceLevel::Preview));
        }
    }

    /// Prefer decoder facts to header-only metadata for pixel-statistics commands.
    pub fn source_info(&self, id: PhotoId) -> SourceInfo {
        let header = self.catalog.photo(id).map(|p| job_info(p, &p.develop)).unwrap_or_default();
        self.media.source_facts(id, header)
    }

    /// The source proxy for pixel-statistics commands (auto tone/WB), loading synchronously.
    pub fn source_now(&mut self, id: PhotoId, level: SourceLevel) -> Result<Arc<RgbFrame>, String> {
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let r = self.media.source_ref(&p, level).load_source()?;
        let image = r.image.clone();
        self.media.insert_source(id, level, r);
        Ok(image)
    }

    /// The automatic Upright transform for `mode` of photo `id` under `settings` and why it corrects
    /// less than `mode` asks for, if it does ([`upright_noted_from`]), keeping its preview-level
    /// source decoded for the renders that follow.
    pub(crate) fn upright_transform(
        &mut self,
        id: PhotoId,
        settings: &DevelopSettings,
        mode: Upright,
    ) -> Result<(Homography, Option<&'static str>), String> {
        self.source_now(id, SourceLevel::Preview)?;
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let source = self.media.source_ref(&p, SourceLevel::Preview);
        upright_noted_from(&source, &job_info(&p, settings), settings, mode)
    }
}

/// What an import learns from a file header (set by the app from `lightcraft-codecs`/`-raw`).
#[derive(Clone, Debug, Default)]
pub struct ProbeInfo {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub kind: MediaKind,
    pub file_size: u64,
    /// File timestamp sampled around probing; unknown timestamps are never reused on native hosts.
    pub modified: Option<std::time::SystemTime>,
    pub captured: Option<String>,
    pub meta: lightcraft_catalog::Meta,
    pub as_shot_wb: Option<(f64, f64)>,
    pub measured_wb: bool,
    /// The file's content identity (hex), for duplicate detection: BLAKE3 as the native probe
    /// computes it ([`lightcraft_preview::ContentId`]). Import → Copy verifies each copy against
    /// it instead of reading the source again.
    pub content_hash: Option<String>,
    /// Lens corrections embedded in the file (DNG opcodes).
    pub embedded_lens: Option<lightcraft_develop::EmbeddedLens>,
    /// The file's embedded XMP packet, with its Exif rating added when the packet states none (a packet of just that
    /// rating when the file has none); read on import, where a rendered file's develop settings in it are left out.
    pub xmp: Option<String>,
    /// The file's Exif orientation, when it states one: how its stored pixels turn upright (`width` and `height` are
    /// the upright size).
    pub orientation: Option<lightcraft_geom::Orientation>,
    /// A raw variant that can't be decoded yet: why. The file is described (and will be shown and
    /// edited) from its embedded preview; see [`lightcraft_catalog::Photo::preview_only`].
    pub preview_only: Option<String>,
}

pub type FileProbe = Arc<dyn Fn(&str) -> Result<ProbeInfo, String> + Send + Sync>;

#[cfg(test)]
mod thumbnail_hash_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod bugfix_develop_tests;
