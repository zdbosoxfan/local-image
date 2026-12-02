//! Sky: where the picture's sky is, and nothing at all where it has none. A mask on a frame with
//! no sky is worse than no mask, so the first rule is the gate, and every later stage only
//! narrows what the gate let through.
//!
//! Ported from Greycard's `crates/greycard-ai/src/sky.rs` (GPL-3.0-or-later, Jess Olmstead; see
//! `docs/PORTS.md`). The stages:
//!
//! 1. **The prior** ([`labeled`]): EoMT-S (COCO panoptic) labels every pixel among COCO's 133
//!    classes. A query is kept at a class probability of 0.5, each pixel goes to the kept query
//!    with the highest class times mask probability, and the soft sky map is the sky-weighted sum
//!    over the queries. Sky is only what a *sure* query (0.98 or more) says: a kept sky query the
//!    model is less sure of labels its pixels [`DOUBT`].
//! 2. **The gate** ([`gate`]): a sure sky query, a core that survives an erosion, enough of the
//!    frame labelled sky, and that sky touching the top or a side of the frame.
//! 3. **The outline** ([`seeds`], [`outline`]): SAM 2.1 seeded with up to eight points over the
//!    confident sky and eight negatives over the confident not-sky, the union clipped to the
//!    prior's sky grown a little. Without SAM, the prior's own labels.
//! 4. **The edge** ([`refine`]): the colour-line matte (`li_matte::color_line`), or the outline
//!    feathered by the guided filter where it has nothing to go on.

use anyhow::{Result, ensure};
use li_matte::RgbImage;
use li_matte::color_line::{self, Hold, Prior, SKY_CLASS, UNLABELED, dilate, erode, resampled};
use rayon::prelude::*;

use crate::landscape::Part;
use crate::sam::Prompt;

/// The model's square.
pub const SIZE: usize = 640;
/// Its queries: each a class and a mask.
pub const QUERIES: usize = 200;
/// COCO panoptic's 133 classes and "no object", last.
pub const CLASSES: usize = 134;
/// The side of each query's mask logits, a quarter of the square.
pub const MASK_SIDE: usize = 160;
/// A pixel a kept sky query claims that the model is not sure of: not sky, and not a class sky
/// shows through either.
pub const DOUBT: u8 = 254;
/// The model's input and its two outputs.
pub const INPUT: &str = "pixel_values";
pub const OUTPUTS: [&std::ffi::CStr; 2] = [c"class_queries_logits", c"masks_queries_logits"];

// Sky and landscape: EoMT-S (Kerssies et al.), COCO panoptic at a fixed 640, Greycard's ONNX
// export of the published weights (DINOv2 backbone, Apache-2.0). Values from Greycard's
// `crates/greycard-ai/src/registry.rs` (`SKY`).
pub(crate) const MODEL: crate::ModelSpec = crate::ModelSpec {
    id: "eomt-s-coco-panoptic-640",
    label: "EoMT-S",
    file: "eomt-s-coco-640.onnx",
    companions: &[],
    bytes: 96_025_182,
    sha256: "805ed0fb363784811a7f3979335c2c64a7d40f91ae943326f79a56ff477f372d",
    url: "https://huggingface.co/jessolmstead/greycard-sky/resolve/c30732066a8e738b971a458906af01ca02174728/eomt-s-coco-640.onnx",
    size: SIZE,
    isnet: false,
    licence: "MIT (EoMT, Mobile Perception Systems Lab at TU/e; DINOv2 backbone Apache-2.0, Meta; ONNX export by Greycard)",
    task: crate::Task::Scene,
    group: Some(crate::Group::Sky),
    about: "Labels everything in a photo to find the sky, water, foliage, mountains and buildings, and makes no mask where the photo has none. With SAM 2.1 installed it traces the sky's outline too. Under a second with a GPU, about two seconds on the CPU.",
};

/// The long side the labels are made at: the mask logits are 160 across the square, so finer
/// buys nothing but time.
const WORK: usize = 1024;
/// The preview's long side the distances below were set at: they scale with the preview.
const REFERENCE: f32 = 2048.0;
/// The class probability a query needs to be kept.
const KEEP: f32 = 0.5;
/// Sky the prior is sure of: a seed's ground.
const CONFIDENT: f32 = 0.8;
/// The gate's core: how much of the frame the soft map over `CONFIDENT` must cover once eroded.
const MIN_CORE: f32 = 0.0025;
/// The class probability a sky query needs for its pixels to be sky.
pub const SURE: f32 = 0.98;
/// Not-sky the prior is sure of: a negative seed's ground.
const NOT_SKY: f32 = 0.1;
/// The gate: the smallest share of the frame labelled sky.
const MIN_AREA: f32 = 0.005;
/// The gate: the core's erosion, and the reach of "touching the frame's edge", as shares of the
/// long side.
const CORE_EROSION: f32 = 0.01;
/// The seeds' erosion and the clip's growth, in pixels at 2048.
const SEED_EROSION: f32 = 20.0;
const CLIP_GROWTH: f32 = 12.0;
/// Seeds of each sign, at most.
const MAX_SEEDS: usize = 8;

/// ImageNet's mean and deviation, which EoMT and SAM 2.1 were trained with.
pub(crate) const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
pub(crate) const STD: [f32; 3] = [0.229, 0.224, 0.225];

/// The model's two answers for one picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Logits {
    /// `QUERIES` × `CLASSES`.
    pub class: Vec<f32>,
    /// `QUERIES` × `MASK_SIDE` × `MASK_SIDE`, over the padded square.
    pub masks: Vec<f32>,
}

impl Logits {
    /// The logits when they have the model's shape and every one is finite: a GPU out of memory
    /// answers with NaNs, which are not a sky.
    pub fn checked(class: Vec<f32>, masks: Vec<f32>) -> Result<Self> {
        ensure!(class.len() == QUERIES * CLASSES, "the scene model gave {} class logits", class.len());
        ensure!(masks.len() == QUERIES * MASK_SIDE * MASK_SIDE, "the scene model gave {} mask logits", masks.len());
        ensure!(class.iter().chain(&masks).all(|v| v.is_finite()), "the scene model's logits are not finite");
        Ok(Self { class, masks })
    }
}

/// A picture made ready for the model: resized to `SIZE` on its long side, padded with black on
/// the right or at the bottom, normalised.
pub struct Letterbox {
    /// `3 × SIZE × SIZE`, channels planar.
    pub planes: Vec<f32>,
    /// The picture's part of the square.
    pub width: usize,
    pub height: usize,
}

/// `rgb` (`w` × `h`, 0–255) as the model wants it: antialiased bilinear, as the published
/// processor's.
pub fn letterbox(rgb: &[[f32; 3]], w: usize, h: usize) -> Letterbox {
    let long = w.max(h).max(1);
    let scale = SIZE as f64 / long as f64;
    let width = ((w as f64 * scale).round() as usize).clamp(1, SIZE);
    let height = ((h as f64 * scale).round() as usize).clamp(1, SIZE);
    let resized = resize_triangle(rgb, w, h, width, height);
    let mut planes = vec![0.0f32; 3 * SIZE * SIZE];
    for c in 0..3 {
        let plane = &mut planes[c * SIZE * SIZE..(c + 1) * SIZE * SIZE];
        plane.fill(-MEAN[c] / STD[c]);
        for y in 0..height {
            for x in 0..width {
                plane[y * SIZE + x] = (resized[y * width + x][c] / 255.0 - MEAN[c]) / STD[c];
            }
        }
    }
    Letterbox { planes, width, height }
}

/// `src` (`w` × `h`) resized to `nw` × `nh` by a triangle filter as wide as the scale when
/// shrinking, rows then columns.
fn resize_triangle(src: &[[f32; 3]], w: usize, h: usize, nw: usize, nh: usize) -> Vec<[f32; 3]> {
    let taps = |from: usize, to: usize| -> Vec<(usize, Vec<f32>)> {
        let scale = from as f32 / to as f32;
        let support = scale.max(1.0);
        (0..to)
            .map(|o| {
                let center = (o as f32 + 0.5) * scale;
                let lo = (center - support).floor().max(0.0) as usize;
                let hi = ((center + support).ceil() as usize).min(from);
                let mut weights: Vec<f32> = (lo..hi).map(|i| (1.0 - ((i as f32 + 0.5 - center) / support).abs()).max(0.0)).collect();
                let sum: f32 = weights.iter().sum();
                if sum <= 0.0 {
                    return ((center as usize).min(from - 1), vec![1.0]);
                }
                weights.iter_mut().for_each(|v| *v /= sum);
                (lo, weights)
            })
            .collect()
    };
    let (xt, yt) = (taps(w, nw), taps(h, nh));
    let mut rows = vec![[0.0f32; 3]; h * nw];
    rows.par_chunks_mut(nw).enumerate().for_each(|(y, out)| {
        for (o, (lo, weights)) in out.iter_mut().zip(&xt) {
            for (k, wt) in weights.iter().enumerate() {
                let p = src[y * w + lo + k];
                (0..3).for_each(|c| o[c] += p[c] * wt);
            }
        }
    });
    let mut out = vec![[0.0f32; 3]; nh * nw];
    out.par_chunks_mut(nw).enumerate().for_each(|(y, line)| {
        let (lo, weights) = &yt[y];
        for (k, wt) in weights.iter().enumerate() {
            for (o, p) in line.iter_mut().zip(&rows[(lo + k) * nw..(lo + k + 1) * nw]) {
                (0..3).for_each(|c| o[c] += p[c] * wt);
            }
        }
    });
    out
}

/// Everything one labelling pass says of a picture: the sky's prior at the picture's size, and,
/// at the size the labels were made at, what the landscape's parts read from the same pass.
#[derive(Debug, Clone, PartialEq)]
pub struct Labeled {
    pub prior: Prior,
    /// The size the maps below are at: `WORK` on the long side, or the picture's own.
    pub work: (usize, usize),
    /// Each pixel's winning kept query's class probability, 0 where no kept query claims it.
    pub win: Vec<f32>,
    /// One soft map a landscape part, in [`Part::ALL`]'s order, over the kept queries.
    pub parts: Vec<Vec<f32>>,
}

/// The labelling rule, made at `WORK` on the long side and brought to `width` × `height` (the
/// soft maps bilinearly, the labels to the nearest), from the model's answer for a picture that
/// took `content` of the square.
pub fn labeled(logits: &Logits, content: (usize, usize), width: usize, height: usize) -> Labeled {
    let long = width.max(height).max(1);
    let s = (WORK as f64 / long as f64).min(1.0);
    let ww = ((width as f64 * s).round() as usize).max(1);
    let wh = ((height as f64 * s).round() as usize).max(1);
    let queries = queries(&logits.class);
    let sure = queries.iter().filter(|q| q.kept && (q.label == SKY_CLASS || q.label == DOUBT)).map(|q| q.best).fold(0.0f32, f32::max);
    let at = label_at(logits, &queries, content, ww, wh);
    let (sky, sky_kept, labels) = if (ww, wh) == (width, height) {
        (at.sky, at.sky_kept, at.labels)
    } else {
        (resampled(&at.sky, ww, wh, width, height), resampled(&at.sky_kept, ww, wh, width, height), nearest(&at.labels, ww, wh, width, height))
    };
    Labeled { prior: Prior { width, height, sky, sky_kept, labels, sure }, work: (ww, wh), win: at.win, parts: at.parts }
}

/// Each query's class probabilities without "no object", best class, and whether it is kept.
struct Query {
    sky: f32,
    any: f32,
    best: f32,
    label: u8,
    kept: bool,
    /// Its class is sky and the model is sure of it.
    sure_sky: bool,
    /// The landscape part its class is in, when it is kept and in one, and its probability of
    /// that part (the part's classes summed).
    part: Option<(usize, f32)>,
}

fn queries(class: &[f32]) -> Vec<Query> {
    class
        .as_chunks::<CLASSES>()
        .0
        .iter()
        .map(|logits| {
            let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let exp: Vec<f32> = logits.iter().map(|l| (l - max).exp()).collect();
            let total: f32 = exp.iter().sum();
            let p: Vec<f32> = exp[..CLASSES - 1].iter().map(|e| e / total).collect();
            let (label, best) = p.iter().enumerate().fold((0, f32::NEG_INFINITY), |(bi, bv), (i, &v)| if v > bv { (i, v) } else { (bi, bv) });
            let label = label as u8;
            let kept = best >= KEEP;
            let sure_sky = kept && label == SKY_CLASS && best >= SURE;
            let part = Part::ALL
                .iter()
                .position(|g| g.classes().contains(&label))
                .filter(|_| kept)
                .map(|g| (g, Part::ALL[g].classes().iter().map(|&c| p[c as usize]).sum()));
            Query {
                part,
                sky: p[SKY_CLASS as usize],
                any: p.iter().sum(),
                best,
                // A sky the model is not sure of is a doubt, not sky.
                label: if label == SKY_CLASS && !sure_sky { DOUBT } else { label },
                kept,
                sure_sky,
            }
        })
        .collect()
}

/// What one labelling pass makes, at the size it was made at.
#[derive(Default)]
struct At {
    sky: Vec<f32>,
    sky_kept: Vec<f32>,
    labels: Vec<u8>,
    win: Vec<f32>,
    parts: Vec<Vec<f32>>,
}

/// The labelling rule at `w` × `h`: each query's mask logits cropped to the picture's part of
/// the square, bilinearly resized (half-pixel centres), then the sigmoid.
fn label_at(logits: &Logits, queries: &[Query], content: (usize, usize), w: usize, h: usize) -> At {
    let n_parts = Part::ALL.len();
    let side = MASK_SIDE as f32 / SIZE as f32;
    let mw = ((content.0 as f32 * side).round() as usize).clamp(1, MASK_SIDE);
    let mh = ((content.1 as f32 * side).round() as usize).clamp(1, MASK_SIDE);
    let axis = |from: usize, to: usize| -> Vec<(usize, usize, f32)> {
        let s = from as f32 / to as f32;
        (0..to)
            .map(|o| {
                let f = ((o as f32 + 0.5) * s - 0.5).max(0.0);
                let a = (f as usize).min(from - 1);
                (a, (a + 1).min(from - 1), f - a as f32)
            })
            .collect()
    };
    let (xs, ys) = (axis(mw, w), axis(mh, h));
    let rows: Vec<At> = (0..h)
        .into_par_iter()
        .map(|y| {
            let (y0, y1, ty) = ys[y];
            let (mut num, mut den, mut den_kept) = (vec![0.0f32; w], vec![0.0f32; w], vec![0.0f32; w]);
            let mut part_num = vec![vec![0.0f32; w]; n_parts];
            let (mut best, mut win_m, mut win_q) = (vec![f32::NEG_INFINITY; w], vec![0.0f32; w], vec![usize::MAX; w]);
            for (q, query) in queries.iter().enumerate() {
                let plane = &logits.masks[q * MASK_SIDE * MASK_SIDE..(q + 1) * MASK_SIDE * MASK_SIDE];
                let (r0, r1) = (&plane[y0 * MASK_SIDE..(y0 + 1) * MASK_SIDE], &plane[y1 * MASK_SIDE..(y1 + 1) * MASK_SIDE]);
                for (x, &(x0, x1, tx)) in xs.iter().enumerate() {
                    let top = r0[x0] + (r0[x1] - r0[x0]) * tx;
                    let bottom = r1[x0] + (r1[x1] - r1[x0]) * tx;
                    let m = crate::sigmoid(top + (bottom - top) * ty);
                    if query.sure_sky {
                        num[x] += query.sky * m;
                    }
                    den[x] += query.any * m;
                    if query.kept {
                        den_kept[x] += query.any * m;
                        if let Some((g, p)) = query.part {
                            part_num[g][x] += p * m;
                        }
                        if query.best * m > best[x] {
                            (best[x], win_m[x], win_q[x]) = (query.best * m, m, q);
                        }
                    }
                }
            }
            let over = |n: &[f32], d: &[f32]| -> Vec<f32> { n.iter().zip(d).map(|(a, b)| (a / b.max(1e-6)).clamp(0.0, 1.0)).collect() };
            let claimed = |x: usize| win_m[x] >= 0.5;
            At {
                sky: over(&num, &den),
                sky_kept: over(&num, &den_kept),
                parts: part_num.iter().map(|g| over(g, &den_kept)).collect(),
                labels: (0..w).map(|x| if claimed(x) { queries[win_q[x]].label } else { UNLABELED }).collect(),
                win: (0..w).map(|x| if claimed(x) { queries[win_q[x]].best } else { 0.0 }).collect(),
            }
        })
        .collect();
    let mut at = At { parts: vec![Vec::with_capacity(w * h); n_parts], ..Default::default() };
    for row in rows {
        at.sky.extend(row.sky);
        at.sky_kept.extend(row.sky_kept);
        at.labels.extend(row.labels);
        at.win.extend(row.win);
        at.parts.iter_mut().zip(row.parts).for_each(|(o, g)| o.extend(g));
    }
    at
}

pub(crate) fn nearest<T: Copy>(labels: &[T], w: usize, h: usize, nw: usize, nh: usize) -> Vec<T> {
    (0..nh).flat_map(|y| (0..nw).map(move |x| labels[((y * h) / nh).min(h - 1) * w + ((x * w) / nw).min(w - 1)])).collect()
}

/// The long side, and the factor distances set at 2048 scale by here.
fn scale(prior: &Prior) -> (usize, f32) {
    let long = prior.width.max(prior.height);
    (long, long as f32 / REFERENCE)
}

/// Why the gate found no sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoSky {
    /// The model is not sure of its sky query: its class probability.
    Unsure(f32),
    /// Too little the prior is sure is sky survives the erosion: the share that did.
    NoCore(f32),
    /// Less than half a percent of the frame is labelled sky: the share it was.
    TooSmall(f32),
    /// The sky touches neither the top nor a side of the frame.
    AwayFromEdges,
}

impl std::fmt::Display for NoSky {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoSky::Unsure(p) if *p <= 0.0 => write!(f, "the model calls nothing sky"),
            NoSky::Unsure(p) => write!(f, "the model is only {:.1}% sure of its sky", p * 100.0),
            NoSky::NoCore(core) => write!(f, "too little the model is sure is sky ({:.2}% of the frame)", core * 100.0),
            NoSky::TooSmall(area) => write!(f, "only {:.2}% labelled sky", area * 100.0),
            NoSky::AwayFromEdges => write!(f, "the sky touches no edge of the frame"),
        }
    }
}

/// The gate: whether the prior has a sky worth a mask.
pub fn gate(prior: &Prior) -> std::result::Result<(), NoSky> {
    let (w, h) = (prior.width, prior.height);
    let (long, _) = scale(prior);
    let r = ((CORE_EROSION * long as f32).round() as usize).max(1);
    if prior.sure < SURE {
        return Err(NoSky::Unsure(prior.sure));
    }
    let confident: Vec<bool> = prior.sky_kept.iter().enumerate().map(|(i, &p)| p > CONFIDENT && prior.is_sky(i)).collect();
    let core = erode(&confident, w, h, r).iter().filter(|&&v| v).count() as f32 / (w * h).max(1) as f32;
    if core < MIN_CORE {
        return Err(NoSky::NoCore(core));
    }
    let area = prior.sky_area();
    if area < MIN_AREA {
        return Err(NoSky::TooSmall(area));
    }
    let touches = (0..h).any(|y| (0..w).any(|x| prior.is_sky(y * w + x) && (y < r || x < r || x + r >= w)));
    if !touches {
        return Err(NoSky::AwayFromEdges);
    }
    Ok(())
}

/// SAM's seeds, as fractions of the preview: (0, 0) top left.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seeds {
    pub positive: Vec<[f32; 2]>,
    pub negative: Vec<[f32; 2]>,
}

/// Up to eight points spread over the confident sky and eight over the confident not-sky, each
/// ground eroded by 20 px at 2048 so a seed is never on an edge.
pub fn seeds(prior: &Prior) -> Seeds {
    let (w, h) = (prior.width, prior.height);
    let r = ((SEED_EROSION * scale(prior).1).round() as usize).max(1);
    let sky: Vec<bool> = prior.sky.iter().map(|&p| p > CONFIDENT).collect();
    let not: Vec<bool> = prior.sky.iter().map(|&p| p < NOT_SKY).collect();
    Seeds { positive: spread(&erode(&sky, w, h, r), w, h, MAX_SEEDS), negative: spread(&erode(&not, w, h, r), w, h, MAX_SEEDS) }
}

/// Up to `n` points over `mask`: a 6 × 6 grid, a cell taking part when a fifth of it is in the
/// mask, its point the mask pixel nearest the mask's middle in that cell; then the cells chosen
/// fullest first, then farthest from those chosen. No dice: the same picture, the same mask.
fn spread(mask: &[bool], w: usize, h: usize, n: usize) -> Vec<[f32; 2]> {
    const GRID: usize = 6;
    let mut count = [0usize; GRID * GRID];
    let mut sum = [[0.0f64; 2]; GRID * GRID];
    for (i, _) in mask.iter().enumerate().filter(|(_, m)| **m) {
        let (x, y) = (i % w, i / w);
        let c = (y * GRID / h) * GRID + x * GRID / w;
        count[c] += 1;
        sum[c][0] += x as f64;
        sum[c][1] += y as f64;
    }
    let cell_area = (w as f64 / GRID as f64) * (h as f64 / GRID as f64);
    let mut candidates: Vec<(usize, [f32; 2])> = Vec::new();
    for c in (0..GRID * GRID).filter(|&c| count[c] as f64 > 0.2 * cell_area) {
        let (mx, my) = (sum[c][0] / count[c] as f64, sum[c][1] / count[c] as f64);
        let (cy, cx) = (c / GRID, c % GRID);
        let mut best = (f64::INFINITY, 0usize, 0usize);
        for y in cy * h / GRID..((cy + 1) * h / GRID).min(h) {
            for x in (cx * w / GRID..((cx + 1) * w / GRID).min(w)).filter(|&x| mask[y * w + x]) {
                let d = (x as f64 - mx).powi(2) + (y as f64 - my).powi(2);
                if d < best.0 {
                    best = (d, x, y);
                }
            }
        }
        candidates.push((count[c], [(best.1 as f32 + 0.5) / w as f32, (best.2 as f32 + 0.5) / h as f32]));
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort_by_key(|c| std::cmp::Reverse(c.0));
    let aspect = h as f32 / w as f32;
    let dist = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot((a[1] - b[1]) * aspect);
    let mut chosen = vec![candidates.remove(0).1];
    while chosen.len() < n && !candidates.is_empty() {
        let (i, _) = candidates
            .iter()
            .enumerate()
            .map(|(i, (_, p))| (i, chosen.iter().map(|&q| dist(*p, q)).fold(f32::INFINITY, f32::min)))
            .fold((0, f32::NEG_INFINITY), |acc, v| if v.1 > acc.1 { v } else { acc });
        chosen.push(candidates.remove(i).1);
    }
    chosen
}

/// SAM for the outline: the prompts in, its mask (0–1) at the preview's size out.
pub type Decode<'a> = dyn FnMut(&[Prompt]) -> Result<Vec<f32>> + 'a;

/// The sky's outline, one or nothing at the prior's size: one decode per positive seed with
/// every negative, the union clipped to the prior's sky grown by 12 px at 2048. `picks` are a
/// person's own points, positive or not, in the preview's fractions: each positive one decodes
/// too and is not clipped (it is theirs to ask), and each negative joins every decode. No
/// positive seed, or nothing left after the clip, and the prior's own labels are the outline.
/// Call it only once the gate has passed.
pub fn outline(prior: &Prior, seeds: &Seeds, picks: &[([f32; 2], bool)], decode: &mut Decode) -> Result<Vec<f32>> {
    let (w, h) = (prior.width, prior.height);
    let negatives: Vec<Prompt> =
        seeds.negative.iter().copied().chain(picks.iter().filter(|p| !p.1).map(|p| p.0)).map(|p| Prompt::Point { x: p[0], y: p[1], positive: false }).collect();
    let (mut seeded, mut picked) = (vec![false; w * h], vec![false; w * h]);
    let positives = seeds.positive.iter().map(|&p| (p, false)).chain(picks.iter().filter(|p| p.1).map(|p| (p.0, true)));
    for (p, theirs) in positives {
        let mut prompts = vec![Prompt::Point { x: p[0], y: p[1], positive: true }];
        prompts.extend(negatives.iter().copied());
        let into = if theirs { &mut picked } else { &mut seeded };
        into.iter_mut().zip(decode(&prompts)?).for_each(|(o, v)| *o |= v > 0.5);
    }
    let r = ((CLIP_GROWTH * scale(prior).1).round() as usize).max(1);
    let clip = dilate(&prior.sky.iter().map(|&p| p > 0.5).collect::<Vec<_>>(), w, h, r);
    let mut out: Vec<bool> = seeded.iter().zip(&clip).map(|(a, b)| *a && *b).collect();
    if !out.iter().any(|&v| v) {
        out = prior.labeled_sky().iter().map(|&v| v > 0.5).collect();
    }
    Ok(out.iter().zip(&picked).map(|(o, p)| if *o || *p { 1.0 } else { 0.0 }).collect())
}

/// What the edge stage sees of the frame: the preview the models saw (sRGB, 0–255) and the
/// frame's own linear picture at its full size.
pub struct Frame<'a> {
    pub preview: &'a [[f32; 3]],
    pub linear: &'a RgbImage<'a>,
}

/// The outline brought to the preview's edges by the guided filter (radius a 256th of the
/// preview's width, ε 1e-3, the preview's luma as the guide): it feathers the outline and does
/// not move it. The matte's fallback, and Mountain's and Building's edge.
pub fn feathered(outline: &[f32], prior: &Prior, frame: &Frame) -> Vec<f32> {
    let (w, h) = (prior.width, prior.height);
    let luma: Vec<f32> = frame.preview.iter().map(|p| (0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]) / 255.0).collect();
    li_matte::matting::guided_filter_gray(&luma, outline, w, h, (w / 256).max(2), 1e-3).into_iter().map(|v| v.clamp(0.0, 1.0)).collect()
}

/// The edge of an outline (one or nothing at the prior's size) as the matte, `size` (width,
/// height): the colour-line matte where it has something to go on, else the outline feathered.
/// Near one of `negatives` (a person's negative picks, in the preview's fractions) the matte
/// never makes sky of what the outline left out.
pub fn refine(outline: &[f32], prior: &Prior, frame: &Frame, negatives: &[[f32; 2]], hold: Hold, size: (usize, usize)) -> Vec<f32> {
    color_line::color_line(outline, prior, frame.linear, negatives, hold, size.0, size.1)
        .unwrap_or_else(|| resampled(&feathered(outline, prior, frame), prior.width, prior.height, size.0, size.1))
}

/// Stages 2 to 4 on a prior already made: the gate, the outline from `decode` (called only once
/// the gate has passed, so a frame with no sky never pays for SAM; without it, or if it fails,
/// the prior's own labels), then the edge as a matte of `size`. `Err(why)` when there is no sky.
/// `picks` (see [`outline`]): a positive one needs SAM and adds nothing without it; a negative one
/// holds in the matte either way. On a frame the gate refuses, picks add nothing.
pub fn find(
    prior: &Prior,
    frame: &Frame,
    picks: &[([f32; 2], bool)],
    decode: Option<&mut Decode>,
    size: (usize, usize),
) -> std::result::Result<Vec<f32>, NoSky> {
    gate(prior)?;
    let mask = match decode {
        Some(decode) => outline(prior, &seeds(prior), picks, decode).unwrap_or_else(|e| {
            log::warn!("Sky: SAM 2.1 failed ({e:#}); the scene labels are the outline");
            prior.labeled_sky()
        }),
        None => prior.labeled_sky(),
    };
    let negatives: Vec<[f32; 2]> = picks.iter().filter(|p| !p.1).map(|p| p.0).collect();
    Ok(refine(&mask, prior, frame, &negatives, Hold::Sure, size))
}

#[cfg(test)]
mod tests;
