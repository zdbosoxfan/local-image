use super::*;
use image::Luma;

/// A model that answers `v` in the hole and hands the rest back, as the export composites.
fn fake(v: [f32; 3]) -> Lama {
    Lama::with(move |planes, mask, (h, w), check| {
        check()?;
        let n = h * w;
        Ok((0..3 * n).map(|i| if mask[i % n] > 0.0 { v[i / n] } else { planes[i] }).collect())
    })
}

fn flat(w: usize, h: usize, v: f32) -> Rgb {
    Frame::filled(w, h, [v; 3])
}

fn win(x: usize, y: usize, width: usize, height: usize) -> Window {
    Window { x, y, width, height }
}

fn hole_of(w: usize, h: usize, inside: impl Fn(usize, usize) -> bool) -> Vec<f32> {
    (0..w * h).map(|i| if inside(i % w, i / w) { 1.0 } else { 0.0 }).collect()
}

const NONE: &dyn Fn() -> Result<()> = &|| Ok(());

#[test]
fn the_fill_file_is_greycards() {
    // Greycard's `FILL` (`crates/greycard-ai/src/registry.rs` at 808317f7).
    assert_eq!(
        (MODEL.url, MODEL.bytes, MODEL.sha256),
        (
            "https://huggingface.co/jessolmstead/greycard-lama/resolve/935b224346521b6202d45d482b82a04b30d9c92d/big-lama-dynamic-fp32.onnx",
            209_024_270,
            "5f39f5e80b91596fd50f3227858c97912dabc0ffbd4796f21ca688529abb8771",
        )
    );
    assert_eq!(crate::Group::Remove.official(), &MODEL);
    assert!(crate::spec("big-lama").is_none(), "the fixed 512 export is gone");
}

#[test]
fn the_window_is_the_box_and_half_its_longer_side_round_it() {
    // A 100 × 60 box, 30 deep: 50 each side, 200 × 160, both multiples of 8.
    assert_eq!(window(win(1000, 1000, 100, 60), 30.0, 8000, 6000), win(950, 950, 200, 160));
    // A small one gets the least margin.
    assert_eq!(window(win(500, 500, 10, 10), 5.0, 8000, 6000), win(468, 468, 80, 80));
    // A long thin stroke, 3000 by 20 and 10 deep: not 1500 each side, the least margin.
    assert_eq!(window(win(2000, 2000, 3000, 20), 10.0, 8000, 6000), win(1968, 1968, 3064, 88));
    // 101 × 37 with margins of 50: 201 × 137, rounded to 208 × 144, grown on the far side.
    assert_eq!(window(win(1000, 2000, 101, 37), 50.0, 8000, 6000), win(950, 1950, 208, 144));
}

#[test]
fn a_hole_at_the_frame_edge_keeps_its_window_inside_the_frame() {
    // At the bottom right corner: the window grows inward instead.
    let w = window(win(7950, 5970, 50, 30), 15.0, 8000, 6000);
    assert_eq!((w.x + w.width, w.y + w.height), (8000, 6000));
    assert_eq!((w.width % 8, w.height % 8), (0, 0));
    assert!(w.x <= 7950 - 32 && w.y <= 5970 - 32);
    // At the top left.
    assert_eq!(window(win(0, 0, 40, 40), 20.0, 8000, 6000), win(0, 0, 72, 72));
    // A frame whose side is no multiple of 8 and narrower than the window: the frame, left for
    // the mirror to pad.
    let w = window(win(10, 10, 80, 80), 40.0, 101, 6000);
    assert_eq!((w.x, w.width), (0, 101));
}

#[test]
fn a_window_past_the_cap_is_tiled() {
    // A window of 6000 × 4000, as a shallow stroke across a 45 MP frame makes: seven across and
    // five down, each within the cap and a multiple of 8, covering it, neighbours overlapping.
    let (xs, ys) = (spans(6000, MAX), spans(4000, MAX));
    assert_eq!((xs.len(), ys.len()), (7, 5));
    for (s, len) in [(&xs, 6000), (&ys, 4000)] {
        assert!(s.iter().all(|&(at, size)| size <= MAX && size % 8 == 0 && at + size <= len));
        assert_eq!((s[0].0, s.last().map(|t| t.0 + t.1)), (0, Some(len)));
        assert!(s.windows(2).all(|p| p[0].0 + p[0].1 >= p[1].0 + OVERLAP));
    }
    assert_eq!(spans(MAX, MAX), [(0, MAX)]);
    assert_eq!(spans(MAX + 1, MAX).len(), 2);
}

#[test]
fn the_ramps_sum_to_one_across_every_overlap() {
    for (len, max) in [(2049, MAX), (3000, MAX), (4100, MAX), (6000, MAX), (9999, MAX), (3001, 2048)] {
        let s = spans(len, max);
        for p in 0..len {
            let sum: f32 = (0..s.len()).filter(|&i| p >= s[i].0 && p < s[i].0 + s[i].1).map(|i| ramp(&s, i, p)).sum();
            assert!((sum - 1.0).abs() < 1e-5, "{len} at {p}: {sum}");
        }
    }
}

/// Each tile answers a flat value of its own in the hole: the near half of the overlap is the
/// first tile's, handed on to the second as known, and the far half ramps from the first to the
/// second; outside the hole the picture comes back untouched.
#[test]
fn tiles_blend_across_their_overlap() {
    let (w, h) = (3000, 40);
    let image = flat(w, h, 0.25);
    let hole = hole_of(w, h, |_, y| (10..30).contains(&y));
    let mut calls = 0;
    let out = tiled(&image, &hole, 2048, |tile, part| {
        calls += 1;
        let v = calls as f32;
        Ok(Frame { data: tile.data.iter().zip(part).map(|(p, &m)| if m > 0.0 { [v; 3] } else { *p }).collect(), ..tile.clone() })
    })
    .unwrap();
    assert_eq!(calls, 2);
    let s = spans(w, 2048);
    let (a, b) = (s[1].0, s[0].0 + s[0].1);
    let mid = (a + b) / 2;
    let row = 20;
    assert_eq!(out.get(a / 2, row)[0], 1.0);
    assert_eq!(out.get((b + w) / 2, row)[0], 2.0);
    for x in a..mid {
        assert_eq!(out.get(x, row)[0], 1.0, "{x}");
    }
    let mut last = 1.0;
    for x in mid..b {
        let v = out.get(x, row)[0];
        assert!(v > last && v < 2.0, "{x}: {last} to {v}");
        last = v;
    }
    assert!(last > 1.95);
    assert_eq!(out.get(a, 2), [0.25; 3]);
    assert_eq!(out.get(10, 39), [0.25; 3]);
}

#[test]
fn a_tile_without_a_hole_is_not_run() {
    let (w, h) = (5000, 64);
    let mut calls = 0;
    let out = tiled(&flat(w, h, 0.5), &hole_of(w, h, |x, _| x < 100), MAX, |tile, _| {
        calls += 1;
        Ok(tile.clone())
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(out.get(4000, 10), [0.5; 3]);
}

#[test]
fn a_holes_depth_is_how_far_its_middle_is_from_the_known() {
    // A square of 100: 50 deep, to within the chamfer's error.
    let d = depth(&hole_of(300, 300, |x, y| (100..200).contains(&x) && (100..200).contains(&y)), 300, 300);
    assert!((d - 50.0).abs() < 2.0, "{d}");
    // A stroke 20 wide however long: 10.
    let d = depth(&hole_of(3000, 100, |_, y| (40..60).contains(&y)), 3000, 100);
    assert!((d - 10.0).abs() < 1.0, "{d}");
    // A diagonal stroke, about as deep.
    let d = depth(&hole_of(400, 400, |x, y| (x as isize - y as isize).abs() < 10), 400, 400);
    assert!((6.0..=10.0).contains(&d), "{d}");
    // At the frame's edge the far side is not known: a band 30 wide along the top is 30 deep.
    let d = depth(&hole_of(200, 200, |_, y| y < 30), 200, 200);
    assert!((d - 30.0).abs() < 1.0, "{d}");
    // No hole, no depth; all hole, as deep as the window is long.
    assert_eq!(depth(&[0.0; 100], 10, 10), 0.0);
    assert_eq!(depth(&[1.0; 300], 30, 10), 30.0);
}

#[test]
fn a_deep_hole_is_filled_at_the_scale_that_brings_it_to_the_depth() {
    assert_eq!((scale_for(10.0), scale_for(DEPTH), scale_for(4.0 * DEPTH)), (1.0, 1.0, 0.25));
    // A square of 512 in a 1024 window: 256 deep, so a quarter.
    let (w, h) = (1024, 1024);
    let image = flat(w, h, 0.3);
    let hole = hole_of(w, h, |x, y| (256..768).contains(&x) && (256..768).contains(&y));
    let mut seen = (0, 0);
    let out = filled(&image, &hole, depth(&hole, w, h), MAX, |tile, part| {
        seen = tile.dimensions();
        Ok(Frame { data: tile.data.iter().zip(part).map(|(p, &m)| if m > 0.0 { [0.7; 3] } else { *p }).collect(), ..tile.clone() })
    })
    .unwrap();
    assert_eq!(seen, (256, 256));
    assert_eq!(out.dimensions(), (w, h));
    // Under the hole the answer, taken back up; outside, the window as it was.
    assert!((out.get(512, 512)[0] - 0.7).abs() < 1e-5);
    assert_eq!(out.get(100, 100), [0.3; 3]);
    assert_eq!(out.get(255, 512), [0.3; 3]);
    // A shallow one at the window's own pixels.
    let hole = hole_of(w, h, |x, y| (500..540).contains(&x) && (100..900).contains(&y));
    filled(&image, &hole, depth(&hole, w, h), MAX, |tile, _| {
        seen = tile.dimensions();
        Ok(tile.clone())
    })
    .unwrap();
    assert_eq!(seen, (w, h));
}

#[test]
fn a_shrunk_hole_keeps_every_hole_pixel() {
    let (w, h) = (64, 64);
    let mut hole = vec![0.0; w * h];
    hole[37 * w + 21] = 1.0;
    let small = shrink_hole(&hole, w, h, 16, 16);
    assert_eq!(small.iter().filter(|&&v| v > 0.0).count(), 1);
    assert_eq!(small[(37 / 4) * 16 + 21 / 4], 1.0);
}

#[test]
fn an_answer_that_changed_the_outside_is_refused() {
    let (w, h) = (64, 64);
    let input = flat(w, h, 0.8);
    let hole = hole_of(w, h, |x, y| (16..48).contains(&x) && (16..48).contains(&y));
    let answer = |inside: f32, outside: f32| Frame::from_fn(w, h, |x, y| [if hole[y * w + x] > 0.0 { inside } else { outside }; 3]);
    // A fill a little off its surround is a fill; so is a dark one in a light surround.
    assert_eq!(implausible(&input, &hole, &answer(0.6, 0.8)), None);
    assert_eq!(implausible(&input, &hole, &answer(0.0, 0.8)), None);
    // The outside not given back.
    assert!(implausible(&input, &hole, &answer(0.8, 0.79)).is_some());
    // Values past 1 go in clamped and come back so.
    assert_eq!(implausible(&flat(w, h, 1.4), &hole, &answer(0.9, 1.0)), None);
    let changed = Lama::with(|planes, _, _, _| Ok(planes.iter().map(|v| v * 0.5).collect()));
    let err = changed.fill(&input, &hole, NONE).unwrap_err();
    assert!(err.to_string().contains("cannot be right"), "{err:#}");
}

#[test]
fn the_mirror_folds_back_from_the_far_edge() {
    let folded: Vec<usize> = (0..9).map(|i| mirror(i, 5)).collect();
    assert_eq!(folded, [0, 1, 2, 3, 4, 3, 2, 1, 0]);
    assert_eq!(mirror(7, 1), 0);
    assert_eq!(mirror(40, 5), mirror(40 % 8, 5));
}

/// A tile of any size goes to the model mirrored out to a multiple of 8 of at least 32, the hole
/// mirrored with it and blanked, and comes back cut to its own size; a side over the cap is
/// refused.
#[test]
fn a_tile_is_padded_to_the_models_multiple_and_cut_back() {
    for (w, h) in [(1, 1), (5, 3), (13, 37), (32, 32), (101, 7), (MAX, 1000)] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (record, inner) = (seen.clone(), fake([0.9, 0.1, 0.5]));
        let lama = Lama::with(move |planes, mask, size, check| {
            record.lock().unwrap().push((size, planes.to_vec(), mask.to_vec()));
            (inner.infer)(planes, mask, size, check)
        });
        let image = Frame::from_fn(w, h, |x, y| [x as f32 / w as f32, y as f32 / h as f32, 0.5]);
        // the far corner, so the padding mirrors it
        let hole = hole_of(w, h, |x, y| x + 1 == w && y + 1 == h);
        let out = lama.fill(&image, &hole, NONE).unwrap();
        assert_eq!(out.dimensions(), (w, h));
        for (i, (&m, (a, b))) in hole.iter().zip(image.data.iter().zip(&out.data)).enumerate() {
            assert_eq!(*b, if m > 0.0 { [0.9, 0.1, 0.5] } else { *a }, "{w} × {h} at {i}");
        }
        let calls = seen.lock().unwrap();
        let [((ph, pw), planes, mask)] = calls.as_slice() else { panic!("one run") };
        assert_eq!((*ph, *pw), (h.next_multiple_of(8).max(32), w.next_multiple_of(8).max(32)));
        for y in 0..*ph {
            for x in 0..*pw {
                let s = mirror(y, h) * w + mirror(x, w);
                assert_eq!(mask[y * pw + x], hole[s], "{w} × {h} mask at {x}, {y}");
                let want = if hole[s] > 0.0 { 0.0 } else { image.data[s][0] };
                assert_eq!(planes[y * pw + x], want, "{w} × {h} red at {x}, {y}");
            }
        }
    }
    let err = fake([0.0; 3]).fill(&flat(MAX + 1, 8, 0.5), &vec![1.0; (MAX + 1) * 8], NONE).unwrap_err();
    assert!(err.to_string().contains("side of 1 to"), "{err:#}");
}

/// Holes at every edge and corner of the photo: each window stays inside the frame and the
/// picture outside the coverage comes back unchanged.
#[test]
fn holes_at_the_photo_edges_are_filled_and_nothing_else_changes() {
    let (w, h) = (300usize, 200usize);
    let image = Frame::from_fn(w, h, |x, y| [x as f32 / w as f32, y as f32 / h as f32, 0.3]);
    let spots = [(0, 0), (w - 3, 0), (0, h - 3), (w - 3, h - 3), (150, 0), (0, 100)];
    let mask = GrayImage::from_fn(w as u32, h as u32, |x, y| {
        let inside = spots.iter().any(|&(sx, sy)| (sx..sx + 3).contains(&(x as usize)) && (sy..sy + 3).contains(&(y as usize)));
        Luma([if inside { 255 } else { 0 }])
    });
    let out = fake([1.0, 0.0, 1.0]).run_frame(&image, &mask, NONE, &|_, _| {}).unwrap();
    for (i, (a, b)) in image.data.iter().zip(&out.data).enumerate() {
        let (x, y) = ((i % w) as u32, (i / w) as u32);
        assert_eq!(*b, if mask.get_pixel(x, y)[0] > 0 { [1.0, 0.0, 1.0] } else { *a }, "at {x}, {y}");
    }
}

#[test]
fn lama_preserves_outside_and_keeps_every_disconnected_hole() {
    let image = flat(6000, 80, 0.4);
    let mask = GrayImage::from_fn(6000, 80, |x, y| Luma([if x % 180 == 90 && y == 40 { 255 } else { 0 }]));
    assert!(regions(&mask, NONE).unwrap().len() <= 32);
    let out = fake([0.1, 0.2, 0.3]).run_frame(&image, &mask, NONE, &|_, _| {}).unwrap();
    for (i, (a, b)) in image.data.iter().zip(&out.data).enumerate() {
        if mask.as_raw()[i] == 0 {
            assert_eq!(a, b);
        } else {
            assert_eq!(*b, [0.1, 0.2, 0.3], "hole {i} was lost");
        }
    }
}

#[test]
fn lama_partial_coverage_blends_once_and_the_patch_keeps_it_for_the_compositor() {
    let image = Frame::filled(1, 3, [0.4, 0.5, 0.6]);
    let mask = GrayImage::from_raw(1, 3, vec![255, 128, 0]).unwrap();
    let lama = fake([0.0, 0.1, 0.2]);
    let out = lama.run_frame(&image, &mask, NONE, &|_, _| {}).unwrap();
    let a = 128.0 / 255.0;
    assert_eq!(out.get(0, 0), [0.0, 0.1, 0.2]);
    assert_eq!(out.get(0, 1), [0, 1, 2].map(|c| [0.4, 0.5, 0.6][c] * (1.0 - a) + [0.0, 0.1, 0.2][c] * a));
    assert_eq!(out.get(0, 2), [0.4, 0.5, 0.6]);
    let patch = lama.run_patch_frame(&image, &mask, NONE, &|_, _| {}).unwrap();
    assert_eq!(patch.get(0, 1), [0.0, 0.1, 0.2], "the compositor applies soft coverage once");
    assert_eq!(patch.get(0, 2), [0.4, 0.5, 0.6]);
}

#[test]
fn lama_rejects_bad_input_and_cancels_without_partial_output() {
    let image = flat(600, 700, 0.4);
    let mask = GrayImage::from_fn(600, 700, |x, y| Luma([if x == 300 && y == 300 { 255 } else { 0 }]));
    let lama = fake([0.0; 3]);
    assert!(lama.run_frame(&image, &GrayImage::new(1, 1), NONE, &|_, _| {}).is_err());
    assert!(lama.run_frame(&image, &GrayImage::new(600, 700), NONE, &|_, _| {}).is_err());
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let cancel_after_three = || {
        if calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 3 {
            bail!("cancelled");
        }
        Ok(())
    };
    let error = lama.run_frame(&image, &mask, &cancel_after_three, &|_, _| {}).unwrap_err();
    assert_eq!(error.to_string(), "cancelled");
}

#[test]
fn lama_readiness_requires_full_pinned_file_size() {
    let dir = std::env::temp_dir().join(format!("lama-readiness-{}", std::process::id()));
    let path = crate::model_path(&dir, &MODEL);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"partial download").unwrap();
    assert!(crate::installed_bytes(&dir, &MODEL).is_none());
    assert!(shared(&MODEL, &dir, NONE).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
