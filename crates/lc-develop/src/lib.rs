//! The non-destructive edit model of LightCraft.
//!
//! [`DevelopSettings`] is the complete description of a photo's look: pure, serializable data.
//! The pipeline evaluates it; the catalog stores it; presets, copy/paste, sync, versions and history
//! are operations on it. Numeric sliders are addressed by id through [`controls`].
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod controls;
pub mod mask_kind;
pub mod presets;
mod rotation;
pub mod segmask;
pub mod settings;
pub mod tools;

pub use controls::{CONTROLS, ControlSpec, Section, Track};
pub use mask_kind::{KINDS, MaskKind, kind_of};
pub use presets::{Preset, SettingsGroup, apply_partial, extract_groups};
pub use segmask::SegMask;
pub use settings::*;
pub use tools::*;

use std::borrow::Cow;

use serde_json::Value;

impl DevelopSettings {
    /// Settings for a freshly imported raw file (Lightroom applies capture sharpening and colour
    /// noise reduction by default to raw files).
    pub fn for_raw(as_shot_temp: f64, as_shot_tint: f64) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.wb.temp = as_shot_temp;
        s.wb.tint = as_shot_tint;
        s.detail.sharpen_amount = 40.0;
        s.detail.nr_color = 25.0;
        s
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// [`Self::to_json`] plus the fields it leaves out while at their defaults (the camera and
    /// lens profiles, `negative`, `raw`, `lens_db`, `tone_eq`, `color_cal`, `skin_tone`, the
    /// Enhance denoise strength, model and raw denoiser, the Effects structure and clarity mode, `look`,
    /// `look_options` and the curve mode), for code that compares or copies settings key by key
    /// (copy/paste groups, preset amounts, Auto Sync deltas).
    pub fn to_json_full(&self) -> Value {
        let mut v = self.to_json();
        if let Some(o) = v.as_object_mut() {
            o.entry("camera_profile").or_insert_with(|| serde_json::json!(self.camera_profile));
            o.entry("lens_profile").or_insert_with(|| serde_json::json!(self.lens_profile));
            o.entry("negative").or_insert_with(|| serde_json::to_value(self.negative).unwrap_or(Value::Null));
            o.entry("raw").or_insert_with(|| serde_json::to_value(self.raw).unwrap_or(Value::Null));
            o.entry("lens_db").or_insert_with(|| serde_json::to_value(&self.lens_db).unwrap_or(Value::Null));
            o.entry("tone_eq").or_insert_with(|| serde_json::to_value(self.tone_eq).unwrap_or(Value::Null));
            o.entry("color_cal").or_insert_with(|| serde_json::to_value(self.color_cal).unwrap_or(Value::Null));
            o.entry("skin_tone").or_insert_with(|| serde_json::to_value(self.skin_tone).unwrap_or(Value::Null));
            if let Some(Value::Object(e)) = o.get_mut("enhance") {
                e.entry("denoise").or_insert_with(|| serde_json::json!(self.enhance.denoise));
                e.entry("denoise_model").or_insert_with(|| serde_json::json!(self.enhance.denoise_model));
                e.entry("raw_denoiser").or_insert_with(|| serde_json::json!(self.enhance.raw_denoiser));
            }
            if let Some(Value::Object(e)) = o.get_mut("effects") {
                e.entry("structure").or_insert_with(|| serde_json::json!(self.effects.structure));
                e.entry("clarity_mode").or_insert_with(|| serde_json::json!(self.effects.clarity_mode));
            }
            o.entry("look").or_insert_with(|| serde_json::to_value(self.look).unwrap_or(Value::Null));
            o.entry("look_options").or_insert_with(|| serde_json::to_value(self.look_options).unwrap_or(Value::Null));
            if let Some(Value::Object(c)) = o.get_mut("curve") {
                c.entry("mode").or_insert_with(|| serde_json::to_value(self.curve.mode).unwrap_or(Value::Null));
            }
        }
        v
    }

    pub fn from_json(v: &Value) -> Result<DevelopSettings, serde_json::Error> {
        // serde reads a struct from an array too, so `[]` would load as defaults and a preset of
        // `[]` would reset every edit.
        if !v.is_object() {
            return Err(<serde_json::Error as serde::de::Error>::custom("develop settings must be a JSON object"));
        }
        let settings: Self = serde_json::from_value(v.clone())?;
        if !settings.color_cal.valid_illuminant() {
            return Err(<serde_json::Error as serde::de::Error>::custom(
                "invalid custom calibration illuminant: choose a physical white with positive adaptation responses",
            ));
        }
        Ok(settings)
    }

    /// [`Self::from_json`] for settings from outside the app, such as a sidecar's `lc:settings`:
    /// every slider clamped through its control spec and the crop angle kept within ±45° (not
    /// finite: 0). The crop rect is bounded where the photo's size is known
    /// (`CropGeometry::bounded`, applied by the pipeline).
    pub fn from_untrusted_json(v: &Value) -> Result<DevelopSettings, serde_json::Error> {
        let mut s = DevelopSettings::from_json(v)?;
        for c in controls::CONTROLS {
            if let Some(v) = controls::get(&s, c.id) {
                controls::set(&mut s, c.id, v);
            }
        }
        let g = &mut s.crop.geometry;
        g.angle = if g.angle.is_finite() { g.angle.clamp(-45.0, 45.0) } else { 0.0 };
        Ok(s)
    }

    /// Merge a partial JSON object into these settings (fields not mentioned are kept).
    pub fn merged(&self, partial: &Value) -> Result<DevelopSettings, serde_json::Error> {
        let mut v = self.to_json();
        presets::deep_merge(&mut v, partial);
        DevelopSettings::from_json(&v)
    }

    /// Stable 64-bit hash of the settings (FNV-1a over canonical JSON), for preview cache keys.
    pub fn hash64(&self) -> u64 {
        let s = serde_json::to_string(self).unwrap_or_default();
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    /// True if nothing differs from a fresh default (ignoring white balance "as shot" values).
    pub fn is_unedited(&self) -> bool {
        let mut a = self.clone();
        let d = DevelopSettings::default();
        a.wb = d.wb;
        a == d
    }

    pub fn section_enabled(&self, section: &str) -> bool {
        !self.disabled_sections.iter().any(|s| s == section)
    }

    /// The settings as rendered: with Basic ("light", white balance and the curve included) or
    /// Color switched off, that section's adjustments are at their defaults. The pipeline switches
    /// every other section off where it applies it, Skin Tone's own switch included. The B&W
    /// treatment sits outside the Color section and stays. Borrowed while both are on.
    pub fn effective(&self) -> Cow<'_, DevelopSettings> {
        let (light, color) = (self.section_enabled("light"), self.section_enabled("color"));
        if light && color {
            return Cow::Borrowed(self);
        }
        let defaults = DevelopSettings::default();
        let mut s = self.clone();
        if !light {
            for section in [Section::WhiteBalance, Section::Light, Section::Curve] {
                s.reset_section_to(section, &defaults);
            }
        }
        if !color {
            for section in [Section::Color, Section::Mixer, Section::BwMix, Section::Grading] {
                s.reset_section_to(section, &defaults);
            }
            s.point_colors.clear();
        }
        Cow::Owned(s)
    }

    /// An automatic Upright mode is in effect without the transform analysed from this photo's
    /// own lines (settings pasted, synced or applied from a preset, or read from XMP).
    pub fn upright_unsolved(&self) -> bool {
        self.section_enabled("geometry")
            && self.geometry.upright_transform.is_none()
            && !matches!(self.geometry.upright, Upright::Off | Upright::Guided)
    }

    pub fn set_section_enabled(&mut self, section: &str, on: bool) {
        self.disabled_sections.retain(|s| s != section);
        if !on {
            self.disabled_sections.push(section.to_string());
        }
    }

    /// Reset `section` to what it is in `base` (a photo's own defaults: a raw's sharpening and
    /// colour noise reduction, its as-shot white balance, its default preset's look).
    pub fn reset_section_to(&mut self, section: Section, base: &DevelopSettings) {
        for c in controls::in_section(section) {
            controls::set(self, c.id, controls::get(base, c.id).unwrap_or(c.default));
        }
        match section {
            Section::Curve => self.curve = base.curve.clone(),
            Section::WhiteBalance => self.wb.mode = base.wb.mode,
            // the film stock too; whether the conversion is on stays as it was
            Section::Negative => self.negative = Negative { enabled: self.negative.enabled, ..base.negative },
            // the tools' other settings too; whether they are on and the highlight mode (the
            // Rendering block's) stay as they were
            Section::Raw => {
                let (on, highlights) = (self.raw.capture.enabled, self.raw.highlights);
                self.raw = base.raw;
                self.raw.capture.enabled = on;
                self.raw.highlights = highlights;
            }
            Section::LensDb => self.lens_db = LensDb { enabled: self.lens_db.enabled, ..base.lens_db.clone() },
            Section::ToneEq => self.tone_eq = ToneEq { enabled: self.tone_eq.enabled, ..base.tone_eq },
            Section::SkinTone => self.skin_tone = base.skin_tone,
            Section::ColorCal => self.color_cal = ColorCal { enabled: self.color_cal.enabled, ..base.color_cal },
            _ => {}
        }
    }

    /// Whether resetting `sections` to `base` would change nothing: a section header draws its
    /// reset arrow only while this is false.
    pub fn at_defaults(&self, sections: &[Section], base: &DevelopSettings) -> bool {
        let mut reset = self.clone();
        for &s in sections {
            reset.reset_section_to(s, base);
        }
        reset == *self
    }

    /// Next free mask id: one past the highest, or, when that is `u32::MAX` (ids come from files,
    /// pastes and agents), the lowest one no mask uses.
    pub fn next_mask_id(&self) -> u32 {
        let used = |id: u32| self.masks.iter().any(|m| m.id == id);
        match self.masks.iter().map(|m| m.id).max() {
            None => 1,
            // fewer masks than ids: one of the first `masks.len() + 1` is free
            Some(max) => max.checked_add(1).or_else(|| (1..=u32::MAX).find(|&id| !used(id))).unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests_ai;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Settings with one colour-range mask of `n` distinct samples (built in code, so not capped).
    fn color_range_settings(n: usize) -> DevelopSettings {
        let samples = (0..n).map(|i| [i as f64 / 1000.0, 0.1, -0.1]).collect();
        let mut s = DevelopSettings::default();
        s.masks.push(Mask {
            id: 1,
            components: vec![MaskComponent {
                enabled: true,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::ColorRange { samples, refine: 50.0 },
            }],
            ..Default::default()
        });
        s
    }

    fn color_range_samples(s: &DevelopSettings) -> &[[f64; 3]] {
        match s.masks.first().and_then(|m| m.components.first()).map(|c| &c.shape) {
            Some(MaskShape::ColorRange { samples, .. }) => samples,
            other => panic!("expected a colour range, got {other:?}"),
        }
    }

    /// A sidecar's `lc:settings`, a preset, `develop.merge` or a catalog / history load took any
    /// number of colour-range samples (render cost is pixels x samples). Every load keeps the first
    /// [`MAX_COLOR_RANGE_SAMPLES`], in order.
    #[test]
    fn color_range_samples_are_capped_however_settings_load() {
        let big = color_range_settings(1000);
        let want = &color_range_samples(&big)[..MAX_COLOR_RANGE_SAMPLES];
        let v = big.to_json();
        let loaded = DevelopSettings::from_json(&v).unwrap();
        assert_eq!(color_range_samples(&loaded), want);
        let from_str: DevelopSettings = serde_json::from_str(&v.to_string()).unwrap();
        assert_eq!(color_range_samples(&from_str), want);
        let merged = DevelopSettings::default().merged(&json!({"masks": v["masks"]})).unwrap();
        assert_eq!(color_range_samples(&merged), want);
        let preset = presets::Preset {
            id: "p".into(),
            name: "P".into(),
            group: "G".into(),
            settings: json!({"masks": v["masks"]}),
            favorite: false,
            builtin: false,
        };
        assert_eq!(color_range_samples(&preset.apply(&DevelopSettings::default(), 1.0)), want);
        // a capped list round-trips, and a short one is unchanged
        assert_eq!(DevelopSettings::from_json(&loaded.to_json()).unwrap(), loaded);
        let few = color_range_settings(2);
        assert_eq!(DevelopSettings::from_json(&few.to_json()).unwrap(), few);
        // a list that isn't samples is still refused
        let mut bad = v.clone();
        bad["masks"][0]["components"][0]["shape"]["samples"] = json!([[0.1, 0.2]]);
        assert!(DevelopSettings::from_json(&bad).is_err());
    }

    #[test]
    fn next_mask_id_after_the_highest_id_is_unused() {
        // ids come from files, pastes and agents: one at the limit must not overflow (a panic in
        // debug builds) or wrap to an id another mask has
        let mut s = DevelopSettings::default();
        assert_eq!(s.next_mask_id(), 1);
        s.masks = vec![Mask { id: u32::MAX, ..Default::default() }, Mask { id: 1, ..Default::default() }];
        let next = s.next_mask_id();
        assert!(!s.masks.iter().any(|m| m.id == next), "{next}");
        assert_eq!(next, 2);
    }

    #[test]
    fn sections_reset_to_the_photos_own_defaults() {
        let raw = DevelopSettings::for_raw(5200.0, 4.0);
        let mut d = raw.clone();
        d.detail.sharpen_amount = 90.0;
        d.detail.nr_color = 0.0;
        d.detail.nr_luminance = 30.0;
        d.wb = WhiteBalance { mode: WbMode::Custom, temp: 3000.0, tint: 20.0 };
        d.reset_section_to(Section::Detail, &raw);
        assert_eq!((d.detail.sharpen_amount, d.detail.nr_color, d.detail.nr_luminance), (40.0, 25.0, 0.0));
        d.color.vibrance = 30.0;
        d.reset_section_to(Section::Color, &raw);
        assert_eq!(d.color.vibrance, 0.0);
        assert_ne!(d.wb, raw.wb, "white balance is its own section");
        d.reset_section_to(Section::WhiteBalance, &raw);
        assert_eq!(d.wb, raw.wb, "the as-shot white balance");
        d.reset_section_to(Section::Detail, &DevelopSettings::default());
        assert_eq!((d.detail.sharpen_amount, d.detail.nr_color), (0.0, 0.0), "the generic defaults");
    }

    #[test]
    fn sections_are_at_their_defaults_until_one_of_them_changes() {
        let raw = DevelopSettings::for_raw(5200.0, 4.0);
        let basic = [Section::WhiteBalance, Section::Light, Section::Curve];
        let mut d = raw.clone();
        assert!(d.at_defaults(&basic, &raw));
        d.curve.master = [(0.0, 0.0), (0.5, 0.6), (1.0, 1.0)].map(|(x, y)| lightcraft_geom::Point::new(x, y)).to_vec();
        assert!(!d.at_defaults(&basic, &raw), "a curve point");
        assert!(d.at_defaults(&[Section::Detail], &raw), "another section");
        d.curve = raw.curve.clone();
        d.wb.mode = WbMode::Daylight;
        assert!(!d.at_defaults(&basic, &raw), "a white balance preset");
        // the on/off switch is not a setting the arrow resets
        let mut off = raw.clone();
        off.set_section_enabled("detail", false);
        assert!(off.at_defaults(&[Section::Detail], &raw));
    }

    #[test]
    fn old_embedded_lens_records_load_and_radial_tables_roundtrip() {
        let old: EmbeddedLens = serde_json::from_value(json!({"warp": null, "vignette": null})).unwrap();
        assert_eq!(old, EmbeddedLens::default());
        let old_warp: EmbeddedWarp = serde_json::from_value(json!({"planes": [[1.0,0.0,0.0,0.0,0.0,0.0], [1.0,0.0,0.0,0.0,0.0,0.0], [1.0,0.0,0.0,0.0,0.0,0.0]], "center": {"x": 0.5,"y": 0.5}, "radius": 0.6})).unwrap();
        assert!(!old_warp.fisheye);
        let mut radial = EmbeddedRadial { count: 2, vig_count: 2, radius: 0.6, ..Default::default() };
        radial.knots[..2].copy_from_slice(&[0.0, 1.0]);
        radial.scales = [[1.0; 16]; 3];
        radial.attenuation = [0.8; 16];
        let lens = EmbeddedLens { radial: Some(radial), ..Default::default() };
        assert_eq!(serde_json::from_value::<EmbeddedLens>(serde_json::to_value(lens).unwrap()).unwrap(), lens);
    }

    #[test]
    fn serde_roundtrip_default_and_edited() {
        let mut s = DevelopSettings::default();
        controls::set(&mut s, "light.exposure", 1.25);
        s.masks.push(Mask {
            id: 1,
            components: vec![MaskComponent {
                enabled: true,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial {
                    center: lightcraft_geom::Point::new(0.5, 0.5),
                    rx: 0.2,
                    ry: 0.1,
                    angle: 10.0,
                    feather: 50.0,
                    invert: false,
                },
            }],
            ..Default::default()
        });
        let v = s.to_json();
        let back = DevelopSettings::from_json(&v).unwrap();
        assert_eq!(back, s);
        assert_ne!(back.hash64(), DevelopSettings::default().hash64());
    }

    #[test]
    fn merge_partial() {
        let s = DevelopSettings::default();
        let m = s.merged(&json!({"light": {"contrast": 20}, "effects": {"clarity": 10}})).unwrap();
        assert_eq!(m.light.contrast, 20.0);
        assert_eq!(m.effects.clarity, 10.0);
        assert_eq!(m.light.exposure, 0.0);
    }

    #[test]
    fn unedited_and_reset() {
        let mut s = DevelopSettings::default();
        s.wb.temp = 5000.0;
        assert!(s.is_unedited());
        s.light.exposure = 1.0;
        s.light.shadows = 30.0;
        assert!(!s.is_unedited());
        s.reset_section_to(Section::Light, &DevelopSettings::default());
        assert!(s.is_unedited());
    }

    #[test]
    fn negative_defaults_off_and_old_json_reads_as_disabled() {
        // settings written before the negative conversion existed
        let old = json!({"version": 1, "light": {"exposure": 0.3}, "calibration": {"red_hue": 5.0}, "disabled_sections": []});
        let s = DevelopSettings::from_json(&old).unwrap();
        assert!(!s.negative.enabled);
        assert_eq!(s.negative, Negative::default());
        // a default conversion is left out of the JSON: existing settings hash and serialize as before
        assert!(s.to_json().get("negative").is_none());
        assert!(DevelopSettings::default().to_json().get("negative").is_none());
        assert!(s.to_json_full().get("negative").is_some());
        // a partial section fills in the rest from the defaults
        let s = DevelopSettings::from_json(&json!({"negative": {"enabled": true, "film": "bw", "dmin": {"r": 0.8}}})).unwrap();
        assert!(s.negative.enabled);
        assert_eq!(s.negative.film, FilmStock::Bw);
        assert_eq!(s.negative.dmin, FilmRgb::new(0.8, 1.0, 1.0));
        assert_eq!(s.negative.d_max, 2.046);
        assert!(!s.is_unedited());
        // round trip, and the hash sees the section
        let back = DevelopSettings::from_json(&s.to_json()).unwrap();
        assert_eq!(back, s);
        assert_ne!(s.hash64(), DevelopSettings::default().hash64());
        let mut stock = DevelopSettings::default();
        stock.negative.film = FilmStock::Slide;
        assert_eq!(DevelopSettings::from_json(&stock.to_json()).unwrap(), stock);
    }

    #[test]
    fn unknown_process_fields_are_ignored_and_looks_roundtrip() {
        let s = DevelopSettings::from_json(&json!({"look": "sigmoid", "curve": {"mode": "rgb"}})).unwrap();
        assert_eq!((s.look, s.curve.mode), (Look::Sigmoid, CurveMode::Rgb));
        assert!(s.to_json_full().get("process").is_none());
        assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
        assert_eq!(DevelopSettings::from_json(&json!({"process": "unknown-future-version"})).unwrap(), DevelopSettings::default());
        assert_eq!(extract_groups(&s, &[SettingsGroup::Profile])["look"], "sigmoid");
        assert_eq!(Look::from_id("Camera"), Some(Look::Camera));
    }

    #[test]
    fn settings_without_a_look_take_profile_curve_and_a_saved_soft_film_stays() {
        assert_eq!(DevelopSettings::from_json(&json!({"version": 1})).unwrap().look, Look::Profile);
        let soft = DevelopSettings::from_json(&json!({"look": "adobe"})).unwrap();
        assert_eq!(soft.look, Look::Adobe);
        assert_eq!(soft.to_json()["look"], "adobe");
        assert_eq!(DevelopSettings::from_json(&soft.to_json()).unwrap(), soft);
        assert!(DevelopSettings::default().to_json().get("look").is_none());
    }

    #[test]
    fn toolset_sections_default_off_and_left_out_of_old_json() {
        let old = json!({"version": 1, "light": {"exposure": 0.3}, "optics": {"lens_profile": true}, "disabled_sections": []});
        let s = DevelopSettings::from_json(&old).unwrap();
        assert_eq!((s.raw, s.tone_eq, s.color_cal), (RawProcessing::default(), ToneEq::default(), ColorCal::default()));
        assert_eq!(s.lens_db, LensDb::default());
        assert!(!s.raw.capture.enabled && !s.tone_eq.enabled && !s.color_cal.enabled && !s.lens_db.enabled);
        let v = s.to_json();
        for k in ["raw", "lens_db", "tone_eq", "color_cal"] {
            assert!(v.get(k).is_none(), "{k} written for old settings");
            assert!(s.to_json_full().get(k).is_some(), "{k} in the full JSON");
        }
        // partial sections fill in from the defaults, round-trip, and change the hash
        let s = DevelopSettings::from_json(&json!({
            "raw": {"demosaic": "rcd", "highlights": "opposed", "capture": {"enabled": true}},
            "lens_db": {"enabled": true, "lens": {"maker": "Canon", "model": "EF 50mm f/1.8"}},
            "tone_eq": {"enabled": true, "ev4": 0.5},
            "color_cal": {"enabled": true, "illuminant": "a", "adaptation": "bradford"}
        }))
        .unwrap();
        assert_eq!((s.raw.demosaic, s.raw.highlights, s.raw.capture.iterations), (Demosaic::Rcd, HighlightMode::Opposed, 8.0));
        assert_eq!(s.tone_eq.zones()[4], 0.5);
        assert_eq!((s.color_cal.illuminant, s.color_cal.adaptation, s.color_cal.gamut), (Illuminant::A, Adaptation::Bradford, 1.0));
        assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
        assert_ne!(s.hash64(), DevelopSettings::default().hash64());
        // controls, copy groups, reset
        let mut c = s.clone();
        assert!(controls::set(&mut c, "toneEq.ev8", 5.0));
        assert_eq!(c.tone_eq.ev8, 2.0, "clamped");
        assert!(controls::set(&mut c, "raw.captureRadius", 0.8) && controls::set(&mut c, "lensDb.vignetting", 50.0));
        let copied = apply_partial(&DevelopSettings::default(), &extract_groups(&c, &SettingsGroup::default_copy()), 1.0);
        assert_eq!((copied.raw, copied.tone_eq, copied.color_cal), (c.raw, c.tone_eq, c.color_cal));
        assert_eq!(copied.lens_db, c.lens_db);
        c.reset_section_to(Section::ToneEq, &DevelopSettings::default());
        assert_eq!(c.tone_eq, ToneEq { enabled: true, ..Default::default() });
        c.reset_section_to(Section::Raw, &DevelopSettings::default());
        assert!(c.raw.capture.enabled && c.raw.demosaic == Demosaic::Auto);
        assert_eq!(c.raw.highlights, HighlightMode::Opposed, "the Rendering block's highlight mode stays");
        // pasting a photo without them turns them off
        let off = apply_partial(&c, &extract_groups(&DevelopSettings::default(), &SettingsGroup::default_copy()), 1.0);
        assert_eq!((off.raw, off.tone_eq.enabled, off.color_cal.enabled, off.lens_db.enabled), (RawProcessing::default(), false, false, false));
    }

    #[test]
    fn inpaint_opposed_is_the_default_and_a_stored_reconstruct_stays() {
        assert_eq!(DevelopSettings::default().raw.highlights, HighlightMode::Opposed);
        assert_eq!(DevelopSettings::for_raw(5200.0, 4.0).raw.highlights, HighlightMode::Opposed);
        // no `raw` section, or one without a mode, reads as the default
        assert_eq!(DevelopSettings::from_json(&json!({"light": {"exposure": 0.3}})).unwrap().raw, RawProcessing::default());
        let picked = DevelopSettings::from_json(&json!({"raw": {"demosaic": "rcd"}})).unwrap();
        assert_eq!((picked.raw.demosaic, picked.raw.highlights), (Demosaic::Rcd, HighlightMode::Opposed));

        // Reconstruct stored explicitly (a preset saved with `to_json_full`) stays, and is an edit
        let mut reconstruct = DevelopSettings::default();
        reconstruct.raw.highlights = HighlightMode::Reconstruct;
        let full = reconstruct.to_json_full();
        assert_eq!(full["raw"]["highlights"], "reconstruct");
        assert_eq!(DevelopSettings::from_json(&full).unwrap(), reconstruct);
        assert_eq!(DevelopSettings::from_json(&reconstruct.to_json()).unwrap(), reconstruct);
        assert_eq!(DevelopSettings::default().merged(&json!({"raw": {"highlights": "reconstruct"}})).unwrap(), reconstruct);
        assert!(DevelopSettings::default().is_unedited());
        assert!(!reconstruct.is_unedited());
    }

    #[test]
    fn negative_merges_copies_and_resets() {
        let s = DevelopSettings::default().merged(&json!({"negative": {"enabled": true, "d_max": 1.6}})).unwrap();
        assert!(s.negative.enabled);
        assert_eq!(s.negative.d_max, 1.6);
        assert_eq!(s.negative.gamma, 4.0);
        // copy/paste: the Negative group carries the conversion, also when it is off (and left out
        // of the JSON) on the source photo
        let off = extract_groups(&DevelopSettings::default(), &[SettingsGroup::Negative]);
        assert_eq!(off["negative"]["enabled"], json!(false));
        let pasted = apply_partial(&s, &off, 1.0);
        assert_eq!(pasted.negative, Negative::default());
        let on = extract_groups(&s, &SettingsGroup::default_copy());
        assert_eq!(apply_partial(&DevelopSettings::default(), &on, 1.0).negative, s.negative);
        // a preset at a low amount onto a photo without a conversion still applies
        let half = apply_partial(&DevelopSettings::default(), &json!({"negative": {"d_max": 3.046}}), 0.25);
        assert!((half.negative.d_max - 2.296).abs() < 1e-9, "{}", half.negative.d_max);
        // controls address the section
        let mut c = s.clone();
        assert!(controls::set(&mut c, "negative.dminG", 0.5));
        assert!(controls::set(&mut c, "negative.wbHighB", 9.0));
        assert_eq!(c.negative.dmin.g, 0.5);
        assert_eq!(c.negative.wb_high.b, 2.0, "clamped to negadoctor's range");
        c.negative.film = FilmStock::Bw;
        c.reset_section_to(Section::Negative, &DevelopSettings::default());
        assert_eq!(c.negative, Negative { enabled: true, ..Negative::default() });
    }

    #[test]
    fn masks_written_before_layers_load_and_serialize_unchanged() {
        let old = json!({"masks": [{"id": 3, "name": "Sky", "visible": true, "invert": false, "components": [],
            "adjust": {"exposure": -0.5, "saturation": 20.0, "amount": 80.0}}]});
        let s = DevelopSettings::from_json(&old).unwrap();
        let m = &s.masks[0];
        assert_eq!((m.opacity, m.tools.is_empty(), m.adjust.exposure, m.adjust.amount), (100.0, true, -0.5, 80.0));
        // nothing new is written: same JSON (and hash) as a mask struct without the new fields
        let v = s.to_json();
        assert!(v["masks"][0].get("opacity").is_none() && v["masks"][0].get("tools").is_none(), "{v}");
        assert_eq!(DevelopSettings::from_json(&v).unwrap(), s);
        let mut expected = old["masks"][0].clone();
        let full = serde_json::to_value(LocalAdjustments { exposure: -0.5, saturation: 20.0, amount: 80.0, ..Default::default() }).unwrap();
        expected["adjust"] = full;
        assert_eq!(v["masks"][0], expected);
    }

    #[test]
    fn layer_tools_are_sparse_and_round_trip() {
        let mut m = Mask { id: 1, opacity: 40.0, ..Default::default() };
        m.tools.curve =
            Some(ToneCurve { master: vec![lightcraft_geom::Point::new(0.0, 0.1), lightcraft_geom::Point::new(1.0, 0.9)], ..Default::default() });
        m.tools.grading = Some(ColorGrading { shadows: Wheel { hue: 200.0, sat: 30.0, lum: 0.0 }, ..Default::default() });
        let v = serde_json::to_value(&m).unwrap();
        let keys: Vec<&String> = v["tools"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["curve", "grading"]);
        assert_eq!(v["opacity"], json!(40.0));
        assert_eq!(serde_json::from_value::<Mask>(v).unwrap(), m);
        assert_eq!(m.tools.used_keys(), ["curve", "grading"]);
        assert!(m.tools.is_set("curve") && !m.tools.is_set("light"));
    }

    #[test]
    fn layer_tools_merge_like_presets() {
        let t = LayerTools::default();
        let t = t.merged((5000.0, 4.0), &json!({"light": {"exposure": 9.0}, "mixer": {"blue": {"sat": -40}}})).unwrap();
        assert_eq!(t.light.unwrap().exposure, 5.0, "clamped by the control spec");
        assert_eq!(t.mixer.unwrap().blue.sat, -40.0);
        assert_eq!(t.used_keys(), ["light", "mixer"]);
        // merging keeps what's there; null drops a section
        let t = t.merged((5000.0, 4.0), &json!({"light": {"contrast": 20}, "mixer": null})).unwrap();
        assert_eq!((t.light.unwrap().exposure, t.light.unwrap().contrast), (5.0, 20.0));
        assert!(t.mixer.is_none());
        // image-level tools are refused
        assert!(t.merged((5000.0, 4.0), &json!({"optics": {"distortion": 10}})).is_err());
        assert!(t.merged((5000.0, 4.0), &json!({"light": {"exposure": "lots"}})).is_err());
        // white balance starts from the photo's
        let w = LayerTools::default().set_controls((5000.0, 4.0), &[("wb.tint".into(), 12.0)]).unwrap();
        assert_eq!(w.wb, Some(WhiteBalance { mode: WbMode::Custom, temp: 5000.0, tint: 12.0 }));
        assert_eq!(LayerTools::default().view((5000.0, 4.0)).wb.temp, 5000.0);
        // controls by id; indexed ones too
        let p = LayerTools { point_colors: Some(vec![PointColor::default()]), ..Default::default() };
        let p = p.set_controls((6500.0, 0.0), &[("pointColor.0.hueShift".into(), 30.0), ("effects.clarity".into(), 15.0)]).unwrap();
        assert_eq!(p.point_colors.unwrap()[0].hue_shift, 30.0);
        assert_eq!(p.effects.unwrap().clarity, 15.0);
        assert!(LayerTools::default().set_controls((6500.0, 0.0), &[("optics.distortion".into(), 1.0)]).is_err());
        assert_eq!(layer_key_of_control("bw.red"), Some("bw_mix"));
        assert_eq!(layer_key_of_control("calibration.redHue"), None);
    }

    #[test]
    fn copy_paste_presets_and_sync_carry_layer_tools() {
        let mut a = DevelopSettings::default();
        let mut m = Mask { id: 1, name: "L".into(), opacity: 60.0, ..Default::default() };
        m.tools.light = Some(Light { exposure: 1.0, ..Default::default() });
        a.masks.push(m.clone());
        let clip = extract_groups(&a, &[SettingsGroup::Masks]);
        let pasted = apply_partial(&DevelopSettings::default(), &clip, 1.0);
        assert_eq!(pasted.masks, a.masks);
        // a preset adds its masks, the amount scaling the whole layer (through `adjust.amount`)
        let p = Preset::from_settings("p", "P", "User", &a, &[SettingsGroup::Masks]);
        let half = p.apply(&DevelopSettings::default(), 0.5);
        assert_eq!(half.masks[0].tools, m.tools);
        assert_eq!((half.masks[0].opacity, half.masks[0].adjust.amount), (60.0, 50.0));
    }
}

#[cfg(test)]
mod demosaic_compatibility_tests {
    use super::*;
    #[test]
    fn demosaic_old_settings_and_new_overrides_round_trip() {
        let old: DevelopSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.raw.demosaic, Demosaic::Auto);
        for method in Demosaic::ALL.into_iter().chain([Demosaic::DualRcd]) {
            let mut settings = old.clone();
            settings.raw.demosaic = method;
            let text = serde_json::to_string(&settings).unwrap();
            assert_eq!(serde_json::from_str::<DevelopSettings>(&text).unwrap().raw.demosaic, method);
        }
        for key in ["auto", "ahd", "rcd", "dualRcd", "dualRcdVng", "vng4", "amaze", "dualAmazeVng", "ppg", "bilinear"] {
            let old: DevelopSettings = serde_json::from_value(serde_json::json!({"raw":{"demosaic":key}})).unwrap();
            assert_eq!(serde_json::to_value(old.raw.demosaic).unwrap(), key);
        }
        assert!(Demosaic::DualMarkesteijnVng.is_dual());
    }
}
