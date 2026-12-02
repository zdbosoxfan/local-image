//! Settings › Attributions and About › Attributions: the shared page of [`li_attributions`] (every
//! project, model, asset and crate Local Image uses, with licences), and About › Contributors and
//! Models from [`li_attributions::credits`], with links opened through this app's link service.
//! Automation ids: `field:attributionsSearch`, `attribution:{name}` for each entry drawn, and
//! `button:creditsGrabBag` / `button:creditsTable`.

use crate::LightcraftApp;

/// State keys of the two places the page appears.
pub const SETTINGS: &str = "lc-settings";
pub const ABOUT: &str = "lc-about";

/// Height of the About window's scrolling credits lists (the dialog is a fixed-size, centred window).
const CREDITS_HEIGHT: f32 = 360.0;

/// About › Contributors.
pub fn contributors(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let out = li_attributions::credits::contributors(ui, CREDITS_HEIGHT);
    if let Some(r) = out.grab_bag {
        crate::widgets::register(ui.ctx(), "button:creditsGrabBag", r);
    }
    if let Some(r) = out.table {
        crate::widgets::register(ui.ctx(), "button:creditsTable", r);
    }
    open(app, out.open_url);
}

/// About › Models.
pub fn models(ui: &mut egui::Ui) {
    li_attributions::credits::models(ui, CREDITS_HEIGHT);
}

/// Draw the page; `salt` is [`SETTINGS`] or [`ABOUT`].
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, salt: &str) {
    let tr = |s: &'static str| li_i18n::library::t(s).to_string();
    let out = li_attributions::show(ui, salt, 400.0, &tr);
    if let Some(r) = out.search {
        crate::widgets::register(ui.ctx(), "field:attributionsSearch", r);
    }
    for (name, rect) in out.rows {
        crate::widgets::register(ui.ctx(), format!("attribution:{name}"), rect);
    }
    open(app, out.open_url);
}

fn open(app: &mut LightcraftApp, url: Option<String>) {
    if let Some(url) = url
        && let Err(e) = crate::links::open(app, &url)
    {
        log::warn!("could not open {url}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use crate::LightcraftApp;
    use crate::headless::Headless;

    fn headless() -> Headless {
        let services = crate::Services { png: None, ..Default::default() };
        Headless::new(LightcraftApp::new(lightcraft_engine::Session::new(), services), [1300.0, 900.0], 1.0)
    }

    /// Search the page drawn under `salt` for each name and expect its row on screen.
    fn lists(h: &mut Headless, salt: &str) {
        let t = Duration::from_secs(10);
        for name in ["darktable", "LensFun", "Lucide icons", "egui", "wgpu"] {
            li_attributions::set_query(&h.view.ctx, salt, name);
            h.step();
            h.step();
            let r = h.request("ui.widgets", json!({"filter": "attribution:"}), t);
            let rows = r["result"].as_array().cloned().unwrap_or_default();
            assert!(rows.iter().any(|w| w["id"] == format!("attribution:{name}")), "{salt}: {name} is listed: {r}");
        }
        li_attributions::set_query(&h.view.ctx, salt, "");
    }

    #[test]
    fn settings_has_an_attributions_tab() {
        let mut h = headless();
        let t = Duration::from_secs(10);
        let r = h.request("ui.key", json!({"key": ",", "cmd": true}), t);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "button:settingsTab-attributions"}), t);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::Settings { tab: "attributions".into() }));
        h.step();
        let r = h.request("ui.widgets", json!({"filter": "field:attributionsSearch"}), t);
        assert_eq!(r["result"].as_array().map(Vec::len), Some(1), "{r}");
        lists(&mut h, super::SETTINGS);
    }

    #[test]
    fn about_has_an_attributions_tab() {
        let mut h = headless();
        let t = Duration::from_secs(10);
        let r = h.request("ui.menu.invoke", json!({"id": "app.about"}), t);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "button:aboutTab-attributions"}), t);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let tab = crate::panels::dialogs::ABOUT_TABS.iter().position(|(id, _)| *id == "attributions");
        assert_eq!(h.view.ctx.data_mut(|d| d.get_temp::<u8>(egui::Id::new("about_tab"))).map(usize::from), tab);
        lists(&mut h, super::ABOUT);
        assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::About));
    }
}
