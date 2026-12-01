//! Adapted from VectorCraft `crates/pathops/src/boolean.rs` at d522c1d7be4035bd4f4a84cd6ebfca44f5155092.
//! Copyright (c) 2026 ArtCraft Team and the VectorCraft contributors.
//! SPDX-License-Identifier: MIT OR Apache-2.0
//! See licenses/vectorcraft-{LICENSE-MIT,LICENSE-APACHE,NOTICE}.
//!
//! Curve-preserving boolean operations built on `linesweeper`'s robust sweep-line topology.
//!
//! Inputs are converted to closed [`BezPath`]s (open subpaths are implicitly closed, as a filled
//! open path is painted in Illustrator). The sweep splits curves at intersections and y-extrema;
//! [`tidy_segments`] then re-joins pieces that came from the same smooth curve by refitting, so
//! results have roughly as few anchors as the inputs.

use std::collections::BTreeSet;

use crate::geom::{Anchor, FillRule, PathData, SubPath};
use kurbo::{BezPath, CubicBez, ParamCurve, PathSeg, Point, Shape as _};
use linesweeper::topology::{ContourIdx, Contours, Topology, WindingNumber};

use crate::PathOpsError;
use crate::kernel::fit::{end_tangent, fit_single, is_straight, sample, start_tangent};
use crate::kernel::planar::{MAX_SWEEP_VALUE_BYTES, check_sweep_size};

/// Default curve-refit tolerance (document points) used to merge split curve pieces back together.
/// Similar in spirit to Illustrator's Pathfinder "Precision" option (0.028 pt).
pub const DEFAULT_PRECISION: f64 = 0.01;

/// Binary boolean operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoolOp {
    /// A ∪ B
    Union,
    /// A ∩ B
    Intersect,
    /// A − B
    Difference,
    /// A ⊕ B (symmetric difference)
    Xor,
}

impl BoolOp {
    /// Evaluate the operation on "inside A" / "inside B" flags.
    pub fn apply(self, a: bool, b: bool) -> bool {
        match self {
            BoolOp::Union => a || b,
            BoolOp::Intersect => a && b,
            BoolOp::Difference => a && !b,
            BoolOp::Xor => a != b,
        }
    }
}

pub(crate) fn inside(rule: FillRule, w: i32) -> bool {
    match rule {
        FillRule::NonZero => w != 0,
        FillRule::EvenOdd => w % 2 != 0,
    }
}

/// Winding numbers for an arbitrary number of input sets (tag = input index).
#[derive(Clone, Debug, Default)]
pub(crate) struct Multi(pub(crate) Vec<i32>);

impl Multi {
    fn get(&self, i: usize) -> i32 {
        self.0.get(i).copied().unwrap_or(0)
    }
}

impl PartialEq for Multi {
    fn eq(&self, other: &Self) -> bool {
        let n = self.0.len().max(other.0.len());
        (0..n).all(|i| self.get(i) == other.get(i))
    }
}
impl Eq for Multi {}

impl std::ops::Add for Multi {
    type Output = Multi;
    fn add(mut self, rhs: Self) -> Multi {
        self += rhs;
        self
    }
}

impl std::ops::AddAssign for Multi {
    fn add_assign(&mut self, rhs: Self) {
        if self.0.len() < rhs.0.len() {
            self.0.resize(rhs.0.len(), 0);
        }
        for (a, b) in self.0.iter_mut().zip(rhs.0) {
            *a += b;
        }
    }
}

impl WindingNumber for Multi {
    type Tag = usize;
    fn single(tag: usize, positive: bool) -> Self {
        let mut v = vec![0; tag + 1];
        v[tag] = if positive { 1 } else { -1 };
        Multi(v)
    }
    fn of_tag(&self, tag: usize) -> Self {
        let mut v = vec![0; tag + 1];
        v[tag] = self.get(tag);
        Multi(v)
    }
}

/// Convert a (filled) path to a closed BezPath: every subpath with ≥ 2 anchors is closed.
pub(crate) fn fill_bezpath(p: &PathData) -> BezPath {
    let mut bp = BezPath::new();
    for sp in &p.subpaths {
        if sp.anchors.len() < 2 {
            continue;
        }
        if sp.closed {
            sp.to_bezpath_into(&mut bp);
        } else {
            let mut c = sp.clone();
            c.closed = true;
            c.to_bezpath_into(&mut bp);
        }
    }
    bp
}

/// Sweep tolerance for a set of paths (same scaling rule as linesweeper's own `binary_op`).
pub(crate) fn eps_for<'a>(paths: impl IntoIterator<Item = &'a BezPath>) -> Result<f64, PathOpsError> {
    let mut m: f64 = 0.0;
    let mut bounds: Option<kurbo::Rect> = None;
    for p in paths {
        for el in p.elements() {
            for pt in el_points(el) {
                if !pt.x.is_finite() || !pt.y.is_finite() {
                    return Err(PathOpsError::NonFinite);
                }
                m = m.max(pt.x.abs()).max(pt.y.abs());
                bounds = Some(bounds.map_or(kurbo::Rect::from_points(pt, pt), |r| r.union_pt(pt)));
            }
        }
    }
    let span = bounds.map_or(0.0, |r| r.width().max(r.height()));
    // Keep the upstream document-scale tolerance; scale its floor for tiny/huge
    // drawings to avoid collapsed tiny contours or excessive root subdivisions.
    let floor = if !(0.01..=1e4).contains(&span) { (span * 1e-8).max(1e-12) } else { 1e-6 };
    let rounding = m * f64::EPSILON * 64.0;
    // Past a document unit, features thinner than the sweep's rounding collapse and the call would
    // answer `Ok` with part or all of the art gone. Refuse, so callers keep the original. The
    // floor above scales with the drawing, so it erases nothing a drawing that size keeps.
    if rounding > MAX_SWEEP_ROUNDING {
        return Err(PathOpsError::Degenerate);
    }
    Ok(rounding.max(floor))
}

/// The widest rounding tolerance [`eps_for`] accepts: one document unit, reached by coordinates of
/// about 7e13.
const MAX_SWEEP_ROUNDING: f64 = 1.0;

fn el_points(el: &kurbo::PathEl) -> impl Iterator<Item = Point> {
    use kurbo::PathEl::*;
    let v: [Option<Point>; 3] = match *el {
        MoveTo(p) | LineTo(p) => [Some(p), None, None],
        QuadTo(a, b) => [Some(a), Some(b), None],
        CurveTo(a, b, c) => [Some(a), Some(b), Some(c)],
        ClosePath => [None, None, None],
    };
    v.into_iter().flatten()
}

/// Make edges that rise by less than the sweep tolerance `eps` exactly horizontal.
///
/// The sweep orders a curve against another segment over a y-span shorter than `eps` by bounding
/// boxes alone, so an almost-horizontal edge (typically a boolean result's edge whose end, an
/// intersection point, is a rounding error off the input's horizontal) can be mis-ordered against
/// a curve it passes and the output loses a corner; exact horizontals are handled exactly. So
/// on-curve y coordinates within `eps` of each other snap to one value (the lowest of each
/// cluster, keeping distinct values at least `eps` apart), handles move with their anchors, and a
/// handle within `eps` of its anchor's height is levelled with it (no y-extremum is left in a
/// sub-`eps` sliver of a curve). Anchors move by less than `eps` and handles by less than `2·eps`,
/// the order of the sweep's own tolerance.
pub(crate) fn snap_horizontals(paths: &mut [&mut BezPath], eps: f64) {
    use kurbo::PathEl::*;
    let mut ys: Vec<f64> = paths.iter().flat_map(|p| p.elements().iter().filter_map(kurbo::PathEl::end_point)).map(|p| p.y).collect();
    ys.sort_by(f64::total_cmp);
    ys.dedup();
    let mut start = f64::NEG_INFINITY;
    let levels: Vec<f64> = ys
        .iter()
        .map(|&y| {
            if y - start >= eps {
                start = y;
            }
            start
        })
        .collect();
    let snap = |p: &mut Point| {
        let y = levels[ys.partition_point(|&v| v < p.y)];
        let moved = y - p.y;
        p.y = y;
        moved
    };
    // Shift a handle with its anchor, then level it with the anchor when within `eps`.
    let follow = |h: &mut Point, anchor: Point, moved: f64| {
        h.y += moved;
        if (h.y - anchor.y).abs() < eps {
            h.y = anchor.y;
        }
    };
    for p in paths.iter_mut() {
        // The current point (snapped) and how far snapping moved it; the subpath's start.
        let (mut cur, mut moved, mut first) = (Point::ZERO, 0.0, Point::ZERO);
        for el in p.elements_mut() {
            match el {
                MoveTo(q) => {
                    moved = snap(q);
                    (cur, first) = (*q, *q);
                }
                LineTo(q) => {
                    moved = snap(q);
                    cur = *q;
                }
                QuadTo(c, q) => {
                    let m = snap(q);
                    follow(c, cur, moved);
                    follow(c, *q, 0.0);
                    (cur, moved) = (*q, m);
                }
                CurveTo(c1, c2, q) => {
                    let m = snap(q);
                    follow(c1, cur, moved);
                    follow(c2, *q, m);
                    (cur, moved) = (*q, m);
                }
                ClosePath => {
                    // A later segment without a MoveTo starts from the subpath's (snapped) start.
                    (cur, moved) = (first, 0.0);
                }
            }
        }
    }
}

/// An arrangement (planar subdivision) of N filled paths.
pub(crate) struct Arrangement {
    pub(crate) top: Topology<Multi>,
    pub(crate) rules: Vec<FillRule>,
    /// Output cleanup that keeps the inputs' anchors.
    pub(crate) tidy: Tidy,
}

/// Output cleanup settings: refit `precision`, and anchor positions that must survive (the
/// inputs' own anchors — only joints the sweep introduced are merged away).
#[derive(Clone, Debug, Default)]
pub(crate) struct Tidy {
    pub(crate) precision: f64,
    sliver_precision: f64,
    optimal_refit: bool,
    keep: Vec<Point>,
    /// Input curves (with inflated bounds) used to rebuild split pieces exactly.
    curves: Vec<(kurbo::Rect, CubicBez)>,
}

impl Tidy {
    /// Merge any smooth joint.
    pub(crate) fn free(precision: f64) -> Self {
        Self { precision, sliver_precision: precision, optimal_refit: false, keep: Vec::new(), curves: Vec::new() }
    }
    /// Refit freely, but discard only sweep-scale debris, not legitimate thin contours.
    pub(crate) fn free_for<'a>(precision: f64, paths: impl IntoIterator<Item = &'a BezPath>) -> Self {
        Self { sliver_precision: eps_for(paths).unwrap_or(precision).min(precision), ..Self::free(precision) }
    }
    /// Keep every on-curve point of `paths`.
    pub(crate) fn keeping<'a>(precision: f64, paths: impl IntoIterator<Item = &'a BezPath>) -> Self {
        let paths: Vec<&BezPath> = paths.into_iter().collect();
        let sliver_precision = eps_for(paths.iter().copied()).unwrap_or(precision).min(precision);
        let mut keep = Vec::new();
        let mut curves = Vec::new();
        for p in paths {
            for s in p.segments() {
                let seg = to_seg(s);
                keep.push(seg.c.p0);
                if !seg.line {
                    let r = seg.c.bounding_box().inflate(1e-6, 1e-6);
                    curves.push((r, seg.c));
                }
            }
        }
        keep.sort_by(|a, b| a.x.total_cmp(&b.x));
        Self { precision, sliver_precision, optimal_refit: false, keep, curves }
    }
    fn is_kept(&self, p: Point) -> bool {
        let tol = self.sliver_precision * 4.;
        let lo = self.keep.partition_point(|q| q.x < p.x - tol);
        self.keep[lo..].iter().take_while(|q| q.x <= p.x + tol).any(|q| (q.y - p.y).abs() <= tol)
    }
}

/// Most chords the flattened retry of a failed sweep may hold.
const MAX_FALLBACK_CHORDS: usize = 8192;

/// Flatten `paths` for the retry; refused when they need more than [`MAX_FALLBACK_CHORDS`] chords.
fn flatten_fallback(paths: &[(BezPath, FillRule)], extent: f64) -> Result<Vec<(BezPath, FillRule)>, PathOpsError> {
    let mut segments = 0usize;
    let flattened: Vec<_> = paths
        .iter()
        .map(|(p, r)| {
            let mut flat = BezPath::new();
            crate::geom::bez::flatten(p.iter(), (DEFAULT_PRECISION * 0.1).max(extent * 1e-6), |el| {
                if matches!(el, kurbo::PathEl::LineTo(_)) {
                    segments += 1;
                }
                if segments <= MAX_FALLBACK_CHORDS {
                    flat.push(el);
                }
            });
            (flat, *r)
        })
        .collect();
    if segments > MAX_FALLBACK_CHORDS {
        return Err(PathOpsError::Degenerate);
    }
    Ok(flattened)
}

/// Most edges an arrangement's sweep may add to its paths' own segments.
const MAX_ARRANGEMENT_CUTS: usize = 1 << 20;
/// Two cubics meet at most nine times, and each meeting adds two edges.
const MOST_CUTS_PER_PAIR: usize = 18;

/// What one edge of a sweep over `paths` keeps: a dense `Multi` on either side, whatever its
/// place in the sweep line.
fn sweep_edge_bytes(paths: &[(BezPath, FillRule)]) -> usize {
    2 * size_of::<i32>() * paths.len()
}

/// Whether a sweep of `paths` could pass the arrangement limits, so that a trial sweep must check
/// it first. The sweep moves points by a few `eps` and cuts what they land on, so overlapping
/// bounds alone would undercount.
fn may_reach_limits(paths: &[(BezPath, FillRule)], eps: f64) -> bool {
    let close_pairs = crate::budget::pairs_within(paths.iter().map(|(path, _)| path), 16.0 * eps, MAX_ARRANGEMENT_CUTS / MOST_CUTS_PER_PAIR);
    close_pairs.is_none_or(|pairs| (pairs * MOST_CUTS_PER_PAIR).saturating_mul(sweep_edge_bytes(paths)) > MAX_SWEEP_VALUE_BYTES)
}

impl Arrangement {
    pub(crate) fn new(paths: Vec<(BezPath, FillRule)>) -> Result<Self, PathOpsError> {
        Self::new_budgeted(paths, crate::budget::MAX_SEGMENT_PAIRS)
    }

    /// An arrangement whose every sweep is refused past `cap` overlapping segment pairs.
    pub(crate) fn new_budgeted(mut paths: Vec<(BezPath, FillRule)>, cap: usize) -> Result<Self, PathOpsError> {
        let eps = eps_for(paths.iter().map(|p| &p.0))?;
        snap_horizontals(&mut paths.iter_mut().map(|p| &mut p.0).collect::<Vec<_>>(), eps);
        let edge_bytes = sweep_edge_bytes(&paths);
        let sweep = |paths: &[(BezPath, FillRule)]| {
            crate::budget::charge_sweep(paths.iter().map(|(path, _)| path), cap)?;
            // Art that cannot reach the limits is not swept twice.
            let may_refuse = may_reach_limits(paths, eps);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if may_refuse {
                    check_sweep_size(paths.iter().map(|(path, _)| path), eps, MAX_ARRANGEMENT_CUTS, |_| edge_bytes)?;
                }
                Topology::<Multi>::from_paths(paths.iter().enumerate().map(|(i, (p, _))| (p, i)), eps).map_err(|_| PathOpsError::OpenPath)
            }))
            .map_err(|_| PathOpsError::Degenerate)?
        };
        let mut flattened_fallback = false;
        let top = match sweep(&paths) {
            Ok(top) => top,
            Err(PathOpsError::TooComplex) => return Err(PathOpsError::TooComplex),
            Err(_) => {
                // Retry ladder: snap-round, then sweep flattened polygons.
                // Never retry invalid coordinates. Keep the original input untouched.
                let extent = paths
                    .iter()
                    .map(|(p, _)| {
                        let r = p.bounding_box();
                        r.width().max(r.height())
                    })
                    .fold(0.0, f64::max);
                let grid = (DEFAULT_PRECISION * 10.0).min(extent * 1e-6).max(eps);
                let snapped: Vec<_> = paths
                    .iter()
                    .map(|(p, r)| {
                        let mut p = p.clone();
                        for el in p.elements_mut() {
                            let round = |q: &mut Point| {
                                q.x = (q.x / grid).round() * grid;
                                q.y = (q.y / grid).round() * grid;
                            };
                            match el {
                                kurbo::PathEl::MoveTo(p) | kurbo::PathEl::LineTo(p) => round(p),
                                kurbo::PathEl::QuadTo(a, b) => {
                                    round(a);
                                    round(b);
                                }
                                kurbo::PathEl::CurveTo(a, b, c) => {
                                    round(a);
                                    round(b);
                                    round(c);
                                }
                                kurbo::PathEl::ClosePath => {}
                            }
                        }
                        (p, *r)
                    })
                    .collect();
                match sweep(&snapped) {
                    Ok(top) => {
                        paths = snapped;
                        top
                    }
                    Err(PathOpsError::TooComplex) => return Err(PathOpsError::TooComplex),
                    Err(_) => {
                        // Bound the fallback arrangement: pathological self-crossing curves can
                        // otherwise create millions of polygon intersections and exhaust RAM.
                        let flattened = flatten_fallback(&paths, extent)?;
                        let top = sweep(&flattened)?;
                        paths = flattened;
                        flattened_fallback = true;
                        top
                    }
                }
            }
        };
        let mut tidy = Tidy::keeping(DEFAULT_PRECISION, paths.iter().map(|p| &p.0));
        tidy.optimal_refit = flattened_fallback;
        Ok(Self { top, rules: paths.iter().map(|p| p.1).collect(), tidy })
    }

    pub(crate) fn mask(&self, w: &Multi) -> Vec<bool> {
        self.rules.iter().enumerate().map(|(i, &r)| inside(r, w.get(i))).collect()
    }

    pub(crate) fn contours(&self, pred: impl Fn(&[bool]) -> bool) -> Result<Contours, PathOpsError> {
        self.contours_for(|w| pred(&self.mask(w)))
    }

    pub(crate) fn contours_for(&self, pred: impl Fn(&Multi) -> bool) -> Result<Contours, PathOpsError> {
        // Construction can succeed while the upstream contour merger still rejects a
        // degenerate loop. Preserve that failure through every checked operation.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.top.contours(pred))).map_err(|_| PathOpsError::Degenerate)
    }

    /// All distinct non-empty coverage masks that occur next to some edge, sorted.
    pub(crate) fn distinct_masks(&self) -> Vec<Vec<bool>> {
        let mut set = BTreeSet::new();
        for s in self.top.segment_indices() {
            let h = s.first_half();
            for w in [self.top.winding_clockwise(h), self.top.winding_counter_clockwise(h)] {
                let m = self.mask(w);
                if m.iter().any(|&b| b) {
                    set.insert(m);
                }
            }
        }
        set.into_iter().collect()
    }

    /// Vertices where three or more edges meet (true intersections / touch points).
    pub(crate) fn junctions(&self) -> Vec<Point> {
        let mut count: std::collections::HashMap<(u64, u64), (usize, Point)> = std::collections::HashMap::new();
        for s in self.top.segment_indices() {
            for h in [s.first_half(), s.second_half()] {
                let p = self.top.point(h).to_kurbo();
                count.entry((p.x.to_bits(), p.y.to_bits())).or_insert((0, p)).0 += 1;
            }
        }
        let mut v: Vec<Point> = count.into_values().filter(|(c, _)| *c >= 3).map(|(_, p)| p).collect();
        v.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        v
    }
}

/// Convert selected contours into a tidy compound path.
pub(crate) fn contours_to_path(c: &Contours, idx: impl IntoIterator<Item = ContourIdx>, tidy: &Tidy) -> PathData {
    let mut subpaths = Vec::new();
    for i in idx {
        if is_sliver(&c[i].path, tidy.precision.min(tidy.sliver_precision)) {
            continue;
        }
        if let Some(sp) = tidy_bezpath(&c[i].path, tidy) {
            subpaths.push(sp);
        }
    }
    let result = PathData::new(subpaths);
    if tidy.optimal_refit { crate::kernel::edit::simplify(&result, tidy.precision) } else { result }
}

pub(crate) fn all_contours_to_path(c: &Contours, tidy: &Tidy) -> PathData {
    contours_to_path(c, (0..c.contours().count()).map(ContourIdx), tidy)
}

/// Contours whose mean width (2·area / perimeter) is below `precision` are numerical debris
/// (e.g. the lens left between two coincident curves) and are dropped, like Illustrator's
/// Pathfinder precision setting does.
pub(crate) fn is_sliver(bp: &BezPath, precision: f64) -> bool {
    let bounds = bp.bounding_box();
    let a = (kurbo::Affine::translate((-bounds.x0, -bounds.y0)) * bp).area().abs();
    let per = bp.perimeter(1e-6);
    per <= 0.0 || 2.0 * a / per < precision
}

/// One segment of a path: a cubic plus whether it is a straight line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seg {
    pub(crate) c: CubicBez,
    pub(crate) line: bool,
}

impl Seg {
    pub(crate) fn line(a: Point, b: Point) -> Self {
        Self { c: CubicBez::new(a, a, b, b), line: true }
    }
}

pub(crate) fn to_seg(s: PathSeg) -> Seg {
    match s {
        PathSeg::Line(l) => Seg::line(l.p0, l.p1),
        PathSeg::Quad(q) => {
            let c = q.raise();
            Seg { c, line: is_straight(&c, 1e-9) }
        }
        PathSeg::Cubic(c) => Seg { c, line: is_straight(&c, 1e-9 * (1.0 + c.p0.distance(c.p3))) },
    }
}

fn tidy_bezpath(bp: &BezPath, tidy: &Tidy) -> Option<SubPath> {
    let segs: Vec<Seg> = bp.segments().map(to_seg).collect();
    let segs = tidy_segments(segs, true, tidy);
    segs_to_subpath(&segs, true)
}

/// Build a subpath from a chain of segments.
pub(crate) fn segs_to_subpath(segs: &[Seg], closed: bool) -> Option<SubPath> {
    if segs.is_empty() {
        return None;
    }
    let split;
    let segs = if closed && segs.len() == 1 && !segs[0].line {
        split = [Seg { c: segs[0].c.subsegment(0.0..0.5), line: false }, Seg { c: segs[0].c.subsegment(0.5..1.0), line: false }];
        &split[..]
    } else {
        segs
    };
    let n = segs.len();
    let mut anchors = Vec::with_capacity(n + 1);
    for i in 0..n {
        let s = segs[i];
        let p = s.c.p0;
        let h_out = if s.line { p } else { s.c.p1 };
        let h_in = if i == 0 && !closed {
            p
        } else {
            let prev = segs[(i + n - 1) % n];
            if prev.line { p } else { prev.c.p2 }
        };
        anchors.push(Anchor::with_handles(p, h_in, h_out));
    }
    if !closed {
        let last = segs[n - 1];
        let p = last.c.p3;
        let h_in = if last.line { p } else { last.c.p2 };
        anchors.push(Anchor::with_handles(p, h_in, p));
    }
    if closed && anchors.len() < 2 {
        return None;
    }
    Some(SubPath::new(anchors, closed))
}

/// Merge segments that were split from one curve (or collinear lines) back together, dropping
/// degenerate pieces. `closed` segments form a loop.
pub(crate) fn tidy_segments(segs: Vec<Seg>, closed: bool, tidy: &Tidy) -> Vec<Seg> {
    let scale = segs.iter().map(|s| s.c.p0.distance(s.c.p3)).fold(0.0, f64::max);
    let tiny = (scale * 1e-9).max(1e-9);
    let mut segs: Vec<Seg> = segs
        .into_iter()
        .filter(|s| {
            let r = kurbo::Rect::from_points(s.c.p0, s.c.p3).union_pt(s.c.p1).union_pt(s.c.p2);
            r.width() + r.height() > tiny
        })
        .collect();
    let n = segs.len();
    if n < 2 {
        return segs;
    }
    // Joint i sits at the start of segment i.
    let mergeable = |a: &Seg, b: &Seg| -> bool {
        if a.line != b.line || tidy.is_kept(b.c.p0) {
            return false;
        }
        let ta = end_tangent(&a.c);
        let tb = start_tangent(&b.c);
        ta.dot(tb) > 0.9998 && ta.cross(tb).abs() < 0.02
    };
    if closed {
        // Rotate so we start at a real corner (if there is one).
        if let Some(k) = (0..n).find(|&i| !mergeable(&segs[(i + n - 1) % n], &segs[i])) {
            segs.rotate_left(k);
        }
    }
    // Try the complete smooth run first. Failed fits split in half, so each level
    // samples O(n) pieces rather than repeatedly refitting a growing prefix.
    fn merge_run(run: &[Seg], tidy: &Tidy, out: &mut Vec<Seg>) {
        if run.len() == 1 {
            out.push(run[0]);
        } else if let Some(segment) = try_merge(run, tidy) {
            out.push(segment);
        } else {
            let middle = run.len() / 2;
            merge_run(&run[..middle], tidy, out);
            merge_run(&run[middle..], tidy, out);
        }
    }
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        let mut j = i + 1;
        while j < n && mergeable(&segs[j - 1], &segs[j]) {
            j += 1;
        }
        merge_run(&segs[i..j], tidy, &mut out);
        i = j;
    }
    out
}

fn try_merge(run: &[Seg], tidy: &Tidy) -> Option<Seg> {
    let precision = tidy.precision;
    let first = run[0].c;
    let last = run[run.len() - 1].c;
    if run[0].line {
        let chord = last.p3 - first.p0;
        let len = chord.hypot();
        if len < 1e-12 {
            return None;
        }
        let ok = run.iter().all(|s| ((s.c.p3 - first.p0).cross(chord) / len).abs() <= precision * 0.5);
        return ok.then(|| Seg::line(first.p0, last.p3));
    }
    if let Some(c) = exact_merge(run, tidy) {
        return Some(Seg { c, line: false });
    }
    let mut pts = Vec::with_capacity(run.len() * 12 + 1);
    for (k, s) in run.iter().enumerate() {
        sample(&s.c, 12, &mut pts, k == 0);
    }
    let (c, err, _) = fit_single(&pts, start_tangent(&first), end_tangent(&last));
    use kurbo::ParamCurveNearest;
    let close = |a: &CubicBez, b: &CubicBez| (0..=32).all(|i| b.nearest(a.eval(i as f64 / 32.), 1e-9).distance_sq <= (precision * 0.5).powi(2));
    let returns_to_run = (0..=64).all(|i| run.iter().any(|s| s.c.nearest(c.eval(i as f64 / 64.), 1e-9).distance_sq <= (precision * 0.5).powi(2)));
    if err > precision || !returns_to_run || run.iter().any(|s| !close(&s.c, &c)) {
        return None;
    }
    Some(Seg { c, line: false })
}

/// If every piece of `run` lies on one input cubic, return the exact sub-curve spanning the run.
fn exact_merge(run: &[Seg], tidy: &Tidy) -> Option<CubicBez> {
    use kurbo::{ParamCurve, ParamCurveNearest};
    let a = run[0].c.p0;
    let b = run[run.len() - 1].c.p3;
    for (r, c) in &tidy.curves {
        if !r.contains(a) || !r.contains(b) {
            continue;
        }
        let span = c.bounding_box().width().max(c.bounding_box().height());
        let magnitude = [c.p0, c.p1, c.p2, c.p3].iter().map(|p| p.x.abs().max(p.y.abs())).fold(1., f64::max);
        let tol = (span * 1e-7).max(magnitude * f64::EPSILON * 64.).max(1e-12);
        // A self-crossing cubic can reach one point at two different parameters.
        // Nearest alone picks one branch arbitrarily, so enumerate all endpoint roots.
        let parameters = |p: Point| {
            let controls = [c.p0 - p, c.p1 - p, c.p2 - p, c.p3 - p];
            let use_x = controls.iter().map(|p| p.x.abs()).fold(0., f64::max) >= controls.iter().map(|p| p.y.abs()).fold(0., f64::max);
            let q = controls.map(|p| if use_x { p.x } else { p.y });
            let mut ts: Vec<f64> = kurbo::common::solve_cubic(q[0], 3. * (q[1] - q[0]), 3. * (q[0] - 2. * q[1] + q[2]), -q[0] + 3. * q[1] - 3. * q[2] + q[3])
                .into_iter()
                .filter(|t| (-1e-10..=1. + 1e-10).contains(t))
                .map(|t| t.clamp(0., 1.))
                .filter(|t| c.eval(*t).distance(p) <= tol)
                .collect();
            // Endpoints and near-degenerate polynomial roots need exact candidates too.
            for t in [0., 1., c.nearest(p, 1e-12).t] {
                if c.eval(t).distance(p) <= tol && !ts.iter().any(|old| (old - t).abs() < 1e-10) {
                    ts.push(t);
                }
            }
            ts
        };
        for ta in parameters(a) {
            for tb in parameters(b) {
                if (ta - tb).abs() < 1e-12 {
                    continue;
                }
                let sub = if ta < tb {
                    c.subsegment(ta..tb)
                } else {
                    let reverse = c.subsegment(tb..ta);
                    CubicBez::new(reverse.p3, reverse.p2, reverse.p1, reverse.p0)
                };
                let covered = run.iter().all(|piece| [0.25, 0.5, 0.75].iter().all(|t| sub.nearest(piece.c.eval(*t), 1e-12).distance_sq.sqrt() <= tol * 10.))
                    && [0.25, 0.5, 0.75].iter().all(|t| run.iter().any(|piece| piece.c.nearest(sub.eval(*t), 1e-12).distance_sq.sqrt() <= tol * 10.));
                if covered {
                    return Some(CubicBez::new(a, sub.p1, sub.p2, b));
                }
            }
        }
    }
    None
}

/// Resolve self-intersections / overlaps of a single filled path into simple, consistently
/// oriented contours (outer contours and holes).
pub fn normalize(path: &PathData, rule: FillRule) -> PathData {
    try_normalize(path, rule).unwrap_or_default()
}

/// Fallible [`normalize`].
pub fn try_normalize(path: &PathData, rule: FillRule) -> Result<PathData, PathOpsError> {
    let bp = fill_bezpath(path);
    let arr = Arrangement::new(vec![(bp, rule)])?;
    Ok(all_contours_to_path(&arr.contours(|m| m[0])?, &arr.tidy))
}

pub(crate) fn normalize_bez(bp: &BezPath, rule: FillRule) -> Result<Contours, PathOpsError> {
    let arr = Arrangement::new(vec![(bp.clone(), rule)])?;
    arr.contours(|m| m[0])
}

/// Boolean operation between two filled paths. Invalid input returns an empty path;
/// a failed sweep preserves the first input. Use `try_boolean` to handle failures explicitly.
pub fn boolean(a: &PathData, a_rule: FillRule, b: &PathData, b_rule: FillRule, op: BoolOp) -> PathData {
    try_boolean(a, a_rule, b, b_rule, op, DEFAULT_PRECISION)
        .unwrap_or_else(|_| if eps_for([&fill_bezpath(a), &fill_bezpath(b)]).is_ok() { a.clone() } else { PathData::default() })
}

/// Boolean operation with an explicit refit `precision`; errors on non-finite input.
pub fn try_boolean(a: &PathData, a_rule: FillRule, b: &PathData, b_rule: FillRule, op: BoolOp, precision: f64) -> Result<PathData, PathOpsError> {
    if !precision.is_finite() || precision <= 0.0 {
        return Err(PathOpsError::InvalidOption);
    }
    let abp = fill_bezpath(a);
    let bbp = fill_bezpath(b);
    eps_for([&abp, &bbp])?;
    // Exact coincident paths are set identities. Avoid asking the young sweep engine
    // to distinguish two copies of the same cubic at extrema (a known sliver source).
    if a_rule == b_rule && same_boundary(&abp, &bbp) {
        return match op {
            BoolOp::Difference | BoolOp::Xor => Ok(PathData::default()),
            BoolOp::Union | BoolOp::Intersect => try_normalize(a, a_rule),
        };
    }
    let arr = Arrangement::new(vec![(abp.clone(), a_rule), (bbp.clone(), b_rule)])?;
    let c = arr.contours(|m| op.apply(m[0], m[1]))?;
    // The sweep can give some faces a wrong winding when an operand crosses or touches itself, and
    // the result then silently gains or loses a region. When the windings don't add up to the
    // operands' areas, resolve each operand on its own first; when that doesn't add up either,
    // keep the first result.
    if !arrangement_adds_up(&arr, [&abp, &bbp])
        && let Some(r) = resolved_boolean([(&abp, a_rule), (&bbp, b_rule)], op, precision)
    {
        return Ok(r);
    }
    let tidy = Tidy { precision, ..arr.tidy };
    Ok(all_contours_to_path(&c, &tidy))
}

/// The widest winding (either sign) [`windings_add_up`] checks: one contour pass per level, so a
/// more tangled input is taken as it is.
const MAX_CHECKED_WINDING: i32 = 8;

/// Do the windings `arr` gave each input add up to that input's own area? True when it can't tell.
fn arrangement_adds_up(arr: &Arrangement, inputs: [&BezPath; 2]) -> bool {
    inputs.iter().enumerate().all(|(tag, p)| windings_add_up(&arr.top, |w: &Multi| w.get(tag), p).unwrap_or(true))
}

/// Does the winding the sweep `top` gave its faces add up to the signed area of the path `input`
/// it was made from? The integral of a path's winding number over the plane is its signed area,
/// and that integral is the sum over k >= 1 of |{w >= k}| - |{w <= -k}|. A face given a wrong
/// winding puts it off by the face's area. None when it can't tell: windings past
/// [`MAX_CHECKED_WINDING`], or a contour pass that fails.
fn windings_add_up(top: &Topology<Multi>, winding: impl Fn(&Multi) -> i32, input: &BezPath) -> Option<bool> {
    let (mut lo, mut hi) = (0, 0);
    for s in top.segment_indices() {
        let h = s.first_half();
        for w in [top.winding_clockwise(h), top.winding_counter_clockwise(h)] {
            let k = winding(w);
            (lo, hi) = (lo.min(k), hi.max(k));
        }
    }
    if hi > MAX_CHECKED_WINDING || lo < -MAX_CHECKED_WINDING {
        return None;
    }
    let region = |pred: &dyn Fn(i32) -> bool| -> Option<f64> {
        let c = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| top.contours(|w| pred(winding(w))))).ok()?;
        Some(c.contours().map(|ct| ct.path.area()).sum::<f64>().abs())
    };
    let mut integral = 0.0;
    for k in 1..=hi {
        integral += region(&|w| w >= k)?;
    }
    for k in 1..=-lo {
        integral -= region(&|w| w <= -k)?;
    }
    let want = input.area();
    // The sweep moves points by up to its tolerance, which moves an area by about that much along
    // each edge; a misplaced face is far larger.
    let eps = eps_for([input]).ok()?;
    let tol = 1e-6 * input.bounding_box().area().abs() + 16.0 * eps * input.perimeter(1e-3) * f64::from(hi - lo).max(1.0);
    Some((integral - want).abs() <= tol || (integral + want).abs() <= tol)
}

/// `input` resolved on its own under `rule` into simple contours (outer contours and holes, filled
/// non-zero), when the windings of that sweep add up.
fn resolved(input: &BezPath, rule: FillRule) -> Option<BezPath> {
    let arr = Arrangement::new(vec![(input.clone(), rule)]).ok()?;
    if !windings_add_up(&arr.top, |w| w.get(0), input)? {
        return None;
    }
    let mut out = BezPath::new();
    for ct in arr.contours(|m| m[0]).ok()?.contours() {
        out.extend(ct.path.iter());
    }
    Some(out)
}

/// The boolean of the operands resolved into simple contours first: the result when every
/// sweep's windings add up, else None.
fn resolved_boolean(inputs: [(&BezPath, FillRule); 2], op: BoolOp, precision: f64) -> Option<PathData> {
    let [(pa, a_rule), (pb, b_rule)] = inputs;
    let (ra, rb) = (resolved(pa, a_rule)?, resolved(pb, b_rule)?);
    let arr = Arrangement::new(vec![(ra.clone(), FillRule::NonZero), (rb.clone(), FillRule::NonZero)]).ok()?;
    if !arrangement_adds_up(&arr, [&ra, &rb]) {
        return None;
    }
    let c = arr.contours(|m| op.apply(m[0], m[1])).ok()?;
    // The refit keeps the operands' own anchors, not only those of their resolved contours.
    Some(all_contours_to_path(&c, &Tidy::keeping(precision, [pa, pb])))
}

fn same_boundary(a: &BezPath, b: &BezPath) -> bool {
    let key = |p: &BezPath, reverse: bool| {
        let mut segments: Vec<[[u64; 2]; 4]> = p
            .segments()
            .map(|s| {
                let c = s.to_cubic();
                let mut pts = [c.p0, c.p1, c.p2, c.p3];
                if reverse {
                    pts.reverse();
                }
                pts.map(|p| [if p.x == 0.0 { 0 } else { p.x.to_bits() }, if p.y == 0.0 { 0 } else { p.y.to_bits() }])
            })
            .collect();
        segments.sort_unstable();
        segments
    };
    let a = key(a, false);
    a == key(b, false) || a == key(b, true)
}

/// N-ary boolean: the area where `pred(inside_flags)` holds, `inside_flags[i]` telling whether a
/// point is inside `paths[i]` under its fill rule.
pub fn boolean_n(paths: &[(&PathData, FillRule)], pred: impl Fn(&[bool]) -> bool) -> PathData {
    let bps: Vec<(BezPath, FillRule)> = paths.iter().map(|(p, r)| (fill_bezpath(p), *r)).collect();
    Arrangement::new(bps).and_then(|arr| Ok(all_contours_to_path(&arr.contours(pred)?, &arr.tidy))).unwrap_or_else(|_| {
        paths
            .first()
            .filter(|_| eps_for(paths.iter().map(|(p, _)| fill_bezpath(p)).collect::<Vec<_>>().iter()).is_ok())
            .map_or_else(PathData::default, |(p, _)| (*p).clone())
    })
}

/// Union of many filled paths. Each input is first normalised on its own, then all are swept
/// together with a single integer winding number, which keeps this fast for thousands of shapes.
pub fn unite_all(paths: &[(&PathData, FillRule)]) -> PathData {
    try_unite_all(paths).unwrap_or_default()
}

/// Fallible union: a failed input must not silently disappear from the result.
pub fn try_unite_all(paths: &[(&PathData, FillRule)]) -> Result<PathData, PathOpsError> {
    let mut all = BezPath::new();
    for (p, r) in paths {
        let bp = fill_bezpath(p);
        if bp.elements().is_empty() {
            continue;
        }
        let c = normalize_bez(&bp, *r)?;
        for ct in c.contours() {
            all.extend(ct.path.iter());
        }
    }
    if all.elements().is_empty() {
        return Ok(PathData::default());
    }
    let tidy = Tidy::keeping(DEFAULT_PRECISION, paths.iter().map(|(p, _)| fill_bezpath(p)).collect::<Vec<_>>().iter());
    let c = normalize_bez(&all, FillRule::NonZero)?;
    Ok(all_contours_to_path(&c, &tidy))
}

/// Unsigned filled area of a path under a fill rule (normalises first, so it is exact for
/// self-overlapping input).
pub fn area(path: &PathData, rule: FillRule) -> f64 {
    let bp = fill_bezpath(path);
    match normalize_bez(&bp, rule) {
        Ok(c) => c.contours().map(|ct| ct.path.area()).sum::<f64>().abs(),
        Err(_) => 0.0,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn square(x: f64, y: f64, size: f64) -> PathData {
        PathData::from_bezpath(&kurbo::Rect::new(x, y, x + size, y + size).to_path(0.1))
    }

    #[test]
    fn coordinates_wider_than_a_unit_of_tolerance_are_refused_not_emptied() {
        let near = square(0.0, 0.0, 10.0);
        let far = square(1e15, 1e15, 10.0);
        for op in [BoolOp::Union, BoolOp::Intersect, BoolOp::Difference, BoolOp::Xor] {
            assert_eq!(try_boolean(&near, FillRule::NonZero, &far, FillRule::NonZero, op, DEFAULT_PRECISION), Err(PathOpsError::Degenerate), "{op:?}");
        }
        assert_eq!(try_normalize(&far, FillRule::NonZero), Err(PathOpsError::Degenerate));
        // 100 unit squares: tolerance 0.7 at 5e13 (kept), 1.4 at 1e14 (refused).
        assert!(try_normalize(&square(5e13, 5e13, 100.0), FillRule::NonZero).is_ok());
        assert_eq!(try_normalize(&square(1e14, 1e14, 100.0), FillRule::NonZero), Err(PathOpsError::Degenerate));
        for at in [1e5, 1e7] {
            let united =
                try_boolean(&square(at, at, 10.0), FillRule::NonZero, &square(at + 5.0, at, 10.0), FillRule::NonZero, BoolOp::Union, DEFAULT_PRECISION)
                    .unwrap();
            assert!((area(&united, FillRule::NonZero) - 150.0).abs() < 1.0, "at {at}");
        }
    }
    #[test]
    fn flatten_fallback_keeps_dense_rings_and_refuses_past_its_cap() {
        let ring = |n| {
            let points: Vec<_> = (0..n)
                .map(|i| {
                    let t = std::f64::consts::TAU * i as f64 / n as f64;
                    Point::new(100. * t.cos(), 100. * t.sin())
                })
                .collect();
            PathData::single(SubPath::polyline(&points, true)).to_bezpath()
        };
        let recovered = flatten_fallback(&[(ring(2048), FillRule::NonZero)], 200.).unwrap();
        assert!(recovered[0].0.segments().count() > 1024);
        assert!((recovered[0].0.area().abs() - std::f64::consts::PI * 10000.).abs() < 1.);
        assert!(flatten_fallback(&[(ring(8194), FillRule::NonZero)], 200.).is_err());
    }

    #[test]
    fn segments_stopping_short_of_others_may_reach_the_limits() {
        // 60 stacked slivers and 1,000 tips that stop 4e-7 short of them: no bounds overlap, yet
        // the sweep can cut every tip on every sliver.
        let mut slivers = BezPath::new();
        for i in 0..60 {
            let y = -f64::from(i) * 1e-7;
            slivers.move_to((0.0, y));
            slivers.line_to((1000.0, y));
        }
        let mut tips = BezPath::new();
        for i in 0..1000 {
            let x = f64::from(i) + 0.5;
            tips.move_to((x, 1.0));
            tips.line_to((x, 4e-7));
        }
        let paths = [(slivers, FillRule::NonZero), (tips, FillRule::NonZero)];
        assert!(may_reach_limits(&paths, eps_for(paths.iter().map(|p| &p.0)).unwrap()));
    }

    #[test]
    fn disjoint_circles_cannot_reach_the_limits() {
        let mut circles = BezPath::new();
        for i in 0..2300 {
            let centre = Point::new(f64::from(i % 50) * 30.0, f64::from(i / 50) * 30.0);
            circles.extend(kurbo::Circle::new(centre, 10.0).path_elements(0.1));
        }
        let paths = [(circles, FillRule::NonZero)];
        assert!(!may_reach_limits(&paths, eps_for(paths.iter().map(|p| &p.0)).unwrap()));
    }

    /// A closed path out to the unit circle and back to the origin, `count` times.
    fn spokes(count: usize) -> PathData {
        let mut anchors = Vec::with_capacity(2 * count + 1);
        anchors.push(Anchor::corner(Point::ZERO));
        for i in 0..count {
            let angle = std::f64::consts::TAU * i as f64 / count as f64;
            anchors.push(Anchor::corner(Point::new(angle.cos(), angle.sin())));
            anchors.push(Anchor::corner(Point::ZERO));
        }
        PathData::single(SubPath::new(anchors, true))
    }

    #[test]
    fn compact_self_crossing_path_is_refused_when_segment_bounds_exceed_budget() {
        let path = spokes(2048);

        let result = try_normalize(&path, FillRule::NonZero);
        assert_eq!(
            result.err().map(|error| error.to_string()),
            Some("the shapes cross themselves and each other too often to combine".to_owned()),
            "all segment bounds meet at the center, so this compact path must stop at the operation budget",
        );
    }

    #[test]
    fn over_budget_geometry_is_refused_instead_of_retried() {
        // More segments than the flatten fallback's chord cap.
        let past_the_chord_cap = spokes(5000);
        // The quadrant bounds of concentric circles all meet at the centre, but these are small
        // enough to flatten into few chords, whose bounds fit the budget and the chord cap.
        let flattenable_curves = PathData::new(
            (0..800)
                .flat_map(|i| {
                    let radius = 0.001 + f64::from(i) * 1.4e-5;
                    crate::geom::shapes::ellipse(kurbo::Rect::new(-radius, -radius, radius, radius)).subpaths
                })
                .collect(),
        );

        let results = [past_the_chord_cap, flattenable_curves].map(|path| try_normalize(&path, FillRule::NonZero).err());
        assert_eq!(results, [Some(PathOpsError::TooComplex); 2]);
    }
}
