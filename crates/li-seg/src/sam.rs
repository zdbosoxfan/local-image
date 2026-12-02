//! Objects: Segment Anything 2.1 (Hiera small, the onnx-community export) from clicks and boxes,
//! for the Object Selection tool ([`select`]) and the sky's outline. The image is embedded once,
//! then every prompt is one decoder call of a few milliseconds, so clicking an object feels
//! instant. Runs on ONNX Runtime only.
//!
//! Ported from Greycard's `crates/greycard-ai/src/sam.rs` (GPL-3.0-or-later, Jess Olmstead; see
//! `docs/PORTS.md`): the decoder's inputs, one object a call (a box with the clicks inside it,
//! or the clicks in no box), the best of three candidates, no Core ML, and the basic graph
//! optimisation the export needs.

use std::ffi::CStr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use li_matte::color_line::resampled;

use crate::ort::{self, Data, Optimise, Session, Tensor};
use crate::sky::{MEAN, STD};
use crate::{ArtifactIdentity, ModelSpec, companion_path, installed_bytes, verified_bytes};

/// The model's square: the image is stretched to it.
pub(crate) const SIZE: usize = 1024;
/// The decoder's mask side, over the same stretched square.
const MASK: usize = 256;

// Objects: SAM 2.1 Hiera small (Meta), the onnx-community export. Values from Greycard's
// `crates/greycard-ai/src/registry.rs` (`SAM`); the `.onnx_data` files keep the names the
// graphs refer to.
pub(crate) const MODEL: ModelSpec = ModelSpec {
    id: "sam2.1-hiera-small",
    label: "SAM 2.1 Hiera small",
    file: "vision_encoder.onnx",
    companions: &[
        crate::Companion {
            file: "vision_encoder.onnx_data",
            url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/vision_encoder.onnx_data",
            bytes: 162_476_288,
            sha256: "260fd1f0a34e72a3dc79a739e563b4facc0ba75504818b433a1f808e66637456",
        },
        crate::Companion {
            file: "prompt_encoder_mask_decoder.onnx",
            url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/prompt_encoder_mask_decoder.onnx",
            bytes: 213_114,
            sha256: "079c59b261f723ff5c6a125e69b0170a957b21c58738c28d2b0394ecd0587d7f",
        },
        crate::Companion {
            file: "prompt_encoder_mask_decoder.onnx_data",
            url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/prompt_encoder_mask_decoder.onnx_data",
            bytes: 20_958_208,
            sha256: "f9e59a584ab8ced21fa812c211bc01084204db1c9e92a5ef4fb3a49972b4e864",
        },
    ],
    bytes: 467_440,
    sha256: "aacf1f7137bb6fffcf6bf166abcfabe28f57a76059254f3fb611c4a64a208119",
    url: "https://huggingface.co/onnx-community/sam2.1-hiera-small-ONNX/resolve/a7df49d8de14b9d2e4504d1687b0d568f905fd8d/onnx/vision_encoder.onnx",
    size: SIZE,
    isnet: false,
    licence: "Apache-2.0 (SAM 2.1, Meta; ONNX export by onnx-community)",
    task: crate::Task::Objects,
    group: Some(crate::Group::Objects),
    about: "Selects the object you click, or the one in a box you drag, in a fraction of a second once the photo is analysed. Includes the image encoder and the prompt decoder.",
};

const HIGH: [usize; 4] = [1, 32, 256, 256];
const MID: [usize; 4] = [1, 64, 128, 128];
const LOW: [usize; 4] = [1, 256, 64, 64];
const EMBEDDINGS: [&CStr; 3] = [c"image_embeddings.0", c"image_embeddings.1", c"image_embeddings.2"];

/// The three feature maps the encoder gives the decoder.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Embedding {
    high: Vec<f32>,
    mid: Vec<f32>,
    low: Vec<f32>,
}

/// A prompt, in image fractions: (0, 0) top left, (1, 1) bottom right.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prompt {
    /// A click: inside the object, or (negative) outside it.
    Point { x: f32, y: f32, positive: bool },
    /// A drag: the object's box.
    Box { x0: f32, y0: f32, x1: f32, y1: f32 },
}

impl Prompt {
    /// A click at image pixel coordinates `(px, py)` (a pixel's centre is at `x + 0.5`) of a
    /// `w` × `h` image.
    pub fn click(px: f32, py: f32, w: usize, h: usize, positive: bool) -> Self {
        Prompt::Point { x: px / w as f32, y: py / h as f32, positive }
    }

    /// A box dragged between two image pixel coordinates, in either order.
    pub fn drag(a: [f32; 2], b: [f32; 2], w: usize, h: usize) -> Self {
        let (w, h) = (w as f32, h as f32);
        Prompt::Box { x0: a[0].min(b[0]) / w, y0: a[1].min(b[1]) / h, x1: a[0].max(b[0]) / w, y1: a[1].max(b[1]) / h }
    }
}

/// An image fraction as a coordinate of the model's input square.
fn to_model(fraction: f32) -> f32 {
    fraction * SIZE as f32
}

/// The decoder's mask (`MASK` × `MASK` over the stretched square) at the image's `w` × `h`.
pub(crate) fn to_image(mask: &[f32], w: usize, h: usize) -> Vec<f32> {
    resampled(mask, MASK, MASK, w, h)
}

/// `rgb` (`w` × `h`, 0–255) stretched to the model's square, bilinear, normalised, planar.
fn planes(rgb: &[[f32; 3]], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; 3 * SIZE * SIZE];
    for c in 0..3 {
        let plane: Vec<f32> = rgb.iter().map(|p| p[c]).collect();
        for (o, v) in out[c * SIZE * SIZE..(c + 1) * SIZE * SIZE].iter_mut().zip(resampled(&plane, w, h, SIZE, SIZE)) {
            *o = (v / 255.0 - MEAN[c]) / STD[c];
        }
    }
    out
}

/// The prompts as objects for the decoder: each box with the clicks inside it, then the clicks in
/// no box, if a positive one is among them; negatives alone say nothing.
fn objects(prompts: &[Prompt]) -> Vec<Vec<Prompt>> {
    let boxes: Vec<Prompt> = prompts.iter().filter(|p| matches!(p, Prompt::Box { .. })).copied().collect();
    let mut objects: Vec<Vec<Prompt>> = boxes.iter().map(|b| vec![*b]).collect();
    let mut loose = Vec::new();
    for p in prompts {
        let Prompt::Point { x, y, .. } = *p else { continue };
        let mut inside = false;
        for (object, b) in objects.iter_mut().zip(&boxes) {
            if let Prompt::Box { x0, y0, x1, y1 } = *b
                && (x0..=x1).contains(&x)
                && (y0..=y1).contains(&y)
            {
                object.push(*p);
                inside = true;
            }
        }
        if !inside {
            loose.push(*p);
        }
    }
    if loose.iter().any(|p| matches!(p, Prompt::Point { positive: true, .. })) {
        objects.push(loose);
    }
    objects
}

/// The decoder's prompt tensors for one object: points `[1, 1, n, 2]` and labels `[1, 1, n]` in
/// the model's square, and boxes `[1, b, 4]`.
fn prompt_tensors(prompts: &[Prompt]) -> (Vec<f32>, Vec<i64>, Vec<f32>) {
    let (mut points, mut labels, mut boxes) = (Vec::new(), Vec::new(), Vec::new());
    for p in prompts {
        match *p {
            Prompt::Point { x, y, positive } => {
                points.extend([to_model(x), to_model(y)]);
                labels.push(i64::from(positive));
            }
            Prompt::Box { x0, y0, x1, y1 } => boxes.extend([x0, y0, x1, y1].map(to_model)),
        }
    }
    (points, labels, boxes)
}

/// The encoder and the decoder.
pub(crate) struct Sam {
    encoder: Session,
    decoder: Session,
}

impl Sam {
    /// Opens the installed model on ONNX Runtime (never Core ML, which would only add sessions
    /// and warm runs at every load); `Err` says why it cannot run.
    pub(crate) fn load(models_dir: &Path, spec: &ModelSpec) -> Result<Self> {
        let rt = ort::runtime()?;
        let providers = ort::without_core_ml(rt.providers());
        let open = |file: &str| Session::open_with(rt, companion_path(models_dir, file), spec.label, &providers, Optimise::Basic);
        Ok(Self { encoder: open(spec.file).context("SAM 2.1's encoder")?, decoder: open(DECODER).context("SAM 2.1's decoder")? })
    }

    /// Embeds `rgb` (`w` × `h`, 0–255): the slow half, once an image.
    pub(crate) fn embed(&self, rgb: &[[f32; 3]], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<Embedding> {
        ensure!(rgb.len() == w * h && w > 0 && h > 0, "image buffer size mismatch");
        let input = planes(rgb, w, h);
        let shape = [1, 3, SIZE as i64, SIZE as i64];
        let mut out = self.encoder.run_named(&[Tensor { name: "pixel_values", data: Data::F32(&input), shape: &shape }], &EMBEDDINGS, stop)?.into_iter();
        let mut take = |dims: [usize; 4]| -> Result<Vec<f32>> {
            let o = out.next().context("SAM 2.1 gave too few embeddings")?;
            ensure!(o.data.len() == dims.iter().product::<usize>(), "SAM 2.1 embedding of shape {:?}", o.shape);
            Ok(o.data)
        };
        Ok(Embedding { high: take(HIGH)?, mid: take(MID)?, low: take(LOW)? })
    }

    /// The mask (0–1, `MASK` × `MASK` over the stretched square) for `prompts` on an embedded
    /// image: each object decoded on its own and the masks joined.
    pub(crate) fn decode(&self, embedding: &Embedding, prompts: &[Prompt], stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        let objects = objects(prompts);
        if objects.is_empty() {
            bail!("no click inside an object");
        }
        let mut logits = vec![f32::NEG_INFINITY; MASK * MASK];
        for object in &objects {
            for (a, b) in logits.iter_mut().zip(self.decode_one(embedding, object, stop)?) {
                *a = a.max(b);
            }
        }
        Ok(logits.into_iter().map(crate::sigmoid).collect())
    }

    /// One object's mask as logits: of the three candidates for a prompt's ambiguity, the one the
    /// model rates best.
    fn decode_one(&self, e: &Embedding, prompts: &[Prompt], stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        let (points, labels, boxes) = prompt_tensors(prompts);
        let (np, nb) = (labels.len() as i64, (boxes.len() / 4) as i64);
        let dims = |d: [usize; 4]| d.map(|v| v as i64);
        let (high, mid, low) = (dims(HIGH), dims(MID), dims(LOW));
        let inputs = [
            Tensor { name: "input_points", data: Data::F32(&points), shape: &[1, 1, np, 2] },
            Tensor { name: "input_labels", data: Data::I64(&labels), shape: &[1, 1, np] },
            Tensor { name: "input_boxes", data: Data::F32(&boxes), shape: &[1, nb, 4] },
            Tensor { name: "image_embeddings.0", data: Data::F32(&e.high), shape: &high },
            Tensor { name: "image_embeddings.1", data: Data::F32(&e.mid), shape: &mid },
            Tensor { name: "image_embeddings.2", data: Data::F32(&e.low), shape: &low },
        ];
        let out = self.decoder.run_named(&inputs, &[c"iou_scores", c"pred_masks"], stop)?;
        let (scores, masks) = (&out[0].data, &out[1].data);
        let n = MASK * MASK;
        ensure!(masks.len() == 3 * n && scores.len() == 3, "SAM 2.1 masks of shape {:?}", out[1].shape);
        let best = (0..3).max_by(|&a, &b| scores[a].total_cmp(&scores[b])).unwrap_or(0);
        Ok(masks[best * n..(best + 1) * n].to_vec())
    }
}

/// The decoder's file; its weights and the encoder's sit beside them as `.onnx_data`.
const DECODER: &str = "prompt_encoder_mask_decoder.onnx";

/// The last image's embedding, kept so every further click on it runs only the decoder.
struct EmbedCache(Mutex<Option<(u64, Arc<Embedding>)>>);

impl EmbedCache {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// The embedding for `key` (the image and every edit that changes its pixels): the kept one
    /// when the key matches, else `make()`'s, kept in its place.
    fn get(&self, key: u64, make: impl FnOnce() -> Result<Embedding>) -> Result<Arc<Embedding>> {
        if let Some((k, e)) = self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
            && *k == key
        {
            return Ok(e.clone());
        }
        // The lock is not held while the encoder runs.
        let e = Arc::new(make()?);
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((key, e.clone()));
        Ok(e)
    }

    /// Forgets the kept embedding.
    fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

static LOADED: Mutex<Option<(ArtifactIdentity, Arc<Sam>)>> = Mutex::new(None);
static EMBEDDED: EmbedCache = EmbedCache::new();

/// The installed SAM 2.1, loaded once (its files hashed first, on the worker). `Ok(None)`: not
/// installed; `Err`: it cannot run here (no ONNX Runtime), or failed verification or to load.
pub(crate) fn shared(models_dir: &Path) -> Result<Option<Arc<Sam>>> {
    let spec = crate::Group::Objects.official();
    if installed_bytes(models_dir, spec).is_none() {
        return Ok(None);
    }
    let identity = ArtifactIdentity::read(&crate::model_path(models_dir, spec))?;
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((id, sam)) = loaded.as_ref()
        && *id == identity
    {
        return Ok(Some(sam.clone()));
    }
    ensure!(verified_bytes(models_dir, spec).is_some(), "SAM 2.1 failed verification: download Object Selection again in Preferences › AI › On-device Tools");
    let sam = Arc::new(Sam::load(models_dir, spec)?);
    EMBEDDED.clear();
    *loaded = Some((identity, sam.clone()));
    Ok(Some(sam))
}

/// Drops the loaded model and its kept embedding (after it is removed).
pub(crate) fn forget() {
    *LOADED.lock().unwrap_or_else(PoisonError::into_inner) = None;
    EMBEDDED.clear();
}

/// The object `prompts` pick on an RGBA8 image (`w` × `h`), as a 0–1 map at its size. `key`
/// names the image and its pixel-changing edits: the embedding is made once a key, and each
/// further prompt runs only the decoder. `Ok(None)`: SAM 2.1 is not installed. `cancel` stops
/// the run (an error for which [`crate::is_cancelled`] is true).
pub fn select(models_dir: &Path, key: u64, rgba: &[u8], w: usize, h: usize, prompts: &[Prompt], cancel: &AtomicBool) -> Result<Option<Vec<f32>>> {
    let Some(sam) = shared(models_dir)? else { return Ok(None) };
    let stop = || cancel.load(Ordering::Relaxed);
    let embedding = embedded(&sam, key, rgba, w, h, &stop)?;
    Ok(Some(to_image(&sam.decode(&embedding, prompts, &stop)?, w, h)))
}

/// Loads SAM 2.1 and embeds the image under `key` (see [`select`]) ahead of the first prompt, so
/// that one runs only the decoder. `Ok(false)`: SAM 2.1 is not installed.
pub fn prepare(models_dir: &Path, key: u64, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<bool> {
    let Some(sam) = shared(models_dir)? else { return Ok(false) };
    embedded(&sam, key, rgba, w, h, &|| cancel.load(Ordering::Relaxed))?;
    Ok(true)
}

/// The embedding of the RGBA8 image under `key`: the kept one, or made now.
fn embedded(sam: &Sam, key: u64, rgba: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<Arc<Embedding>> {
    ensure!(rgba.len() == w * h * 4, "image buffer size mismatch");
    EMBEDDED.get(key, || {
        let rgb: Vec<[f32; 3]> = rgba.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]].map(f32::from)).collect();
        sam.embed(&rgb, w, h, stop)
    })
}

#[cfg(test)]
mod tests;
