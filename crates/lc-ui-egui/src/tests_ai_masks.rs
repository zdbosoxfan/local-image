//! Headless tests of masks that need a model: the download offered when it is missing.

use serde_json::json;

use crate::tests_masking::{SETTLE, T, detail, develop};

/// Object without SAM 2.1: the download is offered (never started without a yes), the dialog
/// says why it can't start when no model folder is set, nothing freezes and no empty mask is left
/// behind.
#[test]
fn ai_masks_without_the_model_offer_the_download() {
    use crate::state::Dialog;
    let mut h = detail("panel.masking");
    let model = li_seg::Group::Objects.official().id;
    h.app.session.quick_seg_dir = None;
    let t = std::time::Instant::now();
    crate::tests_masking::add_shape(&mut h, "object");
    assert!(develop(&h).masks[0].components.is_empty());
    assert_eq!(
        h.app.ui.dialog,
        Some(Dialog::ModelDownload { model: model.into(), then: Some(("object".into(), "add".into())), part: None, error: None })
    );
    assert_eq!(h.app.model_status(model)["download"], serde_json::Value::Null, "nothing downloads without a yes");
    // no model folder: no Download button (only Close), and an agent confirming anyway gets the
    // reason; the dialog stays
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], false, "{r}");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap_or_default().contains("no model folder"), "{r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ModelDownload { .. })), "stays open");
    // (a frame with the message laid out, so the buttons are where they are drawn)
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.dialog, None);
    // a click command from an agent gets the not-installed error at once, and the app offers the model
    let dir = std::env::temp_dir().join(format!("lc-ui-no-sam2-{}", std::process::id()));
    h.app.session.quick_seg_dir = Some(dir);
    let e = h.app.run("mask.add", json!({"kind": "object", "points": [[0.5, 0.5]]})).unwrap_err();
    assert!(e.starts_with(lightcraft_engine::segment::NOT_INSTALLED), "{e}");
    assert_eq!(develop(&h).masks.len(), 1, "the refused Object added no mask");
    assert!(t.elapsed() < SETTLE, "{:?}", t.elapsed());
}

/// The Masking panel on a photo whose AI shapes the test masker makes, with an empty model
/// folder of its own.
fn masked(name: &str) -> (crate::headless::Headless, std::path::PathBuf) {
    let services = crate::Services { png: None, ..Default::default() };
    let app = crate::LightcraftApp::new(lightcraft_engine::Session::with_test_masker(), services);
    let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
    for (method, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.masking"}))] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    let dir = std::env::temp_dir().join(format!("lc-ui-ai-masks-{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("segmentation")).unwrap();
    h.app.session.quick_seg_dir = Some(dir.clone());
    // (the photo is rendered before a model can run on it)
    assert!(h.settle(SETTLE));
    (h, dir)
}

/// A missing model's size is written as On-device Tools writes it: the People model is "1.0 GB".
#[test]
fn a_missing_model_s_size_is_written_as_on_device_tools_writes_it() {
    let (mut h, dir) = masked("model-size");
    // (the test masker answers every model: without it nothing is installed)
    h.app.session.test_masker = None;
    let tip = crate::panels::ai_status::model_tip(&h.app, "people").unwrap_or_default();
    assert!(tip.contains("(1.0 GB, "), "{tip}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The download of `spec` finished: its file is in the folder.
fn install(dir: &std::path::Path, spec: &li_seg::ModelSpec) {
    std::fs::write(li_seg::model_path(dir, spec), b"model").unwrap();
}

fn has_widget(h: &crate::headless::Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// Every model a mask kind needs or is better with is one of the masking functions Settings
/// downloads together.
#[test]
fn every_mask_model_is_a_masking_function() {
    for kind in lightcraft_develop::KINDS {
        for key in kind.models.required.iter().chain(kind.models.optional) {
            assert!(li_seg::Group::MASKING.iter().any(|g| g.key() == *key), "{}: {key}", kind.id);
        }
    }
}

/// A shape whose model is missing opens the dialog for that model instead; once the download
/// finished, Continue makes the shape, the status line says what was found, where and how fast,
/// and it clears after 2 s.
#[test]
fn ai_masks_continue_after_the_download_and_say_what_they_found() {
    use crate::state::Dialog;
    let (mut h, dir) = masked("continue");
    // (the test masker answers every model: without it nothing is installed)
    let masker = h.app.session.test_masker.take();
    assert!(h.app.model_gate("subject", Some("new")));
    let Some(Dialog::ModelDownload { model, then, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    let spec = li_seg::spec(&model).unwrap();
    assert_eq!((spec.group, then), (Some(li_seg::Group::Subject), Some(("subject".into(), "new".into()))));
    assert!(develop(&h).masks.is_empty());
    let tip = crate::panels::ai_status::model_tip(&h.app, "subject").unwrap();
    assert!(tip.starts_with("Needs the Subject model ("), "{tip}");
    h.app.session.test_masker = masker;
    install(&dir, spec);
    h.step();
    assert!(has_widget(&h, "button:dialogOk"), "Continue");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.dialog, None);
    assert!(
        h.step_until(SETTLE, |h| develop(h).masks.first().is_some_and(|m| lightcraft_engine::quickseg::is_model_mask(&m.components[0].shape))),
        "the subject lands"
    );
    h.step();
    let note = h.app.ai_status.note.clone().unwrap().0;
    assert!(note.starts_with("Subject found on test in "), "{note}");
    assert!(has_widget(&h, "maskStatus"));
    for _ in 0..140 {
        h.step();
    }
    assert!(!has_widget(&h, "maskStatus"), "it clears after 2 s");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Landscape without its model opens the Sky model's download; once it finished, Continue runs
/// the find and the Add Shape menu opens with what it found.
#[test]
fn continue_after_the_download_finds_the_landscape() {
    use crate::state::Dialog;
    let (mut h, dir) = masked("landscape");
    let masker = h.app.session.test_masker.take();
    crate::tests_masking::add_shape(&mut h, "landscape");
    let Some(Dialog::ModelDownload { model, then, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((model.as_str(), then), (li_seg::Group::Sky.official().id, Some(("landscape".into(), "add".into()))));
    h.app.session.test_masker = masker;
    install(&dir, li_seg::Group::Sky.official());
    h.step();
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| has_widget(h, "maskLandscape:foliage")), "the find's offers open");
    assert!(develop(&h).masks[0].components.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Whether the chosen mask holds a People part of `phrase` that selects something (`made`) or
/// nothing yet.
fn people_part(h: &crate::headless::Headless, phrase: &str, made: bool) -> bool {
    use lightcraft_develop::{MaskShape, SegMask};
    develop(h)
        .masks
        .iter()
        .flat_map(|m| &m.components)
        .any(|c| matches!(&c.shape, MaskShape::People { parts, seg: Some(seg), .. } if parts == &[phrase] && (*seg != SegMask::nothing()) == made))
}

fn choose_people_part(h: &mut crate::headless::Headless, phrase: &str) {
    crate::tests_masking::add_shape(h, "people");
    let r = h.request("ui.clickWidget", json!({"id": format!("maskPeople:{phrase}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// People without its model keeps the part chosen with the download, and Continue (once the model
/// is there) finds the person for that part and makes it.
#[test]
fn continue_after_the_download_makes_the_people_part_chosen() {
    use crate::state::Dialog;
    let (mut h, dir) = masked("people-continue");
    let masker = h.app.session.test_masker.take();
    choose_people_part(&mut h, "hair");
    let Some(Dialog::ModelDownload { then, part, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((then, part.as_deref()), (Some(("people".into(), "add".into())), Some("hair")));
    h.app.session.test_masker = masker;
    // (what Continue runs once the model is installed: SAM 3's files are too large to fake here)
    h.app.ui.dialog = None;
    h.app.make_held_shape("people", "add", Some("hair")).unwrap();
    assert!(h.step_until(SETTLE, |h| people_part(h, "hair", true)), "the part is made");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Not Now on People's download adds the part chosen, selecting nothing; once the model is there
/// the part is made.
#[test]
fn not_now_adds_the_people_part_and_the_model_makes_it_later() {
    let (mut h, dir) = masked("people-not-now");
    let masker = h.app.session.test_masker.take();
    choose_people_part(&mut h, "hair");
    // (a frame with the dialog laid out, so its buttons are where they are drawn)
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(people_part(&h, "hair", false), "{:?}", develop(&h).masks);
    // (the test masker answers for the model again, and the end of a download makes what waited)
    h.app.session.test_masker = masker;
    let ctx = h.view.ctx.clone();
    h.app.make_declined_masks(&ctx);
    assert!(h.step_until(SETTLE, |h| people_part(h, "hair", true)), "made once the model is there");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A custom model the user picked for a function counts as its model: no download is offered.
#[test]
fn a_custom_model_counts_as_installed() {
    let (mut h, dir) = masked("custom");
    h.app.session.test_masker = None;
    let custom = li_seg::custom_dir(&dir);
    std::fs::create_dir_all(&custom).unwrap();
    std::fs::write(custom.join("mine.onnx"), b"model").unwrap();
    std::fs::write(custom.join("custom.txt"), "subject\tmine.onnx\tMine\t320\timagenet\t1\t0\n").unwrap();
    assert!(li_seg::custom(&dir, li_seg::Group::Subject).is_some(), "the custom model is set");
    assert!(!h.app.model_gate("subject", Some("new")));
    assert_eq!(h.app.ui.dialog, None);
    assert!(h.app.model_gate("depth", Some("new")), "another function still needs its model");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A model that would take minutes on this CPU: Continue after the download refuses with the
/// estimate's reason, adds nothing and leaves the dialog open with it.
#[test]
fn continue_refuses_a_model_too_slow_for_this_cpu() {
    use crate::state::Dialog;
    let (mut h, dir) = masked("slow");
    h.app.session.test_masker.as_mut().unwrap().slow_cpu = true;
    let spec = li_seg::Group::Depth.official();
    install(&dir, spec);
    h.app.offer_model_download(spec.id, Some(("depth", "new")));
    h.step();
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap_or_default().contains("Too slow"), "{r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ModelDownload { .. })), "stays open");
    assert!(develop(&h).masks.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

/// Not Now (or Esc) still adds a shape made at once (it selects nothing without its model) and
/// says where the model is.
#[test]
fn not_now_adds_the_shape_and_says_where_the_model_is() {
    let (mut h, dir) = masked("not-now");
    h.app.session.test_masker = None;
    h.app.offer_model_download(li_seg::Group::Depth.official().id, Some(("depth", "new")));
    h.step();
    assert!(has_widget(&h, "button:dialogCancel"), "Not Now");
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.dialog, None);
    assert_eq!(develop(&h).masks.len(), 1);
    let note = h.app.ai_status.note.clone().unwrap().0;
    assert!(note.starts_with("Without the Depth Range model this component masks nothing."), "{note}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Not Now from the Edit panel's layer bar, where no status line shows: a toast says where the
/// model is.
#[test]
fn not_now_from_the_layer_bar_says_where_the_model_is_in_a_toast() {
    let (mut h, dir) = masked("not-now-edit");
    h.app.session.test_masker = None;
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.step();
    click(&mut h, "button:layerNew");
    click(&mut h, "maskNew:depth");
    assert!(h.app.ui.dialog.is_some());
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let toast = h.app.ui.toast.clone().map(|(text, _)| text).unwrap_or_default();
    assert!(toast.starts_with("Without the Depth Range model this component masks nothing."), "{toast}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The model dialog names each model's licence and links to its terms, the optional one's too.
#[test]
fn the_model_dialog_links_each_licence() {
    let (mut h, dir) = masked("licence");
    let (sky, objects) = (li_seg::Group::Sky.official(), li_seg::Group::Objects.official());
    h.app.offer_model_download(sky.id, Some(("sky", "new")));
    h.step();
    h.step();
    for spec in [sky, objects] {
        assert!(has_widget(&h, &format!("link:modelLicence:{}", spec.id)), "{}", spec.id);
        assert!(spec.page().is_some_and(|page| spec.url.starts_with(&page)), "{}", spec.id);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Add Shape with the model missing opens its download; Not Now adds the shape selecting nothing,
/// not the classical estimate.
#[test]
fn a_declined_model_leaves_a_shape_that_masks_nothing() {
    use crate::state::Dialog;
    let (mut h, dir) = masked("declined");
    h.app.session.test_masker = None;
    crate::tests_masking::add_shape(&mut h, "subject");
    let Some(Dialog::ModelDownload { then, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!(then, Some(("subject".into(), "add".into())));
    assert!(develop(&h).masks[0].components.is_empty());
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let shape = develop(&h).masks[0].components[0].shape.clone();
    assert_eq!(shape, lightcraft_develop::MaskShape::Subject { seg: Some(lightcraft_develop::SegMask::nothing()) });
    std::fs::remove_dir_all(dir).unwrap();
}

/// A failed run is said once, retried quietly after each change to the photo's settings, and
/// after three retries its row offers one.
#[test]
fn a_failed_shape_is_retried_three_times_then_marked() {
    let (mut h, dir) = masked("retries");
    let fail = h.app.session.test_masker.as_ref().unwrap().fail.clone();
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    h.app.run("mask.add", json!({"kind": "subject"})).unwrap();
    let mask = develop(&h).masks[0].id;
    assert!(h.step_until(SETTLE, |h| tried(h, mask, 0) == Some((0, false))), "the first failure");
    let note = h.app.ai_status.note.clone().unwrap().0;
    assert!(note.starts_with("Mask: "), "{note}");
    for retry in 1..=crate::mask_ui::MASK_TRIES {
        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        h.app.session.execute("develop.set", &json!({"control": "light.exposure", "value": f64::from(retry) / 10.0})).unwrap();
        assert!(h.step_until(SETTLE, |h| tried(h, mask, 0).map(|t| t.0) == Some(retry)), "retry {retry}");
        assert!(h.step_until(SETTLE, |h| !h.app.session.enhance.busy()), "retry {retry} ends");
        h.step();
    }
    assert_eq!(tried(&h, mask, 0).map(|t| t.1), Some(true));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The failed run kept for component `comp` of mask `mask` on the active photo: its retries, and
/// whether its row offers one.
fn tried(h: &crate::headless::Headless, mask: u32, comp: usize) -> Option<(u8, bool)> {
    let shape = develop(h).masks.iter().find(|m| m.id == mask)?.components.get(comp)?.shape.clone();
    h.app.ui.mask.tried(h.app.session.active()?, mask, &shape).map(|t| (t.tries, t.failed))
}

fn click(h: &mut crate::headless::Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

/// Landscape from the Edit panel's "+" without its model, downloaded, then Continue: the find
/// runs with the model there.
fn continue_landscape_from_the_layer_bar(h: &mut crate::headless::Headless, dir: &std::path::Path) {
    use crate::state::{Dialog, RightPanel};
    h.app.ui.right = RightPanel::Edit;
    h.step();
    let masker = h.app.session.test_masker.take();
    click(h, "button:layerNew");
    click(h, "maskNew:landscape");
    let Some(Dialog::ModelDownload { then, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!(then, Some(("landscape".into(), "new".into())));
    h.app.session.test_masker = masker;
    install(dir, li_seg::Group::Sky.official());
    h.step();
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
}

/// Continue on Landscape's download asked for from the Edit panel's "+" opens the Masking panel on
/// a new mask, with the offers open in its Add Shape menu; the class chosen is its first shape.
#[test]
fn continue_from_the_layer_bar_offers_landscape_in_the_masking_panel() {
    let (mut h, dir) = masked("landscape-edit");
    continue_landscape_from_the_layer_bar(&mut h, &dir);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Masking);
    assert!(h.step_until(SETTLE, |h| has_widget(h, "maskLandscape:foliage")), "the offers open");
    let masks = develop(&h).masks;
    assert_eq!(masks.len(), 1, "New Mask's mask");
    assert_eq!(h.app.session.active_mask, Some(masks[0].id), "chosen");
    assert!(has_widget(&h, "maskLandscape:building") && has_widget(&h, "maskLandscape:sky"));
    // (the submenu's first frame only sizes it)
    h.step();
    click(&mut h, "maskLandscape:foliage");
    assert!(h.settle(SETTLE));
    let masks = develop(&h).masks;
    assert_eq!(masks.len(), 1, "no other mask");
    assert!(
        matches!(&masks[0].components[..], [c] if matches!(&c.shape, lightcraft_develop::MaskShape::Landscape { class, .. } if class == "foliage"))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// The offers Continue opened on a new mask, closed with nothing chosen, take the mask back and
/// leave History as it was.
#[test]
fn landscape_offers_closed_unchosen_take_their_new_mask_back() {
    let (mut h, dir) = masked("landscape-closed");
    let undo = h.app.session.undo.len();
    continue_landscape_from_the_layer_bar(&mut h, &dir);
    assert!(h.step_until(SETTLE, |h| has_widget(h, "maskLandscape:foliage")), "the offers open");
    assert_eq!(develop(&h).masks.len(), 1);
    egui::Popup::close_all(&h.view.ctx.clone());
    assert!(h.step_until(SETTLE, |h| h.app.ui.mask.landscape.is_none()), "the find is let go");
    assert!(develop(&h).masks.is_empty(), "the mask is taken back");
    assert_eq!(h.app.session.undo.len(), undo, "History is as it was");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A switch to another photo while the offers Continue opened on a new mask still show takes the
/// mask and its History step back on the photo it was made on.
#[test]
fn landscape_offers_left_for_another_photo_take_their_new_mask_back() {
    let (mut h, dir) = masked("landscape-switch");
    let undo = h.app.session.undo.len();
    let a = h.app.session.active().unwrap();
    continue_landscape_from_the_layer_bar(&mut h, &dir);
    assert!(h.step_until(SETTLE, |h| has_widget(h, "maskLandscape:foliage")), "the offers open");
    let b = h.app.session.catalog.photos().map(|p| p.id).find(|&p| p != a).unwrap();
    h.app.run("library.select", json!({"ids": [b.0]})).unwrap();
    assert!(h.step_until(SETTLE, |h| h.app.ui.mask.landscape.is_none()), "the find is let go");
    assert!(h.app.session.develop_of(a).unwrap_or_default().masks.is_empty(), "the mask is taken back");
    assert_eq!(h.app.session.undo.len(), undo, "History is as it was");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Continue's find for a new mask that finds nothing makes no mask, and the Masking panel's status
/// line says so.
#[test]
fn landscape_continue_finding_nothing_makes_no_mask() {
    let (mut h, dir) = masked("landscape-nothing");
    if let Some(m) = h.app.session.test_masker.as_mut() {
        (m.no_landscape, m.no_sky) = (true, true);
    }
    continue_landscape_from_the_layer_bar(&mut h, &dir);
    assert!(h.step_until(SETTLE, |h| h.app.ui.mask.landscape.is_none()), "the find ends");
    assert!(develop(&h).masks.is_empty());
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Masking);
    let note = h.app.ai_status.note.clone().map(|(text, _)| text).unwrap_or_default();
    assert_eq!(note, "No water, foliage, mountain, building or sky found in this photo.");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Continue on Landscape's download in the Masking panel offers what it found in the Add Shape
/// menu, and the class chosen goes where Landscape was asked for: a new mask, or the chosen mask
/// by the op asked.
#[test]
fn continue_puts_the_landscape_class_where_it_was_asked_for() {
    let (mut h, dir) = masked("landscape-to");
    h.app.run("mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1})).unwrap();
    let first = develop(&h).masks[0].id;
    h.step();
    h.app.make_held_shape("landscape", "new", None).unwrap();
    assert!(h.step_until(SETTLE, |h| has_widget(h, "maskLandscape:foliage")), "the offers open");
    // (the submenu's first frame only sizes it)
    h.step();
    click(&mut h, "maskLandscape:foliage");
    assert!(h.settle(SETTLE));
    assert_eq!(develop(&h).masks.len(), 2, "a new mask");
    h.app.run("mask.select", json!({"id": first})).unwrap();
    h.step();
    h.app.make_held_shape("landscape", "subtract", None).unwrap();
    assert!(h.step_until(SETTLE, |h| has_widget(h, "maskLandscape:foliage")), "the offers open again");
    h.step();
    click(&mut h, "maskLandscape:foliage");
    assert!(h.settle(SETTLE));
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.len(), 2, "{comps:?}");
    assert_eq!(comps[1].op, lightcraft_develop::MaskOp::Subtract);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Not Now on Landscape's download adds nothing (no class was chosen) and says where the model
/// is, as for every other shape.
#[test]
fn not_now_on_landscape_says_where_the_model_is() {
    let (mut h, dir) = masked("landscape-not-now");
    h.app.session.test_masker = None;
    h.app.offer_model_download(li_seg::Group::Sky.official().id, Some(("landscape", "new")));
    h.step();
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.dialog, None);
    assert!(develop(&h).masks.is_empty());
    let note = h.app.ai_status.note.clone().map(|(text, _)| text).unwrap_or_default();
    assert_eq!(note, "Without the Landscape model nothing was added. Preferences › AI › On-device Tools downloads it.");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A Masks run on the active photo, making `shapes`, held until the sender is dropped.
fn held_run(h: &mut crate::headless::Headless, shapes: Vec<(u32, usize)>) -> std::sync::mpsc::Sender<()> {
    use lightcraft_engine::enhance::{JobKind, Outcome, Target};
    let photo = h.app.session.active().unwrap();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let work = Box::new(move |_: &_| {
        let _released = wait.recv();
        Ok(Outcome::Masks(Vec::new()))
    });
    h.app.session.enhance.spawn_target(photo, JobKind::Masks, "a run", false, work, Target::Shapes(shapes));
    go
}

/// Only the shape whose run is in flight is named: not a shape that waits for its own run with its
/// model there, nor the photo's first shape.
#[test]
fn only_the_shape_whose_run_is_in_flight_is_named() {
    let (mut h, dir) = masked("finding-running");
    let masker = h.app.session.test_masker.take();
    let nothing = lightcraft_develop::SegMask::nothing();
    h.app.run("mask.add", json!({"kind": "subject", "seg": nothing})).unwrap();
    h.app.run("mask.add", json!({"kind": "sky", "seg": nothing})).unwrap();
    h.app.session.test_masker = masker;
    let line = |h: &crate::headless::Headless| crate::panels::ai_status::line(&h.app, 0.0).map(|(text, _)| text);
    let other = held_run(&mut h, Vec::new());
    assert_eq!(line(&h).as_deref(), Some("Finding the mask…"), "a run that names no shape");
    let sky = develop(&h).masks[1].id;
    let sky = held_run(&mut h, vec![(sky, 0)]);
    assert_eq!(line(&h).as_deref(), Some("Finding the sky…"));
    drop((other, sky));
    assert!(h.step_until(SETTLE, |h| !h.app.session.enhance.busy()));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A shape added without its model is not named as being found while its model is missing, even
/// with another run under way; once the model is there its own run names it.
#[test]
fn a_declined_shape_is_named_as_being_found_once_its_model_is_there() {
    use lightcraft_engine::enhance::{JobKind, Outcome};
    let (mut h, dir) = masked("declined-status");
    let masker = h.app.session.test_masker.take();
    h.app.run("mask.add", json!({"kind": "subject", "seg": lightcraft_develop::SegMask::nothing()})).unwrap();
    let photo = h.app.session.active().unwrap();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    h.app.session.enhance.spawn(
        photo,
        JobKind::Masks,
        "a run",
        false,
        Box::new(move |_| {
            let _released = wait.recv();
            Ok(Outcome::Masks(Vec::new()))
        }),
    );
    let line = |h: &crate::headless::Headless| crate::panels::ai_status::line(&h.app, 0.0).map(|(text, _)| text);
    assert_eq!(line(&h).as_deref(), Some("Finding the mask…"));
    // the stand-in ends first, so only the declined shape's own run can name it
    drop(go);
    assert!(h.step_until(SETTLE, |h| !h.app.session.enhance.busy()));
    // (the end of a download makes what waited, in the background)
    h.app.session.test_masker = masker;
    let ctx = h.view.ctx.clone();
    h.app.make_declined_masks(&ctx);
    assert_eq!(line(&h).as_deref(), Some("Finding the subject…"));
    assert!(h.step_until(SETTLE, |h| !h.app.session.enhance.busy()));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The status line names the shape being found in the UI language: in lower case inside the
/// sentence, but German nouns keep their capital.
#[test]
fn the_shape_being_found_is_named_in_the_ui_language() {
    use li_i18n::Lang;
    let (mut h, dir) = masked("finding-language");
    h.app.run("mask.add", json!({"kind": "subject", "seg": lightcraft_develop::SegMask::nothing()})).unwrap();
    let subject = develop(&h).masks[0].id;
    let go = held_run(&mut h, vec![(subject, 0)]);
    for (language, name) in [(Lang::Es, "sujeto"), (Lang::De, "Motiv")] {
        assert_eq!(li_i18n::library::tr(language, "Subject").to_lowercase(), name.to_lowercase(), "{language:?}");
        let line = li_i18n::with_language(language, || crate::panels::ai_status::line(&h.app, 0.0).map(|(text, _)| text)).unwrap_or_default();
        assert!(line.contains(name), "{language:?}: {line}");
    }
    drop(go);
    assert!(h.step_until(SETTLE, |h| !h.app.session.enhance.busy()));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A shape added without its model whose run is refused once the model is there says so once, and
/// its row offers a retry.
#[test]
fn a_declined_shape_refused_once_its_model_is_there_offers_a_retry() {
    let (mut h, dir) = masked("declined-refused");
    let masker = h.app.session.test_masker.take();
    h.app.run("mask.add", json!({"kind": "subject", "seg": lightcraft_develop::SegMask::nothing()})).unwrap();
    h.app.session.test_masker = masker;
    // (made at once, so the failure refuses the retry)
    h.app.session.segmenter.background = false;
    h.app.session.test_masker.as_ref().unwrap().fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let mask = develop(&h).masks[0].id;
    h.app.session.execute("develop.set", &json!({"control": "light.exposure", "value": 0.1})).unwrap();
    assert!(h.step_until(T, |h| tried(h, mask, 0).is_some_and(|t| t.1)), "its row offers a retry");
    let note = h.app.ai_status.note.clone().map(|(text, _)| text).unwrap_or_default();
    assert!(note.starts_with("Mask: "), "{note}");
    std::fs::remove_dir_all(dir).unwrap();
}
