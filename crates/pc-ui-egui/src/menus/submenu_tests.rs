use super::*;

#[test]
fn submenu_header_is_disabled_when_every_item_is() {
    let item = |label: &str, enabled: bool| MenuItem {
        id: label.into(),
        label: label.into(),
        path: vec!["File".into(), "Export".into()],
        shortcut: None,
        enabled,
        checked: None,
        color: None,
        tooltip: None,
    };
    let (off, on, sep) = (item("Off", false), item("On", true), item("---", true));
    assert!(!submenu_enabled(&[]));
    assert!(!submenu_enabled(&[&off, &sep]));
    assert!(submenu_enabled(&[&off, &on]));
}
