//! XMP sidecars: `<stem>.xmp` (default) or `<file>.xmp` next to the original.
//!
//! **Write** ([`Session::save_sidecar`], `photo.saveMetadataToFile`, or automatically after every
//! change when [`XmpPrefs::auto_write`] is on): rating, colour label, title, caption, copyright,
//! creator, keywords (names in `dc:subject`, paths in `lr:hierarchicalSubject`), capture time and GPS
//! in the standard namespaces, plus our complete develop settings (`lc:settings`, JSON), the
//! pick/reject flag (`lc:flag`) and location (`lc:location`).
//!
//! An existing sidecar is never replaced wholesale (issue #92): LightCraft's properties
//! ([`OWNED`], [`OWNED_IF_STATED`], [`GPS_OWNED`], [`CAPTURED_OWNED`]) are merged into it ([`lightcraft_meta::merge_xmp`]) and
//! everything else — another editor's `crs:` develop settings, `xmpMM` history, unknown
//! namespaces — is kept byte for byte. A sidecar that can't be read as XMP is first copied to
//! `<name>.xmp.bak-<time>` (never overwritten), then replaced. Writes are atomic (temp file,
//! fsync, rename).
//!
//! **Shared names** (Stem naming): `IMG_0001.CR3` and `IMG_0001.JPG` would share `IMG_0001.xmp`.
//! When two catalogued files map to one stem sidecar, it belongs to one of them (a raw first, then
//! the first by file name — [`Session::sidecar_naming`]); the others use `<file>.xmp`
//! (`IMG_0001.JPG.xmp`) for writing and reading, so neither overwrites the other. An import ranks
//! the files it is adding against the library the same way ([`ImportStems`]): a JPEG or a TIFF
//! arriving beside its raw's `IMG_0001.xmp` reads its own `<file>.xmp`, never the raw's packet.
//!
//! **Read** (on import, and `photo.readMetadataFromFile`): the sidecar wins for metadata, except
//! the capture time: a time embedded in the file wins, and the sidecar's (`exif:DateTimeOriginal`,
//! else `photoshop:DateCreated`, else `xmp:CreateDate`) fills in only when the file has none; develop
//! settings are restored from `lc:settings` when present, else mapped from interoperable `crs:`
//! fields ([`crate::crs`]). Without a sidecar the file's embedded XMP is used, except the develop settings in a
//! rendered file's: they are already in its pixels.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{ColorLabel, Flag, MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{EngineError, Result, Session};

/// Sidecar file naming.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidecarNaming {
    /// `IMG_0001.xmp` (the common convention; shared by `IMG_0001.CR3` and `IMG_0001.JPG`).
    #[default]
    Stem,
    /// `IMG_0001.CR3.xmp` (unambiguous when raw+JPEG pairs live side by side).
    Full,
}

/// Library preferences for XMP sidecars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct XmpPrefs {
    /// Write the sidecar after every change to a photo's metadata or develop settings.
    pub auto_write: bool,
    pub naming: SidecarNaming,
}

/// The sidecar path for an original, by naming convention.
pub fn sidecar_path(original: &str, naming: SidecarNaming) -> PathBuf {
    match naming {
        SidecarNaming::Stem => Path::new(original).with_extension("xmp"),
        SidecarNaming::Full => PathBuf::from(format!("{original}.xmp")),
    }
}

/// Where to look for a catalogued photo's sidecar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidecarLookup {
    pub naming: SidecarNaming,
    /// Whether a shared stem sidecar (`IMG_0001.xmp`) may be read for this photo. False when
    /// another catalogued file with the same stem owns it (see [`Session::sidecar_naming`]).
    pub stem_ok: bool,
}

/// An existing sidecar for `original`: the preferred naming first, then the other one (also
/// accepting an upper-case `.XMP`).
pub fn find_sidecar(original: &str, naming: SidecarNaming) -> Option<PathBuf> {
    find_sidecar_in(original, SidecarLookup { naming, stem_ok: true })
}

/// [`find_sidecar`] for a catalogued photo: never a stem sidecar that a sibling owns.
pub fn find_sidecar_in(original: &str, lookup: SidecarLookup) -> Option<PathBuf> {
    let other = if lookup.naming == SidecarNaming::Stem { SidecarNaming::Full } else { SidecarNaming::Stem };
    [lookup.naming, other]
        .into_iter()
        .filter(|n| *n != SidecarNaming::Stem || lookup.stem_ok)
        .flat_map(|n| {
            let p = sidecar_path(original, n);
            let upper = p.with_extension("XMP");
            [p, upper]
        })
        .find(|p| p.is_file())
}

/// [`find_sidecar`] for a file an import is adding, by the ownership [`ImportStems`] worked out:
/// a file that does not own its stem sidecar reads only its own `<file>.xmp` (the name it
/// writes), never the packet of the sibling that owns the stem one.
pub(crate) fn find_sidecar_for_import(stems: &ImportStems, naming: SidecarNaming, original: &str) -> Option<PathBuf> {
    if stems.owns(original) {
        return find_sidecar(original, naming);
    }
    // a file with no ending has the shared stem name as its own `<file>.xmp` too
    if sidecar_path(original, SidecarNaming::Full) == sidecar_path(original, SidecarNaming::Stem) {
        return None;
    }
    find_sidecar_in(original, SidecarLookup { naming, stem_ok: false })
}

/// What a sidecar (or embedded XMP packet) says about a photo. `None` = not stated.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SidecarData {
    pub rating: Option<u8>,
    pub flag: Option<Flag>,
    pub label: Option<Option<ColorLabel>>,
    /// The label's text as written (`xmp:Label`), for [`SidecarData::resolve_label`].
    pub label_text: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub copyright: Option<String>,
    /// `xmpRights:Marked`: `Some(true)` copyrighted, `Some(false)` public domain.
    pub copyright_marked: Option<bool>,
    pub usage_terms: Option<String>,
    pub copyright_url: Option<String>,
    pub creator: Option<String>,
    /// Structured source sequence, stated whenever the packet states dc:creator.
    pub creators: Option<Vec<String>>,
    pub location: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    /// The position (`exif:GPSLatitude` / `exif:GPSLongitude`, signed degrees), when the packet has a valid one.
    pub gps: Option<(f64, f64)>,
    pub alt_text: Option<String>,
    pub extended_description: Option<String>,
    pub keywords: Option<Vec<String>>,
    pub regions: Option<Vec<lightcraft_meta::Region>>,
    /// The size the regions were drawn on, when they don't say how the photo was turned
    /// ([`lightcraft_meta::XmpData::regions_drawn_on`]), and how the photo's stored pixels turn upright: the
    /// sidecar's `tiff:Orientation`, or the file's own Exif orientation where the caller knows it. With both,
    /// [`merge_into`] puts boxes drawn on the photo as stored where the upright photo has them.
    pub regions_drawn_on: Option<(f64, f64)>,
    pub orientation: Option<lightcraft_meta::Orientation>,
    /// Capture time (ISO 8601) from `exif:DateTimeOriginal`, `photoshop:DateCreated` or
    /// `xmp:CreateDate` (first found). Used only when the file itself has no capture time.
    pub captured: Option<String>,
    pub develop: Option<DevelopPatch>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DevelopPatch {
    /// Our own complete settings (`lc:settings`).
    Full(Box<DevelopSettings>),
    /// Mapped `crs:` fields (partial JSON, merged like a preset).
    Partial(Value),
}

/// Parse a sidecar / XMP packet. `raw` selects absolute (raw) vs relative white balance for `crs:`.
pub fn parse_sidecar(xmp: &str, raw: bool) -> std::result::Result<SidecarData, String> {
    // Text with no markup at all (empty, or a stray text file) is not an XMP packet. Anything that
    // *is* markup stays lenient: a packet with no recognised properties is a valid, empty sidecar.
    if !xmp.contains('<') {
        return Err("not an XMP packet (no XML markup)".to_string());
    }
    let d = lightcraft_meta::parse_whole_xmp(xmp).map_err(|e| e.to_string())?;
    let m = &d.metadata;
    let creator_stated = d.values.contains_key("dc:creator") || d.properties.contains_key("dc:creator");
    let lc = |k: &str| d.properties.get(&format!("lc:{k}")).and_then(|v| v.first()).cloned();
    let mut out = SidecarData {
        title: m.title.clone(),
        caption: m.caption.clone(),
        copyright: m.copyright.clone(),
        copyright_marked: m.copyright_marked,
        usage_terms: m.usage_terms.clone(),
        copyright_url: m.copyright_url.clone(),
        creator: creator_stated.then(|| m.artist.clone().unwrap_or_default()),
        creators: creator_stated.then(|| m.creators.clone()),
        location: lc("location").or_else(|| m.sublocation.clone()),
        city: m.city.clone(),
        state: m.state.clone(),
        country: m.country.clone(),
        gps: m.gps.as_ref().map(|g| (g.latitude, g.longitude)).filter(|(lat, lon)| lat.abs() <= 90.0 && lon.abs() <= 180.0),
        alt_text: m.alt_text.clone(),
        extended_description: m.extended_description.clone(),
        keywords: (!m.keywords.is_empty() || !m.hierarchical_keywords.is_empty())
            .then(|| lightcraft_catalog::keywords::from_file(&m.keywords, &m.hierarchical_keywords)),
        // A sidecar that has `mwg-rs:Regions` at all (even an empty list) was written by an app that
        // knows about regions, so it's authoritative: its list, empty or not, replaces the catalog's.
        // One without it (most writers, LightCraft's own included, which keeps another app's
        // `mwg-rs:Regions` byte for byte but never writes one) says nothing about regions, and the
        // photo's are kept.
        regions: d.values.contains_key("mwg-rs:Regions").then(|| m.regions.clone()),
        regions_drawn_on: d.regions_drawn_on(),
        // (only what the regions need: a packet that says nothing else still says nothing)
        orientation: d.regions_drawn_on().and(m.orientation),
        captured: m.capture_time.map(|d| d.to_iso()),
        ..Default::default()
    };
    if let Some(r) = m.rating {
        if r < 0 {
            out.flag = Some(Flag::Reject);
            out.rating = Some(0);
        } else {
            out.rating = Some(r.clamp(0, 5) as u8);
        }
    }
    // LightCraft never writes `-1` beside an `lc:flag` other than `reject`: a `-1` there is a reject another app made
    // after LightCraft's last save (keeping the `lc:` properties it doesn't know), which the older flag doesn't undo
    if let Some(f) = lc("flag").and_then(|f| Flag::parse(&f))
        && out.flag != Some(Flag::Reject)
    {
        out.flag = Some(f);
    }
    if let Some(l) = &m.label {
        out.label = Some(ColorLabel::parse(l.trim()));
        out.label_text = Some(l.trim().to_string());
    }
    let full =
        d.lc_settings.as_deref().and_then(|j| serde_json::from_str::<Value>(j).ok()).and_then(|v| DevelopSettings::from_untrusted_json(&v).ok());
    out.develop = match full {
        Some(s) => Some(DevelopPatch::Full(Box::new(s))),
        None if crate::crs::has_adjustments(&d.properties) => {
            Some(DevelopPatch::Partial(crate::crs::to_partial_report(&d.properties, Some(&d.values), Some(raw), crate::crs_masks::DEFAULT_ASPECT).0))
        }
        None => None,
    };
    Ok(out)
}

/// Apply sidecar data to a photo record (the sidecar wins, except that a capture time embedded in
/// the file is kept). Returns true if develop changed.
pub fn merge_into(p: &mut Photo, sc: &SidecarData, now: &str) -> bool {
    if p.captured.is_none() {
        p.captured = sc.captured.clone();
    }
    if let Some(r) = sc.rating {
        p.rating = r;
    }
    if let Some(f) = sc.flag {
        p.flag = f;
    }
    if let Some(l) = sc.label {
        p.label = l;
    }
    let m = &mut p.meta;
    for (src, dst) in [
        (&sc.title, &mut m.title),
        (&sc.caption, &mut m.caption),
        (&sc.copyright, &mut m.copyright),
        (&sc.usage_terms, &mut m.usage_terms),
        (&sc.copyright_url, &mut m.copyright_url),
        (&sc.creator, &mut m.creator),
        (&sc.location, &mut m.location),
        (&sc.city, &mut m.city),
        (&sc.state, &mut m.state),
        (&sc.country, &mut m.country),
        (&sc.alt_text, &mut m.alt_text),
        (&sc.extended_description, &mut m.extended_description),
    ] {
        if let Some(v) = src {
            *dst = v.clone();
        }
    }
    if sc.creator.is_some() {
        m.creators = sc.creators.clone().unwrap_or_default();
    }
    if sc.gps.is_some() {
        m.gps = sc.gps;
    }
    if let Some(marked) = sc.copyright_marked {
        m.copyright_status = lightcraft_catalog::CopyrightStatus::from_marked(Some(marked));
    }
    if let Some(k) = &sc.keywords {
        m.keywords = k.clone();
    }
    if let Some(r) = &sc.regions {
        m.regions = r.clone();
        // (the photo's size is the upright one)
        if let (Some(drawn_on), Some(o)) = (sc.regions_drawn_on, sc.orientation) {
            let stored = if o.swaps_axes() { (p.height, p.width) } else { (p.width, p.height) };
            lightcraft_meta::upright_regions(&mut m.regions, drawn_on, o, stored);
        }
    }
    let develop = match &sc.develop {
        Some(DevelopPatch::Full(s)) => (**s).clone(),
        Some(DevelopPatch::Partial(v)) => {
            let mut v = v.clone();
            if p.width > 0 && p.height > 0 {
                crate::crs_masks::refit_radials(&mut v, crate::crs_masks::DEFAULT_ASPECT, p.width as f64 / p.height as f64);
            }
            lightcraft_develop::apply_partial(&p.develop, &v, 1.0)
        }
        None => return false,
    };
    if develop == *p.develop {
        return false;
    }
    p.develop = Arc::new(develop);
    p.edited = Some(now.to_string());
    true
}

impl SidecarData {
    /// Read the label through the catalog's label names: other editors write the label's name
    /// (a custom set's "To Do" as well as "Red"); unknown names clear the label.
    pub fn resolve_label(mut self, cat: &lightcraft_catalog::Catalog) -> Self {
        if let Some(t) = &self.label_text {
            self.label = Some(if t.is_empty() { None } else { cat.label_from_name(t) });
        }
        self
    }

    /// Take the orientation of the photo file at `original` (the photo is shown turned by it, and the packet may
    /// not repeat it) when the regions need it: they were drawn on a stated size ([`SidecarData::regions_drawn_on`]).
    /// Only then is the file read ([`file_orientation`]).
    pub fn with_file_orientation(self, original: &str) -> Self {
        if self.regions_drawn_on.is_none() {
            return self;
        }
        SidecarData { orientation: file_orientation(original).or(self.orientation), ..self }
    }

    /// Overlay fields supplied by `other` onto `self`: any field present in `other`
    /// replaces the one in `self`.
    pub fn override_with(&mut self, other: SidecarData) {
        if other.rating.is_some() {
            self.rating = other.rating;
            if self.flag == Some(Flag::Reject) && other.flag.is_none() {
                self.flag = Some(Flag::None);
            }
        }
        if other.flag.is_some() {
            self.flag = other.flag;
        }
        if other.label.is_some() {
            self.label = other.label;
            self.label_text = other.label_text;
        }
        if other.title.is_some() {
            self.title = other.title;
        }
        if other.caption.is_some() {
            self.caption = other.caption;
        }
        if other.copyright.is_some() {
            self.copyright = other.copyright;
        }
        if other.copyright_marked.is_some() {
            self.copyright_marked = other.copyright_marked;
        }
        if other.usage_terms.is_some() {
            self.usage_terms = other.usage_terms;
        }
        if other.copyright_url.is_some() {
            self.copyright_url = other.copyright_url;
        }
        if other.creator.is_some() {
            self.creator = other.creator;
            self.creators = other.creators;
        }
        if other.location.is_some() {
            self.location = other.location;
        }
        if other.city.is_some() {
            self.city = other.city;
        }
        if other.state.is_some() {
            self.state = other.state;
        }
        if other.country.is_some() {
            self.country = other.country;
        }
        if other.gps.is_some() {
            self.gps = other.gps;
        }
        if other.alt_text.is_some() {
            self.alt_text = other.alt_text;
        }
        if other.extended_description.is_some() {
            self.extended_description = other.extended_description;
        }
        if other.keywords.is_some() {
            self.keywords = other.keywords;
        }
        if other.regions.is_some() {
            self.regions = other.regions;
            // what describes the regions goes with them: a replacement that states no size or orientation must not
            // be turned by the earlier packet's
            self.regions_drawn_on = other.regions_drawn_on;
            self.orientation = other.orientation;
        }
        if other.captured.is_some() {
            self.captured = other.captured;
        }
        if other.develop.is_some() {
            self.develop = other.develop;
        }
    }
}

/// The orientation the photo file at `path` states, as [`lightcraft_meta::extract`] reads it from the whole file (the
/// import's): Exif's, else XMP's. A file shorter than [`ORIENTATION_SPAN`] is read whole. Most others state it in the
/// Exif of their first [`ORIENTATION_SPAN`]; when that part doesn't, the Exif may come later ([`late_orientation`]).
/// A WebP's or PNG's chunks are always walked, since the last Exif chunk is the one that counts ([`webp_orientation`],
/// [`png_orientation`]).
fn file_orientation(path: &str) -> Option<lightcraft_meta::Orientation> {
    let mut file = li_fs::read::open_regular(Path::new(path), li_fs::read::MAX_FILE_BYTES).ok()?;
    let mut head = Vec::new();
    (&mut file).take(ORIENTATION_SPAN).read_to_end(&mut head).ok()?;
    if (head.len() as u64) < ORIENTATION_SPAN {
        return lightcraft_meta::extract(&head).orientation;
    }
    if head.get(..4) == Some(&b"RIFF"[..]) && head.get(8..12) == Some(&b"WEBP"[..]) {
        return webp_orientation(&mut file);
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return png_orientation(&mut file);
    }
    if let Some(o) = exif_orientation(&head) {
        return Some(o);
    }
    late_orientation(&mut file, &head).or_else(|| lightcraft_meta::extract(&head).orientation)
}

/// The orientation the Exif in `bytes` (a file, or the start of one) states, leaving out a separate XMP packet (the
/// one the Exif holds in tag 700 counts, as in [`lightcraft_meta::read_exif`]).
fn exif_orientation(bytes: &[u8]) -> Option<lightcraft_meta::Orientation> {
    lightcraft_meta::embedded(bytes).exif.as_deref().map(lightcraft_meta::read_exif).and_then(|m| m.orientation)
}

/// The orientation of a JPEG, TIFF or PSD whose `head` has no Exif stating it, found by the file's structure without
/// reading its image data (a JPEG's Exif can follow other long segments, many TIFF writers put the first IFD after the
/// strips, and a PSD's image resources can outgrow `head`).
fn late_orientation(file: &mut (impl Read + Seek), head: &[u8]) -> Option<lightcraft_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    file.rewind().ok()?;
    match head.get(..4)? {
        [0xff, 0xd8, ..] => jpeg_orientation(file),
        b"II*\0" | b"MM\0*" => tiff_orientation(file, 0, len),
        b"8BPS" => psd_orientation(file),
        _ => None,
    }
}

/// A JPEG's orientation as the import takes it: from its first Exif segment, else its first XMP segment
/// ([`jpeg_metadata`]).
fn jpeg_orientation(file: &mut (impl Read + Seek)) -> Option<lightcraft_meta::Orientation> {
    let (mut exif_seen, mut xmp) = (false, None);
    let exif = jpeg_metadata(file, |segment| {
        let embedded = lightcraft_meta::embedded(segment);
        if let Some(exif) = embedded.exif
            && !exif_seen
        {
            // the first Exif segment ends the walk if it states one; later ones don't count
            exif_seen = true;
            return lightcraft_meta::read_exif(&exif).orientation;
        }
        if xmp.is_none() {
            xmp = embedded.xmp.map(|x| lightcraft_meta::parse_whole_xmp(&x).ok().and_then(|x| x.metadata.orientation));
        }
        None
    });
    exif.or(xmp.flatten())
}

/// The first APP1 (Exif, XMP) or APP13 (IPTC) segment (in a JPEG of its own) that `pick` finds something in, found by
/// walking the segment headers from the start of `file` up to the image data: at most [`JPEG_HEADER_SPAN`] bytes,
/// skipped payloads included, and [`JPEG_MARKER_STEPS`] markers. Only those payloads are read (under 64 KiB each).
fn jpeg_metadata<T>(file: &mut (impl Read + Seek), mut pick: impl FnMut(&[u8]) -> Option<T>) -> Option<T> {
    let mut header = file.take(JPEG_HEADER_SPAN);
    let mut soi = [0; 2];
    header.read_exact(&mut soi).ok()?;
    if soi != [0xff, 0xd8] {
        return None;
    }
    let mut filled = false;
    for _ in 0..JPEG_MARKER_STEPS {
        if !filled {
            let mut prefix = [0];
            header.read_exact(&mut prefix).ok()?;
            if prefix != [0xff] {
                return None;
            }
        }
        let mut code = [0];
        header.read_exact(&mut code).ok()?;
        let [marker] = code;
        filled = marker == 0xff;
        match marker {
            0xff | 0xd8 | 0xd0..=0xd7 | 0x01 => continue,
            0xd9 | 0xda => return None,
            _ => {}
        }
        let mut length = [0; 2];
        header.read_exact(&mut length).ok()?;
        let payload_len = u16::from_be_bytes(length).checked_sub(2)?;
        if !matches!(marker, 0xe1 | 0xed) {
            // seeking spends the same span budget as reading, before the seek is attempted
            let remaining = header.limit().checked_sub(u64::from(payload_len))?;
            header.set_limit(remaining);
            header.get_mut().seek(SeekFrom::Current(i64::from(payload_len))).ok()?;
            continue;
        }
        // the segment in a JPEG of its own, as the metadata reader takes it
        let [hi, lo] = length;
        let mut segment = vec![0xff, 0xd8, 0xff, marker, hi, lo];
        segment.resize(6 + usize::from(payload_len), 0);
        header.read_exact(segment.get_mut(6..)?).ok()?;
        if let Some(found) = pick(&segment) {
            return Some(found);
        }
    }
    None
}

const JPEG_HEADER_SPAN: u64 = 16 * 1024 * 1024;
const JPEG_MARKER_STEPS: usize = 4096;

/// A WebP's orientation as the import takes it: from its last `EXIF` chunk, else its last `XMP ` chunk, in whichever
/// order they come. The chunk headers are walked from the start of `file` (at most [`WEBP_CHUNK_STEPS`], ending at a
/// chunk that runs past the end of the file); then only the first IFD of the EXIF chunk is read, whatever its size
/// ([`tiff_orientation`]), and the XMP chunk if it is at most [`ORIENTATION_SPAN`].
fn webp_orientation(file: &mut (impl Read + Seek)) -> Option<lightcraft_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let (mut exif, mut xmp) = (None, None);
    let mut at = 12u64;
    for _ in 0..WEBP_CHUNK_STEPS {
        let mut header = [0; 8];
        if file.seek(SeekFrom::Start(at)).is_err() || file.read_exact(&mut header).is_err() {
            break;
        }
        let [a, b, c, d, s0, s1, s2, s3] = header;
        let size = u64::from(u32::from_le_bytes([s0, s1, s2, s3]));
        let Some(end) = at.checked_add(8 + size).filter(|&end| end <= len) else { break };
        match &[a, b, c, d] {
            b"EXIF" => exif = Some((at + 8, end)),
            b"XMP " => xmp = Some((at + 8, size)),
            _ => {}
        }
        // chunks are padded to an even size
        at = end + (size & 1);
    }
    if let Some(o) = exif.and_then(|(start, end)| exif_chunk_orientation(file, start, end)) {
        return Some(o);
    }
    let (start, size) = xmp?;
    xmp_orientation(file, start, size)
}

/// How many chunks [`webp_orientation`] passes over (an animated WebP has one per frame).
const WEBP_CHUNK_STEPS: usize = 4096;

/// The orientation the Exif chunk from `start` to `end` in `file` states: its TIFF stream comes after an `Exif\0\0` if
/// the chunk starts with one (as `strip_exif_header` takes it).
fn exif_chunk_orientation(file: &mut (impl Read + Seek), start: u64, end: u64) -> Option<lightcraft_meta::Orientation> {
    let mut prefix = [0; 5];
    file.seek(SeekFrom::Start(start)).ok()?;
    let prefixed = start + 6 <= end && file.read_exact(&mut prefix).is_ok() && &prefix == b"Exif\0";
    tiff_orientation(file, if prefixed { start + 6 } else { start }, end)
}

/// A PNG's orientation as the import takes it: from its last `eXIf` chunk, else its last uncompressed XMP `iTXt` chunk,
/// wherever they come (a writer may put them after the image data). The chunk headers are walked from the start of
/// `file` to `IEND` (at most [`png_chunk_steps`], ending at a chunk that runs past the end of the file); then only the
/// first IFD of the `eXIf` chunk is read, whatever its size ([`tiff_orientation`]), and the `iTXt` chunk if it is at
/// most [`ORIENTATION_SPAN`].
fn png_orientation(file: &mut (impl Read + Seek)) -> Option<lightcraft_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let (mut exif, mut xmp) = (None, None);
    let mut at = 8u64;
    for _ in 0..png_chunk_steps(len) {
        let (mut header, mut key) = ([0; 8], [0; 19]);
        if at + 12 > len || file.seek(SeekFrom::Start(at)).is_err() || file.read_exact(&mut header).is_err() {
            break;
        }
        let [s0, s1, s2, s3, a, b, c, d] = header;
        let size = u64::from(u32::from_be_bytes([s0, s1, s2, s3]));
        let Some(end) = at.checked_add(8 + size).filter(|&end| end <= len) else { break };
        match &[a, b, c, d] {
            b"eXIf" => exif = Some((at + 8, end)),
            // the keyword, then compression flag 0
            b"iTXt" if size >= 20 && file.read_exact(&mut key).is_ok() && &key == b"XML:com.adobe.xmp\0\0" => xmp = Some((at + 8, size)),
            b"IEND" => break,
            _ => {}
        }
        // past the chunk's CRC
        at = end + 4;
    }
    if let Some(o) = exif.and_then(|(start, end)| exif_chunk_orientation(file, start, end)) {
        return Some(o);
    }
    let (start, size) = xmp?;
    let chunk = read_within_span(file, start, size)?;
    // keyword\0 compression-flag compression-method language\0 translated\0 text
    let text = chunk.get(20..)?.splitn(3, |&c| c == 0).nth(2)?;
    lightcraft_meta::parse_whole_xmp(&String::from_utf8_lossy(text)).ok()?.metadata.orientation
}

/// How many chunks [`png_orientation`] passes over in a file of `len` bytes: 4096 and one per KiB of the file, at most
/// 2^20. Image data is often split into many `IDAT` chunks (libpng writes 8 KiB ones by default), so the limit grows
/// with the file; each chunk costs two system calls, so a short file of empty chunks can't hold a worker for seconds.
fn png_chunk_steps(len: u64) -> u64 {
    (4096 + len / 1024).min(1 << 20)
}

/// A PSD's or PSB's orientation as the import takes it, from its image resources: the file's start up to their end is
/// read if it is at most [`PSD_RESOURCES_SPAN`]. They come before the layers and the image data, after the 26-byte
/// header and the colour-mode data; each of those two sections starts with its length.
fn psd_orientation(file: &mut (impl Read + Seek)) -> Option<lightcraft_meta::Orientation> {
    let mut length = [0; 4];
    file.seek(SeekFrom::Start(26)).ok()?;
    file.read_exact(&mut length).ok()?;
    let resources = 30 + u64::from(u32::from_be_bytes(length));
    file.seek(SeekFrom::Start(resources)).ok()?;
    file.read_exact(&mut length).ok()?;
    let end = resources + 4 + u64::from(u32::from_be_bytes(length));
    if end > PSD_RESOURCES_SPAN {
        return None;
    }
    file.rewind().ok()?;
    let mut bytes = Vec::new();
    (&mut *file).take(end).read_to_end(&mut bytes).ok()?;
    lightcraft_meta::extract(&bytes).orientation
}

/// How far into a PSD or PSB [`psd_orientation`] reads.
const PSD_RESOURCES_SPAN: u64 = 16 * 1024 * 1024;

/// The orientation the TIFF stream from `start` to `end` in `file` states in its first IFD (a TIFF file, or the Exif
/// block of a WebP's EXIF chunk; its offsets count from `start`, and nothing past `end` is read). Only the IFD's 12-byte
/// entries are read (at most 65535 of them, under 1 MiB): its orientation tag, else (as [`lightcraft_meta::read_exif`]
/// does) the XMP packet its tag 700 holds, read if it is at most [`ORIENTATION_SPAN`].
fn tiff_orientation(file: &mut (impl Read + Seek), start: u64, end: u64) -> Option<lightcraft_meta::Orientation> {
    // where the `len` bytes at `offset` in the stream are in the file, when all of them are in the stream
    let within = |offset: u32, len: u64| {
        let at = start.checked_add(u64::from(offset))?;
        (at.checked_add(len)? <= end).then_some(at)
    };
    file.seek(SeekFrom::Start(within(0, 8)?)).ok()?;
    let mut header = [0; 8];
    file.read_exact(&mut header).ok()?;
    let [b0, b1, b2, b3, i0, i1, i2, i3] = header;
    let le = match &[b0, b1, b2, b3] {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_of = |b: [u8; 2]| if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) };
    let u32_of = |b: [u8; 4]| if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) };
    let ifd = u32_of([i0, i1, i2, i3]);
    file.seek(SeekFrom::Start(within(ifd, 2)?)).ok()?;
    let mut count = [0; 2];
    file.read_exact(&mut count).ok()?;
    let count = u16_of(count);
    within(ifd, 2 + 12 * u64::from(count))?;
    let mut entries = vec![0; usize::from(count) * 12];
    file.read_exact(&mut entries).ok()?;
    let mut xmp = None;
    for &[t0, t1, y0, y1, c0, c1, c2, c3, v0, v1, v2, v3] in entries.as_chunks::<12>().0 {
        let (tag, kind, count) = (u16_of([t0, t1]), u16_of([y0, y1]), u32_of([c0, c1, c2, c3]));
        match (tag, kind) {
            // exactly one SHORT (with more, the field also holds a second value, or an offset to them all)
            (274, 3) if count == 1 => {
                let v = u16_of([v0, v1]);
                if (1..=8).contains(&v) {
                    return Some(lightcraft_meta::Orientation::from_exif(v));
                }
            }
            // BYTE or UNDEFINED, at an offset (a packet longer than the field's four bytes)
            (700, 1 | 7) if count > 4 => xmp = Some((u32_of([v0, v1, v2, v3]), u64::from(count))),
            _ => {}
        }
    }
    let (offset, len) = xmp?;
    xmp_orientation(file, within(offset, len)?, len)
}

/// The orientation the XMP packet of `len` bytes at `at` in `file` states, read if it is at most [`ORIENTATION_SPAN`].
fn xmp_orientation(file: &mut (impl Read + Seek), at: u64, len: u64) -> Option<lightcraft_meta::Orientation> {
    let packet = read_within_span(file, at, len)?;
    lightcraft_meta::parse_whole_xmp(&String::from_utf8_lossy(&packet)).ok()?.metadata.orientation
}

/// The `len` bytes at `at` in `file`, read if they are at most [`ORIENTATION_SPAN`].
fn read_within_span(file: &mut (impl Read + Seek), at: u64, len: u64) -> Option<Vec<u8>> {
    if len > ORIENTATION_SPAN {
        return None;
    }
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut bytes = Vec::new();
    (&mut *file).take(len).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// How much of a photo file [`file_orientation`] reads first.
const ORIENTATION_SPAN: u64 = 1 << 20;

/// The sidecar packet for a photo; the colour label is written by its name in `cat` (custom
/// label names included, as other editors do).
pub fn sidecar_packet(p: &Photo, cat: &lightcraft_catalog::Catalog) -> String {
    let nz = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    // names in `dc:subject`, paths in `lr:hierarchicalSubject`
    let keywords = lightcraft_catalog::keywords::to_file(&p.meta.keywords);
    let meta = lightcraft_meta::Metadata {
        dji: p.meta.dji.clone(),
        software: Some("Local Image".into()),
        title: nz(&p.meta.title),
        caption: nz(&p.meta.caption),
        alt_text: nz(&p.meta.alt_text),
        extended_description: nz(&p.meta.extended_description),
        sublocation: nz(&p.meta.location),
        city: nz(&p.meta.city),
        state: nz(&p.meta.state),
        country: nz(&p.meta.country),
        copyright: nz(&p.meta.copyright),
        copyright_marked: p.meta.copyright_status.marked(),
        usage_terms: nz(&p.meta.usage_terms),
        copyright_url: nz(&p.meta.copyright_url),
        artist: nz(&p.meta.creator),
        creators: p.meta.creators.clone(),
        keywords: keywords.flat,
        hierarchical_keywords: keywords.hierarchical,
        // a reject with no stars is `xmp:Rating="-1"`, the XMP convention other apps read (and the
        // one a reject was read from); a rated reject keeps its stars, the reject in `lc:flag`
        rating: Some(if p.flag == Flag::Reject && p.rating == 0 { -1 } else { p.rating.min(5) as i8 }),
        label: p.label.map(|l| cat.label_name(l)),
        capture_time: p.captured.as_deref().and_then(lightcraft_meta::DateTime::parse_iso),
        gps: p.meta.gps.map(|(latitude, longitude)| lightcraft_meta::Gps { latitude, longitude, altitude: None }),
        ..Default::default()
    };
    let settings = serde_json::to_string(&*p.develop).unwrap_or_default();
    let flag = match p.flag {
        Flag::None => "none",
        Flag::Pick => "pick",
        Flag::Reject => "reject",
    };
    let mut lc = vec![("settings", settings.as_str()), ("flag", flag)];
    if !p.meta.location.trim().is_empty() {
        lc.push(("location", p.meta.location.as_str()));
    }
    lightcraft_meta::write_xmp_lc(&meta, &lc)
}

/// The properties LightCraft writes and owns in a sidecar: replaced on every save (removed when
/// LightCraft has no value, so clearing a field clears it in the file too). All of them are read
/// back on import and by Read Metadata from File.
pub const OWNED: &[&str] = &[
    "xmp:Rating",
    "xmp:Label",
    "dc:title",
    "dc:description",
    "dc:rights",
    "dc:creator",
    "dc:subject",
    "lr:hierarchicalSubject",
    "Iptc4xmpCore:Location",
    "Iptc4xmpCore:AltTextAccessibility",
    "Iptc4xmpCore:ExtDescrAccessibility",
    "photoshop:City",
    "photoshop:State",
    "photoshop:Country",
    "xmpRights:Marked",
    "xmpRights:UsageTerms",
    "xmpRights:WebStatement",
    "lc:*",
];

/// Properties replaced only when LightCraft has a value (capture time; GPS): otherwise the
/// sidecar's own value stays. Anything else LightCraft writes (`xmp:CreatorTool`) goes only into
/// new sidecars.
pub const OWNED_IF_STATED: &[&str] = &["exif:DateTimeOriginal", "photoshop:DateCreated", "exif:GPSLatitude", "exif:GPSLongitude"];

/// GPS properties added to [`OWNED`] for a photo whose position was set or cleared in LightCraft
/// ([`Session::gps_edited`]): its position is LightCraft's, so one cleared (or a geotag undone) is
/// removed from the sidecar instead of the old value staying.
pub const GPS_OWNED: &[&str] = &["exif:GPSLatitude", "exif:GPSLongitude", "exif:GPSAltitude", "exif:GPSAltitudeRef"];

/// Capture-time properties (the ones LightCraft writes) added to [`OWNED`] for a photo whose
/// capture time was edited in LightCraft ([`Session::captured_edited`]): an edit undone back to no
/// capture time is removed from the sidecar, as [`GPS_OWNED`] does for the position.
pub const CAPTURED_OWNED: &[&str] = &["exif:DateTimeOriginal", "photoshop:DateCreated"];

/// Write `data` to `path` atomically: a temp file next to it, synced, then renamed over it.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    li_fs::write_atomic(path, data)
}

/// Copy `path` to a new `<name>.bak-<stamp>` (`-1`, `-2`… if taken; never overwriting).
fn backup(path: &Path, stamp: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    // only a plain file is copied aside: a link under the sidecar's name would have its target's
    // contents copied into a new, readable file
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::other(format!("{} is not a regular file", path.display())));
    }
    let bytes = read_regular(path, SIDECAR_READ_MAX)?;
    let stamp: String = stamp.chars().filter(char::is_ascii_alphanumeric).collect();
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for k in 0..1000 {
        let b = path.with_file_name(if k == 0 { format!("{name}.bak-{stamp}") } else { format!("{name}.bak-{stamp}-{k}") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&b) {
            Ok(mut f) => {
                f.write_all(&bytes)?;
                li_fs::sync_file(&f)?;
                return Ok(b);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free backup name"))
}

/// What [`Session::save_sidecar`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct SidecarSaved {
    pub path: PathBuf,
    /// An existing sidecar was merged into (its other contents kept).
    pub merged: bool,
    /// An existing sidecar that couldn't be read as XMP was copied here before being replaced.
    pub backup: Option<PathBuf>,
}

/// The new contents for the sidecar at `path`: `fresh` merged into the existing file, if any
/// (`gps_owned`: [`GPS_OWNED`] too; `captured_owned`: [`CAPTURED_OWNED`] too). Returns (contents, merged, backup).
fn sidecar_contents(
    path: &Path,
    fresh: String,
    stamp: &str,
    gps_owned: bool,
    captured_owned: bool,
) -> std::io::Result<(String, bool, Option<PathBuf>)> {
    let bytes = match read_regular(path, SIDECAR_READ_MAX) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((fresh, false, None)),
        // can't see what is there: never overwrite it blindly
        Err(e) => return Err(e),
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok((fresh, false, None));
    }
    let owned: Vec<&str> =
        OWNED.iter().chain(if gps_owned { GPS_OWNED } else { &[] }).chain(if captured_owned { CAPTURED_OWNED } else { &[] }).copied().collect();
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: OWNED_IF_STATED };
    let why = match std::str::from_utf8(&bytes) {
        Ok(old) => match lightcraft_meta::merge_xmp(old, &fresh, rules) {
            Ok(merged) => return Ok((merged, true, None)),
            // a readable sidecar whose merge fails, or one over the parser's complexity limits:
            // fail the save and keep the file, rather than replace metadata that could be read.
            // (Text with no `rdf:RDF` element parses as empty metadata but holds nothing to keep:
            // it is replaced after a backup, as any sidecar that is not XMP.)
            Err(why)
                if why == lightcraft_meta::XmpError::TooComplex
                    || (lightcraft_meta::parse_xmp(old.strip_prefix('\u{feff}').unwrap_or(old)).is_ok()
                        && !matches!(&why, lightcraft_meta::XmpError::Xml(m) if m.contains("no rdf:RDF element"))) =>
            {
                return Err(std::io::Error::other(format!("the sidecar is readable but could not be merged ({why}); it was left unchanged")));
            }
            Err(why) => why.to_string(),
        },
        Err(why) => why.to_string(),
    };
    let b = backup(path, stamp)?;
    log::warn!("{}: not readable as XMP ({why}); kept a copy as {} before replacing it", path.display(), b.display());
    Ok((fresh, false, Some(b)))
}

/// Most bytes of a sidecar read into memory.
pub(crate) const SIDECAR_READ_MAX: u64 = 256 << 20;

/// The whole of the regular file at `path`, at most `max` bytes: a FIFO or device under a
/// sidecar's or original's name is refused, not read.
fn read_regular(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    li_fs::read::file(path, max, &lightcraft_sysmem::jobs::Interrupt::NONE)
}

/// The text of the sidecar at `path`, read as [`read_regular`] reads it. One that can't be read
/// (too large, not a regular file, not UTF-8) is logged and gives `None`.
pub(crate) fn read_sidecar_text(path: &Path) -> Option<String> {
    let text = read_regular(path, SIDECAR_READ_MAX).and_then(|b| String::from_utf8(b).map_err(std::io::Error::other));
    text.inspect_err(|e| log::warn!("{}: sidecar not read: {e}", path.display())).ok()
}

/// Key of the stem sidecar a file maps to (case-insensitive).
fn stem_key(original: &str) -> String {
    sidecar_path(original, SidecarNaming::Stem).to_string_lossy().to_lowercase()
}

/// Whether files `a` and `b` map to the same stem sidecar.
pub(crate) fn same_stem(a: &str, b: &str) -> bool {
    stem_key(a) == stem_key(b)
}

fn file_path(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

/// The XMP packet that describes a photo on disk: its sidecar, else the packet the import takes from the original
/// (written from its Exif when only that states a rating).
pub fn read_packet(original: &str, kind: MediaKind, naming: SidecarNaming) -> Option<(String, PathBuf)> {
    read_packet_in(original, kind, SidecarLookup { naming, stem_ok: true })
}

/// [`read_packet`] for a catalogued photo: never a stem sidecar that a sibling owns.
pub fn read_packet_in(original: &str, kind: MediaKind, lookup: SidecarLookup) -> Option<(String, PathBuf)> {
    if let Some(sc) = find_sidecar_in(original, lookup) {
        // one that can't be read is a failed read: the packet in the original may be older than what it holds
        return read_sidecar_text(&sc).map(|s| (s, sc));
    }
    if kind == MediaKind::Video {
        return None;
    }
    let bytes = packet_bytes(Path::new(original)).ok()?;
    crate::files::embedded_packet(&bytes).map(|x| (x, PathBuf::from(original)))
}

/// The bytes of the original at `path` that its packet comes from: a JPEG's metadata segments, read without its image
/// data ([`jpeg_metadata`]); any other file whole, since it can keep the packet anywhere.
fn packet_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = li_fs::read::open_regular(path, li_fs::read::MAX_FILE_BYTES)?;
    let mut jpeg = Vec::new();
    (&mut file).take(2).read_to_end(&mut jpeg)?;
    if jpeg != [0xff, 0xd8] {
        return read_regular(path, li_fs::read::MAX_FILE_BYTES);
    }
    file.rewind()?;
    jpeg_metadata(&mut file, |segment| {
        jpeg.extend_from_slice(segment.get(2..)?);
        None::<()>
    });
    Ok(jpeg)
}

/// Photo ids touched by an op (for auto-write).
pub(crate) fn op_photos(op: &Op, out: &mut Vec<PhotoId>) {
    match op {
        Op::SetRating { id, .. }
        | Op::SetFlag { id, .. }
        | Op::SetLabel { id, .. }
        | Op::SetDevelop { id, .. }
        | Op::SetMeta { id, .. }
        | Op::SetCaptured { id, .. } => {
            if !out.contains(id) {
                out.push(*id);
            }
        }
        Op::Batch { ops } => ops.iter().for_each(|o| op_photos(o, out)),
        _ => {}
    }
}

/// Where a file stands in the order a shared stem sidecar is owned by: a raw first, then the file
/// name in lower case, then the catalog id (a file an import is adding has no id yet: see
/// [`ImportStems`]).
type Rank = (bool, String, u64);

/// The rank of the file at `path`, of kind `kind`, catalogued as `id`.
fn rank_of(path: &str, kind: MediaKind, id: u64) -> Rank {
    (kind != MediaKind::Raw, path.to_lowercase(), id)
}

/// Which photo owns each stem sidecar that several catalogued files map to (see
/// [`Session::sidecar_naming`]).
pub(crate) struct StemOwners(HashMap<String, PhotoId>);

impl StemOwners {
    pub(crate) fn of(cat: &lightcraft_catalog::Catalog) -> StemOwners {
        // per stem: (raw first, then file name, then id) of the best candidate; and how many
        let mut best: HashMap<String, (Rank, PhotoId, usize)> = HashMap::new();
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            let Some(path) = file_path(p) else { continue };
            let rank = rank_of(path, p.kind, p.id.0);
            let e = best.entry(stem_key(path)).or_insert_with(|| (rank.clone(), p.id, 0));
            e.2 += 1;
            if rank < e.0 {
                (e.0, e.1) = (rank, p.id);
            }
        }
        StemOwners(best.into_iter().filter(|(_, v)| v.2 > 1).map(|(k, v)| (k, v.1)).collect())
    }

    /// For photo `p` whose stem another catalogued file shares: whether `p` owns the stem sidecar. `None` when no other
    /// catalogued file has its stem.
    pub(crate) fn owns_shared(&self, p: &Photo) -> Option<bool> {
        file_path(p).and_then(|path| self.0.get(&stem_key(path))).map(|owner| *owner == p.id)
    }

    /// `naming` for photo `p`, except that a stem sidecar another file owns becomes Full.
    fn naming(&self, p: &Photo, naming: SidecarNaming) -> SidecarNaming {
        match (naming, file_path(p)) {
            (SidecarNaming::Stem, Some(path)) if self.0.get(&stem_key(path)).is_some_and(|owner| *owner != p.id) => SidecarNaming::Full,
            _ => naming,
        }
    }

    /// [`StemOwners::naming`], plus whether the stem sidecar may be read for `p`.
    fn lookup(&self, p: &Photo, naming: SidecarNaming) -> SidecarLookup {
        SidecarLookup { naming: self.naming(p, naming), stem_ok: self.owns_shared(p) != Some(false) }
    }
}

/// Which of the files an import is adding may read the shared stem sidecar (`IMG_0001.xmp`) of
/// their stem, and which read their own `<file>.xmp` (`IMG_0001.TIF.xmp`) instead, so that a JPEG
/// or a TIFF imported beside its raw does not take the raw's rating, metadata and develop
/// settings. The order is the one [`StemOwners`] applies to writing, with the arriving files
/// ranked against the library and against each other: a raw first, then the file name in lower
/// case. A file that is not catalogued yet has no id, and the id it draws when the import commits
/// is above every id in the library, so it loses a tie against a catalogued file; between
/// arriving files the order they arrive in stands for it.
pub(crate) struct ImportStems {
    /// The arriving files that own the stem sidecar of their stem, by path as it arrives.
    owners: HashSet<String>,
}

impl ImportStems {
    /// The catalogued files arriving ones are ranked against: every file but a virtual copy, with
    /// its kind and id.
    pub(crate) fn library_files(cat: &lightcraft_catalog::Catalog) -> Vec<(String, MediaKind, u64)> {
        cat.photos().filter(|p| p.copy_of.is_none()).filter_map(|p| Some((file_path(p)?.to_string(), p.kind, p.id.0))).collect()
    }

    /// Work out [`ImportStems`] for the files `incoming`, in the order they arrive, against the
    /// `library` ([`ImportStems::library_files`], with the files earlier batches of the import
    /// added). Only the stems the arriving files map to are looked at in the library.
    pub(crate) fn for_import<'a>(library: &[(String, MediaKind, u64)], incoming: impl Iterator<Item = (&'a str, MediaKind)>) -> ImportStems {
        // per stem: the best of the library's files, and the best arriving file with its path
        let mut best: HashMap<String, (Option<Rank>, Option<(Rank, &'a str)>)> = HashMap::new();
        for (arriving, (path, kind)) in incoming.enumerate() {
            let e = best.entry(stem_key(path)).or_default();
            let rank = rank_of(path, kind, arriving as u64);
            if e.1.as_ref().is_none_or(|(b, _)| rank < *b) {
                e.1 = Some((rank, path));
            }
        }
        if !best.is_empty() {
            for (path, kind, id) in library {
                let Some(e) = best.get_mut(&stem_key(path)) else { continue };
                // a deleted photo's own file, imported again, is not outranked by its old record
                if e.1.as_ref().is_some_and(|(_, arriving)| *arriving == path.as_str()) {
                    continue;
                }
                let rank = rank_of(path, *kind, *id);
                if e.0.as_ref().is_none_or(|b| rank < *b) {
                    e.0 = Some(rank);
                }
            }
        }
        let owners = best
            .into_values()
            .filter_map(|(in_library, arriving)| {
                let (rank, path) = arriving?;
                let wins = in_library.as_ref().is_none_or(|b| (rank.0, rank.1.as_str()) < (b.0, b.1.as_str()));
                wins.then(|| path.to_string())
            })
            .collect();
        ImportStems { owners }
    }

    /// Whether the arriving file at `original` owns the stem sidecar of its stem.
    pub(crate) fn owns(&self, original: &str) -> bool {
        self.owners.contains(original)
    }
}

impl Session {
    /// The sidecar naming for photo `id`: the library's, except under Stem naming when another
    /// catalogued file shares the stem (`IMG_0001.CR3` + `IMG_0001.JPG`) and owns the stem
    /// sidecar — a raw first, else the first by file name. The others use Full naming
    /// (`IMG_0001.JPG.xmp`), so their metadata never overwrites each other.
    pub fn sidecar_naming(&self, id: PhotoId) -> SidecarNaming {
        match self.catalog.photo(id) {
            Some(p) if self.xmp.naming == SidecarNaming::Stem => StemOwners::of(&self.catalog).naming(p, self.xmp.naming),
            _ => self.xmp.naming,
        }
    }

    /// [`Session::sidecar_naming`] and whether the stem sidecar may be read, for reading `id`'s sidecar.
    pub fn sidecar_lookup(&self, id: PhotoId) -> SidecarLookup {
        match self.catalog.photo(id) {
            Some(p) => StemOwners::of(&self.catalog).lookup(p, self.xmp.naming),
            None => SidecarLookup { naming: self.xmp.naming, stem_ok: true },
        }
    }

    /// Write the photo's XMP sidecar, merged into an existing one (see the module docs).
    pub fn save_sidecar(&self, id: PhotoId) -> Result<SidecarSaved> {
        self.save_sidecar_with(id, &StemOwners::of(&self.catalog))
    }

    pub(crate) fn save_sidecar_with(&self, id: PhotoId, owners: &StemOwners) -> Result<SidecarSaved> {
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        if p.copy_of.is_some() {
            return Err(EngineError::Other(format!("{} is a virtual copy: its settings live only in the library", p.file_name)));
        }
        let orig = file_path(p).ok_or_else(|| EngineError::Other(format!("{} is not a file on disk", p.file_name)))?;
        let path = sidecar_path(orig, owners.naming(p, self.xmp.naming));
        let err = |e: std::io::Error| EngineError::Other(format!("{}: {e}", path.display()));
        let (gps_owned, captured_owned) = (self.gps_edited.contains(&id), self.captured_edited.contains(&id));
        let (data, merged, backup) =
            sidecar_contents(&path, sidecar_packet(p, &self.catalog), &(self.clock)(), gps_owned, captured_owned).map_err(err)?;
        write_atomic(&path, data.as_bytes()).map_err(err)?;
        Ok(SidecarSaved { path, merged, backup })
    }

    /// The op that applies a photo's sidecar (or embedded XMP) to the catalog, if there is one.
    pub fn read_sidecar_op(&self, id: PhotoId) -> Result<Option<(Op, PathBuf)>> {
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        let Some(orig) = file_path(p) else { return Ok(None) };
        let Some((packet, from)) = read_packet_in(orig, p.kind, self.sidecar_lookup(id)) else { return Ok(None) };
        let mut sc = parse_sidecar(&packet, p.kind == MediaKind::Raw)
            .map_err(|e| EngineError::Other(format!("{}: {e}", from.display())))?
            .with_file_orientation(orig)
            .resolve_label(&self.catalog);
        // a rendered file's own develop settings are baked into its pixels, as on import
        if p.kind != MediaKind::Raw && from == Path::new(orig) {
            sc.develop = None;
        }
        let mut q = (**p).clone();
        let develop_changed = merge_into(&mut q, &sc, &(self.clock)());
        let mut ops = vec![
            Op::SetRating { id, rating: q.rating },
            Op::SetFlag { id, flag: q.flag },
            Op::SetLabel { id, label: q.label },
            Op::SetMeta { id, meta: Box::new(q.meta.clone()) },
        ];
        if q.captured != p.captured {
            ops.push(Op::SetCaptured { id, captured: q.captured.clone() });
        }
        if develop_changed {
            ops.extend(self.develop_op(id, (*q.develop).clone(), "Read Metadata from File"));
        }
        Ok(Some((Op::Batch { ops }, from)))
    }

    /// Auto-write: sidecars for photos changed by `ops` (errors are logged, not returned).
    pub(crate) fn auto_write_sidecars(&mut self, ops: &[Op]) {
        let mut ids = Vec::new();
        ops.iter().for_each(|o| op_photos(o, &mut ids));
        self.auto_write_sidecars_for(&ids);
    }

    /// [`Session::auto_write_sidecars`] for the ops logged since `log_start`.
    pub(crate) fn auto_write_sidecars_since(&mut self, log_start: usize) {
        let mut ids = Vec::new();
        self.pending_log[log_start..].iter().for_each(|o| op_photos(o, &mut ids));
        self.auto_write_sidecars_for(&ids);
    }

    /// The sidecar of photo `id` held back during its drag (`deferred`). A drag cancelled or back
    /// at its start logs nothing, and the edits committed meanwhile still need it.
    pub(crate) fn write_deferred_sidecar(&mut self, id: PhotoId, deferred: bool) {
        if deferred && self.xmp.auto_write {
            self.auto_write_sidecars_for(&[id]);
        }
    }

    /// New derivatives inherit user metadata inside AddPhoto, rather than later
    /// SetMeta operations. Use the same auto-write naming and error policy.
    pub(crate) fn auto_write_sidecars_for(&mut self, ids: &[PhotoId]) {
        if ids.is_empty() {
            return;
        }
        let owners = StemOwners::of(&self.catalog);
        // only the dragged photo holds a live preview; the others need their sidecars before the
        // catalog save clears the command's ops
        let dragged = self.interaction.as_mut().map(|drag| {
            drag.deferred_sidecar |= ids.contains(&drag.photo);
            drag.photo
        });
        for &id in ids {
            if dragged != Some(id)
                && !self.is_ephemeral(id)
                && self.catalog.photo(id).is_some_and(|p| file_path(p).is_some() && p.copy_of.is_none())
                && let Err(e) = self.save_sidecar_with(id, &owners)
            {
                log::warn!("auto-write XMP: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests;
