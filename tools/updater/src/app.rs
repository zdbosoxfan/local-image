//! The updater window: what upstream changed, where it lands in our code, and an Auto update
//! button that starts `scripts/auto-port-run.sh` and shows what it did.
use crate::jobs::{self, Done, Event};
use crate::report::{self, Category, Filter, Listing, Preview, Run, Upstream};
use crate::system::System;
use egui::{Align, DragValue, Label, Layout, RichText, TextEdit, Ui, vec2};
use egui_extras::{Column, TableBuilder};
use li_ui_kit::notices::{self, ToastHistory};
use li_ui_kit::theme::{PILL_TAB_HEIGHT, Tokens};
use li_ui_kit::widgets::{self, Profile, SelectionStyle};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;

/// Auto update needs this much free space, like `scripts/auto-port-run.sh`.
pub const MIN_FREE_GB: u64 = 150;
const LOG_LINES: usize = 5000;
const MAX_LIMIT: u32 = 1000;
const PATH_WIDTH: f32 = 380.0;
const PARTS_WIDTH: f32 = 280.0;
const LOG_HEIGHT: f32 = 160.0;
const CONFIRM_WIDTH: f32 = 440.0;
const SUBJECT_WIDTH: f32 = 320.0;
const FILES_WIDTH: f32 = 240.0;

pub const CONFIRM_PORT: &str = "Auto update drops anything a stopped run left in the updater checkout, then ports the \
     new upstream changes onto auto-port/<upstream> branches there and tests the packages each change touches.";
pub const CONFIRM_PUSH: &str = "Then it pushes those branches and opens or updates one draft pull request per upstream. \
     Nothing is merged: you review and merge the pull requests yourself.";
pub const CONFIRM_NO_PUSH: &str = "Nothing is pushed and no pull request is opened: the branches stay in the updater checkout.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The checkout the updater moves to origin/main and ports in.
    pub checkout: String,
    /// Changes per upstream for one Auto update.
    pub limit: u32,
    /// Push the branches and open draft pull requests.
    pub push: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { checkout: home().join("local-image-auto-port").display().to_string(), limit: 50, push: true }
    }
}

/// The editor's default theme and fonts, which the shared widgets draw with.
pub fn style(ctx: &egui::Context) {
    li_ui_kit::theme::apply(ctx, li_ui_kit::theme::ThemeKind::ProMedium);
    ctx.set_fonts(li_ui_kit::fonts::definitions(li_ui_kit::fonts::Profile::Editor));
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// The path typed in Settings, with a leading `~/` meaning the home folder.
fn expand(path: &str) -> PathBuf {
    let path = path.trim();
    path.strip_prefix("~/").map_or_else(|| PathBuf::from(path), |rest| home().join(rest))
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Changes,
    Results,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    Create,
    Check,
    Update,
}

struct Job {
    kind: JobKind,
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

pub struct Updater {
    pub settings: Settings,
    /// The repository this window was built from: where "Create it" adds the checkout from, and
    /// whose runner script Auto update starts.
    repo: PathBuf,
    system: Arc<dyn System>,
    path_text: String,
    /// Whether the checkout folder exists, and the free space on its disk, as last probed.
    exists: bool,
    free_gb: Option<u64>,
    preview: Option<(Preview, Listing)>,
    runs: Option<(Vec<Run>, Listing)>,
    tab: Tab,
    filter: Filter,
    job: Option<Job>,
    log: Vec<String>,
    confirm: bool,
    toast: Option<String>,
    notices: ToastHistory,
    history_open: bool,
}

impl Updater {
    /// Opens on `preview` when given, otherwise on what the checkout kept from the last check and run.
    pub fn new(settings: Settings, repo: PathBuf, system: Arc<dyn System>, preview: Option<Preview>) -> Self {
        let mut app = Self {
            path_text: settings.checkout.clone(),
            settings,
            repo,
            system,
            exists: false,
            free_gb: None,
            preview: None,
            runs: None,
            tab: Tab::Changes,
            filter: Filter::default(),
            job: None,
            log: Vec::new(),
            confirm: false,
            toast: None,
            notices: ToastHistory::default(),
            history_open: false,
        };
        match preview {
            Some(preview) => app.set_preview(preview),
            None => app.load_saved(),
        }
        app.probe();
        app
    }

    fn checkout(&self) -> PathBuf {
        expand(&self.settings.checkout)
    }

    fn notify(&mut self, text: String, error: bool) {
        self.notices.post(text.clone(), f64::INFINITY, error);
        self.toast = Some(text);
    }

    fn load_saved(&mut self) {
        self.preview = None;
        self.runs = None;
        let checkout = self.checkout();
        let cache = jobs::preview_cache(&checkout);
        match std::fs::read_to_string(&cache) {
            Ok(json) => match report::parse_preview(&json) {
                Ok(preview) => self.set_preview(preview),
                Err(e) => self.notify(format!("{}: {e}", cache.display()), true),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => self.notify(format!("{}: {e}", cache.display()), true),
        }
        match report::load_runs(&jobs::reports_dir(&checkout)) {
            Ok(runs) => self.set_runs(runs),
            Err(e) => self.notify(e, true),
        }
    }

    fn set_preview(&mut self, preview: Preview) {
        let listing = Listing::from_preview(&preview);
        self.preview = Some((preview, listing));
        self.tab = Tab::Changes;
        self.filter = Filter::default();
    }

    fn set_runs(&mut self, runs: Vec<Run>) {
        self.runs = (!runs.is_empty()).then(|| {
            let listing = Listing::from_runs(&runs);
            (runs, listing)
        });
    }

    fn probe(&mut self) {
        let checkout = self.checkout();
        self.exists = checkout.is_dir();
        self.free_gb = self.system.free_bytes(&checkout).map(|bytes| bytes >> 30);
    }

    /// Why Check for updates cannot start now.
    fn check_blocker(&self) -> Option<String> {
        if self.job.is_some() {
            Some("Wait for the running job to finish.".into())
        } else if !self.exists {
            Some("Create the updater checkout first.".into())
        } else {
            None
        }
    }

    /// Why Auto update cannot start now.
    fn update_blocker(&self) -> Option<String> {
        if let Some(reason) = self.check_blocker() {
            return Some(reason);
        }
        match self.free_gb {
            None => Some("The free disk space could not be read.".into()),
            Some(gb) if gb < MIN_FREE_GB => Some(format!("Only {gb} GB free; Auto update needs {MIN_FREE_GB} GB.")),
            Some(_) => None,
        }
    }

    fn start(&mut self, kind: JobKind, ctx: &egui::Context, work: impl FnOnce(&dyn System, &(dyn Fn(String) + Sync), &AtomicBool) -> Done + Send + 'static) {
        let (tx, events) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (system, flag, ctx) = (self.system.clone(), cancel.clone(), ctx.clone());
        let thread = std::thread::spawn(move || {
            let send = |event| {
                if tx.send(event).is_ok() {
                    ctx.request_repaint();
                }
            };
            send(Event::Done(work(&*system, &|line| send(Event::Line(line)), &flag)));
        });
        self.log.clear();
        self.job = Some(Job { kind, events, cancel, thread });
    }

    fn start_create(&mut self, ctx: &egui::Context) {
        let (repo, checkout) = (self.repo.clone(), self.checkout());
        self.start(JobKind::Create, ctx, move |system, log, cancel| Done::Created(jobs::create(system, &repo, &checkout, log, cancel)));
    }

    fn start_check(&mut self, ctx: &egui::Context) {
        let checkout = self.checkout();
        self.start(JobKind::Check, ctx, move |system, log, cancel| Done::Checked(jobs::check(system, &checkout, log, cancel)));
    }

    fn start_update(&mut self, ctx: &egui::Context) {
        let (repo, checkout, limit, push) = (self.repo.clone(), self.checkout(), self.settings.limit, self.settings.push);
        self.start(JobKind::Update, ctx, move |system, log, cancel| Done::Ran(jobs::auto_update(system, &repo, &checkout, limit, push, log, cancel)));
    }

    /// Takes in the running job's output and, once it ends, its result.
    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let done = loop {
            match job.events.try_recv() {
                Ok(Event::Line(line)) => self.log.push(line),
                Ok(Event::Done(done)) => break Some(done),
                Err(TryRecvError::Empty) => break None,
                Err(TryRecvError::Disconnected) => break Some(Done::Ran(Err("The job stopped without a result.".into()))),
            }
        };
        let excess = self.log.len().saturating_sub(LOG_LINES);
        self.log.drain(..excess);
        let Some(done) = done else { return };
        if let Some(job) = self.job.take()
            && job.thread.join().is_err()
        {
            self.notify("The job thread panicked.".into(), true);
        }
        match done {
            Done::Created(Ok(())) => {
                self.notify(format!("Created the updater checkout at {}.", self.checkout().display()), false);
                self.load_saved();
            }
            Done::Checked(Ok(preview)) => self.set_preview(preview),
            Done::Ran(Ok(ran)) => {
                self.set_runs(ran.runs);
                if self.runs.is_some() {
                    self.tab = Tab::Results;
                    self.filter = Filter::default();
                }
                // The runner exits 4 for "needs review" only with --no-push; the reports say it either way.
                let review = ran.code == 4 || self.runs.as_ref().is_some_and(|(_, listing)| listing.counts[Category::Review as usize] > 0);
                let text = if review { "Auto update finished; some changes need manual review." } else { "Auto update finished." };
                self.notify(text.into(), false);
            }
            Done::Created(Err(e)) | Done::Checked(Err(e)) | Done::Ran(Err(e)) => self.notify(e, true),
        }
        self.probe();
    }

    /// Stops a running job and waits until its commands have ended.
    pub fn stop(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
            if job.thread.join().is_err() {
                self.notify("The job thread panicked.".into(), true);
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        self.poll();
        let ctx = ui.ctx().clone();
        let t = Tokens::get(&ctx);
        egui::Panel::top("updater-bar").show(ui, |ui| self.bar(ui, &t));
        if self.job.is_some() || !self.log.is_empty() {
            egui::Panel::bottom("updater-log").resizable(true).default_size(LOG_HEIGHT).show(ui, |ui| self.log_view(ui));
        }
        let ran = self.tab == Tab::Results;
        let Self { preview, runs, filter, .. } = self;
        let listing = if ran { runs.as_ref().map(|(_, l)| l) } else { preview.as_ref().map(|(_, l)| l) };
        if let Some(listing) = listing.filter(|l| !l.parts.is_empty()) {
            egui::Panel::left("updater-parts").resizable(true).default_size(PARTS_WIDTH).show(ui, |ui| parts_view(ui, listing, filter, &t));
        }
        let mut open = None;
        let canvas = egui::CentralPanel::default()
            .show(ui, |ui| match (ran, &*preview, &*runs) {
                (false, Some((preview, listing)), _) => {
                    preview_cards(ui, &preview.upstreams, &t);
                    open = changes_view(ui, listing, filter, &t);
                }
                (true, _, Some((runs, listing))) => {
                    let pull_request = run_cards(ui, runs, &t);
                    open = changes_view(ui, listing, filter, &t).or(pull_request);
                }
                _ => {
                    ui.label(RichText::new("No check yet. Check for updates to see what changed upstream.").color(t.text_dim));
                }
            })
            .response
            .rect;
        if let Some(url) = open
            && let Err(e) = self.system.open(&url)
        {
            self.notify(format!("Could not open {url}: {e}"), true);
        }
        self.confirm_dialog(&ctx);
        self.notices_view(&ctx, canvas);
    }

    fn bar(&mut self, ui: &mut Ui, t: &Tokens) {
        ui.horizontal(|ui| {
            let label = ui.label("Updater checkout");
            // A running job keeps the checkout it started with, so the path stays until it ends.
            let idle = self.job.is_none();
            let edit = ui.add_enabled(idle, TextEdit::singleline(&mut self.path_text).desired_width(PATH_WIDTH)).labelled_by(label.id);
            if edit.lost_focus() && self.path_text.trim() != self.settings.checkout {
                self.settings.checkout = self.path_text.trim().to_owned();
                self.load_saved();
                self.probe();
            }
            if !self.exists {
                let create = ui.add_enabled_ui(idle, |ui| widgets::secondary_button(ui, "Create it", 0.0)).inner;
                if widgets::disabled_reason_tooltip(create, "Wait for the running job to finish.").clicked() {
                    self.start_create(ui.ctx());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.notices.history.is_empty() && widgets::secondary_button(ui, "History", 0.0).clicked() {
                    self.history_open = true;
                }
                let free = self.free_gb.map_or_else(|| "Free space: unknown".to_owned(), |gb| format!("Free space: {gb} GB"));
                let low = self.free_gb.is_none_or(|gb| gb < MIN_FREE_GB);
                ui.label(RichText::new(free).color(if low { t.warning } else { t.text_dim }));
            });
        });
        ui.horizontal(|ui| {
            let blocker = self.check_blocker();
            let check = ui.add_enabled_ui(blocker.is_none(), |ui| widgets::secondary_button(ui, "Check for updates", 0.0)).inner;
            if widgets::disabled_reason_tooltip(check, blocker.as_deref().unwrap_or_default()).clicked() {
                self.start_check(ui.ctx());
            }
            let blocker = self.update_blocker();
            let update = ui.add_enabled_ui(blocker.is_none(), |ui| widgets::primary_button(ui, "Auto update", 0.0)).inner;
            if widgets::disabled_reason_tooltip(update, blocker.as_deref().unwrap_or_default()).clicked() {
                self.probe();
                self.confirm = true;
            }
            if let Some((preview, _)) = &self.preview {
                ui.label(RichText::new(format!("Last checked {}", when(&preview.generated))).color(t.text_dim));
            }
            if self.runs.is_some() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (tab, label) in [(Tab::Results, "Last run"), (Tab::Changes, "Upstream changes")] {
                        if widgets::selection(ui, label, self.tab == tab, SelectionStyle::Pill, None).clicked() && self.tab != tab {
                            self.tab = tab;
                            self.filter = Filter::default();
                        }
                    }
                });
            }
        });
        if let Some(job) = &self.job {
            let title = match job.kind {
                JobKind::Create => "Creating the updater checkout",
                JobKind::Check => "Checking for updates",
                JobKind::Update => "Auto update running",
            };
            let stopping = job.cancel.load(Ordering::Relaxed);
            let line = li_ui_kit::progress::JobLine { title, detail: self.log.last().map_or("", String::as_str), fraction: None, stopping };
            if li_ui_kit::progress::job_row(ui, &line, "Cancel", Profile::Editor).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    fn log_view(&self, ui: &mut Ui) {
        widgets::heading(ui, "Log", Profile::Editor, true);
        egui::ScrollArea::both().stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
            for line in &self.log {
                ui.label(RichText::new(line).monospace());
            }
        });
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm {
            return;
        }
        let (mut start, mut cancel) = (false, false);
        let settings = &mut self.settings;
        let modal = egui::Modal::new(egui::Id::new("updater-confirm")).show(ctx, |ui| {
            ui.set_max_width(CONFIRM_WIDTH);
            ui.heading("Auto update");
            ui.add(Label::new(CONFIRM_PORT).wrap());
            ui.add(Label::new(if settings.push { CONFIRM_PUSH } else { CONFIRM_NO_PUSH }).wrap());
            ui.horizontal(|ui| {
                let label = ui.label("Changes per upstream");
                ui.add(DragValue::new(&mut settings.limit).range(1..=MAX_LIMIT)).labelled_by(label.id);
            });
            widgets::checkbox(ui, &mut settings.push, "Push and open draft pull requests", Profile::Editor);
            ui.horizontal(|ui| {
                start = widgets::primary_button(ui, "Start", 0.0).clicked();
                cancel = widgets::secondary_button(ui, "Cancel", 0.0).clicked();
            });
        });
        if start {
            self.confirm = false;
            // The space may have gone while the dialog was open.
            self.probe();
            match self.update_blocker() {
                Some(reason) => self.notify(reason, true),
                None => self.start_update(ctx),
            }
        } else if cancel || modal.should_close() {
            self.confirm = false;
        }
    }

    fn notices_view(&mut self, ctx: &egui::Context, canvas: egui::Rect) {
        let labels = notices::Labels {
            profile: Profile::Editor,
            history: "History",
            title: "Updater messages",
            copy: "Copy",
            dismiss: "Dismiss",
            error: "Error",
            warnings: "warnings",
        };
        if notices::toast_overlay(ctx, canvas, "updater", self.toast.as_deref(), labels.profile, labels.dismiss) {
            self.toast = None;
        }
        notices::history_window(ctx, "updater", &self.notices.history, None, &mut self.history_open, &labels, |_| false);
    }
}

impl eframe::App for Updater {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }

    fn on_exit(&mut self) {
        self.stop();
    }
}

/// "2026-12-02T07:00:00Z" as "2026-12-02 07:00 UTC".
fn when(generated: &str) -> String {
    match generated.get(..16) {
        Some(minutes) if generated.ends_with('Z') => format!("{} UTC", minutes.replacen('T', " ", 1)),
        _ => generated.to_owned(),
    }
}

/// A category's colour: added work in the accent, work for the owner in warning, the rest dim.
fn ink(category: Category, t: &Tokens) -> egui::Color32 {
    match category {
        Category::Update | Category::Patch => t.accent,
        Category::Review => t.warning,
        Category::Skip | Category::Blocked => t.text_dim,
    }
}

fn badge(ui: &mut Ui, text: &str, category: Category, t: &Tokens) {
    ui.label(RichText::new(text).font(li_ui_kit::fonts::medium(li_ui_kit::widget_style::LABEL_FONT)).color(ink(category, t)));
}

fn card(ui: &mut Ui, t: &Tokens, body: impl FnOnce(&mut Ui)) {
    egui::Frame::group(ui.style()).fill(t.card).show(ui, |ui| {
        ui.vertical(body);
    });
}

fn preview_cards(ui: &mut Ui, upstreams: &[Upstream], t: &Tokens) {
    ui.horizontal_wrapped(|ui| {
        for upstream in upstreams {
            card(ui, t, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(&upstream.name);
                    if !upstream.auto {
                        ui.label(RichText::new("manual only").color(t.text_dim));
                    }
                });
                let changes = upstream.behind.map_or_else(|| "New changes: unknown".to_owned(), |n| plural(n, "new change", "new changes"));
                ui.label(match &upstream.cutoff_date {
                    Some(date) => format!("{changes} since {date}"),
                    None => changes,
                });
                if upstream.auto && upstream.behind.is_some_and(|behind| upstream.walked < behind) {
                    ui.label(RichText::new(format!("Previewed the oldest {} of them", upstream.walked)).color(t.text_dim));
                }
                if let Some(error) = &upstream.error {
                    ui.add(Label::new(RichText::new(error).color(t.danger)).wrap());
                }
            });
        }
    });
}

/// Returns a clicked pull request link.
fn run_cards(ui: &mut Ui, runs: &[Run], t: &Tokens) -> Option<String> {
    let mut open = None;
    ui.horizontal_wrapped(|ui| {
        for run in runs {
            card(ui, t, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(&run.name);
                    ui.label(RichText::new(&run.branch).color(t.text_dim).monospace());
                });
                let counts = run.counts.by_category();
                for category in Category::ALL {
                    let mut text = format!("{}: {}", category.label(), counts[category as usize]);
                    if category == Category::Review && run.counts.failed_tests > 0 {
                        text += &format!(" ({} failed tests)", run.counts.failed_tests);
                    }
                    badge(ui, &text, category, t);
                }
                if let Some(url) = &run.pr {
                    if ui.link("Draft pull request").on_hover_text(url).clicked() {
                        open = Some(url.clone());
                    }
                } else {
                    ui.label(RichText::new("No draft pull request").color(t.text_dim));
                }
            });
        }
    });
    open
}

fn parts_view(ui: &mut Ui, listing: &Listing, filter: &mut Filter, t: &Tokens) {
    widgets::heading(ui, "Affected parts of the code", Profile::Editor, true);
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        for part in &listing.parts {
            let selected = filter.part.as_deref() == Some(part.name.as_str());
            let size = vec2(ui.available_width(), PILL_TAB_HEIGHT);
            if widgets::selection(ui, &part.name, selected, SelectionStyle::Pill, Some(size)).clicked() {
                filter.part = (!selected).then(|| part.name.clone());
            }
            ui.horizontal_wrapped(|ui| {
                for category in Category::ALL.into_iter().filter(|c| part.counts[*c as usize] > 0) {
                    badge(ui, &format!("{} {}", part.counts[category as usize], category.label()), category, t);
                }
            });
        }
    });
}

/// The summary and the commit table. Returns a clicked commit link.
fn changes_view(ui: &mut Ui, listing: &Listing, filter: &mut Filter, t: &Tokens) -> Option<String> {
    widgets::heading(ui, "Summary", Profile::Editor, true);
    ui.horizontal_wrapped(|ui| {
        for category in Category::ALL {
            let selected = filter.category == Some(category);
            let label = format!("{}: {}", category.label(), listing.counts[category as usize]);
            if widgets::selection(ui, &label, selected, SelectionStyle::Pill, None).clicked() {
                filter.category = (!selected).then_some(category);
            }
        }
    });
    let rows: Vec<_> = listing.changes.iter().filter(|c| filter.matches(c)).collect();
    ui.horizontal(|ui| {
        widgets::heading(ui, "Changes", Profile::Editor, true);
        ui.label(RichText::new(format!("Showing {} of {}", rows.len(), listing.changes.len())).color(t.text_dim));
        if *filter != Filter::default() && widgets::secondary_button(ui, "Show all", 0.0).clicked() {
            *filter = Filter::default();
        }
    });
    let mut open = None;
    let height = ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y;
    TableBuilder::new(ui)
        .striped(true)
        .resizable(true)
        .cell_layout(Layout::left_to_right(Align::Center))
        .column(Column::auto())
        .column(Column::auto())
        .column(Column::auto())
        .column(Column::initial(SUBJECT_WIDTH).clip(true))
        .column(Column::auto())
        .column(Column::initial(FILES_WIDTH).clip(true))
        .column(Column::remainder().clip(true))
        .header(height, |mut header| {
            for title in ["Upstream", "Date", "Commit", "Subject", "Status", "Our files", "Reason"] {
                header.col(|ui| {
                    ui.strong(title);
                });
            }
        })
        .body(|body| {
            body.rows(height, rows.len(), |mut row| {
                let change = rows[row.index()];
                row.col(|ui| {
                    ui.label(&change.repo);
                });
                row.col(|ui| {
                    ui.label(&change.commit.date);
                });
                row.col(|ui| {
                    let url = report::commit_url(&change.repo, &change.commit.sha);
                    let short = change.commit.sha.get(..10).unwrap_or(&change.commit.sha);
                    if ui.link(RichText::new(short).monospace()).on_hover_text(&url).clicked() {
                        open = Some(url);
                    }
                });
                row.col(|ui| {
                    ui.add(Label::new(&change.commit.subject).truncate());
                });
                row.col(|ui| badge(ui, change.category.label(), change.category, t));
                row.col(|ui| {
                    ui.add(Label::new(change.commit.ours.join(", ")).truncate());
                });
                row.col(|ui| {
                    let reason =
                        [change.commit.reason.as_str(), change.commit.detail.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
                    ui.add(Label::new(reason).truncate());
                });
            });
        });
    open
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
