//! Hue-preserving gamut mapping in OkLab.
//!
//! The output stage is Greycard's gamut roll (`crates/greycard-render/src/gamut.rs`,
//! GPL-3.0-or-later, see `docs/PORTS.md` and ADR 0006). Three parts, composed, each the identity
//! under its own threshold:
//!
//! 1. The rail: each channel's rise over the colour's luminance, as a share of the headroom to
//!    white, rolled from [`Params::SCENE`]'s knee toward white, in sRGB primaries for every output
//!    so every export shows the same lights. sRGB's matrix into each output has no negative entry,
//!    so under sRGB's top is under every output's.
//! 2. The bound: a colour further out than `bound[0]` of the output's edge has its reach rolled
//!    toward `bound[1]`, its negative channels moved toward a soft clamp by one ratio.
//! 3. The roll: chroma at held OkLab hue and lightness, the identity to `roll[0]` of the edge and
//!    on the edge from `roll[1]`, with the ACES reference gamut compression curve (power 1.2).
//!
//! The reach is measured along the OkLab line from gray at the colour's lightness through the
//! colour (Ottosson's gamut clipping). Each output channel along it is a cubic in the share of the
//! colour's chroma, and the edge is found by [`BISECT`] fixed halvings, so `gamut.wgsl` in
//! `lightcraft-gpu` runs the same arithmetic with no data-dependent loop.
//!
//! The scene stage instead compresses chroma against the exposure-normalized Rec. 2020 working
//! gamut ([`scene`], [`knee_curve`]). OkLab hue lines can leave and re-enter RGB gamuts, so their
//! cubic face crossings partition that search before bisection.

use std::sync::OnceLock;

use crate::output::OutputSpace;

use li_color::perceptual::{oklab_from_2020, oklab_matrices, oklab_to_2020};

pub type M3 = [[f32; 3]; 3];

/// Bisection steps that bracket each root of a channel's cubic before its secant.
pub const STEPS: u32 = 12;
/// OkLab chroma where the search along a line ends when none of its cube-rooted LMS falls.
pub const MAX_CHROMA: f32 = 2.0;

/// The roll's and the bound's power, ACES' own.
pub const POWER: f32 = 1.2;
/// How hard the output edge is held to where the straight line from gray through the colour leaves
/// the lower faces, in depth past the faces (a share of the brightest channel) per share of the way
/// out. It bounds the edge's slope in the colour where the OkLab line grazes a face, as at sRGB's
/// blue corner; what it leaves past a face is taken in along the straight line to gray.
pub const SPRING: f32 = 0.1;
/// The halvings that find the output edge: to a millionth of the way out.
pub const BISECT: u32 = 20;
/// The share of its brightest channel a colour's smallest must keep for the output to return it
/// unmapped when the rail leaves it: under the roll's knee in every output (a test holds it).
pub const EARLY: f32 = 0.15;

/// The output roll's thresholds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    /// The rail's knee and limit on a channel's share of the headroom to white.
    pub rail: [f32; 2],
    /// The bound's onset and asymptote on the reach; `None` for no bound.
    pub bound: Option<[f32; 2]>,
    /// The roll's knee and limit on the reach; `[1, 1]` goes straight to the edge.
    pub roll: [f32; 2],
    /// The bound's soft clamp: its lower face rounded over this share of the brightest channel.
    pub soft: f32,
}

impl Params {
    /// A RAW scene into an output narrower than the working space.
    pub const SCENE: Params = Params { rail: [0.9, 2.4], bound: Some([1.1, 1.2]), roll: [0.85, 1.6], soft: 0.01 };

    /// The reach under which neither the bound nor the roll acts.
    pub fn onset(&self) -> f32 {
        self.bound.map_or(f32::INFINITY, |b| b[0]).min(self.roll[0]).min(1.0)
    }
}

struct Mats {
    /// Linear Rec. 2020 → LMS, and cube-rooted LMS → OkLab.
    to_lms: M3,
    to_lab: M3,
    /// OkLab → cube-rooted LMS.
    from_lab: M3,
    /// LMS → linear Rec. 2020, the working gamut's channels.
    working: M3,
    /// Linear Rec. 2020 → linear sRGB and back: the rail's primaries.
    to_srgb: M3,
    from_srgb: M3,
}

fn mats() -> &'static Mats {
    static M: OnceLock<Mats> = OnceLock::new();
    M.get_or_init(|| {
        let [to_lms, from_lms, to_lab, from_lab] = oklab_matrices();
        Mats {
            to_lms,
            to_lab,
            from_lab,
            working: from_lms,
            to_srgb: OutputSpace::Srgb.from_working(),
            from_srgb: li_color::SRGB.to_space(&li_color::REC2020).to_f32(),
        }
    })
}

/// Linear Rec. 2020 → linear sRGB.
pub(crate) fn srgb_from_working() -> &'static M3 {
    &mats().to_srgb
}

#[inline]
fn mul3(m: &M3, v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// OkLab's LMS → linear RGB of the gamut that `to_rgb` (linear Rec. 2020 → its RGB) leads to.
fn lms_to(to_rgb: &M3) -> M3 {
    let w = &mats().working;
    std::array::from_fn(|r| std::array::from_fn(|c| to_rgb[r][0] * w[0][c] + to_rgb[r][1] * w[1][c] + to_rgb[r][2] * w[2][c]))
}

/// The ACES reference gamut compression curve (power 1.2) on relative chroma `s`: the identity up to
/// `knee`, C1 there and monotone beyond, with `limit` landing on 1. The identity everywhere when
/// `limit` is not past 1.
#[inline]
pub fn knee_curve(s: f32, knee: f32, limit: f32) -> f32 {
    if s <= knee || limit <= 1.0 + 1e-6 {
        return s;
    }
    let scale = (limit - knee) / (((1.0 - knee) / (limit - knee)).powf(-POWER) - 1.0).powf(1.0 / POWER);
    let u = (s - knee) / scale;
    knee + scale * u / (1.0 + u.powf(POWER)).powf(1.0 / POWER)
}

/// The output roll's scale for its knee and limit (see [`roll_by`]): the same for every colour, so
/// an [`Op`] works it out once. Zero where the roll has no power curve.
fn roll_scale(knee: f32, limit: f32) -> f32 {
    if knee >= 1.0 || limit <= 1.0 + 1e-6 {
        return 0.0;
    }
    let xl = (limit - knee) / (1.0 - knee);
    xl / (xl.powf(POWER) - 1.0).powf(1.0 / POWER)
}

/// ACES' roll on a share `r` with its [`roll_scale`] `s`: the identity to `knee`, then the power
/// curve with a slope of one there through one at `limit`; one past it. A knee at one is
/// `min(r, 1)`.
#[inline]
fn roll_by(r: f32, knee: f32, limit: f32, s: f32) -> f32 {
    if r <= knee {
        return r;
    }
    if knee >= 1.0 || limit <= 1.0 + 1e-6 {
        return r.min(1.0);
    }
    if r >= limit {
        return 1.0;
    }
    let x = (r - knee) / (1.0 - knee);
    (knee + (1.0 - knee) * x / (1.0 + (x / s).powf(POWER)).powf(1.0 / POWER)).min(1.0)
}

/// The bound's curve: the identity to `a`, then toward `b` and never past it.
#[inline]
fn bound_at(r: f32, a: f32, b: f32) -> f32 {
    if r <= a {
        return r;
    }
    let x = (r - a) / (b - a);
    a + (b - a) * x / (1.0 + x.powf(POWER)).powf(1.0 / POWER)
}

/// `max(v, 0)` rounded over `w` either side of zero, its slope continuous.
#[inline]
fn soft_max0(v: f32, w: f32) -> f32 {
    if v <= -w {
        0.0
    } else if v >= w {
        v
    } else {
        (v + w) * (v + w) / (4.0 * w)
    }
}

#[inline]
fn horner(c: [f32; 4], t: f32) -> f32 {
    ((c[3] * t + c[2]) * t + c[1]) * t + c[0]
}

/// Where the cubic `c` (coefficients of t⁰..t³) turns in `0..hi`: the bounds of its monotone pieces
/// (`cuts[..=n]`, from 0 to `hi`) and `n`.
fn pieces(c: [f32; 4], hi: f32) -> ([f32; 4], usize) {
    let (a, b, cc) = (3.0 * c[3], 2.0 * c[2], c[1]);
    let mut cuts = [0.0, hi, hi, hi];
    let mut n = 1;
    let disc = b * b - 4.0 * a * cc;
    if disc >= 0.0 && (a != 0.0 || b != 0.0) {
        let q = -0.5 * (b + disc.sqrt().copysign(b));
        let roots = [if a != 0.0 { q / a } else { f32::NAN }, if q != 0.0 { cc / q } else { f32::NAN }];
        for r in roots {
            if r > 0.0 && r < hi {
                cuts[n] = r;
                n += 1;
            }
        }
        if n == 3 && cuts[1] > cuts[2] {
            cuts.swap(1, 2);
        }
    }
    cuts[n] = hi;
    (cuts, n)
}

/// Where the cubic `c` changes sign in `0..hi`: [`STEPS`] halvings on each of its monotone pieces,
/// then the bracket's secant.
fn sign_changes(c: [f32; 4], hi: f32, out: &mut impl FnMut(f32)) {
    let (cuts, n) = pieces(c, hi);
    for k in 0..n {
        let (mut lo, mut up) = (cuts[k], cuts[k + 1]);
        let below = horner(c, lo) < 0.0;
        if below == (horner(c, up) < 0.0) {
            continue;
        }
        for _ in 0..STEPS {
            let mid = 0.5 * (lo + up);
            if (horner(c, mid) < 0.0) == below {
                lo = mid;
            } else {
                up = mid;
            }
        }
        // the last bracket's secant
        let (flo, fup) = (horner(c, lo), horner(c, up));
        out(if flo != fup { (lo + (up - lo) * flo / (flo - fup)).clamp(lo, up) } else { 0.5 * (lo + up) });
    }
}

/// The constant-lightness, constant-hue OkLab line through a colour: cube-rooted LMS `l + t·d`, the
/// colour's OkLab chroma `c`. At `t = 1` it is the colour itself.
#[derive(Clone, Copy, Debug)]
struct Line {
    l: f32,
    c: f32,
    d: [f32; 3],
}

impl Line {
    /// `None` for zero or negative lightness and for neutrals, which have no hue to hold.
    fn new(lab: [f32; 3]) -> Option<Line> {
        let [l, a, b] = lab;
        let c = a.hypot(b);
        if !(l > 0.0 && c > 1e-7) {
            return None;
        }
        let m = &mats().from_lab;
        Some(Line { l, c, d: std::array::from_fn(|i| m[i][1] * a + m[i][2] * b) })
    }

    /// Linear RGB at chroma scale `t`, through `m` (OkLab's LMS → that RGB).
    #[inline]
    fn at(&self, m: &M3, t: f32) -> [f32; 3] {
        mul3(
            m,
            self.d.map(|d| {
                let q = self.l + t * d;
                q * q * q
            }),
        )
    }

    /// Where the search along the line ends: where the first cube-rooted LMS reaches 0 (every gamut
    /// ends before it, and past it the channels fold back), or at [`MAX_CHROMA`].
    fn reach(&self) -> f32 {
        self.d.iter().filter(|d| **d < 0.0).map(|d| self.l / -d).fold(MAX_CHROMA / self.c, f32::min)
    }

    /// Each channel of the gamut `m` along the line as a cubic in `t`, >= 0 inside its lower face.
    fn faces(&self, m: &M3) -> [[f32; 4]; 3] {
        let l = self.l;
        m.map(|row| {
            let mut c = [0f32; 4];
            for (w, d) in row.iter().zip(self.d) {
                c[0] += w * l * l * l;
                c[1] += w * 3.0 * l * l * d;
                c[2] += w * 3.0 * l * d * d;
                c[3] += w * d * d * d;
            }
            c
        })
    }

    /// Whether the line stays inside the lower faces of `m` all along `0..hi`.
    fn stays_inside(&self, m: &M3, hi: f32) -> bool {
        self.faces(m).iter().all(|c| {
            let (cuts, k) = pieces(*c, hi);
            cuts[..=k].iter().all(|t| horner(*c, *t) >= 0.0)
        })
    }

    /// Total length of the intervals inside the lower faces of `m` along `0..hi`.
    fn extent(&self, m: &M3, hi: f32) -> f32 {
        // Three cubics have at most nine crossings, plus the two search bounds.
        let mut cuts = [0f32; 11];
        let mut n = 2;
        cuts[1] = hi;
        for c in self.faces(m) {
            sign_changes(c, hi, &mut |t| {
                cuts[n] = t;
                n += 1;
            });
        }
        let cuts = &mut cuts[..n];
        cuts.sort_by(f32::total_cmp);
        cuts.windows(2)
            .map(|w| {
                let (mid, half) = (0.5 * (w[0] + w[1]), 0.5 * (w[1] - w[0]));
                if self.at(m, mid).iter().all(|v| *v >= 0.0) { 2.0 * half } else { 0.0 }
            })
            .sum()
    }

    /// The chroma scale the colour moves to: its chroma relative to `extent` compressed past
    /// `knee`, `limit` landing on the extent and anything further on it; `None` when it stays.
    fn compressed(&self, extent: f32, knee: f32, limit: f32) -> Option<f32> {
        if extent.is_nan() || extent <= 0.0 {
            return Some(0.0);
        }
        let s = 1.0 / extent;
        let mapped = knee_curve(s, knee, limit).min(1.0);
        (mapped != s).then_some(mapped * extent)
    }

    /// The scene knee on this line (Rec. 2020 without an upper bound); `None` inside the knee.
    fn scene(&self, knee: f32, limit: f32) -> Option<[f32; 3]> {
        let w = &mats().working;
        // The scene gamut is a cone: normalizing lightness keeps its boundary independent of
        // exposure and the cubic coefficients small enough for HDR samples.
        let normalized = Self { l: 1.0, c: self.c / self.l, d: self.d.map(|v| v / self.l) };
        if normalized.stays_inside(w, 1.0 / knee) {
            return None;
        }
        let t = normalized.compressed(normalized.extent(w, normalized.reach()), knee, limit)?;
        Some(self.at(w, t))
    }
}

/// How far the line is out of the cube at `e`, counted from `t0`, in the output's units: past `t0`
/// the deepest any channel has been under zero between them, short of it the least any one channel
/// has been under zero all the way between. Rising with `e`. Each channel's least and most over a
/// stretch are at its ends or where it turns (`turns`, from [`pieces`]).
fn depth(faces: &[[f32; 4]; 3], turns: &[([f32; 4], usize); 3], t0: f32, e: f32) -> f32 {
    let (a, b) = if e >= t0 { (t0, e) } else { (e, t0) };
    let mut d = f32::NEG_INFINITY;
    for (c, (cuts, n)) in faces.iter().zip(turns) {
        let (va, vb) = (horner(*c, a), horner(*c, b));
        let (mut low, mut high) = (va.min(vb), va.max(vb));
        for u in &cuts[1..*n] {
            if *u > a && *u < b {
                let v = horner(*c, *u);
                low = low.min(v);
                high = high.max(v);
            }
        }
        d = d.max(if e >= t0 { -low } else { -high });
    }
    d
}

/// The output gamut roll for one output space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Op {
    /// Linear Rec. 2020 → the output's linear RGB and back.
    to_out: M3,
    from_out: M3,
    /// OkLab's LMS → the output's linear RGB.
    lms_to_out: M3,
    params: Params,
    /// The rail's and the roll's [`roll_scale`], worked out once.
    rail_scale: f32,
    roll_scale: f32,
}

impl Op {
    /// The roll into `space`. Rec. 2020 holds the working space, so it takes the rail alone and
    /// goes straight to its edge.
    fn new(space: OutputSpace) -> Op {
        let params = if space == OutputSpace::Rec2020 { Params { bound: None, roll: [1.0, 1.0], ..Params::SCENE } } else { Params::SCENE };
        let to_out = space.from_working();
        Op {
            to_out,
            from_out: space.rgb_space().to_space(&li_color::REC2020).to_f32(),
            lms_to_out: lms_to(&to_out),
            params,
            rail_scale: roll_scale(params.rail[0], params.rail[1]),
            roll_scale: roll_scale(params.roll[0], params.roll[1]),
        }
    }

    /// The roll into `space`, built once per process.
    pub fn of(space: OutputSpace) -> &'static Op {
        static OPS: OnceLock<[Op; OutputSpace::ALL.len()]> = OnceLock::new();
        // `ALL` lists the spaces in declaration order.
        &OPS.get_or_init(|| OutputSpace::ALL.map(Op::new))[space as usize]
    }

    /// Working colour `c` (linear Rec. 2020) into the output, linear, inside its cube.
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        self.unclamped(c).map(|v| v.clamp(0.0, 1.0))
    }

    /// [`Op::apply`] before the final clamp, which takes rounding under zero and at most a
    /// hundredth over one (a colour past white's line bowing over it on its way in).
    pub fn unclamped(&self, c: [f32; 3]) -> [f32; 3] {
        self.solve(c, true)
    }

    /// [`Op::unclamped`] with the early out or without: the same to the bit either way.
    fn solve(&self, c: [f32; 3], early: bool) -> [f32; 3] {
        // A colour past every number is left to the final clamp.
        if !c.iter().all(|v| v.is_finite()) {
            return mul3(&self.to_out, c);
        }
        let (mut c, railed) = self.rail(c);
        let o = mul3(&self.to_out, c);
        let (lo, hi) = (o[0].min(o[1]).min(o[2]), o[0].max(o[1]).max(o[2]));
        // Most pixels end here: well inside, and under the rail's knee.
        if early && !railed && lo >= self.early() * hi && hi <= 1.0 {
            return o;
        }
        let mut line = Line::new(self.lab(c));
        let mut rho = line.map_or(0.0, |l| self.reach_along(&l));
        if let Some([a, b]) = self.params.bound
            && rho > a
        {
            let q = (bound_at(rho, a, b) - 1.0) / (rho - 1.0);
            let w = self.params.soft * hi.max(1e-6);
            let o = if self.params.soft > 0.0 { o.map(|v| q * v + (1.0 - q) * soft_max0(v, w)) } else { o.map(|v| if v < 0.0 { v * q } else { v }) };
            c = mul3(&self.from_out, o);
            line = Line::new(self.lab(c));
            rho = line.map_or(0.0, |l| self.reach_along(&l));
        }
        let Some(line) = line else {
            return mul3(&self.to_out, c);
        };
        let [knee, limit] = self.params.roll;
        let p = if rho > knee { line.at(&self.lms_to_out, roll_by(rho, knee, limit, self.roll_scale) / rho) } else { mul3(&self.to_out, c) };
        // What is left past a lower face goes in to it along the straight line to gray, a move as
        // smooth as the colour's, not the final clamp's turn of hue: what the spring leaves where
        // the line grazes a face, and (unlike Greycard, whose outputs hold no colour past the
        // spectral locus) a ProPhoto colour past the locus, whose OkLab line is taken at zero cone
        // response.
        let gray = line.at(&self.lms_to_out, 0.0)[0];
        let back = p.iter().filter(|v| **v < 0.0).fold(1.0f32, |back, v| back.min(gray / (gray - v)));
        if back < 1.0 { p.map(|v| gray + back * (v - gray)) } else { p }
    }

    /// The rail on a working colour: the colour, and whether a channel moved.
    fn rail(&self, c: [f32; 3]) -> ([f32; 3], bool) {
        let [knee, limit] = self.params.rail;
        // The luminance is held a hair under white: a colour past the working cube can be that
        // bright with a channel far under it, and the roll then takes every channel over the
        // luminance to white as it nears one.
        let y = li_color::luminance_2020(c).clamp(0.0, 1.0 - 1e-4);
        let head = 1.0 - y;
        let m = mats();
        let r = mul3(&m.to_srgb, c);
        let mut moved = false;
        let mut q = 1.0f32;
        let mut out = r;
        for k in 0..3 {
            let e = (r[k] - y) / head;
            if e > knee {
                out[k] = y + head * roll_by(e, knee, limit, self.rail_scale);
                if r[k] > 0.0 {
                    q = q.min(out[k] / r[k]);
                }
                moved = true;
            }
        }
        if !moved {
            return (c, false);
        }
        // A channel under zero takes the least scale any channel got, so lightness does not turn back.
        for v in &mut out {
            if *v < 0.0 {
                *v *= q;
            }
        }
        (mul3(&m.from_srgb, out), true)
    }

    /// OkLab of a working colour with negative cone responses held at zero: such a colour is past
    /// what any eye sees and every output, and the cube root's turn through zero would swing its
    /// hue by tens of degrees for a change in the fifth place.
    fn lab(&self, c: [f32; 3]) -> [f32; 3] {
        let m = mats();
        mul3(&m.to_lab, mul3(&m.to_lms, c).map(|v| v.max(0.0).cbrt()))
    }

    /// The reach of a working colour: its chroma over the output edge's along its OkLab line, the
    /// lower faces alone. Zero nearer gray than [`Params::onset`], for neutrals and for black.
    pub fn reach(&self, c: [f32; 3]) -> f32 {
        Line::new(self.lab(c)).map_or(0.0, |l| self.reach_along(&l))
    }

    /// [`Op::reach`] along a colour's line.
    ///
    /// Along the line a channel can leave the cube and come back, or run along a face, and wherever
    /// it grazes a face any single crossing slides by the graze's length for a tiny change of the
    /// colour. So the edge is where the line's depth past the faces ([`depth`], held rising) meets
    /// a [`SPRING`] to the chord: where the straight line from gray through the colour leaves the
    /// lower faces, which has one exit and moves with the colour as smoothly as the colour does. An
    /// exit behind an inside colour does not count.
    fn reach_along(&self, line: &Line) -> f32 {
        let m = &self.lms_to_out;
        let span = 1.0 / self.params.onset();
        let faces = line.faces(m);
        let gray = faces[0][0];
        if gray.is_nan() || gray <= 0.0 {
            return 0.0;
        }
        // Where the straight line from gray through the colour leaves the lower faces, as a share
        // of the way to the colour.
        let chord = line.at(m, 1.0).iter().filter(|v| **v < gray).fold(f32::INFINITY, |t, v| t.min(gray / (gray - v))).min(span);
        let t0 = chord.min(1.0);
        let n = line.at(m, t0).into_iter().fold(gray, f32::max);
        let turns = faces.map(|c| pieces(c, span));
        let rise = |e: f32| depth(&faces, &turns, t0, e) / n + SPRING * (e - chord);
        if rise(span) <= 0.0 {
            return 0.0;
        }
        let (mut lo, mut hi) = (0.0f32, span);
        for _ in 0..BISECT {
            let mid = 0.5 * (lo + hi);
            if rise(mid) > 0.0 {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let edge = 0.5 * (lo + hi);
        if edge >= span { 0.0 } else { 1.0 / edge }
    }

    /// The early out's share: [`EARLY`], or none where the op acts only outside the output.
    fn early(&self) -> f32 {
        if self.params.onset() >= 1.0 { 0.0 } else { EARLY }
    }

    /// What the shader's `GamutOp` is handed: the rail's knee, limit, scale and the bound's soft
    /// share; the bound's on (1 or 0), onset, asymptote and the early out's share; the roll's knee,
    /// limit, scale and the onset. Then the output back to the working space and OkLab's LMS to the
    /// output, rows.
    pub fn shader(&self) -> ([[f32; 4]; 3], [M3; 2]) {
        let p = &self.params;
        let bound = p.bound.unwrap_or([0.0; 2]);
        (
            [
                [p.rail[0], p.rail[1], self.rail_scale, p.soft],
                [if p.bound.is_some() { 1.0 } else { 0.0 }, bound[0], bound[1], self.early()],
                [p.roll[0], p.roll[1], self.roll_scale, p.onset()],
            ],
            [self.from_out, self.lms_to_out],
        )
    }
}

/// The scene knee on scene-linear Rec. 2020 `c` (no upper bound): chroma past `knee` of the
/// Rec. 2020 gamut's extent is compressed with `limit` times the extent landing on it, and anything
/// beyond on it. Colours inside the knee, neutrals and non-positive lightness return unchanged.
pub fn scene(c: [f32; 3], knee: f32, limit: f32) -> [f32; 3] {
    Line::new(oklab_from_2020(c)).and_then(|line| line.scene(knee, limit)).unwrap_or(c)
}

/// [`scene`] on an OkLab colour, returned as linear Rec. 2020.
pub fn scene_lab(lab: [f32; 3], knee: f32, limit: f32) -> [f32; 3] {
    match Line::new(lab) {
        Some(line) => line.scene(knee, limit).unwrap_or_else(|| line.at(&mats().working, 1.0)),
        None => oklab_to_2020(lab),
    }
}

#[cfg(test)]
mod output_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::OutputSpace;
    use li_color::perceptual::lab_to_lch;

    const KNEE: f32 = crate::tone2::SCENE_GAMUT_KNEE;

    fn hue_error(a: [f32; 3], b: [f32; 3]) -> f32 {
        let (ha, hb) = (lab_to_lch(oklab_from_2020(a))[2], lab_to_lch(oklab_from_2020(b))[2]);
        (ha - hb + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
    }

    /// The colour at OkLab lightness `l`, hue `h` and chroma `c`, in linear Rec. 2020.
    fn lch(l: f32, c: f32, h: f32) -> [f32; 3] {
        oklab_to_2020([l, c * h.cos(), c * h.sin()])
    }

    /// The output gamut's first edge chroma at (l, h), found finely and without slack.
    fn exact_edge(space: OutputSpace, l: f32, h: f32) -> f32 {
        let m = space.from_working();
        let inside = |c: f32| mul3(&m, lch(l, c, h)).iter().all(|v| (0.0..=1.0).contains(v));
        let step = (1..=2000).map(|i| i as f32 * 1e-3).find(|c| !inside(*c)).unwrap_or(2.0);
        let (mut lo, mut hi) = (step - 1e-3, step);
        for _ in 0..30 {
            let mid = 0.5 * (lo + hi);
            if inside(mid) { lo = mid } else { hi = mid }
        }
        lo
    }

    /// The OkLab hue (radians) of an output's primary.
    fn primary_hue(space: OutputSpace, primary: [f32; 3]) -> f32 {
        let lab = oklab_from_2020(mul3(&space.rgb_space().to_space(&li_color::REC2020).to_f32(), primary));
        lab[2].atan2(lab[1])
    }

    /// The finished output colour of `d` in `space`, in Rec. 2020.
    fn render(space: OutputSpace, d: [f32; 3]) -> [f32; 3] {
        mul3(&space.rgb_space().to_space(&li_color::REC2020).to_f32(), Op::of(space).apply(d))
    }

    #[test]
    fn colours_under_the_knees_are_returned_bit_for_bit() {
        for space in OutputSpace::ALL {
            let op = Op::of(space);
            let to_out = space.from_working();
            let mut kept = 0;
            for li in 1..20 {
                let l = li as f32 / 20.0;
                for hi in 0..72 {
                    let h = hi as f32 * std::f32::consts::TAU / 72.0;
                    // the roll starts at 0.71 of the way to the first exit from gray at the
                    // least (sRGB's blue corner, where the spring holds the edge in)
                    for f in [0.2, 0.6, 0.7] {
                        let d = lch(l, f * exact_edge(space, l, h), h);
                        // the rail moves bright channels near white by design
                        if op.rail(d).1 {
                            continue;
                        }
                        kept += 1;
                        assert_eq!(op.unclamped(d), mul3(&to_out, d), "{} {d:?}", space.label());
                    }
                }
            }
            assert!(kept > 3000, "{}: {kept}", space.label());
            // neutrals and black
            for v in [0.0, 0.18, 0.5] {
                assert_eq!(op.unclamped([v; 3]), mul3(&to_out, [v; 3]));
            }
        }
    }

    #[test]
    fn colours_pushed_out_of_each_output_gamut_keep_their_hue() {
        // Saturated hues at many lightnesses, just inside and just past the output's edge, where
        // the roll alone acts. Further out the bound moves a colour toward the output's nearest
        // colour, its hue too, by design.
        let mut colours = Vec::new();
        for l in [0.02, 0.05].into_iter().chain((2..20).map(|i| i as f32 * 0.05)) {
            for hi in 0..48 {
                let h = hi as f32 * std::f32::consts::TAU / 48.0;
                colours.push((l, h));
            }
        }
        for space in OutputSpace::ALL {
            let op = Op::of(space);
            let (mut worst, mut lightness) = ((0f32, [0f32; 3]), 0f32);
            for &(l, h) in &colours {
                let edge = exact_edge(space, l, h);
                for f in [0.99, 1.02] {
                    let d = lch(l, f * edge, h);
                    if mul3(&li_color::perceptual::oklab_matrices()[0], d).iter().any(|v| *v <= 0.0) || op.rail(d).1 {
                        continue; // past the spectral locus' cone, or taken toward white by the rail
                    }
                    let out = render(space, d);
                    let e = hue_error(out, d).abs();
                    if e > worst.0 {
                        worst = (e, d);
                    }
                    lightness = lightness.max((oklab_from_2020(out)[0] - l).abs());
                }
            }
            // Rec. 2020 goes straight to its edge, where the spring costs a hair of hue
            assert!(worst.0 < 2e-3, "{}: hue moved by {} rad at {:?}", space.label(), worst.0, worst.1);
            assert!(lightness < 2e-4, "{}: OkLab lightness moved by {lightness}", space.label());
        }
    }

    #[test]
    fn small_changes_of_a_colour_move_its_knees_little() {
        // Nearby working colours exercise sensitivity to the small input differences between
        // CPU and GPU rendering, including hue lines with multiple gamut intervals.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32 * 1.2 - 0.1
        };
        let colours: Vec<[f32; 3]> = (0..20_000).map(|_| [random(), random(), random()]).collect();
        let nudged = |d: [f32; 3]| [d[0] * (1.0 + 2e-5), d[1] * (1.0 - 1e-5), d[2] * (1.0 + 1e-5)];
        let moved = |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]).abs()).fold(0f32, f32::max);
        for space in [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::AdobeRgb, OutputSpace::Rec2020] {
            let op = Op::of(space);
            let worst = colours.iter().map(|d| moved(op.unclamped(*d), op.unclamped(nudged(*d)))).fold(0f32, f32::max);
            eprintln!("{}: nudge {worst}", space.label());
            assert!(worst < 1e-3, "{}: a 2e-5 nudge moves the output knee by {worst}", space.label());
        }
        let knee = |d: [f32; 3]| scene(d.map(|v| v * 3.0), 0.99, 2.5);
        let worst = colours.iter().map(|d| moved(knee(*d), knee(nudged(*d)))).fold(0f32, f32::max);
        assert!(worst < 1e-2, "a 2e-5 nudge moves the scene knee by {worst}");
    }

    #[test]
    fn the_knee_is_continuous_monotone_and_lands_inside_the_gamut() {
        for space in [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::AdobeRgb] {
            let op = Op::of(space);
            let from_out = space.rgb_space().to_space(&li_color::REC2020).to_f32();
            for (l, h) in [(0.45f32, -1.67f32), (0.63, 0.5), (0.85, 1.9), (0.3, 3.0), (0.7, -2.5)] {
                let edge = exact_edge(space, l, h);
                let chroma = |f: f32| {
                    let out = op.unclamped(lch(l, f * edge, h));
                    let lab = oklab_from_2020(mul3(&from_out, out));
                    (lab[1].hypot(lab[2]) / edge, out)
                };
                let mut previous = 0.0f32;
                let mut steepest = 0.0f32;
                // up to 2.5 times the edge's chroma: further out the colours leave the LMS cone
                for i in 0..=1600 {
                    let f = 0.9 + i as f32 * 1e-3;
                    let (c, out) = chroma(f);
                    assert!(c.is_finite());
                    let corner = primary_hue(space, [0.0, 0.0, 1.0]);
                    let near = ((h - corner + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI).abs() < 0.1;
                    // past the edge the bound dips the chroma by up to 1.1e-4 of the edge's
                    let tolerance = if near { 1e-3 / edge } else { 2e-4 };
                    assert!(c >= previous - tolerance, "{} at ({l}, {h}): chroma {c} after {previous} at {f}", space.label());
                    if i > 0 {
                        steepest = steepest.max(c - previous);
                    }
                    previous = c;
                    let inside = out.iter().all(|v| (-1e-6..=1.0 + 1e-6).contains(v));
                    assert!(inside, "{} at ({l}, {h}): {out:?} outside the gamut at {f}", space.label());
                }
                // no jump anywhere along the sweep: steps stay near the input's 1e-3
                assert!(steepest < 1.5e-3, "{} at ({l}, {h}): step {steepest}", space.label());
            }
        }
    }

    #[test]
    fn scene_curve_is_c1_at_the_knee_and_maps_the_limit_to_the_edge() {
        let k = KNEE;
        for limit in [1.05f32, 1.6, 2.5, 6.0] {
            let slope = |a: f32, b: f32| (knee_curve(b, k, limit) - knee_curve(a, k, limit)) / (b - a);
            assert_eq!(slope(k - 1e-3, k), 1.0);
            // the slope beyond the knee tends to 1 as the step shrinks (it falls off as u^1.2)
            let (coarse, fine) = (slope(k, k + 1e-3), slope(k, k + 1e-4));
            assert!((fine - 1.0).abs() < 5e-3 && fine > coarse, "slopes {coarse} {fine} at limit {limit}");
            assert!((knee_curve(limit, k, limit) - 1.0).abs() < 1e-5);
            let mut previous = 0.0;
            for i in 0..=1000 {
                let v = knee_curve(i as f32 * limit / 1000.0, k, limit);
                assert!(v >= previous && v <= 1.0 + 1e-5);
                previous = v;
            }
        }
        assert_eq!(knee_curve(1.3, KNEE, 1.0), 1.3, "a limit inside the gamut compresses nothing");
    }

    #[test]
    fn scene_compression_is_independent_of_exposure() {
        for c in [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [-0.1, 0.5, 0.2], [0.8, -0.02, 0.1]] {
            let reference = scene(c, 0.99, 2.5);
            for exposure in [1e-6, 0.01, 10.0, 1000.0, 1e6, 1e30] {
                let out = scene(c.map(|v| v * exposure), 0.99, 2.5).map(|v| v / exposure);
                for i in 0..3 {
                    assert!(
                        out[i].is_finite() && (out[i] - reference[i]).abs() < 2e-5,
                        "{c:?} at exposure {exposure}: {out:?}, expected {reference:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn hostile_inputs_stay_finite() {
        let op = Op::of(OutputSpace::Srgb);
        for d in [[0.0; 3], [-1.0, -2.0, -3.0], [1e-30, 0.0, 0.0], [1e6, -1e6, 3.0], [-0.2, 0.5, 0.1], [0.0, 0.0, 5.0], [2.0, 2.0, 2.0]] {
            assert!(op.unclamped(d).iter().all(|v| v.is_finite()), "{d:?}");
            assert!(scene(d, 0.99, 2.5).iter().all(|v| v.is_finite()), "{d:?}");
        }
    }

    #[test]
    fn the_scene_knee_holds_hue_and_contains_colours_past_rec2020() {
        let working = &mats().working;
        for li in 1..12 {
            let l = li as f32 * 0.15;
            for hi in 0..36 {
                let h = hi as f32 * std::f32::consts::TAU / 36.0;
                let line = Line::new([l, h.cos(), h.sin()]).unwrap();
                let edge = line.extent(working, line.reach());
                let mut previous = 0.0f32;
                for f in [0.5, 0.95, 1.0, 1.2, 1.6, 2.4] {
                    let c = lch(l, f * edge, h);
                    let out = scene(c, 0.99, 2.5);
                    assert!(hue_error(out, c).abs() < 1e-3, "({l}, {h}) x{f}: {c:?} -> {out:?}");
                    let lab = oklab_from_2020(out);
                    assert!((lab[0] - l).abs() < 1e-3 * l.max(1.0));
                    let n = l * l * l;
                    assert!(out.iter().all(|v| *v >= -1e-3 * n), "({l}, {h}) x{f}: {out:?}");
                    let chroma = lab[1].hypot(lab[2]);
                    assert!(chroma >= previous, "({l}, {h}) x{f}: chroma {chroma} after {previous}");
                    previous = chroma;
                    if f < 0.99 {
                        assert_eq!(out, c);
                    }
                }
            }
        }
    }
}
