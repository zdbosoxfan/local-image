use photocraft_paint::presets;

#[test]
fn builtin_names_and_groups_are_nonempty() {
    let presets = presets::builtin();
    for p in &presets {
        assert!(!p.name.is_empty());
        assert!(!p.group.is_empty());
    }
}

#[test]
fn builtin_contains_expected_presets() {
    let presets = presets::builtin();
    for name in ["Hard Round", "Soft Round", "Hard Pencil", "Watercolor Wet Edges", "Spatter", "Dual Grain"] {
        assert!(presets::find(&presets, name).is_some(), "missing {name}");
    }
}

#[test]
fn find_is_case_insensitive() {
    let presets = presets::builtin();
    let a = presets::find(&presets, "hard round").map(|p| p.name.clone());
    let b = presets::find(&presets, "HARD ROUND").map(|p| p.name.clone());
    assert!(a.is_some() && b.is_some());
    assert_eq!(a, b);
}

#[test]
fn find_missing_name_returns_none() {
    let presets = presets::builtin();
    assert!(presets::find(&presets, "Definitely Not A Brush").is_none());
}

#[test]
fn builtin_brush_settings_are_in_range() {
    let presets = presets::builtin();
    for p in &presets {
        let b = &p.brush;
        let finite = [
            ("size", b.size),
            ("spacing", b.spacing),
            ("hardness", b.hardness),
            ("angle", b.angle),
            ("roundness", b.roundness),
            ("flow", b.flow),
            ("opacity", b.opacity),
            ("build_up_rate", b.build_up_rate),
        ];
        for (field, value) in finite {
            assert!(value.is_finite(), "{} {field}", p.name);
        }
        assert!(b.size > 0.0, "{} size <=0", p.name);
        assert!((0.0..=1.0).contains(&b.hardness), "{} hardness {}", p.name, b.hardness);
        assert!(b.spacing >= 0.0, "{} spacing {}", p.name, b.spacing);
        assert!((0.0..=1.0).contains(&b.roundness), "{} roundness {}", p.name, b.roundness);
    }
}

#[test]
fn find_returns_reference_with_expected_group() {
    let presets = presets::builtin();
    let group_of = |name: &str| presets::find(&presets, name).map(|p| p.group.as_str());

    assert_eq!(group_of("Hard Round"), Some("General"));
    assert_eq!(group_of("Chalk"), Some("Dry Media"));
    assert_eq!(group_of("Watercolor Wet Edges"), Some("Wet Media"));
    assert_eq!(group_of("Spatter"), Some("Special Effects"));
}
