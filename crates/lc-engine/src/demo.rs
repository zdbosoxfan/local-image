//! The demo library: procedurally generated photos with realistic metadata, albums and a few edits.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use li_raster::RgbFrame;
use lightcraft_catalog::{Album, Flag, Meta, Op, Photo, Source};
use lightcraft_develop::DevelopSettings;
use lightcraft_scenes::{Kind, Scene};

use crate::Session;

pub fn load(s: &mut Session) {
    let scenes = lightcraft_scenes::demo_library();
    let mut ids = Vec::new();
    let mut ops = Vec::new();
    for sc in &scenes {
        let id = s.catalog.alloc_photo_id();
        let file = format!("LC{:05}.JPG", 1200 + sc.id * 7);
        let mut p = Photo::new(id, Source::Demo { scene: sc.id }, &file, "JPEG", sc.width, sc.height, "2026-09-28T09:30:00");
        p.captured = Some(sc.meta.captured.clone());
        p.file_size = (sc.width as u64 * sc.height as u64) / 3;
        p.meta = Meta {
            camera: sc.meta.camera.into(),
            lens: sc.meta.lens.into(),
            focal_mm: Some(sc.meta.focal_mm),
            aperture: Some(sc.meta.aperture),
            shutter: sc.meta.shutter.into(),
            iso: Some(sc.meta.iso),
            location: sc.meta.location.into(),
            title: sc.name.clone(),
            keywords: sc.meta.keywords.iter().map(|k| k.to_string()).collect(),
            creator: "Local Image Demo".into(),
            ..Default::default()
        };
        p.rating = [0, 3, 4, 5, 2, 0, 4, 3][sc.id as usize % 8];
        p.flag = match sc.id % 6 {
            1 => Flag::Pick,
            4 => Flag::Reject,
            _ => Flag::None,
        };
        // A few photos come pre-edited so the grid shows the "edited" badge and variety.
        let mut d = DevelopSettings::default();
        match sc.id {
            3 => {
                d.light.highlights = -60.0;
                d.light.shadows = 35.0;
                d.color.vibrance = 25.0;
                d.vignette.amount = -20.0;
            }
            4 => {
                d.light.exposure = 0.35;
                d.effects.clarity = 20.0;
                d.effects.dehaze = 15.0;
            }
            9 => {
                d.treatment = lightcraft_develop::Treatment::Bw;
                d.light.contrast = 35.0;
            }
            _ => {}
        }
        p.develop = Arc::new(d);
        ids.push(id);
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    let folder = s.catalog.alloc_album_id();
    ops.push(Op::AddAlbum {
        album: Album { id: folder, name: "Travel 2026".into(), parent: None, folder: true, photos: vec![], cover: None, smart: None, quick: false },
    });
    let by_kw = |kw: &str| -> Vec<_> { scenes.iter().zip(&ids).filter(|(sc, _)| sc.meta.keywords.contains(&kw)).map(|(_, id)| *id).collect() };
    for (name, parent, photos) in [
        ("Mountains", Some(folder), by_kw("mountains")),
        ("Coastlines", Some(folder), [by_kw("ocean"), by_kw("beach")].concat()),
        ("Deserts", Some(folder), by_kw("desert")),
        ("Night Sky", None, by_kw("night")),
        ("Garden", None, by_kw("flower")),
        ("Portfolio", None, ids.iter().copied().step_by(3).collect()),
    ] {
        let id = s.catalog.alloc_album_id();
        let cover = photos.first().copied();
        ops.push(Op::AddAlbum { album: Album { id, name: name.into(), parent, folder: false, photos, cover, smart: None, quick: false } });
    }
    for op in ops {
        let _ = s.catalog.apply(op);
    }
    if let Some(first) = s.visible_cloned().first() {
        s.selection = crate::Selection::single(*first);
    }
}

/// What a generated scene's pixels depend on: its kind, seed, own width and height, and the long
/// edge asked for.
type SceneKey = (Kind, u32, u32, u32, usize);

/// One scene at one size: empty while it is generated.
type SceneSlot = Arc<OnceLock<Arc<RgbFrame>>>;

/// The scenes generated in this process, most recently used first.
static SCENES: Mutex<Vec<(SceneKey, SceneSlot)>> = Mutex::new(Vec::new());

/// The pixels of `scene` within `max_edge`, generated once and shared: every pixel runs the scene's
/// noise functions, so a 24 MP original costs minutes of CPU time on a small machine. Requests for
/// a scene being generated wait for it. The most recently used ones are kept, up to half the memory
/// budget.
pub(crate) fn scene_pixels(scene: &Scene, max_edge: usize) -> Arc<RgbFrame> {
    let key = (scene.kind, scene.seed, scene.width, scene.height, max_edge);
    let slot = {
        let mut scenes = SCENES.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = match scenes.iter().position(|(k, _)| *k == key) {
            Some(i) => scenes.remove(i),
            None => (key, SceneSlot::default()),
        };
        let slot = entry.1.clone();
        scenes.insert(0, entry);
        slot
    };
    // the list is not locked meanwhile: other scenes and sizes are served
    let pixels = slot.get_or_init(|| Arc::new(generate(scene, max_edge))).clone();
    trim(&mut SCENES.lock().unwrap_or_else(PoisonError::into_inner), crate::memory::budget() / 2);
    pixels
}

/// Drop the least recently used scenes past `limit` bytes; those being generated stay.
fn trim(scenes: &mut Vec<(SceneKey, SceneSlot)>, limit: usize) {
    let mut held = 0;
    scenes.retain(|(_, slot)| {
        let Some(image) = slot.get() else { return true };
        held += size_of_val(image.data.as_slice());
        held <= limit
    });
}

/// Render a scene without needing a thread that may itself be waiting for it. A rayon worker renders
/// alone: in parallel, it would run queued jobs while it waits for rows other workers took, and one
/// of those could ask for this very scene and wait for the generation further down its own stack.
/// Other callers render in parallel on [`render_pool`].
fn generate(scene: &Scene, max_edge: usize) -> RgbFrame {
    if rayon::current_thread_index().is_none()
        && let Some(pool) = render_pool()
    {
        return pool.install(|| scene.render_fit(max_edge));
    }
    scene.render_fit_serial(max_edge)
}

/// Threads that only render scenes, as many as the compute budget; `None` where they can't start.
fn render_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(lightcraft_sysmem::profile().threads)
            .thread_name(|i| format!("lc-demo-scene-{i}"))
            .build()
            .map_err(|e| log::warn!("couldn't start the demo scene pool ({e}); demo scenes render on one thread"))
            .ok()
    })
    .as_ref()
}
