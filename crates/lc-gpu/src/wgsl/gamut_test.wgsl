// Compiled only in unit-test devices: `gamut_op` (a `GamutOp` in P after the count: the output
// matrix, its inverse, OkLab's LMS to the output, then `Op::shader`'s twelve numbers) and
// `gamut_scene` on a list of linear Rec. 2020 colours.
fn probe_m3(at: u32) -> array<vec3<f32>, 3> {
    return array<vec3<f32>, 3>(
        vec3<f32>(pf(at), pf(at + 1u), pf(at + 2u)),
        vec3<f32>(pf(at + 3u), pf(at + 4u), pf(at + 5u)),
        vec3<f32>(pf(at + 6u), pf(at + 7u), pf(at + 8u)),
    );
}
fn probe_v4(at: u32) -> vec4<f32> {
    return vec4<f32>(pf(at), pf(at + 1u), pf(at + 2u), pf(at + 3u));
}
@compute @workgroup_size(256)
fn gamut_probe(@builtin(global_invocation_id) g: vec3<u32>, @builtin(num_workgroups) ng: vec3<u32>) {
    let i = lin_index(g, ng);
    if (i >= pu(0u)) { return; }
    let d = vec3<f32>(a[3u * i], a[3u * i + 1u], a[3u * i + 2u]);
    let op = GamutOp(probe_m3(1u), probe_m3(10u), probe_m3(19u), probe_v4(28u), probe_v4(32u), probe_v4(36u));
    let o = gamut_op(op, d);
    let s = gamut_scene(d, SCENE_GAMUT_KNEE, SCENE_GAMUT_LIMIT);
    dst[6u * i] = o.x;
    dst[6u * i + 1u] = o.y;
    dst[6u * i + 2u] = o.z;
    dst[6u * i + 3u] = s.x;
    dst[6u * i + 4u] = s.y;
    dst[6u * i + 5u] = s.z;
}
