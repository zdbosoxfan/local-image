//! Assign Profile on a 32-bit document of linear samples tags it with the linear variant of the
//! profile (same primaries and white point, linear tone curves) and leaves the pixels alone. Every
//! other document gets the profile as it is.

use super::*;
use photocraft_cms::Mat3;
use photocraft_cms::pipeline::Stage;
use photocraft_cms::profile::{Lut, LutKind};

/// A document with two colours, tagged with linear sRGB or linear gray as an OpenEXR file is.
fn linear_doc(mode: &str, depth: u32) -> Session {
    let mut s = encoded_doc(mode, depth);
    let linear = if mode == "rgb" { Builtin::LinearSrgb.profile() } else { photocraft_cms::builtin::linear_gray() };
    s.edit("Tag", |doc, _| {
        doc.icc_profile = Some(linear.to_bytes());
        Ok(())
    })
    .unwrap();
    s
}

/// The same document untagged, so its samples are in the encoded working space.
fn encoded_doc(mode: &str, depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 24, "height": 16, "mode": mode, "depth": depth, "background": "#933a1c"})).unwrap();
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 8, "height": 16})).unwrap();
    s.execute("edit.fill", json!({"contents": "color", "color": "#030c93"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    s
}

fn tag(s: &Session) -> Option<Arc<Vec<u8>>> {
    s.active().unwrap().doc.icc_profile.clone()
}

fn tagged(s: &Session) -> Profile {
    Profile::parse(&tag(s).expect("a tag")).unwrap()
}

fn pixels(s: &Session) -> Vec<[f32; 4]> {
    photocraft_compose::flatten(&s.active().unwrap().doc).px
}

fn past_len(s: &Session) -> usize {
    s.active().unwrap().history.past_len()
}

fn close(a: &Mat3, b: &Mat3) -> bool {
    a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-3)
}

fn identity_tables() -> [Option<Lut>; 3] {
    [Some(Lut { kind: LutKind::Ab, inputs: 3, outputs: 3, stages: vec![Stage::Curves(vec![Curve::Identity; 3])] }), None, None]
}

/// Assigns `profile` from an ICC file, which `name` keeps apart from the other tests' files.
fn assign_file(s: &mut Session, name: &str, profile: &Profile) -> Result<Value> {
    let path = std::env::temp_dir().join(format!("pc-assign-linear-{}-{name}.icc", std::process::id()));
    std::fs::write(&path, profile.to_bytes().as_slice()).unwrap();
    let reply = s.execute("edit.assignProfile", json!({"profile": path.to_str().unwrap()}));
    std::fs::remove_file(&path).unwrap();
    reply
}

#[test]
fn a_linear_rgb_document_gets_the_linear_variant_with_the_same_pixels() {
    let mut s = linear_doc("rgb", 32);
    let (before, original, steps) = (pixels(&s), tag(&s), past_len(&s));
    let r = s.execute("edit.assignProfile", json!({"profile": "adobe-rgb-compat"})).unwrap();
    let source = Builtin::AdobeRgbCompat.profile();
    let got = tagged(&s);
    assert_eq!(got.description, format!("{} (Linear RGB Profile)", source.description));
    assert_eq!(r["profile"], json!(got.description), "the reply names the stored tag");
    assert!(got.trc.as_ref().unwrap().iter().all(Curve::is_identity), "linear tone curves");
    assert!(!source.trc.as_ref().unwrap().iter().all(Curve::is_identity), "the source was not linear");
    assert!(close(got.matrix.as_ref().unwrap(), source.matrix.as_ref().unwrap()), "the same primaries");
    assert!(got.white_point.iter().zip(source.white_point).all(|(a, b)| (a - b).abs() < 1e-3), "the same white point");
    assert_eq!(pixels(&s), before, "pixels unchanged");
    assert_eq!(past_len(&s), steps + 1);
    assert_eq!(s.active().unwrap().history.undo_label(), Some("Assign Profile"));
    assert!(s.undo());
    assert_eq!(tag(&s), original, "one undo restores the previous tag");
}

#[test]
fn a_linear_gray_document_gets_the_linear_grayscale_variant() {
    let mut s = linear_doc("grayscale", 32);
    s.execute("edit.assignProfile", json!({"profile": "gray-gamma-2.2"})).unwrap();
    let got = tagged(&s);
    assert_eq!(got.description, format!("{} (Linear Grayscale Profile)", Builtin::GrayGamma22.profile().description));
    assert!(got.gray_trc.as_ref().is_some_and(Curve::is_identity));
}

#[test]
fn a_linear_profile_is_kept_as_it_is() {
    let mut s = linear_doc("rgb", 32);
    s.execute("edit.assignProfile", json!({"profile": "linear-srgb"})).unwrap();
    assert_eq!(tag(&s), Some(Builtin::LinearSrgb.profile().to_bytes()));
    s.execute("edit.assignProfile", json!({"profile": "adobe-rgb-compat"})).unwrap();
    let once = tag(&s);
    let variant = tagged(&s);
    assign_file(&mut s, "variant", &variant).unwrap();
    assert_eq!(tag(&s), once, "assigning the stored variant again doesn't double the suffix");
}

#[test]
fn other_documents_keep_the_profile_unchanged() {
    // A 32-bit document that isn't tagged linear holds encoded samples: linear curves would show it
    // too bright.
    for (name, mut s) in [("8-bit", linear_doc("rgb", 8)), ("16-bit", linear_doc("rgb", 16)), ("encoded 32-bit", encoded_doc("rgb", 32))] {
        s.execute("edit.assignProfile", json!({"profile": "adobe-rgb-compat"})).unwrap();
        assert_eq!(tag(&s), Some(Builtin::AdobeRgbCompat.profile().to_bytes()), "{name}");
    }
}

#[test]
fn a_profile_that_needs_its_lookup_tables_is_refused_and_nothing_changes() {
    let with_tables = |description: &str| {
        let mut p = Builtin::AdobeRgbCompat.profile().clone();
        p.description = description.into();
        (p.a2b, p.b2a) = (identity_tables(), identity_tables());
        p
    };
    let mut table_only = with_tables("Table-only RGB");
    (table_only.matrix, table_only.trc) = (None, None);
    let mut singular = with_tables("Singular matrix with tables");
    singular.matrix = Some([[0.0; 3]; 3]);
    let mut gray_curve = with_tables("Gray curve in an RGB profile");
    (gray_curve.matrix, gray_curve.trc, gray_curve.gray_trc) = (None, None, Some(Curve::Gamma(2.2)));
    for (name, profile) in [("table-only", table_only), ("singular", singular), ("gray-curve", gray_curve)] {
        let mut s = linear_doc("rgb", 32);
        let (before, steps) = (tag(&s), past_len(&s));
        let e = assign_file(&mut s, name, &profile.with_encoded_bytes()).unwrap_err().to_string();
        assert!(e.contains("no linear variant"), "{name}: {e}");
        assert_eq!((tag(&s), past_len(&s)), (before, steps), "{name}: the document is not changed");
    }
}

/// A conversion reads lookup tables before the curves, so linear curves beside tables aren't enough.
#[test]
fn linear_curves_with_lookup_tables_still_get_the_derived_variant() {
    let mut s = linear_doc("rgb", 32);
    let mut with_tables = Builtin::LinearSrgb.profile().clone();
    with_tables.description = "Linear with tables".into();
    (with_tables.a2b, with_tables.b2a) = (identity_tables(), identity_tables());
    assign_file(&mut s, "linear-with-tables", &with_tables.with_encoded_bytes()).unwrap();
    let got = tagged(&s);
    assert_eq!(got.description, "Linear with tables (Linear RGB Profile)");
    assert!(got.a2b.iter().chain(&got.b2a).all(Option::is_none), "the tables are gone");
}

#[test]
fn a_reopened_document_keeps_the_linear_variant_of_its_working_space() {
    let mut s = linear_doc("rgb", 32);
    s.color.settings.working_rgb = "adobe-rgb-compat".into();
    s.execute("edit.assignProfile", json!({"profile": "adobe-rgb-compat"})).unwrap();
    let mut reopened = (*s.active().unwrap().doc).clone();
    let report = s.color.open_policy_deferred(&mut reopened);
    assert_eq!(report["action"], "kept", "{report}");
    assert!(report.get("ask").is_none(), "no mismatch prompt: {report}");
    assert_eq!(reopened.icc_profile, tag(&s), "the tag is unchanged");
}
