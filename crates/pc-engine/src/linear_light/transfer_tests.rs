//! Layers, files and channels that move between a document of linear light and an encoded one.
use super::painting_tests::{BYTES, assert_shows, session};
use super::*;

/// A dark grey that 8 bits of linear light cannot tell from its neighbours.
const DARK: [u8; 3] = [10, 10, 10];

fn temp(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("li-linear-transfer-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name).to_str().unwrap().to_owned()
}

fn encoded(background: &str) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 32, "height": 32, "background": background})).unwrap();
    s
}

#[test]
fn a_dark_8_bit_layer_copied_into_linear_light_keeps_its_level() {
    let mut s = encoded("#0a0a0a");
    super::painting_tests::new_document(&mut s, "rgb", "white");
    s.execute("document.activate", json!({"document": 0})).unwrap();
    s.execute("layer.copyToDocument", json!({"document": 1})).unwrap();
    assert_shows(&s, 8, 8, DARK, "copied");
}

#[test]
fn a_dark_8_bit_smart_object_unpacked_into_linear_light_keeps_its_level() {
    let path = temp("dark.png");
    encoded("#0a0a0a").execute("file.saveACopy", json!({"path": path})).unwrap();
    let mut s = session("rgb", "white");
    s.execute("file.placeEmbedded", json!({"path": path})).unwrap();
    s.execute("layer.smartObjects.convertToLayers", json!({})).unwrap();
    assert_shows(&s, 8, 8, DARK, "unpacked");
}

#[test]
fn an_unpacked_smart_object_keeps_the_look_of_its_patterns() {
    let path = temp("pattern.pcraft");
    let mut file = super::pattern_tests::with_overlay(8);
    file.execute("file.saveACopy", json!({"path": path})).unwrap();
    let mut s = session("rgb", "white");
    s.execute("file.placeEmbedded", json!({"path": path})).unwrap();
    s.execute("layer.smartObjects.convertToLayers", json!({})).unwrap();
    assert_shows(&s, 8, 8, BYTES, "unpacked");
}
