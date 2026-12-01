//! Shared widgets respond to real pointer clicks.
use egui::{Color32, Rect, Vec2, vec2};
use li_ui_kit::{
    fonts, library, theme,
    widgets::{self, Profile, SelectionStyle},
};

fn paint_arrow(ui: &egui::Ui, rect: Rect, color: Color32) {
    let side = rect.width().min(rect.height());
    let ppp = ui.ctx().pixels_per_point();
    let px = (side * ppp).round().clamp(1.0, 512.0) as u32;
    if let Some(tex) = li_ui_kit::icons::texture(
        ui.ctx(),
        li_ui_kit::library_icons::svg(li_ui_kit::library_icons::Icon::ChevronDown),
        li_ui_kit::icons::StrokeStyle::Interface,
        px,
        Color32::WHITE,
        false,
    ) {
        ui.painter().image(
            tex,
            Rect::from_center_size(rect.center(), Vec2::splat(px as f32 / ppp)),
            Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            color,
        );
    }
}
#[test]
fn widget_checkbox_selection_and_menu_receive_real_clicks() {
    for profile in [Profile::Editor, Profile::Library] {
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts::definitions(fonts::Profile::Editor));
        theme::apply(&ctx, theme::ThemeKind::ProMedium);
        library::apply_tokens(&ctx, library::for_kind(theme::ThemeKind::ProMedium));
        let mut checked = false;
        let mut selected = false;
        let mut choice = false;
        let mut rects = [Rect::ZERO; 4];
        let mut frame = |events: Vec<egui::Event>| {
            ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(270.0, 400.0))), events, ..Default::default() }, |ui| {
                rects[0] = widgets::checkbox(ui, &mut checked, "Enable", profile).rect;
                let r =
                    widgets::selection(ui, "Select", selected, if profile == Profile::Editor { SelectionStyle::Pill } else { SelectionStyle::Segment }, None);
                rects[1] = r.rect;
                if r.clicked() {
                    selected = !selected;
                }
                let r = widgets::choice_button(ui, "Choose", egui::FontId::proportional(12.0), library::get(ui.ctx()).text, paint_arrow);
                rects[2] = r.rect;
                egui::Popup::menu(&r).show(|ui| {
                    let r = ui.selectable_label(choice, "Chosen");
                    rects[3] = r.rect;
                    if r.clicked() {
                        choice = true;
                    }
                });
            })
            .textures_delta
            .clear();
            rects
        };
        let rects = frame(vec![]);
        frame(vec![]);
        for r in &rects[..3] {
            let at = r.center();
            frame(vec![egui::Event::PointerMoved(at)]);
            for pressed in [true, false] {
                frame(vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
            }
        }
        let popup = frame(vec![])[3];
        assert!(popup.is_positive());
        let at = popup.center();
        frame(vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
        }
        assert!(checked);
        assert!(selected);
        assert!(choice);
    }
}

#[test]
fn widget_header_enable_and_alpha_swatch_receive_real_clicks() {
    for kind in [theme::ThemeKind::ProMedium, theme::ThemeKind::StudioLight] {
        for width in [180.0, 270.0] {
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts::definitions(fonts::Profile::Editor));
            library::apply_tokens(&ctx, library::for_kind(kind));
            let mut enabled = false;
            let mut selected = false;
            let mut frame = |events| {
                let mut swatch = Rect::ZERO;
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 200.0))), events, ..Default::default() },
                    |ui| {
                        let (_, toggled) =
                            widgets::library_header(ui, "basic", "Basic", true, Some(enabled), |ui, rect, _, color| paint_arrow(ui, rect, color));
                        if let Some(value) = toggled {
                            enabled = value;
                        }
                        let response =
                            widgets::color_swatch(ui, "swatch", Color32::from_rgba_unmultiplied(180, 80, 30, 90), Vec2::splat(24.0), Some(selected), "Colour");
                        swatch = response.rect;
                        if response.clicked() {
                            selected = !selected;
                        }
                    },
                );
                // A translucent tile must paint a checker under its content/outline.
                assert!(output.shapes.len() > 5);
                output.textures_delta.clear();
                (widgets::take_registry(&ctx), swatch)
            };
            let (registry, swatch) = frame(vec![]);
            let eye = registry.iter().find(|(id, _)| id == "sectionEye:basic").unwrap().1;
            for at in [eye.center(), swatch.center()] {
                frame(vec![egui::Event::PointerMoved(at)]);
                for pressed in [true, false] {
                    frame(vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
                }
            }
            assert!(enabled && selected);
        }
    }
}
