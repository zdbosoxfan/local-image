//! AI Remove on this computer: LaMa (big-lama, Suvorov et al., Samsung Research, Apache-2.0) in
//! Greycard's export, which takes any height and width that are multiples of 8 from 32, blanks the
//! picture under the hole and composites its answer over the picture. It runs on ONNX Runtime
//! only, never on Core ML, whose static shapes would send its free size to the CPU.
//!
//! Each separate hole is filled in a window cut round it at the photo's own pixels ([`window`]),
//! mirrored out to the model's multiple and cut back. A hole deeper than [`DEPTH`] is filled at the
//! scale that brings it there and taken back up ([`filled`]); a window over [`MAX`] a side is
//! filled in overlapped tiles blended across the overlap ([`tiled`]). An answer that changed the
//! picture outside the hole is refused ([`implausible`]). Pixels stay in float
//! (`li_raster::Frame`) from the caller's document to the patch.
//!
//! The window, depth, scale, tiles, padding and check are ported from Greycard's fill
//! (`crates/greycard-ai/src/fill.rs`, GPL-3.0-or-later, see `docs/PORTS.md`); the model is its
//! export (`tools/ai/lama_export.py`).
use anyhow::{Context, Result, bail, ensure};
use image::GrayImage;
use li_raster::{Filter, Frame};
use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard, TryLockError},
};

pub const MODEL_ID: &str = "big-lama-dynamic-fp32";
pub const MODEL: crate::ModelSpec = crate::ModelSpec {
    id: MODEL_ID,
    label: "LaMa · On-device",
    file: "big-lama-dynamic-fp32.onnx",
    companions: &[],
    bytes: 209_024_270,
    sha256: "5f39f5e80b91596fd50f3227858c97912dabc0ffbd4796f21ca688529abb8771",
    url: "https://huggingface.co/jessolmstead/greycard-lama/resolve/935b224346521b6202d45d482b82a04b30d9c92d/big-lama-dynamic-fp32.onnx",
    size: MAX,
    isnet: false,
    licence: "Apache-2.0 (Samsung Research big-LaMa; ONNX export by Greycard)",
    task: crate::Task::Inpaint,
    group: Some(crate::Group::Remove),
    about: "Repairs brushed areas from the surrounding texture and structure, at the photo's own pixels, on ONNX Runtime. No AI server needed; photos stay on this device.",
};

/// The longest side the model is asked at once: about 2 GB of a card's memory, 3.5 GB on the CPU.
pub const MAX: usize = 1024;
/// How far a pixel outside the hole may come back from what went in: the export composites the
/// picture back there exactly.
const OUTSIDE: f32 = 1e-3;
/// How far neighbouring tiles overlap, at the least.
const OVERLAP: usize = 64;
/// The context round a hole at the least, each side.
const MARGIN: usize = 32;
/// How deep into a hole, in the model's pixels, LaMa fills well: past it the answer goes to a dark
/// smear (Greycard's measurement on a sky and a shore).
const DEPTH: f32 = 64.0;
/// The model's sizes are multiples of this (three halvings).
const STEP: usize = 8;
/// The smallest side the export takes.
const SMALLEST: usize = 32;

pub(crate) type Rgb = Frame<[f32; 3]>;

type Cache = Option<(std::path::PathBuf, u64, Option<std::time::SystemTime>, Lama)>;
static CACHE: Mutex<Cache> = Mutex::new(None);

/// Release the cached session after model removal. An in-flight worker keeps its own Arc.
pub(crate) fn forget() {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = None;
    }
}

/// The network: NCHW RGB in 0..1 and the mask of one padded tile, its (height, width) → NCHW RGB.
type Infer = dyn Fn(&[f32], &[f32], (usize, usize), &dyn Fn() -> Result<()>) -> Result<Vec<f32>> + Send + Sync;

#[derive(Clone)]
pub struct Lama {
    infer: Arc<Infer>,
    /// One inference at a time per loaded model bounds memory on any host, even with simultaneous
    /// Develop and Compositing requests.
    lane: Arc<Mutex<()>>,
}

/// A window of the picture, in its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Lama {
    /// Open the export on ONNX Runtime, on its first provider other than Core ML that takes it.
    pub fn from_path(path: &Path) -> Result<Self> {
        let rt = crate::ort::runtime().context("AI Remove runs on ONNX Runtime")?;
        let session = crate::ort::Session::open_on(rt, path.to_owned(), MODEL_ID, &crate::ort::without_core_ml(rt.providers()))?;
        Ok(Self::with(move |image, mask, (h, w), check| {
            use crate::ort::{Data, Tensor};
            let shapes = [[1, 3, h, w], [1, 1, h, w]].map(|s| s.map(|d| d as i64));
            let inputs =
                [Tensor { name: "image", data: Data::F32(image), shape: &shapes[0] }, Tensor { name: "mask", data: Data::F32(mask), shape: &shapes[1] }];
            let out = session.run_named(&inputs, &[c"output"], &|| check().is_err());
            // a stopped run ends with the caller's own error
            check()?;
            let out = out?.pop().context("LaMa returned nothing")?;
            ensure!(out.shape == [1, 3, h, w], "Unexpected LaMa output shape: {:?}", out.shape);
            Ok(out.data)
        }))
    }

    fn with(infer: impl Fn(&[f32], &[f32], (usize, usize), &dyn Fn() -> Result<()>) -> Result<Vec<f32>> + Send + Sync + 'static) -> Self {
        Self { infer: Arc::new(infer), lane: Arc::default() }
    }

    /// Waits for this model's lane; the wait stays cancellable.
    fn lane(&self, check: &dyn Fn() -> Result<()>) -> Result<MutexGuard<'_, ()>> {
        loop {
            check()?;
            match self.lane.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(TryLockError::Poisoned(_)) => bail!("LaMa inference lock was poisoned"),
            }
        }
    }

    /// A complete repaired image on normalized encoded RGB: samples outside the coverage are
    /// unchanged and soft coverage blends once. Progress counts holes; cancellation publishes
    /// nothing.
    pub fn run_frame(&self, image: &Rgb, mask: &GrayImage, check: &dyn Fn() -> Result<()>, progress: &dyn Fn(usize, usize)) -> Result<Rgb> {
        self.run_impl(image, mask, check, progress, true)
    }

    /// Unblended patch pixels for the app's existing layer/patch alpha compositor, which applies
    /// soft coverage itself.
    pub fn run_patch_frame(&self, image: &Rgb, mask: &GrayImage, check: &dyn Fn() -> Result<()>, progress: &dyn Fn(usize, usize)) -> Result<Rgb> {
        self.run_impl(image, mask, check, progress, false)
    }

    fn run_impl(&self, image: &Rgb, mask: &GrayImage, check: &dyn Fn() -> Result<()>, progress: &dyn Fn(usize, usize), blend: bool) -> Result<Rgb> {
        repair(image, mask, check, progress, blend, |crop, hole, deep| self.fill_window(crop, hole, deep, check))
    }

    /// A hole's window filled, its hole `deep` deep ([`depth`]): taken down past [`DEPTH`] and in
    /// tiles past [`MAX`] ([`filled`]).
    pub(crate) fn fill_window(&self, crop: &Rgb, hole: &[f32], deep: f32, check: &dyn Fn() -> Result<()>) -> Result<Rgb> {
        filled(crop, hole, deep, MAX, |tile, part| self.fill(tile, part, check))
    }

    /// `image` with the pixels where `hole` is nonzero made up in one run of the model, no side
    /// over [`MAX`]: mirrored out to the model's size, the hole too, so nothing under the hole
    /// shows as known in the margin, and cut back. Values in 0 to 1 either way.
    fn fill(&self, image: &Rgb, hole: &[f32], check: &dyn Fn() -> Result<()>) -> Result<Rgb> {
        let (w, h) = image.dimensions();
        let (pw, ph) = (w.next_multiple_of(STEP).max(SMALLEST), h.next_multiple_of(STEP).max(SMALLEST));
        ensure!(w > 0 && h > 0 && pw <= MAX && ph <= MAX && hole.len() == w * h, "LaMa takes a side of 1 to {MAX}, not {w} × {h}");
        let n = pw * ph;
        let mut planes = vec![0.0f32; 3 * n];
        let mut mask = vec![0.0f32; n];
        for y in 0..ph {
            let sy = mirror(y, h);
            for x in 0..pw {
                let s = sy * w + mirror(x, w);
                let m = if hole[s] > 0.0 { 1.0 } else { 0.0 };
                let d = y * pw + x;
                mask[d] = m;
                for c in 0..3 {
                    planes[c * n + d] = image.data[s][c].clamp(0.0, 1.0) * (1.0 - m);
                }
            }
        }
        let out = {
            let _lane = self.lane(check)?;
            (self.infer)(&planes, &mask, (ph, pw), check)?
        };
        ensure!(out.len() == 3 * n, "LaMa returned {} values for a {pw} × {ph} tile", out.len());
        ensure!(out.iter().all(|v| v.is_finite()), "LaMa returned non-finite pixels");
        // Some exports answer in 0 to 255.
        let scale = if out.iter().copied().fold(0.0f32, f32::max) > 2.0 { 1.0 / 255.0 } else { 1.0 };
        let made = Frame::from_fn(w, h, |x, y| [0, 1, 2].map(|c| (out[c * n + y * pw + x] * scale).clamp(0.0, 1.0)));
        if let Some(why) = implausible(image, hole, &made) {
            bail!("LaMa's answer cannot be right: {why}");
        }
        Ok(made)
    }
}

/// `image` repaired where `mask` covers it: each separate hole ([`regions`]) filled by `fill` in a
/// window cut round it ([`window`]), given the window, its hole and how deep that is ([`depth`]),
/// and put back under the hole, by its coverage when `blend` and whole where it is nonzero when
/// not. Earlier holes' repairs are the context of later ones. Progress counts holes.
pub(crate) fn repair(
    image: &Rgb,
    mask: &GrayImage,
    check: &dyn Fn() -> Result<()>,
    progress: &dyn Fn(usize, usize),
    blend: bool,
    mut fill: impl FnMut(&Rgb, &[f32], f32) -> Result<Rgb>,
) -> Result<Rgb> {
    check()?;
    let (w, h) = image.dimensions();
    ensure!(
        w <= u32::MAX as usize && h <= u32::MAX as usize && (w as u32, h as u32) == mask.dimensions() && w > 0 && h > 0,
        "Image and mask sizes differ or are empty"
    );
    let regions = regions(mask, check)?;
    ensure!(!regions.is_empty(), "Paint over what you want to remove first.");
    let mut out = image.clone();
    for (index, region) in regions.iter().enumerate() {
        check()?;
        progress(index, regions.len());
        // Only this region's holes, so neighbouring windows cannot repair another region
        // twice. Earlier repairs provide context for later regions.
        let hole_in = |win: Window| -> Vec<f32> {
            (0..win.width * win.height)
                .map(|i| {
                    let (x, y) = ((win.x + i % win.width) as u32, (win.y + i / win.width) as u32);
                    let inside = (region[0]..region[2]).contains(&x) && (region[1]..region[3]).contains(&y) && mask.get_pixel(x, y)[0] > 0;
                    f32::from(u8::from(inside))
                })
                .collect()
        };
        let (x0, y0) = (region[0] as usize, region[1] as usize);
        let (x1, y1) = (region[2] as usize, region[3] as usize);
        // The hole's box with a pixel round it, so its known edge counts; the frame's edge does not.
        let (rx, ry) = (x0.saturating_sub(1), y0.saturating_sub(1));
        let ring = Window { x: rx, y: ry, width: (x1 + 1).min(w) - rx, height: (y1 + 1).min(h) - ry };
        let deep = depth(&hole_in(ring), ring.width, ring.height);
        let win = window(Window { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }, deep, w, h);
        let crop = out.crop(win.x, win.y, win.width, win.height);
        let patch = fill(&crop, &hole_in(win), deep)?;
        check()?;
        for y in region[1]..region[3] {
            check()?;
            for x in region[0]..region[2] {
                let coverage = mask.get_pixel(x, y)[0];
                let alpha = if !blend && coverage > 0 { 1.0 } else { coverage as f32 / 255.0 };
                if alpha > 0.0 {
                    let (x, y) = (x as usize, y as usize);
                    let src = image.get(x, y);
                    let made = patch.get(x - win.x, y - win.y);
                    out.set(x, y, [0, 1, 2].map(|c| src[c] * (1.0 - alpha) + made[c] * alpha));
                }
            }
        }
        progress(index + 1, regions.len());
    }
    check()?;
    Ok(out)
}

/// The window a hole whose bounding box is `hole` and whose [`depth`] is `depth` is filled in, in
/// a frame of `frame_width` × `frame_height`: the box with half its longer side again on every
/// side for context, but no more than twice the depth, so a long thin stroke is not filled with a
/// frame's worth round it; within the frame, its sides grown to multiples of 8 where it has room.
fn window(hole: Window, depth: f32, frame_width: usize, frame_height: usize) -> Window {
    let margin = (hole.width.max(hole.height) / 2).min((2.0 * depth).ceil() as usize).max(MARGIN);
    let (x, width) = span(hole.x, hole.width, margin, frame_width);
    let (y, height) = span(hole.y, hole.height, margin, frame_height);
    Window { x, y, width, height }
}

/// One axis of [`window`]: `start..start + len` grown by `margin` each side within `0..frame`,
/// then to a multiple of [`STEP`], to the far side first and then the near one.
fn span(start: usize, len: usize, margin: usize, frame: usize) -> (usize, usize) {
    let start = start.min(frame);
    let end = (start + len).min(frame);
    let mut a = start.saturating_sub(margin);
    let mut b = (end + margin).min(frame);
    let want = (b - a).next_multiple_of(STEP).min(frame);
    let grow = want - (b - a);
    let right = grow.min(frame - b);
    b += right;
    a -= grow - right;
    (a, b - a)
}

/// How deep the hole goes: the farthest any pixel where `hole` is nonzero lies from one where it
/// is zero, in pixels (a chamfer distance, within a few percent of the true one). Past the
/// window's edge counts as neither, so a hole at the frame's edge is as deep as its distance from
/// the known side.
fn depth(hole: &[f32], width: usize, height: usize) -> f32 {
    // Steps of 3 straight and 4 diagonal, a third of a pixel each.
    const FAR: u32 = u32::MAX / 2;
    let mut d: Vec<u32> = hole.iter().map(|&h| if h > 0.0 { FAR } else { 0 }).collect();
    let at = |d: &[u32], x: isize, y: isize| -> u32 {
        if x < 0 || y < 0 || x >= width as isize || y >= height as isize { FAR } else { d[y as usize * width + x as usize] }
    };
    for y in 0..height as isize {
        for x in 0..width as isize {
            let i = y as usize * width + x as usize;
            if d[i] == 0 {
                continue;
            }
            let best = (at(&d, x - 1, y) + 3).min(at(&d, x, y - 1) + 3).min(at(&d, x - 1, y - 1) + 4).min(at(&d, x + 1, y - 1) + 4);
            d[i] = d[i].min(best);
        }
    }
    for y in (0..height as isize).rev() {
        for x in (0..width as isize).rev() {
            let i = y as usize * width + x as usize;
            if d[i] == 0 {
                continue;
            }
            let best = (at(&d, x + 1, y) + 3).min(at(&d, x, y + 1) + 3).min(at(&d, x + 1, y + 1) + 4).min(at(&d, x - 1, y + 1) + 4);
            d[i] = d[i].min(best);
        }
    }
    // No known pixel at all: as deep as the window is long.
    if d.iter().any(|&v| v >= FAR) {
        return width.max(height) as f32;
    }
    d.iter().copied().max().unwrap_or(0) as f32 / 3.0
}

/// The scale a hole `depth` deep is filled at: the picture's own pixels to [`DEPTH`], less past it.
fn scale_for(depth: f32) -> f32 {
    if depth <= DEPTH { 1.0 } else { DEPTH / depth }
}

/// The hole taken down as a box filter takes the picture: a new pixel is in the hole when any
/// pixel it covers is, so thin strokes survive.
pub(crate) fn shrink_hole(hole: &[f32], w: usize, h: usize, width: usize, height: usize) -> Vec<f32> {
    let (sx, sy) = (w as f32 / width as f32, h as f32 / height as f32);
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        let (y0, y1) = cover(y, sy, h);
        for x in 0..width {
            let (x0, x1) = cover(x, sx, w);
            let any = (y0..y1).any(|yy| hole[yy * w + x0..yy * w + x1].iter().any(|&v| v > 0.0));
            out.push(if any { 1.0 } else { 0.0 });
        }
    }
    out
}

/// The source pixels new pixel `i` covers at `scale` source pixels a new one, at least one.
fn cover(i: usize, scale: f32, len: usize) -> (usize, usize) {
    let a = ((i as f32 * scale) as usize).min(len - 1);
    let b = (((i + 1) as f32 * scale).ceil() as usize).clamp(a + 1, len);
    (a, b)
}

/// `image` with the pixels where `hole` is nonzero made up by `run`: at the picture's own pixels
/// when the hole is no more than [`DEPTH`] deep, else taken down until it is, filled, and taken
/// back up under the hole alone, the rest of the window as it was. In tiles of no side over `max`
/// either way ([`tiled`]).
fn filled(image: &Rgb, hole: &[f32], depth: f32, max: usize, run: impl FnMut(&Rgb, &[f32]) -> Result<Rgb>) -> Result<Rgb> {
    let (w, h) = image.dimensions();
    ensure!(hole.len() == w * h, "a hole of {} for a window of {w} × {h}", hole.len());
    let scale = scale_for(depth);
    if scale >= 1.0 {
        return tiled(image, hole, max, run);
    }
    let (sw, sh) = (((w as f32 * scale).round() as usize).max(1), ((h as f32 * scale).round() as usize).max(1));
    let small = image.resize(sw, sh, Filter::Box);
    let back = tiled(&small, &shrink_hole(hole, w, h, sw, sh), max, run)?.resize(w, h, Filter::Bilinear);
    let mut out = image.clone();
    for (i, &m) in hole.iter().enumerate() {
        if m > 0.0 {
            out.data[i] = back.data[i];
        }
    }
    Ok(out)
}

/// The tiles along one axis of `len`: one when it fits in `max`, else as few as cover it with
/// [`OVERLAP`] between neighbours, each the same multiple of 8, spread evenly. `max` is a multiple
/// of 8.
fn spans(len: usize, max: usize) -> Vec<(usize, usize)> {
    if len <= max {
        return vec![(0, len)];
    }
    let n = (len - OVERLAP).div_ceil(max - OVERLAP);
    let size = (len + (n - 1) * OVERLAP).div_ceil(n).next_multiple_of(STEP).min(max);
    (0..n).map(|i| ((i * (len - size) + (n - 1) / 2) / (n - 1), size)).collect()
}

/// A tile's weight at `p` along one axis of `spans`, tile `i`: 1 in its own part, ramping across
/// each overlap so that neighbours' sum to 1.
fn ramp(spans: &[(usize, usize)], i: usize, p: usize) -> f32 {
    let (start, size) = spans[i];
    let end = start + size;
    let center = p as f32 + 0.5;
    let mut w = 1.0f32;
    if i > 0 {
        let prev_end = spans[i - 1].0 + spans[i - 1].1;
        if p < prev_end {
            w = w.min((center - start as f32) / (prev_end - start) as f32);
        }
    }
    if i + 1 < spans.len() {
        let next = spans[i + 1].0;
        if p >= next {
            w = w.min((end as f32 - center) / (end - next) as f32);
        }
    }
    w.clamp(0.0, 1.0)
}

/// `image` with the pixels where `hole` is nonzero made up by `run`, one tile of no side over
/// `max` at a time: each tile blended into the next across their overlap, and the part of an
/// overlap an earlier tile already holds the most of handed to the later one as known, so the two
/// continue each other. A tile with no hole in it is not run.
fn tiled(image: &Rgb, hole: &[f32], max: usize, mut run: impl FnMut(&Rgb, &[f32]) -> Result<Rgb>) -> Result<Rgb> {
    let (w, h) = image.dimensions();
    ensure!(hole.len() == w * h, "a hole of {} for a window of {w} × {h}", hole.len());
    let (xs, ys) = (spans(w, max), spans(h, max));
    if xs.len() == 1 && ys.len() == 1 {
        return run(image, hole);
    }
    let mut acc = vec![[0.0f32; 3]; w * h];
    let mut weight = vec![0.0f32; w * h];
    for (j, &(ty, th)) in ys.iter().enumerate() {
        for (i, &(tx, tw)) in xs.iter().enumerate() {
            let mut data = Vec::with_capacity(tw * th);
            let mut part = Vec::with_capacity(tw * th);
            for y in ty..ty + th {
                for x in tx..tx + tw {
                    let k = y * w + x;
                    if weight[k] >= 0.5 {
                        data.push(acc[k].map(|v| v / weight[k]));
                        part.push(0.0);
                    } else {
                        data.push(image.data[k]);
                        part.push(hole[k]);
                    }
                }
            }
            let input = Frame { width: tw, height: th, data };
            let out = if part.iter().any(|&v| v > 0.0) {
                let out = run(&input, &part)?;
                ensure!(out.dimensions() == (tw, th), "a tile of {tw} × {th} came back {} × {}", out.width, out.height);
                out
            } else {
                input
            };
            for y in 0..th {
                let wy = ramp(&ys, j, ty + y);
                for x in 0..tw {
                    let wt = wy * ramp(&xs, i, tx + x);
                    let k = (ty + y) * w + tx + x;
                    let o = out.data[y * tw + x];
                    for c in 0..3 {
                        acc[k][c] += wt * o[c];
                    }
                    weight[k] += wt;
                }
            }
        }
    }
    let data = acc.iter().zip(&weight).map(|(v, &wt)| if wt > 0.0 { v.map(|c| c / wt) } else { [0.0; 3] }).collect();
    Ok(Frame { width: w, height: h, data })
}

/// Why an answer `out` to `input` with `hole` cannot be right, if it cannot: a pixel outside the
/// hole that did not come back as it went in (both in 0 to 1). What the hole holds is not judged:
/// a fill may rightly be far lighter or darker than its surround (dust on a lamp).
pub(crate) fn implausible(input: &Rgb, hole: &[f32], out: &Rgb) -> Option<String> {
    for (i, _) in hole.iter().enumerate().filter(|(_, m)| **m <= 0.0) {
        for c in 0..3 {
            let (a, b) = (input.data[i][c].clamp(0.0, 1.0), out.data[i][c]);
            if (a - b).abs() > OUTSIDE {
                return Some(format!("the picture outside the hole came back changed ({a:.3} as {b:.3})"));
            }
        }
    }
    None
}

/// The index `i` of `0..len + pad` folded back into `0..len`, as a mirror at the far edge.
pub(crate) fn mirror(i: usize, len: usize) -> usize {
    if i < len {
        i
    } else if len < 2 {
        0
    } else {
        let period = 2 * (len - 1);
        let k = i % period;
        if k < len { k } else { period - k }
    }
}

type Region = [u32; 4];
fn bounds(mask: &GrayImage, r: Region) -> Option<Region> {
    let mut b = [r[2], r[3], r[0], r[1]];
    for y in r[1]..r[3] {
        for x in r[0]..r[2] {
            if mask.get_pixel(x, y)[0] > 0 {
                b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
            }
        }
    }
    (b[0] < b[2] && b[1] < b[3]).then_some(b)
}
fn regions(mask: &GrayImage, check: &dyn Fn() -> Result<()>) -> Result<Vec<Region>> {
    let Some(b) = bounds(mask, [0, 0, mask.width(), mask.height()]) else { return Ok(vec![]) };
    let mut pending = vec![b];
    let mut done = vec![];
    while let Some(r) = pending.pop() {
        check()?;
        let mut split = None;
        // Empty bands separate holes while keeping each connected shape coherent. Stop
        // subdividing at 32 regions, retaining every remaining hole in a larger window.
        if done.len() + pending.len() < 31 {
            for axis in 0..2 {
                let mut start = None;
                for a in r[axis]..r[axis + 2] {
                    let used = (r[1 - axis]..r[3 - axis]).any(|b| if axis == 0 { mask.get_pixel(a, b)[0] > 0 } else { mask.get_pixel(b, a)[0] > 0 });
                    if used {
                        if let Some(s) = start.take()
                            && a - s >= 64
                        {
                            split = Some((axis, s, a));
                            break;
                        }
                    } else {
                        start.get_or_insert(a);
                    }
                }
                if split.is_some() {
                    break;
                }
            }
        }
        if let Some((axis, a, b)) = split {
            let mut left = r;
            left[axis + 2] = a;
            let mut right = r;
            right[axis] = b;
            pending.extend([left, right].into_iter().filter_map(|r| bounds(mask, r)));
        } else {
            done.push(r);
        }
    }
    done.sort_by_key(|r| (r[1], r[0]));
    Ok(done)
}

/// Verified cache invalidates when download/removal/replacement changes the file stamp.
pub fn shared(spec: &crate::ModelSpec, dir: &Path, check: &dyn Fn() -> Result<()>) -> Result<Lama> {
    check()?;
    ensure!(spec.task == crate::Task::Inpaint, "AI Remove needs an inpainting model");
    let path = crate::model_path(dir, spec);
    let meta = std::fs::metadata(&path).context("Download AI Remove in Preferences › AI › On-device Tools first.")?;
    ensure!(crate::bundle_bytes(dir, spec, true).is_some(), "LaMa model size or SHA-256 mismatch. Download AI Remove again.");
    let mut slot = CACHE.lock().map_err(|_| anyhow::anyhow!("LaMa cache lock was poisoned"))?;
    check()?;
    if let Some((p, len, modified, model)) = &*slot
        && *p == path
        && *len == meta.len()
        && *modified == meta.modified().ok()
    {
        return Ok(model.clone());
    }
    let model = Lama::from_path(&path)?;
    check()?;
    *slot = Some((path, meta.len(), meta.modified().ok(), model.clone()));
    Ok(model)
}

#[cfg(test)]
mod tests;
