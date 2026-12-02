//! Scoped, test-only snapshots. Ordinary renders retain no snapshots. A dump does not change process environment or GPU state.
//! Inside a `Scope`, the tone-equalizer EIGF is recomputed on the CPU stage by stage and each
//! stage's float words are compared with the device buffers.
use crate::ctx::Buf;
use crate::render::Cx;
use li_raster::GrayFrame;
use std::cell::RefCell;

struct Snapshot {
    label: String,
    cpu: Vec<f32>,
    gpu: Vec<f32>,
    w: usize,
    nc: usize,
}
thread_local! {
    static SNAPSHOTS: RefCell<Option<Vec<Snapshot>>> = const { RefCell::new(None) };
    // CPU result of the tone-equalizer EIGF iterations traced so far.
    static REFERENCE: RefCell<Option<GrayFrame>> = const { RefCell::new(None) };
}
pub(crate) struct Scope;
impl Scope {
    pub(crate) fn new() -> Self {
        SNAPSHOTS.with(|v| *v.borrow_mut() = Some(Vec::new()));
        Self
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        SNAPSHOTS.with(|v| *v.borrow_mut() = None);
    }
}
fn enabled() -> bool {
    SNAPSHOTS.with(|v| v.borrow().is_some())
}
fn record(label: &str, cpu: &[f32], gpu: &[f32], w: usize, nc: usize) {
    SNAPSHOTS.with(|v| {
        if let Some(snapshots) = &mut *v.borrow_mut() {
            snapshots.push(Snapshot { label: label.to_owned(), cpu: cpu.to_vec(), gpu: gpu.to_vec(), w, nc });
        }
    });
}
pub(crate) fn dump(w: usize, h: usize, points: &[(usize, usize)]) {
    SNAPSHOTS.with(|v| {
        let mut snapshots = v.borrow_mut();
        let Some(snapshots) = snapshots.as_mut() else { return };
        for &(x, y) in points {
            eprintln!("toneeq pixel ({x}, {y}) intermediate dump:");
            for s in snapshots.iter() {
                let sh = s.cpu.len() / (s.w * s.nc);
                // Lower corner of the reference's corner-aligned interpolation.
                let sx = ((x as f32 / w as f32 * s.w as f32) as usize).min(s.w - 1);
                let sy = ((y as f32 / h as f32 * sh as f32) as usize).min(sh - 1);
                for ch in 0..s.nc {
                    let i = (sy * s.w + sx) * s.nc + ch;
                    let (p, q) = (s.cpu[i], s.gpu[i]);
                    eprintln!(
                        "  {} {}x{} ({sx}, {sy}) ch{ch}: CPU={p:.9e} [{:08x}] GPU={q:.9e} [{:08x}]",
                        s.label,
                        s.w,
                        sh,
                        p.to_bits(),
                        q.to_bits()
                    );
                }
            }
        }
        snapshots.clear();
    });
}

/// The CPU reference of one tone-equalizer EIGF; dropping it ends the trace.
pub(crate) struct Reference;
impl Reference {
    /// Starts the reference from the compensated luminance when a `Scope` is open.
    pub(crate) fn begin(cx: &mut Cx<'_>, lin: &Buf, lum: &Buf, w: usize, h: usize, gain: f32, slope: f32) -> Self {
        if enabled() {
            let rgb = cx.read_rgb(lin, w, h);
            let words = crate::render::rgb_words(&rgb);
            difference("linear RGB input", words, words, w, 3);
            eprintln!("toneeq compensation gain={gain:.9e} [{:08x}] slope={slope:.9e} [{:08x}]", gain.to_bits(), slope.to_bits());
            let cpu = rgb.map(|c| {
                let n = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt() * gain;
                ((n - 0.0625) * slope + 0.0625).max(2f32.powi(-16))
            });
            let actual: Vec<f32> = cx.read(lum, w * h);
            difference("compensated luminance", &cpu.data, &actual, w, 1);
            REFERENCE.with(|r| *r.borrow_mut() = Some(cpu));
        }
        Self
    }
}
impl Drop for Reference {
    fn drop(&mut self) {
        REFERENCE.with(|r| *r.borrow_mut() = None);
    }
}

/// Device buffers and parameters of one EIGF iteration.
pub(crate) struct Iteration<'a> {
    pub(crate) iteration: usize,
    pub(crate) iterations: usize,
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) dim: (usize, usize),
    pub(crate) sigma: f32,
    pub(crate) eps: f32,
    pub(crate) scale: f32,
    pub(crate) geometric: bool,
    pub(crate) guidance: &'a Buf,
    pub(crate) ds: &'a Buf,
    pub(crate) guide: &'a Buf,
    pub(crate) moments: &'a Buf,
    pub(crate) gaussian: &'a Buf,
    pub(crate) av: &'a Buf,
    pub(crate) out: &'a Buf,
}

/// Reads an iteration's input while a reference is traced.
pub(crate) fn iteration_input(cx: &mut Cx<'_>, out: &Buf, w: usize, h: usize, iteration: usize) -> Option<Vec<f32>> {
    REFERENCE.with(|r| {
        r.borrow().as_ref().map(|cpu| {
            let actual = cx.read(out, w * h);
            difference(&format!("iteration {} input", iteration + 1), &cpu.data, &actual, w, 1);
            actual
        })
    })
}

/// Recomputes one iteration on the CPU and compares every stage with the device buffers.
pub(crate) fn iteration(cx: &mut Cx<'_>, it: Iteration<'_>, actual_input: Option<Vec<f32>>) {
    let Some(cpu) = REFERENCE.with(|r| r.borrow_mut().take()) else { return };
    let Iteration { iteration, iterations, w, h, dim, sigma, eps, scale, geometric, guidance, ds, guide, moments, gaussian, av, out } = it;
    let dn = dim.0 * dim.1;
    use lightcraft_pipeline::eigf;
    eprintln!("toneeq EIGF iteration {}: {}x{}, downsample {}x{}, sigma={sigma}, eps={eps}", iteration + 1, w, h, dim.0, dim.1);
    let ds_cpu = eigf::interpolate(&cpu.data, w, h, dim.0, dim.1, 1);
    let mask_cpu: Vec<_> = cpu.data.iter().map(|v| v.log2().floor().exp2().clamp(2f32.powi(-14), 4.0)).collect();
    let mask_gpu: Vec<f32> = cx.read(guidance, w * h);
    if let Some(actual_input) = &actual_input {
        for (i, (p, q)) in mask_cpu.iter().zip(&mask_gpu).enumerate().filter(|(_, (p, q))| p != q).take(32) {
            let v = cpu.data[i];
            let actual = actual_input[i];
            let cpu_on_gpu = actual.log2().floor().exp2().clamp(2f32.powi(-14), 4.0);
            eprintln!(
                "  bin ({}, {}) CPU input={v:.9e} [{:08x}] log2={:.9e}, GPU input={actual:.9e} [{:08x}] CPU log2(GPU input)={:.9e}, CPU bin={p:.9e} GPU bin={q:.9e} CPU bin(GPU input)={cpu_on_gpu:.9e}",
                i % w,
                i / w,
                v.to_bits(),
                v.log2(),
                actual.to_bits(),
                actual.log2()
            );
        }
    }
    let guide_cpu = eigf::interpolate(&mask_cpu, w, h, dim.0, dim.1, 1);
    let moments_cpu: Vec<_> = guide_cpu.iter().zip(&ds_cpu).flat_map(|(&g, &m)| [g, g * g, m, m * g]).collect();
    let mut min = [1e7f32; 4];
    let mut max = [0f32; 4];
    for pix in moments_cpu.as_chunks::<4>().0 {
        for ch in 0..4 {
            min[ch] = min[ch].min(pix[ch]);
            max[ch] = max[ch].max(pix[ch]);
        }
    }
    let mut avg = eigf::gaussian(&moments_cpu, dim.0, dim.1, 4, (sigma / scale).max(1.0), &min, &max);
    let gaussian_cpu = avg.clone();
    for pix in avg.as_chunks_mut::<4>().0 {
        pix[1] -= pix[0] * pix[0];
        pix[3] -= pix[0] * pix[2];
    }
    let avg = eigf::interpolate(&avg, dim.0, dim.1, w, h, 4);
    let mut p = eigf::Params::new(sigma, eps);
    p.iterations = 1;
    p.quantization = 1.0;
    p.geometric = geometric && iteration + 1 == iterations;
    let result = eigf::filter(&cpu, p);
    for (label, expected, buffer, count, width, channels) in [
        ("downsample", &ds_cpu, ds, dn, dim.0, 1),
        ("quantized guidance", &mask_cpu, guidance, w * h, w, 1),
        ("resampled guidance", &guide_cpu, guide, dn, dim.0, 1),
        ("moments", &moments_cpu, moments, dn * 4, dim.0, 4),
        ("Gaussian moments", &gaussian_cpu, gaussian, dn * 4, dim.0, 4),
        ("variance/covariance", &avg, av, w * h * 4, w, 4),
        ("filtered", &result.data, out, w * h, w, 1),
    ] {
        let actual: Vec<f32> = cx.read(buffer, count);
        difference(&format!("iteration {} {label}", iteration + 1), expected, &actual, width, channels);
    }
    REFERENCE.with(|r| *r.borrow_mut() = Some(result));
}

fn difference(label: &str, cpu: &[f32], gpu: &[f32], w: usize, nc: usize) {
    record(label, cpu, gpu, w, nc);
    let mut worst = Vec::new();
    let mut changed = 0usize;
    for (i, (&p, &q)) in cpu.iter().zip(gpu).enumerate() {
        if p.to_bits() == q.to_bits() {
            continue;
        }
        changed += 1;
        let d = (p - q).abs();
        let at = worst.iter().position(|&(error, _, _, _)| d > error).unwrap_or(worst.len());
        if at < 8 {
            worst.insert(at, (d, i, p, q));
            worst.truncate(8);
        }
    }
    eprintln!("toneeq {label}: {changed}/{} changed scalars", cpu.len());
    for (d, i, p, q) in worst {
        let pixel = i / nc;
        eprintln!("  ({}, {}) ch{} CPU={p:.9e} [{:08x}] GPU={q:.9e} [{:08x}] delta={d:.9e}", pixel % w, pixel / w, i % nc, p.to_bits(), q.to_bits());
    }
}
