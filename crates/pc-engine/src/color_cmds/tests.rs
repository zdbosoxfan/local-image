use super::*;
use photocraft_geom::Rect;

fn session(mode: &str, depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 64, "height": 32, "mode": mode, "depth": depth})).unwrap();
    s
}

fn paint_rgb(s: &mut Session) {
    s.execute("layer.new.layer", json!({})).unwrap();
    s.edit("paint", |doc, active| {
        let l = doc.layer_mut(active.unwrap()).unwrap();
        let surf = l.surface_mut().unwrap();
        surf.fill_rect(Rect::new(0, 0, 16, 16), &[1.0, 0.0, 0.0, 1.0]);
        surf.fill_rect(Rect::new(16, 0, 32, 16), &[0.0, 0.0, 1.0, 1.0]);
        surf.fill_rect(Rect::new(32, 0, 48, 16), &[0.5, 0.5, 0.5, 0.5]);
        l.mask = Some(photocraft_doc::LayerMask::reveal_all());
        Ok(())
    })
    .unwrap();
}

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

#[test]
fn mode_conversions_all_depths_with_undo() {
    for depth in [8, 16, 32] {
        let mut s = session("rgb", depth);
        paint_rgb(&mut s);
        let before = doc(&s).layers[1].surface().unwrap().pixel(40, 8);
        s.execute("image.mode.cmyk", json!({})).unwrap();
        let d = doc(&s);
        assert_eq!(d.mode, ColorMode::Cmyk);
        assert_eq!(d.icc_profile.as_deref(), Some(&*Builtin::CoatedCmyk.profile().to_bytes()), "tagged with the destination");
        let l = &d.layers[1];
        assert_eq!(l.surface().unwrap().format().mode, ColorMode::Cmyk);
        assert_eq!(l.mask.as_ref().unwrap().surface.format().mode, ColorMode::Grayscale, "masks untouched");
        let gray = l.surface().unwrap().pixel(40, 8);
        assert!((gray[4] - 0.5).abs() < 1e-2, "alpha kept: {gray:?}");
        assert!(gray[..4].iter().all(|v| (0.0..=1.0).contains(v)));
        // Red goes to M+Y heavy separation.
        let red = l.surface().unwrap().pixel(8, 8);
        assert!(red[1] > 0.7 && red[2] > 0.7 && red[0] < 0.2, "{depth}: {red:?}");
        // Background white → no ink.
        let bg = d.layers[0].surface().unwrap().pixel(60, 30);
        assert!(bg[..4].iter().all(|v| *v < 0.01), "{bg:?}");
        s.execute("image.mode.lab", json!({})).unwrap();
        let lab = doc(&s).layers[1].surface().unwrap().pixel(40, 8);
        assert!((lab[1] - 128.0 / 255.0).abs() < 0.03 && (lab[2] - 128.0 / 255.0).abs() < 0.03, "{lab:?}");
        s.execute("image.mode.grayscale", json!({"intent": "perceptual"})).unwrap();
        s.execute("image.mode.rgb", json!({})).unwrap();
        let after = doc(&s).layers[1].surface().unwrap().pixel(40, 8);
        assert!((after[0] - before[0]).abs() < 0.04 && (after[0] - after[2]).abs() < 0.01, "{depth}: {before:?} -> {after:?}");
        for _ in 0..4 {
            s.execute("edit.undo", json!({})).unwrap();
        }
        assert_eq!(doc(&s).mode, ColorMode::Rgb);
        assert_eq!(doc(&s).layers[1].surface().unwrap().pixel(40, 8), before);
    }
}

#[test]
fn rgb_lab_rgb_roundtrip_16bit() {
    let mut s = session("rgb", 16);
    paint_rgb(&mut s);
    let before = doc(&s).layers[1].surface().unwrap().pixel(8, 8);
    s.execute("image.mode.lab", json!({})).unwrap();
    s.execute("image.mode.rgb", json!({})).unwrap();
    let after = doc(&s).layers[1].surface().unwrap().pixel(8, 8);
    for k in 0..3 {
        assert!((before[k] - after[k]).abs() < 1.0 / 255.0, "{before:?} -> {after:?}");
    }
}

#[test]
fn assign_and_convert_profile() {
    let mut s = session("rgb", 8);
    paint_rgb(&mut s);
    s.execute("edit.assignProfile", json!({"profile": "display-p3"})).unwrap();
    assert_eq!(document_profile(doc(&s)).description, "Display P3");
    let px = doc(&s).layers[1].surface().unwrap().pixel(8, 8);
    assert_eq!(px, vec![1.0, 0.0, 0.0, 1.0], "assign does not change pixels");
    assert!(s.execute("edit.assignProfile", json!({"profile": "coated-cmyk"})).is_err(), "wrong colour space");
    s.execute("edit.convertToProfile", json!({"profile": "srgb", "intent": "relative"})).unwrap();
    let px = doc(&s).layers[1].surface().unwrap().pixel(8, 8);
    assert!(px[0] > 0.99 && px[1] < 0.01, "P3 red clips to sRGB red: {px:?}");
    s.execute("edit.convertToProfile", json!({"profile": "coated-cmyk", "intent": "perceptual"})).unwrap();
    assert_eq!(doc(&s).mode, ColorMode::Cmyk);
    s.execute("edit.assignProfile", json!({"profile": "none"})).unwrap();
    assert!(doc(&s).icc_profile.is_none());
    let info = s.execute("edit.profileInfo", json!({})).unwrap();
    assert_eq!(info["profile"]["colorSpace"], "Cmyk");
    assert!(info["builtins"].as_array().unwrap().len() >= 10);
    assert!(s.execute("edit.convertToProfile", json!({"profile": "nope"})).is_err());
}

#[test]
fn assign_profile_is_greyed_for_lab_documents() {
    let mut s = session("rgb", 8);
    assert!(s.is_enabled("edit.assignProfile"));
    s.execute("image.mode.lab", json!({})).unwrap();
    assert_eq!(doc(&s).mode, ColorMode::Lab);
    assert!(!s.is_enabled("edit.assignProfile"));
    let before = doc(&s).icc_profile.clone();
    let e = s.execute("edit.assignProfile", json!({"profile": "lab-d50"})).unwrap_err();
    assert!(matches!(e, EngineError::Disabled(..)) && e.to_string().contains("Lab mode"), "{e}");
    assert_eq!(doc(&s).icc_profile, before, "a refused run leaves the profile alone");
    assert!(s.is_enabled("edit.convertToProfile"), "Convert to Profile stays enabled for Lab");
    assert!(s.undo());
    assert!(s.is_enabled("edit.assignProfile"), "back in RGB");
}

#[test]
fn convert_to_the_documents_own_profile_changes_nothing() {
    let mut s = session("rgb", 8);
    paint_rgb(&mut s);
    s.execute("edit.assignProfile", json!({"profile": "srgb"})).unwrap();
    let past = s.active().unwrap().history.past_len();
    let (profile, px) = (doc(&s).icc_profile.clone(), doc(&s).layers[1].surface().unwrap().pixel(8, 8));
    let r = s.execute("edit.convertToProfile", json!({"profile": "srgb"})).unwrap();
    assert_eq!(r["converted"], false, "{r}");
    assert_eq!(s.active().unwrap().history.past_len(), past, "no history state");
    assert_eq!(doc(&s).icc_profile, profile);
    assert_eq!(doc(&s).layers[1].surface().unwrap().pixel(8, 8), px);
    // Another profile still converts, as one history state.
    let r = s.execute("edit.convertToProfile", json!({"profile": "display-p3"})).unwrap();
    assert_eq!(r["converted"], true, "{r}");
    assert_eq!(s.active().unwrap().history.past_len(), past + 1);
    // An embedded profile that cannot be read is not taken for the destination's colours.
    s.edit("break the tag", |doc, _| {
        doc.icc_profile = Some(Arc::new(b"not an ICC profile".to_vec()));
        Ok(())
    })
    .unwrap();
    assert!(s.execute("edit.convertToProfile", json!({"profile": "display-p3"})).is_err());
}

#[test]
fn fill_and_effect_colours_follow_the_mode() {
    let mut s = session("rgb", 8);
    s.edit("fill layer", |doc, _| {
        let mut l = Layer::new("Fill", LayerContent::Fill(Fill::Solid(Color::rgb(0.0, 0.0, 1.0))));
        l.effects.items.push(Effect::default_drop_shadow());
        doc.layers.push(l);
        Ok(())
    })
    .unwrap();
    s.execute("image.mode.cmyk", json!({})).unwrap();
    let l = &doc(&s).layers[1];
    let LayerContent::Fill(Fill::Solid(c)) = &l.content else { panic!() };
    assert_eq!(c.mode, ColorMode::Cmyk);
    assert!(c.c[0] > 0.6, "{c:?}");
    let Effect::DropShadow(sh) = &l.effects.items[0] else { panic!() };
    assert_eq!(sh.color.mode, ColorMode::Cmyk);
}

#[test]
fn proofing_state_and_gamut_warning() {
    let mut s = session("rgb", 8);
    paint_rgb(&mut s);
    let id = doc(&s).id;
    assert!(!s.color.proof(id).enabled);
    s.execute("view.proofSetup", json!({"profile": "coated-cmyk", "intent": "perceptual", "simulatePaper": true})).unwrap();
    let pv = s.color.proof(id);
    assert_eq!((pv.setup.intent, pv.setup.simulate_paper), (Intent::Perceptual, true));
    s.execute("view.proofColors", json!({})).unwrap();
    assert!(s.color.proof(id).enabled);
    let d = doc(&s).clone();
    let t = s.color.display_transform(&d).unwrap();
    let mut o = [0.0f32; 3];
    t.eval(&[1.0, 1.0, 1.0], &mut o).unwrap();
    assert!(o[0] < 0.97, "paper simulation: {o:?}");
    let lut = s.color.display_lut(&d, 17).unwrap();
    assert_eq!(lut.data().len(), 17 * 17 * 17);
    s.execute("view.proofColors", json!({"on": false})).unwrap();
    let t2 = s.color.display_transform(&d).unwrap();
    t2.eval(&[1.0, 1.0, 1.0], &mut o).unwrap();
    assert!(o.iter().all(|v| (v - 1.0).abs() < 1e-3), "no proof: identity-ish {o:?}");
    // Saturated sRGB blue is outside coated CMYK; mid gray and white are inside.
    let r = s.execute("view.gamutWarning", json!({"on": true})).unwrap();
    assert!(r["on"].as_bool().unwrap());
    let (mask, count) = gamut_mask(&d, &s.color.proof(id).setup, 4.0).unwrap();
    assert_eq!(r["outOfGamut"].as_u64().unwrap() as usize, count);
    let w = d.size.width as usize;
    assert_eq!(mask[8 * w + 20], 255, "blue out of gamut");
    assert_eq!(mask[8 * w + 40], 0, "gray in gamut");
    assert_eq!(mask[30 * w + 60], 0, "white in gamut");
}

#[test]
fn gray_and_cmyk_composite_profiles() {
    let s = session("gray", 8);
    let p = composite_profile(doc(&s));
    assert_eq!(p.color_space, ColorSpace::Rgb);
    let t = s.color.display_transform(doc(&s)).unwrap();
    let mut o = [0.0f32; 3];
    t.eval(&[0.5, 0.5, 0.5], &mut o).unwrap();
    let want = li_color::transfer::linear_to_srgb(0.5f32.powf(1.732));
    assert!(o.iter().all(|v| (v - want).abs() < 2e-3), "Dot Gain gray displays as {want}: {o:?}");
    let s = session("cmyk", 8);
    assert_eq!(composite_profile(doc(&s)).description, "sRGB IEC61966-2.1");
}
