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
    } else if seg.detail_busy() || app.ui.detail_due.is_some() {
        Some("Refining the mask's detail…")
    } else {
        None
    };
    if let Some(status) = status {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(li_i18n::library::t(status)).color(t.text_dim));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    // the model download, while its dialog is closed
    let download = seg.download_status();
    if download.running && app.ui.dialog.is_none() {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let pct = if download.total > 0 { download.done as f64 / download.total as f64 } else { 0.0 };
            let r = ui.add(
                egui::ProgressBar::new(pct as f32).desired_width(ui.available_width() - 70.0).text(format!("SAM 3: {} %", (pct * 100.0).floor())),
            );
            register(ui.ctx(), "maskSamProgress", r.rect);
            if text_button(ui, "maskSamDetails", li_i18n::library::t("Details"), false).clicked() {
                app.offer_sam_download(None);
            }
        });
    }
}
