//! Export As describes untagged pixels in the Color Settings working space.

use std::cell::RefCell;
use std::rc::Rc;

use photocraft_cms::Builtin;
use photocraft_doc::{Color, SampleType, Size};

use super::*;

type Writes = Rc<RefCell<Vec<Vec<u8>>>>;

fn app(mode: ColorMode, tagged: Option<Builtin>) -> (PhotocraftApp, Writes) {
    let writes = Writes::default();
    let captured = writes.clone();
    let services = crate::Services {
        file_dialog: Some(crate::file_dialog::answering(|request| {
            let crate::FileDialogRequest::Save { suggested } = request else { return None };
            Some(crate::FileDialogAnswer::SaveTo(suggested))
        })),
        export: Some(Arc::new(|doc, path, _| {
            photocraft_io::export(doc, path, &photocraft_io::ExportOptions::default())
                .map(|result| (result.bytes, result.warnings))
                .map_err(|error| error.to_string())
        })),
        write: Some(Box::new(move |_, bytes| {
            captured.borrow_mut().push(bytes.to_vec());
            Ok(())
        })),
        ..Default::default()
    };
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), services);
    app.session.execute("edit.colorSettings", json!({"workingRgb": Builtin::ProPhotoCompat.id(), "workingGray": Builtin::GrayGamma22.id()})).unwrap();
    let (left, right) = match mode {
        ColorMode::Grayscale => ([0.25, 0.25, 0.25, 1.0], [0.65, 0.65, 0.65, 1.0]),
        _ => ([200.0 / 255.0, 30.0 / 255.0, 30.0 / 255.0, 1.0], [30.0 / 255.0, 60.0 / 255.0, 200.0 / 255.0, 1.0]),
    };
    let mut doc = Document::with_background("working-profile", Size::new(8, 4), mode, SampleType::U8, Color::rgba(left[0], left[1], left[2], left[3]));
    let surface = doc.layers[0].surface_mut().unwrap();
    let format = surface.format();
    surface.fill_rect(photocraft_geom::Rect::from_xywh(4, 0, 4, 4), &photocraft_raster::from_rgba(&format, right));
    doc.icc_profile = tagged.map(|profile| profile.profile().to_bytes());
    app.session.add_document(doc, None);
    (app, writes)
}

fn pixels(doc: &Document) -> Vec<[f32; 4]> {
    let surface = doc.layers[0].surface().unwrap();
    (0..doc.size.height).flat_map(|y| (0..doc.size.width).map(move |x| surface.rgba(x as i32, y as i32))).collect()
}

#[test]
fn png_embeds_working_or_tagged_rgb_and_gray_without_changing_pixels() {
    for (mode, working, own) in [(ColorMode::Rgb, Builtin::ProPhotoCompat, Builtin::DisplayP3), (ColorMode::Grayscale, Builtin::GrayGamma22, Builtin::SGray)] {
        for tagged in [None, Some(own)] {
            let (mut app, writes) = app(mode, tagged);
            let source = app.session.active().unwrap().doc.clone();
            let before = (*source).clone();
            assert_eq!(source.icc_profile, tagged.map(|profile| profile.profile().to_bytes()), "the fixture keeps its tag state");
            let fields = Map::from_iter([
                ("format".into(), json!("png")),
                ("transparency".into(), json!(true)),
                ("scale".into(), json!(100)),
                ("metadata".into(), json!("none")),
            ]);
            confirm(&mut app, &fields).unwrap();
            let bytes = writes.borrow_mut().pop().unwrap();
            let output = photocraft_io::import("out.png", &bytes).unwrap().document;
            assert_eq!((output.size, output.mode), (source.size, mode));
            assert_eq!(output.icc_profile, Some(tagged.unwrap_or(working).profile().to_bytes()), "{mode:?} {tagged:?}");
            assert_eq!(pixels(&output), pixels(&source), "the profile describes the samples without converting them");
            assert_eq!(*app.session.active().unwrap().doc, before, "only the exported copy is tagged");
        }
    }
}
