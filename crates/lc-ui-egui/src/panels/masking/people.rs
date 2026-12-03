//! The person a People part is of, picked as Greycard picks it (`crates/greycard-ui/src/panel/
//! parts.rs` and `parts_all.rs`, GPL-3.0-or-later): a part chosen on a photo of two or more people
//! waits for a click on one of them, or All people; on a photo of one it is theirs and of no one
//! everyone's, made at once. Person › Change… picks again; a shape pasted or synced onto a photo
//! where its person is not settled asks the same way, and the person picked there is offered for
//! the other photos the shape went to.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{MaskOp, MaskShape};
use lightcraft_engine::quickseg::{Face, PeopleAsk};
use serde_json::json;

use crate::LightcraftApp;
use crate::mask_ui::{self, Choosing, PersonFor, Tool, UseOnAll};

/// What the status line says while a person is to be picked.
pub(crate) fn words(ask: &PeopleAsk) -> &'static str {
    li_i18n::library::t(if ask.someone_else {
        "This mask was made for someone else: click a person to use it for them, or All people"
    } else {
        "Click the person, or All people"
    })
}

/// A part of `phrase` chosen from the People menu (or after its model's download), into mask
/// `mask` by `op` (`None`: a new mask): the people on the photo are found first, at once when
/// known, else in the background.
pub(crate) fn part(app: &mut LightcraftApp, phrase: &str, mask: Option<u32>, op: MaskOp) -> Result<(), String> {
    find(app, PersonFor::Part { phrase: phrase.to_string(), mask, op })
}

/// Person › Change…: People component `comp` of mask `mask` takes the person picked next; when its
/// person is not settled on this photo, its own ask is shown at once.
pub(crate) fn change(app: &mut LightcraftApp, ctx: &egui::Context, mask: u32, comp: usize) {
    let Some(photo) = app.session.active() else { return };
    let of = PersonFor::Component { mask, comp };
    match app.session.people_asks(photo).into_iter().find(|(m, c, _)| (*m, *c) == (mask, comp)) {
        Some((_, _, ask)) => {
            let ask = ask.clone();
            arm(app, Choosing { photo, of, ask: Some(ask) });
        }
        None => {
            if let Err(e) = find(app, of) {
                app.toast_error(ctx, e);
            }
        }
    }
}

/// A run on the active photo left component `comp` of mask `mask` asking which person it is of:
/// in the Masking panel with nothing in hand the people are outlined to pick from, else the status
/// line says so.
pub(crate) fn asked(app: &mut LightcraftApp, ctx: &egui::Context, mask: u32, comp: usize, ask: PeopleAsk) {
    let Some(photo) = app.session.active() else { return };
    if app.ui.right == crate::state::RightPanel::Masking && app.ui.mask.placing.is_none() {
        arm(app, Choosing { photo, of: PersonFor::Component { mask, comp }, ask: Some(ask) });
    } else {
        crate::panels::ai_status::say(app, ctx, words(&ask), 6.0);
    }
}

fn find(app: &mut LightcraftApp, of: PersonFor) -> Result<(), String> {
    let photo = app.session.active().ok_or("no active photo")?;
    app.ui.mask.choosing = Some(Choosing { photo, of, ask: None });
    let faces = app.run("mask.people.find", json!({})).and_then(|r| {
        if r["pending"] == true {
            return Ok(None);
        }
        serde_json::from_value::<Vec<Face>>(r["faces"].clone()).map(Some).map_err(|e| e.to_string())
    });
    match faces {
        Ok(Some(faces)) => found(app, faces),
        Ok(None) => Ok(()),
        Err(e) => {
            app.ui.mask.choosing = None;
            Err(e)
        }
    }
}

/// Each frame: a person waited for on a photo no longer shown is let go, with the New Mask made
/// for it; the people a find in the
/// background reported go to the part waiting on them; and a find that ended without them (it
/// failed, was stopped, or the photo changed meanwhile) lets its part go. A find that ended with
/// its result not yet taken (a slider drag holds results back) is still waited for.
pub(crate) fn polled(app: &mut LightcraftApp, ctx: &egui::Context, people: Vec<(PhotoId, Vec<Face>)>) {
    let active = app.session.active();
    if let Some(c) = app.ui.mask.choosing.take_if(|c| Some(c.photo) != active) {
        if app.ui.mask.placing.as_ref().is_some_and(|p| p.tool == Tool::Person) {
            mask_ui::put_down(app);
        }
        // the mask made for the pick goes, with its History step, from the photo it was made on
        if let Some(id) = app.ui.mask.fresh_mask.take() {
            let _ = app.run("mask.discardFresh", json!({"id": id, "photo": c.photo}));
        }
    }
    for (photo, faces) in people {
        if app.ui.mask.choosing.as_ref().is_some_and(|c| c.photo == photo && c.ask.is_none())
            && let Err(e) = found(app, faces)
        {
            app.toast_error(ctx, e);
        }
    }
    let finding = |photo| app.session.enhance.jobs().iter().any(|j| j.photo == photo && j.kind == lightcraft_engine::enhance::JobKind::Masks);
    if app.ui.mask.choosing.as_ref().is_some_and(|c| c.ask.is_none() && !finding(c.photo)) {
        app.ui.mask.choosing = None;
    }
}

/// The people on the photo, for the part waiting on them: with none or one a new part is made at
/// once (theirs, or everyone's); otherwise the people are outlined to pick from, the one a
/// component is of now as the guess.
fn found(app: &mut LightcraftApp, faces: Vec<Face>) -> Result<(), String> {
    let Some(mut c) = app.ui.mask.choosing.take() else { return Ok(()) };
    match &mut c.of {
        PersonFor::Part { .. } if faces.len() < 2 => return make(app, &c, faces.first().map(|f| f.at)),
        PersonFor::Part { mask: mask @ None, op, .. } => {
            // the part's new mask waits for the pick, and Esc takes it back
            app.run("mask.add", json!({"kind": "empty"}))?;
            *mask = app.session.active_mask;
            *op = MaskOp::Add;
            app.ui.mask.fresh_mask = *mask;
        }
        _ => {}
    }
    let guess = match &c.of {
        PersonFor::Component { mask, comp } => picked_at(app, *mask, *comp).and_then(|at| faces.iter().position(|f| holds(f, at))),
        PersonFor::Part { .. } => None,
    };
    c.ask = Some(PeopleAsk { faces, guess, someone_else: false });
    arm(app, c);
    Ok(())
}

/// Where the person of People component `comp` of mask `mask` was clicked, when one was picked.
fn picked_at(app: &LightcraftApp, mask: u32, comp: usize) -> Option<[f64; 2]> {
    let d = app.session.develop_of(app.session.active()?)?;
    match &d.masks.iter().find(|m| m.id == mask)?.components.get(comp)?.shape {
        MaskShape::People { pick: Some(pick), .. } => Some([pick.at.x, pick.at.y]),
        _ => None,
    }
}

/// Whether face `f`'s box holds the point `at` (normalized).
pub(crate) fn holds(f: &Face, at: [f64; 2]) -> bool {
    let [x0, y0, x1, y1] = f.bounds;
    (x0..=x1).contains(&at[0]) && (y0..=y1).contains(&at[1])
}

/// The people outlined on the photo, with the pick in hand on the mask it goes into.
fn arm(app: &mut LightcraftApp, c: Choosing) {
    let (mask, comp) = match c.of {
        PersonFor::Part { mask, .. } => (mask, None),
        PersonFor::Component { mask, comp } => (Some(mask), Some(comp)),
    };
    let Some(mask) = mask else { return };
    mask_ui::put_down(app);
    mask_ui::take_tool(app, Tool::Person, mask, comp);
    app.ui.mask.choosing = Some(c);
}

/// A click on the photo while a person is to be picked: `at` is the person (a face's centre, or
/// where a body was clicked), `None` everyone. Refused with the reason in the status line when no
/// one is there, and the pick stays in hand.
pub(crate) fn pick(app: &mut LightcraftApp, ctx: &egui::Context, at: Option<[f64; 2]>) {
    let Some(c) = app.ui.mask.choosing.clone() else { return };
    match make(app, &c, at) {
        Ok(()) => {
            app.ui.mask.fresh_mask = None;
            mask_ui::put_down(app);
        }
        Err(e) => crate::panels::ai_status::say_failed(app, ctx, li_i18n::library::t(&e).to_string(), 6.0),
    }
}

/// Make what `c` picks a person for, of the person at `at` (`None`: everyone).
fn make(app: &mut LightcraftApp, c: &Choosing, at: Option<[f64; 2]>) -> Result<(), String> {
    // (a new part without `at` is everyone's; a placed one is told so with `all`)
    let (command, mut p) = match &c.of {
        PersonFor::Part { phrase, mask: None, .. } => ("mask.add", json!({"kind": "people", "phrase": phrase})),
        PersonFor::Part { phrase, mask: Some(id), op } => ("mask.addComponent", json!({"id": id, "kind": "people", "phrase": phrase, "op": op})),
        PersonFor::Component { mask, comp } => ("mask.people.set", json!({"id": mask, "component": comp, "all": at.is_none()})),
    };
    if let Some(at) = at {
        p["at"] = json!(at);
    }
    let r = app.run(command, p)?;
    match &c.of {
        PersonFor::Part { .. } => {
            if let Some((_, k)) = super::last_component(app) {
                app.ui.mask.chosen_component = Some(k);
            }
        }
        PersonFor::Component { mask, comp } => {
            app.ui.mask.use_on_all =
                r["useOnAll"]["count"].as_u64().map(|count| UseOnAll { photo: c.photo, mask: *mask, comp: *comp, count: count as usize });
        }
    }
    Ok(())
}

/// Under the People component a person was picked for after a paste or a sync: "Use this person
/// on all N pictures", and × to put the offer away.
pub(super) fn use_on_all_row(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, mask: u32) {
    let Some(offer) = app.ui.mask.use_on_all.clone().filter(|o| (o.photo, o.mask) == (photo, mask)) else { return };
    ui.horizontal(|ui| {
        let words = li_i18n::library::t("Use this person on all {n} pictures").replace("{n}", &offer.count.to_string());
        if crate::widgets::name_button(ui, "maskPeopleUseOnAll", &words, true).clicked() {
            app.ui.mask.use_on_all = None;
            let said = match app.run("mask.people.useOnAll", json!({"id": offer.mask, "component": offer.comp})) {
                Ok(r) => match r["photos"].as_array().map_or(0, Vec::len) {
                    0 => li_i18n::library::t("The other pictures no longer have this mask").to_string(),
                    1 => li_i18n::library::t("Looking for this person on 1 more picture").to_string(),
                    n => li_i18n::library::t("Looking for this person on {n} more pictures").replace("{n}", &n.to_string()),
                },
                Err(e) => li_i18n::library::t(&e).to_string(),
            };
            crate::panels::ai_status::say(app, ui.ctx(), said, 6.0);
        }
        if crate::widgets::icon_button(ui, "maskPeopleUseOnAllNo", crate::icons::Icon::Close, egui::vec2(22.0, 22.0), false, true, "Not now")
            .clicked()
        {
            app.ui.mask.use_on_all = None;
        }
    });
}
