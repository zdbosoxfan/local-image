//! The object tests are ported from Greycard's `crates/greycard-ai/src/sam.rs` (GPL-3.0-or-later).

use super::*;

fn point(x: f32, y: f32, positive: bool) -> Prompt {
    Prompt::Point { x, y, positive }
}

#[test]
fn boxes_are_objects_and_clicks_go_to_the_box_they_are_in() {
    let a = Prompt::Box { x0: 0.0, y0: 0.0, x1: 0.4, y1: 0.4 };
    let b = Prompt::Box { x0: 0.5, y0: 0.5, x1: 0.9, y1: 0.9 };
    let objects = objects(&[point(0.1, 0.1, true), a, point(0.7, 0.7, false), b, point(0.45, 0.95, true), point(0.2, 0.9, false)]);
    assert_eq!(objects, vec![vec![a, point(0.1, 0.1, true)], vec![b, point(0.7, 0.7, false)], vec![point(0.45, 0.95, true), point(0.2, 0.9, false)]]);
}

#[test]
fn negatives_in_no_box_make_no_object() {
    let a = Prompt::Box { x0: 0.0, y0: 0.0, x1: 0.4, y1: 0.4 };
    assert_eq!(objects(&[a, point(0.8, 0.8, false)]), vec![vec![a]]);
    assert!(objects(&[point(0.8, 0.8, false)]).is_empty());
    assert_eq!(objects(&[point(0.8, 0.8, true)]), vec![vec![point(0.8, 0.8, true)]]);
}

/// A click and a box on a 4000 × 3000 image land where the model, which sees it stretched to its
/// 1024 square, looks; a box dragged either way is the same box.
#[test]
fn image_pixels_map_to_the_models_square_and_back() {
    let (w, h) = (4000, 3000);
    let Prompt::Point { x, y, positive } = Prompt::click(2000.5, 750.5, w, h, true) else { panic!("a click is a point") };
    assert!(positive);
    assert!((to_model(x) - 2000.5 * 1024.0 / 4000.0).abs() < 1e-3 && (to_model(y) - 750.5 * 1024.0 / 3000.0).abs() < 1e-3);
    let drag = Prompt::drag([3000.0, 2400.0], [1000.0, 600.0], w, h);
    assert_eq!(drag, Prompt::drag([1000.0, 600.0], [3000.0, 2400.0], w, h));
    let (points, labels, boxes) = prompt_tensors(&[drag, Prompt::click(10.0, 20.0, w, h, false)]);
    assert!(boxes.iter().zip([256.0, 204.8, 768.0, 819.2]).all(|(a, b)| (a - b).abs() < 1e-3), "{boxes:?}");
    assert_eq!(labels, vec![0]);
    assert!((points[0] - 2.56).abs() < 1e-4 && (points[1] - 20.0 * 1024.0 / 3000.0).abs() < 1e-4);
    // The decoder's mask over the stretched square comes back to the image's own frame: its left
    // half is the image's left half whatever the aspect.
    let mask: Vec<f32> = (0..MASK * MASK).map(|i| if i % MASK < MASK / 2 { 1.0 } else { 0.0 }).collect();
    let back = to_image(&mask, 300, 100);
    assert_eq!(back.len(), 300 * 100);
    assert!(back[50 * 300 + 140] > 0.99 && back[50 * 300 + 160] < 0.01);
}

fn embedding(v: f32) -> Embedding {
    Embedding { high: vec![v], mid: vec![v], low: vec![v] }
}

/// Every click on the same image reuses its embedding; another image, or the same one edited,
/// is embedded again; a failed embed keeps nothing.
#[test]
fn the_embedding_is_made_once_an_image() {
    let cache = EmbedCache::new();
    let made = std::cell::Cell::new(0);
    let make = |v: f32| {
        made.set(made.get() + 1);
        Ok(embedding(v))
    };
    let first = cache.get(1, || make(1.0)).unwrap();
    let again = cache.get(1, || make(9.0)).unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(*cache.get(2, || make(2.0)).unwrap(), embedding(2.0));
    assert_eq!(*cache.get(1, || make(3.0)).unwrap(), embedding(3.0), "only the last image is kept");
    assert_eq!(made.get(), 3);
    assert!(cache.get(4, || anyhow::bail!("cancelled")).is_err());
    assert_eq!(*cache.get(1, || make(5.0)).unwrap(), embedding(3.0), "a failed embed replaces nothing");
    cache.clear();
    assert_eq!(*cache.get(1, || make(6.0)).unwrap(), embedding(6.0));
}

#[test]
fn without_the_model_there_is_no_selection() {
    let dir = std::env::temp_dir().join(format!("li-seg-sam-none-{}", std::process::id()));
    let rgba = vec![0u8; 8 * 8 * 4];
    let got = select(&dir, 1, || &rgba, 8, 8, &[point(0.5, 0.5, true)], &AtomicBool::new(false)).unwrap();
    assert!(got.is_none());
}

/// A sky preview is known by its pixels and size: the same picture again reuses its embedding,
/// and any change to it is embedded anew.
#[test]
fn a_sky_preview_is_keyed_by_its_pixels_and_size() {
    let picture: Vec<[f32; 3]> = (0..12).map(|i| [i as f32, 0.0, 255.0]).collect();
    let key = picture_key(&picture, 4, 3);
    assert_eq!(key, picture_key(&picture.clone(), 4, 3));
    assert_ne!(key, picture_key(&picture, 3, 4));
    let mut edited = picture.clone();
    edited[7][1] = 1.0;
    assert_ne!(key, picture_key(&edited, 4, 3));
}
