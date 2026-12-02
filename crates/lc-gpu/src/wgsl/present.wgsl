// A view draft shown straight from the GPU (`RenderRequest::to_texture`): the per-pixel stage's
// RGBA8 output repacked into rows of P[2] pixels (the texture copy's row alignment), counting into
// unwritten[0] the pixels the stage left unwritten (alpha not 255). P[0] = width, P[1] = height.

var<workgroup> local_unwritten: atomic<u32>;

@compute @workgroup_size(16, 16)
fn present_view(@builtin(global_invocation_id) g: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    if (li == 0u) {
        atomicStore(&local_unwritten, 0u);
    }
    workgroupBarrier();
    if (g.x < P[0] && g.y < P[1]) {
        let p = src[g.y * P[0] + g.x];
        dst[g.y * P[2] + g.x] = p;
        if ((p >> 24u) != 255u) {
            atomicAdd(&local_unwritten, 1u);
        }
    }
    workgroupBarrier();
    if (li == 0u) {
        let v = atomicLoad(&local_unwritten);
        if (v != 0u) {
            atomicAdd(&unwritten[0], v);
        }
    }
}
