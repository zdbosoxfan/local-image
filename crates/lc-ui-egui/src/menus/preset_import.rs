//! The toast for File ▸ Import Profiles & Presets…: one message for both halves, since a second
//! toast would replace the first.

use serde_json::Value;

/// The toast text and whether anything failed (an error toast), or `None` when there is nothing to
/// say. `profiles` is `profile.import`'s result, `None` when no LUTs were picked; `presets` is
/// `preset.import`'s, `None` when no preset files were picked or the command failed.
pub(super) fn toast(profiles: Option<&Result<Value, String>>, presets: Option<&Value>) -> Option<(String, bool)> {
    let mut parts: Vec<String> = Vec::new();
    // `name: reason` for each file that couldn't be imported
    let mut problems: Vec<String> = Vec::new();
    match profiles {
        Some(Ok(v)) => {
            let profiles = v["imported"].as_array().map_or(0, Vec::len);
            if profiles > 0 {
                parts.push(li_i18n::tr_format!(
                    "Imported {profiles} profile{} (Profile browser ▸ their groups)",
                    if profiles == 1 { "" } else { "s" },
                    profiles = profiles
                ));
            }
            problems.extend(v["failed"].as_array().into_iter().flatten().map(|f| {
                let name = f.get(0).and_then(Value::as_str).unwrap_or_default();
                let reason = f.get(1).and_then(Value::as_str).unwrap_or_default();
                format!("{name}: {reason}")
            }));
        }
        Some(Err(e)) => problems.push(e.clone()),
        None => {}
    }
    if let Some(v) = presets {
        let n = v["imported"].as_array().map_or(0, Vec::len);
        let failed = v["failed"].as_array().map_or(0, Vec::len);
        let profile_news = !parts.is_empty() || !problems.is_empty();
        let msg = match (n, failed) {
            // a zip of LUTs only: the profile half already says what happened
            (0, 0) if profile_news => None,
            (0, 0) => Some("No new presets".to_string()),
            (n, 0) => Some(li_i18n::tr_format!("Imported {n} preset{}", if n == 1 { "" } else { "s" }, n = n)),
            (n, f) => Some(li_i18n::tr_format!(
                "Imported {n} preset{}, {f} file{} not readable",
                if n == 1 { "" } else { "s" },
                if f == 1 { "" } else { "s" },
                f = f,
                n = n
            )),
        };
        if let Some(mut msg) = msg {
            // settings with no counterpart here (the other editor's profiles, masks…)
            let mut skipped: Vec<&str> = v["imported"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|i| i["unmapped"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .collect();
            skipped.sort_unstable();
            skipped.dedup();
            if !skipped.is_empty() {
                let names: Vec<&str> = skipped.iter().take(3).copied().collect();
                msg += &format!(" — not carried over: {}{}", names.join(", "), if skipped.len() > 3 { "…" } else { "" });
            }
            parts.push(msg);
        }
    }
    let mut msg = parts.join(" · ");
    if !problems.is_empty() {
        let detail = format!("{}{}", problems.iter().take(2).cloned().collect::<Vec<_>>().join("; "), if problems.len() > 2 { "…" } else { "" });
        if msg.is_empty() {
            msg = format!("Import failed: {detail}");
        } else {
            msg += &li_i18n::tr_format!(" · {} failed: {}", problems.len(), detail);
        }
        return Some((msg, true));
    }
    (!msg.is_empty()).then_some((msg, false))
}
