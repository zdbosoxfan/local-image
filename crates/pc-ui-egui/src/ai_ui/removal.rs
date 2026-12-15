//! Removing downloaded models: the confirmation, the background removal and its outcome.

use super::*;

/// A removal waiting for the user's confirmation.
#[derive(Clone, Debug)]
pub struct RemoveAsk {
    pub what: String,
    /// What it frees.
    pub bytes: u64,
    /// Files kept because other installed models use them.
    pub kept: Vec<String>,
    pub target: RemoveTarget,
}

pub(super) static REMOVING: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The last removal's outcome for the status bar: (message, is an error).
pub(super) static REMOVE_NOTE: Mutex<Option<(String, bool)>> = Mutex::new(None);

pub(super) fn removing(key: &str) -> bool {
    REMOVING.lock().is_ok_and(|v| v.iter().any(|k| k == key))
}

/// Puts a file out of the way: into the system Trash where there is one, else deletes it (the
/// confirmation says which). The unit-test build always deletes: tests must not fill the real Trash.
pub fn dispose(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(not(test))]
    if li_fs::trash::available() {
        return li_fs::trash::move_to_trash(path).map(|_| ());
    }
    std::fs::remove_file(path)
}

/// What removing `target` would free and keep (cheap: sizes only, no hashing).
pub fn plan_removal(mut what: String, target: RemoveTarget) -> RemoveAsk {
    if let RemoveTarget::Seg(spec) = &target {
        let shared = li_seg::shared_models(spec);
        if shared.len() > 1 {
            what = shared.iter().map(|s| s.label).collect::<Vec<_>>().join(" / ");
        }
    }
    let model_dir = AiSettings::load().model_dir();
    let (bytes, kept) = match &target {
        RemoveTarget::Seg(spec) => (li_seg::installed_bytes(&photocraft_engine::seg::models_dir(), spec).unwrap_or(0), Vec::new()),
        RemoveTarget::Presets(ids) => {
            let (these, others) = split_presets(ids);
            let mut files = BTreeMap::new();
            let mut kept = Vec::new();
            for p in these {
                let plan = li_ai::download::removal_plan(&model_dir, p, &others);
                files.extend(plan.remove);
                kept.extend(plan.shared.into_iter().filter(|n| !kept.contains(n)).collect::<Vec<_>>());
            }
            (files.values().sum(), kept)
        }
        RemoveTarget::Listed { folders, name } => {
            (li_ai::download::listed_file(&model_dir, folders, name).and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len()), Vec::new())
        }
        RemoveTarget::Retired(dir) => (li_seg::retired::found(dir).iter().map(|(_, bytes)| bytes).sum(), Vec::new()),
    };
    RemoveAsk { what, bytes, kept, target }
}

/// Asks to remove `target` (the confirmation shows what it frees).
pub fn ask_remove(what: String, target: RemoveTarget) {
    let ask = plan_removal(what, target);
    dialogs_mut(|d| d.remove = Some(ask));
}

/// Removes in the background; the outcome goes to the status bar and the engine re-checks.
pub(super) fn remove_now(ask: RemoveAsk) {
    let key = ask.target.key();
    if let Ok(mut v) = REMOVING.lock() {
        if v.contains(&key) {
            return;
        }
        v.push(key.clone());
    }
    let lang = li_i18n::current();
    let what = ask.what.clone();
    let job_key = key.clone();
    let started = spawn_worker("model-remove", move || {
        li_i18n::set_current(lang);
        let model_dir = AiSettings::load().model_dir();
        let r: anyhow::Result<(u64, Vec<String>)> = match &ask.target {
            RemoveTarget::Seg(spec) => li_seg::remove_bundle_with(&photocraft_engine::seg::models_dir(), spec, &dispose).map(|b| (b, Vec::new())),
            RemoveTarget::Presets(ids) => {
                let (these, others) = split_presets(ids);
                these.into_iter().try_fold((0u64, Vec::<String>::new()), |(freed, mut kept), p| {
                    let r = li_ai::download::remove_preset(&model_dir, p, &others, &dispose)?;
                    for n in r.shared.into_iter().chain(r.mismatched) {
                        if !kept.contains(&n) {
                            kept.push(n);
                        }
                    }
                    Ok((freed + r.freed, kept))
                })
            }
            RemoveTarget::Listed { folders, name } => li_ai::download::remove_listed_file(&model_dir, folders, name, &dispose).map(|b| (b, Vec::new())),
            RemoveTarget::Retired(dir) => li_seg::retired::remove(dir, &dispose).map(|b| (b, Vec::new())),
        };
        let note = match r {
            Ok((freed, kept)) => {
                let mut m = li_i18n::fmt(tl!("Removed {name} ({size} freed)"), &[("name", &ask.what), ("size", &li_ai::download::human_bytes(freed))]);
                if !kept.is_empty() {
                    m = format!("{m} · {}", li_i18n::fmt(tl!("kept {files}"), &[("files", &kept.join(", "))]));
                }
                (m, false)
            }
            Err(e) => removal_failed(&ask.what, &e),
        };
        if let Ok(mut d) = shared().downloads.lock() {
            d.remove(&job_key);
        }
        finish_removal(&job_key, note);
    });
    if let Err(e) = started {
        finish_removal(&key, removal_failed(&what, &e.into()));
    }
}

pub(super) fn removal_failed(what: &str, e: &anyhow::Error) -> (String, bool) {
    (li_i18n::fmt(tl!("Couldn't remove {name}: {error}"), &[("name", what), ("error", &format!("{e:#}"))]), true)
}

/// Publishes a removal's outcome to the status bar and lets the row be removed again.
pub(super) fn finish_removal(key: &str, note: (String, bool)) {
    if let Ok(mut n) = REMOVE_NOTE.lock() {
        *n = Some(note);
    }
    if let Ok(mut v) = REMOVING.lock() {
        v.retain(|k| k != key);
    }
    refresh();
    if let Some(ctx) = shared().ctx.lock().ok().and_then(|c| c.clone()) {
        ctx.request_repaint();
    }
}

/// The removal confirmation (states what it frees, and whether it goes to the Trash).
pub(super) fn remove_confirm(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if let Some((msg, err)) = REMOVE_NOTE.lock().ok().and_then(|mut n| n.take()) {
        app.ui.status = msg;
        app.ui.status_error = err;
    }
    let Some(ask) = dialogs_mut(|d| d.remove.clone()) else { return };
    let t = Tokens::get(ctx);
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut go = false;
    use widgets::{ButtonRole, DialogButton};
    egui::Modal::new(egui::Id::new("li-remove-model")).backdrop_color(Color32::TRANSPARENT).show(ctx, |ui| {
        ui.set_width(420.0);
        ui.label(RichText::new(li_i18n::fmt(tl!("Remove {name}?"), &[("name", &ask.what)])).size(15.0).strong().color(t.text));
        ui.add_space(6.0);
        let size = li_ai::download::human_bytes(ask.bytes);
        let what = if ask.bytes == 0 {
            tl!("None of its files are in the model folder.").to_owned()
        } else if li_fs::trash::available() {
            li_i18n::fmt(tl!("This frees {size}. The files go to the Trash, so you can restore them from there."), &[("size", &size)])
        } else {
            li_i18n::fmt(tl!("This frees {size}. The files are deleted permanently."), &[("size", &size)])
        };
        ui.label(RichText::new(what).color(t.text_dim));
        if !ask.kept.is_empty() {
            ui.label(
                RichText::new(li_i18n::fmt(tl!("Kept because other installed models use them: {files}"), &[("files", &ask.kept.join(", "))]))
                    .size(11.5)
                    .color(t.text_faint),
            );
        }
        ui.add_space(10.0);
        let label = if li_fs::trash::available() { tl!("Move to Trash") } else { tl!("Delete") };
        let r = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            widgets::dialog_buttons(
                ui,
                &[DialogButton::new(ButtonRole::Default, label, 80.0).enabled(ask.bytes > 0), DialogButton::new(ButtonRole::Cancel, tl!("Cancel"), 80.0)],
            )
        });
        match r.inner {
            Some(ButtonRole::Default) => go = true,
            Some(_) => close = true,
            None => {}
        }
    });
    if go {
        remove_now(ask);
        close = true;
    }
    if close {
        dialogs_mut(|d| d.remove = None);
    }
}
