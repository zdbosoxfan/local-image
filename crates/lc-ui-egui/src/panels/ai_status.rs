//! The AI masking status under the Masking panel's mask buttons: a model download in progress,
//! what a model is finding (the people on the photo included), the hint of the tool in hand, and
//! how the last run ended.

use std::sync::Arc;
use std::time::Duration;

use egui::RichText;
use li_i18n::library::t;
use lightcraft_develop::mask_kind::Making;
use lightcraft_develop::{DevelopSettings, MaskShape};
use serde_json::json;

use crate::LightcraftApp;
use crate::mask_ui::Tool;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

/// What the status line keeps between frames.
#[derive(Default)]
pub struct Status {
    /// How the last run ended, said until the app time `.1` (seconds).
    pub note: Option<(String, f64)>,
    /// The note says a run failed.
    failed: bool,
    /// The active photo's settings when failed shapes were last retried: a change retries them.
    pub(crate) seen: Option<Arc<DevelopSettings>>,
}

/// Say `text` in the status line for `secs` seconds, in place of what it said.
pub fn say(app: &mut LightcraftApp, ctx: &egui::Context, text: impl Into<String>, secs: f64) {
    app.ai_status.note = Some((text.into(), ctx.input(|i| i.time) + secs));
    app.ai_status.failed = false;
    ctx.request_repaint_after(Duration::from_secs_f64(secs));
}

/// [`say`] that a run failed: the text is drawn in the reject colour.
pub fn say_failed(app: &mut LightcraftApp, ctx: &egui::Context, text: impl Into<String>, secs: f64) {
    say(app, ctx, text, secs);
    app.ai_status.failed = true;
}

/// [`say`] where it is seen: the status line is drawn only in the Masking panel, so elsewhere (the
/// Edit panel's layer bar, full-screen preview) a toast says it too.
pub fn tell(app: &mut LightcraftApp, ctx: &egui::Context, text: impl Into<String>, secs: f64) {
    let text = text.into();
    if !line_shown(app) {
        app.toast_for(ctx, text.clone(), secs);
    }
    say(app, ctx, text, secs);
}

/// [`say_failed`] where it is seen, as [`tell`]: elsewhere an error toast says it too.
pub fn tell_failed(app: &mut LightcraftApp, ctx: &egui::Context, text: impl Into<String>, secs: f64) {
    let text = text.into();
    if !line_shown(app) {
        app.toast_error(ctx, text.clone());
    }
    say_failed(app, ctx, text, secs);
}

fn line_shown(app: &LightcraftApp) -> bool {
    app.ui.right == crate::state::RightPanel::Masking && !app.ui.fullscreen
}

/// What the status line says at app time `now`, if anything, and whether it offers Stop (a
/// model is finding a shape).
pub fn line(app: &LightcraftApp, now: f64) -> Option<(String, bool)> {
    if let Some(name) = finding(app) {
        return Some((t("Finding the {name}…").replace("{name}", &name), true));
    }
    let seg = &app.session.segmenter;
    let text = if seg.analyzing() {
        t("Analyzing the photo for AI masks…")
    } else if seg.busy() {
        t("Selecting…")
    } else {
        match Tool::of(&app.ui.tool) {
            Tool::Object => t("Click to add, right-click to exclude, or drag a box; Esc to finish"),
            // without the Object model a click cannot add sky, only take out what is not sky
            Tool::SkyPick if app.missing_model("object").is_some() => t("Right-click to remove sky (adding needs the Object model); Esc to finish"),
            Tool::SkyPick => t("Click to add sky, right-click to remove; Esc to finish"),
            // (a pick refused says why until the note runs out)
            Tool::Person => {
                let note = app.ai_status.note.as_ref().filter(|(_, until)| now < *until).map(|(text, _)| text.as_str());
                note.or_else(|| app.ui.mask.choosing.as_ref()?.ask.as_ref().map(crate::panels::masking::people::words))?
            }
            _ => return app.ai_status.note.as_ref().filter(|(_, until)| now < *until).map(|(text, _)| (text.clone(), false)),
        }
    };
    Some((text.to_string(), false))
}

/// The shape a model is finding on the active photo, in lower case ("subject", "hair", or
/// "landscape" for the Landscape find), while one is. A shape added without its model (Not Now)
/// is not named while its model is missing.
fn finding(app: &LightcraftApp) -> Option<String> {
    let id = app.session.active()?;
    app.session.enhance.running_for(id).any(|j| j.kind == lightcraft_engine::enhance::JobKind::Masks).then_some(())?;
    if app.ui.mask.choosing.as_ref().is_some_and(|c| c.ask.is_none()) {
        return Some(t("people").to_string());
    }
    if app.ui.mask.landscape.as_ref().is_some_and(|f| f.photo == id && f.offers.is_none()) {
        return Some(t("landscape").to_string());
    }
    let d = app.session.develop_of(id)?;
    let waiting = d.masks.iter().flat_map(|m| &m.components).map(|c| &c.shape).find(|shape| {
        let kind = lightcraft_develop::kind_of(shape);
        kind.making != Making::Picked
            && !kind.models.required.is_empty()
            && !lightcraft_engine::quickseg::is_model_mask(shape)
            && !(lightcraft_engine::quickseg::declined(shape) && app.missing_model(kind.id).is_some())
    });
    Some(waiting.map_or_else(|| t("mask").to_string(), |shape| li_i18n::library::in_sentence(&shape_label(shape))))
}

/// A shape's name in the UI language: People's parts, Landscape's class, else its kind.
fn shape_label(shape: &MaskShape) -> String {
    match shape {
        MaskShape::People { parts, .. } => parts.iter().map(|p| t(li_seg::sam3::label_of(p).unwrap_or(p))).collect::<Vec<_>>().join(", "),
        MaskShape::Landscape { class, .. } => t(li_seg::landscape::label_of(class).unwrap_or(class)).to_string(),
        _ => t(lightcraft_develop::kind_of(shape).label).to_string(),
    }
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let tokens = Tokens::get(ui.ctx());
    download(app, ui, &tokens);
    let now = ui.input(|i| i.time);
    let Some((text, stop)) = line(app, now) else { return };
    let seg = &app.session.segmenter;
    let working = stop || seg.analyzing() || seg.busy();
    let failed = !working && app.ai_status.failed && app.ai_status.note.as_ref().is_some_and(|(note, _)| *note == text);
    let label = RichText::new(text).color(if failed { tokens.reject } else { tokens.text_dim });
    ui.add_space(4.0);
    let r = if working {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(label)
        })
        .inner
    } else {
        ui.label(label)
    };
    register(ui.ctx(), "maskStatus", r.rect);
    if stop
        && text_button(ui, "maskStop", "Stop", false).clicked()
        && let Err(e) = app.run("mask.cancel", json!({}))
    {
        app.toast_error(ui.ctx(), e);
    }
    if working {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
}

/// The model download while its dialog is closed: how far it is, and Details (the dialog).
fn download(app: &mut LightcraftApp, ui: &mut egui::Ui, tokens: &Tokens) {
    let Some(model) = app.ui.model_downloading.filter(|_| app.ui.dialog.is_none()) else { return };
    let status = app.model_status(model);
    let d = &status["download"];
    if d["running"] != true {
        return;
    }
    let (done, total) = (d["done"].as_u64().unwrap_or(0), d["total"].as_u64().unwrap_or(0));
    let mb = |bytes: u64| format!("{:.0}", bytes as f64 / 1e6);
    let text = t("Downloading {model}: {done} of {total} MB")
        .replace("{model}", status["label"].as_str().unwrap_or(model))
        .replace("{done}", &mb(done))
        .replace("{total}", &mb(total));
    ui.add_space(4.0);
    ui.label(RichText::new(text).color(tokens.text_dim));
    ui.horizontal(|ui| {
        let kit = li_ui_kit::widgets::Profile::Library.tokens(ui.ctx());
        let width = (ui.available_width() - 110.0).max(60.0);
        let r = li_ui_kit::progress::bar_with_percent(ui, width, li_ui_kit::progress::fraction(done, total), &kit);
        register(ui.ctx(), "maskModelProgress", r);
        if text_button(ui, "maskModelDetails", "Details", false).clicked() {
            app.offer_model_download(model, None);
        }
    });
    ui.ctx().request_repaint_after(Duration::from_millis(250));
}

/// A download size: "24 MB", "1.04 GB".
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e9 { format!("{:.2} GB", b / 1e9) } else { format!("{:.0} MB", b / 1e6) }
}

/// A mask button's tooltip while the model its shape needs is missing ("Needs the Subject
/// model (224 MB, downloaded on first use)"); `None` when the model is there.
pub fn model_tip(app: &LightcraftApp, kind: &str) -> Option<String> {
    let spec = app.missing_model(kind)?;
    let name = lightcraft_develop::mask_kind::kind(kind).map_or(spec.label, |k| k.label);
    Some(t("Needs the {model} model ({size}, downloaded on first use)").replace("{model}", t(name)).replace("{size}", &size(spec.download_bytes())))
}
