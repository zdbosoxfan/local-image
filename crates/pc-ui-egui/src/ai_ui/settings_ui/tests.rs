use super::*;
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};

fn harness(section: &str, size: egui::Vec2, scale: f32, theme: crate::theme::ThemeKind) -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    crate::prefs_ui::open_preferences(&mut app, section);
    let mut settings = AiSettings::default();
    settings.setup_mode = "remote".into();
    settings.comfy_host = "192.168.0.100".into();
    dialogs_mut(|d| {
        d.settings = Some(settings.clone());
        d.applied_settings = Some(settings);
        d.model_search.clear();
        d.installed_only = Some(false);
    });
    TEST_STATUS.with(|s| *s.borrow_mut() = Some(EngineStatus::default()));
    let mut initialized = false;
    let mut h = Harness::builder().with_size(size).with_pixels_per_point(scale).build_ui_state(
        move |ui, app| {
            if !initialized {
                PhotocraftApp::setup_context(ui.ctx(), theme);
                initialized = true;
                ui.ctx().request_repaint();
                return;
            }
            crate::dialogs::show(app, ui.ctx());
            super::super::windows(app, ui.ctx());
        },
        app,
    );
    h.run_steps(5);
    h
}

#[test]
fn ai_preferences_function_labels_hide_model_details_until_manage() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // An empty tools folder, not this machine's installed models.
    let dir = super::super::tests::temp_dir("function-labels-tools");
    TEST_TOOLS_ROOT.with(|root| *root.borrow_mut() = Some(dir.clone()));
    let mut h = harness("ai.tools", vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::ProMedium);
    h.get_by_label("Download Subject Selection");
    h.get_by_label("Download Sky Selection");
    h.get_by_label("Download AI Remove");
    assert!(h.query_by_label("BiRefNet lite").is_none());
    h.get_by_label("Manage Subject Selection").click();
    h.run_steps(4);
    h.get_by_label("BiRefNet lite");
    h.get_by_label("Manage AI Remove").scroll_to_me();
    h.run_steps(3);
    h.get_by_label("Manage AI Remove").click();
    h.run_steps(4);
    h.get_by_label("LaMa · On-device");
    reset();
    TEST_STATUS.with(|s| *s.borrow_mut() = None);
    TEST_TOOLS_ROOT.with(|root| *root.borrow_mut() = None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ai_preferences_cancel_discards_connection_and_provider_drafts() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = harness(CONNECTION, vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::Studio);
    assert!(h.get_by_label("Apply").accesskit_node().is_disabled());
    dialogs_mut(|d| {
        let draft = d.settings.as_mut().unwrap();
        draft.comfy_host = "192.168.0.57".into();
        draft.set_extra_string("hf_token", "test-draft-only");
    });
    h.run_steps(2);
    assert!(!h.get_by_label("Apply").accesskit_node().is_disabled());
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(h.state().ui.dialogs.is_empty());
    assert!(!changed());
    assert!(dialogs_mut(|d| d.settings.is_none() && d.applied_settings.is_none()));
    TEST_STATUS.with(|s| *s.borrow_mut() = None);
}

#[test]
fn ai_preferences_families_start_folded_and_browser_escape_preserves_preferences() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = harness("ai.models", vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::StudioLight);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Installed only");
    assert!(h.query_by_label_contains("Fast drafts and reference editing").is_none());
    h.get_by_label_contains("FLUX   ").click();
    h.run_steps(4);
    h.get_by_label_contains("Fast drafts and reference editing");
    h.get_by_label("Browse Models…").scroll_to_me();
    h.run_steps(3);
    h.get_by_label("Browse Models…").click();
    h.run_steps(4);
    assert!(crate::model_browser::is_open());
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(!crate::model_browser::is_open());
    assert_eq!(h.state().ui.dialogs.len(), 1);
    reset();
    TEST_STATUS.with(|s| *s.borrow_mut() = None);
}

/// Qwen Image 2.1's licence is named, linked and explained beside every button that downloads it.
#[test]
fn ai_preferences_show_the_qwen_21_licence_beside_downloads() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = super::super::tests::temp_dir("licence-notes");
    let mut h = harness("ai.models", vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::Studio);
    dialogs_mut(|d| {
        d.model_search = "qwen image 2.1".into();
        let settings = d.settings.as_mut().unwrap();
        settings.setup_mode = "discover".into();
        settings.comfy_host = "127.0.0.1".into();
        settings.model_directory = dir.display().to_string();
    });
    h.run_steps(3);
    assert!(h.query_by_label("Qwen Research License").is_none(), "the family is folded");
    h.get_by_label_contains("   0/").click();
    h.run_steps(4);
    let downloads = h.query_all_by_label("Download").count();
    assert_eq!(downloads, catalog::presets_for(ModelId::Qwen).count());
    assert_eq!(h.query_all_by_label("Qwen Research License").count(), downloads);
    assert_eq!(h.query_all_by_label_contains("on-commercial use only").count(), downloads);
    reset();
    TEST_STATUS.with(|s| *s.borrow_mut() = None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ai_preferences_pages_fit_compact_and_normal_sizes_across_themes() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for theme in crate::theme::ThemeKind::ALL {
        for (size, scale) in [(vec2(760.0, 600.0), 1.5), (vec2(1280.0, 850.0), 1.0)] {
            for (section, _) in PAGES {
                let h = harness(section, size, scale, theme);
                for button in ["Cancel", "Apply", "OK"] {
                    assert!(
                        h.ctx.content_rect().contains_rect(h.get_by_label(button).rect()),
                        "{theme:?} {section} {scale}: {button} {:?} in {:?}",
                        h.get_by_label(button).rect(),
                        h.ctx.content_rect()
                    );
                }
                if section == CONNECTION {
                    assert!(h.ctx.content_rect().contains_rect(h.get_by_label("Find on LAN").rect()));
                }
                reset();
            }
        }
    }
    TEST_STATUS.with(|s| *s.borrow_mut() = None);
}

#[test]
fn ai_preferences_family_search_and_installed_filter_preserve_known_inventory() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let preset = catalog::presets_for(ModelId::Klein4B).next().unwrap();
    let mut st = EngineStatus::default();
    st.presets.insert(preset.id(), Ok(()));
    let found = families(" klein ", true, &st);
    assert!(found.get("FLUX").unwrap().iter().any(|(_, p)| p.id() == preset.id()));
    assert!(families("no-such-model-fixture", false, &st).is_empty());
    assert_eq!(family_name("FLUX.2 Klein"), "FLUX");
    assert_eq!(family_name("Auto-detect"), "Other installed models");
}

#[test]
fn ai_preferences_function_download_cancel_targets_the_bundle_job() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = super::super::tests::temp_dir("function-download-cancel");
    let cleanup = dir.clone();
    let spec = li_seg::Group::Faces.official();
    let control = JobControl::default();
    let observed = control.clone();
    let downloads = BTreeMap::from([(format!("seg:{}", spec.id), Download { total: 1000, done: 250, ctl: control, ..Default::default() })]);
    let mut h = Harness::builder().with_size(vec2(700.0, 300.0)).build_ui(move |ui| {
        if !ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("semibold".into()))) {
            return;
        }
        tool_row(ui, &Tokens::get(ui.ctx()), &downloads, &dir, "Face Recognition", "Group people in your library.", "This computer · CPU", spec, false);
    });
    PhotocraftApp::setup_context(&h.ctx, Default::default());
    h.run_steps(3);
    h.get_by_label("Cancel Face Recognition download").click();
    h.run_steps(2);
    assert!(observed.is_cancelled());
    std::fs::remove_dir_all(cleanup).unwrap();
}

#[test]
fn review_actual_tools_page_uses_gpu_downloads_and_recovers_unsupported_upscalers() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = super::super::tests::temp_dir("review-actual-enhancement-tools");
    let old_downloads = shared().downloads.lock().unwrap().clone();
    TEST_TOOLS_ROOT.with(|root| *root.borrow_mut() = Some(dir.clone()));
    {
        let gpu = JobControl::new();
        let cpu = JobControl::new();
        *shared().downloads.lock().unwrap() = BTreeMap::from([
            ("realplksr-2x:default".into(), Download { total: 100, done: 50, ctl: gpu.clone(), ..Default::default() }),
            ("seg:realplksr-2x".into(), Download { total: 100, done: 50, ctl: cpu.clone(), ..Default::default() }),
        ]);
        let mut h = harness("ai.tools", vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::Studio);
        h.get_by_label("Photo Upscaling").scroll_to_me();
        h.run_steps(3);
        h.get_by_label("ComfyUI");
        h.get_by_label("AI enlargement requires a GPU/NPU.");
        assert_eq!(h.query_all_by_label("This computer · GPU required").count(), 2);
        assert!(h.query_by_label_contains("CPU fallback").is_none());
        h.get_by_label("Cancel Photo Upscaling download").click();
        h.run_steps(2);
        assert!(gpu.is_cancelled(), "summary owns the ComfyUI preset download");
        assert!(!cpu.is_cancelled(), "summary cannot target the unusable CPU bundle");
        assert!(h.query_by_label("Download CPU model").is_none());
        assert!(h.query_by_label("Custom model selected").is_none());
        shared().downloads.lock().unwrap().clear();
        dialogs_mut(|dialogs| {
            let settings = dialogs.settings.as_mut().unwrap();
            settings.setup_mode = "discover".into();
            settings.comfy_host = "127.0.0.1".into();
        });
        h.run_steps(3);
        h.get_by_label("Download Photo Upscaling");
        h.get_by_label("Download Photo Restoration");
        // A stale CPU-only choice is visibly unavailable and has an immediate recovery action.
        std::fs::write(
            dir.join("enhance-functions.json"),
            serde_json::to_vec(&serde_json::json!({
                "faithful":{"kind":"custom","name":"Old CPU model","file":"old.onnx","bytes":1,"sha256":"0".repeat(64),"tile":32,"scale":2}
            }))
            .unwrap(),
        )
        .unwrap();
        h.run_steps(3);
        h.get_by_label("Choose a GPU enlargement model in Settings › Local AI.");
        assert!(h.query_by_label("Download Photo Upscaling").is_none());
        h.get_by_label("Use default Photo Upscaling").click();
        h.run_steps(3);
        assert_eq!(
            li_ai::enhance::selection::load(&dir, li_ai::enhance::Method::Faithful),
            li_ai::enhance::selection::default_choice(li_ai::enhance::Method::Faithful)
        );
        h.get_by_label("Download Photo Upscaling");
        reset();
        TEST_STATUS.with(|status| *status.borrow_mut() = None);
    }
    *shared().downloads.lock().unwrap() = old_downloads;
    TEST_TOOLS_ROOT.with(|root| *root.borrow_mut() = None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn review_ai_page_summaries_describe_the_selected_backend() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (section, summary) in [
        ("ai.models", "Generative models run in ComfyUI, locally or on your server."),
        ("ai.providers", "Optional online models use your own API keys and provider accounts."),
    ] {
        let h = harness(section, vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::Studio);
        h.get_by_label(summary);
        assert!(h.query_by_label("On-device tools work without a ComfyUI server.").is_none());
        reset();
        TEST_STATUS.with(|status| *status.borrow_mut() = None);
    }
}

/// The masking functions are listed with one action that downloads them all, and the files the
/// current models retired are listed with their sizes and removed only after the confirmation.
#[test]
fn ai_tools_offer_every_masking_model_and_remove_retired_files() {
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = super::super::tests::temp_dir("retired-tools");
    let old = dir.join("segmentation").join("birefnet-lite.onnx");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, vec![0u8; 2_000_000]).unwrap();
    TEST_TOOLS_ROOT.with(|root| *root.borrow_mut() = Some(dir.clone()));
    let mut h = harness("ai.tools", vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::ProMedium);
    for title in ["Subject Selection", "Sky Selection", "Object Selection", "Depth Masks", "People Selection"] {
        h.get_by_label(&format!("Download {title}"));
    }
    h.get_by_label("Download all masking models");
    h.get_by_label(&format!("{} · 2 MB", std::path::Path::new("segmentation").join("birefnet-lite.onnx").display()));
    h.get_by_label("Remove old model files").scroll_to_me();
    h.run_steps(3);
    h.get_by_label("Remove old model files").click();
    h.run_steps(3);
    assert!(old.is_file(), "nothing is removed before the confirmation");
    h.get_by_label("Remove old model files?");
    let confirm = if li_fs::trash::available() { "Move to Trash" } else { "Delete" };
    h.get_by_label(confirm).click();
    let t = std::time::Instant::now();
    while old.exists() && t.elapsed() < std::time::Duration::from_secs(10) {
        h.run_steps(1);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!old.exists());
    reset();
    TEST_STATUS.with(|s| *s.borrow_mut() = None);
    TEST_TOOLS_ROOT.with(|root| *root.borrow_mut() = None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn preferences_free_gpu_memory_unloads_off_the_ui_thread() {
    // Other full-app tests consume the status note and replace the AI service: run alone in a child.
    if std::env::var_os("PC_AI_PREFS_UNLOAD_TEST_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ai_ui::settings_ui::tests::preferences_free_gpu_memory_unloads_off_the_ui_thread", "--nocapture"])
            .env("PC_AI_PREFS_UNLOAD_TEST_CHILD", "1")
            .output()
            .unwrap();
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "Preferences unload child failed: {}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    let _lock = AI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let server = li_ai::mock::MockComfy::start().unwrap();
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            li_ai::set_service_override(None);
        }
    }
    let _reset = Reset;
    li_ai::set_service_override(Some(server.host().into()));
    let mut h = harness(CONNECTION, vec2(1100.0, 850.0), 1.0, crate::theme::ThemeKind::Studio);
    dialogs_mut(|d| {
        let draft = d.settings.as_mut().unwrap();
        draft.setup_mode = "discover".into();
        draft.comfy_host = "127.0.0.1".into();
    });
    TEST_STATUS.with(|s| *s.borrow_mut() = Some(EngineStatus { checked: true, connected: true, ..Default::default() }));
    h.run_steps(2);

    h.get_by_label("Free GPU Memory").click();
    h.run_steps(1);
    assert_eq!(h.state().ui.status, "Unloading AI models…", "the click must hand the unload to a worker");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while h.state().ui.status != "Models unloaded." && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        h.run_steps(1);
    }
    assert_eq!(h.state().ui.status, "Models unloaded.", "the worker's outcome reaches the status bar");
    assert_eq!(server.frees(), 1);
    reset();
    TEST_STATUS.with(|s| *s.borrow_mut() = None);
}
