//! Merge to HDR Pro's defaults and ranges: 16 bit by default, Local Adaptation Gamma up to 9.99,
//! Exposure and Gamma's Gamma up to 9.

use super::*;

const W: usize = 48;
const H: usize = 32;

/// Three exposures (EV 0, 2, 4) of a ramp with texture, as 8-bit documents.
fn exposures() -> Session {
    let mut s = Session::new();
    for (k, dt) in [1.0f32, 4.0, 16.0].into_iter().enumerate() {
        let px: Vec<[f32; 4]> = (0..W * H)
            .map(|i| {
                let (x, y) = ((i % W) as f32 / W as f32, (i / W) as f32);
                let r = 0.004 * 2f32.powf(x * 9.0) * (1.0 + 0.2 * (y * 0.5).sin());
                let v = (r * dt).min(1.0).powf(0.45);
                [v, v * 0.9, v * 0.8, 1.0]
            })
            .collect();
        s.add_document(doc_from(&format!("e{k}"), &px, W, H, SampleType::U8), None);
    }
    s
}

/// The merge with `extra` params on top of the exposures; the result's depth and 8-bit levels.
fn merged(extra: Value) -> (SampleType, Vec<i32>) {
    let mut s = exposures();
    let mut p = json!({"useOpenDocuments": true, "exposures": [0, 2, 4], "align": false});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    s.execute("file.automate.mergeToHdrPro", p).unwrap();
    let d = &s.active().unwrap().doc;
    let surf = d.layers[0].surface().unwrap();
    let levels = (0..W * H).flat_map(|i| surf.rgba((i % W) as i32, (i / W) as i32)).map(|v| (v * 255.0).round() as i32).collect();
    (d.depth, levels)
}

#[test]
fn the_mode_defaults_to_16_bit() {
    assert_eq!(merged(json!({"method": "exposureGamma"})).0, SampleType::U16);
    assert_eq!(merged(json!({"mode": "32"})).0, SampleType::F32);
}

#[test]
fn gamma_covers_its_whole_range() {
    let (_, five) = merged(json!({"gamma": 5}));
    let (_, two) = merged(json!({"gamma": 2}));
    assert_ne!(five, two, "Local Adaptation: gamma 5 differs from gamma 2");
    let eg = |g: f64| merged(json!({"method": "exposureGamma", "gamma": g})).1;
    assert_ne!(eg(5.0), eg(2.0));
    assert_eq!(eg(20.0), eg(9.0), "past 9 the value is clamped");
}
