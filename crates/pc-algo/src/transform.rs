//! Free Transform: projective warps of surfaces.
//!
//! A transform is described by where the four corners of a source rectangle land (a quad). Scale,
//! rotate, skew and flips are affine special cases; Distort and Perspective use the full
//! homography. Warping is an inverse mapping with premultiplied-alpha sampling (nearest, bilinear
//! or Photoshop’s Keys bicubic), processed per destination tile (in parallel on native) so memory stays
//! bounded by the tile working set. Large reductions are pre-filtered with a proper resize first,
//! so shrinking a layer doesn't alias.

use li_raster::resample::Resample;
use photocraft_color::PixelFormat;
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde::{Deserialize, Serialize};

use crate::resample::{resize_surface, resize_surface_in_canvas};

/// 3×3 projective matrix, row-major: `[x', y', w'] = H · [x, y, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Homography(pub [f64; 9]);

impl Homography {
    pub const IDENTITY: Homography = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let m = &self.0;
        let w = m[6] * x + m[7] * y + m[8];
        ((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w)
    }

    /// The homogeneous `w` of `(x, y)`: its sign is the side of the horizon the point maps to
    /// (0 on the horizon itself).
    pub fn w(&self, x: f64, y: f64) -> f64 {
        let m = &self.0;
        m[6] * x + m[7] * y + m[8]
    }

    /// The side of the horizon (+1 or −1) that most corners of `r` (`[x0, y0, x1, y1]`) map to,
    /// the centre's on a tie. A Distort dragged past the horizon maps the rest of the source to the
    /// far side, where it would show as a mirrored copy wrapped round infinity; drawing keeps to
    /// this side, as Photoshop's does.
    pub fn front_side(&self, r: [f64; 4]) -> f64 {
        let ahead = [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])].iter().filter(|(x, y)| self.w(*x, *y) > 0.0).count();
        match ahead {
            3 | 4 => 1.0,
            0 | 1 => -1.0,
            _ if self.w((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0) >= 0.0 => 1.0,
            _ => -1.0,
        }
    }

    pub fn mul(&self, o: &Homography) -> Homography {
        let (a, b) = (&self.0, &o.0);
        let mut r = [0.0; 9];
        for i in 0..3 {
            for j in 0..3 {
                r[i * 3 + j] = (0..3).map(|k| a[i * 3 + k] * b[k * 3 + j]).sum();
            }
        }
        Homography(r)
    }

    pub fn inverse(&self) -> Option<Homography> {
        let m = &self.0;
        let c = [
            m[4] * m[8] - m[5] * m[7],
            m[2] * m[7] - m[1] * m[8],
            m[1] * m[5] - m[2] * m[4],
            m[5] * m[6] - m[3] * m[8],
            m[0] * m[8] - m[2] * m[6],
            m[2] * m[3] - m[0] * m[5],
            m[3] * m[7] - m[4] * m[6],
            m[1] * m[6] - m[0] * m[7],
            m[0] * m[4] - m[1] * m[3],
        ];
        let det = m[0] * c[0] + m[1] * c[3] + m[2] * c[6];
        if det.abs() < 1e-12 {
            return None;
        }
        Some(Homography(c.map(|v| v / det)))
    }

    /// Unit square → quad (corners in order: (0,0), (1,0), (1,1), (0,1)).
    fn square_to_quad(q: [[f64; 2]; 4]) -> Option<Homography> {
        let [[x0, y0], [x1, y1], [x2, y2], [x3, y3]] = q;
        let (sx, sy) = (x0 - x1 + x2 - x3, y0 - y1 + y2 - y3);
        if sx.abs() < 1e-12 && sy.abs() < 1e-12 {
            // Affine.
            return Some(Homography([x1 - x0, x3 - x0, x0, y1 - y0, y3 - y0, y0, 0.0, 0.0, 1.0]));
        }
        let (dx1, dx2, dy1, dy2) = (x1 - x2, x3 - x2, y1 - y2, y3 - y2);
        let den = dx1 * dy2 - dx2 * dy1;
        if den.abs() < 1e-12 {
            return None;
        }
        let g = (sx * dy2 - dx2 * sy) / den;
        let h = (dx1 * sy - sx * dy1) / den;
        Some(Homography([x1 - x0 + g * x1, x3 - x0 + h * x3, x0, y1 - y0 + g * y1, y3 - y0 + h * y3, y0, g, h, 1.0]))
    }

    /// The transform taking rectangle `r` (x0, y0, x1, y1) onto `quad` (corners clockwise from
    /// top-left). `None` for degenerate quads.
    pub fn rect_to_quad(r: [f64; 4], quad: [[f64; 2]; 4]) -> Option<Homography> {
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let to_unit = Homography([1.0 / w, 0.0, -r[0] / w, 0.0, 1.0 / h, -r[1] / h, 0.0, 0.0, 1.0]);
        Some(Self::square_to_quad(quad)?.mul(&to_unit))
    }

    /// Approximate linear scale of the mapping near `(x, y)` (sqrt of the Jacobian determinant).
    pub fn local_scale(&self, x: f64, y: f64) -> f64 {
        let e = 0.5;
        let (a, b) = (self.apply(x - e, y), self.apply(x + e, y));
        let (c, d) = (self.apply(x, y - e), self.apply(x, y + e));
        let (jx, jy) = ((b.0 - a.0, b.1 - a.1), (d.0 - c.0, d.1 - c.1));
        (jx.0 * jy.1 - jx.1 * jy.0).abs().sqrt()
    }
}

/// Is the quad (corners in order) strictly convex? Concave, folded (self-intersecting) and
/// degenerate quads are not.
pub fn quad_is_convex(q: &[[f64; 2]; 4]) -> bool {
    let turns = turn_signs(q);
    turns.iter().all(|t| *t > 0.0) || turns.iter().all(|t| *t < 0.0)
}

/// Cross product of the two edges meeting at each corner.
fn turn_signs(q: &[[f64; 2]; 4]) -> [f64; 4] {
    std::array::from_fn(|i| {
        let (a, b, c) = (q[(i + 3) % 4], q[i], q[(i + 1) % 4]);
        (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0])
    })
}

/// How much the depth must change across the quad, as a fraction, for a pair of sides to count as
/// converging. Below this they are treated as parallel, so a pixel of click error on an almost
/// rectangular quad keeps it near its edge lengths.
const MIN_FORESHORTENING: f64 = 0.002;
/// How many times larger or smaller than the quad's longest edge an estimated side may be.
const MAX_ESTIMATE_RATIO: f64 = 4.0;

/// The free output size of a Perspective Crop of `q` (TL, TR, BR, BL) in an image centred on
/// `center`: the rectangle the quad shows in perspective, or the quad's longest edges when its
/// sides are effectively parallel or the estimate has no real, plausible solution. Plausibility is
/// judged on the horizontal-only width; a size past [`MAX_ESTIMATE_RATIO`] times the longest edges
/// is scaled down to that limit with its proportions kept, so a strongly foreshortened quad still
/// grows instead of dropping back to its edges.
pub fn quad_free_size(q: &[[f64; 2]; 4], center: [f64; 2]) -> (f64, f64) {
    let len = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]).hypot(b[1] - a[1]);
    let [tl, tr, br, bl] = *q;
    let (edge_w, edge_h) = (len(tl, tr).max(len(bl, br)), len(tl, bl).max(len(tr, br)));
    let near = |v: f64, edge: f64| (edge / MAX_ESTIMATE_RATIO..=edge * MAX_ESTIMATE_RATIO).contains(&v);
    match perspective_estimate(q, center) {
        Some((width, horizontal, aspect)) if near(horizontal, edge_w) && near(horizontal / aspect, edge_h) => {
            let width = width.min(edge_w * MAX_ESTIMATE_RATIO).min(edge_h * MAX_ESTIMATE_RATIO * aspect);
            (width, width / aspect)
        }
        _ => (edge_w, edge_h),
    }
}

/// The width, the horizontal-only width and the aspect ratio of the rectangle `q` shows. The width
/// keeps enough samples at every corner for both axes of the unit-square-to-quad map, so the
/// nearest part of the quad keeps its detail; the horizontal-only width looks at that axis alone.
/// The aspect ratio is recovered with the principal point at `center` (Zhang and He, "Whiteboard
/// scanning and image enhancement", 2007). `None` when two sides are nearly parallel, which leaves
/// the focal length undefined.
fn perspective_estimate(q: &[[f64; 2]; 4], [cx, cy]: [f64; 2]) -> Option<(f64, f64, f64)> {
    let Homography([a, b, _, d, e, _, g, h, _]) = Homography::rect_to_quad([0.0, 0.0, 1.0, 1.0], *q)?;
    if g.abs().min(h.abs()) < MIN_FORESHORTENING {
        return None;
    }
    let (ux, uy, vx, vy) = (a - g * cx, d - g * cy, b - h * cx, e - h * cy);
    let focal2 = -(ux * vx + uy * vy) / (g * h);
    if !focal2.is_finite() || focal2 <= 0.0 {
        return None;
    }
    let focal = focal2.sqrt();
    let aspect = ux.hypot(uy).hypot(g * focal) / vx.hypot(vy).hypot(h * focal);
    let widths_at = |[s, t]: [f64; 2], [x, y]: [f64; 2]| {
        let depth = 1.0 + g * s + h * t;
        let horizontal = (a - x * g).hypot(d - y * g) / depth;
        let vertical = (b - x * h).hypot(e - y * h) / depth;
        (horizontal.max(vertical * aspect), horizontal)
    };
    let [tl, tr, br, bl] = *q;
    let corners = [widths_at([0.0, 0.0], tl), widths_at([1.0, 0.0], tr), widths_at([1.0, 1.0], br), widths_at([0.0, 1.0], bl)];
    let (width, horizontal) = corners.into_iter().fold((0.0, 0.0), |(w, hw), (cw, chw)| (f64::max(w, cw), f64::max(hw, chw)));
    Some((width, horizontal, aspect))
}

/// Where a Free Transform frame goes: a projective map for convex quads, or — when Distort or
/// Perspective drags a corner past its neighbours (a concave or folded quad, which a homography
/// would turn inside out through the horizon) — Compositor's fallback: the frame is split along a
/// diagonal into two triangles, each mapped affinely onto its triangle of the quad (a piecewise
/// affine map, which still draws as Photoshop does). For a concave quad the diagonal through the
/// reflex corner keeps both triangles inside it; for a folded one the second triangle draws over
/// the first. Idea from Compositor (MIT); our implementation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QuadMap {
    Projective(Homography),
    Folded {
        /// Source frame `[x0, y0, x1, y1]`.
        rect: [f64; 4],
        quad: [[f64; 2]; 4],
        /// The diagonal: corners 0–2 (`false`) or 1–3 (`true`).
        diag13: bool,
    },
}

/// 2×3 affine `[a, b, c, d, e, f]`: `(x, y) → (a·x + b·y + c, d·x + e·y + f)`.
type Aff = [f64; 6];

/// The affine map taking triangle `s` onto triangle `d` (`None` when `s` is degenerate).
fn tri_affine(s: [[f64; 2]; 3], d: [[f64; 2]; 3]) -> Option<Aff> {
    let det = (s[1][0] - s[0][0]) * (s[2][1] - s[0][1]) - (s[2][0] - s[0][0]) * (s[1][1] - s[0][1]);
    if det.abs() < 1e-12 {
        return None;
    }
    // Barycentric (l1, l2) of a point p: l1 = ((p−s0)×(s2−s0))/det, l2 = ((s1−s0)×(p−s0))/det.
    let (ax, ay) = (s[1][0] - s[0][0], s[1][1] - s[0][1]);
    let (bx, by) = (s[2][0] - s[0][0], s[2][1] - s[0][1]);
    // l1 = (px·by − py·bx − (s0x·by − s0y·bx)) / det; l2 = (ax·py − ay·px − (ax·s0y − ay·s0x)) / det.
    let l1 = [by / det, -bx / det, -(s[0][0] * by - s[0][1] * bx) / det];
    let l2 = [-ay / det, ax / det, -(ax * s[0][1] - ay * s[0][0]) / det];
    let row = |k: usize| {
        let (d0, d1, d2) = (d[0][k], d[1][k], d[2][k]);
        [(d1 - d0) * l1[0] + (d2 - d0) * l2[0], (d1 - d0) * l1[1] + (d2 - d0) * l2[1], d0 + (d1 - d0) * l1[2] + (d2 - d0) * l2[2]]
    };
    let (x, y) = (row(0), row(1));
    Some([x[0], x[1], x[2], y[0], y[1], y[2]])
}

fn aff_apply(m: &Aff, p: [f64; 2]) -> [f64; 2] {
    [m[0] * p[0] + m[1] * p[1] + m[2], m[3] * p[0] + m[4] * p[1] + m[5]]
}

impl QuadMap {
    /// The map taking rectangle `rect` onto `quad` (corners clockwise from top-left). `None` when
    /// the frame or the quad is degenerate (or not finite).
    pub fn new(rect: [f64; 4], quad: [[f64; 2]; 4]) -> Option<QuadMap> {
        if rect.iter().chain(quad.iter().flatten()).any(|v| !v.is_finite()) || rect[2] <= rect[0] || rect[3] <= rect[1] {
            return None;
        }
        if quad_is_convex(&quad) {
            let h = Homography::rect_to_quad(rect, quad)?;
            h.inverse()?;
            return Some(QuadMap::Projective(h));
        }
        let turns = turn_signs(&quad);
        let pos = turns.iter().filter(|t| **t > 0.0).count();
        // Concave: one corner turns against the other three; the diagonal through it splits
        // the quad into two triangles inside it. Folded: either diagonal (0–2).
        let reflex = match pos {
            1 => turns.iter().position(|t| *t > 0.0),
            3 => turns.iter().position(|t| *t <= 0.0),
            _ => None,
        };
        let diag13 = matches!(reflex, Some(1 | 3));
        let m = QuadMap::Folded { rect, quad, diag13 };
        // At least one triangle must have area on both sides.
        m.pieces().iter().any(|(s, d)| tri_affine(*s, *d).is_some() && tri_affine(*d, *s).is_some()).then_some(m)
    }

    /// The homography, for convex quads.
    pub fn homography(&self) -> Option<&Homography> {
        match self {
            QuadMap::Projective(h) => Some(h),
            QuadMap::Folded { .. } => None,
        }
    }

    pub fn is_folded(&self) -> bool {
        matches!(self, QuadMap::Folded { .. })
    }

    /// Folded maps: the two (source triangle, destination triangle) pieces in drawing order.
    /// Empty for projective maps.
    pub fn pieces(&self) -> Vec<([[f64; 2]; 3], [[f64; 2]; 3])> {
        let QuadMap::Folded { rect, quad, diag13 } = *self else { return Vec::new() };
        let c = [[rect[0], rect[1]], [rect[2], rect[1]], [rect[2], rect[3]], [rect[0], rect[3]]];
        let idx: [[usize; 3]; 2] = if diag13 { [[0, 1, 3], [1, 2, 3]] } else { [[0, 1, 2], [0, 2, 3]] };
        idx.iter().map(|t| (t.map(|i| c[i]), t.map(|i| quad[i]))).collect()
    }

    /// Folded maps: the diagonal's source endpoints and each piece's affine map, with the side
    /// (sign of the cross product against the diagonal) its source triangle lies on.
    fn sides(&self) -> Vec<([f64; 2], [f64; 2], f64, Aff)> {
        let QuadMap::Folded { rect, diag13, .. } = *self else { return Vec::new() };
        let c = [[rect[0], rect[1]], [rect[2], rect[1]], [rect[2], rect[3]], [rect[0], rect[3]]];
        let (a, b) = if diag13 { (c[1], c[3]) } else { (c[0], c[2]) };
        self.pieces()
            .into_iter()
            .filter_map(|(s, d)| {
                let m = tri_affine(s, d)?;
                // The apex: the triangle's corner off the diagonal.
                let apex = s.into_iter().find(|p| *p != a && *p != b)?;
                Some((a, b, cross(a, b, apex).signum(), m))
            })
            .collect()
    }

    /// Where the source point `(x, y)` goes. Folded maps extend each piece's affine map over its
    /// side of the diagonal (where both pieces would apply, the later one wins, as drawn).
    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        match self {
            QuadMap::Projective(h) => h.apply(x, y),
            QuadMap::Folded { .. } => {
                let p = [x, y];
                let sides = self.sides();
                let pick = sides.iter().rev().find(|(a, b, s, _)| cross(*a, *b, p) * s >= 0.0).or(sides.last());
                pick.map_or((x, y), |(_, _, _, m)| {
                    let q = aff_apply(m, p);
                    (q[0], q[1])
                })
            }
        }
    }
}

fn cross(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

/// Clips a convex polygon to the half-plane where `cross(a, b, p)·side ≥ 0`.
fn clip_half_plane(poly: &[[f64; 2]], a: [f64; 2], b: [f64; 2], side: f64) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(poly.len() + 2);
    let n = poly.len();
    for i in 0..n {
        let (p, q) = (poly[i], poly[(i + 1) % n]);
        let (dp, dq) = (cross(a, b, p) * side, cross(a, b, q) * side);
        if dp >= 0.0 {
            out.push(p);
        }
        if (dp >= 0.0) != (dq >= 0.0) {
            let t = dp / (dp - dq);
            out.push([p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t]);
        }
    }
    out
}

/// [`warp_surface`] through a [`QuadMap`]: the homography for convex quads (unchanged), and for
/// folded quads the two affine pieces, each over its side of the diagonal (so content beyond the
/// frame and the anti-aliased edges are mapped too), the second drawn over the first.
pub fn warp_surface_map(src: &Surface, src_rect: Rect, m: &QuadMap, interp: Interp) -> Surface {
    if let QuadMap::Projective(h) = m {
        return warp_surface(src, src_rect, h, interp);
    }
    let (verts, tris) = folded_triangles(src_rect, m);
    crate::warp::warp_triangles(src, src_rect, &verts, &tris, interp)
}

/// [`warp_output_bounds`] through a [`QuadMap`]: for folded quads, the box around the triangles
/// [`warp_surface_map`] draws.
pub fn warp_map_output_bounds(src_rect: Rect, m: &QuadMap) -> Option<Rect> {
    if let QuadMap::Projective(h) = m {
        return warp_output_bounds(src_rect, h);
    }
    if src_rect.is_empty() {
        return None;
    }
    let (verts, tris) = folded_triangles(src_rect, m);
    let corners: Vec<[f64; 2]> = tris.iter().flatten().map(|&i| verts[i].0).collect();
    if corners.is_empty() || corners.iter().any(|c| !c[0].is_finite() || !c[1].is_finite()) {
        return None;
    }
    let lim = f64::from(1 << 20);
    let x0 = (corners.iter().map(|c| c[0]).fold(f64::MAX, f64::min).floor().max(-lim) as i32).saturating_sub(1);
    let y0 = (corners.iter().map(|c| c[1]).fold(f64::MAX, f64::min).floor().max(-lim) as i32).saturating_sub(1);
    let x1 = (corners.iter().map(|c| c[0]).fold(f64::MIN, f64::max).ceil().min(lim) as i32).saturating_add(1);
    let y1 = (corners.iter().map(|c| c[1]).fold(f64::MIN, f64::max).ceil().min(lim) as i32).saturating_add(1);
    Some(Rect::new(x0, y0, x1, y1))
}

/// Folded maps: the textured triangles `(destination, source)` that draw the content inside
/// `src_rect`. Empty for projective maps.
fn folded_triangles(src_rect: Rect, m: &QuadMap) -> (Vec<([f64; 2], [f64; 2])>, Vec<[usize; 3]>) {
    let QuadMap::Folded { rect, .. } = *m else { return (Vec::new(), Vec::new()) };
    // The area to map: the content (plus a filter margin) and the frame.
    let r = src_rect.inflate(2);
    let area = [f64::from(r.x0).min(rect[0]), f64::from(r.y0).min(rect[1]), f64::from(r.x1).max(rect[2]), f64::from(r.y1).max(rect[3])];
    let boxp = vec![[area[0], area[1]], [area[2], area[1]], [area[2], area[3]], [area[0], area[3]]];
    let mut verts: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut tris: Vec<[usize; 3]> = Vec::new();
    for (a, b, side, aff) in m.sides() {
        let poly = clip_half_plane(&boxp, a, b, side);
        if poly.len() < 3 {
            continue;
        }
        let base = verts.len();
        verts.extend(poly.iter().map(|p| (aff_apply(&aff, *p), *p)));
        for k in 1..poly.len() - 1 {
            tris.push([base, base + k, base + k + 1]);
        }
    }
    (verts, tris)
}

/// Resampling used by transforms (Photoshop's interpolation menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Interp {
    Nearest,
    Bilinear,
    /// Bilinear that averages the source pixels an output pixel covers where it reduces below half
    /// size, as Image Size does. Perspective Crop uses it; commands can't name it, and Free
    /// Transform's Bilinear always samples directly.
    #[serde(skip)]
    BilinearAveraged,
    #[default]
    Bicubic,
    /// Image Size's Bicubic Smoother. Perspective Crop uses it; commands parsed by
    /// [`Interp::parse`] can't name it.
    #[serde(skip)]
    BicubicSmoother,
}

impl Interp {
    /// The method a command names: `nearest` (or `nearestNeighbor`), `bilinear` or `bicubic`,
    /// in any ASCII case, so a stored `Bilinear` still reads.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "nearest" | "nearestneighbor" => Ok(Interp::Nearest),
            "bilinear" => Ok(Interp::Bilinear),
            "bicubic" => Ok(Interp::Bicubic),
            _ => Err(format!("interpolation `{s}` (bicubic|bilinear|nearest)")),
        }
    }
}

/// Photoshop's Bicubic: the Keys cubic at a = −0.75 (Catmull-Rom is −0.5), the weights of the
/// four source pixels around a sample `t` (0..1) past the second.
pub(crate) fn bicubic(t: f64) -> [f64; 4] {
    const A: f64 = -0.75;
    let near = |x: f64| (A + 2.0) * x * x * x - (A + 3.0) * x * x + 1.0;
    let far = |x: f64| A * (x * x * x - 5.0 * x * x + 8.0 * x - 4.0);
    [far(1.0 + t), near(t), near(1.0 - t), far(2.0 - t)]
}

/// [`bicubic`]'s four weights for [`Interp::BicubicSmoother`].
fn bicubic_smoother(t: f64) -> [f64; 4] {
    [1.0 + t, t, 1.0 - t, 2.0 - t].map(|x| Resample::BicubicSmoother.weight(x))
}

/// Source pixels averaged per axis at most: a wider footprint reads this many, spread evenly over it.
const MAX_AVERAGED: i64 = 64;

/// The source pixels an output pixel of [`Interp::BilinearAveraged`] reads along one axis.
#[derive(Clone, Copy)]
struct AveragedAxis {
    first: i64,
    span: i64,
    /// Bilinear's weight of the second pixel where the output pixel covers at most two; where it
    /// covers more they all count the same.
    second: Option<f64>,
    /// How much of the output pixel lies inside the source, where it covers more than two pixels.
    inside: Option<f64>,
}

impl AveragedAxis {
    /// For an output pixel with these source positions of its `corners` and its `centre`, in a
    /// source that spans `edge`.
    fn new(corners: [f64; 4], centre: f64, edge: (i32, i32)) -> Self {
        // Near the horizon the corners map without bound; source pixels lie within `i32`.
        let limit = |t: f64| t.clamp(f64::from(i32::MIN), f64::from(i32::MAX));
        let lo = limit(corners.into_iter().fold(f64::MAX, f64::min));
        let hi = limit(corners.into_iter().fold(f64::MIN, f64::max));
        if hi - lo <= 2.0 + 1e-9 {
            let sample = limit(centre - 0.5);
            return Self { first: sample.floor() as i64, span: 2, second: Some(sample - sample.floor()), inside: None };
        }
        let first = (lo + 1e-9).floor() as i64;
        let inside = ((hi.min(f64::from(edge.1)) - lo.max(f64::from(edge.0))) / (hi - lo)).clamp(0.0, 1.0);
        Self { first, span: (hi + 1e-9).floor() as i64 - first, second: None, inside: Some(inside) }
    }

    /// Each pixel read, with its weight.
    fn samples(self) -> impl Iterator<Item = (i32, f64)> {
        let count = self.span.min(MAX_AVERAGED);
        (0..count).map(move |i| {
            let weight = match self.second {
                Some(w) if i == 1 => w,
                Some(w) => 1.0 - w,
                None => 1.0 / count as f64,
            };
            ((self.first + (2 * i + 1) * self.span / (2 * count)) as i32, weight)
        })
    }
}

/// The horizontal and vertical samples of output pixel `(x, y)` under the inverse map `inv`, or
/// `None` where it covers at most two pixels of `src_rect` each way and plain Bilinear reads them.
fn averaged_axes(inv: &Homography, x: i32, y: i32, src_rect: Rect) -> Option<[AveragedAxis; 2]> {
    let (x, y) = (f64::from(x), f64::from(y));
    let corners = [(x, y), (x + 1.0, y), (x + 1.0, y + 1.0), (x, y + 1.0)].map(|(x, y)| inv.apply(x, y));
    let (u, v) = inv.apply(x + 0.5, y + 0.5);
    let axes = [AveragedAxis::new(corners.map(|c| c.0), u, (src_rect.x0, src_rect.x1)), AveragedAxis::new(corners.map(|c| c.1), v, (src_rect.y0, src_rect.y1))];
    axes.iter().any(|a| a.inside.is_some()).then_some(axes)
}

/// Destination bounds of a projective warp, including filter support.
pub fn warp_output_bounds(src_rect: Rect, h: &Homography) -> Option<Rect> {
    corner_bounds(src_rect, h, 1)
}

/// The pixel rectangle over the corners of `src_rect` warped by `h`, `support` pixels wider on
/// each side.
fn corner_bounds(src_rect: Rect, h: &Homography, support: i32) -> Option<Rect> {
    if src_rect.is_empty() || h.inverse().is_none() {
        return None;
    }
    let corners = [(src_rect.x0, src_rect.y0), (src_rect.x1, src_rect.y0), (src_rect.x1, src_rect.y1), (src_rect.x0, src_rect.y1)]
        .map(|(x, y)| h.apply(f64::from(x), f64::from(y)));
    if corners.iter().any(|c| !c.0.is_finite() || !c.1.is_finite()) {
        return None;
    }
    let lim = f64::from(1 << 20);
    let x0 = (corners.iter().map(|c| c.0).fold(f64::MAX, f64::min).floor().max(-lim) as i32).saturating_sub(support);
    let y0 = (corners.iter().map(|c| c.1).fold(f64::MAX, f64::min).floor().max(-lim) as i32).saturating_sub(support);
    let x1 = (corners.iter().map(|c| c.0).fold(f64::MIN, f64::max).ceil().min(lim) as i32).saturating_add(support);
    let y1 = (corners.iter().map(|c| c.1).fold(f64::MIN, f64::max).ceil().min(lim) as i32).saturating_add(support);
    Some(Rect::new(x0, y0, x1, y1))
}

/// Warp `src` (its content inside `src_rect`) by `h` (source → destination document space).
/// The result has the same format as `src`, with alpha added if `src` had none; pixels outside
/// the warped quad are transparent.
pub fn warp_surface(src: &Surface, src_rect: Rect, h: &Homography, interp: Interp) -> Surface {
    warp(src, src_rect, h, interp, None, None)
}

/// [`warp_surface`] for a layer of a document whose canvas is `canvas`: where a layer inside it
/// touches the canvas edge, a Bicubic reduction repeats that edge, as Image Size does
/// ([`resize_surface_in_canvas`]), instead of fading into transparency.
pub fn warp_surface_in_canvas(src: &Surface, src_rect: Rect, h: &Homography, interp: Interp, canvas: Rect) -> Surface {
    warp(src, src_rect, h, interp, None, Some(canvas))
}

/// [`warp_surface`] drawn only inside `clip` (destination space), as a crop to a new canvas
/// needs: the clip, not the source, says which side of the horizon is drawn when it lies wholly
/// on one side. `canvas` is the document's, as in [`warp_surface_in_canvas`].
pub fn warp_surface_clipped(src: &Surface, src_rect: Rect, h: &Homography, interp: Interp, clip: Rect, canvas: Option<Rect>) -> Surface {
    warp(src, src_rect, h, interp, Some(clip), canvas)
}

/// The part of `src_rect` to warp. Over a clear default only the pixels that are not clear are
/// content, whatever colour the clear ones store; any other default is content everywhere in the
/// rect, stored or not, so the rect stays whole. The homography warps do this themselves;
/// [`crate::warp::warp_mesh_surface`] warps the rect it is given, so callers that take it from the
/// content bounds narrow it first.
pub fn warp_source_rect(src: &Surface, src_rect: Rect) -> Rect {
    if src.default_is_clear() { src_rect.intersect(&src.covered_bounds()) } else { src_rect }
}

fn warp(src: &Surface, src_rect: Rect, h: &Homography, interp: Interp, clip: Option<Rect>, canvas: Option<Rect>) -> Surface {
    let mut fmt = src.format();
    let converted;
    let mut src = if fmt.alpha {
        src
    } else {
        fmt = PixelFormat::new(fmt.mode, fmt.sample, true);
        converted = src.convert(fmt);
        &converted
    };
    let mut out = Surface::new(fmt);
    let mut src_rect = warp_source_rect(src, src_rect);
    if src_rect.is_empty() || clip.is_some_and(|c| c.is_empty()) {
        return out;
    }
    // A plain axis-aligned enlargement covers no pixel past its corners' own rectangle. Mapped back,
    // the zero coverage there can round to just above zero and leave colour under an alpha that is
    // stored as zero, so those pixels are not drawn at all.
    let (sx, sy) = (h.0[0] / h.0[8], h.0[4] / h.0[8]);
    let enlarges = [1, 3, 6, 7].iter().all(|&i| h.0[i] == 0.0) && sx >= 1.0 && sy >= 1.0 && (sx > 1.0 || sy > 1.0);
    let support = i32::from(!enlarges || interp == Interp::Nearest);
    let mut h = *h;
    let mut interp = interp;
    // A Bicubic reduction first resizes the source by the whole local scale with the same Keys
    // cubic widened by 1 / scale (`BicubicSharper` is a = −0.75), so the warp samples it at about
    // 1:1; a plain 4×4 kernel aliases at 50 %. Bicubic Smoother does the same with its own kernel.
    // The others sample the source directly. With a clip, the scale that matters is the one at the
    // source point landing in the clip's centre.
    let (cx, cy) = match clip.and_then(|c| Some((c, h.inverse()?))) {
        Some((c, inv)) => inv.apply((f64::from(c.x0) + f64::from(c.x1)) / 2.0, (f64::from(c.y0) + f64::from(c.y1)) / 2.0),
        None => ((f64::from(src_rect.x0) + f64::from(src_rect.x1)) / 2.0, (f64::from(src_rect.y0) + f64::from(src_rect.y1)) / 2.0),
    };
    let scale = h.local_scale(cx, cy);
    let reduced;
    let reducer = match interp {
        Interp::Bicubic => Some(Resample::BicubicSharper),
        Interp::BicubicSmoother => Some(Resample::BicubicSmoother),
        Interp::Nearest | Interp::Bilinear | Interp::BilinearAveraged => None,
    };
    if let Some(filter) = reducer.filter(|_| scale < 0.999 && scale > 0.0) {
        let f = scale.max(1.0 / 64.0);
        // A layer that reaches past the canvas has its own edge there, which fades as any other.
        reduced = match canvas.filter(|c| c.contains_rect(&src.content_bounds())) {
            Some(c) => resize_surface_in_canvas(src, f, f, filter, c),
            None => resize_surface(src, f, f, filter),
        };
        src = &reduced;
        h = h.mul(&Homography([1.0 / f, 0.0, 0.0, 0.0, 1.0 / f, 0.0, 0.0, 0.0, 1.0]));
        src_rect = crate::resample::scaled_rect(src_rect, f, f);
        // The reduced pixels are smoothed already.
        interp = Interp::Bicubic;
    }
    let Some(inv) = h.inverse() else { return out };
    // A clip wholly on one side of the inverse horizon only samples that side, so that side is drawn
    // (a Perspective Crop low on a converging photo has most of the layer beyond its horizon, #7557);
    // otherwise the source's majority side is (#4863).
    let clip_w = clip.map(|c| [(c.x0, c.y0), (c.x1, c.y0), (c.x1, c.y1), (c.x0, c.y1)].map(|(x, y)| inv.w(f64::from(x), f64::from(y))));
    let clip_side = clip_w.and_then(|cw| [1.0, -1.0].into_iter().find(|&s| cw.iter().all(|&w| s * w > 0.0)));
    let front = clip_side.unwrap_or_else(|| h.front_side([src_rect.x0 as f64, src_rect.y0 as f64, src_rect.x1 as f64, src_rect.y1 as f64]));
    // The warped corners only bound the result while the whole source (plus the margin the sampler
    // reads) is on one side of the horizon; past it they bound nothing, and the clip does.
    let (sx0, sy0, sx1, sy1) = (src_rect.x0 as f64 - 1.0, src_rect.y0 as f64 - 1.0, src_rect.x1 as f64 + 1.0, src_rect.y1 as f64 + 1.0);
    let fwd_w = [(sx0, sy0), (sx1, sy0), (sx1, sy1), (sx0, sy1)].map(|(x, y)| h.w(x, y));
    let one_side = [1.0, -1.0].iter().any(|s| fwd_w.iter().all(|&w| s * w > 0.0));
    let dst = match clip {
        Some(c) if one_side => warp_output_bounds(src_rect, &h).map(|b| b.intersect(&c)),
        Some(c) => Some(c),
        None => corner_bounds(src_rect, &h, support),
    };
    let Some(dst) = dst else { return out };
    let n = fmt.channels();
    let a = n - 1;
    let tiles: Vec<Rect> = dst.tiles().map(|tc| tc.rect().intersect(&dst)).filter(|r| !r.is_empty()).collect();
    let src_ref: &Surface = src;
    let work = |t: &Rect| -> Option<(Rect, Vec<f32>)> {
        // Source footprint of this tile (inverse-mapped corners), padded for the filter.
        let tc = [(t.x0, t.y0), (t.x1, t.y0), (t.x1, t.y1), (t.x0, t.y1)].map(|(x, y)| inv.apply(x as f64, y as f64));
        // A strongly skewed inverse saturates the casts at the i32 limits; the padding must not
        // then overflow (the footprint is clipped to `src_rect` anyway).
        let fx0 = (tc.iter().map(|c| c.0).fold(f64::MAX, f64::min).floor() as i32).saturating_sub(3);
        let fy0 = (tc.iter().map(|c| c.1).fold(f64::MAX, f64::min).floor() as i32).saturating_sub(3);
        let fx1 = (tc.iter().map(|c| c.0).fold(f64::MIN, f64::max).ceil() as i32).saturating_add(3);
        let fy1 = (tc.iter().map(|c| c.1).fold(f64::MIN, f64::max).ceil() as i32).saturating_add(3);
        let foot = Rect::new(fx0, fy0, fx1, fy1).intersect(&src_rect);
        if foot.is_empty() || !src_ref.has_tiles_in(foot) {
            return None;
        }
        // Premultiplied source window.
        let mut px = src_ref.read_region(foot);
        for p in px.chunks_exact_mut(n) {
            let al = p[a];
            for v in &mut p[..a] {
                *v *= al;
            }
        }
        let fw = foot.width() as usize;
        let at = |x: i32, y: i32, c: usize| -> f64 {
            if x < foot.x0 || y < foot.y0 || x >= foot.x1 || y >= foot.y1 {
                0.0
            } else {
                px[((y - foot.y0) as usize * fw + (x - foot.x0) as usize) * n + c] as f64
            }
        };
        // Samples past the source rect repeat its edge, so a stretched edge row or column keeps its
        // colour and opacity; the outline is antialiased by coverage instead. `foot_u`/`foot_v` are
        // a destination pixel's extent in source pixels.
        let clamped = |x: i32, y: i32, c: usize| at(x.clamp(src_rect.x0, src_rect.x1 - 1), y.clamp(src_rect.y0, src_rect.y1 - 1), c);
        let (mx, my) = ((f64::from(t.x0) + f64::from(t.x1)) / 2.0, (f64::from(t.y0) + f64::from(t.y1)) / 2.0);
        let (o, dx, dy) = (inv.apply(mx, my), inv.apply(mx + 1.0, my), inv.apply(mx, my + 1.0));
        let extent = |e: f64| if e.is_finite() && e > 1e-12 { e } else { 1.0 };
        let foot_u = extent((dx.0 - o.0).abs() + (dy.0 - o.0).abs());
        let foot_v = extent((dx.1 - o.1).abs() + (dy.1 - o.1).abs());
        let w = t.width() as usize;
        let mut outp = vec![0.0f32; w * t.height() as usize * n];
        let mut any = false;
        let mut acc = [0.0f64; 8];
        for y in t.y0..t.y1 {
            for x in t.x0..t.x1 {
                if front * inv.w(x as f64 + 0.5, y as f64 + 0.5) <= 0.0 {
                    continue;
                }
                let (u, v) = inv.apply(x as f64 + 0.5, y as f64 + 0.5);
                let (u, v) = (u - 0.5, v - 0.5);
                let averaged = if interp == Interp::BilinearAveraged { averaged_axes(&inv, x, y, src_rect) } else { None };
                if averaged.is_none() && (u < src_rect.x0 as f64 - 1.0 || v < src_rect.y0 as f64 - 1.0 || u > src_rect.x1 as f64 || v > src_rect.y1 as f64) {
                    continue;
                }
                acc[..n].fill(0.0);
                match interp {
                    Interp::Nearest => {
                        let (ix, iy) = ((u + 0.5).floor() as i32, (v + 0.5).floor() as i32);
                        for (c, s) in acc.iter_mut().enumerate().take(n) {
                            *s = at(ix, iy, c);
                        }
                    }
                    Interp::Bilinear | Interp::BilinearAveraged => {
                        if let Some([across, down]) = averaged {
                            for (sy, wy) in down.samples() {
                                for (sx, wx) in across.samples() {
                                    for (c, s) in acc.iter_mut().enumerate().take(n) {
                                        *s += clamped(sx, sy, c) * wx * wy;
                                    }
                                }
                            }
                        } else {
                            let (ix, iy) = (u.floor() as i32, v.floor() as i32);
                            let (fx, fy) = (u - ix as f64, v - iy as f64);
                            for (dy, wy) in [(0, 1.0 - fy), (1, fy)] {
                                for (dx, wx) in [(0, 1.0 - fx), (1, fx)] {
                                    for (c, s) in acc.iter_mut().enumerate().take(n) {
                                        *s += clamped(ix + dx, iy + dy, c) * wx * wy;
                                    }
                                }
                            }
                        }
                    }
                    Interp::Bicubic | Interp::BicubicSmoother => {
                        let (ix, iy) = (u.floor() as i32, v.floor() as i32);
                        let weights = |t: f64| if interp == Interp::BicubicSmoother { bicubic_smoother(t) } else { bicubic(t) };
                        let (wx, wy) = (weights(u - ix as f64), weights(v - iy as f64));
                        for (j, wyj) in wy.iter().enumerate() {
                            for (i, wxi) in wx.iter().enumerate() {
                                let k = wxi * wyj;
                                for (c, s) in acc.iter_mut().enumerate().take(n) {
                                    *s += clamped(ix - 1 + i as i32, iy - 1 + j as i32, c) * k;
                                }
                            }
                        }
                    }
                }
                if interp != Interp::Nearest {
                    // How much of this pixel the warped source rect covers, per axis.
                    let (uc, vc) = (u + 0.5, v + 0.5);
                    let [inside_u, inside_v] = averaged.map_or([None; 2], |axes| axes.map(|a| a.inside));
                    let cu = inside_u.unwrap_or_else(|| ((uc - src_rect.x0 as f64).min(src_rect.x1 as f64 - uc) / foot_u + 0.5).clamp(0.0, 1.0));
                    let cv = inside_v.unwrap_or_else(|| ((vc - src_rect.y0 as f64).min(src_rect.y1 as f64 - vc) / foot_v + 0.5).clamp(0.0, 1.0));
                    for s in acc.iter_mut().take(n) {
                        *s *= cu * cv;
                    }
                }
                let al = acc[a].clamp(0.0, 1.0);
                if al <= 0.0 {
                    continue;
                }
                any = true;
                let o = ((y - t.y0) as usize * w + (x - t.x0) as usize) * n;
                for c in 0..a {
                    // Integer storage clips on write; float colours retain their signed/HDR range.
                    outp[o + c] = (acc[c] / al) as f32;
                }
                outp[o + a] = al as f32;
            }
        }
        any.then_some((*t, outp))
    };
    #[cfg(not(target_arch = "wasm32"))]
    let done: Vec<(Rect, Vec<f32>)> = {
        use rayon::prelude::*;
        tiles.par_iter().filter_map(work).collect()
    };
    #[cfg(target_arch = "wasm32")]
    let done: Vec<(Rect, Vec<f32>)> = tiles.iter().filter_map(work).collect();
    for (r, v) in done {
        out.write_region(r, &v);
    }
    out.prune();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolation_names_match_in_any_case_and_unknown_names_are_refused() {
        assert_eq!(Interp::parse("Bilinear"), Ok(Interp::Bilinear));
        assert_eq!(Interp::parse("NearestNeighbor"), Ok(Interp::Nearest));
        assert_eq!(Interp::parse("BICUBIC"), Ok(Interp::Bicubic));
        assert!(Interp::parse("lanczos").is_err());
    }

    /// The centre of the 800 x 500 document the free crop sizes below were measured in.
    const CENTER: [f64; 2] = [400.0, 250.0];
    const SKEWED: [[f64; 2]; 4] = [[100.0, 50.0], [700.0, 80.0], [760.0, 450.0], [40.0, 420.0]];

    /// Mild convergence still gives the size the perspective shows: the width that keeps both
    /// projected axes' detail (the horizontal-only width, 719 and 721, is smaller).
    #[test]
    fn mildly_foreshortened_quads_use_their_recovered_proportions() {
        for (x, width, height) in [(697.0, 1002.6, 402.4), (698.0, 1124.9, 401.6)] {
            let q = [[100.0, 50.0], [700.0, 50.0], [x, 384.0], [100.0, 450.0]];
            let (w, h) = quad_free_size(&q, CENTER);
            assert!((w - width).abs() <= 1.0 && (h - height).abs() <= 1.0, "bottom right at x = {x}: {w} x {h}");
        }
    }

    #[test]
    fn measured_foreshortened_quads_recover_size_instead_of_using_longest_edges() {
        for (quad, (width, height), height_tolerance) in [
            ([[250.0, 150.0], [550.0, 165.0], [580.0, 350.0], [220.0, 335.0]], (366.0, 294.0), 294.0 * 0.05),
            ([[200.0, 60.0], [650.0, 120.0], [620.0, 440.0], [160.0, 380.0]], (466.0, 352.0), 352.0 * 0.05),
            ([[50.0, 200.0], [750.0, 220.0], [740.0, 260.0], [60.0, 250.0]], (853.0, 55.0), 1.0),
        ] {
            let (w, h) = quad_free_size(&quad, CENTER);
            let (w, h) = (w.round(), h.round());
            assert!(((w / h) / (width / height) - 1.0).abs() <= 0.01, "{quad:?}: {w} x {h}");
            assert!((w / width - 1.0).abs() <= 0.05, "{quad:?}: width {w}, want {width}");
            assert!((h - height).abs() <= height_tolerance, "{quad:?}: height {h}, want {height}");
        }
    }

    #[test]
    fn parallel_sides_or_no_real_focal_length_keep_the_longest_edges() {
        for (quad, (width, height)) in [
            ([[100.0, 100.0], [500.0, 100.0], [600.0, 400.0], [200.0, 400.0]], (400.0, 316.0)),
            ([[300.0, 100.0], [500.0, 100.0], [700.0, 400.0], [100.0, 400.0]], (600.0, 361.0)),
            ([[100.0, 50.0], [872.0, 50.0], [872.0, 550.0], [100.0, 450.0]], (778.0, 500.0)),
            ([[150.0, 100.0], [600.0, 60.0], [700.0, 420.0], [120.0, 380.0]], (581.0, 374.0)),
            ([[50.0, 200.0], [750.0, 220.0], [740.0, 262.0], [60.0, 250.0]], (700.0, 51.0)),
        ] {
            let (w, h) = quad_free_size(&quad, CENTER);
            assert!((w - width).abs() <= 1.0 && (h - height).abs() <= 1.0, "{quad:?}: {w} x {h}, want {width} x {height}");
        }
    }

    #[test]
    fn an_almost_rectangular_quad_with_click_error_keeps_the_longest_edges() {
        let quad = [[99.0, 49.0], [699.0, 50.0], [701.0, 449.0], [101.0, 450.5]];
        let (w, h) = quad_free_size(&quad, CENTER);
        assert_eq!((w.round(), h.round()), (600.0, 402.0), "{w} x {h}");
    }

    /// A 600 x 400 rectangle turned by `yaw` and `pitch` degrees, as a camera of focal length
    /// `focal` centred on the image sees it.
    fn photographed(focal: f64, yaw: f64, pitch: f64) -> [[f64; 2]; 4] {
        let ((sy, cy), (sp, cp)) = (yaw.to_radians().sin_cos(), pitch.to_radians().sin_cos());
        [[-300.0, -200.0], [300.0, -200.0], [300.0, 200.0], [-300.0, 200.0]].map(|[x, y]: [f64; 2]| {
            let (px, py, pz) = (cy * x, sy * sp * x + cp * y, -sy * cp * x + sp * y);
            let k = focal / (pz + focal * 1.2);
            [CENTER[0] + px * k, CENTER[1] + py * k]
        })
    }

    /// A known rectangle's proportions come back with pronounced and mild convergence.
    #[test]
    fn a_photographed_rectangle_keeps_its_proportions() {
        for focal in [600.0, 1000.0, 1600.0] {
            for (yaw, pitch) in [(20.0, 15.0), (30.0, 10.0), (-25.0, 20.0), (15.0, -30.0), (3.0, 2.0), (1.0, 1.0)] {
                let (w, h) = quad_free_size(&photographed(focal, yaw, pitch), CENTER);
                assert!((w / h - 1.5).abs() < 1e-3, "focal {focal}, {yaw} / {pitch} degrees: {w} x {h}");
            }
        }
    }

    #[test]
    fn the_larger_vertical_scale_keeps_detail_in_a_foreshortened_crop() {
        let quad = [[100.0, 150.0], [750.0, 50.0], [700.0, 450.0], [50.0, 350.0]];
        let (width, height) = quad_free_size(&quad, CENTER);
        assert!(((width / height) / 3.347 - 1.0).abs() <= 0.01, "{width} x {height}");
        assert!((width.round() / 1446.0 - 1.0).abs() <= 0.05, "width: {width}");
        assert!((height.round() / 432.0 - 1.0).abs() <= 0.05, "height: {height}");
    }

    #[test]
    fn horizontal_scale_controls_stay_in_the_measured_ranges() {
        let (width, height) = quad_free_size(&SKEWED, CENTER);
        assert!((width.round() - 731.0).abs() <= 1.0 && (height.round() - 588.0).abs() <= 1.0, "{width} x {height}");

        let (width, height) = quad_free_size(&[[20.0, 100.0], [320.0, 160.0], [300.0, 360.0], [40.0, 440.0]], CENTER);
        assert!((width.round() / 522.0 - 1.0).abs() <= 0.05, "width: {width}");
        assert!((height.round() / 586.0 - 1.0).abs() <= 0.05, "height: {height}");
    }

    #[test]
    fn winding_and_start_corner_swap_the_axes_without_shrinking_the_crop() {
        let [tl, tr, br, bl] = SKEWED;
        for quad in [[tl, bl, br, tr], [tr, br, bl, tl]] {
            let (width, height) = quad_free_size(&quad, CENTER);
            assert!((width.round() - 588.0).abs() <= 1.0 && (height.round() - 732.0).abs() <= 1.0, "{width} x {height}");
        }
    }

    /// Measured on a 4000 by 4000 document: Photoshop keeps the aspect 1.0575 and grows the crop far
    /// past the longest edges (1237 x 1473) and the horizontal-only 3711 x 3510.
    #[test]
    fn a_very_strong_perspective_keeps_its_proportions_and_does_not_shrink() {
        let quad = [[2000.0, 2000.0], [2256.0, 2000.0], [3716.0, 2192.0], [2540.0, 2576.0]];
        let (width, height) = quad_free_size(&quad, [2000.0, 2000.0]);
        assert!(((width / height) / 1.0575 - 1.0).abs() <= 0.01, "{width} x {height}");
        assert!(width > 3711.0 && height > 3510.0, "{width} x {height}");
    }

    #[test]
    fn projective_distort_draws_only_the_front_of_the_horizon() {
        let mut s = rgba();
        s.fill_rect(Rect::new(0, 0, 100, 100), &[0.0, 0.5, 1.0, 1.0]);
        let h = Homography::rect_to_quad([0.0, 0.0, 100.0, 100.0], [[0.0, 0.0], [300.0, 0.0], [60.0, 60.0], [0.0, 300.0]]).unwrap();
        let side = h.front_side([0.0, 0.0, 100.0, 100.0]);
        let inv = h.inverse().unwrap();
        for interp in [Interp::Nearest, Interp::Bilinear] {
            let out = warp_surface(&s, s.content_bounds(), &h, interp);
            let bounds = out.content_bounds();
            let mut drawn = 0;
            for y in bounds.y0..bounds.y1 {
                for x in bounds.x0..bounds.x1 {
                    if out.sample_channel(x, y, 3) > 0.0 {
                        drawn += 1;
                        assert!(side * inv.w(x as f64 + 0.5, y as f64 + 0.5) > 0.0);
                    }
                }
            }
            assert!(drawn > 1000);
        }
    }

    #[test]
    fn inverse_footprint_handles_extreme_finite_affines() {
        let mut source = Surface::new(PixelFormat::RGBA8);
        source.fill_rect(Rect::new(0, 0, 8, 8), &[1.0, 0.0, 0.0, 1.0]);
        // A strongly skewed inverse maps the destination tiles beyond the i32 limits.
        let h = Homography([1.0, 1e12, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        let output = warp_surface(&source, source.content_bounds(), &h, Interp::Nearest);
        // Rows keep their y under this shear, so nothing lands outside the source's rows.
        let b = output.content_bounds();
        assert!(b.is_empty() || (b.y0 >= -1 && b.y1 <= 9), "{b:?}");
    }

    #[test]
    fn source_center_does_not_add_extreme_coordinates_in_i32() {
        let mut source = Surface::new(PixelFormat::RGBA8);
        let origin = 1_500_000_000;
        let bounds = Rect::new(origin, origin, origin + 4, origin + 4);
        source.fill_rect(bounds, &[0.2, 0.7, 0.4, 1.0]);
        let h = Homography([1.0, 0.0, -f64::from(origin), 0.0, 1.0, -f64::from(origin), 0.0, 0.0, 1.0]);
        let output = warp_surface(&source, bounds, &h, Interp::Bilinear);
        assert_eq!(output.pixel(2, 2), source.pixel(origin + 2, origin + 2));
    }

    #[test]
    fn bicubic_upscale_matches_photoshop() {
        let mut src = rgba();
        let g = |v: f32| v / 255.0;
        src.fill_rect(Rect::new(0, 0, 32, 64), &[g(64.0), g(64.0), g(64.0), 1.0]);
        src.fill_rect(Rect::new(32, 0, 64, 64), &[g(192.0), g(192.0), g(192.0), 1.0]);
        let q = [[-32.0, -32.0], [96.0, -32.0], [96.0, 96.0], [-32.0, 96.0]];
        let h = Homography::rect_to_quad([0.0, 0.0, 64.0, 64.0], q).unwrap();
        let out = warp_surface(&src, Rect::new(0, 0, 64, 64), &h, Interp::Bicubic);
        let photoshop = [64.0, 64.0, 64.0, 60.0, 51.0, 93.0, 163.0, 206.0, 197.0, 192.0];
        for (i, want) in photoshop.iter().enumerate() {
            let got = out.pixel(26 + i as i32, 50)[0] * 255.0;
            assert!((got - want).abs() <= 1.5, "column {}: {got} vs {want}", 26 + i);
        }
    }

    #[test]
    fn stretched_single_column_stays_opaque() {
        let mut s = rgba();
        s.fill_rect(Rect::new(0, 0, 1, 4), &[0.0, 1.0, 0.0, 1.0]);
        for interp in [Interp::Bicubic, Interp::Bilinear] {
            let h = Homography::rect_to_quad([0.0, 0.0, 1.0, 4.0], [[0.0, 0.0], [100.0, 0.0], [100.0, 4.0], [0.0, 4.0]]).unwrap();
            let out = warp_surface(&s, Rect::new(0, 0, 1, 4), &h, interp);
            assert_eq!(out.content_bounds(), Rect::new(0, 0, 100, 4));
            for x in [0, 1, 25, 50, 75, 99] {
                for y in 0..4 {
                    assert!((out.sample_channel(x, y, 3) - 1.0).abs() < 1e-6, "{interp:?}: ({x}, {y})");
                }
            }
        }
    }

    fn rgba() -> Surface {
        Surface::new(PixelFormat::RGBA8)
    }

    #[test]
    fn homography_maps_rect_corners_and_inverts() {
        let r = [10.0, 20.0, 110.0, 70.0];
        let q = [[0.0, 0.0], [200.0, 10.0], [180.0, 150.0], [-20.0, 120.0]];
        let h = Homography::rect_to_quad(r, q).unwrap();
        for (p, e) in [(10.0, 20.0), (110.0, 20.0), (110.0, 70.0), (10.0, 70.0)].iter().zip(q) {
            let (x, y) = h.apply(p.0, p.1);
            assert!((x - e[0]).abs() < 1e-9 && (y - e[1]).abs() < 1e-9, "{p:?} → {x},{y} vs {e:?}");
        }
        let inv = h.inverse().unwrap();
        let (x, y) = inv.apply(90.0, 60.0);
        let (bx, by) = h.apply(x, y);
        assert!((bx - 90.0).abs() < 1e-9 && (by - 60.0).abs() < 1e-9);
        assert!(Homography::rect_to_quad(r, [[0.0, 0.0]; 4]).is_none() || Homography::rect_to_quad(r, [[0.0, 0.0]; 4]).unwrap().inverse().is_none());
    }

    /// #7557: a Perspective Crop quad low on a strongly converging photo puts the horizon across
    /// the layer with most of it (and its centre) on the far side. The clip maps wholly into the
    /// quad, so its side is the one drawn, not the source's majority.
    #[test]
    fn a_clip_wholly_on_one_side_draws_that_side() {
        let mut s = rgba();
        s.fill_rect(Rect::new(0, 0, 100, 100), &[1.0, 0.0, 0.0, 1.0]);
        let q = [[40.0, 70.0], [60.0, 70.0], [90.0, 95.0], [10.0, 95.0]];
        let h = Homography::rect_to_quad([0.0, 0.0, 50.0, 39.0], q).unwrap().inverse().unwrap();
        assert!(h.front_side([0.0, 0.0, 100.0, 100.0]) * h.w(50.0, 80.0) < 0.0, "the source's majority is behind the quad's side");
        for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
            let w = warp_surface_clipped(&s, s.content_bounds(), &h, interp, Rect::new(0, 0, 50, 39), None);
            assert_eq!(w.rgba(25, 20), [1.0, 0.0, 0.0, 1.0], "{interp:?}");
        }
    }

    #[test]
    fn identity_and_translation_are_exact() {
        let mut s = rgba();
        s.fill_rect(Rect::new(4, 4, 20, 12), &[1.0, 0.5, 0.0, 1.0]);
        let r = s.content_bounds();
        for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
            let h = Homography([1.0, 0.0, 7.0, 0.0, 1.0, -3.0, 0.0, 0.0, 1.0]);
            let o = warp_surface(&s, r, &h, interp);
            assert_eq!(o.content_bounds(), Rect::new(11, 1, 27, 9), "{interp:?}");
            assert_eq!(o.pixel(15, 5), vec![1.0, 128.0 / 255.0, 0.0, 1.0], "{interp:?}");
        }
    }

    #[test]
    fn scale_doubles_size_and_rotation_keeps_area() {
        let mut s = rgba();
        s.fill_rect(Rect::new(0, 0, 40, 20), &[0.2, 0.4, 0.6, 1.0]);
        let r = s.content_bounds();
        let up = warp_surface(
            &s,
            r,
            &Homography::rect_to_quad([0.0, 0.0, 40.0, 20.0], [[0.0, 0.0], [80.0, 0.0], [80.0, 40.0], [0.0, 40.0]]).unwrap(),
            Interp::Bicubic,
        );
        let b = up.content_bounds();
        assert!(b.width() >= 80 && b.width() <= 82 && b.height() >= 40 && b.height() <= 42, "{b:?}");
        // 90° rotation about (20, 10): a 40×20 box becomes 20×40.
        let q = [[30.0, -10.0], [30.0, 30.0], [10.0, 30.0], [10.0, -10.0]];
        let rot = warp_surface(&s, r, &Homography::rect_to_quad([0.0, 0.0, 40.0, 20.0], q).unwrap(), Interp::Bilinear);
        let b = rot.content_bounds();
        assert!(b.width().abs_diff(20) <= 2 && b.height().abs_diff(40) <= 2, "{b:?}");
        let p = rot.pixel(20, 10);
        assert!((p[0] - 0.2).abs() < 0.01 && p[3] > 0.99, "{p:?}");
    }

    #[test]
    fn large_downscale_is_prefiltered() {
        // A 1px checkerboard shrunk 8× must come out ~50% grey, not aliased black/white.
        let mut s = rgba();
        for y in 0..64 {
            for x in 0..64 {
                let v = ((x + y) % 2) as f32;
                s.fill_rect(Rect::new(x, y, x + 1, y + 1), &[v, v, v, 1.0]);
            }
        }
        let h = Homography::rect_to_quad([0.0, 0.0, 64.0, 64.0], [[0.0, 0.0], [8.0, 0.0], [8.0, 8.0], [0.0, 8.0]]).unwrap();
        let o = warp_surface(&s, s.content_bounds(), &h, Interp::Bicubic);
        let p = o.pixel(4, 4);
        assert!((p[0] - 0.5).abs() < 0.1, "{p:?}");
    }

    #[test]
    fn averaged_bilinear_evens_out_stripes_under_a_projective_skew() {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        s.fill_rect(Rect::new(0, 0, 64, 64), &[0.25, 0.25, 0.25, 1.0]);
        for x in (0..64).step_by(2) {
            s.fill_rect(Rect::new(x, 0, x + 1, 64), &[1.0; 4]);
        }
        let h = Homography([4.0, 0.8, 0.0, 0.2, 4.0, 0.0, 0.002, 0.0, 1.0]).inverse().unwrap();
        let out = warp_surface_clipped(&s, s.content_bounds(), &h, Interp::BilinearAveraged, Rect::new(1, 1, 8, 8), None);
        for y in 1..8 {
            for x in 1..8 {
                let p = out.pixel(x, y);
                assert!((0.5..0.8).contains(&p[0]) && (p[3] - 1.0).abs() < 1e-6, "({x}, {y}): {p:?}");
            }
        }
    }

    #[test]
    fn averaged_bilinear_gives_a_thin_line_its_coverage_wherever_it_lies() {
        let h = Homography([0.25, 0.0, 0.0, 0.0, 0.25, 0.0, 0.0, 0.0, 1.0]);
        for line in 0..4 {
            let mut s = Surface::new(PixelFormat::RGBA32F);
            s.fill_rect(Rect::new(line, 0, line + 1, 16), &[1.0, 0.0, 0.0, 1.0]);
            let out = warp_surface_clipped(&s, s.content_bounds(), &h, Interp::BilinearAveraged, Rect::new(0, 0, 4, 4), None);
            assert_eq!(out.pixel(0, 1), vec![1.0, 0.0, 0.0, 0.25], "line {line}");
        }
    }

    /// Down to half size there is nothing to average; below it only the averaged kind does.
    #[test]
    fn averaged_bilinear_is_plain_bilinear_from_half_size_up() {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        let r = Rect::new(0, 0, 16, 16);
        s.fill_rect(r, &[0.25, 0.5, 0.75, 1.0]);
        s.fill_rect(Rect::new(3, 0, 4, 16), &[1.0, 0.0, 0.0, 0.5]);
        for scale in [0.5, 1.0, 2.0] {
            let h = Homography([scale, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 1.0]);
            assert!(warp_surface(&s, r, &h, Interp::BilinearAveraged) == warp_surface(&s, r, &h, Interp::Bilinear), "scale {scale}");
        }
        let quarter = Homography([0.25, 0.0, 0.0, 0.0, 0.25, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!(warp_surface(&s, r, &quarter, Interp::Bilinear).pixel(0, 1), vec![0.25, 0.5, 0.75, 1.0], "direct sampling misses the line");
    }

    /// A rotation by 15 degrees about (`c`, `c`), scaled by `k`.
    fn turned(c: f64, k: f64) -> Homography {
        let (sin, cos) = 15.0_f64.to_radians().sin_cos();
        let (a, b) = (k * cos, k * sin);
        Homography([a, -b, c - a * c + b * c, b, a, c - b * c - a * c, 0.0, 0.0, 1.0])
    }

    #[test]
    fn white_and_black_clear_pixels_transform_alike() {
        let [white, black] = [1.0, 0.0].map(|v| {
            let mut s = rgba();
            s.fill_rect(Rect::new(0, 0, 96, 96), &[v, v, v, 0.0]);
            s.fill_rect(Rect::new(32, 32, 64, 64), &[0.2, 0.4, 0.6, 1.0]);
            s
        });
        assert_eq!((white.content_bounds(), black.content_bounds()), (Rect::new(0, 0, 96, 96), Rect::new(32, 32, 64, 64)));
        for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
            let [a, b] = [&white, &black].map(|s| warp_surface(s, s.content_bounds(), &turned(48.0, 0.6), interp));
            for y in -8..104 {
                for x in -8..104 {
                    let (aa, ba) = (a.sample_channel(x, y, 3), b.sample_channel(x, y, 3));
                    assert!((aa - ba).abs() <= 1e-4, "{interp:?} ({x}, {y}): white {aa}, black {ba}");
                }
            }
        }
    }

    /// A source rect that cuts opaque pixels, as a selection does, lets none of the rest in.
    #[test]
    fn a_source_rect_inside_the_content_keeps_its_edge() {
        let mut s = rgba();
        s.fill_rect(Rect::new(0, 0, 64, 64), &[1.0, 0.0, 0.0, 1.0]);
        let h = turned(32.0, 1.0);
        let inv = h.inverse().unwrap();
        for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
            let out = warp_surface(&s, Rect::new(16, 16, 48, 48), &h, interp);
            for y in -10..80 {
                for x in -10..80 {
                    let (u, v) = inv.apply(f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let outside = (16.0 - u).max(u - 48.0).max(16.0 - v).max(v - 48.0);
                    let alpha = out.sample_channel(x, y, 3);
                    assert!(outside < 1.5 || alpha < 1e-4, "{interp:?} ({x}, {y}): alpha {alpha}, {outside:.2} px outside the rect");
                }
            }
        }
    }

    /// Untouched pixels are content unless the default is clear: opaque, translucent, or in a
    /// surface without alpha.
    #[test]
    fn a_default_that_is_not_clear_survives_a_warp() {
        let rgb = PixelFormat::new(PixelFormat::RGBA8.mode, PixelFormat::RGBA8.sample, false);
        for (fmt, default, alpha) in [(PixelFormat::RGBA8, [0.0, 0.0, 0.0, 1.0], 1.0), (PixelFormat::RGBA8, [0.0, 0.0, 0.0, 0.5], 0.5), (rgb, [0.0; 4], 1.0)] {
            let mut s = Surface::with_default(fmt, &default);
            s.fill_rect(Rect::new(8, 8, 16, 16), &[1.0, 0.0, 0.0, 1.0]);
            for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
                let out = warp_surface(&s, Rect::new(0, 0, 32, 32), &Homography::IDENTITY, interp);
                assert!((out.sample_channel(2, 2, 3) - alpha).abs() < 0.01, "{interp:?}, default {default:?}: {:?}", out.pixel(2, 2));
                assert!((out.sample_channel(12, 12, 0) - 1.0).abs() < 1e-4, "{interp:?}, default {default:?}: {:?}", out.pixel(12, 12));
            }
        }
    }

    fn poly_contains(q: &[[f64; 2]; 4], p: [f64; 2]) -> bool {
        photocraft_geom::cage::point_in_polygon(q, p)
    }

    #[test]
    fn quad_shapes_pick_the_right_map() {
        let r = [0.0, 0.0, 40.0, 40.0];
        assert!(!QuadMap::new(r, [[0.0, 0.0], [40.0, 0.0], [40.0, 40.0], [0.0, 40.0]]).unwrap().is_folded());
        // Corner 2 dragged inside: concave, the diagonal runs through it (0–2).
        let dart = [[0.0, 0.0], [40.0, 0.0], [12.0, 12.0], [0.0, 40.0]];
        let m = QuadMap::new(r, dart).unwrap();
        assert_eq!(m, QuadMap::Folded { rect: r, quad: dart, diag13: false });
        // Corner 1 inside: diagonal 1–3.
        let dart1 = [[0.0, 0.0], [20.0, 26.0], [40.0, 40.0], [0.0, 40.0]];
        assert!(matches!(QuadMap::new(r, dart1), Some(QuadMap::Folded { diag13: true, .. })));
        // Folded (bow-tie) still maps.
        assert!(QuadMap::new(r, [[0.0, 0.0], [40.0, 40.0], [40.0, 0.0], [0.0, 40.0]]).unwrap().is_folded());
        // Every corner lands where it was dragged.
        for (c, q) in [[0.0, 0.0], [40.0, 0.0], [40.0, 40.0], [0.0, 40.0]].iter().zip(dart) {
            let (x, y) = m.apply(c[0], c[1]);
            assert!((x - q[0]).abs() < 1e-9 && (y - q[1]).abs() < 1e-9, "{c:?} → {x},{y}");
        }
        // Degenerate: everything on a line.
        assert!(QuadMap::new(r, [[0.0, 0.0], [10.0, 0.0], [20.0, 0.0], [30.0, 0.0]]).is_none());
        assert!(QuadMap::new([0.0, 0.0, 0.0, 10.0], dart).is_none());
        assert!(QuadMap::new(r, [[f64::NAN, 0.0], [10.0, 0.0], [20.0, 5.0], [30.0, 0.0]]).is_none());
    }

    #[test]
    fn concave_distort_draws_inside_the_quad_without_ghosts() {
        let mut s = rgba();
        s.fill_rect(Rect::new(0, 0, 40, 40), &[0.2, 0.6, 0.9, 1.0]);
        let dart = [[0.0, 0.0], [40.0, 0.0], [12.0, 12.0], [0.0, 40.0]];
        let m = QuadMap::new([0.0, 0.0, 40.0, 40.0], dart).unwrap();
        let o = warp_surface_map(&s, s.content_bounds(), &m, Interp::Bicubic);
        let b = o.content_bounds();
        assert!(b.x1 <= 41 && b.y1 <= 41 && b.x0 >= -1 && b.y0 >= -1, "{b:?}");
        let (mut inside, mut outside) = (0, 0);
        for y in -2..44 {
            for x in -2..44 {
                let a = o.pixel(x, y)[3];
                let c = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                let deep = poly_contains(&dart, c)
                    && [[-1.5, 0.0], [1.5, 0.0], [0.0, -1.5], [0.0, 1.5]].iter().all(|d| poly_contains(&dart, [c[0] + d[0], c[1] + d[1]]));
                let near = [[-1.5, 0.0], [1.5, 0.0], [0.0, -1.5], [0.0, 1.5], [0.0, 0.0]].iter().any(|d| poly_contains(&dart, [c[0] + d[0], c[1] + d[1]]));
                if deep {
                    assert!(a > 0.99, "hole at ({x},{y}): {a}");
                    inside += 1;
                }
                if !near {
                    assert!(a < 0.01, "ghost at ({x},{y}): {a}");
                    outside += 1;
                }
            }
        }
        assert!(inside > 300 && outside > 500, "{inside} {outside}");
        // The projective map of the same quad wraps through the horizon and paints outside it.
        let h = Homography::rect_to_quad([0.0, 0.0, 40.0, 40.0], dart).unwrap();
        let bad = warp_surface(&s, s.content_bounds(), &h, Interp::Bicubic);
        let ghost = (0..40).flat_map(|y| (0..40).map(move |x| (x, y))).any(|(x, y)| {
            bad.pixel(x, y)[3] > 0.5
                && ![[-1.5, 0.0], [1.5, 0.0], [0.0, -1.5], [0.0, 1.5], [0.0, 0.0]]
                    .iter()
                    .any(|d| poly_contains(&dart, [f64::from(x) + 0.5 + d[0], f64::from(y) + 0.5 + d[1]]))
        });
        let hole = (0..40)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .any(|(x, y)| bad.pixel(x, y)[3] < 0.5 && poly_contains(&dart, [f64::from(x) + 0.5, f64::from(y) + 0.5]));
        assert!(ghost || hole, "the homography should misrender this quad");
    }

    #[test]
    fn folded_quad_draws_both_triangles_and_convex_is_unchanged() {
        let mut s = rgba();
        s.fill_rect(Rect::new(0, 0, 20, 40), &[1.0, 0.0, 0.0, 1.0]);
        s.fill_rect(Rect::new(20, 0, 40, 40), &[0.0, 0.0, 1.0, 1.0]);
        let bow = [[0.0, 0.0], [40.0, 40.0], [40.0, 0.0], [0.0, 40.0]];
        let m = QuadMap::new([0.0, 0.0, 40.0, 40.0], bow).unwrap();
        let o = warp_surface_map(&s, s.content_bounds(), &m, Interp::Bilinear);
        assert!(o.pixel(35, 20)[3] > 0.99 && o.pixel(5, 20)[3] > 0.99, "both lobes drawn");
        // Convex quads go through the homography exactly as before.
        let q = [[2.0, 1.0], [44.0, 3.0], [40.0, 38.0], [-3.0, 41.0]];
        let a = warp_surface_map(&s, s.content_bounds(), &QuadMap::new([0.0, 0.0, 40.0, 40.0], q).unwrap(), Interp::Bicubic);
        let b = warp_surface(&s, s.content_bounds(), &Homography::rect_to_quad([0.0, 0.0, 40.0, 40.0], q).unwrap(), Interp::Bicubic);
        assert!(a == b, "bit-identical");
    }

    #[test]
    fn surfaces_without_alpha_gain_it() {
        let mut s = Surface::new(PixelFormat::new(photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8, false));
        s.fill_rect(Rect::new(0, 0, 10, 10), &[1.0, 0.0, 0.0]);
        let h = Homography([1.0, 0.0, 5.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        let o = warp_surface(&s, Rect::new(0, 0, 10, 10), &h, Interp::Nearest);
        assert!(o.format().alpha);
        assert_eq!(o.pixel(2, 2)[3], 0.0);
        assert_eq!(o.pixel(7, 2), vec![1.0, 0.0, 0.0, 1.0]);
    }
    #[test]
    fn translation_preserves_colour_range_at_every_depth() {
        use photocraft_color::{ColorMode, SampleType};

        let h = Homography([1.0, 0.0, 7.0, 0.0, 1.0, -3.0, 0.0, 0.0, 1.0]);
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            for mode in [ColorMode::Rgb, ColorMode::Grayscale] {
                for alpha in [false, true] {
                    let mut s = Surface::new(PixelFormat::new(mode, sample, alpha));
                    let mut pixel = if mode == ColorMode::Rgb { vec![2.0, -0.25, 0.5] } else { vec![2.0] };
                    if alpha {
                        pixel.push(0.5);
                    }
                    s.fill_rect(Rect::new(4, 4, 8, 8), &pixel);
                    let mut expected = s.pixel(5, 5);
                    if !alpha {
                        expected.push(1.0);
                    }
                    for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
                        let out = warp_surface(&s, s.content_bounds(), &h, interp);
                        assert_eq!(out.pixel(12, 2), expected, "{sample:?}/{mode:?}/alpha={alpha}/{interp:?}");
                        assert_eq!(out.pixel(0, 0).last(), Some(&0.0));
                    }
                }
            }
        }
    }

    #[test]
    fn bilinear_translation_interpolates_signed_hdr_colours() {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        s.write_pixel(0, 0, &[2.0, -0.5, 0.25, 0.5]);
        s.write_pixel(1, 0, &[4.0, -0.25, 0.75, 0.5]);
        let h = Homography([1.0, 0.0, 0.5, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        let out = warp_surface(&s, s.content_bounds(), &h, Interp::Bilinear);
        assert_eq!(out.pixel(1, 0), vec![3.0, -0.375, 0.5, 0.5]);
    }

    /// Bounds of the pixels with any alpha, whatever colour the clear ones hold.
    fn covered_bounds(s: &Surface) -> Rect {
        let area = s.content_bounds();
        let covered = |&(x, y): &(i32, i32)| s.sample_channel(x, y, 3) > 0.0;
        (area.y0..area.y1)
            .flat_map(|y| (area.x0..area.x1).map(move |x| (x, y)))
            .filter(covered)
            .fold(Rect::EMPTY, |r, (x, y)| r.union(&Rect::new(x, y, x + 1, y + 1)))
    }

    #[test]
    fn integer_edges_of_centered_scale_leave_no_ghost_colour() {
        let mut src = rgba();
        let area = Rect::new(100, 75, 300, 225);
        src.fill_rect(area, &[128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0, 1.0]);
        for x in (100..300).step_by(10) {
            src.fill_rect(Rect::new(x, 75, x + 1, 225), &[0.0, 0.0, 0.0, 1.0]);
        }
        for y in (75..225).step_by(10) {
            src.fill_rect(Rect::new(100, y, 300, y + 1), &[0.0, 0.0, 0.0, 1.0]);
        }
        let scale = 1.73;
        let h = Homography([scale, 0.0, 200.0 * (1.0 - scale), 0.0, scale, 150.0 * (1.0 - scale), 0.0, 0.0, 1.0]);
        for interp in [Interp::Nearest, Interp::Bilinear, Interp::Bicubic] {
            let warped = warp_surface(&src, area, &h, interp);
            assert_eq!(covered_bounds(&warped), Rect::new(27, 20, 373, 280), "{interp:?}");
            assert_eq!(warped.content_bounds(), covered_bounds(&warped), "{interp:?}: fully transparent pixels must not extend the layer");
            // A clip well past the result keeps the filter support, so both draw the same interior.
            let padded = warp_surface_clipped(&src, area, &h, interp, Rect::new(0, 0, 400, 300), None);
            let interior = Rect::new(28, 21, 372, 279);
            assert_eq!(warped.read_region(interior), padded.read_region(interior), "{interp:?}: interior is unchanged");
        }
    }

    #[test]
    fn a_fractionally_translated_scale_keeps_its_real_edge_alpha() {
        let area = Rect::new(100, 75, 300, 225);
        let mut src = rgba();
        src.fill_rect(area, &[0.5, 0.5, 0.5, 1.0]);
        let scale = 1.73;
        let h = Homography([scale, 0.0, 200.0 * (1.0 - scale) + 0.25, 0.0, scale, 150.0 * (1.0 - scale), 0.0, 0.0, 1.0]);
        for interp in [Interp::Bilinear, Interp::Bicubic] {
            let warped = warp_surface(&src, area, &h, interp);
            assert_eq!(covered_bounds(&warped).x1, 374, "{interp:?}: the last column really is painted");
            let edge = warped.sample_channel(373, 150, 3);
            assert!((edge - 0.25).abs() < 1.0 / 255.0, "{interp:?}: the last column is one-quarter covered ({edge})");
        }
    }
}
