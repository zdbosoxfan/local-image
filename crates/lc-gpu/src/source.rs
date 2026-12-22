//! The source stage of a render, before white balance (see [`lightcraft_pipeline::source_stage`]).

use super::*;

pub(super) fn patch_stage(cx: &mut Cx<'_>, img: &Buf, plan: &Plan<'_>) -> Option<Buf> {
    use lightcraft_geom::Point;
    let (w, h) = (plan.w, plan.h);
    let mut image = None;
    for spot in plan.settings.spots.iter().filter(|s| s.is_ai()) {
        let opacity = (spot.opacity / 100.0).clamp(0.0, 1.0) as f32;
        let Some(placement) = spot.patch.as_ref().filter(|_| opacity > 0.0) else { continue };
        let Some(patch) = lightcraft_pipeline::patches::lookup_oriented(&placement.key, placement.orientation) else { continue };
        let [x0, y0, x1, y1] = placement.rect;
        if patch.width == 0 || patch.height == 0 || x1 <= x0 || y1 <= y0 {
            continue;
        }
        let mut data = cx.gpu.upload(patch.data.as_flattened());
        let (mut pw, mut ph) = (patch.width, patch.height);
        let to_out = plan.frame.norm_to_out(w, h);
        let span = to_out.apply(Point::new(x0, y0)).dist(to_out.apply(Point::new(x1, y0))).max(1e-9);
        let shrink = (pw as f64 / span).floor() as usize;
        if shrink >= 2 {
            let (ow, oh) = (pw.div_ceil(shrink).max(1), ph.div_ceil(shrink).max(1));
            let shrunk = cx.gpu.buffer(ow * oh * 4);
            map(cx, "patch_shrink", ow * oh, &[pw as u32, ph as u32, shrink as u32, ow as u32], [None, Some(&data), None], &shrunk);
            data = shrunk;
            pw = ow;
            ph = oh;
        }
        let [a, b, c, d, e, f] = plan.frame.out_to_norm(w, h).0;
        let (sx, sy) = (pw as f64 / (x1 - x0), ph as f64 / (y1 - y0));
        let mut block = vec![w as u32, pw as u32, ph as u32, opacity.to_bits()];
        block.extend([a * sx, b * sy, c * sx, d * sy, (e - x0) * sx, (f - y0) * sy].map(|v| (v as f32).to_bits()));
        let out = cx.gpu.buffer(w * h * 3);
        map(cx, "patch_apply", w * h, &block, [Some(image.as_ref().unwrap_or(img)), Some(&data), None], &out);
        image = Some(out);
    }
    image
}
