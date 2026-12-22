//! Import Data Sets refuses a file that doesn't fit the document's variables, and a refused file
//! changes nothing.

use super::*;

/// A document with `Title` (text), `Badge` (visibility) and `Photo` (pixel replacement).
fn session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 16, "height": 16})).unwrap();
    let layer = s.active().unwrap().doc.layers[0].id;
    s.execute(
        "image.variables.define",
        json!({"defs": [
            {"name": "Title", "layer": layer.0, "type": "textReplacement"},
            {"name": "Badge", "layer": layer.0, "type": "visibility"},
            {"name": "Photo", "layer": layer.0, "type": "pixelReplacement", "method": "conform"},
        ]}),
    )
    .unwrap();
    s
}

fn variables() -> Variables {
    session().active().unwrap().doc.variables.clone()
}

fn refused(csv: &str, why: &str) {
    let e = read_data_sets(&variables(), csv, ',').unwrap_err().to_string();
    assert_eq!(e, format!("This file can't be imported as data sets. {why}"), "{csv:?}");
}

#[test]
fn a_header_must_name_every_variable_once() {
    refused("Title,Badge,Photo,Extra\nx,true,a.png,y\n", "The first line lists more names than the document has variables.");
    refused("Label,Title,Badge,Photo\nn1,x,true,a.png\n", "The first line lists more names than the document has variables.");
    refused("Title,Badge\nx,true\n", "The first line lists fewer names than the document has variables.");
    // Read with the wrong delimiter, the header is one name.
    refused("Title;Badge;Photo\nx;true;a.png\n", "The first line lists fewer names than the document has variables.");
    refused("title,badge,photo\nx,true,a.png\n", "'title' in the first line is not a variable in this document.");
    refused("Title,Title,Photo\nx,y,a.png\n", "The first line names 'Title' more than once.");
}

#[test]
fn every_row_must_fill_every_column() {
    refused("Title,Badge,Photo\nx,true,a.png\ny,true\n", "Row 2 is missing a value.");
    refused("Title,Badge,Photo\nx,,a.png\n", "Row 1 is missing a value.");
    refused("DataSet,Title,Badge,Photo\nn1,x,true,\n", "Row 1 is missing a value.");
    refused("Title,Badge,Photo\nx,true,a.png\ny,true,b.png,z\n", "Row 2 has more values than the first line has names.");
}

#[test]
fn a_file_that_fits_reads_in_any_column_order() {
    let sets = read_data_sets(&variables(), "Photo,Title,Badge\n\na.png,\"Hello, world\",true\n\nb.png,Plain,false\n", ',').unwrap();
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0].name, "Data Set 1");
    assert_eq!(sets[0].get("Title"), Some(&VarValue::Text("Hello, world".into())));
    assert_eq!(sets[1].get("Badge"), Some(&VarValue::Visibility(false)));
    assert_eq!(sets[1].get("Photo"), Some(&VarValue::Pixels("b.png".into())));
    assert!(read_data_sets(&variables(), "Title,Badge,Photo\n", ',').unwrap().is_empty(), "a header alone holds no sets");
}

#[test]
fn a_column_of_set_names_is_not_checked_as_a_variable() {
    for (csv, name) in [("Data Set,Title,Badge,Photo\nn1,x,true,a.png\n", "n1"), (",Title,Badge,Photo\n,x,true,a.png\n", "Data Set 1")] {
        let sets = read_data_sets(&variables(), csv, ',').unwrap();
        assert_eq!((sets[0].name.as_str(), sets[0].values.len()), (name, 3), "{csv:?}");
    }
    // A variable of that name is a column of values.
    let mut vars = variables();
    vars.defs[0].name = "DataSet".into();
    let sets = read_data_sets(&vars, "DataSet,Badge,Photo\nx,true,a.png\n", ',').unwrap();
    assert_eq!((sets[0].name.as_str(), sets[0].get("DataSet")), ("Data Set 1", Some(&VarValue::Text("x".into()))));
}

#[test]
fn a_refused_file_leaves_the_document_and_its_history_alone() {
    let dir = std::env::temp_dir().join(format!("pc-vars-refused-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let import = |s: &mut Session, csv: &str| {
        let path = dir.join("sets.csv");
        std::fs::write(&path, csv).unwrap();
        s.execute("file.import.variableDataSets", json!({"path": path.to_string_lossy()}))
    };
    let mut s = session();
    assert_eq!(import(&mut s, "Title,Badge,Photo\nKeep,true,a.png\n").unwrap(), json!({"imported": 1}));
    let state = s.active().unwrap();
    let (before, steps) = (state.doc.clone(), state.history.past_len());
    assert!(import(&mut s, "Title,Badge,Photo\nNew,false,b.png\nShort,true\n").is_err());
    let state = s.active().unwrap();
    assert_eq!(*state.doc, *before);
    assert_eq!(state.history.past_len(), steps);
    std::fs::remove_dir_all(dir).unwrap();
}
