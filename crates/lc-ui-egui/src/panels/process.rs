//! The Rendering block at the top of Edit (camera profile, tone, highlight reconstruction, style)
//! and the default tone preference.

use egui::vec2;
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, DevelopSettings, Look, Section, Track};
use serde_json::json;

use crate::LightcraftApp;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{divider, register};

/// How the photo becomes a picture before any slider: for a raw, the camera profile, the tone
/// rendition and highlight reconstruction; for every photo, the creative style. `raw` is false
/// for a raw shown from its embedded JPEG, which has no clipped channels to rebuild.
pub fn rendering_section(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, d: &DevelopSettings, raw: bool) {
    crate::widgets::block_header(ui, "rendering", "Rendering");
    if app.session.catalog.photo(id).is_some_and(|p| p.develops_raw()) {
        super::profiles::camera_profile_row(app, ui, id, d);
        look_row(app, ui, d);
    }
    if raw {
        super::develop_tools::highlights_row(app, ui, d);
    }
    style_row(app, ui, d);
    divider(ui);
}

/// The creative style (a look LUT over the rendering), its amount and the style browser.
fn style_row(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 8, bottom: 10 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(li_i18n::library::t("Style")).font(t.font(13.0)).color(t.text_dim));
            let name = lightcraft_engine::presets::profile(&d.profile.id).map(|p| p.name).unwrap_or("Color");
            let r = crate::widgets::dropdown(ui, "profile", li_i18n::library::t(name), t.font(15.0), t.text_label);
            egui::Popup::menu(&r).show(|ui| profile_menu(app, ui, d));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::widgets::icon_button(ui, "profileBrowser", Icon::ProfileGrid, vec2(28.0, 28.0), false, true, "Browse Styles").clicked() {
                    let _ = app.run("panel.profiles", json!({}));
                }
            });
        });
    });
    if d.profile.id != "lc.color" {
        super::edit::control(app, ui, d, "profile.amount", true);
        ui.add_space(6.0);
    }
}

/// The Tone picker (Profile Curve · Soft Film · Sigmoid · Camera · AgX), base curve and hue preservation of a raw.
fn look_row(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let font = egui::TextStyle::Body.resolve(ui.style());
    crate::widgets::develop_body(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(li_i18n::library::t("Tone")).text_style(egui::TextStyle::Body).color(t.text_dim));
            let mut pick = None;
            let r = crate::widgets::dropdown(ui, "developLook", li_i18n::library::t(d.look.label()), font.clone(), t.text_label);
            register(ui.ctx(), "combo:developLook", r.rect);
            egui::Popup::menu(&r).show(|ui| {
                for l in Look::ALL {
                    let choice = ui.selectable_label(d.look == l, li_i18n::library::t(l.label())).on_hover_text(li_i18n::library::t(look_hint(l)));
                    register(ui.ctx(), format!("look:{}", l.id()), choice.rect);
                    if choice.clicked() {
                        pick = Some(l);
                        ui.close();
                    }
                }
            });
            if let Some(l) = pick.filter(|l| *l != d.look) {
                let _ = app.run("develop.look", json!({"look": l.id()}));
            }
        });
        let mut base = d.look_options.base;
        let r = crate::widgets::dropdown(ui, "lookBase", li_i18n::library::t(base.label()), font, t.text_label);
        egui::Popup::menu(&r).show(|ui| {
            // AgX renders Linear as Standard, so it isn't offered
            for b in lightcraft_develop::ToneBase::ALL.into_iter().filter(|b| d.look != Look::Agx || *b != lightcraft_develop::ToneBase::Linear) {
                let choice = ui.selectable_label(base == b, li_i18n::library::t(b.label()));
                register(ui.ctx(), format!("lookBase:{}", b.label()), choice.rect);
                if choice.clicked() {
                    base = b;
                    ui.close();
                }
            }
        });
        if base != d.look_options.base {
            let _ = app.run("develop.merge", json!({"settings":{"look_options":{"base":base}},"label":"Base Curve"}));
        }
    });
    // AgX keeps its own hue path
    if d.look == Look::Agx {
        return;
    }
    let hue_spec = ControlSpec {
        id: "look.huePreservation",
        label: "Hue Preservation",
        section: Section::Profile,
        min: 0.0,
        max: 100.0,
        default: lightcraft_develop::LookOptions::default().hue_preservation,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    if let Some(hue) = crate::widgets::slider(ui, &hue_spec, d.look_options.hue_preservation, true, None).value {
        let _ = app.run("develop.merge", json!({"settings":{"look_options":{"hue_preservation":hue}},"label":"Hue Preservation"}));
    }
}

/// What each tone does (tooltips, the Settings hint).
pub fn look_hint(l: Look) -> &'static str {
    match l {
        Look::Profile => "The tone curve of the camera profile you picked; Soft Film when it has none",
        Look::Adobe => "Bright midtones, a soft toe and a long highlight shoulder",
        Look::Sigmoid => "darktable's neutral scene-referred sigmoid curve, hue preserving",
        Look::Camera => "Matches the camera's own JPEG (or a maker-style curve when the file has no preview)",
        Look::Agx => "Blender's AgX with its Punchy look: bright colours travel toward white like film",
    }
}

/// Settings → Import: the tone new raw photos start with.
pub fn default_look_combo(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let cur = app.session.import_defaults.look;
    let mut pick = None;
    let r = egui::ComboBox::from_id_salt("settingsDefaultLook").width(240.0).selected_text(li_i18n::library::t(cur.label())).show_ui(ui, |ui| {
        for l in Look::ALL {
            if ui.selectable_label(cur == l, li_i18n::library::t(l.label())).on_hover_text(li_i18n::library::t(look_hint(l))).clicked() {
                pick = Some(l);
            }
        }
    });
    register(ui.ctx(), "combo:settingsDefaultLook", r.response.rect);
    if let Some(l) = pick.filter(|l| *l != cur) {
        let _ = app.run("library.preferences", json!({"import": {"look": l.id()}}));
    }
}

/// The style dropdown: Favorites, Recent, one submenu per group, then favourite toggle and
/// Browse….
fn profile_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &DevelopSettings) {
    use lightcraft_engine::presets::{PROFILES, profile, profile_groups};
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(200.0);
    let cur = d.profile.id.as_str();
    // (clicked, hovered)
    let mut pick: (Option<&'static str>, Option<&'static str>) = (None, None);
    let item = |ui: &mut egui::Ui,
                key: &str,
                p: &'static lightcraft_engine::presets::ProfileInfo,
                pick: &mut (Option<&'static str>, Option<&'static str>)| {
        let r = ui.selectable_label(p.id == cur, li_i18n::library::t(p.name));
        register(ui.ctx(), format!("profileMenu:{key}:{}", p.id), r.rect);
        if r.clicked() {
            pick.0 = Some(p.id);
        }
        if r.hovered() {
            pick.1 = Some(p.id);
        }
    };
    let heading = |ui: &mut egui::Ui, s: &str| {
        ui.label(egui::RichText::new(li_i18n::library::t(s)).font(t.semibold(11.5)).color(t.text_dim));
    };
    for (title, key, ids) in [("Favorites", "fav", app.session.profile_favorites.clone()), ("Recent", "recent", app.session.profile_recent.clone())] {
        let list: Vec<_> = ids.iter().filter_map(|id| profile(id)).collect();
        if list.is_empty() {
            continue;
        }
        heading(ui, title);
        for p in list {
            item(ui, key, p, &mut pick);
        }
        ui.separator();
    }
    for g in profile_groups() {
        let r = ui.menu_button(li_i18n::library::t(g), |ui| {
            ui.set_min_width(170.0);
            for p in PROFILES.iter().filter(|p| p.group == g) {
                item(ui, "group", p, &mut pick);
            }
        });
        register(ui.ctx(), format!("profileMenu:groupMenu:{g}"), r.response.rect);
    }
    ui.separator();
    if let Some(p) = profile(cur) {
        let fav = app.session.profile_favorites.iter().any(|f| f == p.id);
        let label = if fav {
            li_i18n::tr_format!("Remove “{}” from Favorites", li_i18n::library::t(p.name))
        } else {
            li_i18n::tr_format!("Add “{}” to Favorites", li_i18n::library::t(p.name))
        };
        let r = ui.button(label);
        register(ui.ctx(), "profileMenu:toggleFavorite", r.rect);
        if r.clicked() {
            let _ = app.run("profile.favorite", json!({"id": p.id}));
        }
    }
    let r = ui.button(li_i18n::library::t("Browse…"));
    register(ui.ctx(), "profileMenu:browse", r.rect);
    if r.clicked() {
        let _ = app.run("panel.profiles", json!({}));
    }
    // resting on a profile previews it in the loupe
    if let Some(p) = pick.1.and_then(profile)
        && p.id != cur
    {
        let mut s = d.clone();
        s.profile.id = p.id.to_string();
        s.profile.amount = 100.0;
        app.hover_preview = Some(crate::HoverPreview { label: li_i18n::tr_format!("Style: {}", li_i18n::library::t(p.name)), settings: s });
    }
    if let Some(id) = pick.0 {
        let _ = app.run("develop.profile", json!({"id": id}));
    }
}
