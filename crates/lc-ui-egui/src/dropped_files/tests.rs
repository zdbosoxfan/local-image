#[test]
fn photo_sidecars_are_not_presets() {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let dropped = v(&["/a/IMG_1.CR2", "/a/IMG_1.xmp", "/a/IMG_2.jpg", "/a/IMG_2.jpg.XMP", "/a/Look.xmp", "/b/IMG_1.xmp"]);
    let (presets, photos) = super::split_presets(dropped);
    assert_eq!(photos, v(&["/a/IMG_1.CR2", "/a/IMG_2.jpg"]));
    assert_eq!(presets, v(&["/a/Look.xmp", "/b/IMG_1.xmp"]));
}

#[test]
fn dropped_presets_are_told_apart_from_photos() {
    for p in [
        "/a/Look.lrtemplate",
        "/a/b.XMP",
        "/a/pack.zip",
        "/a/x.lcpreset",
        "/a/Magic Hour.mplumpack",
        "/a/Pop.lmp",
        "/a/Bundle.LMP",
        "/a/Warm.cube",
        "/a/Drone.3DL",
        "/a/Final.LOOK",
    ] {
        assert!(super::is_preset_file(p), "{p}");
    }
    for p in ["/a/IMG_1.CR2", "/a/b.dng", "/a/c.jpg", "/a/folder"] {
        assert!(!super::is_preset_file(p), "{p}");
    }
}
