// `lightcraft_pipeline::gamut`: hue-preserving gamut mapping along the constant-lightness,
// constant-hue OkLab line through a colour (cube-rooted LMS `l + t·d`, see `Line`): the scene knee,
// and the output's gamut roll ported from Greycard (`GamutOp`).
fn gamut_at(m: array<vec3<f32>, 3>, l: f32, d: vec3<f32>, t: f32) -> vec3<f32> {
    let q = vec3<f32>(l) + t * d;
    return mul3(m, q * q * q);
}

// `Line::reach`
fn gamut_reach(l: f32, c: f32, d: vec3<f32>) -> f32 {
    var t = GAMUT_MAX_CHROMA / c;
    for (var i = 0u; i < 3u; i++) {
        if (d[i] < 0.0) { t = min(t, l / -d[i]); }
    }
    return t;
}

fn gamut_horner(c: vec4<f32>, t: f32) -> f32 {
    return ((c.w * t + c.z) * t + c.y) * t + c.x;
}

// A sign-changing monotone cubic bracket: `GAMUT_STEPS` halvings, then its secant.
fn gamut_root(c: vec4<f32>, lower: f32, upper: f32) -> f32 {
    var lo = lower;
    var up = upper;
    let below = gamut_horner(c, lo) < 0.0;
    for (var step = 0u; step < GAMUT_STEPS; step++) {
        let mid = 0.5 * (lo + up);
        if ((gamut_horner(c, mid) < 0.0) == below) { lo = mid; } else { up = mid; }
    }
    let flo = gamut_horner(c, lo);
    let fup = gamut_horner(c, up);
    if (flo != fup) { return clamp(lo + (up - lo) * flo / (flo - fup), lo, up); }
    return 0.5 * (lo + up);
}

// `Line::faces`: channel `i` of the gamut `m` along the line as a cubic, >= 0 inside its lower face.
fn gamut_face(m: array<vec3<f32>, 3>, l: f32, d: vec3<f32>, i: u32) -> vec4<f32> {
    var rows = m;
    let row = rows[i];
    var c = vec4<f32>(0.0);
    for (var j = 0u; j < 3u; j++) {
        let w = row[j];
        let dj = d[j];
        c.x += w * l * l * l;
        c.y += w * 3.0 * l * l * dj;
        c.z += w * 3.0 * l * dj * dj;
        c.w += w * dj * dj * dj;
    }
    return c;
}

// `pieces`: the bounds of the cubic's monotone pieces in 0..hi (0, the turning points, then hi).
fn gamut_pieces(c: vec4<f32>, hi: f32) -> vec4<f32> {
    let a = 3.0 * c.w;
    let b = 2.0 * c.z;
    let cc = c.y;
    var cuts = vec4<f32>(0.0, hi, hi, hi);
    var n = 1u;
    let disc = b * b - 4.0 * a * cc;
    if (disc >= 0.0 && (a != 0.0 || b != 0.0)) {
        var sq = sqrt(disc);
        if (b < 0.0) { sq = -sq; }
        let q = -0.5 * (b + sq);
        if (a != 0.0) {
            let r = q / a;
            if (r > 0.0 && r < hi) { cuts[n] = r; n += 1u; }
        }
        if (q != 0.0) {
            let r = cc / q;
            if (r > 0.0 && r < hi) { cuts[n] = r; n += 1u; }
        }
        if (n == 3u && cuts.y > cuts.z) {
            let x = cuts.y;
            cuts.y = cuts.z;
            cuts.z = x;
        }
    }
    cuts[n] = hi;
    return cuts;
}

// How many pieces `gamut_pieces` found.
fn gamut_piece_count(p: vec4<f32>, hi: f32) -> u32 {
    if (p.y >= hi) { return 1u; }
    if (p.z >= hi) { return 2u; }
    return 3u;
}

// `Line::stays_inside`. A flag, not an early return: a divergent return out of this nested loop
// hangs NVIDIA 620.70.06 (Xid 109).
fn gamut_stays_inside(m: array<vec3<f32>, 3>, l: f32, d: vec3<f32>, hi: f32) -> bool {
    var inside = true;
    for (var i = 0u; i < 3u; i++) {
        let c = gamut_face(m, l, d, i);
        let p = gamut_pieces(c, hi);
        let n = gamut_piece_count(p, hi);
        for (var k = 0u; k <= n; k++) {
            if (gamut_horner(c, p[k]) < 0.0) { inside = false; }
        }
    }
    return inside;
}

// `Line::extent`, with `sign_changes` inline.
fn gamut_extent(m: array<vec3<f32>, 3>, l: f32, d: vec3<f32>, hi: f32) -> f32 {
    // Three cubics have at most nine crossings, plus the two search bounds.
    var cuts: array<f32, 11>;
    cuts[0] = 0.0;
    cuts[1] = hi;
    var count = 2u;
    for (var i = 0u; i < 3u; i++) {
        let c = gamut_face(m, l, d, i);
        let p = gamut_pieces(c, hi);
        let np = gamut_piece_count(p, hi);
        for (var k = 0u; k < np; k++) {
            let lo = p[k];
            let up = p[k + 1u];
            let below = gamut_horner(c, lo) < 0.0;
            if (below == (gamut_horner(c, up) < 0.0)) { continue; }
            let root = gamut_root(c, lo, up);
            cuts[count] = root;
            count += 1u;
        }
    }
    for (var i = 1u; i < count; i++) {
        let x = cuts[i];
        var j = i;
        while (j > 0u && cuts[j - 1u] > x) {
            cuts[j] = cuts[j - 1u];
            j -= 1u;
        }
        cuts[j] = x;
    }
    var total = 0.0;
    for (var i = 1u; i < count; i++) {
        let mid = 0.5 * (cuts[i - 1u] + cuts[i]);
        let half = 0.5 * (cuts[i] - cuts[i - 1u]);
        if (all(gamut_at(m, l, d, mid) >= vec3<f32>(0.0))) {
            total += 2.0 * half;
        }
    }
    return total;
}

// `gamut::knee_curve`
fn gamut_knee_curve(s: f32, knee: f32, limit: f32) -> f32 {
    if (s <= knee || limit <= 1.0 + 1e-6) { return s; }
    let p = 1.2;
    let scale = (limit - knee) / pow(pow((1.0 - knee) / (limit - knee), -p) - 1.0, 1.0 / p);
    let u = (s - knee) / scale;
    return knee + scale * u / pow(1.0 + pow(u, p), 1.0 / p);
}

// `Line::compressed`; negative when the colour stays where it is.
fn gamut_compressed(extent: f32, knee: f32, limit: f32) -> f32 {
    if (!(extent > 0.0)) { return 0.0; }
    let s = 1.0 / extent;
    let mapped = min(gamut_knee_curve(s, knee, limit), 1.0);
    if (mapped == s) { return -1.0; }
    return mapped * extent;
}

// `Line::new`: (l, chroma) of the line, l = 0 for no line; `gamut_dir` gives its d.
fn gamut_line(lab: vec3<f32>) -> vec2<f32> {
    let c = length(lab.yz);
    if (!(lab.x > 0.0 && c > 1e-7)) { return vec2<f32>(0.0); }
    return vec2<f32>(lab.x, c);
}
fn gamut_dir(lab: vec3<f32>) -> vec3<f32> {
    let a = lab.y;
    let b = lab.z;
    return vec3<f32>(OK_FROM_LAB[0].y * a + OK_FROM_LAB[0].z * b, OK_FROM_LAB[1].y * a + OK_FROM_LAB[1].z * b, OK_FROM_LAB[2].y * a + OK_FROM_LAB[2].z * b);
}

// `Line::scene`; `.w` is 0 inside the knee.
fn gamut_scene_line(l: f32, c: f32, d: vec3<f32>, knee: f32, limit: f32) -> vec4<f32> {
    let normalized = d / l;
    if (gamut_stays_inside(OK_FROM_LMS, 1.0, normalized, 1.0 / knee)) { return vec4<f32>(0.0); }
    let t = gamut_compressed(gamut_extent(OK_FROM_LMS, 1.0, normalized, gamut_reach(1.0, c / l, normalized)), knee, limit);
    if (t < 0.0) { return vec4<f32>(0.0); }
    return vec4<f32>(gamut_at(OK_FROM_LMS, l, d, t), 1.0);
}

// `gamut::scene`
fn gamut_scene(c: vec3<f32>, knee: f32, limit: f32) -> vec3<f32> {
    let lab = oklab(c);
    let line = gamut_line(lab);
    if (line.x <= 0.0) { return c; }
    let r = gamut_scene_line(line.x, line.y, gamut_dir(lab), knee, limit);
    if (r.w == 0.0) { return c; }
    return r.xyz;
}

// `gamut::scene_lab`
fn gamut_scene_lab(lab: vec3<f32>, knee: f32, limit: f32) -> vec3<f32> {
    let line = gamut_line(lab);
    if (line.x <= 0.0) { return oklab_inv(lab); }
    let d = gamut_dir(lab);
    let r = gamut_scene_line(line.x, line.y, d, knee, limit);
    if (r.w == 0.0) { return gamut_at(OK_FROM_LMS, line.x, d, 1.0); }
    return r.xyz;
}

// `gamut::Op`, Greycard's output gamut roll (its `viewport.wgsl`, GPL-3.0-or-later, see
// docs/PORTS.md), the same arithmetic as the CPU: the rail under sRGB's top, the bound and the roll
// at held OkLab hue and lightness, each the identity under its threshold. Handed over as
// `Op::shader` packs it.
struct GamutOp {
    // Working → output, output → working, and OkLab's LMS → output, rows.
    to: array<vec3<f32>, 3>,
    back: array<vec3<f32>, 3>,
    lms: array<vec3<f32>, 3>,
    // The rail's knee, limit and scale, and the bound's soft share.
    rail: vec4<f32>,
    // The bound's on (1 or 0), onset and asymptote, and the early out's share.
    bound: vec4<f32>,
    // The roll's knee, limit and scale, and the onset of the bound or the roll.
    roll: vec4<f32>,
};

// `roll_by`
fn gamut_roll_by(r: f32, knee: f32, limit: f32, s: f32) -> f32 {
    if (r <= knee) { return r; }
    if (knee >= 1.0 || limit <= 1.0 + 1e-6) { return min(r, 1.0); }
    if (r >= limit) { return 1.0; }
    let x = (r - knee) / (1.0 - knee);
    return min(knee + (1.0 - knee) * x / pow(1.0 + pow(x / s, GAMUT_POWER), 1.0 / GAMUT_POWER), 1.0);
}

// `bound_at`
fn gamut_bound_at(r: f32, a: f32, b: f32) -> f32 {
    if (r <= a) { return r; }
    let x = (r - a) / (b - a);
    return a + (b - a) * x / pow(1.0 + pow(x, GAMUT_POWER), 1.0 / GAMUT_POWER);
}

// `soft_max0`
fn gamut_soft_max0(v: f32, w: f32) -> f32 {
    if (v <= -w) { return 0.0; }
    if (v >= w) { return v; }
    return (v + w) * (v + w) / (4.0 * w);
}

// `Op::lab`: OkLab with negative cone responses held at zero.
fn gamut_op_lab(c: vec3<f32>) -> vec3<f32> {
    let lms = max(mul3(OK_TO_LMS, c), vec3<f32>(0.0));
    return mul3(OK_TO_LAB, vec3<f32>(cbrt(lms.x), cbrt(lms.y), cbrt(lms.z)));
}

// `depth`: how far the line is out of the cube at `e`, counted from `t0`; `turns` from
// `gamut_pieces` on 0..span.
fn gamut_depth(faces: array<vec4<f32>, 3>, turns: array<vec4<f32>, 3>, span: f32, t0: f32, e: f32) -> f32 {
    let a = min(t0, e);
    let b = max(t0, e);
    var d = -1e30;
    for (var k = 0u; k < 3u; k++) {
        let c = faces[k];
        let cuts = turns[k];
        let va = gamut_horner(c, a);
        let vb = gamut_horner(c, b);
        var low = min(va, vb);
        var high = max(va, vb);
        let n = gamut_piece_count(cuts, span);
        for (var i = 1u; i < n; i++) {
            let u = cuts[i];
            if (u > a && u < b) {
                let v = gamut_horner(c, u);
                low = min(low, v);
                high = max(high, v);
            }
        }
        d = max(d, select(-high, -low, e >= t0));
    }
    return d;
}

// `Op::reach_along` on the line through `lab`: its chroma over the output edge's; 0 nearer gray
// than the onset, for neutrals and for black.
fn gamut_op_reach(g: GamutOp, lab: vec3<f32>) -> f32 {
    if (gamut_line(lab).x <= 0.0) { return 0.0; }
    let l = lab.x;
    let d = gamut_dir(lab);
    let span = 1.0 / g.roll.w;
    var faces: array<vec4<f32>, 3>;
    var turns: array<vec4<f32>, 3>;
    for (var k = 0u; k < 3u; k++) {
        faces[k] = gamut_face(g.lms, l, d, k);
        turns[k] = gamut_pieces(faces[k], span);
    }
    let gray = faces[0].x;
    if (!(gray > 0.0)) { return 0.0; }
    let o = gamut_at(g.lms, l, d, 1.0);
    var chord = span;
    for (var k = 0u; k < 3u; k++) {
        if (o[k] < gray) { chord = min(chord, gray / (gray - o[k])); }
    }
    let t0 = min(chord, 1.0);
    let at = gamut_at(g.lms, l, d, t0);
    let n = max(gray, max(at.x, max(at.y, at.z)));
    if (gamut_depth(faces, turns, span, t0, span) / n + GAMUT_SPRING * (span - chord) <= 0.0) { return 0.0; }
    var lo = 0.0;
    var hi = span;
    for (var i = 0u; i < GAMUT_BISECT; i++) {
        let mid = 0.5 * (lo + hi);
        if (gamut_depth(faces, turns, span, t0, mid) / n + GAMUT_SPRING * (mid - chord) > 0.0) { hi = mid; } else { lo = mid; }
    }
    let edge = 0.5 * (lo + hi);
    if (edge >= span) { return 0.0; }
    return 1.0 / edge;
}

// `Op::rail`: the colour, and in w whether a channel moved.
fn gamut_rail(g: GamutOp, c: vec3<f32>) -> vec4<f32> {
    let y = clamp(lum2020(c), 0.0, 1.0 - 1e-4);
    let head = 1.0 - y;
    let r = mul3(GAMUT_TO_SRGB, c);
    var moved = false;
    var q = 1.0;
    var o = r;
    for (var k = 0u; k < 3u; k++) {
        let e = (r[k] - y) / head;
        if (e > g.rail.x) {
            o[k] = y + head * gamut_roll_by(e, g.rail.x, g.rail.y, g.rail.z);
            if (r[k] > 0.0) { q = min(q, o[k] / r[k]); }
            moved = true;
        }
    }
    if (!moved) { return vec4<f32>(c, 0.0); }
    o = select(o, o * q, o < vec3<f32>(0.0));
    return vec4<f32>(mul3(GAMUT_FROM_SRGB, o), 1.0);
}

// `Op::unclamped`: a working colour into the output, linear, before the final clamp.
fn gamut_op(g: GamutOp, c0: vec3<f32>) -> vec3<f32> {
    let railed = gamut_rail(g, c0);
    var c = railed.xyz;
    let o = mul3(g.to, c);
    let lo = min(o.x, min(o.y, o.z));
    let hi = max(o.x, max(o.y, o.z));
    if (railed.w == 0.0 && lo >= g.bound.w * hi && hi <= 1.0) { return o; }
    var lab = gamut_op_lab(c);
    var rho = gamut_op_reach(g, lab);
    if (g.bound.x > 0.5 && rho > g.bound.y) {
        let q = (gamut_bound_at(rho, g.bound.y, g.bound.z) - 1.0) / (rho - 1.0);
        var b = o;
        if (g.rail.w > 0.0) {
            let w = g.rail.w * max(hi, 1e-6);
            for (var k = 0u; k < 3u; k++) { b[k] = q * o[k] + (1.0 - q) * gamut_soft_max0(o[k], w); }
        } else {
            b = select(o, o * q, o < vec3<f32>(0.0));
        }
        c = mul3(g.back, b);
        lab = gamut_op_lab(c);
        rho = gamut_op_reach(g, lab);
    }
    if (gamut_line(lab).x <= 0.0) { return mul3(g.to, c); }
    let d = gamut_dir(lab);
    var p = mul3(g.to, c);
    if (rho > g.roll.x) { p = gamut_at(g.lms, lab.x, d, gamut_roll_by(rho, g.roll.x, g.roll.y, g.roll.z) / rho); }
    // in to a lower face along the straight line to gray
    let gray = gamut_at(g.lms, lab.x, d, 0.0).x;
    var back = 1.0;
    for (var k = 0u; k < 3u; k++) {
        if (p[k] < 0.0) { back = min(back, gray / (gray - p[k])); }
    }
    if (back < 1.0) { return vec3<f32>(gray) + back * (p - vec3<f32>(gray)); }
    return p;
}
