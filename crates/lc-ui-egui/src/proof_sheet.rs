//! Proof sheet dialog and its PDF export, a background task in the Library's task panel.
use crate::{LightcraftApp, widgets};
use lightcraft_engine::proof_sheet::{Caption, PageSize, ProofOptions};
use serde_json::{Value, json};

/// The label of the proof sheet task.
pub const TASK: &str = "Export Proof Sheet";

pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, opts: &mut ProofOptions, folder: &mut String, name: &mut String) {
    ui.label(li_i18n::library::t("Export selected photos as a PDF contact sheet"));
    ui.horizontal_wrapped(|ui| {
        ui.label(li_i18n::library::t("Page size"));
        widgets::choice(ui, "proofPage", &mut opts.page, &[(PageSize::A4, "A4"), (PageSize::Letter, "Letter"), (PageSize::A3, "A3")]);
        widgets::checkbox(ui, "proofLandscape", &mut opts.landscape, "Landscape");
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(li_i18n::library::t("Columns"));
        widgets::choice(ui, "proofColumns", &mut opts.columns, &[(1, "1"), (2, "2"), (3, "3"), (4, "4"), (5, "5"), (6, "6")]);
        ui.label(li_i18n::library::t("Rows"));
        widgets::choice(ui, "proofRows", &mut opts.rows, &[(1, "1"), (2, "2"), (3, "3"), (4, "4"), (5, "5"), (6, "6")]);
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(li_i18n::library::t("Photo info"));
        widgets::choice(
            ui,
            "proofCaption",
            &mut opts.caption,
            &[
                (Caption::Filename, "Filename"),
                (Caption::Title, "Title"),
                (Caption::Caption, "Caption"),
                (Caption::FilenameTitle, "Filename and title"),
            ],
        );
    });
    ui.label(li_i18n::library::t("Watermark (optional)"));
    widgets::text_field(ui, "proofWatermark", &mut opts.watermark, "Watermark (optional)");
    ui.label(li_i18n::library::t("Output folder"));
    if widgets::field_with_action(ui, "proofFolder", folder, "Output folder", "Choose…", app.services.has_folder_picker()) {
        app.choose_folder("Choose Proof Sheet Folder", "proofFolder");
    }
    if let Some(path) = app.take_chosen("proofFolder") {
        *folder = path;
    }
    ui.label(li_i18n::library::t("PDF filename"));
    widgets::text_field(ui, "proofFilename", name, "PDF filename");
    let n = crate::control::export_targets(app).len();
    let pages = n.div_ceil((opts.rows * opts.columns).max(1));
    ui.label(format!(
        "{n} {} · {pages} {}",
        li_i18n::library::t(if n == 1 { "Photo" } else { "Photos" }),
        li_i18n::library::t(if pages == 1 { "Page" } else { "Pages" })
    ));
}

pub fn start(app: &mut LightcraftApp, opts: &ProofOptions, folder: &str, name: &str) -> Result<Value, String> {
    if app.tasks.is_running(TASK) {
        return Err("a proof sheet is already exporting".into());
    }
    if name.trim().is_empty() || name.contains(['/', '\\']) || !name.to_ascii_lowercase().ends_with(".pdf") {
        return Err("Enter a PDF filename without folder separators".into());
    }
    let root = std::path::Path::new(folder);
    if !root.is_absolute() || !root.is_dir() {
        return Err("Choose an existing output folder".into());
    }
    let path = root.join(name);
    if path.exists() {
        return Err("A file already exists with that name; choose another filename".into());
    }
    let ids = crate::control::export_targets(app);
    let total = ids.len();
    let job = app.session.prepare_proof_sheet(&ids, opts.clone())?;
    crate::tasks::spawn_job(
        app,
        TASK,
        move |ctl| {
            let steps = u32::try_from(total).unwrap_or(u32::MAX);
            ctl.set_step(0, steps);
            job.run(&path, &|| ctl.is_cancelled(), &mut |n| ctl.set_step(u32::try_from(n).unwrap_or(u32::MAX), steps))
        },
        |app, ctx, result| match result {
            Ok(pages) => app.toast(
                ctx,
                format!(
                    "{}: {pages} {}",
                    li_i18n::library::t("Proof sheet exported"),
                    li_i18n::library::t(if pages == 1 { "Page" } else { "Pages" })
                ),
            ),
            Err(e) => app.toast_error(ctx, li_i18n::library::t(&e)),
        },
    )?;
    Ok(json!({"total":total,"background":true}))
}
