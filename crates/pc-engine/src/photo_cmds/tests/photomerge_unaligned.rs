//! Images Photomerge cannot align: the merge still runs, every source gets a layer, and the result
//! warns and names them.

use super::*;

const W: usize = 220;
const H: usize = 200;

/// A featureless image: nothing in it can be matched.
fn plain(name: &str, color: [f32; 4], h: usize) -> Document {
    doc_from(name, &vec![color; W * h], W, h, SampleType::U8)
}

/// The active document's layers, top first: name and the pixel at 0,0.
fn layers(s: &Session) -> Vec<(String, [f32; 4])> {
    s.active().unwrap().doc.layers.iter().rev().map(|l| (l.name.clone(), l.surface().unwrap().rgba(0, 0))).collect()
}

#[test]
fn with_no_image_aligned_the_merge_uses_the_unaligned_layout_and_warns() {
    let (red, green, blue) = ([1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
    for blend in [true, false] {
        let mut s = Session::new();
        for d in [plain("a", red, 180), plain("b", green, H), plain("c", blue, 160)] {
            s.add_document(d, None);
        }
        let r = s.execute("file.automate.photomerge", json!({"useOpenDocuments": true, "blend": blend})).unwrap();
        assert_eq!(r["warning"], PHOTOMERGE_UNALIGNED, "{r}");
        assert_eq!((&r["failed"], &r["placed"]), (&json!(["a", "b", "c"]), &json!([])));
        // Side by side with a 10 px gap between each two, as tall as the tallest.
        assert_eq!(s.active().unwrap().doc.size, Size::new(3 * W as u32 + 20, H as u32));
        assert_eq!((&r["width"], &r["height"]), (&json!(3 * W + 20), &json!(H)));
        // Each source is a layer of its own at 0,0, the first on top.
        assert_eq!(layers(&s), [("a".to_string(), red), ("b".to_string(), green), ("c".to_string(), blue)]);
    }
}

#[test]
fn an_image_that_fails_beside_aligned_ones_still_gets_its_layer() {
    let sw = 520;
    let sc = scene(sw, H + 20, 5);
    for blend in [true, false] {
        let mut s = Session::new();
        s.add_document(doc_from("img0", &crop(&sc, sw, 0, 10, W, H, 1.0), W, H, SampleType::U8), None);
        s.add_document(plain("far", [0.0, 0.0, 1.0, 1.0], H), None);
        for (name, x0) in [("img1", 130), ("img2", 260)] {
            s.add_document(doc_from(name, &crop(&sc, sw, x0, 10, W, H, 1.0), W, H, SampleType::U8), None);
        }
        let r = s.execute("file.automate.photomerge", json!({"useOpenDocuments": true, "layout": "reposition", "blend": blend})).unwrap();
        assert_eq!(r["failed"], json!(["far"]), "{r}");
        assert_eq!(r["warning"], PHOTOMERGE_UNALIGNED);
        let got = layers(&s);
        assert_eq!(got.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["img0", "far", "img1", "img2"], "in source order, the first on top");
        assert_eq!(got[1].1, [0.0, 0.0, 1.0, 1.0], "unmoved at 0,0");
    }
}

#[test]
fn a_merge_that_aligns_everything_has_no_warning() {
    let sw = 520;
    let sc = scene(sw, H + 20, 5);
    let mut s = Session::new();
    for (name, x0) in [("img0", 0), ("img1", 130), ("img2", 260)] {
        s.add_document(doc_from(name, &crop(&sc, sw, x0, 10, W, H, 1.0), W, H, SampleType::U8), None);
    }
    let r = s.execute("file.automate.photomerge", json!({"useOpenDocuments": true, "layout": "reposition"})).unwrap();
    assert!(r["failed"] == json!([]) && r["warning"].is_null(), "{r}");
    assert_eq!(layers(&s).len(), 3);
}
