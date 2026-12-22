// A layer selects a packed FinishParams block. The ordinary render reads P directly.
var<private> parameter_offset:u32;
var<private> layer_sharp1:u32;
var<private> layer_sharp2:u32;
fn fu(i:u32)->u32 {if(parameter_offset==0u){return P[i];}return bitcast<u32>(aux[parameter_offset+i]);}
fn ff(i:u32)->f32 {return bitcast<f32>(fu(i));}
fn descriptor(layer:u32,field:u32)->u32 {return bitcast<u32>(aux[P[F_LAYER_OFF]+layer*6u+field]);}
fn mask_alpha(m:u32,i:u32)->f32 {
    let k=P[F_ALPHA_OFF]+2u*m; let offset=bitcast<u32>(aux[k]);
    if(offset==0xffffffffu){return aux[k+1u];} return masks[offset+i];
}
fn alpha_at(layer:u32,i:u32)->f32 {return mask_alpha(descriptor(layer,0u),i);}
fn layer_context(layer:u32){parameter_offset=descriptor(layer,1u);layer_sharp1=descriptor(layer,4u);layer_sharp2=descriptor(layer,5u);}
fn clear_context(){parameter_offset=0u;layer_sharp1=0u;layer_sharp2=0u;}
// The per-pixel stage: a straight port of `lightcraft_pipeline::finish` (keep in step with it).
// Bindings: img (rgb, pre-exposure), log_l, base, clar, tex, dark, masks (NMASK planes, then the
// blurred chromaticity when HAS_CHROMA), aux
// (tone LUT | chroma curve | sRGB LUT | curve LUTs | mask terms), out (packed RGBA8).

fn tone_apply(y: f32) -> f32 {
    if (y <= 0.0) {
        return 0.0;
    }
    let ev = log2(y / GREY);
    let f = clamp((ev - TONE_MIN_EV) / (TONE_MAX_EV - TONE_MIN_EV), 0.0, 1.0) * f32(TONE_N - 1u);
    let i = min(u32(f), TONE_N - 2u);
    let t = f - f32(i);
    let v = aux[fu(F_TONE_OFF)+i] + (aux[fu(F_TONE_OFF)+i + 1u] - aux[fu(F_TONE_OFF)+i]) * t;
    if (ev < TONE_MIN_EV) {
        return v * (y / (GREY * TONE_MIN_GAIN));
    }
    return min(v, 1.0);
}

// The camera chroma curve follows the tone LUT in `aux` (`ToneMap::chroma_scale`).
fn chroma_scale(o: f32) -> f32 {
    let f = clamp(o, 0.0, 1.0) * f32(CHROMA_N - 1u);
    let i = min(u32(f), CHROMA_N - 2u);
    let t = f - f32(i);
    let a = aux[fu(F_TONE_OFF)+TONE_N + i];
    let b = aux[fu(F_TONE_OFF)+TONE_N + i + 1u];
    if (a == b) {
        return a;
    }
    return a + (b - a) * t;
}

// `tone::chroma_envelope`: bounds from each node, and from where q' = rise on a rising interval.
fn chroma_envelope(fit: f32, x: f32, rise: f32, fall: f32) -> f32 {
    let white = f32(CHROMA_N - 1u);
    var q = fit;
    var prev = 0.0;
    for (var j = 0u; j < CHROMA_N; j++) {
        let t = f32(j);
        let k = aux[fu(F_TONE_OFF)+TONE_N + j];
        if (x > t) {
            q = min(q, max(t * k + (x - t) * rise, x * k));
        } else if (t < white) {
            q = min(q, max(t * k + (t - x) * fall, (white - x) * (t * k) / (white - t)));
        }
        let delta = k - prev;
        if (j > 0u && delta > 0.0 && x > t - 1.0) {
            let u = (k + t * delta - rise) / (2.0 * delta);
            if (u > 0.0 && u < 1.0 && x >= t - u) {
                q = min(q, (t - u) * (k - u * delta) + (x - (t - u)) * rise);
            }
        }
        prev = k;
    }
    return q;
}

// `ToneMap::chroma_scale_on`: the camera chroma scale held back along the colour.
fn chroma_scale_on(d: vec3<f32>, o: f32) -> f32 {
    let k = chroma_scale(o);
    if (o <= 0.0) {
        return k;
    }
    let s = mul3(GAMUT_TO_SRGB, d / o - vec3<f32>(1.0));
    let rise = 1.0 / max(-min(s.x, min(s.y, s.z)), 1e-9);
    let fall = 1.0 / max(max(s.x, max(s.y, s.z)), 1e-9);
    if (rise >= ff(F_CHROMA_NEED) && fall >= ff(F_CHROMA_NEED + 1u)) {
        return k;
    }
    let x = o * f32(CHROMA_N - 1u);
    return chroma_envelope(x * k, x, rise, fall) / x;
}

// Desaturate `r` towards its luminance until every channel is in 0..1 (`finish::gamut_map`).
fn gamut(r: vec3<f32>, weights: vec3<f32>) -> vec3<f32> {
    let yy = clamp(dot(weights, r), 0.0, 1.0);
    var t = 1.0;
    for (var i=0u; i<3u; i++) {
        if (r[i] < 0.0) { t = min(t, yy/max(yy-r[i],1e-9)); }
        else if (r[i] > 1.0) { t = min(t, (1.0-yy)/max(r[i]-yy,1e-9)); }
    }
    if (t < 1.0) { return yy+(r-yy)*t; }
    return r;
}

// AgX with its Punchy look (`lightcraft_pipeline::agx`, ported from Greycard's
// `viewport.wgsl`; `agx_shadows` is OpenColorIO's, under the BSD-3-Clause notice `agx.rs`
// carries). The AGX_ constants are `agx::punchy()`'s.
fn agx_mat(m: array<vec3<f32>, 3>, c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(m[0], c), dot(m[1], c), dot(m[2], c));
}

// `agx::compensate_low_side`
fn agx_compensate(c: vec3<f32>) -> vec3<f32> {
    let lo = min(min(c.x, c.y), c.z);
    if (lo >= 0.0) { return c; }
    let hi = max(max(c.x, c.y), c.z);
    let opponent = vec3<f32>(hi) - c;
    let y = max(max(opponent.x, opponent.y), opponent.z) - dot(AGX_LUMA, opponent) + dot(AGX_LUMA, c);
    let offset = c - vec3<f32>(lo);
    let hi2 = max(max(offset.x, offset.y), offset.z);
    let opponent2 = vec3<f32>(hi2) - offset;
    let y_new = max(max(opponent2.x, opponent2.y), opponent2.z) - dot(AGX_LUMA, opponent2) + dot(AGX_LUMA, offset);
    return offset * select(1.0, y / y_new, y_new > y && y_new > 1e-6);
}

// HSV's hue in turns, saturation and value (`agx::hsv`).
fn agx_hsv(c: vec3<f32>) -> vec3<f32> {
    let hi = max(max(c.x, c.y), c.z);
    let d = hi - min(min(c.x, c.y), c.z);
    if (d <= 0.0) { return vec3<f32>(0.0, 0.0, hi); }
    var h = 4.0 + (c.x - c.y) / d;
    if (hi == c.x) {
        h = (c.y - c.z) / d;
    } else if (hi == c.y) {
        h = 2.0 + (c.z - c.x) / d;
    }
    h = h / 6.0;
    return vec3<f32>(h - floor(h), select(d / hi, 0.0, hi == 0.0), hi);
}

fn agx_hsv_to_rgb(h: f32, s: f32, v: f32) -> vec3<f32> {
    let h6 = h * 6.0;
    let f = h6 - floor(h6);
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    switch (((i32(floor(h6)) % 6) + 6) % 6) {
        case 0: { return vec3<f32>(v, t, p); }
        case 1: { return vec3<f32>(q, v, p); }
        case 2: { return vec3<f32>(p, v, t); }
        case 3: { return vec3<f32>(p, q, v); }
        case 4: { return vec3<f32>(t, p, v); }
        default: { return vec3<f32>(v, p, q); }
    }
}

// `agx::lerp_hue`
fn agx_lerp_hue(h1: f32, h2: f32, t: f32) -> f32 {
    var d = h2 - h1;
    if (d > 0.5) { d = d - 1.0; } else if (d < -0.5) { d = d + 1.0; }
    let h = h1 + t * d;
    return h - floor(h);
}

// `agx::Shadows::at`, its midpoint `y1` and slope `m0` given.
fn agx_shadows(t: f32, y1: f32, m0: f32) -> f32 {
    let x0 = AGX_SHADOWS_X.x;
    let x1 = AGX_SHADOWS_X.y;
    let x2 = AGX_SHADOWS_X.z;
    if (t < x0) { return x0 + (t - x0) * m0; }
    if (t > x2) { return t; }
    if (t < x1) {
        let tl = (t - x0) / (x1 - x0);
        return x0 * (1.0 - tl * tl) + y1 * tl * tl + m0 * (1.0 - tl) * tl * (x1 - x0);
    }
    let tr = (t - x1) / (x2 - x1);
    return y1 * (1.0 - tr) * (1.0 - tr) + x2 * (2.0 - tr) * tr + (tr - 1.0) * tr * (x2 - x1);
}

// `agx::Curve::at` per channel; both powers are 1.5, `t^1.5` as `t * sqrt(t)` as on the CPU.
fn agx_curve(x: vec3<f32>) -> vec3<f32> {
    let run = AGX_SLOPE * (x - vec3<f32>(AGX_PIVOT_X));
    let tt = max(run / AGX_TOE_SCALE, vec3<f32>(0.0));
    let ts = max(run / AGX_SHOULDER_SCALE, vec3<f32>(0.0));
    let toe = AGX_TOE_SCALE * tt / pow(1.0 + tt * sqrt(tt), vec3<f32>(1.0 / AGX_TOE_POWER)) + AGX_PIVOT_Y;
    let shoulder = AGX_SHOULDER_SCALE * ts / pow(1.0 + ts * sqrt(ts), vec3<f32>(1.0 / AGX_SHOULDER_POWER)) + AGX_PIVOT_Y;
    return max(select(shoulder, toe, x < vec3<f32>(AGX_PIVOT_X)), vec3<f32>(0.0));
}

// `Agx::form_inset`
fn agx_form_inset(inset: vec3<f32>, l: vec3<f32>) -> vec3<f32> {
    let before = agx_hsv(inset);
    let lin = pow(agx_curve(max((l - AGX_LOG_MIN) / AGX_LOG_RANGE, vec3<f32>(0.0))), vec3<f32>(AGX_GAMMA));
    let after = agx_hsv(lin);
    let mixed = agx_hsv_to_rgb(agx_lerp_hue(before.x, after.x, AGX_HUE_KEPT), after.y, after.z);
    return clamp(agx_mat(AGX_OUTSET, mixed), vec3<f32>(0.0), vec3<f32>(1.0));
}

// `Agx::apply`: the gain, the look in the inset space's log, then the formation, the short way
// when the graded colour has nothing under zero outside the inset space.
fn agx_apply(scene: vec3<f32>) -> vec3<f32> {
    let bits = bitcast<vec3<u32>>(scene) & vec3<u32>(0x7fffffffu);
    if (any(bits >= vec3<u32>(0x7f800000u)) || any(scene >= vec3<f32>(AGX_WHITE_PAST))) {
        return vec3<f32>(1.0);
    }
    let inset0 = agx_mat(AGX_INSET, agx_compensate(scene * AGX_GAIN));
    var x = (log2(max(inset0, vec3<f32>(1e-30))) - AGX_LOOK_LOG_MIN) / AGX_LOOK_LOG_RANGE;
    for (var k = 0u; k < 3u; k++) {
        x[k] = agx_shadows(agx_shadows(x[k], AGX_SHADOWS_Y1, AGX_SHADOWS_M0), AGX_MASTER_Y1, AGX_MASTER_M0);
    }
    let l = pow(max(x, vec3<f32>(0.0)), vec3<f32>(AGX_LOOK_POWER)) * AGX_LOOK_LOG_RANGE + AGX_LOOK_LOG_MIN;
    let inset = exp2(l);
    let back = agx_mat(AGX_UNINSET, inset);
    if (all(back >= vec3<f32>(0.0))) {
        return agx_form_inset(inset, l);
    }
    let again = agx_mat(AGX_INSET, agx_compensate(back));
    return agx_form_inset(again, log2(max(again, vec3<f32>(1e-30))));
}

// `tone2::tone_px_working` under AgX: the colour scaled to the table's reshaped luminance
// (`tone2::decode_scene`), then AgX.
fn tone_agx(c: vec3<f32>) -> vec3<f32> {
    let y = lum2020(c);
    if (y > 0.0) {
        let v = tone_apply(y);
        return agx_apply(c * (v / (1.0 - v) / y));
    }
    return agx_apply(c);
}

// Unified tone (`tone2::tone_px`): darktable sigmoid's per-channel curve with its hue and
// energy preservation, then a camera curve's chroma scale; or AgX.
fn tone_v2(c0: vec3<f32>) -> vec3<f32> {
    if (fu(F_MODE) == 2u) { return c0; }
    // AgX's output is inside the cube, so the display's containment is the identity on it
    if (fu(F_TONE_AGX) != 0u) { return tone_agx(c0); }
    // `scene_gamut_knee`, then `desaturate_negative`
    var ck = c0;
    if (fu(F_TONE_SCENE_COMPRESSION) != 0u) {
        ck = gamut_scene(c0, SCENE_GAMUT_KNEE, SCENE_GAMUT_LIMIT);
    }
    let avg = max((ck.x + ck.y + ck.z) / 3.0, 0.0);
    let mn = min(ck.x, min(ck.y, ck.z));
    var f = 1.0;
    if (mn < 0.0) {
        f = -avg / (mn - avg);
    }
    var pix = array<f32, 3>(avg + f * (ck.x - avg), avg + f * (ck.y - avg), avg + f * (ck.z - avg));
    if (fu(F_TONE_LUM) != 0u) {
        let c = vec3<f32>(pix[0],pix[1],pix[2]);
        let yy = lum2020(c);
        if (yy <= 0.0) { return vec3<f32>(0.0); }
        let o = tone_apply(yy);
        let per=vec3<f32>(tone_apply(c.x),tone_apply(c.y),tone_apply(c.z));
        let py=max(lum2020(per),1e-9);
        let hue=ff(F_TONE_HUE);
        let q=hue*c*o/yy+(1.0-hue)*per*o/py;
        let k=chroma_scale_on(q,o);
        if(fu(F_MODE)==1u){return o+(q-o)*k;}
        return gamut(o+(q-o)*k,vec3<f32>(0.2627,0.6780,0.0593));
    }
    var per = array<f32, 3>(tone_apply(pix[0]), tone_apply(pix[1]), tone_apply(pix[2]));
    // `channel_order`
    var lo = 2u;
    var mid = 1u;
    var hi = 0u;
    if (pix[0] >= pix[1]) {
        if (pix[1] > pix[2]) {
            lo = 2u; mid = 1u; hi = 0u;
        } else if (pix[2] > pix[0]) {
            lo = 1u; mid = 0u; hi = 2u;
        } else if (pix[2] > pix[1]) {
            lo = 1u; mid = 2u; hi = 0u;
        } else {
            lo = 2u; mid = 1u; hi = 0u;
        }
    } else if (pix[0] >= pix[2]) {
        lo = 2u; mid = 0u; hi = 1u;
    } else if (pix[2] > pix[1]) {
        lo = 0u; mid = 1u; hi = 2u;
    } else {
        lo = 0u; mid = 2u; hi = 1u;
    }
    // `preserve_hue_and_energy`
    let hue = ff(F_TONE_HUE);
    let chroma = pix[hi] - pix[lo];
    var midscale = 0.0;
    if (chroma != 0.0) {
        midscale = (pix[mid] - pix[lo]) / chroma;
    }
    let full_hue_correction = per[lo] + (per[hi] - per[lo]) * midscale;
    let naive_hue_mid = (1.0 - hue) * per[mid] + hue * full_hue_correction;
    let per_channel_energy = per[0] + per[1] + per[2];
    let naive_hue_energy = per[lo] + naive_hue_mid + per[hi];
    let lo_plus_mid = pix[lo] + pix[mid];
    var blend = 0.0;
    if (lo_plus_mid != 0.0) {
        blend = 2.0 * pix[lo] / lo_plus_mid;
    }
    let energy_target = blend * per_channel_energy + (1.0 - blend) * naive_hue_energy;
    var out3 = array<f32, 3>(0.0, 0.0, 0.0);
    if (naive_hue_mid <= per[mid]) {
        let corrected_mid = ((1.0 - hue) * per[mid] + hue * (midscale * per[hi] + (1.0 - midscale) * (energy_target - per[hi]))) / (1.0 + hue * (1.0 - midscale));
        out3[lo] = energy_target - per[hi] - corrected_mid;
        out3[mid] = corrected_mid;
        out3[hi] = per[hi];
    } else {
        let corrected_mid = ((1.0 - hue) * per[mid] + hue * (per[lo] * (1.0 - midscale) + midscale * (energy_target - per[lo]))) / (1.0 + hue * midscale);
        out3[lo] = per[lo];
        out3[mid] = corrected_mid;
        out3[hi] = energy_target - per[lo] - corrected_mid;
    }
    var d = vec3<f32>(out3[0], out3[1], out3[2]);
    let o = lum2020(d);
    let k = chroma_scale(o);
    if (k != 1.0) {
        d = vec3<f32>(o) + (d - vec3<f32>(o)) * k;
    }
    if(fu(F_MODE)==1u){return d;}
    return gamut(d, vec3<f32>(0.2627, 0.6780, 0.0593));
}

fn encode_srgb(v: f32) -> f32 {
    if (P[F_DEPTH] != 0u) { return linear_to_srgb(clamp(v, 0.0, 1.0)); }
    let o = fu(F_SRGB_OFF);
    let f = clamp(v, 0.0, 1.0) * f32(SRGB_N);
    let i = min(u32(f), SRGB_N - 1u);
    let t = f - f32(i);
    return aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * t;
}

fn curve(ch: u32, x: f32) -> f32 {
    let o = fu(F_CURVE_OFF) + ch * CURVE_N;
    let f = clamp(x, 0.0, 1.0) * f32(CURVE_N - 1u);
    let i = min(u32(f), CURVE_N - 2u);
    let t = f - f32(i);
    return aux[o + i] + (aux[o + i + 1u] - aux[o + i]) * t;
}

fn band_weights(h: f32) -> array<f32, 8> {
    var w: array<f32, 8>;
    for (var i = 0u; i < 8u; i++) {
        let a = ff(F_BANDH + i);
        let b = ff(F_BANDH + (i + 1u) % 8u);
        let span = rem_euclid(wrap_angle(b - a), TAU);
        let d = rem_euclid(wrap_angle(h - a), TAU);
        if (d <= span) {
            let t = d / span;
            let s = 0.5 - 0.5 * cos(t * PI);
            w[i] += 1.0 - s;
            w[(i + 1u) % 8u] += s;
            break;
        }
    }
    return w;
}

// `PointK::apply` for Point Color sample `k` (OkLCh in, OkLCh out).
fn point_color(k: u32, lch: vec3<f32>) -> vec3<f32> {
    let o = F_PC + k * POINT_WORDS;
    let sl = ff(o);
    let sc = ff(o + 1u);
    let sh = ff(o + 2u);
    let var_k = ff(o + 6u);
    let wh_ = ff(o + 7u);
    let wc_ = ff(o + 8u);
    let wl_ = ff(o + 9u);
    var l = lch.x;
    var c = lch.y;
    var h = lch.z;
    var wh = 1.0;
    if (sc >= 0.02) {
        wh = (1.0 - sstep(0.5 * wh_, wh_, abs(wrap_angle(h - sh)))) * sstep(0.005, 0.025, c);
    }
    if (wh <= 0.0) {
        return lch;
    }
    let wc = 1.0 - sstep(0.5 * wc_, wc_, abs(c - sc));
    let wl = 1.0 - sstep(0.5 * wl_, wl_, abs(l - sl));
    let w = wh * wc * wl;
    if (w <= 0.0) {
        return lch;
    }
    h += w * (var_k * wrap_angle(h - sh) + ff(o + 3u));
    c += w * var_k * (c - sc);
    c = max(c * (1.0 + w * ff(o + 4u)), 0.0);
    l += w * (var_k * (l - sl) + ff(o + 5u));
    return vec3<f32>(l, c, h);
}

// `ColorOps::apply`.
fn color_ops(rgb: vec3<f32>, local_sat: f32, local_hue: f32) -> vec3<f32> {
    if (fu(F_OPS_IDENTITY) != 0u && local_sat == 0.0 && local_hue == 0.0) {
        return rgb;
    }
    let lab0 = oklab(rgb);
    var l = lab0.x;
    var c = sqrt(lab0.y * lab0.y + lab0.z * lab0.z);
    // atan2(0,0) is undefined in WGSL (fast-math Metal may give NaN); CPU atan2 gives zero.
    var h = 0.0;
    if (c > 0.0) {
        h = atan2(lab0.z, lab0.y);
    }
    if (fu(F_MIXER) != 0u) {
        let w = band_weights(h);
        var dh = 0.0;
        var ds = 0.0;
        var dl = 0.0;
        for (var i = 0u; i < 8u; i++) {
            dh += w[i] * ff(F_MIX_HUE + i);
            ds += w[i] * ff(F_MIX_SAT + i);
            dl += w[i] * ff(F_MIX_LUM + i);
        }
        let chroma_w = min(c / 0.12, 1.0);
        h += dh * chroma_w;
        c *= max(1.0 + ds, 0.0);
        l += dl * chroma_w * sqrt(max(l, 0.05));
    }
    for (var k = 0u; k < fu(F_NPC); k++) {
        let r = point_color(k, vec3<f32>(l, c, h));
        l = r.x;
        c = r.y;
        h = r.z;
    }
    let vib = ff(F_VIBRANCE);
    if (vib != 0.0) {
        let low = 1.0 - clamp(c / 0.22, 0.0, 1.0);
        var skin = 1.0;
        if (vib > 0.0) {
            let q = wrap_angle(h - ff(F_SKIN)) / 0.35;
            skin = 1.0 - 0.6 * exp(-(q * q));
        }
        c *= max(1.0 + vib * low * low * skin * 1.2, 0.0);
    }
    let sat = ff(F_SATURATION);
    if (sat != 0.0 || local_sat != 0.0) {
        c *= max(1.0 + sat + local_sat, 0.0);
    }
    h += local_hue;
    if (fu(F_BW) != 0u) {
        let w = band_weights(h);
        var mix = 0.0;
        for (var i = 0u; i < 8u; i++) {
            mix += w[i] * ff(F_BW_MIX + i);
        }
        l = max(l + mix * min(c / 0.2, 1.0) * 0.25, 0.0);
        c = 0.0;
    }
    var lab = vec3<f32>(l, c * cos(h), c * sin(h));
    if (fu(F_GRADING) != 0u) {
        let m = 0.5 - ff(F_BALANCE) * 0.25;
        let width = 0.15 + ff(F_BLENDING) * 0.5;
        let ws = 1.0 - sstep(m - width, m + width * 0.25, lab.x);
        let wh = sstep(m - width * 0.25, m + width, lab.x);
        let wm = max(1.0 - ws - wh, 0.0);
        let wts = array<f32, 4>(ws, wm, wh, 1.0);
        for (var k = 0u; k < 4u; k++) {
            let wt = wts[k];
            lab.y += ff(F_WHEELS + 3u * k) * wt;
            lab.z += ff(F_WHEELS + 3u * k + 1u) * wt;
            lab.x += ff(F_WHEELS + 3u * k + 2u) * wt;
        }
    }
    return oklab_inv(lab);
}

// `finish::refine_saturation`.
fn refine_saturation(before: vec3<f32>, after: vec3<f32>, refine: f32) -> vec3<f32> {
    let lw = vec3<f32>(0.2126, 0.7152, 0.0722);
    let y0 = dot(before, lw);
    let y1 = dot(after, lw);
    let s0 = (max(before.x, max(before.y, before.z)) - min(before.x, min(before.y, before.z))) / max(y0, 1e-4);
    let s1 = (max(after.x, max(after.y, after.z)) - min(after.x, min(after.y, after.z))) / max(y1, 1e-4);
    if (s1 <= 1e-6 || s0 <= 1e-6) {
        return after;
    }
    let k = clamp(pow(s0 / s1, 1.0 - refine), 0.0, 4.0);
    return y1 + (after - y1) * k;
}

fn ghash(i: i32, j: i32, seed: u32) -> f32 {
    var v = (bitcast<u32>(i) * GRAIN_H0) ^ (bitcast<u32>(j) * GRAIN_H1) ^ (seed * GRAIN_H2);
    v ^= v >> 13u;
    v = v * GRAIN_H3;
    v ^= v >> 15u;
    return f32(v & 0xffffu) / 32768.0 - 1.0;
}

fn grain_noise(x: f32, y: f32, seed: u32) -> f32 {
    let x0 = floor(x);
    let y0 = floor(y);
    let fx = x - x0;
    let fy = y - y0;
    let i = i32(x0);
    let j = i32(y0);
    let u = fx * fx * (3.0 - 2.0 * fx);
    let v = fy * fy * (3.0 - 2.0 * fy);
    let a = ghash(i, j, seed) + (ghash(i + 1, j, seed) - ghash(i, j, seed)) * u;
    let b = ghash(i, j + 1, seed) + (ghash(i + 1, j + 1, seed) - ghash(i, j + 1, seed)) * u;
    return a + (b - a) * v;
}

fn working_curve(channel:u32, x:f32)->f32 {
    let q=curve(channel,x);
    if(fu(F_MODE)==1u || fu(F_MODE)==2u){return q+x-clamp(x,0.0,1.0);}
    return q;
}
fn curve_working(c: vec3<f32>) -> vec3<f32> {
    var d = c;
    if (fu(F_CURVE_LUM) != 0u) {
        let yy = max(lum2020(c),0.0);
        let z = srgb_to_linear(working_curve(0u, linear_to_srgb(yy)));
        d = vec3<f32>(z);
        if (yy > 1e-9) { d = c*z/yy; }
    } else {
        let e = vec3<f32>(linear_to_srgb(c.x),linear_to_srgb(c.y),linear_to_srgb(c.z));
        let q = vec3<f32>(working_curve(0u,e.x),working_curve(0u,e.y),working_curve(0u,e.z));
        let v = refine_saturation(e,q,ff(F_REFINE_SAT));
        d = vec3<f32>(srgb_to_linear(v.x),srgb_to_linear(v.y),srgb_to_linear(v.z));
    }
    let yy = clamp(lum2020(d),0.0,1.0);
    let mx = max(d.x,max(d.y,d.z));
    if (mx > 1.0 && fu(F_MODE)==0u) { d = yy+(d-yy)*(1.0-yy)/max(mx-yy,1e-9); }
    d = vec3<f32>(linear_to_srgb(select(d.x,max(d.x,0.0),fu(F_MODE)==0u)),linear_to_srgb(select(d.y,max(d.y,0.0),fu(F_MODE)==0u)),linear_to_srgb(select(d.z,max(d.z,0.0),fu(F_MODE)==0u)));
    return vec3<f32>(srgb_to_linear(working_curve(1u,d.x)),srgb_to_linear(working_curve(2u,d.y)),srgb_to_linear(working_curve(3u,d.z)));
}

// sRGB-curve-encoded value → the output space's own curve (`OutputTrc`: 0 sRGB, 1 gamma, 2 Rec.709).
fn out_encode(v: f32) -> f32 {
    let kind = fu(F_OUT_TRC);
    if (kind == 0u) {
        return v;
    }
    let e = clamp(v, 0.0, 1.0);
    var l = e / 12.92;
    if (e > 0.04045) {
        l = pow((e + 0.055) / 1.055, 2.4);
    }
    if (kind == 1u) {
        return pow(l, 1.0 / ff(F_OUT_GAMMA));
    }
    if (l < 0.018) {
        return l * 4.5;
    }
    return 1.099 * pow(l, 0.45) - 0.099;
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = fu(F_W);
    let h = fu(F_H);
    let x = gid.x;
    let y = gid.y + fu(F_Y0);
    if (x >= w || y >= h) {
        return;
    }
    let i = y * w + x;
    let n = w * h;
    let gain = ff(F_GAIN);
    let ev = ff(F_EV);
    var raw=vec3<f32>(img[3u*i],img[3u*i+1u],img[3u*i+2u]);
    if(fu(F_MODE)==2u && fu(F_COVERAGE)!=0u){
        var alpha=ff(F_COVERAGE_SCALAR);
        if(fu(F_COVERAGE_PLANE)!=0xffffffffu){alpha=masks[fu(F_COVERAGE_PLANE)+i];}
        if(alpha==0.0){out[3u*i]=bitcast<u32>(raw.x);out[3u*i+1u]=bitcast<u32>(raw.y);out[3u*i+2u]=bitcast<u32>(raw.z);return;}
    }
    var d = raw;
    if (fu(F_MODE) != 3u) {
    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);let offset=descriptor(layer,3u);
        if(alpha>0.0 && offset!=0xffffffffu){let j=offset+3u*i;let q=vec3<f32>(masks[j],masks[j+1u],masks[j+2u]);raw=raw+(q-raw)*alpha;}
    }
    var c=raw;
    if (gain != 1.0) {
        c = c * gain;
    }
    let l_pre = log_l[i];
    let l0 = l_pre + ev;

    // Local (mask) contributions
    var lt: array<f32, MASK_SUMS>;
    var tint_on = false;
    var tint_dir = vec2<f32>(0.0, 0.0);
    var tint_amt = 0.0;
    let nm = fu(F_NMASK);
    for (var m = 0u; m < nm; m++) {
        let a = mask_alpha(m,i);
        if (a <= 0.0) {
            continue;
        }
        let t = fu(F_MASK_OFF) + m * MASK_TERMS;
        for (var k = 0u; k < MASK_SUMS; k++) {
            lt[k] += a * aux[t + k];
        }
        if (aux[t + MASK_SUMS] > 0.0) {
            tint_on = true;
            tint_dir = vec2<f32>(aux[t + MASK_SUMS + 1u], aux[t + MASK_SUMS + 2u]);
            tint_amt = a * aux[t + MASK_SUMS + 3u];
        }
    }
    let l_exp = lt[0];
    let l_temp = lt[1];
    let l_tint = lt[2];
    let l_noise = lt[14];

    // Local Moiré (and the colour part of Noise): chromaticity towards its blur
    let mt = clamp(lt[15] + 0.5 * max(l_noise, 0.0), -1.0, 1.0);
    if (mt != 0.0 && fu(F_HAS_CHROMA) != 0u) {
        let y = lum2020(c);
        let ch0 = raw / max(lum2020(raw), 1e-6);
        let o = P[F_CHROMA_PLANE] + 3u * i;
        let cb = vec3<f32>(masks[o], masks[o + 1u], masks[o + 2u]);
        c = max((ch0 + (cb - ch0) * mt) * y, vec3<f32>(0.0));
    }
    // Local Defringe: desaturate purple / green fringes along edges
    let df = clamp(lt[16], 0.0, 1.0);
    if (df > 0.0 && fu(F_HAS_TEX) != 0u) {
        let yd = max(lum2020(c), 1e-6);
        let purple = (min(c.x, c.z) - c.y) / yd;
        let green = (c.y - max(c.x, c.z)) / yd;
        let k = df * sstep(0.04, 0.3, abs(l_pre - tex[i])) * max(sstep(0.02, 0.2, purple), sstep(0.02, 0.2, green));
        if (k > 0.0) {
            let y = lum2020(c);
            c = c + (y - c) * k;
        }
    }

    // Dehaze (scene linear)
    let dz = ff(F_DEHAZE) + lt[10];
    if (dz != 0.0 && fu(F_HAS_DARK) != 0u) {
        let strength=clamp(dz,-1.0,1.0);
        c=dehaze_finish(c,strength,dark[i+select(0u,w*h,strength<0.0)]);
    }

    var layer_scene=false;
    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);
        if(alpha>0.0 && (descriptor(layer,2u)&1u)!=0u){
            layer_scene=true;layer_context(layer);let strength=clamp(ff(F_DEHAZE),-1.0,1.0);clear_context();
            if(strength!=0.0 && fu(F_HAS_DARK)!=0u){let q=dehaze_finish(c,strength,dark[i+select(0u,n,strength<0.0)]);c=c+(q-c)*alpha;}
        }
    }
    // Local exposure / temp / tint
    if (l_exp != 0.0) {
        c = c * exp2(l_exp);
    }
    if (l_temp != 0.0 || l_tint != 0.0) {
        let y0 = lum2020(c);
        c = vec3<f32>(c.x * (1.0 + 0.3 * l_temp), c.y * (1.0 - 0.22 * l_tint), c.z * max(1.0 - 0.3 * l_temp, 0.0));
        let y1 = max(lum2020(c), 1e-9);
        c = c * y0 / y1;
    }

    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);
        if(alpha>0.0 && (descriptor(layer,2u)&1u)!=0u){layer_context(layer);var q=c;
            if(fu(F_LAYER_WB)!=0u){let mat=array<vec3<f32>,3>(vec3<f32>(ff(F_LAYER_M),ff(F_LAYER_M+1u),ff(F_LAYER_M+2u)),vec3<f32>(ff(F_LAYER_M+3u),ff(F_LAYER_M+4u),ff(F_LAYER_M+5u)),vec3<f32>(ff(F_LAYER_M+6u),ff(F_LAYER_M+7u),ff(F_LAYER_M+8u)));
                q=max(mul3(mat,q),vec3<f32>(0.0));}
            q*=ff(F_LAYER_GAIN);clear_context();c=c+(q-c)*alpha;}
    }
    var teq = false;
    if(fu(F_TEQ)!=0u) {
        let zone=masks[fu(F_TEQ_PLANE)+i];
        let t=(clamp(zone,-8.0,0.0)+8.0)*256.0;
        let j=min(u32(t),2047u);let off=fu(F_TEQ_OFF);
        let gg=aux[off+j]+(aux[off+j+1u]-aux[off+j])*(t-f32(j));
        if(gg!=1.0){c*=gg;teq=true;}
    }
    // Local tone in log luminance
    var l1 = l0;
    if (dz != 0.0 || l_exp != 0.0 || teq || layer_scene) {
        l1 = log_lum(c);
    }
    let shift = l1 - l0;
    let base = base_p[i] + ev + shift;
    var delta = 0.0;
    let hh = ff(F_HL) + lt[4];
    let ss = ff(F_SH) + lt[5];
    if (hh != 0.0 || ss != 0.0) {
        let ws = 1.0 - sstep(-4.8, 0.3, base);
        let wh = sstep(-1.0, 2.8, base);
        delta += ss * 1.7 * ws * sqrt(ws) + hh * 1.7 * wh;
    }
    if (lt[6] != 0.0) {
        delta += lt[6] * 0.8 * sstep(0.5, 3.0, l1);
    }
    if (lt[7] != 0.0) {
        delta += lt[7] * 0.8 * (1.0 - sstep(-6.0, -1.5, l1));
    }
    if (lt[3] != 0.0) {
        delta += lt[3] * 0.14 * clamp(l1, -6.0, 4.0);
    }
    let cl = ff(F_CLAR) + lt[9];
    if (cl != 0.0 && fu(F_HAS_CLAR) != 0u) {
        let det = clamp(l_pre - clar[i], -2.5, 2.5);
        let q = base / 3.2;
        let mid = exp(-(q * q));
        delta += cl * 0.85 * det * (0.35 + 0.65 * mid);
    }
    let tx = ff(F_TEX) + lt[8];
    if (tx != 0.0 && fu(F_HAS_TEX) != 0u) {
        let det=l_pre-tex[i];let tame=1.0-0.6*sstep(0.4,1.6,abs(det));
        delta+=tx*1.1*clamp(det,-1.0,1.0)*tame;
    }
    delta+=sharp_delta(ff(F_SHARP_A)+lt[13]*0.9,l_pre,x,y);
    // local Noise: smooth (or, negative, boost) small-amplitude detail, keep edges
    if (l_noise != 0.0 && fu(F_HAS_TEX) != 0u) {
        let det = l_pre - tex[i];
        delta -= clamp(l_noise, -1.0, 1.0) * 0.9 * det * (1.0 - sstep(0.1, 0.5, abs(det)));
    }
    if (delta != 0.0) {
        c = c * exp2(delta);
    }

    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);
        if(alpha>0.0 && (descriptor(layer,2u)&2u)!=0u){layer_context(layer);var dl=0.0;
            let hh=ff(F_HL);let ss=ff(F_SH);let ws=1.0-sstep(-4.8,0.3,base);let wh=sstep(-1.0,2.8,base);dl+=ss*1.7*ws*sqrt(ws)+hh*1.7*wh;
            if(ff(F_CLAR)!=0.0 && fu(F_HAS_CLAR)!=0u){let det=clamp(l_pre-clar[i],-2.5,2.5);let q=base/3.2;let mid=exp(-(q*q));dl+=ff(F_CLAR)*0.85*det*(0.35+0.65*mid);}
            if(ff(F_TEX)!=0.0 && fu(F_HAS_TEX)!=0u){let det=l_pre-tex[i];dl+=ff(F_TEX)*1.1*clamp(det,-1.0,1.0)*(1.0-0.6*sstep(0.4,1.6,abs(det)));}
            dl+=sharp_delta(ff(F_SHARP_A),l_pre,x,y);clear_context();if(dl!=0.0){c=c+(c*exp2(dl)-c)*alpha;}}
    }
    // Tone map on luminance, highlight desaturation
    d = tone_v2(c);
    if (fu(F_MODE) == 2u && ff(F_LAYER_CONTRAST) != 0.0) {
        let amount = ff(F_LAYER_CONTRAST)/100.0;
        var slope = 1.0+amount*0.55;
        if(amount<0.0) { slope=1.0+amount*0.4; }
        d = c*pow(max(lum2020(c),1e-9)/0.18,slope-1.0);
    }

    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);if(alpha>0.0 && (descriptor(layer,2u)&4u)!=0u){layer_context(layer);let q=tone_v2(c);clear_context();d=d+(q-d)*alpha;}
    }
    // Colour
    d = color_ops(d, lt[11], lt[12]);
    if (tint_on) {
        let lab = oklab(d);
        d = oklab_inv(vec3<f32>(lab.x, lab.y + tint_dir.x * 0.08 * tint_amt, lab.z + tint_dir.y * 0.08 * tint_amt));
    }

    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);if(alpha>0.0 && (descriptor(layer,2u)&8u)!=0u){layer_context(layer);let q=color_ops(d,0.0,0.0);clear_context();d=d+(q-d)*alpha;}
    }
    d = apply_vignette(d,x,y);
    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);
        if(alpha>0.0 && (descriptor(layer,2u)&16u)!=0u){layer_context(layer);let q=apply_vignette(d,x,y);clear_context();d=d+(q-d)*alpha;}
    }

    if (fu(F_CURVES) != 0u) { d = curve_working(d); }
    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);if(alpha>0.0 && (descriptor(layer,2u)&32u)!=0u){layer_context(layer);let q=curve_working(d);clear_context();d=d+(q-d)*alpha;}
    }

    }
    if (fu(F_MODE) == 1u || fu(F_MODE) == 2u) {
        if (fu(F_GRAIN) != 0u) {
            let e=apply_grain(vec3<f32>(linear_to_srgb(d.x),linear_to_srgb(d.y),linear_to_srgb(d.z)),x,y);
            d=vec3<f32>(srgb_to_linear(e.x),srgb_to_linear(e.y),srgb_to_linear(e.z));
        }
        out[3u*i]=bitcast<u32>(d.x);out[3u*i+1u]=bitcast<u32>(d.y);out[3u*i+2u]=bitcast<u32>(d.z);
        return;
    }
    // Output gamut mapping
    let om = array<vec3<f32>, 3>(
        vec3<f32>(ff(F_OUT_M), ff(F_OUT_M + 1u), ff(F_OUT_M + 2u)),
        vec3<f32>(ff(F_OUT_M + 3u), ff(F_OUT_M + 4u), ff(F_OUT_M + 5u)),
        vec3<f32>(ff(F_OUT_M + 6u), ff(F_OUT_M + 7u), ff(F_OUT_M + 8u)),
    );
    var r = mul3(om, d);
    if (fu(F_HARD_CLIP) != 0u) {
        let g = GamutOp(
            om,
            array<vec3<f32>, 3>(
                vec3<f32>(ff(F_GAMUT_BACK), ff(F_GAMUT_BACK + 1u), ff(F_GAMUT_BACK + 2u)),
                vec3<f32>(ff(F_GAMUT_BACK + 3u), ff(F_GAMUT_BACK + 4u), ff(F_GAMUT_BACK + 5u)),
                vec3<f32>(ff(F_GAMUT_BACK + 6u), ff(F_GAMUT_BACK + 7u), ff(F_GAMUT_BACK + 8u)),
            ),
            array<vec3<f32>, 3>(
                vec3<f32>(ff(F_GAMUT_LMS), ff(F_GAMUT_LMS + 1u), ff(F_GAMUT_LMS + 2u)),
                vec3<f32>(ff(F_GAMUT_LMS + 3u), ff(F_GAMUT_LMS + 4u), ff(F_GAMUT_LMS + 5u)),
                vec3<f32>(ff(F_GAMUT_LMS + 6u), ff(F_GAMUT_LMS + 7u), ff(F_GAMUT_LMS + 8u)),
            ),
            vec4<f32>(ff(F_GAMUT), ff(F_GAMUT + 1u), ff(F_GAMUT + 2u), ff(F_GAMUT + 3u)),
            vec4<f32>(ff(F_GAMUT + 4u), ff(F_GAMUT + 5u), ff(F_GAMUT + 6u), ff(F_GAMUT + 7u)),
            vec4<f32>(ff(F_GAMUT + 8u), ff(F_GAMUT + 9u), ff(F_GAMUT + 10u), ff(F_GAMUT + 11u)),
        );
        r = clamp(gamut_op(g, d), vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        let yy = clamp(ff(F_OUT_Y) * r.x + ff(F_OUT_Y + 1u) * r.y + ff(F_OUT_Y + 2u) * r.z, 0.0, 1.0);
        var tg = 1.0;
        for (var k = 0u; k < 3u; k++) {
            let cc = r[k];
            if (cc < 0.0) {
                tg = min(tg, yy / max(yy - cc, 1e-9));
            } else if (cc > 1.0) {
                tg = min(tg, (1.0 - yy) / max(cc - yy, 1e-9));
            }
        }
        if (tg < 1.0) {
            r = yy + (r - yy) * tg;
        }
    }

    // Encode, curves, grain
    var e = vec3<f32>(encode_srgb(r.x), encode_srgb(r.y), encode_srgb(r.z));
    e = apply_grain(e,x,y);
    for(var layer=0u;layer<P[F_NLAYER];layer++){
        let alpha=alpha_at(layer,i);
        if(alpha>0.0 && (descriptor(layer,2u)&64u)!=0u){layer_context(layer);let q=apply_grain(e,x,y);clear_context();e=e+(q-e)*alpha;}
    }
    if (P[F_DEPTH] == 2u) {
        // Match finish_deep(F32Linear): decode the unquantized sRGB-curve values,
        // after grain, into the requested primaries. Keep the preview alpha sentinel.
        let q = vec3<f32>(srgb_to_linear(clamp(e.x,0.0,1.0)), srgb_to_linear(clamp(e.y,0.0,1.0)), srgb_to_linear(clamp(e.z,0.0,1.0)));
        out[n + 3u*i] = bitcast<u32>(q.x);
        out[n + 3u*i + 1u] = bitcast<u32>(q.y);
        out[n + 3u*i + 2u] = bitcast<u32>(q.z);
    }
    e = vec3<f32>(out_encode(e.x), out_encode(e.y), out_encode(e.z));
    let st = P[F_SCOPE];
    if (st != 0u && x % st == 0u && y % st == 0u) {
        // the unquantized value for the scopes (`li_raster::scope`)
        let k = P[F_SCOPE + 2u] + 3u * ((y / st) * P[F_SCOPE + 1u] + x / st);
        out[k] = bitcast<u32>(e.x);
        out[k + 1u] = bitcast<u32>(e.y);
        out[k + 2u] = bitcast<u32>(e.z);
    }
    let pixel = vec2(x, y);
    out[i] = li_dither8(e.x, pixel) | (li_dither8(e.y, pixel) << 8u) | (li_dither8(e.z, pixel) << 16u) | (255u << 24u);
    if (P[F_DEPTH] == 1u) {
        // Match finish_deep: rounded encoded RGB, without the preview's 8-bit dither.
        let q = vec3<u32>(clamp(e, vec3<f32>(0.0), vec3<f32>(1.0)) * 65535.0 + 0.5);
        out[n + 2u*i] = q.x | (q.y << 16u);
        out[n + 2u*i + 1u] = q.z;
    }
}

// Scene-linear colour selection uses the photo's complete tone map, before primary edits.
@compute @workgroup_size(16,16)
fn select_colour(@builtin(global_invocation_id) g: vec3<u32>) {
    let w=fu(F_W); if(g.x>=w || g.y>=fu(F_H)) {return;} let i=g.y*w+g.x;
    let c=vec3<f32>(img[3u*i],img[3u*i+1u],img[3u*i+2u])*ff(F_GAIN);
    let lab=oklab(tone_v2(c)); out[3u*i]=bitcast<u32>(lab.x);out[3u*i+1u]=bitcast<u32>(lab.y);out[3u*i+2u]=bitcast<u32>(lab.z);
}

fn apply_vignette(c0:vec3<f32>,x:u32,y:u32)->vec3<f32>{
    var d=c0;let w=fu(F_W);let h=fu(F_H);
    // Vignette (display linear, post-crop)
    if (fu(F_VIG) != 0u) {
        let fw = f32(w);
        let fh = f32(h);
        let aspect = fw / fh;
        let amount = ff(F_VIG_AMOUNT);
        let mixa = ff(F_VIG_ASPECT_MIX);
        let power = ff(F_VIG_POWER);
        let u = (f32(x) + 0.5) / fw * 2.0 - 1.0;
        let vv = (f32(y) + 0.5) / fh * 2.0 - 1.0;
        let sx = 1.0 + (aspect - 1.0) * mixa;
        let sy = 1.0 + (1.0 / aspect - 1.0) * mixa;
        let ax = abs(u * max(sx, 1.0) / max(sx, sy));
        let ay = abs(vv * max(sy, 1.0) / max(sx, sy));
        let dist = pow(pow(ax, power) + pow(ay, power), 1.0 / power);
        let start = ff(F_VIG_START);
        let t = sstep(start, start + ff(F_VIG_WIDTH), dist);
        if (t > 0.0) {
            let lum = clamp(lum2020(d), 0.0, 1.0);
            let style = fu(F_VIG_STYLE);
            if (style == 2u) {
                let k = abs(amount) * t;
                if (amount < 0.0) {
                    d = d + (VIG_PAINT_LEVEL - d) * k;
                } else {
                    // never darkens a pixel brighter than the paint
                    d = d + max(1.0 - VIG_PAINT_LEVEL - d, vec3<f32>(0.0)) * k;
                }
            } else if (amount < 0.0) {
                var f = 1.0 + amount * t;
                if (style == 1u) {
                    f += (1.0 - f) * ff(F_VIG_HL) * sstep(0.4, 1.0, lum);
                }
                d = d * f;
            } else {
                d = d + (1.0 - d) * amount * t * 0.85;
            }
        }
    }

    return d;
}

fn apply_grain(c0:vec3<f32>,x:u32,y:u32)->vec3<f32>{var e=c0;
    if (fu(F_GRAIN) != 0u) {
        let px = f32(x) + 0.5;
        let py = f32(y) + 0.5;
        let gx = ff(F_GRAIN_AFF) * px + ff(F_GRAIN_AFF + 2u) * py + ff(F_GRAIN_AFF + 4u);
        let gy = ff(F_GRAIN_AFF + 1u) * px + ff(F_GRAIN_AFF + 3u) * py + ff(F_GRAIN_AFF + 5u);
        let sc = ff(F_GRAIN_SC);
        let rough = ff(F_GRAIN_ROUGH);
        let seed = fu(F_GRAIN_SEED);
        var g = grain_noise(gx * sc, gy * sc, seed);
        g = g * (1.0 - rough * 0.5) + grain_noise(gx * sc * 2.3, gy * sc * 2.3, seed ^ 0x55u) * rough * 0.7;
        let lum = 0.2126 * e.x + 0.7152 * e.y + 0.0722 * e.z;
        let k = ff(F_GRAIN_AMT) * g * (0.35 + 2.6 * lum * (1.0 - lum));
        e = e + k;
    }
    return e;
}

fn sharp_b1(i:u32,n:u32)->f32 {if(layer_sharp2!=0u){return masks[layer_sharp1+i];}return tex[n+i];}
fn sharp_b2(i:u32,n:u32)->f32 {if(layer_sharp2!=0u){return masks[layer_sharp2+i];}return tex[2u*n+i];}
fn sharp_delta(amount:f32,l_pre:f32,x:u32,y:u32)->f32 {
    let w=fu(F_W);let h=fu(F_H);let i=y*w+x;let n=w*h;var delta=0.0;
    if(amount!=0.0 && (select(fu(F_HAS_SHARP)!=0u,layer_sharp2!=0u,parameter_offset!=0u))) {
        let h1=l_pre-sharp_b1(i,n);
        if(amount<0.0) {delta+=max(amount,-1.0)*h1;}
        else {
            let hb=sharp_b1(i,n)-sharp_b2(i,n);let detail=h1+ff(F_SHARP_D)*(h1-hb);
            var mn=l_pre;var mx=l_pre;
            for(var yy=max(i32(y)-1,0);yy<=min(i32(y)+1,i32(h)-1);yy++) {
                for(var xx=max(i32(x)-1,0);xx<=min(i32(x)+1,i32(w)-1);xx++) {
                    let v=log_l[u32(yy)*w+u32(xx)];mn=min(mn,v);mx=max(mx,v);
                }
            }
            var v=l_pre+amount*detail;
            if(v>mx){v=mx+(v-mx)*ff(F_SHARP_HALO);}else if(v<mn){v=mn+(v-mn)*ff(F_SHARP_HALO);}
            var mask=1.0;
            if(ff(F_SHARP_T)>0.0) {
                let xl=u32(max(i32(x)-1,0));let xr=min(x+1u,w-1u);
                let yu=u32(max(i32(y)-1,0));let yd=min(y+1u,h-1u);
                let gx=(sharp_b2(y*w+xr,n)-sharp_b2(y*w+xl,n))*0.5;
                let gy=(sharp_b2(yd*w+x,n)-sharp_b2(yu*w+x,n))*0.5;
                mask=sstep(0.5*ff(F_SHARP_T),ff(F_SHARP_T),sqrt(gx*gx+gy*gy)*ff(F_SHARP_EK));
            }
            delta+=(v-l_pre)*mask;
        }
    }
    return delta;
}

fn haze_air()->vec3<f32>{let o=P[F_AIR_PLANE];return vec3<f32>(masks[o],masks[o+1u],masks[o+2u])*bitcast<f32>(P[F_GAIN]);}
fn haze_distance()->f32{return masks[P[F_AIR_PLANE]+3u];}
// `haze::dehaze_finish`: upstream's inversion; positive strength uses at most the pixel's own
// dark value and darkens each channel by at most DEHAZE_FLOOR_EV*strength stops (tanh floor).
fn dehaze_finish(c:vec3<f32>,strength:f32,dark_value:f32)->vec3<f32>{
    let air=haze_air();var d=dark_value;
    if(strength>0.0){d=min(d,max(min(min(c.x/max(air.x,1e-6),c.y/max(air.y,1e-6)),c.z/max(air.z,1e-6)),0.0));}
    let t=max(1.0-strength*d,clamp(exp(-abs(strength)*haze_distance()),1.0/1024.0,1.0));
    if(t==1.0){return c;}
    var q=(c-air)/t+air;
    if(strength>0.0){let lim=DEHAZE_FLOOR_EV*strength;
        for(var k=0u;k<3u;k++){if(c[k]>0.0 && q[k]<c[k]){let ev=log2(max(q[k]/c[k],1e-6));let e=exp(2.0*ev/lim);q[k]=c[k]*exp2(-lim*(1.0-e)/(1.0+e));}}}
    return q;
}
