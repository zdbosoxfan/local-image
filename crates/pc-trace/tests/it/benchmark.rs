use crate::common;
use common::*;
use pc_trace::{Fitter, Image, Params, Preset, trace};
use std::{path::PathBuf, time::Instant};
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
/// Re-scores every competitor's committed references for `cases` and applies the
/// B.4 gates. A missing reference is an error: the gate never passes unrun.
fn compare_references(cases: &[Case], scores: &[Score], preset: &str, strict: bool) -> TestResult {
    let mut competitors = Vec::new();
    for tool in ["vtracer-alpha4", "vtracer-065", "potrace-116"] {
        if tool == "potrace-116" && preset != "black_white" {
            continue;
        }
        let dir = root().join("tests/references").join(tool).join(preset);
        let missing: Vec<_> = cases.iter().map(|c| &c.id).filter(|id| !dir.join(format!("{id}.svg")).is_file()).collect();
        if let Some(first) = missing.first() {
            return Err(format!("{tool}/{preset}: {} of {} references missing, first {first}", missing.len(), cases.len()).into());
        }
        competitors.push(cases.iter().map(|c| reference_score(c, &dir.join(format!("{}.svg", c.id)))).collect::<TestResult<Vec<_>>>()?);
    }
    gates(scores, &competitors, strict)
}
#[test]
fn fast_six_image_benchmark() -> TestResult {
    let mut cases = Vec::new();
    for (i, variant) in Variant::ALL.into_iter().enumerate() {
        cases.push(case(i, 256, variant)?);
    }
    // Competitor gates run in logo_competitor_gates; here each trace must at
    // least beat an empty white canvas on MS-SSIM.
    let empty = image::RgbImage::from_pixel(256, 256, image::Rgb([255; 3]));
    let controls: Vec<f64> = cases.iter().map(|c| photocraft_testkit::vector::ssim_ms(&c.clean, &empty)).collect::<Result<_, _>>()?;
    for (preset, name) in PRESETS {
        let params = Params::for_preset(preset);
        for (c, &control) in cases.iter().zip(&controls) {
            let start = Instant::now();
            let out = trace(Image { width: 256, height: 256, rgba: c.input.as_raw() }, &params)?;
            let score = score(c, &out, start.elapsed().as_secs_f64())?;
            eprintln!("{name}/{} fidelity {:.5} MS-SSIM {:.5} nodes {} IoU {:?}", c.id, score.fidelity, score.ms_ssim, score.nodes, score.iou);
            assert!(score.fidelity.is_finite() && score.ms_ssim > control, "trace does not beat empty-canvas MS-SSIM {control}: {score:?}");
            assert!(out.layers.len() <= params.max_colors);
            for l in &out.layers {
                assert!(photocraft_testkit::vector::is_finite(&l.path));
                assert!(
                    photocraft_testkit::vector::self_intersections(&l.path).is_empty(),
                    "{} {:?} crosses itself: {:?}",
                    c.id,
                    l.color,
                    photocraft_testkit::vector::self_intersections(&l.path)
                );
            }
        }
    }
    Ok(())
}
/// Logo is the only preset with committed competitor references (logos 0-2 in
/// every variant at 256, 512 and 1024 px); this gate uses the 256 px set.
#[test]
fn logo_competitor_gates() -> TestResult {
    let mut cases = Vec::new();
    for i in 0..3 {
        for variant in Variant::ALL {
            cases.push(case(i, 256, variant)?);
        }
    }
    let params = Params::for_preset(Preset::Logo);
    let mut scores = Vec::new();
    for c in &cases {
        let start = Instant::now();
        let out = trace(Image { width: 256, height: 256, rgba: c.input.as_raw() }, &params)?;
        scores.push(score(c, &out, start.elapsed().as_secs_f64())?);
    }
    compare_references(&cases, &scores, "logo", true)
}
#[test]
fn benchmark_gates_reject_regressions() -> TestResult {
    let c = case(0, 32, Variant::Clean)?;
    let baseline = score(&c, &c.truth, 0.)?;
    let mut bad = baseline.clone();
    bad.fidelity -= 0.006;
    assert!(gates(&[bad], &[vec![baseline.clone()]], true).is_err());
    let mut bad = baseline.clone();
    bad.nodes = baseline.nodes * 2;
    assert!(gates(&[bad], &[vec![baseline.clone()]], true).is_err());
    gates(std::slice::from_ref(&baseline), &[vec![baseline.clone()]], true)?;
    Ok(())
}
#[test]
fn competitor_gate_fails_when_references_are_missing() -> TestResult {
    // No reference is committed at 32 px, so the gate cannot run and must say so.
    let c = case(0, 32, Variant::Clean)?;
    let ours = score(&c, &c.truth, 0.)?;
    let err = compare_references(std::slice::from_ref(&c), &[ours], "logo", true).unwrap_err();
    assert!(err.to_string().contains("references missing"), "{err}");
    Ok(())
}
#[test]
fn reference_nodes_count_closed_anchors_once() -> TestResult {
    let c = case(0, 32, Variant::Clean)?;
    let dir = root().join("../../target/trace-bench");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("node-metric-fixture.svg");
    for (data, count) in [("M1 1L31 1L31 31L1 31L1 1Z", 4), ("M1 1L31 1L31 31L1 31Z", 4), ("M1 1C31 1 31 31 1 1Z", 1)] {
        std::fs::write(&file, format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><path d="{data}"/></svg>"#))?;
        assert_eq!(reference_score(&c, &file)?.nodes, count);
    }
    std::fs::remove_file(file)?;
    Ok(())
}
#[test]
#[ignore = "release-build benchmark over the full corpus and competitor SVGs; run with --release --ignored"]
fn full_quality_benchmark() -> TestResult {
    if cfg!(debug_assertions) {
        return Err("run with --release".into());
    }
    let mut report = serde_json::Map::new();
    let mut failed = Vec::new();
    if external_cases()?.is_empty() {
        failed.push("no external corpus entries (tests/corpus/inputs.json): supply it first, see tests/corpus/SOURCES.md".to_string());
    }
    let dir = root().join("../../target/trace-bench");
    std::fs::create_dir_all(&dir)?;
    for (preset, name) in PRESETS {
        let mut cases = Vec::new();
        let mut scores = Vec::new();
        let mut alternate = Vec::new();
        // Score the preset's own fitter and, except for pixel art, the other fitter;
        // return the preset fitter's trace and fidelity.
        let mut measure = |c: Case| -> TestResult<(pc_trace::Trace, f64)> {
            let image = Image { width: c.input.width(), height: c.input.height(), rgba: c.input.as_raw() };
            let params = Params::for_preset(preset);
            let start = Instant::now();
            let out = trace(image, &params)?;
            let ours = score(&c, &out, start.elapsed().as_secs_f64())?;
            let fidelity = ours.fidelity;
            scores.push(ours);
            if preset != Preset::PixelArt {
                let mut params = params;
                params.fitter = if params.fitter == Fitter::Potrace { Fitter::Spline } else { Fitter::Potrace };
                let start = Instant::now();
                let alt = trace(image, &params)?;
                alternate.push(score(&c, &alt, start.elapsed().as_secs_f64())?);
            }
            cases.push(c);
            Ok((out, fidelity))
        };
        for i in 0..30 {
            if matches!(preset, Preset::BlackWhite | Preset::Silhouette) && i >= 6 {
                continue;
            }
            for size in [256, 512, 1024] {
                for variant in Variant::ALL {
                    measure(case(i, size, variant)?)?;
                }
            }
        }
        for c in external_cases_for(preset)? {
            let id = c.id.clone();
            let (out, fidelity) = measure(c)?;
            assert!(fidelity.is_finite(), "{name}/{id} fidelity {fidelity}");
            for l in &out.layers {
                assert!(photocraft_testkit::vector::is_finite(&l.path), "{name}/{id} has a non-finite path");
                assert!(photocraft_testkit::vector::self_intersections(&l.path).is_empty(), "{name}/{id} {:?} crosses itself", l.color);
            }
        }
        let summarize = |scores: &[Score]| {
            serde_json::json!({
                "median_fidelity": median(&scores.iter().map(|s| s.fidelity).collect::<Vec<_>>()),
                "median_nodes": median(&scores.iter().map(|s| s.nodes as f64).collect::<Vec<_>>()),
                "median_seconds": median(&scores.iter().map(|s| s.seconds).collect::<Vec<_>>()),
            })
        };
        report.insert(
            name.into(),
            serde_json::json!({
                "default_fitter": Params::for_preset(preset).fitter,
                "default_summary": summarize(&scores), "alternate_summary": summarize(&alternate),
                "default":scores,"alternate":alternate
            }),
        );
        // Keep every preset's measured evidence; gate failures are reported together at the end.
        std::fs::write(dir.join("scores.json"), serde_json::to_vec_pretty(&report)?)?;
        if let Err(e) = compare_references(&cases, &scores, name, matches!(preset, Preset::Logo | Preset::BlackWhite)) {
            failed.push(format!("{name}: {e}"));
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(failed.join("\n").into()) }
}
#[test]
#[ignore = "release-build timing benchmark; run with --release --ignored"]
fn release_performance_gates() -> TestResult {
    if cfg!(debug_assertions) {
        return Err("run with --release".into());
    }
    for (preset, size, budget) in [(Preset::Logo, 1024, 1.5), (Preset::Photo, 2048, 8.)] {
        let c = case(18, size, Variant::Jpeg)?;
        let start = Instant::now();
        let out = trace(Image { width: size, height: size, rgba: c.input.as_raw() }, &Params::for_preset(preset))?;
        std::hint::black_box(out);
        let seconds = start.elapsed().as_secs_f64();
        eprintln!("{preset:?} {size}px trace {seconds:.6}s, budget {budget}s");
        assert!(seconds < budget, "{preset:?} exceeds {budget}s");
    }
    Ok(())
}
