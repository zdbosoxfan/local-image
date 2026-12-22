//! Lights Out: everything around the photo dimmed or blacked out.

use super::*;

impl LightcraftApp {
    pub(super) fn paint_lights_out(&self, ctx: &egui::Context) {
        if self.ui.lights_out == 0 || self.ui.dialog.is_some() {
            return;
        }
        let screen = ctx.content_rect();
        let photo = self.canvas_rect.unwrap_or(screen).intersect(screen);
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("lights-out")));
        let fill = egui::Color32::from_black_alpha(if self.ui.lights_out == 1 { 190 } else { 255 });
        for rect in [
            egui::Rect::from_min_max(screen.min, egui::pos2(screen.right(), photo.top())),
            egui::Rect::from_min_max(egui::pos2(screen.left(), photo.bottom()), screen.max),
            egui::Rect::from_min_max(egui::pos2(screen.left(), photo.top()), egui::pos2(photo.left(), photo.bottom())),
            egui::Rect::from_min_max(egui::pos2(photo.right(), photo.top()), egui::pos2(screen.right(), photo.bottom())),
        ] {
            painter.rect_filled(rect, 0., fill);
        }
    }
}
