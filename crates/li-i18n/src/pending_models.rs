//! Model download, masking status and on-device model strings awaiting translation (owner:
//! translation work paused). New strings go on this list; remove entries as their translations
//! land in `catalogs/library`. The gap report in `tests.rs` reads it.

/// The model sheet, the masking status line and the on-device model list (2026-12-02).
pub const PENDING_MODEL_UI_TRANSLATIONS: &[&str] = &[
    "Download the {model} model?",
    "{label} is installed.",
    "{size} from {host}.",
    "Licence: {licence}, not Local Image's. Downloading it means accepting its terms.",
    "Read the licence",
    "Kept in {dir} (Preferences › AI › On-device Tools).",
    "You can close this: the download continues.",
    "This build can't download the model yet.",
    "Better with {model} ({size})",
    "The {label} download stopped.",
    "The {label} download failed: {error}",
    "{label} is ready",
    "Downloading {model}: {done} of {total} MB",
    "Finding the {name}…",
    "Click to add, right-click to exclude, or drag a box; Esc to finish",
    "Click to add sky, right-click to remove; Esc to finish",
    "Right-click to remove sky (adding needs the Object model); Esc to finish",
    "{name} found on {provider} in {secs} s",
    "{name} found on {provider} in {secs} s (on CPU, slower)",
    "{name} found.",
    "No {name} found in this photo.",
    "Mask: {message}",
    "Without the {model} model this component masks nothing. Preferences › AI › On-device Tools downloads it.",
    "Needs the {model} model ({size}, downloaded on first use)",
    "Download all masking models",
    "{size} in all",
    "Old model files",
    "Earlier versions downloaded these models; the current ones replaced them.",
    "Remove old model files",
    "old model files",
    "mask",
    "Nothing placed",
];
