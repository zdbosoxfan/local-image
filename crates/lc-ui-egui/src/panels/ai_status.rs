//! The AI masking status under the Masking panel's new-mask buttons: what the model is doing,
//! and the model download while its dialog is closed.

use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let seg = &app.session.segmenter;
    let status = if seg.analyzing() {
        Some("Analyzing the photo for AI masks…")
    } else if seg.busy() {
        Some("Selecting…")
    } else {
        None
    };
    if let Some(status) = status {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(li_i18n::library::t(status)).color(t.text_dim));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    // the model download, while its dialog is closed
    let Some(model) = app.ui.model_downloading.filter(|_| app.ui.dialog.is_none()) else { return };
    let status = app.model_status(model);
    let download = &status["download"];
    if download["running"] != true {
        return;
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let (done, total) = (download["done"].as_f64().unwrap_or(0.0), download["total"].as_f64().unwrap_or(0.0));
        let pct = if total > 0.0 { done / total } else { 0.0 };
        let label = status["label"].as_str().unwrap_or(model);
        let r = ui.add(
            egui::ProgressBar::new(pct as f32).desired_width(ui.available_width() - 70.0).text(format!("{label}: {} %", (pct * 100.0).floor())),
        );
        register(ui.ctx(), "maskModelProgress", r.rect);
        if text_button(ui, "maskModelDetails", li_i18n::library::t("Details"), false).clicked() {
            app.offer_model_download(model, None);
        }
    });
}
