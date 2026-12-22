//! Text edits in progress, saved however their field is left except with Esc.
//!
//! egui reports a lost focus only to a widget that is drawn: a field whose panel, tab or dialog
//! goes away mid-edit, or whose window closes, never learns that its edit ended. So a field that
//! saves when it is left records that save while it is edited, and the app runs what is left over.

use egui::{Context, Id};
use serde_json::Value;

use crate::LightcraftApp;

/// The command that saves an edit.
#[derive(Clone)]
pub(crate) struct Save {
    pub command: &'static str,
    pub params: Value,
}

/// The edits in progress: the field, the pass it was last drawn in, and what it saves.
#[derive(Clone, Default)]
struct Unfinished(Vec<(Id, u64, Save)>);

/// Record what the field `id`, drawn in this pass, has to save (`None`: nothing).
pub(crate) fn record(ctx: &Context, id: Id, save: Option<Save>) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let list = &mut d.get_temp_mut_or_default::<Unfinished>(Id::NULL).0;
        list.retain(|(other, ..)| *other != id);
        list.extend(save.map(|save| (id, pass, save)));
    });
}

/// Take the saves of the fields that a whole pass went by without. Esc in this pass gives up the
/// rest: a field drawn in it sees the key itself, one that is not drawn never would.
fn take_left_behind(ctx: &Context) -> Vec<Save> {
    let pass = ctx.cumulative_pass_nr();
    let escaped = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let (gone, waiting) = ctx.data_mut(|d| {
        let list = &mut d.get_temp_mut_or_default::<Unfinished>(Id::NULL).0;
        let (gone, mut kept): (Vec<_>, Vec<_>) = std::mem::take(list).into_iter().partition(|(_, at, _)| at + 1 < pass);
        if escaped {
            kept.clear();
        }
        *list = kept;
        (gone, !list.is_empty())
    });
    if waiting {
        // the pass that finds the field gone has to come, whatever else happens
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    gone.into_iter().map(|(.., save)| save).collect()
}

impl LightcraftApp {
    /// Save the edits whose field is no longer drawn and, when the window is closing, every edit
    /// in progress. Runs before layout: the host draws some fields (its Preferences) outside
    /// [`LightcraftApp::ui`], so only the next pass can tell that a field was not drawn.
    pub(crate) fn save_edits_left_behind(&mut self, ctx: &Context) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.save_unfinished_edits(ctx);
            return;
        }
        for save in take_left_behind(ctx) {
            self.run_save(ctx, save);
        }
    }

    /// Save every edit in progress, its field drawn or not.
    pub(crate) fn save_unfinished_edits(&mut self, ctx: &Context) {
        let unfinished = ctx.data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<Unfinished>(Id::NULL)));
        for (.., save) in unfinished.0 {
            self.run_save(ctx, save);
        }
    }

    pub(crate) fn run_save(&mut self, ctx: &Context, save: Save) {
        if let Err(e) = self.run(save.command, save.params) {
            self.toast_error(ctx, e);
        }
    }
}
