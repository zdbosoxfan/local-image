//! The haze planes: airlight and depth reductions, morphology and RGB guidance.

use super::*;

/// Native airlight/depth reductions, morphology and RGB guidance. An undersized device
/// still uses the reference preparation; that hybrid stage is explicitly reported.
pub(super) fn haze_planes(cx: &mut Cx<'_>, lin: &Buf, w: usize, h: usize, scale: f32) -> (Arc<Buf>, Arc<Buf>) {
    use lightcraft_pipeline::detail::haze;
    let n = w * h;
    if !cx.gpu.fits(n * 9) {
        crate::record_cpu_stage("haze preparation");
        let hz = haze::haze_plane(&cx.read_rgb(lin, w, h), scale);
        let buf = cx.gpu.buffer(n * 2);
        let positive = cx.gpu.upload(&hz.positive.data);
        let negative = cx.gpu.upload(&hz.negative.data);
        cx.copy_into(&positive, &buf, 0);
        cx.copy_into(&negative, &buf, n);
        let air = cx.gpu.upload(&[hz.air[0], hz.air[1], hz.air[2], hz.distance]);
        return (Arc::new(buf), Arc::new(air));
    }
    let (w1, w2) = haze::windows(scale);
    let raw_dark = cx.gpu.buffer(n);
    map(cx, "haze_dark", n, &[0], [Some(lin), None, None], &raw_dark);
    let dark = extrema(cx, &raw_dark, w, h, w1, false);
    let zero = cx.zeroed(1);
    let crit = haze_quantile(cx, &dark, lin, n, 0, &zero);
    let crit_b = haze_quantile(cx, &dark, lin, n, 1, &crit);
    let criteria = cx.gpu.buffer(2);
    cx.copy_into(&crit, &criteria, 0);
    cx.copy_into(&crit_b, &criteria, 1);
    let groups = groups1(n);
    let count = (groups[0] * groups[1]) as usize;
    let sums = cx.gpu.buffer(count * 4);
    map(cx, "haze_air_sum", n, &[], [Some(&dark), Some(lin), Some(&criteria)], &sums);
    let sums = reduce_haze(cx, sums, count, 4, "haze_air_reduce");
    let air = cx.gpu.buffer(4);
    map(cx, "haze_air_finish", 1, &[], [Some(&sums), Some(&crit), None], &air);
    drop((raw_dark, dark, crit, crit_b, criteria, sums));
    let raw = cx.gpu.buffer(n);
    map(cx, "haze_dark", n, &[1], [Some(lin), Some(&air), None], &raw);
    let low = extrema(cx, &raw, w, h, w1, false);
    let positive = extrema(cx, &low, w, h, w1, true);
    let high = extrema(cx, &raw, w, h, w1, true);
    let negative = extrema(cx, &high, w, h, w1, false);
    drop((raw, low, high));
    cx.flush();
    let guide_moments = cx.gpu.buffer(n * 9);
    map(cx, "haze_guide_moments", n, &[], [Some(lin), None, None], &guide_moments);
    let guide_stats = box_mean(cx, &guide_moments, w, h, 9, w2);
    drop(guide_moments);
    cx.flush();
    let positive = guided_rgb(cx, lin, &guide_stats, &positive, w, h, w2);
    let negative = guided_rgb(cx, lin, &guide_stats, &negative, w, h, w2);
    let buf = cx.gpu.buffer(n * 2);
    cx.copy_into(&positive, &buf, 0);
    cx.copy_into(&negative, &buf, n);
    (Arc::new(buf), Arc::new(air))
}
fn reduce_haze(cx: &mut Cx<'_>, mut sums: Buf, mut count: usize, nc: usize, name: &str) -> Buf {
    while count > 1 {
        let groups = groups1(count);
        let len = (groups[0] * groups[1]) as usize;
        let out = cx.gpu.buffer(len * nc);
        map(cx, name, count, &[], [Some(&sums), None, None], &out);
        sums = out;
        count = len;
    }
    sums
}
fn haze_quantile(cx: &mut Cx<'_>, dark: &Buf, img: &Buf, n: usize, phase: u32, criterion: &Buf) -> Buf {
    if phase == 0 {
        let scratch = cx.copy(dark);
        haze_select(cx, &scratch, n, phase, criterion)
    } else {
        let groups = groups1(n);
        let count = (groups[0] * groups[1]) as usize;
        let sums = cx.gpu.buffer(count * 2);
        // Brightness compaction uses read-only input bindings; selection owns its scratch.
        map(cx, "haze_count", n, &[], [Some(dark), None, Some(criterion)], &sums);
        let prefix = haze_scan(cx, &sums, count);
        let criteria = cx.gpu.buffer(1 + prefix.len);
        cx.copy_into(criterion, &criteria, 0);
        cx.copy_into(&prefix, &criteria, 1);
        let scratch = cx.gpu.buffer(n);
        map(cx, "haze_bright_fill", n, &[], [Some(dark), Some(img), Some(&criteria)], &scratch);
        let total = cx.slice(&prefix, count * 2, 1);
        haze_select(cx, &scratch, n, phase, &total)
    }
}

// Hierarchical exclusive vec2<u32> scan. Counts are bit-preserved in storage words.
// Every level stays on device; even a 24 MP selection has no scalar readback/wait.
fn haze_scan(cx: &mut Cx<'_>, counts: &Buf, n: usize) -> Buf {
    let groups = groups1(n);
    let ng = (groups[0] * groups[1]) as usize;
    let scanned = cx.gpu.buffer(2 * (n + ng));
    map(cx, "haze_scan_blocks", n, &[], [Some(counts), None, None], &scanned);
    if ng == 1 {
        return scanned;
    }
    let totals = cx.slice(&scanned, 2 * n, 2 * ng);
    let group_prefix = haze_scan(cx, &totals, ng);
    let out = cx.gpu.buffer(2 * (n + 1));
    map(cx, "haze_scan_add", n + 1, &[n as u32, ng as u32], [Some(&scanned), Some(&group_prefix), None], &out);
    out
}

pub(super) fn haze_select(cx: &mut Cx<'_>, scratch: &Buf, n: usize, phase: u32, total: &Buf) -> Buf {
    let out = cx.gpu.buffer(1);
    if n <= 65536 {
        map(cx, "haze_quick_select", 1, &[n as u32, phase, 0], [None, Some(scratch), Some(total)], &out);
        return out;
    }
    let mut state = cx.gpu.buffer(16);
    map(cx, "haze_select_init", 1, &[n as u32, phase], [None, Some(scratch), Some(total)], &state);
    let groups = groups1(n);
    let ng = (groups[0] * groups[1]) as usize;
    let counts = cx.gpu.buffer(2 * ng);
    let lists = cx.gpu.buffer(2 * n);
    let unused = cx.gpu.buffer(1);
    // Eight exact parallel partitions reduce typical full-size intervals by orders
    // of magnitude. The remaining reference selector has no iteration cap: unusual
    // pivot distributions still produce the exact result, rather than an estimate.
    for _ in 0..8 {
        let prepared = cx.gpu.buffer(16);
        map(cx, "haze_select_prepare", 1, &[], [Some(&state), Some(scratch), None], &prepared);
        map(cx, "haze_partition_count", n, &[], [Some(scratch), Some(&prepared), None], &counts);
        let prefix = haze_scan(cx, &counts, ng);
        map(cx, "haze_partition_fill", n, &[], [Some(scratch), Some(&prepared), Some(&prefix)], &lists);
        let split = cx.gpu.buffer(16);
        map(cx, "haze_partition_split", 1, &[ng as u32, n as u32], [Some(&lists), Some(&prepared), Some(&prefix)], &split);
        map(cx, "haze_select_swap", n, &[n as u32], [Some(&split), Some(scratch), Some(&lists)], &unused);
        let next = cx.gpu.buffer(16);
        map(cx, "haze_select_commit", 1, &[], [Some(&split), Some(scratch), None], &next);
        state = next;
    }
    map(cx, "haze_quick_select", 1, &[0, 0, 1], [Some(&state), Some(scratch), None], &out);
    out
}
