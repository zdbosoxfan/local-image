use super::*;
use crate::Session;
use photocraft_cms::Curve;
use photocraft_doc::{AlphaChannel, LayerMask};
use photocraft_geom::{Rect, Size};
use serde_json::{Value, json};

const BYTES: [u8; 3] = [133, 200, 40];

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

fn run(s: &mut Session, cmd: &str, p: Value) -> Value {
    s.execute(cmd, p).unwrap()
}

/// A `width` x 1 document at `depth`, tagged with `profile`, whose pixels are `value(x)`.
fn session(mode: ColorMode, depth: SampleType, profile: Option<&Profile>, width: u32, value: impl Fn(u32) -> [f32; 4]) -> Session {
    let mut document = Document::new("tones", Size::new(width, 1), mode, depth);
    let format = document.pixel_format();
    let mut layer = Layer::raster("Pixels", format);
    let data: Vec<f32> = (0..width).flat_map(|x| photocraft_raster::from_rgba(&format, value(x))).collect();
    layer.surface_mut().unwrap().write_region(document.bounds(), &data);
    document.layers.push(layer);
    document.icc_profile = profile.map(Profile::to_bytes);
    let mut s = Session::new();
    s.add_document(document, None);
    s
}

fn swatch(depth: SampleType, profile: Option<&Profile>) -> Session {
    session(ColorMode::Rgb, depth, profile, 1, |_| {
        let [r, g, b] = BYTES.map(|v| f32::from(v) / 255.0);
        [r, g, b, 0.5]
    })
}

fn samples(s: &Session) -> Vec<f32> {
    doc(s).layers[0].surface().unwrap().read_region(doc(s).bounds())
}

fn tag(s: &Session) -> Profile {
    Profile::parse(doc(s).icc_profile.as_ref().expect("a profile")).unwrap()
}

fn near(got: &[f32], want: &[f32], what: &str) {
    assert!(got.len() == want.len() && got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-4), "{what}: got {got:?}, want {want:?}");
}

/// What the canvas shows, as monitor bytes.
fn shown(s: &Session) -> Vec<u8> {
    s.color.canvas_display(doc(s)).unwrap().to_rgba8(&photocraft_compose::flatten(doc(s))).pixels
}

fn assert_shows(s: &Session, want: &[u8], what: &str) {
    let got = shown(s);
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(*w) <= 1), "{what}: the canvas shows {got:?}, before it showed {want:?}");
}

/// An RGB profile with sampled tone curves, as many camera and scanner profiles have, that no
/// built-in profile matches.
fn sampled_profile() -> Profile {
    let mut p = Builtin::AdobeRgbCompat.profile().clone();
    let curve =
        |g: f64| Curve::from_table((0..1024).map(|i| (0.02 * f64::from(i) / 1023.0 + 0.98 * (f64::from(i) / 1023.0).powf(g)) as f32).collect()).unwrap();
    p.trc = Some([curve(1.9), curve(2.1), curve(2.3)]);
    p.description = "Sampled Curves".into();
    p.with_encoded_bytes()
}

#[test]
fn thirty_two_bits_decodes_rgb_to_linear_light() {
    for depth in [SampleType::U8, SampleType::U16] {
        for profile in [None, Some(Builtin::Srgb.profile())] {
            let mut s = swatch(depth, profile);
            let alpha = samples(&s)[3];
            run(&mut s, "image.mode.bits32", json!({}));
            // IEC 61966-2-1 of 133, 200 and 40.
            near(&samples(&s), &[0.234_55, 0.577_58, 0.021_22, alpha], "sRGB");
            assert!(tag(&s).same_colors(Builtin::LinearSrgb.profile()), "{depth:?}");
        }
    }
    let mut s = swatch(SampleType::U8, Some(Builtin::ProPhotoCompat.profile()));
    run(&mut s, "image.mode.bits32", json!({}));
    let want = BYTES.map(|v| (f32::from(v) / 255.0).powf(1.8));
    near(&samples(&s)[..3], &want, "ProPhoto takes its own curve");
    assert!(is_linear(&tag(&s)));
}

#[test]
fn thirty_two_bits_decodes_gray_with_the_profiles_curve() {
    let mid = 128.0_f32 / 255.0;
    for (profile, want) in [(Builtin::SGray, 0.215_86), (Builtin::GrayGamma22, mid.powf(2.2))] {
        let mut s = session(ColorMode::Grayscale, SampleType::U8, Some(profile.profile()), 1, |_| [mid, mid, mid, 1.0]);
        run(&mut s, "image.mode.bits32", json!({}));
        near(&samples(&s), &[want, 1.0], &profile.profile().description);
        assert!(tag(&s).same_colors(photocraft_cms::builtin::linear_gray()));
    }
}

#[test]
fn masks_alpha_and_alpha_channels_keep_their_values() {
    let mut s = swatch(SampleType::U8, None);
    s.edit("coverage", |d, _| {
        let mut half = Surface::new(photocraft_color::PixelFormat::GRAY8);
        half.fill_rect(d.bounds(), &[100.0 / 255.0]);
        d.layers[0].mask = Some(LayerMask { surface: half.clone(), ..LayerMask::reveal_all() });
        d.channels.push(AlphaChannel::new("Alpha 1", half));
        Ok(())
    })
    .unwrap();
    let coverage = |s: &Session| {
        let d = doc(s);
        (samples(s)[3], d.layers[0].mask.as_ref().unwrap().surface.pixel(0, 0)[0], d.channels[0].surface.pixel(0, 0)[0])
    };
    let before = coverage(&s);
    run(&mut s, "image.mode.bits32", json!({}));
    assert_eq!(coverage(&s), before);
    run(&mut s, "image.mode.bits8", json!({}));
    assert_eq!(coverage(&s), before);
}

#[test]
fn a_trip_through_32_bits_returns_every_level_and_the_profile() {
    let sampled = sampled_profile();
    let rgb = [Builtin::Srgb, Builtin::DisplayP3, Builtin::AdobeRgbCompat, Builtin::ProPhotoCompat].map(Builtin::profile);
    let gray = [Builtin::SGray, Builtin::GrayGamma22, Builtin::DotGain20Compat].map(Builtin::profile);
    let cases = rgb.into_iter().chain([&sampled]).map(|p| (ColorMode::Rgb, p)).chain(gray.map(|p| (ColorMode::Grayscale, p)));
    for (mode, profile) in cases {
        for (depth, levels, back) in [(SampleType::U8, 256, "image.mode.bits8"), (SampleType::U16, 65536, "image.mode.bits16")] {
            // Each channel runs through its levels in another order, so saturated colours occur.
            let level = |x: u32, step: u32| (x * step % levels) as f32 / (levels - 1) as f32;
            let mut s = session(mode, depth, Some(profile), levels, |x| [level(x, 1), level(x, 7), level(x, 13), 1.0]);
            let before = samples(&s);
            run(&mut s, "image.mode.bits32", json!({}));
            assert_ne!(samples(&s), before, "{} must be decoded", profile.description);
            run(&mut s, back, json!({}));
            assert!(samples(&s) == before, "{} at {depth:?} changed", profile.description);
            assert_eq!(doc(&s).icc_profile, Some(profile.to_bytes()), "{} at {depth:?}", profile.description);
        }
    }
}

#[test]
fn an_untagged_document_returns_from_32_bits_with_the_same_samples_and_look() {
    for mode in [ColorMode::Rgb, ColorMode::Grayscale] {
        for working in ["srgb", "adobe-rgb-compat"] {
            let mut s = session(mode, SampleType::U8, None, 256, |x| [x as f32 / 255.0, (x * 7 % 256) as f32 / 255.0, 0.2, 1.0]);
            s.color.settings.working_rgb = working.into();
            let (before, look) = (samples(&s), shown(&s));
            run(&mut s, "image.mode.bits32", json!({}));
            assert_shows(&s, &look, &format!("{mode:?} in {working} at 32 bits"));
            run(&mut s, "image.mode.bits8", json!({}));
            assert_eq!(samples(&s), before, "{mode:?} in {working}");
            assert_shows(&s, &look, &format!("{mode:?} in {working} back at 8 bits"));
        }
    }
}

/// Every place a document keeps a colour outside its pixel layers.
#[test]
fn fills_shapes_type_effects_patterns_symbols_and_video_look_the_same_at_32_bits() {
    use photocraft_doc::{Effect, Fill, FxCommon, ShapeLayer, VideoData};
    let color = Color::rgb(133.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0);
    let bounds = Rect::new(0, 0, 8, 8);
    let shape =
        || ShapeLayer { path: crate::vector_packages::layout::crop_path([0.0, 0.0, 8.0, 8.0]).unwrap(), fill: Some(Fill::Solid(color)), ..Default::default() };
    let pixels = || {
        let mut surface = Surface::new(photocraft_color::PixelFormat::RGBA8);
        surface.fill_rect(bounds, &[color.c[0], color.c[1], color.c[2], 1.0]);
        surface
    };
    let pattern = Pattern::new("Tile", pixels(), 8, 8);
    let overlay = {
        let mut l = Layer::new("Overlay", LayerContent::Raster(pixels()));
        l.effects.enabled = true;
        l.effects.items.push(Effect::ColorOverlay { common: FxCommon::new(photocraft_color::BlendMode::Normal, 1.0), color });
        l
    };
    let video = {
        let mut l = Layer::new("Video", LayerContent::Raster(pixels()));
        l.video = Some(VideoData::new(vec![pixels()], 30.0));
        l
    };
    let patterned = Fill::Pattern { id: pattern.id.clone(), name: pattern.name.clone(), scale: 1.0, angle: 0.0, link: false, phase: (0.0, 0.0) };
    let layers = [
        Layer::new("Fill", LayerContent::Fill(Fill::Solid(color))),
        Layer::new("Shape", LayerContent::Shape(shape())),
        Layer::new("Pattern", LayerContent::Fill(patterned)),
        overlay,
        video,
        Layer::group("Group", vec![Layer::new("Inside", LayerContent::Fill(Fill::Solid(color)))]),
    ];
    for layer in layers {
        let name = layer.name.clone();
        let mut document = Document::new("colours", Size::new(8, 8), ColorMode::Rgb, SampleType::U8);
        document.layers.push(layer);
        document.patterns.push(pattern.clone());
        let blank = document.clone();
        if let LayerContent::Shape(shape) = &mut document.layers[0].content {
            crate::vector_cmds::refresh_shape(&blank, shape);
        }
        let mut s = Session::new();
        s.add_document(document, None);
        let look = shown(&s);
        assert!(look[1].abs_diff(200) <= 40 && look[3] == 255, "{name} draws nothing: {:?}", &look[..4]);
        run(&mut s, "image.mode.bits32", json!({}));
        assert_shows(&s, &look, &name);
        if let Some(video) = &doc(&s).layers[0].video {
            near(&video.frames[0].pixel(0, 0)[..3], &[0.234_55, 0.577_58, 0.021_22], "the stored frame");
        }
        run(&mut s, "image.mode.bits8", json!({}));
        assert_shows(&s, &look, &format!("{name} back at 8 bits"));
    }
}

#[test]
fn symbols_type_and_swatches_are_decoded_with_the_document() {
    let mut s = swatch(SampleType::U8, None);
    let mid = Color::rgb(128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
    let fill = || photocraft_doc::Fill::Solid(mid);
    s.edit("add", |d, _| {
        d.layers.push(Layer::new("Type", LayerContent::Text(photocraft_doc::TextLayer { color: mid, ..Default::default() })));
        d.symbols.push(photocraft_doc::SymbolDef {
            id: photocraft_doc::SymbolId(1),
            name: "Mark".into(),
            layers: vec![Layer::new("Master", LayerContent::Fill(fill()))],
        });
        d.swatches.swatches.push(photocraft_doc::vector_design::swatches::Swatch {
            id: photocraft_doc::vector_design::swatches::SwatchId(1),
            name: "Mid".into(),
            paint: fill(),
            global: false,
            spot: false,
            group: None,
            stops: Vec::new(),
        });
        Ok(())
    })
    .unwrap();
    run(&mut s, "image.mode.bits32", json!({}));
    let d = doc(&s);
    let solid = |f: &photocraft_doc::Fill| match f {
        photocraft_doc::Fill::Solid(c) => c.c[0],
        other => panic!("{other:?}"),
    };
    let LayerContent::Text(text) = &d.layers[1].content else { panic!("type") };
    let LayerContent::Fill(master) = &d.symbols[0].layers[0].content else { panic!("symbol") };
    near(&[text.color.c[0], solid(master), solid(&d.swatches.swatches[0].paint)], &[0.215_86; 3], "128 decoded");
}

/// A run with the colour of its style has no local override ("+"), before or after.
#[test]
fn type_styles_are_decoded_with_the_type_that_uses_them() {
    let mut s = swatch(SampleType::U8, None);
    let mut run = |cmd: &str, p: serde_json::Value| s.execute(cmd, p).unwrap_or_else(|e| panic!("{cmd}: {e}"));
    let text = run("type.create", json!({"x": 2, "y": 30, "text": "A"}))["layer"].clone();
    let style = run("type.paragraphStyle.new", json!({"attrs": {"color": "#808080"}, "fromSelection": false}))["id"].clone();
    run("type.paragraphStyle.apply", json!({"id": style, "layer": text}));
    for mode in ["image.mode.bits32", "image.mode.bits8"] {
        run(mode, json!({}));
        let list = run("type.paragraphStyle.list", json!({"layer": text}));
        assert_eq!((&list["current"]["paragraph"], &list["current"]["characterOverride"]), (&style, &json!(false)), "{mode}");
        let color: Color = serde_json::from_value(list["styles"][1]["characterAttrs"]["color"].clone()).unwrap();
        assert_eq!(color.to_rgba8(), [128, 128, 128, 255], "{mode}");
    }
}

#[test]
fn undo_returns_the_encoded_document() {
    let mut s = swatch(SampleType::U8, Some(Builtin::AdobeRgbCompat.profile()));
    let before = s.active().unwrap().doc.clone();
    run(&mut s, "image.mode.bits32", json!({}));
    assert!(s.undo());
    assert_eq!(s.active().unwrap().doc, before);
}

#[test]
fn a_linear_document_changes_depth_without_decoding_again() {
    let linear = Builtin::LinearSrgb.profile();
    let mut s = swatch(SampleType::U16, Some(linear));
    let before = samples(&s);
    run(&mut s, "image.mode.bits32", json!({}));
    assert_eq!(samples(&s), before);
    assert_eq!(doc(&s).icc_profile, Some(linear.to_bytes()));
}

/// OpenEXR, Radiance HDR and Merge to HDR Pro make such documents.
#[test]
fn leaving_32_bits_encodes_a_linear_srgb_document() {
    let mut s = session(ColorMode::Rgb, SampleType::F32, Some(Builtin::LinearSrgb.profile()), 1, |_| [0.234_55, 0.577_58, 4.0, 0.5]);
    run(&mut s, "image.mode.bits8", json!({}));
    let got: Vec<u8> = samples(&s).iter().map(|v| (v * 255.0).round() as u8).collect();
    assert_eq!(got, [133, 200, 255, 128]);
    assert_eq!(doc(&s).icc_profile, Some(Builtin::Srgb.profile().to_bytes()));
}

/// Files saved at 32 bits before conversion decoded their samples: untagged, or with the encoded
/// profile they had at 8 bits.
#[test]
fn a_32_bit_document_of_encoded_samples_opens_and_narrows_unchanged() {
    for profile in [None, Some(Builtin::Srgb.profile()), Some(Builtin::AdobeRgbCompat.profile())] {
        let saved = swatch(SampleType::F32, profile);
        let bytes = photocraft_format::save_to_bytes(doc(&saved), &Default::default()).unwrap();
        let mut s = Session::new();
        s.open_document(photocraft_format::load_from_bytes(&bytes).unwrap(), None);
        assert_eq!(samples(&s), samples(&saved));
        assert_eq!(doc(&s).icc_profile, doc(&saved).icc_profile);
        assert_eq!(shown(&s), shown(&saved));
        run(&mut s, "image.mode.bits8", json!({}));
        near(&samples(&s)[..3], &BYTES.map(|v| f32::from(v) / 255.0), "narrowed");
        assert_eq!(doc(&s).icc_profile, doc(&saved).icc_profile);
    }
}

#[test]
fn a_converted_document_reopens_as_it_was_and_still_returns_exactly() {
    let sampled = sampled_profile();
    for profile in [Builtin::Srgb.profile(), Builtin::AdobeRgbCompat.profile(), &sampled] {
        let mut source = swatch(SampleType::U16, Some(profile));
        let before = samples(&source);
        run(&mut source, "image.mode.bits32", json!({}));
        let bytes = photocraft_format::save_to_bytes(doc(&source), &Default::default()).unwrap();
        for policy in [crate::color_cmds::Policy::Preserve, crate::color_cmds::Policy::Convert, crate::color_cmds::Policy::Off] {
            let mut s = Session::new();
            s.color.settings.policy_rgb = policy;
            s.open_document(photocraft_format::load_from_bytes(&bytes).unwrap(), None);
            assert_eq!(samples(&s), samples(&source), "{} with {policy:?}", profile.description);
            assert_eq!(doc(&s).icc_profile, doc(&source).icc_profile);
            run(&mut s, "image.mode.bits16", json!({}));
            assert_eq!(samples(&s), before, "{}", profile.description);
        }
    }
}

#[test]
fn an_encoded_document_keeps_its_own_depth() {
    let linear = photocraft_cms::builtin::linear_gray();
    for depth in [SampleType::U8, SampleType::U16] {
        for command in ["image.mode.duotone", "image.mode.multichannel"] {
            let mut s = session(ColorMode::Grayscale, depth, Some(linear), 16, |x| [x as f32 / 15.0, 0.0, 0.0, 1.0]);
            run(&mut s, command, json!({}));
            assert!(!holds_linear_light(doc(&s)), "{command}");
            for layer in &doc(&s).layers {
                assert_eq!((doc(&s).depth, layer.surface().unwrap().format().sample), (depth, depth), "{command}");
            }
        }
    }
}
