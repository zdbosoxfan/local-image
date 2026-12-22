//! Keeps the Mac awake and the app out of App Nap while a Library job runs.

use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// The Library's keep-awake service. The activity (which also stops idle system sleep) lasts as
/// long as its token is held.
pub fn service() -> lightcraft_ui_egui::KeepAwakeFn {
    let mut activity = None;
    Box::new(move |needed| {
        if needed {
            activity.get_or_insert_with(|| {
                let reason = NSString::from_str(li_i18n::tl!("Exporting, importing or building previews"));
                NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &reason)
            });
        } else {
            activity = None;
        }
    })
}
