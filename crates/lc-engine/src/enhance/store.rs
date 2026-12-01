//! The content-addressed store of AI results beside the catalog.
//! Generated pixels stay re-editable and undoable without TIFF copies of photos.
//! `<library>/Patches/remove/<key>.lip` stores an AI removal's linear RGBA patch and
//! `<library>/Patches/denoise/<key>.lip` an AI Denoise result (RGB).
//!
//! Keys are 32 hex digits naming the inputs (source photo content, stroke / model, engine, seed),
//! so a key always names the same pixels; a denoise preview's key adds `-<edge>`. Files are
//! written durably (an AI result can't always be made again the same way). Without a library on
//! disk (demo, tests, the web) results live in memory for the session.
//!
//! `.lip` files: `LIPX`, format version, channels (3 or 4), encoding, two reserved bytes, width
//! and height (u32 LE), then zlib-deflated u16 LE samples, interleaved. Encoding 1 stores colour
//! as `√(v / 16)` (linear 0..16, fine steps in the shadows) and alpha linearly.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use li_raster::RgbFrame;
use lightcraft_preview::Hasher128;

/// What a stored result is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Denoise,
    Remove,
}

impl Kind {
    fn dir(self) -> &'static str {
        match self {
            Kind::Remove => "remove",
            Kind::Denoise => "denoise",
        }
    }
}

/// A float raster: `channels` (3 = RGB, 4 = RGB + alpha) interleaved samples per pixel.
#[derive(Clone, Debug, PartialEq)]
pub struct Raster {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub data: Vec<f32>,
}

const MAGIC: &[u8; 4] = b"LIPX";
const VERSION: u8 = 1;
const SQRT16: u8 = 1;
/// Largest colour value kept (linear).
pub const MAX_LINEAR: f32 = 16.0;

/// Encode a raster as a `.lip` file.
pub fn encode(r: &Raster) -> Vec<u8> {
    encode_samples(r.width, r.height, r.channels, &r.data)
}

/// Encode `width × height` pixels of `channels` interleaved samples as a `.lip` file.
pub fn encode_samples(width: usize, height: usize, c: usize, data: &[f32]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(data.len() * 2);
    for (i, v) in data.iter().enumerate() {
        let q = if c == 4 && i % 4 == 3 { v.clamp(0.0, 1.0) } else { (v.max(0.0) / MAX_LINEAR).min(1.0).sqrt() };
        raw.extend_from_slice(&((q * 65535.0 + 0.5) as u16).to_le_bytes());
    }
    let mut out = Vec::with_capacity(raw.len() / 2 + 16);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[VERSION, c as u8, SQRT16, 0, 0, 0]);
    out.extend_from_slice(&(width as u32).to_le_bytes());
    out.extend_from_slice(&(height as u32).to_le_bytes());
    out.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(&raw, 3));
    out
}

/// Decode a `.lip` file.
pub fn decode(bytes: &[u8]) -> Result<Raster, String> {
    if bytes.len() < 18 || &bytes[..4] != MAGIC {
        return Err("not a Local Image patch file".into());
    }
    let (version, c, enc) = (bytes[4], bytes[5] as usize, bytes[6]);
    if version != VERSION || enc != SQRT16 || !(c == 3 || c == 4) {
        return Err(format!("unsupported patch file (version {version}, encoding {enc}, {c} channels)"));
    }
    let u32_at = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]) as usize;
    let (w, h) = (u32_at(10), u32_at(14));
    // No patch is larger than the largest photo the app opens (library folders can come from elsewhere).
    let pixels = w.checked_mul(h).filter(|p| *p as u64 <= lightcraft_codecs::DESKTOP_PHOTO_PIXELS).ok_or("patch file too large")?;
    let n = pixels * c;
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&bytes[18..], n * 2).map_err(|e| format!("damaged patch file: {e:?}"))?;
    if raw.len() != n * 2 {
        return Err("damaged patch file (short)".into());
    }
    let data = raw
        .as_chunks::<2>()
        .0
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let q = u16::from_le_bytes(*b) as f32 / 65535.0;
            if c == 4 && i % 4 == 3 { q } else { q * q * MAX_LINEAR }
        })
        .collect();
    Ok(Raster { width: w, height: h, channels: c, data })
}

/// A key from its inputs (32 hex digits).
pub fn key_of(parts: &[&str]) -> String {
    let mut h = Hasher128::new();
    h.str("local-image-ai-result-v1");
    for p in parts {
        h.str(p);
    }
    h.finish().to_string()
}

/// Whether `key` can name a file: 32 to 40 lowercase hex digits and dashes (a [`key_of`] key, or
/// a denoise preview's `<key>-<edge>`). Anything else never names a file.
pub fn valid_key(key: &str) -> bool {
    (32..=40).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
}

struct State {
    root: Option<PathBuf>,
    /// Results kept in memory (no library on disk), and the decoded files recently read.
    mem: HashMap<(Kind, String), Arc<Raster>>,
}

static STATE: RwLock<Option<State>> = RwLock::new(None);
/// Whether a file exists, as last seen (so the UI never stats files every frame).
static EXISTS: Mutex<Option<HashMap<(Kind, String), bool>>> = Mutex::new(None);
/// Files already reported unreadable or damaged.
static DAMAGED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.write().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| State { root: None, mem: HashMap::new() }))
}

/// The library's `Patches` folder (`None`: results stay in memory). Set when a library opens.
///
/// Renders read from it; writes go where the writing session's library is (see [`put`]), so
/// sessions without a library (the demo, tests) keep theirs in memory whatever is open.
pub fn set_root(dir: Option<PathBuf>) {
    with_state(|s| s.root = dir);
    *EXISTS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn root() -> Option<PathBuf> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.root.clone())
}

/// `<library>/Patches` for a library folder.
pub fn root_for_library(dir: &Path) -> PathBuf {
    dir.join("Patches")
}

fn path(root: &Path, kind: Kind, key: &str) -> PathBuf {
    root.join(kind.dir()).join(format!("{key}.lip"))
}

fn note_exists(kind: Kind, key: &str, yes: bool) {
    EXISTS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert((kind, key.to_owned()), yes);
}

/// Store `r` under `key`: in the `Patches` folder `to` (a library's), else in memory.
pub fn put(kind: Kind, key: &str, r: &Raster, to: Option<&Path>) -> Result<(), String> {
    put_samples(kind, key, r.width, r.height, r.channels, &r.data, to)
}

/// Store an RGB image under `key` (see [`put`]).
pub fn put_rgb(kind: Kind, key: &str, img: &RgbFrame, to: Option<&Path>) -> Result<(), String> {
    put_samples(kind, key, img.width, img.height, 3, img.data.as_flattened(), to)
}

/// The RGB image stored under `key` (an RGBA one loses its alpha).
pub fn get_rgb(kind: Kind, key: &str) -> Option<RgbFrame> {
    let r = get(kind, key)?;
    let data = r.data.chunks_exact(r.channels).map(|p| [p[0], p[1], p[2]]).collect();
    Some(RgbFrame { width: r.width, height: r.height, data })
}

fn put_samples(kind: Kind, key: &str, width: usize, height: usize, channels: usize, data: &[f32], to: Option<&Path>) -> Result<(), String> {
    if !valid_key(key) {
        return Err(format!("invalid key `{key}`"));
    }
    match to {
        #[cfg(not(target_arch = "wasm32"))]
        Some(root) => {
            let p = path(root, kind, key);
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            li_fs::write_atomic(&p, &encode_samples(width, height, channels, data)).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        _ => {
            let r = Raster { width, height, channels, data: data.to_vec() };
            with_state(|s| s.mem.insert((kind, key.to_owned()), Arc::new(r)));
        }
    }
    note_exists(kind, key, true);
    Ok(())
}

/// The file under `key` in `root`. An unreadable or damaged one reads as missing and is logged once.
fn read(kind: Kind, key: &str, root: &Path) -> Option<Raster> {
    let p = path(root, kind, key);
    let r = match std::fs::read(&p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        r => r.map_err(|e| e.to_string()).and_then(|b| decode(&b)),
    };
    r.inspect_err(|e| {
        if DAMAGED.lock().unwrap_or_else(|e| e.into_inner()).insert(p.clone()) {
            log::warn!("{}: {e}; shown as missing", p.display());
        }
    })
    .ok()
}

/// The result stored in the `Patches` folder `root` under `key`.
pub fn get_at(kind: Kind, key: &str, root: &Path) -> Option<Raster> {
    if !valid_key(key) {
        return None;
    }
    read(kind, key, root)
}

/// The result stored under `key` (in memory, or in the open library's folder), if any.
pub fn get(kind: Kind, key: &str) -> Option<Arc<Raster>> {
    if !valid_key(key) {
        return None;
    }
    if let Some(r) = STATE.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.mem.get(&(kind, key.to_owned())).cloned()) {
        return Some(r);
    }
    let r = read(kind, key, &root()?);
    note_exists(kind, key, r.is_some());
    r.map(Arc::new)
}

/// Whether `key` is stored (answered from memory after the first look).
pub fn exists(kind: Kind, key: &str) -> bool {
    if !valid_key(key) {
        return false;
    }
    if let Some(v) = EXISTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&(kind, key.to_owned())).copied()) {
        return v;
    }
    let yes = STATE.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.mem.contains_key(&(kind, key.to_owned())))
        || root().is_some_and(|r| path(&r, kind, key).is_file());
    note_exists(kind, key, yes);
    yes
}

/// Delete `key` (missing is fine). Tests only: the store never deletes a result, because undo
/// steps, copies and saved settings can still name its key and it can't always be made again.
#[cfg(test)]
pub(crate) fn delete(kind: Kind, key: &str) {
    if !valid_key(key) {
        return;
    }
    with_state(|s| s.mem.remove(&(kind, key.to_owned())));
    if let Some(root) = root() {
        let _ = std::fs::remove_file(path(&root, kind, key));
    }
    note_exists(kind, key, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raster(c: usize) -> Raster {
        let (w, h) = (37, 11);
        Raster {
            width: w,
            height: h,
            channels: c,
            data: (0..w * h * c).map(|i| if c == 4 && i % 4 == 3 { (i % 5) as f32 / 4.0 } else { (i % 97) as f32 * 0.013 }).collect(),
        }
    }

    #[test]
    fn files_round_trip_within_the_encoding_steps() {
        for c in [3, 4] {
            let r = raster(c);
            let back = decode(&encode(&r)).unwrap();
            assert_eq!((back.width, back.height, back.channels), (r.width, r.height, c));
            for (a, b) in r.data.iter().zip(&back.data) {
                assert!((a - b).abs() <= a.abs() * 3e-4 + 2e-5, "{a} {b}");
            }
        }
        // out of range: negatives clip to 0, colour above 16 to 16
        let r = Raster { width: 1, height: 1, channels: 3, data: vec![-1.0, 20.0, 1e-5] };
        let back = decode(&encode(&r)).unwrap();
        assert_eq!(back.data[0], 0.0);
        assert!((back.data[1] - MAX_LINEAR).abs() < 1e-3);
        assert!((back.data[2] - 1e-5).abs() < 2e-6);
        assert!(decode(b"LIPX").is_err() && decode(b"nope nope nope nope").is_err());
    }

    #[test]
    fn files_larger_than_the_largest_photo_are_refused_before_inflating() {
        let (w, h) = (1u32 << 14, (1u32 << 13) + 1);
        const { assert!((1u64 << 14) * ((1 << 13) + 1) > lightcraft_codecs::DESKTOP_PHOTO_PIXELS) };
        let mut file = encode_samples(1, 1, 3, &[0.0; 3]);
        file[10..14].copy_from_slice(&w.to_le_bytes());
        file[14..18].copy_from_slice(&h.to_le_bytes());
        assert_eq!(decode(&file).unwrap_err(), "patch file too large");
    }

    #[test]
    fn keys_name_their_inputs() {
        let a = key_of(&["photo", "stroke"]);
        assert_eq!(a.len(), 32);
        assert!(valid_key(&a));
        assert_ne!(a, key_of(&["photos", "troke"]));
        assert_eq!(a, key_of(&["photo", "stroke"]));
        assert!(!valid_key("../../etc/passwd") && !valid_key("ABC"));
    }

    #[test]
    fn results_are_kept_in_memory_or_in_a_library_folder() {
        let key = key_of(&["store-test", &std::process::id().to_string()]);
        assert!(!exists(Kind::Remove, &key) && get(Kind::Remove, &key).is_none());
        put(Kind::Remove, &key, &raster(4), None).unwrap();
        assert!(exists(Kind::Remove, &key));
        assert_eq!(get(Kind::Remove, &key).unwrap().width, 37);
        delete(Kind::Remove, &key);
        assert!(!exists(Kind::Remove, &key) && get(Kind::Remove, &key).is_none());
        // a library's folder: a file, read back as it was
        let dir = std::env::temp_dir().join(format!("lc-enhance-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key2 = key_of(&["store-test-disk"]);
        put(Kind::Remove, &key2, &raster(3), Some(&dir)).unwrap();
        assert!(dir.join("remove").join(format!("{key2}.lip")).is_file());
        let back = get_at(Kind::Remove, &key2, &dir).unwrap();
        assert_eq!((back.width, back.channels), (37, 3));
        assert!(put(Kind::Remove, "../../x", &raster(4), Some(&dir)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Warnings;

    impl log::Log for Warnings {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Warn
        }
        fn log(&self, r: &log::Record) {
            if self.enabled(r.metadata()) {
                WARNINGS.lock().unwrap_or_else(|e| e.into_inner()).push(r.args().to_string());
            }
        }
        fn flush(&self) {}
    }

    #[test]
    fn a_damaged_file_reads_as_missing_and_is_logged_once_with_its_reason() {
        static LOGGER: Warnings = Warnings;
        log::set_logger(&LOGGER).expect("no other logger in this test binary");
        log::set_max_level(log::LevelFilter::Warn);
        let dir = std::env::temp_dir().join(format!("lc-enhance-store-damaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = key_of(&["store-test-damaged", &std::process::id().to_string()]);
        put(Kind::Remove, &key, &raster(4), Some(&dir)).unwrap();
        let file = dir.join("remove").join(format!("{key}.lip"));
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
        assert!(get_at(Kind::Remove, &key, &dir).is_none() && get_at(Kind::Remove, &key, &dir).is_none());
        let logged: Vec<String> = WARNINGS.lock().unwrap().iter().filter(|m| m.contains(&key)).cloned().collect();
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(logged[0].contains("damaged patch file"), "{logged:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
