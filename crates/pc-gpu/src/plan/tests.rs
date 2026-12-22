use super::*;
use photocraft_color::{Color, ColorMode, SampleType};
use photocraft_doc::adjust::ToneSpace;
use photocraft_geom::Size;

#[test]
fn lookup_program_keeps_input_domain_for_shader_normalization() {
    let domain = photocraft_doc::LutDomain { min: [-1.0, 0.0, 0.25], max: [1.0, 2.0, 0.75] };
    let adjustment = Adjustment::ColorLookup {
        name: "Domain".into(),
        lut: Some(std::sync::Arc::new(vec![0.5; 24])),
        size: 2,
        tetrahedral: true,
        dither: false,
        domain: Some(domain),
    };
    let (kind, p, _) = adjustment_program(&adjustment, Transfer::Srgb, SampleType::F32, photocraft_color::ColorMode::Rgb);
    assert_eq!(kind, 16);
    assert_eq!(p[1], [-1.0, 0.0, 0.25, 0.0]);
    assert_eq!(p[2], [2.0, 2.0, 0.5, 0.0]);
}

#[test]
fn color_lookup_with_an_overflowing_stored_size_uploads_no_table() {
    for size in [1 << 22, u32::MAX] {
        let a =
            Adjustment::ColorLookup { domain: None, name: "x".into(), lut: Some(std::sync::Arc::new(vec![0.5; 24])), size, tetrahedral: false, dither: false };
        let (kind, _, rows) = adjustment_program(&a, Transfer::Srgb, SampleType::U8, photocraft_color::ColorMode::Rgb);
        assert_eq!((kind, rows.is_none()), (0, true), "size {size}");
    }
    let a =
        Adjustment::ColorLookup { domain: None, name: "x".into(), lut: Some(std::sync::Arc::new(vec![0.5; 24])), size: 2, tetrahedral: false, dither: false };
    let (kind, p, rows) = adjustment_program(&a, Transfer::Srgb, SampleType::U8, photocraft_color::ColorMode::Rgb);
    assert_eq!((kind, p[0][0], rows.map(|r| r.len())), (16, 2.0, Some(1)));
    assert_eq!(p[1], [0.0; 4]);
    assert_eq!(p[2], [1.0, 1.0, 1.0, 0.0]);
}

#[test]
fn independent_nonisolated_group_requires_whole_render_cpu_fallback() {
    let mut doc = photocraft_doc::Document::new("PDF", photocraft_geom::Size::new(2, 2), photocraft_doc::ColorMode::Rgb, photocraft_doc::SampleType::F32);
    let mut group = photocraft_doc::Layer::group("PDF", vec![]);
    if let photocraft_doc::LayerContent::Group(g) = &mut group.content {
        g.isolation = photocraft_doc::GroupIsolation::NonIsolated;
    }
    doc.layers.push(group);
    let error = plan(&doc).expect_err("explicit CPU fallback");
    assert!(error.0.contains("nonisolated"));
}
#[test]
fn cached_tone_programs_match_fresh_tables_and_invalidate_on_edits() {
    let mut levels = Adjustment::identity_levels();
    if let Adjustment::Levels { master, .. } = &mut levels {
        master.gamma = 1.37;
        master.in_black = 0.07;
    }
    let mut curves = Adjustment::identity_curves();
    if let Adjustment::Curves { master, .. } = &mut curves {
        master.insert(1, photocraft_doc::adjust::CurvePoint { input: 0.35, output: 0.47 });
    }
    for mut adj in [levels, curves] {
        for space in [ToneSpace::Rgb, ToneSpace::Lab] {
            if let Adjustment::Levels { space: s, .. } | Adjustment::Curves { space: s, .. } = &mut adj {
                *s = space;
            }
            let mut previous = None;
            for depth in [SampleType::U8, SampleType::U16, SampleType::F32] {
                let cached = cached_adjustment_program(&adj, Transfer::Srgb, depth, photocraft_color::ColorMode::Rgb);
                let fresh = adjustment_program(&adj, Transfer::Srgb, depth, photocraft_color::ColorMode::Rgb);
                assert_eq!(cached.0, fresh.0);
                assert_eq!(cached.1, fresh.1);
                let rows = cached.2.unwrap();
                assert_eq!(rows.as_ref(), fresh.2.as_ref().unwrap());
                let repeated = cached_adjustment_program(&adj, Transfer::Gamma(2.2), depth, photocraft_color::ColorMode::Rgb).2.unwrap();
                assert!(std::sync::Arc::ptr_eq(&rows, &repeated), "tone tables do not depend on transfer");
                if let Some(old) = previous {
                    assert!(!std::sync::Arc::ptr_eq(&old, &rows), "depth is part of the key");
                }
                previous = Some(rows);
            }
        }
        let before = cached_adjustment_program(&adj, Transfer::Srgb, SampleType::U8, photocraft_color::ColorMode::Rgb).2.unwrap();
        match &mut adj {
            Adjustment::Levels { per_channel, .. } => per_channel[0].gamma = 1.1,
            Adjustment::Curves { per_channel, .. } => per_channel[0][0].output = 0.1,
            _ => panic!("tone adjustment"),
        }
        let after = cached_adjustment_program(&adj, Transfer::Srgb, SampleType::U8, photocraft_color::ColorMode::Rgb).2.unwrap();
        assert!(!std::sync::Arc::ptr_eq(&before, &after), "edited channel receives new rows");
        assert_eq!(after.as_ref(), adjustment_program(&adj, Transfer::Srgb, SampleType::U8, photocraft_color::ColorMode::Rgb).2.as_ref().unwrap());
    }
}

#[test]
fn slots_are_recycled() {
    let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    for i in 0..10 {
        d.layers.push(Layer::raster(format!("l{i}"), d.pixel_format()));
    }
    let p = plan(&d).unwrap();
    // Empty layers draw nothing.
    assert_eq!(p.passes.len(), 1 + 2);
    for (i, l) in d.layers.iter_mut().skip(1).enumerate() {
        l.surface_mut().unwrap().fill_rect(Rect::new(i as i32 % 4, 0, 4, 8), &[0.0, 0.0, 1.0, 1.0]);
    }
    let p = plan(&d).unwrap();
    assert!(p.slots <= 3, "{} slots", p.slots);
    // The background, then each small layer over its bounds and copied back.
    assert_eq!(p.passes.len(), 1 + 2 + 10 * 3);
}

#[test]
fn small_layers_composite_only_over_their_bounds() {
    let mut d = Document::with_background("t", Size::new(64, 64), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    let mut l = Layer::raster("small", d.pixel_format());
    l.surface_mut().unwrap().fill_rect(Rect::new(10, 12, 20, 30), &[1.0, 0.0, 0.0, 1.0]);
    let mut group = Layer::group("g", vec![l]);
    group.blend = BlendMode::Normal;
    d.layers.push(group);
    let p = plan(&d).unwrap();
    let r = Rect::new(10, 12, 20, 30);
    // The group's content, its blend and the copy back are all limited to the layer.
    assert!(p.passes.iter().filter(|p| matches!(p.kernel, Kernel::Content | Kernel::Blend)).skip(2).all(|p| p.clip == Some(r)), "{:?}", p.passes);
    let last = p.passes.last().unwrap();
    assert_eq!((last.kernel, last.dst, last.clip), (Kernel::CopyRect, p.root, Some(r)));
    // A layer that covers most of the canvas composites everywhere.
    d.layers[1].children_mut().unwrap()[0].surface_mut().unwrap().fill_rect(Rect::new(0, 0, 60, 60), &[1.0, 0.0, 0.0, 1.0]);
    let p = plan(&d).unwrap();
    assert!(p.passes.iter().all(|p| p.clip.is_none()));
}

#[test]
fn effects_are_planned_in_place() {
    let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    let mut l = Layer::raster("fx", d.pixel_format());
    l.surface_mut().unwrap().fill_rect(Rect::new(2, 2, 5, 5), &[1.0, 0.0, 0.0, 1.0]);
    l.effects.items.push(photocraft_doc::Effect::ColorOverlay { common: photocraft_doc::FxCommon::new(BlendMode::Normal, 1.0), color: Color::WHITE });
    l.effects.items.push(photocraft_doc::Effect::default_drop_shadow());
    d.layers.push(l);
    let p = plan(&d).unwrap();
    assert_eq!(p.fx.len(), 1);
    let m = photocraft_compose::effects::margin(&d.layers[1]);
    assert_eq!(p.fx[0].region, Rect::new(2, 2, 5, 5).inflate(m).intersect(&d.bounds().inflate(m)));
    // The effect result lands back in the backdrop slot.
    let last = p.passes.last().unwrap();
    assert_eq!(last.kernel, Kernel::CopyRect);
    assert_eq!(last.dst, p.root);
    assert!(p.slots <= 6, "{} slots", p.slots);
}

#[test]
fn opaque_fill_layers_skip_what_they_cover() {
    let opaque = || Fill::gradient(vec![(0.0, Color::BLACK), (1.0, Color::WHITE)], 30.0, 1.0, photocraft_doc::GradientStyle::Linear, false);
    let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    for i in 0..4 {
        // Small painted layers (empty ones plan no passes at all).
        let mut l = Layer::raster(format!("l{i}"), d.pixel_format());
        l.surface_mut().unwrap().fill_rect(Rect::new(i, i, i + 2, i + 2), &[0.0, 0.0, 1.0, 1.0]);
        d.layers.push(l);
    }
    d.layers.push(Layer::new("g", LayerContent::Fill(opaque())));
    let mut top = Layer::raster("top", d.pixel_format());
    top.clipped = true;
    d.layers.push(top);
    // Clear, then the fill and its clipped layer: the background and four rasters are skipped.
    let skipped = plan(&d).unwrap().passes.len();
    let mut alone = d.clone();
    alone.layers.drain(..5);
    assert_eq!(skipped, plan(&alone).unwrap().passes.len());
    // Anything that lets the layers below show through keeps them.
    let see_through: [fn(&mut Layer); 6] = [
        |l| l.opacity = 0.99,
        |l| l.fill_opacity = 0.5,
        |l| l.blend = BlendMode::Multiply,
        |l| l.visible = false,
        |l| l.excluded_channels = 1,
        |l| {
            if let LayerContent::Fill(Fill::Gradient { opacity_stops, .. }) = &mut l.content {
                opacity_stops.push((1.0, 0.5));
            }
        },
    ];
    for (k, f) in see_through.iter().enumerate() {
        let mut d2 = d.clone();
        f(&mut d2.layers[5]);
        assert!(plan(&d2).unwrap().passes.len() > skipped, "case {k}: the layers below are planned");
        assert!(!photocraft_compose::occludes_below(&d2.layers[5], ColorMode::Rgb), "case {k}");
    }
    let mut translucent = d.clone();
    translucent.layers[5].content = LayerContent::Fill(Fill::Solid(Color::rgba(1.0, 0.0, 0.0, 0.5)));
    assert!(!photocraft_compose::occludes_below(&translucent.layers[5], ColorMode::Rgb));
    assert!(photocraft_compose::occludes_below(&d.layers[5], ColorMode::Rgb));
}

#[test]
fn outer_glow_plan_knocks_out_see_through_fill() {
    use photocraft_doc::{Contour, FxCommon, GlowSource, GlowTechnique};
    for fill in [0.0, 0.4, 1.0] {
        let mut d = Document::with_background("glow", Size::new(64, 64), ColorMode::Rgb, SampleType::U8, Color::WHITE);
        let mut layer = Layer::raster("frame", d.pixel_format());
        layer.surface_mut().unwrap().fill_rect(Rect::new(16, 16, 48, 48), &[1.0, 0.0, 0.0, 1.0]);
        layer.fill_opacity = fill;
        layer.effects.items.push(Effect::OuterGlow(Glow {
            common: FxCommon::new(BlendMode::Normal, 1.0),
            paint: FxPaint::Color(Color::rgb(1.0, 1.0, 0.0)),
            technique: GlowTechnique::Softer,
            spread: 0.3,
            size: 8.0,
            contour: Contour::Linear,
            anti_alias: false,
            range: 0.5,
            jitter: 0.0,
            noise: 0.0,
            source: GlowSource::Edge,
        }));
        d.layers.push(layer);
        let planned = plan(&d).unwrap();
        let glow = planned
            .passes
            .iter()
            .find(|p| p.kernel == Kernel::FxPaint && p.flags & F_KNOCKOUT != 0 && p.color[..3] == [1.0, 1.0, 0.0])
            .expect("outer glow pass");
        assert!((glow.extra[3] - (1.0 - fill)).abs() < 1e-6, "fill {fill}: {}", glow.extra[3]);
    }
}

/// A document sized to exhaust GPU memory is refused, so the CPU composites it: nested
/// isolated groups keep one chunk-sized texture live per level, and every gradient fill keeps
/// a 64 KiB lookup table.
#[test]
fn plans_cap_their_slots_and_gradient_tables() {
    let nested = |depth: usize| {
        let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::WHITE);
        let mut inner = Layer::raster("leaf", d.pixel_format());
        inner.surface_mut().unwrap().fill_rect(Rect::new(0, 0, 4, 4), &[0.0, 0.0, 1.0, 1.0]);
        for _ in 0..depth {
            let mut sibling = Layer::raster("s", d.pixel_format());
            sibling.surface_mut().unwrap().fill_rect(Rect::new(2, 2, 6, 6), &[1.0, 0.0, 0.0, 0.5]);
            inner = Layer::group("g", vec![sibling, inner]);
            inner.blend = BlendMode::Multiply;
            inner.opacity = 0.5;
        }
        d.layers.push(inner);
        d
    };
    assert!(plan(&nested(4)).unwrap().slots <= MAX_PLAN_SLOTS);
    // `let else`, not `unwrap_err`: an unexpected Ok would print the whole plan.
    let Err(e) = plan(&nested(48)) else { panic!("48 nested groups must be refused") };
    assert!(e.to_string().contains("accumulator slots"), "{e}");

    let fills = |n: usize| {
        let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::WHITE);
        for _ in 0..n {
            let fill = Fill::gradient(vec![(0.0, Color::BLACK), (1.0, Color::WHITE)], 0.0, 1.0, photocraft_doc::GradientStyle::Linear, false);
            let mut l = Layer::new("fill", LayerContent::Fill(fill));
            l.opacity = 0.5;
            d.layers.push(l);
        }
        d
    };
    assert!(plan(&fills(16)).is_ok());
    let Err(e) = plan(&fills(1100)) else { panic!("1100 gradient fills must be refused") };
    assert!(e.to_string().contains("gradient fills"), "{e}");
}

#[test]
fn blend_if_plans_both_base_and_clipped_layers() {
    let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::WHITE);
    let mut l = Layer::raster("bi", d.pixel_format());
    l.surface_mut().unwrap().fill_rect(d.bounds(), &[0.5, 0.2, 0.8, 1.0]);
    l.blend_if.set(0, [photocraft_doc::BlendRange { black: [40, 40], white: [255, 255] }, photocraft_doc::BlendRange::FULL]);
    d.layers.push(l.clone());
    assert!(plan(&d).unwrap().passes.iter().any(|p| p.kernel == Kernel::BlendIf));
    // Clipped layers too.
    l.clipped = true;
    d.layers[1].blend_if = Default::default();
    d.layers.push(l);
    assert!(plan(&d).unwrap().passes.iter().any(|p| p.kernel == Kernel::BlendIf));
}

/// Upstream #14855: the Blend If pass marks 8-bit RGB documents in `p0.y`, where
/// `compose.wgsl`'s `blend_ramp` fades a split point over both ends as
/// `BlendRange::weight_8bit` does; deeper documents and Grayscale keep the plain ramp.
#[test]
fn blend_if_marks_eight_bit_documents_for_the_split_fade() {
    for (mode, depth, levels) in [
        (ColorMode::Rgb, SampleType::U8, 1.0),
        (ColorMode::Rgb, SampleType::U16, 0.0),
        (ColorMode::Rgb, SampleType::F32, 0.0),
        (ColorMode::Grayscale, SampleType::U8, 0.0),
    ] {
        let mut d = Document::with_background("t", Size::new(8, 8), mode, depth, Color::WHITE);
        let mut l = Layer::raster("bi", d.pixel_format());
        l.surface_mut().unwrap().fill_rect(Rect::new(0, 0, 4, 4), &[1.0, 0.0, 0.0, 1.0]);
        l.blend_if.set(0, [photocraft_doc::BlendRange { black: [40, 90], white: [255, 255] }, photocraft_doc::BlendRange::FULL]);
        d.layers.push(l);
        let plan = plan(&d).unwrap();
        let pass = plan.passes.iter().find(|p| p.kernel == Kernel::BlendIf).expect("a Blend If pass");
        assert_eq!(pass.params[0][1], levels, "{mode:?} {depth:?}");
    }
}
