//! Add to Mask: the mode row for the next shape (Add / Subtract / Intersect) and the one Add Shape
//! menu. The menu's rows come from the kind table (`lightcraft_develop::KINDS`) in three groups
//! (drawn, AI, ranges), each with its tool icon, People as a submenu and Landscape as the submenu
//! of what its find found; the layer bar's "+" and "Mask ▾" menus show the same rows.

use std::ops::Range;

use egui::containers::menu::{MenuState, SubMenu, SubMenuButton};
use egui::{Rect, Vec2, vec2};
use li_seg::landscape::{Class, Offer};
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
    /// The `AddTo` an op name stands for (new|add|subtract|intersect).
    pub(crate) fn named(op: &str) -> Result<AddTo, String> {
        if op == "new" {
            return Ok(AddTo::NewMask);
        }
        serde_json::from_value(json!(op)).map(AddTo::Mask).map_err(|e| e.to_string())
    }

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
        // a find Continue started in the model dialog: its offers open here, for where it was asked
        if app.ui.mask.landscape.as_ref().is_some_and(|f| f.seen.is_none() && f.offers.as_ref().is_some_and(|o| !o.is_empty())) {
            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&shape));
        }
        egui::Popup::menu(&shape).show(|ui| menu(app, ui, AddTo::Mask(app.ui.mask.next_op), "maskNew:"));
    });
}

/// The Add Shape menu's rows, each adding its kind `to` the chosen mask or a new one; rows are
/// registered as `{id_prefix}{kind}` (People's parts as `maskPeople:{phrase}`, what Landscape
/// found as `maskLandscape:{class}`). True when a row was chosen.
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
            "landscape" => landscape(app, ui, kind, &id, to),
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

/// The Landscape row: pressed, it finds what the photo holds, with a spinner on the row while the
/// model runs, then opens the submenu of only what was found, each with its share of the frame.
/// Nothing found opens nothing ([`LightcraftApp::landscape_poll`] says so). True when a class was
/// chosen.
fn landscape(app: &mut LightcraftApp, ui: &mut egui::Ui, kind: &MaskKind, id: &str, to: AddTo) -> bool {
    let ctx = ui.ctx().clone();
    let pass = ctx.cumulative_pass_nr();
    let find = app.ui.mask.landscape.as_mut().filter(|f| Some(f.photo) == app.session.active());
    let finding = find.as_ref().is_some_and(|f| f.offers.is_none());
    let offers = find.and_then(|f| {
        f.seen = Some(pass);
        f.offers.clone().filter(|o| !o.is_empty()).map(|o| (o, std::mem::take(&mut f.open), f.to))
    });
    let label = li_i18n::library::t(kind.label);
    let button = li_commands::widgets::menu_row_button(ui, label).right_text(if finding { "" } else { SubMenuButton::RIGHT_ARROW });
    let r = li_commands::widgets::command_menu_item(ui, button, label, true, None, |_, _, _, _| {});
    register(&ctx, id, r.rect);
    gutter_icon(ui, &r, kind.icon);
    tip(app, ui, &r, kind);
    if finding {
        let w = ui.spacing().icon_width;
        let at = r.rect.right_center() - vec2(ui.spacing().button_padding.x + w / 2.0, 0.0);
        egui::Spinner::new().paint_at(ui, Rect::from_center_size(at, Vec2::splat(w)));
    }
    let r = match model_note(app, kind) {
        Some(note) => r.on_hover_text(note),
        None => r,
    };
    // egui keeps a menu open while one of its submenus is: the submenu is marked open for the
    // press (the menu stays for the spinner) and when the offers first show
    let sub = SubMenu::id_from_widget_id(r.id);
    let open_sub = |ui: &egui::Ui| {
        MenuState::mark_shown(ui.ctx(), sub);
        MenuState::from_ui(ui, |s, _| s.open_item = Some(sub));
    };
    // (the class goes where Landscape was chosen: this menu's, or the one before a download)
    let Some((offers, open, to)) = offers else {
        if r.clicked() && !finding && press_landscape(app, &ctx, kind, to, pass) {
            open_sub(ui);
        }
        return false;
    };
    if open {
        open_sub(ui);
    }
    let shown = SubMenu::new().show(ui, &r, |ui| {
        ui.set_min_width(170.0);
        let mut chose = false;
        for Offer { class, share } in offers {
            let (made, params) = match class {
                Class::Sky => (lightcraft_develop::mask_kind::kind("sky"), json!({})),
                Class::Part(part) => (Some(kind), json!({"class": part.key()})),
            };
            let Some(made) = made else { continue };
            let label = li_i18n::library::t(class_label(class));
            let button = li_commands::widgets::menu_row_button(ui, label).shortcut_text(format!("{} %", ((share * 100.0).round() as u32).max(1)));
            let r = li_commands::widgets::command_menu_item(ui, button, label, true, None, |_, _, _, _| {});
            register(ui.ctx(), format!("maskLandscape:{}", class.key()), r.rect);
            gutter_icon(ui, &r, made.icon);
            if r.clicked() {
                app.ui.mask.landscape = None;
                make(app, ui.ctx(), made, to, params);
                chose = true;
            }
        }
        chose
    });
    // (a menu opened this frame shows its submenu from the next one)
    if open
        && shown.is_none()
        && let Some(f) = app.ui.mask.landscape.as_mut()
    {
        f.open = true;
    }
    shown.is_some_and(|s| s.inner)
}

/// What the menus call a class Landscape offers ("Sky", "Water").
pub(crate) fn class_label(class: Class) -> &'static str {
    match class {
        Class::Sky => "Sky",
        Class::Part(part) => part.label(),
    }
}

/// The Landscape row of a menu adding `to` pressed (`pass`: the frame's): the model offered when
/// it is missing, refused when it is too slow on this CPU, else the find starts. True when it
/// started.
fn press_landscape(app: &mut LightcraftApp, ctx: &egui::Context, kind: &MaskKind, to: AddTo, pass: u64) -> bool {
    if let Some(estimate) = group_of(kind).and_then(|g| app.session.cpu_estimate(g)).filter(|e| !e.allowed()) {
        app.toast_error(ctx, estimate.label());
        return false;
    }
    put_held_down(app, ctx);
    if app.model_gate(kind.id, to.op_name()) {
        return false;
    }
    match app.find_landscape(to, Some(pass)) {
        Ok(()) => true,
        Err(e) => {
            app.toast_error(ctx, e);
            false
        }
    }
}

/// A submenu row (People) with its icon; `body` returns whether one of its rows was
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
    tip(app, ui, &r.response, kind);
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

/// The tip of a submenu row's kind (People, Landscape).
fn tip(app: &LightcraftApp, ui: &egui::Ui, r: &egui::Response, kind: &MaskKind) {
    if let Some(tool) = StripTool::mask_kind(kind.id) {
        attach(app.ui.settings.tool_tips, ui, r, tool);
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

/// A model-made kind's model state: what it needs while its model is missing, else its CPU
/// estimate.
fn model_note(app: &LightcraftApp, kind: &MaskKind) -> Option<String> {
    crate::panels::ai_status::model_tip(app, kind.id).or_else(|| Some(app.session.cpu_estimate(group_of(kind)?)?.label()))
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

/// Whether `tool` is in hand on the chosen component of the chosen mask, or on the mask itself (the
/// brush before it paints): its row shows selected, and choosing it again puts the tool down.
fn in_hand(app: &LightcraftApp, tool: Option<Tool>) -> bool {
    app.ui.mask.placing.as_ref().is_some_and(|p| {
        Some(p.tool) == tool && Some(p.mask) == app.session.active_mask && (p.component.is_none() || p.component == app.ui.mask.chosen_component)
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

/// Add a shape of `kind` (`extra`: People's phrase), or, for a Sky or Object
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
    put_held_down(app, ctx);
    if let (Some(tool), Some(mask), Some(k)) = (pick, app.session.active_mask, app.ui.mask.chosen_component) {
        if tool == Tool::Object && !object_ready(app, ctx) {
            return;
        }
        super::hold(app, tool, mask, k);
        return;
    }
    let phrase = extra["phrase"].as_str().unwrap_or_default();
    if app.model_gate(kind.id, to.op_name()) {
        // the People part chosen is found once the model is there
        if let Some(crate::state::Dialog::ModelDownload { part, .. }) = &mut app.ui.dialog {
            *part = (kind.id == "people").then(|| phrase.to_string());
        }
        return;
    }
    if kind.id == "people" {
        let (mask, op) = match to {
            AddTo::NewMask => (None, MaskOp::Add),
            AddTo::Mask(op) => (app.session.active_mask, op),
        };
        if let Err(e) = super::people::part(app, phrase, mask, op) {
            app.toast_error(ctx, e);
        }
        return;
    }
    if kind.id == "object" {
        super::start_object(app, ctx, to.op_name());
        return;
    }
    make(app, ctx, kind, to, extra);
}

/// Another row puts the tool in hand down; a mask New Mask made stays for the row's shape.
fn put_held_down(app: &mut LightcraftApp, ctx: &egui::Context) {
    if app.ui.mask.placing.is_some() {
        let fresh = app.ui.mask.fresh_mask.take();
        tool_down(app, ctx);
        app.ui.mask.fresh_mask = fresh;
    }
}

/// Make a shape of `kind` (`extra`: its parameters) `to` the chosen mask or a new one, choose it,
/// and put its tool in hand. The brush adds no shape until it paints: its strokes make the brush
/// shape of the mode's op, as K's do, and on Intersect, which no brush mode paints, Add's strokes
/// make and paint an Intersect brush.
fn make(app: &mut LightcraftApp, ctx: &egui::Context, kind: &MaskKind, to: AddTo, extra: Value) {
    if kind.id == "brush" {
        let held = match (to, app.session.active_mask) {
            (AddTo::NewMask, _) => crate::panels::detail::mask_tools::new_mask_with(app, Tool::Brush).map(drop),
            (AddTo::Mask(_), Some(mask)) => {
                crate::mask_ui::take_tool(app, Tool::Brush, mask, None);
                Ok(())
            }
            (AddTo::Mask(_), None) => Ok(()),
        };
        if let Err(e) = held {
            app.toast_error(ctx, e);
            return;
        }
        // a mask's first shape always adds
        let subtracts = to == AddTo::Mask(MaskOp::Subtract) && super::last_component(app).is_some();
        app.ui.mask.brush_mode = if subtracts { BrushMode::Subtract } else { BrushMode::Add };
        if let Some(p) = app.ui.mask.placing.as_mut() {
            p.intersect = to == AddTo::Mask(MaskOp::Intersect);
        }
        return;
    }
    let drawn = matches!(kind.id, "linear" | "radial");
    if drawn {
        let _ = app.run("develop.beginInteraction", json!({"label": "Draw Mask", "mask": app.session.active_mask}));
    }
    let mut p = extra;
    p["kind"] = json!(kind.id);
    let r = match app.add_by_op(p, to.op_name()) {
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
    // a gradient is placed only once drawn: Esc before that takes a New Mask's mask back too
    if !drawn {
        app.ui.mask.fresh_mask = None;
    }
    app.ui.mask.chosen_component = Some(k);
    let Some(tool) = tool_of(kind) else { return };
    match tool {
        Tool::Brush => app.ui.mask.brush_mode = BrushMode::Add,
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
