//! Dialog previews under the automation policy.
//!
//! A control or MCP client confined to its automation roots may open a filter or adjustment
//! dialog and fill it. Confirming is judged by the automation policy, and so must be the live
//! preview, which runs the same command on a copy of the document: otherwise a Displace map or
//! Color Lookup file the policy refuses would still be read and shown on the canvas, where the
//! client can screenshot it.
//!
//! The app remembers which dialogs automation opened or edited. Dialogs only the user touched
//! preview unjudged. A frame's synthetic input is compared as a whole, so a dialog the user edits
//! in that same frame counts as automation's too.

use serde_json::Value;

use crate::PhotocraftApp;
use crate::state::Dialog;

/// Mark every open dialog that is not in `before` as it is now as automation-driven, and forget
/// the marked ones that have closed.
pub(crate) fn note_changes(app: &mut PhotocraftApp, before: &[Dialog]) {
    let driven = std::mem::take(&mut app.automation_dialogs);
    app.automation_dialogs = app.ui.dialogs.iter().filter(|d| driven.contains(&d.id) || !before.contains(d)).map(|d| d.id).collect();
}

/// End the frame's synthetic input, if it had any, and mark the dialogs it opened or edited.
pub(crate) fn finish_input(app: &mut PhotocraftApp) {
    let before = std::mem::take(&mut app.automation_pass_dialogs);
    if std::mem::take(&mut app.automation_input) {
        note_changes(app, &before);
    }
}

/// Why the automation policy refuses to preview `dialog` as `command` with `params`, or None when
/// the preview may run. Only automation-driven dialogs are judged, including those the synthetic
/// input being handled has reached.
pub(crate) fn refusal(app: &PhotocraftApp, dialog: &Dialog, command: &str, params: &Value) -> Option<String> {
    let reached = app.automation_input && !app.automation_pass_dialogs.contains(dialog);
    if !(reached || app.session.authorize.is_some() || app.automation_dialogs.contains(&dialog.id)) {
        return None;
    }
    // What confirming is judged as (the dialog's command and fields), then what the preview runs,
    // which can differ (a layer mask target).
    let confirmed = dialog.fields.get("__command").and_then(Value::as_str).map(|c| (c, Value::Object(dialog.fields.clone())));
    let mut checks = confirmed.into_iter().chain(std::iter::once((command, params.clone())));
    if let Some(authorize) = app.services.automation_command.as_ref() {
        return checks.find_map(|(id, p)| authorize(id, &p).err());
    }
    let gate = app.session.authorize.or(app.services.automation_authorize)?;
    checks.find_map(|(id, p)| gate(id, &p).err().map(|e| e.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::finish_input;
    use crate::PhotocraftApp;
    use crate::control::{ControlRequest, Outcome, handle};

    const DISPLACE: &str = "filter.distort.displace";
    const COLOR_LOOKUP: &str = "image.adjustments.colorLookup";

    /// The part of the desktop policy (`photocraft_automation::workspace`) these previews meet: a
    /// Displace `mapPath` or a Color Lookup `file` names a file outside the session.
    fn policy(id: &str, params: &Value) -> photocraft_engine::Result<()> {
        let key = match id {
            DISPLACE => "mapPath",
            COLOR_LOOKUP => "file",
            _ => return Ok(()),
        };
        match params.get(key).and_then(Value::as_str) {
            Some(path) if !path.is_empty() => Err(photocraft_engine::EngineError::Other(format!("automation command `{id}` is disabled"))),
            _ => Ok(()),
        }
    }

    fn confined_app() -> (PhotocraftApp, egui::Context) {
        let services = crate::Services {
            automation_authorize: Some(policy),
            automation_command: Some(Box::new(|id, params| policy(id, params).map_err(|e| e.to_string()))),
            ..Default::default()
        };
        (PhotocraftApp::new(photocraft_engine::Session::new(), services), egui::Context::default())
    }

    fn call(app: &mut PhotocraftApp, ctx: &egui::Context, method: &str, params: Value) -> Value {
        let (req, _rx) = ControlRequest::new(method, params);
        match handle(app, ctx, &req) {
            Outcome::Done(v) => v,
            _ => panic!("{method}: expected an immediate reply"),
        }
    }

    /// `contents` in a file named `name`, in a new directory of its own.
    fn temp_file(name: &str, contents: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("li-automation-preview-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    /// A document with something to displace, and Displace settings that move it by a map file
    /// whose left half is yellow (shift right and down) and right half black.
    fn displace_case(name: &str) -> (PhotocraftApp, egui::Context, std::path::PathBuf, [(&'static str, Value); 3]) {
        let mut map = b"P6\n64 64\n255\n".to_vec();
        for i in 0..64 * 64 {
            map.extend(if i % 64 < 32 { [255, 255, 0] } else { [0, 0, 0] });
        }
        let path = temp_file(name, &map);
        let (mut app, ctx) = confined_app();
        app.session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
        app.session.execute("filter.render.clouds", json!({"seed": 4})).unwrap();
        let settings = [("mapPath", json!(path.to_string_lossy())), ("horizontal", json!(50)), ("vertical", json!(50))];
        (app, ctx, path, settings)
    }

    /// The user's own dialog for `command`, with `settings` in its fields.
    fn users_dialog(app: &mut PhotocraftApp, command: &str, settings: impl IntoIterator<Item = (&'static str, Value)>) -> u64 {
        let id = crate::dialogs::open_command_dialog(app, command, command);
        app.ui.dialog_mut(id).unwrap().fields.extend(settings.into_iter().map(|(field, value)| (field.to_string(), value)));
        id
    }

    /// The dialog preview the canvas shows, or None when it shows the document.
    fn preview_pixels(app: &mut PhotocraftApp, ctx: &egui::Context) -> Option<Vec<[f32; 4]>> {
        let idx = app.session.active_index().unwrap();
        crate::canvas::ensure_texture(app, ctx, idx, None).unwrap();
        app.filter_preview.as_ref().and_then(|p| p.result.as_ref()).map(|d| photocraft_compose::flatten(d).px)
    }

    #[test]
    fn displace_preview_of_an_automation_dialog_does_not_read_a_refused_map() {
        let (mut app, ctx, map, settings) = displace_case("client.ppm");
        let original = photocraft_compose::flatten(&app.session.active().unwrap().doc).px;

        // A confined client opens and fills the dialog: its preview is refused like OK is.
        let r = call(&mut app, &ctx, "ui.dialog.open", json!({"kind": "command", "command": DISPLACE}));
        let dialog = r["result"]["dialog"].as_u64().unwrap();
        for (field, value) in &settings {
            let r = call(&mut app, &ctx, "ui.dialog.set", json!({"dialog": dialog, "field": field, "value": value}));
            assert!(r.get("error").is_none(), "{r}");
        }
        assert_eq!(preview_pixels(&mut app, &ctx), None, "no preview is computed from the refused map");
        assert!(app.ui.status_error && app.ui.status.contains(DISPLACE), "{}", app.ui.status);
        let notices = app.ui.notices.len();
        assert_eq!(preview_pixels(&mut app, &ctx), None);
        assert_eq!(app.ui.notices.len(), notices, "the next frame doesn't repeat the notice");
        let confirm = call(&mut app, &ctx, "ui.dialog.confirm", json!({"dialog": dialog}));
        assert_eq!(confirm["ok"], false, "{confirm}");
        crate::dialogs::cancel(&mut app, dialog).unwrap();

        // The user's own dialog previews the same map; a client only inspecting it changes nothing.
        users_dialog(&mut app, DISPLACE, settings);
        assert_eq!(call(&mut app, &ctx, "ui.inspect", json!({}))["ok"], true);
        let px = preview_pixels(&mut app, &ctx).expect("the user's preview runs");
        assert_ne!(px, original, "the map displaced the user's preview");
        std::fs::remove_dir_all(map.parent().unwrap()).unwrap();
    }

    #[test]
    fn synthetic_input_judges_only_the_previews_of_dialogs_it_changed() {
        let (mut app, ctx, map, settings) = displace_case("synthetic.ppm");
        let mine = users_dialog(&mut app, DISPLACE, settings);

        app.synthetic.push(egui::Event::PointerMoved(egui::Pos2::ZERO));
        app.take_synthetic_step();
        assert!(preview_pixels(&mut app, &ctx).is_some(), "the untouched dialog previews while input is handled");
        finish_input(&mut app);
        assert!(preview_pixels(&mut app, &ctx).is_some(), "and after it");

        app.synthetic.push(egui::Event::PointerMoved(egui::Pos2::ZERO));
        app.take_synthetic_step();
        app.ui.dialog_mut(mine).unwrap().fields.insert("horizontal".into(), json!(40));
        assert_eq!(preview_pixels(&mut app, &ctx), None, "a dialog the input edited is judged");
        finish_input(&mut app);
        assert_eq!(preview_pixels(&mut app, &ctx), None, "and stays judged");
        std::fs::remove_dir_all(map.parent().unwrap()).unwrap();
    }

    #[test]
    fn color_lookup_preview_of_an_automation_dialog_does_not_read_a_refused_lut() {
        // Red varies fastest, so this table swaps red and blue.
        let lut = temp_file("swap.cube", b"LUT_3D_SIZE 2\n0 0 0\n0 0 1\n0 1 0\n0 1 1\n1 0 0\n1 0 1\n1 1 0\n1 1 1\n");
        let (mut app, ctx) = confined_app();
        app.session.execute("file.new", json!({"width": 16, "height": 16})).unwrap();
        app.session.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();

        let r = call(&mut app, &ctx, "ui.dialog.open", json!({"kind": "command", "command": COLOR_LOOKUP}));
        let dialog = r["result"]["dialog"].as_u64().unwrap();
        let r = call(&mut app, &ctx, "ui.dialog.set", json!({"dialog": dialog, "field": "file", "value": lut.to_string_lossy()}));
        assert!(r.get("error").is_none(), "{r}");
        assert_eq!(preview_pixels(&mut app, &ctx), None, "no preview is computed from the refused LUT");
        assert!(app.ui.status_error && app.ui.status.contains(COLOR_LOOKUP), "{}", app.ui.status);
        crate::dialogs::cancel(&mut app, dialog).unwrap();

        users_dialog(&mut app, COLOR_LOOKUP, [("file", json!(lut.to_string_lossy()))]);
        let first = preview_pixels(&mut app, &ctx).expect("the user's preview runs")[0];
        assert!(first[2] > 0.9 && first[0] < 0.1, "the LUT turned the user's red preview blue: {first:?}");
        std::fs::remove_dir_all(lut.parent().unwrap()).unwrap();
    }
}
