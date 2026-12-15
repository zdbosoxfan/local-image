use super::*;
use crate::system::fake::Fake;
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use std::time::Duration;

/// The window on the fixture preview. The package folder stands in for the updater checkout, so
/// it exists; `free_gb` is what the disk probe reports, and with `hold` every command runs until
/// it is cancelled.
fn window(free_gb: u64, hold: bool) -> (Harness<'static, Updater>, Arc<Fake>) {
    window_on(include_str!("../tests/fixtures/preview.json"), free_gb, hold)
}

fn window_on(preview: &str, free_gb: u64, hold: bool) -> (Harness<'static, Updater>, Arc<Fake>) {
    let mut fake = Fake::new("", Some(free_gb << 30));
    fake.hold = hold;
    let fake = Arc::new(fake);
    let preview = report::parse_preview(preview).unwrap();
    let settings = Settings { checkout: env!("CARGO_MANIFEST_DIR").into(), ..Settings::default() };
    let app = Updater::new(settings, PathBuf::from("/repo"), fake.clone(), Some(preview));
    // Fonts take effect on the frame after they are set, so the first frame only styles.
    let mut styled = false;
    let mut harness = Harness::builder().with_size(vec2(1280.0, 820.0)).build_ui_state(
        move |ui, app: &mut Updater| {
            if styled {
                app.show(ui);
            } else {
                style(ui.ctx());
                styled = true;
                ui.ctx().request_repaint();
            }
        },
        app,
    );
    harness.run();
    (harness, fake)
}

fn disabled(harness: &Harness<'_, Updater>, label: &str) -> bool {
    harness.get_by_label(label).accesskit_node().is_disabled()
}

#[test]
fn summary_and_upstream_cards_show_the_owner_labels_and_counts() {
    let (harness, _) = window(500, false);
    for label in ["Updates cleanly: 1", "Patched with our add-ons: 2", "Needs manual review: 1", "Not relevant: 1", "Waiting on another change: 1"] {
        harness.get_by_label(label);
    }
    harness.get_by_label("12 new changes since 2026-11-20");
    harness.get_by_label("Previewed the oldest 6 of them");
    harness.get_by_label("7 new changes");
    harness.get_by_label("manual only");
    harness.get_by_label("Last checked 2026-12-02 07:00 UTC");
    harness.get_by_label("Showing 6 of 6");
}

#[test]
fn clicking_a_part_or_category_filters_the_commit_table() {
    let (mut harness, _) = window(500, false);
    assert!(harness.query_by_label("Rewrite the blend cache").is_some());
    harness.get_by_label("photocraft-engine").click();
    harness.run();
    assert!(harness.query_by_label("Rewrite the blend cache").is_none());
    harness.get_by_label("Clamp the brush spacing");
    harness.get_by_label("Showing 3 of 6");
    harness.get_by_label("Waiting on another change: 1").click();
    harness.run();
    harness.get_by_label("Showing 1 of 6");
    harness.get_by_label("Show all").click();
    harness.run();
    harness.get_by_label("Showing 6 of 6");
}

#[test]
fn auto_update_is_disabled_under_150_gb() {
    let (harness, _) = window(MIN_FREE_GB - 1, false);
    assert!(disabled(&harness, "Auto update"));
    assert!(!disabled(&harness, "Check for updates"));
    harness.get_by_label("Free space: 149 GB");
}

#[test]
fn confirm_dialog_says_what_happens_then_auto_update_is_disabled_while_running() {
    let (mut harness, fake) = window(500, true);
    assert!(!disabled(&harness, "Auto update"));
    harness.get_by_label("Auto update").click();
    harness.run();
    harness.get_by_label(CONFIRM_PORT);
    harness.get_by_label(CONFIRM_PUSH);
    harness.get_by_label("Push and open draft pull requests").click();
    harness.run();
    harness.get_by_label(CONFIRM_NO_PUSH);
    assert!(harness.query_by_label(CONFIRM_PUSH).is_none());

    harness.get_by_label("Start").click();
    // The running job's progress bar keeps repainting.
    harness.run_steps(2);
    assert!(disabled(&harness, "Auto update"));
    assert!(disabled(&harness, "Check for updates"));
    assert!(harness.get_by_role_and_label(Role::TextInput, "Updater checkout").accesskit_node().is_disabled(), "the running job keeps its checkout");
    harness.get_by_label("Auto update running");

    harness.get_by_label("Cancel").click();
    for _ in 0..500 {
        harness.step();
        if harness.state().job.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(harness.state().job.is_none(), "Cancel ends the run");
    let checkout = env!("CARGO_MANIFEST_DIR");
    assert_eq!(*fake.ran.lock().unwrap(), [format!("bash /repo/scripts/auto-port-run.sh {checkout} --limit 50 --no-push")]);
    assert!(harness.state().toast.as_deref().is_some_and(|toast| toast.starts_with("Cancelled during bash")));
}

#[test]
fn the_last_run_uses_the_same_labels_as_the_preview() {
    let (mut harness, _) = window(500, false);
    let runs = report::load_runs(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reports")).unwrap();
    harness.state_mut().set_runs(runs);
    harness.run();
    harness.get_by_label("Last run").click();
    harness.run();
    // The summary pill and the run card.
    assert_eq!(harness.query_all_by_label("Updates cleanly: 1").count(), 2);
    harness.get_by_label("Needs manual review: 2 (1 failed tests)");
}

#[test]
fn an_upstream_that_could_not_be_walked_shows_its_error() {
    let preview = r#"{"kind": "preview", "generated": "2026-12-02T07:00:00Z", "upstreams": [
        {"repo": "lightcraft", "name": "LightCraft", "auto": true, "cutoff_date": null, "behind": null, "walked": 0, "error": "bad object 0000",
         "counts": {"update": 0, "patch": 0, "review": 0, "skip": 0, "blocked": 0}, "commits": []}]}"#;
    let (harness, _) = window_on(preview, 500, false);
    harness.get_by_label("New changes: unknown");
    harness.get_by_label("bad object 0000");
}

#[test]
fn a_dismissed_message_stays_in_the_history_window() {
    let (mut harness, _) = window(500, false);
    assert!(harness.query_by_label("History").is_none(), "no messages, no History button");
    harness.state_mut().notify("Could not open the pull request".to_owned(), true);
    harness.run();
    harness.get_by_label("Dismiss").click();
    harness.run();
    assert!(harness.state().toast.is_none());
    assert!(harness.query_by_label("Dismiss").is_none(), "the HUD goes with its message");

    harness.get_by_label("History").click();
    harness.run();
    harness.get_by_label("Updater messages");
    assert!(harness.query_all_by_label("Could not open the pull request").next().is_some());
}
