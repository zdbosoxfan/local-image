//! Model-made masks after they are added: running one again, taking back an untouched New Mask,
//! what Landscape offers, stopping the runs; and the on-device models' downloads.

use lightcraft_develop::{Mask, MaskShape};
use serde_json::{Value, json};

use super::{ai_err, find, is_placeholder, mask_id, masks_edit, opt_mask_id, pick_object, resolve_ai};
use crate::Result;
use crate::cmd::{CommandSpec, always, bad, cmd, has_active, optional_index, str_param};

/// The on-device model `model` names.
fn on_device_spec(p: &Value, c: &str) -> Result<&'static li_seg::ModelSpec> {
    let id = str_param(p, "model").ok_or_else(|| bad(c, "missing model"))?;
    li_seg::spec(id).ok_or_else(|| bad(c, format!("no on-device model `{id}`")))
}

pub(super) fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mask.retry",
            "Retry AI Mask",
            [],
            None,
            "{id?, component: index} — run the model again for a model-made component that has no selection (its run failed, or it was added without its model) → {pending?}",
            has_active,
            |s, p| {
                let c = "mask.retry";
                let mid = mask_id(p, s.active_mask, c)?;
                let k = optional_index(p, "component", c)?.ok_or_else(|| bad(c, "missing component"))?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let d = s.develop_of(id).unwrap_or_default();
                let mut shape =
                    d.masks.iter().find(|m| m.id == mid).and_then(|m| m.components.get(k)).ok_or_else(|| bad(c, "no such component"))?.shape.clone();
                if crate::quickseg::is_model_mask(&shape) {
                    return Err(bad(c, "the component has its selection already"));
                }
                // an Object runs its stored clicks and boxes again, as a pick does
                if let MaskShape::Object { hint, exclude, boxes, .. } = &shape {
                    if hint.is_empty() && boxes.is_empty() {
                        return Err(bad(c, "the Object selection has no clicks to run again"));
                    }
                    let o = crate::segment::PendingClicks {
                        photo: id,
                        mask: mid,
                        comp: k,
                        hint: hint.clone(),
                        exclude: exclude.clone(),
                        boxes: boxes.clone(),
                    };
                    return pick_object(s, o, false, json!({"pending": false}), c);
                }
                resolve_ai(s, &mut shape, c)?;
                match s.quick_start(id, &mut shape) {
                    crate::quickseg::QuickStart::Later(run) => {
                        s.quick_segment_later(id, vec![(mid, k, *run)], crate::quickseg::Made::Again);
                        Ok(json!({"pending": true}))
                    }
                    crate::quickseg::QuickStart::Now(crate::quickseg::Quick::Filled) => {
                        masks_edit(s, c, crate::quickseg::QUICK_LABEL, |masks, _| {
                            let i = find(masks, mid, c)?;
                            masks[i].components[k].shape = shape;
                            Ok(())
                        })?;
                        Ok(json!({"pending": false}))
                    }
                    crate::quickseg::QuickStart::Now(crate::quickseg::Quick::Asks(ask)) => {
                        let out = json!({"pending": false, "ask": ask});
                        s.mask_people.asks.insert((id, mid, k), ask);
                        Ok(out)
                    }
                    crate::quickseg::QuickStart::Now(crate::quickseg::Quick::Failed(why)) => Err(ai_err(why)),
                    crate::quickseg::QuickStart::Now(crate::quickseg::Quick::Nothing) => {
                        Err(ai_err("no model is installed for this component, or it is not made by a model"))
                    }
                }
            }
        ),
        cmd!(
            "mask.discardFresh",
            "Discard New Mask",
            [],
            None,
            "{id, photo?: photo id (the active photo)} — take back the New Mask step that made mask `id` on `photo` when nothing was added to it since (no shapes, its placeholder name, no other change) and it is still the last step in History: the step is dropped, not put on the redo list → {discarded}",
            has_active,
            |s, p| {
                let c = "mask.discardFresh";
                let mid = opt_mask_id(p, c)?.ok_or_else(|| bad(c, "missing id"))?;
                let id = match p.get("photo") {
                    None | Some(Value::Null) => s.active().ok_or_else(|| bad(c, "no active photo"))?,
                    Some(v) => v.as_u64().map(lightcraft_catalog::PhotoId).ok_or_else(|| bad(c, "`photo` must be a photo id"))?,
                };
                let before = s.develop_of(id).unwrap_or_default();
                let fresh = Mask { id: mid, name: String::new(), ..Default::default() };
                let untouched = before
                    .masks
                    .iter()
                    .find(|m| m.id == mid)
                    .is_some_and(|m| is_placeholder(&m.name) && m.components.is_empty() && Mask { name: String::new(), ..m.clone() } == fresh);
                if !untouched || s.undo_entry().map(|e| e.label.as_str()) != Some("New Empty Layer") {
                    return Ok(json!({"discarded": false}));
                }
                s.end_interaction()?;
                s.undo_step()?;
                let mut expected = (*before).clone();
                expected.masks.retain(|m| m.id != mid);
                if s.develop_of(id).as_deref() != Some(&expected) {
                    // the step was not this mask's New Mask: put it back
                    s.redo_step()?;
                    return Ok(json!({"discarded": false}));
                }
                s.redo.pop();
                Ok(json!({"discarded": true}))
            }
        ),
        cmd!(
            query "mask.landscape.find",
            "Find Landscape",
            [],
            None,
            "{} — what the Landscape menu offers on the active photo: the sky and the water, foliage, mountains and buildings the scene model (EoMT-S) finds, the largest share of the frame first → {offers: [{class, share}]}, or {pending: true} in the app, where the offer follows. The labelling is kept for the photo's look: a Sky, or a Landscape of an offered class, added next is made from it without running the model again",
            has_active,
            |s, _| {
                let id = s.active().ok_or_else(|| bad("mask.landscape.find", "no active photo"))?;
                Ok(match s.landscape_find(id).map_err(ai_err)? {
                    Some(offers) => {
                        let offers: Vec<Value> = offers.iter().map(|o| json!({"class": o.class.key(), "share": o.share})).collect();
                        json!({"offers": offers})
                    }
                    None => json!({"pending": true}),
                })
            }
        ),
        cmd!(
            query "mask.cancel",
            "Stop AI Mask",
            [],
            None,
            "{} — stop the active photo's AI mask runs that are in progress (their results are dropped) → {cancelled}",
            has_active,
            |s, _| {
                let id = s.active().ok_or_else(|| bad("mask.cancel", "no active photo"))?;
                let jobs: Vec<u64> =
                    s.enhance.running_for(id).filter(|j| j.kind == crate::enhance::JobKind::Masks).map(|j| j.id).collect();
                let cancelled = jobs.iter().map(|j| s.enhance.cancel(Some(*j))).sum::<usize>();
                Ok(json!({"cancelled": cancelled > 0}))
            }
        ),
        cmd!(
            query "ai.model.status",
            "On-device Model Status",
            [],
            None,
            "{model?: id} — the on-device models (all, or one): {models: [{id, label, group, installed, custom, bytes, url, licence, dir, download: {running, done, total, error, finished}?}]}; `custom`: a model the user picked serves its group instead; `download`: the model's last download, from whichever surface started it",
            always,
            |s, p| {
                let c = "ai.model.status";
                let dir = s.quick_seg_dir.clone();
                let want = str_param(p, "model");
                if let Some(id) = want
                    && li_seg::spec(id).is_none()
                {
                    return Err(bad(c, format!("no on-device model `{id}`")));
                }
                let models: Vec<Value> = li_seg::MODELS
                    .iter()
                    .filter(|m| want.is_none_or(|id| id == m.id))
                    .map(|m| {
                        let group = m.group.map(li_seg::Group::key);
                        let custom = m.group.zip(dir.as_deref()).and_then(|(g, dir)| g.in_use(dir)).is_some_and(|u| matches!(u, li_seg::InUse::Custom(_)));
                        json!({
                            "id": m.id,
                            "label": m.label,
                            "group": group,
                            "installed": dir.as_deref().is_some_and(|dir| li_seg::installed_bytes(dir, m).is_some()),
                            "custom": custom,
                            "bytes": m.download_bytes(),
                            "url": m.url,
                            "licence": m.licence,
                            "dir": dir.as_ref().map(|d| d.display().to_string()),
                            "download": li_ai::download::jobs::job(&li_ai::download::jobs::on_device_key(m.id)).map(|d| json!({
                                "running": !d.finished,
                                "done": d.done,
                                "total": d.total,
                                "error": d.error,
                                "finished": d.finished,
                            })),
                        })
                    })
                    .collect();
                Ok(json!({"models": models}))
            }
        ),
        cmd!(
            query "ai.model.download",
            "Download On-device Model",
            [],
            None,
            "{model: id, acknowledged: true} — download on-device model `id` into the model folder in the background, only after the user agreed to its licence and size (ai.model.status names both). Watch ai.model.status; ai.model.cancel stops it → {started} (false: it is downloading already)",
            always,
            |s, p| {
                let c = "ai.model.download";
                let spec = on_device_spec(p, c)?;
                if p.get("acknowledged").and_then(Value::as_bool) != Some(true) {
                    return Err(bad(
                        c,
                        format!(
                            "{} is a {:.1} GB download under {}: pass `acknowledged: true` once the user has agreed to download it",
                            spec.label,
                            spec.download_bytes() as f64 / 1e9,
                            spec.licence
                        ),
                    ));
                }
                let dir = s.quick_seg_dir.clone().ok_or_else(|| bad(c, "no model folder is set"))?;
                Ok(json!({"started": li_ai::download::jobs::start_on_device(spec, dir, || {})}))
            }
        ),
        cmd!(
            query "ai.model.cancel",
            "Cancel On-device Model Download",
            [],
            None,
            "{model: id} — stop on-device model `id`'s download (files it completed are kept) → {cancelled} (false: it was not downloading)",
            always,
            |_, p| {
                let spec = on_device_spec(p, "ai.model.cancel")?;
                Ok(json!({"cancelled": li_ai::download::jobs::cancel(&li_ai::download::jobs::on_device_key(spec.id))}))
            }
        ),
    ]
}
