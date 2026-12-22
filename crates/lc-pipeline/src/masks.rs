//! Mask evaluation: each mask becomes an alpha plane at output resolution.
//!
//! Shapes are defined in normalized oriented-image coordinates; sizes are in "long-edge units".
//! Components combine with Add (max), Subtract (a·(1−c)) and Intersect (a·c).

use std::borrow::Cow;
use std::ops::Range;

use li_raster::{GrayFrame, RgbFrame};
use lightcraft_develop::{BrushStroke, DevelopSettings, LocalAdjustments, Mask, MaskOp, MaskShape, SegMask};
use lightcraft_geom::{Affine, Point};

use crate::for_rows;
use crate::geometry::Frame;

mod matting;

pub use lightcraft_develop::MAX_COLOR_RANGE_SAMPLES;

#[derive(Clone)]
pub struct Evaluated {
    /// The mask's id ([`Mask::id`]).
    pub id: u32,
    pub alpha: Alpha,
    pub adjust: LocalAdjustments,
}

/// Full-only masks keep one scalar; other masks keep their spatial alpha plane.
#[derive(Clone)]
pub enum Alpha {
    Scalar(f32),
    Spatial(GrayFrame),
}
impl Alpha {
    #[inline]
    pub fn at(&self, i: usize) -> f32 {
        match self {
            Self::Scalar(a) => *a,
            Self::Spatial(p) => p.data[i],
        }
    }
    pub fn get(&self, x: usize, y: usize) -> f32 {
        match self {
            Self::Scalar(a) => *a,
            Self::Spatial(p) => p.get(x, y),
        }
    }
    pub fn plane(&self) -> Option<&GrayFrame> {
        match self {
            Self::Spatial(p) => Some(p),
            Self::Scalar(_) => None,
        }
    }
}
/// Constant coverage after component/layer inversion, amount and opacity. Refining a constant
/// cannot change its edges, so it also needs no plane.
pub fn scalar_alpha(m: &Mask) -> Option<f32> {
    let (i, c) = single_live(m)?;
    // (a first live shape that subtracts or intersects starts from nothing: the join says so)
    if !matches!(c.shape, MaskShape::Full) || (i > 0 && c.op != MaskOp::Add) {
        return None;
    }
    let a = if c.invert { 0.0 } else { 1.0 };
    Some((if m.invert { 1.0 - a } else { a }) * mask_scale(m))
}

/// The mask's one live component, when exactly one is on.
fn single_live(m: &Mask) -> Option<(usize, &lightcraft_develop::MaskComponent)> {
    let mut live = m.live();
    match (live.next(), live.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Most bytes of alpha planes a render keeps at once, and the fewest planes it always keeps: every spatial mask holds
/// a full-size `f32` plane, so a document listing thousands of masks must not multiply the output size.
const MAX_ALPHA_BYTES: u64 = 8 << 30;
pub(crate) const MIN_PLANES: usize = 16;

/// How many masks of a `w` × `h` render may hold an alpha plane at once.
pub fn max_planes(w: usize, h: usize) -> usize {
    let plane = (w as u64).saturating_mul(h as u64).saturating_mul(4).max(1);
    usize::try_from(MAX_ALPHA_BYTES / plane).unwrap_or(usize::MAX).max(MIN_PLANES)
}

/// Whether `m` holds an alpha plane next to the other masks'. Under a layer stack (`stacked`) only imported
/// adjustments are evaluated together: a layer's own plane is dropped once the layer is applied.
fn holds_plane(m: &Mask, stacked: bool) -> bool {
    m.visible && !m.is_empty_live() && scalar_alpha(m).is_none() && (!stacked || crate::layers::adjusts(m))
}

/// How many alpha planes a render of `s` holds at once without [`limit_planes`].
pub(crate) fn planes_held(s: &DevelopSettings) -> usize {
    let stacked = crate::layers::active(s);
    s.masks.iter().filter(|m| holds_plane(m, stacked)).count()
}

/// Keeps the first [`max_planes`] masks that hold a plane in a `w` × `h` render. A later one loses its imported
/// adjustments, and is left out altogether unless it has layer tools.
pub(crate) fn limit_planes(s: &mut Cow<'_, DevelopSettings>, w: usize, h: usize) {
    let max = max_planes(w, h);
    if planes_held(s) <= max {
        return;
    }
    let stacked = crate::layers::active(s);
    let mut held = 0;
    s.to_mut().masks.retain_mut(|m| {
        if !holds_plane(m, stacked) {
            return true;
        }
        held += 1;
        if held > max {
            m.adjust = LocalAdjustments { amount: m.adjust.amount, ..Default::default() };
        }
        held <= max || !m.tools.is_empty()
    });
}

/// The visible masks with live components, evaluated in order.
pub fn evaluate(masks: &[Mask], frame: &Frame, w: usize, h: usize, img: &RgbFrame, log_l: &GrayFrame, ev: f32) -> Vec<Evaluated> {
    evaluate_all(masks, frame, w, h, img, log_l, ev, None)
}

/// The tone map Color Range masks and the colour picker compare colours under: the photo's
/// global tone (contrast, whites, blacks), so a picked colour selects the same pixels everywhere.
pub fn selection_tone(s: &lightcraft_develop::DevelopSettings, info: &crate::SourceInfo) -> crate::ToneMap {
    crate::tone2::tone_map(s, info, s.light.contrast, s.light.whites, s.light.blacks)
}

/// Range colours measured after this photo's tone map, in perceptual OkLab.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_with_tone(
    masks: &[Mask],
    frame: &Frame,
    w: usize,
    h: usize,
    img: &RgbFrame,
    log_l: &GrayFrame,
    ev: f32,
    tone: &crate::ToneMap,
) -> Vec<Evaluated> {
    evaluate_all(masks, frame, w, h, img, log_l, ev, Some(tone))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_all(
    masks: &[Mask],
    frame: &Frame,
    w: usize,
    h: usize,
    img: &RgbFrame,
    log_l: &GrayFrame,
    ev: f32,
    tone: Option<&crate::ToneMap>,
) -> Vec<Evaluated> {
    masks
        .iter()
        .filter(|m| m.visible && !m.is_empty_live())
        .map(|m| Evaluated {
            id: m.id,
            alpha: scalar_alpha(m).map(Alpha::Scalar).unwrap_or_else(|| Alpha::Spatial(evaluate_one_tone(m, frame, w, h, img, log_l, ev, tone))),
            adjust: m.adjust,
        })
        .collect()
}

/// The alpha plane of mask `m` (whether visible or not): its live components combined, inverted
/// and scaled by its amount and opacity ([`mask_scale`]).
///
/// The first live component is taken as it is when it is the first component or adds; when the
/// components before it are off and it subtracts or intersects, it has nothing to cut and the
/// mask starts empty (as in Greycard's join). Each later one applies its op.
pub fn evaluate_one(m: &Mask, frame: &Frame, w: usize, h: usize, img: &RgbFrame, log_l: &GrayFrame, ev: f32) -> GrayFrame {
    evaluate_one_tone(m, frame, w, h, img, log_l, ev, None)
}
#[allow(clippy::too_many_arguments)]
pub fn evaluate_one_tone(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    img: &RgbFrame,
    log_l: &GrayFrame,
    ev: f32,
    tone: Option<&crate::ToneMap>,
) -> GrayFrame {
    combine(m, frame, w, h, img, log_l, |shape| shape_alpha_tone(shape, frame, w, h, img, log_l, ev, tone))
}

/// The alpha plane of develop layer `m` over `input`, the finished image below it. Color Range
/// compares the photo's own colours under the Background settings `s`, where
/// [`color_range_sample`](crate::color_range_sample) picks them; every other shape reads `input`.
pub(crate) fn evaluate_layer(
    m: &Mask,
    input: &RgbFrame,
    prep: &crate::Prepared,
    plan: &crate::Plan<'_>,
    s: &lightcraft_develop::DevelopSettings,
    info: &crate::SourceInfo,
) -> GrayFrame {
    let (frame, w, h) = (&plan.frame, plan.w, plan.h);
    let log_l = input.map(crate::local::log_lum);
    let photo = prep.selection.as_ref().map_or(&prep.img, |(img, _)| img);
    combine(m, frame, w, h, input, &log_l, |shape| match shape {
        MaskShape::ColorRange { .. } => shape_alpha_tone(shape, frame, w, h, photo, &log_l, s.light.exposure as f32, Some(&selection_tone(s, info))),
        _ => shape_alpha(shape, frame, w, h, input, &log_l, 0.0),
    })
}

/// Mask `m` from the plane `shape_plane` gives each live component; refined on `img` and `log_l`.
fn combine(
    m: &Mask,
    frame: &Frame,
    w: usize,
    h: usize,
    img: &RgbFrame,
    log_l: &GrayFrame,
    shape_plane: impl Fn(&MaskShape) -> GrayFrame,
) -> GrayFrame {
    if let Some(a) = scalar_alpha(m) {
        return GrayFrame::from_fn(w, h, |_, _| a);
    }
    let mut alpha = GrayFrame::new(w, h);
    for (rank, (i, comp)) in m.live().enumerate() {
        let taken = rank == 0 && (i == 0 || comp.op == MaskOp::Add);
        if rank == 0 && !taken {
            continue;
        }
        let mut c = shape_plane(&comp.shape);
        if comp.invert {
            c.data.iter_mut().for_each(|v| *v = 1.0 - *v);
        }
        if taken {
            alpha = c;
            continue;
        }
        for (a, c) in alpha.data.iter_mut().zip(&c.data) {
            *a = match comp.op {
                MaskOp::Add => a.max(*c),
                MaskOp::Subtract => *a * (1.0 - c),
                MaskOp::Intersect => *a * c,
            };
        }
    }
    if m.refine > 0.0 {
        // Refine Edges: the mask's edges follow the photo's (window up to ~4 % of the long edge,
        // the width of a soft brush edge or gradient)
        let k = (m.refine / 100.0).clamp(0.0, 1.0) as f32;
        let sigma = refine_sigma(frame, w, k);
        let refined = if uses_subject_matting(m) {
            GrayFrame { width: w, height: h, data: matting::subject_alpha(w, h, &img.data, &alpha.data, sigma) }
        } else {
            guided_cross(log_l, &alpha, sigma, 0.02)
        };
        for (a, r) in alpha.data.iter_mut().zip(&refined.data) {
            *a += (r - *a) * k.sqrt();
        }
    }
    if m.invert {
        alpha.data.iter_mut().for_each(|v| *v = 1.0 - *v);
    }
    let amt = mask_scale(m);
    if (amt - 1.0).abs() > 1e-6 {
        alpha.data.iter_mut().for_each(|v| *v *= amt);
    }
    alpha
}

/// Refine's radius is measured against the uncropped oriented image, like brush
/// and feather sizes. Cropping at the same source pixel scale cannot change it.
pub fn refine_sigma(frame: &Frame, out_w: usize, amount: f32) -> f32 {
    (0.04 * frame.px_per_long(out_w) as f32 * amount).max(1.0)
}

/// Whether this mask requests image-guided subject matting. Used by the GPU planner
/// to route AI boundary work through the same CPU solver as previews/exports.
/// Depth/gradient/brush and mixed-component masks keep their continuous guided semantics.
pub fn uses_subject_matting(m: &Mask) -> bool {
    if m.refine <= 0.0 || !m.refine.is_finite() {
        return false;
    }
    let Some((_, c)) = single_live(m) else { return false };
    match &c.shape {
        MaskShape::Subject { seg } | MaskShape::Sky { seg, .. } | MaskShape::Landscape { seg, .. } | MaskShape::Background { seg } => seg.is_some(),
        MaskShape::Object { seg, detail, .. } | MaskShape::Prompt { seg, detail, .. } | MaskShape::People { seg, detail, .. } => {
            seg.is_some() || !detail.is_empty()
        }
        _ => false,
    }
}

/// What a mask's alpha is scaled by: its amount (0..200 %) times its layer opacity (0..100 %).
pub fn mask_scale(m: &Mask) -> f32 {
    // (× exactly 1.0 at full opacity: masks written before layers scale as they always did)
    ((m.adjust.amount / 100.0) * (m.opacity.clamp(0.0, 100.0) / 100.0)) as f32
}

/// Per-pixel positions in long-edge units for output pixel centres.
fn for_each_pos(frame: &Frame, w: usize, h: usize, out: &mut GrayFrame, f: impl Fn(Point, usize) -> f32 + Sync + Send) {
    let m = frame.out_to_norm(w, h);
    let (ow, oh, l) = (frame.ow, frame.oh, frame.ow.max(frame.oh));
    for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            *v = f(Point::new(n.x * ow / l, n.y * oh / l), y * w + x);
        }
    });
}

/// Whether [`shape_alpha_tone`] may read `img` and `log_l` for `shape`: the one it never reads can
/// be left empty.
pub fn shape_reads(shape: &MaskShape) -> (bool, bool) {
    match shape {
        MaskShape::Subject { seg: Some(_) }
        | MaskShape::Sky { seg: Some(_), .. }
        | MaskShape::Landscape { seg: Some(_), .. }
        | MaskShape::Background { seg: Some(_) } => (false, false),
        MaskShape::Object { .. } | MaskShape::Prompt { .. } | MaskShape::People { .. } => (false, true),
        _ => (true, true),
    }
}

pub fn shape_alpha(shape: &MaskShape, frame: &Frame, w: usize, h: usize, img: &RgbFrame, log_l: &GrayFrame, ev: f32) -> GrayFrame {
    shape_alpha_tone(shape, frame, w, h, img, log_l, ev, None)
}
#[allow(clippy::too_many_arguments)]
pub fn shape_alpha_tone(
    shape: &MaskShape,
    frame: &Frame,
    w: usize,
    h: usize,
    img: &RgbFrame,
    log_l: &GrayFrame,
    ev: f32,
    tone: Option<&crate::ToneMap>,
) -> GrayFrame {
    let mut out = GrayFrame::new(w, h);
    let to_long = |p: Point| frame.norm_to_long(p);
    // `img`/`log_l` are before exposure: range masks select on the exposed values.
    let gain = ev.exp2();
    match shape {
        MaskShape::Full => out.data.fill(1.0),
        MaskShape::Linear { start, end } => {
            let (a, b) = (to_long(*start), to_long(*end));
            let d = b - a;
            let len2 = d.dot(d).max(1e-12);
            for_each_pos(frame, w, h, &mut out, |p, _| {
                let t = ((p - a).dot(d) / len2) as f32;
                1.0 - smooth(0.0, 1.0, t)
            });
        }
        MaskShape::Radial { center, rx, ry, angle, feather, invert } => {
            let c = to_long(*center);
            let (s, co) = (-angle.to_radians()).sin_cos();
            let f = (*feather / 100.0).clamp(0.0, 1.0) as f32;
            let (rx, ry) = (rx.max(1e-6), ry.max(1e-6));
            let inv = *invert;
            for_each_pos(frame, w, h, &mut out, |p, _| {
                let d = p - c;
                let (x, y) = (d.x * co - d.y * s, d.x * s + d.y * co);
                let r = ((x / rx).powi(2) + (y / ry).powi(2)).sqrt() as f32;
                let a = 1.0 - smooth(1.0 - f.max(0.01), 1.0, r);
                if inv { 1.0 - a } else { a }
            });
        }
        MaskShape::Brush { strokes } => rasterize_brush(strokes, frame, w, h, img, log_l, &mut out),
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            let (lo, hi, lf, hf) = (*lo as f32, *hi as f32, (*lo_feather as f32).max(1e-3), (*hi_feather as f32).max(1e-3));
            for (v, l) in out.data.iter_mut().zip(&log_l.data) {
                // map log luminance to a 0..1 perceptual scale (−8..+4 EV)
                let y = ((l + ev + 8.0) / 12.0).clamp(0.0, 1.0);
                *v = smooth(lo - lf, lo, y) * (1.0 - smooth(hi, hi + hf, y));
            }
        }
        MaskShape::ColorRange { samples, refine } => {
            let tol = 0.04 + 0.16 * (*refine as f32 / 100.0);
            let samples: Vec<[f32; 3]> = samples.iter().take(MAX_COLOR_RANGE_SAMPLES).map(|s| [s[0] as f32, s[1] as f32, s[2] as f32]).collect();
            for (v, c) in out.data.iter_mut().zip(&img.data) {
                let lab = li_color::perceptual::oklab_from_2020(
                    tone.map_or_else(|| tonemap_for_select(c.map(|v| v * gain)), |t| crate::tone2::tone_px(t, &t.method(), c.map(|v| v * gain))),
                );
                let d = samples
                    .iter()
                    .map(|s| ((lab[1] - s[1]).powi(2) + (lab[2] - s[2]).powi(2) + 0.25 * (lab[0] - s[0]).powi(2)).sqrt())
                    .fold(f32::MAX, f32::min);
                *v = 1.0 - smooth(tol * 0.5, tol, d);
            }
        }
        // local-image: the quick segmentation model's result, when the mask was added with one.
        MaskShape::Subject { seg: Some(seg) }
        | MaskShape::Sky { seg: Some(seg), .. }
        | MaskShape::Landscape { seg: Some(seg), .. }
        | MaskShape::Background { seg: Some(seg) } => {
            sample_seg(Some(seg), &[], 1.0, frame, w, h, None, &mut out);
        }
        MaskShape::Sky { .. } => {
            // Without a stored segmentation, a classical sky heuristic: bright, smooth, blue-ish or
            // unsaturated, and connected to the top of the frame.
            let m = frame.out_to_norm(w, h);
            for (i, v) in out.data.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                let c = img.data[i].map(|v| v * gain);
                let l = log_l.data[i] + ev;
                let blue = (c[2] - c[0]).max(0.0) / (c[2] + 1e-4);
                let top = 1.0 - smooth(0.25, 0.7, n.y as f32);
                *v = top * smooth(-3.5, -1.0, l) * (0.4 + 0.6 * smooth(0.0, 0.3, blue).max(smooth(0.0, 1.5, l)));
            }
            smooth_plane(&mut out, 0.01 * frame_px(frame, w));
        }
        MaskShape::Object { seg, detail, edge, .. } | MaskShape::Prompt { seg, detail, edge, .. } if seg.is_some() || !detail.is_empty() => {
            // Edge: below 0 a steeper transition (up to 8× the logits), above 0 feathered (up to
            // 2 % of the long edge, so previews and exports match)
            let gain = li_matte::refine::edge_gain(*edge);
            sample_seg(seg.as_ref(), detail, gain, frame, w, h, Some(log_l), &mut out);
            if *edge > 0.0 {
                out.data = li_matte::refine::feather_edge(&out.data, w, h, *edge, frame_px(frame, w));
            }
        }
        MaskShape::People { seg, detail, .. } => {
            // (without them it is not found yet: nothing selected)
            sample_seg(seg.as_ref(), detail, 1.0, frame, w, h, Some(log_l), &mut out);
        }
        // not computed (no clicks yet, the model still to run, or not installed): nothing selected
        MaskShape::Object { .. } | MaskShape::Prompt { .. } => {}
        MaskShape::Subject { .. } => {
            // Without a stored segmentation, a saliency heuristic: centre-weighted local contrast.
            let m = frame.out_to_norm(w, h);
            let blur = crate::blur::gaussian(log_l, 0.03 * frame_px(frame, w));
            for (i, v) in out.data.iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                let d = (((n.x - 0.5) / 0.35).powi(2) + ((n.y - 0.55) / 0.4).powi(2)).sqrt() as f32;
                let contrast = (log_l.data[i] - blur.data[i]).abs();
                *v = (1.0 - smooth(0.6, 1.0, d)) * (0.5 + 0.5 * smooth(0.05, 0.6, contrast));
            }
            smooth_plane(&mut out, 0.015 * frame_px(frame, w));
        }
        MaskShape::Background { .. } => {
            let mut s = shape_alpha(&MaskShape::Subject { seg: None }, frame, w, h, img, log_l, ev);
            s.data.iter_mut().for_each(|v| *v = 1.0 - *v);
            out = s;
        }
        MaskShape::DepthRange { lo, hi, feather, seg } => {
            // the stored distance map, then a feathered band of it
            if seg.is_some() {
                sample_seg(seg.as_ref(), &[], 1.0, frame, w, h, None, &mut out);
                let (lo, hi) = (lo.min(*hi) as f32, lo.max(*hi) as f32);
                let f = (*feather as f32).max(1e-3);
                for v in &mut out.data {
                    let d = *v;
                    *v = smooth(lo - f, lo, d) * (1.0 - smooth(hi, hi + f, d));
                }
            }
        }
        // not found (or no scene model): nothing selected
        MaskShape::Landscape { .. } => {}
    }
    out
}

/// A decoded [`SegMask`]: its logits and the normalized rectangle they cover.
struct SegGrid {
    logits: Vec<f32>,
    side: usize,
    r: [f64; 4],
}

impl SegGrid {
    fn new(seg: &SegMask) -> Option<SegGrid> {
        Some(SegGrid { logits: seg.logits()?, side: seg.side as usize, r: seg.bounds()? })
    }

    fn contains(&self, n: Point) -> bool {
        n.x >= self.r[0] && n.x <= self.r[2] && n.y >= self.r[1] && n.y <= self.r[3]
    }

    /// The bilinearly sampled logit at normalized image point `n` (cell centres at
    /// `(i + 0.5) / side` of the rectangle).
    fn logit(&self, n: Point) -> f32 {
        let side = self.side;
        let at = |x: usize, y: usize| self.logits.get(y.min(side - 1) * side + x.min(side - 1)).copied().unwrap_or(-16.0);
        let u = (n.x - self.r[0]) / (self.r[2] - self.r[0]);
        let v = (n.y - self.r[1]) / (self.r[3] - self.r[1]);
        let (fx, fy) = ((u * side as f64 - 0.5) as f32, (v * side as f64 - 0.5) as f32);
        let (fx, fy) = (fx.clamp(0.0, (side - 1) as f32), fy.clamp(0.0, (side - 1) as f32));
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let top = at(x0, y0) * (1.0 - tx) + at(x0 + 1, y0) * tx;
        let bot = at(x0, y0 + 1) * (1.0 - tx) + at(x0 + 1, y0 + 1) * tx;
        top * (1.0 - ty) + bot * ty
    }

    /// Output pixels per grid cell (the longer side of a cell: the grid is square over a
    /// rectangle).
    fn cell_px(&self, frame: &Frame, w: usize) -> f64 {
        let px = frame.px_per_long(w) / frame.ow.max(frame.oh).max(1e-9);
        ((self.r[2] - self.r[0]) * frame.ow).max((self.r[3] - self.r[1]) * frame.oh) * px / self.side.max(1) as f64
    }
}

/// [`sample_seg`]'s window, in grid cells (Gaussian sigma): the width of the band bilinear
/// enlargement leaves uncertain, about a cell on either side of the contour.
const SEG_WINDOW: f64 = 1.5;
/// [`sample_seg`]'s guided-filter regularization (EV² of log luminance): an edge of ~0.1 EV
/// contrast counts half.
const SEG_EPS: f32 = 0.01;

/// Stored model segmentations at each output pixel: the zoomed-in `detail` passes inside
/// their rectangles (the highest of them where they overlap), the whole-photo `seg`
/// elsewhere; the logit (times `gain`: > 1 is a harder edge) through a sigmoid. Damaged
/// data selects nothing.
///
/// A model's grid is much coarser than an export (a 288² grid has ~20 px cells on 24 MP), and
/// its bilinear contour passes up to a cell from the photo's edge, so the mask spilled onto the
/// background (a bright outline under a raised Exposure). With a `guide` (the photo's log
/// luminance) and a grid coarser than the output, the logits are guided-filtered by it
/// ([`guided_cross_fast`], a window of [`SEG_WINDOW`] cells, so previews and exports draw the
/// same edge). Filtering logits, not coverage, makes the confident side win. Pixels whose window
/// is all inside or all outside (|mean logit| ≥ 7, times `gain`) keep their sample exactly, as do
/// those where the photo has no edge to follow.
#[allow(clippy::too_many_arguments)]
fn sample_seg(
    seg: Option<&SegMask>,
    detail: &[SegMask],
    gain: f32,
    frame: &Frame,
    w: usize,
    h: usize,
    guide: Option<&GrayFrame>,
    out: &mut GrayFrame,
) {
    let coarse = seg.and_then(SegGrid::new);
    // (capped: a hostile document can hold many)
    let patches: Vec<SegGrid> = detail.iter().take(lightcraft_develop::segmask::MAX_DETAIL).filter_map(SegGrid::new).collect();
    if coarse.is_none() && patches.is_empty() {
        return;
    }
    let m = frame.out_to_norm(w, h);
    for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            let fine = patches.iter().filter(|p| p.contains(n)).map(|p| p.logit(n)).reduce(f32::max);
            *v = fine.or_else(|| coarse.as_ref().map(|c| c.logit(n))).unwrap_or(-16.0) * gain;
        }
    });
    if let Some(guide) = guide {
        // (the coarsest grid sets the window: it leaves the widest uncertain band)
        let cell = coarse.iter().chain(&patches).map(|g| g.cell_px(frame, w)).fold(0.0, f64::max);
        if cell >= 1.0 {
            guided_cross_fast(guide, out, (SEG_WINDOW * cell) as f32, SEG_EPS, |mean| 1.0 - smooth(3.0 * gain, 7.0 * gain, mean.abs()));
        }
    }
    out.map_in_place(|l| 1.0 / (1.0 + (-l).exp()));
}

/// Bilinear sample of `p` at pixel coordinates (`x + 0.5` is pixel `x`'s centre), edges held.
fn bilinear(p: &GrayFrame, x: f32, y: f32) -> f32 {
    // (held a pixel outside, which reads the same edge: an infinite coordinate reads the edge
    // instead of a NaN weight)
    let (fx, fy) = (x.clamp(-1.0, p.width as f32 + 1.0) - 0.5, y.clamp(-1.0, p.height as f32 + 1.0) - 0.5);
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let a = p.get_clamped(x0, y0) + (p.get_clamped(x0 + 1, y0) - p.get_clamped(x0, y0)) * tx;
    let b = p.get_clamped(x0, y0 + 1) + (p.get_clamped(x0 + 1, y0 + 1) - p.get_clamped(x0, y0 + 1)) * tx;
    a + (b - a) * ty
}

fn frame_px(frame: &Frame, w: usize) -> f32 {
    frame.px_per_long(w) as f32
}

fn smooth_plane(p: &mut GrayFrame, sigma: f32) {
    *p = crate::blur::gaussian(p, sigma.max(0.5));
}

/// A rough display mapping for colour picking (so samples taken on screen match).
pub(crate) fn tonemap_for_select(c: [f32; 3]) -> [f32; 3] {
    c.map(|v| v / (1.0 + v))
}

/// A brush stroke resolved to output pixels: dab centres (spacing r/4 along the path), radius,
/// hard-core radius, flow and density (0..1), and whether it erases.
pub struct BrushDabs {
    pub dabs: Vec<Point>,
    pub r: f64,
    pub hard: f64,
    pub flow: f32,
    pub density: f32,
    pub erase: bool,
    /// Auto Mask: paint only pixels like the one under each dab, then snap to edges.
    pub auto: bool,
    /// Flow by distance travelled and one feathered edge ([`BrushStroke::by_stroke`]).
    pub by_stroke: bool,
}

impl BrushDabs {
    /// What dab `i` adds: the stroke's flow, or under `by_stroke` [`travel_flow`] for the distance
    /// from the dab before it. The first dab counts one radius, so a click paints its flow.
    pub fn dab_flow(&self, i: usize) -> f32 {
        if !self.by_stroke || i == 0 { self.flow } else { travel_flow(self.flow, self.dabs[i - 1].dist(self.dabs[i]), self.r) }
    }

    /// Whether the stroke's edge falls off as one dab's does ([`feather_dab`]). An Auto Mask
    /// stroke's follows the photo instead, so its dabs accumulate: in a Flow build-up of its own a
    /// dab whose colour doesn't match would still count.
    pub fn one_edge(&self) -> bool {
        self.by_stroke && !self.auto
    }
}

/// What a dab `dist` past the previous one adds when Flow is coverage per brush radius `r`
/// travelled: `1 - (1 - flow)^(dist / r)`. However densely its dabs lie, a stroke then covers a
/// point it passes over for a length `L` by `1 - (1 - flow)^(L / r)`: its centre (`L` = 2 r) by 44 %
/// at Flow 25 and 75 % at Flow 50, where Lightroom Classic measures 41 % and 76 %. A dab past a gap
/// (a segment too long to fill) counts one radius, as a click does.
fn travel_flow(flow: f32, dist: f64, r: f64) -> f32 {
    1.0 - (1.0 - flow).powf((dist / r).min(1.0) as f32)
}

/// How much of its flow a dab of radius `r` and hard core `hard` lays `dist` from its centre.
#[inline]
fn dab_falloff(dist: f64, r: f64, hard: f64) -> f32 {
    if dist <= hard { 1.0 } else { 1.0 - smooth(hard as f32, r as f32, dist as f32) }
}

/// `v` after a dab of falloff `a`: flow accumulates within a stroke up to its density.
#[inline]
pub fn accumulate(v: f32, a: f32, flow: f32, density: f32) -> f32 {
    (v + a * flow * (1.0 - v)).min(density)
}

/// A dab at a pixel of a [`BrushDabs::one_edge`] stroke: the build-up grows by the flow wherever
/// the dab reaches, and the edge keeps the highest falloff. A dab without flow shapes nothing.
#[inline]
pub fn feather_dab(build: &mut f32, edge: &mut f32, falloff: f32, flow: f32) {
    if flow > 0.0 {
        *build = accumulate(*build, 1.0, flow, 1.0);
        *edge = edge.max(falloff);
    }
}

/// What a [`BrushDabs::one_edge`] stroke covers, from its build-up and edge ([`feather_dab`]).
#[inline]
pub fn stroke_coverage(build: f32, edge: f32, density: f32) -> f32 {
    (build * edge).min(density)
}

/// The pixels a dab of radius `r` at `d` can reach in a `w × h` image, as column and row ranges.
fn dab_pixels(d: Point, r: f64, w: usize, h: usize) -> (Range<usize>, Range<usize>) {
    let span = |c: f64, n: usize| (c - r).floor().max(0.0) as usize..((c + r).ceil().max(0.0) as usize).min(n);
    (span(d.x, w), span(d.y, h))
}

/// The pixels the given dabs of radius `r` can reach in a `w × h` image, as column and row ranges
/// (empty when they reach none).
pub fn dabs_pixels(dabs: &[Point], r: f64, w: usize, h: usize) -> (Range<usize>, Range<usize>) {
    dabs.iter()
        .map(|d| dab_pixels(*d, r, w, h))
        .filter(|(x, y)| !x.is_empty() && !y.is_empty())
        .reduce(|(ax, ay), (bx, by)| (ax.start.min(bx.start)..ax.end.max(bx.end), ay.start.min(by.start)..ay.end.max(by.end)))
        .unwrap_or((0..0, 0..0))
}

/// Call `paint(x, y, falloff)` for every pixel of a `w × h` image under a dab of radius `r` and hard
/// core `hard` at `d`.
pub fn stamp_dab(d: Point, r: f64, hard: f64, w: usize, h: usize, mut paint: impl FnMut(usize, usize, f32)) {
    let (xs, ys) = dab_pixels(d, r, w, h);
    for y in ys {
        for x in xs.clone() {
            let dd = Point::new(x as f64 + 0.5, y as f64 + 0.5).dist(d);
            if dd <= r {
                paint(x, y, dab_falloff(dd, r, hard));
            }
        }
    }
}

/// Most dabs one stroke holds (32 MiB of centres). A crafted XMP, catalog or automation call can
/// give a stroke huge or non-finite segments; past this the rest of the stroke lays nothing.
pub const MAX_STROKE_DABS: usize = 2_000_000;

/// The dabs of stroke `s` in a `w × h` output.
pub fn brush_dabs(s: &BrushStroke, frame: &Frame, w: usize, h: usize) -> BrushDabs {
    brush_dabs_within(s, frame, w, h, MAX_STROKE_DABS)
}

/// [`brush_dabs`] stopping at `max` dabs instead of [`MAX_STROKE_DABS`], for a caller that
/// discards a stroke past a threshold of its own: a length check after the vector exists bounds
/// nothing. Ask for one more than the threshold to tell "at it" from "past it": a result shorter
/// than `max` is the whole stroke.
pub fn brush_dabs_within(s: &BrushStroke, frame: &Frame, w: usize, h: usize, max: usize) -> BrushDabs {
    stroke_dabs(s, &frame.norm_to_out(w, h), frame.px_per_long(w), max)
}

/// [`brush_dabs_within`] for any image `to_out` maps normalized coordinates to, `px_per_long` of its
/// pixels to the photo's long edge.
pub fn stroke_dabs(s: &BrushStroke, to_out: &Affine, px_per_long: f64, max: usize) -> BrushDabs {
    let max = max.min(MAX_STROKE_DABS);
    let r = (s.size * px_per_long).max(0.5);
    let hard = r * (1.0 - (s.feather / 100.0).clamp(0.0, 1.0));
    // Densify the path so dabs overlap (spacing r/4).
    let mut dabs: Vec<Point> = Vec::new();
    for (i, p) in s.points.iter().enumerate() {
        let q = to_out.apply(*p);
        let room = max.saturating_sub(dabs.len());
        if room == 0 || !(q.x.is_finite() && q.y.is_finite()) {
            continue;
        }
        if i > 0 {
            let prev = to_out.apply(s.points[i - 1]);
            let n = (prev.dist(q) / (r / 4.0).max(0.5)).ceil();
            // a non-finite segment gets no in-between dabs; the rest fit the stroke's budget
            let n = if n.is_finite() { n.clamp(0.0, room as f64) as usize } else { 0 };
            for k in 1..n {
                dabs.push(prev.lerp(q, k as f64 / n as f64));
            }
        }
        dabs.push(q);
    }
    BrushDabs {
        dabs,
        r,
        hard,
        flow: (s.flow / 100.0).clamp(0.0, 1.0) as f32,
        density: (s.density / 100.0).clamp(0.0, 1.0) as f32,
        erase: s.erase,
        auto: s.auto_mask,
        by_stroke: s.by_stroke,
    }
}

/// Auto Mask tolerances: a pixel takes a dab's paint fully up to half of these from the colour
/// under the dab centre, none beyond them (log2 luminance, chromaticity `rgb / Y`).
pub const AUTO_TOL_EV: f32 = 0.5;
pub const AUTO_TOL_CHROMA: f32 = 0.25;

/// Chromaticity `rgb / Y` (as colour noise reduction uses it).
#[inline]
pub fn chromaticity(c: [f32; 3]) -> [f32; 3] {
    let y = li_color::luminance_2020(c).max(1e-6);
    [c[0] / y, c[1] / y, c[2] / y]
}

/// Auto Mask: how much a pixel (log luminance `l`, chromaticity `ch`) is like the reference.
#[inline]
pub fn auto_similarity(l: f32, ch: [f32; 3], rl: f32, rch: [f32; 3]) -> f32 {
    let dl = (l - rl) / AUTO_TOL_EV;
    let dc = ((ch[0] - rch[0]).powi(2) + (ch[1] - rch[1]).powi(2) + (ch[2] - rch[2]).powi(2)).sqrt() / AUTO_TOL_CHROMA;
    1.0 - smooth(0.5, 1.0, (dl * dl + dc * dc).sqrt())
}

/// The output pixel a dab at `d` samples its reference colour from.
#[inline]
pub fn dab_pixel(d: Point, w: usize, h: usize) -> usize {
    let x = (d.x.floor().max(0.0) as usize).min(w - 1);
    let y = (d.y.floor().max(0.0) as usize).min(h - 1);
    y * w + x
}

/// Guided-filter refinement of an Auto Mask stroke of radius `r` px: (sigma px, epsilon EV²). The
/// stroke keeps the larger of its own and the refined alpha.
pub fn auto_refine(r: f64) -> (f32, f32) {
    ((0.25 * r).max(1.0) as f32, 0.02)
}

/// Guided filter of `p` steered by `guide` (He et al.), clamped to 0..1: `p`'s edges snap to the
/// guide's.
pub fn guided_cross(guide: &GrayFrame, p: &GrayFrame, sigma: f32, eps: f32) -> GrayFrame {
    GrayFrame {
        width: p.width,
        height: p.height,
        data: li_matte::matting::guided_filter_gaussian(&guide.data, &p.data, p.width, p.height, sigma, eps),
    }
}

/// A cross guided filter's linear model at each pixel (`q = a · guide + b`, coefficients averaged
/// over the windows that hold the pixel), the window mean of `p`, and how much of an edge the guide
/// has there (`var / (var + eps)`, averaged like the coefficients: 0 where the guide is flat and
/// the model is only a blur). Gaussian windows of `sigma` px.
struct CrossModel {
    a: GrayFrame,
    b: GrayFrame,
    mean: GrayFrame,
    edge: GrayFrame,
}

fn cross_model(guide: &GrayFrame, p: &GrayFrame, sigma: f32, eps: f32) -> CrossModel {
    use crate::blur::gaussian;
    let mi = gaussian(guide, sigma);
    let mp = gaussian(p, sigma);
    let cip = gaussian(&guide.zip_map(p, |g, v| g * v), sigma);
    let cii = gaussian(&guide.map(|g| g * g), sigma);
    let mut a = GrayFrame::new(p.width, p.height);
    let mut b = GrayFrame::new(p.width, p.height);
    let mut edge = GrayFrame::new(p.width, p.height);
    for i in 0..p.data.len() {
        let var = (cii.data[i] - mi.data[i] * mi.data[i]).max(0.0);
        let k = (cip.data[i] - mi.data[i] * mp.data[i]) / (var + eps);
        a.data[i] = k;
        b.data[i] = mp.data[i] - k * mi.data[i];
        edge.data[i] = var / (var + eps);
    }
    CrossModel { a: gaussian(&a, sigma), b: gaussian(&b, sigma), mean: mp, edge: gaussian(&edge, sigma) }
}

/// A cross guided filter in its subsampled form (He and Sun, "Fast Guided Filter", 2015, at
/// [`crate::local::guided_fast_step`]), in place and unclamped, for a `p` that is smooth at the
/// window's scale (a mask enlarged from a model's grid): the linear model is fitted on both planes
/// box-reduced, sampled bilinearly and applied to the full-resolution guide, which is where the
/// edge comes from. A pixel moves to the filtered value by `weight` of its window mean of `p`
/// times how much of an edge the guide has there (0 keeps it exactly).
fn guided_cross_fast(guide: &GrayFrame, p: &mut GrayFrame, sigma: f32, eps: f32, weight: impl Fn(f32) -> f32 + Sync + Send) {
    use li_raster::resample::Filter;
    let (w, h) = (p.width, p.height);
    if guide.width != w || guide.height != h || w == 0 || h == 0 || !sigma.is_finite() {
        return;
    }
    // (a window past the whole frame fits one model to it all)
    let sigma = sigma.clamp(0.5, w.max(h) as f32);
    let s = crate::local::guided_fast_step(sigma);
    let (lw, lh) = (w.div_ceil(s).max(1), h.div_ceil(s).max(1));
    let g = cross_model(&guide.resize(lw, lh, Filter::Box), &p.resize(lw, lh, Filter::Box), sigma / s as f32, eps);
    // (the reduced planes span the same frame: their pixel per full pixel)
    let (kx, ky) = (lw as f32 / w as f32, lh as f32 / h as f32);
    for_rows(&mut p.data, w, |y, row| {
        let fy = (y as f32 + 0.5) * ky;
        for (x, (v, i)) in row.iter_mut().zip(guide.row(y)).enumerate() {
            let fx = (x as f32 + 0.5) * kx;
            let k = weight(bilinear(&g.mean, fx, fy));
            // (no edge in the photo: nothing to follow, keep the sample)
            let k = if k > 0.0 { k * smooth(0.05, 1.0, bilinear(&g.edge, fx, fy)) } else { 0.0 };
            if k > 0.0 {
                let q = bilinear(&g.a, fx, fy) * i + bilinear(&g.b, fx, fy);
                *v += (q - *v) * k;
            }
        }
    });
}

/// Whether the strokes of one brush mask hold more dabs than the mask's shared budget
/// ([`MAX_STROKE_DABS`]), so that rasterizing it would leave later strokes (an erase among them)
/// unapplied. Callers that can fail check this and report an error rather than render a wrong mask.
pub fn brush_over_budget(strokes: &[BrushStroke], frame: &Frame, w: usize, h: usize) -> bool {
    let mut room = MAX_STROKE_DABS;
    for s in strokes {
        if s.points.is_empty() {
            continue;
        }
        if room == 0 {
            return true;
        }
        let n = brush_dabs_within(s, frame, w, h, room).dabs.len();
        // the budget is exactly filled, or the stroke was cut off at it: one more dab says which (a
        // stroke at its own cap is cut off, whatever it would have held)
        if n >= room && (room >= MAX_STROKE_DABS || brush_dabs_within(s, frame, w, h, room + 1).dabs.len() > room) {
            return true;
        }
        room -= n;
    }
    false
}

/// Stamp brush strokes into `out` (max-combine; erase strokes subtract). Auto Mask strokes weight
/// each dab by [`auto_similarity`] to the pixel under its centre and are refined with
/// [`guided_cross`] on log luminance.
fn rasterize_brush(strokes: &[BrushStroke], frame: &Frame, w: usize, h: usize, img: &RgbFrame, log_l: &GrayFrame, out: &mut GrayFrame) {
    if w == 0 || h == 0 {
        return;
    }
    // one dab budget for the whole mask, as the GPU path keeps: a stroke's own cap alone let a
    // thousand far-flung two-point strokes build and stamp a billion dabs
    let mut room = MAX_STROKE_DABS;
    for s in strokes {
        if room == 0 {
            break;
        }
        let bd = brush_dabs_within(s, frame, w, h, room);
        let BrushDabs { ref dabs, r, hard, density: dens, erase, auto, .. } = bd;
        room = room.saturating_sub(dabs.len());
        // a `one_edge` stroke's build-up goes in `stroke_alpha` until its edge is put on; the edge
        // plane holds only the pixels the stroke reaches
        let mut stroke_alpha = GrayFrame::new(w, h);
        let (xs, ys) = if bd.one_edge() { dabs_pixels(dabs, r, w, h) } else { (0..0, 0..0) };
        let mut edge = GrayFrame::new(xs.len(), ys.len());
        for (k, d) in dabs.iter().enumerate() {
            let flow = bd.dab_flow(k);
            let refc = auto.then(|| {
                let j = dab_pixel(*d, w, h);
                (log_l.data[j], chromaticity(img.data[j]))
            });
            stamp_dab(*d, r, hard, w, h, |x, y, falloff| {
                let i = y * w + x;
                let v = &mut stroke_alpha.data[i];
                if bd.one_edge() {
                    feather_dab(v, &mut edge.data[(y - ys.start) * xs.len() + x - xs.start], falloff, flow);
                } else {
                    let similar = refc.map_or(1.0, |(rl, rch)| auto_similarity(log_l.data[i], chromaticity(img.data[i]), rl, rch));
                    *v = accumulate(*v, falloff * similar, flow, dens);
                }
            });
        }
        for (y, row) in ys.clone().zip(edge.data.chunks_exact(xs.len().max(1))) {
            for (v, e) in stroke_alpha.data[y * w + xs.start..].iter_mut().zip(row) {
                *v = stroke_coverage(*v, *e, dens);
            }
        }
        if auto {
            let (sigma, eps) = auto_refine(r);
            let q = guided_cross(log_l, &stroke_alpha, sigma, eps);
            // the refinement fills gaps along edges; it never takes paint away
            stroke_alpha = stroke_alpha.zip_map(&q, f32::max);
        }
        for (o, a) in out.data.iter_mut().zip(&stroke_alpha.data) {
            *o = if erase { *o * (1.0 - a) } else { o.max(*a) };
        }
    }
}

#[cfg(test)]
mod tests;
