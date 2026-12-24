//! Profiles of linear light: telling one, the encoded profile it was made from, and encoding its
//! samples again.

use crate::{Builtin, ColorSpace, Curve, Profile};

/// Private ICC tag of a linear variant: the encoded profile it was made from, so leaving 32 bits
/// restores that exact profile and its curves, in this session or after the file was reopened.
const SOURCE_TAG: [u8; 4] = *b"LIen";

/// Whether samples in `profile` are linear light.
pub fn is_linear(profile: &Profile) -> bool {
    profile.is_matrix_shaper() && profile.trc.iter().flatten().chain(&profile.gray_trc).all(Curve::is_identity)
}

fn be32(bytes: &[u8], at: usize) -> Option<usize> {
    bytes.get(at..at + 4)?.try_into().ok().map(|b| u32::from_be_bytes(b) as usize)
}

/// `linear` with `source`'s ICC bytes in its [`SOURCE_TAG`]. `None` when its tag table is damaged
/// or the two together pass the size an ICC profile can have.
pub fn remember_source(linear: &Profile, source: &Profile) -> Option<Profile> {
    const HEADER: usize = 128;
    const ENTRY: usize = 12;
    let mut out = linear.to_bytes().to_vec();
    let source = source.to_bytes();
    let count = be32(&out, HEADER)?;
    let table = HEADER + 4;
    for i in 0..count {
        let at = table + i * ENTRY + 4;
        let offset = be32(&out, at)?;
        out[at..at + 4].copy_from_slice(&u32::try_from(offset + ENTRY).ok()?.to_be_bytes());
    }
    out.resize(out.len().next_multiple_of(4), 0);
    // A `data` element: its type, four reserved bytes and the flag for binary data.
    let element = [b"data".as_slice(), &[0; 4], &1u32.to_be_bytes(), &source].concat();
    let mut entry = SOURCE_TAG.to_vec();
    entry.extend(u32::try_from(out.len() + ENTRY).ok()?.to_be_bytes());
    entry.extend(u32::try_from(element.len()).ok()?.to_be_bytes());
    let end = table + count * ENTRY;
    out.splice(end..end, entry);
    out.extend(element);
    out.resize(out.len().next_multiple_of(4), 0);
    let size = u32::try_from(out.len()).ok()?;
    out[..4].copy_from_slice(&size.to_be_bytes());
    out[HEADER..table].copy_from_slice(&u32::try_from(count + 1).ok()?.to_be_bytes());
    // The profile ID is a checksum of the bytes before this change; zero means not computed.
    out[84..100].fill(0);
    Profile::parse(&out).ok()
}

/// The encoded profile `linear` was made from, when its [`SOURCE_TAG`] holds a usable one.
fn remembered_source(linear: &Profile) -> Option<Profile> {
    let bytes = linear.to_bytes();
    let count = be32(&bytes, 128)?;
    let entry = bytes.get(132..)?.as_chunks::<12>().0.iter().take(count).find(|e| e[..4] == SOURCE_TAG)?;
    let (at, len) = (be32(entry, 4)?, be32(entry, 8)?);
    let source = Profile::parse(bytes.get(at..at.checked_add(len)?)?.get(12..)?).ok()?;
    (source.color_space == linear.color_space && source.is_matrix_shaper() && !is_linear(&source)).then_some(source)
}

/// Whether `profile` is a linear variant that remembers the profile it was made from.
pub fn is_variant(profile: &Profile) -> bool {
    is_linear(profile) && remembered_source(profile).is_some()
}

/// The tone curves of a matrix or gray profile, one per colour channel.
pub fn curves(profile: &Profile) -> [Curve; 3] {
    match (&profile.trc, &profile.gray_trc) {
        (Some(rgb), _) => rgb.clone(),
        (None, Some(gray)) => [gray.clone(), gray.clone(), gray.clone()],
        (None, None) => [Curve::Identity, Curve::Identity, Curve::Identity],
    }
}

/// The curves that encode samples stored in the linear profile `linear`: its source's, else those
/// of the default working gray or of sRGB.
pub fn encoding_curves(linear: &Profile) -> [Curve; 3] {
    remembered_source(linear).map_or_else(
        || curves(if linear.color_space == ColorSpace::Gray { Builtin::DotGain20Compat.profile() } else { Builtin::Srgb.profile() }),
        |source| curves(&source),
    )
}

/// The profile of a document that leaves the linear profile `linear`, matching
/// [`encoding_curves`]: a built-in profile where one has these colours.
pub fn encoded_profile(linear: &Profile) -> Profile {
    if let Some(source) = remembered_source(linear) {
        return source;
    }
    if linear.color_space == ColorSpace::Gray {
        return Builtin::DotGain20Compat.profile().clone();
    }
    let twin = srgb_curve_twin(linear);
    [Builtin::Srgb, Builtin::DisplayP3].map(Builtin::profile).into_iter().find(|p| p.same_colors(&twin)).cloned().unwrap_or(twin)
}

/// The same primaries with the sRGB curve (what an sRGB-encoded texture of a linear composite is in).
pub fn srgb_curve_twin(p: &Profile) -> Profile {
    let c = crate::curve::srgb_trc();
    let mut q = p.clone();
    q.trc = Some([c.clone(), c.clone(), c]);
    q.description = format!("{} (sRGB-encoded)", p.description);
    q.with_encoded_bytes()
}

/// Encodes interleaved samples of the linear profile `linear` with its [`encoding_curves`]:
/// `channels` is 1 or 2 for gray and 3 or 4 for RGB, the even ones with alpha, which is kept.
pub fn encode_samples(linear: &Profile, samples: &mut [f32], channels: usize) {
    let curves = encoding_curves(linear);
    let inverse = curves.each_ref().map(|c| c.inverse64_many());
    let colors = channels - usize::from(channels.is_multiple_of(2));
    for pixel in samples.chunks_exact_mut(channels) {
        for (v, inverse) in pixel[..colors].iter_mut().zip(&inverse) {
            *v = inverse(f64::from(*v)) as f32;
        }
    }
}
