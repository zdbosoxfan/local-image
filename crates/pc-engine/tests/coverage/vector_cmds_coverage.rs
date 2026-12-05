use photocraft_engine::doc::{FillRule, PathOp};
use photocraft_engine::vector_cmds::{parse_path, path_json, shape_path};
use serde_json::json;

#[test]
fn parse_path_accepts_corner_arrays() {
    let v = json!({"subpaths":[{"closed":true,"knots":[[10.0,20.0],[30.0,40.0]]}]});
    let p = parse_path(&v).unwrap();
    assert_eq!(p.subpaths.len(), 1);
    let sub = &p.subpaths[0];
    assert_eq!(sub.knots.len(), 2);
    assert_eq!(sub.knots[0].anchor.x, 10.0);
    assert_eq!(sub.knots[0].anchor.y, 20.0);
    assert_eq!(sub.knots[0].in_ctrl.x, 10.0);
    assert_eq!(sub.knots[0].in_ctrl.y, 20.0);
    assert_eq!(sub.knots[0].out_ctrl.x, 10.0);
    assert_eq!(sub.knots[0].out_ctrl.y, 20.0);
    assert!(!sub.knots[0].smooth);
}

#[test]
fn parse_path_accepts_object_knots_with_handles() {
    let v = json!({
        "subpaths":[{
            "knots":[{"anchor":[1.0,2.0],"in":[0.0,0.0],"out":[3.0,4.0],"smooth":true}]
        }]
    });
    let p = parse_path(&v).unwrap();
    let k = &p.subpaths[0].knots[0];
    assert_eq!(k.anchor.x, 1.0);
    assert_eq!(k.anchor.y, 2.0);
    assert_eq!(k.in_ctrl.x, 0.0);
    assert_eq!(k.in_ctrl.y, 0.0);
    assert_eq!(k.out_ctrl.x, 3.0);
    assert_eq!(k.out_ctrl.y, 4.0);
    assert!(k.smooth);
}

#[test]
fn parse_path_defaults_closed_op_fill_rule() {
    let v = json!({"subpaths":[{"knots":[[0.0,0.0]]}]});
    let p = parse_path(&v).unwrap();
    assert!(p.subpaths[0].closed);
    assert!(matches!(p.subpaths[0].op, PathOp::Combine));
    assert!(matches!(p.fill_rule, FillRule::NonZero));
    assert!(!p.inverted);
}

#[test]
fn parse_path_rejects_malformed_paths() {
    for (case, v) in [
        ("missing subpaths", json!({})),
        ("missing knots", json!({"subpaths":[{"closed":true}]})),
        ("bad op", json!({"subpaths":[{"op":"bogus","knots":[[0.0,0.0]]}]})),
    ] {
        assert!(parse_path(&v).is_err(), "{case}");
    }
}

#[test]
fn parse_path_accepts_fill_rule_variants() {
    for (s, expected) in [
        ("evenodd", FillRule::EvenOdd),
        ("even-odd", FillRule::EvenOdd),
        ("even_odd", FillRule::EvenOdd),
        ("nonzero", FillRule::NonZero),
        ("unknown", FillRule::NonZero),
    ] {
        let v = json!({"subpaths":[{"knots":[[0.0,0.0]]}], "fillRule": s});
        let p = parse_path(&v).unwrap();
        match expected {
            FillRule::EvenOdd => assert!(matches!(p.fill_rule, FillRule::EvenOdd)),
            FillRule::NonZero => assert!(matches!(p.fill_rule, FillRule::NonZero)),
        }
    }
}

#[test]
fn parse_path_accepts_fill_rule_alternative_key() {
    let v = json!({"subpaths":[{"knots":[[0.0,0.0]]}], "fill_rule":"evenodd"});
    let p = parse_path(&v).unwrap();
    assert!(matches!(p.fill_rule, FillRule::EvenOdd));
}

#[test]
fn parse_path_accepts_op_aliases() {
    for (s, expected) in [
        ("combine", PathOp::Combine),
        ("add", PathOp::Combine),
        ("union", PathOp::Combine),
        ("subtract", PathOp::Subtract),
        ("minus", PathOp::Subtract),
        ("intersect", PathOp::Intersect),
        ("exclude", PathOp::Exclude),
        ("xor", PathOp::Exclude),
        ("join", PathOp::Join),
    ] {
        let v = json!({"subpaths":[{"op": s, "knots":[[0.0,0.0]]}]});
        let p = parse_path(&v).unwrap();
        match expected {
            PathOp::Combine => assert!(matches!(p.subpaths[0].op, PathOp::Combine)),
            PathOp::Subtract => assert!(matches!(p.subpaths[0].op, PathOp::Subtract)),
            PathOp::Intersect => assert!(matches!(p.subpaths[0].op, PathOp::Intersect)),
            PathOp::Exclude => assert!(matches!(p.subpaths[0].op, PathOp::Exclude)),
            PathOp::Join => assert!(matches!(p.subpaths[0].op, PathOp::Join)),
        }
    }
}

#[test]
fn path_json_round_trips() {
    let v = json!({
        "subpaths":[
            {"closed":true,"op":"combine","knots":[[0.0,0.0],[10.0,0.0],[10.0,10.0]]},
            {"closed":false,"op":"subtract","knots":[
                {"anchor":[1.0,1.0],"in":[0.0,0.0],"out":[2.0,2.0],"smooth":true}
            ]}
        ],
        "fillRule":"evenodd",
        "inverted":true
    });
    let p = parse_path(&v).unwrap();
    let j = path_json(&p);
    let p2 = parse_path(&j).unwrap();
    assert_eq!(path_json(&p), path_json(&p2));
}

#[test]
fn path_json_includes_fill_rule_and_inverted() {
    let v = json!({"subpaths":[{"knots":[[0.0,0.0]]}], "fillRule":"evenodd", "inverted":true});
    let p = parse_path(&v).unwrap();
    let j = path_json(&p);
    assert_eq!(j["fillRule"], "evenodd");
    assert_eq!(j["inverted"], true);
}

#[test]
fn shape_path_rejects_missing_geometry_and_unknown_kinds() {
    for (case, p) in [
        ("rect without rect", json!({"kind":"rect"})),
        ("ellipse without rect", json!({"kind":"ellipse"})),
        ("line without to", json!({"kind":"line","from":[0.0,0.0]})),
        ("line without from", json!({"kind":"line","to":[10.0,10.0]})),
        ("unknown kind", json!({"kind":"spiral","rect":[0.0,0.0,10.0,10.0]})),
    ] {
        assert!(shape_path(&p).is_err(), "{case}");
    }
}
