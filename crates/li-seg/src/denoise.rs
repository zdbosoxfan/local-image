//! AI Denoise: RawNIND UtNet2 (Bayer and linear Rec.2020) and NIND UNet from darktable-ai.
//! Greycard's learned raw denoise, the other raw choice, is in [`greycard`].
//! The GPU runs the darktable-ai models; this module holds their contracts, the tiler and gain matching it
//! uses, model package installs, and a CPU `tract` runner for single tiles that checks custom
//! models and serves as the reference for GPU output.
//!
//! The official variants keep their exported static shapes: 512 for RawNIND, 768 for NIND.
//! RawNIND takes either un-white-balanced packed RGGB or white-balanced linear Rec.2020;
//! NIND takes display RGB in [0,1]. The Bayer head returns camera RGB at 2× spatial size.
//! RawNIND outputs are gain-matched once over the whole image, preserving channel ratios.
//!
//! Tiling/gain matching follow darktable-ai's demo at release-5.6.0
//! (6bcd41c6f296ca692e6f845b25cf7cdb8148305c; GPL-3.0), updated against
//! f1a46e2d3feebc917a94f14705d128316fcf8114. Feathered overlapping interiors replace
//! hard core stitching. See docs/PORTS.md and licenses/darktable-ai-NOTICE.md.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use tract_onnx::prelude::*;

pub mod greycard;

/// Pixels at a tile's inner edge that get no weight at all (the network's border is the least
/// reliable part of a tile).
pub const MARGIN: usize = 8;

/// The run was cancelled through the progress callback: the shared job error, so a cancelled
/// denoise reads like every other cancelled job.
pub use lightcraft_sysmem::jobs::Cancelled;

type Runner = dyn Fn(Tensor) -> TractResult<TVec<TValue>> + Send + Sync;

/// A denoise model loaded on the CPU with `tract`, run one tile at a time (cheap to clone).
#[derive(Clone)]
pub struct Denoiser {
    tile: usize,
    kind: Variant,
    run: Arc<Runner>,
}

impl std::fmt::Debug for Denoiser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Denoiser").field("tile", &self.tile).finish()
    }
}

impl Denoiser {
    /// Load one official variant at its exported shape. All callers share this contract.
    pub fn load_variant(path: &Path, kind: Variant) -> Result<Self> {
        Self::load_at(path, kind, kind.tile())
    }

    /// A custom restoration graph using the selected color contract and square tile.
    pub fn load_at(path: &Path, kind: Variant, tile: usize) -> Result<Self> {
        let onnx = tract_onnx::onnx();
        let proto = onnx.proto_model_for_path(path)?;
        let model = onnx.model_for_proto_model(&proto)?;
        Self::from_model_at(model, kind, tile)
    }

    pub(crate) fn from_model_at(model: InferenceModel, kind: Variant, tile: usize) -> Result<Self> {
        ensure!((32..=1024).contains(&tile) && tile.is_multiple_of(16), "restoration tile must be 32–1024 and a multiple of 16");
        crate::init_executor();
        let plan =
            model.with_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), tvec!(1, kind.channels(), tile, tile)))?.into_optimized()?.into_runnable()?;
        Ok(Self { tile, kind, run: Arc::new(move |t| plan.run(tvec!(t.into()))) })
    }

    pub fn tile(&self) -> usize {
        self.tile
    }

    /// One CHW tile (`3 × tile × tile` values) through the model.
    pub fn run_tile(&self, chw: &[f32]) -> Result<Vec<f32>> {
        let t = self.tile;
        let input = tract_ndarray::Array4::from_shape_vec((1, self.kind.channels(), t, t), chw.to_vec())?;
        let out = (self.run)(input.into())?;
        let v = out.first().context("the model returned nothing")?.to_plain_array_view::<f32>()?;
        Ok(v.iter().copied().collect())
    }
}

/// Mirror index: `i` reflected into `0..n` (any distance outside, `n ≥ 1`).
fn mirror(i: isize, n: usize) -> usize {
    if n == 1 {
        return 0;
    }
    let p = 2 * (n as isize - 1);
    let m = i.rem_euclid(p);
    (if m < n as isize { m } else { p - m }) as usize
}

/// Tile origins along an axis of `n` px (`n ≥ tile`): every `tile − overlap` px, the last one
/// ending exactly at `n`.
pub fn tile_starts(n: usize, tile: usize, overlap: usize) -> Vec<usize> {
    if n <= tile {
        return vec![0];
    }
    let step = tile - overlap;
    let mut v: Vec<usize> = (0..).map(|i| i * step).take_while(|s| s + tile < n).collect();
    v.push(n - tile);
    v.dedup();
    v
}

fn smoothstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Weight of position `i` (0..tile) in a tile: 0 over the first [`MARGIN`] px of an inner edge,
/// rising smoothly to 1 at `overlap`; 1 along the image's own border (`lead` / `trail`: whether a
/// neighbouring tile overlaps that side).
pub fn axis_weight(i: usize, tile: usize, overlap: usize, lead: bool, trail: bool) -> f32 {
    let margin = MARGIN.min(overlap / 4);
    let ramp = |d: usize| if d < margin { 0.0 } else { smoothstep(((d - margin) as f32 + 0.5) / (overlap - margin) as f32) };
    let mut w = 1.0;
    if lead && i < overlap {
        w *= ramp(i);
    }
    if trail && tile - 1 - i < overlap {
        w *= ramp(tile - 1 - i);
    }
    w
}

/// Scale `out` so its mean is `target` (one gain for the whole image; sign-preserving, as
/// upstream: an output at a negative learned gain comes back positive), then clip negatives. A
/// degenerate (zero-mean) output is left at its own scale.
pub fn match_gain(out: &mut [[f32; 3]], target: f64) {
    let m = out.iter().map(|p| p.iter().map(|v| *v as f64).sum::<f64>()).sum::<f64>() / (out.len().max(1) * 3) as f64;
    let g = if m.abs() < 1e-12 || !m.is_finite() { 1.0 } else { (target / m) as f32 };
    for p in out.iter_mut() {
        for c in p.iter_mut() {
            *c = (*c * g).max(0.0);
        }
    }
}

/// Scalar gain in the source sampling domain. A Bayer sensor samples green twice as often;
/// comparing its mean to an unweighted RGB mean changes exposure even for an exact demosaic.
/// Sample the RGGB output's matching photosites, retaining one gain for every colour.
pub fn match_variant_gain(out: &mut [[f32; 3]], input: &[f32], kind: Variant, width: usize) {
    let target = input.iter().map(|v| v.max(0.) as f64).sum::<f64>() / input.len().max(1) as f64;
    if kind == Variant::Bayer {
        let m = out
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let c = match ((i / width) % 2, (i % width) % 2) {
                    (0, 0) => 0,
                    (1, 1) => 2,
                    _ => 1,
                };
                p[c] as f64
            })
            .sum::<f64>()
            / out.len().max(1) as f64;
        let g = if m.abs() > 1e-6 * target.abs() { (target / m) as f32 } else { 1. };
        for p in out {
            for v in p {
                *v = (*v * g).max(0.);
            }
        }
    } else if kind == Variant::Linear {
        match_gain(out, target);
    }
}

/// Read entry `name` from a zip archive (stored or deflated), at most `limit` bytes.
pub fn zip_entry(zip: &[u8], name: &str, limit: usize) -> Result<Vec<u8>> {
    let u16_at = |o: usize| -> Result<usize> { zip.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize).context("truncated zip") };
    let u32_at = |o: usize| -> Result<usize> { zip.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).context("truncated zip") };
    // end of central directory: the last `PK\5\6` within the trailing comment's reach
    let lo = zip.len().saturating_sub(22 + 65535);
    let eocd = (lo..zip.len().saturating_sub(21)).rev().find(|&i| zip[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]).context("not a zip archive")?;
    let (count, mut p) = (u16_at(eocd + 10)?, u32_at(eocd + 16)?);
    for _ in 0..count {
        if u32_at(p)? != 0x0201_4b50 {
            bail!("damaged zip directory");
        }
        let (method, csize, usize_, nlen, xlen, clen, local) =
            (u16_at(p + 10)?, u32_at(p + 20)?, u32_at(p + 24)?, u16_at(p + 28)?, u16_at(p + 30)?, u16_at(p + 32)?, u32_at(p + 42)?);
        let entry = zip.get(p + 46..p + 46 + nlen).context("truncated zip")?;
        p += 46 + nlen + xlen + clen;
        if entry != name.as_bytes() {
            continue;
        }
        if usize_ > limit {
            bail!("{name} is larger than expected");
        }
        if u32_at(local)? != 0x0403_4b50 {
            bail!("damaged zip entry {name}");
        }
        let start = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
        let data = zip.get(start..start + csize).context("truncated zip")?;
        return match method {
            0 => Ok(data.to_vec()),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, limit).map_err(|e| anyhow::anyhow!("could not unpack {name}: {e:?}")),
            m => bail!("{name} uses an unsupported zip compression ({m})"),
        };
    }
    bail!("{name} is not in the package")
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Install a downloaded model package: extract the model `spec` names (a
/// [`Task::Denoise`](crate::Task::Denoise) entry), check its size and SHA-256, and write it to
/// `dest` (through a temporary file, so `dest` is either complete or absent). Leaves `pkg` alone.
pub fn install_package(pkg: &Path, spec: &crate::ModelSpec, dest: &Path) -> Result<()> {
    let crate::Task::Denoise { inner, inner_bytes, inner_sha256, .. } = spec.task else { bail!("{} is not a packaged model", spec.id) };
    let zip = std::fs::read(pkg).with_context(|| format!("Could not read {}", pkg.display()))?;
    if zip.len() as u64 != spec.bytes || sha256_hex(&zip) != spec.sha256 {
        bail!("invalid denoiser package size or SHA-256");
    }
    let bytes = zip_entry(&zip, inner, inner_bytes as usize)?;
    if bytes.len() as u64 != inner_bytes || sha256_hex(&bytes) != inner_sha256 {
        bail!("The model in the package does not match the expected file (size or checksum).");
    }
    let dir = dest.parent().context("destination has no folder")?;
    std::fs::create_dir_all(dir)?;
    li_fs::write_atomic(dest, &bytes)?;
    Ok(())
}

/// Verify and extract every member of an official denoiser bundle. Readiness requires all files.
/// If publication fails, verified members already published may remain for a repair retry;
/// temporary files are removed and a partial bundle is never considered ready.
pub fn install_bundle(pkg: &Path, spec: &crate::ModelSpec, dir: &Path) -> Result<()> {
    let mut companions = Vec::new();
    if !spec.companions.is_empty() {
        let zip = std::fs::read(pkg)?;
        if zip.len() as u64 != spec.bytes || sha256_hex(&zip) != spec.sha256 {
            bail!("invalid denoiser package size or SHA-256");
        }
        let crate::Task::Denoise { companion_inners, .. } = spec.task else { bail!("not a denoise bundle") };
        ensure!(companion_inners.len() == spec.companions.len(), "invalid bundle members");
        for (file, inner) in spec.companions.iter().zip(companion_inners) {
            let bytes = zip_entry(&zip, inner, file.bytes as usize)?;
            if bytes.len() as u64 != file.bytes || sha256_hex(&bytes) != file.sha256 {
                bail!("invalid companion size or SHA-256");
            }
            companions.push((crate::companion_path(dir, file.file), bytes));
        }
    }
    install_package(pkg, spec, &crate::model_path(dir, spec))?;
    for (dest, bytes) in companions {
        li_fs::write_atomic(&dest, &bytes)?;
    }
    Ok(())
}

/// Id of the denoise model in [`crate::MODELS`].
pub const DENOISE_ID: &str = "rawdenoise-nind";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Variant {
    Bayer,
    Linear,
    Rgb,
}
impl Variant {
    pub fn channels(self) -> usize {
        if self == Self::Bayer { 4 } else { 3 }
    }
    pub fn scale(self) -> usize {
        if self == Self::Bayer { 2 } else { 1 }
    }
    pub fn tile(self) -> usize {
        if self == Self::Rgb { 768 } else { 512 }
    }
    pub fn file(self) -> &'static str {
        match self {
            Self::Bayer => "rawdenoise-nind-bayer.onnx",
            Self::Linear => "rawdenoise-nind-linear.onnx",
            Self::Rgb => "denoise-nind.onnx",
        }
    }
    pub fn spec(self) -> &'static crate::ModelSpec {
        if self == Self::Rgb { crate::Group::RgbDenoise.official() } else { crate::Group::RawDenoise.official() }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn package_write_fault_keeps_old_model_and_cleans_staging() {
        let model = b"verified denoiser fixture";
        let zip = zip_of(&[("model.onnx", model, false)]);
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let spec = crate::ModelSpec {
            bytes: zip.len() as u64,
            sha256: leak(sha256_hex(&zip)),
            companions: &[],
            task: crate::Task::Denoise { inner: "model.onnx", inner_bytes: model.len() as u64, inner_sha256: leak(sha256_hex(model)), companion_inners: &[] },
            ..*crate::spec(DENOISE_ID).unwrap()
        };
        let dir = std::env::temp_dir().join(format!("denoise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pkg = dir.join("package.dtmodel");
        let dest = dir.join("model.onnx");
        std::fs::write(&pkg, &zip).unwrap();
        std::fs::write(&dest, b"previous model").unwrap();
        {
            let _fault = li_fs::fail_writes_after(3);
            assert!(install_package(&pkg, &spec, &dest).is_err());
        }
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous model");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let before = li_fs::syncs_on_this_thread();
        install_package(&pkg, &spec, &dest).unwrap();
        assert!(li_fs::syncs_on_this_thread() > before);
        assert_eq!(std::fs::read(&dest).unwrap(), model);
        assert_eq!(std::fs::read(&pkg).unwrap(), zip);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ds2_bundle_publish_error_cleans_companion_part_and_repair_replaces_files() {
        let model = b"main model";
        let companion = b"companion model";
        let zip = zip_of(&[("main.onnx", model, false), ("extra.onnx", companion, false)]);
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let members: &'static [crate::Companion] = Box::leak(
            vec![crate::Companion { file: "ds2-extra.onnx", bytes: companion.len() as u64, sha256: leak(sha256_hex(companion)), url: "" }].into_boxed_slice(),
        );
        let spec = crate::ModelSpec {
            file: "ds2-main.onnx",
            bytes: zip.len() as u64,
            sha256: leak(sha256_hex(&zip)),
            companions: members,
            task: crate::Task::Denoise {
                inner: "main.onnx",
                inner_bytes: model.len() as u64,
                inner_sha256: leak(sha256_hex(model)),
                companion_inners: &["extra.onnx"],
            },
            ..*crate::spec(DENOISE_ID).unwrap()
        };
        let dir = std::env::temp_dir().join(format!("ds2-bundle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let package = dir.join("bundle.dtmodel");
        std::fs::write(&package, zip).unwrap();
        let dest = crate::companion_path(&dir, "ds2-extra.onnx");
        std::fs::create_dir_all(&dest).unwrap(); // force rename failure after writing companion
        let unpinned = crate::ModelSpec { sha256: "invalid", ..spec };
        assert!(install_bundle(&package, &unpinned, &dir).is_err());
        assert!(!crate::model_path(&dir, &spec).exists());
        assert!(install_bundle(&package, &spec, &dir).is_err());
        assert!(!dest.with_extension("onnx.part").exists());
        assert!(crate::verified_bytes(&dir, &spec).is_none());
        std::fs::remove_dir(&dest).unwrap();
        install_bundle(&package, &spec, &dir).unwrap();
        install_bundle(&package, &spec, &dir).unwrap(); // repair/reinstall replaces existing files
        assert_eq!(std::fs::read(&dest).unwrap(), companion);
        std::fs::remove_dir_all(dir).unwrap();
    }

    use super::*;

    fn img(w: usize, h: usize) -> Vec<[f32; 3]> {
        (0..w * h).map(|i| [((i % w) as f32 * 0.37).sin() * 0.2 + 0.3, ((i / w) as f32 * 0.21).cos() * 0.1 + 0.2, 0.05 + (i % 7) as f32 * 0.01]).collect()
    }

    fn all(_: usize, _: usize) -> bool {
        true
    }

    #[test]
    fn tiles_cover_the_axis_and_end_at_the_edge() {
        assert_eq!(tile_starts(256, 256, 32), vec![0]);
        assert_eq!(tile_starts(100, 256, 32), vec![0]);
        assert_eq!(tile_starts(500, 256, 32), vec![0, 224, 244]);
        for n in [257, 480, 481, 1000, 4000] {
            let s = tile_starts(n, 256, 32);
            assert_eq!(*s.last().unwrap() + 256, n);
            for p in s.windows(2) {
                assert!(p[1] > p[0] && p[0] + 256 >= p[1] + 32, "{n}: {s:?}");
            }
        }
    }

    #[test]
    fn inner_tile_edges_feather_and_image_borders_keep_full_weight() {
        // an inner edge starts at zero and ramps up; the image border keeps full weight
        assert_eq!(axis_weight(0, 256, 32, true, true), 0.0);
        assert!(axis_weight(20, 256, 32, true, true) > 0.0 && axis_weight(20, 256, 32, true, true) < 1.0);
        assert_eq!(axis_weight(128, 256, 32, true, true), 1.0);
        assert_eq!(axis_weight(0, 256, 32, false, true), 1.0);
        assert_eq!(axis_weight(255, 256, 32, true, false), 1.0);
    }

    #[test]
    fn linear_gain_is_matched_once_over_the_tiled_image() {
        let (w, h) = (520, 300);
        let mut src = img(w, h);
        // a dark, flat corner where a per-tile mean would be ~0
        for y in 0..64 {
            for x in 0..64 {
                src[y * w + x] = [0.0; 3];
            }
        }
        let pixels = src.as_flattened();
        for gain in [0.5f32, 3.0, -1.0] {
            let mut out = run_tiled_channels(pixels, 3, w, h, 256, 1, |t| Ok(t.iter().map(|v| v * gain).collect()), &all).unwrap();
            match_variant_gain(&mut out, pixels, Variant::Linear, w);
            for (a, b) in src.iter().zip(&out) {
                for c in 0..3 {
                    assert!((a[c] - b[c]).abs() < 1e-4, "gain {gain}: {a:?} {b:?}");
                }
            }
        }
        // a zero output stays put instead of blowing up
        let mut z = vec![[0.0f32; 3]; 4];
        match_gain(&mut z, 0.5);
        assert_eq!(z, vec![[0.0; 3]; 4]);
    }

    fn zip_of(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data, deflate) in entries {
            let body = if *deflate { miniz_oxide::deflate::compress_to_vec(data, 6) } else { data.to_vec() };
            let off = out.len() as u32;
            let method: u16 = if *deflate { 8 } else { 0 };
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0; 8]); // time, date, crc (not checked)
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&body);
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&[0; 8]);
            central.extend_from_slice(&(body.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0; 12]);
            central.extend_from_slice(&off.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out
    }

    #[test]
    fn zip_entries_unpack_and_the_package_is_checked() {
        let model: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
        let zip = zip_of(&[("pkg/config.json", b"{}", false), ("pkg/model_linear.onnx", &model, true)]);
        assert_eq!(zip_entry(&zip, "pkg/config.json", 100).unwrap(), b"{}");
        assert_eq!(zip_entry(&zip, "pkg/model_linear.onnx", 10_000).unwrap(), model);
        assert!(zip_entry(&zip, "pkg/model_linear.onnx", 100).is_err(), "over the limit");
        assert!(zip_entry(&zip, "nope", 100).is_err());

        let dir = std::env::temp_dir().join(format!("li-seg-pkg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pkg = dir.join("p.dtmodel");
        std::fs::write(&pkg, &zip).unwrap();
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let good = crate::ModelSpec {
            bytes: zip.len() as u64,
            sha256: leak(sha256_hex(&zip)),
            companions: &[],
            task: crate::Task::Denoise {
                companion_inners: &[],
                inner: "pkg/model_linear.onnx",
                inner_bytes: model.len() as u64,
                inner_sha256: leak(sha256_hex(&model)),
            },
            ..*crate::spec(DENOISE_ID).unwrap()
        };
        let dest = dir.join("segmentation").join("m.onnx");
        install_package(&pkg, &good, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), model);
        let bad = crate::ModelSpec {
            task: crate::Task::Denoise { companion_inners: &[], inner: "pkg/model_linear.onnx", inner_bytes: model.len() as u64, inner_sha256: "00" },
            ..good
        };
        let dest2 = dir.join("segmentation").join("m2.onnx");
        assert!(install_package(&pkg, &bad, &dest2).is_err());
        assert!(!dest2.exists(), "nothing is left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Sequential, bounded-memory tiling of RGB or packed Bayer input. A reflected context border
/// also surrounds the image itself; only reliable tile interiors contribute, feathered by
/// [`axis_weight`].
pub fn run_tiled_channels(
    pixels: &[f32],
    channels: usize,
    w: usize,
    h: usize,
    tile: usize,
    scale: usize,
    model: impl Fn(&[f32]) -> Result<Vec<f32>>,
    progress: &(dyn Fn(usize, usize) -> bool + Sync),
) -> Result<Vec<[f32; 3]>> {
    if w == 0
        || h == 0
        || !(channels == 3 || channels == 4)
        || pixels.len() != w.checked_mul(h).and_then(|n| n.checked_mul(channels)).unwrap_or(0)
        || tile < 32
        || !tile.is_multiple_of(16)
        || !(scale == 1 || scale == 2)
        || !pixels.iter().all(|v| v.is_finite())
    {
        bail!("invalid denoise input");
    }
    let halo = 64.min(tile / 4);
    let overlap = halo * 2;
    let (pw, ph) = (w + 2 * halo, h + 2 * halo);
    let xs = tile_starts(pw, tile, overlap);
    let ys = tile_starts(ph, tile, overlap);
    let (ow, oh, ot) = (w * scale, h * scale, tile * scale);
    let mut out = vec![[0.; 3]; ow * oh];
    let mut sums = vec![0.; ow * oh];
    let total = xs.len() * ys.len();
    let mut done = 0;
    for (ky, &oy) in ys.iter().enumerate() {
        for (kx, &ox) in xs.iter().enumerate() {
            if !progress(done, total) {
                return Err(Cancelled.into());
            }
            let mut chw = vec![0.; channels * tile * tile];
            for y in 0..tile {
                let sy = mirror((oy + y) as isize - halo as isize, h);
                for x in 0..tile {
                    let sx = mirror((ox + x) as isize - halo as isize, w);
                    for c in 0..channels {
                        chw[c * tile * tile + y * tile + x] = pixels[(sy * w + sx) * channels + c].max(0.);
                    }
                }
            }
            let output = model(&chw)?;
            if output.len() != 3 * ot * ot || !output.iter().all(|v| v.is_finite()) {
                bail!("denoiser returned invalid output");
            }
            for y in 0..ot {
                let dy = (oy * scale + y) as isize - (halo * scale) as isize;
                if dy < 0 || dy >= oh as isize {
                    continue;
                }
                let wy = axis_weight(y, ot, overlap * scale, ky > 0, ky + 1 < ys.len());
                for x in 0..ot {
                    let dx = (ox * scale + x) as isize - (halo * scale) as isize;
                    if dx < 0 || dx >= ow as isize {
                        continue;
                    }
                    let wt = wy * axis_weight(x, ot, overlap * scale, kx > 0, kx + 1 < xs.len());
                    let i = dy as usize * ow + dx as usize;
                    sums[i] += wt;
                    for c in 0..3 {
                        out[i][c] += wt * output[c * ot * ot + y * ot + x];
                    }
                }
            }
            done += 1;
        }
    }
    for (p, s) in out.iter_mut().zip(sums) {
        if s <= 0. {
            bail!("uncovered denoise pixel");
        }
        for c in p {
            *c /= s;
        }
    }
    if !progress(total, total) {
        return Err(Cancelled.into());
    }
    Ok(out)
}

#[cfg(test)]
mod variant_tests {
    use super::*;
    #[test]
    fn restoration_bayer_gain_preserves_exposure_and_white_balance() {
        let input = vec![0.1, 0.8, 0.8, 0.2];
        for scale in [3., -4.] {
            let mut out = vec![[0.1 * scale, 0.8 * scale, 0.2 * scale]; 4];
            match_variant_gain(&mut out, &input, Variant::Bayer, 2);
            for p in out {
                for (a, b) in p.into_iter().zip([0.1, 0.8, 0.2]) {
                    assert!((a - b).abs() < 1e-6);
                }
            }
        }
    }
    #[test]
    fn restoration_tiling_keeps_odd_edges_and_color_ratios() {
        for (w, h) in [(3, 7), (83, 61), (163, 117)] {
            let pixels: Vec<f32> = (0..w * h).flat_map(|i| [0.1 + (i % w) as f32 * 0.001, 0.2, 0.3]).collect();
            let out = run_tiled_channels(&pixels, 3, w, h, 64, 1, |t| Ok(t.to_vec()), &|_, _| true).unwrap();
            for (a, b) in pixels.as_chunks::<3>().0.iter().zip(out) {
                for c in 0..3 {
                    assert!((a[c] - b[c]).abs() < 2e-6);
                }
            }
        }
    }
    #[test]
    fn restoration_tiling_bayer_scale_and_cancellation() {
        let (w, h, t) = (83, 61, 64);
        let p = vec![0.3; w * h * 4];
        let out = run_tiled_channels(&p, 4, w, h, t, 2, |_| Ok(vec![0.3; 3 * t * t * 4]), &|_, _| true).unwrap();
        assert_eq!(out.len(), w * h * 4);
        assert!(out.iter().flatten().all(|v| (*v - 0.3).abs() < 1e-6));
        let cancelled = run_tiled_channels(&p, 4, w, h, t, 2, |_| panic!("cancel before inference"), &|_, _| false).unwrap_err();
        assert!(cancelled.is::<Cancelled>());
        assert_eq!(format!("{cancelled:#}"), lightcraft_sysmem::Cancelled.to_string(), "reported as every cancelled job is");
        let mut p = p;
        p[0] = f32::NAN;
        assert!(run_tiled_channels(&p, 4, w, h, t, 2, |_| panic!("invalid input"), &|_, _| true).is_err());
    }
}
