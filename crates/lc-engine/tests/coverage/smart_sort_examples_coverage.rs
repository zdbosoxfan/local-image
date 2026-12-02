use lightcraft_engine::smart_sort::examples;

#[test]
fn exemplar_prototype_single_embedding_returns_normalized() {
    let e = [3.0, 4.0];
    let p = examples::exemplar_prototype(&[&e]).unwrap();
    assert_eq!(p.len(), 2);
    assert!((p[0] - 0.6).abs() < 1e-6);
    assert!((p[1] - 0.8).abs() < 1e-6);
}

#[test]
fn exemplar_prototype_returns_none_for_non_finite_inputs() {
    let nan = [f32::NAN, 0.0];
    let inf = [f32::INFINITY, 1.0];
    assert!(examples::exemplar_prototype(&[&nan]).is_none());
    assert!(examples::exemplar_prototype(&[&inf]).is_none());

    let a = [1.0, f32::NAN];
    let b = [2.0, 3.0];
    assert!(examples::exemplar_prototype(&[&a, &b]).is_none());
}

#[test]
fn suggest_name_ignores_unsorted_and_empty_keywords() {
    let keywords = vec![vec!["Unsorted".to_string(), "".to_string(), " ".to_string()], vec!["unsorted".to_string()]];
    assert_eq!(examples::suggest_name(&keywords), "New Folder");
}
