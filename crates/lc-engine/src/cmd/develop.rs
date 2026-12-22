//! Develop commands. All operate on the active photo unless `ids` are given (sync).

use lightcraft_catalog::{Op, PhotoId, Version};
use lightcraft_develop::{DevelopSettings, Preset, Section, SettingsGroup, Treatment, Upright, WbMode, controls};
use lightcraft_geom::{CropGeometry, MIN_CROP_FRACTION, Point, Rect, crop_fit_angle};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, f64_or, f64_req, has_active, has_clipboard, has_selection, index_req, ok, str_param};
use crate::{Result, Session, media::SourceLevel};

pub(super) fn active(s: &Session, c: &str) -> Result<PhotoId> {
    s.active().ok_or_else(|| bad(c, "no active photo"))
}

/// Modify the active photo's settings with `f` and commit (or preview during an interaction).
pub(super) fn edit(s: &mut Session, c: &str, label: &str, f: impl FnOnce(&mut DevelopSettings) -> Result<()>) -> Result<Value> {
    let id = active(s, c)?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    f(&mut d)?;
    s.set_develop(id, d, label)?;
    ok()
}

/// `section`, or a header's `sections` reset as one step.
fn sections_param(p: &Value, c: &str) -> Result<Vec<Section>> {
    let parsed = match (p.get("section"), p.get("sections")) {
        (Some(v), None) => serde_json::from_value(v.clone()).map(|s| vec![s]),
        (None, Some(v)) => serde_json::from_value(v.clone()),
        _ => return Err(bad(c, "give `section` or `sections`")),
    };
    match parsed {
        Ok(list) if list.is_empty() => Err(bad(c, "`sections` is empty")),
        Ok(list) => Ok(list),
        Err(e) => Err(bad(c, e.to_string())),
    }
}

fn groups_param(p: &Value, c: &str) -> Result<Option<Vec<SettingsGroup>>> {
    match p.get("groups") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v.clone()).map(Some).map_err(|e| bad(c, format!("invalid `groups`: {e}"))),
    }
}

pub(super) fn crop_dims(s: &Session, id: PhotoId) -> (f64, f64) {
    let p = s.catalog.photo(id);
    let (w, h) = p.map(|p| (p.width.max(1) as f64, p.height.max(1) as f64)).unwrap_or((3.0, 2.0));
    let o = p.map(|p| p.develop.orientation).unwrap_or_default();
    if o.swaps_axes() { (h, w) } else { (w, h) }
}

/// The rect `[x0, y0, x1, y1]` in `key`, its corners put in order; `None` without one.
fn rect_param(p: &Value, key: &str, cmd: &str) -> Result<Option<Rect>> {
    let Some(a) = p.get(key).and_then(Value::as_array) else { return Ok(None) };
    let v: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
    if v.len() != 4 {
        return Err(bad(cmd, format!("{key} needs 4 numbers")));
    }
    Ok(Some(Rect::new(v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3]))))
}

/// The crop `{rect: [x0, y0, x1, y1], angle: degrees}` in `key`; `None` without one.
fn crop_param(p: &Value, key: &str, cmd: &str) -> Result<Option<CropGeometry>> {
    let Some(crop) = p.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    let rect = rect_param(crop, "rect", cmd)?.ok_or_else(|| bad(cmd, format!("{key} needs a rect")))?;
    if rect.is_empty() {
        return Err(bad(cmd, format!("the rect of {key} is empty")));
    }
    Ok(Some(CropGeometry { rect, angle: f64_req(crop, "angle", cmd)? }))
}

fn set_aspect(d: &mut DevelopSettings, w: f64, h: f64, aspect: Option<(u32, u32)>) {
    d.crop.aspect = aspect;
    let a = aspect.map(|(aw, ah)| {
        // orientation of the crop follows the image (landscape image → landscape crop)
        let (aw, ah) = (aw as f64, ah as f64);
        if (w >= h) == (aw >= ah) { aw / ah } else { ah / aw }
    });
    let angle = d.crop.geometry.angle;
    d.crop.geometry = crop_fit_angle(w, h, angle, a);
}

/// The user preset named by `p.id` (built-ins can't be changed).
fn user_preset<'a>(s: &'a mut Session, p: &Value, c: &str) -> Result<&'a mut Preset> {
    let pid = str_param(p, "id").ok_or_else(|| bad(c, "missing id"))?;
    let pr = s.presets.iter_mut().find(|x| x.id == pid).ok_or_else(|| bad(c, format!("unknown preset `{pid}`")))?;
    if pr.builtin {
        return Err(bad(c, "built-in presets can't be changed"));
    }
    Ok(pr)
}

/// Change version `p.index` of the active photo (`f` gets it and the current settings).
fn edit_version(s: &mut Session, p: &Value, c: &str, label: &str, f: impl FnOnce(&mut Version, std::sync::Arc<DevelopSettings>)) -> Result<Value> {
    let id = active(s, c)?;
    let i = index_req(p, "index", c)?;
    let ph = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?;
    let mut versions = ph.versions.clone();
    let v = versions.get_mut(i).ok_or_else(|| bad(c, "no such version"))?;
    f(v, ph.develop.clone());
    s.commit(label, Op::SetVersions { id, versions })?;
    ok()
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "develop.set",
            "Set Develop Values",
            [],
            None,
            "{control?: controlId, value?: number, values?: {controlId: number}, ids?: [photo]} — see develop.controls",
            has_active,
            |s, p| {
                let mut vals: Vec<(String, f64)> = Vec::new();
                if let (Some(c), Some(v)) = (str_param(p, "control"), p.get("value").and_then(Value::as_f64)) {
                    vals.push((c.to_string(), v));
                }
                if let Some(o) = p.get("values").and_then(Value::as_object) {
                    for (k, v) in o {
                        vals.push((k.clone(), v.as_f64().ok_or_else(|| bad("develop.set", format!("`{k}` must be a number")))?));
                    }
                }
                if vals.is_empty() {
                    return Err(bad("develop.set", "give `control`+`value` or `values`"));
                }
                for (k, _) in &vals {
                    if controls::find(k).is_none() {
                        return Err(bad("develop.set", format!("unknown control `{k}`")));
                    }
                }
                let label = if vals.len() == 1 { controls::find(&vals[0].0).map(|c| c.label).unwrap_or("Edit").to_string() } else { "Edit".into() };
                let apply = |d: &mut DevelopSettings, info: &lightcraft_pipeline::SourceInfo| {
                    if d.wb.mode == WbMode::AsShot && vals.iter().any(|(k, _)| k == "wb.temp" || k == "wb.tint") {
                        d.wb.temp = info.as_shot_temp;
                        d.wb.tint = info.as_shot_tint;
                    }
                    for (k, v) in &vals {
                        controls::set(d, k, *v);
                        if k == "wb.temp" || k == "wb.tint" {
                            d.wb.mode = WbMode::Custom;
                        }
                    }
                };
                if let Some(ids) = super::photo_ids(p, "develop.set")? {
                    let ops = ids
                        .iter()
                        .filter_map(|id| s.develop_of(*id).map(|d| (*id, d)))
                        .filter_map(|(id, d)| {
                            let mut d = (*d).clone();
                            let info = s.source_info(id);
                            apply(&mut d, &info);
                            s.develop_op(id, d, &label)
                        })
                        .collect();
                    s.commit(&label, Op::Batch { ops })?;
                    return ok();
                }
                let id = active(s, "develop.set")?;
                let info = s.source_info(id);
                edit(s, "develop.set", &label, |d| {
                    apply(d, &info);
                    Ok(())
                })
            }
        ),
        cmd!("develop.adjust", "Nudge Develop Value", [], None, "{control, delta}", has_active, |s, p| {
            let c = str_param(p, "control").ok_or_else(|| bad("develop.adjust", "missing control"))?.to_string();
            let spec = controls::find(&c).ok_or_else(|| bad("develop.adjust", "unknown control"))?;
            let delta = f64_req(p, "delta", "develop.adjust")?;
            let info = s.source_info(active(s, "develop.adjust")?);
            edit(s, "develop.adjust", spec.label, |d| {
                if c == "wb.temp" || c == "wb.tint" {
                    if d.wb.mode == WbMode::AsShot {
                        d.wb.temp = info.as_shot_temp;
                        d.wb.tint = info.as_shot_tint;
                    }
                    d.wb.mode = WbMode::Custom;
                }
                let v = controls::get(d, &c).unwrap_or(spec.default);
                controls::set(d, &c, v + delta);
                Ok(())
            })
        }),
        cmd!("develop.merge", "Apply Settings JSON", [], None, "{settings: partial DevelopSettings JSON, label?}", has_active, |s, p| {
            let partial = p.get("settings").cloned().ok_or_else(|| bad("develop.merge", "missing settings"))?;
            let label = str_param(p, "label").unwrap_or("Edit").to_string();
            let id = active(s, "develop.merge")?;
            let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
            d = d.merged(&partial).map_err(|e| bad("develop.merge", e.to_string()))?;
            s.resolve_transferred_wb(id, &partial, &mut d);
            s.set_develop(id, d, &label)?;
            ok()
        }),
        cmd!("develop.reset", "Reset Edits", ["Photo"], Some("Cmd+Shift+R"), "{ids?}", has_selection, |s, p| {
            let ids = s.targets(p)?;
            let ops = ids.iter().filter_map(|id| s.reset_base(*id).and_then(|fresh| s.develop_op(*id, fresh, "Reset"))).collect();
            s.commit("Reset", Op::Batch { ops })?;
            ok()
        }),
        cmd!(
            "develop.look",
            "Set Look",
            [],
            None,
            "{look: profile|adobe|sigmoid|camera|agx, ids?} — the base rendition of raw photos (the picked camera profile's tone curve, Adobe-like, darktable sigmoid, match the camera JPEG, Blender AgX)",
            has_active,
            |s, p| {
                const C: &str = "develop.look";
                let name = str_param(p, "look").ok_or_else(|| bad(C, "missing look"))?;
                let look = lightcraft_develop::Look::from_id(name)
                    .ok_or_else(|| bad(C, format!("unknown look `{name}` (profile, adobe, sigmoid, camera, agx)")))?;
                if p.get("ids").is_some() {
                    let ids = s.targets(p)?;
                    let ops: Vec<Op> = ids
                        .iter()
                        .filter_map(|id| s.develop_of(*id).map(|d| (*id, d)))
                        .filter(|(_, d)| d.look != look)
                        .filter_map(|(id, d)| {
                            let mut d = (*d).clone();
                            d.look = look;
                            s.develop_op(id, d, "Tone")
                        })
                        .collect();
                    if !ops.is_empty() {
                        s.commit("Tone", Op::Batch { ops })?;
                    }
                    return ok();
                }
                edit(s, C, "Tone", |d| {
                    d.look = look;
                    Ok(())
                })
            }
        ),
        cmd!(
            "develop.resetSection",
            "Reset Section",
            [],
            None,
            "{section} or {sections: [section]}, sections as in develop.controls (whiteBalance, light, curve, color, …) — one undo step",
            has_active,
            |s, p| {
                let c = "develop.resetSection";
                let sections = sections_param(p, c)?;
                let base = s.reset_base(active(s, c)?).unwrap_or_default();
                let label = format!("Reset {}", sections.iter().map(|s| s.label()).collect::<Vec<_>>().join(", "));
                edit(s, c, &label, |d| {
                    for &sec in &sections {
                        d.reset_section_to(sec, &base);
                    }
                    Ok(())
                })
            }
        ),
        cmd!("develop.resetControl", "Reset Control", [], None, "{control}", has_active, |s, p| {
            let c = str_param(p, "control").ok_or_else(|| bad("develop.resetControl", "missing control"))?.to_string();
            let spec = controls::find(&c).ok_or_else(|| bad("develop.resetControl", "unknown control"))?;
            let id = active(s, "develop.resetControl")?;
            let (base, info) = (s.reset_base(id).unwrap_or_default(), s.source_info(id));
            edit(s, "develop.resetControl", spec.label, |d| {
                let value = controls::get(&base, &c).unwrap_or(spec.default);
                let other = match c.as_str() {
                    "wb.temp" => "wb.tint",
                    "wb.tint" => "wb.temp",
                    _ => {
                        controls::set(d, &c, value);
                        return Ok(());
                    }
                };
                // white balance: the photo's own balance comes back whole (As Shot, say) while it
                // is still in its own mode or the other value is its own too; else a custom
                // balance with only this value reset
                if (d.wb.mode == base.wb.mode && base.wb.mode != WbMode::Custom) || controls::get(d, other) == controls::get(&base, other) {
                    d.wb = base.wb;
                } else {
                    if d.wb.mode == WbMode::AsShot {
                        (d.wb.temp, d.wb.tint) = (info.as_shot_temp, info.as_shot_tint);
                    }
                    controls::set(d, &c, value);
                    d.wb.mode = WbMode::Custom;
                }
                Ok(())
            })
        }),
        cmd!("develop.sectionEnabled", "Toggle Section", [], None, "{section: string, enabled: bool}", has_active, |s, p| {
            let sec = str_param(p, "section").ok_or_else(|| bad("develop.sectionEnabled", "missing section"))?.to_string();
            let on = bool_or(p, "enabled", true);
            edit(s, "develop.sectionEnabled", "Toggle Section", |d| {
                d.set_section_enabled(&sec, on);
                Ok(())
            })
        }),
        cmd!(
            "develop.autoBwMix",
            "Auto B&W Mix",
            [],
            None,
            "{} — sets the black & white mix from the photo's colours (and switches to B&W)",
            has_active,
            |s, _| {
                let id = active(s, "develop.autoBwMix")?;
                let src = s.source_now(id, SourceLevel::Thumb).map_err(|e| bad("develop.autoBwMix", e))?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let m = lightcraft_pipeline::auto::auto_bw_mix(&src, &info, &d);
                edit(s, "develop.autoBwMix", "Auto B&W Mix", |d| {
                    d.treatment = Treatment::Bw;
                    let b = &mut d.bw_mix;
                    [b.red, b.orange, b.yellow, b.green, b.aqua, b.blue, b.purple, b.magenta] = m;
                    Ok(())
                })?;
                Ok(json!({"mix": m}))
            }
        ),
        cmd!("develop.auto", "Auto Settings", ["Photo"], Some("Cmd+U"), "{ids?}", has_selection, |s, p| {
            const C: &str = "develop.auto";
            let ids = s.targets(p)?;
            // a wrong id is a bad request, unlike a photo that can't be read just now
            if let Some(id) = ids.iter().find(|id| s.catalog.photo(**id).is_none()) {
                return Err(bad(C, format!("no such photo: {}", id.0)));
            }
            let mut first: Option<Value> = None;
            let mut ops: Vec<Op> = Vec::new();
            let mut failed = None;
            for id in ids {
                // a photo that can't be read (offline, no decoder) is left out, not the whole selection
                let src = match s.source_now(id, SourceLevel::Thumb) {
                    Ok(src) => src,
                    Err(e) => {
                        failed.get_or_insert(e);
                        continue;
                    }
                };
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let a = lightcraft_pipeline::auto::auto_tone(&src, &info, &d);
                if first.is_none() {
                    first = Some(serde_json::to_value(a).unwrap_or_default());
                }
                let mut nd = (*d).clone();
                nd.light.exposure = a.exposure;
                nd.light.contrast = a.contrast;
                nd.light.highlights = a.highlights;
                nd.light.shadows = a.shadows;
                nd.light.whites = a.whites;
                nd.light.blacks = a.blacks;
                nd.color.vibrance = a.vibrance;
                nd.color.saturation = a.saturation;
                ops.extend(s.develop_op(id, nd, "Auto"));
            }
            if let (None, Some(e)) = (&first, failed) {
                return Err(bad(C, e));
            }
            if !ops.is_empty() {
                s.commit("Auto", Op::Batch { ops })?;
            }
            Ok(first.unwrap_or_default())
        }),
        cmd!(
            "develop.wb",
            "White Balance",
            [],
            None,
            "{mode: asShot|auto|daylight|cloudy|shade|tungsten|fluorescent|flash|custom, temp?, tint?}",
            has_active,
            |s, p| {
                let mut mode: WbMode =
                    serde_json::from_value(p.get("mode").cloned().unwrap_or(json!("custom"))).map_err(|e| bad("develop.wb", e.to_string()))?;
                let id = active(s, "develop.wb")?;
                if p.get("preset").is_some() {
                    s.source_now(id, SourceLevel::Thumb).map_err(|e| bad("develop.wb", e))?;
                }
                let info = s.source_info(id);
                let (mut t, mut tint) = match mode {
                    WbMode::Auto => {
                        let src = s.source_now(id, SourceLevel::Thumb).map_err(|e| bad("develop.wb", e))?;
                        lightcraft_pipeline::auto::auto_wb(&src, &info)
                    }
                    m => lightcraft_pipeline::local::mode_wb(&info, m).unwrap_or((info.as_shot_temp, info.as_shot_tint)),
                };
                if let Some(name) = str_param(p, "preset") {
                    let preset = info
                        .camera_wb_presets
                        .iter()
                        .find(|v| v.name == name)
                        .ok_or_else(|| bad("develop.wb", format!("unknown camera WB preset `{name}`")))?;
                    (t, tint) = (preset.temp, preset.tint);
                    mode = WbMode::Custom;
                } else if let Some(preset) = info.camera_wb_presets.iter().filter(|_| mode.preset().is_some()).find(|v| {
                    v.name.eq_ignore_ascii_case(mode.label())
                        || (mode == WbMode::Tungsten && v.name == "Incandescent")
                        || (mode == WbMode::Daylight && v.name == "Direct Sunlight")
                }) {
                    // the camera's own preset is a custom white: a named mode renders Lightroom's
                    // values, which XMP sidecars and presets mean by it
                    (t, tint) = (preset.temp, preset.tint);
                    mode = WbMode::Custom;
                }
                if p.get("temp").is_some() || p.get("tint").is_some() {
                    mode = WbMode::Custom;
                }
                t = f64_or(p, "temp", t);
                tint = f64_or(p, "tint", tint);
                // The stored temperature/tint is what renders; the mode is kept for the UI's WB
                // dropdown.
                edit(s, "develop.wb", "White Balance", |d| {
                    d.wb.mode = mode;
                    d.wb.temp = t.clamp(2000.0, 50000.0);
                    d.wb.tint = tint.clamp(-150.0, 150.0);
                    Ok(())
                })?;
                Ok(json!({"temp": t, "tint": tint}))
            }
        ),
        cmd!(
            "develop.wbPick",
            "White Balance Selector",
            [],
            Some("W"),
            "{x, y, mask?: layerId} normalized image coords of a neutral point",
            has_active,
            |s, p| {
                use lightcraft_pipeline::auto::{WbTarget, wb_pick};
                let (x, y) = (f64_req(p, "x", "develop.wbPick")?, f64_req(p, "y", "develop.wbPick")?);
                let id = active(s, "develop.wbPick")?;
                let src = s.source_now(id, SourceLevel::Preview).map_err(|e| bad("develop.wbPick", e))?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let mask = p.get("mask").and_then(Value::as_u64);
                let target = match mask {
                    Some(m) => WbTarget::Mask(u32::try_from(m).map_err(|_| bad("develop.wbPick", format!("unknown mask {m}")))?),
                    None => WbTarget::Global,
                };
                let (t, tint) = wb_pick(&src, &info, &d, Point::new(x, y), target)
                    .ok_or_else(|| bad("develop.wbPick", "pick a point inside the photo that is not black"))?;
                if let Some(mid) = mask {
                    s.execute(
                        "mask.setTools",
                        &json!({"id": mid, "tools": {"wb": {"mode":"custom", "temp": t, "tint": tint}}, "label":"White Balance"}),
                    )?;
                } else {
                    edit(s, "develop.wbPick", "White Balance", |d| {
                        d.wb.mode = WbMode::Custom;
                        d.wb.temp = t;
                        d.wb.tint = tint;
                        Ok(())
                    })?;
                }
                Ok(json!({"temp": t, "tint": tint}))
            }
        ),
        cmd!("develop.treatment", "Black & White", ["Photo"], Some("V"), "{bw?: bool} (toggles when omitted)", has_active, |s, p| {
            edit(s, "develop.treatment", "Treatment", |d| {
                let bw = p.get("bw").and_then(Value::as_bool).unwrap_or(d.treatment != Treatment::Bw);
                d.treatment = if bw { Treatment::Bw } else { Treatment::Color };
                Ok(())
            })
        }),
        cmd!("develop.profile", "Set Profile", [], None, "{id: profile id (see profiles.list), amount?: 0..200}", has_active, |s, p| {
            let id = str_param(p, "id").ok_or_else(|| bad("develop.profile", "missing id"))?.to_string();
            if !crate::presets::PROFILES.iter().any(|x| x.id == id) && !s.lut_profiles.iter().any(|x| x.id == id) {
                return Err(bad("develop.profile", format!("unknown profile `{id}`")));
            }
            // the photo would render with no profile
            if s.lut_profiles.iter().any(|x| x.id == id) && lightcraft_pipeline::lut::get(&id).is_none() {
                return Err(bad("develop.profile", format!("LUT profile `{id}` can't be used: its file is missing or damaged")));
            }
            edit(s, "develop.profile", "Style", |d| {
                d.profile.id = id.clone();
                d.profile.amount = f64_or(p, "amount", d.profile.amount).clamp(0.0, 200.0);
                Ok(())
            })?;
            s.note_profile_used(&id);
            ok()
        }),
        cmd!("profile.favorite", "Favorite Profile", [], None, "{id, favorite?: bool} (toggles when omitted)", always, |s, p| {
            let id = str_param(p, "id").ok_or_else(|| bad("profile.favorite", "missing id"))?.to_string();
            if crate::presets::profile(&id).is_none() && !s.lut_profiles.iter().any(|x| x.id == id) {
                return Err(bad("profile.favorite", format!("unknown profile `{id}`")));
            }
            let on = s.profile_favorites.contains(&id);
            let want = bool_or(p, "favorite", !on);
            if want && !on {
                s.profile_favorites.push(id);
            } else if !want {
                s.profile_favorites.retain(|f| *f != id);
            }
            Ok(json!({"favorite": want}))
        }),
        cmd!("develop.curve", "Set Point Curve", [], None, "{channel: master|red|green|blue, points: [[x,y],...] in 0..1}", has_active, |s, p| {
            let ch = str_param(p, "channel").unwrap_or("master").to_string();
            let mut pts: Vec<Point> = p
                .get("points")
                .and_then(Value::as_array)
                .ok_or_else(|| bad("develop.curve", "missing points"))?
                .iter()
                .filter_map(|q| Some(Point::new(q.get(0)?.as_f64()?.clamp(0.0, 1.0), q.get(1)?.as_f64()?.clamp(0.0, 1.0))))
                .collect();
            // stored in the order the curve runs, as the editor draws and drags them
            pts.sort_by(|a, b| a.x.total_cmp(&b.x));
            edit(s, "develop.curve", "Tone Curve", |d| {
                match ch.as_str() {
                    "master" | "rgb" => d.curve.master = pts,
                    "red" => d.curve.red = pts,
                    "green" => d.curve.green = pts,
                    "blue" => d.curve.blue = pts,
                    other => return Err(bad("develop.curve", format!("unknown channel `{other}`"))),
                }
                Ok(())
            })
        }),
        // crop & rotate
        cmd!("crop.set", "Set Crop", [], None, "{rect?: [x0,y0,x1,y1] normalized in the straightened frame, angle?: degrees}", has_active, |s, p| {
            let id = active(s, "crop.set")?;
            let (w, h) = crop_dims(s, id);
            let min_side = MIN_CROP_FRACTION * w.min(h) * (1.0 - 1e-9);
            let too_small = |r: Rect| {
                (!(r.width() * w >= min_side && r.height() * h >= min_side))
                    .then(|| bad("crop.set", format!("rect is smaller than the smallest crop ({} % of the shorter side)", MIN_CROP_FRACTION * 100.0)))
            };
            edit(s, "crop.set", "Crop", |d| {
                let explicit = rect_param(p, "rect", "crop.set")?;
                if let Some(r) = explicit {
                    if let Some(e) = too_small(r) {
                        return Err(e);
                    }
                    d.crop.geometry.rect = r;
                }
                if let Some(a) = p.get("angle").and_then(Value::as_f64) {
                    d.crop.geometry.angle = a.clamp(-45.0, 45.0);
                }
                d.crop.geometry = d.crop.geometry.constrained(w, h);
                // a rect far larger than the photo is shrunk to fit it, and can come out a sliver
                if explicit.is_some()
                    && let Some(e) = too_small(d.crop.geometry.rect)
                {
                    return Err(e);
                }
                Ok(())
            })
        }),
        cmd!(
            "crop.straighten",
            "Straighten",
            [],
            None,
            "{angle: degrees -45..45, from?: {rect: [x0,y0,x1,y1], angle} the crop to turn (default: the current one)} — keeps the crop if it still fits, else the largest crop of its aspect (which stays the largest)",
            has_active,
            |s, p| {
                let id = active(s, "crop.straighten")?;
                let (w, h) = crop_dims(s, id);
                let angle = f64_req(p, "angle", "crop.straighten")?.clamp(-45.0, 45.0);
                let from = crop_param(p, "from", "crop.straighten")?;
                edit(s, "crop.straighten", "Straighten", |d| {
                    d.crop.geometry = from.unwrap_or(d.crop.geometry).with_angle(angle, w, h);
                    Ok(())
                })
            }
        ),
        cmd!(
            "crop.autoStraighten",
            "Auto Straighten",
            [],
            None,
            "{} — level the horizon (or plumb lines) with the crop angle",
            has_active,
            |s, _| {
                let id = active(s, "crop.autoStraighten")?;
                let src = s.source_now(id, SourceLevel::Preview).map_err(|e| bad("crop.autoStraighten", e))?;
                let info = s.source_info(id);
                let d = s.develop_of(id).unwrap_or_default();
                let Some(level) = lightcraft_pipeline::upright::level_degrees(&src, &info, &d) else {
                    return Ok(json!({"changed": false, "reason": "no dominant horizontal or vertical lines"}));
                };
                // Same convention as the crop angle (verified: a horizon descending 6° to the right
                // comes out level with angle = level ≈ −6°).
                let angle = level.clamp(-45.0, 45.0);
                s.execute("crop.straighten", &json!({"angle": (angle * 100.0).round() / 100.0}))?;
                Ok(json!({"changed": true, "angle": angle}))
            }
        ),
        cmd!(
            "crop.aspect",
            "Crop Aspect",
            [],
            None,
            "{aspect: \"original\"|\"free\"|\"current\" (lock the crop's present shape)|\"toggle\" (lock ↔ free)|\"1x1\"|\"4x5\"|\"8.5x11\"|\"5x7\"|\"2x3\"|\"4x3\"|\"16x9\"|\"16x10\"|[w,h]}",
            has_active,
            |s, p| {
                let id = active(s, "crop.aspect")?;
                let (w, h) = crop_dims(s, id);
                let locked = s.develop_of(id).is_some_and(|d| d.crop.aspect.is_some());
                let lock_current = match p.get("aspect").and_then(Value::as_str) {
                    Some("current") => true,
                    Some("toggle") => !locked,
                    _ => false,
                };
                if lock_current {
                    // lock to the rectangle as it is: no refit
                    return edit(s, "crop.aspect", "Lock Crop Aspect", |d| {
                        let r = d.crop.geometry.rect_px(w, h);
                        d.crop.aspect = Some(((r.width() * 100.0).round().max(1.0) as u32, (r.height() * 100.0).round().max(1.0) as u32));
                        Ok(())
                    });
                }
                let aspect = match p.get("aspect") {
                    Some(Value::String(a)) if a == "toggle" => None,
                    Some(Value::String(a)) if a == "free" => None,
                    Some(Value::String(a)) if a == "original" => Some(((w * 100.0) as u32, (h * 100.0) as u32)),
                    Some(Value::String(a)) => {
                        let (x, y) = a.split_once('x').ok_or_else(|| bad("crop.aspect", "use WxH"))?;
                        let (x, y): (f64, f64) =
                            (x.parse().map_err(|_| bad("crop.aspect", "bad number"))?, y.parse().map_err(|_| bad("crop.aspect", "bad number"))?);
                        Some(((x * 100.0) as u32, (y * 100.0) as u32))
                    }
                    Some(Value::Array(a)) if a.len() == 2 => {
                        Some(((a[0].as_f64().unwrap_or(1.0) * 100.0) as u32, (a[1].as_f64().unwrap_or(1.0) * 100.0) as u32))
                    }
                    _ => return Err(bad("crop.aspect", "missing aspect")),
                };
                edit(s, "crop.aspect", "Crop Aspect", |d| {
                    if aspect.is_none() {
                        d.crop.aspect = None;
                    } else {
                        set_aspect(d, w, h, aspect);
                    }
                    Ok(())
                })
            }
        ),
        cmd!("crop.rotateAspect", "Rotate Crop Aspect", [], Some("X"), "{}", has_active, |s, _| {
            let id = active(s, "crop.rotateAspect")?;
            let (w, h) = crop_dims(s, id);
            edit(s, "crop.rotateAspect", "Rotate Crop", |d| {
                let r = d.crop.geometry.rect_px(w, h);
                let a = r.height() / r.width();
                d.crop.aspect = d.crop.aspect.map(|(x, y)| (y, x));
                let angle = d.crop.geometry.angle;
                d.crop.geometry = crop_fit_angle(w, h, angle, Some(a));
                Ok(())
            })
        }),
        cmd!("crop.reset", "Reset Crop", [], Some("Cmd+Alt+R"), "{}", has_active, |s, _| {
            edit(s, "crop.reset", "Reset Crop", |d| {
                d.crop = Default::default();
                Ok(())
            })
        }),
        // geometry: Upright
        cmd!(
            "geometry.upright",
            "Upright",
            [],
            None,
            "{mode: off|auto|guided|level|vertical|full} — analyses the photo (line segments → vanishing points) and stores the correction; run again to update after lens changes → {mode, transform, note (why the mode found nothing to correct, when it didn't)}",
            has_active,
            |s, p| {
                let mode: Upright =
                    serde_json::from_value(p.get("mode").cloned().unwrap_or(json!("auto"))).map_err(|e| bad("geometry.upright", e.to_string()))?;
                let id = active(s, "geometry.upright")?;
                let d = s.develop_of(id).unwrap_or_default();
                let (transform, note) = match mode {
                    Upright::Off | Upright::Guided => (None, None),
                    m => {
                        let (transform, note) = s.upright_transform(id, &d, m).map_err(|e| bad("geometry.upright", e))?;
                        (Some(transform), note)
                    }
                };
                edit(s, "geometry.upright", "Upright", |d| {
                    d.geometry.upright = mode;
                    d.geometry.upright_transform = transform;
                    Ok(())
                })?;
                // say why when the mode can't do what it says, instead of nothing happening
                let note = note.map(|why| {
                    let what = match mode {
                        Upright::Level => "No level correction",
                        Upright::Vertical => "No vertical correction",
                        Upright::Full => "No full correction",
                        _ => "No Upright correction",
                    };
                    format!("{what}: {why}. Try Guided: draw lines along what should be vertical.")
                });
                Ok(json!({"mode": mode, "transform": transform, "note": note}))
            }
        ),
        cmd!(
            "geometry.guides",
            "Guided Upright Guides",
            [],
            None,
            "{guides: [[x0,y0,x1,y1], …] (≤ 4, normalized coords of the lens-corrected image), add?: bool (append one guide, dropping the oldest beyond 4)} — switches Upright to Guided",
            has_active,
            |s, p| {
                let parse = |v: &Value| -> Option<(Point, Point)> {
                    let a: Vec<f64> = v.as_array()?.iter().filter_map(Value::as_f64).collect();
                    (a.len() == 4 && a.iter().all(|x| x.is_finite())).then(|| (Point::new(a[0], a[1]), Point::new(a[2], a[3])))
                };
                let guides: Vec<(Point, Point)> =
                    p.get("guides").and_then(Value::as_array).map(|a| a.iter().filter_map(parse).collect()).unwrap_or_default();
                let add = bool_or(p, "add", false);
                edit(s, "geometry.guides", "Guided Upright", |d| {
                    if add {
                        d.geometry.guides.extend(guides);
                    } else {
                        d.geometry.guides = guides;
                    }
                    let n = d.geometry.guides.len();
                    if n > 4 {
                        d.geometry.guides.drain(..n - 4);
                    }
                    d.geometry.upright = Upright::Guided;
                    d.geometry.upright_transform = None;
                    Ok(())
                })
            }
        ),
        // copy / paste / sync
        cmd!(
            "develop.copy",
            "Copy Edit Settings",
            ["Edit"],
            Some("Cmd+C"),
            "{groups?: [settingsGroup]} (default: all but crop, masks, remove)",
            has_active,
            |s, p| {
                let c = "develop.copy";
                let id = active(s, c)?;
                if let Some(g) = groups_param(p, c)? {
                    s.copy_groups = g;
                }
                let d = s.develop_of(id).unwrap_or_default();
                s.clipboard = Some(lightcraft_develop::extract_groups(&d, &s.copy_groups));
                Ok(json!({"groups": s.copy_groups}))
            }
        ),
        cmd!(
            "develop.pastePrevious",
            "Paste Settings from Previous",
            ["Edit"],
            Some("Cmd+Alt+V"),
            "{ids?, groups?: [settingsGroup] (default: the copy groups)} — from the photo that was active before this one",
            has_active,
            |s, p| {
                let c = "develop.pastePrevious";
                let prev =
                    s.previous_active.filter(|id| s.catalog.photo(*id).is_some_and(|ph| !ph.deleted)).ok_or_else(|| bad(c, "no previous photo"))?;
                let groups = groups_param(p, c)?.unwrap_or_else(|| s.copy_groups.clone());
                let partial = lightcraft_develop::extract_groups(&s.develop_of(prev).unwrap_or_default(), &groups);
                let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| *id != prev).collect();
                let ops = ids
                    .iter()
                    .filter_map(|id| {
                        let d = s.develop_of(*id)?;
                        let settings = s.paste_settings(*id, &d, &partial);
                        s.develop_op(*id, settings, "Paste from Previous")
                    })
                    .collect::<Vec<_>>();
                let n = ops.len();
                // nothing to change: no empty undo step, which would clear the redo history
                if n > 0 {
                    s.commit("Paste from Previous", Op::Batch { ops })?;
                }
                Ok(json!({"changed": n, "from": prev.0}))
            }
        ),
        cmd!(
            "develop.paste",
            "Paste Edit Settings",
            ["Edit"],
            Some("Cmd+V"),
            "{ids?, groups?: [settingsGroup] (paste only these of the copied groups)}",
            has_clipboard,
            |s, p| {
                let c = "develop.paste";
                let mut clip = s.clipboard.clone().unwrap_or_default();
                if let Some(only) = groups_param(p, c)? {
                    // the clipboard holds whole groups: rebuild it with just the chosen (copied) ones
                    let only: Vec<_> = only.into_iter().filter(|g| s.copy_groups.contains(g)).collect();
                    let full = lightcraft_develop::apply_partial(&DevelopSettings::default(), &clip, 1.0);
                    clip = lightcraft_develop::extract_groups(&full, &only);
                }
                let ids = s.targets(p)?;
                let ops = ids
                    .iter()
                    .filter_map(|id| {
                        let d = s.develop_of(*id)?;
                        let settings = s.paste_settings(*id, &d, &clip);
                        s.develop_op(*id, settings, "Paste Settings")
                    })
                    .collect::<Vec<_>>();
                let n = ops.len();
                // nothing to change: no empty undo step, which would clear the redo history
                if n > 0 {
                    s.commit("Paste Settings", Op::Batch { ops })?;
                }
                Ok(json!({"changed": n}))
            }
        ),
        cmd!(
            "develop.sync",
            "Sync Settings",
            [],
            None,
            "{groups?} — copy the active photo's settings to all selected photos",
            has_selection,
            |s, p| {
                let c = "develop.sync";
                let id = active(s, c)?;
                let groups = groups_param(p, c)?.unwrap_or_else(SettingsGroup::default_copy);
                let d = s.develop_of(id).unwrap_or_default();
                let partial = lightcraft_develop::extract_groups(&d, &groups);
                let targets: Vec<_> = s.selection.ids.iter().copied().filter(|x| *x != id).filter_map(|x| s.develop_of(x).map(|d| (x, d))).collect();
                let ops = targets
                    .into_iter()
                    .filter_map(|(x, d)| {
                        let settings = s.paste_settings(x, &d, &partial);
                        s.develop_op(x, settings, "Sync Settings")
                    })
                    .collect::<Vec<_>>();
                let n = ops.len();
                // nothing to change: no empty undo step, which would clear the redo history
                if n > 0 {
                    s.commit("Sync Settings", Op::Batch { ops })?;
                }
                Ok(json!({"changed": n}))
            }
        ),
        cmd!(
            "develop.quickAdjust",
            "Quick Develop",
            [],
            None,
            "{control: develop control id, delta, ids?} — add `delta` to the control on every target photo (each from its own value; Quick Develop) in one undo step → {changed}",
            has_selection,
            |s, p| {
                let c = "develop.quickAdjust";
                let ctl = str_param(p, "control").ok_or_else(|| bad(c, "missing control"))?.to_string();
                let spec = controls::find(&ctl).ok_or_else(|| bad(c, format!("unknown control `{ctl}`")))?;
                let delta = f64_req(p, "delta", c)?;
                let label = format!("Quick Develop: {}", spec.label);
                let ops: Vec<Op> = s
                    .targets(p)?
                    .into_iter()
                    .filter_map(|id| s.develop_of(id).map(|d| (id, d)))
                    .filter_map(|(id, d)| {
                        let mut nd = (*d).clone();
                        if nd.wb.mode == WbMode::AsShot && (ctl == "wb.temp" || ctl == "wb.tint") {
                            let info = s.source_info(id);
                            nd.wb.temp = info.as_shot_temp;
                            nd.wb.tint = info.as_shot_tint;
                        }
                        let v = controls::get(&nd, &ctl).unwrap_or(spec.default);
                        controls::set(&mut nd, &ctl, v + delta);
                        if ctl == "wb.temp" || ctl == "wb.tint" {
                            nd.wb.mode = WbMode::Custom;
                        }
                        s.develop_op(id, nd, &label)
                    })
                    .collect();
                let n = ops.len();
                if n > 0 {
                    s.commit(&label, Op::Batch { ops })?;
                }
                Ok(json!({"changed": n}))
            }
        ),
        cmd!(
            "develop.matchExposure",
            "Match Total Exposures",
            ["Photo"],
            None,
            "{ids?} — set each selected photo's Exposure so its total exposure (shutter × ISO ÷ aperture², plus the slider) equals the active photo's; photos without exposure data are skipped → {changed, skipped}",
            has_selection,
            |s, p| {
                let c = "develop.matchExposure";
                let reference = active(s, c)?;
                // log2 of the light the photo gathered (shutter s × ISO / f-number²)
                let gathered = |s: &Session, id: PhotoId| -> Option<f64> {
                    let m = &s.catalog.photo(id)?.meta;
                    let t = match m.shutter.split_once('/') {
                        Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
                        None => m.shutter.trim().trim_end_matches('s').trim().parse::<f64>().ok()?,
                    };
                    let (n, iso) = (m.aperture? as f64, m.iso? as f64);
                    (t > 0.0 && n > 0.0 && iso > 0.0).then(|| (t * iso / (n * n)).log2())
                };
                let r_ev = gathered(s, reference).ok_or_else(|| bad(c, "the active photo has no shutter / aperture / ISO"))?;
                let r_slider = s.develop_of(reference).map(|d| d.light.exposure).unwrap_or(0.0);
                let ids: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|x| *x != reference).collect();
                let (mut ops, mut skipped) = (Vec::new(), Vec::new());
                for id in ids {
                    let (Some(ev), Some(d)) = (gathered(s, id), s.develop_of(id)) else {
                        skipped.push(id.0);
                        continue;
                    };
                    let mut nd = (*d).clone();
                    nd.light.exposure = (r_slider + r_ev - ev).clamp(-5.0, 5.0);
                    ops.extend(s.develop_op(id, nd, "Match Total Exposures"));
                }
                let n = ops.len();
                if n > 0 {
                    s.commit("Match Total Exposures", Op::Batch { ops })?;
                }
                Ok(json!({"changed": n, "skipped": skipped}))
            }
        ),
        cmd!(
            "develop.autoSync",
            "Auto Sync",
            ["Edit"],
            Some("Cmd+Alt+Shift+A"),
            "{on?: bool} (toggles when omitted) — edits to the active photo also change the other selected photos (only the settings that changed; not spot removal / red eye) → {on}",
            always,
            |s, p| {
                s.auto_sync = p.get("on").and_then(Value::as_bool).unwrap_or(!s.auto_sync);
                Ok(json!({"on": s.auto_sync}))
            }
        ),
        // presets
        cmd!("preset.apply", "Apply Preset", [], None, "{id: presetId, amount?: 0..200 (percent), ids?}", has_selection, |s, p| {
            let pid = str_param(p, "id").ok_or_else(|| bad("preset.apply", "missing id"))?;
            let mut preset = s.presets.iter().find(|x| x.id == pid).cloned().ok_or_else(|| bad("preset.apply", format!("unknown preset `{pid}`")))?;
            if let Some(object) = preset.settings.as_object_mut() {
                lightcraft_develop::presets::strip_photo_bound(object);
            }
            let amount = f64_or(p, "amount", 100.0).clamp(0.0, 200.0) / 100.0;
            // `id` names the preset here: the photos are `ids`, else the selection
            let ids = s.targets(&json!({"ids": p.get("ids")}))?;
            let ops = ids
                .iter()
                .filter_map(|id| {
                    let d = s.develop_of(*id)?;
                    // The amount is measured from the import look when the photo has one. Settings from
                    // a sidecar or a catalog import record none, and their baseline is the current ones.
                    let imported =
                        s.catalog.photo(*id).filter(|photo| photo.import_look.is_some() && amount != 1.0).map(|photo| photo.import_defaults());
                    let mut settings = preset.apply_on(&d, imported.as_ref().unwrap_or(&*d), amount);
                    s.resolve_transferred_wb(*id, &preset.settings, &mut settings);
                    s.refresh_transferred_masks(*id, &mut settings, d.masks.len());
                    if preset.settings.get("geometry").is_some() {
                        s.queue_upright(*id, &settings);
                    }
                    s.develop_op(*id, settings, &format!("Preset: {}", preset.name))
                })
                .collect::<Vec<_>>();
            s.commit(&format!("Preset: {}", preset.name), Op::Batch { ops })?;
            ok()
        }),
        cmd!("preset.create", "Create Preset", ["Photo"], None, "{name, group?, groups?: [settingsGroup]}", has_active, |s, p| {
            let c = "preset.create";
            let id = active(s, c)?;
            let name = str_param(p, "name").ok_or_else(|| bad(c, "missing name"))?;
            let group = str_param(p, "group").unwrap_or("User Presets");
            let groups = groups_param(p, c)?.unwrap_or_else(SettingsGroup::default_copy);
            let d = s.develop_of(id).unwrap_or_default();
            let slug = name.to_lowercase().replace(' ', "-");
            let mut n = s.presets.len();
            while s.presets.iter().any(|x| x.id == format!("user.{n}.{slug}")) {
                n += 1;
            }
            let pid = format!("user.{n}.{slug}");
            s.presets.push(Preset::from_settings(&pid, name, group, &d, &groups));
            Ok(json!({"id": pid}))
        }),
        cmd!("preset.delete", "Delete Preset", [], None, "{id}", always, |s, p| {
            let pid = str_param(p, "id").ok_or_else(|| bad("preset.delete", "missing id"))?;
            let i = s.presets.iter().position(|x| x.id == pid).ok_or_else(|| bad("preset.delete", "unknown preset"))?;
            if s.presets[i].builtin {
                return Err(bad("preset.delete", "built-in presets can't be deleted"));
            }
            s.presets.remove(i);
            ok()
        }),
        cmd!("preset.favorite", "Favorite Preset", [], None, "{id, favorite?: bool}", always, |s, p| {
            let pid = str_param(p, "id").ok_or_else(|| bad("preset.favorite", "missing id"))?;
            let pr = s.presets.iter_mut().find(|x| x.id == pid).ok_or_else(|| bad("preset.favorite", "unknown preset"))?;
            pr.favorite = bool_or(p, "favorite", !pr.favorite);
            ok()
        }),
        cmd!("preset.rename", "Rename Preset", [], None, "{id, name}", always, |s, p| {
            let c = "preset.rename";
            let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing name"))?.to_string();
            user_preset(s, p, c)?.name = name;
            ok()
        }),
        cmd!("preset.move", "Move Preset to Group", [], None, "{id, group}", always, |s, p| {
            let c = "preset.move";
            let group = str_param(p, "group").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing group"))?.to_string();
            user_preset(s, p, c)?.group = group;
            ok()
        }),
        cmd!(
            "preset.update",
            "Update Preset with Current Settings",
            [],
            None,
            "{id, groups?: [settingsGroup] (default: the groups the preset already sets)} — from the active photo",
            has_active,
            |s, p| {
                let c = "preset.update";
                let id = active(s, c)?;
                let d = s.develop_of(id).unwrap_or_default();
                let groups = groups_param(p, c)?;
                let pr = user_preset(s, p, c)?;
                pr.settings = match groups {
                    Some(g) => lightcraft_develop::extract_groups(&d, &g),
                    // the same keys as before, with the current values
                    None => {
                        let current = lightcraft_develop::extract_groups(&d, &SettingsGroup::ALL);
                        let keys: Vec<String> = pr.settings.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
                        Value::Object(keys.into_iter().filter_map(|k| current.get(&k).cloned().map(|v| (k, v))).collect())
                    }
                };
                ok()
            }
        ),
        // versions & history
        cmd!("version.create", "Create Version", ["Photo"], Some("Cmd+N"), "{name?}", has_active, |s, p| {
            let id = active(s, "version.create")?;
            let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad("version.create", "no photo"))?;
            let mut versions = ph.versions.clone();
            let name = str_param(p, "name").map(str::to_string).unwrap_or_else(|| format!("Version {}", versions.len() + 1));
            versions.push(Version { name, created: (s.clock)(), settings: ph.develop.clone(), auto: false });
            s.commit("Create Version", Op::SetVersions { id, versions })?;
            ok()
        }),
        cmd!("version.restore", "Restore Version", [], None, "{index}", has_active, |s, p| {
            let id = active(s, "version.restore")?;
            let i = index_req(p, "index", "version.restore")?;
            let v = s.catalog.photo(id).and_then(|ph| ph.versions.get(i).cloned()).ok_or_else(|| bad("version.restore", "no such version"))?;
            s.set_develop(id, (*v.settings).clone(), &format!("Restore {}", v.name))?;
            ok()
        }),
        cmd!("version.delete", "Delete Version", [], None, "{index}", has_active, |s, p| {
            let id = active(s, "version.delete")?;
            let i = index_req(p, "index", "version.delete")?;
            let mut versions = s.catalog.photo(id).map(|ph| ph.versions.clone()).unwrap_or_default();
            if i >= versions.len() {
                return Err(bad("version.delete", "no such version"));
            }
            versions.remove(i);
            s.commit("Delete Version", Op::SetVersions { id, versions })?;
            ok()
        }),
        cmd!("version.rename", "Rename Version", [], None, "{index, name}", has_active, |s, p| {
            let c = "version.rename";
            let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing name"))?.to_string();
            edit_version(s, p, c, "Rename Version", |v, _| v.name = name)
        }),
        cmd!("version.update", "Update Version with Current Settings", [], None, "{index}", has_active, |s, p| {
            edit_version(s, p, "version.update", "Update Version", |v, current| v.settings = current)
        }),
        cmd!("history.clear", "Clear History", [], None, "{} — keeps the current settings as the only step", has_active, |s, _| {
            let id = active(s, "history.clear")?;
            let d = s.develop_of(id).unwrap_or_default();
            let history = vec![lightcraft_catalog::HistoryStep { label: "Cleared History".into(), settings: d }];
            s.commit("Clear History", Op::SetHistory { id, history })?;
            ok()
        }),
        cmd!("history.restore", "Go to History Step", [], None, "{index}", has_active, |s, p| {
            let id = active(s, "history.restore")?;
            let i = index_req(p, "index", "history.restore")?;
            let st = s.catalog.photo(id).and_then(|ph| ph.history.get(i).cloned()).ok_or_else(|| bad("history.restore", "no such step"))?;
            s.set_develop(id, (*st.settings).clone(), &format!("History: {}", st.label))?;
            ok()
        }),
        // interactions (slider drags, brush strokes)
        cmd!("develop.beginInteraction", "Begin Interaction", [], None, "{label}", has_active, |s, p| {
            let label = s.layer_label(str_param(p, "label").unwrap_or("Edit"), p.get("mask").and_then(Value::as_u64).map(|v| v as u32));
            s.begin_interaction(&label)?;
            ok()
        }),
        cmd!("develop.endInteraction", "End Interaction", [], None, "{}", always, |s, _| {
            s.end_interaction()?;
            ok()
        }),
        cmd!("develop.cancelInteraction", "Cancel Interaction", [], None, "{}", always, |s, _| {
            s.cancel_interaction()?;
            ok()
        }),
    ]
}
