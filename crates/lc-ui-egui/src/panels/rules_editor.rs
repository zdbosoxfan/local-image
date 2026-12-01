//! The smart-album rule editor: match all / any / none of a list of rules (field, operator,
//! value), with nested groups. Field and operator lists come from `lightcraft_catalog::rules`.

use egui::RichText;
use lightcraft_catalog::rules::{FIELDS, Kind, field_kind, ops_for_field};
use lightcraft_catalog::{Match, Rule, RuleSet};
use serde_json::{Value, json};

use crate::theme::Tokens;
use crate::widgets::register;

/// A sensible starting value for `field` / `op`.
pub fn default_value(field: &str, op: &str) -> Value {
    match (field_kind(field), op) {
        (_, "anyOf" | "allOf") if field == "person" => json!([]),
        (_, "isEmpty" | "isNotEmpty") => Value::Null,
        (Some(Kind::Date), "inLast" | "notInLast") => json!({"n": 30, "unit": "days"}),
        (Some(Kind::Date), "between") => json!(["", ""]),
        (Some(Kind::Number), "between") => json!([0, 0]),
        (Some(Kind::Number), _) => json!(if field == "rating" { 3 } else { 0 }),
        (Some(Kind::Choice(c)), _) => json!(c.first().copied().unwrap_or("")),
        (Some(Kind::Bool), _) => json!(true),
        _ => json!(""),
    }
}

/// A new rule (Rating ≥ 3).
pub fn new_rule() -> Rule {
    Rule::Field { field: "rating".into(), op: "gte".into(), value: json!(3) }
}

fn match_combo(ui: &mut egui::Ui, salt: &str, m: &mut Match) {
    let label = |m: Match| {
        li_i18n::library::t(match m {
            Match::All => "all",
            Match::Any => "any",
            Match::None => "none",
        })
    };
    egui::ComboBox::from_id_salt(format!("{salt}-match")).width(64.0).selected_text(label(*m)).show_ui(ui, |ui| {
        for x in [Match::All, Match::Any, Match::None] {
            ui.selectable_value(m, x, label(x));
        }
    });
}

fn text_value(ui: &mut egui::Ui, v: &mut Value, width: f32, hint: &str, salt: &str) {
    let mut s = match &*v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let r = ui.add(egui::TextEdit::singleline(&mut s).hint_text(hint).desired_width(width));
    register(ui.ctx(), format!("field:{salt}"), r.rect);
    if r.changed() {
        *v = json!(s);
    }
}

fn number_value(ui: &mut egui::Ui, v: &mut Value, field: &str) {
    let mut n = v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0);
    let (lo, hi, speed) = match field {
        "rating" => (0.0, 5.0, 0.05),
        "iso" => (0.0, 409_600.0, 10.0),
        "aperture" => (0.0, 64.0, 0.05),
        _ => (0.0, 100_000.0, 0.5),
    };
    let whole = matches!(field, "rating" | "iso" | "album");
    let dv = egui::DragValue::new(&mut n).range(lo..=hi).speed(speed);
    let dv = if whole { dv.fixed_decimals(0) } else { dv.max_decimals(2) };
    if ui.add(dv).changed() {
        *v = if whole { json!(n.round() as i64) } else { json!(n) };
    }
}

/// The value editor for one rule.
fn person_picker(ui: &mut egui::Ui, op: &str, v: &mut Value, salt: &str, people: &[(u64, String)]) {
    let multiple = v.is_array() || matches!(op, "anyOf" | "allOf");
    let mut ids: Vec<_> = if let Some(a) = v.as_array() { a.iter().filter_map(Value::as_u64).collect() } else { v.as_u64().into_iter().collect() };
    let names: Vec<_> = ids
        .iter()
        .map(|id| people.iter().find(|p| p.0 == *id).map(|p| p.1.clone()).unwrap_or_else(|| li_i18n::tr_format!("Unnamed person {id}", id = id)))
        .collect();
    let label = if names.is_empty() { li_i18n::library::t("Choose people…").to_string() } else { names.join(", ") };
    let t = Tokens::get(ui.ctx());
    let r = crate::widgets::dropdown(ui, &format!("rule-person-{salt}"), &label, t.font(12.5), t.text);
    register(ui.ctx(), format!("rulePerson:{salt}"), r.rect);
    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        let missing: Vec<_> = ids
            .iter()
            .filter(|id| !people.iter().any(|p| p.0 == **id))
            .map(|id| (*id, li_i18n::tr_format!("Unnamed person {id}", id = id)))
            .collect();
        for (id, name) in people.iter().chain(&missing) {
            if multiple {
                let mut selected = ids.contains(id);
                let r = ui.checkbox(&mut selected, name);
                register(ui.ctx(), format!("rulePerson:{salt}:{id}"), r.rect);
                if r.changed() {
                    if selected {
                        ids.push(*id);
                    } else {
                        ids.retain(|p| p != id);
                    }
                    *v = json!(ids);
                }
            } else {
                let r = ui.selectable_label(ids.contains(id), name);
                register(ui.ctx(), format!("rulePerson:{salt}:{id}"), r.rect);
                if r.clicked() {
                    *v = json!(id);
                    ui.close();
                }
            }
        }
    });
}

fn value_editor(ui: &mut egui::Ui, field: &str, op: &str, v: &mut Value, salt: &str, people: &[(u64, String)]) {
    if field == "person" && (v.is_number() || v.is_array() || matches!(op, "anyOf" | "allOf")) {
        person_picker(ui, op, v, salt, people);
        return;
    }
    match (field_kind(field), op) {
        (_, "isEmpty" | "isNotEmpty") => {}
        (Some(Kind::Date), "inLast" | "notInLast") => {
            if !v.is_object() {
                *v = default_value(field, op);
            }
            let mut n = v["n"].as_f64().unwrap_or(30.0);
            if ui.add(egui::DragValue::new(&mut n).range(1.0..=10_000.0).speed(0.2).fixed_decimals(0)).changed() {
                v["n"] = json!(n.round());
            }
            let unit = v["unit"].as_str().unwrap_or("days").to_string();
            egui::ComboBox::from_id_salt(format!("{salt}-unit")).width(70.0).selected_text(li_i18n::library::t(&unit)).show_ui(ui, |ui| {
                for u in ["hours", "days", "weeks", "months", "years"] {
                    if ui.selectable_label(unit == u, li_i18n::library::t(u)).clicked() {
                        v["unit"] = json!(u);
                    }
                }
            });
        }
        (Some(k), "between") => {
            if v.as_array().is_none_or(|a| a.len() != 2) {
                *v = default_value(field, op);
            }
            let Value::Array(a) = v else { return };
            if k == Kind::Number {
                number_value(ui, &mut a[0], field);
                ui.label(li_i18n::library::t("and"));
                number_value(ui, &mut a[1], field);
            } else {
                text_value(ui, &mut a[0], 86.0, "2026-01-01", &format!("{salt}-a"));
                ui.label(li_i18n::library::t("and"));
                text_value(ui, &mut a[1], 86.0, "2026-12", &format!("{salt}-b"));
            }
        }
        (Some(Kind::Number), _) => number_value(ui, v, field),
        (Some(Kind::Choice(c)), _) => {
            let cur = v.as_str().unwrap_or("").to_string();
            egui::ComboBox::from_id_salt(format!("{salt}-choice")).width(90.0).selected_text(&cur).show_ui(ui, |ui| {
                for x in c.iter() {
                    if ui.selectable_label(cur == *x, *x).clicked() {
                        *v = json!(x);
                    }
                }
            });
        }
        (Some(Kind::Bool), _) => {
            let mut b = v.as_bool().unwrap_or(true);
            egui::ComboBox::from_id_salt(format!("{salt}-bool"))
                .width(60.0)
                .selected_text(li_i18n::library::t(if b { "true" } else { "false" }))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut b, true, li_i18n::library::t("true"));
                    ui.selectable_value(&mut b, false, li_i18n::library::t("false"));
                });
            *v = json!(b);
        }
        (Some(Kind::Date), _) => text_value(ui, v, 120.0, "2026-04 or 2026-04-12", salt),
        _ => {
            text_value(ui, v, 140.0, "", salt);
            if field == "person" && matches!(op, "is" | "isNot") && !people.is_empty() {
                person_picker(ui, op, v, salt, people);
            }
        }
    }
}

/// Edit `rs` in place; `salt` keeps widget ids apart between groups.
pub fn edit(ui: &mut egui::Ui, rs: &mut RuleSet, salt: &str, depth: usize, people: &[(u64, String)]) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(RichText::new(li_i18n::library::t("Match")).color(t.text_label));
        match_combo(ui, salt, &mut rs.mode);
        ui.label(RichText::new(li_i18n::library::t("of the following rules:")).color(t.text_label));
    });
    let mut remove = None;
    let mut insert: Option<(usize, Rule)> = None;
    for (i, rule) in rs.rules.iter_mut().enumerate() {
        let rsalt = format!("{salt}-{i}");
        match rule {
            Rule::Group { group } => {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.small_button("−").on_hover_text(li_i18n::library::t("Remove this group")).clicked() {
                            remove = Some(i);
                        }
                        ui.vertical(|ui| edit(ui, group, &rsalt, depth + 1, people));
                    });
                });
            }
            Rule::Field { field, op, value } => {
                ui.horizontal(|ui| {
                    let label = FIELDS.iter().find(|f| f.0 == field.as_str()).map_or(field.as_str(), |f| li_i18n::library::t(f.1)).to_string();
                    egui::ComboBox::from_id_salt(format!("{rsalt}-field")).width(150.0).height(400.0).selected_text(label).show_ui(ui, |ui| {
                        for (id, l, _) in FIELDS {
                            if ui.selectable_label(field == id, li_i18n::library::t(l)).clicked() && field != id {
                                *field = id.to_string();
                                if !ops_for_field(field).iter().any(|o| o.0 == op.as_str()) {
                                    *op = ops_for_field(field)[0].0.to_string();
                                }
                                *value = default_value(field, op);
                            }
                        }
                    });
                    let op_label = ops_for_field(field).iter().find(|o| o.0 == op.as_str()).map_or(op.as_str(), |o| o.1).to_string();
                    egui::ComboBox::from_id_salt(format!("{rsalt}-op")).width(110.0).selected_text(li_i18n::library::t(&op_label)).show_ui(
                        ui,
                        |ui| {
                            for (id, l) in ops_for_field(field) {
                                if ui.selectable_label(op == id, li_i18n::library::t(l)).clicked() && op != id {
                                    let was_special =
                                        matches!(op.as_str(), "between" | "inLast" | "notInLast" | "isEmpty" | "isNotEmpty" | "anyOf" | "allOf");
                                    *op = id.to_string();
                                    if field == "person" && matches!(*id, "anyOf" | "allOf") {
                                        *value = if value.is_array() { value.clone() } else { json!(value.as_u64().into_iter().collect::<Vec<_>>()) };
                                    } else if (field == "person" && !matches!(*id, "is" | "isNot") && (value.is_array() || value.is_number()))
                                        || was_special
                                        || matches!(*id, "between" | "inLast" | "notInLast" | "isEmpty" | "isNotEmpty" | "anyOf" | "allOf")
                                    {
                                        *value = default_value(field, op);
                                    }
                                }
                            }
                        },
                    );
                    value_editor(ui, field, op, value, &rsalt, people);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let add = ui.small_button("+").on_hover_text(li_i18n::library::t("Add a rule (⌥-click: a group)"));
                        register(ui.ctx(), format!("button:ruleAdd-{rsalt}"), add.rect);
                        if add.clicked() {
                            let group = ui.input(|i| i.modifiers.alt) && depth < 3;
                            insert = Some((
                                i + 1,
                                if group { Rule::Group { group: RuleSet { mode: Match::Any, rules: vec![new_rule()] } } } else { new_rule() },
                            ));
                        }
                        let del = ui.small_button("−").on_hover_text(li_i18n::library::t("Remove this rule"));
                        register(ui.ctx(), format!("button:ruleRemove-{rsalt}"), del.rect);
                        if del.clicked() {
                            remove = Some(i);
                        }
                    });
                });
            }
        }
    }
    if let Some(i) = remove {
        rs.rules.remove(i);
    }
    if let Some((i, r)) = insert {
        rs.rules.insert(i.min(rs.rules.len()), r);
    }
    if rs.rules.is_empty() || depth == 0 {
        ui.horizontal(|ui| {
            let add = ui.small_button(li_i18n::library::t("+ Rule"));
            register(ui.ctx(), format!("button:ruleAddEnd-{salt}"), add.rect);
            if add.clicked() {
                rs.rules.push(new_rule());
            }
            if depth < 3 && ui.small_button(li_i18n::library::t("+ Group")).clicked() {
                rs.rules.push(Rule::Group { group: RuleSet { mode: Match::Any, rules: vec![new_rule()] } });
            }
        });
    }
}

/// The durable people known by this library, as readable choices for the rule editor.
pub fn people_choices(app: &crate::LightcraftApp) -> Vec<(u64, String)> {
    app.session
        .smart
        .people
        .data
        .people
        .iter()
        .filter(|p| !p.ignored)
        .map(|p| (p.id, if p.name.is_empty() { li_i18n::tr_format!("Unnamed person {id}", id = p.id) } else { p.name.clone() }))
        .collect()
}

#[cfg(test)]
#[test]
fn ds2_person_picker_can_remove_selected_missing_identity() {
    let mut view = crate::headless::HeadlessView::new();
    let mut value = json!([1, 99]);
    let size = egui::vec2(500., 400.);
    let mut render = |view: &mut crate::headless::HeadlessView, events| {
        view.run(crate::headless::HeadlessView::raw_input(size, 1., 0., events), |ui| {
            person_picker(ui, "anyOf", &mut value, "ds2", &[(1, "Jane".into())])
        });
        crate::widgets::take_registry(&view.ctx)
    };
    let widgets = render(&mut view, vec![]);
    let at = widgets.iter().find(|(id, _)| id == "rulePerson:ds2").unwrap().1.center();
    for pressed in [true, false] {
        render(
            &mut view,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
            ],
        );
    }
    let widgets = render(&mut view, vec![]);
    let at = widgets.iter().find(|(id, _)| id == "rulePerson:ds2:99").unwrap().1.center();
    for pressed in [true, false] {
        render(
            &mut view,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
            ],
        );
    }
    assert_eq!(value, json!([1]));
}
