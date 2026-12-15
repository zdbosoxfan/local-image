//! Small parts of people by crop cascade: the iris, the lips and the teeth are too small for the
//! model's 1008 square over a whole photo, so they are asked of crops at the photo's own
//! resolution: the face of the person asked for, or every face on the photo, the eyes (or the
//! mouth) in a crop of each face, the part in a crop of each eye (or the mouth). Each crop's mask
//! is refined against the crop's luma and handed back with its place ([`Piece`]); [`draw`] puts
//! pieces into one raster.
//!
//! Ported from Greycard's `crates/greycard-ai/src/sam3.rs` (GPL-3.0-or-later, see
//! `docs/PORTS.md`): the routes, the crop rule ([`square`]), the eyes split into their parts
//! ([`components`]), faces found twice kept once ([`distinct`]), the refine of each crop and
//! [`draw`]. Local deviation: the crops come from one rendering of the photo the caller makes,
//! not the editor's full-resolution regions; no encodings are kept between calls.

use anyhow::Result;
use li_matte::color_line::resampled;

use super::people::FACE;
use super::{CUT, Instance, MASK};

/// How a part's phrase is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The photo encoded once, the phrase decoded, the instances over the cut united.
    Whole,
    /// Faces on the photo; `eyes` in a 1.3 × crop of each face, split into its parts; the
    /// phrase in a 2.5 × crop of each eye.
    Eye,
    /// Faces on the photo; the best `mouth` in a 1.3 × crop of each face; the phrase in a
    /// 1.8 × crop of it.
    Mouth,
}

/// How `phrase` is asked: the iris by eye crops, the lips and the teeth by mouth crops, the
/// rest of the whole photo.
pub fn route(phrase: &str) -> Route {
    match phrase {
        "iris of the eye" => Route::Eye,
        "lips" | "teeth" => Route::Mouth,
        _ => Route::Whole,
    }
}

/// The phrases the routes ask for themselves.
const EYES: &str = "eyes";
const MOUTH: &str = "mouth";

/// The crop rules, from Greycard's trial: (scale, least side in pixels).
const FACE_CROP: (f32, f32) = (1.3, 256.0);
const EYE_CROP: (f32, f32) = (2.5, 96.0);
const MOUTH_CROP: (f32, f32) = (1.8, 96.0);

/// A rectangle of the photo's pixels: `x0..x1` by `y0..y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Rect {
    pub fn width(&self) -> usize {
        self.x1 - self.x0
    }
    pub fn height(&self) -> usize {
        self.y1 - self.y0
    }
    /// A box in fractions of this rectangle, in the photo's pixels.
    fn place(&self, b: [f32; 4]) -> [f32; 4] {
        let (w, h) = (self.width() as f32, self.height() as f32);
        [self.x0 as f32 + b[0] * w, self.y0 as f32 + b[1] * h, self.x0 as f32 + b[2] * w, self.y0 as f32 + b[3] * h]
    }
}

/// The crop rule: a square about `bbox` (in the photo's pixels, x0 y0 x1 y1), `scale` times its
/// longer side and at least `min_side`, no larger than the photo, moved inside it. Rounds as
/// Python does, half to even.
pub fn square(bbox: [f32; 4], scale: f32, size: (usize, usize), min_side: f32) -> Rect {
    let [x0, y0, x1, y1] = bbox.map(f64::from);
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let side = f64::from(min_side).max(f64::from(scale) * (x1 - x0).max(y1 - y0)).min(size.0 as f64).min(size.1 as f64);
    let left = (cx - side / 2.0).max(0.0).min(size.0 as f64 - side).round_ties_even() as usize;
    let top = (cy - side / 2.0).max(0.0).min(size.1 as f64 - side).round_ties_even() as usize;
    let s = side as usize;
    Rect { x0: left, y0: top, x1: (left + s).min(size.0), y1: (top + s).min(size.1) }
}

/// The connected parts of a `w × h` mask over `cut` (four-connected, numbered in the order a
/// raster scan meets them), each boxed in the mask's cells, `[x0, y0, x1, y1)`; a part under three
/// cells across is dropped. "eyes" comes back as one instance over both eyes; this splits it.
pub fn components(mask: &[f32], w: usize, h: usize, cut: f32) -> Vec<[usize; 4]> {
    let on: Vec<bool> = mask.iter().map(|&v| v > cut).collect();
    let mut seen = vec![false; w * h];
    let (mut out, mut stack) = (Vec::new(), Vec::new());
    for start in 0..w * h {
        if !on[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let mut b = [usize::MAX, usize::MAX, 0, 0];
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
            let neighbours = [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)];
            for j in neighbours.into_iter().flatten() {
                if on[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        if b[2] - b[0] >= 3 {
            out.push(b);
        }
    }
    out
}

/// Two face boxes overlapping by more than this (intersection over union) are one face found twice.
pub(super) const SAME_FACE: f32 = 0.5;

/// `instances`, best first, without any that overlaps a better one kept by more than
/// `SAME_FACE`: a face found twice would be cropped twice.
pub(super) fn distinct(mut instances: Vec<Instance>) -> Vec<Instance> {
    instances.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Instance> = Vec::with_capacity(instances.len());
    for i in instances {
        if kept.iter().all(|k| iou(k.bbox, i.bbox) <= SAME_FACE) {
            kept.push(i);
        }
    }
    kept
}

/// Two boxes' intersection over their union.
pub(super) fn iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let inter = w * h;
    let area = |r: [f32; 4]| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    let union = area(a) + area(b) - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

/// A mask over `rect` of the photo, at the crop's own resolution (`w × h`, 0–1).
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub rect: Rect,
    pub w: usize,
    pub h: usize,
    pub mask: Vec<f32>,
}

/// `pieces` of a photo of `size` (pixels) drawn into a raster of `raster` (width, height), the
/// most where they overlap, nothing outside them. Each raster pixel is its piece averaged over the
/// whole pixel, counting the part outside the piece as nought, so a pixel the piece's edge halves
/// gets half: n × n bilinear samples spread over the pixel (n up to eight a side where the piece
/// is finer than the raster).
pub fn draw(pieces: &[Piece], size: (usize, usize), raster: (usize, usize)) -> Vec<f32> {
    let (rw, rh) = raster;
    let mut out = vec![0.0f32; rw * rh];
    let (sx, sy) = (size.0 as f32 / rw as f32, size.1 as f32 / rh as f32);
    for p in pieces {
        let r = p.rect;
        if r.width() == 0 || r.height() == 0 || p.w == 0 || p.h == 0 {
            continue;
        }
        let (mx, my) = (p.w as f32 / r.width() as f32, p.h as f32 / r.height() as f32);
        let n = ((sx * mx).max(sy * my).ceil() as usize).clamp(1, 8);
        let (x0, y0) = ((r.x0 as f32 / sx).floor() as usize, (r.y0 as f32 / sy).floor() as usize);
        let (x1, y1) = (((r.x1 as f32 / sx).ceil() as usize).min(rw), ((r.y1 as f32 / sy).ceil() as usize).min(rh));
        for y in y0..y1 {
            for x in x0..x1 {
                let mut sum = 0.0;
                for j in 0..n {
                    let py = (y as f32 + (j as f32 + 0.5) / n as f32) * sy;
                    if py < r.y0 as f32 || py >= r.y1 as f32 {
                        continue;
                    }
                    for i in 0..n {
                        let px = (x as f32 + (i as f32 + 0.5) / n as f32) * sx;
                        if px < r.x0 as f32 || px >= r.x1 as f32 {
                            continue;
                        }
                        sum += sample(p, (px - r.x0 as f32) * mx - 0.5, (py - r.y0 as f32) * my - 0.5);
                    }
                }
                let o = &mut out[y * rw + x];
                *o = o.max(sum / (n * n) as f32);
            }
        }
    }
    out
}

/// `p`'s mask at (fx, fy) in its pixel centres' coordinates, bilinearly, held to its edge.
fn sample(p: &Piece, fx: f32, fy: f32) -> f32 {
    let at = |x: usize, y: usize| p.mask[y * p.w + x];
    let (fx, fy) = (fx.clamp(0.0, (p.w - 1) as f32), fy.clamp(0.0, (p.h - 1) as f32));
    let (x0, y0) = (fx as usize, fy as usize);
    let (x1, y1) = ((x0 + 1).min(p.w - 1), (y0 + 1).min(p.h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * tx;
    let bottom = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * tx;
    top + (bottom - top) * ty
}

/// What the routes need of the model: SAM 3, or a stand-in in a test. Pictures are 8-bit RGB.
pub(super) trait Segment {
    type Encoding;
    fn encode(&self, rgb: &[u8], w: usize, h: usize) -> Result<Self::Encoding>;
    /// Every query for `phrase`, best first.
    fn decode(&self, encoding: &Self::Encoding, phrase: &str) -> Result<Vec<Instance>>;
}

/// The photo the routes crop from: 8-bit RGB at `size`.
pub(super) struct Picture<'a> {
    pub rgb: &'a [u8],
    pub size: (usize, usize),
}

impl Picture<'_> {
    fn whole(&self) -> Rect {
        Rect { x0: 0, y0: 0, x1: self.size.0, y1: self.size.1 }
    }

    /// The pixels of `r`.
    fn crop(&self, r: Rect) -> Vec<u8> {
        let mut out = Vec::with_capacity(r.width() * r.height() * 3);
        for y in r.y0..r.y1 {
            out.extend_from_slice(&self.rgb[(y * self.size.0 + r.x0) * 3..(y * self.size.0 + r.x1) * 3]);
        }
        out
    }
}

/// The instances over the cut as one `MASK`² map: the most of their sigmoids at each cell.
fn union(instances: &[Instance]) -> Vec<f32> {
    let mut out = vec![0.0f32; MASK * MASK];
    for i in instances.iter().filter(|i| i.score > CUT) {
        out.iter_mut().zip(&i.mask).for_each(|(o, v)| *o = o.max(*v));
    }
    out
}

/// `phrase`, asked by `route` (an eye or mouth route) of the face `who` (a box in fractions of
/// the photo) or of everyone on `picture`: the masks, each over its place. Faces found twice are
/// cropped once.
pub(super) fn find<S: Segment>(sam: &S, picture: &Picture, route: Route, phrase: &str, who: Option<[f32; 4]>) -> Result<Vec<Piece>> {
    let (w, h) = picture.size;
    let faces = match who {
        Some(face) => vec![face],
        None => distinct(sam.decode(&sam.encode(picture.rgb, w, h)?, FACE)?.into_iter().filter(|i| i.score > CUT).collect()).iter().map(|f| f.bbox).collect(),
    };
    let all = picture.whole();
    let mut pieces = Vec::new();
    for face in faces {
        let fcrop = square(all.place(face), FACE_CROP.0, picture.size, FACE_CROP.1);
        let encoded = sam.encode(&picture.crop(fcrop), fcrop.width(), fcrop.height())?;
        let parts: Vec<([f32; 4], (f32, f32))> = match route {
            Route::Eye => {
                let merged = union(&sam.decode(&encoded, EYES)?);
                // A face has two eyes: the two largest parts, left to right.
                let mut parts = components(&merged, MASK, MASK, CUT);
                parts.sort_by_key(|b| std::cmp::Reverse((b[2] - b[0]) * (b[3] - b[1])));
                parts.truncate(2);
                parts.sort_by_key(|b| b[0]);
                parts.into_iter().map(|b| (fcrop.place(b.map(|v| v as f32 / MASK as f32)), EYE_CROP)).collect()
            }
            Route::Mouth => sam.decode(&encoded, MOUTH)?.iter().find(|m| m.score > CUT).map(|m| (fcrop.place(m.bbox), MOUTH_CROP)).into_iter().collect(),
            Route::Whole => Vec::new(),
        };
        for (bbox, (scale, least)) in parts {
            if let Some(piece) = crop_piece(sam, picture, square(bbox, scale, picture.size, least), phrase)? {
                pieces.push(piece);
            }
        }
    }
    Ok(pieces)
}

/// The phrase on one crop, refined at the crop's resolution against its own luma: radius a 128th
/// of its side (at least 2), ε 1e-3, which keeps the catchlight in an iris. `None` where nothing
/// is over the cut.
fn crop_piece<S: Segment>(sam: &S, picture: &Picture, rect: Rect, phrase: &str) -> Result<Option<Piece>> {
    let (w, h) = (rect.width(), rect.height());
    if w == 0 || h == 0 {
        return Ok(None);
    }
    let crop = picture.crop(rect);
    let found = sam.decode(&sam.encode(&crop, w, h)?, phrase)?;
    if !found.iter().any(|i| i.score > CUT) {
        return Ok(None);
    }
    let luma: Vec<f32> =
        crop.as_chunks::<3>().0.iter().map(|p| (0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2])) / 255.0).collect();
    let mask = resampled(&union(&found), MASK, MASK, w, h);
    let radius = (w.max(h) / 128).max(2);
    let refined = li_matte::matting::guided_filter_gray(&luma, &mask, w, h, radius, 1e-3).into_iter().map(|v| v.clamp(0.0, 1.0)).collect();
    Ok(Some(Piece { rect, w, h, mask: refined }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_follows_the_trials_crop_rule() {
        // A 40 × 20 box, 2.5 ×: a square of 100 about its centre.
        assert_eq!(square([100.0, 200.0, 140.0, 220.0], 2.5, (1000, 800), 96.0), Rect { x0: 70, y0: 160, x1: 170, y1: 260 });
        // The least side wins over a small box.
        let r = square([500.0, 500.0, 510.0, 504.0], 2.5, (1000, 800), 96.0);
        assert_eq!((r.width(), r.height(), r.x0, r.y0), (96, 96, 457, 454));
        // Held inside the photo at a corner.
        assert_eq!(square([0.0, 780.0, 30.0, 800.0], 4.0, (1000, 800), 96.0), Rect { x0: 0, y0: 680, x1: 120, y1: 800 });
        // No larger than the photo's shorter side.
        let r = square([0.0, 0.0, 1000.0, 800.0], 1.3, (1000, 800), 256.0);
        assert_eq!((r.width(), r.height(), r.x0, r.y0), (800, 800, 100, 0));
        // Python rounds a half to even: 12.5 to 12, 13.5 to 14.
        let r = square([37.5, 38.5, 62.5, 63.5], 1.0, (200, 200), 25.0);
        assert_eq!((r.x0, r.y0), (38, 38));
        let r = square([24.5, 25.5, 49.5, 50.5], 1.0, (200, 200), 25.0);
        assert_eq!((r.x0, r.y0), (24, 26));
    }

    fn mask_of(w: usize, h: usize, on: impl Fn(usize, usize) -> bool) -> Vec<f32> {
        (0..w * h).map(|i| if on(i % w, i / w) { 0.9 } else { 0.1 }).collect()
    }

    #[test]
    fn components_split_the_eyes_and_drop_specks() {
        let m = mask_of(40, 20, |x, y| {
            // Two eyes, a speck two cells across, and a diagonal pair that is two parts under
            // four-connectivity.
            ((5..12).contains(&x) && (8..12).contains(&y))
                || ((25..33).contains(&x) && (7..12).contains(&y))
                || ((18..20).contains(&x) && (2..6).contains(&y))
                || (x == 36 && y == 15)
                || (x == 37 && y == 16)
        });
        assert_eq!(components(&m, 40, 20, 0.5), vec![[25, 7, 33, 12], [5, 8, 12, 12]]);
        // Joined by a bridge, they are one part.
        let m = mask_of(40, 20, |x, y| {
            ((5..12).contains(&x) && (8..12).contains(&y)) || ((25..33).contains(&x) && (7..12).contains(&y)) || ((12..25).contains(&x) && y == 9)
        });
        assert_eq!(components(&m, 40, 20, 0.5), vec![[5, 7, 33, 12]]);
        assert!(components(&mask_of(10, 10, |_, _| false), 10, 10, 0.5).is_empty());
    }

    #[test]
    fn draw_places_each_piece_and_takes_the_most() {
        // A photo of 400 × 200 drawn into 100 × 50: a piece over (40..80, 20..60) all ones, and
        // one over the whole photo at a quarter, its own resolution coarser.
        let piece = |rect: Rect, w: usize, h: usize, v: f32| Piece { rect, w, h, mask: vec![v; w * h] };
        let pieces = [piece(Rect { x0: 40, y0: 20, x1: 80, y1: 60 }, 160, 160, 1.0), piece(Rect { x0: 0, y0: 0, x1: 400, y1: 200 }, 20, 10, 0.25)];
        let r = draw(&pieces, (400, 200), (100, 50));
        assert_eq!(r.len(), 5000);
        assert_eq!((r[10 * 100 + 15], r[5 * 100 + 10]), (1.0, 1.0));
        assert!((r[14 * 100 + 19] - 1.0).abs() < 1e-6);
        assert_eq!((r[30 * 100 + 50], r[4 * 100 + 9]), (0.25, 0.25));
        // A piece's edge mid-pixel covers that pixel by half.
        let r = draw(&[piece(Rect { x0: 42, y0: 0, x1: 400, y1: 200 }, 358, 200, 1.0)], (400, 200), (100, 50));
        assert!((r[10 * 100 + 10] - 0.5).abs() < 1e-6, "{}", r[1010]);
        assert_eq!((r[10 * 100 + 9], r[10 * 100 + 11]), (0.0, 1.0));
    }

    /// A stand-in for SAM 3 on a synthetic photo: a picture is encoded as its own size and the
    /// photo-space rectangle it was cut from (found by its corner pixel), and each phrase is found
    /// where the photo has it, as boxes in fractions of the picture.
    struct Fake {
        /// Phrase, and its boxes in the photo's pixels.
        things: Vec<(&'static str, [f32; 4])>,
        size: (usize, usize),
        encodes: std::cell::Cell<usize>,
    }

    impl Segment for Fake {
        type Encoding = Rect;
        fn encode(&self, rgb: &[u8], w: usize, h: usize) -> Result<Rect> {
            self.encodes.set(self.encodes.get() + 1);
            // the corner pixel holds its place: x / 4 in red, y / 4 in green
            let (x0, y0) = (usize::from(rgb[0]) * 4, usize::from(rgb[1]) * 4);
            Ok(Rect { x0, y0, x1: (x0 + w).min(self.size.0), y1: (y0 + h).min(self.size.1) })
        }
        fn decode(&self, at: &Rect, phrase: &str) -> Result<Vec<Instance>> {
            let (w, h) = (at.width() as f32, at.height() as f32);
            Ok(self
                .things
                .iter()
                .filter(|(p, b)| *p == phrase && b[0] >= at.x0 as f32 && b[2] <= at.x1 as f32 && b[1] >= at.y0 as f32 && b[3] <= at.y1 as f32)
                .map(|(_, b)| {
                    let bbox = [(b[0] - at.x0 as f32) / w, (b[1] - at.y0 as f32) / h, (b[2] - at.x0 as f32) / w, (b[3] - at.y0 as f32) / h];
                    let cell = |v: f32| (v * MASK as f32) as usize;
                    let mask = (0..MASK * MASK)
                        .map(|i| {
                            let (x, y) = (i % MASK, i / MASK);
                            if (cell(bbox[0])..cell(bbox[2])).contains(&x) && (cell(bbox[1])..cell(bbox[3])).contains(&y) { 0.95 } else { 0.0 }
                        })
                        .collect();
                    Instance { score: 0.9, bbox, mask }
                })
                .collect())
        }
    }

    /// A photo whose every pixel holds its own place, a quarter scale, in red and green.
    fn photo(w: usize, h: usize) -> Vec<u8> {
        (0..w * h).flat_map(|i| [((i % w) / 4) as u8, ((i / w) / 4) as u8, 128]).collect()
    }

    #[test]
    fn small_parts_are_found_in_crops_of_each_face() {
        let size = (1000, 800);
        let rgb = photo(size.0, size.1);
        let fake = Fake {
            things: vec![
                ("face", [200.0, 200.0, 300.0, 330.0]),
                // the same face found twice: cropped once
                ("face", [202.0, 201.0, 300.0, 332.0]),
                ("face", [700.0, 300.0, 790.0, 420.0]),
                // the eyes come back as two instances, united and then split
                ("eyes", [215.0, 240.0, 235.0, 255.0]),
                ("eyes", [265.0, 240.0, 285.0, 255.0]),
                ("iris of the eye", [222.0, 244.0, 228.0, 250.0]),
                ("iris of the eye", [272.0, 244.0, 278.0, 250.0]),
                ("mouth", [230.0, 295.0, 270.0, 310.0]),
                ("lips", [232.0, 296.0, 268.0, 309.0]),
            ],
            size,
            encodes: std::cell::Cell::new(0),
        };
        let picture = Picture { rgb: &rgb, size };
        let lips = find(&fake, &picture, Route::Mouth, "lips", None).unwrap();
        assert_eq!(lips.len(), 1, "one mouth, on the face that has one");
        let r = lips[0].rect;
        assert!(r.x0 <= 232 && r.x1 >= 268 && r.y0 <= 296 && r.y1 >= 309 && r.width() == r.height(), "{r:?}");
        let raster = draw(&lips, size, size);
        assert!(raster[302 * 1000 + 250] > 0.5 && raster[400 * 1000 + 250] < 0.01, "the lips and nothing else");
        assert_eq!(fake.encodes.get(), 1 + 2 + 1, "the photo, two faces, one mouth");
        // the eyes split in two: one crop for each, each finding its own iris
        let irises = find(&fake, &picture, Route::Eye, "iris of the eye", None).unwrap();
        assert_eq!(irises.len(), 2);
        assert!(irises[0].rect.x0 < irises[1].rect.x0, "left to right");
        let raster = draw(&irises, size, size);
        assert!(raster[247 * 1000 + 225] > 0.5 && raster[247 * 1000 + 275] > 0.5 && raster[247 * 1000 + 250] < 0.01);
        // one person asked for: their face alone is cropped, the photo not searched for faces
        fake.encodes.set(0);
        assert!(find(&fake, &picture, Route::Mouth, "lips", Some([0.7, 0.375, 0.79, 0.525])).unwrap().is_empty(), "the second face has no mouth");
        assert_eq!(find(&fake, &picture, Route::Eye, "iris of the eye", Some([0.2, 0.25, 0.3, 0.4125])).unwrap().len(), 2);
        assert_eq!(fake.encodes.get(), 1 + 1 + 2, "a face, the second face and two eyes");
        // nobody on the photo: nothing
        let empty = Fake { things: vec![], size, encodes: std::cell::Cell::new(0) };
        assert!(find(&empty, &picture, Route::Eye, "iris of the eye", None).unwrap().is_empty());
    }

    #[test]
    fn routes_follow_the_part() {
        assert_eq!([route("iris of the eye"), route("lips"), route("teeth"), route("hair")], [Route::Eye, Route::Mouth, Route::Mouth, Route::Whole]);
    }
}
