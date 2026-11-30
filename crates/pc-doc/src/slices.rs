//! Web slices (Slice tool, Layer › New Layer Based Slice, Save for Web): pure data plus the
//! auto-slice partition and Photoshop-style numbering.
//!
//! A document keeps its *user* slices (drawn with the Slice tool) and *layer-based* slices (they
//! follow a layer's bounds, effects included). *Auto* slices are never stored: they are the
//! rectangles that fill the rest of the canvas, recomputed whenever they are needed, exactly like
//! Photoshop regenerates them after every slice edit.

use std::collections::{BTreeSet, HashMap};

use photocraft_geom::Rect;
use serde::{Deserialize, Serialize};

use crate::{Document, LayerId};

/// Where a slice comes from (PSD `ESliceOrigin`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SliceOrigin {
    /// Fills the canvas around user and layer slices; regenerated, never edited.
    Auto,
    /// Follows a layer's content bounds (Layer › New Layer Based Slice).
    Layer,
    /// Drawn with the Slice tool (or promoted from an auto slice).
    #[default]
    User,
}

impl SliceOrigin {
    /// PSD resource 1050 code: 0 auto, 1 layer, 2 user.
    pub fn code(self) -> u32 {
        match self {
            SliceOrigin::Auto => 0,
            SliceOrigin::Layer => 1,
            SliceOrigin::User => 2,
        }
    }
    pub fn from_code(c: u32) -> Self {
        match c {
            0 => SliceOrigin::Auto,
            1 => SliceOrigin::Layer,
            _ => SliceOrigin::User,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            SliceOrigin::Auto => "auto",
            SliceOrigin::Layer => "layer",
            SliceOrigin::User => "user",
        }
    }
}

/// Slice Options › Slice Type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SliceKind {
    /// Exported as an image file.
    #[default]
    Image,
    /// An HTML cell with text (or nothing); no image is written.
    NoImage,
    /// A nested table (ImageReady legacy; exported like Image).
    Table,
}

impl SliceKind {
    /// PSD resource 1050 code: 0 no image, 1 image, 2 table.
    pub fn code(self) -> u32 {
        match self {
            SliceKind::NoImage => 0,
            SliceKind::Image => 1,
            SliceKind::Table => 2,
        }
    }
    pub fn from_code(c: u32) -> Self {
        match c {
            0 => SliceKind::NoImage,
            2 => SliceKind::Table,
            _ => SliceKind::Image,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            SliceKind::Image => "image",
            SliceKind::NoImage => "noImage",
            SliceKind::Table => "table",
        }
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Some(match s {
            "image" | "img" => SliceKind::Image,
            "noImage" | "none" | "no-image" => SliceKind::NoImage,
            "table" => SliceKind::Table,
            _ => return None,
        })
    }
}

/// One slice and its Slice Options.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Slice {
    /// Stable id (PSD `sliceID`), unique within the document.
    pub id: u32,
    pub group_id: u32,
    pub origin: SliceOrigin,
    /// The layer a layer-based slice follows.
    pub layer: Option<LayerId>,
    /// Slice Options › Name (empty = the generated `<document>_<NN>`).
    pub name: String,
    /// Document pixels. Layer-based slices: the layer's bounds (with effects) plus `outsets`.
    pub rect: Rect,
    pub kind: SliceKind,
    pub url: String,
    pub target: String,
    pub message: String,
    pub alt: String,
    pub cell_text_is_html: bool,
    pub cell_text: String,
    /// HTML alignment of no-image cells (0 default, 1 left, 2 centre, 3 right / top, middle, …).
    pub horizontal_align: u32,
    pub vertical_align: u32,
    /// Slice background (ARGB, 8-bit); None = none.
    pub background: Option<[u8; 4]>,
    /// Layer-based slices: extra margin [top, left, bottom, right].
    pub outsets: [i32; 4],
}

/// The document's slices (PSD resource 1050).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Slices {
    /// Group name (PSD: the base name, usually the document name).
    pub group_name: String,
    /// User and layer-based slices, in creation order (later slices are on top).
    pub list: Vec<Slice>,
}

impl Slices {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
    /// A fresh slice id (Photoshop counts from 1; auto slices use ids too, so leave room).
    /// Returns `None` when the stored ids have exhausted the `u32` id space.
    pub fn next_id(&self) -> Option<u32> {
        self.list.iter().map(|s| s.id).max().unwrap_or(0).checked_add(1)
    }
    pub fn get(&self, id: u32) -> Option<&Slice> {
        self.list.iter().find(|s| s.id == id)
    }
    pub fn get_mut(&mut self, id: u32) -> Option<&mut Slice> {
        self.list.iter_mut().find(|s| s.id == id)
    }
}

/// A slice as shown and exported: user/layer slices plus generated auto slices, numbered the way
/// Photoshop numbers them (top-to-bottom, left-to-right, from 1).
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedSlice {
    /// 1-based display number.
    pub number: usize,
    /// The stored slice (None for auto slices).
    pub id: Option<u32>,
    /// The stored slice's index in `doc.slices.list`, its stacking order (later is on top).
    pub index: Option<usize>,
    pub origin: SliceOrigin,
    pub rect: Rect,
    /// The slice's name, or the generated `<base>_<NN>`.
    pub name: String,
    pub kind: SliceKind,
}

/// The most stored slices [`resolve`] considers; later ones in the list are left out. Photoshop
/// documents hold a few hundred at most, but a file's slice resource is only bounded by its size,
/// and [`auto_slices`] is quadratic in the slice count. The canvas resolves slices on every
/// repaint, so this keeps a hostile list to well under a second of work.
pub const MAX_RESOLVED_SLICES: usize = 10_000;

/// A warning naming how many stored slices [`resolve`] leaves out (`None` when it considers all).
pub fn overflow_warning(doc: &Document) -> Option<String> {
    let n = doc.slices.list.len().checked_sub(MAX_RESOLVED_SLICES).filter(|n| *n > 0)?;
    Some(format!("{n} stored slices past the first {MAX_RESOLVED_SLICES} were ignored"))
}

/// The visible part of every stored slice (later slices cover earlier ones, as in Photoshop),
/// clipped to the canvas, each with its index in the list (the first [`MAX_RESOLVED_SLICES`]).
fn clipped(doc: &Document) -> Vec<(usize, Rect)> {
    let canvas = doc.bounds();
    doc.slices.list.iter().take(MAX_RESOLVED_SLICES).map(|s| s.rect.intersect(&canvas)).enumerate().filter(|(_, r)| !r.is_empty()).collect()
}

/// Rectangles that tile `canvas` minus `taken`. The canvas is cut into a grid along every slice
/// edge; free cells merge into horizontal runs per row band, then runs with identical columns
/// merge down, which yields the few large auto slices Photoshop shows.
pub fn auto_slices(canvas: Rect, taken: &[Rect]) -> Vec<Rect> {
    if canvas.is_empty() {
        return Vec::new();
    }
    let clipped: Vec<Rect> = taken.iter().map(|r| r.intersect(&canvas)).filter(|r| !r.is_empty()).collect();
    let mut xs = vec![canvas.x0, canvas.x1];
    let mut ys = vec![canvas.y0, canvas.y1];
    for r in &clipped {
        xs.extend([r.x0, r.x1]);
        ys.extend([r.y0, r.y1]);
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    // Every clipped edge is in `xs`, so this is the index of the grid column starting at `x`.
    let column = |x: i32| xs.partition_point(|&e| e < x);
    let spans: Vec<(Rect, usize, usize)> = clipped.into_iter().map(|r| (r, column(r.x0), column(r.x1))).collect();
    // Horizontal runs per row band. Testing every cell against every slice is cubic in the
    // slice count, and the canvas resolves slices on every repaint. Instead, per band, count
    // where the slices spanning it start and end, and sum those counts from left to right.
    let mut edges = vec![0i32; xs.len()];
    let mut runs: Vec<Rect> = Vec::new();
    for yw in ys.windows(2) {
        let (band_y0, band_y1) = (yw[0], yw[1]);
        edges.fill(0);
        for &(r, c0, c1) in &spans {
            if r.y0 <= band_y0 && band_y1 <= r.y1 {
                edges[c0] += 1;
                edges[c1] -= 1;
            }
        }
        let mut covering = 0i32;
        let mut start: Option<i32> = None;
        for (xw, edge) in xs.windows(2).zip(&edges) {
            covering += edge;
            let free = covering == 0;
            match (free, start) {
                (true, None) => start = Some(xw[0]),
                (false, Some(s)) => {
                    runs.push(Rect::new(s, band_y0, xw[0], band_y1));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            runs.push(Rect::new(s, band_y0, *xs.last().unwrap_or(&canvas.x1), band_y1));
        }
    }
    merge_down(runs)
}

/// For each of `rects` (later rects on top), the rectangles of it inside `canvas` that no later
/// rect covers. Cutting each rect against the rects above it separately is quadratic in the rect
/// count or worse, so one sweep cuts them all (port of upstream 2163bd45af's `partition`).
///
/// The canvas is cut into a grid along every rect edge. Each row band is painted from the topmost
/// rect down, skipping cells already painted (a next-free-cell index), so every cell is written
/// once per band; runs of cells with one owner merge across, then down.
pub fn visible_parts(canvas: Rect, rects: &[Rect]) -> Vec<Vec<Rect>> {
    let clipped: Vec<Rect> = rects.iter().map(|r| r.intersect(&canvas)).collect();
    let mut xs = vec![canvas.x0, canvas.x1];
    let mut ys = vec![canvas.y0, canvas.y1];
    for r in clipped.iter().filter(|r| !r.is_empty()) {
        xs.extend([r.x0, r.x1]);
        ys.extend([r.y0, r.y1]);
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    // Every clipped edge is in `xs`/`ys`, so these are exact grid indices.
    let x_edge = |x: i32| xs.partition_point(|&e| e < x);
    let y_edge = |y: i32| ys.partition_point(|&e| e < y);
    let ncells = xs.len() - 1;
    // The rects entering and leaving the sweep at each band edge, and each rect's columns.
    let mut enter = vec![Vec::new(); ys.len()];
    let mut leave = vec![Vec::new(); ys.len()];
    let mut cols = vec![(0, 0); rects.len()];
    for (i, r) in clipped.iter().enumerate().filter(|(_, r)| !r.is_empty()) {
        enter[y_edge(r.y0)].push(i);
        leave[y_edge(r.y1)].push(i);
        cols[i] = (x_edge(r.x0), x_edge(r.x1));
    }
    let mut runs: Vec<Vec<Rect>> = vec![Vec::new(); rects.len()];
    let mut active = BTreeSet::new();
    let mut owner = vec![usize::MAX; ncells];
    // next[c]: the first unpainted cell at or after c (ncells when none).
    let mut next: Vec<usize> = Vec::with_capacity(ncells + 1);
    for (b, yw) in ys.windows(2).enumerate() {
        for i in &leave[b] {
            active.remove(i);
        }
        active.extend(enter[b].iter().copied());
        owner.fill(usize::MAX);
        next.clear();
        next.extend(0..=ncells);
        for &i in active.iter().rev() {
            let (c0, c1) = cols[i];
            let mut c = find_free(&mut next, c0);
            while c < c1 {
                owner[c] = i;
                next[c] = c + 1;
                c = find_free(&mut next, c + 1);
            }
        }
        let mut c = 0;
        while c < ncells {
            let end = (c + 1..ncells).find(|&e| owner[e] != owner[c]).unwrap_or(ncells);
            if let Some(r) = runs.get_mut(owner[c]) {
                r.push(Rect::new(xs[c], yw[0], xs[end], yw[1]));
            }
            c = end;
        }
    }
    runs.into_iter().map(merge_down).collect()
}

/// The first unpainted cell at or after `c`, compressing the path it walks.
fn find_free(next: &mut [usize], c: usize) -> usize {
    let mut root = c;
    while next[root] != root {
        root = next[root];
    }
    let mut c = c;
    while c != root {
        c = std::mem::replace(&mut next[c], root);
    }
    root
}

/// Merges vertically adjacent runs (given band by band, top to bottom) with the same columns.
/// `open` finds the slice a run continues by its columns and bottom edge: searching the output
/// for each run is quadratic in the runs, and bars crossing in a grid leave hundreds of thousands
/// of them.
fn merge_down(runs: Vec<Rect>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    let mut open: HashMap<(i32, i32, i32), usize> = HashMap::new();
    for r in runs {
        let i = match open.remove(&(r.x0, r.x1, r.y0)) {
            Some(i) => {
                out[i].y1 = r.y1;
                i
            }
            None => {
                out.push(r);
                out.len() - 1
            }
        };
        open.insert((r.x0, r.x1, r.y1), i);
    }
    out
}

/// Every slice of `doc` in display order (see [`ResolvedSlice`]). Without user or layer slices
/// the whole canvas is one auto slice named `<base>` alone (as Photoshop's Save for Web names
/// it); with several, generated names are numbered `<base>_NN`. Stored slices past
/// [`MAX_RESOLVED_SLICES`] are left out (see [`overflow_warning`]).
pub fn resolve(doc: &Document) -> Vec<ResolvedSlice> {
    let base = base_name(doc);
    let stored = clipped(doc);
    let rects: Vec<Rect> = stored.iter().map(|(_, r)| *r).collect();
    let mut all: Vec<(Option<usize>, Rect)> = stored.iter().map(|(i, r)| (Some(*i), *r)).collect();
    all.extend(auto_slices(doc.bounds(), &rects).into_iter().map(|r| (None, r)));
    all.sort_by_key(|(_, r)| (r.y0, r.x0));
    let single = all.len() == 1;
    all.into_iter()
        .enumerate()
        .map(|(n, (i, rect))| {
            let s = i.and_then(|i| doc.slices.list.get(i));
            let id = s.map(|s| s.id);
            let number = n + 1;
            let name = match s.map(|s| s.name.as_str()).filter(|n| !n.is_empty()) {
                Some(n) => n.to_string(),
                None if single => base.clone(),
                None => format!("{base}_{number:02}"),
            };
            ResolvedSlice { number, id, index: i, origin: s.map_or(SliceOrigin::Auto, |s| s.origin), rect, name, kind: s.map_or(SliceKind::Image, |s| s.kind) }
        })
        .collect()
}

/// The base of generated slice names: the document name without extension, file-name safe.
pub fn base_name(doc: &Document) -> String {
    let n = doc.name.rsplit_once('.').map_or(doc.name.as_str(), |(a, _)| a);
    let s: String = n.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if s.is_empty() { "Untitled".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColorMode, SampleType, Size};

    fn area(rs: &[Rect]) -> i64 {
        rs.iter().map(|r| i64::from(r.width()) * i64::from(r.height())).sum()
    }

    #[test]
    fn auto_slices_tile_the_rest_of_the_canvas() {
        let canvas = Rect::new(0, 0, 100, 80);
        let user = [Rect::new(20, 10, 60, 30)];
        let auto = auto_slices(canvas, &user);
        assert_eq!(area(&auto) + area(&user), 100 * 80);
        for (i, a) in auto.iter().enumerate() {
            assert!(a.intersect(&user[0]).is_empty());
            for b in &auto[i + 1..] {
                assert!(a.intersect(b).is_empty(), "{a:?} overlaps {b:?}");
            }
        }
        // Above band, left, right, below band.
        assert_eq!(auto.len(), 4);
        assert_eq!(auto[0], Rect::new(0, 0, 100, 10));
        assert_eq!(auto_slices(canvas, &[]), vec![canvas]);
    }

    /// Checks that the auto slices tile exactly the part of `canvas` no taken rect covers: inside
    /// the canvas, no overlaps, and auto area + taken-union area == canvas area.
    fn assert_auto_slices_tile_the_complement(canvas: Rect, taken: &[Rect]) {
        let auto = auto_slices(canvas, taken);
        for (i, a) in auto.iter().enumerate() {
            assert!(!a.is_empty() && a.intersect(&canvas) == *a, "{a:?} outside {canvas:?}");
            for t in taken {
                assert!(a.intersect(t).is_empty(), "{a:?} overlaps taken {t:?}");
            }
            for b in &auto[i + 1..] {
                assert!(a.intersect(b).is_empty(), "{a:?} overlaps {b:?}");
            }
        }
        // The union of the taken rects within the canvas, summed over the grid of their edges.
        let clipped: Vec<Rect> = taken.iter().map(|t| t.intersect(&canvas)).filter(|t| !t.is_empty()).collect();
        let mut xs = vec![canvas.x0, canvas.x1];
        let mut ys = vec![canvas.y0, canvas.y1];
        for t in &clipped {
            xs.extend([t.x0, t.x1]);
            ys.extend([t.y0, t.y1]);
        }
        xs.sort_unstable();
        xs.dedup();
        ys.sort_unstable();
        ys.dedup();
        let mut union_cells = 0i64;
        for yw in ys.windows(2) {
            for xw in xs.windows(2) {
                if clipped.iter().any(|r| xw[0] >= r.x0 && xw[0] < r.x1 && yw[0] >= r.y0 && yw[0] < r.y1) {
                    union_cells += i64::from(xw[1] - xw[0]) * i64::from(yw[1] - yw[0]);
                }
            }
        }
        assert_eq!(area(&auto) + union_cells, i64::from(canvas.width()) * i64::from(canvas.height()), "{taken:?}");
    }

    #[test]
    fn auto_slices_cover_exactly_with_many_overlapping_slices() {
        let canvas = Rect::new(0, 0, 200, 150);
        let taken = [Rect::new(10, 10, 90, 70), Rect::new(50, 40, 160, 120), Rect::new(120, 0, 200, 50), Rect::new(0, 100, 60, 150)];
        assert_auto_slices_tile_the_complement(canvas, &taken);
        // Random overlapping, nested, empty and off-canvas slices.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |m: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % m) as i32
        };
        for _ in 0..300 {
            let n = next(12);
            let taken: Vec<Rect> = (0..n)
                .map(|_| {
                    let (x, y) = (next(260) - 30, next(210) - 30);
                    Rect::new(x, y, x + next(120), y + next(100))
                })
                .collect();
            assert_auto_slices_tile_the_complement(canvas, &taken);
        }
    }

    /// Runs `auto_slices` on a worker and fails if it doesn't finish within the watchdog.
    fn auto_slices_within_watchdog(canvas: Rect, taken: Vec<Rect>) -> Vec<Rect> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(auto_slices(canvas, &taken));
        });
        match rx.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(auto) => auto,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("auto slices stalled"),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => panic!("auto slices panicked"),
        }
    }

    #[test]
    fn thousands_of_nested_slices_resolve_without_stalling() {
        // The canvas repaint resolves the slices every frame, and a PSD can hold thousands.
        // Testing every grid cell against every slice is cubic in the slice count; 3000
        // nested slices (innermost first) took far longer than the watchdog allows.
        let n = 3000;
        let canvas = Rect::new(-1, -1, 2 * n + 1, 2 * n + 1);
        let taken: Vec<Rect> = (0..n).rev().map(|i| Rect::new(i, i, 2 * n - i, 2 * n - i)).collect();
        let mut auto = auto_slices_within_watchdog(canvas, taken);
        auto.sort_by_key(|r| (r.y0, r.x0));
        let m = 2 * n;
        assert_eq!(auto, vec![Rect::new(-1, -1, m + 1, 0), Rect::new(-1, 0, 0, m), Rect::new(m, 0, m + 1, m), Rect::new(-1, m, m + 1, m + 1)]);
    }

    #[test]
    fn a_grid_of_crossing_slices_resolves_without_stalling() {
        // 700 horizontal and 700 vertical one-pixel slices leave 701 × 701 free cells, each its
        // own auto slice. Searching the output for the slice each run continues is quadratic in
        // the runs, which took far longer than the watchdog allows.
        let k = 700;
        let canvas = Rect::new(0, 0, 2 * k + 1, 2 * k + 1);
        let bars = (0..k).flat_map(|i| [Rect::new(2 * i + 1, 0, 2 * i + 2, 2 * k + 1), Rect::new(0, 2 * i + 1, 2 * k + 1, 2 * i + 2)]);
        let auto = auto_slices_within_watchdog(canvas, bars.collect());
        let cells = (k as usize + 1).pow(2);
        assert_eq!(auto.len(), cells);
        assert!(auto.iter().all(|r| r.width() == 1 && r.height() == 1 && r.x0 % 2 == 0 && r.y0 % 2 == 0));
    }

    #[test]
    fn resolve_numbers_top_to_bottom() {
        let mut d = Document::new("site.psd", Size::new(100, 80), ColorMode::Rgb, SampleType::U8);
        assert_eq!(resolve(&d).len(), 1);
        assert_eq!(resolve(&d)[0].name, "site");
        d.slices.list.push(Slice { id: 1, rect: Rect::new(20, 10, 60, 30), ..Default::default() });
        let r = resolve(&d);
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].name, "site_01");
        let user = r.iter().find(|s| s.id == Some(1)).unwrap();
        assert_eq!(user.number, 3, "after the top band and the left cell");
        assert_eq!(user.origin, SliceOrigin::User);
        d.slices.list[0].name = "logo".into();
        assert!(resolve(&d).iter().any(|s| s.name == "logo"));
    }

    #[test]
    fn slices_past_the_limit_are_left_out() {
        let mut d = Document::new("many.psd", Size::new(100, 100), ColorMode::Rgb, SampleType::U8);
        d.slices.list = (0..MAX_RESOLVED_SLICES + 5).map(|i| Slice { id: i as u32 + 1, rect: Rect::new(0, 0, 10, 10), ..Default::default() }).collect();
        let ids: Vec<u32> = resolve(&d).iter().filter_map(|s| s.id).collect();
        assert_eq!(ids.len(), MAX_RESOLVED_SLICES);
        assert!(ids.iter().all(|&id| id as usize <= MAX_RESOLVED_SLICES));
        assert!(overflow_warning(&d).unwrap().starts_with("5 stored slices"));
        d.slices.list.truncate(MAX_RESOLVED_SLICES);
        assert_eq!(overflow_warning(&d), None);
    }

    #[test]
    fn visible_parts_match_cutting_each_rect_against_the_ones_above() {
        // A small deterministic generator: overlapping, nested, touching and off-canvas rects.
        let mut seed = 0x2545_f491_u32;
        let mut next = |m: i32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % (m as u32)) as i32
        };
        let canvas = Rect::new(0, 0, 120, 90);
        for round in 0..200 {
            let rects: Vec<Rect> = (0..1 + round % 9)
                .map(|_| {
                    let (x, y) = (next(140) - 10, next(110) - 10);
                    Rect::new(x, y, x + next(70), y + next(60))
                })
                .collect();
            let clipped: Vec<Rect> = rects.iter().map(|r| r.intersect(&canvas)).collect();
            let want: Vec<Vec<Rect>> = clipped.iter().enumerate().map(|(i, r)| auto_slices(*r, &clipped[i + 1..])).collect();
            assert_eq!(visible_parts(canvas, &rects), want, "{rects:?}");
        }
    }

    #[test]
    fn exhausted_slice_id_survives_serialization() {
        let slices = Slices { list: vec![Slice { id: u32::MAX, ..Default::default() }], ..Default::default() };
        let value = serde_json::to_value(&slices).unwrap();
        let loaded: Slices = serde_json::from_value(value).unwrap();
        assert_eq!(loaded.next_id(), None);
    }
}
