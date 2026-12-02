//! Real-input coverage of Library and Develop order and names (Lightroom Classic terms in Library,
//! Local Image's own in the Develop panel); legacy command/widget IDs remain.
use crate::{
    LightcraftApp, Services,
    headless::Headless,
    state::{RightPanel, ViewMode},
};
use egui::{Rect, epaint::Shape};
use serde_json::json;
use std::time::Duration;
const WAIT: Duration = Duration::from_secs(20);
fn demo(width: f32, dark: bool, scale: f32) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    app.ui.settings.gpu = false;
    app.ui.view = ViewMode::Detail;
    app.ui.right = RightPanel::Edit;
    app.ui.histogram = false;
    app.ui.filmstrip = false;
    app.ui.left_panel = false;
    app.ui.right_width = width;
    app.set_host_theme(if dark { Default::default() } else { super::tests_develop_c::light() });
    let mut h = Headless::new(app, [1200.0, 1500.0], scale);
    h.step();
    h.step();
    h
}
fn rect(h: &Headless, id: &str) -> Rect {
    h.app.widgets.iter().rev().find(|(name, _)| name == id).unwrap_or_else(|| panic!("missing {id}")).1
}
fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id":id}), WAIT);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}
fn texts(h: &Headless) -> String {
    fn collect(shape: &Shape, output: &mut String) {
        match shape {
            Shape::Text(text) => {
                output.push_str(text.galley.text());
                output.push('\n');
            }
            Shape::Vec(children) => {
                for shape in children {
                    collect(shape, output);
                }
            }
            _ => {}
        }
    }
    let mut output = String::new();
    for shape in h.view.shapes() {
        collect(&shape.shape, &mut output);
    }
    output
}
#[test]
fn lrc_basic_white_balance_precedes_tone_and_optional_negative_follows_optics() {
    for dark in [true, false] {
        for width in [250.0, 400.0] {
            for scale in [1.0, 1.5] {
                let mut h = demo(width, dark, scale);
                assert!(texts(&h).contains("Basic"));
                assert!(rect(&h, "slider:wb.tempRel").bottom() < rect(&h, "slider:light.exposure").top());
                assert!(rect(&h, "slider:wb.tintRel").bottom() < rect(&h, "slider:light.exposure").top());
                assert!(!h.app.widgets.iter().any(|(id, _)| id == "section:negative"));
                click(&mut h, "icon:wbPicker");
                assert_eq!(h.app.ui.tool, "wbPicker");
                click(&mut h, "icon:wbPicker");
                assert!(h.app.ui.tool.is_empty());
                let before = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().wb.temp;
                let r = h.request("ui.dragWidget", json!({"id":"slider:wb.tempRel","dx":25.0,"dy":0.0,"steps":4}), WAIT);
                assert_eq!(r["ok"], true, "{r}");
                h.step();
                assert_ne!(h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().wb.temp, before);
                click(&mut h, "section:light");
                assert!(!h.app.widgets.iter().any(|(id, _)| id == "icon:wbPicker"));
                click(&mut h, "button:addTool");
                click(&mut h, "button:addNegative");
                assert!(h.app.ui.negative_tool_visible);
                assert!(rect(&h, "section:negative").top() > rect(&h, "section:optics").bottom());
                assert!(
                    !h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().negative.enabled,
                    "revealing a tool does not change settings"
                );
                click(&mut h, "negative:enabled");
                assert!(h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().negative.enabled);
                h.app.ui.negative_tool_visible = false;
                h.step();
                assert!(h.app.widgets.iter().any(|(id, _)| id == "section:negative"), "saved conversion always appears");
                let old: crate::UiState = serde_json::from_value(json!({"openSections":["light","color"]})).unwrap();
                assert!(!old.negative_tool_visible);
            }
        }
    }
}
#[test]
fn lrc_catalog_collections_and_loupe_keep_legacy_navigation_ids() {
    let mut h = demo(400.0, true, 1.0);
    h.app.ui.view = ViewMode::PhotoGrid;
    h.app.ui.right = RightPanel::None;
    h.app.ui.left_panel = true;
    h.step();
    h.step();
    let text = texts(&h);
    assert!(text.contains("Catalog"));
    assert!(text.contains("Collections"));
    assert!(!text.contains("My Photos"));
    assert!(!text.contains("Albums"));
    click(&mut h, "sidebarSection:albums");
    assert!(h.app.ui.sidebar_section_collapsed("albums"));
    click(&mut h, "sidebarSection:albums");
    assert!(!h.app.ui.sidebar_section_collapsed("albums"));
    click(&mut h, "icon:detail");
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    assert_eq!(crate::menus::ui_commands().find(|(id, _, _, _)| *id == "view.detail").unwrap().1, "Loupe");
    assert!(crate::menus::menu_entries(&h.app).iter().all(|entry| !entry.label.contains("Album")));
    assert_eq!(crate::icons::svg(crate::icons::Icon::Collection), include_bytes!("../../../assets/icons/images.svg").as_slice());
}

#[test]
fn empty_compare_hint_names_the_bound_compare_key() {
    let mut session = lightcraft_engine::Session::with_demo();
    session.execute("library.filter", &json!({"text": "matches no photo"})).unwrap();
    let mut app = LightcraftApp::new(session, Services::default());
    app.ui.settings.gpu = false;
    app.ui.view = ViewMode::Compare;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    h.step();
    let key = crate::shortcuts::shortcut_label("view.compare").expect("Compare has a shortcut");
    let text = texts(&h);
    assert!(text.contains("Nothing to compare"), "{text}");
    assert!(text.contains(&format!("View → Compare ({key})")), "{text}");
}

/// [`demo`] with the active photo made a DNG raw, so the raw-only rows and sections show, and
/// the Edit panel tall enough to paint every open section.
fn raw_demo(open: &[&str]) -> Headless {
    let mut h = demo(400.0, true, 1.0);
    let id = h.app.session.active().unwrap();
    let mut p = (**h.app.session.catalog.photo(id).unwrap()).clone();
    p.kind = lightcraft_catalog::MediaKind::Raw;
    p.format = "DNG".into();
    h.app.session.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id }).unwrap();
    h.app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    h.app.ui.open_sections = open.iter().map(|s| s.to_string()).collect();
    h.size = egui::vec2(1200.0, 6000.0);
    h.step();
    h.step();
    h
}

#[test]
fn edit_panel_opens_with_rendering_and_ends_with_one_calibration() {
    let sections = ["light", "color", "effects", "detail", "toneEq", "raw", "optics", "calibration"];
    let h = raw_demo(&sections);
    let mut headers: Vec<(f32, &str)> =
        h.app.widgets.iter().filter_map(|(id, r)| id.strip_prefix("section:").map(|s| (r.top(), s))).collect();
    headers.sort_by(|a, b| a.0.total_cmp(&b.0));
    let order: Vec<&str> = headers.iter().map(|(_, s)| *s).collect();
    assert_eq!(order, [["rendering"].as_slice(), &sections].concat());
    for row in ["combo:cameraProfile", "combo:developLook", "button:rawHighlights-opposed", "dropdown:profile"] {
        let r = rect(&h, row);
        assert!(r.top() < rect(&h, "section:light").top(), "{row} sits in the Rendering block");
    }
    let rows: Vec<String> =
        texts(&h).lines().filter(|l| l.split(|c: char| !c.is_alphanumeric()).any(|w| w == "Profile")).map(str::to_string).collect();
    assert_eq!(rows.len(), 1, "one row says Profile: {rows:?}");
}

/// One part switched off shows the header's switch as off (its eye always drawn); one click
/// turns both parts on in one undo step.
#[test]
fn calibration_switch_covers_adaptation_and_primaries() {
    let mut h = raw_demo(&["calibration"]);
    let settings = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap();
    let off = json!({"command":"develop.sectionEnabled","params":{"section":"colorCal","enabled":false}});
    assert_eq!(h.request("engine.execute", off, WAIT)["ok"], true);
    h.step();
    click(&mut h, "sectionEye:calibration");
    assert!(settings(&h).section_enabled("colorCal") && settings(&h).section_enabled("calibration"));
    assert_eq!(h.request("engine.execute", json!({"command":"edit.undo","params":{}}), WAIT)["ok"], true);
    h.step();
    assert!(!settings(&h).section_enabled("colorCal") && settings(&h).section_enabled("calibration"), "one undo step");
}

#[test]
fn demosaic_menu_keeps_older_methods_behind_more() {
    let mut h = raw_demo(&["raw"]);
    let shown = |h: &Headless, key: &str| h.app.widgets.iter().any(|(id, _)| *id == format!("button:rawDemosaic-{key}"));
    assert!(shown(&h, "rcd") && !shown(&h, "ppg") && !shown(&h, "bilinear"));
    click(&mut h, "button:rawDemosaicMore");
    assert!(shown(&h, "ppg") && shown(&h, "ahd"));
    click(&mut h, "button:rawDemosaic-ppg");
    click(&mut h, "button:rawDemosaicMore");
    assert!(shown(&h, "ppg"), "the selected method stays listed");
    assert!(!shown(&h, "ahd"));
}
