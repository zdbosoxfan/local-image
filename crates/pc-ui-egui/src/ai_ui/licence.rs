//! The licence shown before a model download.

use super::*;

/// The name, licence and caveat of a model whose own licence covers non-commercial use only, shown
/// wherever a download of it starts.
pub(crate) fn licence_note(ui: &mut egui::Ui, t: &Tokens, info: &catalog::ModelInfo) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(&info.label).color(t.text_dim).size(11.5));
        ui.hyperlink_to(RichText::new(&info.license).size(11.5), &info.license_url);
    });
    if let Some(summary) = &info.resolved.license_summary {
        ui.add(egui::Label::new(RichText::new(summary).color(t.warning).size(11.5)).wrap());
    }
}
