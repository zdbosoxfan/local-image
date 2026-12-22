//! Presets and copy/paste subsets.
//!
//! A preset is a *partial* settings object (JSON) — only the settings it names. Applying it changes
//! exactly those: every other setting keeps the photo's value. `amount` (0..200 %) moves each named
//! number between the photo's *original* state (its import look, when one is recorded, else its
//! current settings) and the preset's value ([`Preset::apply_on`]); a point curve (a tone curve)
//! moves between the two curves as rendered. Switches and choices (a profile or LUT id, a style, a
//! flag) take the original's value below half amount and the preset's from half amount up, and the
//! strength of a choice the preset changes fades in from 0 there. Copy/paste/sync use the same
//! group selection ([`SettingsGroup`]) and merge into the current settings.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::DevelopSettings;
use crate::tools::RawProcessing;

/// The section switches ([`DevelopSettings::section_enabled`]) and the top-level JSON keys of the
/// settings each one turns off.
const SWITCHED_KEYS: [(&str, &[&str]); 12] = [
    ("light", &["wb", "light", "curve"]),
    ("toneEq", &["tone_eq"]),
    ("color", &["color", "mixer", "bw_mix", "point_colors", "grading"]),
    ("skinTone", &["skin_tone"]),
    ("effects", &["effects", "vignette", "grain"]),
    ("detail", &["detail", "enhance"]),
    ("raw", &["raw"]),
    ("optics", &["optics", "lens_db", "lens_profile"]),
    ("geometry", &["geometry"]),
    ("calibration", &["calibration"]),
    ("colorCal", &["color_cal"]),
    ("negative", &["negative"]),
];

/// Groups shown in "Choose settings to copy" / "Create preset" (Lightroom's checklist).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SettingsGroup {
    Profile,
    Treatment,
    WhiteBalance,
    Light,
    ToneCurve,
    Color,
    ColorMixer,
    ColorGrading,
    Effects,
    Vignette,
    Grain,
    Detail,
    Optics,
    Geometry,
    Crop,
    Masks,
    Spots,
    RedEye,
    LensBlur,
    Calibration,
    Negative,
}

impl SettingsGroup {
    pub const ALL: [SettingsGroup; 21] = [
        SettingsGroup::Profile,
        SettingsGroup::Treatment,
        SettingsGroup::WhiteBalance,
        SettingsGroup::Light,
        SettingsGroup::ToneCurve,
        SettingsGroup::Color,
        SettingsGroup::ColorMixer,
        SettingsGroup::ColorGrading,
        SettingsGroup::Effects,
        SettingsGroup::Vignette,
        SettingsGroup::Grain,
        SettingsGroup::Detail,
        SettingsGroup::Optics,
        SettingsGroup::Geometry,
        SettingsGroup::Crop,
        SettingsGroup::Masks,
        SettingsGroup::Spots,
        SettingsGroup::RedEye,
        SettingsGroup::LensBlur,
        SettingsGroup::Calibration,
        SettingsGroup::Negative,
    ];

    /// Groups included by default when copying (Lightroom excludes crop, masks and spots by default).
    pub fn default_copy() -> Vec<SettingsGroup> {
        SettingsGroup::ALL
            .into_iter()
            .filter(|g| !matches!(g, SettingsGroup::Crop | SettingsGroup::Masks | SettingsGroup::Spots | SettingsGroup::RedEye))
            .collect()
    }

    pub fn label(self) -> &'static str {
        match self {
            SettingsGroup::Profile => "Rendering",
            SettingsGroup::Treatment => "Treatment",
            SettingsGroup::WhiteBalance => "White Balance",
            SettingsGroup::Light => "Light",
            SettingsGroup::ToneCurve => "Tone Curve",
            SettingsGroup::Color => "Color",
            SettingsGroup::ColorMixer => "Color Mixer",
            SettingsGroup::ColorGrading => "Color Grading",
            SettingsGroup::Effects => "Effects",
            SettingsGroup::Vignette => "Vignette",
            SettingsGroup::Grain => "Grain",
            SettingsGroup::Detail => "Detail",
            SettingsGroup::Optics => "Optics",
            SettingsGroup::Geometry => "Geometry",
            SettingsGroup::Crop => "Crop",
            SettingsGroup::Masks => "Masking",
            SettingsGroup::Spots => "Remove",
            SettingsGroup::RedEye => "Red Eye",
            SettingsGroup::LensBlur => "Lens Blur",
            SettingsGroup::Calibration => "Calibration",
            SettingsGroup::Negative => "Negative",
        }
    }

    /// Top-level JSON keys of `DevelopSettings` that belong to the group.
    pub fn keys(self) -> &'static [&'static str] {
        match self {
            SettingsGroup::Profile => &["profile", "camera_profile", "look", "look_options"],
            SettingsGroup::Treatment => &["treatment"],
            SettingsGroup::WhiteBalance => &["wb"],
            SettingsGroup::Light => &["light", "tone_eq"],
            SettingsGroup::ToneCurve => &["curve"],
            SettingsGroup::Color => &["color", "skin_tone"],
            SettingsGroup::ColorMixer => &["mixer", "bw_mix", "point_colors"],
            SettingsGroup::ColorGrading => &["grading"],
            SettingsGroup::Effects => &["effects"],
            SettingsGroup::Vignette => &["vignette"],
            SettingsGroup::Grain => &["grain"],
            SettingsGroup::Detail => &["detail", "enhance", "raw"],
            SettingsGroup::Optics => &["optics", "lens_db", "lens_profile"],
            SettingsGroup::Geometry => &["geometry"],
            SettingsGroup::Crop => &["crop", "orientation"],
            SettingsGroup::Masks => &["masks"],
            SettingsGroup::Spots => &["spots"],
            SettingsGroup::RedEye => &["red_eye"],
            SettingsGroup::LensBlur => &["lens_blur"],
            SettingsGroup::Calibration => &["calibration", "color_cal"],
            SettingsGroup::Negative => &["negative"],
        }
    }
}

/// The subset of `s` covering `groups`, as a partial JSON object. A section switched off is taken
/// as it renders, at its defaults.
pub fn extract_groups(s: &DevelopSettings, groups: &[SettingsGroup]) -> Value {
    // (with the sections left out of the JSON at their defaults: copying a photo without a
    // negative conversion onto one with it turns it off there)
    let mut full = s.to_json_full();
    if !s.disabled_sections.is_empty() {
        // the highlight mode belongs to the Rendering block: the Raw switch leaves it on
        let raw = RawProcessing { highlights: s.raw.highlights, ..Default::default() };
        let defaults = DevelopSettings { raw, ..Default::default() }.to_json_full();
        for (_, keys) in SWITCHED_KEYS.iter().filter(|(section, _)| !s.section_enabled(section)) {
            for k in *keys {
                full[*k] = defaults[*k].clone();
            }
        }
    }
    let mut out = Map::new();
    for g in groups {
        for k in g.keys() {
            if let Some(v) = full.get(*k) {
                out.insert((*k).to_string(), v.clone());
            }
        }
    }
    strip_photo_bound(&mut out);
    Value::Object(out)
}

/// Switches on the sections of `s` that `partial` has all the settings of, so that they show once
/// applied. One it has only in part stays off: the rest of the section's settings would show too.
pub fn enable_replaced_sections(s: &mut DevelopSettings, partial: &Value) {
    s.disabled_sections
        .retain(|section| !SWITCHED_KEYS.iter().any(|(switch, keys)| switch == section && keys.iter().all(|k| partial.get(k).is_some())));
}

/// local-image: drop what belongs to one photo's pixels — AI removals
/// (generated from that photo), cached AI mask selections and the automatic Upright transform
/// analysed from its lines — from settings copied to others (copy/paste, sync, presets).
pub fn strip_photo_bound(out: &mut Map<String, Value>) {
    if let Some(Value::Object(e)) = out.get_mut("enhance") {
        e.remove("ai");
    }
    // An explicit null, so the receiving photo's own transform from an earlier mode is cleared
    // too: it is solved again from that photo's lines for the mode it receives.
    if let Some(Value::Object(g)) = out.get_mut("geometry")
        && (g.contains_key("upright") || g.contains_key("upright_transform"))
    {
        g.insert("upright_transform".into(), Value::Null);
    }
    for shape in mask_shapes(out) {
        shape.remove("seg");
        shape.remove("detail");
    }
    if let Some(Value::Array(spots)) = out.get_mut("spots") {
        spots.retain(|s| s.get("mode").and_then(Value::as_str) != Some("ai"));
    }
}

/// A preset's People parts select the part on everyone: the person picked on the photo it was saved
/// from (their signature and that photo's hash) stays with that photo. Copy, paste and sync keep it.
fn strip_people_picks(out: &mut Map<String, Value>) {
    for shape in mask_shapes(out) {
        shape.remove("pick");
    }
}

/// Every mask shape of partial settings `out`, as JSON.
fn mask_shapes(out: &mut Map<String, Value>) -> impl Iterator<Item = &mut Map<String, Value>> {
    out.get_mut("masks")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|mask| mask.get_mut("components").and_then(Value::as_array_mut))
        .flatten()
        .filter_map(|component| component.get_mut("shape").and_then(Value::as_object_mut))
}

/// Recursively merge `patch` into `base` (objects merge; everything else replaces).
pub fn deep_merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(bv) if bv.is_object() && v.is_object() => deep_merge(bv, v),
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// Interpolate `patch` towards/away from `base` by `t` (1 = patch as-is). Numbers move from `base`.
/// Point curves (lists of `{x, y}` points, the tone curves; empty is the identity) move as curves
/// ([`blend_curves`]). Other values, integers among them (the grain seed, ids), are taken from the
/// patch when `t >= 0.5`. In an object where the patch changes a choice (a string such as the
/// profile or LUT id, or its `enabled` switch), `amount` is that choice's strength: from half amount
/// up, where the patch's choice applies, it fades in from 0; below, the base's choice keeps its own
/// amount (upstream lightcraft #2669). `path` is the dotted path of the object being scaled (empty at
/// the top): the hue of a colour grading wheel is an angle and blends as one ([`blend_hue`]); the
/// mixer's and the local adjustments' `hue` are linear shifts.
fn scale_patch(base: &Value, patch: &Value, t: f64, path: &str) -> Value {
    if t > 0.0
        && let (Some(bc), Some(pc)) = (point_curve(base), point_curve(patch))
        && !(bc.is_empty() && pc.is_empty())
    {
        return blend_curves(&bc, &pc, t);
    }
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            let choice_changed = p.iter().any(|(k, pv)| (pv.is_string() || (k == "enabled" && pv.is_boolean())) && b.get(k) != Some(pv));
            let mut out = Map::new();
            for (k, pv) in p {
                let bv = b.get(k).unwrap_or(&Value::Null);
                let v = match pv {
                    Value::Number(_) if choice_changed && k == "amount" => {
                        if t >= 0.5 {
                            scale_patch(&Value::from(0.0), pv, t, path)
                        } else {
                            bv.clone()
                        }
                    }
                    Value::Number(hue) if k == "hue" && path.starts_with("grading.") => {
                        let sat = |o: &Map<String, Value>| o.get("sat").and_then(Value::as_f64);
                        blend_hue(bv.as_f64(), hue.as_f64().unwrap_or(0.0), t, sat(b), sat(p))
                    }
                    Value::Object(_) => {
                        let child = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                        scale_patch(bv, pv, t, &child)
                    }
                    _ => scale_patch(bv, pv, t, path),
                };
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        // an interpolated integer (the grain seed) would not deserialize, and the whole preset
        // would silently not apply
        (Value::Number(b), Value::Number(p)) if b.is_f64() || p.is_f64() => {
            let (b, p) = (b.as_f64().unwrap_or(0.0), p.as_f64().unwrap_or(0.0));
            serde_json::Number::from_f64(b + (p - b) * t).map(Value::Number).unwrap_or(Value::Null)
        }
        (b, p) => {
            if t >= 0.5 {
                p.clone()
            } else {
                b.clone()
            }
        }
    }
}

/// A hue (degrees) at `t` from `base` to `patch` along the shorter arc, wrapped into 0..360. A hue
/// whose saturation is 0 shows nothing, so the other side's hue is taken whole: a photo without a
/// tint blends toward the preset's hue, not through the hues in between.
fn blend_hue(base: Option<f64>, patch: f64, t: f64, base_sat: Option<f64>, patch_sat: Option<f64>) -> Value {
    let base_shows = base_sat.is_some_and(|s| s != 0.0);
    let patch_shows = patch_sat.is_none_or(|s| s != 0.0);
    let hue = match base {
        Some(b) if base_shows && patch_shows => {
            let d = (patch - b + 540.0).rem_euclid(360.0) - 180.0;
            b + d * t
        }
        Some(b) if !patch_shows => b,
        _ => patch,
    };
    Value::from(hue.rem_euclid(360.0))
}

/// `v` as a point curve: a list whose items all are `{x, y}` numbers (empty: the identity).
fn point_curve(v: &Value) -> Option<Vec<(f64, f64)>> {
    v.as_array()?
        .iter()
        .map(|q| {
            let o = q.as_object().filter(|o| o.len() == 2)?;
            Some((o.get("x")?.as_f64()?, o.get("y")?.as_f64()?))
        })
        .collect()
}

/// Two point curves blended by `t`: both are evaluated as the renderer does (monotone cubic) at
/// every control point of either, and the points blend like numbers, `y` kept in `0..1`.
fn blend_curves(base: &[(f64, f64)], patch: &[(f64, f64)], t: f64) -> Value {
    use li_color::spline::MonotoneCurve;
    let (bc, pc) = (MonotoneCurve::new(base), MonotoneCurve::new(patch));
    let mut xs: Vec<f64> = bc.points().into_iter().chain(pc.points()).map(|(x, _)| x.clamp(0.0, 1.0)).collect();
    xs.sort_by(f64::total_cmp);
    xs.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    let points = xs
        .into_iter()
        .map(|x| {
            let (yb, yp) = (bc.eval(x), pc.eval(x));
            serde_json::json!({"x": x, "y": (yb + (yp - yb) * t).clamp(0.0, 1.0)})
        })
        .collect();
    Value::Array(points)
}

/// Apply a partial settings object with an amount (1.0 = 100 %). Out-of-range values are clamped
/// through the control specs. At 0 % (or less), or with a NaN amount, nothing changes.
pub fn apply_partial(s: &DevelopSettings, partial: &Value, amount: f64) -> DevelopSettings {
    if amount.is_nan() || amount <= 0.0 {
        return s.clone();
    }
    apply_partial_on(s, s, partial, amount)
}

/// Top-level settings keys that hold per-photo pixel repairs: a partial's repairs compose on the
/// photo's own values, never on the original's.
const REPAIR_KEYS: [&str; 3] = ["masks", "spots", "red_eye"];

/// [`apply_partial`] with the amount measured from `original` instead of from `s`: each setting the
/// partial names moves between `original`'s value and the partial's and replaces the photo's, and
/// every setting it does not name keeps `s`'s value.
fn apply_partial_on(s: &DevelopSettings, original: &DevelopSettings, partial: &Value, amount: f64) -> DevelopSettings {
    let patch = if (amount - 1.0).abs() < 1e-9 {
        partial.clone()
    } else {
        let mut base = original.to_json_full();
        if !std::ptr::eq(s, original) {
            let current = s.to_json_full();
            if let (Some(b), Some(c)) = (base.as_object_mut(), current.as_object()) {
                for k in REPAIR_KEYS {
                    if let Some(v) = c.get(k) {
                        b.insert(k.to_string(), v.clone());
                    }
                }
            }
        }
        scale_patch(&base, partial, amount, "")
    };
    let mut out = s.merged(&patch).unwrap_or_else(|_| s.clone());
    if partial.get("spots").is_some() {
        keep_ai_spots(s, &mut out);
    }
    clamp_controls(&mut out);
    out
}

/// local-image: pasted, synced or preset spots replace the photo's Remove / Heal / Clone spots,
/// never its AI removals (generated from its own pixels, they can't be pasted back). The photo's
/// AI spots come first, then the incoming spots; incoming AI spots the photo already has (its own
/// settings read back, e.g. from its sidecar) aren't doubled.
fn keep_ai_spots(target: &DevelopSettings, out: &mut DevelopSettings) {
    let mut spots: Vec<crate::Spot> = target.spots.iter().filter(|x| x.is_ai()).cloned().collect();
    if spots.is_empty() {
        return;
    }
    let key = |x: &crate::Spot| x.patch.as_ref().map(|p| p.key.clone());
    let have: Vec<Option<String>> = spots.iter().map(key).collect();
    spots.extend(out.spots.drain(..).filter(|x| !x.is_ai() || !have.contains(&key(x))));
    out.spots = spots;
}

/// [`apply_partial`] at 100 %, failing (instead of keeping `s`) when the patch doesn't fit the
/// settings schema.
pub fn apply_partial_strict(s: &DevelopSettings, partial: &Value) -> Result<DevelopSettings, String> {
    let mut out = s.merged(partial).map_err(|e| e.to_string())?;
    clamp_controls(&mut out);
    Ok(out)
}

fn clamp_controls(out: &mut DevelopSettings) {
    for c in crate::controls::CONTROLS {
        if let Some(v) = crate::controls::get(out, c.id) {
            crate::controls::set(out, c.id, v);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub group: String,
    /// Partial settings.
    pub settings: Value,
    #[serde(default)]
    pub favorite: bool,
    /// Built-in presets ship with the app and can't be deleted.
    #[serde(default)]
    pub builtin: bool,
}

// Reapplying an adaptive preset compares its selection instructions, not a target's cached logits
// or the person picked on it.
fn mask_components_without_cache(mask: &crate::Mask) -> Vec<crate::MaskComponent> {
    let mut components = mask.components.clone();
    for component in &mut components {
        match &mut component.shape {
            crate::MaskShape::Subject { seg }
            | crate::MaskShape::Sky { seg, .. }
            | crate::MaskShape::Landscape { seg, .. }
            | crate::MaskShape::Background { seg }
            | crate::MaskShape::DepthRange { seg, .. } => *seg = None,
            crate::MaskShape::Object { seg, detail, .. } | crate::MaskShape::Prompt { seg, detail, .. } => {
                *seg = None;
                detail.clear();
            }
            crate::MaskShape::People { seg, detail, pick, .. } => {
                *seg = None;
                detail.clear();
                *pick = None;
            }
            _ => {}
        }
    }
    components
}

impl Preset {
    pub fn from_settings(id: &str, name: &str, group: &str, s: &DevelopSettings, groups: &[SettingsGroup]) -> Preset {
        let mut settings = extract_groups(s, groups);
        if let Some(o) = settings.as_object_mut() {
            strip_people_picks(o);
        }
        Preset { id: id.into(), name: name.into(), group: group.into(), settings, favorite: false, builtin: false }
    }
    /// Apply at `amount` (1.0 = 100 %), with `s` as both the photo's current and its original
    /// settings (see [`Preset::apply_on`]). Masks in the preset are added to the photo's own (ones
    /// it already has are skipped), their effect scaled by the amount.
    pub fn apply(&self, s: &DevelopSettings, amount: f64) -> DevelopSettings {
        self.apply_on(s, s, amount)
    }
    /// Apply at `amount` (1.0 = 100 %), measuring the amount from `original` (the photo's import
    /// state, or its current settings when that is not known): each setting the preset names is
    /// computed from `original` and the preset's value and replaces the photo's. Every setting the
    /// preset does not name keeps `current`'s value, and so do the photo's pixel repairs (masks,
    /// spots, red eye), which the preset patches. A preset at 50 % therefore looks the same however
    /// the photo was edited before. At 0 % (or less) the settings it names take `original`'s
    /// values and its masks are not added (a mask at no strength would only block applying the
    /// preset later); a NaN `amount` changes nothing.
    pub fn apply_on(&self, current: &DevelopSettings, original: &DevelopSettings, amount: f64) -> DevelopSettings {
        if amount.is_nan() {
            return current.clone();
        }
        let amount = amount.max(0.0);
        let mut settings = self.settings.clone();
        if let Some(o) = settings.as_object_mut() {
            strip_photo_bound(o);
            strip_people_picks(o);
        }
        let Some(masks) = settings.get("masks").and_then(Value::as_array).filter(|m| !m.is_empty()) else {
            return apply_partial_on(current, original, &settings, amount);
        };
        let mut rest = settings.clone();
        if let Some(o) = rest.as_object_mut() {
            o.remove("masks");
        }
        let mut out = apply_partial_on(current, original, &rest, amount);
        if amount <= 0.0 {
            return out;
        }
        for m in masks {
            let Ok(mut m) = serde_json::from_value::<crate::Mask>(m.clone()) else { continue };
            if out.masks.iter().any(|q| q.name == m.name && mask_components_without_cache(q) == mask_components_without_cache(&m)) {
                continue;
            }
            m.id = out.next_mask_id();
            m.adjust.amount = (m.adjust.amount * amount).clamp(0.0, 200.0);
            out.masks.push(m);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preset_masks_get_unused_ids_after_a_mask_id_at_the_limit() {
        let s = DevelopSettings { masks: vec![crate::Mask { id: u32::MAX, name: "Theirs".into(), ..Default::default() }], ..Default::default() };
        let p = Preset {
            id: "p".into(),
            name: "P".into(),
            group: "User".into(),
            settings: json!({"masks": [{"id": 7, "name": "A"}, {"id": 7, "name": "B"}]}),
            favorite: false,
            builtin: false,
        };
        let out = p.apply(&s, 1.0);
        let mut ids: Vec<u32> = out.masks.iter().map(|m| m.id).collect();
        assert_eq!(ids.len(), 3);
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 3, "{:?}", out.masks);
    }
    #[test]
    fn copy_discards_photo_bound_mask_pixels() {
        let mut patch = json!({"masks":[{"components":[
            {"shape":{"kind":"subject","seg":{"side":1,"data":"source"}}},
            {"shape":{"kind":"object","hint":[[0.2,0.3]],"seg":{"side":1,"data":"source"},"detail":[{"side":1,"data":"source"}]}},
            {"shape":{"kind":"prompt","text":"car","seg":{"side":1,"data":"source"},"detail":[{"side":1,"data":"source"}]}}
        ]}]});
        strip_photo_bound(patch.as_object_mut().unwrap());
        for component in patch["masks"][0]["components"].as_array().unwrap() {
            assert!(component["shape"].get("seg").is_none());
            assert!(component["shape"].get("detail").is_none());
        }
        assert_eq!(patch["masks"][0]["components"][1]["shape"]["hint"], json!([[0.2, 0.3]]));
    }

    #[test]
    fn copied_upright_mode_never_carries_the_source_photos_transform() {
        let mut a = DevelopSettings::default();
        a.geometry.upright = crate::Upright::Vertical;
        a.geometry.upright_transform = Some(lightcraft_geom::Homography([1.0, 0.02, 0.0, -0.01, 1.0, 0.0, 0.03, 0.0, 1.0]));
        a.geometry.vertical = 12.0;
        let mut b = DevelopSettings::default();
        b.geometry.upright = crate::Upright::Level;
        b.geometry.upright_transform = Some(lightcraft_geom::Homography([1.0, -0.05, 0.0, 0.05, 1.0, 0.0, 0.0, 0.0, 1.0]));

        let partial = extract_groups(&a, &[SettingsGroup::Geometry]);
        assert_eq!(partial["geometry"]["upright_transform"], Value::Null);
        for amount in [1.0, 0.75] {
            let out = apply_partial(&b, &partial, amount);
            assert_eq!(out.geometry.upright, crate::Upright::Vertical);
            assert_eq!(out.geometry.upright_transform, None, "neither A's nor B's stale transform survives at {amount}");
            assert!(out.upright_unsolved());
        }
        // a stored preset written with a transform in it is stripped when applied
        let stale = Preset { settings: a.to_json_full(), ..Preset::from_settings("p", "P", "User", &a, &[SettingsGroup::Geometry]) };
        assert_eq!(stale.apply(&b, 1.0).geometry.upright_transform, None);
        // a change that leaves Upright alone keeps the photo's own transform
        let mut sliders = json!({"geometry": {"vertical": 5.0}});
        strip_photo_bound(sliders.as_object_mut().unwrap());
        assert_eq!(apply_partial(&b, &sliders, 1.0).geometry.upright_transform, b.geometry.upright_transform);
    }

    #[test]
    fn extract_and_apply_roundtrip() {
        let mut a = DevelopSettings::default();
        a.light.exposure = 1.0;
        a.effects.clarity = 30.0;
        a.crop.geometry.angle = 5.0;
        let p = Preset::from_settings("p", "P", "User", &a, &SettingsGroup::default_copy());
        assert!(p.settings.get("crop").is_none());
        let b = p.apply(&DevelopSettings::default(), 1.0);
        assert_eq!(b.light.exposure, 1.0);
        assert_eq!(b.effects.clarity, 30.0);
        assert_eq!(b.crop.geometry.angle, 0.0);
    }

    /// The default copy groups carry Grain and its integer seed: at an amount other than 100 % the
    /// seed must stay an integer, or the whole preset fails to merge and applies nothing.
    #[test]
    fn partial_amount_applies_a_preset_with_integer_fields() {
        let mut a = DevelopSettings::default();
        a.light.exposure = 1.0;
        a.grain.seed = 7;
        let p = Preset::from_settings("p", "P", "User", &a, &SettingsGroup::default_copy());
        let half = p.apply(&DevelopSettings::default(), 0.5);
        assert!((half.light.exposure - 0.5).abs() < 1e-9, "exposure {}", half.light.exposure);
        assert_eq!(half.grain.seed, 7);
        assert_eq!(p.apply(&DevelopSettings::default(), 0.4).grain.seed, 0);
    }

    /// Hues blend along the shorter arc, and a hue that shows nothing (saturation 0) gives way to the
    /// other side's: a blue shadow tint at half strength is blue at half the saturation.
    #[test]
    fn amount_blends_a_hue_to_the_preset_hue_when_the_photo_has_no_tint() {
        let base = DevelopSettings::default();
        let out = apply_partial(&base, &json!({"grading": {"shadows": {"hue": 240.0, "sat": 40.0}}}), 0.5);
        assert!((out.grading.shadows.hue - 240.0).abs() < 1e-9, "{}", out.grading.shadows.hue);
        assert!((out.grading.shadows.sat - 20.0).abs() < 1e-9);
    }

    #[test]
    fn amount_blends_a_hue_across_zero_degrees() {
        let mut base = DevelopSettings::default();
        base.grading.highlights.hue = 350.0;
        base.grading.highlights.sat = 30.0;
        let partial = json!({"grading": {"highlights": {"hue": 10.0, "sat": 30.0}}});
        let h = apply_partial(&base, &partial, 0.5).grading.highlights.hue;
        assert!(h < 1e-9 || (360.0 - h) < 1e-9, "{h}");
        let quarter = apply_partial(&base, &partial, 0.25);
        assert!((quarter.grading.highlights.hue - 355.0).abs() < 1e-9, "{}", quarter.grading.highlights.hue);
        // a mixer hue (a linear shift) is not wrapped
        let mixer = apply_partial(&base, &json!({"mixer": {"red": {"hue": -40.0}}}), 0.5);
        assert!((mixer.mixer.red.hue + 20.0).abs() < 1e-9);
    }

    fn pts(v: &[(f64, f64)]) -> Vec<lightcraft_geom::Point> {
        v.iter().map(|&(x, y)| lightcraft_geom::Point::new(x, y)).collect()
    }

    fn eval(c: &[lightcraft_geom::Point], x: f64) -> f64 {
        li_color::spline::MonotoneCurve::new(&c.iter().map(|p| (p.x, p.y)).collect::<Vec<_>>()).eval(x)
    }

    fn preset(settings: Value) -> Preset {
        Preset { id: "p".into(), name: "P".into(), group: "G".into(), settings, favorite: false, builtin: false }
    }

    /// Issue #2669: a preset's tone curve did nothing below 50 % and all of it from 50 % up.
    #[test]
    fn amount_blends_point_curves() {
        let curve = [(0.0, 0.0), (0.25, 0.15), (0.75, 0.85), (1.0, 1.0)];
        let partial = json!({"curve": {"master": pts(&curve)}});
        let base = DevelopSettings::default();
        let mut last = 0.25;
        for i in 1..=10 {
            let t = f64::from(i) / 10.0;
            let out = apply_partial(&base, &partial, t);
            let y = eval(&out.curve.master, 0.25);
            assert!((y - (0.25 - 0.10 * t)).abs() < 1e-9, "{t}: y(0.25) = {y}");
            assert!(y < last + 1e-12, "{t}: the curve moves steadily towards the preset's");
            last = y;
        }
        assert!(apply_partial(&base, &partial, 0.0).curve.master.is_empty(), "0 % keeps the photo's curve");
        // 200 % goes twice as far, kept in 0..1
        let more = apply_partial(&base, &partial, 2.0);
        assert!((eval(&more.curve.master, 0.25) - 0.05).abs() < 1e-9);
        assert!(more.curve.master.iter().all(|p| (0.0..=1.0).contains(&p.y)));

        // a photo whose original has its own curves (other points): at every control point of either
        // curve the result is the blend of the original's curve and the preset's as rendered, whatever
        // the photo's current curve is
        let mut original = DevelopSettings::default();
        original.curve.master = pts(&[(0.0, 0.05), (0.5, 0.6), (1.0, 0.95)]);
        original.curve.red = pts(&[(0.0, 0.0), (0.4, 0.5), (1.0, 1.0)]);
        let mut current = DevelopSettings::default();
        current.curve.master = pts(&[(0.0, 0.2), (1.0, 0.8)]);
        let p = preset(json!({"curve": {"master": pts(&curve), "red": []}}));
        let out = p.apply_on(&current, &original, 0.4);
        for x in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let want = eval(&original.curve.master, x) * 0.6 + eval(&pts(&curve), x) * 0.4;
            assert!((eval(&out.curve.master, x) - want).abs() < 1e-9, "x {x}");
        }
        // towards the identity (an empty curve) too
        assert!((eval(&out.curve.red, 0.4) - (0.5 * 0.6 + 0.4 * 0.4)).abs() < 1e-9);
    }

    /// The profile (and LUT) choice steps to the preset's at half amount, as every choice does
    /// (#2207); from there its strength fades in from 0 %, so the look shows in proportion to the
    /// amount. The same profile blends its amount from the original's, not the photo's current one.
    #[test]
    fn amount_fades_in_a_new_profile() {
        let p = preset(json!({"profile": {"id": "lc.vivid", "amount": 150.0}}));
        let base = DevelopSettings::default();
        for (t, id, amount) in [(0.3, "lc.color", 100.0), (0.5, "lc.vivid", 75.0), (0.8, "lc.vivid", 120.0), (1.0, "lc.vivid", 150.0)] {
            let out = p.apply_on(&base, &base, t);
            assert_eq!(out.profile.id, id, "{t}");
            assert!((out.profile.amount - amount).abs() < 1e-9, "{t}: amount {}", out.profile.amount);
        }
        assert_eq!(p.apply_on(&base, &base, 0.0), base, "0 % changes nothing");
        // the same profile: its amount blends from the original's (60 → 150 at 50 % is 105), not
        // from the photo's current 20
        let mut original = DevelopSettings::default();
        original.profile.id = "lc.vivid".into();
        original.profile.amount = 60.0;
        let mut current = original.clone();
        current.profile.amount = 20.0;
        for t in [0.3, 0.5] {
            let out = p.apply_on(&current, &original, t);
            assert_eq!(out.profile.id, "lc.vivid");
            assert!((out.profile.amount - (60.0 + 90.0 * t)).abs() < 1e-9, "{t}: {}", out.profile.amount);
        }
    }

    /// Switches and choices keep the original's value below half amount and take the preset's from
    /// half amount up; an `enabled` switch or a style the preset changes brings its amount in from 0
    /// there, and below half amount leaves the original's amount as it is.
    #[test]
    fn amount_steps_switches_and_choices_at_half_and_fades_in_their_amount() {
        let mut original = DevelopSettings::default();
        original.lens_blur.amount = 50.0;
        original.optics.lens_profile = true;
        let style = serde_json::to_value(crate::VignetteStyle::ColorPriority).unwrap();
        let p = preset(json!({
            "lens_blur": {"enabled": true, "amount": 80.0},
            "treatment": "bw",
            "optics": {"lens_profile": false},
            "vignette": {"style": style, "amount": -40.0},
        }));
        let mut current = original.clone();
        current.light.exposure = 1.0;
        let low = p.apply_on(&current, &original, 0.25);
        assert!(!low.lens_blur.enabled);
        assert_eq!(low.lens_blur.amount, 50.0, "below half the original's own amount");
        assert_eq!(low.treatment, original.treatment);
        assert!(low.optics.lens_profile);
        assert_eq!((low.vignette.style, low.vignette.amount), (original.vignette.style, original.vignette.amount));
        assert_eq!(low.light.exposure, 1.0, "a setting the preset doesn't name keeps the photo's value");
        let half = p.apply_on(&current, &original, 0.5);
        assert!(half.lens_blur.enabled);
        assert!((half.lens_blur.amount - 40.0).abs() < 1e-9, "{}", half.lens_blur.amount);
        assert_eq!(half.treatment, crate::Treatment::Bw);
        assert!(!half.optics.lens_profile);
        assert_eq!(half.vignette.style, crate::VignetteStyle::ColorPriority);
        assert!((half.vignette.amount + 20.0).abs() < 1e-9, "{}", half.vignette.amount);
        assert_eq!(p.apply_on(&current, &original, 0.0), current, "0 % changes nothing");
    }

    #[test]
    fn zero_amount_mask_preset_leaves_settings_unchanged_and_can_be_applied_later() {
        let photo = DevelopSettings { masks: vec![crate::Mask { id: 9, name: "Existing".into(), ..Default::default() }], ..Default::default() };
        let p = preset(json!({"light": {"exposure": 1.0}, "masks": [{"name": "New", "adjust": {"amount": 80.0}}]}));
        for amount in [0.0, -0.5, f64::NAN] {
            let unchanged = p.apply_on(&photo, &photo, amount);
            assert_eq!(unchanged, photo);
            let out = p.apply(&unchanged, 1.0);
            assert_eq!(out.light.exposure, 1.0);
            assert_eq!(out.masks.len(), 2);
            assert_eq!(out.masks[0], photo.masks[0]);
            assert_eq!(out.masks[1].name, "New");
            assert_eq!(out.masks[1].adjust.amount, 80.0);
        }
        // with an import state, 0 % is that state for the settings the preset names (#2207), and still
        // adds no mask
        let mut current = photo.clone();
        current.light.exposure = 2.0;
        current.curve.master = pts(&[(0.0, 0.1), (1.0, 0.9)]);
        let original = DevelopSettings { light: crate::Light { exposure: -0.5, ..Default::default() }, ..Default::default() };
        let q =
            preset(json!({"light": {"exposure": 1.0}, "curve": {"master": pts(&[(0.0, 0.0), (0.5, 0.7), (1.0, 1.0)])}, "masks": [{"name": "New"}]}));
        let out = q.apply_on(&current, &original, 0.0);
        assert_eq!(out.light.exposure, -0.5);
        assert!(out.curve.master.is_empty(), "the original's curve, point for point");
        assert_eq!(out.masks, current.masks);
    }

    /// Every leaf of `v` that is not a number (and every list's length), by path.
    fn non_numbers(v: &Value, path: &str, out: &mut Vec<(String, Value)>) {
        match v {
            Value::Object(o) => o.iter().for_each(|(k, v)| non_numbers(v, &format!("{path}/{k}"), out)),
            Value::Array(a) => {
                out.push((format!("{path}#len"), Value::from(a.len())));
                a.iter().enumerate().for_each(|(i, v)| non_numbers(v, &format!("{path}/{i}"), out));
            }
            Value::Number(_) => {}
            v => out.push((path.to_string(), v.clone())),
        }
    }

    /// Across the whole Amount range a preset has one step, at half amount (#2207): below it the
    /// switches, choices and lists stay as at 1 %, from it as at 50 %; the numbers and tone curves
    /// move in proportion to the amount throughout, and the strength of a changed choice fades in
    /// from 0 once the choice is the preset's.
    #[test]
    fn amount_has_one_step_at_half_and_blends_the_rest() {
        let mut a = DevelopSettings::default();
        a.profile.id = "lc.vivid".into();
        a.profile.amount = 140.0;
        a.treatment = crate::Treatment::Bw;
        a.light.exposure = 0.8;
        a.curve.master = pts(&[(0.0, 0.0), (0.3, 0.2), (0.7, 0.8), (1.0, 1.0)]);
        a.curve.green = pts(&[(0.0, 0.05), (1.0, 0.9)]);
        a.grain.amount = 30.0;
        a.grain.seed = 777;
        a.vignette.style = crate::VignetteStyle::ColorPriority;
        a.vignette.amount = -25.0;
        a.lens_blur = crate::LensBlur { enabled: true, amount: 60.0, focal_distance: 30.0, focal_range: 20.0 };
        a.optics.remove_ca = true;
        let p = Preset::from_settings("p", "P", "User", &a, &SettingsGroup::default_copy());
        let mut original = DevelopSettings::default();
        original.curve.master = pts(&[(0.0, 0.1), (0.5, 0.45), (1.0, 1.0)]);
        original.light.exposure = -0.4;
        let mut current = original.clone();
        current.light.exposure = 2.0;
        let leaves = |t: f64| {
            let mut v = Vec::new();
            non_numbers(&p.apply_on(&current, &original, t).to_json(), "", &mut v);
            v
        };
        let (below, above) = (leaves(0.01), leaves(0.5));
        assert_ne!(below, above, "the choices step at half amount");
        let y0 = eval(&original.curve.master, 0.3);
        for i in 2..=200 {
            let t = f64::from(i) / 100.0;
            let out = p.apply_on(&current, &original, t);
            if i != 100 {
                // (at exactly 100 % the preset is merged as it is: its own curve points)
                assert_eq!(leaves(t), if t < 0.5 { below.clone() } else { above.clone() }, "{t}: a switch, choice or list moved off its side");
            }
            let want = (-0.4 + 1.2 * t).min(5.0);
            assert!((out.light.exposure - want).abs() < 1e-9, "{t}: exposure {}", out.light.exposure);
            let (profile, blur) = if t < 0.5 { (original.profile.amount, original.lens_blur.amount) } else { ((140.0 * t).min(200.0), 60.0 * t) };
            assert!((out.profile.amount - profile).abs() < 1e-9, "{t}: profile amount {}", out.profile.amount);
            assert!((out.lens_blur.amount - blur).abs() < 1e-9, "{t}: lens blur amount {}", out.lens_blur.amount);
            let y = eval(&out.curve.master, 0.3);
            let want = (y0 + (0.2 - y0) * t).clamp(0.0, 1.0);
            assert!((y - want).abs() < 1e-9, "{t}: curve y(0.3) {y}, want {want}");
        }
    }
    #[test]
    fn deep_merge_objects() {
        let mut a = json!({"x": {"a": 1, "b": 2}, "y": [1]});
        deep_merge(&mut a, &json!({"x": {"b": 3}, "y": [2, 3]}));
        assert_eq!(a, json!({"x": {"a": 1, "b": 3}, "y": [2, 3]}));
    }
}
