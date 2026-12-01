//! Object storage (ZIP or directory), incremental writer and loader.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::SystemTime;

use photocraft_color::{PixelFormat, SampleType};
use photocraft_doc::Document;
use photocraft_raster::{Rgba8Image, Tile};

use crate::convert::{self, Fetch, Loader, Sink, is_valid_hash, swap_to_le};
use crate::manifest::{ContentM, FORMAT_VERSION, Hash, LayerM, Manifest};
use crate::zip::{ZipReader, ZipWriter};
use crate::{FormatError, LoadOptions, Result, SaveOptions};

pub(crate) const MANIFEST: &str = "manifest.json";
pub(crate) const THUMB: &str = "thumb.png";
/// Largest thumbnail [`crate::read_thumbnail`] reads; a save refuses a larger one.
pub(crate) const THUMB_READ_LIMIT: usize = 64 << 20;
pub(crate) const COMPOSITE: &str = "composite/preview.png";

fn tile_path(h: &str) -> String {
    format!("tiles/{h}.zst")
}
fn blob_path(h: &str) -> String {
    format!("blobs/{h}.zst")
}

fn compress(data: &[u8]) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
}

/// Smallest zstd window [`decompress_bounded`] accepts, whatever the object's size.
const MAX_ZSTD_WINDOW_FLOOR: u64 = 8 << 20;

/// Decodes a zstd frame of at most `max` bytes (`LimitExceeded` beyond). With `exact`, the
/// decoded length must be exactly that (`Corrupt` otherwise).
fn decompress_bounded(data: &[u8], max: usize, exact: Option<usize>, what: &str) -> Result<Vec<u8>> {
    let zstd = |e: &dyn std::fmt::Display| FormatError::corrupt(format!("{what}: zstd: {e}"));
    // The decoder allocates its window before any output reaches the length check: hold it to
    // what this object may decode to (libzstd's default windows stay under 8 MiB), not ruzstd's
    // 128 MiB default.
    let window = u64::try_from(exact.unwrap_or(max)).unwrap_or(u64::MAX).max(MAX_ZSTD_WINDOW_FLOOR);
    let mut dec = match ruzstd::decoding::StreamingDecoder::new_with_max_window_size(data, window) {
        Ok(dec) => dec,
        // A well-formed frame asking for more window than the object may decode to is over its limit.
        Err(ruzstd::decoding::errors::FrameDecoderError::WindowSizeTooBig { requested, .. }) => {
            return Err(FormatError::LimitExceeded(format!("{what}: zstd window of {requested} bytes exceeds {window}")));
        }
        Err(e) => return Err(zstd(&e)),
    };
    let mut out = Vec::with_capacity(exact.unwrap_or(0).min(max).min(64 << 20));
    // `max` may be `usize::MAX`: one byte past it must not overflow.
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    (&mut dec).take(limit).read_to_end(&mut out).map_err(|e| zstd(&e))?;
    match exact {
        Some(n) if out.len() != n => Err(FormatError::corrupt(format!("{what}: expected {n} bytes, got {}", out.len()))),
        None if out.len() > max => Err(FormatError::LimitExceeded(format!("{what} exceeds {max} bytes"))),
        _ => Ok(out),
    }
}

fn decompress(data: &[u8], expected: usize, what: &str) -> Result<Vec<u8>> {
    decompress_bounded(data, expected, Some(expected), what)
}

fn hash_bytes(b: &[u8]) -> Hash {
    blake3::hash(b).to_hex().to_string()
}

fn png(img: &Rgba8Image) -> Result<Vec<u8>> {
    let image = photocraft_codecs::Image::from_u8(img.width, img.height, photocraft_codecs::ChannelLayout::Rgba, img.pixels.clone())
        .map_err(|e| FormatError::Unsupported(format!("preview: {e}")))?;
    photocraft_codecs::encode(&image, photocraft_codecs::Format::Png, &Default::default()).map_err(|e| FormatError::Unsupported(format!("preview: {e}")))
}

/// Serialization stops at the reader's manifest budget rather than allocating
/// an oversized JSON Vec and rejecting it only after serialization finishes.
fn bounded_manifest(manifest: &Manifest, limit: usize) -> Result<Vec<u8>> {
    struct Writer {
        bytes: Vec<u8>,
        limit: usize,
        exceeded: bool,
    }
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.bytes.len().checked_add(bytes.len()).is_none_or(|len| len > self.limit) {
                self.exceeded = true;
                return Err(std::io::Error::other("manifest exceeds the reader's byte budget"));
            }
            self.bytes.try_reserve(bytes.len()).map_err(|e| std::io::Error::new(std::io::ErrorKind::OutOfMemory, e))?;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Writer { bytes: Vec::new(), limit, exceeded: false };
    let result = serde_json::to_writer_pretty(&mut writer, manifest);
    if writer.exceeded {
        return Err(FormatError::LimitExceeded(format!("saved manifest exceeds {limit} bytes")));
    }
    result?;
    Ok(writer.bytes)
}

// Sources

pub(crate) trait Source {
    fn get(&self, path: &str, max: usize) -> Result<Vec<u8>>;
}

pub(crate) struct ZipSource<'a> {
    zip: ZipReader<'a>,
}

impl<'a> ZipSource<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<Self> {
        Ok(ZipSource { zip: ZipReader::new(bytes)? })
    }
}

impl Source for ZipSource<'_> {
    fn get(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        self.zip.read_by_name(path, max)
    }
}

pub(crate) struct DirSource {
    pub root: PathBuf,
}

impl Source for DirSource {
    fn get(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        let p = self.root.join(path);
        Ok(li_fs::read::file_with_chunk(&p, max as u64, 1 << 20)?)
    }
}

// Loading

/// Deepest JSON nesting a manifest may have: each group level adds three (the layer object, its
/// content object and the `children` array), with headroom for the document and leaf layer fields.
/// The saver checks the same bound, so every bundle it writes loads again.
const MAX_MANIFEST_DEPTH: usize = 3 * (convert::MAX_GROUP_DEPTH + 1) + 64;
/// Most JSON items a manifest may hold before building a `Value` tree.
const MAX_MANIFEST_ITEMS: usize = 4 << 20;

/// Rejects JSON nested deeper than [`MAX_MANIFEST_DEPTH`] or holding more than
/// [`MAX_MANIFEST_ITEMS`] items with a linear scan, before parsing with serde_json's recursion
/// limit disabled.
fn check_manifest_depth(json: &[u8]) -> Result<()> {
    let (mut depth, mut items, mut in_str, mut escaped) = (0usize, 0usize, false, false);
    for &b in json {
        if in_str {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > MAX_MANIFEST_DEPTH {
                    return Err(FormatError::LimitExceeded(format!("manifest JSON nested deeper than {MAX_MANIFEST_DEPTH} levels")));
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if matches!(b, b'[' | b'{' | b',') {
            items = items.saturating_add(1);
            if items > MAX_MANIFEST_ITEMS {
                return Err(FormatError::LimitExceeded(format!("manifest JSON holds more than {MAX_MANIFEST_ITEMS} values")));
            }
        }
    }
    Ok(())
}

pub(crate) fn read_manifest(src: &dyn Source, opts: &LoadOptions) -> Result<Manifest> {
    let raw = src.get(MANIFEST, opts.max_manifest_bytes)?;
    // serde_json stops at 128 levels (about 40 nested groups); the bounded check replaces that limit.
    check_manifest_depth(&raw)?;
    let mut de = serde_json::Deserializer::from_slice(&raw);
    de.disable_recursion_limit();
    let mut v = <serde_json::Value as serde::Deserialize>::deserialize(&mut de)?;
    de.end()?;
    crate::manifest::check_format_version(&v)?;
    let layers = take_array(&mut v, "/document/layers");
    let symbols = take_array(&mut v, "/document/symbols");
    let mut m: Manifest = serde_json::from_value(v)?;
    for mut symbol in symbols {
        let layers = layers_from_json(take_array(&mut symbol, "/layers"))?;
        let mut s: crate::manifest::SymbolDefM = serde_json::from_value(symbol)?;
        s.layers = layers;
        m.document.symbols.push(s);
    }
    m.document.layers = layers_from_json(layers)?;
    // A number past f32's range decodes as infinity, which no save could write back.
    if let Err(crate::finite::Problem::NonFinite { path }) = crate::finite::check(&m) {
        return Err(FormatError::corrupt(format!("`{path}` is out of range")));
    }
    Ok(m)
}

/// Decodes layers one at a time, group children first. Decoding the whole tree in one go costs
/// kilobytes of stack per nesting level; here each level only holds a few pointers.
fn layers_from_json(values: Vec<serde_json::Value>) -> Result<Vec<LayerM>> {
    let mut out = Vec::with_capacity(values.len());
    for mut v in values {
        let children = layers_from_json(take_array(&mut v, "/content/children"))?;
        out.push(layer_from_json(v, children)?);
    }
    Ok(out)
}

/// One layer without its children (kept out of line so its large locals stay off the recursion).
#[inline(never)]
fn layer_from_json(v: serde_json::Value, children: Vec<LayerM>) -> Result<LayerM> {
    let mut layer: LayerM = serde_json::from_value(v)?;
    if let ContentM::Group { children: c, .. } = &mut layer.content {
        *c = children;
    }
    Ok(layer)
}

/// Takes the array at JSON `pointer` out of `v`, leaving an empty one (nothing if absent).
fn take_array(v: &mut serde_json::Value, pointer: &str) -> Vec<serde_json::Value> {
    match v.pointer_mut(pointer) {
        Some(serde_json::Value::Array(a)) => std::mem::take(a),
        _ => Vec::new(),
    }
}

struct LoadFetch<'a> {
    src: &'a dyn Source,
    opts: LoadOptions,
    total: u64,
    blobs: HashMap<String, Arc<Vec<u8>>>,
}

impl LoadFetch<'_> {
    fn account(&mut self, n: usize) -> Result<()> {
        self.total += n as u64;
        if self.total > self.opts.max_total_bytes {
            return Err(FormatError::LimitExceeded(format!("bundle expands beyond {} bytes", self.opts.max_total_bytes)));
        }
        Ok(())
    }
}

impl Fetch for LoadFetch<'_> {
    fn tile(&mut self, hash: &str, len: usize) -> Result<Vec<u8>> {
        if !is_valid_hash(hash) {
            return Err(FormatError::corrupt(format!("invalid tile hash `{hash}`")));
        }
        self.account(len)?;
        let path = tile_path(hash);
        let z = self.src.get(&path, len + len / 8 + 4096)?;
        let data = decompress(&z, len, &path)?;
        if hash_bytes(&data) != hash {
            return Err(FormatError::corrupt(format!("{path}: content does not match its hash")));
        }
        Ok(data)
    }

    fn blob(&mut self, hash: &str) -> Result<Arc<Vec<u8>>> {
        if let Some(b) = self.blobs.get(hash) {
            return Ok(b.clone());
        }
        if !is_valid_hash(hash) {
            return Err(FormatError::corrupt(format!("invalid blob hash `{hash}`")));
        }
        let path = blob_path(hash);
        // A new blob is kept beside every earlier one, so it may inflate to no more than what the
        // load's total budget has left; checking the total only afterwards let each of several
        // blobs allocate a full `max_blob_bytes` first.
        let left = usize::try_from(self.opts.max_total_bytes.saturating_sub(self.total)).unwrap_or(usize::MAX);
        let limit = self.opts.max_blob_bytes.min(left);
        let compressed_max = limit.saturating_add(limit / 8).saturating_add(4096);
        let z = self.src.get(&path, compressed_max)?;
        // Blob length is not in the manifest; the frame header bounds it and we cap at `limit`.
        let data = decompress_bounded(&z, limit, None, &path)?;
        self.account(data.len())?;
        if hash_bytes(&data) != hash {
            return Err(FormatError::corrupt(format!("{path}: content does not match its hash")));
        }
        let data = Arc::new(data);
        self.blobs.insert(hash.to_owned(), data.clone());
        Ok(data)
    }
}

/// Refuses a declared canvas outside `opts`' budget before anything is decoded for it (upstream #2935).
fn admit_canvas(size: photocraft_geom::Size, opts: &LoadOptions) -> Result<()> {
    let (w, h) = (size.width, size.height);
    if w == 0 || h == 0 {
        return Err(FormatError::corrupt(format!("canvas size {w}x{h} is empty")));
    }
    if w > opts.max_canvas_side || h > opts.max_canvas_side {
        return Err(FormatError::LimitExceeded(format!("canvas {w}x{h} exceeds {} pixels per side", opts.max_canvas_side)));
    }
    if size.area() > opts.max_canvas_pixels {
        return Err(FormatError::LimitExceeded(format!("canvas {w}x{h} exceeds {} pixels", opts.max_canvas_pixels)));
    }
    Ok(())
}

pub(crate) fn load(src: &dyn Source, opts: &LoadOptions) -> Result<Document> {
    let m = read_manifest(src, opts)?;
    admit_canvas(m.document.size, opts)?;
    let mut fetch = LoadFetch { src, opts: *opts, total: 0, blobs: HashMap::new() };
    let mut loader = Loader { fetch: &mut fetch, preserve_ids: opts.preserve_ids, max_id: 0, id_map: HashMap::new() };
    let doc = loader.document(&m.document)?;
    if opts.preserve_ids && !convert::reserve_ids_through(loader.max_id) {
        // Ids far beyond our counter: remap instead of risking collisions.
        let fresh = LoadOptions { preserve_ids: false, ..*opts };
        return load(src, &fresh);
    }
    Ok(doc)
}

// Saving

/// What a save did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SaveStats {
    /// Distinct tiles referenced by the document.
    pub tiles_total: usize,
    /// Tiles that had to be compressed (ZIP) or written (directory).
    pub tiles_written: usize,
    /// Tiles reused from the previous save.
    pub tiles_reused: usize,
    pub blobs_total: usize,
    pub blobs_written: usize,
    /// Unreferenced objects removed (directory bundles).
    pub objects_removed: usize,
    /// Bytes of the manifest.
    pub manifest_bytes: usize,
}

#[derive(Default)]
struct Collect<'c> {
    tiles: BTreeMap<Hash, (Arc<Tile>, SampleType)>,
    blobs: BTreeMap<Hash, Arc<Vec<u8>>>,
    hash_cache: Option<&'c mut HashMap<usize, (Weak<Tile>, Hash)>>,
    expanded_bytes: u64,
    largest_blob: usize,
}

impl Sink for Collect<'_> {
    fn tile(&mut self, format: PixelFormat, tile: &Arc<Tile>) -> Hash {
        // The loader materializes every tile reference, even when the archive
        // deduplicates equal/shared objects.
        self.expanded_bytes = self.expanded_bytes.saturating_add(convert::tile_len(&format) as u64);
        let key = Arc::as_ptr(tile) as usize;
        if let Some(cache) = self.hash_cache.as_deref_mut()
            && let Some((w, h)) = cache.get(&key)
            && w.upgrade().is_some_and(|t| Arc::ptr_eq(&t, tile))
        {
            let h = h.clone();
            self.tiles.entry(h.clone()).or_insert_with(|| (tile.clone(), format.sample));
            return h;
        }
        let h = if cfg!(target_endian = "big") {
            let mut b = tile.bytes().to_vec();
            swap_to_le(&mut b, format.sample);
            hash_bytes(&b)
        } else {
            hash_bytes(tile.bytes())
        };
        if let Some(cache) = self.hash_cache.as_deref_mut() {
            cache.insert(key, (Arc::downgrade(tile), h.clone()));
        }
        self.tiles.entry(h.clone()).or_insert_with(|| (tile.clone(), format.sample));
        h
    }

    fn blob(&mut self, data: &Arc<Vec<u8>>) -> Hash {
        let h = hash_bytes(data);
        if !self.blobs.contains_key(&h) {
            self.expanded_bytes = self.expanded_bytes.saturating_add(data.len() as u64);
        }
        self.largest_blob = self.largest_blob.max(data.len());
        self.blobs.entry(h.clone()).or_insert_with(|| data.clone());
        h
    }
}

/// Limits a save is checked against: the format's own total, not this machine's load budget, so
/// a document already in memory is never refused for the RAM it occupies.
fn save_limits() -> LoadOptions {
    LoadOptions { max_total_bytes: crate::MAX_TOTAL_BYTES, ..LoadOptions::default() }
}

fn tile_le(t: &Tile, sample: SampleType) -> std::borrow::Cow<'_, [u8]> {
    if cfg!(target_endian = "big") {
        let mut b = t.bytes().to_vec();
        swap_to_le(&mut b, sample);
        std::borrow::Cow::Owned(b)
    } else {
        std::borrow::Cow::Borrowed(t.bytes())
    }
}

/// Default for [`PcraftWriter::set_reverify_budget`]: compressed bytes of already-verified
/// objects re-read per directory save.
pub const DEFAULT_REVERIFY_BUDGET: u64 = 16 * 1024 * 1024;

/// Incremental `.pcraft` writer. Keep one per open document: it remembers
/// tile hashes (by `Arc` identity), compressed objects, and objects it has
/// verified in the current directory, so repeated saves stay cheap.
///
/// **What the directory cache trusts.** A directory save reuses an existing object file only
/// after decompressing it and checking its content hash. After that, the writer remembers the
/// file's signature (length and modification time, plus inode, device and change time on Unix)
/// and skips the full check on later saves while the signature is unchanged. A file damaged in
/// place without changing its signature (bit rot, or a tool that restores timestamps where
/// there is no change time) would be trusted, so each save also re-verifies a rolling share of
/// the cached objects, oldest-checked first, up to [`DEFAULT_REVERIFY_BUDGET`] bytes (see
/// [`Self::set_reverify_budget`]). Over enough saves every object is read again, and a damaged
/// one is rewritten.
pub struct PcraftWriter {
    hash_cache: HashMap<usize, (Weak<Tile>, Hash)>,
    /// Compressed objects by bundle path (ZIP mode).
    compressed: HashMap<String, Arc<Vec<u8>>>,
    verified_directory: Option<DirectoryVerificationCache>,
    reverify_budget: u64,
}

impl Default for PcraftWriter {
    fn default() -> Self {
        Self { hash_cache: HashMap::new(), compressed: HashMap::new(), verified_directory: None, reverify_budget: DEFAULT_REVERIFY_BUDGET }
    }
}

#[derive(Default)]
struct DirectoryVerificationCache {
    directory: PathBuf,
    /// Directory saves so far; an object's `checked_at` is the save that last read it fully.
    generation: u64,
    objects: HashMap<String, Verified>,
}

#[derive(Clone, Copy)]
struct Verified {
    signature: FileSignature,
    checked_at: u64,
}

/// What a file looked like when it was verified. Any change means "verify again".
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileSignature {
    len: u64,
    modified: SystemTime,
    /// Inode, device and status-change time (s, ns): an in-place rewrite changes the change
    /// time even when a tool restores the modification time.
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
}

struct Prepared {
    manifest: Vec<u8>,
    objects: BTreeMap<String, Object>,
    previews: Vec<(&'static str, Vec<u8>)>,
    stats: SaveStats,
}

enum Object {
    Tile(Arc<Tile>, SampleType),
    Blob(Arc<Vec<u8>>),
}

impl Object {
    fn compressed(&self) -> Vec<u8> {
        match self {
            Object::Tile(t, s) => compress(&tile_le(t, *s)),
            Object::Blob(b) => compress(b),
        }
    }

    fn matches_content_hash(&self, compressed: &[u8], what: &str) -> bool {
        let expected = match self {
            Object::Tile(tile, sample) => tile_le(tile, *sample),
            Object::Blob(blob) => std::borrow::Cow::Borrowed(blob.as_slice()),
        };
        decompress(compressed, expected.len(), what).is_ok_and(|actual| hash_bytes(&actual) == hash_bytes(&expected))
    }
}

fn file_signature(metadata: &std::fs::Metadata) -> Option<FileSignature> {
    #[cfg(unix)]
    let unix = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.dev(), metadata.ctime(), metadata.ctime_nsec())
    };
    Some(FileSignature {
        len: metadata.len(),
        modified: metadata.modified().ok()?,
        #[cfg(unix)]
        unix,
    })
}

fn path_signature(path: &Path) -> Result<Option<FileSignature>> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(file_signature(&metadata)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn existing_object_is_valid(path: &Path, object: &Object, what: &str) -> Result<(bool, Option<FileSignature>)> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((false, None)),
        Err(e) => return Err(e.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok((false, None));
    }
    let signature = file_signature(&metadata);

    let expected_len = match object {
        Object::Tile(tile, sample) => tile_le(tile, *sample).len(),
        Object::Blob(blob) => blob.len(),
    };
    // This is the same bound used by the tile loader. It comfortably includes
    // zstd framing overhead while keeping damaged files bounded when inspected.
    let max_compressed_len = expected_len.saturating_add(expected_len / 8).saturating_add(4096);
    let max_compressed_len_u64 = u64::try_from(max_compressed_len).unwrap_or(u64::MAX);
    if metadata.len() > max_compressed_len_u64 {
        return Ok((false, None));
    }

    let mut compressed = Vec::new();
    (&mut file).take(max_compressed_len_u64.saturating_add(1)).read_to_end(&mut compressed)?;
    if compressed.len() > max_compressed_len {
        return Ok((false, None));
    }
    Ok((object.matches_content_hash(&compressed, what), signature))
}

/// A bundle path and its compressed bytes.
type Compressed<'a> = (&'a String, Arc<Vec<u8>>);

fn compress_one<'a>(&(p, o): &(&'a String, &'a Object)) -> Compressed<'a> {
    (p, Arc::new(o.compressed()))
}

/// Compresses `objects` on the shared compute pool, in input order (sequentially on wasm). A
/// panicking worker becomes an error.
fn par_compress<'a>(objects: &[(&'a String, &'a Object)]) -> Result<Vec<Compressed<'a>>> {
    if cfg!(target_arch = "wasm32") || objects.len() < 2 {
        return Ok(objects.iter().map(compress_one).collect());
    }
    use rayon::prelude::*;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| objects.par_iter().map(compress_one).collect()))
        .map_err(|_| FormatError::Io(std::io::Error::other("compression worker panicked")))
}

impl PcraftWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many compressed bytes of already-verified objects each directory save re-reads and
    /// re-checks (oldest-checked first; at least one object when the budget is non-zero). `0`
    /// trusts unchanged signatures entirely; `u64::MAX` re-verifies everything on every save.
    pub fn set_reverify_budget(&mut self, bytes: u64) {
        self.reverify_budget = bytes;
    }

    fn prepare_with_limits(&mut self, doc: &Document, opts: &SaveOptions, limits: &LoadOptions) -> Result<Prepared> {
        admit_canvas(doc.size, limits)?;
        self.hash_cache.retain(|_, (w, _)| w.strong_count() > 0);
        photocraft_doc::vector_design::validation::document(doc).map_err(FormatError::corrupt)?;
        convert::check_nesting(&doc.layers)?;
        for symbol in &doc.symbols {
            convert::check_nesting(&symbol.layers)?;
        }
        if !doc.symbols.is_empty() || doc.walk().iter().any(|(_, _, l)| matches!(l.content, photocraft_doc::LayerContent::Symbol(_))) {
            photocraft_doc::vector_design::symbol_validation::document(doc).map_err(|e| crate::FormatError::corrupt(e.to_string()))?;
        }
        let mut c = Collect { hash_cache: Some(&mut self.hash_cache), ..Default::default() };
        let document = convert::doc_m(doc, &mut c);
        if c.largest_blob > limits.max_blob_bytes {
            return Err(FormatError::LimitExceeded(format!("a saved blob exceeds {} decoded bytes", limits.max_blob_bytes)));
        }
        if c.expanded_bytes > limits.max_total_bytes {
            return Err(FormatError::LimitExceeded(format!("saved document expands beyond {} bytes", limits.max_total_bytes)));
        }
        let mut previews = Vec::new();
        if let Some(t) = &opts.thumbnail {
            previews.push((THUMB, png(t)?));
        }
        if let Some(t) = &opts.composite {
            previews.push((COMPOSITE, png(t)?));
        }
        if previews.iter().any(|(name, bytes)| *name == THUMB && bytes.len() > THUMB_READ_LIMIT) {
            return Err(FormatError::LimitExceeded(format!("saved thumbnail exceeds the {} MiB read limit", THUMB_READ_LIMIT >> 20)));
        }
        let manifest = Manifest {
            format_version: FORMAT_VERSION,
            generator: format!("photocraft-format {}", env!("CARGO_PKG_VERSION")),
            document,
            thumbnail: opts.thumbnail.as_ref().map(|_| THUMB.to_owned()),
            composite: opts.composite.as_ref().map(|_| COMPOSITE.to_owned()),
        };
        // serde_json writes NaN and the infinities as `null`, which the manifest's float fields
        // refuse on load (upstream issue #1101): refuse the save instead, naming the value.
        crate::finite::check(&manifest).map_err(|e| match e {
            crate::finite::Problem::NonFinite { path } => FormatError::NonFinite { path },
            crate::finite::Problem::Other(m) => FormatError::Unsupported(format!("manifest: {m}")),
        })?;
        let manifest = bounded_manifest(&manifest, limits.max_manifest_bytes)?;
        check_manifest_depth(&manifest)?;
        let stats = SaveStats { tiles_total: c.tiles.len(), blobs_total: c.blobs.len(), manifest_bytes: manifest.len(), ..Default::default() };
        let mut objects = BTreeMap::new();
        for (h, (t, s)) in c.tiles {
            objects.insert(tile_path(&h), Object::Tile(t, s));
        }
        for (h, b) in c.blobs {
            objects.insert(blob_path(&h), Object::Blob(b));
        }
        Ok(Prepared { manifest, objects, previews, stats })
    }

    /// Save as a ZIP bundle in memory.
    pub fn save_zip(&mut self, doc: &Document, opts: &SaveOptions) -> Result<(Vec<u8>, SaveStats)> {
        self.save_zip_with_limits(doc, opts, &save_limits(), crate::read::MAX_FILE_BYTES as usize)
    }

    fn save_zip_with_limits(&mut self, doc: &Document, opts: &SaveOptions, limits: &LoadOptions, max_archive_bytes: usize) -> Result<(Vec<u8>, SaveStats)> {
        let p = self.prepare_with_limits(doc, opts, limits)?;
        let mut stats = p.stats;
        let mut z = ZipWriter::with_limit(max_archive_bytes);
        z.add(MANIFEST, &p.manifest)?;
        for (name, data) in &p.previews {
            z.add(name, data)?;
        }
        let mut next = HashMap::with_capacity(p.objects.len());
        // New objects are compressed on all cores first (zstd dominates a full save).
        let todo: Vec<(&String, &Object)> = p.objects.iter().filter(|(path, _)| !self.compressed.contains_key(*path)).collect();
        let mut fresh: HashMap<&String, Arc<Vec<u8>>> = par_compress(&todo)?.into_iter().collect();
        for (path, obj) in &p.objects {
            let data = match self.compressed.get(path) {
                Some(d) => {
                    if matches!(obj, Object::Tile(..)) {
                        stats.tiles_reused += 1;
                    }
                    d.clone()
                }
                None => {
                    match obj {
                        Object::Tile(..) => stats.tiles_written += 1,
                        Object::Blob(_) => stats.blobs_written += 1,
                    }
                    fresh.remove(path).unwrap_or_else(|| Arc::new(obj.compressed()))
                }
            };
            z.add(path, &data)?;
            next.insert(path.clone(), data);
        }
        let bytes = z.finish()?;
        self.compressed = next;
        Ok((bytes, stats))
    }

    /// Save into a directory bundle: reuses only valid existing objects,
    /// rewrites missing or damaged objects, then writes the manifest
    /// atomically and removes unreferenced objects.
    pub fn save_dir(&mut self, doc: &Document, dir: &Path, opts: &SaveOptions) -> Result<SaveStats> {
        self.save_dir_with_limits(doc, dir, opts, &save_limits())
    }

    fn save_dir_with_limits(&mut self, doc: &Document, dir: &Path, opts: &SaveOptions, limits: &LoadOptions) -> Result<SaveStats> {
        let p = self.prepare_with_limits(doc, opts, limits)?;
        let mut stats = p.stats;
        for sub in ["tiles", "blobs", "composite"] {
            std::fs::create_dir_all(dir.join(sub))?;
        }
        let canonical_dir = std::fs::canonicalize(dir)?;
        if self.verified_directory.as_ref().is_none_or(|cache| cache.directory != canonical_dir) {
            self.verified_directory = Some(DirectoryVerificationCache { directory: canonical_dir, ..Default::default() });
        }
        let existing = list_objects(dir)?;
        let generation = match &mut self.verified_directory {
            Some(cache) => {
                cache.generation = cache.generation.saturating_add(1);
                cache.generation
            }
            None => 0,
        };
        let recheck = self.rolling_recheck(&p.objects);
        for (path, obj) in &p.objects {
            let object_path = dir.join(path);
            let signature = path_signature(&object_path)?;
            let already_verified = !recheck.contains(path)
                && signature.is_some_and(|signature| {
                    self.verified_directory.as_ref().is_some_and(|cache| cache.objects.get(path).is_some_and(|v| v.signature == signature))
                });
            if existing.contains(path) && already_verified {
                if matches!(obj, Object::Tile(..)) {
                    stats.tiles_reused += 1;
                }
                continue;
            }
            if existing.contains(path) {
                let (valid, signature) = existing_object_is_valid(&object_path, obj, path)?;
                if valid {
                    if let Some(signature) = signature
                        && let Some(cache) = &mut self.verified_directory
                    {
                        cache.objects.insert(path.clone(), Verified { signature, checked_at: generation });
                    }
                    if matches!(obj, Object::Tile(..)) {
                        stats.tiles_reused += 1;
                    }
                    continue;
                }
            }
            match obj {
                Object::Tile(..) => stats.tiles_written += 1,
                Object::Blob(_) => stats.blobs_written += 1,
            }
            write_atomic(&object_path, &obj.compressed())?;
            let written = path_signature(&object_path)?;
            if let Some(cache) = &mut self.verified_directory {
                match written {
                    Some(signature) => {
                        cache.objects.insert(path.clone(), Verified { signature, checked_at: generation });
                    }
                    None => {
                        cache.objects.remove(path);
                    }
                }
            }
        }
        for (name, data) in &p.previews {
            write_atomic(&dir.join(name), data)?;
        }
        // Pin the bundle's directories before removing anything: on Unix, cleanup then stays
        // inside them even if a pathname is swapped for a symlink meanwhile.
        let gc = BundleGc::new(dir)?;
        for stale in [THUMB, COMPOSITE] {
            if !p.previews.iter().any(|(n, _)| *n == stale) {
                let _ = gc.remove(stale);
            }
        }
        write_atomic(&dir.join(MANIFEST), &p.manifest)?;
        // The manifest is committed: the save has succeeded. Removing objects it no longer
        // references is best-effort housekeeping (a vanished or locked file must not turn a
        // complete save into a reported failure); a leftover is retried on the next save.
        for path in existing {
            if !p.objects.contains_key(&path) {
                if gc.remove(&path).is_ok() {
                    stats.objects_removed += 1;
                }
                if let Some(cache) = &mut self.verified_directory {
                    cache.objects.remove(&path);
                }
            }
        }
        Ok(stats)
    }

    /// The cached objects this save re-verifies even though their signature is unchanged:
    /// oldest-checked first, until their recorded sizes reach the re-verify budget (always at
    /// least one, so an object larger than the budget is still reached in turn).
    fn rolling_recheck(&self, objects: &BTreeMap<String, Object>) -> HashSet<String> {
        let mut out = HashSet::new();
        let Some(cache) = &self.verified_directory else { return out };
        if self.reverify_budget == 0 {
            return out;
        }
        let mut candidates: Vec<(&String, &Verified)> = cache.objects.iter().filter(|(path, _)| objects.contains_key(*path)).collect();
        candidates.sort_by(|a, b| a.1.checked_at.cmp(&b.1.checked_at).then_with(|| a.0.cmp(b.0)));
        let mut spent = 0u64;
        for (path, verified) in candidates {
            let next = spent.saturating_add(verified.signature.len);
            if !out.is_empty() && next > self.reverify_budget {
                break;
            }
            spent = next;
            out.insert(path.clone());
        }
        out
    }

    /// Save to `path`: a directory bundle if `path` is an existing directory
    /// or ends with a path separator, otherwise a ZIP file (written atomically).
    pub fn save_path(&mut self, doc: &Document, path: &Path, opts: &SaveOptions) -> Result<SaveStats> {
        self.save_path_with_limits(doc, path, opts, &save_limits(), crate::read::MAX_FILE_BYTES as usize)
    }

    fn save_path_with_limits(&mut self, doc: &Document, path: &Path, opts: &SaveOptions, limits: &LoadOptions, max_archive_bytes: usize) -> Result<SaveStats> {
        let s = path.to_string_lossy();
        if path.is_dir() || s.ends_with('/') || s.ends_with('\\') {
            self.save_dir_with_limits(doc, path, opts, limits)
        } else {
            let (bytes, stats) = self.save_zip_with_limits(doc, opts, limits, max_archive_bytes)?;
            write_atomic(path, &bytes)?;
            Ok(stats)
        }
    }
}

fn list_objects(dir: &Path) -> Result<HashSet<String>> {
    let mut out = HashSet::new();
    for sub in ["tiles", "blobs"] {
        let rd = std::fs::read_dir(dir.join(sub))?;
        for e in rd {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            // Only content-addressed objects belong to the bundle; anything else is left alone.
            if name.strip_suffix(".zst").is_some_and(is_valid_hash) {
                out.insert(format!("{sub}/{name}"));
            }
        }
    }
    Ok(out)
}

/// Removes stale previews and unreferenced objects from a directory bundle. Only the bundle's
/// own files are valid targets: the previews and content-addressed `tiles/` and `blobs/` objects.
#[cfg(unix)]
struct BundleGc {
    root: rustix::fd::OwnedFd,
    tiles: rustix::fd::OwnedFd,
    blobs: rustix::fd::OwnedFd,
    composite: rustix::fd::OwnedFd,
}

/// Flags for the pinned directory handles. Cleanup needs traversal, not permission to list a
/// directory; either mode keeps a descriptor to the directory opened here, so a later pathname
/// replacement cannot redirect descriptor-relative unlinks.
#[cfg(unix)]
fn gc_directory_flags() -> rustix::fs::OFlags {
    use rustix::fs::OFlags;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let access = OFlags::PATH;
    #[cfg(target_vendor = "apple")]
    let access = OFlags::from_bits_retain(libc::O_SEARCH.cast_unsigned());
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    let access = OFlags::RDONLY;
    access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

#[cfg(unix)]
impl BundleGc {
    /// The bundle root itself may be a symlink (a linked bundle); its subdirectories may not.
    fn new(root: &Path) -> Result<Self> {
        use rustix::fs::{Mode, OFlags, open, openat};
        let flags = gc_directory_flags();
        let root = open(root, flags & !OFlags::NOFOLLOW, Mode::empty()).map_err(std::io::Error::from)?;
        let tiles = openat(&root, "tiles", flags, Mode::empty()).map_err(std::io::Error::from)?;
        let blobs = openat(&root, "blobs", flags, Mode::empty()).map_err(std::io::Error::from)?;
        let composite = openat(&root, "composite", flags, Mode::empty()).map_err(std::io::Error::from)?;
        Ok(Self { root, tiles, blobs, composite })
    }

    fn remove(&self, relative: &str) -> Result<()> {
        let (handle, name) = match gc_target(relative)? {
            GcDir::Root => (&self.root, THUMB),
            GcDir::Composite => (&self.composite, "preview.png"),
            GcDir::Tiles(name) => (&self.tiles, name),
            GcDir::Blobs(name) => (&self.blobs, name),
        };
        rustix::fs::unlinkat(handle, name, rustix::fs::AtFlags::empty()).map_err(std::io::Error::from)?;
        Ok(())
    }
}

#[cfg(not(unix))]
struct BundleGc {
    root: PathBuf,
}

#[cfg(not(unix))]
impl BundleGc {
    fn new(root: &Path) -> Result<Self> {
        Ok(Self { root: root.to_path_buf() })
    }

    fn remove(&self, relative: &str) -> Result<()> {
        gc_target(relative)?;
        std::fs::remove_file(self.root.join(relative))?;
        Ok(())
    }
}

enum GcDir<'a> {
    Root,
    Composite,
    Tiles(&'a str),
    Blobs(&'a str),
}

fn gc_target(relative: &str) -> Result<GcDir<'_>> {
    Ok(match relative {
        THUMB => GcDir::Root,
        COMPOSITE => GcDir::Composite,
        _ => match relative.split_once('/') {
            Some(("tiles", name)) if name.strip_suffix(".zst").is_some_and(is_valid_hash) => GcDir::Tiles(name),
            Some(("blobs", name)) if name.strip_suffix(".zst").is_some_and(is_valid_hash) => GcDir::Blobs(name),
            _ => return Err(FormatError::Unsupported(format!("invalid bundle cleanup target: {relative}"))),
        },
    })
}

/// Crash-safe replace of one file ([`li_fs::atomic_write`]).
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    li_fs::atomic_write(path, data)?;
    Ok(())
}

/// A well-formed zstd frame that asks for a larger window than the object may decode to is over
/// its limit, not damaged; one within the window decodes.
#[cfg(test)]
#[test]
fn a_zstd_window_past_the_limit_is_a_limit_not_corruption() {
    // Magic, a header with a window descriptor only, then one empty last raw block.
    let frame = |window_descriptor: u8| [0x28, 0xB5, 0x2F, 0xFD, 0x00, window_descriptor, 0x01, 0x00, 0x00];
    // Exponent 15 is a 32 MiB window.
    let e = decompress_bounded(&frame(15 << 3), 100, None, "tile").unwrap_err();
    assert!(matches!(e, FormatError::LimitExceeded(_)), "{e}");
    assert_eq!(decompress_bounded(&frame(0), 100, None, "tile").unwrap(), Vec::<u8>::new());
}

/// Once cleanup has pinned the bundle's directories, swapping `tiles` for a symlink to another
/// directory cannot make it delete a same-named file there.
#[cfg(all(test, unix))]
#[test]
fn gc_pinned_directory_handles_resist_subdirectory_swap() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!("pcraft-gc-swap-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let bundle = root.join("project.pcraft");
    let outside = root.join("outside");
    for sub in ["tiles", "blobs", "composite"] {
        std::fs::create_dir_all(bundle.join(sub)).unwrap();
    }
    std::fs::create_dir(&outside).unwrap();
    let filename = format!("{}.zst", "c".repeat(64));
    std::fs::write(bundle.join("tiles").join(&filename), b"stale bundle file").unwrap();
    std::fs::write(outside.join(&filename), b"outside file must survive").unwrap();

    let gc = BundleGc::new(&bundle).unwrap();
    std::fs::rename(bundle.join("tiles"), bundle.join("old-tiles")).unwrap();
    symlink(&outside, bundle.join("tiles")).unwrap();

    gc.remove(&format!("tiles/{filename}")).unwrap();
    assert!(!bundle.join("old-tiles").join(&filename).exists());
    assert_eq!(std::fs::read(outside.join(&filename)).unwrap(), b"outside file must survive");
    assert!(gc.remove("tiles/../../outside/x.zst").is_err(), "only content-addressed objects are targets");
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod save_admission_tests {
    use super::*;
    use photocraft_color::ColorMode;
    use photocraft_doc::{Layer, LayerContent, Size};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!("pc-save-admission-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn document() -> Document {
        let mut doc = Document::new("admission", Size::new(2, 2), ColorMode::Rgb, SampleType::U8);
        let mut surface = photocraft_raster::Surface::new(PixelFormat::RGBA8);
        surface.write_region(photocraft_geom::Rect::new(0, 0, 1, 1), &[0.2, 0.4, 0.6, 1.0]);
        doc.layers.push(Layer::new("first", LayerContent::Raster(surface.clone())));
        doc.layers.push(Layer::new("shared pixels", LayerContent::Raster(surface)));
        let profile: Vec<u8> = (0..32).map(|i| (i * 73 + 91) as u8).collect();
        // Equal contents in distinct Arcs must share one decoded blob budget.
        doc.icc_profile = Some(Arc::new(profile.clone()));
        doc.metadata.exif = Some(Arc::new(profile));
        doc.metadata.psd_resources.push((1000, "second blob".into(), Arc::new(vec![7; 17])));
        doc
    }

    fn exact_limits(doc: &Document) -> (LoadOptions, Vec<u8>) {
        let mut writer = PcraftWriter::new();
        let (bytes, stats) = writer.save_zip(doc, &SaveOptions::default()).unwrap();
        assert_eq!(stats.tiles_total, 1, "the archive deduplicates shared tile references");
        assert_eq!(stats.blobs_total, 2, "equal blob contents share one object");
        let limits = LoadOptions {
            max_manifest_bytes: stats.manifest_bytes,
            max_blob_bytes: 32,
            max_total_bytes: 2 * convert::tile_len(&PixelFormat::RGBA8) as u64 + 32 + 17,
            ..Default::default()
        };
        (limits, bytes)
    }

    fn undersized_limits(exact: LoadOptions, archive_bytes: usize) -> [(&'static str, LoadOptions, usize); 4] {
        [
            ("archive", exact, archive_bytes - 1),
            ("manifest", LoadOptions { max_manifest_bytes: exact.max_manifest_bytes - 1, ..exact }, archive_bytes),
            ("blob", LoadOptions { max_blob_bytes: exact.max_blob_bytes - 1, ..exact }, archive_bytes),
            ("expanded", LoadOptions { max_total_bytes: exact.max_total_bytes - 1, ..exact }, archive_bytes),
        ]
    }

    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn visit(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(root, &path, files);
                } else {
                    files.insert(path.strip_prefix(root).unwrap().to_path_buf(), std::fs::read(path).unwrap());
                }
            }
        }
        let mut files = BTreeMap::new();
        visit(dir, dir, &mut files);
        files
    }

    #[test]
    fn native_save_budget_boundaries_match_reader_accounting() {
        let doc = document();
        let (limits, bytes) = exact_limits(&doc);
        let mut writer = PcraftWriter::new();
        let (bounded, _) = writer.save_zip_with_limits(&doc, &SaveOptions::default(), &limits, bytes.len()).unwrap();
        assert_eq!(bounded, bytes);
        assert_eq!(crate::load_from_bytes_with(&bounded, &limits).unwrap(), doc);
        let blob = doc.icc_profile.as_ref().unwrap();
        let compressed = ZipReader::new(&bytes).unwrap().read_by_name(&blob_path(&hash_bytes(blob)), usize::MAX).unwrap();
        assert!(compressed.len() > limits.max_blob_bytes, "the blob budget measures decoded bytes, allowing zstd framing overhead");
        for (name, too_small, archive_bytes) in undersized_limits(limits, bytes.len()) {
            assert!(
                matches!(writer.save_zip_with_limits(&doc, &SaveOptions::default(), &too_small, archive_bytes), Err(FormatError::LimitExceeded(_))),
                "{name}"
            );
            if name != "archive" {
                assert!(crate::load_from_bytes_with(&bytes, &too_small).is_err(), "the reader must reject the same {name} boundary");
            }
        }
    }

    #[test]
    fn native_save_limit_failures_preserve_previous_zip_and_allow_subsequent_save() {
        let original = document();
        let mut replacement = original.clone();
        replacement.name = "replacement with a longer manifest ".repeat(8);
        let (exact, expected) = exact_limits(&replacement);
        for (name, limits, archive_bytes) in undersized_limits(exact, expected.len()) {
            let temp = TempDir::new();
            let path = temp.0.join("document.pcraft");
            let mut writer = PcraftWriter::new();
            writer.save_path(&original, &path, &SaveOptions::default()).unwrap();
            let previous = snapshot(&temp.0);
            let compressed = writer.compressed.clone();
            assert!(
                matches!(
                    writer.save_path_with_limits(&replacement, &path, &SaveOptions::default(), &limits, archive_bytes),
                    Err(FormatError::LimitExceeded(_))
                ),
                "{name}"
            );
            assert_eq!(snapshot(&temp.0), previous, "{name} rejection must not change the previous destination or leave a staged file");
            assert_eq!(writer.compressed, compressed, "{name} rejection must not replace the compression cache");
            assert_eq!(crate::load_path(&path).unwrap(), original, "{name}");
            writer.save_path_with_limits(&replacement, &path, &SaveOptions::default(), &exact, expected.len()).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), expected);
            let loaded = crate::load_path_with(&path, &exact).unwrap();
            assert_eq!(loaded, replacement);
            let repeated = writer.save_path(&loaded, &path, &SaveOptions::default()).unwrap();
            assert_eq!(repeated.tiles_reused, 1);
            PcraftWriter::new().save_path(&loaded, &path, &SaveOptions::default()).unwrap();
            assert_eq!(crate::load_path(&path).unwrap(), replacement);
        }
    }

    #[test]
    fn native_save_limit_failures_preserve_previous_directory_and_allow_subsequent_save() {
        let original = document();
        let mut replacement = original.clone();
        replacement.name = "replacement with a longer manifest ".repeat(8);
        let (exact, expected) = exact_limits(&replacement);
        for (name, limits, _) in undersized_limits(exact, expected.len()).into_iter().skip(1) {
            let temp = TempDir::new();
            let dir = temp.0.join("document.pcraft");
            let mut writer = PcraftWriter::new();
            writer.save_dir(&original, &dir, &SaveOptions::default()).unwrap();
            let previous = snapshot(&dir);
            let generation = writer.verified_directory.as_ref().unwrap().generation;
            assert!(
                matches!(
                    writer.save_path_with_limits(&replacement, &dir, &SaveOptions::default(), &limits, expected.len()),
                    Err(FormatError::LimitExceeded(_))
                ),
                "{name}"
            );
            assert_eq!(snapshot(&dir), previous, "{name} rejection must not change any previous bundle member");
            assert_eq!(writer.verified_directory.as_ref().unwrap().generation, generation);
            assert_eq!(crate::load_path(&dir).unwrap(), original, "{name}");
            // Directory reads have member/decoded budgets, but no whole-archive budget.
            writer.save_path_with_limits(&replacement, &dir, &SaveOptions::default(), &exact, 0).unwrap();
            let loaded = crate::load_path_with(&dir, &exact).unwrap();
            assert_eq!(loaded, replacement);
            assert_eq!(writer.save_dir(&loaded, &dir, &SaveOptions::default()).unwrap().tiles_reused, 1);
            PcraftWriter::new().save_path(&loaded, &dir, &SaveOptions::default()).unwrap();
            assert_eq!(crate::load_path(&dir).unwrap(), replacement);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod blob_budget_tests {
    use super::*;

    struct MemSource(HashMap<String, Vec<u8>>);

    impl Source for MemSource {
        fn get(&self, path: &str, _max: usize) -> Result<Vec<u8>> {
            self.0.get(path).cloned().ok_or_else(|| FormatError::corrupt(format!("{path}: missing")))
        }
    }

    /// What the load's total budget has left bounds a blob's decompression.
    #[test]
    fn a_blob_inflates_only_to_the_remaining_total_budget() {
        let data = vec![0u8; 4096];
        let hash = hash_bytes(&data);
        let src = MemSource(HashMap::from([(blob_path(&hash), compress(&data))]));
        let opts = LoadOptions { max_total_bytes: 10 * data.len() as u64, ..Default::default() };
        let spent = |total: u64| LoadFetch { src: &src, opts, total, blobs: HashMap::new() };
        assert_eq!(spent(9 * data.len() as u64).blob(&hash).unwrap().as_slice(), data.as_slice());
        let e = spent(9 * data.len() as u64 + 1).blob(&hash).unwrap_err();
        let want = format!("exceeds {} bytes", data.len() - 1);
        assert!(matches!(e, FormatError::LimitExceeded(ref m) if m.contains(&want)), "{e}");
    }
}
