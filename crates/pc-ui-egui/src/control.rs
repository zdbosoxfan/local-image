//! Programmatic control of the running app, for agents, tests and (soon) MCP.
//!
//! Transport-agnostic: a transport thread (TCP in the desktop app, a channel in tests) sends
//! [`ControlRequest`]s; the UI thread handles them between frames and replies with JSON.
//!
//! Methods:
//! - `engine.execute {command, params}`: run any engine or UI command by id
//! - `engine.commands`: list commands with enablement
//! - `ui.inspect`: full UI state (tool, panels, views, dialogs, windows, window size); the menu
//!   tree is `ui.menu.list`
//! - `ui.set {tool?, panels?, dock?, dockTabs?, dockWidth?, colorPanel?, maskTarget?, vectorMaskTarget?, selectionMode?, zoom?, center?, fit?, theme?, brushSection?, brushTab?, brushesView?, brushSize?}`:
//!   change UI state; any other field is an error ([`UI_SET_FIELDS`])
//! - `ui.menu.invoke {id, wait?}` / `ui.menu.list`: activate a menu item by id; list the menu tree
//! - `ui.dialog.open {kind, fields?}` (kinds: newDocument, about, layerStyle {effect?}, colorPicker {target: foreground|background}, command {command}) / `ui.dialog.set {dialog, field, value}` / `ui.dialog.confirm {dialog, wait?}` / `ui.dialog.cancel {dialog}`
//! - `ui.dialog.apply {dialog}`: commit Preferences changes without closing the dialog
//! - `ui.window.open {document?}` / `ui.window.close {window}`: extra document windows
//! - `ui.pointer {events: [{kind: down|move|up, x, y, pressure?, tiltX?, tiltY?, rotation?}], modifiers?, button?}`: drive the active tool in document coordinates (`button: "secondary"` opens the tool's canvas context menu or Brush Preset picker, or erases with Preferences › Tools › Right-click with painting tools = erase)
//! - `ui.click {x, y, button?, count?}` / `ui.move {x, y}`: synthetic pointer input in screen points
//!   (`count` at most [`MAX_CLICKS`])
//! - `ui.key {key, command?, shift?, alt?, ctrl?}` / `ui.type {text}`: synthetic keyboard input
//! - `ui.resize {width, height}`: resize the main window
//! - `ui.gpu.simulateLoss {error?, destroy?}`: act as if the wgpu device was lost (or, with
//!   `error: true`, reported an error): the app switches to the CPU renderer for the rest of the
//!   session, as on a real loss. For testing the fallback; returns whether a GPU canvas was active.
//!   `destroy: true` destroys the window's real device instead, as a driver reset does: the app
//!   saves its unsaved documents for recovery and closes; returns `destroyed`
//! - `ui.screenshot {path?, focus?}`: capture the main window (PNG). Raises the window first (default)
//!   because occluded macOS windows stop rendering
//! - `ui.focus`: bring the main window to the front
//! - `app.open {path}` / `app.save {path}`: relative file I/O under the automation roots; reply with `warnings`
//! - `app.quit`
//! - `jobs.list` / `jobs.cancel {job?}`: background jobs (#210) with progress; cancel one (or all).
//!   `engine.execute`, `ui.menu.invoke` and `ui.dialog.confirm` wait for a command that runs as a
//!   job unless `wait: false` (then the reply is `{job, pending: true}`)

use std::sync::mpsc::Sender;

use base64::Engine as _;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::canvas::{ToolEvent, tool_event};
use crate::file_open::{automation_disk_path, automation_request_path};
use crate::state::{DialogKind, Tool};

pub type ControlResponse = Value;

pub struct ControlRequest {
    pub method: String,
    pub params: Value,
    pub reply: Sender<ControlResponse>,
}

impl ControlRequest {
    pub fn new(method: impl Into<String>, params: Value) -> (Self, std::sync::mpsc::Receiver<ControlResponse>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self { method: method.into(), params, reply: tx }, rx)
    }
}

pub enum Outcome {
    Done(Value),
    Screenshot {
        token: u64,
        path: Option<String>,
    },
    /// Synthetic input queued: reply once the app has processed all of it (so a following
    /// `ui.inspect`/`engine.execute` observes the effect).
    AfterInput,
    /// A command started a background job and the caller waits for it: reply with its result
    /// once it has been applied (or with its error / "cancelled").
    AfterJob(photocraft_engine::jobs::JobId),
}

/// The fields `ui.set` reads. Anything else is rejected before a field is applied, so a typo or
/// a field the method doesn't have can't reply with success while nothing changes (#412).
pub const UI_SET_FIELDS: [&str; 19] = [
    "tool",
    "panels",
    "dock",
    "dockTabs",
    "dockWidth",
    "colorPanel",
    "maskTarget",
    "vectorMaskTarget",
    "selectionMode",
    "zoom",
    "center",
    "fit",
    "theme",
    "brushSection",
    "brushTab",
    "brushesView",
    "brushSize",
    "gradientBlendMode",
    "gradientClassic",
];

/// Most clicks one `ui.click` may queue (#982). Each click is a press and a release that the app
/// feeds in its own frame before replying, so `count` sizes both the input queue and the wait;
/// the same ceiling as the steps of one batch request.
pub const MAX_CLICKS: u64 = 256;

fn ok(v: Value) -> Outcome {
    Outcome::Done(json!({"ok": true, "result": v}))
}
/// A finite number that stays finite as `f32`.
fn f32_range(n: f64) -> bool {
    n.is_finite() && n.abs() <= f64::from(f32::MAX)
}

fn err(e: impl std::fmt::Display) -> Outcome {
    Outcome::Done(json!({"ok": false, "error": e.to_string()}))
}
fn wrap(r: Result<Value, String>) -> Outcome {
    match r {
        Ok(v) => ok(v),
        Err(e) => err(e),
    }
}

/// A `ui.set` field's value; absent and `null` both leave the setting alone.
fn field<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).filter(|v| !v.is_null())
}

fn bool_field(p: &Value, key: &str) -> Result<Option<bool>, String> {
    field(p, key).map(|v| v.as_bool().ok_or_else(|| format!("{key} must be a boolean"))).transpose()
}

/// Whole-number floats (`12.0`, as UIs send them) count as integers.
fn uint_field(p: &Value, key: &str) -> Result<Option<u64>, String> {
    field(p, key)
        .map(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0).map(|f| f as u64))
                .ok_or_else(|| format!("{key} must be a non-negative integer"))
        })
        .transpose()
}

/// The view stores these as `f32`: a finite f64 like 1e39 would become inf there and silently
/// reset the zoom or center.
fn f32_field(p: &Value, key: &str) -> Result<Option<f32>, String> {
    field(p, key)
        .map(|v| v.as_f64().filter(|n| f32_range(*n)).map(|n| n as f32).ok_or_else(|| format!("{key} must be a finite number within f32 range")))
        .transpose()
}

/// Rejects a non-object value or a key `current` does not serialize, so a nested typo can't
/// reply ok while changing nothing.
fn check_object_keys<T: serde::Serialize>(current: &T, v: &Value, key: &str) -> Result<(), String> {
    let Some(patch) = v.as_object() else { return Err(format!("{key} must be an object")) };
    let cur = serde_json::to_value(current).map_err(|e| e.to_string())?;
    match patch.keys().find(|k| cur.get(k.as_str()).is_none()) {
        Some(k) => Err(format!("unknown {key} field `{k}`")),
        None => Ok(()),
    }
}

/// An object field merged into the current state (`panels`, `dockTabs`).
fn merged_object<T: serde::Serialize + serde::de::DeserializeOwned>(current: &T, p: &Value, key: &str) -> Result<Option<T>, String> {
    let Some(patch) = field(p, key) else { return Ok(None) };
    check_object_keys(current, patch, key)?;
    let mut cur = serde_json::to_value(current).map_err(|e| e.to_string())?;
    if let (Some(c), Some(n)) = (cur.as_object_mut(), patch.as_object()) {
        c.extend(n.clone());
    }
    serde_json::from_value(cur).map(Some).map_err(|e| format!("{key}: {e}"))
}

/// `ui.set`: every field is parsed and checked before the first one is applied, so a rejected
/// call changes nothing (upstream 5ecc860ac, #820).
fn ui_set(app: &mut PhotocraftApp, ctx: &egui::Context, p: &Value) -> Result<Value, String> {
    if let Some(unknown) = p.as_object().and_then(|o| o.keys().find(|k| !UI_SET_FIELDS.contains(&k.as_str()))) {
        return Err(format!("unknown field `{unknown}` (fields: {})", UI_SET_FIELDS.join(", ")));
    }
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    let tool = s("tool").map(|t| Tool::from_name(t).ok_or_else(|| format!("unknown tool `{t}`"))).transpose()?;
    let gradient_blend = field(p, "gradientBlendMode")
        .map(|value| {
            let name = value.as_str().ok_or("gradientBlendMode must be a blend mode name")?;
            photocraft_engine::commands::blend_from_str(name)
                .filter(|m| photocraft_color::BlendMode::LAYER_MODES.contains(m))
                .ok_or_else(|| format!("unknown gradient blend mode `{name}`"))
        })
        .transpose()?;
    let gradient_classic = bool_field(p, "gradientClassic")?;
    let panels = merged_object(&app.ui.panels, p, "panels")?;
    let mask_target = bool_field(p, "maskTarget")?;
    let vector_mask_target = bool_field(p, "vectorMaskTarget")?;
    let selection_mode = uint_field(p, "selectionMode")?;
    let dock_tabs = merged_object(&app.ui.dock_tabs, p, "dockTabs")?;
    // Replaced whole. Its empty maps and lists are not serialized, so `check_object_keys` would
    // refuse them: serde alone checks the value.
    let dock = field(p, "dock").map(|d| serde_json::from_value(d.clone()).map_err(|e| format!("dock: {e}"))).transpose()?;
    let color_panel = match field(p, "colorPanel") {
        Some(c) => {
            check_object_keys(&app.ui.color_panel, c, "colorPanel")?;
            Some(serde_json::from_value(c.clone()).map_err(|e| format!("colorPanel: {e}"))?)
        }
        None => None,
    };
    let dock_width = f32_field(p, "dockWidth")?;
    let zoom = f32_field(p, "zoom")?;
    let center = match field(p, "center") {
        None => None,
        Some(v) => match v.as_array().map(|a| a.iter().map(Value::as_f64).collect::<Vec<_>>()).as_deref() {
            Some(&[Some(x), Some(y)]) if f32_range(x) && f32_range(y) => Some([x as f32, y as f32]),
            _ => return Err("center must be [x, y] of two finite numbers within f32 range".into()),
        },
    };
    let fit = bool_field(p, "fit")? == Some(true);
    let theme = s("theme")
        .map(|name| {
            crate::theme::ThemeKind::from_name(name).ok_or_else(|| {
                let names: Vec<_> = crate::theme::ThemeKind::ALL.iter().map(|k| k.id()).collect();
                format!("unknown theme `{name}` ({})", names.join(", "))
            })
        })
        .transpose()?;
    let brush_section = uint_field(p, "brushSection")?;
    let brush_tab = uint_field(p, "brushTab")?;
    let brushes_view = field(p, "brushesView").map(|v| serde_json::from_value(v.clone()).map_err(|e| format!("brushesView: {e} (list, grid)"))).transpose()?;

    // The journaled brush command is the one step that can still fail, so it runs before
    // anything else changes. A non-numeric size is the API's historical silent no-op.
    if let Some(size) = p.get("brushSize").and_then(Value::as_f64) {
        app.run("tools.setBrush", json!({"brush": {"size": size}}))?;
    }
    if let Some(t) = tool {
        app.ui.tool = t;
    }
    let gradient_before = app.ui.tool_options.clone();
    if let Some(mode) = gradient_blend {
        app.ui.tool_options.gradient_blend_mode = mode;
    }
    if let Some(classic) = gradient_classic {
        app.ui.tool_options.gradient_classic = classic;
    }
    if gradient_blend.is_some() {
        crate::gradient_ui::options_changed(app, &gradient_before);
    }
    if let Some(v) = panels {
        app.ui.panels = v;
    }
    if let Some(m) = mask_target {
        app.ui.mask_target = m;
        app.ui.vector_mask_target &= !m;
    }
    if let Some(m) = vector_mask_target {
        app.ui.vector_mask_target = m;
        app.ui.mask_target &= !m;
    }
    // Selection tools' options-bar mode: 0 New, 1 Add, 2 Subtract, 3 Intersect.
    if let Some(m) = selection_mode {
        app.ui.selection_mode = m.min(3) as u8;
    }
    if let Some(v) = dock_tabs {
        app.ui.dock_tabs = v;
    }
    // Dock group order, heights and collapsed groups (see `dock::DockLayout`).
    if let Some(v) = dock {
        app.ui.dock = v;
    }
    // Which chip the Color panel edits.
    if let Some(v) = color_panel {
        app.ui.color_panel = v;
    }
    // Right dock width in points (clamped to the dock's 250..=520 range), applied next frame.
    if let Some(w) = dock_width {
        crate::panels::request_dock_width(ctx, w);
    }
    if let Some(i) = app.session.active_index() {
        if let Some(z) = zoom {
            app.ui.views[i].zoom = z.clamp(0.01, 64.0);
            app.ui.views[i].fit_pending = false;
        }
        if let Some(c) = center {
            app.ui.views[i].center = c;
            app.ui.views[i].fit_pending = false;
        }
        if fit {
            app.ui.views[i].fit_pending = true;
        }
    }
    if let Some(k) = theme {
        app.set_theme(ctx, k);
    }
    if let Some(i) = brush_section {
        app.ui.brush_section = (i as usize).min(crate::brush_panel::SECTIONS.len() - 1);
    }
    if let Some(i) = brush_tab {
        app.ui.brush_tab = (i as usize).min(1);
    }
    if let Some(v) = brushes_view {
        app.ui.brushes_panel.view = v;
    }
    Ok(Value::Null)
}

/// Run a command the way automation does (script events off). Long commands may run as
/// background jobs: by default the reply waits for the job's result (backward compatible); with
/// `wait` false it is `{job, pending: true}` at once.
fn run_waiting(app: &mut PhotocraftApp, wait: bool, run: impl FnOnce(&mut PhotocraftApp) -> Result<Value, String>) -> Outcome {
    let events_enabled = app.session.prefs().script_events.enabled;
    if events_enabled {
        app.session.edit_prefs(|prefs| prefs.script_events.enabled = false);
    }
    app.jobs.last_started = None;
    let result = run(app);
    if events_enabled {
        app.session.edit_prefs(|prefs| prefs.script_events.enabled = true);
    }
    match (result, app.jobs.last_started.take()) {
        (Ok(_), Some(job)) if wait => Outcome::AfterJob(job),
        (result, _) => wrap(result),
    }
}

/// Screen position of document point (x, y) on the main canvas, where a `ui.pointer` right-click
/// opens its menu (the mouse's opens at the pointer); the canvas centre when it can't be mapped.
fn screen_point(app: &PhotocraftApp, x: f64, y: f64) -> [f32; 2] {
    let p = crate::canvas::ViewXform::active(app)
        .map(|xf| xf.to_screen(x as f32, y as f32))
        .filter(|p| p.is_finite())
        .unwrap_or_else(|| app.last_canvas_rect.center());
    [p.x, p.y]
}

pub fn handle(app: &mut PhotocraftApp, ctx: &egui::Context, req: &ControlRequest) -> Outcome {
    let saved = app.session.authorize;
    if let Some(gate) = app.services.automation_authorize {
        app.session.authorize = Some(gate);
    }
    let before = app.ui.dialogs.clone();
    let outcome = dispatch(app, ctx, req);
    crate::automation_preview::note_changes(app, &before);
    app.session.authorize = saved;
    outcome
}

fn dispatch(app: &mut PhotocraftApp, ctx: &egui::Context, req: &ControlRequest) -> Outcome {
    let p = &req.params;
    let s = |k: &str| p.get(k).and_then(Value::as_str);
    let u = |k: &str| p.get(k).and_then(Value::as_u64);
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
    match req.method.as_str() {
        "ui.context.choose" => {
            let Some(id) = s("id") else { return err("missing `id`") };
            let Some(menu) = app.ui.canvas_tool_menu.as_ref() else { return err("no canvas context menu is open") };
            if !crate::canvas_tool_menu::available(app, menu, id) {
                return err("context action is unavailable");
            }
            if let Some(authorize) = app.services.automation_command.as_ref()
                && let Err(error) = authorize(id, &json!({}))
            {
                return err(error);
            }
            crate::canvas_tool_menu::choose(app, ctx, id);
            ok(json!({"command": id, "dialog": app.ui.dialogs.last().map(|d| d.id)}))
        }
        "engine.execute" | "ui.menu.invoke" => {
            let Some(id) = s("command").or(s("id")) else { return err("missing `command`") };
            let params = p.get("params").cloned().unwrap_or(json!({}));
            if let Some(authorize) = app.services.automation_command.as_ref()
                && let Err(error) = authorize(id, &params)
            {
                return err(error);
            }
            // `engine.execute` is programmatic: engine commands run directly with their default
            // params and never open a dialog (an agent would otherwise get a modal instead of a
            // result). `ui.menu.invoke` behaves like a menu click, so it may open the dialog.
            if req.method == "engine.execute" && photocraft_engine::commands::find(id).is_some() {
                return run_waiting(app, wait, |app| app.run(id, params));
            }
            run_waiting(app, wait, |app| crate::menus::invoke(app, ctx, id, params))
        }
        "engine.commands" => wrap(app.run("command.list", json!({}))),
        // Background jobs (#210): running ones with progress, then the last few that ended.
        "jobs.list" => wrap(app.session.execute("jobs.list", json!({})).map_err(|e| e.to_string())),
        "jobs.cancel" => {
            let all = p.get("job").is_none_or(Value::is_null);
            match p.get("job").and_then(Value::as_u64) {
                Some(j) if app.session.job(photocraft_engine::jobs::JobId(j)).is_some() => {
                    crate::jobs_ui::cancel(app, photocraft_engine::jobs::JobId(j));
                    ok(json!({"cancelled": 1}))
                }
                Some(j) => err(format!("no running job {j}")),
                None if all => {
                    let ids: Vec<_> = app.session.jobs().into_iter().map(|j| j.id).collect();
                    for j in &ids {
                        crate::jobs_ui::cancel(app, *j);
                    }
                    ok(json!({"cancelled": ids.len()}))
                }
                None => err("`job` must be a job id"),
            }
        }
        // local-image: `{"module": "library|develop|compositing", "browse": dir?}` switches the
        // app's module (the host acts on it); without a module, reports the current one.
        "app.module" => {
            let current = format!("{:?}", app.current_module).to_ascii_lowercase();
            match s("module") {
                None => ok(json!({ "module": current })),
                Some(m) => match crate::Module::ALL.into_iter().find(|x| format!("{x:?}").eq_ignore_ascii_case(m)) {
                    Some(target) if app.host_modes => {
                        // Complete authorization/staging before changing any module state.
                        let browse = match p.get("browse").filter(|value| !value.is_null()) {
                            None => None,
                            Some(Value::String(path)) => match app.services.automation_browse.as_mut() {
                                Some(stage) => match stage(path) {
                                    Ok(staged) => Some(staged),
                                    Err(error) => return err(error),
                                },
                                None => return err("automation read authority is not configured for Library browsing"),
                            },
                            Some(_) => return err("`browse` must be a relative folder path"),
                        };
                        app.automation_browse = browse;
                        app.browse_in_library = None;
                        app.switch_module = Some(target);
                        ctx.request_repaint();
                        ok(json!({ "module": m.to_ascii_lowercase(), "from": current }))
                    }
                    Some(_) => err("this window has no Library (started without it)"),
                    None => err(format!("unknown module `{m}` (library|develop|compositing)")),
                },
            }
        }
        "ui.menu.list" => ok(serde_json::to_value(crate::menus::menu_items(app)).unwrap_or_default()),
        "ui.inspect" => ok(inspect(app, ctx)),
        "ui.set" => wrap(ui_set(app, ctx, p)),
        "ui.dialog.open" => {
            let kind = match s("kind").unwrap_or("") {
                "newDocument" | "NewDocument" => DialogKind::NewDocument,
                "about" | "About" => DialogKind::About,
                "layerStyle" | "LayerStyle" => {
                    return match crate::layer_style::open(app, s("effect")) {
                        Some(id) => ok(json!({"dialog": id})),
                        None => err("no active layer"),
                    };
                }
                "colorPicker" | "ColorPicker" => {
                    let target = if s("target") == Some("background") { "background" } else { "foreground" };
                    return ok(json!({"dialog": crate::color_picker_ui::open(app, target)}));
                }
                "command" | "Command" => {
                    let Some(cmd) = s("command") else { return err("command dialogs need `command`") };
                    let label = photocraft_engine::commands::find(cmd).map(|c| c.label).unwrap_or(cmd);
                    return ok(json!({"dialog": crate::dialogs::open_command_dialog(app, cmd, label)}));
                }
                other => return err(format!("unknown dialog kind `{other}`")),
            };
            let mut fields = if kind == DialogKind::NewDocument { crate::new_doc_ui::fields(app) } else { Default::default() };
            if let Some(f) = p.get("fields").and_then(Value::as_object) {
                if let Some(marker) = f.keys().find(|k| crate::dialogs::is_route_marker(k)) {
                    return err(format!("`{marker}` is set only by the dialog it belongs to"));
                }
                fields.extend(f.clone());
            }
            ok(json!({"dialog": app.ui.open_dialog(kind, fields)}))
        }
        "ui.dialog.set" => {
            let (Some(id), Some(field)) = (u("dialog"), s("field")) else { return err("need `dialog` and `field`") };
            let value = p.get("value").cloned().unwrap_or(Value::Null);
            match app.ui.dialog_mut(id) {
                // A marker picks the handler OK runs: a dialog keeps the ones it was opened with.
                Some(d) if !d.fields.contains_key(field) && crate::dialogs::is_route_marker(field) => {
                    err(format!("`{field}` is set only by the dialog it belongs to"))
                }
                Some(d) => {
                    d.fields.insert(field.to_string(), value);
                    ok(Value::Null)
                }
                None => err(format!("no dialog {id}")),
            }
        }
        "ui.dialog.confirm" | "ui.dialog.apply" => match u("dialog") {
            Some(id) => {
                let command = app.ui.dialogs.iter().find(|dialog| dialog.id == id).and_then(|dialog| {
                    if req.method == "ui.dialog.apply" {
                        dialog.fields.get("values").map(|values| ("prefs.set".to_string(), json!({"path": "", "value": values})))
                    } else {
                        dialog.fields.get("__command").and_then(Value::as_str).map(|command| (command.to_string(), Value::Object(dialog.fields.clone())))
                    }
                });
                if let Some((command, params)) = command
                    && let Some(authorize) = app.services.automation_command.as_ref()
                    && let Err(error) = authorize(&command, &params)
                {
                    return err(error);
                }
                let apply = req.method == "ui.dialog.apply";
                run_waiting(app, wait, |app| if apply { crate::prefs_ui::apply(app, id) } else { crate::dialogs::confirm(app, id) })
            }
            None => err("missing `dialog`"),
        },
        "ui.dialog.cancel" => match u("dialog").and_then(|id| crate::dialogs::cancel(app, id)) {
            Some(_) => ok(Value::Null),
            None => err("no such dialog"),
        },
        "ui.window.open" => {
            if let Some(d) = u("document")
                && !app.session.set_active(d as usize)
            {
                return err(format!("no document {d}"));
            }
            wrap(crate::menus::invoke(app, ctx, "window.arrange.newWindowForDocument", json!({})))
        }
        "ui.window.close" => {
            let Some(id) = u("window") else { return err("missing `window`") };
            let before = app.ui.windows.len();
            app.ui.windows.retain(|w| w.id != id);
            if app.ui.windows.len() < before { ok(Value::Null) } else { err(format!("no window {id}")) }
        }
        "ui.pointer" => {
            let Some(events) = p.get("events").and_then(Value::as_array) else { return err("missing `events`") };
            // Modifier flags may be top-level or grouped under "modifiers".
            let m = p.get("modifiers").unwrap_or(p);
            let flag = |k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
            let mods = egui::Modifiers {
                shift: flag("shift"),
                alt: flag("alt"),
                command: flag("command"),
                mac_cmd: cfg!(target_os = "macos") && flag("command"),
                ctrl: flag("ctrl"),
            };
            if let Some(t) = s("tool").and_then(Tool::from_name) {
                app.ui.tool = t;
            }
            // Space held: the Crop tool moves the frame being drawn, a marquee, lasso or shape
            // being drawn moves instead of growing (hold_keys.rs).
            let space = flag("space");
            crate::crop_ui::set_space(app, space);
            for e in events {
                let x = e.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                let y = e.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                let pr = e.get("pressure").and_then(Value::as_f64).unwrap_or(1.0) as f32;
                let ev = match e.get("kind").and_then(Value::as_str).unwrap_or("move") {
                    "down" => ToolEvent::Down { x, y, pressure: pr },
                    "up" => ToolEvent::Up { x, y },
                    _ => ToolEvent::Move { x, y, pressure: pr },
                };
                // With the Color Picker on top the image is its eyedropper, as for the mouse.
                if crate::color_picker_ui::top(app).is_some() {
                    if !matches!(ev, ToolEvent::Up { .. }) {
                        crate::color_picker_ui::sample_at(app, x, y);
                    }
                    continue;
                }
                if matches!(s("button"), Some("secondary" | "right")) {
                    let down = matches!(ev, ToolEvent::Down { .. });
                    // Right-click with the Move tool, or ⌘/Ctrl+right-click: list the layers there.
                    if crate::layer_pick_ui::is_gesture(app.ui.tool, mods) {
                        if down {
                            app.ui.canvas_tool_menu = None;
                            crate::layer_pick_ui::open(app, screen_point(app, x, y), x, y);
                        }
                        continue;
                    }
                    if crate::canvas_tool_menu::applies(app.ui.tool) {
                        if down {
                            crate::canvas_tool_menu::open(app, app.ui.tool, screen_point(app, x, y));
                        }
                        continue;
                    }
                    if !crate::paint_mouse::pointer_secondary(app, down, mods, screen_point(app, x, y)) {
                        continue;
                    }
                }
                // A simulated pen: tilt/rotation reach the stroke like a real stylus's (see `stylus`).
                let tilt = |k: &str| e.get(k).and_then(Value::as_f64).map(|v| v as f32);
                let pen = (tilt("tiltX"), tilt("tiltY"), tilt("rotation"));
                if pen != (None, None, None) {
                    let (tilt_x, tilt_y, rotation) = (pen.0.unwrap_or(0.0), pen.1.unwrap_or(0.0), pen.2.unwrap_or(0.0));
                    app.stylus.feed.set(Some(crate::stylus::PenSample { pressure: pr, tilt_x, tilt_y, rotation, eraser: false }));
                }
                if let Some(d) = app.drag.as_mut().filter(|d| crate::hold_keys::repositions(d.tool)) {
                    d.reposition = space;
                }
                tool_event(app, ev, mods);
            }
            app.stylus.feed.set(None);
            ok(json!({"status": app.ui.status}))
        }
        "ui.click" | "ui.move" => {
            // Screen coordinates in points (as reported by ui.inspect window size).
            let x = p.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = p.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let pos = egui::pos2(x, y);
            let button = match s("button").unwrap_or("left") {
                "right" | "secondary" => egui::PointerButton::Secondary,
                "middle" => egui::PointerButton::Middle,
                _ => egui::PointerButton::Primary,
            };
            let clicks = if req.method == "ui.click" { u("count").unwrap_or(1) } else { 0 };
            if clicks > MAX_CLICKS {
                return err(format!("`count` must be at most {MAX_CLICKS} (got {clicks})"));
            }
            app.synthetic.push(egui::Event::PointerMoved(pos));
            for _ in 0..clicks {
                app.synthetic.push(egui::Event::PointerButton { pos, button, pressed: true, modifiers: Default::default() });
                app.synthetic.push(egui::Event::PointerButton { pos, button, pressed: false, modifiers: Default::default() });
            }
            ctx.request_repaint();
            Outcome::AfterInput
        }
        "ui.key" => {
            let Some(name) = s("key") else { return err("missing `key`") };
            let Some(key) = egui::Key::from_name(name) else { return err(format!("unknown key `{name}`")) };
            // Modifier flags may be top-level or grouped under "modifiers".
            let m = p.get("modifiers").unwrap_or(p);
            let flag = |k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
            let modifiers = egui::Modifiers {
                command: flag("command"),
                mac_cmd: cfg!(target_os = "macos") && flag("command"),
                shift: flag("shift"),
                alt: flag("alt"),
                ctrl: flag("ctrl"),
            };
            app.synthetic.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
            app.synthetic.push(egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
            ctx.request_repaint();
            Outcome::AfterInput
        }
        "ui.type" => {
            let Some(text) = s("text") else { return err("missing `text`") };
            app.synthetic.push(egui::Event::Text(text.to_string()));
            ctx.request_repaint();
            Outcome::AfterInput
        }
        "ui.resize" => {
            let (w, h) = (p.get("width").and_then(Value::as_f64).unwrap_or(1280.0), p.get("height").and_then(Value::as_f64).unwrap_or(800.0));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(w as f32, h as f32)));
            ok(Value::Null)
        }
        "ui.gpu.simulateLoss" => {
            if p.get("destroy").and_then(Value::as_bool).unwrap_or(false) {
                let destroyed = app.destroy_window_device();
                ctx.request_repaint();
                return ok(json!({"destroyed": destroyed}));
            }
            let error = p.get("error").and_then(Value::as_bool).unwrap_or(false);
            let fault = if error {
                li_gpu::health::Fault::Error("simulated error (ui.gpu.simulateLoss)".into())
            } else {
                li_gpu::health::Fault::Lost("simulated (ui.gpu.simulateLoss)".into())
            };
            let active = match app.gpu_health() {
                Some(h) => {
                    h.mark(fault);
                    true
                }
                None => false,
            };
            app.check_gpu(ctx);
            ctx.request_repaint();
            ok(json!({"wasActive": active, "gpuInfo": app.perf.gpu_info}))
        }
        "ui.focus" => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
            ok(Value::Null)
        }
        "ui.screenshot" => {
            // Occluded windows don't render on macOS, so the screenshot would never arrive: raise first.
            if p.get("focus").and_then(Value::as_bool).unwrap_or(true) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            // The capture itself is issued by `PhotocraftApp::issue_screenshots` once open/close
            // animations (modals, popups) have settled.
            let token = app.ui.alloc_id();
            ctx.request_repaint();
            Outcome::Screenshot { token, path: s("path").map(str::to_string) }
        }
        "app.open" => match s("path") {
            Some(path) => {
                let root = app.services.automation_read_root.clone();
                let path = automation_request_path(root.as_deref(), path);
                let opened = match app.services.automation_read.as_mut() {
                    Some(read) => read(&path),
                    None => Err("automation read authority is not configured".into()),
                };
                wrap(opened.and_then(|(name, bytes)| {
                    let name = app.open_name(&name);
                    let warnings = app.open_automation_bytes(&name, &bytes)?;
                    // Brushes/gradients go to the preset libraries: no document, no Open Recent entry.
                    if !crate::preset_files_ui::is_preset_file(&name) {
                        // With separate roots `app.save` cannot reach this file: the tab keeps the request path.
                        let root = root.filter(|root| app.services.automation_write_root.as_ref() == Some(root));
                        app.opened_from(&automation_disk_path(root.as_deref(), &path));
                    }
                    Ok(json!({"path": path, "name": name, "warnings": warnings}))
                }))
            }
            None => err("missing `path`"),
        },
        "app.save" => wrap(app.save_automation(s("path").map(str::to_string)).map(|(p, w)| json!({"path": p, "warnings": w}))),
        "app.quit" => {
            app.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ok(Value::Null)
        }
        other => err(format!("unknown method `{other}`")),
    }
}

/// Snapshot of everything on screen, addressable by id.
pub fn inspect(app: &PhotocraftApp, ctx: &egui::Context) -> Value {
    let screen = ctx.content_rect();
    let dialogs: Vec<Value> =
        app.ui.dialogs.iter().map(|d| json!({"id": d.id, "kind": d.kind, "title": crate::dialogs::title(d), "fields": d.fields})).collect();
    json!({
        "window": {"width": screen.width(), "height": screen.height(), "pixelsPerPoint": ctx.pixels_per_point()},
        "tool": app.ui.tool,
        "toolOptions": app.ui.tool_options,
        "magnetic": app.ui.magnetic,
        "textEdit": app.ui.text_edit,
        "layerMenu": app.ui.layer_menu,
        "canvasToolMenu": app.ui.canvas_tool_menu.as_ref().map(|menu| {
            json!({
                "pos": menu.pos,
                "tool": menu.tool,
                "entries": crate::canvas_tool_menu::rows(menu).iter().map(|row| match row {
                    Some((label, id)) => json!({"label": label, "id": id, "enabled": crate::canvas_tool_menu::entry_enabled(app, menu, id)}),
                    None => json!({"separator": true}),
                }).collect::<Vec<_>>()
            })
        }),
        "panels": app.ui.panels,
        "views": app.ui.views,
        "dialogs": dialogs,
        "windows": app.ui.windows,
        "theme": app.ui.theme,
        "status": app.ui.status,
        "statusError": app.ui.status_error,
        "notices": app.ui.notices,
        "noticeHistory": app.ui.notice_history,
        "noticeHistoryOmitted": app.ui.notice_history_omitted,
        "gpuFallbackNotice": app.ui.gpu_fallback_notice,
        "frame": app.frame,
        "session": photocraft_engine::inspect::session(&app.session),
        "document": app.session.active().map(photocraft_engine::inspect::document),
        "perf": {"fps": app.fps, "timings": app.perf},
        "brush": {"size": app.session.tools.brush.size, "hardness": app.session.tools.brush.hardness, "opacity": app.session.tools.brush.opacity},
        "distort": app.distort.describe(),
        "jobs": crate::jobs_ui::inspect(app),
        "cameraRaw": app.camera_raw.as_ref().map(|d| d.describe(&app.ui.camera_raw_scope, &app.ui.camera_raw_preview)),
    })
}

pub fn save_screenshot(app: &mut PhotocraftApp, image: &egui::ColorImage, path: Option<&str>) -> Value {
    let [w, h] = image.size;
    let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
    let png = match app.services.encode_png.as_ref() {
        Some(enc) => enc(w as u32, h as u32, &rgba),
        None => Err("no PNG encoder configured".into()),
    };
    let Some(path) = path else {
        return match png {
            Ok(bytes) => json!({
                "ok": true,
                "result": {
                    "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                    "mime": "image/png",
                    "width": w,
                    "height": h,
                }
            }),
            Err(error) => json!({"ok": false, "error": error}),
        };
    };
    let result = png.and_then(|bytes| match app.services.automation_write.as_mut() {
        Some(write) => write(path, &bytes),
        None => Err("automation write authority is not configured".into()),
    });
    match result {
        Ok(()) => json!({"ok": true, "result": {"path": path, "width": w, "height": h}}),
        Err(e) => json!({"ok": false, "error": e}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(app: &mut PhotocraftApp, ctx: &egui::Context, method: &str, params: Value) -> Value {
        let (req, _rx) = ControlRequest::new(method, params);
        match handle(app, ctx, &req) {
            Outcome::Done(v) => v,
            _ => panic!("{method}: expected an immediate reply"),
        }
    }

    #[test]
    fn right_pointer_opens_agent_visible_selection_menu() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        app.run("file.new", json!({"width": 32, "height": 32})).unwrap();
        app.run("select.rect", json!({"x": 1, "y": 1, "width": 8, "height": 8})).unwrap();
        let result = call(
            &mut app,
            &ctx,
            "ui.pointer",
            json!({
                "tool": "RectMarquee", "button": "secondary",
                "events": [{"kind": "down", "x": 4, "y": 4}, {"kind": "up", "x": 4, "y": 4}]
            }),
        );
        assert_eq!(result.get("ok"), Some(&Value::Bool(true)));
        let inspected = call(&mut app, &ctx, "ui.inspect", json!({}));
        let entries = inspected.pointer("/result/canvasToolMenu/entries").and_then(Value::as_array).unwrap();
        assert!(entries.iter().any(|entry| entry.get("id") == Some(&json!("select.inverse")) && entry.get("enabled") == Some(&json!(true))));
        assert!(app.session.active().unwrap().doc.selection.is_some(), "right-click must not edit selection");
    }

    #[test]
    fn agent_can_inspect_and_choose_pen_make_selection_from_full_context_menu() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        app.run("file.new", json!({"width": 32, "height": 32})).unwrap();
        app.run("path.set", json!({"name":"work","path":{"subpaths":[{"closed":true,"knots":[[2,2],[20,2],[20,20]]}]}})).unwrap();
        let expected_pos = screen_point(&app, 8.0, 8.0);
        let result = call(
            &mut app,
            &ctx,
            "ui.pointer",
            json!({
                "tool": "Pen", "button": "secondary", "events": [{"kind":"down","x":8,"y":8},{"kind":"up","x":8,"y":8}]
            }),
        );
        assert_eq!(result["ok"], true);
        let inspected = call(&mut app, &ctx, "ui.inspect", json!({}));
        assert_eq!(app.ui.canvas_tool_menu.as_ref().unwrap().pos, expected_pos);
        let entries = inspected.pointer("/result/canvasToolMenu/entries").and_then(Value::as_array).unwrap();
        assert_eq!(entries.iter().filter(|row| row.get("separator") == Some(&json!(true))).count(), 9);
        assert!(entries.iter().any(|row| row.get("id") == Some(&json!("path.toSelection")) && row.get("enabled") == Some(&json!(true))));
        assert_eq!(call(&mut app, &ctx, "ui.context.choose", json!({"id":"file.new"}))["ok"], false);
        let chosen = call(&mut app, &ctx, "ui.context.choose", json!({"id":"path.toSelection"}));
        assert_eq!(chosen["ok"], true);
        let dialog = chosen["result"]["dialog"].as_u64().unwrap();
        assert_eq!(call(&mut app, &ctx, "ui.dialog.confirm", json!({"dialog":dialog}))["ok"], true);
        assert!(app.session.active().unwrap().doc.selection.is_some());
    }

    #[test]
    fn engine_execute_runs_with_defaults_but_menu_invoke_opens_the_dialog() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        app.run("file.new", json!({"width": 32, "height": 32})).unwrap();
        app.run("edit.fill", json!({"color": "#808080"})).unwrap();
        let rev = app.session.active().unwrap().revision;
        let r = call(&mut app, &ctx, "engine.execute", json!({"command": "filter.blur.gaussianBlur"}));
        assert!(!r.to_string().contains("\"dialog\""), "engine.execute opened a dialog: {r}");
        assert!(app.session.active().unwrap().revision > rev, "engine.execute didn't run the filter");
        let rev = app.session.active().unwrap().revision;
        let r = call(&mut app, &ctx, "ui.menu.invoke", json!({"id": "filter.blur.gaussianBlur"}));
        assert!(r.to_string().contains("dialog"), "ui.menu.invoke should open the dialog: {r}");
        assert_eq!(app.session.active().unwrap().revision, rev, "opening a dialog must not edit the document");
    }

    #[test]
    fn ui_set_rejects_unknown_fields_before_changing_anything() {
        use crate::theme::ThemeKind;
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        app.set_theme(&ctx, ThemeKind::StudioLight);
        // Start away from Move (the default tool since 0857b9b7) so `"tool": "move"` would show.
        app.ui.tool = Tool::Brush;
        // `dark` was advertised to MCP clients but never read; a typo looked like success too.
        for params in [json!({"dark": true}), json!({"thme": "classic"}), json!({"tool": "move", "dark": true})] {
            let r = call(&mut app, &ctx, "ui.set", params.clone());
            assert_eq!(r["ok"], false, "{params}: {r}");
            assert!(r["error"].as_str().unwrap().contains("unknown field"), "{r}");
        }
        assert_eq!(app.ui.theme, ThemeKind::StudioLight);
        assert_eq!(app.ui.tool, Tool::Brush, "a rejected call applies none of its fields");
        // Every field the method reads gets past the check (a bad value is its own error).
        for field in UI_SET_FIELDS {
            let r = call(&mut app, &ctx, "ui.set", json!({ field: null }));
            assert!(!r.to_string().contains("unknown field"), "{field}: {r}");
        }
        assert_eq!(call(&mut app, &ctx, "ui.set", Value::Null)["ok"], true);
    }

    #[test]
    fn ui_set_applies_all_fields_or_none() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        app.ui.tool = Tool::Brush;
        let classic = app.ui.tool_options.gradient_classic;
        let panels = app.ui.panels.clone();
        let journal_len = app.session.journal.len();
        // Each bad field rides along with valid ones; a bad type or an unknown nested key is an
        // error too, not a silent no-op that replies ok.
        for bad in [
            json!({"panels": {"layers": "x"}}),
            json!({"panels": "x"}),
            json!({"panels": {"nope": true}}),
            json!({"dockTabs": {"nope": 1}}),
            json!({"dock": {"order": "x"}}),
            json!({"colorPanel": {"background": "yes"}}),
            json!({"colorPanel": "x"}),
            json!({"maskTarget": 1}),
            json!({"selectionMode": "add"}),
            json!({"theme": "nope"}),
            json!({"brushesView": "nope"}),
            json!({"brushSize": 1e300}),
        ] {
            let mut params = json!({"tool": "move", "gradientClassic": !classic});
            params.as_object_mut().unwrap().extend(bad.as_object().unwrap().clone());
            let r = call(&mut app, &ctx, "ui.set", params.clone());
            assert_eq!(r["ok"], false, "{params}: {r}");
            assert_eq!(app.ui.tool, Tool::Brush, "{params}: a rejected call applies none of its fields");
            assert_eq!(app.ui.tool_options.gradient_classic, classic, "{params}");
            assert_eq!(app.ui.panels, panels, "{params}");
            assert_eq!(app.session.journal.len(), journal_len, "{params}");
        }
    }

    #[test]
    fn ui_set_rejects_view_numbers_beyond_f32_range() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        app.run("file.new", json!({"width": 32, "height": 32})).unwrap();
        app.sync_views();
        let r = call(&mut app, &ctx, "ui.set", json!({"zoom": 2, "center": [3, 4]}));
        assert_eq!(r["ok"], true, "{r}");
        let (zoom, center) = (app.ui.views[0].zoom, app.ui.views[0].center);
        // Finite in f64 but infinite as f32: an error, not a silent reset to 100% or the minimum dock width.
        for params in [
            json!({"zoom": 1e39}),
            json!({"center": [1e39, 0]}),
            json!({"center": [0, -1e39]}),
            json!({"center": [1, 2, 3]}),
            json!({"dockWidth": 1e39}),
            json!({"zoom": 3, "dockWidth": "wide"}),
        ] {
            let r = call(&mut app, &ctx, "ui.set", params.clone());
            assert_eq!(r["ok"], false, "{params}: {r}");
            assert_eq!(app.ui.views[0].zoom, zoom, "{params}");
            assert_eq!(app.ui.views[0].center, center, "{params}");
        }
        // Huge but representable still clamps to the top zoom level.
        assert_eq!(call(&mut app, &ctx, "ui.set", json!({"zoom": 1e38}))["ok"], true);
        assert_eq!(app.ui.views[0].zoom, 64.0);
    }

    #[test]
    fn ui_set_gradient_blend_mode_validates_and_updates_options() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        let good = call(&mut app, &ctx, "ui.set", json!({"tool": "gradient", "gradientBlendMode": "Difference", "gradientClassic": true}));
        assert_eq!(good["ok"], true, "{good}");
        assert_eq!(app.ui.tool_options.gradient_blend_mode, photocraft_color::BlendMode::Difference);
        assert!(app.ui.tool_options.gradient_classic);
        let bad = call(&mut app, &ctx, "ui.set", json!({"gradientBlendMode": "nonsense", "gradientClassic": false}));
        assert_eq!(bad["ok"], false, "{bad}");
        assert!(app.ui.tool_options.gradient_classic, "invalid mode must not change options");
    }

    #[test]
    fn ui_set_color_panel_picks_the_edited_chip() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        assert_eq!(call(&mut app, &ctx, "ui.set", json!({"colorPanel": {"background": true}}))["ok"], true);
        assert!(app.ui.color_panel.background);
        assert_eq!(call(&mut app, &ctx, "ui.set", json!({"colorPanel": {"background": "yes"}}))["ok"], false);
        assert!(app.ui.color_panel.background, "a bad value changes nothing");
    }

    #[test]
    fn ui_set_unknown_theme_error_names_every_theme_and_each_name_works() {
        use crate::theme::ThemeKind;
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        let r = call(&mut app, &ctx, "ui.set", json!({"theme": "nope"}));
        assert_eq!(r["ok"], false);
        let error = r["error"].as_str().unwrap();
        for kind in ThemeKind::ALL {
            assert!(error.contains(kind.id()), "{error} lacks {}", kind.id());
            assert_eq!(call(&mut app, &ctx, "ui.set", json!({"theme": kind.id()}))["ok"], true);
            assert_eq!(app.ui.theme, kind);
            assert_eq!(ThemeKind::from_name(kind.id()), Some(kind));
        }
    }

    #[test]
    fn ui_window_open_rejects_an_unknown_document_index() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        app.run("file.new", json!({"width": 8, "height": 8})).unwrap();
        // An out-of-range index must error instead of silently switching the active document
        // and opening the window for whatever is active now.
        let before = app.session.active_index();
        let r = call(&mut app, &ctx, "ui.window.open", json!({"document": 99}));
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("no document 99"), "{r}");
        assert_eq!(app.session.active_index(), before, "the active document is untouched");
        // A valid index still opens the window.
        assert_eq!(call(&mut app, &ctx, "ui.window.open", json!({"document": 0}))["ok"], true);
    }

    #[test]
    fn ui_set_brush_size_dispatches_a_journaled_brush_command() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();

        let r = call(&mut app, &ctx, "ui.set", json!({"brushSize": 42.5}));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(app.session.tools.brush.size, 42.5);
        let (id, params) = app.session.journal.last().cloned().expect("brush change is journaled");
        assert_eq!(id, "tools.setBrush");
        assert_eq!(params, json!({"brush": {"size": 42.5}}));

        // The control API has historically ignored non-numeric optional values.
        for params in [json!({}), json!({"brushSize": null}), json!({"brushSize": "large"}), json!({"brushSize": true})] {
            let journal_len = app.session.journal.len();
            let r = call(&mut app, &ctx, "ui.set", params);
            assert_eq!(r["ok"], true, "{r}");
            assert_eq!(app.session.tools.brush.size, 42.5);
            assert_eq!(app.session.journal.len(), journal_len);
        }

        // Values that cannot be represented by BrushSettings must report the command error and
        // leave both the brush and journal unchanged instead of mutating tool state directly.
        let journal_len = app.session.journal.len();
        let r = call(&mut app, &ctx, "ui.set", json!({"brushSize": f64::MAX}));
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().is_some(), "{r}");
        assert_eq!(app.session.tools.brush.size, 42.5);
        assert_eq!(app.session.journal.len(), journal_len);
    }

    #[test]
    fn module_browse_stages_authority_before_changing_view_state() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.host_modes = true;
        app.browse_in_library = Some("human-pending-folder".into());
        let current = app.current_module;
        let ctx = egui::Context::default();
        let rejected = call(&mut app, &ctx, "app.module", json!({"module":"library","browse":"/outside"}));
        assert_eq!(rejected["ok"], false);
        assert_eq!(app.current_module, current);
        assert!(app.switch_module.is_none());
        assert!(app.automation_browse.is_none());
        assert_eq!(app.browse_in_library.as_deref(), Some("human-pending-folder"));
        app.services.automation_browse = Some(Box::new(|path| {
            if path != "photos" {
                return Err("outside the configured read capability".into());
            }
            Ok(crate::AutomationBrowse {
                root: "/grant".into(),
                root_aliases: vec!["/grant".into()],
                folder: "/grant/photos".into(),
                files: Vec::new(),
                read: std::sync::Arc::new(|_| Err("fixture contains no files".into())),
            })
        }));
        assert_eq!(call(&mut app, &ctx, "app.module", json!({"module":"library","browse":"../private"}))["ok"], false);
        assert!(app.switch_module.is_none());
        assert_eq!(call(&mut app, &ctx, "app.module", json!({"module":"library","browse":"photos"}))["ok"], true);
        assert_eq!(app.switch_module, Some(crate::Module::Library));
        assert_eq!(app.automation_browse.as_ref().unwrap().folder, "/grant/photos");
        assert!(app.browse_in_library.is_none());
    }

    #[test]
    fn preferences_apply_is_available_over_control_without_closing() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        let r = call(&mut app, &ctx, "ui.menu.invoke", json!({"id": "edit.preferences.interface"}));
        let id = r["result"]["dialog"].as_u64().unwrap();
        let mut values = app.ui.dialog_mut(id).unwrap().fields["values"].clone();
        values["interface"]["uiScale"] = json!("200");
        assert_eq!(call(&mut app, &ctx, "ui.dialog.set", json!({"dialog": id, "field": "values", "value": values}))["ok"], true);
        assert_eq!(call(&mut app, &ctx, "ui.dialog.apply", json!({"dialog": id}))["ok"], true);
        assert_eq!(app.session.prefs().interface.ui_scale, photocraft_engine::prefs::UiScale::P200);
        assert!(app.ui.dialog_mut(id).is_some());
        assert_eq!(call(&mut app, &ctx, "ui.dialog.cancel", json!({"dialog": id}))["ok"], true);
        assert_eq!(app.session.prefs().interface.ui_scale, photocraft_engine::prefs::UiScale::P200);
        for params in [json!({}), json!({"dialog": "invalid"}), json!({"dialog": u64::MAX})] {
            assert_eq!(call(&mut app, &ctx, "ui.dialog.apply", params)["ok"], false);
        }
    }

    #[test]
    fn preferences_apply_respects_the_automation_command_policy() {
        let services = crate::Services {
            automation_command: Some(Box::new(|id, _| if id == "prefs.set" { Err("preference changes denied".into()) } else { Ok(()) })),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        let ctx = egui::Context::default();
        let before = app.session.prefs().to_json();
        let id = crate::prefs_ui::open_preferences(&mut app, "interface");
        app.ui.dialog_mut(id).unwrap().fields.get_mut("values").unwrap()["interface"]["uiScale"] = json!("200");
        let r = call(&mut app, &ctx, "ui.dialog.apply", json!({"dialog": id}));
        assert_eq!(r["ok"], false);
        assert_eq!(r["error"], "preference changes denied");
        assert_eq!(app.session.prefs().to_json(), before);
        assert!(app.ui.dialog_mut(id).is_some());
    }

    #[test]
    fn synthetic_shortcuts_use_the_automation_command_policy() {
        let services = crate::Services {
            automation_command: Some(Box::new(|id, _| if id.starts_with("file.") { Err("filesystem command denied".into()) } else { Ok(()) })),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        let ctx = egui::Context::default();
        app.automation_input = true;
        let error = crate::menus::invoke(&mut app, &ctx, "file.open", json!({})).unwrap_err();
        assert_eq!(error, "filesystem command denied");
    }

    #[test]
    fn automation_open_and_save_use_the_roots_and_reply_with_warnings() {
        use photocraft_color::{ColorMode, SampleType};
        use photocraft_doc::Document;
        use photocraft_geom::Size;
        use std::cell::RefCell;
        use std::rc::Rc;

        // Without granted roots both fail closed, even with an exporter and an ambient writer.
        let services = crate::Services {
            export: Some(std::sync::Arc::new(|_d: &Document, _p: &str, _s: &crate::ExportSettings| Ok((b"out".to_vec(), Vec::new())))),
            write: Some(Box::new(|_p: &str, _b: &[u8]| Err("ambient writer used".into()))),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        let ctx = egui::Context::default();
        let r = call(&mut app, &ctx, "app.open", json!({"path": "in/warn.psd"}));
        assert!(r.to_string().contains("automation read authority is not configured"), "{r}");
        app.run("file.new", json!({"width": 8, "height": 8})).unwrap();
        let r = call(&mut app, &ctx, "app.save", json!({"path": "out.png"}));
        assert!(r.to_string().contains("automation write authority is not configured"), "{r}");

        let written: Rc<RefCell<Vec<String>>> = Rc::default();
        let w = written.clone();
        let services = crate::Services {
            import: Some(Box::new(|name: &str, _b: &[u8]| {
                Ok((Document::new(name, Size::new(4, 4), ColorMode::Rgb, SampleType::U8), vec!["Adjustment layer flattened".to_string()]))
            })),
            export: Some(std::sync::Arc::new(|_d: &Document, _p: &str, _s: &crate::ExportSettings| {
                Ok((b"out".to_vec(), vec!["Layers were flattened".to_string()]))
            })),
            automation_read: Some(Box::new(|path: &str| Ok((path.rsplit('/').next().unwrap_or(path).to_string(), b"x".to_vec())))),
            automation_write: Some(Box::new(move |path: &str, _b: &[u8]| {
                w.borrow_mut().push(path.to_string());
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        let r = call(&mut app, &ctx, "app.open", json!({"path": "in/warn.psd"}));
        assert_eq!(r["result"]["warnings"], json!(["Adjustment layer flattened"]), "{r}");
        assert_eq!(r["result"]["name"], "warn.psd");
        assert_eq!(app.session.active().unwrap().path.as_deref(), Some("in/warn.psd"));
        assert_eq!(app.ui.recent_files, vec!["in/warn.psd".to_string()]);
        let r = call(&mut app, &ctx, "app.save", json!({"path": "out.png"}));
        assert_eq!(r["result"], json!({"path": "out.png", "warnings": ["Layers were flattened"]}), "{r}");
        assert_eq!(*written.borrow(), vec!["out.png".to_string()]);
        // Without `path`, only a layered file is written back, like File › Save (#416).
        call(&mut app, &ctx, "app.open", json!({"path": "in/flat.jpg"}));
        let r = call(&mut app, &ctx, "app.save", json!({}));
        assert!(r["error"].as_str().unwrap().contains("pass `path`"), "{r}");
        assert_eq!(written.borrow().len(), 1, "nothing written over the JPEG");
        call(&mut app, &ctx, "app.open", json!({"path": "in/layered.psd"}));
        let r = call(&mut app, &ctx, "app.save", json!({}));
        assert_eq!(r["result"]["path"], "in/layered.psd", "{r}");
        assert_eq!(written.borrow().last().map(String::as_str), Some("in/layered.psd"));
        // A template opens untitled, so a save without `path` never writes over it.
        let r = call(&mut app, &ctx, "app.open", json!({"path": "in/card.psdt"}));
        assert_eq!(r["result"]["name"], "Untitled-1", "{r}");
        assert_eq!(app.session.active().unwrap().path, None);
        let r = call(&mut app, &ctx, "app.save", json!({}));
        assert!(r["error"].as_str().unwrap().contains("pass `path`"), "{r}");
    }

    fn deny_ambient_file(id: &str, _: &serde_json::Value) -> photocraft_engine::Result<()> {
        if id.starts_with("file.") && id != "file.new" {
            Err(photocraft_engine::EngineError::Other(format!("automation command `{id}` is disabled")))
        } else {
            Ok(())
        }
    }

    #[test]
    fn actions_play_checks_each_step_over_control() {
        let services = crate::Services { automation_authorize: Some(deny_ambient_file), ..Default::default() };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        app.session.actions.list.push(photocraft_engine::actions_cmds::Action {
            name: "Open".into(),
            steps: vec![("file.open".into(), json!({"path": "/etc/passwd"})), ("layer.new.layer".into(), json!({}))],
        });
        let ctx = egui::Context::default();
        let r = call(&mut app, &ctx, "engine.execute", json!({"command": "actions.play", "params": {"action": "Open"}}));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["ran"], 0, "{r}");
        assert_eq!(r["result"]["failed"]["id"], "file.open", "{r}");
        assert!(r["result"]["failed"]["error"].as_str().unwrap_or("").contains("disabled"), "{r}");
        assert!(app.session.documents().is_empty());
        assert!(app.session.authorize.is_none(), "the per-step gate is only installed for the request");
    }

    #[test]
    fn actions_play_checks_each_step_for_synthetic_input() {
        let services = crate::Services { automation_authorize: Some(deny_ambient_file), ..Default::default() };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        app.session.actions.list.push(photocraft_engine::actions_cmds::Action {
            name: "Open".into(),
            steps: vec![("file.open".into(), json!({"path": "/etc/passwd"})), ("layer.new.layer".into(), json!({}))],
        });
        app.automation_input = true;
        let r = app.run("actions.play", json!({"action": "Open"})).unwrap();
        assert_eq!(r["ran"], 0, "{r}");
        assert_eq!(r["failed"]["id"], "file.open", "{r}");
        assert!(app.session.authorize.is_none(), "the per-step gate is only installed for the command");

        // A local play (no automation input) still runs recorded steps.
        app.automation_input = false;
        app.session.actions.list[0].steps.remove(0);
        app.session.execute("file.new", json!({"width": 4, "height": 4})).unwrap();
        let r = app.run("actions.play", json!({"action": "Open"})).unwrap();
        assert_eq!(r["ran"], 1, "{r}");
    }

    type Written = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

    /// An app whose automation gates refuse file commands, with a document open, and the paths
    /// its ambient writer was asked to write.
    fn gated_app_recording_writes() -> (PhotocraftApp, egui::Context, Written, u64) {
        let written = Written::default();
        let w = written.clone();
        let services = crate::Services {
            automation_authorize: Some(deny_ambient_file),
            automation_command: Some(Box::new(|id, params| deny_ambient_file(id, params).map_err(|e| e.to_string()))),
            export: Some(std::sync::Arc::new(|_: &photocraft_doc::Document, _: &str, _: &crate::ExportSettings| Ok((b"out".to_vec(), Vec::new())))),
            write: Some(Box::new(move |path: &str, _: &[u8]| {
                w.borrow_mut().push(path.to_string());
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
        app.session.execute("file.new", json!({"width": 4, "height": 4})).unwrap();
        let doc = app.session.active().unwrap().doc.id.0;
        (app, egui::Context::default(), written, doc)
    }

    fn outside_target() -> String {
        std::env::temp_dir().join("outside").join("x.png").to_string_lossy().into_owned()
    }

    /// `ui.dialog.set` and `ui.dialog.open` never add a marker that picks a dialog's OK handler:
    /// a View > Zoom In dialog can't be made to confirm as the disk-change prompt's save.
    #[test]
    fn automation_cannot_add_a_marker_that_reroutes_a_dialog() {
        let (mut app, ctx, written, doc) = gated_app_recording_writes();
        let target = outside_target();
        let r = call(&mut app, &ctx, "ui.dialog.open", json!({"kind": "command", "command": "view.zoomIn"}));
        let dialog = r["result"]["dialog"].clone();
        for (field, value) in [("document", json!(doc)), ("path", json!(target))] {
            let r = call(&mut app, &ctx, "ui.dialog.set", json!({"dialog": dialog, "field": field, "value": value}));
            assert!(r.get("error").is_none(), "{r}");
        }
        let injected = call(&mut app, &ctx, "ui.dialog.set", json!({"dialog": dialog, "field": "__diskChanged", "value": true}));
        call(&mut app, &ctx, "ui.dialog.confirm", json!({"dialog": dialog}));
        assert!(written.borrow().is_empty(), "nothing is written: {:?}", written.borrow());
        assert!(injected["error"].as_str().is_some_and(|e| e.contains("set only by the dialog")), "{injected}");
        let r = call(&mut app, &ctx, "ui.dialog.open", json!({"kind": "about", "fields": {"__export": true}}));
        assert!(r["error"].as_str().is_some_and(|e| e.contains("set only by the dialog")), "{r}");
    }

    /// A handler that writes files itself (the disk-change prompt's save) is judged as the file
    /// command it stands for, through a control request or synthetic input alike.
    #[test]
    fn automation_confirming_a_file_writing_dialog_is_judged_as_its_file_command() {
        let (mut app, ctx, written, doc) = gated_app_recording_writes();
        let target = outside_target();
        // A real disk-change prompt keeps its own fields settable, but its save is a file command.
        let fields = json!({"__diskChanged": true, "__label": "Save", "message": "", "document": doc, "path": target});
        let prompt = app.ui.open_dialog(DialogKind::Command, fields.as_object().cloned().unwrap());
        let r = call(&mut app, &ctx, "ui.dialog.set", json!({"dialog": prompt, "field": "__diskChanged", "value": true}));
        assert!(r.get("error").is_none(), "{r}");
        let r = call(&mut app, &ctx, "ui.dialog.confirm", json!({"dialog": prompt}));
        assert!(written.borrow().is_empty(), "nothing is written: {:?}", written.borrow());
        assert!(r["error"].as_str().is_some_and(|e| e.contains("file.save")), "{r}");
        // Synthetic input (Enter or OK) reaches the same handler without the control pre-check.
        let synthetic = app.ui.open_dialog(DialogKind::Command, fields.as_object().cloned().unwrap());
        app.automation_input = true;
        let r = crate::dialogs::confirm(&mut app, synthetic);
        app.automation_input = false;
        assert!(written.borrow().is_empty(), "nothing is written: {:?}", written.borrow());
        assert!(r.is_err_and(|e| e.contains("file.save")));
    }

    #[test]
    fn huge_click_count_is_rejected() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        // #982: a huge count used to queue a press and a release per click before replying.
        for count in [json!(MAX_CLICKS + 1), json!(1_000_000_000u64), json!(u64::MAX)] {
            let r = call(&mut app, &ctx, "ui.click", json!({"x": 10, "y": 10, "count": count}));
            assert_eq!(r["ok"], false, "{r}");
            assert!(r["error"].as_str().unwrap().contains("`count` must be at most 256"), "{r}");
            assert!(app.synthetic.is_empty(), "a rejected click queues nothing");
        }
        // Single, double and the largest allowed clicks still queue a move plus a press and a release each.
        for (count, events) in [(None, 3), (Some(2), 5), (Some(MAX_CLICKS), 2 * MAX_CLICKS as usize + 1)] {
            let params = match count {
                Some(n) => json!({"x": 10, "y": 10, "count": n}),
                None => json!({"x": 10, "y": 10}),
            };
            let (req, _rx) = ControlRequest::new("ui.click", params);
            assert!(matches!(handle(&mut app, &ctx, &req), Outcome::AfterInput));
            assert_eq!(app.synthetic.len(), events);
            app.synthetic.clear();
        }
    }
}
