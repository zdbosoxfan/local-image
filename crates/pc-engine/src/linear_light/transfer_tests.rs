//! Layers, files and channels that move between a document of linear light and an encoded one.
use super::painting_tests::{BYTES, PICKED, assert_shows, session, shown};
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

#[test]
fn a_file_of_any_mode_placed_into_linear_light_keeps_its_look() {
    for (mode, params) in [
        ("cmyk", json!({})),
        ("lab", json!({})),
        ("indexedColor", json!({})),
        ("duotone", json!({"type": "duotone", "inks": [{"name": "Ink", "color": "#203080"}, {"name": "Second", "color": "#c08020"}]})),
    ] {
        let path = temp(&format!("{mode}.psd"));
        let mut file = encoded(PICKED);
        if mode == "duotone" {
            file.execute("image.mode.grayscale", json!({})).unwrap();
        }
        file.execute(&format!("image.mode.{mode}"), params).unwrap();
        file.execute("file.saveACopy", json!({"path": path})).unwrap();
        let mut s = session("rgb", "white");
        s.execute("file.placeEmbedded", json!({"path": path})).unwrap();
        let (want, got) = (shown(&file, 16, 16), shown(&s, 16, 16));
        assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2), "{mode}: {got:?}, the file shows {want:?}");
    }
}

#[test]
fn split_channels_look_as_bright_as_the_channels_and_merge_back() {
    let mut s = session("rgb", PICKED);
    s.execute("channel.new", json!({"name": "Half", "fill": "white"})).unwrap();
    let made = s.execute("channel.split", json!({})).unwrap()["documents"].clone();
    let made: Vec<u64> = serde_json::from_value(made).unwrap();
    let mut plain = encoded(PICKED);
    plain.execute("channel.split", json!({})).unwrap();
    for (i, index) in made[..3].iter().enumerate() {
        s.execute("document.activate", json!({"document": index})).unwrap();
        plain.execute("document.activate", json!({"document": i})).unwrap();
        let (got, want) = (s.execute("document.pixel", json!({"x": 4, "y": 4})).unwrap(), plain.execute("document.pixel", json!({"x": 4, "y": 4})).unwrap());
        let level = |v: &Value| v[0].as_f64().unwrap();
        assert!((level(&got) - level(&want)).abs() < 2.0 / 255.0, "channel {i}: {got} {want}");
    }
    assert!(!holds_linear_light(&s.documents()[made[3] as usize].doc), "an alpha channel holds coverage");
    s.execute("channel.merge", json!({"documents": made[..3]})).unwrap();
    assert_shows(&s, 8, 8, BYTES, "merged");
}

#[test]
fn a_colour_channel_duplicated_to_a_new_document_keeps_the_linear_tag() {
    let mut s = session("rgb", PICKED);
    s.execute("channel.duplicate", json!({"channel": "red", "document": "new"})).unwrap();
    assert!(holds_linear_light(&s.active().unwrap().doc));
}

/// Two documents of one flat colour, the source at `from` bits and the active one at `to`.
fn pair(from: u32, to: u32) -> Session {
    let mut s = encoded(PICKED);
    if from == 32 {
        s.execute("image.mode.bits32", json!({})).unwrap();
    }
    s.execute("file.new", json!({"width": 32, "height": 32, "background": "#4060a0"})).unwrap();
    if to == 32 {
        s.execute("image.mode.bits32", json!({})).unwrap();
    }
    s
}

#[test]
fn applying_the_image_of_another_document_brings_its_colour() {
    for (from, to) in [(8, 32), (32, 8), (32, 32)] {
        let mut s = pair(from, to);
        s.execute("image.applyImage", json!({"source": {"document": 0}, "blending": "normal"})).unwrap();
        assert_shows(&s, 8, 8, BYTES, &format!("from {from} to {to} bits"));
    }
}

/// Runs `commands` on a white picture that also has an alpha channel of 128, at 8 bits and in linear
/// light, and asserts that both then show `want`.
fn both_show(want: [u8; 3], what: &str, commands: &[(&str, Value)]) {
    for mut s in [encoded("white"), session("rgb", "white")] {
        s.execute("channel.new", json!({"fill": "white"})).unwrap();
        s.execute("edit.fill", json!({"color": "#808080", "target": {"channel": 0}})).unwrap();
        s.execute("channel.target", json!({"channel": "composite"})).unwrap();
        for (command, params) in commands {
            s.execute(command, params.clone()).unwrap();
        }
        let linear = holds_linear_light(&s.active().unwrap().doc);
        assert_shows(&s, 8, 8, want, &format!("{what}, linear light {linear}"));
    }
}

#[test]
fn coverage_applied_to_colours_shows_its_own_grey() {
    let run = |command: &'static str| (command, json!({}));
    let apply = |source: Value| ("image.applyImage", json!({"source": source, "blending": "normal", "target": "pixels"}));
    let load = || ("select.loadSelection", json!({"channel": 0}));
    both_show([128; 3], "an alpha channel", &[apply(json!({"channel": 0}))]);
    both_show([127; 3], "an inverted alpha channel", &[apply(json!({"channel": 0, "invert": true}))]);
    both_show([128; 3], "the Quick Mask", &[load(), ("select.editInQuickMaskMode", json!({"on": true})), apply(json!({"channel": "quickMask"}))]);
    let mask = [run("layer.new.layer"), load(), run("layer.layerMask.revealSelection"), run("select.deselect"), apply(json!({"channel": "mask"}))];
    both_show([128; 3], "a layer mask", &[mask.as_slice(), &[run("layer.layerMask.delete")]].concat());
    let fill = ("edit.fill", json!({"color": "#000000"}));
    both_show([128; 3], "transparency", &[run("layer.new.layer"), load(), fill, run("select.deselect"), apply(json!({"channel": "transparency"}))]);
}

#[test]
fn a_colour_channel_duplicated_and_applied_shows_its_own_level() {
    for mut s in [encoded(PICKED), session("rgb", PICKED)] {
        s.execute("channel.duplicate", json!({"channel": "red"})).unwrap();
        s.execute("image.applyImage", json!({"source": {"channel": 0}, "blending": "normal"})).unwrap();
        assert_shows(&s, 8, 8, [BYTES[0]; 3], "the round trip");
    }
}

#[test]
fn a_merged_spot_channel_shows_its_ink() {
    for mut s in [encoded("white"), session("rgb", "white")] {
        s.execute("select.all", json!({})).unwrap();
        s.execute("channel.newSpot", json!({"color": PICKED, "solidity": 100})).unwrap();
        s.execute("channel.mergeSpot", json!({})).unwrap();
        assert_shows(&s, 8, 8, BYTES, "solid ink");
    }
}

/// Red of [`PICKED`], as coverage and as an encoded number.
const RED: f32 = 133.0 / 255.0;

#[test]
fn calculations_read_a_colour_channel_alike_from_every_document() {
    for (from, to) in [(8, 32), (32, 8), (32, 32)] {
        let mut s = pair(from, to);
        let source = json!({"document": 0, "channel": "red"});
        s.execute("image.calculations", json!({"source1": source, "source2": source, "blending": "normal"})).unwrap();
        let got = s.active().unwrap().doc.channels.last().unwrap().surface.pixel(4, 4)[0];
        assert!((got - RED).abs() < 2.0 / 255.0, "from {from} to {to} bits: {got}, not {RED}");
    }
}

#[test]
fn a_colour_channel_becomes_the_same_coverage_at_every_depth() {
    let near = |got: f32, what: &str| assert!((got - RED).abs() < 2.0 / 255.0, "{what}: {got}, not {RED}");
    for mut s in [encoded(PICKED), session("rgb", PICKED)] {
        s.execute("channel.duplicate", json!({"channel": "red"})).unwrap();
        near(s.active().unwrap().doc.channels[0].surface.pixel(4, 4)[0], "duplicated");
        s.execute("select.loadSelection", json!({"channel": "red"})).unwrap();
        near(s.active().unwrap().doc.selection.as_ref().unwrap().pixel(4, 4)[0], "loaded as a selection");
        s.execute("select.deselect", json!({})).unwrap();
        let params = json!({"source": {"channel": "red"}, "blending": "normal", "target": {"channel": 0}});
        s.execute("image.applyImage", params).unwrap();
        near(s.active().unwrap().doc.channels[0].surface.pixel(4, 4)[0], "applied to an alpha channel");
    }
}

#[test]
fn matching_the_colour_of_another_document_takes_its_look() {
    for (from, to) in [(8, 32), (32, 8)] {
        let mut s = pair(from, to);
        s.execute("image.adjustments.matchColor", json!({"source": 0})).unwrap();
        let got = shown(&s, 8, 8);
        assert!(got.iter().zip(BYTES).all(|(g, w)| g.abs_diff(w) <= 3), "from {from} to {to} bits: {got:?}, not {BYTES:?}");
    }
}
