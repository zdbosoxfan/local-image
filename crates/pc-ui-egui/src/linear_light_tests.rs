//! In a document of linear light the panels show and take the same colours as in an 8-bit one.
use photocraft_doc::{Color, Document, Fill, GradientStyle, LayerContent};
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::state::Tool;

const PICKED: &str = "#85c828";
const BYTES: [u8; 3] = [133, 200, 40];

fn app(depth: u32) -> PhotocraftApp {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 64, "height": 64, "background": "white"})).unwrap();
    app.run(&format!("image.mode.bits{depth}"), json!({})).unwrap();
    app.run("tools.setColors", json!({"foreground": PICKED, "background": "#000000"})).unwrap();
    app
}

fn doc(app: &PhotocraftApp) -> &Document {
    &app.session.active().unwrap().doc
}

/// The canvas colour at the centre of the document, as monitor bytes.
fn assert_centre_shows(app: &PhotocraftApp, want: [u8; 3]) {
    let pixel = photocraft_compose::render(doc(app), Rect::new(32, 32, 33, 33));
    let got = app.session.color.canvas_display(doc(app)).unwrap().to_rgba8(&pixel).pixels;
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1), "the canvas shows {got:?}, not {want:?}");
}

fn solid(paint: Option<&Fill>) -> [u8; 3] {
    let Some(Fill::Solid(c)) = paint else { panic!("{paint:?}") };
    let [r, g, b, _] = c.to_rgba8();
    [r, g, b]
}

#[test]
fn a_drawn_shape_and_its_controls_have_the_shape_tools_colour() {
    let mut app = app(32);
    app.ui.tool_options.shape_fill = true;
    app.ui.tool_options.shape_fill_color = [133.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0, 1.0];
    crate::vector_ui::finish_shape(&mut app, Tool::Rectangle, [0.0, 0.0], [64.0, 64.0], egui::Modifiers::NONE);
    assert_centre_shows(&app, BYTES);
    let (_, shape) = crate::vector_ui::active_shape(&app).unwrap();
    assert_eq!(solid(shape.fill.as_ref()), BYTES);
}

#[test]
fn reopening_the_layer_style_dialog_shows_the_colour_and_ok_keeps_it() {
    let mut app = app(32);
    app.run("layer.new.layer", json!({})).unwrap();
    app.run("edit.fill", json!({"contents": "white"})).unwrap();
    app.run("layer.layerStyle.colorOverlay", json!({"color": PICKED})).unwrap();
    let id = crate::layer_style::open(&mut app, None).unwrap();
    let fields = app.ui.dialogs.iter().find(|d| d.id == id).unwrap().fields.clone();
    assert_eq!(fields["effects"][0]["params"]["color"], PICKED);
    crate::layer_style::confirm(&mut app, &fields).unwrap();
    assert_centre_shows(&app, BYTES);
}

#[test]
fn a_gradient_stop_opens_the_picker_on_its_colour() {
    let mut app = app(32);
    let layer = app.run("gradient.fill.create", json!({"from": [0, 0], "to": [64, 0], "stops": [[0, PICKED], [1, "#000000"]]})).unwrap();
    crate::gradient_ui::edit_stop_color(&mut app, photocraft_doc::LayerId(layer["layer"].as_u64().unwrap()), 0);
    assert_eq!(app.ui.dialogs.last().unwrap().fields["color"], PICKED);
}

#[test]
fn a_gradient_thumbnail_has_the_colours_of_its_stops() {
    let app = app(32);
    let mut color = Color::rgb(133.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0);
    photocraft_engine::linear_light::storing(doc(&app))(&mut color);
    let fill = Fill::gradient(vec![(0.0, color), (1.0, color)], 0.0, 1.0, GradientStyle::Linear, false);
    let image = crate::gradient_ui::thumbnail_image(doc(&app), &fill).unwrap();
    let [r, g, b, _] = image.pixels[0].to_array();
    assert_eq!([r, g, b], BYTES);
}

#[test]
fn a_single_channel_looks_as_at_8_bits() {
    let red = |depth| {
        let mut app = app(depth);
        app.run("edit.fill", json!({"color": PICKED})).unwrap();
        let view = photocraft_engine::channel_cmds::ChannelView { color_hidden: vec![false, true, true], ..Default::default() };
        crate::channel_view::render(doc(&app), &view, Rect::new(0, 0, 1, 1), 1, false).unwrap()[0].r()
    };
    assert_eq!((red(8), red(32)), (133, 133));
}

#[test]
fn an_artboard_and_a_type_style_read_back_the_picked_colour() {
    let mut app = app(32);
    let style = app.run("type.characterStyle.new", json!({"attrs": {"color": PICKED}, "fromSelection": false})).unwrap();
    let list = app.run("type.characterStyle.list", json!({})).unwrap();
    let color: Color = serde_json::from_value(list["styles"][1]["attrs"]["color"].clone()).unwrap();
    assert_eq!((list["styles"][1]["id"].clone(), color.to_rgba8()), (style["id"].clone(), [133, 200, 40, 255]));
    let text = app.run("type.create", json!({"x": 2, "y": 60, "text": "A", "color": "#000000"})).unwrap()["layer"].clone();
    app.run("type.characterStyle.apply", json!({"id": style["id"], "layer": text})).unwrap();
    let info: Value = app.run("type.info", json!({"layer": text})).unwrap();
    let color: Color = serde_json::from_value(info["runs"][0]["style"]["color"].clone()).unwrap();
    assert_eq!(color.to_rgba8(), [133, 200, 40, 255]);
    assert!(matches!(doc(&app).layers.last().unwrap().content, LayerContent::Text(_)));
}

/// A 32-bit document whose layer is a smart object with a Gradient Map to the picked colour.
fn with_recorded_gradient_map() -> (PhotocraftApp, u64) {
    let mut app = app(32);
    let layer = app.run("layer.smartObjects.convertToSmartObject", json!({})).unwrap()["layer"].as_u64().unwrap();
    app.session
        .edit("record filter", |doc, _| {
            let Some(LayerContent::Smart(smart)) = doc.layer_mut(photocraft_doc::LayerId(layer)).map(|l| &mut l.content) else { panic!("a smart object") };
            smart.smart_filters.push(photocraft_doc::SmartFilter {
                command: "image.adjustments.gradientMap".into(),
                params: json!({"stops": [[0, "#000000"], [1, "#000000"]]}),
                blend: photocraft_doc::BlendMode::Normal,
                opacity: 1.0,
                visible: true,
            });
            Ok(())
        })
        .unwrap();
    app.run("layer.smartFilter.setParams", json!({"layer": layer, "params": {"stops": [[0, PICKED], [1, PICKED]]}})).unwrap();
    (app, layer)
}

#[test]
fn reopening_a_smart_filter_shows_the_picked_colours() {
    let (mut app, layer) = with_recorded_gradient_map();
    assert_centre_shows(&app, BYTES);
    let Some(LayerContent::Smart(smart)) = doc(&app).layer(photocraft_doc::LayerId(layer)).map(|l| l.content.clone()) else { panic!("a smart object") };
    crate::smart_ui::open_editor(&mut app, &egui::Context::default(), layer, &smart, 0);
    assert_eq!(app.ui.dialogs.last().unwrap().fields["stops"][0][1], PICKED);
}

#[test]
fn the_preview_of_an_adjustment_has_the_picked_colours() {
    let mut app = app(32);
    let stops = json!({"stops": [[0, PICKED], [1, PICKED]]});
    let target = app.session.active().unwrap().active_layer.unwrap();
    let preview = crate::adjust_preview::preview_document(doc(&app), target, "gradientMap", &stops).unwrap();
    let shown = |doc: &Document| photocraft_engine::linear_light::picked_color(doc, photocraft_compose::render(doc, Rect::new(32, 32, 33, 33)).px[0]);
    let near = |got: [f32; 4]| got.iter().zip(BYTES).all(|(g, w)| (g * 255.0 - f32::from(w)).abs() < 1.0);
    assert!(near(shown(&preview)), "{:?}", shown(&preview));

    let layer = app.run("layer.newAdjustmentLayer.gradientMap", json!({})).unwrap()["layer"].as_u64().unwrap();
    app.live_adjust = Some((photocraft_doc::LayerId(layer), stops));
    let (live, _) = crate::canvas::display_doc(&mut app, &egui::Context::default(), 0);
    assert!(near(shown(&live)), "{:?}", shown(&live));
}

#[test]
fn a_layer_drawn_by_a_tool_or_dialog_looks_as_on_the_canvas() {
    let mut app = app(32);
    app.run("edit.fill", json!({"color": PICKED})).unwrap();
    let (_, pixels, _) = crate::distort_ui::preview_pixels(&app).unwrap();
    let image = crate::distort_ui::surface_image(&pixels, Rect::new(0, 0, 4, 4), 4);
    let near = |c: egui::Color32| [c.r(), c.g(), c.b()].iter().zip(BYTES).all(|(c, w)| c.abs_diff(w) <= 1);
    assert!(near(image.pixels[0]), "warps: {:?}", image.pixels[0]);

    let raster = app.session.active().unwrap().active_layer.unwrap();
    let fill = app.run("layer.newFillLayer.solidColor", json!({"color": PICKED})).unwrap()["layer"].as_u64().unwrap();
    for layer in [raster, photocraft_doc::LayerId(fill)] {
        let (image, _) = crate::transform_tool::preview_image(doc(&app), layer, None, Rect::new(0, 0, 4, 4), 4);
        assert!(near(image.pixels[0]), "Free Transform: {:?}", image.pixels[0]);
    }
}
