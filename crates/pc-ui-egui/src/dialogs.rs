//! Dialogs rendered from `UiState::dialogs`. Field values live in the dialog data, so automation can
//! set them (`ui.dialog.set`) and confirm (`ui.dialog.confirm`) exactly like a user.

use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::state::{Dialog, DialogKind};
use crate::widgets::{ButtonRole, DialogButton, dialog_buttons};

/// Where this frame's dialogs are on screen (the canvas reads last frame's: it draws first).
const RECTS: &str = "pc-dialog-rects";
const DOCUMENT_TARGET: &str = "__dialogTarget";

fn document_target(app: &PhotocraftApp) -> Option<Value> {
    let state = app.session.active()?;
    Some(json!({"doc":state.doc.id.0,"revision":state.revision,"active":state.active_layer.map(|layer|layer.0),
        "layers":state.selected_layers().iter().map(|layer|layer.0).collect::<Vec<_>>()}))
}

/// Open a document-editing dialog against its current document/layer snapshot. Modal input
/// blocking cannot prevent a previously admitted background file open from changing focus.
pub(crate) fn open_document_dialog(app: &mut PhotocraftApp, kind: DialogKind, mut fields: serde_json::Map<String, Value>) -> u64 {
    let mut target = document_target(app).unwrap_or(Value::Null);
    if kind == DialogKind::LayerStyle {
        // Style swatches intentionally apply immediately in this dialog. Its explicit layer
        // parameter stays fixed, so only document identity must remain unchanged.
        target = target.get("doc").map_or(Value::Null, |doc| json!({"doc":doc}));
    }
    fields.insert(DOCUMENT_TARGET.into(), target);
    app.ui.open_dialog(kind, fields)
}

/// Validate only the fields captured by the opener; app-level dialogs and profile decisions
/// have their own target contracts and do not carry this marker.
pub(crate) fn validate_document_target(app: &PhotocraftApp, fields: &serde_json::Map<String, Value>) -> Result<(), String> {
    let Some(expected) = fields.get(DOCUMENT_TARGET) else { return Ok(()) };
    let current = document_target(app).ok_or_else(|| tl!("The document was closed; reopen the dialog").to_string())?;
    if expected.as_object().is_none_or(|expected| expected.iter().any(|(key, value)| current.get(key) != Some(value))) {
        return Err(tl!("The document or layer changed; reopen the dialog").into());
    }
    Ok(())
}

/// A stale custom full-canvas dialog keeps its draft for cancellation, but cannot keep editing
/// or previewing another document. Reuse the standard modal/buttons for that recovery state.
pub(crate) fn stale_document_notice(ctx: &egui::Context, id: &str, title: &str) -> bool {
    let modal = egui::Modal::new(egui::Id::new(id)).show(ctx, |ui| {
        ui.set_max_width(440.0);
        ui.label(egui::RichText::new(title).font(crate::theme::semibold(15.0)));
        ui.label(tl!("The document or layer changed; reopen the dialog"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            dialog_buttons(ui, &[DialogButton::new(ButtonRole::Cancel, tl!("Cancel"), 84.0)]).is_some()
        })
        .inner
    });
    modal.inner || (modal.is_top_modal && !modal.any_popup_open && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)))
}

fn rects(ctx: &egui::Context) -> Vec<egui::Rect> {
    ctx.data(|m| m.get_temp(egui::Id::new(RECTS))).unwrap_or_default()
}

/// The window drag target must not cover a dialog which has been moved into the title bar.
pub(crate) fn titlebar_drag_area_is_clear(ctx: &egui::Context, area: egui::Rect) -> bool {
    rects(ctx).iter().all(|dialog| !dialog.intersects(area))
}

/// With a dialog open the rest of the window is inert (egui's modal layer), but like Photoshop the
/// image can still be panned and zoomed under it. The pointer position when it is over `canvas`
/// and not over a dialog or one of its popups.
pub fn free_pointer_over(ctx: &egui::Context, canvas: egui::Rect) -> Option<egui::Pos2> {
    if egui::Popup::is_any_open(ctx) {
        return None;
    }
    let p = ctx.pointer_hover_pos()?;
    let rects = rects(ctx);
    (canvas.contains(p) && !rects.iter().any(|r| r.contains(p))).then_some(p)
}

/// Pan drag under an open dialog: Space-drag, middle-drag, or a drag with the Hand tool, started on
/// the free canvas. Returns this frame's pointer movement.
pub fn pan_delta(ctx: &egui::Context, canvas: egui::Rect, hand: bool) -> Option<egui::Vec2> {
    let rects = rects(ctx);
    let (origin, panning, delta) = ctx.input(|i| {
        let p = &i.pointer;
        (p.press_origin(), p.middle_down() || (p.primary_down() && (hand || i.key_down(egui::Key::Space))), p.delta())
    });
    let origin = origin?;
    (panning && canvas.contains(origin) && !rects.iter().any(|r| r.contains(origin))).then_some(delta)
}

/// A click or drag with the primary button started on the free canvas under an open dialog, Space
/// not held: where the pointer is this frame. The press itself counts even when it is released in
/// the same frame (a quick click, `ui.click`); the drag only while it stays on the free canvas.
pub fn free_press(ctx: &egui::Context, canvas: egui::Rect) -> Option<egui::Pos2> {
    if egui::Popup::is_any_open(ctx) {
        return None;
    }
    let rects = rects(ctx);
    let free = |p: egui::Pos2| canvas.contains(p) && !rects.iter().any(|r| r.contains(p));
    ctx.input(|i| {
        if i.key_down(egui::Key::Space) {
            return None;
        }
        let pressed = i.events.iter().rev().find_map(|e| match e {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => Some(*pos),
            _ => None,
        });
        if let Some(p) = pressed {
            return free(p).then_some(p);
        }
        let held = i.pointer.primary_down() && i.pointer.press_origin().is_some_and(free);
        i.pointer.latest_pos().filter(|p| held && free(*p))
    })
}

pub fn show(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let dialogs = app.ui.dialogs.clone();
    let mut shown = Vec::new();
    for d in dialogs {
        if d.fields.contains_key("__export") && crate::export_dialog::settings_hidden(app, ctx) {
            continue;
        }
        let lang = if crate::prefs_ui::is_preferences(&d.fields) {
            li_i18n::Lang::from_pref(d.fields.get("values").and_then(|v| v.pointer("/interface/language")).and_then(Value::as_str).unwrap_or("auto"))
        } else {
            li_i18n::current()
        };
        let _language = li_i18n::language_scope(lang);
        let mut fields = d.fields.clone();
        let mut outcome: Option<bool> = None; // Some(true)=OK, Some(false)=Cancel
        let mut apply_requested = false;
        let title = display_title(&d);
        let id = egui::Id::new(("dialog", d.id));
        // Opens centred, then its top-left stays put (offset from the window's top-left, moved by
        // dragging the title bar; view state only, so egui memory): a dialog whose body grows, like
        // Layer Style switching effects, extends down and right instead of re-centring.
        let pinned: Option<egui::Vec2> = ctx.data(|m| m.get_temp(id));
        let mut drag = egui::Vec2::ZERO;
        let mut sizing = false;
        let mut processor_alert = None;
        let area = match pinned {
            Some(offset) => egui::Modal::default_area(id).anchor(egui::Align2::LEFT_TOP, offset),
            None => egui::Modal::default_area(id),
        };
        // Photoshop doesn't dim the window behind dialogs: previews must be judged at true contrast.
        let modal = egui::Modal::new(id).area(area).backdrop_color(egui::Color32::TRANSPARENT).show(ctx, |ui| {
            sizing = ui.is_sizing_pass();
            ui.set_min_width(380.0);
            let wide = crate::prefs_ui::width(&d.fields)
                .map(|width| if crate::prefs_ui::is_preferences(&d.fields) { width.min((ctx.content_rect().width() - 48.0).max(460.0)) } else { width });
            if let Some(w) = wide {
                ui.set_min_width(w.min(460.0));
            }
            if d.kind == DialogKind::NewDocument {
                ui.set_min_width(800.0);
            }
            // The About window: room for the contributor table, the same width on every tab.
            let about_tabs = d.kind == DialogKind::About && d.fields.get("systemInfo").and_then(Value::as_bool) != Some(true);
            if about_tabs {
                ui.set_min_width(700.0);
            }
            ui.set_max_width(wide.unwrap_or(if d.kind == DialogKind::NewDocument {
                800.0
            } else if about_tabs {
                700.0
            } else if d.kind == DialogKind::LayerStyle || d.fields.contains_key("__export") || crate::color_picker_ui::owns(&d.fields) {
                600.0
            } else {
                440.0
            }));
            if let Some(w) = crate::file_ui::dialog_width(&d.fields) {
                ui.set_min_width(w);
                ui.set_max_width(w);
            }
            let t = ui.add(egui::Label::new(egui::RichText::new(&title).font(crate::theme::semibold(15.0))).selectable(false)).rect;
            let bar = egui::Rect::from_min_max(t.min, egui::pos2(ui.max_rect().right(), t.bottom()));
            drag = ui.interact(bar, id.with("title"), egui::Sense::drag()).drag_delta();
            ui.add_space(4.0);
            crate::widgets::hairline(ui);
            ui.add_space(8.0);
            if let Err(error) = validate_document_target(app, &fields) {
                app.filter_preview = None;
                if crate::color_range_ui::owns(&fields) {
                    app.color_range = None;
                }
                ui.add(egui::Label::new(egui::RichText::new(error).color(crate::theme::Tokens::get(ctx).warning)).wrap());
            } else {
                match d.kind {
                    DialogKind::NewDocument => crate::new_doc_ui::body(ui, &mut fields),
                    DialogKind::About if fields.get("systemInfo").and_then(Value::as_bool) == Some(true) => {
                        let lines = crate::gpu_status::system_info(app);
                        for l in &lines {
                            ui.add(egui::Label::new(egui::RichText::new(l).font(crate::theme::mono(12.0))).selectable(true));
                        }
                        ui.add_space(8.0);
                        if crate::widgets::secondary_button(ui, tl!("Copy"), 84.0).clicked() {
                            ui.ctx().copy_text(lines.join("\n"));
                        }
                    }
                    DialogKind::About => {
                        // Tabs About · Contributors · Models (craftrules standards/contributors.md). The
                        // tab is a dialog field, so automation can switch it with `ui.dialog.set`.
                        let tab = about_tab(&fields);
                        let mut chosen = tab;
                        ui.horizontal(|ui| {
                            for (key, label) in [
                                ("about", tl!("About")),
                                ("contributors", tl!("Contributors")),
                                ("models", tl!("Models")),
                                ("attributions", tl!("Attributions")),
                            ] {
                                if crate::widgets::pill_tab(ui, label, tab == key).clicked() {
                                    chosen = key;
                                }
                            }
                        });
                        if chosen != tab {
                            fields.insert("tab".into(), json!(chosen));
                        }
                        ui.add_space(8.0);
                        match chosen {
                            "contributors" => crate::attributions::contributors(app, ui),
                            "models" => crate::attributions::models(ui),
                            "attributions" => crate::attributions::about(app, ui),
                            _ => {
                                ui.label(tl!("Local Image — an open-source, native image editor written in Rust."));
                                ui.label(li_i18n::fmt(tl!("Version {version}"), &[("version", &photocraft_engine::build_info::long_version())]));
                                ui.add_space(12.0);
                                ui.vertical_centered(|ui| {
                                    crate::links::link_row(app, ui);
                                });
                                ui.add_space(10.0);
                                ui.weak("egui · wgpu · photocraft-engine");
                            }
                        }
                    }
                    DialogKind::Command if crate::fill_ui::owns(&fields) => crate::fill_ui::body(app, ui, &mut fields),
                    DialogKind::Command if crate::rasterize_prompt::owns(&fields) => crate::rasterize_prompt::body(ui, &fields),
                    DialogKind::Command if crate::disk_change_prompt::owns(&fields) => crate::disk_change_prompt::body(ui, &fields),
                    DialogKind::Command if crate::variables_ui::owns(&fields) => crate::variables_ui::body(app, ui, &mut fields),
                    DialogKind::Command if crate::file_ui::owns(&fields) => crate::file_ui::body(app, ui, &mut fields),
                    DialogKind::Command if crate::color_picker_ui::owns(&fields) => crate::color_picker_ui::body(ui, &mut fields),
                    DialogKind::Command if crate::color_range_ui::owns(&fields) => crate::color_range_ui::body(app, ui, &mut fields),
                    DialogKind::Command if crate::prefs_ui::owns(&fields) => crate::prefs_ui::body(app, ui, &mut fields),
                    DialogKind::Command if fields.contains_key("__export") => crate::export_dialog::body(app, ui, &mut fields),
                    DialogKind::Command if fields.contains_key("__sizing") => crate::sizing::body(ui, &mut fields),
                    DialogKind::Command if crate::adjust_dialog::owns(&fields) => crate::adjust_dialog::body(app, ui, &mut fields),
                    DialogKind::Command if fields.contains_key("__filter") => {
                        // Color Settings: the monitor profile in use can change while it is open.
                        if fields.get("__command").and_then(Value::as_str) == Some("edit.colorSettings") {
                            fields.insert("__note".into(), Value::String(crate::monitor_status::note(app)));
                        }
                        crate::filter_dialog::body(ui, &mut fields)
                    }
                    DialogKind::Command if crate::image_processor_ui::owns(&fields) => processor_alert = crate::image_processor_ui::body(ui, &mut fields),
                    DialogKind::Command if fields.contains_key("__form") => crate::view_cmds::form_body(ui, &mut fields),
                    DialogKind::Command => {}
                    DialogKind::LayerStyle => crate::layer_style::body(app, ui, &mut fields),
                    DialogKind::Error => {
                        ui.label(fields.get("message").and_then(Value::as_str).unwrap_or("Error"));
                    }
                }
            }
            ui.add_space(8.0);
            // Align::Min, not Center: a centred row fills the height left over from last frame's
            // (larger) size, so a dialog whose body gets shorter would never shrink back.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if matches!(d.kind, DialogKind::About | DialogKind::Error) {
                    if dialog_buttons(ui, &[DialogButton::new(ButtonRole::Default, tl!("OK"), 84.0)]).is_some() {
                        outcome = Some(false);
                    }
                } else {
                    let ok_label = if crate::image_processor_ui::owns(&d.fields) {
                        tl!("Run")
                    } else if d.kind == DialogKind::NewDocument {
                        tl!("Create")
                    } else if d.fields.contains_key("__export") {
                        tl!("Export")
                    } else if crate::disk_change_prompt::owns(&d.fields) {
                        tl!("Replace")
                    } else {
                        crate::file_ui::ok_label(&d.fields).unwrap_or(tl!("OK"))
                    };
                    let ok = DialogButton::new(ButtonRole::Default, ok_label, 84.0);
                    let cancel = DialogButton::new(ButtonRole::Cancel, if d.kind == DialogKind::NewDocument { tl!("Close") } else { tl!("Cancel") }, 84.0);
                    let clicked = if d.kind == DialogKind::Command && crate::prefs_ui::is_preferences(&fields) {
                        let changed = crate::prefs_ui::preferences_changed(app, &fields);
                        dialog_buttons(ui, &[ok, cancel, DialogButton::new(ButtonRole::Apply, tl!("Apply"), 84.0).enabled(changed)])
                    } else {
                        dialog_buttons(ui, &[ok, cancel])
                    };
                    match clicked {
                        Some(ButtonRole::Cancel) => outcome = Some(false),
                        Some(ButtonRole::Apply) => apply_requested = true,
                        Some(_) => outcome = Some(true),
                        None => {}
                    }
                }
            });
            // The frame around the content (Frame::popup's margin and stroke).
            ui.min_rect().expand(ui.spacing().menu_margin.sum().max_elem() + 2.0)
        });
        shown.push(modal.inner);
        // Default keys belong to the visible modal. A popup may use Enter to select a row;
        // consume it only once after the modal reports who owns the keyboard this pass.
        if outcome.is_none()
            && !matches!(d.kind, DialogKind::About | DialogKind::Error)
            && modal.is_top_modal
            && !modal.any_popup_open
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        {
            outcome = Some(true);
        }
        // Pin once laid out at its real size (the first frame is an invisible sizing pass).
        if !sizing && (pinned.is_none() || drag != egui::Vec2::ZERO) {
            let screen = ctx.content_rect();
            // Keep the whole dialog (and so its title bar) on screen.
            let room = (screen.size() - modal.response.rect.size()).max(egui::Vec2::ZERO);
            let offset = pinned.unwrap_or(modal.response.rect.min - screen.min) + drag;
            ctx.data_mut(|m| m.insert_temp(id, offset.clamp(egui::Vec2::ZERO, room)));
        }
        // Esc cancels (topmost dialog, no popup open). A click outside does nothing: Photoshop keeps
        // the dialog, and the pointer may be panning or zooming the canvas under it.
        if outcome.is_none()
            && (modal.response.should_close()
                || (modal.is_top_modal && !modal.any_popup_open && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))))
        {
            outcome = Some(false);
        }
        outcome = crate::image_processor_ui::finish(&mut app.ui, modal.is_top_modal, processor_alert, outcome);
        if let Some(dm) = app.ui.dialog_mut(d.id) {
            dm.fields = fields;
        }
        if apply_requested
            && outcome.is_none()
            && let Err(error) = crate::prefs_ui::apply(app, d.id)
        {
            app.ui.status = error;
            app.ui.status_error = true;
        }
        match outcome {
            Some(true) => {
                if let Err(e) = confirm(app, d.id)
                    && e != "cancelled"
                {
                    app.ui.status = if d.fields.contains_key("__export") { li_i18n::fmt(tl!("Export failed: {error}"), &[("error", &e)]) } else { e };
                    app.ui.status_error = true;
                }
            }
            Some(false) => {
                cancel(app, d.id);
                app.filter_preview = None;
                app.color_range = None;
            }
            None => {}
        }
    }
    ctx.data_mut(|m| m.insert_temp(egui::Id::new(RECTS), shown));
}

/// The About window's tabs, as stored in its `tab` field.
pub const ABOUT_TABS: [&str; 4] = ["about", "contributors", "models", "attributions"];

/// The About tab to show: the `tab` field when it names one, otherwise "about".
fn about_tab(fields: &serde_json::Map<String, Value>) -> &'static str {
    let want = fields.get("tab").and_then(Value::as_str).unwrap_or("");
    ABOUT_TABS.iter().copied().find(|t| *t == want).unwrap_or("about")
}

/// The dialog title as shown: [`title`] in the UI language.
fn display_title(d: &Dialog) -> String {
    match d.kind {
        DialogKind::Command => {
            let label = d.fields.get("__label").and_then(Value::as_str).unwrap_or("Command");
            // Dialog labels are catalogued with their "…" ("Export As…"); some commands omit it.
            let with_dots = format!("{}…", label.trim_end_matches('…'));
            let shown = if li_i18n::has(li_i18n::current(), label) { tl!(label) } else { tl!(&with_dots) };
            shown.trim_end_matches('…').to_string()
        }
        _ => tl!(&title(d)).to_string(),
    }
}

pub fn title(d: &Dialog) -> String {
    match d.kind {
        DialogKind::NewDocument => "New Document".into(),
        DialogKind::About if d.fields.get("systemInfo").and_then(Value::as_bool) == Some(true) => "System Info".into(),
        DialogKind::About => "About Local Image".into(),
        DialogKind::LayerStyle => "Layer Style".into(),
        DialogKind::Command => d.fields.get("__label").and_then(Value::as_str).unwrap_or("Command").trim_end_matches('…').to_string(),
        DialogKind::Error => "Error".into(),
    }
}

/// Cancel a dialog, including any toolbar preview. Used by the UI and automation.
pub fn cancel(app: &mut PhotocraftApp, id: u64) -> Option<crate::state::Dialog> {
    let dialog = app.ui.close_dialog(id)?;
    if dialog.fields.contains_key("__export") {
        crate::export_dialog::complete(app);
    }
    crate::prefs_ui::cancel(app, &dialog.fields);
    Some(dialog)
}

type Fields = serde_json::Map<String, Value>;

/// The markers [`confirm`] and [`cancel`] choose a dialog's handler by: keys the code opening a
/// dialog puts in its fields. Keep in step with their arms.
const ROUTES: &[fn(&Fields) -> bool] = &[
    crate::fill_ui::owns,
    crate::rasterize_prompt::owns,
    crate::disk_change_prompt::owns,
    crate::variables_ui::owns,
    crate::file_ui::owns,
    crate::color_picker_ui::owns,
    crate::color_range_ui::owns,
    crate::prefs_ui::owns,
    |f| f.contains_key("__export"),
    |f| f.contains_key("__smartFilter"),
];

/// Whether `key` is a marker that picks a dialog's handler. Automation may change the values of
/// a dialog's fields, private ones included, but never add a marker: a dialog it opened would
/// otherwise confirm through another dialog's handler, one its command was never judged for.
pub(crate) fn is_route_marker(key: &str) -> bool {
    let probe = Fields::from_iter([(key.to_string(), Value::Bool(true))]);
    ROUTES.iter().any(|owns| owns(&probe))
}

/// The file command a dialog's handler stands for when it writes files, or asks where to, itself
/// rather than by running the dialog's `__command` (a disk-change save, Export As, Save for Web),
/// so automation is judged for that command. Print runs `file.print`, which the engine judges.
fn file_command(fields: &Fields) -> Option<&'static str> {
    if crate::disk_change_prompt::owns(fields) {
        Some("file.save")
    } else if fields.contains_key("__export") {
        Some("file.export.exportAs")
    } else if fields.contains_key("__web") {
        Some("file.export.saveForWebLegacy")
    } else {
        None
    }
}

/// Layers to Files refused its destination: brings the dialog back with every value, under an
/// alert that says why.
fn layers_to_files_destination_alert(app: &mut PhotocraftApp, d: &Dialog, error: &str) {
    let message = if error == "Please specify destination." {
        tl!("Please specify destination.")
    } else if error.starts_with("Destination does not exist:") {
        tl!("Destination does not exist.")
    } else {
        return;
    };
    app.ui.dialogs.push(d.clone());
    app.ui.open_dialog(DialogKind::Error, Fields::from_iter([("message".into(), json!(message))]));
}

/// Confirm a dialog: run its action and close it. Used by the OK button and by automation.
pub fn confirm(app: &mut PhotocraftApp, id: u64) -> Result<Value, String> {
    if let Some(dialog) = app.ui.dialogs.iter().find(|dialog| dialog.id == id) {
        validate_document_target(app, &dialog.fields)?;
    }
    // A control request installs the session gate; synthetic input sets `automation_input`.
    // Either way a handler's own file access is judged before it runs, as its command would be.
    if (app.automation_input || app.session.authorize.is_some())
        && let Some(d) = app.ui.dialogs.iter().find(|d| d.id == id)
        && let Some(command) = file_command(&d.fields)
        && let Some(authorize) = app.services.automation_command.as_ref()
    {
        authorize(command, &Value::Object(d.fields.clone()))?;
    }
    if let Some(d) = app.ui.dialogs.iter().find(|d| d.id == id)
        && (crate::prefs_ui::is_preferences(&d.fields) || crate::color_range_ui::owns(&d.fields))
    {
        let fields = d.fields.clone();
        let result = if crate::prefs_ui::is_preferences(&fields) {
            match crate::prefs_ui::confirm(app, &fields) {
                Ok(result) => result,
                Err(error) => {
                    if let Some(dialog) = app.ui.dialog_mut(id) {
                        dialog.fields.insert("__error".into(), json!(error));
                    }
                    return Err(error);
                }
            }
        } else {
            crate::color_range_ui::confirm(app, &fields)?
        };
        app.ui.close_dialog(id);
        crate::prefs_ui::cancel(app, &fields);
        return Ok(result);
    }
    if let Some(d) = app.ui.dialogs.iter().find(|d| d.id == id)
        && d.fields.contains_key("__export")
    {
        let fields = d.fields.clone();
        let result = crate::export_dialog::confirm(app, &fields);
        // Export As stays open behind its save dialog, and stays if that is cancelled.
        return app.after_file_dialog(result, |app, result| {
            let result = result?;
            if result.get("pending").and_then(Value::as_bool) != Some(true) {
                crate::export_dialog::complete(app);
            }
            Ok(result)
        });
    }
    crate::image_processor_ui::preflight(&mut app.ui, id)?;
    let d = app.ui.close_dialog(id).ok_or_else(|| format!("no dialog {id}"))?;
    match d.kind {
        DialogKind::NewDocument => crate::new_doc_ui::confirm(app, &d.fields),
        DialogKind::Command if crate::fill_ui::owns(&d.fields) => crate::fill_ui::confirm(app, &d.fields),
        DialogKind::Command if crate::rasterize_prompt::owns(&d.fields) => crate::rasterize_prompt::confirm(app, &d.fields),
        DialogKind::Command if crate::disk_change_prompt::owns(&d.fields) => crate::disk_change_prompt::confirm(app, &d.fields),
        DialogKind::Command if crate::variables_ui::owns(&d.fields) => crate::variables_ui::confirm(app, &d.fields),
        DialogKind::Command if crate::file_ui::owns(&d.fields) => crate::file_ui::confirm(app, &d.fields),
        DialogKind::Command if crate::color_picker_ui::owns(&d.fields) => crate::color_picker_ui::confirm(app, &d.fields),
        DialogKind::Command if crate::color_range_ui::owns(&d.fields) => crate::color_range_ui::confirm(app, &d.fields),
        DialogKind::Command if crate::prefs_ui::owns(&d.fields) => crate::prefs_ui::confirm(app, &d.fields),
        DialogKind::Command if d.fields.contains_key("__export") => crate::export_dialog::confirm(app, &d.fields),
        DialogKind::Command => {
            app.filter_preview = None;
            let cmd = d.fields.get("__command").and_then(|v| v.as_str().map(str::to_string)).ok_or("dialog has no command")?;
            let (cmd, params) = crate::smart_ui::confirm_command(&d.fields, cmd, crate::filter_dialog::params_of(&d.fields));
            let layers_to_files = cmd == "file.export.layersToFiles";
            let result = crate::filter_dialog::confirm(app, &d.fields, cmd, params);
            if layers_to_files && let Err(error) = &result {
                layers_to_files_destination_alert(app, &d, error);
            }
            result
        }
        DialogKind::LayerStyle => crate::layer_style::confirm(app, &d.fields),
        DialogKind::About | DialogKind::Error => Ok(Value::Null),
    }
}

/// Open the parameter dialog of `command`: the adjustment editor for `image.adjustments.*`, the
/// schema dialog for filters, the Color Range dialog for `select.colorRange`, otherwise a bare
/// confirm dialog.
pub fn open_command_dialog(app: &mut PhotocraftApp, command: &str, label: &str) -> u64 {
    if command == crate::color_range_ui::COMMAND {
        return crate::color_range_ui::open(app);
    }
    if let Some(id) = crate::adjust_dialog::open(app, command) {
        return id;
    }
    if crate::filter_dialog::has_dialog(command)
        && let Some(id) = crate::filter_dialog::open(app, command)
    {
        return id;
    }
    let mut fields = serde_json::Map::new();
    fields.insert("__command".into(), json!(command));
    fields.insert("__label".into(), json!(label));
    open_document_dialog(app, DialogKind::Command, fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fonts_ready(ui: &egui::Ui) -> bool {
        ui.ctx().fonts(|fonts| fonts.definitions().families.contains_key(&egui::FontFamily::Name("medium".into())))
    }
    fn draw_dialogs(ui: &mut egui::Ui, app: &mut PhotocraftApp) {
        if fonts_ready(ui) {
            show(app, ui.ctx());
        }
    }

    #[test]
    fn custom_filter_dialogs_reject_stale_targets_and_keep_cancel_available() {
        use egui_kittest::{Harness, kittest::Queryable};
        for command in ["filter.filterGallery", "filter.liquify"] {
            for change in ["switch", "close", "edit", "selection", "open"] {
                let ctx = egui::Context::default();
                let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
                app.run("file.new", json!({"width":32,"height":24,"background":"transparent"})).unwrap();
                app.run("edit.fill", json!({"color":"#3366cc"})).unwrap();
                let pending = if change == "open" {
                    let mut png = std::io::Cursor::new(Vec::new());
                    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 3, image::Rgb([255, 0, 0])))
                        .write_to(&mut png, image::ImageFormat::Png)
                        .unwrap();
                    crate::jobs_ui::start_open(&mut app, "pending.png", None, crate::jobs_ui::bytes(png.get_ref())).unwrap();
                    Some(app.jobs.opens[0].job)
                } else {
                    None
                };
                crate::distort_ui::menu(&mut app, &ctx, command, &json!({})).unwrap().unwrap();
                if command == "filter.liquify" {
                    for event in [
                        crate::canvas::ToolEvent::Down { x: 8., y: 8., pressure: 1. },
                        crate::canvas::ToolEvent::Move { x: 18., y: 9., pressure: 1. },
                        crate::canvas::ToolEvent::Up { x: 18., y: 9. },
                    ] {
                        crate::liquify_ui::pointer(&mut app, event, egui::Modifiers::NONE);
                    }
                    assert!(!app.distort.liquify.as_ref().unwrap().strokes.is_empty());
                }
                match change {
                    "switch" => {
                        app.run("file.new", json!({"width":4,"height":4})).unwrap();
                    }
                    "close" => {
                        app.run("file.close", json!({})).unwrap();
                    }
                    "edit" => {
                        app.run("edit.fill", json!({"color":"#00ff00"})).unwrap();
                    }
                    "selection" => {
                        app.run("select.rect", json!({"x":0,"y":0,"width":8,"height":8})).unwrap();
                    }
                    _ => {
                        app.session.wait_job(pending.unwrap()).unwrap();
                        crate::jobs_ui::tick_background(&mut app, &ctx);
                    }
                }
                let before: Vec<_> = app.session.documents().iter().map(|state| state.doc.clone()).collect();
                let journal = app.session.journal.len();
                assert!(
                    crate::distort_ui::menu(&mut app, &ctx, command, &json!({"ui":{"commit":true}})).unwrap().is_err(),
                    "{command}/{change}: do not claim a stale commit succeeded"
                );
                assert_eq!(app.session.journal.len(), journal);
                assert_eq!(app.session.documents().iter().map(|state| state.doc.clone()).collect::<Vec<_>>(), before);
                assert!(app.distort.gallery.is_some() || app.distort.liquify.is_some());
                let mut h = Harness::builder().with_size(egui::vec2(1100., 800.)).build_ui_state(
                    |ui, app| {
                        if fonts_ready(ui) {
                            crate::distort_ui::show(app, ui.ctx());
                        }
                    },
                    app,
                );
                PhotocraftApp::setup_context(&h.ctx, Default::default());
                h.run_steps(3);
                assert!(h.query_by_label("The document or layer changed; reopen the dialog").is_some());
                h.get_by_label("Cancel").click();
                h.run_steps(2);
                assert!(h.state().distort.gallery.is_none() && h.state().distort.liquify.is_none());
                assert_eq!(h.state().session.journal.len(), journal);
                assert_eq!(h.state().session.documents().iter().map(|state| state.doc.clone()).collect::<Vec<_>>(), before);
            }
        }
    }

    #[test]
    fn admitted_file_open_cannot_retarget_document_editing_dialogs() {
        use egui_kittest::Harness;
        for command in ["image.imageSize", "image.adjustments.brightnessContrast", "filter.noise.addNoise", "layer.layerStyle.dropShadow"] {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
            app.run("file.new", json!({"width":8,"height":8,"background":"transparent"})).unwrap();
            app.run("edit.fill", json!({"color":"#3366cc"})).unwrap();
            let original = app.session.active().unwrap().doc.id;
            let mut png = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 3, image::Rgb([255, 0, 0]))).write_to(&mut png, image::ImageFormat::Png).unwrap();
            // The worker has been admitted, but its result has not been applied yet.
            crate::jobs_ui::start_open(&mut app, "pending.png", None, crate::jobs_ui::bytes(png.get_ref())).unwrap();
            let job = app.jobs.opens[0].job;
            assert_eq!(app.session.active().unwrap().doc.id, original);
            let ctx = egui::Context::default();
            let id = crate::menus::invoke(&mut app, &ctx, command, json!({})).unwrap()["dialog"].as_u64().unwrap();
            let mut h = Harness::builder().with_size(egui::vec2(1200., 900.)).build_ui_state(draw_dialogs, app);
            PhotocraftApp::setup_context(&h.ctx, Default::default());
            h.run_steps(3);
            h.state_mut().session.wait_job(job).unwrap();
            crate::jobs_ui::tick_background(h.state_mut(), &ctx);
            assert_ne!(h.state().session.active().unwrap().doc.id, original);
            let documents: Vec<_> = h.state().session.documents().iter().map(|state| state.doc.clone()).collect();
            h.run_steps(2);
            assert!(confirm(h.state_mut(), id).is_err(), "{command}: a completed open cannot redirect the dialog");
            assert!(h.state().ui.dialogs.iter().any(|dialog| dialog.id == id), "the rejected draft remains cancellable");
            assert_eq!(h.state().session.documents().iter().map(|state| state.doc.clone()).collect::<Vec<_>>(), documents);
            cancel(h.state_mut(), id);
        }
    }

    #[test]
    fn enter_confirms_only_the_visible_profile_prompt() {
        use egui_kittest::Harness;
        let mut app = PhotocraftApp::new(
            photocraft_engine::Session::new(),
            crate::Services {
                import: Some(Box::new(|name, bytes| {
                    photocraft_io::import(name, bytes).map(|report| (report.document, report.warnings)).map_err(|error| error.to_string())
                })),
                ..Default::default()
            },
        );
        app.session.color.settings.ask_on_missing = true;
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([255, 0, 0]))).write_to(&mut png, image::ImageFormat::Png).unwrap();
        app.open_file("first.png", png.get_ref()).unwrap();
        app.open_file("second.png", png.get_ref()).unwrap();
        assert_eq!(app.ui.dialogs.len(), 2);
        let mut h = Harness::builder().with_size(egui::vec2(1100., 800.)).build_ui_state(draw_dialogs, app);
        PhotocraftApp::setup_context(&h.ctx, Default::default());
        h.run_steps(4);
        let top = h.ctx.memory(|memory| memory.top_modal_layer().unwrap().id);
        let visible = h.state().ui.dialogs.iter().find(|dialog| egui::Id::new(("dialog", dialog.id)) == top).unwrap().id;
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert_eq!(h.state().ui.dialogs.len(), 1, "one key answers only the visible colour decision");
        assert_ne!(h.state().ui.dialogs[0].id, visible);
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert!(h.state().ui.dialogs.is_empty());
    }

    #[test]
    fn popup_enter_does_not_confirm_its_parent_dialog() {
        use egui_kittest::{Harness, kittest::Queryable};
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width":8,"height":8})).unwrap();
        let id = crate::color_range_ui::open(&mut app);
        let mut h = Harness::builder().with_size(egui::vec2(1100., 800.)).build_ui_state(draw_dialogs, app);
        PhotocraftApp::setup_context(&h.ctx, Default::default());
        h.run_steps(4);
        h.get_by_role(egui::accesskit::Role::ComboBox).click();
        h.run_steps(2);
        assert!(egui::Popup::is_any_open(&h.ctx));
        h.get_by_label("Reds").focus();
        h.run_steps(1);
        h.key_press(egui::Key::Enter);
        h.run_steps(2);
        assert!(h.state().ui.dialogs.iter().any(|dialog| dialog.id == id));
        assert_eq!(h.state().session.active().unwrap().history.past_len(), 0);
    }

    #[test]
    fn dragging_the_title_bar_moves_the_dialog() {
        use egui_kittest::{Harness, kittest::Queryable};

        let app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let mut harness = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_ui_state(draw_dialogs, app);
        PhotocraftApp::setup_context(&harness.ctx, crate::theme::ThemeKind::ALL[0]);
        harness.state_mut().ui.open_dialog(DialogKind::LayerStyle, serde_json::Map::new());
        harness.run_steps(3);
        let before = harness.get_by_label("Layer Style").rect();

        // Grab the title text itself: it must move the dialog, not select the text.
        let from = before.center();
        harness.hover_at(from);
        harness.drag_at(from);
        harness.run_steps(2);
        for i in 1..=10 {
            harness.hover_at(from + egui::vec2(-12.0, 8.0) * i as f32);
            harness.run_steps(1);
        }
        harness.drop_at(from + egui::vec2(-120.0, 80.0));
        harness.run_steps(3);

        let moved = harness.get_by_label("Layer Style").rect().min - before.min;
        assert!((moved - egui::vec2(-120.0, 80.0)).length() < 1.0, "dialog moved by {moved:?}");
        assert_eq!(harness.state().ui.dialogs.len(), 1, "dragging must not close the dialog");
    }
}
