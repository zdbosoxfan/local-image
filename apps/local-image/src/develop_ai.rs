//! Develop's AI services, provided by the app: Compositing's AI Remove engines (on-device LaMa,
//! FLUX.2 Klein through ComfyUI, `li-ai`), handed to the Library's engine as its
//! [`AiHost`] — so the `lc-*` crates depend on neither ComfyUI nor the editor. Removals stay in
//! float; only a ComfyUI engine's PNG is 8-bit.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lightcraft_engine::enhance::{AiHost, RemoveEngine, RemoveRequest, RemoveResult};
use lightcraft_sysmem::JobCtl;
use photocraft_ui_egui::ai_ui;

pub struct DevelopAi;

impl DevelopAi {
    pub fn shared() -> Arc<dyn AiHost> {
        Arc::new(DevelopAi)
    }
}

fn engine(key: &str) -> li_ai::RemoveEngine {
    match ai_ui::effective_remove_key(key) {
        "lama" => li_ai::RemoveEngine::Lama { models_dir: photocraft_engine::seg::models_dir() },
        _ => li_ai::RemoveEngine::Klein,
    }
}

/// Row-major index of pixel (x, y) in a buffer `width` pixels wide, in `usize` so images over
/// `u32::MAX` pixels do not wrap.
fn pixel_index(x: u32, y: u32, width: usize) -> usize {
    y as usize * width + x as usize
}

struct ProgressDone<'a>(&'a AtomicBool);
impl Drop for ProgressDone<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl AiHost for DevelopAi {
    fn upscale(&self, req: &lightcraft_engine::enhance::UpscaleRequest, ctl: &JobCtl) -> Result<Vec<[u8; 4]>, String> {
        if req.width == 0
            || req.height == 0
            || req.width > u32::MAX as usize
            || req.height > u32::MAX as usize
            || req.width.checked_mul(req.height) != Some(req.rgba.len())
        {
            return Err("image buffer size mismatch".into());
        }
        let method = li_ai::enhance::Method::parse(&req.method).ok_or("unknown enhancement method")?;
        let input = image::RgbaImage::from_fn(req.width as u32, req.height as u32, |x, y| image::Rgba(req.rgba[pixel_index(x, y, req.width)]));
        let lctl = li_ai::JobControl::new();
        let done = AtomicBool::new(false);
        let out = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    if ctl.is_cancelled() {
                        lctl.cancel();
                    }
                    let progress = lctl.progress();
                    ctl.report(progress.fraction().unwrap_or(0.0), progress.stage.label());
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
            let _done = ProgressDone(&done);
            let r = li_ai::service().enhance(
                &input,
                req.target.0 as u32,
                req.target.1 as u32,
                method,
                li_ai::enhance::Backend::Auto,
                &photocraft_engine::seg::models_dir(),
                0,
                &lctl,
            );
            done.store(true, Ordering::Relaxed);
            r
        })
        .map_err(|e| if e.is::<lightcraft_sysmem::jobs::Cancelled>() { lightcraft_engine::enhance::CANCELLED.into() } else { format!("{e:#}") })?;
        Ok(out.pixels().map(|p| p.0).collect())
    }

    fn remove_engines(&self) -> Vec<RemoveEngine> {
        let st = ai_ui::status();
        let local = RemoveEngine { key: "lama".into(), label: "On-device · LaMa".into(), problem: ai_ui::remove_ready("lama").err(), on_device: true };
        let mut engines: Vec<_> = ai_ui::REMOVE_ENGINES
            .iter()
            .map(|(key, label, model, variant)| RemoveEngine {
                key: (*key).to_owned(),
                label: (*label).to_owned(),
                problem: st.ready(*model, variant).err(),
                on_device: false,
            })
            .collect();
        engines.insert(0, local);
        engines.insert(
            0,
            RemoveEngine {
                key: "auto".into(),
                label: "Automatic".into(),
                problem: ai_ui::remove_ready("auto").err(),
                on_device: ai_ui::effective_remove_key("auto") == "lama",
            },
        );
        engines
    }

    fn remove(&self, req: &RemoveRequest, ctl: &JobCtl) -> Result<RemoveResult, String> {
        if req.width == 0
            || req.height == 0
            || req.width > u32::MAX as usize
            || req.height > u32::MAX as usize
            || req.width.checked_mul(req.height) != Some(req.rgb.len())
            || req.mask.len() != req.rgb.len()
        {
            return Err("image and mask sizes differ".into());
        }
        let (w, h) = (req.width as u32, req.height as u32);
        let rgb = li_raster::RgbFrame { width: req.width, height: req.height, data: req.rgb.clone() };
        let mask = image::GrayImage::from_fn(w, h, |x, y| image::Luma([req.mask[pixel_index(x, y, req.width)]]));
        // li-ai's progress and cancellation mirrored onto the Develop job
        let lctl = li_ai::JobControl::new();
        let done = Arc::new(AtomicBool::new(false));
        let out = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    if ctl.is_cancelled() {
                        lctl.cancel();
                    }
                    let p = lctl.progress();
                    let frac = match p.stage {
                        li_ai::Stage::Sampling => 0.2 + 0.65 * p.fraction().unwrap_or(0.0),
                        li_ai::Stage::Decoding | li_ai::Stage::Saving | li_ai::Stage::Finishing | li_ai::Stage::Done => 0.88,
                        _ => 0.12,
                    };
                    ctl.report(frac, p.stage.label());
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let _done = ProgressDone(&done);
            let r = li_ai::service().remove_patch_frame(&rgb, &mask, &engine(&req.engine), req.seed, &lctl);
            done.store(true, Ordering::SeqCst);
            r
        });
        let out = out.map_err(|e| if e.is::<lightcraft_sysmem::Cancelled>() { lightcraft_engine::enhance::CANCELLED.to_owned() } else { format!("{e:#}") })?;
        if out.dimensions() != (req.width, req.height) {
            return Err("The AI engine returned an unexpected size.".into());
        }
        // only the cleaned selection changed (what Compositing's AI Remove composites through)
        let alpha = li_ai::imaging::clean_selection_mask(&mask);
        Ok(RemoveResult { rgb: out.data, alpha: alpha.pixels().map(|p| p.0[0]).collect() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lama_remove_rejects_invalid_dimensions_and_keeps_registered_engine() {
        for (width, height) in [(usize::MAX, 2), (0, 0)] {
            let req = RemoveRequest { width, height, rgb: vec![], mask: vec![], engine: "lama".into(), seed: 1 };
            assert!(DevelopAi.remove(&req, &JobCtl::new()).is_err());
        }
        assert!(matches!(engine("lama"), li_ai::RemoveEngine::Lama { .. }));
        let engines = DevelopAi.remove_engines();
        assert_eq!(engines[0].key, "auto");
        assert!(engines.iter().any(|e| e.key == "lama"));
        assert!(engines.iter().any(|e| e.key == "klein"));
    }
    #[test]
    fn pixel_index_does_not_wrap_past_u32_pixel_counts() {
        assert_eq!(pixel_index(5, 70_000, 70_000), 4_900_000_005);
    }

    #[test]
    fn ds2_upscale_rejects_overflow_and_zero_dimensions() {
        for (width, height) in [(usize::MAX, 2), (0, 0)] {
            let req = lightcraft_engine::enhance::UpscaleRequest { width, height, rgba: vec![], target: (2, 2), method: "faithful".into() };
            assert!(DevelopAi.upscale(&req, &JobCtl::new()).unwrap_err().contains("buffer size mismatch"));
        }
    }

    #[test]
    fn ds2_progress_thread_exits_when_service_panics() {
        let done = AtomicBool::new(false);
        let panic = std::panic::catch_unwind(|| {
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    while !done.load(Ordering::SeqCst) {
                        std::thread::yield_now();
                    }
                });
                let _done = ProgressDone(&done);
                panic!("service panic");
            })
        });
        assert!(panic.is_err());
        assert!(done.load(Ordering::SeqCst));
    }
}
