use super::*;
use crate::fallible::FallibleBufferAlloc;
use photocraft_doc::{GroupIsolation, Path, ShapeLayer, Subpath};
use photocraft_raster::AllocationError;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Fails its `fail_at`-th buffer, with that number as the error.
struct FailBufferAt {
    fail_at: usize,
    attempts: AtomicUsize,
}

impl FailBufferAt {
    fn new(fail_at: usize) -> Self {
        Self { fail_at, attempts: AtomicUsize::new(0) }
    }
    fn attempts(&self) -> usize {
        self.attempts.load(Relaxed)
    }
    fn attempt(&self) -> Result<(), usize> {
        let n = self.attempts.fetch_add(1, Relaxed) + 1;
        if n == self.fail_at { Err(n) } else { Ok(()) }
    }
}

impl BufferAlloc for FailBufferAt {
    type Error = usize;
    fn filled(&self, rect: Rect, color: [f32; 4]) -> Result<Buffer, usize> {
        self.attempt()?;
        Ok(Buffer::filled(rect, color))
    }
    fn copy(&self, buffer: &Buffer) -> Result<Buffer, usize> {
        self.attempt()?;
        Ok(buffer.clone())
    }
}

fn clipped(mut layer: Layer) -> Layer {
    layer.clipped = true;
    layer
}

/// Effects, clipping groups, a mixed pass-through group, a nonisolated group with an adjustment
/// and an artboard. Its layers are new on every call, so no effect map of theirs is cached yet.
fn nested_document() -> Document {
    let area = Rect::new(4, 4, 24, 24);
    let invert = || Layer::new("invert", LayerContent::Adjustment(Adjustment::Invert));
    let mut doc = fx_doc(vec![Effect::DropShadow(shadow(5.0, 90.0)), stroke(2.0, StrokePosition::Outside)]);

    let mut styled = solid_layer("clipped effect", area, [0.0, 1.0, 0.0, 0.5]);
    styled.effects.items = vec![stroke(1.0, StrokePosition::Inside)];
    doc.layers.extend([clipped(styled), clipped(invert())]);

    let mut isolated = Layer::group("isolated", vec![solid_layer("inner", area, [0.0, 0.5, 1.0, 1.0])]);
    isolated.blend = BlendMode::Normal;
    let mut pass_through = Layer::group("pass through", vec![solid_layer("outer", area, [1.0, 1.0, 0.0, 0.5]), isolated]);
    pass_through.opacity = 0.5;
    doc.layers.extend([pass_through, clipped(solid_layer("over group", area, [0.2, 0.2, 0.2, 0.5]))]);

    let mut nonisolated = Layer::group("nonisolated", vec![solid_layer("paint", area, [0.5, 0.0, 0.5, 0.5]), invert()]);
    nonisolated.blend = BlendMode::Normal;
    nonisolated.effects.items = vec![Effect::DropShadow(shadow(3.0, 90.0))];
    nonisolated.blend_if.set(0, [range([50, 50], [255, 255]), FULL]);
    let mut artboard = Layer::group("artboard", vec![solid_layer("board", area, [0.0, 0.0, 1.0, 0.5])]);
    let LayerContent::Group(group) = &mut nonisolated.content else { panic!("a group layer") };
    group.isolation = GroupIsolation::NonIsolated;
    let LayerContent::Group(group) = &mut artboard.content else { panic!("a group layer") };
    group.artboard = Some(photocraft_doc::Artboard::new(area));
    doc.layers.extend([nonisolated, artboard]);
    doc
}

#[test]
fn a_failed_buffer_anywhere_in_a_nested_render_stops_it() {
    let mut fail_at = 1;
    loop {
        let doc = nested_document();
        let patterns = pattern::PreparedPatterns::new(&doc.patterns, pattern::PREPARED_PATTERN_BYTES);
        let alloc = FailBufferAt::new(fail_at);
        let mut backdrop = Buffer::transparent(doc.bounds());
        let result = composite_stack(&doc.layers, &mut backdrop, &Ctx::with_alloc(&doc, &patterns, &alloc));
        if result.is_ok() {
            assert!(alloc.attempts() < fail_at, "allocation {fail_at} failed unnoticed");
            break;
        }
        assert_eq!((result, alloc.attempts()), (Err(fail_at), fail_at), "nothing is allocated after a failure");
        fail_at += 1;
    }
    assert!(fail_at > 20, "the nested document takes many buffers, not {fail_at}");
}

#[test]
fn a_failed_output_or_tile_buffer_is_reported_before_the_sink_sees_a_band() {
    let doc = Document::new("t", Size::new(512, 256), ColorMode::Rgb, SampleType::U8);
    // The band's output comes first, then its two tiles.
    for fail_at in [1, 2] {
        let alloc = FailBufferAt::new(fail_at);
        let mut delivered = 0;
        let result = render_bands_with(
            &doc,
            doc.bounds(),
            RENDER_TILE,
            &alloc,
            |n| n,
            |_| {
                delivered += 1;
                Ok(())
            },
        );
        assert_eq!((result, delivered), (Err(fail_at), 0));
    }
}

#[test]
fn a_failed_effect_shape_stops_the_render_and_is_not_cached() {
    let mut group = Layer::group("group", vec![Layer::new("fill", LayerContent::Fill(Fill::Solid(Color::BLACK)))]);
    let mut cache = Surface::new(PixelFormat::RGBA8);
    cache.fill_rect(Rect::new(12, 12, 60, 60), &[0.0, 0.0, 0.0, 1.0]);
    let mut outlined = Layer::new(
        "outlined",
        LayerContent::Shape(ShapeLayer {
            path: Path::new(vec![Subpath::polygon(&[(12.0, 12.0), (60.0, 12.0), (60.0, 60.0), (12.0, 60.0)])]),
            fill: Some(Fill::Solid(Color::BLACK)),
            cache: Some(cache),
            ..Default::default()
        }),
    );
    for layer in [&mut group, &mut outlined] {
        layer.effects.items.push(Effect::default_drop_shadow());
    }
    assert!(effect_outline(&outlined).is_some());
    for layer in [group, outlined] {
        let mut doc = Document::new("t", Size::new(512, 256), ColorMode::Rgb, SampleType::U8);
        doc.layers.push(layer);
        let alloc = FailBufferAt::new(1);
        let mut delivered = 0;
        let result = render_bands_with(
            &doc,
            doc.bounds(),
            RENDER_TILE,
            &alloc,
            |n| n,
            |_| {
                delivered += 1;
                Ok(())
            },
        );
        assert_eq!((result, delivered, alloc.attempts()), (Err(1), 0, 1), "effect shapes come before the output");

        let patterns = pattern::PreparedPatterns::new(&doc.patterns, pattern::PREPARED_PATTERN_BYTES);
        let alloc = FailBufferAt::new(1);
        let cx = Ctx::with_alloc(&doc, &patterns, &alloc);
        assert_eq!(effect_maps(&doc.layers[0], &cx).err(), Some(1));
        let built = effect_maps(&doc.layers[0], &cx).unwrap();
        let attempts = alloc.attempts();
        assert!(attempts > 1, "the retry builds the shape");
        assert!(std::sync::Arc::ptr_eq(&built, &effect_maps(&doc.layers[0], &cx).unwrap()));
        assert_eq!(alloc.attempts(), attempts, "finished maps are reused");
    }
}

#[test]
fn a_sink_error_stays_apart_from_allocation_errors() {
    let doc = doc_white(8, 8);
    let result = try_render_bands(&doc, doc.bounds(), 4, |_| Err::<(), _>("sink stopped"));
    assert_eq!(result, Err(RenderBandsError::Sink("sink stopped")));
}

#[test]
fn both_band_apis_deliver_the_same_pixels() {
    let doc = nested_document();
    let rect = Rect::new(-300, -300, 300, 300);
    let (mut aborting, mut fallible) = (Vec::new(), Vec::new());
    render_bands(&doc, rect, 1, |band| -> Result<(), ()> {
        aborting.push(band);
        Ok(())
    })
    .unwrap();
    try_render_bands(&doc, rect, 1, |band| -> Result<(), ()> {
        fallible.push(band);
        Ok(())
    })
    .unwrap();
    assert_eq!(aborting.len(), 3);
    assert!(aborting == fallible);
}

#[test]
fn a_buffer_beyond_the_address_space_is_an_error() {
    let filled = |rect| FallibleBufferAlloc.filled(rect, [0.0; 4]);
    assert_eq!(filled(Rect::new(0, 0, i32::MAX, i32::MAX)), Err(AllocationError::SizeOverflow));
    let bytes = i32::MAX as usize * (1 << 26) * std::mem::size_of::<[f32; 4]>();
    assert_eq!(filled(Rect::new(0, 0, i32::MAX, 1 << 26)), Err(AllocationError::NotEnoughMemory { bytes }));
}
