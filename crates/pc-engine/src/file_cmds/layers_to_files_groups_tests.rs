//! Layers to Files walks groups: every layer in a group gets a file named
//! `<prefix>_<group index>s_<index in group>_<name>`, a group gets none, and art layers and groups
//! are counted separately at each level.

use super::*;
use photocraft_doc::TextLayer;

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("photocraft-l2f-groups-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.to_string_lossy().into_owned()
}

fn text(name: &str) -> Layer {
    Layer::new(name, LayerContent::Text(TextLayer { text: name[..1].into(), ..Default::default() }))
}

/// Top to bottom: `Type` (text), group `Grp` holding `Inner`, `Hidden` (hidden), `Blue Half`,
/// `Red`, `Background`.
fn session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 20, "height": 15, "name": "l2f-test"})).unwrap();
    for name in ["Red", "Blue Half", "Hidden", "Inner"] {
        s.execute("layer.new.layer", json!({"name": name})).unwrap();
        if name == "Hidden" {
            s.execute("layer.setProps", json!({"visible": false})).unwrap();
        }
    }
    s.edit("groups", |doc, _| {
        let inner = doc.layers.pop().unwrap();
        doc.layers.push(Layer::group("Grp", vec![inner]));
        doc.layers.push(text("Type"));
        Ok(())
    })
    .unwrap();
    s
}

/// Runs the export into `dir` and returns the written paths.
fn export(s: &mut Session, dir: &str, mut params: Value) -> Result<Vec<String>> {
    params["dir"] = json!(dir);
    let r = s.execute("file.export.layersToFiles", params)?;
    Ok(r["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect())
}

fn names(paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| std::path::Path::new(p).file_name().unwrap().to_string_lossy().into_owned()).collect()
}

#[test]
fn layers_in_a_group_get_a_file_each_and_the_group_none() {
    let dir = tmp("flat");
    let files = export(&mut session(), &dir, json!({"format": "psd", "visibleOnly": false})).unwrap();
    assert_eq!(
        names(&files),
        [
            "l2f-test_0000_Type.psd",
            "l2f-test_0000s_0000_Inner.psd",
            "l2f-test_0001_Hidden.psd",
            "l2f-test_0002_Blue Half.psd",
            "l2f-test_0003_Red.psd",
            "l2f-test_0004_Background.psd",
        ]
    );
    // Inner's PSD keeps it inside Grp (Pass Through), with nothing else in the file.
    let doc = photocraft_io::import("x.psd", &std::fs::read(&files[1]).unwrap()).unwrap().document;
    assert_eq!(doc.layers.len(), 1, "{:?}", doc.layers.iter().map(|l| &l.name).collect::<Vec<_>>());
    let grp = &doc.layers[0];
    assert_eq!(grp.name, "Grp");
    assert_eq!(grp.blend, photocraft_doc::BlendMode::PassThrough);
    let children: Vec<&str> = grp.children().unwrap().iter().map(|l| l.name.as_str()).collect();
    assert_eq!(children, ["Inner"]);
}

#[test]
fn nested_groups_repeat_the_pattern_and_count_per_level() {
    let mut s = session();
    // Inside Grp, above Inner: `Deep` holding `Leaf`; above Type, a second top-level group
    // `Second` holding `Other`.
    s.edit("nest", |doc, _| {
        let grp = doc.layers.iter_mut().find(|l| l.name == "Grp").unwrap();
        grp.children_mut().unwrap().push(Layer::group("Deep", vec![text("Leaf")]));
        doc.layers.push(Layer::group("Second", vec![text("Other")]));
        Ok(())
    })
    .unwrap();
    let files = export(&mut s, &tmp("nested"), json!({"visibleOnly": false})).unwrap();
    assert_eq!(
        names(&files),
        [
            "l2f-test_0000s_0000_Other.png",
            "l2f-test_0000_Type.png",
            "l2f-test_0001s_0000s_0000_Leaf.png",
            "l2f-test_0001s_0000_Inner.png",
            "l2f-test_0001_Hidden.png",
            "l2f-test_0002_Blue Half.png",
            "l2f-test_0003_Red.png",
            "l2f-test_0004_Background.png",
        ]
    );
}

#[test]
fn a_hidden_groups_layers_follow_visible_layers_only() {
    let mut s = session();
    s.edit("hide Grp", |doc, _| {
        doc.layers.iter_mut().find(|l| l.name == "Grp").unwrap().visible = false;
        Ok(())
    })
    .unwrap();
    let files = export(&mut s, &tmp("hidden-all"), json!({"visibleOnly": false})).unwrap();
    let inner = files.iter().find(|f| f.ends_with("l2f-test_0000s_0000_Inner.png")).unwrap_or_else(|| panic!("{files:?}"));
    // Its file shows Inner although Grp is hidden in the document.
    let doc = photocraft_io::import("x.png", &std::fs::read(inner).unwrap()).unwrap().document;
    assert_eq!((doc.size.width, doc.size.height), (20, 15));
    let files = export(&mut s, &tmp("hidden-visible"), json!({"visibleOnly": true})).unwrap();
    assert_eq!(names(&files), ["l2f-test_0000_Type.png", "l2f-test_0002_Blue Half.png", "l2f-test_0003_Red.png", "l2f-test_0004_Background.png"]);
}

#[test]
fn empty_and_deep_groups_never_panic() {
    let mut s = session();
    s.edit("empty and deep", |doc, _| {
        doc.layers.push(Layer::group("Empty", Vec::new()));
        let mut deep = text("Bottom");
        for i in 0..200 {
            deep = Layer::group(format!("G{i}"), vec![deep]);
        }
        doc.layers.push(deep);
        Ok(())
    })
    .unwrap();
    let dir = tmp("deep");
    let e = export(&mut s, &dir, json!({"visibleOnly": false})).unwrap_err();
    assert!(e.to_string().contains("nested more than"), "{e}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "refused before any file is written");
    let mut s = session();
    s.edit("empty", |doc, _| {
        doc.layers.push(Layer::group("Empty", Vec::new()));
        Ok(())
    })
    .unwrap();
    let files = export(&mut s, &tmp("empty"), json!({"visibleOnly": false})).unwrap();
    // The empty group still takes group number 0000, so Grp is 0001s.
    assert_eq!(names(&files)[1], "l2f-test_0001s_0000_Inner.png");
}
