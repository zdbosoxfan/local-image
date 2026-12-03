//! The scene model (EoMT-S) on a [`Segmenter`]: the sky, and the landscape's parts from the same
//! labels.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};
use li_matte::color_line::resampled;
use tract_onnx::prelude::*;

use crate::{Activation, Segmenter, Task, check, estimate, landscape, never, resize_premultiplied, sam, sigmoid, sky};

impl Segmenter {
    /// Sky probability (0–1) for an RGBA8 image, at the image's size (a sky model). Raw
    /// probabilities, not stretched: a photo without sky stays near zero.
    pub fn predict_sky(&self, rgba: &[u8], w: usize, h: usize) -> Result<Vec<f32>> {
        self.predict_sky_checked(rgba, w, h, &[], &never)
    }

    /// [`Segmenter::predict_sky`] that stops within one model stage once `cancel` is set (see
    /// [`Segmenter::predict_with_cancel`]).
    pub fn predict_sky_with_cancel(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.predict_sky_checked(rgba, w, h, &[], &|| cancel.load(Ordering::Relaxed))
    }

    /// [`Segmenter::predict_sky_with_cancel`] corrected by a person's `picks`: points in image
    /// fractions on sky the model missed (positive) or on what is not sky (see [`sky::outline`]).
    /// Only the official scene model takes picks; a custom sky model ignores them.
    pub fn predict_sky_picked(&self, rgba: &[u8], w: usize, h: usize, picks: &[([f32; 2], bool)], cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.predict_sky_checked(rgba, w, h, picks, &|| cancel.load(Ordering::Relaxed))
    }

    fn predict_sky_checked(&self, rgba: &[u8], w: usize, h: usize, picks: &[([f32; 2], bool)], stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        if self.cfg.task == Task::Scene {
            let (mw, mh) = fitted(w, h, MATTE_EDGE);
            if (mw, mh) == (w, h) {
                return self.sky_in(&self.labels(rgba, w, h, stop)?, picks, stop);
            }
            let small: Vec<u8> =
                resize_premultiplied(rgba, w, h, mw, mh).into_iter().flat_map(|p| [p[0], p[1], p[2], 1.0].map(|v| (v * 255.0).round() as u8)).collect();
            let sky = self.sky_in(&self.labels(&small, mw, mh, stop)?, picks, stop)?;
            return Ok(resampled(&sky, mw, mh, w, h));
        }
        let Task::Sky { classes, class, margin } = self.cfg.task else { bail!("not a sky model") };
        anyhow::ensure!(classes > 0 && class < classes, "sky class is outside the model output");
        check(stop)?;
        let input = self.input(rgba, w, h, false)?;
        let out = estimate::run(&self.cfg.id, (self.cfg.size * self.cfg.size) as u64, || (self.run)(input.into(), stop))?;
        check(stop)?;
        let map = out[0].to_plain_array_view::<f32>()?;
        let shape = map.shape().to_vec();
        let (oh, ow) = match shape.as_slice() {
            [_, c, oh, ow] if *c == classes => (*oh, *ow),
            other => bail!("unexpected sky model output {other:?}"),
        };
        let vals: Vec<f32> = map.iter().copied().collect();
        let plane = oh * ow;
        let logits = self.cfg.activation == Activation::Logits;
        let prob: Vec<f32> = if classes == 1 {
            vals[..plane].iter().map(|v| if logits { sigmoid(*v) } else { v.clamp(0.0, 1.0) }).collect()
        } else {
            // class probabilities lead each other by their log ratio, as logits do by their difference
            let logit = |v: f32| if logits { v } else { v.max(1e-6).ln() };
            (0..plane)
                .map(|i| {
                    let sky = logit(vals[class * plane + i]);
                    let other = (0..classes).filter(|c| *c != class).map(|c| logit(vals[c * plane + i])).fold(f32::MIN, f32::max);
                    sigmoid(sky - other - margin)
                })
                .collect()
        };
        Ok(resampled(&prob, ow, oh, w, h))
    }

    /// A landscape part's coverage (0–1) for an RGBA8 image, at the image's size (the scene
    /// model): nothing where the photo has none of it. Stops once `cancel` is set (see
    /// [`Segmenter::predict_with_cancel`]).
    pub fn predict_landscape_with_cancel(&self, rgba: &[u8], w: usize, h: usize, part: landscape::Part, cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.landscape_part(&self.landscape_labels(rgba, w, h, cancel)?, part, cancel)
    }

    /// The scene model's labels of an RGBA8 image, kept to make its sky and each of its
    /// landscape's parts without running the model again: what the Landscape menu offers
    /// ([`landscape::Labels::offers`]). Stops once `cancel` is set.
    pub fn landscape_labels(&self, rgba: &[u8], w: usize, h: usize, cancel: &AtomicBool) -> Result<landscape::Labels> {
        self.labels(rgba, w, h, &|| cancel.load(Ordering::Relaxed))
    }

    /// A landscape part's coverage (0–1) at the labelled photo's size, made from its `labels`:
    /// nothing where the photo has none of it. Stops once `cancel` is set.
    pub fn landscape_part(&self, labels: &landscape::Labels, part: landscape::Part, cancel: &AtomicBool) -> Result<Vec<f32>> {
        let stop = || cancel.load(Ordering::Relaxed);
        let (frame, size) = (labels.frame(), labels.size());
        let sky = if part == landscape::Part::Foliage { self.found_sky(&labels.scene, &frame, &[], size, &stop)? } else { None };
        check(&stop)?;
        Ok(landscape::find(&labels.scene, part, &frame, size, sky.as_deref()).unwrap_or_else(|why| {
            log::info!("{}: no {} ({why:?})", self.cfg.id, part.key());
            vec![0.0; size.0 * size.1]
        }))
    }

    /// The sky's coverage (0–1) at the labelled photo's size, made from its `labels` and corrected
    /// by `picks` (see [`Segmenter::predict_sky_picked`]): nothing where the gate finds no sky.
    /// Stops once `cancel` is set.
    pub fn sky_of(&self, labels: &landscape::Labels, picks: &[([f32; 2], bool)], cancel: &AtomicBool) -> Result<Vec<f32>> {
        self.sky_in(labels, picks, &|| cancel.load(Ordering::Relaxed))
    }

    fn sky_in(&self, labels: &landscape::Labels, picks: &[([f32; 2], bool)], stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        let (w, h) = labels.size();
        Ok(self.found_sky(&labels.scene, &labels.frame(), picks, (w, h), stop)?.unwrap_or_else(|| vec![0.0; w * h]))
    }

    fn labels(&self, rgba: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<landscape::Labels> {
        ensure!(self.cfg.task == Task::Scene, "Landscape masks need the official EoMT-S model; a custom sky model finds only the sky");
        let (scene, preview) = self.scene(rgba, w, h, stop)?;
        Ok(landscape::Labels { scene, preview, linear: linear_rgb(rgba, w, h) })
    }

    /// The scene model's labels of an RGBA8 image, made on a preview at most [`SCENE_PREVIEW`]
    /// on its long side, and that preview (0–255).
    fn scene(&self, rgba: &[u8], w: usize, h: usize, stop: &dyn Fn() -> bool) -> Result<(landscape::Scene, Vec<[f32; 3]>)> {
        ensure!(rgba.len() == w * h * 4 && w > 0 && h > 0, "image buffer size mismatch");
        check(stop)?;
        let (pw, ph) = fitted(w, h, SCENE_PREVIEW);
        let preview: Vec<[f32; 3]> = resize_premultiplied(rgba, w, h, pw, ph).into_iter().map(|p| p.map(|v| v * 255.0)).collect();
        let boxed = sky::letterbox(&preview, pw, ph);
        let input = tract_ndarray::Array4::from_shape_vec((1, 3, sky::SIZE, sky::SIZE), boxed.planes)?;
        let out = estimate::run(&self.cfg.id, (sky::SIZE * sky::SIZE) as u64, || (self.run)(input.into(), stop))?;
        check(stop)?;
        ensure!(out.len() == 2, "the scene model gave {} outputs", out.len());
        let take = |t: &TValue| -> Result<Vec<f32>> { Ok(t.to_plain_array_view::<f32>()?.iter().copied().collect()) };
        let logits = sky::Logits::checked(take(&out[0])?, take(&out[1])?)?;
        Ok((landscape::Scene::of(sky::labeled(&logits, (boxed.width, boxed.height), pw, ph)), preview))
    }

    /// The sky's matte at `size`, traced by SAM 2.1 when it is installed and runs, with `picks`;
    /// `None` when the gate finds no sky.
    fn found_sky(
        &self,
        scene: &landscape::Scene,
        frame: &sky::Frame,
        picks: &[([f32; 2], bool)],
        size: (usize, usize),
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Vec<f32>>> {
        let (pw, ph) = (scene.prior.width, scene.prior.height);
        let sam = match self.models_dir.as_deref().map(sam::shared) {
            Some(Ok(sam)) => sam,
            Some(Err(e)) => {
                log::warn!("Sky: SAM 2.1 is not used ({e:#}); the scene labels are the outline");
                None
            }
            None => None,
        };
        let mut embedding = None;
        let mut decode = |sam: &sam::Sam, prompts: &[sam::Prompt]| -> Result<Vec<f32>> {
            if embedding.is_none() {
                embedding = Some(sam::preview_embedding(sam, frame.preview, pw, ph, stop)?);
            }
            let mask = sam.decode(embedding.as_ref().context("embedded above")?, prompts, stop)?;
            Ok(sam::to_image(&mask, pw, ph))
        };
        let mut traced = sam.as_deref().map(|sam| move |prompts: &[sam::Prompt]| decode(sam, prompts));
        let found = sky::find(&scene.prior, frame, picks, traced.as_mut().map(|d| d as &mut sky::Decode), size);
        check(stop)?;
        Ok(found.inspect_err(|why| log::info!("{}: no sky ({why})", self.cfg.id)).ok())
    }
}

/// The long side of the preview the scene model, SAM's outline and the matte's trimap work at.
const SCENE_PREVIEW: usize = 2048;

/// The longest side a picture's sky matte is made at. The matte's colour-line pass holds several
/// planes of its size at once (about 3 GB at 45 MP), so a larger picture's sky is made at this
/// size and its probability upsampled.
const MATTE_EDGE: usize = 4096;

/// `w × h` scaled down to fit `edge` on its long side (never up).
fn fitted(w: usize, h: usize, edge: usize) -> (usize, usize) {
    let s = (edge as f64 / w.max(h) as f64).min(1.0);
    (((w as f64 * s).round() as usize).max(1), ((h as f64 * s).round() as usize).max(1))
}

/// An RGBA8 image's linear sRGB values.
fn linear_rgb(rgba: &[u8], w: usize, h: usize) -> li_matte::RgbImage<'static> {
    let px = rgba.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]].map(li_color::transfer::decode_srgb8)).collect::<Vec<_>>();
    li_matte::RgbImage { w, h, px: std::borrow::Cow::Owned(px) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_picture_s_matte_is_made_within_the_matte_edge() {
        assert_eq!(fitted(8256, 5504, MATTE_EDGE), (4096, 2731));
        assert_eq!(fitted(5504, 8256, MATTE_EDGE), (2731, 4096));
        assert_eq!(fitted(3000, 2000, MATTE_EDGE), (3000, 2000), "never made larger");
    }
}
