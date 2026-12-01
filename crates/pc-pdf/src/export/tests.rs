use super::*;
#[test]
fn native_blend_matches_shared_native_set() {
    for mode in BlendMode::LAYER_MODES.into_iter().chain([BlendMode::PassThrough]) {
        assert_eq!(native_blend(mode).is_some(), photocraft_export_common::native_blend(mode), "{mode:?}");
    }
}
#[test]
fn selected_empty_artboard_sizes_the_page() {
    let mut doc = Document::new("board", photocraft_geom::Size::new(100, 100), photocraft_doc::ColorMode::Rgb, photocraft_doc::SampleType::U8);
    let mut layer = Layer::group("board", vec![]);
    if let LayerContent::Group(g) = &mut layer.content {
        let mut board = photocraft_doc::Artboard::new(Rect::new(10, 20, 50, 60));
        board.background = photocraft_doc::ArtboardBackground::White;
        g.artboard = Some(board);
    }
    let id = layer.id;
    doc.layers.push(layer);
    let bytes = export(&doc, &ExportScope::Selection(vec![id]), &ExportOptions::default()).unwrap().bytes;
    let pdf = hayro_syntax::Pdf::new(bytes).unwrap();
    assert_eq!(pdf.pages()[0].base_dimensions(), (40., 40.));
}
#[test]
fn raster_text_bounds_include_warped_ink() {
    let mut doc = Document::new("warped", photocraft_geom::Size::new(256, 256), photocraft_doc::ColorMode::Rgb, photocraft_doc::SampleType::U8);
    let text = photocraft_doc::TextLayer {
        text: "HHHH".into(),
        size_pt: 24.,
        transform: photocraft_doc::Affine::translate(100., 100.),
        warp: Some(photocraft_doc::text::TextWarp { style: "warpArc".into(), value: 70., ..Default::default() }),
        ..Default::default()
    };
    let mut engine = photocraft_text::TextEngine::new();
    let layout = engine.layout(&text, doc.resolution_dpi);
    let warp = photocraft_text::render::layout_warp(&layout, text.warp.as_ref());
    let expected = photocraft_text::render::ink_rect_warped(&layout, &text.transform, warp.as_ref());
    assert_ne!(expected, photocraft_text::render::ink_rect(&layout, &text.transform));
    doc.layers.push(Layer::new("type", LayerContent::Text(text)));
    let mut cx = ExportContext { cancelled: &|| false, projection: None, text: &mut engine };
    assert_eq!(layer_bounds(&doc.layers, &doc, &mut cx).unwrap(), expected);
}
#[test]
fn raster_layer_embeds_only_its_content_bounds() {
    use hayro_syntax::object::{Name, Object};
    let mut doc = Document::new("bounded image", photocraft_geom::Size::new(1000, 1000), photocraft_doc::ColorMode::Rgb, photocraft_doc::SampleType::U8);
    let mut pixels = photocraft_doc::Surface::new(doc.pixel_format());
    pixels.write_region(Rect::new(40, 60, 48, 64), &vec![1.; 8 * 4 * 4]);
    doc.layers.push(Layer::new("small image", LayerContent::Raster(pixels)));
    let bytes = export(&doc, &ExportScope::Document, &ExportOptions::default()).unwrap().bytes;
    let pdf = hayro_syntax::Pdf::new(bytes).unwrap();
    let sizes: Vec<_> = pdf
        .objects()
        .into_iter()
        .filter_map(|o| {
            if let Object::Stream(s) = o {
                (s.dict().get::<Name<'_>>(b"Subtype").is_some_and(|n| n.as_ref() == b"Image"))
                    .then(|| (s.dict().get::<u32>(b"Width").unwrap(), s.dict().get::<u32>(b"Height").unwrap()))
            } else {
                None
            }
        })
        .collect();
    assert!(!sizes.is_empty());
    assert!(sizes.iter().all(|s| *s == (8, 4)), "{sizes:?}");
}
#[test]
fn isolated_child_group_does_not_force_outer_pass_through_raster() {
    let mut child =
        photocraft_export_common::isolated_group("isolated", vec![Layer::new("multiply", LayerContent::Fill(Fill::Solid(photocraft_doc::Color::WHITE)))]);
    child.children_mut().unwrap()[0].blend = BlendMode::Multiply;
    child.blend = BlendMode::PassThrough;
    assert!(pass_through_matches_isolated(std::slice::from_ref(&child)));
    let LayerContent::Group(g) = &mut child.content else { panic!("group") };
    g.isolation = photocraft_doc::GroupIsolation::Auto;
    assert!(!pass_through_matches_isolated(std::slice::from_ref(&child)));
    child.fill_opacity = 0.5;
    assert!(pass_through_matches_isolated(&[child]));
}
