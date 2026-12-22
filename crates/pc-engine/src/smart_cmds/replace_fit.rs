//! Layer › Smart Objects › Replace Contents: the new contents fill the frame the old ones stood
//! in, as in Photoshop. That frame is the placement of the contents' own box in source pixels, so
//! mapping the new box exactly onto the old one keeps its position, rotation and size through any
//! number of replacements, with nothing extra to store.

use photocraft_doc::{Document, LayerId, SmartObject};
use photocraft_geom::Affine;
use photocraft_geom::warp::{Warp, WarpStyle};

use super::{affine_homography, placement, set_placement, smart, smart_mut, source_box};
use crate::warp_cmds::rect_f;
use crate::{EngineError, Result};

/// Relative difference in aspect ratio below which two boxes count as the same shape.
const SHAPE_SLACK: f64 = 1e-3;

/// The contents' box in source pixels, or `None` when it can't be measured. Contents that can't be
/// decoded (AI, PDF or EPS artwork from a PSD) have the size their placed layer recorded.
pub(super) fn contents_frame(doc: &Document, sm: &SmartObject) -> Option<[f64; 4]> {
    if let Ok(Some(b)) = source_box(doc, sm) {
        return Some(rect_f(b));
    }
    placed_frame(sm)
}

/// The box a PSD placed layer's record gives its contents.
fn placed_frame(sm: &SmartObject) -> Option<[f64; 4]> {
    let placed = photocraft_io::smart_map::parse_sold(sm.psd_raw.as_deref()?)?;
    let (w, h) = photocraft_io::smart_map::stored_size(&placed.descriptor)?;
    Some([0.0, 0.0, w, h])
}

/// The scale and offset that take box `from` onto box `to`; `None` when either is empty.
fn box_map(from: [f64; 4], to: [f64; 4]) -> Option<Affine> {
    let (kx, ky) = ((to[2] - to[0]) / (from[2] - from[0]), (to[3] - to[1]) / (from[3] - from[1]));
    let usable = |k: f64| k.is_finite() && k > 0.0;
    (usable(kx) && usable(ky)).then(|| Affine { m: [kx, 0.0, 0.0, ky, to[0] - kx * from[0], to[1] - ky * from[1]] })
}

/// `w` carried from the old contents' source space into the new one by `to_new`, so the warped art
/// keeps its outline in the document. A preset's bend is relative to its box, so it only survives
/// a map that keeps the box's shape; a `stretched` one is stored as the mesh it draws.
fn fit_warp(w: &Warp, to_new: &Affine, stretched: bool) -> Warp {
    let [kx, _, _, ky, dx, dy] = to_new.m;
    let [x0, y0, x1, y1] = w.bounds;
    let bounds = [kx * x0 + dx, ky * y0 + dy, kx * x1 + dx, ky * y1 + dy];
    if w.style == WarpStyle::None || (w.style.is_preset() && !stretched) {
        return Warp { bounds, ..w.clone() };
    }
    Warp { bounds, ..w.then_affine(to_new.m) }
}

/// Puts `sm`'s placement and warp in the units of another contents box, so the art keeps its outline
/// in the document: `to_old` takes that box onto the one they are in now, and `to_new` takes it back.
/// Returns whether the two boxes differ in shape.
pub(super) fn compose_fit(sm: &mut SmartObject, to_old: &Affine, to_new: &Affine) -> bool {
    let stretched = (to_new.m[0] / to_new.m[3] - 1.0).abs() > SHAPE_SLACK;
    let fitted = placement(sm).mul(&affine_homography(to_old));
    set_placement(sm, fitted);
    sm.warp = sm.warp.as_ref().map(|w| fit_warp(w, to_new, stretched));
    stretched
}

/// The [`compose_fit`] maps that restate `sm`'s placement in its contents' pixels. A PSD places a
/// layer by the size its record stores, which need not be the contents' pixel size. The file's own
/// pixels show the layer while the record is kept; once it is dropped the layer renders from its
/// contents. `None` when the two sizes agree or the contents can't be measured.
pub(super) fn psd_units_fit(doc: &Document, sm: &SmartObject) -> Option<(Affine, Affine)> {
    let stored = placed_frame(sm)?;
    let pixels = rect_f(source_box(doc, sm).ok()??);
    if stored == pixels {
        return None;
    }
    Some((box_map(pixels, stored)?, box_map(stored, pixels)?))
}

/// Applies [`psd_units_fit`] to smart object `id`, whose PSD record is about to be dropped.
pub(super) fn restate_psd_placement(doc: &mut Document, id: LayerId) -> Result<()> {
    if let Some((to_old, to_new)) = psd_units_fit(doc, smart(doc, id)?) {
        compose_fit(smart_mut(doc, id)?, &to_old, &to_new);
    }
    Ok(())
}

/// Fits smart object `id`'s new contents, and its warp, into `frame`: the [`contents_frame`] of the
/// contents they replaced. Returns what the caller has to be told about the result.
pub(super) fn fit_contents(doc: &mut Document, id: LayerId, frame: Option<[f64; 4]>) -> Result<Vec<String>> {
    let name = doc.layer(id).ok_or(EngineError::NoLayer(id))?.name.clone();
    let new = source_box(doc, smart(doc, id)?)?.map(rect_f);
    let Some((old, new, to_old, to_new)) = frame.zip(new).and_then(|(old, new)| Some((old, new, box_map(new, old)?, box_map(old, new)?))) else {
        return Ok(vec![format!(
            "layer \"{name}\": the frame of the replaced contents could not be measured, so its transform was kept: the new contents may not fit it"
        )]);
    };
    if old == new {
        return Ok(Vec::new());
    }
    if !compose_fit(smart_mut(doc, id)?, &to_old, &to_new) {
        return Ok(Vec::new());
    }
    let [(ow, oh), (nw, nh)] = [old, new].map(|[x0, y0, x1, y1]| (x1 - x0, y1 - y0));
    Ok(vec![format!(
        "layer \"{name}\": the new contents are {nw:.0} × {nh:.0} px and the frame they replace is {ow:.0} × {oh:.0} px, so they are stretched to fill the frame"
    )])
}
