//! Bounded Local Image editability beside interoperable PSD pixels/blocks.
//! A digest binds private values to the standard record; external edits invalidate them.
use photocraft_doc::{Layer, LayerContent, PixelFormat, Rect, ShapeLayer};
use photocraft_psd::{ChannelData, Compression, LayerRecord, TaggedBlock, Version};
use serde_json::{Value, json};

pub(crate) const KEY: [u8; 4] = *b"liED";
const MAGIC: &[u8; 8] = b"LIEDIT01";
const MAX_BYTES: usize = 1 << 20;
/// Trailing zero bytes `restore` accepts after the JSON.
const MAX_PAD: usize = 3;

/// A private Local Image layer block (`liED`, `liGM`): the magic, the JSON's length (u32 BE), the
/// JSON, and a zero byte when needed to make the length even.
pub(crate) fn frame(magic: &[u8; 8], json: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(json.len() + 13);
    payload.extend_from_slice(magic);
    payload.extend_from_slice(&(json.len() as u32).to_be_bytes());
    payload.extend_from_slice(json);
    if !payload.len().is_multiple_of(2) {
        payload.push(0);
    }
    payload
}

/// The JSON of a block written by [`frame`], or `None` when the magic or length is wrong or more
/// than `max_pad` bytes, or any non-zero byte, follow the JSON.
pub(crate) fn unframe<'a>(data: &'a [u8], magic: &[u8; 8], max_pad: usize) -> Option<&'a [u8]> {
    if !data.starts_with(magic) || data.len() < 12 {
        return None;
    }
    let len = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let end = 12usize.checked_add(len)?;
    let json = data.get(12..end)?;
    if data.len() - end > max_pad || data[end..].iter().any(|byte| *byte != 0) {
        return None;
    }
    Some(json)
}

/// The digest of the standard record (all but its `liED` block). With `psd_tables`, RLE channels
/// are hashed with their row-count tables narrowed to the two bytes of a PSD: the form a record
/// read from a PSB had when `attach` digested it, if the save was a PSD that
/// [`crate::psd_export::fit_psd_size`] then promoted (promotion widens the tables on write).
fn fingerprint(record: &LayerRecord, psd_tables: bool) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(format!("{:?}{:?}{:?}{:?}", record.rect, record.mask, record.blending_ranges, record.blend_mode).as_bytes());
    hash.update(&[record.opacity, record.clipping, record.flags.0]);
    for channel in &record.channels {
        hash.update(&channel.id.to_be_bytes());
        hash.update(format!("{:?}", channel.compression).as_bytes());
        match psd_tables.then(|| psd_rle_table(record, channel)).flatten() {
            Some((table, rows)) => {
                hash.update(&((table.len() + rows.len()) as u64).to_be_bytes());
                hash.update(&table);
                hash.update(rows);
            }
            None => {
                hash.update(&(channel.data.len() as u64).to_be_bytes());
                hash.update(&channel.data);
            }
        }
    }
    for block in record.blocks.iter().filter(|block| block.key != KEY) {
        hash.update(&block.key);
        hash.update(&(block.data.len() as u64).to_be_bytes());
        hash.update(&block.data);
    }
    hash.finalize().to_hex().to_string()
}

/// A PSB RLE channel's four-byte row-count table as two-byte PSD counts, and the rows after it;
/// `None` for other channels, a short table, or a count past `u16::MAX` (no PSD form).
fn psd_rle_table<'a>(record: &LayerRecord, channel: &'a ChannelData) -> Option<(Vec<u8>, &'a [u8])> {
    if channel.compression != Some(Compression::Rle) {
        return None;
    }
    let rows = record.channel_rect(channel.id).size().ok()?.1;
    let (table, data) = channel.data.split_at_checked(rows.checked_mul(4)?)?;
    let counts = table.as_chunks::<4>().0.iter().map(|count| u16::try_from(u32::from_be_bytes(*count)).ok().map(u16::to_be_bytes));
    Some((counts.collect::<Option<Vec<_>>>()?.concat(), data))
}

pub(crate) fn attach(layer: &Layer, record: &mut LayerRecord) -> Result<(), String> {
    record.blocks.retain(|block| block.key != KEY);
    let content = match &layer.content {
        LayerContent::Text(text) if layer.vector.on_path.is_none() => {
            json!({"kind":"text", "runs":text.char_runs(), "paragraphs":text.paragraph_runs()})
        }
        LayerContent::Shape(shape)
            if layer.vector_mask.is_some() && layer.vector.appearance.is_none() && layer.vector.live_shape.is_none() && layer.vector.corners.is_empty() =>
        {
            json!({"kind":"shape", "path":shape.path, "fill":shape.fill, "stroke":shape.stroke, "live":shape.live, "mask":layer.vector_mask})
        }
        _ => return Ok(()),
    };
    let bytes = serde_json::to_vec(&json!({"version":1, "record":fingerprint(record, false), "content":content})).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("native editable PSD record exceeds 1 MiB".into());
    }
    record.blocks.push(TaggedBlock::new(KEY, frame(MAGIC, &bytes)));
    Ok(())
}

const MAX_GEOMETRY_POINTS: usize = 262_144;
/// Most subpaths or knots in one path, and most character or paragraph runs, a record may hold.
const MAX_ENTRIES: usize = 16384;

/// Admit untrusted native geometry before calling either the flattener or stroker.
/// This digest binds edits, but is not authentication of private JSON contents.
fn shape_geometry_cost(shape: &ShapeLayer, mask: &photocraft_doc::VectorMask) -> Result<usize, String> {
    use photocraft_doc::{LineCap, LineJoin, StrokeAlign};
    let bad = || "native PSD shape exceeds the geometry/stroker work budget".to_string();
    photocraft_vector::appearance::validate(&photocraft_vector::appearance::legacy_appearance(shape))?;
    if !mask.density.is_finite() || !(0.0..=1.0).contains(&mask.density) || !mask.feather.is_finite() || !(0.0..=1000.).contains(&mask.feather) {
        return Err(bad());
    }
    let metrics = |path: &photocraft_doc::Path, tolerance: f64| -> Result<(usize, usize, f64), String> {
        if path.subpaths.len() > MAX_ENTRIES {
            return Err(bad());
        }
        let mut knots = 0usize;
        let mut points = path.subpaths.len();
        let mut length = 0.0;
        for subpath in &path.subpaths {
            knots = knots.checked_add(subpath.knots.len()).ok_or_else(bad)?;
            if knots > MAX_ENTRIES {
                return Err(bad());
            }
            if subpath
                .knots
                .iter()
                .flat_map(|knot| [knot.anchor, knot.in_ctrl, knot.out_ctrl])
                .any(|point| !point.x.is_finite() || !point.y.is_finite() || point.x.abs() > 1_000_000. || point.y.abs() > 1_000_000.)
            {
                return Err(bad());
            }
            for segment in subpath.segments() {
                points = points.checked_add(photocraft_vector::segment_pieces(&segment, tolerance)).ok_or_else(bad)?;
                if points > MAX_GEOMETRY_POINTS {
                    return Err(bad());
                }
                // A Bezier's control-polygon length bounds its arc length without
                // flattening/allocating it, so the dash work estimate is conservative.
                length += segment.windows(2).map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y)).sum::<f64>();
            }
        }
        Ok((points, knots, length))
    };
    let tolerance = photocraft_vector::DEFAULT_TOLERANCE * 0.1;
    let (points, knots, length) = metrics(&shape.path, tolerance)?;
    let (mask_points, _, _) = metrics(&mask.path, tolerance)?;
    let mut estimate = points as f64 + mask_points as f64;
    if let Some(stroke) = &shape.stroke {
        // Kurbo's offset tolerance scales with width. Reject under-resolved widths
        // instead of allowing arbitrarily small tolerances in its subdivision loop.
        if stroke.width > 0.0 && stroke.width < 0.001 {
            return Err(bad());
        }
        let mut style = photocraft_vector::stroke_style(stroke);
        if shape.path.subpaths.iter().all(|subpath| subpath.closed) && stroke.align != StrokeAlign::Center {
            style.width *= 2.0;
        }
        let period: f64 = style.dashes.iter().sum();
        let progress = 1e-6f64.max(length * f64::EPSILON * 64.0);
        if !style.dashes.is_empty() && (period <= 0.0 || !period.is_finite() || style.dashes.iter().any(|dash| *dash > 0.0 && *dash < progress)) {
            return Err(bad());
        }
        let pieces = if period > 0.0 {
            (length / period + knots as f64 + shape.path.subpaths.len() as f64).ceil() * style.dashes.len() as f64
        } else {
            shape.path.subpaths.len() as f64
        };
        if !pieces.is_finite() || pieces > 100_000.0 {
            return Err(bad());
        }
        if style.width > 0.0 && stroke.opacity > 0.0 {
            let stroke_tolerance = photocraft_vector::DEFAULT_TOLERANCE.min(style.width * 1e-5);
            let (stroke_points, _, _) = metrics(&shape.path, stroke_tolerance * 0.1)?;
            // segment_pieces has a 1e-7 floor; account for tighter stroke tolerances.
            let stroke_points = stroke_points as f64 * (1e-7 / (stroke_tolerance * 0.1)).sqrt().max(1.0);
            let radius = style.width / 2.0;
            let step = (2.0 * (1.0 - stroke_tolerance / radius).clamp(-1.0, 1.0).acos()).min(std::f64::consts::FRAC_PI_2);
            let circle = (std::f64::consts::TAU / step).ceil().max(8.0);
            estimate += stroke_points * 16.0
                + knots as f64 * if style.join == LineJoin::Round { circle } else { 8.0 }
                + pieces * if style.cap == LineCap::Round { 2.0 * circle } else { 8.0 };
        }
    }
    if !estimate.is_finite() || estimate > MAX_GEOMETRY_POINTS as f64 {
        return Err(bad());
    }
    // Reserve space for flattened points, stroke outlines, and rasterizer edges.
    (estimate.ceil() as usize).checked_mul(128).ok_or_else(bad)
}

/// `version` is the version of the file `record` was read from.
pub(crate) fn restore(
    layer: &mut Layer,
    record: &LayerRecord,
    version: Version,
    format: PixelFormat,
    canvas: Rect,
    remaining: &mut usize,
) -> Result<(), String> {
    let Some(block) = record.block(&KEY) else { return Ok(()) };
    let bad = || "invalid native editable PSD record; standard layer retained".to_string();
    if block.data.len() > MAX_BYTES + 15 {
        return Err(bad());
    }
    let bytes = unframe(&block.data, MAGIC, MAX_PAD).ok_or_else(bad)?;
    let value: Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
    if value["version"].as_u64() != Some(1) {
        return Err(bad());
    }
    let bound = value["record"].as_str();
    if bound != Some(fingerprint(record, false).as_str()) && !(version.is_psb() && bound == Some(fingerprint(record, true).as_str())) {
        return Err("stale native editable PSD record ignored after external layer edits".into());
    }
    let content = &value["content"];
    match content["kind"].as_str() {
        Some("text") => {
            let LayerContent::Text(text) = &mut layer.content else { return Err(bad()) };
            let runs: Vec<photocraft_doc::text::TextRun> = serde_json::from_value(content["runs"].clone()).map_err(|_| bad())?;
            let paragraphs: Vec<photocraft_doc::text::ParagraphRun> = serde_json::from_value(content["paragraphs"].clone()).map_err(|_| bad())?;
            if runs.len() > MAX_ENTRIES
                || paragraphs.len() > MAX_ENTRIES
                || runs.iter().try_fold(0usize, |n, run| n.checked_add(run.len)) != Some(text.text.len())
                || paragraphs.iter().try_fold(0usize, |n, run| n.checked_add(run.len)) != Some(text.text.len())
            {
                return Err(bad());
            }
            text.runs = runs;
            text.paragraphs = paragraphs;
            text.sync_summary();
        }
        Some("shape") => {
            let mut shape = ShapeLayer {
                path: serde_json::from_value(content["path"].clone()).map_err(|_| bad())?,
                fill: serde_json::from_value(content["fill"].clone()).map_err(|_| bad())?,
                stroke: serde_json::from_value(content["stroke"].clone()).map_err(|_| bad())?,
                live: serde_json::from_value(content["live"].clone()).map_err(|_| bad())?,
                ..Default::default()
            };
            let mask: Option<photocraft_doc::VectorMask> = serde_json::from_value(content["mask"].clone()).map_err(|_| bad())?;
            let mask = mask.ok_or_else(bad)?;
            let geometry_cost = shape_geometry_cost(&shape, &mask)?;
            if geometry_cost > *remaining {
                return Err("native PSD shape exceeds the shared geometry memory budget".into());
            }
            *remaining -= geometry_cost;
            // Keep the original canvas as the gradient frame. The renderer clips to
            // compiled ink/stroke bounds; a small shape on a large canvas is cheap.
            let compiled = photocraft_vector::CompiledShape::new(&shape, photocraft_vector::DEFAULT_TOLERANCE, canvas);
            let ink = compiled.bounds().map_or(Rect::EMPTY, |bounds| bounds.intersect(&canvas));
            let pixels = (ink.width() as usize).checked_mul(ink.height() as usize).ok_or_else(bad)?;
            let cost = if ink.is_empty() {
                0
            } else {
                (ink.width() as usize)
                    .checked_add(128)
                    .and_then(|w| (ink.height() as usize).checked_add(128).and_then(|h| w.checked_mul(h)))
                    .and_then(|n| n.checked_mul(format.channels()))
                    .and_then(|n| n.checked_mul(format.sample.bytes()))
                    .and_then(|n| n.checked_mul(3))
                    .ok_or_else(bad)?
            };
            if pixels > 16 * 1024 * 1024 || cost > *remaining {
                return Err("native PSD shape exceeds the shared import rendering budget".into());
            }
            *remaining -= cost;
            shape.cache = Some(compiled.render(format, ink));
            layer.content = LayerContent::Shape(shape);
            layer.vector_mask = Some(mask);
        }
        _ => return Err(bad()),
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use photocraft_doc::{Color, Fill, GradientStyle, Path, ShapeStroke, Subpath, Surface, VectorMask};

    fn shape_layer() -> Layer {
        let shape = ShapeLayer { path: photocraft_vector::shapes::rect(0., 0., 16., 16.), fill: Some(Fill::Solid(Color::BLACK)), ..Default::default() };
        let mut layer = Layer::new("small native shape", LayerContent::Shape(shape));
        layer.vector_mask = Some(VectorMask::new(photocraft_vector::shapes::rect(0., 0., 12., 12.)));
        layer
    }

    #[test]
    fn tiny_shape_private_roundtrip_on_24mp_canvas_charges_ink_and_keeps_gradient_frame() {
        let canvas = Rect::new(0, 0, 6000, 4000);
        let format = PixelFormat::RGBA8;
        let mut layer = shape_layer();
        let LayerContent::Shape(shape) = &mut layer.content else { panic!("shape") };
        let mut gradient = Fill::gradient(vec![(0., Color::BLACK), (1., Color::WHITE)], 0., 100., GradientStyle::Linear, false);
        if let Fill::Gradient { align, .. } = &mut gradient {
            *align = false;
        }
        shape.fill = Some(gradient);
        let expected = photocraft_vector::render_shape(shape, format, canvas);
        let incorrect_frame = photocraft_vector::render_shape(shape, format, Rect::new(0, 0, 16, 16));
        let ink = expected.content_bounds();
        assert_ne!(expected.to_interleaved(ink), incorrect_frame.to_interleaved(ink));
        let mut record = LayerRecord::default();
        attach(&layer, &mut record).unwrap();
        for _ in 0..2 {
            let mut restored = Layer::new("fallback", LayerContent::Raster(Surface::new(format)));
            // Far below a full 24MP raster. The serialized private record is tiny too.
            let mut remaining = 2 * 1024 * 1024;
            restore(&mut restored, &record, Version::Psd, format, canvas, &mut remaining).unwrap();
            assert!(remaining > 1024 * 1024);
            let LayerContent::Shape(shape) = &restored.content else { panic!("editability lost") };
            let cache = shape.cache.as_ref().unwrap();
            assert_eq!(cache.content_bounds(), ink);
            assert_eq!(cache.to_interleaved(ink), expected.to_interleaved(ink));
            assert_eq!(restored.vector_mask, layer.vector_mask);
            attach(&restored, &mut record).unwrap();
            assert!(record.block(&KEY).unwrap().data.len() < 8192);
        }
    }

    /// The `liED` block is the magic, the JSON's length (u32 BE), the JSON, and zero padding to an
    /// even length.
    #[test]
    fn attach_frames_the_record_after_magic_and_length() {
        let layer = shape_layer();
        let LayerContent::Shape(shape) = &layer.content else { panic!("shape") };
        let mut record = LayerRecord::default();
        attach(&layer, &mut record).unwrap();
        let content = json!({"kind":"shape", "path":shape.path, "fill":shape.fill, "stroke":shape.stroke, "live":shape.live, "mask":layer.vector_mask});
        let json = serde_json::to_vec(&json!({"version":1, "record":fingerprint(&LayerRecord::default(), false), "content":content})).unwrap();
        let mut expected = b"LIEDIT01".to_vec();
        expected.extend_from_slice(&(json.len() as u32).to_be_bytes());
        expected.extend_from_slice(&json);
        expected.resize(expected.len().next_multiple_of(2), 0);
        assert_eq!(record.block(&KEY).unwrap().data, expected);
    }

    /// `restore` takes the first `liED` block with up to three trailing zero bytes, and refuses a
    /// non-zero pad byte or a length past the data.
    #[test]
    fn restore_accepts_only_well_framed_records() {
        let mut attached = LayerRecord::default();
        attach(&shape_layer(), &mut attached).unwrap();
        let data = &attached.block(&KEY).unwrap().data;
        let len = u32::from_be_bytes(data[8..12].try_into().unwrap()) as usize;
        let framed = |tail: &[u8]| [&data[..12 + len], tail].concat();
        let mut past_end = framed(&[]);
        past_end[8..12].copy_from_slice(&(len as u32 + 1).to_be_bytes());
        for (case, blocks, accepted) in [
            ("no padding", vec![framed(&[])], true),
            ("one zero", vec![framed(&[0])], true),
            ("two zeros", vec![framed(&[0; 2])], true),
            ("three zeros", vec![framed(&[0; 3])], true),
            ("four zeros", vec![framed(&[0; 4])], false),
            ("non-zero pad", vec![framed(&[1])], false),
            ("length past the data", vec![past_end], false),
            ("a second block", vec![framed(&[]), b"not a record".to_vec()], true),
        ] {
            let record = LayerRecord { blocks: blocks.into_iter().map(|data| TaggedBlock::new(KEY, data)).collect(), ..Default::default() };
            let mut layer = Layer::new("fallback", LayerContent::Raster(Surface::new(PixelFormat::RGBA8)));
            let mut remaining = 2 * 1024 * 1024;
            assert_eq!(restore(&mut layer, &record, Version::Psd, PixelFormat::RGBA8, Rect::new(0, 0, 64, 64), &mut remaining).is_ok(), accepted, "{case}");
        }
    }

    #[test]
    fn private_dash_payloads_are_rejected_before_stroker_or_allocation() {
        let layer = shape_layer();
        let mut record = LayerRecord::default();
        attach(&layer, &mut record).unwrap();
        let original = record.clone();
        for (width, dashes, extent) in [
            (1.0, vec![1e-30, 1e-30], 1.0),     // subtraction would not advance the dash iterator
            (1.0, vec![0.0, 1e-30], 1.0),       // dot fallback also needs positive progress
            (1.0, vec![1e-6, 1e-6], 1.0),       // finite progression but excessive total dash work
            (1.0, vec![1.0, 1.0], 1_000_000.0), // long path / normal dashes exceeds work budget
            (1e-30, vec![], 1.0),               // tiny stroke tolerance must not drive subdivision
            (1.0, vec![-1.0, 1.0], 1.0),        // malformed negative pattern
        ] {
            record = original.clone();
            let block = record.blocks.iter_mut().find(|block| block.key == KEY).unwrap();
            let len = u32::from_be_bytes(block.data[8..12].try_into().unwrap()) as usize;
            let mut data: Value = serde_json::from_slice(&block.data[12..12 + len]).unwrap();
            data["content"]["path"] = serde_json::to_value(Path::new(vec![Subpath::polyline(&[(0., 0.), (extent, 0.)])])).unwrap();
            data["content"]["stroke"] = serde_json::to_value(ShapeStroke { width, dashes, ..Default::default() }).unwrap();
            // Keep the original matching standard-record digest: it is not authentication.
            let data = serde_json::to_vec(&data).unwrap();
            block.data = MAGIC.to_vec();
            block.data.extend_from_slice(&(data.len() as u32).to_be_bytes());
            block.data.extend_from_slice(&data);
            let mut fallback = Layer::new("fallback", LayerContent::Raster(Surface::new(PixelFormat::RGBA8)));
            let mut remaining = 2 * 1024 * 1024;
            assert!(restore(&mut fallback, &record, Version::Psd, PixelFormat::RGBA8, Rect::new(0, 0, 64, 64), &mut remaining).is_err());
            assert_eq!(remaining, 2 * 1024 * 1024, "rejected before geometry compilation/render admission");
            assert!(matches!(fallback.content, LayerContent::Raster(_)));
        }
    }

    #[test]
    fn private_shape_geometry_and_paint_budgets_are_cumulative() {
        let mut layer = shape_layer();
        let mask = layer.vector_mask.as_ref().unwrap();
        let LayerContent::Shape(shape) = &mut layer.content else { panic!("shape") };
        shape.stroke = Some(ShapeStroke { dashes: vec![2., 1.], ..Default::default() });
        assert!(shape_geometry_cost(shape, mask).is_ok(), "ordinary dashed stroke remains supported");
        shape.path = Path::new((0..16384).map(|_| Subpath::polygon(&[(0., 0.), (1., 1.)])).collect());
        assert!(shape_geometry_cost(shape, mask).is_err());
        shape.path = photocraft_vector::shapes::rect(0., 0., 16., 16.);
        shape.fill = Some(Fill::gradient(vec![(0.5, Color::BLACK); 4097], 0., 100., GradientStyle::Linear, false));
        assert!(shape_geometry_cost(shape, mask).is_err());
    }
}
