//! A smart object's file embedded in a PSD opens as embedded, one linked to a file as linked, also
//! after saving and opening again. PSD import keeps both as `Linked { path: <uuid> }` with the
//! bytes in the preserved linked-layer block; `linked::is_embedded` tells them apart.

use std::collections::HashSet;
use std::sync::Arc;

use photocraft_doc::{Affine, ColorMode, Document, Layer, LayerContent, Metadata, SampleType, Size, SmartObject, SmartSource, Surface};
use photocraft_io::linked::{embedded_uuids, is_embedded};

/// A smart object embedding a 2×2 PhotoCraft document filled with `grey`.
fn smart_layer(name: &str, grey: f32) -> Layer {
    let mut contents = Document::new("contents", Size::new(2, 2), ColorMode::Rgb, SampleType::U8);
    let mut pixels = Surface::new(contents.pixel_format());
    pixels.fill_rect(contents.bounds(), &[grey, grey, grey, 1.0]);
    contents.layers.push(Layer::new("pixels", LayerContent::Raster(pixels.clone())));
    let bytes = photocraft_format::save_to_bytes(&contents, &Default::default()).unwrap();
    let source = SmartSource::Embedded { file_name: format!("{name}.pcraft"), bytes: Arc::new(bytes) };
    Layer::new(name, LayerContent::Smart(SmartObject::new(source, Affine::IDENTITY, Some(pixels))))
}

/// Saves `doc` as PSD and opens it again.
fn psd_round_trip(doc: &Document) -> Document {
    let out = photocraft_io::export(doc, "psd", &Default::default()).unwrap();
    photocraft_io::import("reopened.psd", &out.bytes).unwrap().document
}

/// The source of the smart object named `name`.
fn source<'a>(doc: &'a Document, name: &str) -> &'a SmartSource {
    let (_, _, layer) = doc.walk().into_iter().find(|(_, _, l)| l.name == name).unwrap();
    let LayerContent::Smart(sm) = &layer.content else { panic!("{name} is not a smart object") };
    &sm.source
}

fn uuid(source: &SmartSource) -> String {
    let SmartSource::Linked { path } = source else { panic!("PSD import keeps the uuid as the path: {source:?}") };
    path.clone()
}

/// Turns the embedded (`liFD`) item `uuid` of the `lnk2` block into an external (`liFE`) one: what
/// a smart object linked to a local file is stored as.
fn make_external(meta: &mut Metadata, uuid: &str) {
    let (_, _, data) = meta.psd_global_blocks.iter_mut().find(|(_, k, _)| k == b"lnk2").unwrap();
    // Item: u64 length, then `liFD`, a u32 version and the uuid as a Pascal string.
    let mut pascal = vec![u8::try_from(uuid.len()).unwrap()];
    pascal.extend(uuid.as_bytes());
    let kind = data.windows(pascal.len()).position(|w| w == pascal.as_slice()).unwrap() - 8;
    let mut bytes = data.to_vec();
    assert_eq!(&bytes[kind..kind + 4], b"liFD");
    bytes[kind..kind + 4].copy_from_slice(b"liFE");
    *data = Arc::new(bytes);
}

/// A document with two smart objects, both embedded when made here.
fn two_smart_objects() -> Document {
    let mut doc = Document::new("smart", Size::new(4, 4), ColorMode::Rgb, SampleType::U8);
    doc.layers.push(smart_layer("Embedded", 0.25));
    doc.layers.push(smart_layer("Linked", 0.75));
    doc
}

#[test]
fn an_embedded_smart_object_opens_as_embedded() {
    let back = psd_round_trip(&two_smart_objects());
    for name in ["Embedded", "Linked"] {
        let src = source(&back, name);
        assert!(is_embedded(&back.metadata, src), "{name}: an embedded file opens as embedded");
        assert!(embedded_uuids(&back.metadata).contains(&uuid(src)), "{name}");
    }
}

#[test]
fn both_kinds_survive_saving_and_opening_again() {
    let mut doc = psd_round_trip(&two_smart_objects());
    let (embedded, linked) = (uuid(source(&doc, "Embedded")), uuid(source(&doc, "Linked")));
    make_external(&mut doc.metadata, &linked);
    for round in 0..=2 {
        if round > 0 {
            doc = psd_round_trip(&doc);
        }
        assert_eq!(uuid(source(&doc, "Embedded")), embedded, "round {round}");
        assert_eq!(uuid(source(&doc, "Linked")), linked, "round {round}");
        assert!(is_embedded(&doc.metadata, source(&doc, "Embedded")), "round {round}: embedded stays embedded");
        assert!(!is_embedded(&doc.metadata, source(&doc, "Linked")), "round {round}: an external item is linked");
        assert_eq!(embedded_uuids(&doc.metadata), HashSet::from([embedded.clone()]), "round {round}");
    }
}

#[test]
fn sources_outside_the_psd_blocks_keep_their_kind() {
    let mut meta = Metadata::default();
    assert!(is_embedded(&meta, &SmartSource::Embedded { file_name: "a.png".into(), bytes: Arc::new(vec![1]) }));
    assert!(!is_embedded(&meta, &SmartSource::Linked { path: "/art/a.png".into() }));
    assert!(!is_embedded(&meta, &SmartSource::Linked { path: String::new() }));
    // A malformed block names no embedded file.
    meta.psd_global_blocks.push((*b"8BIM", *b"lnk2", Arc::new(vec![0, 0, 0, 0, 0, 0, 0, 200, 1, 2])));
    assert!(embedded_uuids(&meta).is_empty());
    assert!(!is_embedded(&meta, &SmartSource::Linked { path: "x".into() }));
}
