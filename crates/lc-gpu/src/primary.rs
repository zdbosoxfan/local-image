//! Device-resident primary stages. No image readback or host image upload is permitted here.
//! CPU metadata (matrices, RBF/gamut LUTs, Deriche coefficients) is shared with the reference.
use crate::ctx::{Buf, groups1, groups2};
use crate::render::{Cx, gaussian};
use lightcraft_develop::{ClarityMode, DevelopSettings};
use lightcraft_pipeline::{Plan, SourceInfo, colorequal, primary::Stages, ucs};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) struct Cache {
    slots: HashMap<String, (u64, Arc<Buf>)>,
}
impl Cache {
    fn get(&mut self, slot: impl Into<String>, key: u64, build: impl FnOnce() -> Buf) -> Arc<Buf> {
        let slot = slot.into();
        if let Some((k, b)) = self.slots.get(&slot)
            && *k == key
        {
            return b.clone();
        }
        let b = Arc::new(build());
        self.slots.insert(slot, (key, b.clone()));
        b
    }
    pub(crate) fn proxy(&mut self, key: u64, build: impl FnOnce() -> Buf) -> Arc<Buf> {
        self.get("proxy", key, build)
    }
    pub(crate) fn clip(&mut self, geo: u64, ptr: usize, build: impl FnOnce() -> Buf) -> Arc<Buf> {
        self.get("clip", key((geo, ptr)), build)
    }
    fn gamut(&mut self, cx: &mut Cx<'_>) -> Arc<Buf> {
        self.get("gamut", 0, || cx.gpu.upload(&ucs::gamut_lut().map(f)))
    }
    pub(crate) fn find(&self, slot: &str, key: u64) -> Option<Arc<Buf>> {
        self.slots.get(slot).filter(|v| v.0 == key).map(|v| v.1.clone())
    }
    pub(crate) fn put(&mut self, slot: String, key: u64, buf: Buf) -> Arc<Buf> {
        let buf = Arc::new(buf);
        self.slots.insert(slot, (key, buf.clone()));
        buf
    }
    pub(crate) fn remove(&mut self, slot: &str) {
        self.slots.remove(slot);
    }
    pub(crate) fn buffers(&self) -> impl Iterator<Item = &Arc<Buf>> {
        self.slots.values().map(|v| &v.1)
    }
}
fn key(v: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}
fn f(x: f32) -> u32 {
    x.to_bits()
}
fn run(cx: &mut Cx<'_>, name: &str, n: usize, extra: &[u32], input: [Option<&Buf>; 5], len: usize) -> Buf {
    let out = cx.gpu.buffer(len);
    into(cx, name, n, extra, input, &out);
    out
}
fn into(cx: &mut Cx<'_>, name: &str, n: usize, extra: &[u32], input: [Option<&Buf>; 5], out: &Buf) {
    let mut p = vec![n as u32];
    p.extend_from_slice(extra);
    cx.run(name, &p, &[input[0], input[1], input[2], input[3], input[4], Some(out)], groups1(n));
}
fn one(cx: &mut Cx<'_>, name: &str, n: usize, extra: &[u32], a: &Buf, len: usize) -> Buf {
    run(cx, name, n, extra, [Some(a), None, None, None, None], len)
}
fn bounds(cx: &mut Cx<'_>, a: &Buf, n: usize, nc: usize, lo: f32, hi: f32) -> Buf {
    let groups = groups1(n);
    let mut count = (groups[0] * groups[1]) as usize;
    let mut out = one(cx, "p_bounds", n, &[nc as u32, f(lo), f(hi)], a, count * 8);
    while count > 1 {
        let next = groups1(count);
        let len = (next[0] * next[1]) as usize;
        out = one(cx, "p_bounds_join", count, &[nc as u32, f(lo), f(hi)], &out, len * 8);
        count = len;
    }
    out
}
/// The sum of plane `a`'s `n` values, each held to `lo..=hi`, reduced on the device to one value.
fn sum(cx: &mut Cx<'_>, a: &Buf, n: usize, lo: f32, hi: f32) -> Buf {
    let groups = groups1(n);
    let mut count = (groups[0] * groups[1]) as usize;
    let mut out = one(cx, "p_sum", n, &[f(lo), f(hi)], a, count);
    while count > 1 {
        let next = groups1(count);
        let len = (next[0] * next[1]) as usize;
        out = one(cx, "p_sum", count, &[f(f32::MIN), f(f32::MAX)], &out, len);
        count = len;
    }
    out
}
/// Faithful Deriche kernel, channel clamps stay on the GPU when reduced from moments.
fn deriche(cx: &mut Cx<'_>, a: &Buf, w: usize, h: usize, nc: usize, sigma: f32, limit: Option<&Buf>, bound: f32) -> Buf {
    deriche_rounding(cx, a, w, h, nc, sigma, limit, bound, false)
}
#[allow(clippy::too_many_arguments)]
fn deriche_rounding(cx: &mut Cx<'_>, a: &Buf, w: usize, h: usize, nc: usize, sigma: f32, limit: Option<&Buf>, bound: f32, exact: bool) -> Buf {
    let alpha = 1.695 / sigma.max(0.01);
    let em = (-alpha).exp();
    let em2 = (-2. * alpha).exp();
    let b1 = -2. * em;
    let b2 = em2;
    let k = (1. - em) * (1. - em) / (1. + 2. * alpha * em - em2);
    let (a0, a1, a2, a3) = (k, k * (alpha - 1.) * em, k * (alpha + 1.) * em, -k * em2);
    let cp = (a0 + a1) / (1. + b1 + b2);
    let cn = (a2 + a3) / (1. + b1 + b2);
    let fallback = limit.is_none().then(|| cx.gpu.upload(&[-bound, -bound, -bound, -bound, bound, bound, bound, bound].map(f)));
    let limit = limit.or(fallback.as_ref());
    let coefficients = [a0, a1, a2, a3, b1, b2, cp, cn].map(f);
    let mut p = vec![w as u32, h as u32, nc as u32, 0];
    p.extend(coefficients);
    p.push(exact as u32);
    let mut params = vec![(w * nc) as u32];
    params.extend_from_slice(&p);
    let tmp = cx.gpu.buffer(w * h * nc);
    cx.run("p_deriche", &params, &[Some(a), limit, None, None, None, Some(&tmp)], groups2(w * nc, 1, [64, 1]));
    let transposed = transpose(cx, &tmp, w, h, nc);
    params[0] = (h * nc) as u32;
    params[1] = h as u32;
    params[2] = w as u32;
    let out = cx.gpu.buffer(w * h * nc);
    cx.run("p_deriche", &params, &[Some(&transposed), limit, None, None, None, Some(&out)], groups2(h * nc, 1, [64, 1]));
    transpose(cx, &out, h, w, nc)
}
fn transpose(cx: &mut Cx<'_>, src: &Buf, w: usize, h: usize, nc: usize) -> Buf {
    let out = cx.gpu.buffer(w * h * nc);
    transpose_into(cx, src, &out, w, h, nc);
    out
}
/// The transpose of a `w × h` image of up to four interleaved channels, `src → dst`.
pub(crate) fn transpose_into(cx: &mut Cx<'_>, src: &Buf, dst: &Buf, w: usize, h: usize, nc: usize) {
    cx.run("p_transpose", &[(w * h) as u32, w as u32, h as u32, nc as u32], &[Some(src), None, None, None, None, Some(dst)], groups2(w, h, [16, 16]));
}
fn interpolate(cx: &mut Cx<'_>, a: &Buf, dim: (usize, usize), out: (usize, usize), nc: usize) -> Buf {
    interpolate_rounding(cx, a, dim, out, nc, false)
}
fn interpolate_rounding(cx: &mut Cx<'_>, a: &Buf, dim: (usize, usize), out: (usize, usize), nc: usize, exact: bool) -> Buf {
    // The reference still computes corner weights at equal dimensions; the
    // rounded divide/multiply can put a coordinate just beside its integer.
    if dim == out && !exact {
        return cx.copy(a);
    }
    one(cx, "p_interp", out.0 * out.1, &[dim.0 as u32, dim.1 as u32, out.0 as u32, out.1 as u32, nc as u32, exact as u32], a, out.0 * out.1 * nc)
}
fn extract(cx: &mut Cx<'_>, a: &Buf, n: usize, nc: usize, channels: usize, off: usize) -> Buf {
    one(cx, "p_extract", n, &[nc as u32, channels as u32, off as u32], a, n * channels)
}
fn eigf(cx: &mut Cx<'_>, input: &Buf, w: usize, h: usize, sigma: f32, eps: f32, iterations: usize, quant: f32) -> Buf {
    eigf_impl(cx, input, w, h, sigma, eps, iterations, quant, false)
}
// The CPU rounds log2 to f32 before floor. Its transition can be a few floats below
// an exact power of two. Resolve these 17 scalar boundaries once; pixel selection
// uses integer comparisons, never the driver's approximate transcendental result.
fn quantization_words(quant: f32) -> Vec<u32> {
    let mut words = vec![quant.to_bits()];
    if quant == 1.0 {
        for ev in -14..=2 {
            let power = 2f32.powi(ev).to_bits();
            let threshold = (power - 64..=power).find(|bits| f32::from_bits(*bits).log2().floor() >= ev as f32).unwrap_or(power);
            words.push(threshold);
        }
    }
    words
}
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), expect(unused_variables, reason = "lin, gain and slope feed only the test build's CPU trace"))]
pub(crate) fn toneeq_eigf(cx: &mut Cx<'_>, lin: &Buf, lum: &Buf, w: usize, h: usize, sigma: f32, eps: f32, gain: f32, slope: f32) -> Buf {
    #[cfg(test)]
    let _reference = trace::Reference::begin(cx, lin, lum, w, h, gain, slope);
    eigf_impl(cx, lum, w, h, sigma, eps, 2, 1.0, true)
}

#[cfg(test)]
#[path = "toneeq_trace.rs"]
pub(crate) mod trace;

#[allow(clippy::too_many_arguments)]
fn eigf_impl(cx: &mut Cx<'_>, input: &Buf, w: usize, h: usize, sigma: f32, eps: f32, iterations: usize, quant: f32, geometric: bool) -> Buf {
    let scale = sigma.clamp(1., 4.);
    let dim = ((w as f32 / scale) as usize, (h as f32 / scale) as usize);
    let dim = (dim.0.max(1), dim.1.max(1));
    let dn = dim.0 * dim.1;
    let nc = if quant == 0. { 2 } else { 4 };
    let quant_words = quantization_words(quant);
    // Integer-rounded operations are confined to tone-equalizer guidance.
    let exact = quant == 1.0;
    let mut out = cx.copy(input);
    for iteration in 0..iterations {
        #[cfg(test)]
        let traced_input = trace::iteration_input(cx, &out, w, h, iteration);
        let ds = interpolate_rounding(cx, &out, (w, h), dim, 1, exact);
        let mask = (quant != 0.).then(|| one(cx, "p_quant", w * h, &quant_words, &out, w * h));
        let guide = interpolate_rounding(cx, mask.as_ref().unwrap_or(&out), (w, h), dim, 1, exact);
        let moments = run(cx, "p_moments", dn, &[nc as u32, exact as u32], [Some(&guide), Some(&ds), None, None, None], dn * nc);
        let limit = bounds(cx, &moments, dn, nc, 1e7, 0.);
        let gaussian = deriche_rounding(cx, &moments, dim.0, dim.1, nc, (sigma / scale).max(1.), Some(&limit), f32::MAX, exact);
        let av = one(cx, "p_variance", dn, &[nc as u32, exact as u32], &gaussian, dn * nc);
        let av = interpolate_rounding(cx, &av, dim, (w, h), nc, exact);
        out = run(
            cx,
            "p_eigf_apply",
            w * h,
            &[nc as u32, f(eps), (geometric && iteration + 1 == iterations) as u32, exact as u32],
            [Some(&out), Some(&av), mask.as_ref(), None, None],
            w * h,
        );
        #[cfg(test)]
        trace::iteration(
            cx,
            trace::Iteration {
                iteration,
                iterations,
                w,
                h,
                dim,
                sigma,
                eps,
                scale,
                geometric,
                guidance: mask.as_ref().unwrap_or(input),
                ds: &ds,
                guide: &guide,
                moments: &moments,
                gaussian: &gaussian,
                av: &av,
                out: &out,
            },
            traced_input,
        );
    }
    out
}
fn cross(cx: &mut Cx<'_>, guide: &Buf, input: &Buf, w: usize, h: usize, sigma: f32, eps: f32) -> Buf {
    let m = run(cx, "p_cross_pre", w * h, &[], [Some(guide), Some(input), None, None, None], w * h * 4);
    let m = deriche(cx, &m, w, h, 4, sigma, None, f32::MAX);
    run(cx, "p_cross_apply", w * h, &[f(eps)], [Some(guide), Some(&m), None, None, None], w * h)
}
fn gain_ab(cx: &mut Cx<'_>, pl: &Buf, field: &Buf, w: usize, h: usize) -> Buf {
    let sigma = (w.max(h) as f32 * 0.002).max(1.);
    let m = run(cx, "p_cross_pre", w * h, &[], [Some(pl), Some(field), None, None, None], w * h * 4);
    let m = gaussian(cx, &m, w, h, 4, sigma);
    let ab = one(cx, "p_gain_ab", w * h, &[], &m, w * h * 2);
    gaussian(cx, &ab, w, h, 2, sigma)
}
fn up_gain(cx: &mut Cx<'_>, l: &Buf, ab: &Buf, (w, h): (usize, usize), (pw, ph): (usize, usize)) -> Buf {
    let resized = (pw > w || ph > h).then(|| crate::render::resize(cx, ab, (pw, ph), (w, h), 2, li_raster::resample::Filter::Bilinear));
    let (ab, pw, ph) = resized.as_ref().map_or((ab, pw, ph), |b| (b, w, h));
    run(cx, "p_up_gain", w * h, &[w as u32, h as u32, pw as u32, ph as u32], [Some(l), Some(ab), None, None, None], w * h)
}
fn pyramid(cx: &mut Cx<'_>, first: Arc<Buf>, w: usize, h: usize, nc: usize) -> Vec<(usize, usize, Arc<Buf>)> {
    let mut v = vec![(w, h, first)];
    let (mut w, mut h) = (w, h);
    while w > 1 || h > 1 {
        let nw = w.div_ceil(2);
        let nh = h.div_ceil(2);
        let b = one(cx, "p_ll_reduce", nw * nh, &[w as u32, h as u32, nc as u32], &v[v.len() - 1].2, nw * nh * nc);
        v.push((nw, nh, Arc::new(b)));
        w = nw;
        h = nh;
    }
    v
}
fn li_tone(cx: &mut Cx<'_>, pl: &Arc<Buf>, w: usize, h: usize, sliders: [f32; 2], cache: &mut Cache, pk: u64, scope: &str) -> Buf {
    let slot = format!("{scope}/ll-basis");
    let basis = if let Some(b) = cache.find(&slot, pk) {
        b
    } else {
        use lightcraft_pipeline::primary::{TONE_GAMMA, TONE_HI, TONE_LO, TONE_PIVOT};
        let ng = TONE_GAMMA as u32;
        let step = (TONE_HI - TONE_LO) / (TONE_GAMMA - 1) as f32;
        let frame_sum = sum(cx, pl, w * h, TONE_LO, TONE_HI);
        let mut orig = vec![(w, h, pl.clone())];
        let (mut pw, mut ph) = (w, h);
        let mut lev = 1;
        while pw > 1 || ph > 1 {
            let nw = pw.div_ceil(2);
            let nh = ph.div_ceil(2);
            let prev = &orig[lev - 1].2;
            let next =
                cache.get(format!("{scope}/ll-original/{lev}"), pk, || one(cx, "p_ll_reduce", nw * nh, &[pw as u32, ph as u32, 1], prev, nw * nh));
            orig.push((nw, nh, next));
            pw = nw;
            ph = nh;
            lev += 1;
        }
        let mut acc: Vec<_> = orig.iter().map(|(w, h, _)| cx.zeroed(w * h * 2)).collect();
        for gam in 0..ng {
            let remap = run(
                cx,
                "p_ll_remap",
                w * h,
                &[gam, f(TONE_LO), f(step), f(TONE_PIVOT.0), f(TONE_PIVOT.1)],
                [Some(pl), Some(&frame_sum), None, None, None],
                w * h * 2,
            );
            let pyr = pyramid(cx, Arc::new(remap), w, h, 2);
            for (lev, (pw, ph, original)) in orig.iter().enumerate() {
                into(
                    cx,
                    "p_ll_acc",
                    pw * ph,
                    &[*pw as u32, *ph as u32, gam, (lev + 1 < orig.len()) as u32, f(TONE_LO), f(step), ng],
                    [Some(&pyr[lev].2), pyr.get(lev + 1).map(|v| &*v.2), Some(original), None, None],
                    &acc[lev],
                );
            }
        }
        let mut out = acc.pop().unwrap_or_else(|| cx.zeroed(w * h * 2));
        for ((pw, ph, _), fine) in orig.iter().zip(acc).rev() {
            out = run(cx, "p_ll_assemble", pw * ph, &[*pw as u32, *ph as u32], [Some(&fine), Some(&out), None, None, None], pw * ph * 2);
        }
        let basis = run(cx, "p_ll_gain", w * h, &[], [Some(&out), Some(pl), None, None, None], w * h * 2);
        cache.put(slot, pk, basis)
    };
    one(cx, "p_ll_mix", w * h, &sliders.map(f), &basis, w * h)
}

fn clarity(cx: &mut Cx<'_>, pl: &Buf, w: usize, h: usize, ppl: f64, full_w: usize) -> Buf {
    if w < 4 || h < 4 {
        return cx.zeroed(w * h);
    }
    let nl = lightcraft_pipeline::llf::num_levels(w, h).min(30);
    let last = nl - 1;
    let pad = 1usize << last;
    let pw = w + 2 * pad;
    let ph = h + 2 * pad;
    let first = one(cx, "p_dt_pad", pw * ph, &[w as u32, h as u32, pad as u32], pl, pw * ph);
    let mut orig = vec![(pw, ph, first)];
    for lev in 1..=last {
        let (lw, lh, prev) = &orig[lev - 1];
        let nw = lw.div_ceil(2);
        let nh = lh.div_ceil(2);
        let next = one(cx, "p_dt_reduce", nw * nh, &[*lw as u32, *lh as u32, 1], prev, nw * nh);
        orig.push((nw, nh, next));
    }
    let center = (ppl as f32 * 0.015 * (w as f32 / full_w as f32)).max(1.).log2();
    let acc: Vec<_> = orig.iter().take(last).map(|(w, h, _)| cx.zeroed(w * h * 2)).collect();
    let ng = lightcraft_pipeline::primary::CLARITY_GAMMA as u32;
    for gam in 0..ng {
        let first = one(cx, "p_dt_remap", pw * ph, &[gam, ng], &orig[0].2, pw * ph * 2);
        let mut remap = vec![first];
        for lev in 1..=last {
            let (lw, lh, _) = &orig[lev - 1];
            let (nw, nh, _) = &orig[lev];
            let next = one(cx, "p_dt_reduce", nw * nh, &[*lw as u32, *lh as u32, 2], &remap[lev - 1], nw * nh * 2);
            remap.push(next);
        }
        for lev in (0..last).rev() {
            let (lw, lh, guide) = &orig[lev];
            let wt = (-((lev as f32 - center) / 1.5).powi(2)).exp();
            into(
                cx,
                "p_dt_acc",
                lw * lh,
                &[*lw as u32, *lh as u32, gam, f(wt), ng],
                [Some(&remap[lev]), Some(&remap[lev + 1]), Some(guide), None, None],
                &acc[lev],
            );
        }
    }
    let (lw, lh, top) = &orig[last];
    let mut out = one(cx, "p_dt_top", lw * lh, &[], top, lw * lh * 2);
    for lev in (0..last).rev() {
        let (lw, lh, _) = &orig[lev];
        out = run(cx, "p_dt_assemble", lw * lh, &[*lw as u32, *lh as u32], [Some(&acc[lev]), Some(&out), None, None, None], lw * lh * 2);
    }
    one(cx, "p_dt_crop", w * h, &[w as u32, pad as u32, f(24. * lightcraft_pipeline::primary::CLARITY_GAIN)], &out, w * h)
}
fn lut(cx: &mut Cx<'_>, s: &DevelopSettings) -> Buf {
    let mut data = ucs::gamut_lut().to_vec();
    data.extend(colorequal::luts(s).into_iter().flatten());
    data.extend((-4096..=4096).map(|i| (1. / (1. + (-60. * 0.5 * i as f64 / 4096.).exp())) as f32));
    cx.gpu.upload(&data.into_iter().map(f).collect::<Vec<_>>())
}
#[allow(clippy::too_many_arguments)]
fn uv_guided_cached(
    cx: &mut Cx<'_>,
    uv: &Buf,
    target: &Buf,
    w: usize,
    h: usize,
    sigma: f32,
    eps: f32,
    brightness: bool,
    cache: &mut Cache,
    ik: u64,
    scope: &str,
) -> Buf {
    let scaling = (sigma - 1.5).floor().clamp(1., 4.);
    let gs = (sigma / scaling).max(0.2);
    let (dw, dh) = ((w as f32 / scaling) as usize, (h as f32 / scaling) as usize);
    let (dw, dh) = (dw.max(1), dh.max(1));
    let n = dw * dh;
    let guide = cache.get(format!("{scope}/guide"), ik, || interpolate(cx, uv, (w, h), (dw, dh), 2));
    let target = interpolate(cx, target, (w, h), (dw, dh), 2);
    let cov = cache.get(format!("{scope}/cov"), ik, || {
        let cov = one(cx, "p_uv_cov", n, &[0], &guide, n * 4);
        deriche(cx, &cov, dw, dh, 4, gs, None, 1e9)
    });
    let corr = run(cx, "p_uv_cov", n, &[1], [Some(&guide), Some(&target), None, None, None], n * 4);
    let mean = cache.get(format!("{scope}/mean"), ik, || deriche(cx, &guide, dw, dh, 2, gs, None, 1e9));
    let mt = deriche(cx, &target, dw, dh, 2, gs, None, 1e9);
    let b = brightness.then(|| {
        let single = extract(cx, &target, n, 2, 1, 1);
        deriche(cx, &single, dw, dh, 1, 0.1 * gs, None, 1e9)
    });

    let corr = deriche(cx, &corr, dw, dh, 4, gs, None, 1e9);
    let aa = run(cx, "p_uv_ab", n, &[f(eps), brightness as u32, 0, 0], [Some(&mean), Some(&mt), Some(&cov), Some(&corr), b.as_ref()], n * 4);
    let bb = run(cx, "p_uv_ab", n, &[f(eps), brightness as u32, 0, 1], [Some(&mean), Some(&mt), Some(&cov), Some(&corr), b.as_ref()], n * 2);
    let aa = deriche(cx, &aa, dw, dh, 4, gs, None, 1e9);
    let bb = deriche(cx, &bb, dw, dh, 2, gs, None, 1e9);
    let aa = interpolate(cx, &aa, (dw, dh), (w, h), 4);
    let bb = interpolate(cx, &bb, (dw, dh), (w, h), 2);
    run(cx, "p_uv_apply", w * h, &[], [Some(uv), Some(&aa), Some(&bb), None, None], w * h * 2)
}
fn equalizer(cx: &mut Cx<'_>, img: &Buf, s: &DevelopSettings, w: usize, h: usize, ppl: f64, cache: &mut Cache, ik: u64, scope: &str) -> Buf {
    let n = w * h;
    let scale = (ppl as f32 / 6000.).max(1e-3);
    let tab = lut(cx, s);
    let uv = cache.get(format!("{scope}/equal-raw-uv"), ik, || one(cx, "p_equal_pre", n, &[2], img, n * 2));
    let l = cache.get(format!("{scope}/equal-l"), ik, || one(cx, "p_equal_pre", n, &[1], img, n));
    let sat = cache.get(format!("{scope}/equal-sat"), ik, || {
        let p = one(cx, "p_equal_pre", n, &[0], img, n);
        deriche(cx, &p, w, h, 1, scale.max(0.5), None, 1e9)
    });
    let uv_slot = format!("{scope}/equal-uv");
    let uv = if let Some(b) = cache.find(&uv_slot, ik) {
        b
    } else {
        let pre = uv_guided_cached(cx, &uv, &uv, w, h, (0.75 * scale).max(0.2), 1e-5, false, cache, ik, &format!("{scope}/pre"));
        let out = run(cx, "p_equal_uv", n, &[], [Some(&uv), Some(&pre), Some(&sat), None, Some(&tab)], n * 2);
        cache.put(uv_slot, ik, out)
    };
    let hsb = cache.get(format!("{scope}/equal-hsb"), ik, || run(cx, "p_equal_hsb", n, &[], [Some(&uv), Some(&l), None, None, None], n * 4));
    let reference = cache.get(format!("{scope}/equal-reference"), ik, || {
        let half = f((colorequal::REFERENCE_HALF * scale).max(0.5));
        let ab = one(cx, "p_equal_ab", n, &[], img, n * 2);
        let rows = one(cx, "p_equal_box", n, &[0, w as u32, h as u32, half], &ab, n * 2);
        one(cx, "p_equal_box", n, &[1, w as u32, h as u32, half], &rows, n * 2)
    });
    let max_b = s.mixer.bands().iter().map(|b| (b.lum as f32 / 200.).abs()).fold(0., f32::max);
    let corr =
        run(cx, "p_equal_corr", n, &[0, w as u32, h as u32, f(max_b), f(scale)], [Some(&hsb), Some(&sat), Some(&reference), None, Some(&tab)], n * 2);
    let dh =
        run(cx, "p_equal_corr", n, &[1, w as u32, h as u32, f(max_b), f(scale)], [Some(&hsb), Some(&sat), Some(&reference), None, Some(&tab)], n);
    let grad = run(cx, "p_equal_corr", n, &[2, w as u32, h as u32, f(max_b), f(scale)], [Some(&hsb), Some(&sat), None, None, Some(&tab)], n);
    let grad = deriche(cx, &grad, w, h, 1, scale.max(0.5), None, 1e9);
    let corr = uv_guided_cached(cx, &uv, &corr, w, h, (0.5 * scale).max(0.2), 1e-6, true, cache, ik, &format!("{scope}/correction"));
    let extra = cx.gpu.buffer(n * 4);
    cx.copy_into(&dh, &extra, 0);
    cx.copy_into(&grad, &extra, n);
    cx.copy_into(&reference, &extra, 2 * n);
    run(
        cx,
        "p_equal_finish",
        n,
        &[
            f(max_b),
            lightcraft_pipeline::is_bw(s) as u32,
            f(colorequal::BRIGHTNESS_EV),
            f(colorequal::BRIGHTNESS_MIN_EV),
            f(colorequal::BRIGHTNESS_MAX_EV),
            f(colorequal::CHROMA_FULL),
        ],
        [Some(&hsb), Some(&corr), Some(&sat), Some(&extra), Some(&tab)],
        n * 3,
    )
}
fn balance(cx: &mut Cx<'_>, img: &Buf, s: &DevelopSettings, n: usize, gamut: &Buf) -> Buf {
    let k = lightcraft_pipeline::balance::Balance::new(s);
    let mut p = vec![k.vibrance, k.chroma, k.saturation];
    p.extend(k.chroma_masks);
    p.extend(k.saturation_masks);
    p.extend(k.brilliance_masks);
    p.extend([k.brilliance, k.hue_angle]);
    p.extend(k.global);
    p.extend(k.shadows);
    p.extend(k.highlights);
    p.extend(k.midtones);
    // two reserved words keep the fixed parameter offsets explicit.
    p.extend([k.midtones_y, k.white, k.grey, k.contrast, 0., 0., k.shadows_weight, k.highlights_weight, k.midtones_weight, k.mask_grey]);
    run(cx, "p_balance", n, &p.into_iter().map(f).collect::<Vec<_>>(), [Some(img), None, None, None, Some(gamut)], n * 3)
}
fn skin(cx: &mut Cx<'_>, img: &Buf, s: &DevelopSettings, w: usize, h: usize, ppl: f64, cache: &mut Cache, ik: u64, scope: &str, gamut: &Buf) -> Buf {
    let n = w * h;
    let pre = cache.get(format!("{scope}/skin-pre"), ik, || one(cx, "p_skin_pre", n, &[0], img, n * 4));
    let extra = cache.get(format!("{scope}/skin-extra"), ik, || one(cx, "p_skin_pre", n, &[1], img, n * 2));
    let low = cache.get(format!("{scope}/skin-low"), ik, || {
        let guide = extract(cx, &extra, n, 2, 1, 0);
        let sigma = (ppl as f32 * 0.0075).max(1.);
        let moments = one(cx, "p_moments", n, &[2, 0], &guide, n * 2);
        let means = deriche(cx, &moments, w, h, 2, sigma, None, f32::MAX);
        let all = cx.gpu.buffer(n * 3);
        for ch in 0..3 {
            let moments = run(cx, "p_skin_moments", n, &[ch as u32], [Some(&pre), Some(&guide), None, None, None], n * 2);
            let mean = deriche(cx, &moments, w, h, 2, sigma, None, f32::MAX);
            let p = run(cx, "p_skin_low", n, &[], [Some(&guide), Some(&means), Some(&mean), None, None], n);
            cx.copy_into(&p, &all, ch * n);
        }
        all
    });
    let sk = &s.skin_tone;
    let r = sk.reference.unwrap_or_default();
    let p = [
        f(r[0] as f32),
        f(r[1] as f32),
        f((r[2] as f32).to_radians()),
        f(sk.uniformity as f32 / 100.),
        f(sk.lightness as f32 / 100.),
        f((sk.hue_range as f32).to_radians().max(1e-3)),
        f(0.04 + sk.chroma_range as f32 / 100. * 0.4),
        f(0.05 + sk.lightness_range as f32 / 100. * 0.5),
        sk.protect_lips as u32,
    ];
    run(cx, "p_skin_finish", n, &p, [Some(img), Some(&pre), Some(&low), Some(&extra), Some(gamut)], n * 3)
}

#[allow(clippy::too_many_arguments)]
fn tone_ab(cx: &mut Cx<'_>, pl: &Arc<Buf>, w: usize, h: usize, sl: [f32; 2], cache: &mut Cache, pk: u64, scope: &str, name: &str) -> Arc<Buf> {
    let slot = format!("{scope}/tone-ab/{name}");
    let fk = key((pk, sl.map(f)));
    if let Some(b) = cache.find(&slot, fk) {
        return b;
    }
    if sl == [0.; 2] {
        let zero = cx.zeroed(w * h * 2);
        return cache.put(slot, fk, zero);
    }
    let field = li_tone(cx, pl, w, h, sl, cache, pk, scope);
    let ab = gain_ab(cx, pl, &field, w, h);
    cache.put(slot, fk, ab)
}

#[allow(clippy::too_many_arguments)]
fn tone_detail(
    cx: &mut Cx<'_>,
    mut img: Arc<Buf>,
    s: &DevelopSettings,
    plan: &Plan<'_>,
    info: &SourceInfo,
    proxy: Option<(&Arc<Buf>, usize, usize)>,
    clip: Option<&Buf>,
    cache: &mut Cache,
    mut ik: u64,
    pk: u64,
    scope: &str,
) -> (Arc<Buf>, u64) {
    let flags = Stages::of(s);
    if !flags.tone && !flags.clarity && !flags.texture && !flags.structure {
        return (img, ik);
    }
    let (w, h, n) = (plan.w, plan.h, plan.w * plan.h);
    // The full guide is captured before H/S, just as in the CPU reference.
    let l = cache.get(format!("{scope}/log"), ik, || one(cx, "p_log", n, &[], &img, n));
    let pl = proxy.map(|(p, pw, ph)| {
        let l = cache.get("proxy-log", pk, || one(cx, "p_log", pw * ph, &[], p, pw * ph));
        (l, pw, ph)
    });
    let sliders = lightcraft_pipeline::primary::tone_sliders(s);
    if flags.tone
        && let Some((pl, pw, ph)) = &pl
    {
        let tone_key = key((pk, sliders.map(f)));
        let ab = tone_ab(cx, pl, *pw, *ph, sliders, cache, pk, scope, "main");
        let gain = up_gain(cx, &l, &ab, (w, h), (*pw, *ph));
        let nohl = (sliders[0] < 0. && clip.is_some()).then(|| {
            let mut sl = sliders;
            sl[0] = 0.;
            let ab = tone_ab(cx, pl, *pw, *ph, sl, cache, pk, scope, "nohl");
            up_gain(cx, &l, &ab, (w, h), (*pw, *ph))
        });
        let outkey = key((ik, tone_key, info.clip_confidence.as_ref().map(|c| Arc::as_ptr(c) as usize)));
        img = cache.get(format!("{scope}/tone-image"), outkey, || {
            run(cx, "p_gain_apply", n, &[nohl.is_some() as u32], [Some(&img), Some(&gain), nohl.as_ref(), clip, None], n * 3)
        });
        ik = outkey;
    }
    if !flags.clarity && !flags.texture && !flags.structure {
        return (img, ik);
    }
    let cl = if flags.clarity
        && let Some((pl, pw, ph)) = &pl
    {
        let ck = key((pk, plan.px_per_long.to_bits(), w));
        let ab = cache.get(format!("{scope}/clarity-ab"), ck, || {
            let detail = clarity(cx, pl, *pw, *ph, plan.px_per_long, w);
            gain_ab(cx, pl, &detail, *pw, *ph)
        });
        Some(up_gain(cx, &l, &ab, (w, h), (*pw, *ph)))
    } else {
        None
    };
    let scale = lightcraft_pipeline::detail::out_per_orig(plan.px_per_long, plan.src_long, info.sensor_scale);
    let band_key = key((ik, f(scale)));
    let bands = if flags.texture || flags.structure {
        let biased = cache.get(format!("{scope}/biased"), ik, || one(cx, "p_biased", n, &[], &img, n));
        let mut filtered = |radius: f32, cx: &mut Cx<'_>| {
            cache.get(format!("{scope}/band/{}", radius as u32), band_key, || {
                let sigma = (radius * scale).max(0.01);
                if sigma < 1. { cross(cx, &biased, &biased, w, h, sigma, 0.15) } else { eigf(cx, &biased, w, h, sigma, 0.15, 2, 0.) }
            })
        };
        let middle = filtered(4., cx);
        let all = cx.gpu.buffer(n * 2);
        if flags.texture {
            let wide = filtered(16., cx);
            let band = run(cx, "p_band", n, &[], [Some(&middle), Some(&wide), None, None, None], n);
            cx.copy_into(&band, &all, 0);
        }
        if flags.structure {
            let fine = filtered(2., cx);
            let band = run(cx, "p_band", n, &[], [Some(&fine), Some(&middle), None, None, None], n);
            cx.copy_into(&band, &all, n);
        }
        Some(all)
    } else {
        None
    };
    let mode = match s.effects.clarity_mode {
        ClarityMode::Natural => 0,
        ClarityMode::Punch => 1,
        ClarityMode::Neutral => 2,
    };
    let p = [
        f(s.effects.clarity as f32 / 100.),
        f(s.effects.texture as f32 / 100.),
        f(s.effects.structure as f32 / 100.),
        flags.clarity as u32,
        flags.texture as u32,
        flags.structure as u32,
        mode,
    ];
    let outkey = key((ik, p));
    let gamut = cache.gamut(cx);
    let out = cache.get(format!("{scope}/detail-image"), outkey, || {
        run(cx, "p_detail_apply", n, &p, [Some(&img), cl.as_ref(), bands.as_ref(), Some(&l), Some(&gamut)], n * 3)
    });
    (out, outkey)
}
#[allow(clippy::too_many_arguments)]
fn colour(cx: &mut Cx<'_>, mut img: Arc<Buf>, s: &DevelopSettings, plan: &Plan<'_>, cache: &mut Cache, mut ik: u64, scope: &str) -> (Arc<Buf>, u64) {
    let flags = Stages::of(s);
    let n = plan.w * plan.h;
    if flags.equalizer {
        let ok = key((ik, format!("{:?}", (&s.mixer, &s.bw_mix, lightcraft_pipeline::is_bw(s)))));
        // Intermediate UV/HSB fields are keyed only by their input, not mixer slider values.
        let slot = format!("{scope}/equal-image");
        img = if let Some(out) = cache.find(&slot, ok) {
            out
        } else {
            let out = equalizer(cx, &img, s, plan.w, plan.h, plan.px_per_long, cache, ik, scope);
            cache.put(slot, ok, out)
        };
        ik = ok;
    }
    if flags.balance || flags.skin {
        let gamut = cache.gamut(cx);
        if flags.balance {
            let ok = key((ik, format!("{:?}", (&s.color, &s.grading))));
            img = cache.get(format!("{scope}/balance-image"), ok, || balance(cx, &img, s, n, &gamut));
            ik = ok;
        }
        if flags.skin {
            let ok = key((ik, format!("{:?}", s.skin_tone)));
            let out = skin(cx, &img, s, plan.w, plan.h, plan.px_per_long, cache, ik, scope, &gamut);
            img = Arc::new(out);
            ik = ok;
        }
    }
    (img, ik)
}

/// All primary tools, including layer tools, stay on the device from WB to finish.
#[allow(clippy::too_many_arguments)]
pub(crate) fn process(
    cx: &mut Cx<'_>,
    lin: Arc<Buf>,
    proxy: Option<(Arc<Buf>, usize, usize)>,
    clip: Option<&Buf>,
    alpha: Option<&Buf>,
    info: &SourceInfo,
    plan: &Plan<'_>,
    cache: &mut Cache,
) -> Arc<Buf> {
    let s = &*plan.settings;
    let n = plan.w * plan.h;
    let gain = (s.light.exposure as f32).exp2();
    let base_key = key((plan.lin_key, f(gain)));
    // Selection masks are evaluated on pre-primary pixels using the photo tone map.
    // A contrast/whites/blacks/look change therefore invalidates later layer fields even
    // when their component geometry and primary sliders have not changed.
    let alpha_key = key((
        base_key,
        [s.light.contrast, s.light.whites, s.light.blacks].map(f64::to_bits),
        format!(
            "{:?}",
            (s.look, &s.look_options, lightcraft_pipeline::negative::converts(s), info.raw, info.camera_tone, info.look_curve, info.profile_curve)
        ),
    ));
    let mut img = if gain == 1. { lin } else { cache.get("exposed", base_key, || one(cx, "p_scale", n, &[f(gain)], &lin, n * 3)) };
    let mut proxy = proxy.map(|(b, w, h)| {
        let exposed = if gain == 1. { b } else { cache.get("proxy-exposed", base_key, || one(cx, "p_scale", w * h, &[f(gain)], &b, w * h * 3)) };
        (exposed, w, h)
    });
    let mut scene_key = base_key;
    if let Some((m, tint)) = lightcraft_pipeline::primary::calibration(s) {
        let mut words = vec![m.is_some() as u32];
        words.extend(m.unwrap_or_default().iter().flatten().copied().map(f));
        words.push(f(tint));
        scene_key = key((base_key, &words));
        img = cache.get("calibrated", scene_key, || one(cx, "p_calibrate", n, &words, &img, n * 3));
        proxy = proxy.map(|(b, w, h)| (cache.get("proxy-calibrated", scene_key, || one(cx, "p_calibrate", w * h, &words, &b, w * h * 3)), w, h));
    }
    let pp = proxy.as_ref().map(|(p, w, h)| (p, *w, *h));
    let (next, ik) = tone_detail(cx, img, s, plan, info, pp, clip, cache, scene_key, scene_key, "global");
    img = next;
    let (next, mut ik) = colour(cx, img, s, plan, cache, ik, "global");
    img = next;
    let layout = crate::render::alpha_layout(s, n);
    for (mi, m) in s.masks.iter().filter(|m| m.visible && !m.is_empty_live()).enumerate() {
        let scope = format!("layer/{mi}");
        let mut d = m.tools.view(lightcraft_pipeline::local::effective_wb(info, s));
        d.light.highlights += m.adjust.highlights;
        d.light.shadows += m.adjust.shadows;
        d.effects.texture += m.adjust.texture;
        d.effects.clarity += m.adjust.clarity;
        d.disabled_sections = s.disabled_sections.clone();
        let from = lightcraft_pipeline::local::effective_wb(info, s);
        let to = m.tools.wb.map_or((from.0 * (m.adjust.temp / 100. * 0.6).exp(), from.1 + m.adjust.tint * 0.4), |w| (w.temp, w.tint));
        let wb =
            (m.tools.wb.is_some() || m.adjust.temp != 0. || m.adjust.tint != 0.).then(|| lightcraft_pipeline::local::wb_change(from, to)).flatten();
        let flags = Stages::of(&d);
        // Blends the layer result `q` into `img` through this mask's alpha plane.
        let mix = |cx: &mut Cx<'_>, img: &Buf, ik: u64, q: &Buf, k: u64, alpha: &Buf| {
            let out = run(cx, "p_mix", n, &[layout[mi].0, layout[mi].1.to_bits()], [Some(img), Some(q), Some(alpha), None, None], n * 3);
            let ok =
                key((ik, k, alpha_key, format!("{:?}", (&m.components, m.invert, m.refine)), lightcraft_pipeline::masks::mask_scale(m).to_bits()));
            (Arc::new(out), ok)
        };
        let mut q = img.clone();
        let mut qkey = ik;
        if let Some(mat) = wb {
            let mut p = vec![1];
            p.extend(mat.iter().flatten().copied().map(f));
            let out = cx.gpu.buffer(n * 3);
            crate::render::map(cx, "wb_k", n, &p, [Some(&q), None, None], &out);
            q = Arc::new(out);
            qkey = key((ik, mat.map(|r| r.map(f))));
        }
        if wb.is_some() || flags.tone || flags.clarity || flags.texture || flags.structure {
            let (q, k) = tone_detail(cx, q, &d, plan, info, pp, clip, cache, qkey, scene_key, &scope);
            if let Some(alpha) = alpha {
                (img, ik) = mix(cx, &img, ik, &q, k, alpha);
            }
        }
        if flags.equalizer || flags.balance || flags.skin {
            let (q, k) = colour(cx, img.clone(), &d, plan, cache, ik, &scope);
            if let Some(alpha) = alpha {
                (img, ik) = mix(cx, &img, ik, &q, k, alpha);
            }
        }
    }
    if gain == 1. { img } else { Arc::new(one(cx, "p_scale", n, &[f(1. / gain)], &img, n * 3)) }
}

pub(crate) fn clip_plane(cx: &mut Cx<'_>, rgb: &Buf, n: usize) -> Buf {
    one(cx, "p_clip", n, &[], rgb, n)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use li_raster::{GrayFrame, RgbFrame};
    use lightcraft_pipeline::{RenderRequest, primary};
    #[test]
    fn native_toneeq_eigf_matches_cpu_float_words() {
        let gpu_device = crate::test_device().unwrap_or_else(device);
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let (w, h) = (71, 47);
        let rgb = RgbFrame::from_fn(w, h, |x, y| {
            let v = 0.0003 * 1.02f32.powf(x as f32 * 320.0 / w as f32) * (1.0 + 0.06 * (y as f32 * 0.7).sin());
            [v, v * 0.7, v * 0.4]
        });
        let mut cx = Cx::new(g);
        let lin = g.upload(crate::render::rgb_words(&rgb));
        for (sigma, eps, gain, slope) in [(0.5, 1.4, 0.25, 0.5), (20.125, 0.0875, 4.0, 2.0), (1.7, 0.35, 1.0, 1.0)] {
            let lum = g.buffer(w * h);
            crate::render::map(&mut cx, "toneeq_lum", w * h, &[f(gain), f(slope)], [Some(&lin), None, None], &lum);
            let cpu_lum = rgb.map(|c| {
                let n = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt() * gain;
                ((n - 0.0625) * slope + 0.0625).max(2f32.powi(-16))
            });
            let actual: Vec<f32> = cx.read(&lum, w * h);
            assert_eq!(actual.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), cpu_lum.data.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
            let out = toneeq_eigf(&mut cx, &lin, &lum, w, h, sigma, eps, gain, slope);
            let mut p = lightcraft_pipeline::eigf::Params::new(sigma, eps);
            p.quantization = 1.0;
            p.geometric = true;
            let expected = lightcraft_pipeline::eigf::filter(&cpu_lum, p);
            let actual: Vec<f32> = cx.read(&out, w * h);
            for (i, (p, q)) in expected.data.iter().zip(&actual).enumerate() {
                assert_eq!(p.to_bits(), q.to_bits(), "sigma={sigma}, pixel ({}, {}): CPU={p:e}, GPU={q:e}", i % w, i / w);
            }
        }
    }

    #[test]
    fn native_toneeq_rounding_preserves_bin_boundaries() {
        // A rounded product followed by subtraction lands exactly at -5 EV.
        // Its FMA is four floats lower and selects the -6 EV guidance bin.
        let x = f32::from_bits(1.03125f32.to_bits() + 2);
        let y = f32::from_bits(1.0f32.to_bits() - 4);
        let separate = x * y - 1.0;
        let fused = x.mul_add(y, -1.0);
        assert_eq!(separate, 0.03125);
        assert_ne!(separate.log2().floor(), fused.log2().floor());
        let gpu_device = crate::test_device().unwrap_or_else(device);
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let mut triples = vec![[x, y, -1.0], [0.0, -0.0, 0.0], [-0.0, -0.0, -0.0], [1.0, -1.0, 0.0]];
        for bits in [1, 2, 3, 0x007fffff, 0x00800000, 0x00800001, 0x7f7fffff] {
            let v = f32::from_bits(bits);
            triples.extend([[v, 0.5, 0.0], [-v, 2.0, 0.0], [v, -v, 0.0]]);
        }
        // Cancellation, both signs and widely separated exponents. Products
        // stay normal so the driver's permitted subnormal flush is irrelevant.
        for ev in -30..=30 {
            let v = 2f32.powi(ev);
            for offset in -8..=8 {
                let u = f32::from_bits((v.to_bits() as i64 + offset) as u32);
                triples.extend([[v, -u, 0.0625], [-v, u, -0.0625], [u, 0.5, -v * 0.5]]);
            }
        }
        let mut seed = 17u32;
        for _ in 0..8192 {
            triples.push(std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let exponent = 97 + ((seed >> 23) % 61);
                f32::from_bits((seed & 0x807fffff) | (exponent << 23))
            }));
        }
        // Exercise gradual underflow, overflow, and large exponent differences.
        for _ in 0..4096 {
            triples.push(std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let exponent = (seed >> 23) % 255;
                f32::from_bits((seed & 0x807fffff) | (exponent << 23))
            }));
        }
        let mut cx = Cx::new(g);
        let input = g.upload(triples.as_flattened());
        let out = g.buffer(triples.len() * 5);
        cx.run("teq_round_probe", &[triples.len() as u32], &[Some(&input), Some(&out)], groups1(triples.len()));
        let actual: Vec<f32> = cx.read(&out, triples.len() * 5);
        for ([x, y, z], q) in triples.iter().zip(actual.as_chunks::<5>().0) {
            let expected = [x + y, x * y + z, x * y, if *y == 0.0 { 0.0 } else { x / y }, x.abs().sqrt()];
            assert_eq!(q.map(f32::to_bits), expected.map(f32::to_bits), "operands {x:?} {y:?} {z:?}");
        }
    }

    #[test]
    fn native_power_bin_boundaries_match_cpu_rounded_log() {
        let gpu_device = crate::test_device().unwrap_or_else(device);
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let mut cx = Cx::new(g);
        let values: Vec<_> = (-16..=4)
            .flat_map(|ev| {
                let bits = 2f32.powi(ev).to_bits();
                (bits - 64..=bits + 64).map(f32::from_bits)
            })
            .collect();
        let input = g.upload(&values);
        let out = one(&mut cx, "p_quant", values.len(), &quantization_words(1.0), &input, values.len());
        let actual: Vec<f32> = cx.read(&out, values.len());
        for (v, q) in values.into_iter().zip(actual) {
            let expected = v.log2().floor().exp2().clamp(2f32.powi(-14), 4.0);
            assert_eq!(q.to_bits(), expected.to_bits(), "input {v:?} bits {:08x}, CPU log {}", v.to_bits(), v.log2());
        }
    }
    pub(crate) fn device() -> crate::TestGpu {
        let lock = crate::TEST_INIT_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match crate::ctx::Gpu::numerical_test_device() {
            Ok(g) => crate::TestGpu { gpu: std::sync::Arc::new(g), _lock: lock },
            Err(e) => panic!("real GPU required: no numerical-test adapter ({e})"),
        }
    }
    fn error(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0., f32::max)
    }
    #[test]
    fn native_filter_and_pyramid_numerics() {
        let gpu_device = device();
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let mut cx = Cx::new(g);
        let (w, h) = (37, 29);
        let p = GrayFrame::from_fn(w, h, |x, y| {
            0.002 + 0.013 * x as f32 + 0.0007 * y as f32 + if x > 18 { 0.7 } else { 0. } + 0.002 * (x as f32 * 0.7 + y as f32 * 0.3).sin()
        });
        let b = g.upload(&p.data.iter().copied().map(f).collect::<Vec<_>>());
        for sigma in [0.2, 1.7, 6.3] {
            let out = deriche(&mut cx, &b, w, h, 1, sigma, None, f32::MAX);
            let out: Vec<f32> = cx.read(&out, w * h);
            let cpu = lightcraft_pipeline::eigf::mean(&p.data, w, h, 1, sigma);
            assert!(error(&out, &cpu) < 3e-6, "Deriche {sigma}: {}", error(&out, &cpu));
        }
        for quant in [0., 0.5] {
            let out = eigf(&mut cx, &b, w, h, 6.3, 0.08, 3, quant);
            let out: Vec<f32> = cx.read(&out, w * h);
            let mut par = lightcraft_pipeline::eigf::Params::new(6.3, 0.08);
            par.iterations = 3;
            par.quantization = quant;
            let cpu = lightcraft_pipeline::eigf::filter(&p, par);
            assert!(error(&out, &cpu.data) < 3e-6, "EIGF {quant}: {}", error(&out, &cpu.data));
        }
        let log = p.map(|v| (v / 0.18).log2());
        let lb = Arc::new(g.upload(&log.data.iter().copied().map(f).collect::<Vec<_>>()));
        let sl = [-1., 1.];
        let out = li_tone(&mut cx, &lb, w, h, sl, &mut Cache::default(), 0, "test");
        let out: Vec<f32> = cx.read(&out, w * h);
        let cpu = primary::li_tone(&log, sl[0], sl[1]);
        assert!(error(&out, &cpu.data) < 3e-5, "LI Tone {}", error(&out, &cpu.data));
        let mut cache = Cache::default();
        let first = li_tone(&mut cx, &lb, w, h, sl, &mut cache, 0, "drag");
        drop(first);
        let before = cx.primary_dispatches();
        let second = li_tone(&mut cx, &lb, w, h, [-0.3, 0.4], &mut cache, 0, "drag");
        assert_eq!(cx.primary_dispatches() - before, 1, "a cached LI Tone drag only combines its two response fields");
        let second: Vec<f32> = cx.read(&second, w * h);
        let cpu = primary::li_tone(&log, -0.3, 0.4);
        assert!(error(&second, &cpu.data) < 3e-5);
        let uv: Vec<f32> = (0..w * h)
            .flat_map(|i| [0.03 * (0.13 * (i % w) as f32).sin() + if i % w > 18 { 0.01 } else { 0. }, 0.04 * (0.17 * (i / w) as f32).cos()])
            .collect();
        let ub = g.upload(&uv.iter().copied().map(f).collect::<Vec<_>>());
        let out = uv_guided_cached(&mut cx, &ub, &ub, w, h, 7.3, 1e-5, false, &mut Cache::default(), 0, "test");
        let out: Vec<f32> = cx.read(&out, w * h * 2);
        let cpu = lightcraft_pipeline::colorequal::guided_uv(&uv, &uv, w, h, 7.3, 1e-5, false);
        assert!(error(&out, &cpu) < 5e-6, "UV guided {}", error(&out, &cpu));
    }
    #[test]
    fn native_equalizer_matches_cpu_at_full_size() {
        let gpu_device = device();
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let mut cx = Cx::new(g);
        // full-size pixels (a 6000 px long edge): the hue reference spans a 5x5 box
        let (w, h, ppl) = (64, 48, 6000.);
        let img = RgbFrame::from_fn(w, h, |x, y| {
            let n = |k: u32| 1. + 0.12 * (((x * 7 + y * 13) as u32 ^ k.wrapping_mul(2_654_435_761)) % 97) as f32 / 48.5 - 0.12;
            if x < w / 2 {
                [0.18 * n(1), 0.18 * n(2), 0.18 * n(3)]
            } else {
                [0.05 + 0.4 * y as f32 / h as f32, 0.12, 0.3 - 0.25 * (x - w / 2) as f32 / w as f32]
            }
        });
        let buf = g.upload(img.data.as_flattened());
        let mut s = DevelopSettings::default();
        s.mixer.orange.hue = 30.;
        s.mixer.blue.sat = -60.;
        s.mixer.orange.lum = 20.;
        s.mixer.purple.lum = -40.;
        for bw in [false, true] {
            if bw {
                s.treatment = lightcraft_develop::Treatment::Bw;
                s.bw_mix.blue = 60.;
            }
            let out = equalizer(&mut cx, &buf, &s, w, h, ppl, &mut Cache::default(), 0, "test");
            let out: Vec<f32> = cx.read(&out, w * h * 3);
            let mut cpu = img.clone();
            lightcraft_pipeline::colorequal::apply(&mut cpu, &s, ppl);
            let e = error(&out, cpu.data.as_flattened());
            assert!(e < 1e-4, "B&W {bw}: {e}");
        }
    }
    #[test]
    fn native_primary_render_matches_cpu() {
        let gpu_device = device();
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let src = Arc::new(RgbFrame::from_fn(53, 37, |x, y| {
            let t = (x as f32 / 52. * 8. - 6.).exp2();
            [t * (1. + 0.1 * (y as f32).sin()), t * 0.6, t * 0.3]
        }));
        let info = SourceInfo::default();
        let req = RenderRequest::fit(53, 37);
        let stages = crate::render::GpuStages::default();
        let mut cases = vec![("default", DevelopSettings::default())];
        let mut s = DevelopSettings::default();
        s.light.highlights = -70.;
        s.light.shadows = 50.;
        cases.push(("tone", s));
        for mode in [ClarityMode::Natural, ClarityMode::Punch, ClarityMode::Neutral] {
            let mut s = DevelopSettings::default();
            s.effects.clarity = 50.;
            s.effects.texture = -30.;
            s.effects.structure = 40.;
            s.effects.clarity_mode = mode;
            cases.push(("detail", s));
        }
        let mut s = DevelopSettings::default();
        s.color.vibrance = 70.;
        s.color.saturation = 40.;
        s.grading.shadows = lightcraft_develop::Wheel { hue: 210., sat: 30., lum: 15. };
        cases.push(("balance", s));
        let mut s = DevelopSettings::default();
        s.mixer.orange.hue = 30.;
        s.mixer.blue.sat = -60.;
        s.mixer.orange.lum = 20.;
        cases.push(("equalizer", s.clone()));
        s.treatment = lightcraft_develop::Treatment::Bw;
        cases.push(("BW", s));
        let mut s = DevelopSettings::default();
        s.skin_tone.reference = Some([0.5, 0.13, 45.]);
        s.skin_tone.uniformity = 80.;
        s.skin_tone.lightness = 25.;
        cases.push(("skin", s));
        for (name, s) in &cases {
            let cpu = lightcraft_pipeline::render(&src, &info, s, &req);
            let Some(out) = crate::render::render(g, &src, &info, s, &req, Some(&stages), None) else { panic!("native render {name}") };
            let differences: Vec<_> =
                out.image.data.iter().zip(&cpu.image.data).flat_map(|(a, b)| (0..3).map(move |c| a[c].abs_diff(b[c]) as f32)).collect();
            let max = differences.iter().copied().fold(0., f32::max);
            let mean = differences.iter().sum::<f32>() / differences.len() as f32;
            eprintln!("{name}: max {max}, mean {mean}");
            if *name == "default" {
                assert_eq!(stages.primary_dispatches(), 0);
            }
            assert!(max <= 3. && mean < 0.5, "{name}: max {max}, mean {mean}");
        }
    }
    #[test]
    fn native_capture_lens_and_primary_caches_match_cpu() {
        use lightcraft_pipeline::lensdb::{Distortion, LensCorrection, Tca};
        let gpu_device = device();
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let errors = crate::ctx::ErrorScopes::push(g);
        let src = Arc::new(lightcraft_scenes::demo_library()[2].render(137, 89));
        let info = SourceInfo {
            raw: true,
            capture_radius: Some(0.8),
            lens_db: Some(LensCorrection {
                distortion: Distortion::Poly3 { k1: -0.2 },
                tca: Tca::Linear { kr: 1.01, kb: 0.99 },
                vignetting: Some([-0.3, 0.05, 0.]),
                diag_norm: 2.,
                center: [0.1, -0.15],
            }),
            ..Default::default()
        };
        let mut s = DevelopSettings::default();
        s.raw.capture.enabled = true;
        s.raw.capture.radius = 0.8;
        s.raw.capture.threshold = 25.;
        s.raw.capture.iterations = 2.;
        s.lens_db.enabled = true;
        s.optics.lens_profile = true;
        s.light.highlights = -60.;
        s.light.shadows = 35.;
        s.effects.clarity = 20.;
        s.effects.texture = 15.;
        s.effects.structure = 25.;
        s.color.vibrance = 20.;
        s.mixer.orange.lum = 10.;
        let mut req = RenderRequest::fit(137, 89);
        let cache = crate::render::GpuStages::default();
        for step in 0..8 {
            match step {
                1 => s.light.highlights = -40.,
                2 => s.raw.capture.radius = 1.2,
                3 => s.lens_db.distortion = 200.,
                4 => req = RenderRequest::fit(73, 59),
                5 => s.raw.capture.enabled = false,
                6 => s.raw.capture.enabled = true,
                7 => s.red_eye.push(lightcraft_develop::RedEye {
                    center: lightcraft_geom::Point::new(0.55, 0.48),
                    rx: 0.1,
                    ry: 0.1,
                    ..Default::default()
                }),
                _ => {}
            }
            let cached = check_render(g, &src, &info, &s, &req, &cache);
            let fresh = check_render(g, &src, &info, &s, &req, &crate::render::GpuStages::default());
            assert_eq!(cached, fresh, "capture/lens/primary cache edit {step}");
        }
        assert!(errors.pop().is_none());
        assert!(!crate::ctx::failed());
    }

    fn check_render(
        g: &crate::ctx::Gpu,
        src: &Arc<RgbFrame>,
        info: &SourceInfo,
        s: &DevelopSettings,
        req: &RenderRequest,
        cache: &crate::render::GpuStages,
    ) -> li_raster::Rgba8 {
        let cpu = lightcraft_pipeline::render(src, info, s, req);
        let out = crate::render::render(g, src, info, s, req, Some(cache), None).expect("native render");
        let mut max = 0u8;
        let mut sum = 0usize;
        for (a, b) in out.image.data.iter().zip(&cpu.image.data) {
            for c in 0..3 {
                let d = a[c].abs_diff(b[c]);
                max = max.max(d);
                sum += d as usize;
            }
        }
        let mean = sum as f32 / (cpu.image.len() * 3) as f32;
        assert!(max <= 3 && mean < 0.5, "{}x{}: max {max}, mean {mean}", req.max_w, req.max_h);
        out.image
    }
    #[test]
    fn native_preview_clipping_layers_and_cache_edits() {
        use lightcraft_develop::{Effects, LayerTools, Mask, MaskComponent, MaskOp, MaskShape};
        use lightcraft_geom::Point;
        let gpu_device = device();
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let src = Arc::new(RgbFrame::from_fn(311, 207, |x, y| {
            let l = (x as f32 / 310. * 10. - 7.).exp2();
            [l, l * (0.6 + 0.1 * (y as f32 * 0.3).cos()), l * 0.3]
        }));
        let info = SourceInfo {
            raw: true,
            raw_clip_level: Some(0.99),
            clip_confidence: Some(Arc::new(lightcraft_pipeline::ClipConfidence {
                width: 31,
                height: 21,
                data: (0..31 * 21).map(|i| if i % 31 > 26 { 1. } else { 0. }).collect(),
            })),
            ..Default::default()
        };
        let req = RenderRequest::fit(193, 127);
        let stages = crate::render::GpuStages::default();
        let mut s = DevelopSettings::default();
        s.light.exposure = 0.3;
        s.light.highlights = -80.;
        s.light.shadows = 65.;
        s.light.whites = 40.;
        s.light.blacks = -20.;
        s.effects.clarity = 35.;
        check_render(g, &src, &info, &s, &req, &stages);
        let map = lightcraft_pipeline::tone2::tone_map(&s, &info, s.light.contrast, 0., 0.);
        let c = src.get(150, 100).map(|v| v * (s.light.exposure as f32).exp2());
        let lab = li_color::perceptual::oklab_from_2020(lightcraft_pipeline::tone2::tone_px(&map, &map.method(), c));
        s.masks.push(Mask {
            refine: 40.,
            opacity: 65.,
            adjust: lightcraft_develop::LocalAdjustments { temp: 15., tint: -20., amount: 150., ..Default::default() },
            components: vec![MaskComponent {
                enabled: true,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Linear { start: Point::new(0., 0.), end: Point::new(1., 0.) },
            }],
            tools: LayerTools {
                effects: Some(Effects { clarity: -20., structure: 50., ..Default::default() }),
                color: Some(lightcraft_develop::ColorAdj { vibrance: 30., ..Default::default() }),
                ..Default::default()
            },
            ..Default::default()
        });
        s.masks.push(Mask {
            tools: LayerTools { effects: Some(Effects { texture: 35., ..Default::default() }), ..Default::default() },
            components: s.masks[0].components.clone(),
            ..Default::default()
        });
        s.masks[0].components.push(MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Intersect,
            invert: false,
            shape: MaskShape::ColorRange { samples: vec![lab.map(f64::from)], refine: 80. },
        });
        for edit in 0..4 {
            s.light.contrast = edit as f64 * 15.;
            s.light.whites = 40. - edit as f64 * 25.;
            s.masks[0].invert = edit % 2 == 0;
            s.masks[0].refine = edit as f64 * 20.;
            s.light.highlights = -20. - edit as f64 * 20.;
            let warm = check_render(g, &src, &info, &s, &req, &stages);
            let fresh = check_render(g, &src, &info, &s, &req, &crate::render::GpuStages::default());
            assert_eq!(warm, fresh);
        }
    }
    #[test]
    fn native_skin_changes_skin_and_zero_controls_dispatch_nothing() {
        let gpu_device = device();
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let lw = ucs::y_to_l_star(1.);
        let src = Arc::new(RgbFrame::from_fn(91, 65, |x, y| {
            let j = [
                0.5 + 0.02 * (y as f32 * 0.07).sin(),
                0.045 + 0.008 * (x as f32 * 0.1).sin() + 0.0005 * (x as f32 * 1.8).sin(),
                0.55 + 0.1 * (x as f32 * 0.03).cos(),
            ];
            ucs::mul(&ucs::mats().xyz_to_rgb, ucs::xyy_to_xyz(ucs::jch_to_xyy(j, lw)))
        }));
        let info = SourceInfo::default();
        let req = RenderRequest::fit(91, 65);
        let stages = crate::render::GpuStages::default();
        let mut s = DevelopSettings::default();
        s.skin_tone.reference = Some([0.5, 0.045, 0.55f64.to_degrees()]);
        s.skin_tone.uniformity = 80.;
        s.skin_tone.lightness = 40.;
        let edited = check_render(g, &src, &info, &s, &req, &stages);
        assert!(stages.primary_dispatches() > 0);
        s.skin_tone.uniformity = 0.;
        s.skin_tone.lightness = 0.;
        s.effects.clarity_mode = ClarityMode::Punch;
        s.grading.shadows.hue = 200.;
        let identity = check_render(g, &src, &info, &s, &req, &stages);
        assert_ne!(edited, identity);
        assert_eq!(stages.primary_dispatches(), 0);
        let finish_only: [fn(&mut DevelopSettings, f64); 2] = [|s, v| s.light.whites = v, |s, v| s.light.blacks = v];
        for set in finish_only {
            set(&mut s, 60.);
            assert_ne!(check_render(g, &src, &info, &s, &req, &stages), identity);
            assert_eq!(stages.primary_dispatches(), 0, "Whites and Blacks reshape the finish tone map");
            set(&mut s, 0.);
        }
        let setters: [fn(&mut DevelopSettings, f64); 11] = [
            |s, v| s.light.highlights = v,
            |s, v| s.light.shadows = v,
            |s, v| s.effects.clarity = v,
            |s, v| s.effects.texture = v,
            |s, v| s.effects.structure = v,
            |s, v| s.color.vibrance = v,
            |s, v| s.color.saturation = v,
            |s, v| s.mixer.orange.hue = v,
            |s, v| s.grading.shadows.sat = v,
            |s, v| s.skin_tone.uniformity = v,
            |s, v| s.skin_tone.lightness = v,
        ];
        for set in setters {
            set(&mut s, 20.);
            check_render(g, &src, &info, &s, &req, &stages);
            assert!(stages.primary_dispatches() > 0);
            set(&mut s, 0.);
            assert_eq!(check_render(g, &src, &info, &s, &req, &stages), identity);
            assert_eq!(stages.primary_dispatches(), 0);
        }
    }
    #[test]
    fn native_colour_and_skin_fit_four_channel_bindings() {
        let gpu_device = device();
        let g = &*gpu_device;
        let _scope = crate::ctx::RenderScope::new(g);
        let _limit = crate::ctx::LimitOverride::new(100_000);
        let src = Arc::new(RgbFrame::from_fn(91, 65, |x, y| [0.12 + x as f32 * 0.001, 0.07 + y as f32 * 0.001, 0.04]));
        let mut s = DevelopSettings::default();
        s.mixer.orange.hue = 35.;
        s.mixer.orange.lum = 20.;
        s.skin_tone.reference = Some([0.5, 0.045, 32.]);
        s.skin_tone.uniformity = 70.;
        check_render(g, &src, &SourceInfo::default(), &s, &RenderRequest::fit(91, 65), &crate::render::GpuStages::default());
        assert!(crate::ctx::take_failure().is_none(), "primary intermediates must fit the four-channel binding limit");
    }
}
