//! The person a People shape is of (`li_seg::sam3::people`): the people found on a photo
//! (by `mask.people.find`, kept for the last photo asked; by a run that asks, kept with its ask),
//! the pick a click makes of one of them, settling a shape's person on the photo it is run on, the
//! ask when it cannot be settled there (a paste or a sync onto a photo of someone else, or of a
//! group), and "use this person on all" after a person is picked for a pasted shape. Ported from Greycard's
//! `crates/greycard-engine/src/ai/parts.rs` and `crates/greycard-ui/src/panel/parts_all.rs`
//! (GPL-3.0-or-later, see `docs/PORTS.md`).

use li_seg::sam3::people::{Person, Signature, SignatureKind, Unresolved};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{MaskShape, PersonPick, PersonSignature};
use lightcraft_geom::Point;
use serde::{Deserialize, Serialize};

use super::Model;
use crate::Session;

/// A face on a photo as the Masking panel outlines and picks it: its box and its centre,
/// normalized to the photo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Face {
    #[serde(rename = "box")]
    pub bounds: [f64; 4],
    pub at: [f64; 2],
}

/// Why a People shape selects nothing on its photo, and the people to pick from there.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeopleAsk {
    /// Everyone on the photo; none when no one is in it.
    pub faces: Vec<Face>,
    /// The face to highlight as the likely person.
    pub guess: Option<usize>,
    /// Its person is not on this photo and whoever is here is someone else ("made for someone
    /// else"); otherwise it is unsure which one is them.
    pub someone_else: bool,
}

/// What a People run made of its shape's person.
#[derive(Clone, Debug, PartialEq)]
pub enum PersonRan {
    /// Found: the pick as it stands now (a fresh pick takes their signature).
    Found(PersonPick),
    /// Not settled on this photo: the shape selects nothing until a person is picked; and the
    /// people the run found there.
    Asks(PeopleAsk, Option<Seen>),
}

/// The people the model last found, on one photo as it was rendered (`key`: its
/// [`Session::segment_key`]); `aspect` its height over its width.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub photo: PhotoId,
    pub key: u64,
    pub aspect: f32,
    pub people: Vec<Person>,
}

/// After a person is picked for a pasted or synced People shape: the other photos that hold the
/// shape as it came, still without a selection, to offer "use this person on all".
#[derive(Clone, Debug, PartialEq)]
pub struct UseOnAll {
    pub photo: PhotoId,
    pub mask: u32,
    pub comp: usize,
    /// The shape as the paste or the sync left it, before the pick.
    pub carried: MaskShape,
    pub others: Vec<PhotoId>,
}

/// A People shape whose person is not settled on its photo, and who to pick from. It is known
/// by the shape itself, so it follows its component when others are deleted, duplicated or
/// moved, and asks again when an undo brings the shape back.
pub(crate) struct Asking {
    photo: PhotoId,
    shape: MaskShape,
    ask: PeopleAsk,
    /// The people its run found there, so a click in the chooser picks among them; one photo's
    /// are kept once, with its latest ask.
    seen: Option<Seen>,
}

/// The session's people state.
#[derive(Default)]
pub(crate) struct PeopleState {
    pub seen: Option<Seen>,
    pub asks: Vec<Asking>,
    /// See [`Session::use_on_all`].
    pub offer: Option<UseOnAll>,
}

pub(crate) fn signature_of(s: &PersonSignature) -> Option<Signature> {
    Signature::new(SignatureKind::from_name(&s.kind), s.values.clone())
}

fn stored(s: &Signature) -> PersonSignature {
    PersonSignature { kind: s.kind().name().to_string(), values: s.values().to_vec() }
}

/// `people`'s faces, normalized, on a render `aspect` high over wide.
pub(crate) fn faces(people: &[Person], aspect: f32) -> Vec<Face> {
    let f = |v: f32| f64::from(v);
    people.iter().map(|p| Face { bounds: p.face.map(f), at: [f(p.at[0]), f(p.at[1] / aspect)] }).collect()
}

/// Person `i` of `people` as a shape's pick on the photo whose content hash is `picture`.
fn pick_of(people: &[Person], i: usize, aspect: f32, picture: &str) -> PersonPick {
    let p = &people[i];
    PersonPick {
        at: Point::new(f64::from(p.at[0]), f64::from(p.at[1] / aspect)),
        signature: Some(stored(&p.signature)),
        picture: Some(picture.to_string()),
    }
}

/// Who `pick` is among `people` (found on a render `aspect` high over wide) on the photo whose
/// content hash is `picture`: their index and the pick as it stands then (a fresh pick, made
/// without the people at hand, takes their place and signature), or the ask.
pub(crate) fn person_for(pick: &PersonPick, picture: &str, people: &[Person], aspect: f32) -> Result<(usize, PersonPick), PeopleAsk> {
    let wanted = pick.signature.as_ref().and_then(signature_of);
    // a stored signature this build cannot read is anyone's: asked about, never decided on
    let unreadable = pick.signature.is_some() && wanted.is_none();
    let own = pick.picture.as_deref() == Some(picture);
    let at = [pick.at.x as f32, pick.at.y as f32 * aspect];
    let choice = if unreadable && !people.is_empty() {
        li_seg::sam3::people::Choice::Ask { guess: None }
    } else {
        li_seg::sam3::people::settle(wanted.as_ref(), at, own, people)
    };
    match li_seg::sam3::people::decided(choice, people.len()) {
        Ok(i) if pick.signature.is_none() => Ok((i, pick_of(people, i, aspect, picture))),
        Ok(i) => Ok((i, pick.clone())),
        Err(Unresolved::Nobody) => Err(PeopleAsk { faces: vec![], guess: None, someone_else: true }),
        Err(Unresolved::Ask { guess, someone_else }) => Err(PeopleAsk { faces: faces(people, aspect), guess, someone_else }),
    }
}

/// The people found on photo `id` as it is rendered now (`key`): by the last `mask.people.find`,
/// or by the run of a shape there that asked which person.
fn people_on(s: &Session, id: PhotoId, key: u64) -> Option<&Seen> {
    let state = &s.mask_people;
    state.seen.iter().chain(state.asks.iter().filter_map(|a| a.seen.as_ref())).find(|seen| seen.photo == id && seen.key == key)
}

/// The pick a People shape takes from a click at `at` (normalized) on photo `id`: the person under
/// it, when the people on this photo as it is now are known ([`people_on`]); else the click, the
/// person found by the face nearest it when the shape is run.
pub(crate) fn pick_at(s: &Session, id: PhotoId, at: Point) -> Result<PersonPick, String> {
    let p = s.catalog.photo(id).ok_or("no such photo")?;
    let picture = crate::enhance::source_hash(p);
    let Some(seen) = s.segment_key(id).and_then(|(key, _)| people_on(s, id, key)) else {
        return Ok(PersonPick { at, signature: None, picture: Some(picture) });
    };
    let i = li_seg::sam3::people::picked(&seen.people, [at.x as f32, at.y as f32]).ok_or("no one there: click a person, or All people")?;
    Ok(pick_of(&seen.people, i, seen.aspect, &picture))
}

impl Session {
    /// The people on photo `id` (`mask.people.find`): known for the photo as it is rendered now
    /// ([`people_on`]); else found here, or (in background mode) by a job whose result
    /// [`Session::enhance_poll`] keeps and reports (`None` now).
    pub(crate) fn people_find(&mut self, id: PhotoId) -> Result<Option<Vec<Face>>, String> {
        let (key, mut settings) = self.segment_key(id).ok_or("no such photo")?;
        if let Some(seen) = people_on(self, id, key) {
            return Ok(Some(faces(&seen.people, seen.aspect)));
        }
        let model = self.quick_model(super::Kind::Parts.group()).ok_or_else(|| li_seg::not_installed("SAM 3 people"))?;
        settings.spots.clear();
        let render = self.preview_job(id, super::INPUT_EDGE, super::INPUT_EDGE, false, &settings).ok_or("no such photo")?;
        if !self.segmenter.background {
            let (people, aspect) = find_people(&model, render, &std::sync::atomic::AtomicBool::new(false))?;
            let found = faces(&people, aspect);
            self.mask_people.seen = Some(Seen { photo: id, key, aspect, people });
            return Ok(Some(found));
        }
        let work: crate::enhance::Work = Box::new(move |ctl| {
            ctl.report(0.0, "Finding the people");
            let _turn = super::QUICK_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (people, aspect) = find_people(&model, render, ctl.cancel_flag())?;
            Ok(crate::enhance::Outcome::People(Seen { photo: id, key, aspect, people }))
        });
        self.enhance.spawn(id, crate::enhance::JobKind::Masks, super::QUICK_LABEL, false, work);
        Ok(None)
    }

    /// Keeps the people a background find made when the photo is still rendered as it was: its
    /// faces, for [`crate::enhance::Polled::people`].
    pub(crate) fn people_found(&mut self, seen: Seen) -> Option<(PhotoId, Vec<Face>)> {
        if self.segment_key(seen.photo).map(|(key, _)| key) != Some(seen.key) {
            return None;
        }
        let found = (seen.photo, faces(&seen.people, seen.aspect));
        self.mask_people.seen = Some(seen);
        Some(found)
    }

    /// Keeps `ask` for People shape `shape` on photo `id`, in place of one it had, with the people
    /// its run found there (`seen`).
    pub(crate) fn keep_ask(&mut self, id: PhotoId, shape: &MaskShape, ask: PeopleAsk, seen: Option<Seen>) {
        let asks = &mut self.mask_people.asks;
        asks.retain(|a| a.photo != id || a.shape != *shape);
        if seen.is_some() {
            asks.iter_mut().filter(|a| a.photo == id).for_each(|a| a.seen = None);
        }
        asks.push(Asking { photo: id, shape: shape.clone(), ask, seen });
    }

    /// The ask of People shape `shape` on photo `id` is answered (the shape was replaced by one with
    /// a person): the people its run found are let go. The ask stays, for an undo to bring back.
    pub(crate) fn ask_answered(&mut self, id: PhotoId, shape: &MaskShape) {
        self.mask_people.asks.iter_mut().filter(|a| a.photo == id && a.shape == *shape).for_each(|a| a.seen = None);
    }

    /// How many asks still hold the people their run found.
    #[cfg(test)]
    pub(crate) fn asks_holding_people(&self) -> usize {
        self.mask_people.asks.iter().filter(|a| a.seen.is_some()).count()
    }

    /// The People shapes on photo `id` that ask which person they are of (still without a
    /// selection), by mask and component.
    pub fn people_asks(&self, id: PhotoId) -> Vec<(u32, usize, &PeopleAsk)> {
        let d = self.develop_of(id).unwrap_or_default();
        let asking = |shape: &MaskShape| {
            matches!(shape, MaskShape::People { seg: None, .. })
                .then(|| self.mask_people.asks.iter().find(|a| a.photo == id && a.shape == *shape).map(|a| &a.ask))
                .flatten()
        };
        d.masks.iter().flat_map(|m| m.components.iter().enumerate().filter_map(|(k, c)| asking(&c.shape).map(|a| (m.id, k, a)))).collect()
    }

    /// After component `comp` of mask `mask` on photo `id` was `carried` (pasted or synced there,
    /// its pick from another photo) and a person was picked for it: the other photos that hold
    /// `carried` still, without a selection, are offered the pick.
    pub(crate) fn offer_use_on_all(&mut self, id: PhotoId, (mask, comp): (u32, usize), carried: &MaskShape) -> Option<&UseOnAll> {
        let picture = crate::enhance::source_hash(self.catalog.photo(id)?);
        let MaskShape::People { pick: Some(pick), .. } = carried else { return None };
        if pick.picture.as_deref() == Some(picture.as_str()) {
            return None;
        }
        let others: Vec<PhotoId> = self.catalog.photos().map(|p| p.id).filter(|&p| p != id && self.carried_on(p, carried).is_some()).collect();
        self.mask_people.offer = (!others.is_empty()).then(|| UseOnAll { photo: id, mask, comp, carried: carried.clone(), others });
        self.mask_people.offer.as_ref()
    }

    /// The standing "use this person on all" offer, while the component it was made for still
    /// holds a person picked on its photo (an undo of the pick, or a change to the component,
    /// ends it).
    pub fn use_on_all(&self) -> Option<&UseOnAll> {
        let o = self.mask_people.offer.as_ref()?;
        let picture = crate::enhance::source_hash(self.catalog.photo(o.photo)?);
        let d = self.develop_of(o.photo)?;
        let shape = &d.masks.iter().find(|m| m.id == o.mask)?.components.get(o.comp)?.shape;
        let (MaskShape::People { parts, pick: Some(pick), .. }, MaskShape::People { parts: carried, .. }) = (shape, &o.carried) else { return None };
        (parts == carried && pick.picture.as_deref() == Some(picture.as_str())).then_some(o)
    }

    /// Where photo `id` holds the People shape `carried` (its part and its person) with no
    /// selection: (mask id, component).
    fn carried_on(&self, id: PhotoId, carried: &MaskShape) -> Option<(u32, usize)> {
        let MaskShape::People { parts, pick, .. } = carried else { return None };
        let d = self.develop_of(id)?;
        let held = |shape: &MaskShape| matches!(shape, MaskShape::People { parts: p, pick: k, seg: None, .. } if p == parts && k == pick);
        d.masks.iter().find_map(|m| m.components.iter().position(|c| held(&c.shape)).map(|k| (m.id, k)))
    }

    /// "Use this person on all": each photo of the standing offer for component `comp` of mask
    /// `mask` on the active photo that still holds the carried shape takes the person picked there,
    /// one step on each ("Use Person on All"), and is run again; whether a photo's person is them
    /// is settled there as for any pasted shape. The photos changed.
    pub(crate) fn use_person_on_all(&mut self, (mask, comp): (u32, usize)) -> Result<Vec<PhotoId>, String> {
        let id = self.active().ok_or("no active photo")?;
        let offer = self.use_on_all().filter(|o| (o.photo, o.mask, o.comp) == (id, mask, comp)).cloned().ok_or("no person to use on other photos")?;
        let d = self.develop_of(id).ok_or("no such photo")?;
        let shape = d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).map(|c| c.shape.clone());
        let Some(MaskShape::People { pick: Some(pick), .. }) = shape else { return Err("the component has no person".into()) };
        if pick.signature.is_none() {
            return Err("the person is still being found".into());
        }
        let mut changed = Vec::new();
        for photo in offer.others {
            let Some((m, k)) = self.carried_on(photo, &offer.carried) else { continue };
            let mut d = (*self.develop_of(photo).ok_or("no such photo")?).clone();
            let MaskShape::People { person, parts, .. } = &offer.carried else { continue };
            let mut shape = MaskShape::People { person: *person, parts: parts.clone(), seg: None, pick: Some(pick.clone()), detail: vec![] };
            let quick = self.quick_start(photo, &mut shape);
            d.masks.iter_mut().find(|x| x.id == m).ok_or("no such mask")?.components[k].shape = shape;
            self.set_develop(photo, d, "Use Person on All").map_err(|e| e.to_string())?;
            self.ask_answered(photo, &offer.carried);
            self.note_ask(photo, (m, k), &quick);
            if let super::QuickStart::Later(run) = quick {
                self.quick_segment_later(photo, vec![(m, k, *run)], super::Made::Carried);
            }
            changed.push(photo);
        }
        self.mask_people.offer = None;
        Ok(changed)
    }
}

/// The people on the photo `render` makes, and its height over its width.
fn find_people(model: &Model, render: crate::media::RenderJob, cancel: &std::sync::atomic::AtomicBool) -> Result<(Vec<Person>, f32), String> {
    match model {
        Model::Dir(dir) => {
            let sam = li_seg::sam3::shared(dir).map_err(|e| format!("{e:#}"))?;
            let img = render.run().rendered?.image;
            let rgba: Vec<u8> = img.data.iter().flatten().copied().collect();
            let seen = sam.see(&rgba, img.width, img.height, cancel).map_err(|e| format!("{e:#}"))?;
            Ok((sam.people(&seen, cancel).map_err(|e| format!("{e:#}"))?.people, img.height as f32 / img.width.max(1) as f32))
        }
        #[cfg(any(test, feature = "test-masker"))]
        Model::Test(masker) => {
            if masker.fail.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return Err("the test masker failed".into());
            }
            Ok((masker.people(), 1.0))
        }
    }
}
