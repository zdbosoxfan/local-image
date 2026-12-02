//! People told apart: a person is a face paired with the `person` instance that holds it
//! ([`people`]), known by a [`Signature`] of colours (clothes, hair and skin in three bands down
//! the body) and the face's size, never by the face itself. A part asked of one person is kept to
//! them ([`kept`]). Colours cannot tell people apart in a group, so [`choose`] decides alone only on
//! the photo the shape was made on and on a photo of one person; elsewhere it asks, with a guess.
//!
//! Ported from Greycard's `crates/greycard-ai/src/sam3.rs` (`people`, `pair`, `person_mask`,
//! `split`, `near_face`, the whole route's person, the signature and the match) and
//! `crates/greycard-engine/src/ai/parts.rs` (`at_face`, `picked`, `settle`, `decided`, `taken`,
//! `same_person`), GPL-3.0-or-later, see `docs/PORTS.md`. Local deviations: every mask is SAM 3's
//! own grid ([`MASK`] square over the photo stretched to the model's square), so nothing is
//! resampled between grids; a Whole person keeps SAM 3's edge (Greycard's fill of unsure holes,
//! its hardening and Subject's edge are not ported, as the part masks of everyone take none of
//! them here); the photo is never turned under the model, so no turns.

use super::crops::iou;
use super::{CUT, Instance, MASK};

/// The phrases the people are found by.
pub(super) const FACE: &str = "face";
pub(super) const PERSON: &str = "person";

/// One person on a photo: a face over the cut, and the `person` instance that holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    /// The face's box, in fractions of the photo (x0, y0, x1, y1).
    pub face: [f32; 4],
    pub score: f32,
    /// Their mask, `MASK` square over the photo, a sigmoid; `None` for a face no body went with.
    pub body: Option<Vec<f32>>,
    pub signature: Signature,
    /// The face's centre, in units of the photo's width both ways.
    pub at: [f32; 2],
}

/// `mask` (`MASK` square) at (fx, fy) in its cell centres' coordinates, bilinearly, held to its
/// edge.
fn sample(mask: &[f32], fx: f32, fy: f32) -> f32 {
    let m = (MASK - 1) as f32;
    let (fx, fy) = (fx.clamp(0.0, m), fy.clamp(0.0, m));
    let (x0, y0) = (fx as usize, fy as usize);
    let (x1, y1) = ((x0 + 1).min(MASK - 1), (y0 + 1).min(MASK - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: usize, y: usize| mask[y * MASK + x];
    let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * tx;
    let bottom = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * tx;
    top + (bottom - top) * ty
}

/// `mask` at a point in fractions of the photo.
fn value_at(mask: &[f32], [x, y]: [f32; 2]) -> f32 {
    sample(mask, x * MASK as f32 - 0.5, y * MASK as f32 - 0.5)
}

fn center(b: [f32; 4]) -> [f32; 2] {
    [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]
}

/// A box (fractions) as a `MASK` square mask: one inside, nought out.
pub(super) fn box_mask(b: [f32; 4]) -> Vec<f32> {
    let inside = |v: usize, lo: f32, hi: f32| {
        let f = (v as f32 + 0.5) / MASK as f32;
        f >= lo && f < hi
    };
    (0..MASK * MASK).map(|i| if inside(i % MASK, b[0], b[2]) && inside(i / MASK, b[1], b[3]) { 1.0 } else { 0.0 }).collect()
}

/// The people on a photo (`rgb`, `w × h`) from its faces (over the cut, each once, best first)
/// and its `person` instances over the cut: every face is a person, so a photo of two faces is
/// never taken for a photo of one. Each face goes with the body [`pair`] gives it; a face no body
/// is left for is measured from its face box alone: a head band and no other, which no signature
/// can be compared with, so the match asks about them.
pub(super) fn people(faces: &[Instance], bodies: &[&Instance], rgb: &[u8], (w, h): (usize, usize)) -> Vec<Person> {
    let pairs = pair(&faces.iter().map(|f| f.bbox).collect::<Vec<_>>(), bodies);
    let aspect = h as f32 / w.max(1) as f32;
    faces
        .iter()
        .zip(pairs)
        .map(|(face, body)| {
            let c = center(face.bbox);
            let body = body.map(|b| bodies[b].mask.clone());
            let signature = signature(rgb, (w, h), body.as_deref().unwrap_or(&box_mask(face.bbox)), face.bbox);
            Person { face: face.bbox, score: face.score, body, signature, at: [c[0], c[1] * aspect] }
        })
        .collect()
}

/// Two masks' values at a face's centre this close are a tie, which the smaller box wins: a
/// sigmoid saturates, and an adult holding a baby can be as sure of the baby's face as the baby's
/// own mask is.
const TIE: f32 = 0.01;

/// Which body each face goes with, faces best first: of the bodies whose mask is over the cut at
/// the face's centre that no better face took, the highest there, or among those within `TIE` of
/// it the one with the smallest box. `None` where no body holds the face or every one that does
/// is taken.
fn pair(faces: &[[f32; 4]], bodies: &[&Instance]) -> Vec<Option<usize>> {
    let area = |b: usize| {
        let [x0, y0, x1, y1] = bodies[b].bbox;
        (x1 - x0) * (y1 - y0)
    };
    let mut taken = vec![false; bodies.len()];
    faces
        .iter()
        .map(|&f| {
            let mut holds: Vec<(usize, f32)> =
                (0..bodies.len()).filter(|&b| !taken[b]).map(|b| (b, value_at(&bodies[b].mask, center(f)))).filter(|&(_, v)| v > CUT).collect();
            holds.sort_by(|a, b| b.1.total_cmp(&a.1));
            let top = holds.first()?.1;
            let pick = holds.iter().take_while(|&&(_, v)| v >= top - TIE).map(|&(b, _)| b).min_by(|&a, &b| area(a).total_cmp(&area(b)))?;
            taken[pick] = true;
            Some(pick)
        })
        .collect()
}

// --- A part kept to one person --------------------------------------------------------------

/// What `found` (the instances `phrase` found) selects of `who` alone, as a `MASK` square map:
/// - the `person` phrase: their whole self ([`person_mask`]);
/// - with a body of their own that holds no other face: whole instances, each to the body that
///   holds most of it, within three cells of their body (where two people overlap, a neighbour's
///   top inside this body's outline is the neighbour's);
/// - else (a face no body went with, or a body SAM merged over two people): whole instances near
///   their face ([`near_face`]).
///
/// `faces` are every face on the photo, `bodies` the `person` instances over the cut, `everyone`
/// the people [`people`] made of them, `who` among them.
pub(super) fn kept(phrase: &str, found: &[Instance], faces: &[Instance], bodies: &[&Instance], everyone: &[Person], who: &Person) -> Vec<f32> {
    if phrase == PERSON {
        return person_mask(found, faces, who);
    }
    let boxes = || faces.iter().map(|f| f.bbox);
    match &who.body {
        Some(own) if holds(own, boxes()) <= 1 => {
            let others: Vec<&Vec<f32>> = everyone
                .iter()
                .filter(|p| p.face != who.face)
                .filter_map(|p| p.body.as_ref())
                .filter(|b| mask_iou(b, own) <= super::crops::SAME_FACE)
                .collect();
            let kept: Vec<&Instance> = found
                .iter()
                .filter(|i| i.score > CUT)
                .filter(|i| {
                    let mine = overlap(&i.mask, own);
                    mine > 0 && others.iter().all(|o| overlap(&i.mask, o) <= mine)
                })
                .collect();
            let near = dilate(&own.iter().map(|&v| v > CUT).collect::<Vec<_>>(), MASK, MASK, 3);
            let mut mask = union(kept.into_iter());
            mask.iter_mut().zip(near).filter(|(_, n)| !n).for_each(|(m, _)| *m = 0.0);
            mask
        }
        _ => union(near_face(found, who.face, bodies).into_iter()),
    }
}

/// The most of `instances`' sigmoids at each cell.
fn union<'a>(instances: impl Iterator<Item = &'a Instance>) -> Vec<f32> {
    let mut out = vec![0.0f32; MASK * MASK];
    for i in instances {
        out.iter_mut().zip(&i.mask).for_each(|(o, v)| *o = o.max(*v));
    }
    out
}

/// A whole person, of `found` (the `person` instances) and `faces` (every face on the photo):
/// their own body, the instance paired with their face, where it holds no other face; else the
/// instance over the cut that holds their face and no other; else, where SAM merged them with
/// someone into one instance, their share of it ([`split`]); and for a face no instance holds,
/// their face.
fn person_mask(found: &[Instance], faces: &[Instance], who: &Person) -> Vec<f32> {
    let boxes = || faces.iter().map(|f| f.bbox);
    let at = |m: &[f32]| value_at(m, center(who.face));
    if let Some(body) = &who.body
        && holds(body, boxes()) <= 1
    {
        return body.clone();
    }
    let holding: Vec<&Instance> = found.iter().filter(|i| i.score > CUT && at(&i.mask) > CUT).collect();
    if let Some(alone) = holding.iter().filter(|i| holds(&i.mask, boxes()) <= 1).max_by(|a, b| at(&a.mask).total_cmp(&at(&b.mask))) {
        return alone.mask.clone();
    }
    let merged = who.body.as_ref().or_else(|| holding.iter().max_by(|a, b| at(&a.mask).total_cmp(&at(&b.mask))).map(|i| &i.mask));
    if let Some(merged) = merged {
        let held: Vec<[f32; 4]> = boxes().filter(|&f| holds(merged, [f].into_iter()) > 0).collect();
        return split(merged, &held, who.face);
    }
    // No instance holds the face: the face as the model found it.
    faces
        .iter()
        .max_by(|a, b| iou(a.bbox, who.face).total_cmp(&iou(b.bbox, who.face)))
        .filter(|f| iou(f.bbox, who.face) > super::crops::SAME_FACE)
        .map_or_else(|| box_mask(who.face), |f| f.mask.clone())
}

/// `face`'s share of an instance SAM merged over the faces `held` (boxes, fractions; `face` among
/// them): each cell goes to the face nearest it, across in face widths and down in a quarter of
/// face heights, so a body's share runs down from its own face rather than across to a
/// neighbour's, and a nearer, larger face claims more.
fn split(merged: &[f32], held: &[[f32; 4]], face: [f32; 4]) -> Vec<f32> {
    let near = |f: [f32; 4], x: f32, y: f32| {
        let [cx, cy] = center(f);
        let (fw, fh) = ((f[2] - f[0]).max(1e-3), (f[3] - f[1]).max(1e-3));
        ((x - cx) / fw).hypot(0.25 * (y - cy) / fh)
    };
    let mut out = merged.to_vec();
    for (i, v) in out.iter_mut().enumerate() {
        let (x, y) = (((i % MASK) as f32 + 0.5) / MASK as f32, ((i / MASK) as f32 + 0.5) / MASK as f32);
        let mine = near(face, x, y);
        if held.iter().any(|&f| f != face && near(f, x, y) < mine) {
            *v = 0.0;
        }
    }
    out
}

/// Two masks' cells over the cut: their intersection over their union.
fn mask_iou(a: &[f32], b: &[f32]) -> f32 {
    let both = overlap(a, b);
    let on = |m: &[f32]| m.iter().filter(|&&v| v > CUT).count();
    let either = on(a) + on(b) - both;
    if either > 0 { both as f32 / either as f32 } else { 0.0 }
}

/// How many cells two masks are both over the cut in.
fn overlap(a: &[f32], b: &[f32]) -> usize {
    a.iter().zip(b).filter(|&(&x, &y)| x > CUT && y > CUT).count()
}

/// How many of `faces` (boxes, fractions) have their centre inside `body`, over the cut.
fn holds(body: &[f32], faces: impl Iterator<Item = [f32; 4]>) -> usize {
    faces.filter(|&f| value_at(body, center(f)) > CUT).count()
}

/// A binary dilation by a square of radius `r` cells.
fn dilate(on: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    let mut rows = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
            rows[y * w + x] = on[y * w + a..=y * w + b].iter().any(|&v| v);
        }
    }
    let mut out = vec![false; w * h];
    for y in 0..h {
        let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
        for x in 0..w {
            out[y * w + x] = (a..=b).any(|yy| rows[yy * w + x]);
        }
    }
    out
}

/// The instances over the cut that belong to a face no body went with, whole: those whose mask
/// reaches into the region a body under that face would fill (the signature's extent: from a
/// quarter face height above the face to seven below, three face widths across), and does not
/// reach further into someone else's body (`bodies`, less any that holds this face) than into it.
/// Cut to a box instead, a top would be a collar and long hair would stop at the jaw.
fn near_face<'a>(instances: &'a [Instance], face: [f32; 4], bodies: &[&Instance]) -> Vec<&'a Instance> {
    let (fw, fh) = (face[2] - face[0], face[3] - face[1]);
    let cx = (face[0] + face[2]) / 2.0;
    let region = box_mask([cx - 1.5 * fw, face[1] + BANDS[0].0 * fh, cx + 1.5 * fw, face[1] + BANDS[2].1 * fh]);
    // A body that holds this face is not someone else's: it is the one SAM merged over them.
    let others: Vec<&[f32]> = bodies.iter().map(|b| b.mask.as_slice()).filter(|m| value_at(m, center(face)) <= CUT).collect();
    instances
        .iter()
        .filter(|i| i.score > CUT)
        .filter(|i| {
            let mine = overlap(&i.mask, &region);
            mine > 0 && others.iter().all(|o| overlap(&i.mask, o) <= mine)
        })
        .collect()
}

// --- The signature and the match --------------------------------------------------------------

/// What a [`Signature`]'s values are, stored with them by name so another kind (a face embedding,
/// say) can take over without a change of format. A kind this build does not know is kept as it
/// came and never compared, so the match asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureKind {
    /// Colours in three bands down the body and the face's size ([`signature`]): per band the
    /// CIELAB mean's three, the deviation's three and the fill, then the size; 22 values.
    Colors1,
    Unknown(String),
}

impl SignatureKind {
    pub fn name(&self) -> &str {
        match self {
            SignatureKind::Colors1 => "colors-1",
            SignatureKind::Unknown(name) => name,
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "colors-1" => SignatureKind::Colors1,
            other => SignatureKind::Unknown(other.to_string()),
        }
    }

    /// How many values a signature of this kind has, if this build knows the kind.
    pub fn count(&self) -> Option<usize> {
        match self {
            SignatureKind::Colors1 => Some(3 * 7 + 1),
            SignatureKind::Unknown(_) => None,
        }
    }
}

/// One band of a person: the mean and standard deviation of CIELAB over their pixels in it, and
/// the share of the band's rows, across the person's own width in it, that is theirs. A band with
/// too little of the person in it is all zeros and left out of a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Band {
    pub mean: [f32; 3],
    pub std: [f32; 3],
    pub fill: f32,
}

impl Band {
    pub fn is_there(&self) -> bool {
        self.fill > 0.0
    }
}

/// A person as something to know them by again: a kind and its values. Nothing in it is a face.
#[derive(Debug, Clone, PartialEq)]
pub struct Signature {
    kind: SignatureKind,
    values: Vec<f32>,
}

impl Signature {
    /// A signature of `kind` from its values: for a kind this build knows, if they are its number
    /// and all finite; for another, as they are.
    pub fn new(kind: SignatureKind, values: Vec<f32>) -> Option<Self> {
        let fits = kind.count().is_none_or(|n| values.len() == n && values.iter().all(|v| v.is_finite()));
        fits.then_some(Self { kind, values })
    }

    /// A colours signature from its bands and the face's size, if every value is finite.
    pub fn colors(bands: [Band; 3], size: f32) -> Option<Self> {
        let mut values: Vec<f32> = bands.iter().flat_map(|b| b.mean.into_iter().chain(b.std).chain([b.fill])).collect();
        values.push(size);
        Self::new(SignatureKind::Colors1, values)
    }

    pub fn kind(&self) -> &SignatureKind {
        &self.kind
    }

    pub fn values(&self) -> &[f32] {
        &self.values
    }

    /// A colours signature's bands: head, upper and lower.
    pub fn bands(&self) -> Option<[Band; 3]> {
        (self.kind == SignatureKind::Colors1).then(|| {
            std::array::from_fn(|k| {
                let b = &self.values[k * 7..(k + 1) * 7];
                Band { mean: [b[0], b[1], b[2]], std: [b[3], b[4], b[5]], fill: b[6] }
            })
        })
    }

    /// A colours signature's face size, over the photo's diagonal.
    pub fn size(&self) -> Option<f32> {
        (self.kind == SignatureKind::Colors1).then(|| self.values[21])
    }
}

/// CIELAB of an sRGB pixel, D65 white.
pub fn lab(rgb: [u8; 3]) -> [f32; 3] {
    let linear = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let [r, g, b] = rgb.map(linear);
    let x = (0.4124564 * r + 0.3575761 * g + 0.1804375 * b) / 0.95047;
    let y = 0.2126729 * r + 0.7151522 * g + 0.0721750 * b;
    let z = (0.0193339 * r + 0.119192 * g + 0.9503041 * b) / 1.08883;
    let f = |t: f32| if t > 216.0 / 24389.0 { t.cbrt() } else { (24389.0 / 27.0 * t + 16.0) / 116.0 };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// The bands' rows, in face heights down from the top of the face: the head (with the hair above
/// it), the upper body below the neck, and the lower body from the hips.
const BANDS: [(f32, f32); 3] = [(-0.25, 1.0), (1.25, 3.5), (4.0, 7.0)];
/// A band needs this many faces' areas of the person in it to count.
const LEAST: f32 = 0.5;

/// The colours signature of the person whose mask is `body` (`MASK` square over the photo) on
/// `rgb` (`w × h`), with their face at `face` (fractions). The bands are measured from the face, in
/// face heights, so a head-and-shoulders frame and a full-length one of the same person agree on
/// the bands both show.
pub fn signature(rgb: &[u8], (w, h): (usize, usize), body: &[f32], face: [f32; 4]) -> Signature {
    let on: Vec<bool> = li_matte::color_line::resampled(body, MASK, MASK, w, h).iter().map(|&v| v > CUT).collect();
    let (fw, fh) = ((face[2] - face[0]) * w as f32, (face[3] - face[1]) * h as f32);
    let diag = ((w * w + h * h) as f32).sqrt();
    let size = if diag > 0.0 { fw.hypot(fh) / diag } else { 0.0 };
    let top = face[1] * h as f32;
    let mut bands = [Band::default(); 3];
    for (band, (from, to)) in bands.iter_mut().zip(BANDS) {
        let a = (top + from * fh).max(0.0) as usize;
        let b = ((top + to * fh).min(h as f32).max(0.0) as usize).max(a);
        let (mut sum, mut sq) = ([0f64; 3], [0f64; 3]);
        let (mut n, mut x0, mut x1) = (0usize, usize::MAX, 0usize);
        for y in a..b {
            for x in (0..w).filter(|&x| on[y * w + x]) {
                let i = (y * w + x) * 3;
                let l = lab([rgb[i], rgb[i + 1], rgb[i + 2]]);
                for c in 0..3 {
                    sum[c] += f64::from(l[c]);
                    sq[c] += f64::from(l[c]).powi(2);
                }
                (n, x0, x1) = (n + 1, x0.min(x), x1.max(x + 1));
            }
        }
        if n == 0 || (n as f32) < LEAST * fw * fh {
            continue;
        }
        let nf = n as f64;
        band.mean = std::array::from_fn(|c| (sum[c] / nf) as f32);
        band.std = std::array::from_fn(|c| (sq[c] / nf - (sum[c] / nf).powi(2)).max(0.0).sqrt() as f32);
        band.fill = (nf / ((b - a) * (x1 - x0)) as f64) as f32;
    }
    // Finite from finite boxes; a box that is not gives a signature compared with nothing.
    Signature::colors(bands, size).or_else(|| Signature::colors([Band::default(); 3], 0.0)).expect("zeros are finite")
}

/// The bands' weights, head, upper and lower, and the size's.
const BAND_WEIGHTS: [f32; 3] = [1.0, 1.5, 1.5];
const SIZE_WEIGHT: f32 = 0.5;
/// A band's fill and the face's size brought to Lab's scale: a fill apart by a tenth counts as a
/// colour one unit apart, and a face a fifth larger or smaller (ln 1.2 = 0.18) as about nine.
const FILL_SCALE: f32 = 10.0;
const SIZE_SCALE: f32 = 50.0;

/// How far apart two signatures are, in about CIELAB's units: each band both have and the faces'
/// sizes (as a ratio), weighted and averaged. `None` where they cannot be compared: of different
/// kinds, or sharing neither the upper band nor two bands of the three (a head alone put strangers
/// as near as the same person).
pub fn distance(a: &Signature, b: &Signature) -> Option<f32> {
    if a.kind != b.kind || a.kind.count().is_none() {
        return None;
    }
    let (ba, bb) = (a.bands()?, b.bands()?);
    let shared: Vec<bool> = ba.iter().zip(&bb).map(|(x, y)| x.is_there() && y.is_there()).collect();
    if !shared[1] && shared.iter().filter(|&&s| s).count() < 2 {
        return None;
    }
    let (mut total, mut weights) = (0.0, 0.0);
    for ((x, y), w) in ba.iter().zip(&bb).zip(BAND_WEIGHTS).zip(&shared).filter(|(_, s)| **s).map(|(b, _)| b) {
        let mut d2 = (FILL_SCALE * (x.fill - y.fill)).powi(2);
        for c in 0..3 {
            d2 += (x.mean[c] - y.mean[c]).powi(2) + (x.std[c] - y.std[c]).powi(2);
        }
        total += w * d2.sqrt();
        weights += w;
    }
    let ratio = (a.size()?.max(1e-4) / b.size()?.max(1e-4)).ln().abs();
    let d = (total + SIZE_WEIGHT * SIZE_SCALE * ratio) / (weights + SIZE_WEIGHT);
    d.is_finite().then_some(d)
}

/// The farthest a person may be from the signature and still be taken for them on a photo of one
/// person, and still be offered as the guess on a photo of more. Set on Greycard's trial of
/// thirteen portraits: the same woman in two frames came to 4.80 and 7.44, the nearest two
/// different people 7.93; strangers inside one group came as near as 3.65.
pub const BOUND: f32 = 7.5;
/// How much nearer the guess must be than everyone else: the second's distance at least this
/// times the guess's.
pub const MARGIN: f32 = 1.5;
/// Two signatures of one kind whose values are each within this of the other's are the same
/// render of the same person (the photo the shape was made on).
pub const SAME: f32 = 0.25;

/// Whether `a` and `b` are the same render of the same person ([`SAME`]). A kind this build does
/// not know says nothing of what its values mean, and a signature with no band could be anyone's.
pub fn same_render(a: &Signature, b: &Signature) -> bool {
    let shown = |s: &Signature| s.bands().is_some_and(|b| b.iter().any(Band::is_there));
    a.kind == b.kind && shown(a) && shown(b) && a.values.len() == b.values.len() && a.values.iter().zip(&b.values).all(|(x, y)| (x - y).abs() <= SAME)
}

/// Who a person's signature is on a photo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Choice {
    /// The person at this index, and their distance (nought for the same render): decided alone.
    Person(usize, f32),
    /// Ask which person, highlighting `guess` if there is one.
    Ask { guess: Option<usize> },
    /// No one on the photo, or the one person on it is someone else.
    Nobody,
}

/// The person among `people` (each a signature and where their face is, in width units) that
/// `wanted` is. Decided alone only on the photo the shape was made on (the same render, the face
/// within about a face's width of `at`) or on a photo of one person, who is them within `BOUND`
/// or else nobody. On any other photo of two or more it asks, with the nearest as the guess when
/// they are within `BOUND` and clearly nearer than everyone else (`MARGIN`).
pub fn choose(wanted: &Signature, at: [f32; 2], people: &[(Signature, [f32; 2])]) -> Choice {
    if people.is_empty() {
        return Choice::Nobody;
    }
    let d: Vec<Option<f32>> = people.iter().map(|(s, _)| distance(wanted, s)).collect();
    let mut known: Vec<(usize, f32)> = d.iter().enumerate().filter_map(|(i, d)| d.map(|d| (i, d))).collect();
    known.sort_by(|a, b| a.1.total_cmp(&b.1));
    let gap = |i: usize| (people[i].1[0] - at[0]).powi(2) + (people[i].1[1] - at[1]).powi(2);
    let reach = wanted.size().unwrap_or(0.0).max(0.01).powi(2);
    if let Some(i) = (0..people.len()).filter(|&i| same_render(wanted, &people[i].0) && gap(i) <= reach).min_by(|&a, &b| gap(a).total_cmp(&gap(b))) {
        return Choice::Person(i, d[i].unwrap_or(0.0));
    }
    if people.len() == 1 {
        return match d[0] {
            Some(d) if d <= BOUND => Choice::Person(0, d),
            Some(_) => Choice::Nobody,
            None => Choice::Ask { guess: None },
        };
    }
    let guess = match known[..] {
        [(i, d0), (_, d1), ..] if known.len() == people.len() && d0 <= BOUND && d1 >= MARGIN * d0 => Some(i),
        _ => None,
    };
    Choice::Ask { guess }
}

// --- Settling a shape's person on a photo -----------------------------------------------------

/// Which of `people` is the face at `at` (width units) on the photo a person was picked on: the
/// nearest within about its own face's width.
pub fn at_face(people: &[Person], at: [f32; 2]) -> Option<usize> {
    let gap = |p: &Person| (p.at[0] - at[0]).hypot(p.at[1] - at[1]);
    people.iter().enumerate().filter(|(_, p)| gap(p) <= (p.face[2] - p.face[0]).max(0.01)).min_by(|a, b| gap(a.1).total_cmp(&gap(b.1))).map(|(i, _)| i)
}

/// Which of `people` a click at `at` (fractions of the photo) picks: the one whose face box is
/// under it, else the one whose body is (the highest there, the smaller body on a tie, so a child
/// held up is the child), else none.
pub fn picked(people: &[Person], at: [f32; 2]) -> Option<usize> {
    let inside = |b: [f32; 4]| (b[0]..=b[2]).contains(&at[0]) && (b[1]..=b[3]).contains(&at[1]);
    if let Some(i) = people.iter().position(|p| inside(p.face)) {
        return Some(i);
    }
    if !(0.0..=1.0).contains(&at[0]) || !(0.0..=1.0).contains(&at[1]) {
        return None;
    }
    let area = |m: &[f32]| m.iter().filter(|&&v| v > CUT).count();
    let cell = |v: f32| ((v * MASK as f32) as usize).min(MASK - 1);
    people
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let m = p.body.as_ref()?;
            let v = m[cell(at[1]) * MASK + cell(at[0])];
            (v > CUT).then(|| (i, v, area(m)))
        })
        .min_by(|a, b| if (a.1 - b.1).abs() < 0.01 { a.2.cmp(&b.2) } else { b.1.total_cmp(&a.1) })
        .map(|(i, _, _)| i)
}

/// Why a part has no person to be of on a photo.
#[derive(Debug, Clone, PartialEq)]
pub enum Unresolved {
    /// Which person is it? `guess` to highlight; `someone_else`: their person is not on this
    /// photo, and whoever is here is someone else (never a guess, but one can be picked).
    Ask { guess: Option<usize>, someone_else: bool },
    /// No one is on this photo.
    Nobody,
}

/// Who a part's person (`wanted`, `at` in width units) is among `people` on a photo, `own` when it
/// is the photo they were picked on. There, the face at `at` while it is still near their
/// signature (a photo whose base changed since asks with that face the guess, never nobody); a
/// pick with no signature yet is the face at `at` alone. Elsewhere, [`choose`].
pub fn settle(wanted: Option<&Signature>, at: [f32; 2], own: bool, people: &[Person]) -> Choice {
    let near = |i: usize| {
        wanted.is_some_and(|w| {
            let s = &people[i].signature;
            same_render(w, s) || distance(w, s).is_some_and(|d| d <= BOUND)
        })
    };
    let own_face = own.then(|| at_face(people, at)).flatten();
    if let Some(i) = own_face.filter(|&i| wanted.is_none() || near(i)) {
        return Choice::Person(i, 0.0);
    }
    let there: Vec<(Signature, [f32; 2])> = people.iter().map(|p| (p.signature.clone(), p.at)).collect();
    let choice = match wanted {
        Some(w) => choose(w, at, &there),
        None if people.is_empty() => Choice::Nobody,
        None => Choice::Ask { guess: None },
    };
    match (choice, own_face) {
        (Choice::Ask { .. } | Choice::Nobody, Some(i)) => Choice::Ask { guess: Some(i) },
        (choice, _) => choice,
    }
}

/// The person a `choice` among `count` people takes, or why none: a person not found on a photo
/// with people on it asks with no guess, as made for someone else, so one of them can be picked.
pub fn decided(choice: Choice, count: usize) -> Result<usize, Unresolved> {
    match choice {
        Choice::Person(i, _) => Ok(i),
        Choice::Nobody if count == 0 => Err(Unresolved::Nobody),
        Choice::Ask { guess } => Err(Unresolved::Ask { guess, someone_else: false }),
        Choice::Nobody => Err(Unresolved::Ask { guess: None, someone_else: true }),
    }
}

/// Which face on another photo a person picked on one is, for "use this person on all": the face
/// `choose` decides alone, else the guess when it is also the face where theirs was on the photo
/// picked on (`placed`). On a group colours alone never decide, and neither does the place alone;
/// a person picked out of a group (`group`) needs the place to agree even where one face is found.
pub fn taken(choice: Choice, placed: Option<usize>, group: bool) -> Option<usize> {
    match choice {
        Choice::Person(i, _) if !group || placed == Some(i) => Some(i),
        Choice::Ask { guess: Some(g) } if placed == Some(g) => Some(g),
        Choice::Person(..) | Choice::Ask { .. } | Choice::Nobody => None,
    }
}

#[cfg(test)]
mod tests;
