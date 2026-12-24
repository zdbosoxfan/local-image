//! Shared Remove Background settings and dispatch for all three editor surfaces.

use egui::vec2;
use lightcraft_sysmem::JobCtl;
use photocraft_doc::{Document, LayerId};
use photocraft_engine::jobs::Started;
use serde_json::{Value, json};

use crate::{PhotocraftApp, widgets};

/// The subject model Remove Background runs, or offers to download, on this computer.
fn model() -> &'static li_seg::ModelSpec {
    li_seg::subject::spec_for(&photocraft_engine::seg::models_dir())
}

// Option label and hover help; both are translated where they are drawn.
const EDGE_REFINEMENT: (&str, &str) = ("Refine", "Resolve soft hair and fur edges against the original photo. Adds processing time.");
const COLOUR_CLEANUP: (&str, &str) = ("Color Decontaminate", "Replace background colour spill along the subject edge with nearby foreground colours.");

const OUTPUTS: [(&str, &str); 6] = [
    ("mask", "Layer mask"),
    ("transparent", "Transparent"),
    ("white", "White background"),
    ("color", "Colour background"),
    ("blur", "Blur background"),
    ("newLayer", "Cutout on a new layer"),
];

/// Build the same command request regardless of which surface initiated removal.
pub(crate) fn request(ai: &crate::ai_ui::AiOptions, layer: Option<u64>) -> (&'static str, Value) {
    let mut p = json!({
        "engine": "learned",
        "output": ai.cutout_output,
        "refine": ai.cutout_refine,
        "decontaminate": ai.cutout_decontaminate,
    });
    if let Some(layer) = layer {
        p["layer"] = json!(layer);
    }
    match ai.cutout_output.as_str() {
        "color" => p["color"] = json!(ai.cutout_color),
        "blur" => p["amount"] = json!(ai.cutout_blur),
        _ => {}
    }
    ("layer.removeBackground", p)
}

/// Job label, and the name of its undo step.
const LABEL: &str = "Remove Background";

pub(crate) fn run(app: &mut PhotocraftApp, layer: Option<u64>) -> Result<Value, String> {
    #[cfg(test)]
    {
        let (cmd, p) = request(&app.ui.ai, layer);
        if let Some(work) = tests::injected_work(app, cmd, &p) {
            return submit(app, work);
        }
    }
    if !can_remove(app) {
        return Err("Select an unlocked pixel layer and install the background-removal model first.".into());
    }
    let options = app.ui.ai.clone();
    let state = app.session.active().ok_or("No document open")?;
    let id = layer.map(LayerId).or(state.active_layer).ok_or("No layer selected")?;
    submit(app, move |doc, ctx| apply_cutout(doc, id, &options, ctx))
}

/// Runs `work` as one undo step that selects the layer it returns: on a worker while background
/// jobs are on (the result is then `{"job", "pending": true}`), else before returning.
fn submit(app: &mut PhotocraftApp, work: impl FnOnce(&mut Document, &JobCtl) -> photocraft_engine::Result<LayerId> + Send + 'static) -> Result<Value, String> {
    if !app.background_jobs {
        return photocraft_engine::jobs::edit_job(
            &mut app.session,
            LABEL,
            move |doc, active, ctx| {
                let result = work(doc, ctx)?;
                *active = Some(result);
                Ok(result)
            },
            |id| json!({"layer": id.0}),
        )
        .map_err(|e| e.to_string());
    }
    let base = app.session.active().ok_or("No document open")?.doc.clone();
    // The `ai.` prefix gives the job the status bar's Stop.
    let started = app
        .session
        .start_job(
            "ai.removeBackground",
            json!({}),
            LABEL,
            true,
            move |ctx| {
                let mut doc = (*base).clone();
                let result = work(&mut doc, ctx)?;
                Ok((doc, result))
            },
            |session, (doc, result)| {
                session.edit(LABEL, move |d, active| {
                    *d = doc;
                    *active = Some(result);
                    Ok(())
                })?;
                Ok(json!({"layer": result.0}))
            },
        )
        .map_err(|e| e.to_string())?;
    Ok(match started {
        Started::Done(value) => value,
        Started::Job(job) => {
            app.jobs.last_started = Some(job);
            // The status bar's progress readout names the job; clear any old message.
            app.ui.status.clear();
            app.ui.status_error = false;
            json!({"job": job.0, "pending": true})
        }
    })
}

/// Installed, and ONNX Runtime is there to run it.
pub(crate) fn model_ready() -> bool {
    #[cfg(test)]
    if let Some(ready) = tests::MODEL_READY.with(std::cell::Cell::get) {
        return ready;
    }
    let spec = model();
    li_seg::onnx_runtime_missing().is_none() && li_seg::installed_bytes(&photocraft_engine::seg::models_dir(), spec) == Some(spec.bytes)
}

pub(crate) fn can_remove(app: &PhotocraftApp) -> bool {
    let spec = model();
    model_ready()
        && li_seg::estimate::estimate(spec.id, (spec.size * spec.size) as u64).allowed()
        && app.session.is_enabled("layer.removeBackground")
        && app.session.active().is_some_and(|d| {
            d.active_layer.and_then(|id| d.doc.layer(id)).is_some_and(|l| {
                let locks = d.doc.effective_locks(l.id);
                // `apply_cutout` can rewrite the layer's own pixels; a smart object has none.
                matches!(l.content, photocraft_doc::LayerContent::Raster(_)) && !locks.pixels && !locks.all
            })
        })
}

/// The verified model download flow, inline at first use and in Local AI.
fn model_download(ui: &mut egui::Ui, spec: &'static li_seg::ModelSpec) {
    // Styled as Local AI's model rows (`ai_ui::model_function_row`).
    let t = crate::theme::Tokens::get(ui.ctx());
    let dir = photocraft_engine::seg::models_dir();
    ui.label(egui::RichText::new(format!("{} · {} · {}", spec.label, li_ai::download::human_bytes(spec.bytes), spec.licence)).color(t.text_faint).size(11.0));
    if let Some(why) = li_seg::onnx_runtime_missing() {
        ui.label(egui::RichText::new(tl!("Needs ONNX Runtime")).color(t.danger).size(11.5)).on_hover_text(why);
    }
    if li_seg::installed_bytes(&dir, spec) == Some(spec.bytes) {
        return;
    }
    let downloads = crate::ai_ui::downloads();
    if let Some(d) = downloads.get(&format!("seg:{}", spec.id)) {
        if !d.finished {
            ui.horizontal(|ui| {
                let frac = d.done as f32 / d.total.max(1) as f32;
                ui.add(egui::ProgressBar::new(frac).desired_width(140.0).text(format!("{:.0}%", frac * 100.0)));
                if widgets::secondary_button(ui, tl!("Cancel"), 0.0).clicked() {
                    d.ctl.cancel();
                }
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        if let Some(error) = &d.error {
            ui.label(egui::RichText::new(error).color(t.danger).size(11.5));
        }
    }
    if widgets::secondary_button(ui, tl!("Download"), 0.0).clicked() {
        crate::ai_ui::start_seg_download(spec);
    }
}

pub(crate) fn readiness(ui: &mut egui::Ui) {
    let spec = model();
    widgets::cpu_estimate(ui, li_seg::estimate::estimate(spec.id, (spec.size * spec.size) as u64));
    model_download(ui, spec);
}

/// Inline controls for the options bar; field rows for Properties and the task-bar popup.
pub(crate) fn settings(app: &mut PhotocraftApp, ui: &mut egui::Ui, inline: bool) {
    let outputs: Vec<_> = OUTPUTS.iter().map(|(k, l)| ((*k).to_owned(), *l)).collect();
    let mut fields = |ui: &mut egui::Ui| {
        widgets::checkbox(ui, &mut app.ui.ai.cutout_refine, EDGE_REFINEMENT.0).on_hover_text(tl!(EDGE_REFINEMENT.1));
        widgets::checkbox(ui, &mut app.ui.ai.cutout_decontaminate, COLOUR_CLEANUP.0).on_hover_text(tl!(COLOUR_CLEANUP.1));
        row(ui, inline, tl!("Output"), |ui, width| {
            widgets::dropdown(ui, "cutout-output", &mut app.ui.ai.cutout_output, &outputs, width);
        });
        match app.ui.ai.cutout_output.as_str() {
            "color" => row(ui, inline, tl!("Colour"), |ui, _| {
                let r = ui.color_edit_button_rgb(&mut app.ui.ai.cutout_color).on_hover_text(tl!("Background colour"));
                r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ColorButton, true, tl!("Background colour")));
            }),
            "blur" => row(ui, inline, tl!("Amount"), |ui, width| {
                let r = widgets::value_field(ui, &mut app.ui.ai.cutout_blur, 0.0..=1000.0, "px", width);
                r.widget_info(|| {
                    let mut info = egui::WidgetInfo::drag_value(ui.is_enabled(), app.ui.ai.cutout_blur as f64);
                    info.label = Some(tl!("Background blur amount").to_owned());
                    info
                });
            }),
            _ => {}
        }
    };
    if inline {
        fields(ui);
    } else {
        ui.push_id("background-settings", fields);
    }
}

/// The task-bar menu uses direct choices so it never nests a ComboBox inside another popup.
pub(crate) fn menu(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    widgets::section_label(ui, tl!("Output"));
    for (key, label) in OUTPUTS {
        if ui.selectable_label(app.ui.ai.cutout_output == key, tl!(label)).clicked() {
            app.ui.ai.cutout_output = key.into();
            ui.close();
        }
    }
}

fn row(ui: &mut egui::Ui, inline: bool, label: &str, add: impl FnOnce(&mut egui::Ui, f32)) {
    if inline {
        ui.label(label);
        add(ui, 150.0);
    } else {
        ui.horizontal(|ui| {
            ui.add_sized(vec2(48.0, 22.0), egui::Label::new(label));
            let width = (ui.available_width() - 4.0).max(80.0);
            add(ui, width);
        });
        ui.add_space(crate::theme::ROW_GAP);
    }
}

pub(crate) fn remove_button(app: &mut PhotocraftApp, ui: &mut egui::Ui, layer: Option<u64>, width: f32) {
    let clicked = ui.add_enabled_ui(can_remove(app), |ui| widgets::primary_button(ui, tl!("Remove Background"), width)).inner.clicked();
    if clicked && let Err(e) = run(app, layer) {
        crate::command_feedback::report(app, e);
    }
}

pub(crate) fn section(app: &mut PhotocraftApp, ui: &mut egui::Ui, layer: u64) {
    if crate::props_layout::section(ui, "remove-background", tl!("Remove Background")) {
        properties(app, ui, layer);
    }
}

pub(crate) fn properties(app: &mut PhotocraftApp, ui: &mut egui::Ui, layer: u64) {
    settings(app, ui, false);
    readiness(ui);
    ui.add_space(crate::theme::ROW_GAP);
    remove_button(app, ui, Some(layer), ui.available_width());
}

/// Shared single/batch processing. Uses the editor's profile-aware sampler, closed-form
/// matting and output implementation, keeping document changes in one undoable job.
pub(crate) fn apply_cutout(doc: &mut Document, id: LayerId, options: &crate::ai_ui::AiOptions, ctx: &JobCtl) -> photocraft_engine::Result<LayerId> {
    use photocraft_engine::{EngineError, ai_cmds, cutout_cmds};
    let bounds = doc.bounds();
    let mut layer = doc.layer(id).ok_or(EngineError::NoLayer(id))?.clone();
    let locks = doc.effective_locks(id);
    if locks.pixels || locks.all || layer.surface().is_none() {
        return Err(EngineError::Other("Select an unlocked pixel layer".into()));
    }
    layer.mask = None;
    layer.visible = true;
    layer.opacity = 1.0;
    let img = ai_cmds::selected_layer_rgba(doc, &layer, bounds)?;
    let dir = li_ai::AiSettings::cached_model_dir();
    let mut alpha = ai_cmds::bridged(ctx, |ctl| li_ai::ops::cutout(&img, &dir, ctl))?;
    ctx.check()?;
    if options.cutout_refine {
        ctx.report(0.9, "Refining edges");
        alpha = refine_matte(&img, &alpha);
        ctx.check()?;
    }
    let values: Vec<f32> = alpha.pixels().map(|p| p[0] as f32 / 255.0).collect();
    let mut mask = photocraft_raster::Surface::new(photocraft_color::PixelFormat::GRAY8);
    mask.write_region(bounds, &values);
    let pixel_error = || EngineError::Other("Remove Background needs a pixel layer".into());
    let original_surface = if options.cutout_decontaminate && options.cutout_output == "newLayer" {
        Some(doc.layer(id).ok_or(EngineError::NoLayer(id))?.surface().ok_or_else(pixel_error)?.clone())
    } else {
        None
    };
    if options.cutout_decontaminate {
        let region = photocraft_algo::selection::Region { bbox: bounds, mask: alpha.into_raw() };
        let source = doc.layer(id).ok_or(EngineError::NoLayer(id))?.surface().ok_or_else(pixel_error)?;
        let clean = photocraft_algo::matting::decontaminate(source, &region, 3.0, 100.0);
        *doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?.surface_mut().ok_or_else(pixel_error)? = clean;
        ctx.check()?;
    }
    let (_, params) = request(options, Some(id.0));
    let output = cutout_cmds::BackgroundOutput::from_params(&params, "layer.removeBackground")?;
    let result = cutout_cmds::apply_output(doc, id, mask, &output, ctx)?;
    if let Some(source) = original_surface {
        *doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?.surface_mut().ok_or_else(pixel_error)? = source;
    }
    Ok(result)
}

fn refine_matte(img: &image::RgbaImage, alpha: &image::GrayImage) -> image::GrayImage {
    use li_matte::cf_matting::{MattingParams, trimap_from_mask};
    use photocraft_algo::cf_matting::closed_form_matting_tiled;
    let (w, h) = (img.width() as usize, img.height() as usize);
    let m: Vec<f32> = alpha.pixels().map(|p| p[0] as f32 / 255.0).collect();
    let band = ((w.min(h) as f32 / 160.0).round() as usize).clamp(3, 24);
    let mut tri = trimap_from_mask(&m, w, h, band);
    for (t, v) in tri.iter_mut().zip(&m) {
        if (0.1..0.9).contains(v) {
            *t = 0.5;
        }
    }
    let rgb = photocraft_algo::segment::RgbImage::from_fn(w, h, |x, y| {
        let p = img.get_pixel(x as u32, y as u32);
        [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]
    });
    let a = closed_form_matting_tiled(&rgb, &tri, &MattingParams::default(), 384, 24);
    image::GrayImage::from_fn(w as u32, h as u32, |x, y| image::Luma([(a[y as usize * w + x as usize] * 255.0).round() as u8]))
}

#[cfg(test)]
#[path = "background_ui_tests.rs"]
mod tests;
