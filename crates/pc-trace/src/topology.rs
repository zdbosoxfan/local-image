//! Self-crossing guard for fitted paths. A path that crosses itself is replaced by its exact
//! lattice boundaries. Splitting each cubic at its coordinate extrema keeps a small reversal or
//! cusp from being flattened into one straight chord.
use crate::Error;
use kurbo::{BezPath, CubicBez, ParamCurve, ParamCurveExtrema, PathEl, Point};
use photocraft_doc::Path;

const MAX_SEGMENTS: usize = 65_536;
const MAX_COMPARISONS: usize = 8_000_000;

/// True when `path` crosses itself, or when it is too large to prove simple within the work
/// budget: callers then take the exact boundary instead. Errs only on cancellation.
pub(crate) fn crosses(path: &Path, cancel: &impl Fn() -> bool) -> Result<bool, Error> {
    let check = || if cancel() { Err(Error::Cancelled) } else { Ok(()) };
    let mut lines: Vec<(Point, Point)> = Vec::new();
    for s in &path.subpaths {
        for c in s.segments() {
            check()?;
            let c = CubicBez::new((c[0].x, c[0].y), (c[1].x, c[1].y), (c[2].x, c[2].y), (c[3].x, c[3].y));
            for range in c.extrema_ranges() {
                let part = c.subsegment(range);
                let mut bez = BezPath::new();
                bez.move_to(part.p0);
                bez.curve_to(part.p1, part.p2, part.p3);
                let mut last = part.p0;
                kurbo::flatten(bez, 0.002, |el| {
                    if let PathEl::LineTo(p) = el {
                        if last != p && lines.len() <= MAX_SEGMENTS {
                            lines.push((last, p));
                        }
                        last = p;
                    }
                });
                if lines.len() > MAX_SEGMENTS {
                    return Ok(true);
                }
            }
        }
    }
    lines.sort_by(|a, b| a.0.x.min(a.1.x).total_cmp(&b.0.x.min(b.1.x)));
    let mut comparisons = 0usize;
    for (i, &(a, b)) in lines.iter().enumerate() {
        if i % 256 == 0 {
            check()?;
        }
        for &(c, d) in &lines[i + 1..] {
            if c.x.min(d.x) > a.x.max(b.x) {
                break;
            }
            comparisons += 1;
            if comparisons > MAX_COMPARISONS {
                return Ok(true);
            }
            if c.y.min(d.y) > a.y.max(b.y) || c.y.max(d.y) < a.y.min(b.y) {
                continue;
            }
            let (ab, cd) = (b - a, d - c);
            let det = ab.cross(cd);
            if det.abs() < 1e-12 {
                continue;
            }
            let ac = c - a;
            let (t, u) = (ac.cross(cd) / det, ac.cross(ab) / det);
            if t > 1e-7 && t < 1. - 1e-7 && u > 1e-7 && u < 1. - 1e-7 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_doc::Subpath;
    #[test]
    fn a_path_too_large_to_verify_counts_as_crossing() {
        let square = Path::new(vec![Subpath::polygon(&[(0., 0.), (10., 0.), (10., 10.), (0., 10.)])]);
        let bow = Path::new(vec![Subpath::polygon(&[(0., 0.), (10., 10.), (10., 0.), (0., 10.)])]);
        assert!(matches!(crosses(&square, &|| false), Ok(false)));
        assert!(matches!(crosses(&bow, &|| false), Ok(true)));
        assert!(matches!(crosses(&square, &|| true), Err(Error::Cancelled)));
        // A simple zigzag with more segments than the check may compare: unproven, so not simple.
        let n = 70_000;
        let mut zigzag: Vec<(f64, f64)> = (0..=n).map(|i| (f64::from(i), f64::from(i % 2))).collect();
        zigzag.extend([(f64::from(n), -1.), (0., -1.)]);
        assert!(matches!(crosses(&Path::new(vec![Subpath::polygon(&zigzag)]), &|| false), Ok(true)));
    }
}
