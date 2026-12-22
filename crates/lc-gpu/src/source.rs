//! The source stage of a render, before white balance (see [`lightcraft_pipeline::source_stage`]).

use super::*;

/// The patched, denoised image (see [`lightcraft_pipeline::source_stage`]) and the key to keep it
/// under: none when a patch couldn't be found, as a later render may find it. `None` when the
/// stage leaves `sampled` as it is.
pub(super) fn source_stage(cx: &mut Cx<'_>, sampled: &Buf, info: &SourceInfo, plan: &Plan<'_>) -> Option<(Buf, Option<u64>)> {
    let (patched, found) = patch_stage(cx, sampled, plan);
    let scale = lightcraft_pipeline::detail::out_per_orig(plan.px_per_long, plan.src_long, info.sensor_scale);
    let denoised = lightcraft_pipeline::detail::nr::nr_params(&plan.settings, scale).map(|_| {
        let copy = cx.copy(patched.as_ref().unwrap_or(sampled));
        denoise_sampled(cx, copy, plan, info)
    });
    denoised.or(patched).map(|b| (b, plan.nr_key.filter(|_| found)))
}

/// The image with its AI patches (`None`: no patch changes it), and whether every patch was found.
fn patch_stage(cx: &mut Cx<'_>, img: &Buf, plan: &Plan<'_>) -> (Option<Buf>, bool) {
    use lightcraft_geom::Point;
    let (w, h) = (plan.w, plan.h);
    let mut image = None;
    let mut found = true;
    for spot in plan.settings.spots.iter().filter(|s| s.is_ai()) {
        let opacity = (spot.opacity / 100.0).clamp(0.0, 1.0) as f32;
        let Some(placement) = spot.patch.as_ref().filter(|_| opacity > 0.0) else { continue };
        let Some(patch) = lightcraft_pipeline::patches::lookup_oriented(&placement.key, placement.orientation) else {
            found = false;
            continue;
        };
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
    (image, found)
}
