// A view draft shown straight from the GPU (`RenderRequest::to_texture`): the per-pixel stage's
// RGBA8 output repacked into rows of P[2] pixels (the texture copy's row alignment), with what the
// CPU would have read back: `Histogram::of_srgb8` (every P[3]-th pixel of every P[3]-th row) and
// the count of pixels the stage left unwritten (alpha not 255). P[0] = width, P[1] = height.
// bins: R, G, B and luma (256 each), then the sample count, then the unwritten count.

const PRESENT_BINS: u32 = 1026u;

var<workgroup> local_bins: array<atomic<u32>, 1026>;

@compute @workgroup_size(16, 16)
fn present_view(@builtin(global_invocation_id) g: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    for (var i = li; i < PRESENT_BINS; i += 256u) {
        atomicStore(&local_bins[i], 0u);
    }
    workgroupBarrier();
    if (g.x < P[0] && g.y < P[1]) {
        let p = src[g.y * P[0] + g.x];
        dst[g.y * P[2] + g.x] = p;
        if ((p >> 24u) != 255u) {
            atomicAdd(&local_bins[1025u], 1u);
        }
        if (g.x % P[3] == 0u && g.y % P[3] == 0u) {
            let r = p & 255u;
            let gr = (p >> 8u) & 255u;
            let b = (p >> 16u) & 255u;
            atomicAdd(&local_bins[r], 1u);
            atomicAdd(&local_bins[256u + gr], 1u);
            atomicAdd(&local_bins[512u + b], 1u);
            atomicAdd(&local_bins[768u + ((r * 54u + gr * 183u + b * 19u) >> 8u)], 1u);
            atomicAdd(&local_bins[1024u], 1u);
        }
    }
    workgroupBarrier();
    for (var i = li; i < PRESENT_BINS; i += 256u) {
        let v = atomicLoad(&local_bins[i]);
        if (v != 0u) {
            atomicAdd(&bins[i], v);
        }
    }
}
