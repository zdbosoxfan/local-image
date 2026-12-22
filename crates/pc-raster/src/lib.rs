//! Sparse, copy-on-write tiled surfaces in any [`PixelFormat`].
//!
//! A [`Surface`] is an infinite plane of 256×256 tiles. Missing tiles read as the surface's
//! default pixel (transparent for layers, white for "reveal all" masks). Tiles are `Arc`-shared,
//! so cloning a surface is O(tiles) and mutation copies only the touched tiles. That makes
//! undo snapshots, background jobs and autosave cheap.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![expect(clippy::let_underscore_must_use, clippy::map_err_ignore, reason = "baseline 2026-10-25: unreviewed")]

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

use photocraft_color::{ColorMode, PixelFormat, SampleType, read_sample, write_sample};
use photocraft_geom::{Rect, TILE_SIZE, TileCoord};

/// A checked surface allocation could not be represented or reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocationError {
    SizeOverflow,
    NotEnoughMemory {
        bytes: usize,
    },
    /// The pixels given don't fill the region they are written to.
    LengthMismatch {
        expected: usize,
        got: usize,
    },
}

impl fmt::Display for AllocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SizeOverflow => f.write_str("requested surface allocation is too large"),
            Self::NotEnoughMemory { bytes } => write!(f, "not enough memory to allocate {bytes} bytes"),
            Self::LengthMismatch { expected, got } => write!(f, "{got} bytes of pixels given for a region that takes {expected}"),
        }
    }
}

impl std::error::Error for AllocationError {}

/// Pixel storage for one tile: `TILE_SIZE² × bytes_per_pixel`, row-major, interleaved channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tile {
    data: Box<[u8]>,
}

impl Tile {
    fn try_filled(format: &PixelFormat, pixel: &[u8]) -> Result<Self, AllocationError> {
        let n = (TILE_SIZE * TILE_SIZE) as usize;
        let bytes = n.checked_mul(format.bytes_per_pixel()).ok_or(AllocationError::SizeOverflow)?;
        let mut data = Vec::new();
        data.try_reserve_exact(bytes).map_err(|_| AllocationError::NotEnoughMemory { bytes })?;
        data.resize(bytes, 0);
        if pixel.iter().any(|&b| b != 0) {
            for px in data.chunks_exact_mut(pixel.len()) {
                px.copy_from_slice(pixel);
            }
        }
        Ok(Tile { data: data.into_boxed_slice() })
    }

    /// Clone this tile's pixel buffer with a fallible reservation.
    pub fn try_clone(&self) -> Result<Self, AllocationError> {
        let bytes = self.data.len();
        let mut data = Vec::new();
        data.try_reserve_exact(bytes).map_err(|_| AllocationError::NotEnoughMemory { bytes })?;
        data.extend_from_slice(&self.data);
        Ok(Tile { data: data.into_boxed_slice() })
    }

    fn filled(format: &PixelFormat, pixel: &[u8]) -> Self {
        let n = (TILE_SIZE * TILE_SIZE) as usize;
        let mut data = vec![0u8; n * format.bytes_per_pixel()];
        if pixel.iter().any(|&b| b != 0) {
            for px in data.chunks_exact_mut(pixel.len()) {
                px.copy_from_slice(pixel);
            }
        }
        Tile { data: data.into_boxed_slice() }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

#[derive(Debug)]
pub struct Surface {
    format: PixelFormat,
    default_pixel: Box<[u8]>,
    tiles: BTreeMap<TileCoord, Arc<Tile>>,
    revision: AtomicU64,
    /// Lossless translation lineage, valid only while `revision` matches the recorded state.
    translation: Option<(u64, u64, i64, i64)>,
    content_bounds: OnceLock<Rect>,
}

impl Clone for Surface {
    fn clone(&self) -> Self {
        Self {
            format: self.format,
            default_pixel: self.default_pixel.clone(),
            tiles: self.tiles.clone(),
            revision: AtomicU64::new(self.revision()),
            translation: self.translation,
            content_bounds: self.content_bounds.clone(),
        }
    }
}

impl PartialEq for Surface {
    fn eq(&self, other: &Self) -> bool {
        self.format == other.format && self.default_pixel == other.default_pixel && self.tiles == other.tiles
    }
}

impl Surface {
    /// Transparent/zero surface.
    pub fn new(format: PixelFormat) -> Self {
        Self {
            format,
            default_pixel: vec![0u8; format.bytes_per_pixel()].into_boxed_slice(),
            tiles: BTreeMap::new(),
            revision: AtomicU64::new(next_revision()),
            translation: None,
            content_bounds: OnceLock::new(),
        }
    }

    /// Surface whose untouched pixels read as `pixel` (normalised channel values).
    pub fn with_default(format: PixelFormat, pixel: &[f32]) -> Self {
        let mut s = Self::new(format);
        encode_pixel(&format, pixel, &mut s.default_pixel);
        s
    }

    /// Process-local identity of this pixel state. Clones share it until either is mutated.
    /// It is not persisted and does not participate in pixel equality.
    pub fn revision(&self) -> u64 {
        let revision = self.revision.load(Ordering::Relaxed);
        if revision != 0 {
            return revision;
        }
        // Mutations only mark dirty; mint an ID lazily, so per-pixel writers do not contend
        // on a process-wide atomic for every sample. Surface remains Send + Sync.
        match self.revision.compare_exchange(0, next_revision(), Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => self.revision.load(Ordering::Relaxed),
            Err(current) => current,
        }
    }

    /// Identity of the pixels before any lossless integer translations, and their accumulated
    /// displacement. Cloning preserves this identity; any pixel mutation starts a new lineage.
    /// Unlike `revision`, it can key rendering caches that move with their source pixels.
    pub fn translation_identity(&self) -> (u64, i64, i64) {
        let revision = self.revision();
        match self.translation {
            Some((state, source, dx, dy)) if state == revision => (source, dx, dy),
            _ => (revision, 0, 0),
        }
    }

    /// Losslessly translates the infinite surface by whole pixels. Whole-tile moves share tile
    /// storage; other moves copy encoded row spans without colour conversion or resampling.
    /// Translation lineage is retained only when the copied content moves without clipping.
    pub fn translated(&self, dx: i32, dy: i32) -> Surface {
        if dx == 0 && dy == 0 {
            return self.clone();
        }
        let mut out = Self::new(self.format);
        out.default_pixel.clone_from(&self.default_pixel);
        let mut lossless = true;
        let whole_tiles = dx.rem_euclid(TILE_SIZE) == 0 && dy.rem_euclid(TILE_SIZE) == 0;
        // Repeated previews translate the same snapshot. Scan it once, then avoid copying the
        // default padding of edge tiles into extra, entirely blank neighboring tiles.
        let bounds = (!whole_tiles).then(|| self.content_bounds());
        for (coord, tile) in self.tiles() {
            let source = bounds.map_or_else(|| coord.rect(), |b| coord.rect().intersect(&b));
            if source.is_empty() {
                continue;
            }
            let r = source.translate(dx, dy);
            if r.width() != source.width() || r.height() != source.height() {
                lossless = false;
                if !r.is_empty() {
                    let source = Rect::new(r.x0.saturating_sub(dx), r.y0.saturating_sub(dy), r.x1.saturating_sub(dx), r.y1.saturating_sub(dy));
                    out.write_interleaved(r, &self.to_interleaved(source));
                }
                continue;
            }
            if whole_tiles {
                out.tiles.insert(TileCoord::containing(r.x0, r.y0), tile.clone());
            } else if source == coord.rect() {
                out.write_interleaved(r, tile.bytes());
            } else {
                out.write_interleaved(r, &self.to_interleaved(source));
            }
        }
        if lossless {
            let (source, x, y) = self.translation_identity();
            out.translation = Some((out.revision(), source, x + i64::from(dx), y + i64::from(dy)));
            if let Some(bounds) = self.known_content_bounds() {
                let _ = out.content_bounds.set(if bounds.is_empty() { Rect::EMPTY } else { bounds.translate(dx, dy) });
            }
        }
        out
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }
    pub fn channels(&self) -> usize {
        self.format.channels()
    }
    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }
    pub fn tiles(&self) -> impl Iterator<Item = (&TileCoord, &Arc<Tile>)> {
        self.tiles.iter()
    }
    pub fn tile(&self, c: TileCoord) -> Option<&Arc<Tile>> {
        self.tiles.get(&c)
    }
    pub fn default_pixel(&self) -> Vec<f32> {
        decode_pixel(&self.format, &self.default_pixel)
    }

    /// Mutable access to a tile, allocating it (filled with the default pixel) or un-sharing it.
    pub fn tile_mut(&mut self, c: TileCoord) -> &mut Tile {
        *self.revision.get_mut() = 0;
        self.content_bounds.take();
        let fmt = self.format;
        let dp = self.default_pixel.clone();
        let arc = self.tiles.entry(c).or_insert_with(|| Arc::new(Tile::filled(&fmt, &dp)));
        Arc::make_mut(arc)
    }

    /// Fallible counterpart to [`Surface::tile_mut`]. Pixel storage is reserved before changing
    /// the surface, and a shared tile is copied only after its replacement has been allocated.
    pub fn try_tile_mut(&mut self, c: TileCoord) -> Result<&mut Tile, AllocationError> {
        let replacement = match self.tiles.get(&c) {
            None => Some(Tile::try_filled(&self.format, &self.default_pixel)?),
            Some(t) if Arc::strong_count(t) > 1 => Some(t.try_clone()?),
            Some(_) => None,
        };
        *self.revision.get_mut() = 0;
        self.content_bounds.take();
        if let Some(tile) = replacement {
            self.tiles.insert(c, Arc::new(tile));
        }
        // The tile is now unshared, so `make_mut` only detaches weak pins and never copies pixels.
        self.tiles.get_mut(&c).map(Arc::make_mut).ok_or(AllocationError::SizeOverflow)
    }

    /// Coarse bounds: union of allocated tile rects.
    pub fn tile_bounds(&self) -> Rect {
        self.tiles.keys().fold(Rect::EMPTY, |r, c| r.union(&c.rect()))
    }

    /// Exact bounds of pixels that differ from the default pixel.
    pub fn content_bounds(&self) -> Rect {
        self.content_bounds_with(|| self.scan_bounds(|px| px != &*self.default_pixel))
    }

    /// [`Surface::content_bounds`] through the caller's own scan, such as one that caches per
    /// tile. `scan` runs only while the bounds are unknown and must return the exact bounds: the
    /// surface keeps them until its next mutation.
    pub fn content_bounds_with(&self, scan: impl FnOnce() -> Rect) -> Rect {
        *self.content_bounds.get_or_init(scan)
    }

    /// Previously computed exact bounds, if available. Translation carries them with the pixels;
    /// any mutation clears them.
    pub fn known_content_bounds(&self) -> Option<Rect> {
        self.content_bounds.get().copied()
    }

    /// Bounds of the pixels that are not clear. A clear pixel over a clear default is empty whatever
    /// colour it stores, so this can be tighter than [`Surface::content_bounds`]; with any other
    /// default the two are the same.
    pub fn covered_bounds(&self) -> Rect {
        if self.default_is_clear() { self.scan_bounds(|px| !self.is_clear(px)) } else { self.content_bounds() }
    }

    /// Whether the default pixel has alpha 0. Otherwise the default is content everywhere, also
    /// where no tile is stored.
    pub fn default_is_clear(&self) -> bool {
        self.is_clear(&self.default_pixel)
    }

    /// Whether the encoded pixel `px` has alpha 0.
    fn is_clear(&self, px: &[u8]) -> bool {
        self.format.alpha && px.iter().rev().take(self.format.sample.bytes()).all(|&b| b == 0)
    }

    /// Exact bounds of the encoded pixels `counts` picks. It must not pick the default pixel.
    fn scan_bounds(&self, counts: impl Fn(&[u8]) -> bool) -> Rect {
        let bpp = self.format.bytes_per_pixel();
        if self.tiles.is_empty() {
            return Rect::EMPTY;
        }
        // Scan tiles from the outside of the tile grid inwards; a tile lying entirely inside the
        // bounds found so far cannot extend them and is skipped (so a full-canvas selection scans
        // roughly its outer ring of tiles instead of every pixel).
        let (mut gx0, mut gy0, mut gx1, mut gy1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for c in self.tiles.keys() {
            (gx0, gy0, gx1, gy1) = (gx0.min(c.tx), gy0.min(c.ty), gx1.max(c.tx), gy1.max(c.ty));
        }
        let mut order: Vec<(&TileCoord, &Arc<Tile>)> = self.tiles.iter().collect();
        order.sort_by_key(|(c, _)| (c.tx - gx0).min(gx1 - c.tx).min(c.ty - gy0).min(gy1 - c.ty));
        let ts = TILE_SIZE as usize;
        let mut out = Rect::EMPTY;
        for (c, t) in order {
            let origin = c.rect();
            if !out.is_empty() && out.contains_rect(&origin) {
                continue;
            }
            let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
            for (y, row) in t.data.chunks_exact(ts * bpp).enumerate() {
                let Some(first) = row.chunks_exact(bpp).position(&counts) else { continue };
                let last = ts - 1 - row.chunks_exact(bpp).rev().position(&counts).unwrap_or(0);
                x0 = x0.min(first);
                x1 = x1.max(last + 1);
                y0 = y0.min(y);
                y1 = y + 1;
            }
            if x0 != usize::MAX {
                out = out.union(&Rect::new(x0 as i32, y0 as i32, x1 as i32, y1 as i32).translate(origin.x0, origin.y0));
            }
        }
        out
    }

    /// Drop tiles that are entirely the default pixel.
    pub fn prune(&mut self) {
        *self.revision.get_mut() = 0;
        self.content_bounds.take();
        let dp = self.default_pixel.clone();
        let bpp = dp.len();
        self.tiles.retain(|_, t| t.data.chunks_exact(bpp).any(|px| px != &*dp));
    }

    #[inline]
    fn locate(&self, x: i32, y: i32) -> (TileCoord, usize) {
        let c = TileCoord::containing(x, y);
        let lx = x.rem_euclid(TILE_SIZE) as usize;
        let ly = y.rem_euclid(TILE_SIZE) as usize;
        (c, (ly * TILE_SIZE as usize + lx) * self.format.channels())
    }

    /// Read one pixel as normalised channel values (`channels()` floats).
    pub fn pixel(&self, x: i32, y: i32) -> Vec<f32> {
        let mut out = vec![0.0; self.channels()];
        self.read_pixel(x, y, &mut out);
        out
    }

    pub fn read_pixel(&self, x: i32, y: i32, out: &mut [f32]) {
        let (c, base) = self.locate(x, y);
        let n = self.channels();
        match self.tiles.get(&c) {
            Some(t) => {
                for (i, o) in out.iter_mut().enumerate().take(n) {
                    *o = read_sample(&t.data, self.format.sample, base + i);
                }
            }
            None => {
                for (i, o) in out.iter_mut().enumerate().take(n) {
                    *o = read_sample(&self.default_pixel, self.format.sample, i);
                }
            }
        }
    }

    pub fn write_pixel(&mut self, x: i32, y: i32, px: &[f32]) {
        let (c, base) = self.locate(x, y);
        let n = self.channels();
        let sample = self.format.sample;
        let t = self.tile_mut(c);
        for (i, v) in px.iter().enumerate().take(n) {
            write_sample(&mut t.data, sample, base + i, *v);
        }
    }

    /// One channel of one pixel, without allocating.
    #[inline]
    pub fn sample_channel(&self, x: i32, y: i32, c: usize) -> f32 {
        let (tc, base) = self.locate(x, y);
        match self.tiles.get(&tc) {
            Some(t) => read_sample(&t.data, self.format.sample, base + c),
            None => read_sample(&self.default_pixel, self.format.sample, c),
        }
    }

    /// Channel `c` at `(x0 + i·step, y)` for `i in 0..out.len()`, looking each tile up once per run
    /// (much faster than per-sample [`Surface::sample_channel`] for strided scans).
    pub fn sample_row_strided(&self, y: i32, x0: i32, step: i32, c: usize, out: &mut [f32]) {
        let step = step.max(1);
        let dp = read_sample(&self.default_pixel, self.format.sample, c);
        let n = self.format.channels();
        let ty = y.div_euclid(TILE_SIZE);
        let ly = y.rem_euclid(TILE_SIZE) as usize;
        let mut i = 0;
        while i < out.len() {
            let x = x0 + i as i32 * step;
            let tx = x.div_euclid(TILE_SIZE);
            // Samples that fall in this tile.
            let tile_end = (tx + 1) * TILE_SIZE;
            let count = (((tile_end - x) + step - 1) / step).max(1) as usize;
            let end = (i + count).min(out.len());
            match self.tiles.get(&TileCoord { tx, ty }) {
                None => out[i..end].fill(dp),
                Some(t) => {
                    for (k, o) in out[i..end].iter_mut().enumerate() {
                        let lx = (x + k as i32 * step - tx * TILE_SIZE) as usize;
                        *o = read_sample(&t.data, self.format.sample, (ly * TILE_SIZE as usize + lx) * n + c);
                    }
                }
            }
            i = end;
        }
    }

    /// [`Surface::read_region`] into a reusable buffer (resized to fit).
    pub fn read_region_into(&self, r: Rect, out: &mut Vec<f32>) {
        let n = self.channels();
        let w = r.width() as usize;
        out.clear();
        out.resize(w * r.height() as usize * n, 0.0);
        let dp = self.default_pixel();
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let tile = self.tiles.get(&tc);
            for y in tr.y0..tr.y1 {
                let o = (((y - r.y0) as usize) * w + (tr.x0 - r.x0) as usize) * n;
                let span = tr.width() as usize * n;
                let dst = &mut out[o..o + span];
                match tile {
                    Some(t) => {
                        let base = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * n;
                        for (i, d) in dst.iter_mut().enumerate() {
                            *d = read_sample(&t.data, self.format.sample, base + i);
                        }
                    }
                    None => {
                        for px in dst.chunks_exact_mut(n) {
                            px.copy_from_slice(&dp);
                        }
                    }
                }
            }
        }
    }

    /// Reads `r` as straight RGBA floats (converting from the surface's
    /// model) into `out` (`w*h` entries), without per-pixel allocation.
    /// Fast paths for RGBA at 8/16/32 bits and gray with alpha at 8/16 bits
    /// read tile bytes directly; missing tiles are filled with the default pixel.
    pub fn read_rgba_into(&self, r: Rect, out: &mut [[f32; 4]]) {
        let w = r.width() as usize;
        debug_assert_eq!(out.len(), w * r.height() as usize);
        let fmt = self.format;
        let n = fmt.channels();
        let dp = to_rgba(&fmt, &self.default_pixel());
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let tile = self.tiles.get(&tc);
            for y in tr.y0..tr.y1 {
                let o = ((y - r.y0) as usize) * w + (tr.x0 - r.x0) as usize;
                let dst = &mut out[o..o + tr.width() as usize];
                let Some(t) = tile else {
                    dst.fill(dp);
                    continue;
                };
                let base = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * n;
                match (fmt.mode, fmt.sample, fmt.alpha) {
                    (ColorMode::Rgb, SampleType::U8, true) => {
                        let src = &t.data[base..base + dst.len() * 4];
                        for (d, s) in dst.iter_mut().zip(src.as_chunks::<4>().0) {
                            *d = [s[0] as f32 / 255.0, s[1] as f32 / 255.0, s[2] as f32 / 255.0, s[3] as f32 / 255.0];
                        }
                    }
                    (ColorMode::Grayscale, SampleType::U8, true) => {
                        let src = &t.data[base..base + dst.len() * 2];
                        for (d, s) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
                            let g = s[0] as f32 / 255.0;
                            *d = [g, g, g, s[1] as f32 / 255.0];
                        }
                    }
                    (ColorMode::Rgb, SampleType::U16, true) => {
                        let src = &t.data[base * 2..(base + dst.len() * 4) * 2];
                        for (d, s) in dst.iter_mut().zip(src.as_chunks::<8>().0) {
                            *d = [
                                u16::from_ne_bytes([s[0], s[1]]) as f32 / 65535.0,
                                u16::from_ne_bytes([s[2], s[3]]) as f32 / 65535.0,
                                u16::from_ne_bytes([s[4], s[5]]) as f32 / 65535.0,
                                u16::from_ne_bytes([s[6], s[7]]) as f32 / 65535.0,
                            ];
                        }
                    }
                    (ColorMode::Grayscale, SampleType::U16, true) => {
                        let src = &t.data[base * 2..(base + dst.len() * 2) * 2];
                        for (d, s) in dst.iter_mut().zip(src.as_chunks::<4>().0) {
                            let g = u16::from_ne_bytes([s[0], s[1]]) as f32 / 65535.0;
                            *d = [g, g, g, u16::from_ne_bytes([s[2], s[3]]) as f32 / 65535.0];
                        }
                    }
                    (ColorMode::Rgb, SampleType::F32, true) => {
                        let src = &t.data[base * 4..(base + dst.len() * 4) * 4];
                        for (d, s) in dst.iter_mut().zip(src.as_chunks::<16>().0) {
                            *d = [
                                f32::from_ne_bytes([s[0], s[1], s[2], s[3]]),
                                f32::from_ne_bytes([s[4], s[5], s[6], s[7]]),
                                f32::from_ne_bytes([s[8], s[9], s[10], s[11]]),
                                f32::from_ne_bytes([s[12], s[13], s[14], s[15]]),
                            ];
                        }
                    }
                    _ => {
                        let mut px = [0.0f32; 8];
                        for (i, d) in dst.iter_mut().enumerate() {
                            for (c, v) in px.iter_mut().enumerate().take(n) {
                                *v = read_sample(&t.data, fmt.sample, base + i * n + c);
                            }
                            *d = to_rgba(&fmt, &px[..n]);
                        }
                    }
                }
            }
        }
    }

    /// Reads `r` as straight 8-bit RGBA into `out` (`w*h` entries). RGBA8 surfaces copy tile bytes
    /// directly; other formats convert through [`Surface::read_rgba_into`] one tile row at a time.
    pub fn read_rgba8_into(&self, r: Rect, out: &mut [[u8; 4]]) {
        let w = r.width() as usize;
        debug_assert_eq!(out.len(), w * r.height() as usize);
        let fmt = self.format;
        let rgba8 = matches!((fmt.mode, fmt.sample, fmt.alpha), (ColorMode::Rgb, SampleType::U8, true));
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let dp = to_rgba(&fmt, &self.default_pixel());
        let dp8 = [q(dp[0]), q(dp[1]), q(dp[2]), q(dp[3])];
        let mut row = Vec::new();
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let tile = self.tiles.get(&tc);
            for y in tr.y0..tr.y1 {
                let o = ((y - r.y0) as usize) * w + (tr.x0 - r.x0) as usize;
                let dst = &mut out[o..o + tr.width() as usize];
                match tile {
                    None => dst.fill(dp8),
                    Some(t) if rgba8 => {
                        let base = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * 4;
                        let len = dst.len();
                        for (d, s) in dst.iter_mut().zip(t.data[base..base + len * 4].as_chunks::<4>().0) {
                            *d = [s[0], s[1], s[2], s[3]];
                        }
                    }
                    Some(_) => {
                        row.resize(dst.len(), [0.0f32; 4]);
                        self.read_rgba_into(Rect::new(tr.x0, y, tr.x1, y + 1), &mut row);
                        for (d, p) in dst.iter_mut().zip(&row) {
                            *d = [q(p[0]), q(p[1]), q(p[2]), q(p[3])];
                        }
                    }
                }
            }
        }
    }

    /// `true` if any allocated tile intersects `r` (else `r` reads as the
    /// default pixel everywhere).
    pub fn has_tiles_in(&self, r: Rect) -> bool {
        r.tiles().any(|tc| self.tiles.contains_key(&tc))
    }

    /// Read a rectangle as interleaved normalised floats (`w*h*channels`).
    pub fn read_region(&self, r: Rect) -> Vec<f32> {
        let n = self.channels();
        let w = r.width() as usize;
        let mut out = vec![0.0f32; w * r.height() as usize * n];
        let dp = self.default_pixel();
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let tile = self.tiles.get(&tc);
            for y in tr.y0..tr.y1 {
                for x in tr.x0..tr.x1 {
                    let o = (((y - r.y0) as usize) * w + (x - r.x0) as usize) * n;
                    match tile {
                        Some(t) => {
                            let base = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (x - tc.tx * TILE_SIZE) as usize) * n;
                            for i in 0..n {
                                out[o + i] = read_sample(&t.data, self.format.sample, base + i);
                            }
                        }
                        None => out[o..o + n].copy_from_slice(&dp),
                    }
                }
            }
        }
        out
    }

    /// Write interleaved normalised floats into a rectangle.
    pub fn write_region(&mut self, r: Rect, data: &[f32]) {
        let n = self.channels();
        let w = r.width() as usize;
        assert_eq!(data.len(), w * r.height() as usize * n, "region data length mismatch");
        let sample = self.format.sample;
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let t = self.tile_mut(tc);
            for y in tr.y0..tr.y1 {
                for x in tr.x0..tr.x1 {
                    let o = (((y - r.y0) as usize) * w + (x - r.x0) as usize) * n;
                    let base = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (x - tc.tx * TILE_SIZE) as usize) * n;
                    for i in 0..n {
                        write_sample(&mut t.data, sample, base + i, data[o + i]);
                    }
                }
            }
        }
    }

    /// Writes a region using fallible pixel-tile allocations. A failure can leave earlier tiles
    /// written, so callers write into a staged document copy and commit only on success.
    pub fn try_write_region(&mut self, r: Rect, data: &[f32]) -> Result<(), AllocationError> {
        let n = self.channels();
        let sample = self.format.sample;
        let w = r.width() as usize;
        let expected = w.checked_mul(r.height() as usize).and_then(|v| v.checked_mul(n * std::mem::size_of::<f32>())).ok_or(AllocationError::SizeOverflow)?;
        let got = std::mem::size_of_val(data);
        if got != expected {
            return Err(AllocationError::LengthMismatch { expected, got });
        }
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let t = self.try_tile_mut(tc)?;
            let span = tr.width() as usize * n;
            for y in tr.y0..tr.y1 {
                let src = (((y - r.y0) as usize) * w + (tr.x0 - r.x0) as usize) * n;
                let dst = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * n;
                for (i, v) in data[src..src + span].iter().enumerate() {
                    write_sample(&mut t.data, sample, dst + i, *v);
                }
            }
        }
        Ok(())
    }

    /// Fallible counterpart to [`Surface::take_tiles`]. Reserves the complete result and any
    /// default tile before removing a tile, so a reservation failure leaves the surface intact.
    pub fn try_take_tiles(&mut self, r: Rect) -> Result<Vec<(TileCoord, Arc<Tile>)>, AllocationError> {
        let count = r.tiles().count();
        let bytes = count.checked_mul(std::mem::size_of::<(TileCoord, Arc<Tile>)>()).ok_or(AllocationError::SizeOverflow)?;
        let mut out = Vec::new();
        out.try_reserve_exact(count).map_err(|_| AllocationError::NotEnoughMemory { bytes })?;
        let has_missing = r.tiles().any(|c| !self.tiles.contains_key(&c));
        let blank = if has_missing { Some(Arc::new(Tile::try_filled(&self.format, &self.default_pixel)?)) } else { None };
        *self.revision.get_mut() = 0;
        self.content_bounds.take();
        for c in r.tiles() {
            if let Some(tile) = self.tiles.remove(&c).or_else(|| blank.clone()) {
                out.push((c, tile));
            }
        }
        Ok(out)
    }

    /// Take the tiles covering `r` out of the surface (missing ones filled with the default
    /// pixel), so they can be edited elsewhere, e.g. in parallel: `Arc::unwrap_or_clone` copies a
    /// tile only if an undo snapshot still shares it. Give them back with [`Surface::put_tiles`].
    pub fn take_tiles(&mut self, r: Rect) -> Vec<(TileCoord, Arc<Tile>)> {
        *self.revision.get_mut() = 0;
        self.content_bounds.take();
        let fmt = self.format;
        let mut blank: Option<Arc<Tile>> = None;
        r.tiles()
            .map(|c| {
                let t = self.tiles.remove(&c).unwrap_or_else(|| blank.get_or_insert_with(|| Arc::new(Tile::filled(&fmt, &self.default_pixel))).clone());
                (c, t)
            })
            .collect()
    }

    /// Put tiles back (see [`Surface::take_tiles`]); each replaces the tile at its coordinate.
    pub fn put_tiles(&mut self, tiles: impl IntoIterator<Item = (TileCoord, Arc<Tile>)>) {
        *self.revision.get_mut() = 0;
        self.content_bounds.take();
        for (c, t) in tiles {
            self.tiles.insert(c, t);
        }
    }

    /// Allocate a tile containing the surface's default pixel with a fallible reservation.
    pub fn try_default_tile(&self) -> Result<Tile, AllocationError> {
        Tile::try_filled(&self.format, &self.default_pixel)
    }

    /// A tile of this surface's format filled with `px` (normalised channel values). Sharing one
    /// across many coordinates fills them without copying (tiles are copy-on-write).
    pub fn solid_tile(&self, px: &[f32]) -> Arc<Tile> {
        let mut enc = vec![0u8; self.format.bytes_per_pixel()];
        encode_pixel(&self.format, px, &mut enc);
        Arc::new(Tile::filled(&self.format, &enc))
    }

    /// The default pixel's encoded bytes.
    pub fn default_bytes(&self) -> &[u8] {
        &self.default_pixel
    }

    /// Fill a rectangle with one pixel value.
    pub fn fill_rect(&mut self, r: Rect, px: &[f32]) {
        let n = self.channels();
        let mut enc = vec![0u8; self.format.bytes_per_pixel()];
        encode_pixel(&self.format, &px[..n], &mut enc);
        let bpp = enc.len();
        if r.is_empty() {
            return;
        }
        // Fully covered tiles share one Arc: a solid fill costs one tile however large `r` is,
        // and copy-on-write splits a tile off when it is edited (upstream 87486746, #705).
        *self.revision.get_mut() = 0;
        self.content_bounds.take();
        let mut full: Option<Arc<Tile>> = None;
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            if tr == tc.rect() {
                let fmt = self.format;
                let t = full.get_or_insert_with(|| Arc::new(Tile::filled(&fmt, &enc)));
                self.tiles.insert(tc, t.clone());
                continue;
            }
            let t = self.tile_mut(tc);
            for y in tr.y0..tr.y1 {
                let ly = (y - tc.ty * TILE_SIZE) as usize;
                let lx0 = (tr.x0 - tc.tx * TILE_SIZE) as usize;
                let lx1 = (tr.x1 - tc.tx * TILE_SIZE) as usize;
                let row = &mut t.data[(ly * TILE_SIZE as usize + lx0) * bpp..(ly * TILE_SIZE as usize + lx1) * bpp];
                for p in row.chunks_exact_mut(bpp) {
                    p.copy_from_slice(&enc);
                }
            }
        }
    }

    /// Build from interleaved *encoded* bytes of `format` covering `r`.
    pub fn from_interleaved(format: PixelFormat, r: Rect, bytes: &[u8]) -> Self {
        let mut s = Surface::new(format);
        s.write_interleaved(r, bytes);
        s
    }

    /// Write interleaved encoded bytes (same format as the surface) into `r`.
    pub fn write_interleaved(&mut self, r: Rect, bytes: &[u8]) {
        let bpp = self.format.bytes_per_pixel();
        let w = r.width() as usize;
        assert_eq!(bytes.len(), w * r.height() as usize * bpp, "interleaved length mismatch");
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let t = self.tile_mut(tc);
            let span = tr.width() as usize * bpp;
            for y in tr.y0..tr.y1 {
                let src = (((y - r.y0) as usize) * w + (tr.x0 - r.x0) as usize) * bpp;
                let dst = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * bpp;
                t.data[dst..dst + span].copy_from_slice(&bytes[src..src + span]);
            }
        }
    }

    /// Fallible counterpart to [`Surface::write_interleaved`]: a tile that cannot be allocated is
    /// an error instead of an abort, and bytes that do not cover `r` are
    /// [`AllocationError::LengthMismatch`]. A failure can leave earlier tiles written.
    pub fn try_write_interleaved(&mut self, r: Rect, bytes: &[u8]) -> Result<(), AllocationError> {
        let bpp = self.format.bytes_per_pixel();
        let w = r.width() as usize;
        let expected = w.checked_mul(r.height() as usize).and_then(|v| v.checked_mul(bpp)).ok_or(AllocationError::SizeOverflow)?;
        if bytes.len() != expected {
            return Err(AllocationError::LengthMismatch { expected, got: bytes.len() });
        }
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let t = self.try_tile_mut(tc)?;
            let span = tr.width() as usize * bpp;
            for y in tr.y0..tr.y1 {
                let src = (((y - r.y0) as usize) * w + (tr.x0 - r.x0) as usize) * bpp;
                let dst = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * bpp;
                let (Some(d), Some(s)) = (t.data.get_mut(dst..dst + span), bytes.get(src..src + span)) else { return Err(AllocationError::SizeOverflow) };
                d.copy_from_slice(s);
            }
        }
        Ok(())
    }

    /// Read `r` as interleaved encoded bytes in the surface's format.
    pub fn to_interleaved(&self, r: Rect) -> Vec<u8> {
        let bpp = self.format.bytes_per_pixel();
        let w = r.width() as usize;
        let mut out = vec![0u8; w * r.height() as usize * bpp];
        for tc in r.tiles() {
            let tr = tc.rect().intersect(&r);
            let span = tr.width() as usize * bpp;
            for y in tr.y0..tr.y1 {
                let dst = (((y - r.y0) as usize) * w + (tr.x0 - r.x0) as usize) * bpp;
                match self.tiles.get(&tc) {
                    Some(t) => {
                        let src = (((y - tc.ty * TILE_SIZE) as usize) * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * bpp;
                        out[dst..dst + span].copy_from_slice(&t.data[src..src + span]);
                    }
                    None => {
                        for p in out[dst..dst + span].chunks_exact_mut(bpp) {
                            p.copy_from_slice(&self.default_pixel);
                        }
                    }
                }
            }
        }
        out
    }

    /// Convert to another pixel format (depth and/or model; colour models via [`convert_pixel`]).
    pub fn convert(&self, to: PixelFormat) -> Surface {
        let mut px = convert_pixel(&self.format, &to, &self.default_pixel());
        let mut out = Surface::with_default(to, &px);
        let from_n = self.channels();
        let mut src = vec![0.0f32; from_n];
        // Coordinates that share a tile (a solid fill) share its converted tile too.
        let mut converted: HashMap<*const Tile, Arc<Tile>> = HashMap::new();
        for (c, t) in &self.tiles {
            if let Some(tile) = converted.get(&Arc::as_ptr(t)) {
                out.tiles.insert(*c, tile.clone());
                continue;
            }
            let dst = out.tile_mut(*c);
            let px_count = (TILE_SIZE * TILE_SIZE) as usize;
            for i in 0..px_count {
                for (k, v) in src.iter_mut().enumerate() {
                    *v = read_sample(&t.data, self.format.sample, i * from_n + k);
                }
                convert_pixel_into(&self.format, &to, &src, &mut px);
                for (k, v) in px.iter().enumerate() {
                    write_sample(&mut dst.data, to.sample, i * to.channels() + k, *v);
                }
            }
            if let Some(tile) = out.tiles.get(c) {
                converted.insert(Arc::as_ptr(t), tile.clone());
            }
        }
        out
    }

    /// Composite-friendly RGBA read (converts from the surface's model).
    pub fn rgba(&self, x: i32, y: i32) -> [f32; 4] {
        let p = self.pixel(x, y);
        to_rgba(&self.format, &p)
    }
}

/// Encode normalised floats into one pixel's bytes.
pub fn encode_pixel(format: &PixelFormat, px: &[f32], out: &mut [u8]) {
    for (i, v) in px.iter().enumerate().take(format.channels()) {
        write_sample(out, format.sample, i, *v);
    }
}

pub fn decode_pixel(format: &PixelFormat, bytes: &[u8]) -> Vec<f32> {
    (0..format.channels()).map(|i| read_sample(bytes, format.sample, i)).collect()
}

/// Convert one pixel between formats via sRGB RGBA (CMYK through the built-in CMYK profile;
/// the engine's mode conversions use the document's profiles instead).
pub fn convert_pixel(from: &PixelFormat, to: &PixelFormat, px: &[f32]) -> Vec<f32> {
    let mut out = vec![0.0; to.channels()];
    convert_pixel_into(from, to, px, &mut out);
    out
}

/// [`convert_pixel`] without allocating: fills the `to.channels()` values of `out`.
fn convert_pixel_into(from: &PixelFormat, to: &PixelFormat, px: &[f32], out: &mut [f32]) {
    if from.mode == to.mode {
        let n = from.mode.color_channels();
        out[..n].copy_from_slice(&px[..n]);
        if to.alpha {
            out[n] = if from.alpha { px[n] } else { 1.0 };
        }
    } else {
        from_rgba_into(to, to_rgba(from, px), out);
    }
}

pub fn to_rgba(format: &PixelFormat, px: &[f32]) -> [f32; 4] {
    let n = format.mode.color_channels();
    let a = if format.alpha { px[n] } else { 1.0 };
    let rgb = match format.mode {
        ColorMode::Grayscale | ColorMode::Bitmap | ColorMode::Duotone => [px[0]; 3],
        ColorMode::Cmyk => photocraft_color::convert::cmyk_to_rgb([px[0], px[1], px[2], px[3]]),
        ColorMode::Lab => li_color::convert::lab_to_srgb([px[0] * 100.0, px[1] * 255.0 - 128.0, px[2] * 255.0 - 128.0]),
        _ => [px[0], px[1], px[2]],
    };
    [rgb[0], rgb[1], rgb[2], a]
}

pub fn from_rgba(format: &PixelFormat, rgba: [f32; 4]) -> Vec<f32> {
    let rgb = [rgba[0], rgba[1], rgba[2]];
    let mut out: Vec<f32> = match format.mode {
        ColorMode::Grayscale | ColorMode::Bitmap | ColorMode::Duotone => vec![li_color::convert::rgb_to_gray(rgb)],
        ColorMode::Cmyk => photocraft_color::convert::rgb_to_cmyk(rgb).to_vec(),
        ColorMode::Lab => {
            let l = li_color::convert::srgb_to_lab(rgb);
            vec![l[0] / 100.0, (l[1] + 128.0) / 255.0, (l[2] + 128.0) / 255.0]
        }
        _ => rgb.to_vec(),
    };
    if format.alpha {
        out.push(rgba[3]);
    }
    out
}

/// [`from_rgba`] without allocating: writes `format.channels()` values into
/// `out` and returns how many were written.
#[inline]
pub fn from_rgba_into(format: &PixelFormat, rgba: [f32; 4], out: &mut [f32]) -> usize {
    let rgb = [rgba[0], rgba[1], rgba[2]];
    let n = match format.mode {
        ColorMode::Grayscale | ColorMode::Bitmap | ColorMode::Duotone => {
            out[0] = li_color::convert::rgb_to_gray(rgb);
            1
        }
        ColorMode::Cmyk => {
            out[..4].copy_from_slice(&photocraft_color::convert::rgb_to_cmyk(rgb));
            4
        }
        ColorMode::Lab => {
            let l = li_color::convert::srgb_to_lab(rgb);
            out[..3].copy_from_slice(&[l[0] / 100.0, (l[1] + 128.0) / 255.0, (l[2] + 128.0) / 255.0]);
            3
        }
        _ => {
            out[..3].copy_from_slice(&rgb);
            3
        }
    };
    if format.alpha {
        out[n] = rgba[3];
        n + 1
    } else {
        n
    }
}

/// A simple owned RGBA8 image, used for display and thumbnails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba8Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Rgba8Image {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height, pixels: vec![0; width as usize * height as usize * 4] }
    }
}

/// Is this sample type able to hold values above 1.0 (HDR)?
pub fn is_hdr(sample: SampleType) -> bool {
    matches!(sample, SampleType::F32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::PixelFormat;
    use proptest::prelude::*;

    #[test]
    fn fallible_region_write_rejects_bad_input_without_mutating_surface() {
        let mut surface = Surface::new(PixelFormat::RGBA8);
        let before = surface.clone();
        assert_eq!(surface.try_write_region(Rect::new(0, 0, 2, 2), &[1.0]), Err(AllocationError::LengthMismatch { expected: 64, got: 4 }));
        assert_eq!(surface, before);
    }

    #[test]
    fn a_wrong_pixel_length_is_a_length_mismatch_not_an_overflow() {
        let mut surface = Surface::new(PixelFormat::RGBA8);
        let r = Rect::new(0, 0, 2, 2);
        assert_eq!(surface.try_write_interleaved(r, &[0; 15]), Err(AllocationError::LengthMismatch { expected: 16, got: 15 }));
        assert_eq!(surface.try_write_region(r, &[0.0; 15]), Err(AllocationError::LengthMismatch { expected: 64, got: 60 }));
    }

    #[test]
    fn fallible_region_write_matches_write_region_and_unshares_tiles() {
        let mut a = Surface::new(PixelFormat::RGBA16);
        a.fill_rect(Rect::new(0, 0, 300, 300), &[0.2, 0.4, 0.6, 1.0]);
        let snapshot = a.clone();
        let mut b = a.clone();
        let r = Rect::new(250, 250, 270, 262);
        let data: Vec<f32> = (0..r.width() * r.height() * 4).map(|i| (i % 97) as f32 / 96.0).collect();
        a.write_region(r, &data);
        b.try_write_region(r, &data).unwrap();
        assert_eq!(a, b);
        let mut untouched = Surface::new(PixelFormat::RGBA16);
        untouched.fill_rect(Rect::new(0, 0, 300, 300), &[0.2, 0.4, 0.6, 1.0]);
        assert_eq!(snapshot, untouched, "the shared snapshot keeps its pixels");
    }

    #[test]
    fn fallible_take_tiles_matches_take_tiles() {
        let mut a = Surface::new(PixelFormat::GRAY8);
        a.write_pixel(10, 10, &[0.5]);
        let mut b = a.clone();
        let r = Rect::new(0, 0, 600, 300);
        let ta = a.take_tiles(r);
        let tb = b.try_take_tiles(r).unwrap();
        assert_eq!(ta.len(), tb.len());
        for ((ca, ta), (cb, tb)) in ta.iter().zip(&tb) {
            assert_eq!((ca, ta.bytes()), (cb, tb.bytes()));
        }
        assert_eq!(a.tile_count(), 0);
        assert_eq!(b.tile_count(), 0);
    }

    #[test]
    fn from_rgba_into_matches_from_rgba() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::GRAY8, PixelFormat::GRAYA8, PixelFormat::CMYKA8, PixelFormat::new(ColorMode::Lab, SampleType::F32, true)] {
            let mut buf = [0.0f32; 8];
            let n = from_rgba_into(&fmt, [0.2, 0.5, 0.7, 0.4], &mut buf);
            assert_eq!(&buf[..n], &from_rgba(&fmt, [0.2, 0.5, 0.7, 0.4])[..]);
        }
    }

    #[test]
    fn zero_alloc_accessors_match_read_region() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F, PixelFormat::GRAYA8, PixelFormat::CMYKA8, PixelFormat::GRAY8] {
            let mut s = Surface::with_default(fmt, &vec![0.25; fmt.channels()]);
            let r = Rect::new(-300, -20, 300, 40);
            for (i, (x, y)) in [(-299, -19), (0, 0), (255, 39), (256, 10), (299, 0)].into_iter().enumerate() {
                let px: Vec<f32> = (0..fmt.channels()).map(|c| ((i * 3 + c) % 5) as f32 / 4.0).collect();
                s.write_pixel(x, y, &px);
            }
            let region = s.read_region(r);
            let mut into = vec![9.0; 3];
            s.read_region_into(r, &mut into);
            assert_eq!(region, into);
            let mut rgba = vec![[0.0; 4]; (r.width() * r.height()) as usize];
            s.read_rgba_into(r, &mut rgba);
            let n = fmt.channels();
            for (i, p) in region.chunks_exact(n).enumerate() {
                let want = to_rgba(&fmt, p);
                for c in 0..4 {
                    assert!((rgba[i][c] - want[c]).abs() < 1e-6, "{fmt:?} px {i}");
                }
                let (x, y) = (r.x0 + (i % r.width() as usize) as i32, r.y0 + (i / r.width() as usize) as i32);
                assert_eq!(s.sample_channel(x, y, 0), p[0]);
            }
            assert!(s.has_tiles_in(Rect::new(0, 0, 1, 1)));
            assert!(!s.has_tiles_in(Rect::new(1000, 1000, 1001, 1001)));
        }
    }

    #[test]
    fn rgba_read_matches_the_per_sample_read_for_every_16_bit_value() {
        let r = TileCoord::new(0, 0).rect();
        for fmt in [PixelFormat::RGBA16, PixelFormat::new(ColorMode::Grayscale, SampleType::U16, true), PixelFormat::RGBA32F] {
            let n = fmt.channels();
            let mut bytes = Vec::new();
            for i in 0..=u16::MAX {
                for shift in (0..16).step_by(4).take(n) {
                    // Another order in every channel, so swapped channels show.
                    let v = i.rotate_left(shift);
                    match fmt.sample {
                        // The high half covers negative, above-white, infinite and NaN floats.
                        SampleType::F32 => bytes.extend((u32::from(v) * 0x1_0001).to_ne_bytes()),
                        _ => bytes.extend(v.to_ne_bytes()),
                    }
                }
            }
            let s = Surface::from_interleaved(fmt, r, &bytes);
            let mut rgba = vec![[0.0; 4]; (r.width() * r.height()) as usize];
            s.read_rgba_into(r, &mut rgba);
            for (i, (got, px)) in rgba.iter().zip(s.read_region(r).chunks_exact(n)).enumerate() {
                assert_eq!(got.map(f32::to_bits), to_rgba(&fmt, px).map(f32::to_bits), "{fmt:?} px {i}");
            }
        }
    }

    #[test]
    fn fill_rect_shares_covered_tiles_and_edits_stay_local() {
        // Upstream 87486746 (#705): a 300000² background used to materialize ~360 GB of tiles.
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(0, 0, 300_000, 300_000), &[1.0, 0.5, 0.0, 1.0]);
        let t = |s: &Surface, x, y| s.tile(TileCoord::new(x, y)).unwrap().clone();
        assert!(Arc::ptr_eq(&t(&s, 0, 0), &t(&s, 1000, 900)));
        // 300000 is not a multiple of 256: the edge tile is partial and stays its own.
        let edge = 300_000 / TILE_SIZE;
        assert!(!Arc::ptr_eq(&t(&s, 0, 0), &t(&s, edge, 0)));
        assert_eq!(s.pixel(299_999, 299_999), vec![1.0, 128.0 / 255.0, 0.0, 1.0]);
        assert_eq!(s.pixel(300_000, 0), vec![0.0; 4]);
        s.write_pixel(5, 5, &[0.0, 0.0, 1.0, 1.0]);
        assert_eq!(s.pixel(5, 5), vec![0.0, 0.0, 1.0, 1.0]);
        assert_eq!(s.pixel(300, 5), vec![1.0, 128.0 / 255.0, 0.0, 1.0]);
        assert!(!Arc::ptr_eq(&t(&s, 0, 0), &t(&s, 1, 0)));
        // A fill changes the pixel identity and the cached bounds.
        let mut u = Surface::new(PixelFormat::RGBA8);
        let (rev, bounds) = (u.revision(), u.content_bounds());
        u.fill_rect(Rect::new(0, 0, 512, 512), &[1.0, 1.0, 1.0, 1.0]);
        assert_ne!(u.revision(), rev);
        assert_ne!(u.content_bounds(), bounds);
        assert_eq!(u.content_bounds(), Rect::new(0, 0, 512, 512));
    }

    #[test]
    fn empty_surface_reads_default() {
        let s = Surface::new(PixelFormat::RGBA8);
        assert_eq!(s.pixel(10, -500), vec![0.0; 4]);
        let m = Surface::with_default(PixelFormat::GRAY8, &[1.0]);
        assert_eq!(m.pixel(123_456, -9), vec![1.0]);
        assert_eq!(m.tile_count(), 0);
    }

    #[test]
    fn write_read_pixel_every_depth() {
        for sample in SampleType::ALL {
            let f = PixelFormat::RGBA8.with_sample(sample);
            let mut s = Surface::new(f);
            s.write_pixel(-3, 700, &[0.2, 0.4, 0.6, 1.0]);
            let p = s.pixel(-3, 700);
            for (a, b) in p.iter().zip([0.2, 0.4, 0.6, 1.0]) {
                assert!((a - b).abs() <= 1.0 / 255.0, "{sample:?}");
            }
            assert_eq!(s.tile_count(), 1);
            assert_eq!(s.tile_bounds(), TileCoord::containing(-3, 700).rect());
        }
    }

    #[test]
    fn copy_on_write_shares_untouched_tiles() {
        let mut a = Surface::new(PixelFormat::RGBA8);
        a.fill_rect(Rect::new(0, 0, 512, 512), &[1.0, 0.0, 0.0, 1.0]);
        let mut b = a.clone();
        b.write_pixel(10, 10, &[0.0, 1.0, 0.0, 1.0]);
        // a unchanged
        assert_eq!(a.pixel(10, 10), vec![1.0, 0.0, 0.0, 1.0]);
        assert_eq!(b.pixel(10, 10), vec![0.0, 1.0, 0.0, 1.0]);
        // only tile (0,0) was copied
        let shared = a.tiles().filter(|(c, t)| Arc::ptr_eq(t, b.tile(**c).unwrap())).count();
        assert_eq!(shared, 3);
    }

    #[test]
    fn content_bounds_and_prune() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(300, 10, 310, 20), &[1.0, 1.0, 1.0, 1.0]);
        s.write_pixel(-5, -5, &[0.0, 0.0, 0.0, 1.0]);
        assert_eq!(s.content_bounds(), Rect::new(-5, -5, 310, 20));
        // erase the single pixel -> its tile becomes default and is pruned
        s.write_pixel(-5, -5, &[0.0, 0.0, 0.0, 0.0]);
        s.prune();
        assert_eq!(s.tile_count(), 1);
        assert_eq!(s.content_bounds(), Rect::new(300, 10, 310, 20));
    }

    #[test]
    fn interleaved_roundtrip_crossing_tiles() {
        let r = Rect::new(-20, 250, 280, 262);
        let bpp = PixelFormat::RGBA16.bytes_per_pixel();
        let bytes: Vec<u8> = (0..r.width() as usize * r.height() as usize * bpp).map(|i| (i * 31 % 251) as u8).collect();
        let s = Surface::from_interleaved(PixelFormat::RGBA16, r, &bytes);
        assert_eq!(s.to_interleaved(r), bytes);
        assert_eq!(s.tile_count(), 6); // x tiles -1..=1, y tiles 0..=1
    }

    #[test]
    fn region_outside_reads_default() {
        let s = Surface::with_default(PixelFormat::GRAY8, &[1.0]);
        let v = s.read_region(Rect::new(0, 0, 3, 3));
        assert_eq!(v, vec![1.0; 9]);
    }

    #[test]
    fn convert_depths_and_models() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.write_pixel(1, 1, &[1.0, 1.0, 1.0, 1.0]);
        let g = s.convert(PixelFormat::GRAYA8);
        assert!((g.pixel(1, 1)[0] - 1.0).abs() < 1e-2);
        let f = s.convert(PixelFormat::RGBA32F);
        assert_eq!(f.pixel(1, 1), vec![1.0, 1.0, 1.0, 1.0]);
        let c = s.convert(PixelFormat::CMYKA8);
        let p = c.pixel(1, 1);
        assert!(p[3] < 0.01 && (p[4] - 1.0).abs() < 1e-6);
        let back = c.convert(PixelFormat::RGBA8);
        assert_eq!(back.pixel(1, 1), vec![1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn convert_keeps_shared_tiles_shared() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(0, 0, 3 * TILE_SIZE, TILE_SIZE), &[1.0, 0.2, 0.0, 1.0]);
        s.write_pixel(5, 5, &[0.0, 0.0, 1.0, 1.0]);
        let deep = s.convert(PixelFormat::RGBA16);
        let t = |x| deep.tile(TileCoord::new(x, 0)).unwrap();
        assert!(Arc::ptr_eq(t(1), t(2)));
        assert!(!Arc::ptr_eq(t(0), t(1)), "the edited tile is its own");
        assert_eq!(deep.pixel(5, 5), vec![0.0, 0.0, 1.0, 1.0]);
        for x in [6, TILE_SIZE, 2 * TILE_SIZE] {
            assert_eq!(deep.pixel(x, 5), vec![1.0, 0.2, 0.0, 1.0], "x={x}");
        }
    }

    #[test]
    fn rgba_from_gray_repeats_the_gray_value() {
        let mut g = Surface::new(PixelFormat::GRAYA8);
        g.write_pixel(0, 0, &[0.5, 1.0]);
        let v = g.rgba(0, 0);
        // 0.5 stores as round(0.5 * 255) = 128 in 8 bits.
        let want = [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 1.0];
        assert!(v.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "{v:?}");
    }

    proptest! {
        #[test]
        fn region_write_read_roundtrip(x in -600i32..600, y in -600i32..600, w in 1u32..90, h in 1u32..90, seed in any::<u32>()) {
            let r = Rect::from_xywh(x, y, w, h);
            let n = 4usize;
            let data: Vec<f32> = (0..(w * h) as usize * n).map(|i| ((i as u32).wrapping_mul(2654435761).wrapping_add(seed) % 256) as f32 / 255.0).collect();
            let mut s = Surface::new(PixelFormat::RGBA8);
            s.write_region(r, &data);
            let back = s.read_region(r);
            for (a, b) in back.iter().zip(&data) {
                prop_assert!((a - b).abs() < 1e-6);
            }
            prop_assert_eq!(s.content_bounds().union(&r), r);
        }

        #[test]
        fn clone_mutation_isolated(x in -300i32..300, y in -300i32..300) {
            let mut a = Surface::new(PixelFormat::RGBA8);
            a.fill_rect(Rect::new(-256, -256, 256, 256), &[0.5, 0.5, 0.5, 1.0]);
            let snapshot = a.clone();
            a.write_pixel(x, y, &[1.0, 0.0, 0.0, 1.0]);
            let expect = if Rect::new(-256, -256, 256, 256).contains(x, y) { vec![0.5f32, 0.5, 0.5, 1.0] } else { vec![0.0; 4] };
            let got = snapshot.pixel(x, y);
            for (g, e) in got.iter().zip(&expect) {
                prop_assert!((g - e).abs() <= 1.0 / 255.0);
            }
        }
    }

    #[test]
    fn strided_row_sampling_matches_sample_channel() {
        let mut s = Surface::with_default(PixelFormat::GRAY8, &[0.25]);
        s.fill_rect(Rect::new(-300, 10, 200, 40), &[1.0]);
        s.fill_rect(Rect::new(250, 10, 700, 20), &[0.5]);
        for (y, x0, step) in [(15, -520, 7), (15, -1, 1), (30, 3, 64), (500, 0, 9)] {
            let mut out = vec![0.0; 120];
            s.sample_row_strided(y, x0, step, 0, &mut out);
            for (i, v) in out.iter().enumerate() {
                assert_eq!(*v, s.sample_channel(x0 + i as i32 * step, y, 0), "y={y} x0={x0} step={step} i={i}");
            }
        }
    }

    #[test]
    fn content_bounds_with_tile_skipping() {
        // Interior content only; ring tiles present but all-default (unpruned).
        let mut s = Surface::new(PixelFormat::GRAY8);
        s.fill_rect(Rect::new(0, 0, 1024, 1024), &[0.0]);
        s.fill_rect(Rect::new(300, 310, 700, 720), &[1.0]);
        assert_eq!(s.content_bounds(), Rect::new(300, 310, 700, 720));
        // Full-canvas content plus a far-away speck.
        let mut s = Surface::new(PixelFormat::GRAY8);
        s.fill_rect(Rect::new(0, 0, 2000, 1500), &[1.0]);
        s.fill_rect(Rect::new(-700, 4000, -699, 4001), &[0.5]);
        assert_eq!(s.content_bounds(), Rect::new(-700, 0, 2000, 4001));
    }

    #[test]
    fn covered_bounds_ignores_the_colour_of_clear_pixels() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
            // Clear white over 3x3 tiles, with an opaque square in the middle tile.
            let mut s = Surface::new(fmt);
            let filled = Rect::new(0, 0, 3 * TILE_SIZE, 3 * TILE_SIZE);
            s.fill_rect(filled, &[1.0, 1.0, 1.0, 0.0]);
            let square = Rect::new(TILE_SIZE + 10, TILE_SIZE + 20, TILE_SIZE + 14, TILE_SIZE + 24);
            s.fill_rect(square, &[0.0, 0.0, 0.0, 1.0]);
            assert_eq!(s.covered_bounds(), square, "{fmt:?}");
            assert_eq!(s.content_bounds(), filled, "{fmt:?}");
        }
    }

    #[test]
    fn covered_bounds_equals_content_bounds_without_a_clear_default() {
        let mut rgb = Surface::new(PixelFormat::new(ColorMode::Rgb, SampleType::U8, false));
        rgb.fill_rect(Rect::new(5, 6, 300, 400), &[1.0, 0.5, 0.0]);
        assert_eq!(rgb.covered_bounds(), Rect::new(5, 6, 300, 400));
        let mut opaque = Surface::with_default(PixelFormat::RGBA8, &[0.0, 0.0, 0.0, 1.0]);
        opaque.fill_rect(Rect::new(-40, 3, 70, 90), &[1.0, 1.0, 1.0, 0.0]);
        assert_eq!(opaque.covered_bounds(), Rect::new(-40, 3, 70, 90));
    }
}

#[cfg(test)]
mod revision_tests {
    use super::*;

    #[test]
    fn revision_tracks_every_mutation_and_snapshot() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        let before = s.clone();
        assert_eq!(s.revision(), before.revision());
        s.tile_mut(TileCoord { tx: 0, ty: 0 }).bytes_mut()[0] = 42;
        assert_ne!(s.revision(), before.revision());
        let rev = s.revision();
        let tiles = s.take_tiles(Rect::new(0, 0, 1, 1));
        assert_ne!(rev, s.revision());
        let rev = s.revision();
        s.put_tiles(tiles);
        assert_ne!(rev, s.revision());
        let rev = s.revision();
        s.prune();
        assert_ne!(rev, s.revision());
        assert_eq!(before, Surface::new(PixelFormat::RGBA8));
        assert_ne!(before.revision(), Surface::new(PixelFormat::RGBA8).revision());
    }

    #[test]
    fn integer_translation_preserves_bytes_and_lineage() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F, PixelFormat::GRAY8] {
            let mut s = Surface::with_default(fmt, &[0.25, 0.5, 0.75, 0.0][..fmt.channels()]);
            let r = Rect::new(-7, 250, 270, 263);
            s.fill_rect(r, &[0.75, 0.25, 0.125, 0.5][..fmt.channels()]);
            let source = s.revision();
            for (dx, dy) in [(0, 0), (37, -23), (-270, 19), (256, -512)] {
                let moved = s.translated(dx, dy);
                assert_eq!(moved.to_interleaved(r.translate(dx, dy)), s.to_interleaved(r));
                assert_eq!(moved.default_bytes(), s.default_bytes());
                assert_eq!(moved.content_bounds(), r.translate(dx, dy));
                assert_eq!(moved.translation_identity(), (source, i64::from(dx), i64::from(dy)));
                assert_eq!(moved.clone().translation_identity(), moved.translation_identity());
                assert_eq!(moved.translated(-dx, -dy).to_interleaved(r), s.to_interleaved(r));
                if dx == 256 {
                    for (c, t) in s.tiles() {
                        assert!(Arc::ptr_eq(t, moved.tile(TileCoord { tx: c.tx + 1, ty: c.ty - 2 }).unwrap()));
                    }
                }
            }
        }
    }

    #[test]
    fn translated_lineage_is_invalidated_by_every_mutation() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(1, 2, 4, 5), &[0.3, 0.5, 0.7, 1.0]);
        let moved = s.translated(7, -11);
        assert_eq!(moved.known_content_bounds(), Some(Rect::new(8, -9, 11, -6)));
        let chained = moved.translated(-2, 3);
        assert_eq!(chained.translation_identity(), (s.revision(), 5, -8));
        let mut edited = moved.clone();
        edited.tile_mut(TileCoord { tx: 0, ty: 0 }).bytes_mut()[0] = 42;
        assert!(edited.known_content_bounds().is_none());
        assert!(edited.content_bounds().contains(0, 0));
        assert_eq!(edited.translation_identity(), (edited.revision(), 0, 0));
        assert_ne!(edited.translation_identity().0, s.revision());
        let tiles = edited.take_tiles(Rect::new(0, 0, 1, 1));
        assert!(edited.known_content_bounds().is_none());
        assert!(!edited.content_bounds().contains(0, 0));
        assert_eq!(edited.translation_identity(), (edited.revision(), 0, 0));
        let mut edited = moved.clone();
        edited.put_tiles(tiles);
        assert!(edited.known_content_bounds().is_none());
        assert!(edited.content_bounds().contains(0, 0));
        assert_eq!(edited.translation_identity(), (edited.revision(), 0, 0));
        let mut edited = moved.clone();
        edited.prune();
        assert!(edited.known_content_bounds().is_none());
        assert_eq!(edited.translation_identity(), (edited.revision(), 0, 0));
        assert_eq!(moved.translation_identity(), (s.revision(), 7, -11), "snapshots keep their lineage");
    }

    #[test]
    fn non_tile_translation_does_not_allocate_blank_edge_tiles() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        let r = Rect::new(60, 70, 170, 180);
        s.fill_rect(r, &[0.3, 0.5, 0.7, 1.0]);
        let moved = s.translated(37, 23);
        assert_eq!(moved.tile_count(), 1, "only the tile containing the moved pixels is allocated");
        assert_eq!(moved.to_interleaved(r.translate(37, 23)), s.to_interleaved(r));
        assert_eq!(moved.known_content_bounds(), Some(r.translate(37, 23)));
    }
}
