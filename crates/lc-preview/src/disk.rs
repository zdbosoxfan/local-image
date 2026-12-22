//! Rendered thumbnails on disk: `<dir>/<2 hex>/<32 hex>.jpg`, bounded in bytes.
//!
//! The cache is disposable: files are written via temp + rename (readers never see partial
//! files) but not fsynced; unreadable files are deleted and re-rendered. When the total size
//! exceeds the budget, the least recently used files (by modification time, refreshed on read)
//! are removed down to 80 % of the budget.
//!
//! The cache only ever lists, counts or deletes files of its own name shape
//! (`<2 hex>/<32 hex>.jpg` and the shared temp files of [`DiskCache::put`], see
//! [`is_cache_file`]): the directory may be shared with other files (e.g. a library opened on a
//! photo folder that already has a `thumbs/` folder), and those are never touched (issue #98).
//! A shard directory that is a symlink or junction is not followed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use li_raster::Rgba8;

use crate::Hash128;

const QUALITY: u8 = 90;

/// Most bytes of one entry read into memory (a thumbnail is a few hundred KB).
const MAX_ENTRY_BYTES: u64 = 64 << 20;

/// Most pixels of a cached image: the photo decoders' own limit (128 Mi). It holds for writes too,
/// since [`DiskCache::get`] deletes an entry it can't decode.
const MAX_ENTRY_PIXELS: usize = 1 << 27;

/// How many files a prune or clear goes through between two looks at the gate
/// ([`DiskCache::set_gate`]): a `stat` for every file would slow a pass over a big cache.
const GATE_EVERY: usize = 256;

/// Whether the cache may change its folder now (see [`DiskCache::set_gate`]).
pub type WriteGate = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct DiskCache {
    dir: PathBuf,
    /// Bytes the cache may hold (changed in place by [`DiskCache::set_budget`]).
    budget: AtomicU64,
    /// Bytes on disk (`None` until first scanned).
    total: Mutex<Option<u64>>,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub writes: AtomicU64,
    /// Asked before anything in the folder is written or removed.
    gate: OnceLock<WriteGate>,
}

impl DiskCache {
    pub fn new(dir: &Path, budget: u64) -> DiskCache {
        DiskCache {
            dir: dir.to_path_buf(),
            budget: AtomicU64::new(budget),
            total: Mutex::new(None),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            gate: OnceLock::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Bytes the cache may hold.
    pub fn budget(&self) -> u64 {
        self.budget.load(Ordering::Relaxed)
    }

    /// Change the budget in place: the files stay valid (they are keyed by content), so a resize
    /// keeps them; a smaller budget is enforced by the next write, like any other overflow.
    pub fn set_budget(&self, bytes: u64) {
        self.budget.store(bytes, Ordering::Relaxed);
    }

    /// Ask `gate` before this cache writes or removes anything in its folder: while it says
    /// `false` the folder is left as it is. The library gives one that says `false` while its
    /// path leads to another folder than the one it was opened from, so a share mounted over the
    /// library neither gets this library's thumbnails nor has its own pruned to this library's
    /// budget. Reads are not gated: a thumbnail is named after what it shows. Set once (a second
    /// gate is ignored).
    pub fn set_gate(&self, gate: WriteGate) {
        let _ = self.gate.set(gate);
    }

    /// Whether the folder may be changed now: there is no gate, or it says so.
    fn writable(&self) -> bool {
        self.gate.get().is_none_or(|g| g())
    }

    /// Whether a pass over many files may go on at file number `done`: the gate is looked at
    /// every [`GATE_EVERY`] files.
    fn may_go_on(&self, done: usize) -> bool {
        done == 0 || !done.is_multiple_of(GATE_EVERY) || self.writable()
    }

    fn path(&self, key: Hash128) -> PathBuf {
        let hex = key.to_string();
        self.dir.join(&hex[..2]).join(format!("{hex}.jpg"))
    }

    pub fn get(&self, key: Hash128) -> Option<Rgba8> {
        let p = self.path(key);
        let read = || li_fs::read::file_with_chunk(&p, MAX_ENTRY_BYTES, 64 << 10).ok();
        let Some(bytes) = p.parent().filter(|d| is_real_dir(d)).and_then(|_| read()) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        match decode_jpeg(&bytes) {
            Some(img) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                // refresh recency for pruning
                if self.writable()
                    && let Ok(f) = std::fs::File::options().write(true).open(&p)
                {
                    let _ = f.set_modified(std::time::SystemTime::now());
                }
                Some(img)
            }
            None => {
                if self.writable() {
                    log::warn!("preview cache: dropping unreadable {}", p.display());
                    if std::fs::remove_file(&p).is_ok() {
                        self.adjust_total(0, bytes.len() as u64);
                    }
                }
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    pub fn put(&self, key: Hash128, img: &Rgba8) {
        if !self.writable() {
            return;
        }
        let Some(bytes) = encode_jpeg(img) else { return };
        let p = self.path(key);
        let Some(parent) = p.parent() else { return };
        if std::fs::create_dir_all(parent).is_err() || !is_real_dir(parent) {
            return;
        }
        // know the current total before adding (the first scan must not count this file twice)
        let _ = self.size();
        // A rewrite replaces the old file, so only the size difference is new.
        let replaced = std::fs::metadata(&p).ok().filter(|m| m.is_file()).map_or(0, |m| m.len());
        if li_fs::write_atomic_nosync(&p, &bytes).is_err() {
            return;
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        if self.adjust_total(bytes.len() as u64, replaced) > self.budget() {
            self.prune();
        }
    }

    /// Apply a size change to the running total under its mutex (held only for the arithmetic,
    /// so writes stay concurrent). Does nothing until the first scan has set the total; returns
    /// the new total (0 while unknown).
    fn adjust_total(&self, added: u64, removed: u64) -> u64 {
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        match t.as_mut() {
            Some(total) => {
                *total = total.saturating_add(added).saturating_sub(removed);
                *total
            }
            None => 0,
        }
    }

    /// All cache files (only names of the cache's own shape, see [`is_cache_file`]):
    /// (path, size, modified).
    fn scan(&self) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return out };
        for sub in rd.flatten() {
            let sub_name = sub.file_name();
            let Some(sub_name) = sub_name.to_str() else { continue };
            if !is_shard_name(sub_name) {
                continue;
            }
            // a shard that is a symlink (or junction) leads outside the cache: never walk it
            if !is_real_dir(&sub.path()) {
                continue;
            }
            let Ok(files) = std::fs::read_dir(sub.path()) else { continue };
            for f in files.flatten() {
                let name = f.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_cache_file(sub_name, name) {
                    continue;
                }
                // `DirEntry::metadata` does not follow symlinks: a link is never a cache file
                if let Ok(m) = f.metadata()
                    && m.is_file()
                {
                    out.push((f.path(), m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH)));
                }
            }
        }
        out
    }

    /// Remove least recently used files until the cache is at most 80 % of its budget.
    pub fn prune(&self) {
        if !self.writable() {
            return;
        }
        let mut files = self.scan();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        let target = self.budget() / 5 * 4;
        files.sort_by_key(|f| f.2);
        for (done, (p, len, _)) in files.into_iter().enumerate() {
            // (the gate may close midway through a big cache)
            if total <= target || !self.may_go_on(done) {
                break;
            }
            if std::fs::remove_file(&p).is_ok() {
                total -= len;
            }
        }
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) = Some(total);
    }

    /// Bytes on disk (scans if not yet known).
    pub fn size(&self) -> u64 {
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        *t.get_or_insert_with(|| self.scan().iter().map(|f| f.1).sum())
    }

    pub fn clear(&self) {
        if !self.writable() {
            return;
        }
        let mut left: u64 = 0;
        for (done, (p, len, _)) in self.scan().into_iter().enumerate() {
            if !self.may_go_on(done) {
                // (the files left are counted again by the next look)
                *self.total.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return;
            }
            if std::fs::remove_file(p).is_err() {
                left += len;
            }
        }
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) = Some(left);
    }
}

/// Whether `p` is a directory itself, not a symlink or Windows reparse point to one.
fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A shard directory name: two lowercase hex digits.
fn is_shard_name(s: &str) -> bool {
    s.len() == 2 && is_lower_hex(s)
}

/// Whether `name` inside shard directory `shard` is a file this cache wrote: `<32 hex>.jpg`
/// (whose first two digits are the shard) or a shared [`li_fs::temp_name`] staging file from
/// [`DiskCache::put`]. Anything else in the cache directory belongs to someone else.
pub fn is_cache_file(shard: &str, name: &str) -> bool {
    if !is_shard_name(shard) {
        return false;
    }
    // A shared-writer staging file is ours only when its target hint is a cache key
    // belonging to this shard. Other writers may be saving unrelated files here.
    if name.ends_with(".pcsave.tmp") {
        return li_fs::temp_owner(name)
            .is_some_and(|(_, hint)| hint.strip_suffix(".jpg").is_some_and(|key| key.len() == 32 && is_lower_hex(key) && key.starts_with(shard)));
    }
    name.strip_suffix(".jpg").is_some_and(|stem| stem.len() == 32 && is_lower_hex(stem) && stem.starts_with(shard))
}

/// Encode a thumbnail as the cache stores it (JPEG, RGB, 4:2:0).
pub fn encode_jpeg(img: &Rgba8) -> Option<Vec<u8>> {
    if img.width == 0
        || img.height == 0
        || img.width > u16::MAX as usize
        || img.height > u16::MAX as usize
        || img.width * img.height > MAX_ENTRY_PIXELS
    {
        return None;
    }
    let mut rgb = Vec::with_capacity(img.width * img.height * 3);
    for p in &img.data {
        rgb.extend_from_slice(&p[..3]);
    }
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, QUALITY);
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_2_0);
    enc.encode(&rgb, img.width as u16, img.height as u16, jpeg_encoder::ColorType::Rgb).ok()?;
    Some(out)
}

/// Decode a cached thumbnail (see [`encode_jpeg`]).
pub fn decode_jpeg(bytes: &[u8]) -> Option<Rgba8> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    // the header's size is checked before any pixel is allocated
    d.decode_headers().ok()?;
    let info = d.info()?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w.checked_mul(h)? > MAX_ENTRY_PIXELS {
        return None;
    }
    let px = d.decode().ok()?;
    if px.len() < w * h * 3 {
        return None;
    }
    let data = px.as_chunks::<3>().0.iter().take(w * h).map(|c| [c[0], c[1], c[2], 255]).collect();
    Some(Rgba8 { width: w, height: h, data })
}

#[cfg(test)]
mod disk_cache_tests {
    use super::*;
    #[test]
    fn puts_skip_fsync_failed_rewrites_keep_the_old_file_and_clear_spares_foreign_staging() {
        let dir = std::env::temp_dir().join(format!("preview-{}", std::process::id()));
        let cache = DiskCache::new(&dir, 1 << 20);
        let image = Rgba8 { width: 8, height: 8, data: vec![[12, 34, 56, 255]; 64] };
        let key = crate::hash_bytes(b"preview");
        let golden = encode_jpeg(&image).unwrap();
        let before = li_fs::syncs_on_this_thread();
        cache.put(key, &image);
        assert_eq!(std::fs::read(cache.path(key)).unwrap(), golden);
        assert_eq!(li_fs::syncs_on_this_thread(), before);
        {
            let _fault = li_fs::fail_writes_after(3);
            cache.put(key, &Rgba8 { width: 8, height: 8, data: vec![[200, 210, 220, 255]; 64] });
        }
        assert_eq!(std::fs::read(cache.path(key)).unwrap(), golden);
        assert_eq!(cache.writes.load(Ordering::Relaxed), 1);
        let shard = key.to_string()[..2].to_owned();
        let scratch = dir.join(&shard).join(li_fs::temp_name(&format!("{key}.jpg")));
        std::fs::write(&scratch, b"stale").unwrap();
        let foreign = dir.join(&shard).join(li_fs::temp_name("notes.json"));
        std::fs::write(&foreign, b"foreign").unwrap();
        cache.clear();
        assert!(!scratch.exists());
        assert!(foreign.exists());
        assert_eq!(std::fs::read_dir(dir.join(shard)).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod accounting_tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("preview-disk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn image(seed: u8) -> Rgba8 {
        let data = (0..256u32).map(|i| [(i as u8).wrapping_mul(seed), (i >> 2) as u8 ^ seed, seed, 255]).collect();
        Rgba8 { width: 16, height: 16, data }
    }

    fn on_disk(cache: &DiskCache) -> u64 {
        cache.scan().iter().map(|f| f.1).sum()
    }

    #[test]
    fn rewriting_a_key_counts_only_the_size_difference() {
        let dir = temp_dir("rewrite");
        let cache = DiskCache::new(&dir, 1 << 30);
        let key = crate::hash_bytes(b"rewrite");
        cache.put(key, &image(3));
        let first = cache.size();
        assert_eq!(first, on_disk(&cache));
        cache.put(key, &image(3));
        assert_eq!(cache.size(), first);
        cache.put(key, &Rgba8 { width: 64, height: 64, data: (0..4096u32).map(|i| [(i * 7) as u8, (i >> 3) as u8, i as u8, 255]).collect() });
        assert_eq!(cache.size(), on_disk(&cache));
        assert_ne!(cache.size(), first);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dropping_a_corrupt_entry_subtracts_its_size() {
        let dir = temp_dir("corrupt");
        let cache = DiskCache::new(&dir, 1 << 30);
        let (a, b) = (crate::hash_bytes(b"a"), crate::hash_bytes(b"b"));
        cache.put(a, &image(5));
        cache.put(b, &image(9));
        let only_a = std::fs::metadata(cache.path(a)).unwrap().len();
        let b_len = std::fs::metadata(cache.path(b)).unwrap().len() as usize;
        std::fs::write(cache.path(b), vec![0u8; b_len]).unwrap();
        assert!(cache.get(b).is_none());
        assert!(!cache.path(b).exists());
        assert_eq!(cache.size(), only_a);
        assert_eq!(cache.size(), on_disk(&cache));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn clear_keeps_counting_files_it_could_not_remove() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("clear-stuck");
        let cache = DiskCache::new(&dir, 1 << 30);
        let key = crate::hash_bytes(b"stuck");
        cache.put(key, &image(7));
        let shard = cache.path(key).parent().unwrap().to_path_buf();
        std::fs::set_permissions(&shard, std::fs::Permissions::from_mode(0o555)).unwrap();
        cache.clear();
        let (counted, left) = (cache.size(), on_disk(&cache));
        std::fs::set_permissions(&shard, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(counted, left);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_writes_of_different_keys_sum_correctly() {
        let dir = temp_dir("concurrent");
        let cache = DiskCache::new(&dir, 1 << 30);
        let _ = cache.size();
        std::thread::scope(|s| {
            for t in 0..8u8 {
                let cache = &cache;
                s.spawn(move || {
                    for i in 0..16u8 {
                        cache.put(crate::hash_bytes(&[t, i]), &image(t * 16 + i + 1));
                    }
                });
            }
        });
        assert_eq!(cache.writes.load(Ordering::Relaxed), 128);
        assert_eq!(cache.scan().len(), 128);
        assert_eq!(cache.size(), on_disk(&cache));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
