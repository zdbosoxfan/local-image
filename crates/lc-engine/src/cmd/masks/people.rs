//! The People commands: the people on a photo, the People shapes asking for theirs, and the part
//! and person a People shape selects.

use lightcraft_develop::MaskShape;
use serde_json::{Value, json};

use super::{ai_err, find, mask_id, masks_edit, people_phrase, people_pick, resolve_ai};
use crate::cmd::{CommandSpec, bad, bool_or, cmd, has_active, optional_index};

pub(super) fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mask.people.find",
            "Find People",
            [],
            None,
            "{} — the people on the active photo, found by the people model once for the photo as it is rendered → {faces: [{box: [x0, y0, x1, y1], at: [x, y]}] normalized, best first} or, in the app, {pending: true} and the faces in the poll",
            has_active,
            |s, _| {
                let id = s.active().ok_or_else(|| bad("mask.people.find", "no active photo"))?;
                match s.people_find(id).map_err(ai_err)? {
                    Some(faces) => Ok(json!({"faces": faces})),
                    None => Ok(json!({"pending": true})),
                }
            }
        ),
        cmd!(
            "mask.people.asks",
            "People Masks Asking",
            [],
            None,
            "{} — the People components on the active photo whose person is not settled there (pasted or synced onto someone else, or a group): they select nothing until a person is picked → {asks: [{id, component, faces, guess, someoneElse}], useOnAll?: {id, component, photos, count}} (useOnAll: the standing offer of mask.people.set, while the person picked there stands)",
            has_active,
            |s, _| {
                let id = s.active().ok_or_else(|| bad("mask.people.asks", "no active photo"))?;
                let asks: Vec<Value> = s
                    .people_asks(id)
                    .into_iter()
                    .map(|(mask, comp, ask)| {
                        let mut a = json!(ask);
                        a["id"] = json!(mask);
                        a["component"] = json!(comp);
                        a
                    })
                    .collect();
                let mut out = json!({"asks": asks});
                if let Some(offer) = s.use_on_all().filter(|o| o.photo == id) {
                    out["useOnAll"] = use_on_all_json(offer);
                    out["useOnAll"]["id"] = json!(offer.mask);
                    out["useOnAll"]["component"] = json!(offer.comp);
                }
                Ok(out)
            }
        ),
        cmd!(
            "mask.people.set",
            "Change Part or Person",
            [],
            None,
            "{id?, component: index, phrase?, at?: [x, y] | all?: true} — the part a People component selects (a phrase or label of the people model's table: face, hair, upper body clothing…), and the person it is of (a click `at` on them, or `all` for everyone); one step, found again by the model → {pending?, ask?, useOnAll?: {photos, count}} (useOnAll: a person picked for a shape pasted or synced here, offered for the other photos that hold it as it came)",
            has_active,
            |s, p| {
                let c = "mask.people.set";
                let mid = mask_id(p, s.active_mask, c)?;
                let k = optional_index(p, "component", c)?.ok_or_else(|| bad(c, "missing component"))?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let d = s.develop_of(id).unwrap_or_default();
                let old = d.masks.iter().find(|m| m.id == mid).and_then(|m| m.components.get(k)).ok_or_else(|| bad(c, "no such component"))?;
                let MaskShape::People { person, parts, pick, .. } = &old.shape else { return Err(bad(c, "not a People component")) };
                let parts = match p.get("phrase") {
                    Some(_) => vec![people_phrase(p, c)?.into()],
                    None => parts.clone(),
                };
                let repicked = p.get("at").is_some() || bool_or(p, "all", false);
                let pick = if repicked { people_pick(s, p, c)? } else { pick.clone() };
                let carried = old.shape.clone();
                let mut shape = MaskShape::People { person: *person, parts, seg: None, pick, detail: vec![] };
                resolve_ai(s, &mut shape, c)?;
                let quick = s.quick_start(id, &mut shape);
                let label = if repicked { "Change Person" } else { "Change Part" };
                let mut out = masks_edit(s, c, label, |masks, _| {
                    let i = find(masks, mid, c)?;
                    masks[i].components[k].shape = shape;
                    Ok(())
                })?;
                quick.report(&mut out);
                s.ask_answered(id, &carried);
                s.note_ask(id, (mid, k), &quick);
                if let crate::quickseg::QuickStart::Later(run) = quick {
                    s.quick_segment_later(id, vec![(mid, k, *run)], crate::quickseg::Made::Again);
                    out["pending"] = json!(true);
                }
                if p.get("at").is_some()
                    && let Some(offer) = s.offer_use_on_all(id, (mid, k), &carried)
                {
                    out["useOnAll"] = use_on_all_json(offer);
                }
                Ok(out)
            }
        ),
        cmd!(
            "mask.people.useOnAll",
            "Use Person on All",
            [],
            None,
            "{id?, component: index, decline?: true} — after mask.people.set offered useOnAll: each other photo that still holds the shape as it came takes the person picked here (one step on each) and is run again; on a photo where they cannot be told apart it asks. `decline`: the offer goes, nothing changes → {photos: [ids]}",
            has_active,
            |s, p| {
                let c = "mask.people.useOnAll";
                if bool_or(p, "decline", false) {
                    s.mask_people.offer = None;
                    return Ok(json!({"photos": []}));
                }
                let mid = mask_id(p, s.active_mask, c)?;
                let k = optional_index(p, "component", c)?.ok_or_else(|| bad(c, "missing component"))?;
                let photos = s.use_person_on_all((mid, k)).map_err(ai_err)?;
                Ok(json!({"photos": photos.iter().map(|p| p.0).collect::<Vec<_>>()}))
            }
        ),
    ]
}

/// The photos a "use this person on all" offer goes to, and how many pictures that makes with
/// its own.
fn use_on_all_json(offer: &crate::quickseg::UseOnAll) -> Value {
    json!({"photos": offer.others.iter().map(|p| p.0).collect::<Vec<_>>(), "count": offer.others.len() + 1})
}
