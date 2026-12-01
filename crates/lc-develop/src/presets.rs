//! Presets and copy/paste subsets.
//!
//! A preset is a *partial* settings object (JSON) — only the settings it names. Applying it changes
//! exactly those: every other setting keeps the photo's value. `amount` (0..200 %) moves each named
//! number between the photo's *original* state (its import look, when one is recorded, else its
//! current settings) and the preset's value ([`Preset::apply_on`]). Copy/paste/sync use the same
//! group selection ([`SettingsGroup`]) and merge into the current settings.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::DevelopSettings;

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
            SettingsGroup::Profile => "Profile",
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

/// The subset of `s` covering `groups`, as a partial JSON object.
pub fn extract_groups(s: &DevelopSettings, groups: &[SettingsGroup]) -> Value {
    // (with the sections left out of the JSON at their defaults: copying a photo without a
    // negative conversion onto one with it turns it off there)
    let full = s.to_json_full();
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
    if let Some(Value::Array(masks)) = out.get_mut("masks") {
        for mask in masks {
            if let Some(components) = mask.get_mut("components").and_then(Value::as_array_mut) {
                for component in components {
                    if let Some(shape) = component.get_mut("shape").and_then(Value::as_object_mut) {
                        shape.remove("seg");
                        shape.remove("detail");
                    }
                }
            }
        }
    }
    if let Some(Value::Array(spots)) = out.get_mut("spots") {
        spots.retain(|s| s.get("mode").and_then(Value::as_str) != Some("ai"));
    }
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

/// Interpolate numbers in `patch` towards/away from `base` by `t` (1 = patch as-is). Other values,
/// integers among them (the grain seed, ids), are taken from the patch when `t >= 0.5`.
fn scale_patch(base: &Value, patch: &Value, t: f64) -> Value {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            let mut out = Map::new();
            for (k, pv) in p {
                let bv = b.get(k).unwrap_or(&Value::Null);
                out.insert(k.clone(), scale_patch(bv, pv, t));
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

/// Apply a partial settings object with an amount (1.0 = 100 %). Out-of-range values are clamped
/// through the control specs.
pub fn apply_partial(s: &DevelopSettings, partial: &Value, amount: f64) -> DevelopSettings {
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
        scale_patch(&base, partial, amount)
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

// Reapplying an adaptive preset compares its selection instructions, not a target's cached logits.
fn mask_components_without_cache(mask: &crate::Mask) -> Vec<crate::MaskComponent> {
    let mut components = mask.components.clone();
    for component in &mut components {
        match &mut component.shape {
            crate::MaskShape::Subject { seg }
            | crate::MaskShape::Sky { seg }
            | crate::MaskShape::Background { seg }
            | crate::MaskShape::DepthRange { seg, .. } => *seg = None,
            crate::MaskShape::Object { seg, detail, .. } | crate::MaskShape::Prompt { seg, detail, .. } => {
                *seg = None;
                detail.clear();
            }
            _ => {}
        }
    }
    components
}

impl Preset {
    pub fn from_settings(id: &str, name: &str, group: &str, s: &DevelopSettings, groups: &[SettingsGroup]) -> Preset {
        Preset { id: id.into(), name: name.into(), group: group.into(), settings: extract_groups(s, groups), favorite: false, builtin: false }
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
    /// the photo was edited before.
    pub fn apply_on(&self, current: &DevelopSettings, original: &DevelopSettings, amount: f64) -> DevelopSettings {
        let mut settings = self.settings.clone();
        if let Some(o) = settings.as_object_mut() {
            strip_photo_bound(o);
        }
        let Some(masks) = settings.get("masks").and_then(Value::as_array).filter(|m| !m.is_empty()) else {
            return apply_partial_on(current, original, &settings, amount);
        };
        let mut rest = settings.clone();
        if let Some(o) = rest.as_object_mut() {
            o.remove("masks");
        }
        let mut out = apply_partial_on(current, original, &rest, amount);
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
    fn bugfix_develop_copy_discards_photo_bound_mask_pixels() {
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

    #[test]
    fn amount_scales_numbers() {
        let base = DevelopSettings::default();
        let partial = json!({"light": {"exposure": 1.0, "contrast": 40}});
        let half = apply_partial(&base, &partial, 0.5);
        assert!((half.light.exposure - 0.5).abs() < 1e-9);
        assert!((half.light.contrast - 20.0).abs() < 1e-9);
        let more = apply_partial(&base, &partial, 2.0);
        assert!((more.light.contrast - 80.0).abs() < 1e-9);
        // clamped through specs
        let lots = apply_partial(&base, &json!({"light": {"exposure": 4.0}}), 2.0);
        assert_eq!(lots.light.exposure, 5.0);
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

    #[test]
    fn deep_merge_objects() {
        let mut a = json!({"x": {"a": 1, "b": 2}, "y": [1]});
        deep_merge(&mut a, &json!({"x": {"b": 3}, "y": [2, 3]}));
        assert_eq!(a, json!({"x": {"a": 1, "b": 3}, "y": [2, 3]}));
    }
}
