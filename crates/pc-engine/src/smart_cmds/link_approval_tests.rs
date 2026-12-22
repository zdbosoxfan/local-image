use super::*;
#[test]
fn loaded_link_needs_explicit_relink_before_reading() {
    let path = std::env::temp_dir().join(format!("li-untrusted-link-{}.png", std::process::id()));
    std::fs::write(&path, [1, 2, 3]).unwrap();
    let path = path.to_string_lossy().to_string();
    let source = SmartSource::Linked { path: path.clone() };
    assert!(source_bytes(&Metadata::default(), &source).is_none());
    approve_link(&path).unwrap();
    assert!(source_bytes(&Metadata::default(), &source).is_some());
    std::fs::remove_file(path).unwrap();
}
