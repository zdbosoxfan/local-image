use super::*;

#[test]
fn subject_matting_runs_only_for_refined_subject_masks() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, SegMask};
    let mut mask = Mask {
        refine: 100.0,
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Subject { seg: Some(SegMask::from_logits(4, &[12.0; 16])) },
        }],
        ..Default::default()
    };
    assert!(lightcraft_pipeline::masks::uses_subject_matting(&mask));
    mask.refine = 0.0;
    assert!(!lightcraft_pipeline::masks::uses_subject_matting(&mask));
    mask.refine = 100.0;
    mask.components[0].shape = MaskShape::DepthRange { lo: 0.2, hi: 0.8, feather: 0.1, seg: None };
    assert!(!lightcraft_pipeline::masks::uses_subject_matting(&mask));
    mask.components[0].shape = MaskShape::Full;
    assert!(!lightcraft_pipeline::masks::uses_subject_matting(&mask));
}

#[test]
fn capture_source_cache_reuses_upload_and_invalidates_parameters() {
    let gpu_device = crate::test_device().unwrap_or_else(|| panic!("real GPU required: {:?}", crate::unavailable_reason()));
    let gpu = &*gpu_device;
    let _scope = crate::ctx::RenderScope::new(gpu);
    let errors = crate::ctx::ErrorScopes::push(gpu);
    let mut cx = Cx::new(gpu);
    let stages = GpuStages::default();
    let src = Arc::new(lightcraft_scenes::demo_library()[3].render(73, 49));
    let p = CaptureParams { sigma: 0.8, ..Default::default() };
    let original = stages.source(&mut cx, &src, None, &SourceInfo::default());
    let sharp = stages.source(&mut cx, &src, Some(p), &SourceInfo::default());
    assert!(!Arc::ptr_eq(&original, &sharp));
    assert!(Arc::ptr_eq(&sharp, &stages.source(&mut cx, &src, Some(p), &SourceInfo::default())));
    assert!(Arc::ptr_eq(&original, &stages.source(&mut cx, &src, None, &SourceInfo::default())));
    assert!(Arc::ptr_eq(&sharp, &stages.source(&mut cx, &src, Some(p), &SourceInfo::default())), "off/on reuses the same capture result");
    assert_eq!(stages.bytes(), 73 * 49 * 3 * 4 * 2, "upload and sharpened source counted once");
    let changed = stages.source(&mut cx, &src, Some(CaptureParams { threshold: 0.8, ..p }), &SourceInfo::default());
    assert!(!Arc::ptr_eq(&sharp, &changed), "parameter change reruns capture");
    assert!(Arc::ptr_eq(&original, &stages.source(&mut cx, &src, None, &SourceInfo::default())), "capture change preserves the original upload");
    let new_src = Arc::new((*src).clone());
    let new_upload = stages.source(&mut cx, &new_src, None, &SourceInfo::default());
    assert!(!Arc::ptr_eq(&original, &new_upload), "decoder source identity invalidates upload");
    assert_eq!(stages.bytes(), 73 * 49 * 3 * 4);
    stages.clear();
    assert_eq!(stages.bytes(), 0);
    cx.flush();
    assert!(errors.pop().is_none());
    assert!(!crate::ctx::failed());
}

#[test]
fn coverage_mask_matches_per_pixel_decision() {
    use lightcraft_develop::{EmbeddedLens, EmbeddedWarp};
    let lens = EmbeddedLens {
        warp: Some(EmbeddedWarp {
            fisheye: false,
            planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002]; 3],
            center: lightcraft_geom::Point::new(0.52, 0.48),
            radius: 0.6,
        }),
        vignette: None,
        radial: None,
    };
    let mut s = DevelopSettings::default();
    s.optics.lens_profile = true;
    s.optics.distortion = -40.0;
    s.geometry.horizontal = -15.0;
    s.geometry.rotate = 3.0;
    for orientation in [Orientation::Normal, Orientation::Rotate270] {
        s.orientation = orientation;
        let f = lightcraft_pipeline::geometry::Frame::with_lens(900, 600, &s, true, Some(&lens));
        let wp = f.warp.as_ref().expect("warp");
        // widths that do and don't fill the last word; heights that do and don't fill the last band
        for (w, h) in [f.fit(700, 700), (333, 221), (64, 16), (1, 1)] {
            let o2t = f.out_to_oriented(w, h);
            let mask = coverage_mask(wp, &o2t, w, h);
            let words = w.div_ceil(32);
            assert_eq!(mask.len(), words * h);
            for y in 0..h {
                for x in 0..w {
                    let bit = mask[y * words + x / 32] >> (x % 32) & 1 == 1;
                    assert_eq!(bit, wp.covers(&o2t, x, y), "{orientation:?} {w}x{h}: pixel {x},{y}");
                }
                let pad = mask[y * words + words - 1] >> (w % 32);
                assert!(w.is_multiple_of(32) || pad == 0, "padding bits set");
            }
        }
    }
}

/// The perspective horizon in view: its denominator is exactly 0 on output row 75 (clamped to 1e-300) and
/// changes sign there, so the blocks around it are undecided (clamp, and division by a range that may hold
/// zero) and are decided per pixel, while blocks clear of it are filled at once.
#[test]
fn coverage_mask_with_the_horizon_in_view() {
    use lightcraft_geom::{Affine, Homography};
    let (w, h) = (900, 600);
    let mut wp = lightcraft_pipeline::optics::Warp::identity(w as f64, h as f64);
    // centred coordinates: v = (y − 300) / 450, denominator 2·v + m8, exactly 0 at y = 75.5
    let m8 = -((75.5 - 300.0) / 450.0 * 2.0);
    wp.persp_inv = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, m8]);
    wp.persp = wp.persp_inv.inverse().expect("invertible");
    let o2t = Affine::IDENTITY;
    assert_eq!(wp.block_coverage(&o2t, 0, 32, 64, 80), None, "the block holding the horizon");
    assert_eq!(wp.block_coverage(&o2t, 0, 32, 0, 16), Some(false), "beyond the horizon");
    assert_eq!(wp.block_coverage(&o2t, 448, 480, 288, 304), Some(true), "the centre");
    let mask = coverage_mask(&wp, &o2t, w, h);
    let words = w.div_ceil(32);
    let mut covered = 0;
    for y in 0..h {
        for x in 0..w {
            let bit = mask[y * words + x / 32] >> (x % 32) & 1 == 1;
            assert_eq!(bit, wp.covers(&o2t, x, y), "pixel {x},{y}");
            covered += bit as usize;
        }
    }
    assert!(covered > 0 && covered < w * h, "{covered} px covered");
}

#[test]
fn orient_map_matches_image_oriented() {
    use Orientation::*;
    let img = RgbFrame::from_fn(5, 3, |x, y| [x as f32, y as f32, 0.0]);
    for o in [Normal, Rotate90, Rotate180, Rotate270, FlipH, Transverse, FlipV, Transpose] {
        let r = img.oriented(o);
        let m = orient_map(o, 5, 3);
        for y in 0..r.height {
            for x in 0..r.width {
                let (x, y) = (x as i32, y as i32);
                let (sx, sy) = (m[0] * x + m[1] * y + m[2], m[3] * x + m[4] * y + m[5]);
                assert_eq!(r.get(x as usize, y as usize), img.get(sx as usize, sy as usize), "{o:?} at {x},{y}");
            }
        }
    }
}

/// A view draft kept on the GPU shows exactly the pixels and scopes the readback path returns,
/// for a width off the copy alignment, without and with a mask layer.
#[test]
fn view_draft_texture_matches_readback() {
    use lightcraft_develop::{LayerTools, Light, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    let mut s = DevelopSettings::default();
    s.light.exposure = 0.4;
    assert_view_draft_matches_readback(&s);
    let shape = MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(0.0, 1.0) };
    s.masks.push(Mask {
        components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }],
        tools: LayerTools { light: Some(Light { exposure: -1.0, ..Default::default() }), ..Default::default() },
        ..Default::default()
    });
    assert_view_draft_matches_readback(&s);
}

fn assert_view_draft_matches_readback(s: &DevelopSettings) {
    let gpu_device = crate::test_device().unwrap_or_else(|| panic!("real GPU required: {:?}", crate::unavailable_reason()));
    let gpu = &*gpu_device;
    let (w, h) = (1030, 1001);
    let src = Arc::new(lightcraft_scenes::demo_library()[3].render(w, h));
    let info = SourceInfo::default();
    let req = RenderRequest { quality: lightcraft_pipeline::Quality::Draft, ..RenderRequest::fit(w, h) };
    let stages = GpuStages::default();
    let _scope = crate::ctx::RenderScope::new(gpu);
    let errors = crate::ctx::ErrorScopes::push(gpu);
    let read = render(gpu, &src, &info, s, &req, None, None).expect("readback render");
    let kept = render(gpu, &src, &info, s, &RenderRequest { to_texture: true, ..req.clone() }, Some(&stages), None).expect("texture render");
    assert!(kept.on_gpu() && !read.on_gpu());
    assert_eq!((kept.image.width, kept.image.height), (read.image.width, read.image.height));
    let (a, b) = (&kept.histogram, &read.histogram);
    assert_eq!((&a.r, &a.g, &a.b, &a.luma, a.total), (&b.r, &b.g, &b.b, &b.luma, b.total));
    assert!(kept.vectorscope == read.vectorscope, "the draft's vectorscope is the readback's");

    let tex = stages.view_texture().expect("view texture");
    // egui-wgpu draws native textures without sRGB decoding: an sRGB format darkens the draft
    assert_eq!(tex.format(), wgpu::TextureFormat::Rgba8Unorm, "egui-wgpu samples the view texture as stored");
    let (tw, th) = (tex.width() as usize, tex.height() as usize);
    let stride = tw.next_multiple_of(64);
    let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (stride * th * 4) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = gpu.encoder();
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride as u32 * 4), rows_per_image: None },
        },
        tex.size(),
    );
    gpu.submit([enc.finish()]);
    staging.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap_or_else(|e| panic!("map: {e}")));
    gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).unwrap_or_else(|e| panic!("poll: {e}"));
    let bytes = staging.slice(..).get_mapped_range().unwrap_or_else(|e| panic!("mapped range: {e:?}")).to_vec();
    let shown: Vec<[u8; 4]> = bytes.as_chunks::<4>().0.chunks(stride).flat_map(|row| row[..tw].iter().copied()).collect();
    assert!(shown == read.image.data, "the view texture holds the readback pixels");
    assert!(errors.pop().is_none());
    assert!(!crate::ctx::failed());
}

/// Mask shapes without a kernel match the CPU, and only the planes a shape reads are copied back
/// for it: none for a stored segmentation.
#[test]
fn host_mask_shapes_copy_back_only_what_they_read() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, SegMask};
    let gpu_device = crate::test_device().unwrap_or_else(|| panic!("real GPU required: {:?}", crate::unavailable_reason()));
    let gpu = &*gpu_device;
    let _scope = crate::ctx::RenderScope::new(gpu);
    let errors = crate::ctx::ErrorScopes::push(gpu);
    let src = lightcraft_scenes::demo_library()[3].render(96, 64);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(96, 64);
    // the left half selected
    let logits: Vec<f32> = (0..16).map(|i| if i % 4 < 2 { 6.0 } else { -6.0 }).collect();
    let seg = SegMask::from_logits(4, &logits);
    let object =
        MaskShape::Object { hint: Vec::new(), exclude: Vec::new(), boxes: Vec::new(), seg: Some(seg.clone()), detail: Vec::new(), edge: 0.0 };
    for (label, shape, copied) in [
        ("subject", MaskShape::Subject { seg: Some(seg) }, (false, false)),
        ("object", object, (false, true)),
        ("sky estimate", MaskShape::Sky { seg: None, hint: Vec::new(), exclude: Vec::new() }, (true, true)),
    ] {
        let components = vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }];
        let s = DevelopSettings { masks: vec![Mask { components, ..Default::default() }], ..Default::default() };
        let plan = lightcraft_pipeline::plan(&src, &info, &s, &req);
        let (w, h) = (plan.w, plan.h);
        let img = plan.frame.sample(&src, w, h);
        let lin = gpu.upload(rgb_words(&img));
        let mut cx = Cx::new(gpu);
        let prep = prepare(&mut cx, &lin, &plan, &req, &mut Planes::default(), info.sensor_scale);
        let mut host = Host::default();
        let (alpha, _) = masks(&mut cx, &lin, &prep, &plan, &mut host, &info);
        assert_eq!((host.lin.is_some(), host.log_l.is_some()), copied, "{label}");
        let got = cx.read_plane(&alpha.expect("a spatial mask"), w, h);
        let log_l = cx.read_plane(&prep.log_l, w, h);
        let want = lightcraft_pipeline::masks::evaluate_one(&s.masks[0], &plan.frame, w, h, &img, &log_l, s.light.exposure as f32);
        assert!(got.data.iter().zip(&want.data).all(|(g, c)| (g - c).abs() < 1e-6), "{label} differs from the CPU");
    }
    assert!(errors.pop().is_none());
    assert!(!crate::ctx::failed());
}

#[test]
fn final_gpu_gaussian_host_taps_match_cpu_policy() {
    // Check the existing conv_h/conv_v shader's centre/pair host layout without a device run.
    // Device acceptance is intentionally deferred to the owner's merged run.
    for sigma in [0.3, 0.5, 1.0, 2.0, 4.0] {
        let taps = sampled_gaussian_taps(sigma);
        let kernel = li_raster::blur::gaussian_kernel(sigma);
        assert_eq!(taps, &kernel[kernel.len() / 2..]);
        let mass = taps[0] + 2.0 * taps.iter().skip(1).sum::<f32>();
        assert!((mass - 1.0).abs() < 1e-6);
    }
    assert!(sampled_gaussian_taps(0.5)[0] < 0.8);
    assert_eq!(li_raster::blur::FINE_SIGMA, 2.0);
}

#[test]
fn develop_gaussian_host_plan_matches_cpu_policy() {
    use li_raster::blur::{GaussianPlan, GaussianPolicy};
    use lightcraft_pipeline::blur::plan;
    assert_eq!(plan(0.3), GaussianPlan::Identity);
    assert_eq!(plan(0.5), GaussianPlan::Boxes([1, 0, 0]));
    assert_eq!(plan(0.8), GaussianPlan::Boxes([0, 0, 1]));
    assert_eq!(plan(2.0), GaussianPlan::Boxes([1, 1, 2]));
    for sigma in [0.0, 0.3, 0.5, 0.8, 1.0, 2.0, 4.0, 12.0] {
        assert_eq!(plan(sigma), GaussianPolicy::Boxes.plan(sigma));
    }
    assert_eq!(GaussianPolicy::Sampled.plan(0.5), GaussianPlan::Sampled, "Library/editor default remains sampled");
}
