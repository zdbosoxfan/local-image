//! The Liquify preview and backdrop textures show the document in the monitor's colours, as the
//! canvas does.

use super::tests::app_with_layer;
use super::*;

/// The Liquify proxy or backdrop texture shows the colours of the managed canvas, also after a
/// partial update, and opening, cancelling and an empty OK leave the document alone.
fn managed_preview_texture(path: &str) {
    use photocraft_cms::Builtin;
    for profile in [Builtin::Srgb, Builtin::ProPhotoCompat, Builtin::LinearSrgb] {
        for depth in [8, 16, 32] {
            for alpha in [1.0, 0.37, 0.01, 0.0] {
                let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
                app.session.execute("file.new", json!({"width": 120, "height": 80, "depth": depth, "background": "transparent"})).unwrap();
                app.sync_views();
                app.session
                    .edit("fixture", |doc, active| {
                        let id = active.unwrap();
                        doc.layers.retain(|layer| layer.id == id);
                        doc.icc_profile = Some(profile.profile().to_bytes());
                        let bounds = doc.bounds();
                        doc.layer_mut(id).unwrap().surface_mut().unwrap().fill_rect(bounds, &[0.55, 0.35, 0.25, alpha]);
                        Ok(())
                    })
                    .unwrap();
                if path == "backdrop" {
                    // The backdrop leaves out the edited layer: edit an empty one above.
                    app.session.execute("layer.new.layer", json!({})).unwrap();
                }
                app.session.color.settings.monitor_profile = "srgb".into();
                let st = app.session.active().unwrap();
                let before = st.doc.clone();
                let layer = st.active_layer.unwrap();
                let steps = st.history.past_len();
                let display = app.session.color.canvas_display(&st.doc).unwrap();
                let buf = photocraft_compose::flatten(&st.doc);
                let image = display.to_rgba8(&buf);
                let expected = Color32::from_rgba_unmultiplied(image.pixels[0], image.pixels[1], image.pixels[2], image.pixels[3]);
                if profile == Builtin::ProPhotoCompat && alpha == 1.0 {
                    let raw = buf.to_rgba8();
                    assert!((0..3).any(|k| raw.pixels[k].abs_diff(image.pixels[k]) >= 4), "fixture must expose missing CMS");
                }
                let ctx = egui::Context::default();
                open(&mut app, &ctx).unwrap();
                let backdrop = (path == "backdrop").then(|| load_backdrop(&app, &ctx, layer, before.bounds()).unwrap());
                let texture = backdrop.as_ref().or(app.distort.liquify.as_ref().unwrap().tex.as_ref()).unwrap().id();
                let check = |partial| {
                    let mut delta = ctx.tex_manager().write().take_delta();
                    let updates = delta.set.get(&texture).expect("preview texture upload");
                    assert_eq!(updates[0].pos.is_some(), partial);
                    let egui::ImageData::Color(image) = &updates[0].image;
                    assert!(
                        image.pixels.iter().all(|p| p.to_array().iter().zip(expected.to_array()).all(|(a, b)| a.abs_diff(b) <= 2)),
                        "{path} {profile:?}@{depth} alpha={alpha}: {:?} != {expected:?}",
                        image.pixels[0]
                    );
                    delta.clear();
                };
                check(false);
                if path == "proxy" {
                    let d = app.distort.liquify.as_mut().unwrap();
                    d.mark(Rect::new(50, 35, 55, 40), false);
                    d.render_dirty();
                    d.upload(&ctx);
                    check(true);
                }
                cancel(&mut app);
                assert!(std::sync::Arc::ptr_eq(&before, &app.session.active().unwrap().doc));
                assert_eq!(app.session.active().unwrap().history.past_len(), steps);
                open(&mut app, &ctx).unwrap();
                commit(&mut app).unwrap();
                assert!(std::sync::Arc::ptr_eq(&before, &app.session.active().unwrap().doc));
            }
        }
    }
}

#[test]
fn managed_preview_proxy_texture_matches_canvas() {
    managed_preview_texture("proxy");
}

#[test]
fn managed_preview_backdrop_texture_matches_canvas() {
    managed_preview_texture("backdrop");
}

#[test]
fn unavailable_display_transform_keeps_liquify_and_backdrop_visible() {
    use photocraft_cms::{Builtin, ProfileClass};
    let mut profile = Builtin::ProPhotoCompat.profile().clone();
    profile.class = ProfileClass::Abstract;
    let bytes = profile.with_encoded_bytes().to_bytes();
    let mut app = app_with_layer();
    app.session
        .edit("Unsupported display source", |doc, _| {
            doc.icc_profile = Some(bytes);
            Ok(())
        })
        .unwrap();
    app.session.color.settings.monitor_profile = "srgb".into();
    let st = app.session.active().unwrap();
    let (before, layer) = (st.doc.clone(), st.active_layer.unwrap());
    assert!(app.session.color.canvas_display(&before).is_err(), "the parsed RGB profile must reach the unsupported transform branch");
    let canvas = |doc: &photocraft_doc::Document| crate::canvas::display_image(None, &photocraft_compose::flatten(doc), doc.depth);
    let mut edited = (*before).clone();
    edited.layers.retain(|l| l.id == layer);
    let ctx = egui::Context::default();
    open(&mut app, &ctx).unwrap();
    let backdrop = load_backdrop(&app, &ctx, layer, before.bounds()).expect("same fallback as the canvas");
    let d = app.distort.liquify.as_ref().unwrap();
    assert!(d.display.is_none());
    let mut delta = ctx.tex_manager().write().take_delta();
    let others = crate::distort_ui::without_layer(&before, layer);
    for (texture, expected) in [(d.tex.as_ref().unwrap().id(), canvas(&edited)), (backdrop.id(), canvas(&others))] {
        let egui::ImageData::Color(image) = &delta.set.get(&texture).unwrap()[0].image;
        assert_eq!(image.size, expected.size);
        assert!(image.pixels.iter().zip(&expected.pixels).all(|(a, b)| a.to_array().iter().zip(b.to_array()).all(|(a, b)| a.abs_diff(b) <= 2)));
    }
    delta.clear();
    cancel(&mut app);
    assert!(std::sync::Arc::ptr_eq(&before, &app.session.active().unwrap().doc));
}

/// A fractional displacement blends the document's colours, and the monitor transform converts
/// the blend, on both sides of the edge between two batches.
#[test]
fn displaced_samples_are_interpolated_before_the_display_transform() {
    use photocraft_cms::Builtin;
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
    app.session.execute("file.new", json!({"width": 300, "height": 24, "depth": 32, "background": "transparent"})).unwrap();
    app.session
        .edit("uneven ProPhoto", |doc, active| {
            let id = active.unwrap();
            doc.layers.retain(|layer| layer.id == id);
            doc.icc_profile = Some(Builtin::ProPhotoCompat.profile().to_bytes());
            let surface = doc.layer_mut(id).unwrap().surface_mut().unwrap();
            for y in 0..24 {
                for x in 0..300 {
                    let red = if x % 2 == 0 { 0.95 } else { 0.05 };
                    let green = if y % 2 == 0 { 0.12 } else { 0.78 };
                    let blue = 0.2 + (x % 3) as f32 * 0.2;
                    surface.write_pixel(x, y, &[red, green, blue, [1.0, 0.37, 0.01][(x + y) as usize % 3]]);
                }
            }
            Ok(())
        })
        .unwrap();
    app.sync_views();
    app.session.color.settings.monitor_profile = "srgb".into();
    open(&mut app, &egui::Context::default()).unwrap();
    let st = app.session.active().unwrap();
    let source = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().clone();
    let d = app.distort.liquify.as_mut().unwrap();
    d.field.d.fill([0.25, 0.5]);
    d.dirty = Some([0, 0, 300, 24]);
    d.render_dirty();
    let display = d.display.clone().unwrap();
    for (x, y) in [(5, 5), (255, 10), (256, 10), (298, 22)] {
        let taps = [(x, y, 0.375), (x + 1, y, 0.125), (x, y + 1, 0.375), (x + 1, y + 1, 0.125)].map(|(x, y, w)| (source.pixel(x, y), w));
        let alpha: f32 = taps.iter().map(|(p, w)| p[3] * w).sum();
        let straight = [0, 1, 2].map(|k| taps.iter().map(|(p, w)| p[k] * p[3] * w).sum::<f32>() / alpha);
        let mut shown = [0.0f32; 3];
        display.transform.as_ref().unwrap().eval(&straight, &mut shown).unwrap();
        let expected = [shown[0] * alpha, shown[1] * alpha, shown[2] * alpha, alpha].map(|v| (v.clamp(0.0, alpha) * 255.0).round() as u8);
        let got = d.out[(y * 300 + x) as usize];
        assert!(got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1), "({x},{y}): {got:?} != {expected:?}");
    }
}

#[test]
fn a_monitor_change_converts_the_open_preview_and_backdrop_again() {
    use photocraft_cms::Builtin;
    use photocraft_engine::display_color::Display;
    let mut app = app_with_layer();
    app.session
        .edit("ProPhoto", |doc, active| {
            let id = active.unwrap();
            doc.layers.retain(|layer| layer.id == id);
            doc.icc_profile = Some(Builtin::ProPhotoCompat.profile().to_bytes());
            Ok(())
        })
        .unwrap();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("fill", |doc, active| {
            let bounds = doc.bounds();
            doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap().fill_rect(bounds, &[0.55, 0.35, 0.25, 1.0]);
            Ok(())
        })
        .unwrap();
    let monitor = |id: u32, profile: Builtin| Display {
        id,
        name: format!("Display {id}"),
        frame: [f64::from(id) * 1920.0, 0.0, 1920.0, 1080.0],
        profile_name: None,
        icc: Some(profile.profile().to_bytes()),
        compositor_managed: false,
    };
    app.session.color.settings.monitor_profile = "auto".into();
    app.session.color.set_displays(Ok(vec![monitor(1, Builtin::Srgb), monitor(2, Builtin::DisplayP3)]));
    app.session.color.main_display = Some(1);
    let st = app.session.active().unwrap();
    let (doc, layer) = (st.doc.clone(), st.active_layer.unwrap());
    let mut edited = (*doc).clone();
    edited.layers.retain(|l| l.id == layer);
    let others = crate::distort_ui::without_layer(&doc, layer);
    let canvas = |app: &PhotocraftApp| {
        let display = app.session.color.canvas_display(&doc).unwrap();
        [&edited, &*others].map(|doc| crate::canvas::display_image(Some(display.as_ref()), &photocraft_compose::flatten(doc), doc.depth))
    };
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    open(&mut app, &ctx).unwrap();
    app.distort.liquify.as_mut().unwrap().opts.show_backdrop = true;
    let frame = |app: &mut PhotocraftApp| {
        let raw = egui::RawInput { screen_rect: Some(ERect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))), ..Default::default() };
        ctx.run_ui(raw, |ui| show(app, ui.ctx()))
    };
    let textures = |app: &PhotocraftApp| {
        let d = app.distort.liquify.as_ref().unwrap();
        [d.tex.as_ref(), d.backdrop.as_ref()].map(|t| t.unwrap().id())
    };
    frame(&mut app).textures_delta.clear();
    let first = textures(&app);
    frame(&mut app).textures_delta.clear();
    assert_eq!(textures(&app), first, "the same monitor keeps the textures");
    let before = canvas(&app);
    app.session.color.main_display = Some(2);
    let expected = canvas(&app);
    let mut changed = frame(&mut app);
    for ((texture, expected), before) in textures(&app).into_iter().zip(expected).zip(before) {
        assert_ne!(expected.pixels, before.pixels, "the fixture must look different on the two monitors");
        let egui::ImageData::Color(image) = &changed.textures_delta.set.get(&texture).expect("converted again")[0].image;
        assert_eq!(image.size, expected.size);
        assert!(image.pixels.iter().zip(&expected.pixels).all(|(a, b)| a.to_array().iter().zip(b.to_array()).all(|(a, b)| a.abs_diff(b) <= 2)));
    }
    changed.textures_delta.clear();
}
