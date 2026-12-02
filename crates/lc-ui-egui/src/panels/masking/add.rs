//! Add to Mask: the mode row for the next shape (Add / Subtract / Intersect) and the one Add Shape
//! menu. The menu's rows come from the kind table (`lightcraft_develop::KINDS`) in three groups
//! (drawn, AI, ranges), each with its tool icon, People and Landscape as submenus; the layer bar's
//! "+" and "Mask ▾" menus show the same rows.

use std::ops::Range;

use egui::{Rect, Vec2, vec2};
use lightcraft_develop::{KINDS, MaskKind, MaskOp, MaskShape};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::icons::Icon;
use crate::mask_ui::{BrushMode, Tool};
use crate::panels::detail::mask_tools::tool_down;
use crate::panels::tool_tips::{StripTool, attach};
use crate::theme::Tokens;
use crate::widgets::{dropdown, register, segmented};

/// Where a shape chosen in the menu goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AddTo {
    /// A new mask made of it.
    NewMask,
    /// The chosen mask, combined by the op (a mask's first shape always adds).
    Mask(MaskOp),
}

impl AddTo {
    /// The op name the model download dialog continues with.
    fn op_name(self) -> &'static str {
        match self {
            AddTo::NewMask => "new",
            AddTo::Mask(MaskOp::Add) => "add",
            AddTo::Mask(MaskOp::Subtract) => "subtract",
            AddTo::Mask(MaskOp::Intersect) => "intersect",
        }
    }
}

/// The People menu's groups: index ranges into `li_seg::sam3::PARTS`, whose first entry, Whole
/// person, stands above them.
pub(crate) const PEOPLE_GROUPS: [(&str, Range<usize>); 3] = [("Face", 1..8), ("Body", 8..11), ("Clothing", 11..15)];

/// Kinds the menu offers: free-text Describe gave way to the People menu (old Describe masks still
/// render from their stored selection).
fn offered(kind: &MaskKind) -> bool {
    kind.id != "prompt"
}

/// A landscape class's name ("water" → "Water").
pub(crate) fn title(class: &str) -> String {
    let mut c = class.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The mode row (once the mask has a shape) and the Add Shape menu, under the chosen mask's
/// components. While a tool held on the chosen component would take what the block offers (the
/// brush, Pick Sky, Pick Object), the block is drawn dimmed, and stays clickable.
pub(super) fn block(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &lightcraft_develop::Mask) {
    let t = Tokens::get(ui.ctx());
    let held = [Tool::Brush, Tool::SkyPick, Tool::Object].into_iter().any(|tool| in_hand(app, Some(tool)));
    ui.scope(|ui| {
        if held {
            ui.multiply_opacity(0.4);
        }
        ui.label(egui::RichText::new(li_i18n::library::t("Add to Mask")).color(t.text_dim));
        if !m.components.is_empty() {
            let ops = [MaskOp::Add, MaskOp::Subtract, MaskOp::Intersect];
            let at = ops.iter().position(|op| *op == app.ui.mask.next_op);
            if let Some(i) = segmented(ui, "maskMode", &[("Add", "add"), ("Subtract", "subtract"), ("Intersect", "intersect")], at, 3) {
                app.ui.mask.next_op = ops[i];
            }
            ui.add_space(4.0);
        }
        let shape = dropdown(ui, "maskAddShape", li_i18n::library::t("Add Shape"), t.font(12.5), t.text_label);
        egui::Popup::menu(&shape).show(|ui| menu(app, ui, AddTo::Mask(app.ui.mask.next_op), "maskNew:"));
    });
}

/// The Add Shape menu's rows, each adding its kind `to` the chosen mask or a new one; rows are
/// registered as `{id_prefix}{kind}` (People's parts as `maskPeople:{phrase}`, Landscape's
/// classes as `maskLandscape:{class}`). True when a row was chosen.
pub(crate) fn menu(app: &mut LightcraftApp, ui: &mut egui::Ui, to: AddTo, id_prefix: &str) -> bool {
    ui.set_min_width(190.0);
    let chosen_kind = chosen_shape(app).map(|s| lightcraft_develop::kind_of(&s).id).filter(|_| to != AddTo::NewMask);
    let mut picked = false;
    let mut group = None;
    for kind in KINDS.iter().filter(|k| offered(k)) {
        if group.is_some_and(|g| g != kind.group) {
            ui.separator();
        }
        group = Some(kind.group);
        let id = format!("{id_prefix}{}", kind.id);
        picked |= match kind.id {
            "people" => submenu(app, ui, kind, &id, |app, ui| {
                let part = |app: &mut LightcraftApp, ui: &mut egui::Ui, (label, phrase): (&str, &str)| {
                    let chose = row(app, ui, &format!("maskPeople:{phrase}"), li_i18n::library::t(label), None, kind, false).clicked();
                    if chose {
                        add(app, ui.ctx(), kind, to, json!({"phrase": phrase}));
                    }
                    chose
                };
                let mut chose = part(app, ui, li_seg::sam3::PARTS[0]);
                for (heading, parts) in PEOPLE_GROUPS {
                    ui.separator();
                    ui.label(egui::RichText::new(li_i18n::library::t(heading)).small().color(Tokens::get(ui.ctx()).text_dim));
                    for p in &li_seg::sam3::PARTS[parts] {
                        chose |= part(app, ui, *p);
                    }
                }
                chose
            }),
            "landscape" => submenu(app, ui, kind, &id, |app, ui| {
                let mut chose = false;
                for class in li_seg::landscape::Part::ALL.map(|p| p.key()) {
                    if row(app, ui, &format!("maskLandscape:{class}"), li_i18n::library::t(&title(class)), None, kind, false).clicked() {
                        add(app, ui.ctx(), kind, to, json!({"class": class}));
                        chose = true;
                    }
                }
                chose
            }),
            _ => {
                let pick = picks(kind, chosen_kind);
                let label = match pick {
                    Some(Tool::SkyPick) => "Pick Sky",
                    Some(_) => "Pick Object",
                    None => kind.label,
                };
                let held = to != AddTo::NewMask && in_hand(app, pick.or_else(|| tool_of(kind)));
                let chose = row(app, ui, &id, li_i18n::library::t(label), StripTool::mask_kind(kind.id), kind, held).clicked();
                if chose {
                    add(app, ui.ctx(), kind, to, json!({}));
                }
                chose
            }
        };
    }
    if picked {
        ui.close();
    }
    picked
}

/// A submenu row (People, Landscape) with its icon; `body` returns whether one of its rows was
/// chosen, and so does this.
fn submenu(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    kind: &MaskKind,
    id: &str,
    body: impl FnOnce(&mut LightcraftApp, &mut egui::Ui) -> bool,
) -> bool {
    let label = li_i18n::library::t(kind.label);
    let r = ui.menu_button(li_commands::widgets::menu_row_label(ui, label), |ui| {
        ui.set_min_width(170.0);
        body(app, ui)
    });
    register(ui.ctx(), id, r.response.rect);
    gutter_icon(ui, &r.response, kind.icon);
    if let Some(note) = model_note(app, kind) {
        r.response.on_hover_text(note);
    }
    r.inner.unwrap_or(false)
}

/// One menu row: the app's menu row with the kind's icon in its gutter, its tip (`tool`) and,
/// for a model-made kind, the model's state; `held`: its tool is in hand, so it shows selected.
fn row(app: &LightcraftApp, ui: &mut egui::Ui, id: &str, label: &str, tool: Option<StripTool>, kind: &MaskKind, held: bool) -> egui::Response {
    let button = li_commands::widgets::menu_row_button(ui, label).selected(held);
    let r = li_commands::widgets::command_menu_item(ui, button, label, true, None, |_, _, _, _| {});
    register(ui.ctx(), id, r.rect);
    gutter_icon(ui, &r, kind.icon);
    if let Some(tool) = tool {
        attach(app.ui.settings.tool_tips, ui, &r, tool);
    }
    match model_note(app, kind) {
        Some(note) => r.on_hover_text(note),
        None => r,
    }
}

/// Paint tool icon `name` in a menu row's icon gutter (`li_commands::widgets::menu_row_label`).
fn gutter_icon(ui: &egui::Ui, r: &egui::Response, name: &str) {
    let w = ui.spacing().icon_width;
    let rect = Rect::from_center_size(r.rect.left_center() + vec2(ui.spacing().button_padding.x + w / 2.0, 0.0), Vec2::splat(w));
    crate::icons::paint_tool(ui, rect, name, Icon::Mask, ui.style().interact(r).fg_stroke.color, true);
}

/// The `li_seg` group of the model a kind needs (`None`: made without a model).
fn group_of(kind: &MaskKind) -> Option<li_seg::Group> {
    let key = kind.models.required.first()?;
    li_seg::Group::ALL.into_iter().find(|g| g.key() == *key)
}

/// A model-made kind's model state: its CPU estimate when installed, else what it needs.
fn model_note(app: &LightcraftApp, kind: &MaskKind) -> Option<String> {
    let group = group_of(kind)?;
    Some(match app.session.cpu_estimate(group) {
        Some(estimate) => estimate.label(),
        None => {
            let bytes = group.official().download_bytes() as f64;
            let size = if bytes >= 1e9 { format!("{:.2} GB", bytes / 1e9) } else { format!("{:.0} MB", bytes / 1e6) };
            li_i18n::library::t("Needs the {model} model ({size}, downloaded on first use)")
                .replace("{model}", li_i18n::library::t(group.label()))
                .replace("{size}", &size)
        }
    })
}

/// The chosen component's shape, on the active mask.
fn chosen_shape(app: &LightcraftApp) -> Option<MaskShape> {
    let (mid, k) = (app.session.active_mask?, app.ui.mask.chosen_component?);
    let d = app.session.develop_of(app.session.active()?)?;
    Some(d.masks.iter().find(|m| m.id == mid)?.components.get(k)?.shape.clone())
}

/// With a Sky or an Object chosen (`chosen`: its kind), that kind's row picks more of it: the tool
/// that does.
fn picks(kind: &MaskKind, chosen: Option<&str>) -> Option<Tool> {
    match (kind.id, chosen?) {
        ("sky", "sky") => Some(Tool::SkyPick),
        ("object", "object") => Some(Tool::Object),
        _ => None,
    }
}

/// Whether `tool` is in hand on the chosen component of the chosen mask: its row shows selected,
/// and choosing it again puts the tool down.
fn in_hand(app: &LightcraftApp, tool: Option<Tool>) -> bool {
    app.ui.mask.placing.as_ref().is_some_and(|p| {
        Some(p.tool) == tool && Some(p.mask) == app.session.active_mask && p.component.is_some() && p.component == app.ui.mask.chosen_component
    })
}

/// The tool a kind puts in hand once added (`None`: it is made at once).
fn tool_of(kind: &MaskKind) -> Option<Tool> {
    Some(match kind.id {
        "brush" => Tool::Brush,
        "linear" => Tool::Linear,
        "radial" => Tool::Radial,
        "object" => Tool::Object,
        "colorRange" => Tool::ColorPick,
        _ => return None,
    })
}

/// Add a shape of `kind` (`extra`: People's phrase, Landscape's class), or, for a Sky or Object
/// chosen, pick more of it. A missing model is offered for download first (the shape is made
/// after it, or without it on Not Now); a model too slow on this computer's CPU is refused with
/// its estimate.
fn add(app: &mut LightcraftApp, ctx: &egui::Context, kind: &MaskKind, to: AddTo, extra: Value) {
    if let Some(estimate) = group_of(kind).and_then(|g| app.session.cpu_estimate(g)).filter(|e| !e.allowed()) {
        app.toast_error(ctx, estimate.label());
        return;
    }
    let chosen = chosen_shape(app).map(|s| lightcraft_develop::kind_of(&s).id).filter(|_| to != AddTo::NewMask);
    let pick = picks(kind, chosen);
    // the held tool's row again puts it down, and a gradient never drawn goes with it
    if to != AddTo::NewMask && in_hand(app, pick.or_else(|| tool_of(kind))) {
        tool_down(app, ctx);
        return;
    }
    if app.ui.mask.placing.is_some() {
        // another row puts the tool in hand down; a mask New Mask made stays for this shape
        let fresh = app.ui.mask.fresh_mask.take();
        tool_down(app, ctx);
        app.ui.mask.fresh_mask = fresh;
    }
    if let (Some(tool), Some(mask), Some(k)) = (pick, app.session.active_mask, app.ui.mask.chosen_component) {
        if tool == Tool::Object && !object_ready(app, ctx) {
            return;
        }
        super::hold(app, tool, mask, k);
        return;
    }
    if app.model_gate(kind.id, to.op_name()) {
        return;
    }
    if kind.id == "object" {
        super::start_object(app, ctx, to.op_name());
        return;
    }
    let drawn = matches!(kind.id, "linear" | "radial");
    if drawn {
        let _ = app.run("develop.beginInteraction", json!({"label": "Draw Mask", "mask": app.session.active_mask}));
    }
    let mut p = extra;
    p["kind"] = json!(kind.id);
    let r = match to {
        AddTo::NewMask => app.run("mask.add", p),
        AddTo::Mask(op) => {
            p["op"] = json!(op);
            app.run("mask.addComponent", p)
        }
    };
    let r = match r {
        Ok(r) => r,
        Err(e) => {
            if drawn {
                let _ = app.session.end_interaction();
            }
            app.toast_error(ctx, e);
            return;
        }
    };
    if r["empty"] == true {
        crate::panels::ai_status::say(app, ctx, li_i18n::library::t("No sky found in this photo."), 6.0);
        return;
    }
    let Some((mask, k)) = super::last_component(app) else { return };
    app.ui.mask.fresh_mask = None;
    app.ui.mask.chosen_component = Some(k);
    let Some(tool) = tool_of(kind) else { return };
    match tool {
        Tool::Brush => app.ui.mask.brush_mode = if to == AddTo::Mask(MaskOp::Subtract) { BrushMode::Subtract } else { BrushMode::Add },
        Tool::Linear | Tool::Radial => app.ui.pending_mask_shape = Some((mask, k)),
        Tool::ColorPick => app.toast(ctx, li_i18n::library::t("Click the photo to pick a colour · ⇧-click adds more")),
        _ => {}
    }
    super::hold(app, tool, mask, k);
}

/// Before Pick Object: the Object model is offered when it is missing, else the photo is
/// analyzed meanwhile so the first pick is quick. False when Pick Object cannot start.
fn object_ready(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    if let Some(spec) = app.missing_model("object") {
        app.offer_model_download(spec.id, None);
        return false;
    }
    if let Err(e) = app.run("segment.prepare", json!({})) {
        app.ai_error(ctx, e, None);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The People menu's groups hold every part after Whole person, in the table's order, once.
    #[test]
    fn people_groups_cover_the_parts() {
        let covered: Vec<usize> = PEOPLE_GROUPS.iter().flat_map(|(_, parts)| parts.clone()).collect();
        assert_eq!(covered, (1..li_seg::sam3::PARTS.len()).collect::<Vec<_>>());
    }
}
