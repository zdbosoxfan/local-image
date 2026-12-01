//! Mixer Brush: a reservoir of loaded paint plus a pickup well that mixes in canvas colour.
//!
//! Model (behavioural, our own): each dab samples the canvas colour under its footprint. The pickup
//! colour `P` moves towards it by `wet`. The deposited colour mixes the reservoir `R` (weight
//! `amount × (1 − mix·wet)`) with the pickup (weight `mix·wet`); it lands at `flow` times the total
//! weight. Below 100 % Load the reservoir lasts for a length of stroke (390 px at Load 1 %, 570 px
//! at 5 %, measured; a power law between and above), not a number of dabs: it paints at full
//! strength that far, then the amount steps down to [`DRY_STEP`] and fades with the distance
//! travelled ([`DRY_FADE_PX`]), so low Load strokes dry out. Load 100 % never runs out.
//! A dry brush (`wet = 0`) paints only reservoir colour; an empty, wet brush smears canvas colour.

use photocraft_raster::{Surface, from_rgba, to_rgba};
use serde::{Deserialize, Serialize};

use crate::Stroke;
use crate::retouch::{StrokeTooLarge, alpha_index, apply_dab_stroke, over_native};
use photocraft_geom::Rect;

/// Fraction of the way the pickup colour moves towards the canvas colour per dab at 100 % Wet.
pub const PICKUP_RATE: f32 = 0.25;

/// Stroke length a load lasts at Load 1 %; the reference application paints solid for about 390 px
/// (35 px tip at 25 % spacing). Lower Load values last as long as 1 %.
pub const SUPPLY_AT_1_PERCENT_PX: f32 = 390.0;
/// Exponent of the supply's power law in Load, from the measured 570 px at Load 5 %.
pub const SUPPLY_EXPONENT: f32 = 0.2357;
/// The reservoir amount once the supply runs out: a 35 px soft tip at 25 % spacing then lays down
/// about 68 % alpha, as measured.
pub const DRY_STEP: f32 = 0.45;
/// Stroke length over which a run-out load fades by a factor of e (the measured alpha falls by
/// about × 0.85–0.88 per 30 px).
pub const DRY_FADE_PX: f32 = 170.0;

/// Stroke length a load at `load` (0..1) lasts at full strength; infinite at 100 %.
pub fn supply_length(load: f32) -> f32 {
    if load >= 1.0 {
        return f32::INFINITY;
    }
    SUPPLY_AT_1_PERCENT_PX * (load * 100.0).max(1.0).powf(SUPPLY_EXPONENT)
}

/// The share of a full load left after `travelled` px of stroke at `load`.
pub fn supply_left(load: f32, travelled: f32) -> f32 {
    let length = supply_length(load);
    if travelled < length { 1.0 } else { DRY_STEP * (-(travelled - length) / DRY_FADE_PX).exp() }
}

/// Mixer Brush options (all 0..1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MixerSettings {
    pub wet: f32,
    pub load: f32,
    pub mix: f32,
    pub flow: f32,
    /// Pick up colour from all visible layers instead of the target layer only.
    pub sample_all_layers: bool,
}

impl Default for MixerSettings {
    fn default() -> Self {
        Self { wet: 0.5, load: 0.5, mix: 0.5, flow: 1.0, sample_all_layers: false }
    }
}

/// Paint carried between strokes (session tool state).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MixerState {
    /// Loaded paint (straight RGBA), None = clean/unloaded.
    pub reservoir: Option<[f32; 4]>,
    /// Remaining reservoir amount 0..1.
    pub amount: f32,
    /// Colour picked up from the canvas (straight RGBA), None = clean.
    pub pickup: Option<[f32; 4]>,
}

impl MixerState {
    /// Load the reservoir with a colour (full).
    pub fn load(&mut self, color: [f32; 4]) {
        self.reservoir = Some(color);
        self.amount = 1.0;
    }
    /// Clean the brush (drop the picked-up colour).
    pub fn clean(&mut self) {
        self.pickup = None;
    }
}

/// Paint a Mixer Brush stroke. `sample` is the surface colour is picked up from (the layer itself
/// when None; a flattened composite for Sample All Layers). Returns the damaged rectangle.
pub fn apply_mixer_stroke(
    target: &mut Surface,
    sample: Option<&Surface>,
    stroke: &Stroke,
    m: &MixerSettings,
    state: &mut MixerState,
    selection: Option<&Surface>,
    lock_transparency: bool,
) -> Result<Rect, StrokeTooLarge> {
    let fmt = target.format();
    let n = fmt.channels();
    let a = alpha_index(&fmt);
    let nc = fmt.mode.color_channels();
    let native = |c: [f32; 4]| {
        let mut v = from_rgba(&fmt, c);
        if let Some(ai) = a {
            v[ai] = 1.0;
        }
        v
    };
    let res = state.reservoir.map(native);
    let mut amount = if res.is_some() { state.amount.clamp(0.0, 1.0) } else { 0.0 };
    let mut pickup: Option<Vec<f32>> = state.pickup.map(native);
    let (wet, mix, flow, load) = (m.wet.clamp(0.0, 1.0), m.mix.clamp(0.0, 1.0), m.flow.clamp(0.0, 1.0), m.load.clamp(0.0, 1.0));
    let mut st = stroke.clone();
    st.brush.opacity = 1.0;
    let mut acc = vec![0.0f32; n];
    let mut paint = vec![0.0f32; n];
    // The supply is measured in stroke length between dab centres, the first dab at none.
    let mut travelled = 0.0f32;
    let mut last: Option<(f64, f64)> = None;
    let dmg = apply_dab_stroke(target, &st, selection, lock_transparency, 0, |work, fp| {
        // The dab deposits the supply left at its own distance from the stroke start.
        let (x, y) = (fp.dab.center.x, fp.dab.center.y);
        let step = last.map_or(0.0, |(lx, ly)| (x - lx).hypot(y - ly) as f32);
        let after = travelled + if step.is_finite() { step } else { 0.0 };
        // Far enough past the supply both shares underflow to zero; the load is then simply used up.
        let left = supply_left(load, travelled);
        amount = if left > 0.0 { amount * supply_left(load, after) / left } else { 0.0 };
        travelled = after;
        last = Some((x, y));
        // Transfer › Wetness / Mix Jitter scale the settings per dab.
        let (wet, mix) = (wet * fp.dab.wet.clamp(0.0, 1.0), mix * fp.dab.mix.clamp(0.0, 1.0));
        // Sample the canvas under the dab.
        acc.iter_mut().for_each(|v| *v = 0.0);
        let (mut wsum, mut asum) = (0.0f32, 0.0f32);
        let r = fp.rect.intersect(&work.rect);
        for y in r.y0..r.y1 {
            for x in r.x0..r.x1 {
                let w = fp.at(x, y);
                if w <= 0.0 {
                    continue;
                }
                let px: Vec<f32> = match sample {
                    Some(s) => {
                        let v = s.pixel(x, y);
                        if s.format() == fmt { v } else { from_rgba(&fmt, s.rgba(x, y)) }
                    }
                    None => work.px(x, y).to_vec(),
                };
                let al = a.map_or(1.0, |ai| px[ai]);
                for c in 0..nc {
                    acc[c] += px[c] * w * al;
                }
                wsum += w;
                asum += w * al;
            }
        }
        if asum > 1e-6 && wet > 0.0 {
            let ca = asum / wsum.max(1e-6);
            let canvas: Vec<f32> = (0..n).map(|c| if c < nc { acc[c] / asum } else { 1.0 }).collect();
            pickup = Some(match pickup.take() {
                None => canvas,
                Some(p) => p.iter().zip(&canvas).map(|(p, c)| p + (c - p) * PICKUP_RATE * wet * ca).collect(),
            });
        }
        let wr = if res.is_some() { amount * (1.0 - mix * wet) } else { 0.0 };
        let wp = if pickup.is_some() { mix * wet } else { 0.0 };
        let total = wr + wp;
        if total > 1e-6 {
            for c in 0..n {
                let rv = res.as_ref().map_or(0.0, |v| v[c]);
                let pv = pickup.as_ref().map_or(0.0, |v| v[c]);
                paint[c] = (rv * wr + pv * wp) / total;
            }
            let dep = total.min(1.0) * flow;
            for y in r.y0..r.y1 {
                for x in r.x0..r.x1 {
                    let k = fp.at(x, y) * dep;
                    if k > 0.0 {
                        over_native(&fmt, work.px_mut(x, y), &paint, k, lock_transparency);
                    }
                }
            }
        }
    })?;
    state.amount = amount;
    state.pickup = pickup.map(|p| to_rgba(&fmt, &p));
    Ok(dmg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BrushSettings, StrokePoint};
    use photocraft_color::PixelFormat;

    fn stroke(y: f64) -> Stroke {
        Stroke {
            brush: BrushSettings { size: 8.0, hardness: 1.0, spacing: 0.25, pressure_size: false, ..Default::default() },
            points: vec![StrokePoint::new(4.0, y, 1.0), StrokePoint::new(196.0, y, 1.0)],
        }
    }

    #[test]
    fn low_load_runs_dry_and_full_load_does_not() {
        // The load lasts for a length of stroke (390 px at the lowest Load), so the stroke is longer
        // than that.
        let mut long = stroke(10.0);
        long.points[1].x = 796.0;
        for (load, expect_dry) in [(0.0, true), (1.0, false)] {
            let mut s = Surface::new(PixelFormat::RGBA8);
            let mut st = MixerState::default();
            st.load([1.0, 0.0, 0.0, 1.0]);
            apply_mixer_stroke(&mut s, None, &long, &MixerSettings { wet: 0.0, load, mix: 0.0, flow: 1.0, ..Default::default() }, &mut st, None, false)
                .unwrap();
            let (start, end) = (s.rgba(10, 10)[3], s.rgba(790, 10)[3]);
            assert!(start > 0.95, "{start}");
            if expect_dry {
                assert!(end < start * 0.6, "load {load}: {start} → {end}");
                assert!(st.amount < 0.2);
            } else {
                assert!(end > 0.95, "{end}");
                assert!((st.amount - 1.0).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn wet_brush_picks_up_and_smears_canvas_colour() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        // Blue canvas on the left half, white on the right.
        s.fill_rect(Rect::new(0, 0, 100, 20), &[0.0, 0.0, 1.0, 1.0]);
        s.fill_rect(Rect::new(100, 0, 200, 20), &[1.0, 1.0, 1.0, 1.0]);
        let mut st = MixerState::default();
        st.load([1.0, 0.0, 0.0, 1.0]);
        apply_mixer_stroke(
            &mut s,
            None,
            &stroke(10.0),
            &MixerSettings { wet: 1.0, load: 0.3, mix: 0.9, flow: 1.0, ..Default::default() },
            &mut st,
            None,
            false,
        )
        .unwrap();
        // Blue is dragged into the white half.
        let c = s.rgba(115, 10);
        assert!(c[2] > c[1] + 0.05 && c[1] < 0.95, "{c:?}");
        // The pickup well now holds a canvas-contaminated colour.
        let p = st.pickup.unwrap();
        assert!(p[2] > 0.2, "{p:?}");
        st.clean();
        assert!(st.pickup.is_none());
    }

    #[test]
    fn dry_empty_brush_paints_nothing() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        let mut st = MixerState::default();
        let dmg = apply_mixer_stroke(&mut s, None, &stroke(10.0), &MixerSettings { wet: 0.0, ..Default::default() }, &mut st, None, false).unwrap();
        assert!(!dmg.is_empty());
        assert_eq!(s.rgba(50, 10)[3], 0.0);
    }

    #[test]
    fn transfer_wetness_control_scales_pickup_per_dab() {
        // Wetness on Pen Pressure: no pressure means a dry brush (no pickup), full pressure picks up.
        let run = |pressure: f32| {
            let mut s = Surface::new(PixelFormat::RGBA8);
            s.fill_rect(Rect::new(0, 0, 200, 20), &[0.0, 0.0, 1.0, 1.0]);
            let mut st = MixerState::default();
            st.load([1.0, 0.0, 0.0, 1.0]);
            let mut k = stroke(10.0);
            k.brush.transfer = crate::Transfer { enabled: true, wetness: crate::Dynamic::controlled(crate::Control::PenPressure), ..Default::default() };
            for p in &mut k.points {
                p.pressure = pressure;
            }
            apply_mixer_stroke(&mut s, None, &k, &MixerSettings { wet: 1.0, load: 1.0, mix: 1.0, flow: 1.0, ..Default::default() }, &mut st, None, false)
                .unwrap();
            st.pickup
        };
        assert!(run(0.0).is_none());
        assert!(run(1.0).is_some_and(|p| p[2] > 0.2));
    }
}
