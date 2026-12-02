//! Masking and Remove (spot) commands on the active photo.

use lightcraft_develop::{BrushStroke, LocalAdjustments, MAX_RED_EYES, Mask, MaskComponent, MaskOp, MaskShape, RedEye, Spot, SpotMode};
use lightcraft_geom::Point;
use serde_json::{Value, json};

use super::optional_index;
use super::{CommandSpec, bad, bool_or, cmd, f64_or, has_active, ok, point, str_param};
use crate::segment::{MAX_CLICKS, clicks_of};
use crate::{Result, Session};
use lightcraft_pipeline::masks::MAX_COLOR_RANGE_SAMPLES;

/// A layer starter (`full`, `empty`), a landscape class named as the kind (`water`, …) or a kind
/// of [`lightcraft_develop::KINDS`], with its parameters.
fn shape_from(kind: &str, p: &Value, c: &str) -> Result<MaskShape> {
    let landscape = |class: &str| {
        let part = li_seg::landscape::Part::of_key(class)
            .ok_or_else(|| bad(c, format!("unknown landscape class `{class}` (water|foliage|mountain|building)")))?;
        Ok(MaskShape::Landscape { class: part.key().into(), seg: seg_param(p) })
    };
    match kind {
        "full" => return Ok(MaskShape::Full),
        "empty" => return Ok(MaskShape::Brush { strokes: vec![] }),
        // local-image: a part of the landscape by its own name
        "water" | "foliage" | "mountain" | "building" => return landscape(kind),
        _ => {}
    }
    let Some(found) = lightcraft_develop::mask_kind::kind(kind) else {
        let ids: Vec<&str> = lightcraft_develop::KINDS.iter().map(|k| k.id).collect();
        return Err(bad(c, format!("unknown mask kind `{kind}` (full|empty|{}|water|foliage|mountain|building)", ids.join("|"))));
    };
    Ok(match found.id {
        "brush" => MaskShape::Brush { strokes: vec![] },
        "linear" => {
            MaskShape::Linear { start: point(p, "start").unwrap_or(Point::new(0.5, 0.25)), end: point(p, "end").unwrap_or(Point::new(0.5, 0.6)) }
        }
        "radial" => MaskShape::Radial {
            center: point(p, "center").unwrap_or(Point::new(0.5, 0.5)),
            rx: f64_or(p, "rx", 0.22),
            ry: f64_or(p, "ry", 0.16),
            angle: f64_or(p, "angle", 0.0),
            feather: f64_or(p, "feather", 50.0),
            invert: bool_or(p, "invert", false),
        },
        "sky" => MaskShape::Sky { seg: seg_param(p), hint: vec![], exclude: vec![] },
        "landscape" => return landscape(str_param(p, "class").unwrap_or_default()),
        "subject" => MaskShape::Subject { seg: seg_param(p) },
        "background" => MaskShape::Background { seg: seg_param(p) },
        // local-image: near (0) … far (1) band of the depth model's distance map (`quick_segment`)
        "depth" => {
            MaskShape::DepthRange { lo: f64_or(p, "lo", 0.0), hi: f64_or(p, "hi", 0.45), feather: f64_or(p, "feather", 0.15), seg: seg_param(p) }
        }
        "luminanceRange" => MaskShape::LuminanceRange {
            lo: f64_or(p, "lo", 0.6),
            hi: f64_or(p, "hi", 1.0),
            lo_feather: f64_or(p, "loFeather", 0.1),
            hi_feather: f64_or(p, "hiFeather", 0.1),
        },
        "colorRange" => {
            let samples: Vec<[f64; 3]> = p
                .get("samples")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .take(MAX_COLOR_RANGE_SAMPLES)
                        .filter_map(|s| Some([s.get(0)?.as_f64()?, s.get(1)?.as_f64()?, s.get(2)?.as_f64()?]))
                        .collect()
                })
                .unwrap_or_default();
            MaskShape::ColorRange { samples, refine: f64_or(p, "refine", 50.0) }
        }
        "object" => MaskShape::Object {
            hint: points(p, "points"),
            exclude: points(p, "exclude"),
            boxes: boxes(p),
            seg: seg_param(p),
            detail: vec![],
            edge: 0.0,
        },
        "people" => MaskShape::People { person: 0, parts: vec![people_phrase(p, c)?.into()], seg: seg_param(p), pick: None, detail: vec![] },
        "prompt" => {
            MaskShape::Prompt { text: str_param(p, "text").unwrap_or_default().trim().to_string(), seg: seg_param(p), detail: vec![], edge: 0.0 }
        }
        other => return Err(bad(c, format!("mask kind `{other}` cannot be made here"))),
    })
}

/// The part a People shape selects (`phrase`: a phrase or label of the people model's table).
fn people_phrase(p: &Value, c: &str) -> Result<&'static str> {
    let asked = str_param(p, "phrase").unwrap_or_default();
    li_seg::sam3::phrase_of(asked).ok_or_else(|| {
        let parts: Vec<&str> = li_seg::sam3::PARTS.iter().map(|(_, phrase)| *phrase).collect();
        bad(c, format!("`{asked}` is not a part of people the model knows ({})", parts.join(", ")))
    })
}

/// The person a People shape is of, from a click `at: [x, y]` (normalized) on the active photo;
/// none (everyone) without it.
fn people_pick(s: &Session, p: &Value, c: &str) -> Result<Option<lightcraft_develop::PersonPick>> {
    let Some(at) = p.get("at") else { return Ok(None) };
    let at = at.as_array().and_then(|a| Some(Point::new(a.first()?.as_f64()?, a.get(1)?.as_f64()?))).ok_or_else(|| bad(c, "`at` must be [x, y]"))?;
    if !(0.0..=1.0).contains(&at.x) || !(0.0..=1.0).contains(&at.y) {
        return Err(bad(c, "the point is outside the photo"));
    }
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    crate::quickseg::people::pick_at(s, id, at).map(Some).map_err(ai_err)
}

/// Gives a new People shape the person a click `at` picks.
fn with_pick(s: &Session, shape: &mut MaskShape, p: &Value, c: &str) -> Result<()> {
    if let MaskShape::People { pick, .. } = shape {
        *pick = people_pick(s, p, c)?;
    }
    Ok(())
}

/// What a new mask of `kind` is called before its number ("Subject" → "Subject 1").
fn name_prefix(kind: &str, shape: &MaskShape) -> &'static str {
    match kind {
        "empty" => "Empty Layer",
        "water" => "Water",
        "foliage" => "Foliage",
        "mountain" => "Mountain",
        "building" => "Building",
        _ => lightcraft_develop::kind_of(shape).label,
    }
}

/// Whether `name` is the one `mask.add {kind: "empty"}` gave a mask ("Empty Layer 2").
fn is_placeholder(name: &str) -> bool {
    name.strip_prefix("Empty Layer ").is_some_and(|n| n.parse::<u32>().is_ok())
}

/// `prefix` with the first number no mask in `masks` is named with.
fn numbered(masks: &[Mask], prefix: &str) -> String {
    let taken = |n: &u32| masks.iter().any(|m| m.name == format!("{prefix} {n}"));
    format!("{prefix} {}", (1..).find(|n| !taken(n)).unwrap_or(1))
}

/// `[[x, y], …]` normalized points under `key`.
fn points(p: &Value, key: &str) -> Vec<Point> {
    p.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect())
        .unwrap_or_default()
}

/// `[[[x, y], [x, y]], …]` boxes (two opposite corners each) under `boxes`.
fn boxes(p: &Value) -> Vec<[Point; 2]> {
    p.get("boxes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|b| {
                    let corner = |i: usize| Some(Point::new(b.get(i)?.get(0)?.as_f64()?, b.get(i)?.get(1)?.as_f64()?));
                    Some([corner(0)?, corner(1)?])
                })
                .take(MAX_CLICKS)
                .collect()
        })
        .unwrap_or_default()
}

/// A segmentation passed in (`seg`: a stored or replayed AI mask; the model isn't needed).
fn seg_param(p: &Value) -> Option<lightcraft_develop::SegMask> {
    p.get("seg").and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// What a new AI shape still needs once it is added.
enum Later {
    Nothing,
    /// Background mode: these Object clicks and boxes are segmented on the worker.
    Clicks(Vec<Point>, Vec<Point>, Vec<[Point; 2]>),
}

/// Compute the segmentation of a new Object shape with clicks or boxes — or, in background mode,
/// say what to queue. An Object without them stays empty until the photo is clicked (the photo is
/// analyzed meanwhile). A Prompt is refused here when it names no part or SAM 3 cannot run; the
/// quick models compute it. Shapes given with their `seg` need no model.
fn resolve_ai(s: &mut Session, shape: &mut MaskShape, c: &str) -> Result<Later> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let background = s.segmenter.background;
    match shape {
        MaskShape::Object { seg: Some(_), .. } | MaskShape::Prompt { seg: Some(_), .. } | MaskShape::People { seg: Some(_), .. } => {}
        MaskShape::Object { hint, exclude, boxes, .. } if (!hint.is_empty() || !boxes.is_empty()) && background => {
            s.object_model().map_err(ai_err)?;
            return Ok(Later::Clicks(std::mem::take(hint), std::mem::take(exclude), std::mem::take(boxes)));
        }
        MaskShape::Object { hint, exclude, boxes, seg, .. } if !hint.is_empty() || !boxes.is_empty() => {
            *seg = Some(s.segment_clicks(id, &clicks_of(hint, exclude), boxes).map_err(ai_err)?);
        }
        MaskShape::Object { .. } => {
            // the clicks come later: refuse an Object mask that could never be computed (no
            // model) rather than leave an empty one; in the app, analyze the photo meanwhile
            s.object_model().map_err(ai_err)?;
            if background {
                s.segment_prepare(id).map_err(ai_err)?;
            }
        }
        MaskShape::Prompt { text, .. } => s.parts_ready(text).map_err(ai_err)?,
        MaskShape::People { parts, seg: None, .. } => s.parts_ready(&parts.join(", ")).map_err(ai_err)?,
        _ => {}
    }
    Ok(Later::Nothing)
}

/// Queue what a new AI component (component `comp` of mask `mask`) still needs.
fn queue_later(s: &mut Session, later: Later, mask: u32, comp: usize, mut out: Value) -> Result<Value> {
    if let Later::Clicks(hint, exclude, boxes) = later {
        let id = s.active().ok_or_else(|| ai_err("no active photo"))?;
        s.segment_clicks_later(id, (mask, comp), hint, exclude, boxes, false).map_err(ai_err)?;
        out["pending"] = json!(true);
    }
    Ok(out)
}

/// AI mask failures are shown as they are (not as "invalid parameters").
fn ai_err(msg: impl Into<String>) -> crate::EngineError {
    crate::EngineError::Other(msg.into())
}

fn masks_edit(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut Vec<Mask>, &mut Option<u32>) -> Result<()>) -> Result<Value> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let original = s.develop_of(id).unwrap_or_default();
    let mut d = (*original).clone();
    let mut active = s.active_mask;
    f(&mut d.masks, &mut active)?;
    let label =
        if matches!(c, "mask.adjust" | "mask.brushStroke" | "mask.update" | "mask.setOpacity" | "mask.refine" | "mask.visible" | "mask.invert") {
            d.masks
                .iter()
                .find(|m| original.masks.iter().find(|old| old.id == m.id) != Some(*m))
                .map(|m| format!("{label} – {}", m.name))
                .unwrap_or_else(|| label.to_string())
        } else {
            label.to_string()
        };
    s.set_develop(id, d, &label)?;
    s.active_mask = active;
    Ok(json!({"activeMask": active}))
}

/// The white balance in effect on photo `id` (temperature, tint): what a layer's white balance
/// starts from.
pub(crate) fn global_wb(s: &Session, id: crate::PhotoId) -> (f64, f64) {
    let d = s.develop_of(id).unwrap_or_default();
    lightcraft_pipeline::local::effective_wb(&s.source_info(id), &d)
}

fn opt_mask_id(p: &Value, c: &str) -> Result<Option<u32>> {
    match p.get("id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().and_then(|n| u32::try_from(n).ok()).map(Some).ok_or_else(|| bad(c, "`id` must be a mask id")),
    }
}

fn mask_id(p: &Value, active: Option<u32>, c: &str) -> Result<u32> {
    opt_mask_id(p, c)?.or(active).ok_or_else(|| bad(c, "no mask selected (give `id`)"))
}

fn find(masks: &mut [Mask], id: u32, c: &str) -> Result<usize> {
    masks.iter().position(|m| m.id == id).ok_or_else(|| bad(c, format!("no mask {id}")))
}

/// The normalized image point `{x, y}` of a click, inside the photo.
fn point_param(p: &Value, c: &str) -> Result<Point> {
    let at = Point::new(super::f64_req(p, "x", c)?, super::f64_req(p, "y", c)?);
    if !(0.0..=1.0).contains(&at.x) || !(0.0..=1.0).contains(&at.y) {
        return Err(bad(c, "the point is outside the photo"));
    }
    Ok(at)
}

/// The component a pick corrects: `component` when given (it must be of the kind `is` matches),
/// else the mask's last of that kind (`what` names it in the refusals).
fn picked_component(m: &Mask, p: &Value, is: fn(&MaskShape) -> bool, what: &str, c: &str) -> Result<usize> {
    match optional_index(p, "component", c)? {
        Some(k) if m.components.get(k).is_some_and(|x| is(&x.shape)) => Ok(k),
        Some(k) => Err(bad(c, format!("component {k} is not {what}"))),
        None => m.components.iter().rposition(|x| is(&x.shape)).ok_or_else(|| bad(c, format!("the mask has no {what} (add one first)"))),
    }
}

/// The clicks and boxes of the selected mask's Object selection (`component`, else its last
/// Object component), with those still on their way to the model.
fn object_picks(s: &Session, p: &Value, c: &str) -> Result<crate::segment::PendingClicks> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let mid = mask_id(p, s.active_mask, c)?;
    let d = s.develop_of(id).unwrap_or_default();
    let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| bad(c, format!("no mask {mid}")))?;
    let k = picked_component(m, p, |x| matches!(x, MaskShape::Object { .. }), "an Object selection", c)?;
    let Some(MaskShape::Object { hint, exclude, boxes, .. }) = m.components.get(k).map(|x| &x.shape) else {
        return Err(bad(c, "not an Object component"));
    };
    let mut o = crate::segment::PendingClicks { photo: id, mask: mid, comp: k, hint: hint.clone(), exclude: exclude.clone(), boxes: boxes.clone() };
    if let Some(pending) = s.segmenter.pending_clicks().filter(|q| (q.photo, q.mask, q.comp) == (id, mid, k)) {
        o = pending.clone();
    }
    Ok(o)
}

/// Refuses one more pick when `o` holds [`MAX_CLICKS`] already (`replacing`: the pick takes the
/// place of one of them, the box still being dragged).
fn room_for_pick(o: &crate::segment::PendingClicks, replacing: bool) -> Result<()> {
    if o.hint.len() + o.exclude.len() + o.boxes.len() - usize::from(replacing) >= MAX_CLICKS {
        return Err(ai_err(format!("an Object selection takes at most {MAX_CLICKS} clicks; start a new one")));
    }
    Ok(())
}

/// Selects the object `o`'s clicks and boxes pick: queued in background mode, else here and now
/// (one undo step, or part of a dragged box's). `live`: a box still being dragged.
fn pick_object(s: &mut Session, o: crate::segment::PendingClicks, live: bool, mut out: Value, c: &str) -> Result<Value> {
    let (id, at) = (o.photo, (o.mask, o.comp));
    let picked = !o.hint.is_empty() || !o.boxes.is_empty();
    if s.segmenter.background && picked {
        s.segment_clicks_later(id, at, o.hint, o.exclude, o.boxes, live).map_err(ai_err)?;
        out["pending"] = json!(true);
        return Ok(out);
    }
    let seg = if picked { Some(s.segment_clicks(id, &clicks_of(&o.hint, &o.exclude), &o.boxes).map_err(ai_err)?) } else { None };
    masks_edit(s, c, crate::segment::OBJECT_LABEL, |masks, _| {
        let i = find(masks, at.0, c)?;
        if let Some(MaskShape::Object { edge, .. }) = masks[i].components.get(at.1).map(|x| x.shape.clone()) {
            masks[i].components[at.1].shape = MaskShape::Object { hint: o.hint, exclude: o.exclude, boxes: o.boxes, seg, detail: vec![], edge };
        }
        Ok(())
    })?;
    if !live && s.interaction.as_ref().is_some_and(|i| i.label == crate::segment::OBJECT_LABEL) {
        s.end_interaction()?;
    }
    Ok(out)
}

/// The on-device model `model` names.
fn on_device_spec(p: &Value, c: &str) -> Result<&'static li_seg::ModelSpec> {
    let id = str_param(p, "model").ok_or_else(|| bad(c, "missing model"))?;
    li_seg::spec(id).ok_or_else(|| bad(c, format!("no on-device model `{id}`")))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mask.add",
            "Create New Mask",
            [],
            None,
            "{kind: full|empty|brush|linear|radial|sky|landscape|water|foliage|mountain|building|subject|background|depth|luminanceRange|colorRange|object|people|prompt, ...shape params (start/end, center/rx/ry/angle/feather, lo/hi…; object: points/exclude [[x,y],…], boxes [[[x,y],[x,y]],…]; prompt: text, parts of people (person, face, skin, hair, top, all clothing…, comma-separated); sky/water/foliage/mountain/building/subject/background/depth/object/prompt: seg? a stored segmentation, no model needed), name?} — object needs SAM 2.1 (Object Selection), people (phrase: a part of people, face, hair, upper body clothing…; at?: [x, y] a click on the person it is of, from mask.people.find, else everyone) and prompt the SAM 3 people model on ONNX Runtime; in the app they return {aiPending} and are filled when found; a People shape whose person is not settled returns {ask: {faces, guess, someoneElse}} and selects nothing. A sky with none in the photo is not added ({empty: true}). A new model-made mask gets Refine Edges 30",
            has_active,
            |s, p| {
                let kind = str_param(p, "kind").unwrap_or("radial").to_string();
                let mut shape = shape_from(&kind, p, "mask.add")?;
                with_pick(s, &mut shape, p, "mask.add")?;
                let later = resolve_ai(s, &mut shape, "mask.add")?;
                // local-image: Subject / Background / Sky / Depth / People / Describe from the quick models when installed.
                let quick = s.active().map(|id| s.quick_start(id, &mut shape));
                if crate::quickseg::no_sky(&shape) {
                    return Ok(json!({"empty": true}));
                }
                let label = match kind.as_str() {
                    "full" => "New Filled Layer",
                    "empty" => "New Empty Layer",
                    _ => "Add Mask",
                };
                let name = str_param(p, "name").map(str::to_string).unwrap_or_else(|| {
                    let masks = s.active().and_then(|id| s.develop_of(id)).map(|d| d.masks.clone()).unwrap_or_default();
                    numbered(&masks, name_prefix(&kind, &shape))
                });
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                let refine = if crate::quickseg::is_model_mask(&shape) { crate::quickseg::MODEL_EDGE_REFINE } else { 0.0 };
                let mut out = masks_edit(s, "mask.add", label, |masks, active| {
                    masks.push(Mask {
                        id: next,
                        name,
                        components: if kind == "empty" {
                            vec![]
                        } else {
                            vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }]
                        },
                        refine,
                        ..Default::default()
                    });
                    *active = Some(next);
                    Ok(())
                })?;
                if let (Some(quick), Some(id)) = (quick, s.active()) {
                    quick.report(&mut out);
                    s.note_ask(id, (next, 0), &quick);
                    if let crate::quickseg::QuickStart::Later(run) = quick {
                        s.quick_segment_later(id, vec![(next, 0, *run)], true);
                    }
                }
                queue_later(s, later, next, 0, out)
            }
        ),
        cmd!(
            "mask.addComponent",
            "Add/Subtract/Intersect Mask",
            [],
            None,
            "{id?: maskId, op: add|subtract|intersect, kind, ...shape params (as mask.add)} — a mask's first shape always adds, and an Empty Layer's placeholder name becomes the shape's (\"Subject 1\")",
            has_active,
            |s, p| {
                let kind = str_param(p, "kind").unwrap_or("brush").to_string();
                let op: MaskOp =
                    serde_json::from_value(p.get("op").cloned().unwrap_or(json!("add"))).map_err(|e| bad("mask.addComponent", e.to_string()))?;
                let active = s.active_mask;
                let mid = mask_id(p, active, "mask.addComponent")?;
                let id = s.active().ok_or_else(|| bad("mask.addComponent", "no active photo"))?;
                if !s.develop_of(id).is_some_and(|d| d.masks.iter().any(|m| m.id == mid)) {
                    return Err(bad("mask.addComponent", format!("no mask {mid}")));
                }
                let mut shape = shape_from(&kind, p, "mask.addComponent")?;
                with_pick(s, &mut shape, p, "mask.addComponent")?;
                let later = resolve_ai(s, &mut shape, "mask.addComponent")?;
                let quick = s.quick_start(id, &mut shape);
                if crate::quickseg::no_sky(&shape) {
                    return Ok(json!({"empty": true}));
                }
                let mut comp = 0;
                let model_made = crate::quickseg::is_model_mask(&shape);
                let prefix = name_prefix(&kind, &shape);
                let mut out = masks_edit(s, "mask.addComponent", "Edit Mask", |masks, _| {
                    let i = find(masks, mid, "mask.addComponent")?;
                    // a mask's first shape adds, whatever the op asked; a placeholder name takes its kind's
                    let first = masks[i].components.is_empty();
                    if first && is_placeholder(&masks[i].name) {
                        masks[i].name = numbered(masks, prefix);
                    }
                    let op = if first { MaskOp::Add } else { op };
                    masks[i].components.push(MaskComponent { enabled: true, name: None, op, invert: bool_or(p, "invert", false), shape });
                    comp = masks[i].components.len() - 1;
                    // an empty layer's first model-made shape: refined as a new model mask would be
                    if comp == 0 && model_made && masks[i].refine == 0.0 {
                        masks[i].refine = crate::quickseg::MODEL_EDGE_REFINE;
                    }
                    Ok(())
                })?;
                quick.report(&mut out);
                s.note_ask(id, (mid, comp), &quick);
                if let crate::quickseg::QuickStart::Later(run) = quick {
                    s.quick_segment_later(id, vec![(mid, comp, *run)], true);
                }
                queue_later(s, later, mid, comp, out)
            }
        ),
        cmd!(
            "mask.brushStroke",
            "Brush Stroke",
            [],
            None,
            "{id?: maskId, component?: index of the brush component to paint into (default: the last one that is on and unnamed, else a new one), points: [[x,y],…] normalized, size?: fraction of long edge (0.03), feather?, flow?, density?, erase?: bool, autoMask?: bool}",
            has_active,
            |s, p| {
                let pts: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad("mask.brushStroke", "missing points"))?
                    .iter()
                    .filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?)))
                    .collect();
                let d = BrushStroke::default();
                let stroke = BrushStroke {
                    points: pts,
                    size: f64_or(p, "size", d.size),
                    feather: f64_or(p, "feather", d.feather),
                    flow: f64_or(p, "flow", d.flow),
                    density: f64_or(p, "density", d.density),
                    erase: bool_or(p, "erase", false),
                    auto_mask: bool_or(p, "autoMask", false),
                };
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                let want = opt_mask_id(p, "mask.brushStroke")?.or(s.active_mask);
                let named = optional_index(p, "component", "mask.brushStroke")?;
                masks_edit(s, "mask.brushStroke", "Brush", |masks, active| {
                    let i = match want.and_then(|m| masks.iter().position(|x| x.id == m)) {
                        Some(i) => i,
                        None => {
                            masks.push(Mask { id: next, name: format!("Mask {next}"), ..Default::default() });
                            *active = Some(next);
                            masks.len() - 1
                        }
                    };
                    let m = &mut masks[i];
                    let k = match named {
                        Some(k) if matches!(m.components.get(k), Some(c) if matches!(c.shape, MaskShape::Brush { .. })) => Some(k),
                        Some(_) => return Err(bad("mask.brushStroke", "the component is not a brush")),
                        None => m.brush_target(),
                    };
                    if let Some(MaskShape::Brush { strokes }) = k.map(|k| &mut m.components[k].shape) {
                        strokes.push(stroke);
                    } else {
                        let first = m.components.is_empty();
                        m.components.push(MaskComponent {
                            enabled: true,
                            name: None,
                            op: MaskOp::Add,
                            invert: false,
                            shape: MaskShape::Brush { strokes: vec![stroke] },
                        });
                        if first && is_placeholder(&masks[i].name) {
                            masks[i].name = numbered(masks, "Brush");
                        }
                    }
                    Ok(())
                })
            }
        ),
        cmd!("mask.update", "Update Mask Shape", [], None, "{id?, component?: index (0), shape: MaskShape JSON}", has_active, |s, p| {
            let mut shape: MaskShape =
                serde_json::from_value(p.get("shape").cloned().unwrap_or_default()).map_err(|e| bad("mask.update", e.to_string()))?;
            if let MaskShape::ColorRange { samples, .. } = &mut shape {
                samples.truncate(MAX_COLOR_RANGE_SAMPLES);
            }
            let comp = optional_index(p, "component", "mask.update")?.unwrap_or(0);
            let mid = mask_id(p, s.active_mask, "mask.update")?;
            masks_edit(s, "mask.update", "Edit Mask", |masks, _| {
                let i = find(masks, mid, "mask.update")?;
                let c = masks[i].components.get_mut(comp).ok_or_else(|| bad("mask.update", "no such component"))?;
                c.shape = shape;
                Ok(())
            })
        }),
        cmd!(
            "mask.sampleColor",
            "Sample Mask Color",
            [],
            None,
            "{x, y: normalized image point, add?: bool (⇧: add to the samples, max 5), id?, component?} — the colour range of the selected mask (its first colour-range component) samples the colour there → {samples}",
            has_active,
            |s, p| {
                let c = "mask.sampleColor";
                let (x, y) = (super::f64_req(p, "x", c)?, super::f64_req(p, "y", c)?);
                let add = p.get("add").and_then(Value::as_bool).unwrap_or(false);
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let src = s.source_now(id, crate::media::SourceLevel::Thumb).map_err(|e| bad(c, e))?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let req = lightcraft_pipeline::RenderRequest::fit(384, 384);
                let lab = lightcraft_pipeline::color_range_sample(&src, &info, &d, &req, lightcraft_geom::Point::new(x, y))
                    .ok_or_else(|| bad(c, "the point is outside the photo"))?;
                let mid = mask_id(p, s.active_mask, c)?;
                let comp = optional_index(p, "component", c)?;
                let mut out = Vec::new();
                masks_edit(s, c, "Color Range", |masks, _| {
                    let i = find(masks, mid, c)?;
                    let k = comp
                        .or_else(|| masks[i].components.iter().position(|x| matches!(x.shape, MaskShape::ColorRange { .. })))
                        .ok_or_else(|| bad(c, "the mask has no colour range"))?;
                    let Some(MaskShape::ColorRange { samples, .. }) = masks[i].components.get_mut(k).map(|x| &mut x.shape) else {
                        return Err(bad(c, "not a colour range component"));
                    };
                    if !add {
                        samples.clear();
                    }
                    if samples.len() < 5 {
                        samples.push(lab);
                    }
                    out = samples.clone();
                    Ok(())
                })?;
                Ok(json!({"samples": out}))
            }
        ),
        cmd!(
            "mask.objectPoint",
            "Add Object Click",
            [],
            None,
            "{x, y: normalized image point, exclude?: bool (right-click or ⌥-click: leave this part out), id?: maskId, component?: index} — a click on the selected mask's Object selection (`component`, else its last Object component); SAM 2.1 selects the object again → {include, exclude, pending?}",
            has_active,
            |s, p| {
                let c = "mask.objectPoint";
                let at = point_param(p, c)?;
                let exclude = bool_or(p, "exclude", false);
                let mut o = object_picks(s, p, c)?;
                room_for_pick(&o, false)?;
                if exclude {
                    o.exclude.push(at)
                } else {
                    o.hint.push(at)
                }
                let out = json!({"include": o.hint.len(), "exclude": o.exclude.len()});
                pick_object(s, o, false, out, c)
            }
        ),
        cmd!(
            "mask.objectBox",
            "Add Object Box",
            [],
            None,
            "{from: [x, y], to: [x, y]: opposite corners (normalized), live: bool (true while the box is dragged: it replaces the last live box; false commits it), id?: maskId, component?: index} — a box round the object of the selected mask's Object selection (`component`, else its last); SAM 2.1 selects it. A dragged box is one undo step → {boxes, pending?}",
            has_active,
            |s, p| {
                let c = "mask.objectBox";
                let corner = |key| point(p, key).filter(|q| (0.0..=1.0).contains(&q.x) && (0.0..=1.0).contains(&q.y));
                let (from, to) = corner("from").zip(corner("to")).ok_or_else(|| bad(c, "give `from` and `to` inside the photo"))?;
                let live = bool_or(p, "live", false);
                let mut o = object_picks(s, p, c)?;
                let at = (o.photo, o.mask, o.comp);
                room_for_pick(&o, s.segmenter.replaces_live_box(at, &o.boxes))?;
                s.segmenter.place_box(at, &mut o.boxes, [from, to], live);
                let began = live && s.interaction.as_ref().is_none_or(|i| i.label != crate::segment::OBJECT_LABEL);
                if began {
                    s.begin_interaction(crate::segment::OBJECT_LABEL)?;
                }
                let out = json!({"boxes": o.boxes.len()});
                let r = pick_object(s, o, live, out, c);
                if r.is_err() && began {
                    // the drag's step never got its first box
                    s.cancel_interaction()?;
                }
                r
            }
        ),
        cmd!(
            "mask.skyPoint",
            "Pick Sky",
            [],
            None,
            "{x, y: normalized image point, exclude?: bool (right-click or ⌥-click: this is not sky), id?: maskId, component?: index} — a click that corrects the selected mask's Sky (`component`, else its last Sky component): sky the model missed, or what is not sky; the sky is found again → {hint, exclude, pending?}",
            has_active,
            |s, p| {
                let c = "mask.skyPoint";
                let at = point_param(p, c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mid = mask_id(p, s.active_mask, c)?;
                let d = s.develop_of(id).unwrap_or_default();
                let m = d.masks.iter().find(|m| m.id == mid).ok_or_else(|| bad(c, format!("no mask {mid}")))?;
                let k = picked_component(m, p, |x| matches!(x, MaskShape::Sky { .. }), "a Sky", c)?;
                let Some(MaskShape::Sky { hint, exclude, .. }) = m.components.get(k).map(|x| &x.shape) else {
                    return Err(bad(c, "not a Sky component"));
                };
                let (mut hint, mut exclude) = (hint.clone(), exclude.clone());
                if hint.len() + exclude.len() >= MAX_CLICKS {
                    return Err(ai_err(format!("a Sky takes at most {MAX_CLICKS} picks")));
                }
                if bool_or(p, "exclude", false) {
                    exclude.push(at)
                } else {
                    hint.push(at)
                }
                let mut out = json!({"hint": hint.len(), "exclude": exclude.len()});
                let mut shape = MaskShape::Sky { seg: None, hint, exclude };
                let quick = s.quick_start(id, &mut shape);
                if let crate::quickseg::QuickStart::Now(crate::quickseg::Quick::Nothing) = quick {
                    return Err(ai_err("the sky model is not installed: download Sky in Preferences › AI › On-device Tools"));
                }
                masks_edit(s, c, "Pick Sky", |masks, _| {
                    let i = find(masks, mid, c)?;
                    masks[i].components[k].shape = shape;
                    Ok(())
                })?;
                quick.report(&mut out);
                if let crate::quickseg::QuickStart::Later(run) = quick {
                    s.quick_segment_later(id, vec![(mid, k, *run)], true);
                    out["pending"] = json!(true);
                }
                Ok(out)
            }
        ),
        cmd!(
            query "segment.prepare",
            "Prepare AI Masks",
            [],
            None,
            "{} — load SAM 2.1 and embed the active photo in the background, so Object clicks are instant → {busy}",
            has_active,
            |s, _| {
                let c = "segment.prepare";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                s.segment_prepare(id).map_err(ai_err)?;
                Ok(json!({"busy": s.segmenter.busy()}))
            }
        ),
        cmd!(
            "mask.refine",
            "Refine Mask Edges",
            [],
            None,
            "{id?, value: 0..100} — the mask's edges snap to the photo's (guided filter; rendered on the CPU)",
            has_active,
            |s, p| {
                let v = f64_or(p, "value", 0.0).clamp(0.0, 100.0);
                let mid = mask_id(p, s.active_mask, "mask.refine")?;
                masks_edit(s, "mask.refine", "Refine Edges", |masks, _| {
                    let i = find(masks, mid, "mask.refine")?;
                    masks[i].refine = v;
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.adjust",
            "Set Mask Adjustments",
            [],
            None,
            "{id?, values: {exposure, contrast, highlights, shadows, whites, blacks, temp, tint, texture, clarity, dehaze, hue, saturation, sharpness, noise, moire, defringe, color_hue, color_sat, amount}}",
            has_active,
            |s, p| {
                let vals = p.get("values").cloned().ok_or_else(|| bad("mask.adjust", "missing values"))?;
                let mid = mask_id(p, s.active_mask, "mask.adjust")?;
                masks_edit(s, "mask.adjust", "Mask Adjustment", |masks, _| {
                    let i = find(masks, mid, "mask.adjust")?;
                    let mut v = serde_json::to_value(masks[i].adjust).unwrap_or_default();
                    lightcraft_develop::presets::deep_merge(&mut v, &vals);
                    let a: LocalAdjustments = serde_json::from_value(v).map_err(|e| bad("mask.adjust", e.to_string()))?;
                    masks[i].adjust = clamp_local(a);
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.setTools",
            "Set Layer Tools",
            [],
            None,
            "{id?, tools?: partial settings JSON of the layer's tools (keys wb, light, curve, color, mixer, point_colors, treatment, bw_mix, grading, effects, vignette, grain, detail; merged like a preset; a key set to null drops that section), values?: {controlId: number} (as develop.set: light.exposure, mixer.blue.sat, pointColor.0.hueShift…), label?} — any develop tool on a mask (a Capture One-style layer); values are relative to the photo's (white balance: the layer's own white) → {tools}",
            has_active,
            |s, p| {
                let c = "mask.setTools";
                let mut vals: Vec<(String, f64)> = Vec::new();
                if let Some(o) = p.get("values").and_then(Value::as_object) {
                    for (k, v) in o {
                        vals.push((k.clone(), v.as_f64().ok_or_else(|| bad(c, format!("`{k}` must be a number")))?));
                    }
                }
                let partial = p.get("tools").cloned();
                if vals.is_empty() && partial.is_none() {
                    return Err(bad(c, "give `tools` (partial settings) or `values` ({controlId: number})"));
                }
                let label = match (str_param(p, "label"), vals.as_slice()) {
                    (Some(l), _) => l.to_string(),
                    (None, [(k, _)]) => lightcraft_develop::controls::find(k).map(|x| x.label).unwrap_or("Layer Adjustment").to_string(),
                    _ => "Layer Adjustment".into(),
                };
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let wb = global_wb(s, id);
                let mid = mask_id(p, s.active_mask, c)?;
                let label = s.layer_label(&label, Some(mid));
                let mut tools = Value::Null;
                masks_edit(s, c, &label, |masks, _| {
                    let i = find(masks, mid, c)?;
                    let mut t = masks[i].tools.clone();
                    if let Some(partial) = &partial {
                        t = t.merged(wb, partial).map_err(|e| bad(c, e))?;
                    }
                    if !vals.is_empty() {
                        t = t.set_controls(wb, &vals).map_err(|e| bad(c, e))?;
                    }
                    tools = serde_json::to_value(&t).unwrap_or_default();
                    masks[i].tools = t;
                    Ok(())
                })?;
                Ok(json!({"tools": tools}))
            }
        ),
        cmd!("mask.setOpacity", "Set Layer Opacity", [], None, "{id?, value: 0..100} — fades everything the mask does", has_active, |s, p| {
            let c = "mask.setOpacity";
            let v = super::f64_req(p, "value", c)?;
            if !v.is_finite() {
                return Err(bad(c, "value must be a number"));
            }
            let mid = mask_id(p, s.active_mask, c)?;
            masks_edit(s, c, "Layer Opacity", |masks, _| {
                let i = find(masks, mid, c)?;
                masks[i].opacity = v.clamp(0.0, 100.0);
                Ok(())
            })
        }),
        cmd!(
            "mask.resetTools",
            "Reset Layer",
            [],
            None,
            "{id?, section?: a layer tools key (light, curve, …)} — without `section`: drops every layer tool, resets the local sliders (keeping the amount) and the opacity",
            has_active,
            |s, p| {
                let c = "mask.resetTools";
                let mid = mask_id(p, s.active_mask, c)?;
                let section = str_param(p, "section").map(str::to_string);
                let label = if section.is_some() { "Reset Layer Section" } else { "Reset Layer" };
                masks_edit(s, c, label, |masks, _| {
                    let i = find(masks, mid, c)?;
                    let m = &mut masks[i];
                    match &section {
                        Some(k) => {
                            if ["vignette", "grain", "treatment", "bw_mix"].contains(&k.as_str()) {
                                return Err(bad(c, "this tool applies to Background only"));
                            }
                            if !m.tools.clear(k) {
                                return Err(bad(c, format!("`{k}` is not a layer tool")));
                            }
                        }
                        None => {
                            m.tools = Default::default();
                            m.adjust = LocalAdjustments { amount: m.adjust.amount, ..Default::default() };
                            m.opacity = 100.0;
                        }
                    }
                    Ok(())
                })
            }
        ),
        cmd!("mask.select", "Select Mask", [], None, "{id|null}", has_active, |s, p| {
            s.active_mask = opt_mask_id(p, "mask.select")?;
            ok()
        }),
        cmd!("mask.delete", "Delete Mask", [], None, "{id?}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.delete")?;
            masks_edit(s, "mask.delete", "Delete Mask", |masks, active| {
                let i = find(masks, mid, "mask.delete")?;
                masks.remove(i);
                if *active == Some(mid) {
                    *active = None;
                }
                Ok(())
            })
        }),
        cmd!("mask.deleteAll", "Delete All Masks", [], None, "{}", has_active, |s, _| {
            masks_edit(s, "mask.deleteAll", "Delete All Masks", |masks, active| {
                masks.clear();
                *active = None;
                Ok(())
            })
        }),
        cmd!("mask.rename", "Rename Mask", [], None, "{id?, name}", has_active, |s, p| {
            let name = str_param(p, "name").ok_or_else(|| bad("mask.rename", "missing name"))?.to_string();
            let mid = mask_id(p, s.active_mask, "mask.rename")?;
            masks_edit(s, "mask.rename", "Rename Mask", |masks, _| {
                let i = find(masks, mid, "mask.rename")?;
                masks[i].name = name;
                Ok(())
            })
        }),
        cmd!("mask.invert", "Invert Mask", [], None, "{id?}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.invert")?;
            masks_edit(s, "mask.invert", "Invert Mask", |masks, _| {
                let i = find(masks, mid, "mask.invert")?;
                masks[i].invert = !masks[i].invert;
                Ok(())
            })
        }),
        cmd!("mask.visible", "Show/Hide Mask", [], None, "{id?, visible?: bool}", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.visible")?;
            masks_edit(s, "mask.visible", "Toggle Mask", |masks, _| {
                let i = find(masks, mid, "mask.visible")?;
                masks[i].visible = bool_or(p, "visible", !masks[i].visible);
                Ok(())
            })
        }),
        cmd!(
            "mask.duplicate",
            "Duplicate Mask",
            [],
            None,
            "{id?, invert?: bool (Duplicate and Invert)} — the copy goes right after the original and is selected",
            has_active,
            |s, p| {
                let mid = mask_id(p, s.active_mask, "mask.duplicate")?;
                let invert = bool_or(p, "invert", false);
                let next = s.active().and_then(|id| s.develop_of(id)).map(|d| d.next_mask_id()).unwrap_or(1);
                let label = if invert { "Duplicate and Invert Mask" } else { "Duplicate Mask" };
                masks_edit(s, "mask.duplicate", label, |masks, active| {
                    let i = find(masks, mid, "mask.duplicate")?;
                    let mut m = masks[i].clone();
                    m.id = next;
                    m.name = format!("{} copy", m.name);
                    if invert {
                        m.invert = !m.invert;
                    }
                    masks.insert(i + 1, m);
                    *active = Some(next);
                    Ok(())
                })
            }
        ),
        cmd!(
            "mask.component",
            "Edit Mask Component",
            [],
            None,
            "{id?, component: index, action: invert|duplicate|delete|rename|op|enabled, name? (rename; empty clears), op?: add|subtract|intersect, enabled?: bool} — one component of a mask (deleting the last one deletes the mask; one that is off is left out of it)",
            has_active,
            |s, p| {
                let c = "mask.component";
                let mid = mask_id(p, s.active_mask, c)?;
                let k = optional_index(p, "component", c)?.ok_or_else(|| bad(c, "missing component"))?;
                let action = str_param(p, "action").ok_or_else(|| bad(c, "missing action"))?.to_string();
                let op: Option<MaskOp> = match p.get("op") {
                    Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| bad(c, e.to_string()))?),
                    None => None,
                };
                let label = match action.as_str() {
                    "invert" => "Invert Component",
                    "duplicate" => "Duplicate Component",
                    "delete" => "Delete Component",
                    "rename" => "Rename Component",
                    "op" => "Change Component Mode",
                    "enabled" => "Turn Component On/Off",
                    a => return Err(bad(c, format!("unknown action {a:?} (invert|duplicate|delete|rename|op|enabled)"))),
                };
                masks_edit(s, c, label, |masks, active| {
                    let i = find(masks, mid, c)?;
                    let comps = &mut masks[i].components;
                    let comp = comps.get_mut(k).ok_or_else(|| bad(c, "no such component"))?;
                    match action.as_str() {
                        "invert" => comp.invert = !comp.invert,
                        "rename" => comp.name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string),
                        "op" => comp.op = op.ok_or_else(|| bad(c, "missing op"))?,
                        "enabled" => comp.enabled = p.get("enabled").and_then(Value::as_bool).ok_or_else(|| bad(c, "missing enabled"))?,
                        "duplicate" => {
                            let copy = comp.clone();
                            comps.insert(k + 1, copy);
                        }
                        _ => {
                            comps.remove(k);
                            if comps.is_empty() {
                                masks.remove(i);
                                if *active == Some(mid) {
                                    *active = None;
                                }
                            }
                        }
                    }
                    Ok(())
                })
            }
        ),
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
            "{} — the People components on the active photo whose person is not settled there (pasted or synced onto someone else, or a group): they select nothing until a person is picked → {asks: [{id, component, faces, guess, someoneElse}]}",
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
                Ok(json!({"asks": asks}))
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
                s.note_ask(id, (mid, k), &quick);
                if let crate::quickseg::QuickStart::Later(run) = quick {
                    s.quick_segment_later(id, vec![(mid, k, *run)], true);
                    out["pending"] = json!(true);
                }
                if p.get("at").is_some()
                    && let Some(offer) = s.offer_use_on_all(id, (mid, k), &carried)
                {
                    out["useOnAll"] = json!({"photos": offer.others.iter().map(|p| p.0).collect::<Vec<_>>(), "count": offer.others.len() + 1});
                }
                Ok(out)
            }
        ),
        cmd!(
            "mask.people.useOnAll",
            "Use Person on All",
            [],
            None,
            "{id?, component: index} — after mask.people.set offered useOnAll: each other photo that still holds the shape as it came takes the person picked here (one step on each) and is run again; on a photo where they cannot be told apart it asks → {photos: [ids]}",
            has_active,
            |s, p| {
                let c = "mask.people.useOnAll";
                let mid = mask_id(p, s.active_mask, c)?;
                let k = optional_index(p, "component", c)?.ok_or_else(|| bad(c, "missing component"))?;
                let photos = s.use_person_on_all((mid, k)).map_err(ai_err)?;
                Ok(json!({"photos": photos.iter().map(|p| p.0).collect::<Vec<_>>()}))
            }
        ),
        cmd!(
            "mask.retry",
            "Retry AI Mask",
            [],
            None,
            "{id?, component: index} — run the model again for a model-made component that has no selection (its run failed) → {pending?}",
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
                        s.quick_segment_later(id, vec![(mid, k, *run)], true);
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
            "{id} — take back the New Mask step that made mask `id` when nothing was added to it since (no shapes, its placeholder name, no other change): the step is dropped, not put on the redo list → {discarded}",
            has_active,
            |s, p| {
                let c = "mask.discardFresh";
                let mid = opt_mask_id(p, c)?.ok_or_else(|| bad(c, "missing id"))?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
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
            super::always,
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
            super::always,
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
            super::always,
            |_, p| {
                let spec = on_device_spec(p, "ai.model.cancel")?;
                Ok(json!({"cancelled": li_ai::download::jobs::cancel(&li_ai::download::jobs::on_device_key(spec.id))}))
            }
        ),
        cmd!("mask.move", "Move Mask", [], None, "{id?, to?: index (0 = top), delta?: ±n} — reorder the masks list", has_active, |s, p| {
            let mid = mask_id(p, s.active_mask, "mask.move")?;
            let mut masks = s.active().and_then(|id| s.develop_of(id)).map(|d| d.masks.clone()).unwrap_or_default();
            let i = find(&mut masks, mid, "mask.move")?;
            let to = match (p.get("to").and_then(Value::as_i64), p.get("delta").and_then(Value::as_i64)) {
                (Some(t), _) => t,
                // (an agent's delta can be anything: saturate rather than overflow)
                (None, Some(d)) => (i as i64).saturating_add(d),
                (None, None) => return Err(bad("mask.move", "give `to` (index) or `delta`")),
            }
            .clamp(0, masks.len() as i64 - 1) as usize;
            if to == i {
                return Ok(json!({"activeMask": s.active_mask}));
            }
            masks_edit(s, "mask.move", "Reorder Masks", |masks, _| {
                let i = find(masks, mid, "mask.move")?;
                let m = masks.remove(i);
                masks.insert(to, m);
                Ok(())
            })
        }),
        // Remove tool (spots)
        cmd!(
            "spot.findDust",
            "Find Dust Spots",
            [],
            None,
            "{sensitivity?: 0..100 (50), add?: bool (true)} — find sensor-dust spots (small soft dark spots on smooth areas) and add a heal spot on each (one undo step) → {spots: [{x, y, size}], added}",
            has_active,
            |s, p| {
                let c = "spot.findDust";
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                // the uncropped photo, so positions are the spots' own coordinates
                let job = s.render_job(id, 1600, 1600, false, false).ok_or_else(|| bad(c, "no photo"))?;
                let img = job.run().rendered.map_err(|e| bad(c, e))?.image;
                let found = lightcraft_pipeline::dust::detect(&img, f64_or(p, "sensitivity", 50.0) as f32);
                let out: Vec<Value> = found.iter().map(|d| json!({"x": d.x, "y": d.y, "size": d.radius})).collect();
                if !p.get("add").and_then(Value::as_bool).unwrap_or(true) || found.is_empty() {
                    return Ok(json!({"spots": out, "added": 0}));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let base = Spot::default();
                let hash = s.catalog.photo(id).map(|p| crate::enhance::source_hash(p));
                let source_settings = settings_for_source(&dd, hash.as_deref());
                let src = s.source_now(id, crate::media::SourceLevel::Thumb).ok();
                let info = s.source_info(id);
                let mut additions = Vec::with_capacity(found.len());
                for d in &found {
                    let mut spot = Spot {
                        mode: SpotMode::Heal,
                        points: vec![Point::new(d.x, d.y)],
                        size: d.radius.clamp(SPOT_SIZE.0, SPOT_SIZE.1),
                        feather: base.feather,
                        opacity: 100.0,
                        source_offset: None,
                        ..Default::default()
                    };
                    spot.source_offset =
                        src.as_ref().and_then(|src| lightcraft_pipeline::spots::pick_source(src, &info, &source_settings, &spot, None));
                    additions.push(spot);
                }
                dd.spots.extend(additions);
                s.set_develop(id, dd, "Find Dust Spots")?;
                Ok(json!({"spots": out, "added": found.len()}))
            }
        ),
        cmd!(
            "spot.add",
            "Add Remove Spot",
            [],
            None,
            "{mode?: remove|heal|clone|ai, points: [[x,y],…], size?: fraction of long edge, feather?, opacity?, source?: [dx,dy], seed?, wait?} — remove/heal without source use a local background patch job (no AI host; one undo step when ready) → {job}; clone and explicit source spots select the new spot → {index}. Camera Raw uses an editable inline heal. mode ai: points and/or polygon: [[x,y],…] (several lassos: one outline, filled non-zero) or mask: layer id, engine? (\"local\": local heal), seed?, wait? → {job}",
            has_active,
            |s, p| {
                let mode: SpotMode =
                    serde_json::from_value(p.get("mode").cloned().unwrap_or(json!("remove"))).map_err(|e| bad("spot.add", e.to_string()))?;
                if mode == SpotMode::Ai {
                    // local-image: generative removal, a background job (`enhance`)
                    return crate::enhance::cmds::add_ai(s, p);
                }
                let pts: Vec<Point> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?, q.get(1)?.as_f64()?))).collect())
                    .unwrap_or_default();
                if pts.is_empty() {
                    return Err(bad("spot.add", "missing points"));
                }
                let d = Spot::default();
                let mut spot = Spot {
                    mode,
                    points: pts,
                    size: f64_or(p, "size", d.size).clamp(SPOT_SIZE.0, SPOT_SIZE.1),
                    feather: f64_or(p, "feather", d.feather).clamp(0.0, 100.0),
                    opacity: f64_or(p, "opacity", d.opacity).clamp(0.0, 100.0),
                    source_offset: point(p, "source"),
                    ..Default::default()
                };
                let id = s.active().ok_or_else(|| bad("spot.add", "no active photo"))?;
                if matches!(mode, SpotMode::Remove | SpotMode::Heal) && spot.source_offset.is_none() && !s.is_ephemeral(id) {
                    // Persist the repaired pixels once through the same worker as AI Remove's
                    // local engine. Camera Raw keeps serializable inline spots in its descriptor.
                    let mut local = p.clone();
                    local["engine"] = json!(crate::enhance::remove::LOCAL);
                    return crate::enhance::cmds::add_ai(s, &local);
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                if mode == SpotMode::Clone && spot.source_offset.is_none() {
                    // resolve the automatic source now: it gets a pin and stays put at every size
                    spot.source_offset = pick_source(s, id, &dd, &spot, None);
                }
                dd.spots.push(spot);
                let n = dd.spots.len();
                s.set_develop(id, dd, "Remove")?;
                s.active_spot = Some(n - 1);
                Ok(json!({"index": n - 1}))
            }
        ),
        cmd!("spot.select", "Select Spot", [], None, "{index|null}", has_active, |s, p| {
            let n = spots_len(s);
            s.active_spot = match optional_index(p, "index", "spot.select")? {
                Some(i) if i < n => Some(i),
                Some(_) => return Err(bad("spot.select", "no such spot")),
                None => None,
            };
            Ok(json!({"activeSpot": s.active_spot}))
        }),
        cmd!(
            "spot.update",
            "Edit Spot",
            [],
            None,
            "{index? (the selected spot), move?: [dx,dy] (the target, normalized), source?: [dx,dy] (offset from the target), moveSource?: [dx,dy], size?, feather?, opacity?, mode?}",
            has_active,
            |s, p| {
                let c = "spot.update";
                let i = spot_index(s, p, c)?;
                crate::enhance::cmds::check_ai_update(s, i, p, c)?;
                let mode: Option<SpotMode> = match p.get("mode") {
                    Some(m) => Some(serde_json::from_value(m.clone()).map_err(|e| bad(c, e.to_string()))?),
                    None => None,
                };
                spots_edit(s, c, "Edit Spot", |spots| {
                    let sp = &mut spots[i];
                    if let Some(d) = point(p, "move") {
                        sp.points.iter_mut().for_each(|q| *q = Point::new(q.x + d.x, q.y + d.y));
                        // the source moves along (its offset is relative to the target)
                    }
                    if let Some(o) = point(p, "source") {
                        sp.source_offset = Some(o);
                    }
                    if let Some(d) = point(p, "moveSource") {
                        let o = sp.source_offset.unwrap_or(Point::new(0.0, 0.0));
                        sp.source_offset = Some(Point::new(o.x + d.x, o.y + d.y));
                    }
                    if let Some(v) = p.get("size").and_then(Value::as_f64) {
                        sp.size = v.clamp(SPOT_SIZE.0, SPOT_SIZE.1);
                    }
                    if let Some(v) = p.get("feather").and_then(Value::as_f64) {
                        sp.feather = v.clamp(0.0, 100.0);
                    }
                    if let Some(v) = p.get("opacity").and_then(Value::as_f64) {
                        sp.opacity = v.clamp(0.0, 100.0);
                    }
                    if let Some(m) = mode {
                        sp.mode = m;
                    }
                    Ok(())
                })?;
                Ok(json!({"index": i}))
            }
        ),
        cmd!(
            "spot.refreshSource",
            "Refresh Source",
            [],
            None,
            "{index? (the selected spot)} — picks the next-best source away from the current one",
            has_active,
            |s, p| {
                let c = "spot.refreshSource";
                let i = spot_index(s, p, c)?;
                crate::enhance::cmds::check_ai_update(s, i, p, c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let spot = dd.spots[i].clone();
                let next = pick_source(s, id, &dd, &spot, spot.source_offset).ok_or_else(|| bad(c, "no other source fits in the photo"))?;
                spots_edit(s, c, "Refresh Source", |spots| {
                    spots[i].source_offset = Some(next);
                    Ok(())
                })?;
                Ok(json!({"index": i, "source": [next.x, next.y]}))
            }
        ),
        cmd!("spot.delete", "Delete Spot", [], None, "{index? (the selected spot)}", has_active, |s, p| {
            let c = "spot.delete";
            let i = spot_index(s, p, c)?;
            spots_edit(s, c, "Delete Spot", |spots| {
                spots.remove(i);
                Ok(())
            })?;
            s.active_spot = match s.active_spot {
                Some(a) if a == i => None,
                Some(a) if a > i => Some(a - 1),
                a => a,
            };
            ok()
        }),
        // Red eye / pet eye
        cmd!(
            "redeye.add",
            "Add Red Eye Correction",
            [],
            None,
            "{center: [x,y] normalized, rx, ry: radii as fractions of the long edge, pet?: bool, pupilSize?: 0..100, darken?: 0..100} — the pupil inside is found automatically; returns {index}",
            has_active,
            |s, p| {
                let c = "redeye.add";
                let center = point(p, "center").ok_or_else(|| bad(c, "missing center"))?;
                let d = RedEye::default();
                let eye = RedEye {
                    center,
                    rx: f64_or(p, "rx", d.rx).clamp(1e-4, 0.5),
                    ry: f64_or(p, "ry", d.ry).clamp(1e-4, 0.5),
                    pupil_size: f64_or(p, "pupilSize", d.pupil_size).clamp(0.0, 100.0),
                    darken: f64_or(p, "darken", d.darken).clamp(0.0, 100.0),
                    pet: bool_or(p, "pet", false),
                    catchlight: None,
                };
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                if s.develop_of(id).is_some_and(|d| d.red_eye.len() >= MAX_RED_EYES) {
                    return Err(bad(c, format!("at most {MAX_RED_EYES} red eye corrections")));
                }
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                dd.red_eye.push(eye);
                let n = dd.red_eye.len();
                s.set_develop(id, dd, if eye.pet { "Pet Eye" } else { "Red Eye" })?;
                Ok(json!({"index": n - 1}))
            }
        ),
        cmd!(
            "redeye.catchlight",
            "Pet Eye Catchlight",
            [],
            None,
            "{index, on?: bool (default true), offset?: [dx, dy] from the pupil centre in pupil radii (default [-0.35, -0.35])}",
            has_active,
            |s, p| {
                let c = "redeye.catchlight";
                let i = super::index_req(p, "index", c)?;
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
                let eye = dd.red_eye.get_mut(i).ok_or_else(|| bad(c, "no such eye"))?;
                if !eye.pet {
                    return Err(bad(c, "catchlights are for pet eyes"));
                }
                let off = point(p, "offset").or(eye.catchlight).unwrap_or(Point::new(-0.35, -0.35));
                eye.catchlight = bool_or(p, "on", true).then(|| Point::new(off.x.clamp(-1.0, 1.0), off.y.clamp(-1.0, 1.0)));
                s.set_develop(id, dd, "Catchlight")?;
                ok()
            }
        ),
        cmd!("redeye.delete", "Delete Red Eye Correction", [], None, "{index}", has_active, |s, p| {
            let c = "redeye.delete";
            let i = super::index_req(p, "index", c)?;
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
            if i >= dd.red_eye.len() {
                return Err(bad(c, "no such eye"));
            }
            dd.red_eye.remove(i);
            s.set_develop(id, dd, "Delete Red Eye")?;
            ok()
        }),
    ]
}

/// Spot radius limits (fraction of the long edge).
pub const SPOT_SIZE: (f64, f64) = (0.001, 0.25);

fn spots_len(s: &Session) -> usize {
    s.active().and_then(|id| s.develop_of(id)).map(|d| d.spots.len()).unwrap_or(0)
}

/// `index` from the params, else the selected spot.
fn spot_index(s: &Session, p: &Value, c: &str) -> Result<usize> {
    let i = optional_index(p, "index", c)?.or(s.active_spot).ok_or_else(|| bad(c, "no spot selected (give `index`)"))?;
    if i >= spots_len(s) {
        return Err(bad(c, "no such spot"));
    }
    Ok(i)
}

fn spots_edit(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut Vec<Spot>) -> Result<()>) -> Result<()> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    f(&mut d.spots)?;
    s.set_develop(id, d, label)
}

/// An automatic source for `spot` on photo `id` (a small proxy of the photo, framed by `d`). The
/// proxy shows the photo's AI removals and heals (`d`'s patches made from this photo), so a source
/// is never picked from what one of them removed.
fn pick_source(s: &mut Session, id: crate::PhotoId, d: &lightcraft_develop::DevelopSettings, spot: &Spot, avoid: Option<Point>) -> Option<Point> {
    let src = s.source_now(id, crate::media::SourceLevel::Thumb).ok()?;
    let info = s.source_info(id);
    let hash = s.catalog.photo(id).map(|p| crate::enhance::source_hash(p));
    let own = settings_for_source(d, hash.as_deref());
    lightcraft_pipeline::spots::pick_source(&src, &info, &own, spot, avoid)
}

fn clamp_local(mut a: LocalAdjustments) -> LocalAdjustments {
    let c = |v: &mut f64, lo: f64, hi: f64| *v = if v.is_finite() { v.clamp(lo, hi) } else { 0.0 };
    c(&mut a.exposure, -4.0, 4.0);
    for v in [
        &mut a.temp,
        &mut a.tint,
        &mut a.contrast,
        &mut a.highlights,
        &mut a.shadows,
        &mut a.whites,
        &mut a.blacks,
        &mut a.texture,
        &mut a.clarity,
        &mut a.dehaze,
        &mut a.hue,
        &mut a.saturation,
        &mut a.sharpness,
        &mut a.noise,
        &mut a.moire,
        &mut a.defringe,
    ] {
        c(v, -100.0, 100.0);
    }
    c(&mut a.color_hue, 0.0, 360.0);
    c(&mut a.color_sat, 0.0, 100.0);
    c(&mut a.amount, 0.0, 200.0);
    a
}

fn settings_for_source<'a>(
    d: &'a lightcraft_develop::DevelopSettings,
    hash: Option<&str>,
) -> std::borrow::Cow<'a, lightcraft_develop::DevelopSettings> {
    let foreign = |sp: &Spot| sp.patch.as_ref().is_some_and(|p| hash != Some(p.source.as_str()));
    if !d.spots.iter().any(foreign) {
        return std::borrow::Cow::Borrowed(d);
    }
    let mut own = d.clone();
    own.spots.retain(|sp| !foreign(sp));
    std::borrow::Cow::Owned(own)
}

#[cfg(test)]
#[test]
fn source_settings_drop_foreign_ai_spots_and_borrow_when_none_are_foreign() {
    use lightcraft_develop::{AiPatch, DevelopSettings};
    let patch = |source: &str| AiPatch {
        orientation: Default::default(),
        key: "k".into(),
        source: source.into(),
        rect: [0., 0., 1., 1.],
        engine: "local".into(),
        seed: 1,
        geometry: "".into(),
    };
    let d = DevelopSettings {
        spots: vec![
            Spot { mode: SpotMode::Ai, patch: Some(patch("foreign")), ..Default::default() },
            Spot { mode: SpotMode::Ai, patch: Some(patch("own")), ..Default::default() },
        ],
        ..Default::default()
    };
    let filtered = settings_for_source(&d, Some("own"));
    assert_eq!(filtered.spots.len(), 1);
    assert_eq!(filtered.spots[0].patch.as_ref().unwrap().source, "own");
    assert_eq!(d.spots.len(), 2);
    assert!(matches!(settings_for_source(&filtered, Some("own")), std::borrow::Cow::Borrowed(_)));
}

#[cfg(test)]
#[test]
fn filled_empty_names_history_reset_and_undo() {
    let mut s = Session::with_demo();
    for kind in ["full", "full", "empty", "brush", "brush"] {
        s.execute("mask.add", &json!({"kind":kind})).unwrap();
    }
    let id = s.active().unwrap();
    let d = s.develop_of(id).unwrap();
    assert_eq!(
        d.masks.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["Filled Layer 1", "Filled Layer 2", "Empty Layer 1", "Brush 1", "Brush 2"]
    );
    assert!(matches!(d.masks[0].components[0].shape, MaskShape::Full));
    assert!(d.masks[2].components.is_empty());
    s.execute("mask.setTools", &json!({"id":1,"tools":{"light":{"exposure":1.0},"vignette":{"amount":-25.0},"treatment":"bw"}})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().masks[0].tools.used_keys(), vec!["light"]);
    assert!(s.execute("mask.resetTools", &json!({"id":1,"section":"vignette"})).is_err());
    s.execute("mask.resetTools", &json!({"id":1})).unwrap();
    assert!(s.develop_of(id).unwrap().masks[0].tools.is_empty());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().masks[0].tools.light.unwrap().exposure, 1.0);
}
