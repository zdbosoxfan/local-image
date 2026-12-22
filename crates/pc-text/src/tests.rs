use photocraft_color::{Color, PixelFormat, SampleType};
use photocraft_doc::TextLayer;
use photocraft_doc::text::{AntiAlias, CharStyle, FontFeature, Orientation, ParagraphRun, ParagraphStyle, TextAlign, TextDirection, TextRun, TextShape};
use photocraft_geom::Affine;

use crate::{TextEngine, fonts};

fn point(text: &str, size_pt: f32) -> TextLayer {
    TextLayer { text: text.into(), font_family: "Inter".into(), size_pt, ..Default::default() }
}

fn styled(text: &str, style: CharStyle) -> TextLayer {
    TextLayer { text: text.into(), runs: vec![TextRun { len: text.len(), style }], ..Default::default() }
}

fn with_para(mut t: TextLayer, p: ParagraphStyle) -> TextLayer {
    t.paragraphs = vec![ParagraphRun { len: t.text.len(), style: p }];
    t
}

fn width(l: &crate::TextLayout) -> f32 {
    l.lines.iter().map(|l| l.x1 - l.x0).fold(0.0, f32::max)
}

fn alpha_sum(s: &photocraft_raster::Surface, r: photocraft_geom::Rect) -> f64 {
    let n = s.channels();
    s.read_region(r).chunks_exact(n).map(|p| f64::from(p[n - 1])).sum()
}

#[test]
fn bundled_fonts_cover_latin() {
    let mut e = TextEngine::new();
    let fams = e.fonts.families();
    assert!(fams.iter().any(|f| f == "Inter"), "{fams:?}");
    assert!(fams.iter().any(|f| f == "JetBrains Mono"), "{fams:?}");
    let l = e.layout(&point("Hello, Wörld! 0123", 12.0), 72.0);
    assert_eq!(l.glyphs.len(), "Hello, Wörld! 0123".chars().count());
    assert!(l.glyphs.iter().all(|g| g.id != 0), "no .notdef");
    assert_eq!(e.fonts.faces("Inter").len(), 3);
}

#[test]
fn metrics_are_stable_and_scale_with_dpi() {
    let mut e = TextEngine::new();
    let a = e.layout(&point("Hamburgefonstiv", 12.0), 72.0);
    let w = width(&a);
    // Inter 12 px: stable to a tenth of a pixel across runs.
    let again = width(&e.layout(&point("Hamburgefonstiv", 12.0), 72.0));
    assert_eq!(w, again);
    assert!((80.0..110.0).contains(&w), "{w}");
    let b = e.layout(&point("Hamburgefonstiv", 12.0), 144.0);
    assert!((width(&b) - 2.0 * w).abs() < 0.05, "{} vs {}", width(&b), 2.0 * w);
    // Point text: first baseline at the anchor.
    assert_eq!(a.lines[0].baseline, 0.0);
    assert!(a.lines[0].ascent > 8.0 && a.lines[0].ascent < 13.0);
}

#[test]
fn auto_and_explicit_leading() {
    let mut e = TextEngine::new();
    let l = e.layout(&point("one\ntwo\rthree", 10.0), 72.0);
    assert_eq!(l.lines.len(), 3);
    assert!((l.lines[1].baseline - 12.0).abs() < 1e-3, "auto leading = 1.2 × size");
    assert!((l.lines[2].baseline - 24.0).abs() < 1e-3);
    assert_eq!(&"one\ntwo\rthree"[l.lines[2].range.clone()], "three");
    let t = styled("a\nb", CharStyle { size_pt: 10.0, leading_pt: Some(30.0), ..Default::default() });
    let l = e.layout(&t, 144.0);
    assert!((l.lines[1].baseline - 60.0).abs() < 1e-3, "{}", l.lines[1].baseline);
    // Space before/after in points.
    let t = with_para(point("a\nb", 10.0), ParagraphStyle { space_after_pt: 5.0, ..Default::default() });
    let l = e.layout(&t, 72.0);
    assert!((l.lines[1].baseline - 17.0).abs() < 1e-3, "{}", l.lines[1].baseline);
}

#[test]
fn box_text_wraps_inside_width() {
    let mut e = TextEngine::new();
    let mut t = point("The quick brown fox jumps over the lazy dog again and again", 12.0);
    t.shape = TextShape::Box { x: 10.0, y: 20.0, width: 100.0, height: 1000.0 };
    let l = e.layout(&t, 72.0);
    assert!(l.lines.len() >= 3, "{}", l.lines.len());
    for line in &l.lines {
        assert!(line.x0 >= 10.0 - 1e-3 && line.x1 <= 110.0 + 1e-3, "{line:?}");
    }
    // First baseline = top + ascender height ('d'), a bit less than the hhea ascent.
    let drop = l.lines[0].baseline - 20.0;
    assert!(drop > 0.65 * 12.0 && drop < l.lines[0].ascent, "{drop}");
    // Lines cover the text in order.
    assert_eq!(l.lines[0].range.start, 0);
    for w in l.lines.windows(2) {
        assert!(w[1].range.start >= w[0].range.end);
    }
    // Overflowing lines are hidden, like Photoshop.
    t.shape = TextShape::Box { x: 0.0, y: 0.0, width: 100.0, height: 30.0 };
    let l2 = e.layout(&t, 72.0);
    assert_eq!(l2.lines.len(), 2);
}

/// #5565: paragraph text breaks at its horizontally scaled width. At 60% it breaks like 100%
/// text in a box 1/0.6 as wide, and the lines fill the box instead of wrapping early.
#[test]
fn horizontal_scale_breaks_paragraph_lines_at_the_scaled_width() {
    let mut e = TextEngine::new();
    let text = "The quick brown fox jumps over the lazy dog again and again until the paragraph wraps";
    let boxed = |scale: f32, width: f32, align: TextAlign| {
        let style = CharStyle { font_family: "Inter".into(), size_pt: 12.0, horizontal_scale: scale, ..Default::default() };
        let t = TextLayer { shape: TextShape::Box { x: 10.0, y: 0.0, width, height: 1000.0 }, ..styled(text, style) };
        with_para(t, ParagraphStyle { align, ..Default::default() })
    };
    let ranges = |l: &crate::TextLayout| l.lines.iter().map(|ln| ln.range.clone()).collect::<Vec<_>>();
    for scale in [0.6f32, 1.5] {
        let scaled = e.layout(&boxed(scale, 120.0, TextAlign::Left), 72.0);
        let plain = e.layout(&boxed(1.0, 120.0 / scale, TextAlign::Left), 72.0);
        assert!(scaled.lines.len() > 1, "{scale}");
        assert_eq!(ranges(&scaled), ranges(&plain), "{scale}: same breaks as unscaled text in the widened box");
        for (li, ln) in scaled.lines.iter().enumerate() {
            assert!(ln.x0 >= 10.0 - 1e-3 && ln.x1 <= 130.0 + 1e-3, "{scale}: {ln:?}");
            // The extent ends at the last glyph, not after the scaled trailing space.
            let ink = scaled.clusters.iter().filter(|c| c.line == li && !text[c.range.clone()].trim().is_empty());
            assert!((ink.map(|c| c.x + c.advance).fold(0.0, f32::max) - ln.x1).abs() < 0.01, "{scale}: {ln:?}");
        }
    }
    // At 60% the lines use the box: the first would not fit at 100%.
    let scaled = e.layout(&boxed(0.6, 120.0, TextAlign::Left), 72.0);
    assert!(scaled.lines[0].x1 > 110.0, "{:?}", scaled.lines[0]);
    // Centred and right-aligned lines are placed by their scaled width.
    let c = e.layout(&boxed(0.6, 120.0, TextAlign::Center), 72.0);
    for ln in &c.lines {
        assert!(((ln.x0 + ln.x1) * 0.5 - 70.0).abs() < 0.5, "{ln:?}");
    }
    let r = e.layout(&boxed(0.6, 120.0, TextAlign::Right), 72.0);
    for ln in &r.lines {
        assert!((ln.x1 - 130.0).abs() < 0.5, "{ln:?}");
    }
}

#[test]
fn alignment_point_and_box() {
    let mut e = TextEngine::new();
    let c = e.layout(&with_para(point("Centered", 20.0), ParagraphStyle { align: TextAlign::Center, ..Default::default() }), 72.0);
    let ln = &c.lines[0];
    assert!((ln.x0 + ln.x1).abs() < 0.01, "centered on anchor: {ln:?}");
    let r = e.layout(&with_para(point("Right", 20.0), ParagraphStyle { align: TextAlign::Right, ..Default::default() }), 72.0);
    assert!(r.lines[0].x1.abs() < 0.01 && r.lines[0].x0 < -10.0);

    let mut t = point("aaa bbb ccc ddd eee fff ggg hhh iii jjj kkk", 12.0);
    t.shape = TextShape::Box { x: 0.0, y: 0.0, width: 120.0, height: 500.0 };
    let t = with_para(t, ParagraphStyle { align: TextAlign::JustifyLeft, ..Default::default() });
    let l = e.layout(&t, 72.0);
    assert!(l.lines.len() > 1);
    let first = &l.lines[0];
    // Justified line: last glyph ends at the right edge (within a pixel).
    let last_glyph_x = l.glyphs.iter().filter(|g| (g.y - first.baseline).abs() < 1e-3).map(|g| g.x).fold(f32::MIN, f32::max);
    assert!(last_glyph_x > 110.0, "{last_glyph_x}");
    let right = with_para(
        TextLayer { shape: TextShape::Box { x: 0.0, y: 0.0, width: 200.0, height: 100.0 }, ..point("end", 12.0) },
        ParagraphStyle { align: TextAlign::Right, ..Default::default() },
    );
    let l = e.layout(&right, 72.0);
    assert!((l.lines[0].x1 - 200.0).abs() < 0.5, "{:?}", l.lines[0]);
}

#[test]
fn rtl_text_is_reordered() {
    let mut e = TextEngine::new();
    // Hebrew isn't in the bundled fonts, but bidi still resolves (glyphs may be .notdef).
    let text = "abc שלום def";
    let l = e.layout(&point(text, 12.0), 72.0);
    let heb: Vec<_> = l.clusters.iter().filter(|c| text[c.range.clone()].chars().all(|ch| ('\u{0590}'..='\u{05FF}').contains(&ch))).collect();
    assert_eq!(heb.len(), 4);
    assert!(heb.iter().all(|c| c.rtl));
    // Visual order: the first logical Hebrew letter is rightmost among them.
    let first = heb.iter().min_by_key(|c| c.range.start).unwrap();
    assert!(heb.iter().all(|c| c.x <= first.x + 1e-3));
    // Forced RTL paragraph: the Latin run ends up to the right of the Hebrew.
    let t = with_para(point("שלום abc", 12.0), ParagraphStyle { direction: TextDirection::Rtl, ..Default::default() });
    let l = e.layout(&t, 72.0);
    let a = l.clusters.iter().find(|c| &"שלום abc"[c.range.clone()] == "a").unwrap();
    let shin = l.clusters.iter().find(|c| c.range.start == 0).unwrap();
    assert!(a.x < shin.x, "abc left of the Hebrew in an RTL paragraph");
    assert!(l.clusters.iter().all(|c| c.range.end <= "שלום abc".len()));
}

/// Builds a TrueType collection from standalone fonts (table offsets rebased).
fn make_ttc(fonts: &[&[u8]]) -> Vec<u8> {
    let header_len = 12 + 4 * fonts.len();
    let mut out = Vec::new();
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(fonts.len() as u32).to_be_bytes());
    let mut offsets = Vec::new();
    let mut body: Vec<u8> = Vec::new();
    for f in fonts {
        while !(header_len + body.len()).is_multiple_of(4) {
            body.push(0);
        }
        let base = (header_len + body.len()) as u32;
        offsets.push(base);
        let mut copy = f.to_vec();
        let n = u16::from_be_bytes([copy[4], copy[5]]) as usize;
        for i in 0..n {
            let at = 12 + i * 16 + 8;
            let off = u32::from_be_bytes(copy[at..at + 4].try_into().unwrap());
            copy[at..at + 4].copy_from_slice(&(off + base).to_be_bytes());
        }
        body.extend(copy);
    }
    for o in offsets {
        out.extend_from_slice(&o.to_be_bytes());
    }
    out.extend(body);
    out
}

#[test]
fn truetype_collections_load() {
    let ttc = make_ttc(&[fonts::BUNDLED[0].1, fonts::BUNDLED[3].1]);
    assert_eq!(fonts::face_count(&ttc), 2);
    let mut db = fonts::FontDb::new();
    // A fresh DB without the bundled mono font would miss it; register the collection anyway
    // and check both faces are indexed (families already present gain faces).
    let before = db.faces("JetBrains Mono").len();
    let names = db.register_font_data(ttc);
    assert!(names.iter().any(|n| n == "Inter") && names.iter().any(|n| n == "JetBrains Mono"), "{names:?}");
    assert_eq!(db.faces("JetBrains Mono").len(), before + 1);
    // Layout with the TTC-backed face works.
    let mut e = TextEngine { fonts: db, layouter: crate::layout::Layouter::new() };
    let t = styled("mono", CharStyle { font_family: "JetBrains Mono".into(), ..Default::default() });
    let l = e.layout(&t, 72.0);
    assert!(l.glyphs.iter().all(|g| g.id != 0));
}

#[test]
fn opentype_features_and_tracking() {
    let mut e = TextEngine::new();
    let ids = |e: &mut TextEngine, feats: Vec<FontFeature>, lig: bool| {
        let t = styled("a0", CharStyle { features: feats, ligatures: lig, ..Default::default() });
        e.layout(&t, 72.0).glyphs.iter().map(|g| g.id).collect::<Vec<_>>()
    };
    let plain = ids(&mut e, vec![], true);
    let alt = ids(&mut e, vec![FontFeature { tag: "zero".into(), value: 1 }], true);
    assert_ne!(plain, alt, "Inter's `zero` feature selects the slashed zero");
    let a = width(&e.layout(&styled("tracking", CharStyle::default()), 72.0));
    let b = width(&e.layout(&styled("tracking", CharStyle { tracking: 100.0, ..Default::default() }), 72.0));
    // 100/1000 em at 12 px per letter (8 letters; trailing spacing counts too).
    assert!((b - a - 8.0 * 1.2).abs() < 1.3, "{a} → {b}");
}

#[test]
fn raster_coverage_scales_and_depths_agree() {
    let mut e = TextEngine::new();
    let t = |size: f32| TextLayer { transform: Affine::translate(10.0, 50.0), ..point("Ink", size) };
    let (_, r12) = e.render(&t(12.0), 72.0, PixelFormat::RGBA8);
    let (_, r24) = e.render(&t(24.0), 72.0, PixelFormat::RGBA8);
    let s12 = alpha_sum(&r12.surface, r12.rect);
    let s24 = alpha_sum(&r24.surface, r24.rect);
    assert!(s12 > 20.0, "{s12}");
    let ratio = s24 / s12;
    assert!((3.6..4.4).contains(&ratio), "ink ∝ size²: {ratio}");
    // Placement: anchored at (10, 50) baseline.
    assert!(r12.rect.x0 >= 8 && r12.rect.x0 <= 11 && r12.rect.y1 <= 53 && r12.rect.y1 >= 50, "{:?}", r12.rect);
    for fmt in [PixelFormat::RGBA16, PixelFormat::RGBA32F, PixelFormat::GRAYA8, PixelFormat::CMYKA8] {
        let (_, r) = e.render(&t(12.0), 72.0, fmt);
        assert_eq!(r.rect, r12.rect);
        let s = alpha_sum(&r.surface, r.rect);
        assert!((s - s12).abs() / s12 < 0.01, "{fmt:?}: {s} vs {s12}");
    }
    // Deterministic.
    let (_, again) = e.render(&t(12.0), 72.0, PixelFormat::RGBA8);
    assert_eq!(again.surface, r12.surface);
    // Golden-ish total ink for "Ink" in Inter 12 px (±3%).
    assert!((s12 - GOLDEN_INK_12).abs() / GOLDEN_INK_12 < 0.03, "ink sum {s12}");
}

/// Sum of alpha for "Ink", Inter Regular 12 px (measured once; guards rasterizer regressions).
const GOLDEN_INK_12: f64 = 44.4;

#[test]
fn styles_change_pixels() {
    let mut e = TextEngine::new();
    let base = CharStyle { size_pt: 30.0, ..Default::default() };
    let ink = |e: &mut TextEngine, s: CharStyle| {
        let (_, r) = e.render(&TextLayer { transform: Affine::translate(5.0, 40.0), ..styled("Hi", s) }, 72.0, PixelFormat::RGBA8);
        (alpha_sum(&r.surface, r.rect), r.rect)
    };
    let (plain, prect) = ink(&mut e, base.clone());
    let (bold, _) = ink(&mut e, CharStyle { faux_bold: true, ..base.clone() });
    assert!(bold > plain * 1.1, "{plain} → {bold}");
    let (under, urect) = ink(&mut e, CharStyle { underline: true, ..base.clone() });
    assert!(under > plain && urect.y1 > prect.y1);
    let (_, irect) = ink(&mut e, CharStyle { faux_italic: true, ..base.clone() });
    assert!(irect.x1 > prect.x1, "slanted top extends right");
    let (_, srect) = ink(&mut e, CharStyle { baseline_shift_pt: 10.0, ..base.clone() });
    assert_eq!(srect.y0, prect.y0 - 10);
    let (_, hrect) = ink(&mut e, CharStyle { horizontal_scale: 2.0, ..base.clone() });
    assert!(hrect.width() as f32 > prect.width() as f32 * 1.7);
}

#[test]
fn multicolor_runs() {
    let mut e = TextEngine::new();
    let red = CharStyle { size_pt: 40.0, color: Color::rgb(1.0, 0.0, 0.0), ..Default::default() };
    let blue = CharStyle { color: Color::rgb(0.0, 0.0, 1.0), ..red.clone() };
    let t = TextLayer {
        text: "HH".into(),
        runs: vec![TextRun { len: 1, style: red }, TextRun { len: 1, style: blue }],
        transform: Affine::translate(0.0, 40.0),
        ..Default::default()
    };
    let (l, r) = e.render(&t, 72.0, PixelFormat::RGBA8);
    assert_eq!(l.glyphs.len(), 2);
    let px = r.surface.read_region(r.rect);
    let opaque: Vec<&[f32; 4]> = px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0.99).collect();
    assert!(opaque.iter().any(|p| p[0] > 0.99 && p[2] < 0.01));
    assert!(opaque.iter().any(|p| p[2] > 0.99 && p[0] < 0.01));
    // CMYK target keeps colour in the document model.
    let (_, rc) = e.render(&t, 72.0, PixelFormat::CMYKA8);
    assert!(rc.surface.read_region(rc.rect).as_chunks::<5>().0.iter().any(|p| p[4] > 0.99 && p[1] > 0.9 && p[2] > 0.9));
}

#[test]
fn hit_test_and_caret() {
    let mut e = TextEngine::new();
    let l = e.layout(&point("abc\ndef", 20.0), 72.0);
    assert_eq!(l.hit_test(-5.0, -5.0), 0);
    assert_eq!(l.hit_test(1000.0, -5.0), 3);
    assert_eq!(l.hit_test(-5.0, 24.0), 4);
    let (x, top, bottom) = l.caret(1);
    assert!(x > 0.0 && top < 0.0 && bottom > 0.0);
    let (x2, ..) = l.caret(2);
    assert!(x2 > x);
    assert_eq!(l.caret(3).0, l.lines[0].x1);
}

#[test]
fn empty_text_and_empty_lines() {
    let mut e = TextEngine::new();
    let l = e.layout(&point("", 12.0), 72.0);
    assert_eq!(l.lines.len(), 1);
    assert!(l.glyphs.is_empty());
    let l = e.layout(&point("a\n\nb", 12.0), 72.0);
    assert_eq!(l.lines.len(), 3);
    assert!((l.lines[2].baseline - 2.0 * 14.4).abs() < 1e-3);
    let (_, r) = e.render(&point("", 12.0), 72.0, PixelFormat::RGBA8);
    assert_eq!(r.rect.width(), 0);
}

/// U+0003 is a forced line break inside a paragraph (as PSD type stores Shift+Return): a new
/// line with the paragraph's leading and no paragraph spacing, never a missing-glyph box.
#[test]
fn forced_line_break_starts_a_line_in_the_same_paragraph() {
    let mut e = TextEngine::new();
    let text = "one\u{3}two";
    let spaced = ParagraphStyle { space_before_pt: 5.0, space_after_pt: 5.0, ..Default::default() };
    let l = e.layout(&with_para(point(text, 10.0), spaced.clone()), 72.0);
    assert_eq!(l.lines.len(), 2, "{:?}", l.lines);
    assert_eq!(text[l.lines[0].range.clone()].trim_end_matches('\u{3}'), "one");
    assert_eq!(&text[l.lines[1].range.clone()], "two");
    assert_eq!((l.lines[0].paragraph, l.lines[1].paragraph), (0, 0));
    assert!((l.lines[1].baseline - 12.0).abs() < 1e-3, "auto leading, no paragraph spacing: {}", l.lines[1].baseline);
    assert!(l.glyphs.iter().all(|g| g.id != 0), "no .notdef for the break");
    // A paragraph break in the same place adds the spacing.
    let p = e.layout(&with_para(point("one\ntwo", 10.0), spaced), 72.0);
    assert!((p.lines[1].baseline - 22.0).abs() < 1e-3, "{}", p.lines[1].baseline);
    // Centred lines are centred on their own, and box text breaks there too.
    let c = e.layout(&with_para(point("a\u{3}wide line", 20.0), ParagraphStyle { align: TextAlign::Center, ..Default::default() }), 72.0);
    assert_eq!(c.lines.len(), 2);
    assert!((c.lines[0].x0 + c.lines[0].x1).abs() < 0.01 && (c.lines[1].x0 + c.lines[1].x1).abs() < 0.01, "{:?}", c.lines);
    let mut b = point("short\u{3}next", 12.0);
    b.shape = TextShape::Box { x: 0.0, y: 0.0, width: 500.0, height: 500.0 };
    assert_eq!(e.layout(&b, 72.0).lines.len(), 2);
    // Rendered at every depth: two rows of ink, and nothing after the first line's text.
    for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
        let (l, r) = e.render(&TextLayer { transform: Affine::translate(0.0, 40.0), ..point(text, 20.0) }, 72.0, fmt);
        let row = |i: usize| {
            let ln = &l.lines[i];
            photocraft_geom::Rect::new(-2, (ln.baseline - ln.ascent + 40.0) as i32, 200, (ln.baseline + 40.0) as i32)
        };
        assert!(alpha_sum(&r.surface, row(0)) > 1.0 && alpha_sum(&r.surface, row(1)) > 1.0, "{fmt:?}");
        let one_end = l.lines[0].x1.ceil() as i32 + 2;
        assert!(alpha_sum(&r.surface, photocraft_geom::Rect::new(one_end, row(0).y0, 200, row(0).y1)) < 1e-3, "{fmt:?}: ink after the first line's text");
    }
}

#[test]
fn postscript_names() {
    let g = fonts::guess_from_postscript("MyriadPro-BoldIt");
    assert_eq!((g.family.as_str(), g.weight, g.italic), ("Myriad Pro", 700, true));
    let g = fonts::guess_from_postscript("TimesNewRomanPSMT");
    assert_eq!((g.family.as_str(), g.weight, g.italic), ("Times New Roman", 400, false));
    let g = fonts::guess_from_postscript("Arial-BoldMT");
    assert_eq!((g.family.as_str(), g.weight), ("Arial", 700));
    let mut db = fonts::FontDb::new();
    let r = db.resolve_postscript("Inter-SemiBold");
    assert_eq!((r.family.as_str(), r.weight, r.exact), ("Inter", 600, true));
    // Unknown fonts fall back gracefully in layout.
    let mut e = TextEngine::new();
    let t = styled("x", CharStyle { font_family: "Nonexistent Sans".into(), postscript_name: Some("Nope-Bold".into()), ..Default::default() });
    assert!(e.layout(&t, 72.0).glyphs[0].id != 0);
}

#[test]
fn depth_is_respected() {
    let mut e = TextEngine::new();
    let (_, r) = e.render(&TextLayer { transform: Affine::translate(2.0, 20.0), ..point("a", 20.0) }, 72.0, PixelFormat::RGBA16);
    assert_eq!(r.surface.format().sample, SampleType::U16);
    assert!(r.surface.format().alpha);
}

/// Variable-font axes reach the outlines (uses a system variable font when one is present).
#[test]
fn variable_font_axes() {
    let candidates =
        ["/System/Library/Fonts/SFNS.ttf", "/usr/share/fonts/truetype/noto/NotoSans-VariableFont_wdth,wght.ttf", "C:\\Windows\\Fonts\\bahnschrift.ttf"];
    let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) else {
        return;
    };
    let mut e = TextEngine::new();
    let fams = e.fonts.register_font_data(bytes);
    let Some(fam) = fams.first().cloned() else {
        return;
    };
    if !e.fonts.faces(&fam).iter().any(|f| f.axes.iter().any(|a| a.0 == "wght")) {
        return;
    }
    let ink = |e: &mut TextEngine, w: f32| {
        let s = CharStyle {
            font_family: fam.clone(),
            size_pt: 40.0,
            variations: vec![photocraft_doc::text::FontVariation { axis: "wght".into(), value: w }],
            ..Default::default()
        };
        let (_, r) = e.render(&TextLayer { transform: Affine::translate(0.0, 50.0), ..styled("Weight", s) }, 72.0, PixelFormat::RGBA8);
        alpha_sum(&r.surface, r.rect)
    };
    let light = ink(&mut e, 200.0);
    let heavy = ink(&mut e, 800.0);
    assert!(heavy > light * 1.5, "{light} → {heavy}");
}

#[test]
fn warp_bends_rendered_text_and_outlines() {
    use photocraft_doc::text::TextWarp;
    let mut e = TextEngine::new();
    let mut t = point("WARPED TEXT", 24.0);
    t.transform = Affine::translate(20.0, 60.0);
    let fmt = PixelFormat::RGBA8;
    let (_, flat) = e.render(&t, 72.0, fmt);
    t.warp = Some(TextWarp { style: "warpArc".into(), value: 60.0, horizontal: true, ..Default::default() });
    let (layout, arced) = e.render(&t, 72.0, fmt);
    // An arc pushes the ends down: the warped ink is taller and pixels differ.
    assert!(arced.rect.height() > flat.rect.height() + 10, "{:?} vs {:?}", arced.rect, flat.rect);
    assert!(alpha_sum(&arced.surface, arced.rect) > 0.0);
    // Outlines follow the same warp: the first glyph's outline sits lower than the middle one's.
    let warp = crate::render::layout_warp(&layout, t.warp.as_ref());
    let outs = crate::render::outlines(&layout, &t.transform, warp.as_ref());
    assert_eq!(outs.len(), layout.glyphs.iter().filter(|g| g.id != 0).count() - 1, "space has no outline");
    let low_y = |els: &Vec<crate::render::PathEl>| {
        els.iter()
            .filter_map(|e| match e {
                crate::render::PathEl::MoveTo(p) | crate::render::PathEl::LineTo(p) => Some(p[1]),
                _ => None,
            })
            .fold(f64::MIN, f64::max)
    };
    assert!(low_y(&outs[0]) > low_y(&outs[outs.len() / 2]) + 5.0);
    // Unwarped outlines stay within the flat raster's bounds.
    let flat_outs = crate::render::outlines(&layout, &t.transform, None);
    let r = flat.rect;
    for els in &flat_outs {
        for el in els {
            if let crate::render::PathEl::MoveTo(p) | crate::render::PathEl::LineTo(p) = el {
                assert!(p[0] >= f64::from(r.x0) && p[0] <= f64::from(r.x1) && p[1] >= f64::from(r.y0) && p[1] <= f64::from(r.y1));
            }
        }
    }
}

/// `Txt2` as Photoshop writes it (a bare `/key value` sequence; text objects at `/1 /1`, style
/// runs at `/0 /6 /0`, auto-kern mode at `/11`), for the layer text `text`.
fn txt2_with_modes(text: &str, modes: &[(usize, i64)]) -> Vec<u8> {
    let mut v = b"\n\n/98 << /0 14 >> /0 << >> /1 << /1 [ << /0 << /0 (\xfe\xff".to_vec();
    for u in format!("{text}\r").encode_utf16() {
        let b = u.to_be_bytes();
        for x in b {
            if matches!(x, b'(' | b')' | b'\\') {
                v.push(b'\\');
            }
            v.push(x);
        }
    }
    v.extend_from_slice(b") /6 << /0 [ ");
    for (len, m) in modes {
        v.extend_from_slice(format!("<< /0 << /0 << /0 (\u{fe}\u{ff}) /6 << /0 0 /11 {m} >> >> >> /1 {len} >> ").as_bytes());
    }
    v.extend_from_slice(b"] >> >> >> ] >>");
    v
}

fn with_text_index(tysh: &[u8], index: i32) -> Vec<u8> {
    let mut t = crate::psd::parse_tysh(tysh).unwrap();
    t.text.items.retain(|(k, _)| !k.is("TextIndex"));
    t.text.items.push((photocraft_psd::descriptor::Id::new("TextIndex"), photocraft_psd::descriptor::Value::Integer(index)));
    crate::psd::write_tysh(&t)
}

/// Optical (and "0") kerning only lives in `Txt2`: import applies it when the layer's
/// `TextIndex` object still holds the same text.
#[test]
fn txt2_carries_optical_kerning() {
    use photocraft_doc::text::Kerning;
    let t = styled("AVA", CharStyle::default());
    let tysh = with_text_index(&crate::psd::build_tysh(&t, 72.0, None), 0);
    let mut back = crate::psd::text_layer_from_tysh(&tysh, 72.0).unwrap();
    assert!(back.char_runs().iter().all(|r| r.style.kerning == Kerning::Metrics));
    // "AVA\r": two optical characters, then manual ("0") for the last and the break.
    let txt2 = crate::psd::parse_txt2(&txt2_with_modes("AVA", &[(2, 2), (2, 0)])).unwrap();
    crate::psd::apply_txt2(&mut back, &tysh, &txt2);
    let modes: Vec<(usize, Kerning)> = back.char_runs().iter().map(|r| (r.len, r.style.kerning)).collect();
    assert_eq!(modes, vec![(2, Kerning::Optical), (1, Kerning::Off)]);
    // Stale Txt2 (other text), another index or garbage: nothing changes, nothing panics.
    for (data, index) in [(txt2_with_modes("AVX", &[(4, 2)]), 0), (txt2_with_modes("AVA", &[(4, 2)]), 3), (b"<< /1 [ (x".to_vec(), 0), (Vec::new(), 0)] {
        let tysh = with_text_index(&crate::psd::build_tysh(&t, 72.0, None), index);
        let mut l = crate::psd::text_layer_from_tysh(&tysh, 72.0).unwrap();
        if let Some(txt2) = crate::psd::parse_txt2(&data) {
            crate::psd::apply_txt2(&mut l, &tysh, &txt2);
        }
        assert!(
            l.char_runs().iter().all(|r| r.style.kerning == Kerning::Metrics),
            "case {index}: {:?}",
            l.char_runs().iter().map(|r| r.style.kerning).collect::<Vec<_>>()
        );
    }
    // Run lengths longer than the text, zero lengths and odd modes are tolerated.
    let txt2 = crate::psd::parse_txt2(&txt2_with_modes("AVA", &[(0, 2), (100, 2), (5, 9)])).unwrap();
    let mut l = crate::psd::text_layer_from_tysh(&tysh, 72.0).unwrap();
    crate::psd::apply_txt2(&mut l, &tysh, &txt2);
    assert!(l.char_runs().iter().all(|r| r.style.kerning == Kerning::Optical));
}

/// EngineData pair fields: manual kerning and "no automatic kerning" round-trip exactly, in
/// Photoshop's form (see `psd::pair_runs`).
#[test]
fn psd_round_trips_manual_kerning() {
    use photocraft_doc::text::Kerning::{Metrics as M, Off as O};
    let s = CharStyle::default();
    let cases: Vec<Vec<(usize, photocraft_doc::text::Kerning, f32)>> = vec![
        vec![(1, O, 100.0), (1, O, -50.0), (2, M, 0.0)],
        vec![(1, M, 0.0), (1, O, 0.0), (2, M, 0.0)],
        vec![(4, O, 0.0)],
        vec![(2, M, 0.0), (1, O, 25.0), (1, M, 0.0)],
        vec![(3, M, 0.0), (1, O, 300.0)],
    ];
    for runs in cases {
        let t = runs_of("AVAT", &runs.iter().map(|&(len, kerning, kern)| (len, CharStyle { kerning, kern, ..s.clone() })).collect::<Vec<_>>());
        let back = crate::psd::text_layer_from_tysh(&crate::psd::build_tysh(&t, 72.0, None), 72.0).unwrap();
        let per = |t: &TextLayer| t.char_runs().iter().flat_map(|r| std::iter::repeat_n((r.style.kerning, r.style.kern), r.len)).collect::<Vec<_>>();
        let mut want = per(&t);
        // The last character's mode has no EngineData slot (it reads back as Metrics unless
        // it has a manual kern).
        if let Some(last) = want.last_mut()
            && last.1 == 0.0
        {
            last.0 = M;
        }
        assert_eq!(per(&back), want, "{runs:?}");
    }
}

#[test]
fn transform_tysh_composes_only_the_transform() {
    let mut t = point("Hello!", 26.0);
    t.transform = Affine { m: [1.5, 0.0, 0.0, 1.5, 80.0, 340.0] };
    let tysh = crate::psd::build_tysh(&t, 72.0, Some([0.0, -20.0, 300.0, 4.0]));
    let a = Affine { m: [0.0, 2.0, -2.0, 0.0, 12.5, -7.0] };
    let turned = crate::psd::transform_tysh(&tysh, &a).unwrap();
    // The change is applied to the record's own transform, not written over it.
    assert_eq!(crate::psd::parse_tysh(&turned).unwrap().transform.m, a.mul(&t.transform).m);
    // Everything but the 48 transform bytes is unchanged.
    assert_eq!(turned.len(), tysh.len());
    assert_eq!((&turned[..2], &turned[50..]), (&tysh[..2], &tysh[50..]));
    assert!(crate::psd::transform_tysh(&tysh[..40], &a).is_none(), "a truncated block is refused");
}

#[test]
fn psd_round_trips_antialias_opentype_and_warp() {
    use photocraft_doc::text::{AntiAlias, TextWarp};
    let style = CharStyle {
        font_family: "Inter".into(),
        size_pt: 20.0,
        features: vec![FontFeature { tag: "swsh".into(), value: 1 }, FontFeature { tag: "frac".into(), value: 1 }],
        discretionary_ligatures: true,
        ..Default::default()
    };
    for aa in [AntiAlias::Windows, AntiAlias::WindowsLcd, AntiAlias::Crisp, AntiAlias::None] {
        let mut t = styled("1/2 Swash", style.clone());
        t.antialias = aa;
        t.warp = Some(TextWarp { style: "warpFlag".into(), value: -35.0, horizontal_distortion: 10.0, vertical_distortion: 0.0, horizontal: false });
        let bytes = crate::psd::build_tysh(&t, 72.0, None);
        let back = crate::psd::text_layer_from_tysh(&bytes, 72.0).unwrap();
        assert_eq!(back.antialias, aa);
        assert_eq!(back.warp, t.warp);
        let st = &back.char_runs()[0].style;
        assert!(st.discretionary_ligatures);
        let mut tags: Vec<&str> = st.features.iter().map(|f| f.tag.as_str()).collect();
        tags.sort_unstable();
        assert_eq!(tags, ["frac", "swsh"]);
    }
}

/// Regression: a PSD whose text engine data has no `EngineDict` (or isn't a dictionary)
/// panicked with `expect("EngineDict")` when the layer was written back (PSD export).
#[test]
fn engine_data_template_without_engine_dict() {
    use crate::engine_data::{self as ed, Value as E};
    let t = styled("Hi", CharStyle::default());
    let no_engine_dict = ed::parse(b"<< /ResourceDict << >> >>").unwrap();
    for template in [no_engine_dict, E::Dict(vec![]), E::Int(3)] {
        let e = crate::psd::build_engine_data(&t, Some(template), 72.0);
        let text = e.path(&["EngineDict", "Editor", "Text"]);
        assert!(matches!(text, Some(E::String(s)) if s == "Hi\r"), "{text:?}");
    }
}

/// #123: the caret geometry (clusters, lines) sits on the rendered glyphs, so a click on a glyph
/// lands next to it: its left part before it, its right part after it. Plain text, tracking,
/// horizontal scale, mixed sizes, and centred, wrapped paragraph text.
#[test]
fn clusters_sit_on_rendered_glyphs() {
    let mut e = TextEngine::new();
    let big = CharStyle { size_pt: 40.0, ..Default::default() };
    let small = CharStyle { size_pt: 18.0, ..Default::default() };
    let mixed =
        TextLayer { text: "HOHOHO".into(), runs: vec![TextRun { len: 3, style: big.clone() }, TextRun { len: 3, style: small.clone() }], ..Default::default() };
    let boxed = with_para(
        TextLayer { shape: TextShape::Box { x: 0.0, y: 0.0, width: 150.0, height: 200.0 }, ..styled("HOH HOH HOH HOH", small.clone()) },
        ParagraphStyle { align: TextAlign::Center, ..Default::default() },
    );
    let cases = [
        ("plain", styled("HOHOH", big.clone())),
        ("tracking", styled("HOHOH", CharStyle { tracking: 300.0, ..big.clone() })),
        ("hscale", styled("HOHOH", CharStyle { horizontal_scale: 1.6, ..big.clone() })),
        ("kerned", styled("HOHOH", CharStyle { kern: 250.0, kerning: photocraft_doc::text::Kerning::Optical, ..big.clone() })),
        ("mixed", mixed),
        ("box", boxed),
    ];
    for (name, t) in cases {
        let t = TextLayer { transform: Affine::translate(7.0, 60.0), ..t };
        let (l, r) = e.render(&t, 72.0, PixelFormat::RGBA8);
        assert!(l.lines.len() >= if name == "box" { 2 } else { 1 }, "{name}");
        for c in l.clusters.iter().filter(|c| !t.text[c.range.clone()].trim().is_empty()) {
            let ln = &l.lines[c.line];
            // Ink under the cluster's middle, between the line's ascent and descent.
            let col = photocraft_geom::Rect::new(
                (c.x + c.advance * 0.3 + 7.0).floor() as i32,
                (ln.baseline - ln.ascent + 60.0).floor() as i32,
                (c.x + c.advance * 0.55 + 7.0).ceil() as i32,
                (ln.baseline + ln.descent + 60.0).ceil() as i32,
            );
            assert!(alpha_sum(&r.surface, col) > 1.0, "{name}: no ink under cluster {:?} ({col:?})", c.range);
            let y = ln.baseline - ln.ascent * 0.4;
            assert_eq!(l.hit_test(c.x + c.advance * 0.2, y), c.range.start, "{name}: left part of {:?}", c.range);
            assert_eq!(l.hit_test(c.x + c.advance * 0.8, y), c.range.end, "{name}: right part of {:?}", c.range);
            let (cx, top, bottom) = l.caret(c.range.start);
            assert!((cx - c.x).abs() < 1e-3 && top < y && bottom > y, "{name}: caret at {:?}", c.range);
        }
    }
}

fn runs_of(text: &str, styles: &[(usize, CharStyle)]) -> TextLayer {
    TextLayer { text: text.into(), runs: styles.iter().map(|(len, style)| TextRun { len: *len, style: style.clone() }).collect(), ..Default::default() }
}

/// Manual kerning (1/1000 em) after a character moves everything after it by kern × size.
#[test]
fn manual_kerning_moves_the_next_glyph() {
    use photocraft_doc::text::Kerning;
    let mut e = TextEngine::new();
    let s = CharStyle { size_pt: 100.0, ..Default::default() };
    let plain = e.layout(&styled("HOH", s.clone()), 72.0);
    let kerned = e.layout(&runs_of("HOH", &[(1, CharStyle { kern: 100.0, ..s.clone() }), (2, s.clone())]), 72.0);
    let x = |l: &crate::TextLayout, i: usize| l.glyphs[i].x;
    assert_eq!(x(&kerned, 0), x(&plain, 0));
    // 100/1000 em at 100 px = 10 px, for the next glyph and everything after it.
    assert!((x(&kerned, 1) - x(&plain, 1) - 10.0).abs() < 1e-3, "{} vs {}", x(&kerned, 1), x(&plain, 1));
    assert!((x(&kerned, 2) - x(&plain, 2) - 10.0).abs() < 1e-3);
    assert!((width(&kerned) - width(&plain) - 10.0).abs() < 1e-3);
    // Carets follow: the cluster after the kerned pair starts 10 px later.
    assert!((kerned.caret(1).0 - plain.caret(1).0 - 10.0).abs() < 1e-3);
    // Negative kerning tightens; kerning on the last character doesn't move anything.
    let tight = e.layout(&runs_of("HOH", &[(1, CharStyle { kern: -50.0, ..s.clone() }), (2, s.clone())]), 72.0);
    assert!((x(&tight, 1) - x(&plain, 1) + 5.0).abs() < 1e-3);
    let last = e.layout(&runs_of("HOH", &[(2, s.clone()), (1, CharStyle { kern: 500.0, ..s.clone() })]), 72.0);
    assert!((width(&last) - width(&plain)).abs() < 1e-3);
    // Off replaces the font's pair kerning: "AV" with Off is wider than with Metrics.
    let mut av = |st: CharStyle| e.layout(&styled("AV", st), 72.0).glyphs[1].x;
    let metric = av(s.clone());
    let off = av(CharStyle { kerning: Kerning::Off, ..s.clone() });
    assert!(off > metric + 1.0, "Inter kerns AV: {off} vs {metric}");
    // Centred point text stays centred around the anchor with kerning.
    let centred = with_para(
        runs_of("HOH", &[(1, CharStyle { kern: 300.0, ..s.clone() }), (2, s.clone())]),
        ParagraphStyle { align: TextAlign::Center, ..Default::default() },
    );
    let l = e.layout(&centred, 72.0);
    assert!((l.lines[0].x0 + l.lines[0].x1).abs() < 0.5, "{:?}", l.lines[0]);
}

/// Optical kerning computes pair spacing from the outlines: tighter for open pairs ("AV", "To")
/// than the unkerned advance, about neutral for straight stems, and never absurd.
#[test]
fn optical_kerning_tightens_open_pairs() {
    use photocraft_doc::text::Kerning;
    let mut e = TextEngine::new();
    let s = CharStyle { size_pt: 100.0, ..Default::default() };
    let gap = |e: &mut TextEngine, text: &str, k: Kerning| {
        let l = e.layout(&styled(text, CharStyle { kerning: k, ..s.clone() }), 72.0);
        l.glyphs[1].x - l.glyphs[0].x
    };
    for pair in ["AV", "To", "LT", "Ty"] {
        let off = gap(&mut e, pair, Kerning::Off);
        let optical = gap(&mut e, pair, Kerning::Optical);
        assert!(optical < off - 3.0, "{pair}: optical {optical} vs unkerned {off}");
    }
    for pair in ["HH", "nn", "oo", "HO"] {
        let off = gap(&mut e, pair, Kerning::Off);
        let optical = gap(&mut e, pair, Kerning::Optical);
        assert!((optical - off).abs() < 6.0, "{pair}: optical {optical} vs unkerned {off}");
    }
    // A space breaks the pair; a manual kern replaces the automatic one (as in Photoshop).
    assert_eq!(gap(&mut e, "A V", Kerning::Optical), gap(&mut e, "A V", Kerning::Off));
    for mode in [Kerning::Optical, Kerning::Metrics] {
        let l = e.layout(&styled("AV", CharStyle { kerning: mode, kern: 100.0, ..s.clone() }), 72.0);
        let off = gap(&mut e, "AV", Kerning::Off);
        assert!((l.glyphs[1].x - l.glyphs[0].x - off - 10.0).abs() < 1e-3, "{mode:?}");
    }
}

/// A mode change splits shaping runs: the pairs on both sides of a manually kerned character
/// lose their automatic kerning (Photoshop renders it the same way).
#[test]
fn kerning_modes_split_pairs() {
    use photocraft_doc::text::Kerning;
    let mut e = TextEngine::new();
    let s = CharStyle { size_pt: 100.0, ..Default::default() };
    let off = CharStyle { kerning: Kerning::Off, ..s.clone() };
    let xs = |e: &mut TextEngine, t: &TextLayer| e.layout(t, 72.0).glyphs.iter().map(|g| g.x).collect::<Vec<_>>();
    let metric = xs(&mut e, &styled("AVAV", s.clone()));
    let plain = xs(&mut e, &styled("AVAV", off.clone()));
    let mixed = xs(&mut e, &runs_of("AVAV", &[(2, s.clone()), (1, off.clone()), (1, s.clone())]));
    let adv = |v: &[f32], i: usize| v[i + 1] - v[i];
    assert!((adv(&mixed, 0) - adv(&metric, 0)).abs() < 1e-3, "AV before stays kerned");
    assert!((adv(&mixed, 1) - adv(&plain, 1)).abs() < 1e-3, "VA into the manual character");
    assert!((adv(&mixed, 2) - adv(&plain, 2)).abs() < 1e-3, "AV out of it");
}

#[test]
fn japanese_dictionary_word_boundaries() {
    // Use only the existing bundled Latin fonts: segmentation must not require a CJK font.
    let text = "私は学生です";
    let mut fonts = fonts::FontDb::new();
    let mut context = parley::LayoutContext::<[u8; 4]>::new();
    let mut layout = parley::Layout::new();
    let mut builder = context.ranged_builder(&mut fonts.fcx, text, 1.0, false);
    builder.push_default(parley::StyleProperty::FontFamily(parley::FontFamily::named("Inter")));
    // Suppress CJK line-break opportunities so these flags expose word boundaries alone.
    builder.push_default(parley::StyleProperty::WordBreak(parley::WordBreak::KeepAll));
    builder.build_into(&mut layout, text);
    layout.break_all_lines(None);
    let mut boundaries = Vec::new();
    for line in layout.lines() {
        for run in line.runs() {
            for cluster in run.clusters() {
                if cluster.is_word_boundary() {
                    boundaries.push(cluster.text_range().start);
                }
            }
        }
    }
    assert_eq!(boundaries, vec![0, 3, 6, 12]);
}

#[test]
fn japanese_box_text_preserves_wrap_boundaries() {
    let mut engine = TextEngine::new();
    let mut text = point("日本語の文章を折り返します。", 12.0);
    text.shape = TextShape::Box { x: 0.0, y: 0.0, width: 40.0, height: 1000.0 };
    let layout = engine.layout(&text, 72.0);
    assert!(layout.lines.len() > 1);
    let mut end = 0;
    for line in &layout.lines {
        assert_eq!(line.range.start, end);
        let content = text.text.get(line.range.clone()).expect("UTF-8 line boundaries");
        assert!(!content.starts_with('。'), "closing punctuation must stay with its preceding text");
        end = line.range.end;
    }
    assert_eq!(end, text.text.len());
}

/// Which craft-fonts family drew the glyphs of `l` (matched by the embedded bytes).
fn craft_family_of(l: &crate::TextLayout) -> Vec<&'static str> {
    let mut v = Vec::new();
    for g in &l.glyphs {
        let Some(face) = l.faces.get(g.face as usize) else { continue };
        let data: &[u8] = face.font.data.as_ref();
        if let Some(f) = crate::CRAFT_FONTS.iter().find(|f| std::ptr::eq(f.bytes.as_ptr(), data.as_ptr()) && f.bytes.len() == data.len())
            && !v.contains(&f.family)
        {
            v.push(f.family);
        }
    }
    v
}

#[test]
fn craft_fonts_cover_japanese_without_system_fonts() {
    if !crate::CRAFT_FONTS.iter().any(|f| f.is_japanese()) {
        eprintln!("skipping: built without craft-fonts (set CRAFT_FONTS_DIR to a craft-fonts checkout)");
        return;
    }
    let mut e = TextEngine::new();
    let text = "日本語の文字、カタカナ。";
    let l = e.layout(&point(text, 24.0), 72.0);
    assert_eq!(l.glyphs.len(), text.chars().count());
    assert!(l.glyphs.iter().all(|g| g.id != 0), "no .notdef with craft-fonts");
    // Sans (Inter) runs fall back to the Gothic UI family.
    assert_eq!(craft_family_of(&l), vec![crate::craft_fonts::UI_JAPANESE_FAMILY]);
    // Serif runs fall back to a Mincho face when the build has one (not the web build).
    if crate::CRAFT_FONTS.iter().any(|f| f.is_mincho()) {
        let mut t = point(text, 24.0);
        t.font_family = "Times New Roman".into();
        let l = e.layout(&t, 72.0);
        assert!(l.glyphs.iter().all(|g| g.id != 0));
        let fams = craft_family_of(&l);
        assert!(fams.len() == 1 && fams[0].contains("Mincho"), "{fams:?}");
    }
    // Latin keeps Inter.
    let l = e.layout(&point("Layer 1", 24.0), 72.0);
    assert!(craft_family_of(&l).is_empty());
}

#[test]
fn works_without_craft_fonts() {
    // Whatever the build: the bundled fonts load, Latin lays out, and Japanese never panics
    // (without craft-fonts or system fonts it may be .notdef).
    let mut e = TextEngine::new();
    assert!(e.fonts.has_family("Inter"));
    let l = e.layout(&point("日本語 Latin", 12.0), 72.0);
    assert_eq!(l.glyphs.len(), "日本語 Latin".chars().count());
    for f in crate::CRAFT_FONTS {
        assert!(e.fonts.has_family(f.family), "{} registered under its manifest name", f.family);
    }
    if crate::CRAFT_FONTS.is_empty() {
        assert!(crate::craft_fonts::japanese_families().is_empty());
        let fb = fonts::fallback_candidates(&crate::cjk::script_order(Some("ja")));
        assert!(!fb.iter().any(|f| f.contains("BIZ UD")));
    }
}

/// The binary search must pick the run the reverse scan it replaced picked,
/// including after zero-length runs (equal starts) and before the first start.
#[test]
fn run_index_at_matches_the_reverse_scan() {
    let starts = [0, 3, 3, 3, 7, 10, 10];
    for off in 0..14 {
        let scan = starts.iter().rposition(|&s| s <= off).unwrap_or(0);
        assert_eq!(crate::layout::run_index_at(&starts, off), scan, "offset {off}");
    }
    assert_eq!(crate::layout::run_index_at(&[2, 5], 0), 0);
    assert_eq!(crate::layout::run_index_at(&[], 4), 0);
}

#[test]
fn word_and_line_navigation() {
    use crate::layout::{byte_index, char_index, hit_char, line_edge, line_index, line_step, word_boundary};
    assert_eq!(word_boundary("hello big world", 0, true), 5);
    assert_eq!(word_boundary("hello big world", 7, false), 6);
    assert_eq!(word_boundary("hello big world", 15, false), 10);
    assert_eq!(word_boundary("hello", 0, false), 0);
    assert_eq!(word_boundary("hello", 5, true), 5);
    assert_eq!(word_boundary("", 4, true), 0);
    assert_eq!(word_boundary("ab", 100, true), 2);
    assert_eq!(word_boundary("ab, cd", 0, true), 2);
    assert_eq!(word_boundary("ab, cd", 2, true), 6);
    assert_eq!(word_boundary("Größe", 0, true), 5);

    let mut e = TextEngine::new();
    let text = "AäB\ncd";
    for vertical in [false, true] {
        let mut t = point(text, 20.0);
        if vertical {
            t.orientation = Orientation::Vertical;
        }
        let l = e.layout(&t, 72.0);
        let n = text.chars().count();
        for i in 0..=n {
            let b = byte_index(text, i);
            let [(x0, y0), (x1, y1)] = l.caret_segment(b);
            let (idx, line) = hit_char(&l, text, (x0 + x1) / 2.0, (y0 + y1) / 2.0);
            assert_eq!(idx, i, "vertical {vertical} index {i}");
            assert_eq!(line, line_index(&l, b), "vertical {vertical} index {i}");
        }
        assert!(l.lines.len() >= 2, "vertical {vertical}");
        let end0 = char_index(text, l.lines[0].range.end);
        let start1 = char_index(text, l.lines[1].range.start);
        assert_eq!(line_edge(&l, text, 1, true), end0, "vertical {vertical}");
        assert_eq!(line_edge(&l, text, 1, false), 0, "vertical {vertical}");
        assert_eq!(line_edge(&l, text, start1, false), start1, "vertical {vertical}");
        assert_eq!(line_edge(&l, text, start1, true), n, "vertical {vertical}");
        let x = l.caret(byte_index(text, 0)).0;
        let next = line_step(&l, text, 0, x, 1);
        assert!((start1..=n).contains(&next), "vertical {vertical} line_step -> {next}");
        assert_eq!(line_step(&l, text, 0, x, -1), 0, "vertical {vertical}");
        assert_eq!(line_step(&l, text, n, x, 1), n, "vertical {vertical}");
    }

    // A remembered column stays on the short line's start; the caret's own x falls off its end.
    let text = "WWWWWW\nI";
    let l = e.layout(&point(text, 30.0), 72.0);
    let end0 = line_edge(&l, text, 0, true);
    // end0 is the first line's end, which is not the second line. Step from there.
    let kept = line_step(&l, text, end0, l.caret(0).0, 1);
    let jumped = line_step(&l, text, end0, l.caret(byte_index(text, end0)).0, 1);
    assert_eq!(kept, char_index(text, l.lines[1].range.start), "kept column");
    assert_eq!(jumped, char_index(text, l.lines[1].range.end), "own column");
    assert!(jumped > kept);
}

#[test]
fn release_craft_text_language_selects_han_forms_without_overriding_requested_faces() {
    if !crate::CRAFT_FONTS.iter().any(|font| font.family == "Noto Sans CJK SC") || !crate::CRAFT_FONTS.iter().any(|font| font.is_japanese()) {
        assert!(std::env::var_os("CRAFT_FONTS_REQUIRED").is_none(), "required release CJK fonts missing");
        return;
    }
    let mut e = TextEngine::new();
    for (language, expected) in [("ja-JP", "BIZ UDPGothic"), ("zh-Hans", "Noto Sans CJK SC")] {
        let mut layer = point("日本語", 24.);
        let mut style = layer.char_runs()[0].style.clone();
        style.language = Some(language.into());
        layer.runs = vec![TextRun { len: layer.text.len(), style }];
        assert_eq!(craft_family_of(&e.layout(&layer, 72.)), vec![expected]);
    }
    let mut chosen = point("日本語の文字", 24.);
    chosen.font_family = "Noto Sans CJK SC".into();
    assert_eq!(craft_family_of(&e.layout(&chosen, 72.)), vec!["Noto Sans CJK SC"], "an explicitly selected face wins over inferred language");
}

/// The four values after the `TySh` warp descriptor are big-endian f32, as Photoshop writes them:
/// zeros for unwarped type, the text-space bounds for warped type (upstream PhotoCraft 6f1c4481).
#[test]
fn tysh_trailing_bounds_are_f32() {
    use photocraft_doc::text::TextWarp;
    let tail = |b: &[u8]| -> [f32; 4] {
        let t = b.get(b.len() - 16..).unwrap();
        std::array::from_fn(|i| f32::from_be_bytes(t[i * 4..i * 4 + 4].try_into().unwrap()))
    };
    let ink = [0.0, -34.316406, 288.90625, 15.058594];
    let plain = crate::psd::build_tysh(&point("Type", 20.0), 72.0, Some(ink));
    assert_eq!(tail(&plain), [0.0; 4]);
    let warped = TextLayer {
        warp: Some(TextWarp { style: "warpArc".into(), value: 50.0, horizontal_distortion: 0.0, vertical_distortion: 0.0, horizontal: true }),
        ..point("Type", 20.0)
    };
    let bytes = crate::psd::build_tysh(&warped, 72.0, Some(ink));
    assert_eq!(tail(&bytes), ink);
    let parsed = crate::psd::parse_tysh(&bytes).unwrap();
    assert_eq!(parsed.bounds, ink);
    assert_eq!(crate::psd::write_tysh(&parsed), bytes);
}

/// A word wider than its paragraph box wraps at the box edge instead of running past it;
/// a normal break opportunity still wins, and a box that fits the word lays out as before.
#[test]
fn a_word_wider_than_the_paragraph_box_breaks_at_the_box_edge() {
    let mut e = TextEngine::new();
    let word = "BLOQUEADO?!";
    let alone = e.layout(&point(word, 12.0), 72.0);
    assert_eq!(alone.lines.len(), 1, "{:?}", alone.lines);
    let word_width = width(&alone);
    let narrow = 30.0;
    assert!(word_width > narrow * 2.0, "{word_width}");

    let mut t = point(word, 12.0);
    t.shape = TextShape::Box { x: 0.0, y: 0.0, width: narrow, height: 200.0 };
    let l = e.layout(&t, 72.0);
    assert!(l.lines.len() >= 2, "{:?}", l.lines);
    for line in &l.lines {
        assert!(line.x1 <= narrow + 0.5, "{line:?}");
    }
    let joined: String = l.lines.iter().map(|l| &word[l.range.clone()]).collect();
    assert_eq!(joined, word);

    t.shape = TextShape::Box { x: 0.0, y: 0.0, width: word_width + 20.0, height: 200.0 };
    let fits = e.layout(&t, 72.0);
    assert_eq!(fits.lines.len(), 1, "{:?}", fits.lines);
    assert!((width(&fits) - word_width).abs() < 0.01, "{} vs {word_width}", width(&fits));

    let mut spaced = point("ab cd", 12.0);
    spaced.shape = TextShape::Box { x: 0.0, y: 0.0, width: narrow, height: 200.0 };
    let l = e.layout(&spaced, 72.0);
    assert_eq!(l.lines.len(), 2, "{:?}", l.lines);
    assert_eq!(l.lines[1].range.start, 3, "{:?}", l.lines);
}

#[test]
fn raster_preserves_hdr_and_signed_float_text_colors() {
    let mut e = TextEngine::new();
    for alpha in [1.0, 0.4] {
        let color = Color::rgba(2.5, -0.25, 0.5, alpha);
        let style = CharStyle { size_pt: 48.0, color, ..Default::default() };
        let (_, rendered) = e.render(&styled("HDR", style), 72.0, PixelFormat::RGBA32F);
        let pixels = rendered.surface.read_region(rendered.rect);
        let mut covered = 0;
        for pixel in pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 0.01) {
            covered += 1;
            for channel in 0..3 {
                assert!((pixel[channel] - color.c[channel]).abs() < 1e-5, "alpha={alpha}, pixel={pixel:?}");
            }
            assert!(pixel[3] <= alpha + 1e-6);
        }
        assert!(covered > 100);
    }
}

#[test]
fn raster_integer_text_colors_stay_bounded() {
    let mut e = TextEngine::new();
    for format in [PixelFormat::RGBA8, PixelFormat::RGBA16] {
        let style = CharStyle { size_pt: 48.0, color: Color::rgba(2.5, -0.25, 0.5, 0.4), ..Default::default() };
        let (_, rendered) = e.render(&styled("HDR", style), 72.0, format);
        let pixels = rendered.surface.read_region(rendered.rect);
        let mut covered = 0;
        for pixel in pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 0.01) {
            covered += 1;
            assert_eq!(&pixel[..2], &[1.0, 0.0]);
            assert!((pixel[2] - 0.5).abs() < 1.0 / 255.0);
            assert!(pixel[3] <= 0.4 + 1.0 / 255.0);
        }
        assert!(covered > 100);
    }
}

/// Signs no text face has: ⌖ (U+2316, Miscellaneous Technical) and ⤒ (U+2912, Supplemental
/// Arrows-B). They drew as .notdef boxes because no symbol font was a fallback candidate.
const SYMBOLS: [char; 2] = ['\u{2316}', '\u{2912}'];

#[test]
fn symbols_fall_back_to_installed_symbol_fonts() {
    let mut e = TextEngine::with_system_fonts();
    for c in SYMBOLS {
        // An installed symbol family, asked for by name, draws the sign. A character no installed
        // symbol family has is skipped.
        let sample = c.to_string();
        let Some(hit) = fonts::SYMBOL_FAMILIES.iter().copied().find(|f| {
            e.fonts.has_family(f) && {
                let direct = TextLayer { text: sample.clone(), font_family: (*f).to_string(), size_pt: 24.0, ..Default::default() };
                let l = e.layout(&direct, 72.0);
                !l.glyphs.is_empty() && l.glyphs.iter().all(|g| g.id != 0)
            }
        }) else {
            eprintln!("skipped U+{:04X}: no installed symbol font has it", c as u32);
            continue;
        };
        // After a Latin letter in a font without the sign, it falls back instead of drawing a box,
        // and the Latin keeps the chosen face.
        let l = e.layout(&point(&format!("A {c}"), 24.0), 72.0);
        assert!(l.glyphs.iter().all(|g| g.id != 0), "U+{:04X} drawn with .notdef although {hit} is installed", c as u32);
        let latin = l.glyphs.first().map(|g| g.face);
        assert!(l.glyphs.iter().any(|g| Some(g.face) != latin), "Latin and U+{:04X} drawn with the same face", c as u32);
    }
}

#[test]
fn symbol_fallback_candidates_cover_every_platform() {
    // Runs without these fonts: Windows (Segoe UI Symbol), macOS (Apple Symbols) and Linux (the
    // Noto symbol and math fonts, under the names fontconfig gives and the "Symbols2" spelling
    // some packages use) each have a symbol font in the candidates, after the text faces and the
    // emoji fonts, so a symbol font only draws what they lack.
    for order in [crate::cjk::script_order(None), crate::cjk::script_order(Some("ja"))] {
        let fb = fonts::fallback_candidates(&order);
        let earlier = ["Noto Sans", "Segoe UI", "DejaVu Sans", "Apple Color Emoji", "Segoe UI Emoji", "Noto Color Emoji"]
            .map(|f| fb.iter().position(|x| *x == f).unwrap_or_else(|| panic!("{f} missing from {fb:?}")));
        for fam in ["Segoe UI Symbol", "Apple Symbols", "Noto Sans Symbols", "Noto Sans Symbols 2", "Noto Sans Symbols2", "Noto Sans Math"] {
            assert!(fonts::SYMBOL_FAMILIES.contains(&fam), "{fam} not a symbol family");
            let i = fb.iter().position(|f| *f == fam).unwrap_or_else(|| panic!("{fam} missing from {fb:?}"));
            assert!(earlier.iter().all(|t| *t < i), "{fam} ahead of a text or emoji face in {fb:?}");
        }
    }
}

/// A layer whose `TySh` EngineData is `edit`ed from what `layer` builds, as a file would hold it.
fn with_engine_data(layer: &TextLayer, edit: impl FnOnce(&mut crate::engine_data::Value)) -> TextLayer {
    let mut tysh = crate::psd::parse_tysh(&crate::psd::build_tysh(layer, 72.0, None)).unwrap();
    let mut e = crate::psd::engine_data(&tysh.text).unwrap();
    edit(&mut e);
    let item = tysh.text.items.iter_mut().find(|(k, _)| k.is("EngineData")).unwrap();
    item.1 = photocraft_psd::descriptor::Value::RawData(crate::engine_data::write(&e));
    TextLayer { psd_raw: Some(crate::psd::write_tysh(&tysh).into()), ..layer.clone() }
}

fn rebuilt_engine_data(layer: &TextLayer) -> crate::engine_data::Value {
    crate::psd::engine_data(&crate::psd::parse_tysh(&crate::psd::build_tysh(layer, 72.0, None)).unwrap().text).unwrap()
}

/// An edit rebuilds the paragraph runs from the model, which has no word spacing, hyphenation
/// zone, composer, kinsoku or leading type. Each paragraph keeps the file's values for those,
/// while the keys the model holds take the edited values.
#[test]
fn tysh_rebuild_keeps_paragraph_keys_the_model_does_not_hold() {
    use crate::engine_data::Value as E;
    let source = TextLayer {
        paragraphs: vec![
            ParagraphRun { len: 4, style: ParagraphStyle { align: TextAlign::Right, ..Default::default() } },
            ParagraphRun { len: 3, style: ParagraphStyle::default() },
        ],
        ..point("One\nTwo", 20.0)
    };
    let file = with_engine_data(&source, |e| {
        let Some(E::Array(runs)) = e.get_mut("EngineDict").and_then(|d| d.get_mut("ParagraphRun")).and_then(|r| r.get_mut("RunArray")) else {
            panic!("paragraph runs")
        };
        for (i, r) in runs.iter_mut().enumerate() {
            let props = r.get_mut("ParagraphSheet").and_then(|s| s.get_mut("Properties")).unwrap();
            props.set("WordSpacing", E::Array(vec![E::Real(0.5), E::Real(1.0), E::Real(1.5)]));
            props.set("Zone", E::Real(30.0 + i as f64));
            props.set("EveryLineComposer", E::Bool(true));
            props.set("LeadingType", E::Int(1));
        }
    });
    // The edit: new words, and the first paragraph centred.
    let mut edited = TextLayer { text: "Uno\nDos".into(), ..file };
    edited.paragraphs = vec![
        ParagraphRun { len: 4, style: ParagraphStyle { align: TextAlign::Center, ..Default::default() } },
        ParagraphRun { len: 3, style: ParagraphStyle::default() },
    ];
    let e = rebuilt_engine_data(&edited);
    let runs = e.path(&["EngineDict", "ParagraphRun", "RunArray"]).and_then(E::as_array).unwrap();
    assert_eq!(runs.len(), 2);
    for (i, r) in runs.iter().enumerate() {
        let p = r.path(&["ParagraphSheet", "Properties"]).unwrap();
        assert_eq!(p.get("Zone").and_then(E::as_f64), Some(30.0 + i as f64), "paragraph {i} keeps its own zone");
        assert_eq!(p.get("LeadingType").and_then(E::as_i64), Some(1));
        assert_eq!(p.get("EveryLineComposer").and_then(E::as_bool), Some(true));
        assert_eq!(p.get("WordSpacing").and_then(E::as_array).map(<[E]>::len), Some(3));
    }
    let justification = |i: usize| runs[i].path(&["ParagraphSheet", "Properties", "Justification"]).and_then(E::as_i64);
    assert_eq!(justification(0), Some(2), "the edited alignment is written");
    assert_eq!(justification(1), Some(0));
}

/// The kept keys follow their text when an edit changes its length, not the offset where the
/// paragraph or style run now starts.
#[test]
fn tysh_rebuild_keeps_keys_with_their_text_when_the_length_changes() {
    use crate::engine_data::Value as E;
    let paragraph_file = with_engine_data(
        &TextLayer {
            paragraphs: vec![
                ParagraphRun { len: 4, style: ParagraphStyle::default() },
                ParagraphRun { len: 3, style: ParagraphStyle { align: TextAlign::Right, ..Default::default() } },
            ],
            ..point("One\nTwo", 20.0)
        },
        |e| {
            let Some(E::Array(runs)) = e.get_mut("EngineDict").and_then(|d| d.get_mut("ParagraphRun")).and_then(|r| r.get_mut("RunArray")) else {
                panic!("paragraph runs")
            };
            for (i, r) in runs.iter_mut().enumerate() {
                r.get_mut("ParagraphSheet").and_then(|s| s.get_mut("Properties")).unwrap().set("Zone", E::Real(30.0 + i as f64));
            }
        },
    );
    let zones = |text: &str, lens: &[usize]| {
        let paragraphs = lens.iter().map(|len| ParagraphRun { len: *len, style: ParagraphStyle::default() }).collect();
        let e = rebuilt_engine_data(&TextLayer { text: text.into(), paragraphs, ..paragraph_file.clone() });
        let runs = e.path(&["EngineDict", "ParagraphRun", "RunArray"]).and_then(E::as_array).unwrap().to_vec();
        runs.iter().map(|r| r.path(&["ParagraphSheet", "Properties", "Zone"]).and_then(E::as_f64)).collect::<Vec<_>>()
    };
    let inserted = zones("Zero\nOne\nTwo", &[5, 4, 3]);
    assert_eq!(inserted[1..], [Some(30.0), Some(31.0)], "text inserted before the paragraphs");
    assert_eq!(zones("Two", &[3]), [Some(31.0)], "the first paragraph deleted");

    let sized = |size_pt| CharStyle { font_family: "Inter".into(), size_pt, ..Default::default() };
    let source = TextLayer { runs: vec![TextRun { len: 3, style: sized(20.0) }, TextRun { len: 1, style: sized(30.0) }], ..point("XXAB", 20.0) };
    let style_file = with_engine_data(&source, |e| {
        let Some(E::Array(runs)) = e.get_mut("EngineDict").and_then(|d| d.get_mut("StyleRun")).and_then(|r| r.get_mut("RunArray")) else {
            panic!("style runs")
        };
        for (r, language) in runs.iter_mut().zip([1, 2]) {
            r.get_mut("StyleSheet").and_then(|s| s.get_mut("StyleSheetData")).unwrap().set("Language", E::Int(language));
        }
    });
    let languages = |text: &str, runs: Vec<TextRun>| {
        let e = rebuilt_engine_data(&TextLayer { text: text.into(), runs, ..style_file.clone() });
        let runs = e.path(&["EngineDict", "StyleRun", "RunArray"]).and_then(E::as_array).unwrap().to_vec();
        runs.iter().map(|r| r.path(&["StyleSheet", "StyleSheetData", "Language"]).and_then(E::as_i64)).collect::<Vec<_>>()
    };
    let two = |a, b| vec![TextRun { len: a, style: sized(20.0) }, TextRun { len: b, style: sized(30.0) }];
    assert_eq!(languages("AB", two(1, 1)), [Some(1), Some(2)], "text deleted before the runs");
    assert_eq!(languages("XXXXXAB", two(6, 1)), [Some(1), Some(2)], "text inserted before the runs");
}

/// A template whose run lengths don't pair up with its runs can't say which run covers a place,
/// so no keys are kept from it.
#[test]
fn tysh_rebuild_ignores_a_template_with_malformed_run_lengths() {
    use crate::engine_data::Value as E;
    let sized = |size_pt| CharStyle { font_family: "Inter".into(), size_pt, ..Default::default() };
    let source = TextLayer { runs: vec![TextRun { len: 1, style: sized(20.0) }, TextRun { len: 1, style: sized(30.0) }], ..point("AB", 20.0) };
    let file = with_engine_data(&source, |e| {
        let sr = e.get_mut("EngineDict").and_then(|d| d.get_mut("StyleRun")).unwrap();
        let Some(E::Array(runs)) = sr.get_mut("RunArray") else { panic!("style runs") };
        for (r, no_break) in runs.iter_mut().zip([true, false]) {
            r.get_mut("StyleSheet").and_then(|s| s.get_mut("StyleSheetData")).unwrap().set("NoBreak", E::Bool(no_break));
        }
        sr.set("RunLengthArray", E::Array(vec![E::Int(1)]));
    });
    let e = rebuilt_engine_data(&TextLayer { text: "AC".into(), ..file });
    let runs = e.path(&["EngineDict", "StyleRun", "RunArray"]).and_then(E::as_array).unwrap();
    assert!(runs.iter().all(|r| r.path(&["StyleSheet", "StyleSheetData", "NoBreak"]).is_none()));
}

/// When an edit splits a style run, every new run keeps the style keys the model doesn't hold
/// from the run it came from, and an OpenType feature the model turned off is not revived.
#[test]
fn tysh_rebuild_split_runs_keep_style_keys_the_model_does_not_hold() {
    use crate::engine_data::Value as E;
    let base = CharStyle { features: vec![FontFeature { tag: "swsh".into(), value: 1 }], ..Default::default() };
    let file = with_engine_data(&styled("Hello", base.clone()), |e| {
        let Some(E::Array(runs)) = e.get_mut("EngineDict").and_then(|d| d.get_mut("StyleRun")).and_then(|r| r.get_mut("RunArray")) else {
            panic!("style runs")
        };
        for r in runs.iter_mut() {
            let data = r.get_mut("StyleSheet").and_then(|s| s.get_mut("StyleSheetData")).unwrap();
            data.set("Language", E::Int(14));
            data.set("NoBreak", E::Bool(true));
            assert_eq!(data.get("Swash").and_then(E::as_bool), Some(true));
        }
    });
    let plain = CharStyle { features: vec![], ..base };
    let wide = CharStyle { tracking: 200.0, ..plain.clone() };
    let edited = TextLayer { runs: vec![TextRun { len: 2, style: plain }, TextRun { len: 3, style: wide }], ..file };
    let e = rebuilt_engine_data(&edited);
    let runs = e.path(&["EngineDict", "StyleRun", "RunArray"]).and_then(E::as_array).unwrap();
    assert!(runs.len() >= 2, "the edit splits the run");
    for r in runs {
        let d = r.path(&["StyleSheet", "StyleSheetData"]).unwrap();
        assert_eq!(d.get("Language").and_then(E::as_i64), Some(14));
        assert_eq!(d.get("NoBreak").and_then(E::as_bool), Some(true));
        assert_ne!(d.get("Swash").and_then(E::as_bool), Some(true), "swash was turned off");
    }
    let tracking: Vec<_> = runs.iter().filter_map(|r| r.path(&["StyleSheet", "StyleSheetData", "Tracking"]).and_then(E::as_i64)).collect();
    assert!(tracking.contains(&0) && tracking.contains(&200), "the edited tracking is written: {tracking:?}");
}

/// A platform anti-alias mode keeps the file's own EngineData number (7 in files seen), which no
/// named mode uses; a switch to a named mode writes that mode's number.
#[test]
fn tysh_rebuild_keeps_the_platform_antialias_number() {
    use crate::engine_data::Value as E;
    let file = with_engine_data(&TextLayer { antialias: AntiAlias::Windows, ..point("Type", 20.0) }, |e| {
        e.get_mut("EngineDict").unwrap().set("AntiAlias", E::Int(7));
    });
    let number = |l: &TextLayer| rebuilt_engine_data(l).path(&["EngineDict", "AntiAlias"]).and_then(E::as_i64);
    assert_eq!(number(&TextLayer { text: "Edited".into(), ..file.clone() }), Some(7));
    assert_eq!(number(&TextLayer { antialias: AntiAlias::Crisp, ..file }), Some(1));
}

/// Only a whole number in the range the format uses is kept for a platform mode.
#[test]
fn tysh_rebuild_writes_smooth_for_an_unusable_platform_antialias_number() {
    use crate::engine_data::Value as E;
    let source = TextLayer { antialias: AntiAlias::Windows, ..point("Type", 20.0) };
    for bad in [-5.0, 7.5, 1e300, 4.5] {
        let file = with_engine_data(&source, |e| e.get_mut("EngineDict").unwrap().set("AntiAlias", E::Real(bad)));
        let number = rebuilt_engine_data(&TextLayer { text: "Edited".into(), ..file }).path(&["EngineDict", "AntiAlias"]).and_then(E::as_i64);
        assert_eq!(number, Some(3), "{bad}");
    }
}

/// The model can merge characters whose file runs differ only in keys it doesn't hold. A rebuild
/// splits its run where the file's runs split, so each character keeps its own value, and a second
/// rebuild from that output keeps them too.
#[test]
fn tysh_rebuild_splits_runs_where_the_file_runs_differ() {
    use crate::engine_data::Value as E;
    let file = with_engine_data(&point("AB", 20.0), |e| {
        let sr = e.get_mut("EngineDict").and_then(|d| d.get_mut("StyleRun")).unwrap();
        let Some(E::Array(runs)) = sr.get_mut("RunArray") else { panic!("style runs") };
        let mut first = runs[0].clone();
        let mut second = runs[0].clone();
        for (r, no_break) in [(&mut first, true), (&mut second, false)] {
            r.get_mut("StyleSheet").and_then(|s| s.get_mut("StyleSheetData")).unwrap().set("NoBreak", E::Bool(no_break));
        }
        *runs = vec![first, second];
        sr.set("RunLengthArray", E::Array(vec![E::Int(1), E::Int(2)]));
    });
    let no_break_at = |e: &E, at: i64| {
        let lens = e.path(&["EngineDict", "StyleRun", "RunLengthArray"]).and_then(E::as_array).unwrap();
        let runs = e.path(&["EngineDict", "StyleRun", "RunArray"]).and_then(E::as_array).unwrap();
        let mut start = 0;
        for (r, n) in runs.iter().zip(lens) {
            start += n.as_i64().unwrap();
            if at < start {
                return r.path(&["StyleSheet", "StyleSheetData", "NoBreak"]).and_then(E::as_bool);
            }
        }
        None
    };
    let mut edited = file;
    edited.paragraphs = vec![ParagraphRun { len: 2, style: ParagraphStyle { align: TextAlign::Center, ..Default::default() } }];
    let e = rebuilt_engine_data(&edited);
    assert_eq!((no_break_at(&e, 0), no_break_at(&e, 1)), (Some(true), Some(false)));
    let refreshed = TextLayer { psd_raw: Some(crate::psd::build_tysh(&edited, 72.0, None).into()), ..edited.clone() };
    let e = rebuilt_engine_data(&refreshed);
    assert_eq!((no_break_at(&e, 0), no_break_at(&e, 1)), (Some(true), Some(false)), "a second rebuild keeps them");
}

/// The file's run starts are offsets in the old text. After `A` becomes an emoji, the start at 1
/// lands inside the emoji's surrogate pair; cutting there would make a run the importer reads as a
/// whole character, and `B` would take the emoji's size.
#[test]
fn tysh_rebuild_never_cuts_a_character_in_two() {
    use crate::engine_data::Value as E;
    let sized = |size_pt| CharStyle { font_family: "Inter".into(), size_pt, ..Default::default() };
    let source = TextLayer { runs: vec![TextRun { len: 1, style: sized(20.0) }, TextRun { len: 1, style: sized(30.0) }], ..point("AB", 20.0) };
    let file = with_engine_data(&source, |e| {
        let sr = e.get_mut("EngineDict").and_then(|d| d.get_mut("StyleRun")).unwrap();
        let Some(E::Array(runs)) = sr.get_mut("RunArray") else { panic!("style runs") };
        for (r, no_break) in runs.iter_mut().zip([true, false]) {
            r.get_mut("StyleSheet").and_then(|s| s.get_mut("StyleSheetData")).unwrap().set("NoBreak", E::Bool(no_break));
        }
    });
    let edited = TextLayer { text: "\u{1F600}B".into(), runs: vec![TextRun { len: 4, style: sized(20.0) }, TextRun { len: 1, style: sized(30.0) }], ..file };
    let back = crate::psd::text_layer_from_tysh(&crate::psd::build_tysh(&edited, 72.0, None), 72.0).unwrap();
    let runs = back.char_runs();
    let mut ends = runs.iter().scan(0, |at, r| {
        *at += r.len;
        Some((*at, r.style.size_pt))
    });
    let size_of_b = ends.find(|(end, _)| *end > 4).map(|(_, s)| s);
    let emoji = runs.first().map(|r| r.style.size_pt);
    assert!(size_of_b > emoji, "B keeps the larger size: emoji {emoji:?}, B {size_of_b:?}");
}

/// Every rebuilt style run copies the keys its template run holds that the model does not. A
/// large kept value, copied into each of many runs, stays within the copy budget: the oversized
/// value is left out, while the small kept keys still come through.
#[test]
fn tysh_rebuild_bounds_the_kept_keys_copied_into_each_run() {
    use crate::engine_data::Value as E;
    let text = "x".repeat(200);
    let sized = |size_pt| CharStyle { font_family: "Inter".into(), size_pt, ..Default::default() };
    let mut template = crate::psd::build_engine_data(&point(&text, 20.0), None, 72.0);
    let Some(E::Array(runs)) = template.get_mut("EngineDict").and_then(|d| d.get_mut("StyleRun")).and_then(|r| r.get_mut("RunArray")) else {
        panic!("style runs")
    };
    let sheet = runs[0].get_mut("StyleSheet").and_then(|s| s.get_mut("StyleSheetData")).unwrap();
    sheet.set("NoBreak", E::Bool(true));
    sheet.set("Huge", E::String("y".repeat(1 << 20)));
    let edited = TextLayer { runs: (0..200).map(|i| TextRun { len: 1, style: sized(if i % 2 == 0 { 20.0 } else { 30.0 }) }).collect(), ..point(&text, 20.0) };
    let e = crate::psd::build_engine_data(&edited, Some(template), 72.0);
    let runs = e.path(&["EngineDict", "StyleRun", "RunArray"]).and_then(E::as_array).unwrap();
    let sheets: Vec<_> = runs.iter().filter_map(|r| r.path(&["StyleSheet", "StyleSheetData"])).collect();
    assert!(sheets.len() > 100, "the edit splits the run: {}", sheets.len());
    let huge = sheets.iter().filter(|s| s.get("Huge").is_some()).count();
    assert!(huge < sheets.len(), "the 1 MiB value is not copied into all {} runs", sheets.len());
    assert!(sheets.iter().all(|s| s.get("NoBreak").and_then(E::as_bool) == Some(true)), "small kept keys stay");
}
