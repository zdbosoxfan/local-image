//! Font registration, UI font scaling and saved theme names.
use egui::{Color32, FontData};
use li_ui_kit::{fonts, theme};
#[test]
fn font_faces_share_original_storage_and_scaling_survives_install() {
    for profile in [fonts::Profile::Editor, fonts::Profile::Library] {
        let definitions = fonts::definitions(profile);
        for (name, bytes) in [
            ("Inter", photocraft_text::fonts::INTER_REGULAR),
            ("Inter-SemiBold", photocraft_text::fonts::INTER_SEMIBOLD),
            ("JetBrainsMono", photocraft_text::fonts::JETBRAINS_MONO_REGULAR),
        ] {
            assert!(std::ptr::eq(definitions.font_data[name].font.as_ref().as_ptr(), bytes.as_ptr()));
        }
    }
    // Saved size is loaded in the first UI pass, before set_fonts has taken effect.
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |ui| {
        fonts::install_editor(ui.ctx());
        fonts::set_ui_font_size(ui.ctx(), fonts::FontSize::Large);
    })
    .textures_delta
    .clear();
    let mut original = 0.0;
    ctx.run_ui(Default::default(), |ui| {
        original = ui.painter().layout_no_wrap("Interface 123".into(), fonts::medium(12.0), Color32::WHITE).size().x;
    })
    .textures_delta
    .clear();
    ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
    let mut enlarged = 0.0;
    ctx.run_ui(Default::default(), |ui| {
        enlarged = ui.painter().layout_no_wrap("Interface 123".into(), fonts::medium(12.0), Color32::WHITE).size().x;
    })
    .textures_delta
    .clear();
    assert!((enlarged - original * 4.0 / 3.0).abs() < 1.0);
    fonts::install_editor(&ctx);
    for _ in 0..2 {
        ctx.run_ui(Default::default(), |ui| {
            let width = ui.painter().layout_no_wrap("Interface 123".into(), fonts::medium(12.0), Color32::WHITE).size().x;
            assert!((width - enlarged).abs() < 1.0);
        })
        .textures_delta
        .clear();
    }
    let mut lazy = FontData::from_static(photocraft_text::fonts::INTER_REGULAR);
    lazy.tweak.scale = 0.9;
    fonts::size_ui_font(&ctx, "lazy-fallback", &mut lazy);
    assert!((lazy.tweak.scale - 1.2).abs() < 1e-6);
}
#[test]
fn theme_serialization_keeps_saved_names_and_defaults() {
    for kind in theme::ThemeKind::ALL {
        let name = format!("\"{kind:?}\"");
        assert_eq!(serde_json::to_string(&kind).unwrap(), name);
        assert_eq!(serde_json::from_str::<theme::ThemeKind>(&name).unwrap(), kind);
    }
    assert_eq!(theme::ThemeKind::default(), theme::ThemeKind::ProMedium);
}
