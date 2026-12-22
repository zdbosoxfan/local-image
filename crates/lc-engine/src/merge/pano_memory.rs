//! The memory a panorama needs, and the size it is held to so the stitch fits.

use lightcraft_merge::{Frame, PanoOptions};

/// Peak memory of a stitch per pixel of its output (bytes), rounded up from the peak resident size
/// of synthetic stitches (20-81 MP of output from 38-154 MP of photos). While the photos are
/// projected they are still held, so the tiles come on top of the photos' own [`PHOTO_BYTES`] a
/// pixel; the blend that follows, the photos freed, peaks at [`BLEND_BYTES`]. Writing the DNG takes
/// less than either.
const TILE_BYTES: f64 = 36.0;
const BLEND_BYTES: f64 = 68.0;
const PHOTO_BYTES: f64 = 12.0;

/// The smallest panorama made to fit the memory (megapixels). A merge whose memory can't hold it
/// (or the smaller [`panorama_floor`]) is refused rather than made smaller.
const MIN_PANORAMA_MEGAPIXELS: f64 = 40.0;

/// `pano` with its size held to what fits in `room` bytes (the memory available before the photos
/// were loaded) beside its photos (`frame_px` pixels). Never above what was asked, and never below
/// the floor ([`panorama_floor`]): a merge whose memory can't hold that is refused, naming the
/// memory it needs and has.
pub(super) fn fit_in_memory(pano: &PanoOptions, frame_px: f64, room: u64) -> Result<PanoOptions, String> {
    let bytes = room as f64;
    let fits = ((bytes - frame_px * PHOTO_BYTES) / TILE_BYTES).min(bytes / BLEND_BYTES) / 1e6;
    let floor = panorama_floor(pano.max_megapixels, frame_px);
    if fits < floor {
        let need = (frame_px * PHOTO_BYTES + floor * 1e6 * TILE_BYTES).max(floor * 1e6 * BLEND_BYTES);
        let mb = (1u64 << 20) as f64;
        return Err(format!(
            "not enough memory for this panorama: at {} MP, the smallest it is made, it needs about {:.0} MB, its photos included; {:.0} MB is currently available within the application budget. {}",
            (floor * 10.0).round() / 10.0,
            (need / mb).ceil(),
            (bytes / mb).floor(),
            remedy(floor, fits)
        ));
    }
    Ok(PanoOptions { max_megapixels: pano.max_megapixels.min(fits), ..pano.clone() })
}

/// What a panorama refused for its `floor` can change: the memory, its photos, or, when a size
/// below the floor `fits` (megapixels), a `maxMegapixels` up to that (a command option: the Merge
/// dialog has no size control).
fn remedy(floor: f64, fits: f64) -> String {
    let fits = (fits * 10.0).floor() / 10.0;
    if fits >= 0.1 && fits < floor {
        format!("Close other work and retry, merge fewer or smaller photos, or set maxMegapixels to {fits} or less (command line).")
    } else {
        "Close other work and retry, or merge fewer or smaller photos.".to_owned()
    }
}

/// The smallest a panorama is made to fit its memory (megapixels): [`MIN_PANORAMA_MEGAPIXELS`],
/// or less when less was `asked` for, or when its photos (`frame_px` pixels, standing for the
/// panorama's own resolution, known only once they are stitched) have less; never under the 0.1 MP
/// the stitch makes at the least.
fn panorama_floor(asked: f64, frame_px: f64) -> f64 {
    MIN_PANORAMA_MEGAPIXELS.min(asked).min(frame_px / 1e6).max(0.1)
}

/// `memory` when [`fit_in_memory`] held a panorama (`fit` megapixels) below both the size `asked`
/// for and its photos' own resolution (`native`).
pub(super) fn size_limit(asked: f64, fit: f64, native: f64) -> Option<&'static str> {
    (fit < asked && fit < native).then_some("memory")
}

/// The pixels of `frames`.
pub(super) fn pixels(frames: &[Frame]) -> f64 {
    frames.iter().map(|f| (f.width() * f.height()) as f64).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The most the stitch makes, so only the memory holds the size down.
    fn full() -> PanoOptions {
        PanoOptions { max_megapixels: 400.0, ..Default::default() }
    }

    /// A panorama keeps the size asked for, held to what fits in memory beside its photos (down to
    /// its floor).
    #[test]
    fn panorama_size_is_held_to_memory() {
        let gb = |g: f64| (g * (1u64 << 30) as f64) as u64;
        let photos = 5.0 * 51e6; // five 51 MP photos
        let mp = |pano: &PanoOptions, room: u64| fit_in_memory(pano, photos, room).unwrap().max_megapixels;
        assert_eq!(mp(&full(), gb(512.0)), 400.0, "plenty of memory: the full size");
        let m10 = mp(&full(), gb(10.5));
        assert!(m10 > 40.0 && m10 < 400.0, "10.5 GB: {m10} MP");
        assert!(mp(&full(), gb(22.5)) > m10, "more memory, more pixels");
        let asked = PanoOptions { max_megapixels: 20.0, ..full() };
        assert_eq!(mp(&asked, gb(10.5)), 20.0, "a size asked for is kept when it fits");
    }

    /// A panorama is made smaller to fit its memory down to its floor (40 MP, or a smaller size
    /// asked for, or its photos' own resolution when that is less), and says memory held it; a merge
    /// whose memory can't hold the floor is refused, naming the floor and the memory it needs and
    /// has, rather than made quietly far below it.
    #[test]
    fn a_panorama_is_made_no_smaller_than_its_floor() {
        let photos = 5.0 * 12e6; // five 12 MP photos: the blend decides
        let fit = |pano: &PanoOptions, photos: f64, room: u64| fit_in_memory(pano, photos, room).map(|o| o.max_megapixels);
        let mp = |room: u64| fit(&full(), photos, room);
        // the floor and a little more fit: the size memory allows, between the floor and the full size
        assert_eq!(mp(40_000_000 * 68), Ok(40.0));
        assert_eq!(mp(50_000_000 * 68), Ok(50.0));
        assert_eq!(size_limit(400.0, 50.0, 55.0), Some("memory"), "the result says memory held it");
        assert_eq!(size_limit(400.0, 50.0, 45.0), None, "the photos had no more to give");
        // 2 GB: about 29 MP, under the floor: refused
        let e = mp(2_000_000_000).unwrap_err();
        assert!(e.starts_with("not enough memory for this panorama: at 40 MP, the smallest it is made,"), "{e}");
        assert!(e.contains("needs about 2594 MB") && e.contains("1907 MB is currently available"), "{e}");
        assert!(
            e.ends_with("merge fewer or smaller photos, or set maxMegapixels to 29.4 or less (command line)."),
            "the largest size that fits: {e}"
        );
        let asked = PanoOptions { max_megapixels: 29.4, ..full() };
        assert_eq!(fit(&asked, photos, 2_000_000_000), Ok(29.4), "the size the refusal names fits");
        // three 1 MP photos: their own resolution is the floor
        assert_eq!(panorama_floor(400.0, 3e6), 3.0);
        assert_eq!(fit(&full(), 3e6, 3_500_000 * 68), Ok(3.5));
        let e = fit(&full(), 3e6, 2_000_000 * 68).unwrap_err();
        assert!(e.contains("at 3 MP") && e.contains("129 MB is currently available"), "{e}");
        assert!(e.ends_with("set maxMegapixels to 2 or less (command line)."), "a floor of the photos' own pixels: {e}");
        let asked = PanoOptions { max_megapixels: 2.0, ..full() };
        assert_eq!(fit(&asked, 3e6, 2_000_000 * 68), Ok(2.0), "the size the refusal names fits");
        // a size asked for below 40 MP is the floor: room for 0.6 MP beside the photos holds 0.5 MP
        let room = 60_000_000 * 12 + 600_000 * 36;
        assert_eq!(fit(&PanoOptions { max_megapixels: 0.5, ..full() }, photos, room), Ok(0.5));
        assert!(fit(&PanoOptions { max_megapixels: 0.7, ..full() }, photos, room).unwrap_err().contains("at 0.7 MP"));
        assert!(mp(room).unwrap_err().contains("at 40 MP"), "the full size: refused");
        assert_eq!(panorama_floor(f64::NAN, 1e9), 40.0, "a NaN size asked for is ignored");
        assert_eq!(panorama_floor(0.01, 1e3), 0.1, "the stitch's least");
        let e = mp(0).unwrap_err();
        assert!(e.contains("; 0 MB is") && e.ends_with("retry, or merge fewer or smaller photos."), "{e}");
    }
}
