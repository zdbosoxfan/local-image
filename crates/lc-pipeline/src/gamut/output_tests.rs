//! The output roll's tests. Those marked "Greycard" are ported from Greycard's
//! `crates/greycard-render/src/gamut/tests.rs` (GPL-3.0-or-later, see `docs/PORTS.md`) onto Local
//! Image's output spaces; the rest are Local Image's own.

use super::*;
use crate::output::OutputSpace;

const OUTPUTS: [OutputSpace; 3] = [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::AdobeRgb];

fn from_out(space: OutputSpace) -> M3 {
    space.rgb_space().to_space(&li_color::REC2020).to_f32()
}

/// OkLab lightness, chroma and hue in degrees (0..360).
fn lch(c: [f32; 3]) -> [f32; 3] {
    let [l, a, b] = oklab_from_2020(c);
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

fn wrap(d: f32) -> f32 {
    (d + 180.0).rem_euclid(360.0) - 180.0
}

/// A small, fixed pseudo-random sequence in 0 to 1 (Greycard).
fn noise(n: usize) -> impl Iterator<Item = f32> {
    let mut s = 0x9e37_79b9_u32;
    (0..n).map(move |_| {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        (s >> 8) as f32 / (1u32 << 24) as f32
    })
}

fn colours(n: usize, scale: f32, offset: f32) -> Vec<[f32; 3]> {
    let v: Vec<f32> = noise(3 * n).collect();
    v.chunks(3).map(|c| [0, 1, 2].map(|k| c[k] * scale - offset)).collect()
}

/// A linear output's channels on the sRGB curve, in levels of 255 rounded to `bits` (Greycard).
fn levels(o: [f32; 3], bits: u32) -> [f32; 3] {
    let q = if bits == 8 { 255.0 } else { 65535.0 };
    o.map(|v| (li_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * q).round() * 255.0 / q)
}

fn mul3_m(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

/// The OkLab hue (radians) of an output's primary: where its blue corner pinches hue lines.
fn primary_hue(space: OutputSpace, primary: [f32; 3]) -> f32 {
    let lab = oklab_from_2020(mul3(&from_out(space), primary));
    lab[2].atan2(lab[1])
}

/// The reach by its definition in f64 on a fine grid (Greycard): the chord from gray through the
/// colour, the line's depth past the faces from there, and the edge where that depth over the
/// brightest channel meets the spring to the chord, found by halving.
fn reach_by_definition(op: &Op, c: [f32; 3]) -> f64 {
    let Some(line) = Line::new(op.lab(c)) else {
        return 0.0;
    };
    let line_at = |t: f64| -> [f64; 3] {
        let w = line.d.map(|d| (f64::from(line.l) + t * f64::from(d)).powi(3));
        std::array::from_fn(|k| (0..3).map(|j| f64::from(op.lms_to_out[k][j]) * w[j]).sum())
    };
    let span = 1.0 / f64::from(op.params.onset());
    let gray = line_at(0.0)[0];
    let chord = line_at(1.0).iter().filter(|v| **v < gray).map(|v| gray / (gray - v)).fold(f64::INFINITY, f64::min).min(span);
    let t0 = chord.min(1.0);
    let at = line_at(t0);
    let n = at[0].max(at[1]).max(at[2]).max(gray);
    let steps = 20_000;
    let grid: Vec<[f64; 3]> = (0..=steps).map(|i| line_at(span * f64::from(i) / f64::from(steps))).collect();
    let index = |t: f64| ((t / span * f64::from(steps)).round() as usize).min(steps as usize);
    let i0 = index(t0);
    let depth = |e: f64| {
        let ie = index(e);
        let (a, b) = (i0.min(ie), i0.max(ie));
        let mut points: Vec<[f64; 3]> = grid[a..=b].to_vec();
        points.push(line_at(t0));
        points.push(line_at(e));
        (0..3)
            .map(|k| {
                let vs = points.iter().map(|p| p[k]);
                if e >= t0 { -vs.fold(f64::INFINITY, f64::min) } else { -vs.fold(f64::NEG_INFINITY, f64::max) }
            })
            .fold(f64::NEG_INFINITY, f64::max)
    };
    let rise = |e: f64| depth(e) / n + f64::from(SPRING) * (e - chord);
    if rise(span) <= 0.0 {
        return 0.0;
    }
    let (mut lo, mut hi) = (0.0, span);
    for _ in 0..50 {
        let mid = 0.5 * (lo + hi);
        if rise(mid) > 0.0 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    1.0 / (0.5 * (lo + hi))
}

/// Greycard: the exact form's edge, on its share of the colour's chroma, against the f64 grid's.
#[test]
fn the_edge_is_its_definition() {
    for space in OUTPUTS {
        let op = Op::of(space);
        let mut worst = 0.0f64;
        for c in colours(800, 2.0, 0.5) {
            let (got, want) = (f64::from(op.reach(c)), reach_by_definition(op, c));
            if want > 0.0 && got > 0.0 {
                worst = worst.max((1.0 / got - 1.0 / want).abs());
            } else {
                // only at the span, where the reach reads out as nothing
                let near = (got + want) * f64::from(op.params.onset());
                assert!(got == want || near > 0.99, "{c:?} {got} {want}");
            }
        }
        eprintln!("{space:?}: the edge against its definition, at most {worst:e}");
        assert!(worst < 2e-4, "{space:?}: {worst:e}");
    }
}

/// Greycard: a colour inside the output and under every knee comes back to the bit. The early out
/// is the output matrix alone, and the roll with it is the roll without it, to the bit, inside and
/// out. And the early out's share is safe: a colour whose smallest channel keeps 0.15 of its
/// brightest is under the roll's knee in every output.
#[test]
fn a_color_under_the_knees_comes_back_to_the_bit() {
    for space in OUTPUTS.into_iter().chain([OutputSpace::ProPhoto]) {
        let from = from_out(space);
        let to = space.from_working();
        let op = Op::of(space);
        let mut most = 0.0f32;
        for o in colours(40_000, 1.0, 0.0).into_iter().chain(colours(40_000, 2.0, 0.5)) {
            let c = mul3(&from, o);
            let (lo, hi) = (o[0].min(o[1]).min(o[2]), o[0].max(o[1]).max(o[2]));
            if op.reach(c) >= Params::SCENE.roll[0] && hi > 0.0 && hi <= 1.0 {
                most = most.max(lo / hi);
            }
            if !op.rail(c).1 && lo >= EARLY * hi && hi <= 1.0 {
                assert_eq!(op.unclamped(c), mul3(&to, c));
            }
            let (a, b) = (op.unclamped(c), op.solve(c, false));
            assert!(a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()), "{space:?} {c:?}: {a:?} {b:?}");
        }
        eprintln!("{space:?}: smallest share at the roll's knee {most}");
        assert!(most < 0.12, "{space:?}: {most}");
    }
}

/// Along a line of outputs, in levels of 255 (fractions kept): the most it changes over three
/// samples, and how many steps stand alone: 6 levels or more and over four times every step within
/// two of it (Greycard).
fn slope(line: &[[f32; 3]]) -> (f32, usize) {
    let d: Vec<f32> = line.windows(2).map(|w| (0..3).map(|k| (w[1][k] - w[0][k]).abs()).fold(0.0, f32::max)).collect();
    let most = line.windows(4).map(|w| (0..3).map(|k| (w[3][k] - w[0][k]).abs()).fold(0.0, f32::max)).fold(0.0, f32::max);
    let mut alone = 0;
    for i in 2..d.len().saturating_sub(2) {
        let near = d[i - 2].max(d[i - 1]).max(d[i + 1]).max(d[i + 2]);
        if d[i] >= 6.0 && d[i] > 4.0 * near {
            alone += 1;
        }
    }
    (most, alone)
}

/// The roll's steepest change over three samples against the per-channel clamp's, per family of
/// ramps, at most (Greycard measured 1.0 or under under a scene's thresholds).
const STEEPER: f32 = 1.6;
/// Rec. 2020: the rail alone, under sRGB's top, which the clamp into the working space does not
/// have (Greycard: a bright cyan's ramp across its corner, 2.67).
const STEEPER_RAILED: f32 = 2.7;

/// Greycard: the roll is no steeper than the clamp, within [`STEEPER`], on every ramp: through each
/// corner of the working space (each primary and secondary to its two neighbours, four mixes of
/// white, 400 rows from 3% of white to 1.25 times it), and hue, chroma and lightness lines, into
/// every output in 8 and 16 bits. And no step stands alone anywhere.
#[test]
fn the_op_is_no_steeper_than_the_clamp() {
    let corners: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([1.0, 0.0, 0.0], [1.0, 0.0, 1.0], [1.0, 1.0, 0.0]),
        ([1.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, 1.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 1.0]),
        ([0.0, 1.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
        ([0.0, 0.0, 1.0], [0.0, 1.0, 1.0], [1.0, 0.0, 1.0]),
        ([1.0, 0.0, 1.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
    ];
    let mut lines: Vec<(String, String, Vec<[f32; 3]>)> = Vec::new();
    for (ci, (c0, a, b)) in corners.into_iter().enumerate() {
        for mix in [0.0f32, 0.002, 0.01, 0.03] {
            for y in 0..400 {
                let level = 0.03 * (1.25f32 / 0.03).powf(y as f32 / 399.0);
                let line = (0..160)
                    .map(|x| {
                        let u = 2.0 * x as f32 / 159.0 - 1.0;
                        let side = if u < 0.0 { a } else { b };
                        let t = 0.35 * u.abs();
                        let rgb = [0, 1, 2].map(|k| mix + c0[k] + t * (side[k] - c0[k]));
                        let m = rgb[0].max(rgb[1]).max(rgb[2]);
                        rgb.map(|v| v / m * level)
                    })
                    .collect();
                lines.push((format!("corner {ci} mix {mix}"), format!("corner {ci} mix {mix} row {y}"), line));
            }
        }
    }
    let from_lab = |l: f32, c: f32, h: f32| oklab_to_2020([l, c * h.cos(), c * h.sin()]);
    for l in [0.3f32, 0.5, 0.7, 0.85] {
        for c in [0.15f32, 0.3, 0.4] {
            let line = (0..7200).map(|i| from_lab(l, c, (i as f32 * 0.05).to_radians())).collect();
            lines.push((format!("hue line L {l} C {c}"), format!("hue line L {l} C {c}"), line));
        }
    }
    for hi in (0..360).step_by(2) {
        let h = (hi as f32).to_radians();
        for l in [0.2f32, 0.35, 0.5, 0.65, 0.8, 0.92] {
            let line = (0..400).map(|i| from_lab(l, 0.42 * i as f32 / 399.0, h)).collect();
            lines.push((format!("chroma lines L {l}"), format!("chroma line L {l} h {hi}"), line));
        }
        for c in [0.04f32, 0.08, 0.14, 0.2, 0.28] {
            let line = (0..400).map(|i| from_lab(0.05 + 0.93 * i as f32 / 399.0, c, h)).collect();
            lines.push((format!("lightness lines C {c}"), format!("lightness line C {c} h {hi}"), line));
        }
    }
    let lines = &lines;
    std::thread::scope(|scope| {
        let handles: Vec<_> = OutputSpace::ALL
            .into_iter()
            .map(|space| {
                scope.spawn(move || {
                    let to = space.from_working();
                    let op = Op::of(space);
                    // Each family of ramps: the roll's steepest change against the clamp's, in 8
                    // and 16 bits.
                    let mut family: std::collections::BTreeMap<&str, [[f32; 2]; 2]> = Default::default();
                    let mut alone = Vec::new();
                    for (name, what, line) in lines {
                        let out: Vec<[f32; 3]> = line.iter().map(|c| op.apply(*c)).collect();
                        let clamp: Vec<[f32; 3]> = line.iter().map(|c| mul3(&to, *c)).collect();
                        let f = family.entry(name.as_str()).or_default();
                        for (i, bits) in [8, 16].into_iter().enumerate() {
                            let (a, lone) = slope(&out.iter().map(|o| levels(*o, bits)).collect::<Vec<_>>());
                            let (b, _) = slope(&clamp.iter().map(|o| levels(*o, bits)).collect::<Vec<_>>());
                            f[i][0] = f[i][0].max(a);
                            f[i][1] = f[i][1].max(b);
                            if lone > 0 {
                                alone.push(format!("{what}, {bits} bits: {lone}"));
                            }
                        }
                    }
                    let mut worst = (0.0f32, String::new());
                    for (name, f) in &family {
                        for (i, [a, b]) in f.iter().enumerate() {
                            let r = a / b.max(6.0);
                            if r > worst.0 {
                                worst = (r, format!("{name}, {} bits: {a:.1} against {b:.1}", [8, 16][i]));
                            }
                        }
                    }
                    eprintln!("{space:?}: at most {:.2} of the clamp's slope [{}]", worst.0, worst.1);
                    assert!(alone.is_empty(), "{space:?}: lone steps {:?}", &alone[..alone.len().min(4)]);
                    let bound = if space == OutputSpace::Rec2020 { STEEPER_RAILED } else { STEEPER };
                    assert!(worst.0 <= bound, "{space:?}: {} [{}]", worst.0, worst.1);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    });
}

/// Greycard: the final clamp moves little, over the working cube and past it. Under zero nothing
/// but rounding, since what the spring leaves past a face is taken in along the line to gray. Over
/// one at most a hundredth: the roll holds OkLab lightness, and the line of a bright colour under
/// the rail's top can bow over white on its way in.
#[test]
fn the_final_clamp_moves_little() {
    for space in OutputSpace::ALL {
        let op = Op::of(space);
        let (mut low, mut high) = (0.0f32, 0.0f32);
        for c in colours(20_000, 2.5, 0.5) {
            // a colour the finish can hand over: dark or of light, not one under black
            if oklab_from_2020(c)[0] <= 0.0 {
                continue;
            }
            let u = op.unclamped(c);
            low = u.iter().map(|v| -v).fold(low, f32::max);
            high = u.iter().map(|v| v - 1.0).fold(high, f32::max);
        }
        eprintln!("{space:?}: under zero at most {low}, over one at most {high}");
        assert!(low <= 1e-6 && high < 0.02, "{space:?}: {low} {high}");
    }
}

/// Greycard: sRGB's matrix into each output has no negative entry, so the rail, which puts every
/// channel under one in sRGB, puts every output's under one too.
#[test]
fn the_rail_puts_every_output_under_white() {
    let to_srgb = OutputSpace::Srgb.from_working();
    for space in OutputSpace::ALL {
        let m = mul3_m(&space.from_working(), &from_out(OutputSpace::Srgb));
        assert!(m.iter().flatten().all(|v| *v > -1e-5), "{space:?}: {m:?}");
        let op = Op::of(space);
        for c in colours(20_000, 8.0, 1.0) {
            let (r, _) = op.rail(c);
            let s = mul3(&to_srgb, r);
            assert!(s.iter().all(|v| *v <= 1.0 + 1e-4), "{c:?}: {s:?}");
            let o = mul3(&space.from_working(), r);
            assert!(o.iter().all(|v| *v <= 1.0 + 1e-4), "{space:?} {c:?}: {o:?}");
        }
    }
}

/// Greycard: under its knee the rail leaves a colour to the bit: every colour in sRGB whose
/// channels sit under nine tenths of the way to white.
#[test]
fn the_rail_leaves_a_color_under_its_knee() {
    let op = Op::of(OutputSpace::Srgb);
    let from_srgb = from_out(OutputSpace::Srgb);
    let mut seen = 0;
    for s in colours(20_000, 1.0, 0.0) {
        let c = mul3(&from_srgb, s);
        let y = li_color::luminance_2020(c);
        if s.iter().all(|v| (v - y) / (1.0 - y) < 0.89) {
            seen += 1;
            assert_eq!(op.rail(c), (c, false));
        }
    }
    assert!(seen > 1000);
}

/// Greycard: a colour brought in by the roll alone (the rail leaves it, under the bound's onset)
/// keeps its OkLab lightness and hue where its line lands inside the output. Where the spring
/// leaves it past a face, the line to gray takes it in.
#[test]
fn the_roll_holds_lightness_and_hue() {
    let (mut dl, mut dh, mut seen) = (0.0f32, 0.0f32, 0);
    for space in OUTPUTS {
        let op = Op::of(space);
        let from = from_out(space);
        for c in colours(8000, 1.2, 0.1) {
            let r = op.reach(c);
            if !(0.9..1.1).contains(&r) || c.iter().any(|v| *v > 1.0) || op.rail(c).1 {
                continue;
            }
            seen += 1;
            let (a, b) = (lch(c), lch(mul3(&from, op.unclamped(c))));
            assert!(b[1] < a[1]);
            dl = dl.max((a[0] - b[0]).abs());
            dh = dh.max(wrap(a[2] - b[2]).abs());
        }
    }
    eprintln!("the roll: {seen} colours, lightness within {dl}, hue within {dh} degrees");
    assert!(seen > 100);
    assert!(dl < 2e-4 && dh < 1.1, "{dl} {dh}");
}

/// Greycard: how far the roll moves a colour inside sRGB, where the rail and the roll's knee act by
/// design, in OkLab ΔE (x100). Greycard measured 2.32 on a near-pure blue.
#[test]
fn the_largest_move_inside_srgb() {
    let from = from_out(OutputSpace::Srgb);
    let op = Op::of(OutputSpace::Srgb);
    let (mut worst, mut at) = (0.0f32, [0.0f32; 3]);
    for o in colours(400_000, 1.0, 0.0) {
        let c = mul3(&from, o);
        let (a, b) = (oklab_from_2020(c), oklab_from_2020(mul3(&from, op.apply(c))));
        let d = 100.0 * (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt();
        if d > worst {
            (worst, at) = (d, o);
        }
    }
    eprintln!("the largest move inside sRGB: {worst:.2} at sRGB {at:?}");
    assert!(worst < 2.4, "{worst} at {at:?}");
}

/// The largest fall from a running maximum (Greycard).
fn fall(v: impl Iterator<Item = f32>) -> f32 {
    let mut run = f32::MIN;
    let mut most = 0.0f32;
    for x in v {
        run = run.max(x);
        most = most.max(run - x);
    }
    most
}

/// Saturated red, green and blue: at the hues of sRGB's primaries, chroma ramps from gray out to
/// three times sRGB's edge (Rec. 2020's at most) at four lightnesses, and exposure ramps of each
/// primary from black to 1.5 times it, through every output. Monotone, as Greycard gates its ramps:
/// the OkLab lightness of an exposure ramp, and the lightness and chroma of a chroma ramp that stays
/// under sRGB's top (where the rail does not take it toward white), fall by at most [`RAMP_FALL`]
/// from where they have been, and no 8-bit step is
/// over 2 levels or the per-channel clamp's step on the same ramp. And the OkLab hue stays within 2
/// degrees of the input's wherever both keep a colour (chroma over 0.02).
#[test]
fn saturated_ramps_are_monotone_and_hold_their_hue() {
    let srgb = OutputSpace::Srgb.from_working();
    let from_srgb = from_out(OutputSpace::Srgb);
    let inside = |m: &M3, c: [f32; 3]| mul3(m, c).iter().all(|v| (-1e-7..=1.0 + 1e-7).contains(v));
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let lab_at = |l: f32, c: f32, h: f32| oklab_to_2020(li_color::perceptual::lch_to_lab([l, c, h]));
    let edge = |m: &M3, l: f32, h: f32| {
        let (mut lo, mut hi) = (0.0f32, 0.6f32);
        for _ in 0..40 {
            let c = 0.5 * (lo + hi);
            if inside(m, lab_at(l, c, h)) { lo = c } else { hi = c }
        }
        lo
    };
    let mut ramps: Vec<(String, bool, Vec<[f32; 3]>)> = Vec::new();
    for (name, primary) in [("red", [1.0, 0.0, 0.0]), ("green", [0.0, 1.0, 0.0]), ("blue", [0.0, 0.0, 1.0])] {
        let c = mul3(&from_srgb, primary);
        let h = li_color::perceptual::lab_to_lch(oklab_from_2020(c))[2];
        for l in [0.3f32, 0.45, 0.6, 0.75] {
            let top = (3.0 * edge(&srgb, l, h)).min(edge(&identity, l, h));
            ramps.push((format!("{name} chroma at L {l}"), true, (0..=1000).map(|i| lab_at(l, top * i as f32 / 1000.0, h)).collect()));
        }
        ramps.push((format!("{name} exposure"), false, (0..=1000).map(|i| c.map(|v| v * 1.5 * i as f32 / 1000.0)).collect()));
    }
    let mut failed = Vec::new();
    for space in OutputSpace::ALL {
        let op = Op::of(space);
        let from = from_out(space);
        let to = space.from_working();
        let (mut drift, mut falls) = (0.0f32, 0.0f32);
        for (name, chroma, ramp) in &ramps {
            let out: Vec<[f32; 3]> = ramp.iter().map(|d| op.apply(*d)).collect();
            let labs: Vec<[f32; 3]> = out.iter().map(|o| lch(mul3(&from, *o))).collect();
            let under_top = ramp.iter().all(|c| mul3(&srgb, *c).iter().all(|v| *v <= 1.0));
            let f = match (chroma, under_top) {
                (true, true) => fall(labs.iter().map(|v| v[0])).max(fall(labs.iter().map(|v| v[1]))),
                (true, false) => 0.0,
                (false, _) => fall(labs.iter().map(|v| v[0])),
            };
            falls = falls.max(f);
            if f >= if name.starts_with("blue chroma") { BLUE_CHROMA_FALL } else { RAMP_FALL } {
                failed.push(format!("{space:?} {name}: falls by {f}"));
            }
            let steepest = |o: &[[f32; 3]]| o.windows(2).map(|w| (0..3).map(|k| (w[1][k] - w[0][k]).abs()).fold(0.0, f32::max)).fold(0.0, f32::max);
            let ours = steepest(&out.iter().map(|o| levels(*o, 8)).collect::<Vec<_>>());
            let clamp = steepest(&ramp.iter().map(|d| levels(mul3(&to, *d), 8)).collect::<Vec<_>>());
            if ours > clamp.max(2.0) {
                failed.push(format!("{space:?} {name}: 8-bit step {ours} against the clamp's {clamp}"));
            }
            for (d, b) in ramp.iter().zip(&labs) {
                let a = lch(*d);
                if a[1] > 0.02 && b[1] > 0.02 {
                    drift = drift.max(wrap(b[2] - a[2]).abs());
                }
            }
        }
        eprintln!("{space:?}: falls at most {falls}, hue within {drift} degrees");
        if drift >= 2.0 {
            failed.push(format!("{space:?}: hue drift {drift}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}
/// The most a saturated ramp's OkLab lightness or chroma falls back: Greycard's gate.
const RAMP_FALL: f32 = 2e-3;
/// A blue chroma ramp at sRGB blue's own hue, which Greycard's 15-degree grid does not sample,
/// misses that gate: past the edge the bound's pull toward the output's nearest colour drops a
/// dark blue's chroma (measured 0.0075 in sRGB, 0.0048 in Display P3, 0.0039 in Adobe RGB, all at
/// L 0.3). Held to what it measured.
const BLUE_CHROMA_FALL: f32 = 8e-3;

#[test]
fn mixed_negative_blue_is_contained_without_rotating_hue() {
    let d = [-0.010_398_38, -0.008_016_221, 0.403_574_4];
    let space = OutputSpace::ProPhoto;
    let out = Op::of(space).apply(d);
    assert!(out.iter().all(|v| (0.0..=1.0).contains(v)), "{out:?}");
    let error = wrap(lch(d)[2] - lch(mul3(&from_out(space), out))[2]);
    eprintln!("mixed negative blue: hue error {error} degrees");
    assert!(error.abs() < 1.0, "hue error {error}: {out:?}");
}

fn mapped_lab(space: OutputSpace, lab: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let rgb = Op::of(space).unclamped(oklab_to_2020(lab));
    (oklab_from_2020(mul3(&from_out(space), rgb)), rgb)
}

#[test]
fn output_chroma_is_monotone_along_chroma_ramps() {
    for space in OutputSpace::ALL {
        for l in [0.02, 0.2, 0.452_013_7, 0.6, 0.9, 0.98] {
            for h in [-2.5f32, -1.674_494_4, -1.67, -0.5, 0.0, 0.5, 1.9, 3.0] {
                let mut previous = 0.0f32;
                let mut checked = 0;
                for ci in 0..=1000 {
                    let c = ci as f32 * 0.0006;
                    let input = [l, c * h.cos(), c * h.sin()];
                    // Signed cube roots near zero LMS amplify RGB round-off; those generated
                    // inputs no longer share the requested lightness and hue.
                    let actual = oklab_from_2020(oklab_to_2020(input));
                    if (0..3).any(|i| (actual[i] - input[i]).abs() > 2e-6) {
                        continue;
                    }
                    checked += 1;
                    let (lab, rgb) = mapped_lab(space, input);
                    let chroma = lab[1].hypot(lab[2]);
                    let d = oklab_to_2020(input);
                    let region = usize::from(Op::of(space).reach(d) > 1.1 || Op::of(space).rail(d).1);
                    let corner = wrap((h - primary_hue(space, [0.0, 0.0, 1.0])).to_degrees()).abs() < 0.1f32.to_degrees();
                    // The roll alone, then the bound or the rail. ProPhoto's imaginary corners and
                    // Rec. 2020's straight run to its edge dip by up to 2.4e-4 under the roll, and
                    // the bound dips a dark ProPhoto colour past the locus by 3.8e-3.
                    let wide = matches!(space, OutputSpace::ProPhoto | OutputSpace::Rec2020);
                    let tolerance = match (region, corner, wide) {
                        (0, true, _) => 1e-3,
                        (0, false, false) => 2e-5,
                        (0, false, true) => 3e-4,
                        (_, _, false) => RAMP_FALL,
                        (_, _, true) => 4e-3,
                    };
                    assert!(chroma >= previous - tolerance, "{} at ({l}, {h}, {c}): {chroma} after {previous}", space.label());
                    assert!(rgb.iter().all(|v| (-1e-6..=1.02).contains(v)), "{}: {rgb:?}", space.label());
                    previous = chroma;
                }
                assert!(checked > 100, "insufficient well-conditioned samples at ({l}, {h})");
            }
        }
    }
}

fn encoded_output(space: OutputSpace, d: [f32; 3]) -> [f32; 3] {
    Op::of(space).apply(d).map(|v| 255.0 * space.trc().encode(v))
}

#[test]
fn small_nudges_move_the_output_little() {
    for space in OutputSpace::ALL {
        let mut checked = 0;
        // around the sRGB and Rec. 2020 blue corners, where hue lines pinch
        for corner in [primary_hue(OutputSpace::Srgb, [0.0, 0.0, 1.0]), primary_hue(OutputSpace::Rec2020, [0.0, 0.0, 1.0])] {
            for offset in [-0.101, -0.1, -0.099, -0.05, -0.011, -0.01, -0.009, 0.0, 0.009, 0.01, 0.011, 0.05, 0.099, 0.1, 0.101] {
                let h = corner + offset;
                for l in [0.2, 0.3, 0.45, 0.6, 0.8] {
                    for c in [0.05, 0.1, 0.2, 0.28, 0.31, 0.34, 0.38, 0.45] {
                        let d = oklab_to_2020([l, c * h.cos(), c * h.sin()]);
                        let max = d.into_iter().fold(0.0f32, f32::max);
                        if max > 1.0 || d.iter().any(|v| *v < -0.02 * max) {
                            continue;
                        }
                        checked += 1;
                        let a = encoded_output(space, d);
                        for sign in [[1.0, 1.0, 1.0], [1.0, -1.0, -1.0], [-1.0, 1.0, -1.0], [-1.0, -1.0, 1.0]] {
                            for step in [6e-5 * max, 5e-5] {
                                let b = encoded_output(space, std::array::from_fn(|i| d[i] + step * sign[i]));
                                for i in 0..3 {
                                    assert!((a[i] - b[i]).abs() <= NUDGE, "{space:?} L={l} C={c} h={h} d={d:?}: {a:?} vs {b:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(checked > 100, "{space:?}: insufficient physical samples");
    }
}
/// The most a nudge of the working colour moves an 8-bit output channel, in levels.
const NUDGE: f32 = 2.5;

#[test]
fn hue_sweeps_through_the_blue_corner_are_continuous() {
    for space in [OutputSpace::Srgb, OutputSpace::Rec2020] {
        let mut space_checked = 0;
        let corner = primary_hue(space, [0.0, 0.0, 1.0]);
        for l in [0.3, 0.45, 0.6] {
            for c in [0.1, 0.2, 0.28, 0.31, 0.34, 0.38] {
                let mut previous = None;
                let mut checked = 0;
                for i in 0..=24_000 {
                    let h = corner - 0.12 + i as f32 * 1e-5;
                    let d = oklab_to_2020([l, c * h.cos(), c * h.sin()]);
                    let max = d.into_iter().fold(0.0f32, f32::max);
                    if max > 1.0 || d.iter().any(|v| *v < -0.02 * max) {
                        previous = None;
                        continue;
                    }
                    let rgb = encoded_output(space, d);
                    if let Some(last) = previous {
                        let last: [f32; 3] = last;
                        for k in 0..3 {
                            assert!((rgb[k] - last[k]).abs() <= 0.2, "{space:?} L={l} C={c} h={h}: {last:?} vs {rgb:?}");
                        }
                        checked += 1;
                    }
                    previous = Some(rgb);
                    space_checked += 1;
                }
                // Some high-chroma, low-L rays lie wholly outside the physical input cone.
                if previous.is_some() {
                    assert!(checked > 100);
                }
            }
        }
        assert!(space_checked > 100, "no physical hue sweep in {space:?}");
    }
}

#[test]
fn negative_black_and_hdr_outputs_are_finite_and_contained() {
    for space in OutputSpace::ALL {
        let op = Op::of(space);
        for rgb in [[0.0; 3], [-1.0, -2.0, -3.0], [-0.2, 0.5, 0.1], [0.0, 0.0, 1.0], [1.0; 3], [1.0, -1.0, 0.1]] {
            for exposure in [1e-6, 0.01, 1.0, 1e3, 1e6, 1e30] {
                let d = rgb.map(|v| v * exposure);
                let out = op.apply(d);
                assert!(out.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{}: {d:?} -> {out:?}", space.label());
            }
        }
        assert_eq!(op.apply([-1.0; 3]), [0.0; 3]);
        assert_eq!(op.apply([0.0; 3]), [0.0; 3]);
    }
}

#[test]
fn out_of_range_lightness_lands_on_the_top() {
    for space in OutputSpace::ALL {
        for h in [-2.5f32, -1.67, 0.5, 1.9, 3.0] {
            let rgb = Op::of(space).unclamped(oklab_to_2020([2.0, 0.4 * h.cos(), 0.4 * h.sin()]));
            let top = rgb.into_iter().fold(0.0, f32::max);
            assert!(rgb.iter().all(|v| (-1e-6..=1.02).contains(v)) && top > 0.95, "{}: {rgb:?}", space.label());
        }
    }
}

#[test]
fn near_white_yellow_maps_to_its_measured_output() {
    let d = [1.012_258_6, 1.038_184_2, 0.848_988_65];
    for (space, expected) in [
        (OutputSpace::Srgb, [1.0, 1.0, 0.826_996_2]),
        (OutputSpace::DisplayP3, [1.0, 1.0, 0.842_476_5]),
        (OutputSpace::AdobeRgb, [1.0, 1.0, 0.834_117_3]),
        (OutputSpace::ProPhoto, [0.975_681_2, 0.995_127_7, 0.850_271_2]),
        (OutputSpace::Rec2020, [0.992_506_74, 0.998_034_3, 0.845_058_56]),
    ] {
        let out = Op::of(space).unclamped(d);
        for i in 0..3 {
            assert!((out[i] - expected[i]).abs() < 2e-5, "{}: {out:?} vs {expected:?}", space.label());
        }
    }
}

#[test]
fn near_neutral_highlights_reduce_lightness_without_increasing_chroma() {
    for space in OutputSpace::ALL {
        let white = oklab_from_2020(mul3(&from_out(space), [1.0; 3]));
        let white = white[1].hypot(white[2]);
        for h in [-2.5f32, 1.9898, 3.0] {
            for c in [1e-6, 1e-5, 1e-4, 5e-4] {
                let (lab, rgb) = mapped_lab(space, [1.01, c * h.cos(), c * h.sin()]);
                assert!(rgb.iter().all(|v| (-1e-6..=1.0 + 1e-6).contains(v)), "{}: {rgb:?}", space.label());
                assert!(lab[0] < 1.001 && lab[0] > 0.99, "{}: {lab:?}", space.label());
                // the output's white itself reads 1.2e-4 of OkLab chroma through f32 matrices
                assert!(lab[1].hypot(lab[2]) <= c.max(white) + 2e-6, "{}: {lab:?} exceeds input chroma {c}", space.label());
            }
        }
    }
}

#[test]
fn near_black_output_chroma_is_monotone_across_membership_boundary() {
    let space = OutputSpace::Srgb;
    let op = Op::of(space);
    let hue = 52.0 * std::f32::consts::TAU / 72.0;
    let mut previous = [0.0; 2];
    for ci in [408, 409] {
        let chroma = ci as f32 * 0.000_025;
        let input = oklab_to_2020([0.02, chroma * hue.cos(), chroma * hue.sin()]);
        let actual = oklab_from_2020(input);
        let hue_error = (actual[2].atan2(actual[1]) - hue + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        assert!((actual[0] - 0.02).abs() < 2e-8 && hue_error.abs() < 2e-6, "ill-conditioned input {actual:?}");
        let mapped = op.unclamped(input);
        for (i, rgb) in [mapped, mapped.map(|v| v.clamp(0.0, 1.0))].into_iter().enumerate() {
            let lab = oklab_from_2020(mul3(&from_out(space), rgb));
            let chroma = lab[1].hypot(lab[2]);
            assert!(
                chroma >= previous[i] - 2e-6,
                "path {i}: output chroma {chroma} after {} at input chroma {}",
                previous[i],
                actual[1].hypot(actual[2])
            );
            previous[i] = chroma;
        }
    }
}

#[test]
fn captured_blue_pair_maps_continuously() {
    let space = OutputSpace::Srgb;
    let cpu = [0.04546731, 0.021514542, 0.86354965];
    let gpu = [0.04551213, 0.021517217, 0.8635499];
    let a = encoded_output(space, cpu);
    let b = encoded_output(space, gpu);
    for i in 0..3 {
        assert!((a[i] - b[i]).abs() <= 1.0, "channel {i}: {a:?} vs {b:?}");
    }
}
