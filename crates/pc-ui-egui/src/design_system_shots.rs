//! Font setup for the Preferences tests' offscreen harnesses.

pub(crate) fn fonts_ready(ui: &egui::Ui) -> bool {
    let ready = egui::Id::new("design-system-fonts-ready");
    if ui.ctx().data(|d| d.get_temp::<bool>(ready)).unwrap_or(false) {
        return true;
    }
    crate::theme::install_fonts(ui.ctx());
    crate::theme::apply(ui.ctx(), crate::theme::ThemeKind::Pro);
    ui.ctx().data_mut(|d| d.insert_temp(ready, true));
    ui.ctx().request_repaint();
    false
}
