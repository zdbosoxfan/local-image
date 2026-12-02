use super::*;

fn candidate(path: &str, duplicate: Option<&str>, existing: Option<u64>) -> ImportCandidate {
    ImportCandidate { path: path.into(), duplicate: duplicate.map(str::to_string), existing, ..Default::default() }
}

/// Upstream LightCraft 3285e02: in the import review a file whose photo is in Recently Deleted
/// is checked from the start (importing it restores the photo); unchecking leaves it; other
/// duplicates stay out.
#[test]
fn trashed_duplicates_are_checked_to_be_restored() {
    let mut d = ImportDialog::new(vec![
        candidate("/a/new.jpg", None, None),
        candidate("/a/gone.jpg", Some("path"), Some(7)),
        candidate("/a/dup.jpg", Some("content"), Some(8)),
    ]);
    assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string()]);
    d.set_trashed(vec![false, true, false]);
    assert!(d.is_trashed(1) && !d.is_trashed(2));
    assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string(), "/a/gone.jpg".to_string()]);
    assert!(d.importable(1) && !d.importable(2));
    d.checked[1] = false;
    assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string()], "unchecked: left in Recently Deleted");
    d.checked[2] = true;
    assert_eq!(d.selected_paths().len(), 1, "a live duplicate never imports");
}

/// A file whose photo is only browsed (Local) comes from the scan as an ordinary candidate that
/// still names its record: offered when adding in place; copying or moving would not copy it
/// (the engine adds it where it is), so there it is left out.
#[test]
fn a_browsed_photo_is_importable_only_when_adding_in_place() {
    let mut d =
        ImportDialog::new(vec![candidate("/a/new.jpg", None, None), ImportCandidate { local: true, ..candidate("/a/browsed.jpg", None, Some(9)) }]);
    assert!(d.is_browsed(1) && d.importable(1));
    assert_eq!(d.selected_paths().len(), 2, "adding in place: not skipped");
    d.copy = true;
    assert!(!d.importable(1), "copying leaves it where it is");
    assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string()]);
    assert!(!d.is_browsed(0), "a new file isn't browsed");
    // its library twin is in Recently Deleted: still offered in place, never copied
    d.copy = false;
    d.candidates[1].duplicate = Some("content".into());
    d.set_trashed(vec![false, true]);
    assert!(d.importable(1));
    d.copy = true;
    assert!(!d.importable(1), "copying would add it where it is");
}

/// The review warns that keywords and presets skip a browsed photo only when it matters.
#[test]
fn keywords_and_presets_are_flagged_only_when_a_browsed_photo_would_skip_them() {
    let c = ImportCandidate { path: "a.png".into(), local: true, ..Default::default() };
    let mut d = ImportDialog::new(vec![c]);
    assert!(!d.options_skip_browsed(), "nothing set, nothing to skip");
    d.keywords = "beach".into();
    assert!(d.options_skip_browsed());
    d.checked[0] = false;
    assert!(!d.options_skip_browsed(), "unchecked: not imported anyway");
    d.checked[0] = true;
    d.copy = true;
    assert!(!d.options_skip_browsed(), "copying doesn't offer it");
}

/// Auto Import never restores: a photo deleted from the library stays deleted although its file
/// is still in the watched folder.
#[test]
fn auto_import_tasks_skip_deleted_photos() {
    let t = ImportTask::new(Vec::new(), json!({}), 0, false).auto();
    assert_eq!(t.params["onDeleted"], "skip");
}
