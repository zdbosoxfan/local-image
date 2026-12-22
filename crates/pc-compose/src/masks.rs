//! A layer's effective mask (pixel mask × vector mask, each feathered) as one surface, for
//! backends that sample masks from textures (the GPU compositor) and for feathered masks on the
//! CPU. Rasterising a vector mask costs a path coverage pass and feathering a blur, so results
//! are cached per mask state; unchanged masks return the same tiles (cheap to clone, and the
//! GPU sees no change).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Layer, LayerMask};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use photocraft_vector::CompiledVectorMask;

const FORMAT: PixelFormat = PixelFormat { mode: ColorMode::Grayscale, sample: SampleType::F32, alpha: false };

struct Cache {
    map: HashMap<u64, CacheEntry>,
    tick: u64,
}

struct CacheEntry {
    surface: Surface,
    tick: u64,
    // The key contains input tile addresses. Keep those tiles alive until eviction: edits must
    // copy them, and the allocator cannot reuse their addresses for new tiles (upstream 57681126).
    _pixel_input: Option<Surface>,
}

fn cache() -> &'static Mutex<Cache> {
    static C: OnceLock<Mutex<Cache>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Cache { map: HashMap::new(), tick: 0 }))
}

/// Entries kept (least recently used dropped first). Plan rebuilds look up every masked layer in
/// turn, so fewer entries than a document's masked layers would miss on all of them (LRU under a
/// cyclic scan; see `shape_split`). Bounded by memory as well.
const CAPACITY: usize = 1024;
const BUDGET_BYTES: usize = 512 << 20;

impl Cache {
    /// Include the source tiles pinned for ABA protection, counting shared allocations once.
    fn retained_bytes(&self) -> usize {
        let mut seen = HashSet::new();
        self.map
            .values()
            .flat_map(|entry| std::iter::once(&entry.surface).chain(entry._pixel_input.iter()))
            .flat_map(Surface::tiles)
            .filter(|(_, tile)| seen.insert(Arc::as_ptr(tile) as usize))
            .fold(0usize, |total, (_, tile)| total.saturating_add(tile.bytes().len()))
    }

    fn trim(&mut self, capacity: usize, budget: usize) {
        while self.map.len() > capacity || self.retained_bytes() > budget {
            let Some(old) = self.map.iter().min_by_key(|(_, entry)| entry.tick).map(|(key, _)| *key) else { break };
            self.map.remove(&old);
        }
    }
}

#[cfg(test)]
thread_local! {
    static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn key(layer: &Layer, canvas: Rect) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    layer.id.0.hash(&mut h);
    (canvas.x0, canvas.y0, canvas.x1, canvas.y1).hash(&mut h);
    format!("{:?}", layer.vector_mask).hash(&mut h);
    if let Some(m) = &layer.mask {
        (m.enabled, m.density.to_bits(), m.feather.to_bits()).hash(&mut h);
        format!("{:?}", m.surface.default_pixel()).hash(&mut h);
        for (c, t) in m.surface.tiles() {
            (c.tx, c.ty, Arc::as_ptr(t) as usize).hash(&mut h);
        }
    }
    h.finish()
}

/// Gaussian sigma of a mask feather of `px` pixels (Properties › Feather): the feather itself,
/// widened by [`SMALL_FEATHER_VARIANCE`] for the small ones. Fitted on the psd-tools corpus
/// (layer_mask_data.psd, mask-parameters-no-real-channel.psd: sigma = feather beats 0.33, 0.5,
/// 0.7, 1.3 and 1.6 times it).
pub fn feather_sigma(px: f32) -> f32 {
    if px.is_finite() && px > 0.0 {
        let px = px.min(MAX_FEATHER_SIGMA);
        (px * px + SMALL_FEATHER_VARIANCE * px.min(1.0)).sqrt().min(MAX_FEATHER_SIGMA)
    } else {
        0.0
    }
}

/// Photoshop's small feathers spread wider than sigma = feather: measured on a binary edge, a
/// 1 px feather has the variance 1.18, not 1, and from 1 to 10 px sigma² = feather² + 1/6 keeps
/// its edge within 2 levels (sigma = feather was 8 off at 1 px, #9476). Below 1 px the extra
/// variance shrinks with the feather, so a tiny feather still barely blurs.
const SMALL_FEATHER_VARIANCE: f32 = 1.0 / 6.0;
/// Photoshop's feather tops out at 1000 px.
const MAX_FEATHER_SIGMA: f32 = 1000.0;

/// Whether `layer` has an enabled mask with a feather (rendered through [`combined_mask`]).
pub fn has_feather(layer: &Layer) -> bool {
    layer.mask.as_ref().is_some_and(|m| m.enabled && feather_sigma(m.feather) > 0.0)
        || layer.vector_mask.as_ref().is_some_and(|v| v.enabled && feather_sigma(v.feather) > 0.0)
}

/// How far a feather of Gaussian `sigma` carries a mask's edge: three sigmas and two pixels, beyond
/// which it is constant to well under a level.
fn feather_reach(sigma: f32) -> i32 {
    (sigma * 3.0).ceil() as i32 + 2
}

/// How far past a change to `layer`'s pixel mask the composite can change: its feather blurs the
/// change outwards by this many pixels. 0 without an enabled, feathered pixel mask. A brush dab's
/// own rect misses this halo, so redraws must add it.
pub fn pixel_feather_reach(layer: &Layer) -> i32 {
    match &layer.mask {
        Some(m) if m.enabled && feather_sigma(m.feather) > 0.0 => feather_reach(feather_sigma(m.feather)),
        _ => 0,
    }
}

/// `r` grown by how far a feather of Gaussian `sigma` carries a mask's edge (`feather_reach`). An empty `r`
/// stays empty.
pub fn grow(r: Rect, sigma: f32) -> Rect {
    if r.is_empty() { r } else { r.inflate(feather_reach(sigma)) }
}

/// Shared Gaussian feather (replicated borders).
fn gaussian(v: &mut [f32], w: usize, h: usize, sigma: f32) {
    li_raster::blur::gaussian_n(v, w, h, 1, sigma, false);
}

/// The layer's mask values (pixel mask with density × vector mask, each blurred by its feather,
/// exactly as the CPU compositor applies them) as a single-channel f32 surface over `canvas`, or
/// `None` when the layer has no enabled vector mask and no feathered pixel mask (use the pixel
/// mask directly). Values outside the computed area are the surface's default.
pub fn combined_mask(layer: &Layer, canvas: Rect) -> Option<Surface> {
    let vm = layer.vector_mask.as_ref().filter(|v| v.enabled);
    let pixel = layer.mask.as_ref().filter(|m| m.enabled);
    let (sv, sp) = (vm.map_or(0.0, |v| feather_sigma(v.feather)), pixel.map_or(0.0, |m| feather_sigma(m.feather)));
    if vm.is_none() && sp <= 0.0 {
        return None;
    }
    let k = key(layer, canvas);
    {
        let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
        c.tick += 1;
        let tick = c.tick;
        if let Some(e) = c.map.get_mut(&k) {
            e.tick = tick;
            return Some(e.surface.clone());
        }
    }
    #[cfg(test)]
    BUILDS.with(|b| b.set(b.get() + 1));
    let s = build_mask(layer, canvas, MAX_MASK_WORKING_BYTES);
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    let tick = c.tick;
    c.map.insert(k, CacheEntry { surface: s.clone(), tick, _pixel_input: layer.mask.as_ref().map(|m| m.surface.clone()) });
    // An individually oversized result is returned to this render without retaining it.
    c.trim(CAPACITY, BUDGET_BYTES);
    Some(s)
}

/// The dense working set a mask build aims to stay within, as three `f32` planes over the block
/// being built: coverage, pixel-mask values and blur scratch.
const MAX_MASK_WORKING_BYTES: u64 = 512 << 20;

/// Rasterises and blurs [`combined_mask`]'s surface, in blocks when its area is over `budget`.
fn build_mask(layer: &Layer, canvas: Rect, budget: u64) -> Surface {
    let vm = layer.vector_mask.as_ref().filter(|v| v.enabled);
    let pixel = layer.mask.as_ref().filter(|m| m.enabled);
    let (sv, sp) = (vm.map_or(0.0, |v| feather_sigma(v.feather)), pixel.map_or(0.0, |m| feather_sigma(m.feather)));
    let compiled = vm.map(CompiledVectorMask::new);
    // Far outside the path the vector mask is constant.
    let far = Rect::from_xywh(canvas.x0 - 1_000_000, canvas.y0 - 1_000_000, 1, 1);
    let v_out = compiled.as_ref().map_or(1.0, |vm| vm.render(far)[0]);
    let p_def = pixel.map_or(1.0, |m| {
        let d = m.surface.default_pixel().first().copied().unwrap_or(1.0);
        1.0 - m.density * (1.0 - d)
    });
    // Where the product can differ from `p_def × v_out`: the path's bounds, plus the pixel
    // mask's painted tiles when the vector mask lets them through outside the path, each grown
    // by its feather.
    let mut area = match vm.and_then(|vm| vm.path.control_bounds()) {
        // Upstream 2842973d: hostile path coordinates saturate the casts; don't overflow past them.
        Some((x0, y0, x1, y1)) => grow(
            Rect::new(
                (x0.floor() as i32).saturating_sub(2),
                (y0.floor() as i32).saturating_sub(2),
                (x1.ceil() as i32).saturating_add(2),
                (y1.ceil() as i32).saturating_add(2),
            ),
            sv,
        ),
        None => Rect::EMPTY,
    };
    if let Some(m) = pixel
        && v_out > 0.0
    {
        let b = grow(m.surface.content_bounds(), sp);
        area = if area.is_empty() {
            b
        } else if b.is_empty() {
            area
        } else {
            area.union(&b)
        };
    }
    let area = area.intersect(&canvas);
    let mut s = Surface::with_default(FORMAT, &[p_def * v_out]);
    if area.is_empty() {
        return s;
    }
    // Planes over a stitched panorama's whole mask would take gigabytes. Over the budget, build
    // square blocks, each blurred with the feather's reach of mask around it, so every block gets
    // the values one dense build would.
    let samples = budget / (std::mem::size_of::<f32>() as u64 * 3);
    let (w, h) = (u64::from(area.width()), u64::from(area.height()));
    let (step, reach) = if w.saturating_mul(h) <= samples {
        (w.max(h), 0)
    } else {
        let reach = li_raster::blur::gaussian_n_reach(sv).max(li_raster::blur::gaussian_n_reach(sp)) as u64;
        // Never narrower than the reach, so a block blurs at most nine times its own area however
        // wide the feather (from about 740 px on that outgrows the budget, up to 9000 px square at
        // the 1000 px limit), nor than 64 px, so a tiny budget still makes progress.
        (samples.isqrt().saturating_sub(reach.saturating_mul(2)).max(reach).max(64), reach)
    };
    let (step, reach) = (i32::try_from(step).unwrap_or(i32::MAX), i32::try_from(reach).unwrap_or(i32::MAX));
    let mut y0 = area.y0;
    while y0 < area.y1 {
        let y1 = y0.saturating_add(step).min(area.y1);
        let mut x0 = area.x0;
        while x0 < area.x1 {
            let x1 = x0.saturating_add(step).min(area.x1);
            let block = Rect::new(x0, y0, x1, y1);
            let context = block.inflate(reach).intersect(&area);
            let v = mask_values(compiled.as_ref(), pixel, context, sv, sp);
            if context == block {
                s.write_region(block, &v);
            } else {
                let (left, top) = ((block.x0 - context.x0) as usize, (block.y0 - context.y0) as usize);
                let inner: Vec<f32> = v
                    .chunks_exact(context.width() as usize)
                    .skip(top)
                    .take(block.height() as usize)
                    .flat_map(|row| &row[left..left + block.width() as usize])
                    .copied()
                    .collect();
                s.write_region(block, &inner);
            }
            x0 = x1;
        }
        y0 = y1;
    }
    s
}

/// The combined mask values over `r`: vector-mask coverage and pixel-mask values, each blurred by
/// its feather (continued past `r`'s edges with its edge values), multiplied.
fn mask_values(vm: Option<&CompiledVectorMask>, pixel: Option<&LayerMask>, r: Rect, sv: f32, sp: f32) -> Vec<f32> {
    let (w, h) = (r.width() as usize, r.height() as usize);
    let mut v = match vm {
        Some(vm) => vm.render(r),
        None => vec![1.0; w * h],
    };
    gaussian(&mut v, w, h, sv);
    if let Some(m) = pixel {
        let mut pm = Vec::new();
        m.values_into(r, &mut pm);
        gaussian(&mut pm, w, h, sp);
        for (a, b) in v.iter_mut().zip(pm) {
            *a *= b;
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_doc::vector::{Knot, Path, Subpath, VectorMask};

    #[test]
    fn pixel_edits_refresh_cached_masks_at_every_depth() {
        // Upstream 57681126 (#1645).
        let canvas = Rect::new(0, 0, 64, 64);
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let mut layer = Layer::raster("edited mask", PixelFormat::RGBA8);
            let mut mask = LayerMask::hide_all();
            mask.surface = Surface::new(PixelFormat { sample, ..FORMAT });
            mask.surface.fill_rect(canvas, &[1.0]);
            mask.feather = 4.0;
            layer.mask = Some(mask);

            let first = combined_mask(&layer, canvas).unwrap();
            assert!((first.sample_channel(32, 32, 0) - 1.0).abs() < 1e-6);
            drop(first);
            // No document/undo snapshot shares the input, so the write must not reuse the
            // original tile address (that would return the old cached white mask).
            layer.mask.as_mut().unwrap().surface.fill_rect(canvas, &[0.0]);
            let edited = combined_mask(&layer, canvas).unwrap();
            assert_eq!(edited.sample_channel(32, 32, 0), 0.0, "{sample:?}");

            layer.mask.as_mut().unwrap().surface.fill_rect(canvas, &[0.5]);
            let repainted = combined_mask(&layer, canvas).unwrap();
            assert!((repainted.sample_channel(32, 32, 0) - 0.5).abs() < 0.005, "{sample:?}");
            let warm = combined_mask(&layer, canvas).unwrap();
            assert!(repainted.tiles().zip(warm.tiles()).all(|((_, a), (_, b))| Arc::ptr_eq(a, b)));
        }
    }

    /// A dab painted into a feathered mask after its combined mask was cached (in place, as a live
    /// stroke paints its own copy) gives the same soft result as building it from scratch. The halo
    /// is what a redraw must cover ([`pixel_feather_reach`]), and it reaches past the dab.
    #[test]
    fn a_dab_into_a_cached_feathered_mask_matches_a_fresh_build() {
        let canvas = Rect::new(0, 0, 200, 120);
        let mut layer = Layer::raster("dabbed mask", PixelFormat::RGBA8);
        layer.mask = Some(LayerMask { feather: 10.0, ..LayerMask::reveal_all() });
        let warm = combined_mask(&layer, canvas).unwrap();
        assert!((warm.sample_channel(100, 60, 0) - 1.0).abs() < 1e-6);
        drop(warm);
        let dab = Rect::new(90, 50, 110, 70);
        layer.mask.as_mut().unwrap().surface.fill_rect(dab, &[0.0]);
        let cached = combined_mask(&layer, canvas).unwrap();
        let fresh = build_mask(&layer, canvas, u64::MAX);
        assert_eq!(cached.read_region(canvas), fresh.read_region(canvas));
        // Soft across the dab's edge, and changed past it (where the dab's own rect ends).
        let edge = cached.sample_channel(dab.x1, 60, 0);
        assert!(edge > 0.05 && edge < 0.95, "a soft edge at the dab's side: {edge}");
        assert!(cached.sample_channel(dab.x1 + 8, 60, 0) < 0.99, "the feather reaches past the dab");
        let reach = pixel_feather_reach(&layer);
        assert_eq!(reach, feather_reach(feather_sigma(10.0)));
        assert!((cached.sample_channel(dab.x1 + reach, 60, 0) - 1.0).abs() < 1e-4, "nothing changes past the reach");
        layer.mask.as_mut().unwrap().feather = 0.0;
        assert_eq!(pixel_feather_reach(&layer), 0);
        layer.mask.as_mut().unwrap().feather = 10.0;
        layer.mask.as_mut().unwrap().enabled = false;
        assert_eq!(pixel_feather_reach(&layer), 0);
    }

    /// A cyclic scan over 96 vector-masked layers: the next plan rebuild rasterises none.
    #[test]
    fn many_masked_layers_stay_cached_across_rebuilds() {
        let canvas = Rect::new(0, 0, 64, 48);
        let layers: Vec<Layer> = (0..96)
            .map(|i| {
                let mut l = Layer::raster("l", PixelFormat::RGBA8);
                let o = (i % 20) as f64;
                let knots = [(2.0 + o, 2.0), (40.0, 6.0 + o), (20.0, 30.0)].iter().map(|&(x, y)| Knot::corner(x, y)).collect();
                let mut path = Path::default();
                path.subpaths.push(Subpath { knots, closed: true, ..Default::default() });
                l.vector_mask = Some(VectorMask::new(path));
                l
            })
            .collect();
        let builds = || BUILDS.with(std::cell::Cell::get);
        let n0 = builds();
        for l in &layers {
            combined_mask(l, canvas).unwrap();
        }
        assert_eq!(builds() - n0, layers.len());
        for l in &layers {
            combined_mask(l, canvas).unwrap();
        }
        assert_eq!(builds() - n0, layers.len(), "every mask came from the cache the second time");
    }

    #[test]
    fn matches_the_cpu_mask_and_is_cached() {
        let mut l = Layer::raster("l", PixelFormat::RGBA8);
        let pts = [(5.0, 5.0), (30.0, 6.0), (20.0, 28.0)];
        let knots = pts.iter().map(|&(x, y)| Knot::corner(x, y)).collect();
        let mut path = Path::default();
        path.subpaths.push(Subpath { knots, closed: true, ..Default::default() });
        let mut vm = VectorMask::new(path);
        vm.density = 0.9;
        l.vector_mask = Some(vm);
        let canvas = Rect::new(0, 0, 40, 32);
        let s = combined_mask(&l, canvas).unwrap();
        let want = photocraft_vector::vector_mask_values(l.vector_mask.as_ref().unwrap(), canvas);
        let mut got = Vec::new();
        s.read_region_into(canvas, &mut got);
        for (a, b) in got.iter().zip(&want) {
            assert!((a - b).abs() < 1e-6);
        }
        let again = combined_mask(&l, canvas).unwrap();
        assert!(s.tiles().zip(again.tiles()).all(|(a, b)| Arc::ptr_eq(a.1, b.1)));
        l.vector_mask = None;
        assert!(combined_mask(&l, canvas).is_none());
    }

    #[test]
    fn hostile_path_coordinates_do_not_overflow() {
        // Upstream 2842973d.
        let mut l = Layer::raster("l", PixelFormat::RGBA8);
        let knots = [(-1.0e30, -1.0e30), (1.0e30, 0.0), (0.0, 1.0e30)].iter().map(|&(x, y)| Knot::corner(x, y)).collect();
        let mut path = Path::default();
        path.subpaths.push(Subpath { knots, closed: true, ..Default::default() });
        l.vector_mask = Some(VectorMask::new(path));
        let _ = combined_mask(&l, Rect::new(0, 0, 8, 8));
    }

    /// A feathered mask whose area is over the working-set budget is built in blocks that match one
    /// dense build. A small budget stands in for a large canvas.
    #[test]
    fn feathered_mask_over_the_working_budget_keeps_its_shape() {
        let canvas = Rect::new(0, 0, 300, 220);
        let patch = Rect::new(40, 30, 90, 110);
        let mut layer = Layer::raster("over budget", PixelFormat::RGBA8);
        let mut mask = LayerMask::reveal_all();
        mask.surface.fill_rect(canvas, &[0.0]);
        mask.surface.fill_rect(patch, &[1.0]);
        mask.feather = 5.0;
        layer.mask = Some(mask);
        // Room for a 100×100 block of the three f32 planes: the canvas takes several blocks.
        let budget = 100 * 100 * 4 * 3;
        for vector in [false, true] {
            if vector {
                let knots = [(20.0, 20.0), (280.0, 20.0), (280.0, 200.0), (20.0, 200.0)].iter().map(|&(x, y)| Knot::corner(x, y)).collect();
                let mut path = Path::default();
                path.subpaths.push(Subpath { knots, closed: true, ..Default::default() });
                let mut vm = VectorMask::new(path);
                vm.feather = 12.0;
                layer.vector_mask = Some(vm);
            }
            let dense = build_mask(&layer, canvas, u64::MAX).read_region(canvas);
            let blocks = build_mask(&layer, canvas, budget).read_region(canvas);
            let at = |m: &[f32], x: usize, y: usize| m[y * canvas.width() as usize + x];
            assert!(at(&blocks, 65, 70) > 0.9, "inside the patch the layer shows: {}", at(&blocks, 65, 70));
            assert!(at(&blocks, 250, 180) < 0.01, "far outside it the layer is hidden: {}", at(&blocks, 250, 180));
            let worst = dense.iter().zip(&blocks).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
            assert!(worst <= 2.0 / f32::from(u16::MAX), "blocks differ from one dense build by {worst} (vector mask: {vector})");
        }
    }

    #[test]
    fn half_pixel_feather_blurs_and_keeps_mass() {
        let mut mask = vec![0.0; 81];
        mask[40] = 1.0;
        gaussian(&mut mask, 9, 9, 0.5);
        assert!(mask[40] < 1.0);
        assert!(mask[39] > 0.0);
        assert!((mask.iter().sum::<f32>() - 1.0).abs() < 1e-6);
    }

    /// #9476: Photoshop's Properties › Feather on a synthetic 256×128 mask, white on x 64..192,
    /// y 32..96: row 64 from x 60 and the pixel (64, 33), as 8-bit levels. Sigma = feather was up
    /// to 8 levels off at 1 px.
    #[test]
    fn small_feathers_spread_as_photoshops_do() {
        let cases: [(f32, [u8; 8], u8); 3] = [
            (1.0, [0, 2, 20, 80, 175, 235, 253, 255], 161),
            (1.5, [3, 14, 43, 95, 160, 212, 241, 252], 133),
            (2.0, [12, 29, 60, 104, 151, 195, 226, 243], 116),
        ];
        let (w, h) = (256usize, 128usize);
        for (feather, row, corner) in cases {
            let mut v: Vec<f32> = (0..w * h).map(|i| if (64..192).contains(&(i % w)) && (32..96).contains(&(i / w)) { 1.0 } else { 0.0 }).collect();
            gaussian(&mut v, w, h, feather_sigma(feather));
            let level = |x: usize, y: usize| (v[y * w + x] * 255.0).round() as i32;
            for (x, &want) in (60..).zip(&row) {
                assert!((level(x, 64) - i32::from(want)).abs() <= 2, "{feather} px at x {x}: {} vs Photoshop {want}", level(x, 64));
            }
            assert!((level(64, 33) - i32::from(corner)).abs() <= 2, "{feather} px at (64, 33): {} vs Photoshop {corner}", level(64, 33));
        }
        assert_eq!(feather_sigma(0.0), 0.0);
        assert_eq!(feather_sigma(f32::NAN), 0.0);
        assert!(feather_sigma(0.01) < 0.1, "a tiny feather barely blurs");
        assert!((feather_sigma(1000.0) - 1000.0).abs() < 1e-3);
    }
}

#[cfg(test)]
mod cache_budget_tests {
    use super::*;

    fn input() -> Surface {
        let mut surface = Surface::new(PixelFormat::GRAY8);
        surface.fill_rect(Rect::new(1024, 1024, 1280, 1280), &[1.0]);
        surface
    }
    fn entry(input: Surface, tick: u64) -> CacheEntry {
        CacheEntry { surface: Surface::new(FORMAT), tick, _pixel_input: Some(input) }
    }

    #[test]
    fn cache_budget_counts_pinned_inputs_and_evicts_them_after_source_drop() {
        let first = input();
        let weak = Arc::downgrade(first.tiles().next().unwrap().1);
        let mut cache = Cache { map: HashMap::new(), tick: 0 };
        cache.map.insert(1, entry(first, 1));
        let budget = 256 * 256;
        assert_eq!(cache.retained_bytes(), budget);
        cache.map.insert(2, entry(input(), 2));
        cache.trim(CAPACITY, budget);
        assert_eq!(cache.map.len(), 1);
        assert!(cache.map.contains_key(&2));
        assert!(weak.upgrade().is_none(), "evicted cache must release the old source's tiles");
        assert_eq!(cache.retained_bytes(), budget);
        cache.trim(CAPACITY, budget - 1);
        assert!(cache.map.is_empty(), "do not retain an individually oversized entry");
    }

    #[test]
    fn cache_budget_deduplicates_shared_input_and_output_tiles() {
        let source = input();
        let mut cache = Cache { map: HashMap::new(), tick: 0 };
        cache.map.insert(1, CacheEntry { surface: source.clone(), tick: 1, _pixel_input: Some(source.clone()) });
        cache.map.insert(2, entry(source, 2));
        cache.trim(CAPACITY, 256 * 256);
        assert_eq!(cache.map.len(), 2);
        assert_eq!(cache.retained_bytes(), 256 * 256);
    }
}
