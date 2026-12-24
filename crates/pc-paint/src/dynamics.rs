//! From input points to dabs: smoothing, brush pose, path walking (spacing, airbrush build-up) and
//! the per-dab dynamics (shape, scattering, transfer, colour, texture depth).
//!
//! Everything is incremental (feed points in any chunking, get the same dabs) and deterministic:
//! jitter comes from [`crate::rng`] keyed by the stroke seed and the step/dab index.

use photocraft_geom::Point;

use crate::brush::{BrushSettings, Control, Dynamic, Smoothing};
use crate::rng::{rand_signed, rand01, stream};
use crate::{Dab, StrokePoint};

/// Maximum pulled-string length at 100 % smoothing, in screen pixels: 150 px at 50 %, as measured
/// in the reference application.
pub const MAX_STRING_PX: f64 = 300.0;
/// Stroke time over which exponential smoothing moves its fraction of the way to the pointer.
const SMOOTHING_STEP_MS: f64 = 16.0;
/// Exponential smoothing's time constant at 100 % smoothing, in ms, and the power of the amount
/// it scales by: `tau = SMOOTHING_TAU_MS · amount^SMOOTHING_TAU_EXP`. Fitted to the reference
/// application's lag: a 200 px drag in 40 moves 10 ms apart ends 19 px short at 10 % (tau 43 ms)
/// and 78 px short at 50 % (tau 173 ms).
const SMOOTHING_TAU_MS: f64 = 314.0;
const SMOOTHING_TAU_EXP: f64 = 0.864;

/// The fraction of the way to the pointer exponential smoothing moves in one
/// [`SMOOTHING_STEP_MS`] at `amount` (0..1, above 0).
pub(crate) fn smoothing_pull(amount: f64) -> f64 {
    let tau = SMOOTHING_TAU_MS * amount.clamp(0.0, 1.0).powf(SMOOTHING_TAU_EXP);
    if tau > 0.0 { 1.0 - (-SMOOTHING_STEP_MS / tau).exp() } else { 1.0 }
}

/// With Spacing unchecked, one dab per this many milliseconds of stroke time, so faster strokes
/// space their dabs further apart (Photoshop: "the speed of the cursor determines the spacing").
pub const SPEED_SPACING_MS: f64 = 8.0;

/// Densest speed spacing, in pixels between dabs (a slow, long stroke never floods the buffer).
const MIN_SPEED_STEP: f64 = 0.5;
/// Maximum airbrush catch-up dabs for one input segment.
const MAX_AIRBRUSH_DABS_PER_SEGMENT: usize = 512;
/// Most steps one distance-spaced segment emits: two far-apart points at a quarter-pixel spacing
/// would otherwise be billions of steps.
const MAX_DISTANCE_STEPS_PER_SEGMENT: usize = 1 << 20;
/// Most steps one stroke emits in total, over all its segments and spacing modes; later ones are
/// dropped (a real stroke is orders of magnitude shorter).
const MAX_STEPS_PER_STROKE: u64 = 1 << 21;

#[inline]
fn lerp_pt(a: &StrokePoint, b: &StrokePoint, f: f64) -> StrokePoint {
    let ff = f as f32;
    StrokePoint {
        x: a.x + (b.x - a.x) * f,
        y: a.y + (b.y - a.y) * f,
        pressure: a.pressure + (b.pressure - a.pressure) * ff,
        tilt_x: a.tilt_x + (b.tilt_x - a.tilt_x) * ff,
        tilt_y: a.tilt_y + (b.tilt_y - a.tilt_y) * ff,
        rotation: a.rotation + (b.rotation - a.rotation) * ff,
        wheel: a.wheel + (b.wheel - a.wheel) * ff,
        time: a.time + (b.time - a.time) * f,
    }
}

// Smoothing

/// Incremental stroke smoothing: exponential (with optional time-based catch-up) or pulled string.
#[derive(Clone, Debug)]
pub struct Smoother {
    cfg: Smoothing,
    zoom: f64,
    pos: Option<StrokePoint>,
    last_input: Option<StrokePoint>,
    /// Has time passed between two input points? Then the stroke is timed, and a later point
    /// with no time since the last one moves the brush no further (not by the untimed pull).
    timed: bool,
}

impl Smoother {
    /// `zoom` is the view zoom (only used with `adjust_for_zoom`).
    pub fn new(cfg: &Smoothing, zoom: f32) -> Self {
        Self { cfg: cfg.clone(), zoom: f64::from(zoom.max(0.01)), pos: None, last_input: None, timed: false }
    }

    fn active(&self) -> bool {
        self.cfg.amount > 0.0
    }

    /// Feed one input point; returns the brush positions to paint through.
    pub fn push(&mut self, p: StrokePoint, out: &mut Vec<StrokePoint>) {
        // A point without a position is dropped: kept, it would make every later smoothed position NaN.
        if !(p.x.is_finite() && p.y.is_finite()) {
            return;
        }
        let prev_input = self.last_input.replace(p);
        if !self.active() {
            out.push(p);
            return;
        }
        let Some(pos) = self.pos else {
            self.pos = Some(p);
            out.push(p);
            return;
        };
        let amount = f64::from(self.cfg.amount.clamp(0.0, 1.0));
        if self.cfg.pulled_string {
            let mut len = amount * MAX_STRING_PX;
            if self.cfg.adjust_for_zoom {
                len /= self.zoom;
            }
            let (dx, dy) = (p.x - pos.x, p.y - pos.y);
            let d = (dx * dx + dy * dy).sqrt();
            if d > len {
                let k = (d - len) / d;
                let np = StrokePoint { x: pos.x + dx * k, y: pos.y + dy * k, ..p };
                self.pos = Some(np);
                out.push(np);
            }
            return;
        }
        // Exponential: every SMOOTHING_STEP_MS of stroke time moves `smoothing_pull` of the way
        // towards the pointer, so the feel doesn't depend on how often the device reports. The
        // reference has no measurement for input without timestamps: it takes one step per point,
        // `1 - amount` of the way.
        let dt = prev_input.map_or(0.0, |q| p.time - q.time);
        let still = prev_input.is_some_and(|q| q.x == p.x && q.y == p.y);
        if still && !self.cfg.catch_up {
            // Without Stroke Catch-Up the brush stops while the pointer pauses, but its time runs
            // on: a held airbrush keeps depositing there.
            out.push(StrokePoint { x: pos.x, y: pos.y, ..p });
            return;
        }
        let has_time = dt > 0.0 && dt.is_finite();
        self.timed |= has_time;
        if self.timed && !has_time {
            // No time passed (two reports in one millisecond): the brush stays where it is.
            return;
        }
        let (iters, step) = if has_time {
            let steps = dt / SMOOTHING_STEP_MS;
            let iters = steps.ceil().clamp(1.0, 64.0);
            // Each of `iters` moves covers `steps / iters` steps' worth of pull.
            (iters as usize, 1.0 - (1.0 - smoothing_pull(amount)).powf(steps.min(64.0) / iters))
        } else {
            (1, 1.0 - amount.min(0.95))
        };
        let mut cur = pos;
        for _ in 0..iters {
            cur = StrokePoint { x: cur.x + (p.x - cur.x) * step, y: cur.y + (p.y - cur.y) * step, ..p };
            out.push(cur);
        }
        self.pos = Some(cur);
    }

    /// End of stroke: with Catch-Up On Stroke End the brush finishes at the last pointer position.
    pub fn finish(&mut self, out: &mut Vec<StrokePoint>) {
        if !self.active() || !self.cfg.catch_up_on_end {
            return;
        }
        if let (Some(pos), Some(last)) = (self.pos, self.last_input)
            && (pos.x != last.x || pos.y != last.y)
        {
            self.pos = Some(last);
            out.push(last);
        }
    }
}

// Spline path (local-image)

/// local-image: pointer samples joined by a centripetal Catmull–Rom spline instead of straight
/// lines, so fast curved strokes stay round (as Compositor and Krita do). Each segment
/// `P1 → P2` is drawn once `P3` is known (one sample of lag); `finish` draws the last one.
/// Collinear samples stay on their line.
#[derive(Clone, Debug, Default)]
pub struct Spliner {
    pts: Vec<StrokePoint>,
}

/// Longest straight piece of a subdivided spline segment (document pixels).
const SPLINE_STEP: f64 = 2.0;

impl Spliner {
    pub fn push(&mut self, p: StrokePoint, out: &mut Vec<StrokePoint>) {
        // A pause in place (airbrush build-up, a pressure change on the spot): draw what is
        // pending up to here, then pass the sample through and start the curve afresh.
        if let Some(last) = self.pts.last()
            && (p.x - last.x).hypot(p.y - last.y) < 0.01
        {
            self.finish(out);
            out.push(p);
            self.pts.push(p);
            return;
        }
        self.pts.push(p);
        match self.pts.len() {
            1 => out.push(p),
            2 => {}
            _ => {
                let n = self.pts.len();
                let (b, c, d) = (self.pts[n - 3], self.pts[n - 2], self.pts[n - 1]);
                // The first segment has no point before it: mirror the next one.
                let a = if n >= 4 { self.pts[n - 4] } else { reflect(&c, &b) };
                segment(&a, &b, &c, &d, out);
                if self.pts.len() > 4 {
                    self.pts.remove(0);
                }
            }
        }
    }

    /// Draws the pending last segment (the stroke ends, or pauses).
    pub fn finish(&mut self, out: &mut Vec<StrokePoint>) {
        let n = self.pts.len();
        if n >= 2 {
            let (b, c) = (self.pts[n - 2], self.pts[n - 1]);
            let a = if n >= 3 { self.pts[n - 3] } else { reflect(&c, &b) };
            segment(&a, &b, &c, &reflect(&b, &c), out);
        }
        self.pts.clear();
    }
}

/// `p` mirrored through `about` (a phantom end point that keeps the end tangent straight).
fn reflect(p: &StrokePoint, about: &StrokePoint) -> StrokePoint {
    let mut q = *about;
    q.x = 2.0 * about.x - p.x;
    q.y = 2.0 * about.y - p.y;
    q
}

/// Points along the centripetal Catmull–Rom segment `b → c` (excluding `b`, including `c`),
/// evaluated with the Barry–Goldman pyramid; attributes follow the segment parameter.
fn segment(a: &StrokePoint, b: &StrokePoint, c: &StrokePoint, d: &StrokePoint, out: &mut Vec<StrokePoint>) {
    let len = (c.x - b.x).hypot(c.y - b.y);
    let pieces = ((len / SPLINE_STEP).ceil() as usize).clamp(1, 256);
    let knot = |p: &StrokePoint, q: &StrokePoint| (q.x - p.x).hypot(q.y - p.y).sqrt().max(1e-4);
    let t0 = 0.0;
    let t1 = t0 + knot(a, b);
    let t2 = t1 + knot(b, c);
    let t3 = t2 + knot(c, d);
    let mix = |p: (f64, f64), q: (f64, f64), ta: f64, tb: f64, t: f64| {
        let (u, v) = ((tb - t) / (tb - ta), (t - ta) / (tb - ta));
        (p.0 * u + q.0 * v, p.1 * u + q.1 * v)
    };
    let (pa, pb, pc, pd) = ((a.x, a.y), (b.x, b.y), (c.x, c.y), (d.x, d.y));
    for i in 1..=pieces {
        let f = i as f64 / pieces as f64;
        let t = t1 + (t2 - t1) * f;
        let a1 = mix(pa, pb, t0, t1, t);
        let a2 = mix(pb, pc, t1, t2, t);
        let a3 = mix(pc, pd, t2, t3, t);
        let b1 = mix(a1, a2, t0, t2, t);
        let b2 = mix(a2, a3, t1, t3, t);
        let (x, y) = mix(b1, b2, t1, t2, t);
        let mut q = lerp_pt(b, c, f);
        if x.is_finite() && y.is_finite() {
            q.x = x;
            q.y = y;
        }
        out.push(q);
    }
}

/// Smooth a whole point list with the brush's smoothing settings.
pub fn smooth_points(cfg: &Smoothing, zoom: f32, pts: &[StrokePoint]) -> Vec<StrokePoint> {
    let mut s = Smoother::new(cfg, zoom);
    let mut out = Vec::with_capacity(pts.len());
    for p in pts {
        s.push(*p, &mut out);
    }
    s.finish(&mut out);
    out
}

// Path walking

/// One spacing (or airbrush time) step along the path.
#[derive(Clone, Copy, Debug)]
pub struct StepInput {
    pub point: StrokePoint,
    /// Visual (counter-clockwise, y-up) direction of travel in radians.
    pub direction: f32,
    pub initial_direction: f32,
    /// Sequential step number (0 = first).
    pub step: u64,
}

/// Walks a polyline and emits steps every `step_len(point)` pixels, plus airbrush steps in time.
#[derive(Clone, Debug)]
pub struct PathWalker {
    last: Option<StrokePoint>,
    /// Path distance from `last` to the next step.
    next_at: f64,
    /// First point, emitted lazily once the initial direction is known.
    pending_first: Option<StrokePoint>,
    initial_dir: Option<f32>,
    dir: f32,
    step: u64,
    /// Airbrush interval in ms (None = off).
    interval: Option<f64>,
    time_acc: f64,
    /// Speed spacing (Spacing unchecked): one step per this many ms of stroke time.
    speed: Option<f64>,
    speed_acc: f64,
}

impl PathWalker {
    pub fn new(build_up_interval_ms: Option<f64>) -> Self {
        Self {
            last: None,
            next_at: 0.0,
            pending_first: None,
            initial_dir: None,
            dir: 0.0,
            step: 0,
            interval: build_up_interval_ms,
            time_acc: 0.0,
            speed: None,
            speed_acc: 0.0,
        }
    }

    /// Space steps by stroke time instead of distance ([`SPEED_SPACING_MS`]): faster movement
    /// spreads them out. Segments without timestamps get one step at their end point.
    pub fn speed_spacing(mut self, interval_ms: f64) -> Self {
        self.speed = Some(interval_ms.max(0.1));
        self
    }

    fn emit(&mut self, point: StrokePoint, out: &mut impl FnMut(StepInput)) {
        if self.step >= MAX_STEPS_PER_STROKE {
            return;
        }
        let s = StepInput { point, direction: self.dir, initial_direction: self.initial_dir.unwrap_or(self.dir), step: self.step };
        self.step += 1;
        out(s);
    }

    pub fn push(&mut self, p: StrokePoint, step_len: &impl Fn(&StrokePoint) -> f64, out: &mut impl FnMut(StepInput)) {
        self.push_indexed(p, &|point, _| step_len(point), out);
    }

    /// The index belongs to the dab before the gap, including the initial dab at step zero.
    fn push_indexed(&mut self, p: StrokePoint, step_len: &impl Fn(&StrokePoint, u64) -> f64, out: &mut impl FnMut(StepInput)) {
        let Some(a) = self.last else {
            self.last = Some(p);
            self.pending_first = Some(p);
            self.next_at = step_len(&p, 0);
            return;
        };
        let (dx, dy) = (p.x - a.x, p.y - a.y);
        let len = (dx * dx + dy * dy).sqrt();
        if len > 1e-9 {
            self.dir = (-dy).atan2(dx) as f32;
            if self.initial_dir.is_none() {
                self.initial_dir = Some(self.dir);
            }
        }
        if let Some(f) = self.pending_first.take() {
            self.emit(f, out);
        }
        if len > 1e-9 {
            match self.speed {
                None => {
                    let mut emitted = 0usize;
                    while self.next_at <= len + 1e-9 && emitted < MAX_DISTANCE_STEPS_PER_SEGMENT && self.step < MAX_STEPS_PER_STROKE {
                        let q = lerp_pt(&a, &p, (self.next_at / len).min(1.0));
                        self.emit(q, out);
                        self.next_at += step_len(&q, self.step.saturating_sub(1)).max(0.25);
                        emitted += 1;
                    }
                    // Cut short by the cap while a step was still due: the rest of the segment is
                    // skipped and spacing restarts at its end. Otherwise the carry-over is kept.
                    let cut_short = emitted == MAX_DISTANCE_STEPS_PER_SEGMENT && self.next_at <= len + 1e-9;
                    self.next_at = if cut_short { step_len(&p, self.step.saturating_sub(1)).max(0.25) } else { self.next_at - len };
                }
                Some(iv) => {
                    let dt = p.time - a.time;
                    if dt > 0.0 && dt.is_finite() {
                        self.speed_acc += dt;
                        let max_n = (len / MIN_SPEED_STEP).ceil().max(1.0) as usize;
                        let mut n = 0;
                        while self.speed_acc >= iv && n < max_n && self.step < MAX_STEPS_PER_STROKE {
                            self.speed_acc -= iv;
                            let f = ((dt - self.speed_acc) / dt).clamp(0.0, 1.0);
                            self.emit(lerp_pt(&a, &p, f), out);
                            n += 1;
                        }
                        if n == max_n {
                            self.speed_acc = self.speed_acc.rem_euclid(iv);
                        }
                    } else {
                        // No timestamps: one dab per input point.
                        self.emit(p, out);
                    }
                }
            }
        }
        if let Some(iv) = self.interval {
            let dt = p.time - a.time;
            if dt > 0.0 && dt.is_finite() {
                if dt > iv * MAX_AIRBRUSH_DABS_PER_SEGMENT as f64 {
                    // A stalled or hostile timestamp must not replay an arbitrarily long backlog.
                    self.time_acc = 0.0;
                    self.emit(p, out);
                    self.last = Some(p);
                    return;
                }
                self.time_acc += dt;
                let mut n = 0;
                while self.time_acc >= iv && n < MAX_AIRBRUSH_DABS_PER_SEGMENT {
                    self.time_acc -= iv;
                    let f = ((dt - self.time_acc) / dt).clamp(0.0, 1.0);
                    self.emit(lerp_pt(&a, &p, f), out);
                    n += 1;
                }
            }
        }
        self.last = Some(p);
    }

    pub fn finish(&mut self, out: &mut impl FnMut(StepInput)) {
        if let Some(f) = self.pending_first.take() {
            self.emit(f, out);
        }
    }
}

// Dynamics

/// Scalar control value in 0..1.
pub fn control_value(c: Control, fade_steps: u32, s: &StepInput) -> f32 {
    let p = &s.point;
    match c {
        Control::Off | Control::InitialDirection | Control::Direction => 1.0,
        Control::Fade => 1.0 - (s.step as f32 / fade_steps.max(1) as f32).min(1.0),
        Control::PenPressure => p.pressure.clamp(0.0, 1.0),
        // Upright pen = 1, flat pen = 0 (a mouse reports no tilt, so paints at full value).
        Control::PenTilt => 1.0 - (p.tilt_x.hypot(p.tilt_y) / 90.0).clamp(0.0, 1.0),
        Control::StylusWheel => p.wheel.clamp(0.0, 1.0),
        Control::Rotation => (p.rotation.rem_euclid(360.0)) / 360.0,
    }
}

/// Angle contributed by a control, in degrees (counter-clockwise).
pub fn control_angle(c: Control, fade_steps: u32, s: &StepInput) -> f32 {
    let p = &s.point;
    match c {
        Control::Off => 0.0,
        Control::Fade => 360.0 * (s.step as f32 / fade_steps.max(1) as f32).min(1.0),
        Control::PenPressure => 360.0 * p.pressure.clamp(0.0, 1.0),
        Control::PenTilt => {
            if p.tilt_x == 0.0 && p.tilt_y == 0.0 {
                0.0
            } else {
                // The tip's long axis lies across the lean, with tilt Y positive down-screen.
                (-p.tilt_y).atan2(p.tilt_x).to_degrees() + 90.0
            }
        }
        Control::StylusWheel => 360.0 * p.wheel.clamp(0.0, 1.0),
        Control::Rotation => p.rotation,
        Control::InitialDirection => s.initial_direction.to_degrees(),
        Control::Direction => s.direction.to_degrees(),
    }
}

/// A 0..1 multiplier from a dynamic: control lerps from `minimum` to 1, jitter reduces randomly,
/// never below `minimum`.
fn scalar(d: &Dynamic, s: &StepInput, r: f32) -> f32 {
    if !d.is_active() {
        return 1.0;
    }
    let min = d.minimum.clamp(0.0, 1.0);
    let cv = control_value(d.control, d.fade_steps, s);
    let v = (min + (1.0 - min) * cv) * (1.0 - d.jitter.clamp(0.0, 1.0) * r);
    v.max(min)
}

fn rgb_to_hsv(c: [f32; 3]) -> [f32; 3] {
    li_color::perceptual::rgb_to_hsv_turns(c)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    li_color::perceptual::hsv_turns_to_rgb(h, s, v)
}

/// Colour Dynamics for one dab (or once per stroke, with `index = 0`).
pub fn dynamic_color(b: &BrushSettings, s: &StepInput, seed: u64, index: u64) -> [f32; 4] {
    let cd = &b.color_dynamics;
    let (fg, bg) = (b.color, b.background);
    let r = |st: u64| rand01(seed, index, st);
    let base = if cd.fg_bg.control != Control::Off { 1.0 - control_value(cd.fg_bg.control, cd.fg_bg.fade_steps, s) } else { 0.0 };
    let t = (base + (1.0 - base) * cd.fg_bg.jitter.clamp(0.0, 1.0) * r(stream::FG_BG)).clamp(0.0, 1.0);
    let rgb = [fg[0] + (bg[0] - fg[0]) * t, fg[1] + (bg[1] - fg[1]) * t, fg[2] + (bg[2] - fg[2]) * t];
    let [mut h, mut sat, mut v] = rgb_to_hsv(rgb);
    h += rand_signed(seed, index, stream::HUE) * cd.hue_jitter.clamp(0.0, 1.0) * 0.5;
    sat = (sat + rand_signed(seed, index, stream::SAT) * cd.saturation_jitter.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let pu = cd.purity.clamp(-1.0, 1.0);
    sat = if pu >= 0.0 { sat + (1.0 - sat) * pu } else { sat * (1.0 + pu) };
    v = (v + rand_signed(seed, index, stream::BRIGHT) * cd.brightness_jitter.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let o = hsv_to_rgb(h, sat, v);
    [o[0], o[1], o[2], fg[3] + (bg[3] - fg[3]) * t]
}

/// Base (pre-jitter) diameter at a step: size × size control (pressure etc.). Drives spacing.
pub fn base_diameter(b: &BrushSettings, s: &StepInput) -> f32 {
    let sd = &b.shape_dynamics;
    let mut f = 1.0;
    if sd.enabled && sd.size.control != Control::Off {
        let min = sd.size.minimum.clamp(0.0, 1.0);
        f = min + (1.0 - min) * control_value(sd.size.control, sd.size.fade_steps, s);
    } else if b.pressure_size {
        f = s.point.pressure.clamp(0.0, 1.0);
    }
    b.size * f
}

/// Distance after dab `step` at `p`: its current pre-jitter short axis times the spacing.
fn step_len_for(brush: &BrushSettings, p: &StrokePoint, step: u64) -> f64 {
    let s = StepInput { point: *p, direction: 0.0, initial_direction: 0.0, step };
    spacing_step(base_diameter(brush, &s), brush.roundness, brush.spacing)
}

/// Dab pitch (pixels) for a tip of `diameter` and `roundness`: its short axis times `spacing`.
pub(crate) fn spacing_step(diameter: f32, roundness: f32, spacing: f32) -> f64 {
    f64::from(diameter.max(1.0) * roundness.clamp(0.01, 1.0) * spacing.max(0.01)).max(0.5)
}

/// Builds the primary dabs of a step (Shape Dynamics, Scattering, Transfer, Color, Texture depth).
#[derive(Clone, Debug)]
pub struct DabBuilder {
    pub brush: BrushSettings,
    pub seed: u64,
    /// Per-stroke colour (Color Dynamics with per-tip off), computed at the first step.
    stroke_color: Option<[f32; 4]>,
    next_index: u64,
}

impl DabBuilder {
    pub fn new(brush: &BrushSettings) -> Self {
        Self { brush: brush.clone(), seed: brush.seed, stroke_color: None, next_index: 0 }
    }

    pub fn step_len(&self, p: &StrokePoint) -> f64 {
        step_len_for(&self.brush, p, 0)
    }

    pub fn build(&mut self, s: &StepInput, out: &mut Vec<Dab>) {
        let b = &self.brush;
        let seed = self.seed;
        let sd = &b.shape_dynamics;
        let sc = &b.scattering;
        let count = if sc.enabled {
            let n = sc.count.clamp(1, 16) as f32;
            let k = scalar(&sc.count_jitter, s, rand01(seed, s.step, stream::COUNT));
            ((n * k).round() as u32).clamp(1, 16)
        } else {
            1
        };
        let base_d = base_diameter(b, s);
        // A zero Size Fade ends the stroke; pressure, jitter and other fades keep their floors.
        if sd.enabled && sd.size.control == Control::Fade && sd.size.minimum <= 0.0 && base_d <= 0.0 {
            return;
        }
        for _ in 0..count {
            let i = self.next_index;
            self.next_index += 1;
            let r = |st: u64| rand01(seed, i, st);
            // Shape.
            let mut diameter = base_d;
            let mut angle = b.angle;
            let mut roundness = b.roundness.clamp(0.01, 1.0);
            let (mut fx, mut fy) = (b.flip_x, b.flip_y);
            if sd.enabled {
                if sd.size.jitter > 0.0 {
                    let min = sd.size.minimum.clamp(0.0, 1.0);
                    let f = (1.0 - sd.size.jitter.clamp(0.0, 1.0) * r(stream::SIZE)).max(min);
                    diameter *= f;
                }
                angle +=
                    control_angle(sd.angle.control, sd.angle.fade_steps, s) + rand_signed(seed, i, stream::ANGLE) * sd.angle.jitter.clamp(0.0, 1.0) * 180.0;
                // Jitter alone keeps a quarter of the base tip; unmeasured controllers keep their existing range.
                roundness = (roundness * scalar(&sd.roundness, s, r(stream::ROUNDNESS) * if sd.roundness.control == Control::Off { 0.75 } else { 1.0 }))
                    .clamp(0.01, 1.0);
                if sd.flip_x_jitter && r(stream::FLIP_X) < 0.5 {
                    fx = !fx;
                    // Reflect the oriented tip, not just its local bitmap. Projection is unmeasured.
                    if !sd.brush_projection {
                        angle = -angle;
                    }
                }
                if sd.flip_y_jitter && r(stream::FLIP_Y) < 0.5 {
                    fy = !fy;
                    if !sd.brush_projection {
                        angle = -angle;
                    }
                }
            }
            // Tilt Scale and Brush Projection (Shape Dynamics).
            let (mut proj_angle, mut proj_scale) = (0.0, 1.0);
            if sd.enabled {
                let tilt = s.point.tilt_x.hypot(s.point.tilt_y).clamp(0.0, 90.0);
                if sd.size.control == Control::PenTilt && sd.tilt_scale > 0.0 {
                    let k = 1.0 - sd.tilt_scale.clamp(0.0, 2.0) * 0.5 * tilt / 90.0;
                    roundness = (roundness * k).clamp(0.01, 1.0);
                }
                if sd.brush_projection {
                    angle += s.point.rotation;
                    if tilt > 0.0 {
                        proj_angle = (-s.point.tilt_y).atan2(s.point.tilt_x);
                        proj_scale = tilt.to_radians().cos().max(0.05);
                    }
                }
            }
            let radius = (diameter / 2.0).max(0.5);
            // Scatter.
            let mut c = Point::new(s.point.x, s.point.y);
            if sc.enabled && sc.scatter.jitter > 0.0 {
                let cv = control_value(sc.scatter.control, sc.scatter.fade_steps, s);
                let amt = f64::from(sc.scatter.jitter.clamp(0.0, crate::brush::MAX_SCATTER) * cv * radius);
                let (ox, oy) = (rand_signed(seed, i, stream::SCATTER_X) as f64 * amt, rand_signed(seed, i, stream::SCATTER_Y) as f64 * amt);
                if sc.both_axes {
                    c.x += ox;
                    c.y += oy;
                } else {
                    // Perpendicular to the direction of travel (y-down image space).
                    let (dx, dy) = (f64::from(s.direction.cos()), -f64::from(s.direction.sin()));
                    c.x += -dy * ox;
                    c.y += dx * ox;
                }
            }
            // Transfer.
            let tr = &b.transfer;
            let (mut opacity, mut flow) = (1.0, b.flow);
            if tr.enabled {
                opacity = scalar(&tr.opacity, s, r(stream::OPACITY));
                flow *= scalar(&tr.flow, s, r(stream::FLOW));
            }
            let (wet, mix) = if tr.enabled { (scalar(&tr.wetness, s, r(stream::WET)), scalar(&tr.mix, s, r(stream::MIX))) } else { (1.0, 1.0) };
            if b.pressure_opacity && !(tr.enabled && tr.opacity.control != Control::Off) {
                opacity *= s.point.pressure.clamp(0.0, 1.0);
            }
            if b.erase {
                // Pressure sets this ceiling; random size jitter does not mean lighter pressure.
                opacity *= eraser_small_dab_ceiling(b, s, base_d);
            }
            // Colour.
            let color = if b.color_dynamics.enabled {
                if b.color_dynamics.per_tip { dynamic_color(b, s, seed, i) } else { *self.stroke_color.get_or_insert_with(|| dynamic_color(b, s, seed, 0)) }
            } else {
                b.color
            };
            // Texture depth (per tip).
            let tx = &b.texture;
            let depth =
                if tx.enabled && tx.each_tip { tx.depth.clamp(0.0, 1.0) * scalar(&tx.depth_jitter, s, r(stream::DEPTH)) } else { tx.depth.clamp(0.0, 1.0) };
            out.push(Dab {
                center: c,
                radius,
                alpha: flow.clamp(0.0, 1.0),
                angle: angle.to_radians(),
                roundness,
                flip_x: fx,
                flip_y: fy,
                opacity: opacity.clamp(0.0, 1.0),
                color,
                depth,
                index: i,
                proj_angle,
                proj_scale,
                wet,
                mix,
            });
        }
    }
}

/// Builds Dual Brush dabs (the second tip: size, spacing, scatter, count, flip).
#[derive(Clone, Debug)]
pub struct DualBuilder {
    pub brush: BrushSettings,
    next_index: u64,
}

impl DualBuilder {
    pub fn new(brush: &BrushSettings) -> Self {
        Self { brush: brush.clone(), next_index: 0 }
    }
    pub fn step_len(&self, _p: &StrokePoint) -> f64 {
        let d = &self.brush.dual_brush;
        f64::from(d.size.max(1.0) * d.spacing.max(0.01)).max(0.5)
    }
    pub fn build(&mut self, s: &StepInput, out: &mut Vec<Dab>) {
        let d = &self.brush.dual_brush;
        let seed = self.brush.seed ^ 0xD0A1;
        for _ in 0..d.count.clamp(1, 16) {
            let i = self.next_index;
            self.next_index += 1;
            let radius = (d.size / 2.0).max(0.5);
            let amt = f64::from(d.scatter.clamp(0.0, crate::brush::MAX_SCATTER) * radius);
            let (ox, oy) = (rand_signed(seed, i, stream::DUAL_X) as f64 * amt, rand_signed(seed, i, stream::DUAL_Y) as f64 * amt);
            let mut c = Point::new(s.point.x, s.point.y);
            if d.both_axes {
                c.x += ox;
                c.y += oy;
            } else {
                let (dx, dy) = (f64::from(s.direction.cos()), -f64::from(s.direction.sin()));
                c.x += -dy * ox;
                c.y += dx * ox;
            }
            let flip = d.flip && rand01(seed, i, stream::DUAL_FLIP) < 0.5;
            out.push(Dab {
                center: c,
                radius,
                alpha: 1.0,
                angle: d.angle.to_radians(),
                roundness: d.roundness.clamp(0.01, 1.0),
                flip_x: flip,
                flip_y: false,
                opacity: 1.0,
                color: [0.0, 0.0, 0.0, 1.0],
                depth: 1.0,
                index: i,
                proj_angle: 0.0,
                proj_scale: 1.0,
                wet: 1.0,
                mix: 1.0,
            });
        }
    }
}

/// Tiny hard Eraser dabs retain their unfloored area as an accumulation ceiling: the radius and
/// spacing floors must not make repeated light-pressure dabs erase a whole pixel. The measured
/// area model reaches full opacity at diameter sqrt(2). Unmeasured brush settings keep their ceiling,
/// as do tips whose set size is itself below sqrt(2): pressure did not shrink those below the floor.
fn eraser_small_dab_ceiling(b: &BrushSettings, s: &StepInput, pressure_diameter: f32) -> f32 {
    let sd = &b.shape_dynamics;
    let pressure_size = if sd.enabled && sd.size.control != Control::Off { sd.size.control == Control::PenPressure } else { b.pressure_size };
    if pressure_size
        && s.point.pressure < 1.0
        && b.size >= std::f32::consts::SQRT_2
        && pressure_diameter < std::f32::consts::SQRT_2
        && b.hardness >= 1.0
        && b.flow >= 1.0
        && b.opacity >= 1.0
        && !b.aliased
        && !b.build_up
        && !b.transfer.enabled
        && !b.pressure_opacity
        && b.smoothing.amount <= 0.0
        && matches!(b.tip, crate::brush::TipShape::Round)
    {
        pressure_diameter.max(0.0).powi(2) * 0.5
    } else {
        1.0
    }
}

/// Apply Brush Pose to an input point.
pub fn apply_pose(b: &BrushSettings, mut p: StrokePoint) -> StrokePoint {
    let pose = &b.pose;
    if pose.enabled {
        if pose.override_tilt {
            p.tilt_x = pose.tilt_x;
            p.tilt_y = pose.tilt_y;
        }
        if pose.override_rotation {
            p.rotation = pose.rotation;
        }
        if pose.override_pressure {
            p.pressure = pose.pressure;
        }
    }
    p
}

/// Incremental dab generation for a whole brush (primary and optional dual dabs).
#[derive(Clone, Debug)]
pub struct DabGenerator {
    smoother: Smoother,
    walker: PathWalker,
    dual_walker: Option<PathWalker>,
    builder: DabBuilder,
    dual: Option<DualBuilder>,
    scratch: Vec<StrokePoint>,
    spliner: Spliner,
    curved: Vec<StrokePoint>,
    splined: bool,
    /// The brush the step length is read from, apart from the builder so the walker can read it
    /// while its callback has the builder.
    step_brush: std::sync::Arc<BrushSettings>,
}

impl DabGenerator {
    pub fn new(brush: &BrushSettings, zoom: f32) -> Self {
        let brush = brush.bounded_for_render();
        let interval = brush.build_up.then(|| 1000.0 / f64::from(brush.build_up_rate.clamp(0.1, 1000.0)));
        let dual_on = brush.dual_brush.enabled;
        Self {
            smoother: Smoother::new(&brush.smoothing, zoom),
            walker: if brush.spacing_enabled { PathWalker::new(interval) } else { PathWalker::new(interval).speed_spacing(SPEED_SPACING_MS) },
            dual_walker: dual_on.then(|| PathWalker::new(None)),
            builder: DabBuilder::new(&brush),
            dual: dual_on.then(|| DualBuilder::new(&brush)),
            scratch: Vec::new(),
            spliner: Spliner::default(),
            curved: Vec::new(),
            // Speed spacing places one dab per input sample: keep the samples as they are.
            splined: brush.spacing_enabled && brush.freehand,
            step_brush: std::sync::Arc::new(brush),
        }
    }

    fn walk(&mut self, pts: &[StrokePoint], dabs: &mut Vec<Dab>, dual: &mut Vec<Dab>) {
        for p in pts {
            let p = apply_pose(&self.builder.brush, *p);
            // Each step becomes its dabs as the walker emits it: a long segment never holds its
            // step list.
            let brush = &*self.step_brush;
            let builder = &mut self.builder;
            self.walker.push_indexed(p, &|q, step| step_len_for(brush, q, step), &mut |s| builder.build(&s, dabs));
            if let (Some(w), Some(db)) = (self.dual_walker.as_mut(), self.dual.as_mut()) {
                let step = db.step_len(&p);
                w.push(p, &|_| step, &mut |s| db.build(&s, dual));
            }
        }
    }

    /// Feed input points; appends the new primary and dual dabs.
    pub fn push(&mut self, pts: &[StrokePoint], dabs: &mut Vec<Dab>, dual: &mut Vec<Dab>) {
        let mut sm = std::mem::take(&mut self.scratch);
        sm.clear();
        for p in pts {
            self.smoother.push(*p, &mut sm);
        }
        if !self.splined {
            self.walk(&sm, dabs, dual);
            self.scratch = sm;
            return;
        }
        let mut curved = std::mem::take(&mut self.curved);
        curved.clear();
        for p in &sm {
            self.spliner.push(*p, &mut curved);
        }
        self.walk(&curved, dabs, dual);
        self.curved = curved;
        self.scratch = sm;
    }

    /// End of stroke.
    pub fn finish(&mut self, dabs: &mut Vec<Dab>, dual: &mut Vec<Dab>) {
        let mut sm = Vec::new();
        self.smoother.finish(&mut sm);
        let mut curved = Vec::new();
        if self.splined {
            for p in &sm {
                self.spliner.push(*p, &mut curved);
            }
            self.spliner.finish(&mut curved);
        } else {
            curved = sm;
        }
        self.walk(&curved, dabs, dual);
        self.walker.finish(&mut |s| self.builder.build(&s, dabs));
        if let (Some(w), Some(db)) = (self.dual_walker.as_mut(), self.dual.as_mut()) {
            w.finish(&mut |s| db.build(&s, dual));
        }
    }
}

#[cfg(test)]
mod spline_tests {
    use super::*;

    fn pt(x: f64, y: f64) -> StrokePoint {
        StrokePoint::new(x, y, 1.0)
    }

    #[test]
    fn collinear_points_stay_straight_and_every_input_is_reached() {
        let mut s = Spliner::default();
        let mut out = Vec::new();
        for i in 0..6 {
            s.push(pt(i as f64 * 10.0, 5.0), &mut out);
        }
        s.finish(&mut out);
        assert!(out.iter().all(|p| (p.y - 5.0).abs() < 1e-9));
        assert!((out.last().unwrap().x - 50.0).abs() < 1e-9);
        assert!(out.windows(2).all(|w| w[1].x >= w[0].x - 1e-9), "monotone");
    }

    #[test]
    fn a_coarse_circle_becomes_round() {
        // 8 samples on a circle of radius 100: straight joins cut corners by ~7.6 px.
        let mut s = Spliner::default();
        let mut out = Vec::new();
        for i in 0..=8 {
            let a = i as f64 / 8.0 * std::f64::consts::TAU;
            s.push(pt(100.0 * a.cos(), 100.0 * a.sin()), &mut out);
        }
        s.finish(&mut out);
        // Interior segments (the end segments have straight phantom tangents).
        let interior = out.iter().filter(|p| {
            let a = p.y.atan2(p.x).rem_euclid(std::f64::consts::TAU).to_degrees();
            a > 46.0 && a < 314.0
        });
        let worst = interior.map(|p| (p.x.hypot(p.y) - 100.0).abs()).fold(0.0f64, f64::max);
        assert!(worst < 2.0, "worst radial error {worst}");
    }
}

#[cfg(test)]
mod walker_budget_tests {
    use super::*;

    #[test]
    fn one_far_segment_emits_a_bounded_number_of_steps() {
        let steps = std::cell::Cell::new(0usize);
        let mut count = |_: StepInput| steps.set(steps.get() + 1);
        let mut walker = PathWalker::new(None);
        walker.push(StrokePoint::new(0.0, 0.0, 1.0), &|_: &StrokePoint| 1.0, &mut count);
        // At a quarter pixel, a billion-pixel segment is four billion steps.
        walker.push(StrokePoint::new(1.0e9, 0.0, 1.0), &|_: &StrokePoint| 0.25, &mut count);
        assert!(steps.get() <= MAX_DISTANCE_STEPS_PER_SEGMENT + 1, "{}", steps.get());
        // Spacing carries on from the end of the cut segment.
        let before = steps.get();
        walker.push(StrokePoint::new(1.0e9 + 10.0, 0.0, 1.0), &|_: &StrokePoint| 1.0, &mut count);
        assert!(steps.get() > before && steps.get() - before <= 11, "{} more steps", steps.get() - before);
    }

    #[test]
    fn a_stroke_of_many_far_segments_stops_at_the_total_cap() {
        let steps = std::cell::Cell::new(0u64);
        let mut count = |_: StepInput| steps.set(steps.get() + 1);
        let mut walker = PathWalker::new(None);
        let quarter = |_: &StrokePoint| 0.25;
        walker.push(StrokePoint::new(0.0, 0.0, 1.0), &quarter, &mut count);
        for i in 1..=8 {
            walker.push(StrokePoint::new(1.0e9 * f64::from(i), 0.0, 1.0), &quarter, &mut count);
        }
        assert!(steps.get() <= MAX_STEPS_PER_STROKE, "{}", steps.get());
        // Speed spacing over absurd timestamps stops too, without iterating billions of times.
        let mut speed = PathWalker::new(None).speed_spacing(1.0);
        speed.push(StrokePoint::new(0.0, 0.0, 1.0), &quarter, &mut count);
        let mut far = StrokePoint::new(1.0e9, 0.0, 1.0);
        far.time = 1.0e12;
        let before = steps.get();
        speed.push(far, &quarter, &mut count);
        assert!(steps.get() - before <= MAX_STEPS_PER_STROKE, "{}", steps.get() - before);
    }

    #[test]
    fn a_segment_ending_at_the_cap_keeps_its_carry_over() {
        let steps = std::cell::Cell::new(0usize);
        let mut count = |_: StepInput| steps.set(steps.get() + 1);
        let mut walker = PathWalker::new(None);
        let one = |_: &StrokePoint| 1.0;
        walker.push(StrokePoint::new(0.0, 0.0, 1.0), &one, &mut count);
        // Exactly the cap in steps, then 0.75 left before the next is due.
        let end = MAX_DISTANCE_STEPS_PER_SEGMENT as f64 + 0.25;
        walker.push(StrokePoint::new(end, 0.0, 1.0), &one, &mut count);
        let before = steps.get();
        walker.push(StrokePoint::new(end + 0.8, 0.0, 1.0), &one, &mut count);
        assert_eq!(steps.get(), before + 1);
    }
}

#[cfg(test)]
mod finite_input_tests {
    use super::*;

    fn streamed(brush: &BrushSettings, pts: &[StrokePoint]) -> Vec<Dab> {
        let mut g = DabGenerator::new(brush, 1.0);
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        g.push(pts, &mut dabs, &mut dual);
        g.finish(&mut dabs, &mut dual);
        dabs
    }

    fn path() -> Vec<StrokePoint> {
        (0..40)
            .map(|i| {
                let t = f64::from(i);
                let mut p = StrokePoint::new(10.0 + t * 9.3, 50.0 + (t * 0.7).sin() * 30.0, 0.3 + 0.7 * ((t * 0.31).sin().abs() as f32));
                p.time = t * 7.0;
                p
            })
            .collect()
    }

    /// The walk before the steps were streamed: every step of a point is collected first, then
    /// built. The streamed walk must produce the same dabs.
    fn buffered(brush: &BrushSettings, pts: &[StrokePoint]) -> (Vec<Dab>, Vec<Dab>) {
        let g = DabGenerator::new(brush, 1.0);
        let (mut smoother, mut spliner, mut walker, mut dual_walker) = (g.smoother, g.spliner, g.walker, g.dual_walker);
        let (mut builder, mut dual_builder, step_brush) = (g.builder, g.dual, g.step_brush);
        let mut sm = Vec::new();
        for p in pts {
            smoother.push(*p, &mut sm);
        }
        smoother.finish(&mut sm);
        if g.splined {
            let mut curved = Vec::new();
            for p in &sm {
                spliner.push(*p, &mut curved);
            }
            spliner.finish(&mut curved);
            sm = curved;
        }
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        for p in sm {
            let p = apply_pose(&builder.brush, p);
            let mut steps = Vec::new();
            walker.push_indexed(p, &|q, step| step_len_for(&step_brush, q, step), &mut |s| steps.push(s));
            for s in &steps {
                builder.build(s, &mut dabs);
            }
            if let (Some(w), Some(db)) = (dual_walker.as_mut(), dual_builder.as_mut()) {
                let mut steps = Vec::new();
                w.push(p, &|q| db.step_len(q), &mut |s| steps.push(s));
                for s in &steps {
                    db.build(s, &mut dual);
                }
            }
        }
        let mut steps = Vec::new();
        walker.finish(&mut |s| steps.push(s));
        for s in &steps {
            builder.build(s, &mut dabs);
        }
        if let (Some(w), Some(db)) = (dual_walker.as_mut(), dual_builder.as_mut()) {
            let mut steps = Vec::new();
            w.finish(&mut |s| steps.push(s));
            for s in &steps {
                db.build(s, &mut dual);
            }
        }
        (dabs, dual)
    }

    fn streamed_in_chunks(brush: &BrushSettings, pts: &[StrokePoint], chunk: usize) -> (Vec<Dab>, Vec<Dab>) {
        let mut g = DabGenerator::new(brush, 1.0);
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        for c in pts.chunks(chunk) {
            g.push(c, &mut dabs, &mut dual);
        }
        g.finish(&mut dabs, &mut dual);
        (dabs, dual)
    }

    #[test]
    fn streamed_dabs_equal_the_buffered_walk() {
        let mut variants: Vec<BrushSettings> = vec![BrushSettings::default()];
        variants.push(BrushSettings { size: 14.0, spacing: 0.05, ..BrushSettings::default() });
        variants.push(BrushSettings { size: 1.0, aliased: true, ..BrushSettings::default() });
        variants.push(BrushSettings { size: 9.0, spacing_enabled: false, ..BrushSettings::default() });
        variants.push(BrushSettings { size: 12.0, build_up: true, build_up_rate: 40.0, ..BrushSettings::default() });
        variants.push(BrushSettings { size: 10.0, freehand: true, ..BrushSettings::default() });
        let mut rich = BrushSettings { size: 18.0, spacing: 0.2, ..BrushSettings::default() };
        rich.scattering.enabled = true;
        rich.scattering.scatter.jitter = 0.5;
        rich.scattering.count = 3;
        rich.dual_brush.enabled = true;
        rich.dual_brush.size = 8.0;
        rich.dual_brush.count = 2;
        rich.shape_dynamics.enabled = true;
        rich.shape_dynamics.size.jitter = 0.6;
        rich.smoothing.amount = 0.5;
        variants.push(rich);
        for (n, b) in variants.iter().enumerate() {
            let (want, want_dual) = buffered(b, &path());
            assert!(want.len() > 10, "variant {n}: {} dabs", want.len());
            for chunk in [1, 7, 1000] {
                let (got, got_dual) = streamed_in_chunks(b, &path(), chunk);
                assert_eq!(got, want, "variant {n}, chunk {chunk}");
                assert_eq!(got_dual, want_dual, "variant {n}, chunk {chunk} (dual)");
            }
        }
    }

    #[test]
    fn a_nan_opacity_flow_hardness_or_spacing_paints_as_the_default() {
        let pts = path();
        let base = BrushSettings { size: 10.0, ..BrushSettings::default() };
        let want = streamed(&base, &pts);
        for broken in [
            BrushSettings { opacity: f32::NAN, ..base.clone() },
            BrushSettings { flow: f32::NAN, ..base.clone() },
            BrushSettings { hardness: f32::NAN, ..base.clone() },
            BrushSettings { spacing: f32::NAN, ..base.clone() },
        ] {
            // The default brush has opacity, flow and hardness 1 and spacing 0.1, as `base` does.
            assert_eq!(streamed(&broken, &pts), want);
            let b = broken.bounded_for_render();
            assert!(b.opacity.is_finite() && b.flow.is_finite() && b.hardness.is_finite() && b.spacing.is_finite());
        }
        // Every other value, infinities included, is left to the clamps downstream.
        let odd = BrushSettings { opacity: 3.0, flow: f32::NEG_INFINITY, spacing: f32::INFINITY, ..base };
        let b = odd.bounded_for_render();
        assert_eq!((b.opacity, b.flow, b.spacing), (3.0, f32::NEG_INFINITY, f32::INFINITY));
    }

    #[test]
    fn a_point_without_a_position_does_not_poison_a_smoothed_stroke() {
        let mut brush = BrushSettings { size: 8.0, ..BrushSettings::default() };
        brush.smoothing.amount = 0.6;
        let clean = path();
        let mut dirty = clean.clone();
        dirty.insert(10, StrokePoint::new(f64::NAN, 40.0, 1.0));
        dirty.insert(20, StrokePoint::new(30.0, f64::INFINITY, 1.0));
        assert_eq!(streamed(&brush, &dirty), streamed(&brush, &clean));
        brush.smoothing.amount = 0.0;
        assert_eq!(streamed(&brush, &dirty), streamed(&brush, &clean));
    }
}
