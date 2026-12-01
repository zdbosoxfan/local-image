use photocraft_algo::wideangle::*;

#[test]
fn wide_model_parse_all_valid_variants() {
    assert_eq!(WideModel::parse("auto"), Some(WideModel::Auto));
    assert_eq!(WideModel::parse("fisheye"), Some(WideModel::Fisheye));
    assert_eq!(WideModel::parse("perspective"), Some(WideModel::Perspective));
    assert_eq!(WideModel::parse("fullSpherical"), Some(WideModel::FullSpherical));
    assert_eq!(WideModel::parse("spherical"), Some(WideModel::FullSpherical));
}

#[test]
fn wide_model_parse_invalid_returns_none() {
    assert_eq!(WideModel::parse(""), None);
    assert_eq!(WideModel::parse("foo"), None);
    assert_eq!(WideModel::parse("AUTO"), None);
    assert_eq!(WideModel::parse(" fullSpherical"), None);
    assert_eq!(WideModel::parse("fullSpherical "), None);
}

#[test]
fn camera_perspective_behind_returns_none() {
    let cam = Camera { model: WideModel::Perspective, f: 100.0, c: [0.0, 0.0], size: [100.0, 100.0] };
    let behind = [0.0, 0.0, -1.0];
    assert_eq!(cam.pixel(behind), None);
    let zero_z = [0.0, 0.0, 0.0];
    assert_eq!(cam.pixel(zero_z), None);
}

#[test]
fn camera_fisheye_zero_direction_returns_center() {
    let cam = Camera { model: WideModel::Fisheye, f: 100.0, c: [50.0, 60.0], size: [200.0, 200.0] };
    let center = cam.pixel([0.0, 0.0, 1.0]).unwrap();
    assert!((center[0] - 50.0).abs() < 1e-9 && (center[1] - 60.0).abs() < 1e-9);
    let small = cam.pixel([1e-13, 1e-13, 1.0]).unwrap();
    assert!((small[0] - 50.0).abs() < 1e-9 && (small[1] - 60.0).abs() < 1e-9);
}

#[test]
fn camera_ray_is_unit_vector() {
    let cameras = [
        Camera { model: WideModel::Perspective, f: 100.0, c: [300.0, 200.0], size: [600.0, 400.0] },
        Camera { model: WideModel::Fisheye, f: 106.6667, c: [240.0, 160.0], size: [480.0, 320.0] },
        Camera { model: WideModel::FullSpherical, f: 1.0, c: [400.0, 200.0], size: [800.0, 400.0] },
    ];
    for cam in &cameras {
        for (x, y) in [(0.0, 0.0), (cam.c[0], cam.c[1]), (cam.size[0] - 1.0, cam.size[1] - 1.0), (123.4, 234.5)] {
            let ray = cam.ray(x, y);
            let len = (ray[0] * ray[0] + ray[1] * ray[1] + ray[2] * ray[2]).sqrt();
            assert!((len - 1.0).abs() < 1e-9, "model {:?}, len {}", cam.model, len);
        }
    }
}

#[test]
fn wide_mesh_triangles_count_and_indices() {
    let nx = 3;
    let ny = 2;
    let w1 = nx + 1;
    let nv = w1 * (ny + 1);
    let verts: Vec<([f64; 2], [f64; 2])> = (0..nv).map(|_| ([0.0, 0.0], [0.0, 0.0])).collect();
    let mesh = WideMesh { nx, ny, verts, curves: Vec::new(), residual: 0.0 };
    let tris = mesh.triangles();
    assert_eq!(tris.len(), nx * ny * 2);
    for tri in &tris {
        assert!(tri[0] < nv && tri[1] < nv && tri[2] < nv, "index out of bounds: {:?}", tri);
        assert_ne!(tri[0], tri[1]);
        assert_ne!(tri[1], tri[2]);
        assert_ne!(tri[2], tri[0]);
    }
}

#[test]
fn wide_mesh_triangles_empty() {
    let mesh = WideMesh { nx: 0, ny: 0, verts: Vec::new(), curves: Vec::new(), residual: 0.0 };
    let tris = mesh.triangles();
    assert!(tris.is_empty());
}

#[test]
fn arc_between_identical_points_stays_on_that_point() {
    let cam = Camera { model: WideModel::Perspective, f: 100.0, c: [0.0, 0.0], size: [100.0, 100.0] };
    let p = [50.0, 50.0];
    let arc = cam.arc(p, p, 5);
    assert_eq!(arc.len(), 6);
    for q in &arc {
        assert!((q[0] - 50.0).abs() < 1e-6 && (q[1] - 50.0).abs() < 1e-6);
    }
}
