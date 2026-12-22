//! The memory a panorama needs, and the size it is held to so the stitch fits.

use lightcraft_merge::pano::MIN_MEGAPIXELS;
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

/// The panorama size (megapixels) that fits in `room` bytes (the memory available before the photos
/// were loaded) beside its photos (`frame_px` pixels).
fn memory_fit(frame_px: f64, room: u64) -> f64 {
    let room = room as f64;
    ((room - frame_px * PHOTO_BYTES) / TILE_BYTES).min(room / BLEND_BYTES) / 1e6
}

/// `pano` with its size held to what fits in `room` bytes ([`memory_fit`]). Never above what was
/// asked. A memory that holds no panorama at all is refused here, before the photos are stitched;
/// whether it holds the floor is [`check_floor`]'s to say once the stitch has laid out its canvas.
pub(super) fn fit_in_memory(pano: &PanoOptions, frame_px: f64, room: u64) -> Result<PanoOptions, String> {
    let fits = memory_fit(frame_px, room);
    if fits <= 0.0 {
        return Err(floor_refusal(panorama_floor(pano.max_megapixels, frame_px), frame_px, room, fits));
    }
    Ok(PanoOptions { max_megapixels: pano.max_megapixels.min(fits), ..pano.clone() })
}

/// Refuses a panorama whose memory can't hold its floor ([`panorama_floor`]), naming the memory it
/// needs and has. The floor is held to the panorama's own size, `canvas_mp` megapixels at its
/// photos' resolution: photos that overlap make one smaller than the sum of their pixels
/// (`frame_px`), so one that fits its memory isn't refused for photos it doesn't repeat.
pub(super) fn check_floor(pano: &PanoOptions, frame_px: f64, room: u64, canvas_mp: f64) -> Result<(), String> {
    let fits = memory_fit(frame_px, room);
    let floor = panorama_floor(pano.max_megapixels, canvas_mp * 1e6);
    if fits < floor {
        return Err(floor_refusal(floor, frame_px, room, fits));
    }
    Ok(())
}

/// The refusal of a panorama whose memory (`room` bytes, `fits` megapixels) can't hold its `floor`.
fn floor_refusal(floor: f64, frame_px: f64, room: u64, fits: f64) -> String {
    let need = (frame_px * PHOTO_BYTES + floor * 1e6 * TILE_BYTES).max(floor * 1e6 * BLEND_BYTES);
    let mb = |bytes: f64| bytes / (1u64 << 20) as f64;
    format!(
        "not enough memory for this panorama: at {} MP, the smallest it is made, it needs about {:.0} MB, its photos included; {:.0} MB is currently available within the application budget. {}",
        round_megapixels(floor),
        mb(need).ceil(),
        mb(room as f64).floor(),
        remedy(floor, fits)
    )
}

/// What a panorama refused for its `floor` can change: the memory, its photos, or, when a size
/// below the floor `fits` (megapixels), a `maxMegapixels` up to that (a command option: the Merge
/// dialog has no size control).
fn remedy(floor: f64, fits: f64) -> String {
    let fits = (fits * 10.0).floor() / 10.0;
    if fits >= MIN_MEGAPIXELS && fits < floor {
        format!("Close other work and retry, merge fewer or smaller photos, or set maxMegapixels to {fits} or less (command line).")
    } else {
        "Close other work and retry, or merge fewer or smaller photos.".to_owned()
    }
}

/// The smallest a panorama is made to fit its memory (megapixels): [`MIN_PANORAMA_MEGAPIXELS`],
/// or less when less was `asked` for (never under [`MIN_MEGAPIXELS`], the smallest limit the stitch
/// keeps), or when the panorama's own pixels (`own_px`, its canvas at its photos' resolution) are
/// fewer, even under that limit: the stitch never scales photos up, so a floor above them couldn't
/// be made.
fn panorama_floor(asked: f64, own_px: f64) -> f64 {
    MIN_PANORAMA_MEGAPIXELS.min(asked).max(MIN_MEGAPIXELS).min(own_px / 1e6)
}

/// `mp` megapixels as the refusal names them: to 0.1 MP, or two significant digits below 0.1 MP
/// (a floor of tiny photos), so `0.05` isn't named as 0.1 MP.
fn round_megapixels(mp: f64) -> f64 {
    if !(mp > 0.0 && mp < 0.1) {
        return (mp * 10.0).round() / 10.0;
    }
    let k = 10f64.powi((1.0 - mp.log10().floor()) as i32);
    (mp * k).round() / k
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
        // photos that don't overlap: the panorama's own pixels are theirs
        let fit = |pano: &PanoOptions, photos: f64, room: u64| {
            let o = fit_in_memory(pano, photos, room)?;
            check_floor(pano, photos, room, photos / 1e6).map(|()| o.max_megapixels)
        };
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
        assert_eq!(panorama_floor(0.01, 1e9), 0.1, "a size asked for under the stitch's least cap is held to it");
        // overlapping photos make a canvas under their pixel sum, and that is the floor: three 12 MP
        // photos with a 26 MP canvas fit 2 GiB (31.6 MP of blend) though their 36 MP sum doesn't
        let photos = 3.0 * 12e6;
        let room = 2u64 << 30;
        assert!(fit(&full(), photos, room).is_err(), "no overlap: a 36 MP floor over the 31.6 MP that fit");
        assert_eq!(fit_in_memory(&full(), photos, room).map(|o| o.max_megapixels.floor()), Ok(31.0));
        assert_eq!(check_floor(&full(), photos, room, 26.0), Ok(()), "the canvas is 26 MP: it fits");
        let e = check_floor(&full(), photos, room, 33.0).unwrap_err();
        assert!(e.contains("at 33 MP"), "a canvas over what fits is refused: {e}");
        assert!(e.ends_with("set maxMegapixels to 31.5 or less (command line)."), "{e}");
        let asked = PanoOptions { max_megapixels: 31.5, ..full() };
        assert_eq!(check_floor(&asked, photos, room, 33.0), Ok(()), "the size the refusal names fits");
        let e = mp(0).unwrap_err();
        assert!(e.contains("; 0 MB is") && e.ends_with("retry, or merge fewer or smaller photos."), "{e}");
    }

    /// Photos with fewer pixels than the stitch's least cap (0.1 MP) make a panorama of their own
    /// size, never larger (the stitch doesn't scale them up): that is its floor, so a memory that
    /// holds it isn't refused for a 0.1 MP panorama the photos can't make.
    #[test]
    fn a_panorama_of_photos_under_the_least_cap_is_floored_at_their_size() {
        let photos = 5e4; // two 250x100 photos, 0.05 MP
        assert_eq!(panorama_floor(400.0, photos), 0.05);
        assert_eq!(panorama_floor(0.1, photos), 0.05, "a 0.1 MP cap too");
        // 5 MB holds a 0.07 MP blend but not 0.1 MP: made at what fits, not refused
        let fit = fit_in_memory(&full(), photos, 5_000_000).map(|o| o.max_megapixels);
        assert_eq!(check_floor(&full(), photos, 5_000_000, photos / 1e6), Ok(()));
        assert!(fit.as_ref().is_ok_and(|mp| (*mp - 5e6 / 68.0 / 1e6).abs() < 1e-9), "{fit:?}");
        // 3 MB holds less than the photos: refused, naming their size as the smallest it is made
        let e = check_floor(&full(), photos, 3_000_000, photos / 1e6).unwrap_err();
        assert!(e.contains("at 0.05 MP, the smallest it is made") && e.contains("needs about 4 MB"), "{e}");
    }
}
