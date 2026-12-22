//! What the files dropped on the window are: presets, LUTs, sidecars or photos.

/// Files dropped on the window that are presets rather than photos.
pub fn is_preset_file(path: &str) -> bool {
    let ext = std::path::Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    ["lcpreset", "lrtemplate", "xmp", "zip", "cube", "3dl", "look", "lmp", "mplumpack"].contains(&ext.as_str())
}

/// Formats routed through the shared LUT profile importer rather than the preset parser.
pub(crate) fn is_lut_file(path: &str) -> bool {
    std::path::Path::new(path).extension().is_some_and(|extension| ["cube", "3dl", "look"].iter().any(|kind| extension.eq_ignore_ascii_case(kind)))
}

/// Splits dropped files into presets and everything else. An `.xmp` dropped next to a photo with the
/// same name (`IMG_1.xmp` or `IMG_1.CR2.xmp` beside `IMG_1.CR2`) is that photo's sidecar, not a preset,
/// and is left out (the import reads it beside the photo). Ported from upstream LightCraft 2c85203.
pub fn split_presets(dropped: Vec<String>) -> (Vec<String>, Vec<String>) {
    let path = |p: &str| std::path::Path::new(p).to_path_buf();
    let lower = |s: Option<&std::ffi::OsStr>| s.map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let dir_of = |p: &str| path(p).parent().map(|d| d.to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem_of = |p: &str| lower(path(p).file_stem());
    let name_of = |p: &str| lower(path(p).file_name());
    let is_xmp = |p: &str| path(p).extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
    let photo_names: std::collections::HashSet<(String, String)> =
        dropped.iter().filter(|p| !is_preset_file(p)).flat_map(|p| [(dir_of(p), stem_of(p)), (dir_of(p), name_of(p))]).collect();
    let (mut presets, mut photos) = (Vec::new(), Vec::new());
    for p in dropped {
        if !is_preset_file(&p) {
            photos.push(p);
        } else if is_xmp(&p) && photo_names.contains(&(dir_of(&p), stem_of(&p))) {
            // a photo's sidecar travels with the photo
        } else {
            presets.push(p);
        }
    }
    (presets, photos)
}

#[cfg(test)]
mod tests;
