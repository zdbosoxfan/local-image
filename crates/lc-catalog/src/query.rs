//! Filtering, search and sorting.

use std::cmp::Ordering;
use std::iter::Peekable;
use std::str::Chars;

use serde::{Deserialize, Serialize};

use crate::{AlbumId, Catalog, ColorLabel, Flag, MediaKind, Photo, PhotoId};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RatingOp {
    #[default]
    AtLeast,
    Exactly,
    AtMost,
}

/// What the grid shows. Empty/None fields don't filter.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Filter {
    /// Free-text search: every token must match filename, title, caption, keywords, camera, lens,
    /// location or format. Tokens like `rating:3`, `flag:pick`, `iso:>800`, `camera:x2` are fielded.
    pub text: String,
    pub rating: u8,
    pub rating_op: RatingOp,
    pub flag: Option<Flag>,
    pub label: Option<ColorLabel>,
    /// Only these photos (Find Similar results…); empty = no constraint.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<PhotoId>,
    /// Any of these labels (the filter bar's multi-select); empty = no constraint.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<ColorLabel>,
    pub kind: Option<MediaKind>,
    pub edited: Option<bool>,
    pub album: Option<AlbumId>,
    /// Show "Recently Deleted" instead of the library.
    pub deleted: bool,
    /// Capture date prefix (`2026`, `2026-04`, `2026-04-12`).
    pub date: Option<String>,
    /// A keyword; hierarchical keywords match their children too (`travel` finds `travel|italy`).
    pub keyword: Option<String>,
    /// A person: photos with a named face region of this name (case-insensitive), as read from XMP.
    pub person: Option<String>,
    /// Local face identities selected in the People facet; names remain independent XMP filters.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub person_ids: Vec<u64>,
    pub people_everyone: bool,
    pub camera: Option<String>,
    /// Lens (case-insensitive substring).
    pub lens: Option<String>,
    /// Capture date range, inclusive: `dateFrom` is compared as a lower bound (`2026-04-01`),
    /// `dateTo` as a prefix upper bound (`2026-04` includes all of April).
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    /// Import date prefix.
    pub imported: Option<String>,
    /// Imported at or after this time (ISO; Recently Added).
    pub imported_from: Option<String>,
    /// Photo Merge results: `hdr`, `panorama`, `hdrPanorama` or `any` (see [`merged_kind`]).
    pub merged: Option<String>,
    /// A folder on disk: its files only (browsed ones too); `subfolders` includes everything below.
    pub folder: Option<String>,
    pub subfolders: bool,
    /// Smart-album rules (all / any / none, nested groups; see [`crate::rules`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_set: Option<crate::RuleSet>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortKey {
    #[default]
    CaptureDate,
    ImportDate,
    EditDate,
    FileName,
    Rating,
    FileSize,
    /// A shuffle fixed by [`Sort::seed`]: the same seed always gives the same order, and photos
    /// added or edited later never reshuffle the others. Pick a new seed to reshuffle.
    Random,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sort {
    pub key: SortKey,
    pub ascending: bool,
    /// Date headers in the grid (date sort keys only).
    pub group: crate::GroupBy,
    /// Which shuffle [`SortKey::Random`] gives (ignored by the other keys).
    pub seed: u64,
}

impl Default for Sort {
    fn default() -> Self {
        Sort { key: SortKey::CaptureDate, ascending: false, group: crate::GroupBy::Auto, seed: 0 }
    }
}

/// splitmix64 finaliser: a stateless, platform-independent mix (no RNG state, no `rand` version
/// to drift), so a seed names the same shuffle on every machine.
pub fn mix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A photo's place in the shuffle for `seed`.
fn shuffle_rank(seed: u64, id: PhotoId) -> u64 {
    mix64(mix64(seed) ^ id.0)
}

/// `hay.to_lowercase().contains(needle)` for a `needle` that is already lower-cased, without
/// allocating when `hay` is ASCII (lower-casing anything else can change its length or yield
/// ASCII, so that takes the full Unicode route).
fn contains_lower(hay: &str, needle: &str) -> bool {
    if !hay.is_ascii() {
        return hay.to_lowercase().contains(needle);
    }
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    n.is_empty() || (n.len() <= h.len() && h.windows(n.len()).any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b)))
}

/// Whether `p` matches one search token, already lower-cased (see [`Filter::matches`]).
fn token_matches(p: &Photo, t: &str) -> bool {
    if let Some((field, val)) = t.split_once(':') {
        // `>=` / `<=` before `>` / `<`, or `rating:>=3` reads `=3` as the number and matches nothing.
        let num = |s: &str| -> Option<(&str, f64)> {
            let op = [">=", "<=", ">", "<", "="].into_iter().find(|op| s.starts_with(op)).unwrap_or("");
            s.get(op.len()..)?.parse().ok().map(|v| (op, v))
        };
        let cmp = |x: f64, s: &str| match num(s) {
            Some((">", v)) => x > v,
            Some(("<", v)) => x < v,
            Some((">=", v)) => x >= v,
            Some(("<=", v)) => x <= v,
            Some((_, v)) => (x - v).abs() < 1e-9,
            None => false,
        };
        // Compare at the precision of the stored camera fields.
        let cmp32 = |x: f32, s: &str| match num(s) {
            Some((">", v)) => x > v as f32,
            Some(("<", v)) => x < v as f32,
            Some((">=", v)) => x >= v as f32,
            Some(("<=", v)) => x <= v as f32,
            Some((_, v)) => x == v as f32,
            None => false,
        };
        return match field {
            "rating" | "stars" => cmp(p.rating as f64, val),
            "flag" => Flag::parse(val) == Some(p.flag),
            "label" | "color" => p.label.is_some_and(|l| format!("{l:?}").eq_ignore_ascii_case(val)),
            "iso" => p.meta.iso.is_some_and(|i| cmp(i as f64, val)),
            "f" | "aperture" => p.meta.aperture.is_some_and(|a| cmp32(a, val)),
            "focal" => p.meta.focal_mm.is_some_and(|a| cmp32(a, val)),
            "camera" => contains_lower(&p.meta.camera, val),
            "lens" => contains_lower(&p.meta.lens, val),
            "keyword" | "kw" => p.meta.keywords.iter().any(|k| crate::keywords::is_under(k, val)),
            "person" | "who" => has_person(p, val),
            "type" | "kind" => format!("{:?}", p.kind).eq_ignore_ascii_case(val),
            "edited" => (val == "true" || val == "yes") == p.is_edited(),
            "date" => p.date().starts_with(val),
            "copy" | "virtual" => (val == "true" || val == "yes") == p.copy_of.is_some(),
            "name" | "file" => contains_lower(&p.file_name, val),
            _ => false,
        };
    }
    let hay = [&p.file_name, &p.meta.title, &p.meta.caption, &p.meta.camera, &p.meta.lens, &p.meta.location, &p.format];
    hay.iter().any(|h| contains_lower(h, t)) || p.meta.keywords.iter().any(|k| contains_lower(k, t))
}

/// Whether `p` has a named face region called `name` (case-insensitive).
fn has_person(p: &Photo, name: &str) -> bool {
    let name = name.trim().to_lowercase();
    p.meta.regions.iter().any(|r| r.kind == lightcraft_meta::RegionKind::Face && r.name.as_deref().is_some_and(|n| n.to_lowercase() == name))
}

impl Filter {
    /// Whether the rating rule narrows the view. Only "at least no stars" lets every photo through:
    /// "exactly" or "at most" no stars shows the unrated photos, as in Lightroom's filter bar.
    pub fn rating_filters(&self) -> bool {
        self.rating > 0 || self.rating_op != RatingOp::AtLeast
    }

    /// Human-readable summary of the active rules (smart album tooltips, `album.list`).
    pub fn describe(&self) -> String {
        let mut v: Vec<String> = Vec::new();
        if self.rating_filters() {
            let op = match self.rating_op {
                RatingOp::AtLeast => "≥",
                RatingOp::Exactly => "=",
                RatingOp::AtMost => "≤",
            };
            v.push(format!("rating {op} {}", self.rating));
        }
        if let Some(f) = self.flag {
            v.push(format!("flag {}", format!("{f:?}").to_lowercase()));
        }
        if let Some(l) = self.label {
            v.push(format!("label {}", format!("{l:?}").to_lowercase()));
        }
        if !self.labels.is_empty() {
            v.push(format!("label {}", self.labels.iter().map(|l| format!("{l:?}").to_lowercase()).collect::<Vec<_>>().join(" or ")));
        }
        if let Some(k) = self.kind {
            v.push(format!("kind {}", format!("{k:?}").to_lowercase()));
        }
        if let Some(e) = self.edited {
            v.push(if e { "edited".into() } else { "unedited".into() });
        }
        for (name, val) in [
            ("keyword", &self.keyword),
            ("person", &self.person),
            ("camera", &self.camera),
            ("lens", &self.lens),
            ("date", &self.date),
            ("imported", &self.imported),
        ] {
            if let Some(x) = val {
                v.push(format!("{name} {x}"));
            }
        }
        match (&self.date_from, &self.date_to) {
            (Some(a), Some(b)) => v.push(format!("captured {a} – {b}")),
            (Some(a), None) => v.push(format!("captured from {a}")),
            (None, Some(b)) => v.push(format!("captured until {b}")),
            _ => {}
        }
        if !self.text.trim().is_empty() {
            v.push(format!("“{}”", self.text.trim()));
        }
        if let Some(rs) = self.rule_set.as_ref().filter(|r| !r.rules.is_empty()) {
            v.push(rs.describe());
        }
        if v.is_empty() { "all photos".into() } else { v.join(", ") }
    }

    /// Whether matches depend on the clock (only "in the last…" rules do).
    pub fn depends_on_now(&self) -> bool {
        self.rule_set.as_ref().is_some_and(crate::RuleSet::depends_on_now)
    }

    pub fn matches(&self, p: &Photo, cat: &Catalog) -> bool {
        self.matches_prepared(p, cat, &self.prepare())
    }

    /// What every photo's match needs, computed once per query rather than once per photo.
    pub(crate) fn prepare(&self) -> Prepared {
        Prepared {
            tokens: self.text.split_whitespace().map(str::to_lowercase).collect(),
            only: (self.only.len() > Prepared::SCAN_LIMIT).then(|| self.only.iter().copied().collect()),
        }
    }

    /// [`Self::matches`] with the state from [`Self::prepare`].
    pub(crate) fn matches_prepared(&self, p: &Photo, cat: &Catalog, prepared: &Prepared) -> bool {
        if p.deleted != self.deleted {
            return false;
        }
        match &self.folder {
            // browsed photos only show in folder views
            None if p.local => return false,
            None => {}
            Some(dir) => {
                let crate::Source::File { path } = &p.source else { return false };
                if !in_folder(path, dir, self.subfolders) {
                    return false;
                }
            }
        }
        if self.rating_filters() {
            let ok = match self.rating_op {
                RatingOp::AtLeast => p.rating >= self.rating,
                RatingOp::Exactly => p.rating == self.rating,
                RatingOp::AtMost => p.rating <= self.rating,
            };
            if !ok {
                return false;
            }
        }
        if self.flag.is_some_and(|f| f != p.flag) || self.label.is_some_and(|l| Some(l) != p.label) || self.kind.is_some_and(|k| k != p.kind) {
            return false;
        }
        if self.edited.is_some_and(|e| e != p.is_edited()) {
            return false;
        }
        if let Some(rs) = &self.rule_set
            && !rs.matches(p, cat)
        {
            return false;
        }
        if !self.labels.is_empty() && !p.label.is_some_and(|l| self.labels.contains(&l)) {
            return false;
        }
        let in_only = match &prepared.only {
            Some(set) => set.contains(&p.id),
            None => self.only.is_empty() || self.only.contains(&p.id),
        };
        if !in_only {
            return false;
        }
        if let Some(want) = &self.merged {
            match merged_kind(&p.file_name) {
                Some(k) if want == "any" || want == k => {}
                _ => return false,
            }
        }
        if let Some(a) = self.album
            && !cat.album_contains(a, p)
        {
            return false;
        }
        if let Some(from) = &self.date_from
            && p.date() < from.as_str()
        {
            return false;
        }
        if let Some(to) = &self.date_to
            && p.date().get(..to.len()).unwrap_or(p.date()) > to.as_str()
        {
            return false;
        }
        if let Some(l) = &self.lens
            && !contains_lower(&p.meta.lens, &l.to_lowercase())
        {
            return false;
        }
        if let Some(d) = &self.date
            && !p.date().starts_with(d.as_str())
        {
            return false;
        }
        if let Some(d) = &self.imported
            && !p.imported.starts_with(d.as_str())
        {
            return false;
        }
        if let Some(d) = &self.imported_from
            && p.imported.as_str() < d.as_str()
        {
            return false;
        }
        if let Some(k) = &self.keyword
            && !p.meta.keywords.iter().any(|x| crate::keywords::is_under(x, k))
        {
            return false;
        }
        if !self.person_ids.is_empty()
            && !if self.people_everyone {
                self.person_ids.iter().all(|id| p.meta.person_ids.contains(id))
            } else {
                self.person_ids.iter().any(|id| p.meta.person_ids.contains(id))
            }
        {
            return false;
        }
        if let Some(n) = &self.person
            && !has_person(p, n)
        {
            return false;
        }
        if let Some(c) = &self.camera
            && !p.meta.camera.eq_ignore_ascii_case(c)
        {
            return false;
        }
        prepared.tokens.iter().all(|t| token_matches(p, t))
    }
}

/// Per-query state for [`Filter::matches_prepared`].
pub(crate) struct Prepared {
    /// The free-text search tokens, lower-cased.
    tokens: Vec<String>,
    /// [`Filter::only`] as a set, once it is too long to scan for every photo (Find Similar can
    /// return thousands of hits).
    only: Option<std::collections::HashSet<PhotoId>>,
}

impl Prepared {
    /// Up to this many ids, scanning the list is cheaper than hashing.
    const SCAN_LIMIT: usize = 16;
}

impl Catalog {
    /// Photos matching `filter`, in `sort` order (ties broken by id for stability).
    pub fn query(&self, filter: &Filter, sort: &Sort) -> Vec<PhotoId> {
        let prepared = filter.prepare();
        let mut v: Vec<&Photo> = self.photos().map(|p| p.as_ref()).filter(|p| filter.matches_prepared(p, self, &prepared)).collect();
        if sort.key == SortKey::FileName {
            // lower-case each name once, not once per comparison
            let mut keyed: Vec<(String, PhotoId)> = v.into_iter().map(|p| (p.file_name.to_lowercase(), p.id)).collect();
            keyed.sort_unstable_by(|a, b| {
                let o = cmp_name(&a.0, &b.0).then(a.1.cmp(&b.1));
                if sort.ascending { o } else { o.reverse() }
            });
            return keyed.into_iter().map(|(_, id)| id).collect();
        }
        // ids are unique, so every comparison below is a total order: unstable sorting is exact
        v.sort_unstable_by(|a, b| {
            let o = match sort.key {
                SortKey::CaptureDate => a.date().cmp(b.date()),
                SortKey::ImportDate => a.imported.cmp(&b.imported),
                SortKey::EditDate => a.edited.cmp(&b.edited),
                // sorted above
                SortKey::FileName => std::cmp::Ordering::Equal,
                SortKey::Rating => a.rating.cmp(&b.rating),
                SortKey::FileSize => a.file_size.cmp(&b.file_size),
                SortKey::Random => shuffle_rank(sort.seed, a.id).cmp(&shuffle_rank(sort.seed, b.id)),
            }
            .then(a.id.cmp(&b.id));
            if sort.ascending { o } else { o.reverse() }
        });
        v.into_iter().map(|p| p.id).collect()
    }

    /// How many photos match `filter`: the length of [`Self::query`] without its sorting.
    pub fn count(&self, filter: &Filter) -> usize {
        let prepared = filter.prepare();
        self.photos().filter(|p| filter.matches_prepared(p, self, &prepared)).count()
    }

    /// Year → month → day counts for the "By Date" section (newest first).
    pub fn date_groups(&self) -> Vec<DateGroup> {
        use std::collections::BTreeMap;
        let mut years: BTreeMap<&str, (BTreeMap<&str, usize>, BTreeMap<&str, usize>)> = BTreeMap::new();
        for p in self.photos().filter(|p| p.in_library()) {
            let d = p.date();
            // A captured time copied verbatim from another catalog may not be ASCII; slicing it on
            // a byte index would panic.
            if let (Some(year), Some(month), Some(day)) = (d.get(..4), d.get(..7), d.get(..10)) {
                let (months, days) = years.entry(year).or_default();
                *months.entry(month).or_default() += 1;
                *days.entry(day).or_default() += 1;
            }
        }
        let newest_first = |m: BTreeMap<&str, usize>| m.into_iter().rev().map(|(k, n)| (k.to_string(), n)).collect::<Vec<_>>();
        years
            .into_iter()
            .rev()
            .map(|(year, (months, days))| DateGroup {
                year: year.to_string(),
                count: months.values().sum(),
                months: newest_first(months),
                days: newest_first(days),
            })
            .collect()
    }

    /// All keywords with usage counts, sorted by name.
    pub fn keywords(&self) -> Vec<(String, usize)> {
        let mut m: std::collections::BTreeMap<String, usize> = Default::default();
        for p in self.photos().filter(|p| p.in_library()) {
            for k in &p.meta.keywords {
                *m.entry(k.clone()).or_default() += 1;
            }
        }
        m.into_iter().collect()
    }

    /// The people named on faces in the library (MWG regions read from XMP): how many photos each
    /// appears in and the photo showing their largest face (for a card's picture). Most photos first,
    /// then by name. Names that differ only in case are one person, shown as first seen; a person
    /// twice in one photo counts once.
    pub fn people(&self) -> Vec<Person> {
        self.people_in(&Filter::default())
    }

    /// [`Self::people`] among the photos `filter` lets through (its `person` is ignored): what the
    /// People view offers while other filters (a date, a rating, an album…) are active, so picking
    /// a person never ends in an empty grid.
    pub fn people_in(&self, filter: &Filter) -> Vec<Person> {
        let filter = Filter { person: None, person_ids: Vec::new(), people_everyone: false, ..filter.clone() };
        let mut m: std::collections::HashMap<String, (Person, f64)> = Default::default();
        let prepared = filter.prepare();
        for p in self.photos().filter(|p| filter.matches_prepared(p, self, &prepared)) {
            let mut seen: Vec<String> = Vec::new();
            for r in p.meta.regions.iter().filter(|r| r.kind == lightcraft_meta::RegionKind::Face) {
                let Some(name) = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { continue };
                let key = name.to_lowercase();
                // the face's size in pixels of the photo
                let area = (r.rect.x1 - r.rect.x0) * (r.rect.y1 - r.rect.y0) * p.width as f64 * p.height as f64;
                let (person, best) =
                    m.entry(key.clone()).or_insert_with(|| (Person { name: name.to_string(), count: 0, photo: p.id, face: r.rect }, area));
                if !seen.contains(&key) {
                    person.count += 1;
                    seen.push(key);
                }
                if area > *best || (area == *best && p.id < person.photo) {
                    (person.photo, person.face, *best) = (p.id, r.rect, area);
                }
            }
        }
        let mut v: Vec<Person> = m.into_values().map(|(p, _)| p).collect();
        v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        v
    }
}

/// A person named on faces in the library ([`Catalog::people`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub name: String,
    /// Photos they appear in.
    pub count: usize,
    /// The photo with their largest face, and that face (normalized, in the photo's upright frame).
    pub photo: PhotoId,
    pub face: lightcraft_meta::Rect,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DateGroup {
    pub year: String,
    pub count: usize,
    /// `YYYY-MM` and counts, newest first.
    pub months: Vec<(String, usize)>,
    /// `YYYY-MM-DD` and counts, newest first.
    pub days: Vec<(String, usize)>,
}

/// Whether file `path` is directly in `dir` (or anywhere below it with `deep`). Both `/` and `\\`
/// separate.
pub fn in_folder(path: &str, dir: &str, deep: bool) -> bool {
    let dir = dir.trim_end_matches(['/', '\\']);
    let Some(rest) = path.strip_prefix(dir) else { return false };
    let Some(rest) = rest.strip_prefix(['/', '\\']) else { return false };
    !rest.is_empty() && (deep || !rest.contains(['/', '\\']))
}

/// A folder path's identity, for telling whether two spellings name the same folder: `/` and
/// `\\` are both separators, repeated separators, `.` and a trailing separator are dropped,
/// `..` is resolved lexically, a Windows verbatim prefix (`\\?\`) is removed and the drive
/// letter lower-cased; on Windows (case-insensitive file names) the whole path is lower-cased.
/// No file-system access: the paths compared should already be absolute.
pub fn folder_key(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/").or_else(|| s.strip_prefix("//./")) {
        s = match rest.strip_prefix("UNC/") {
            Some(unc) => format!("//{unc}"),
            None => rest.to_string(),
        };
    }
    // the part `..` can't climb above: `//server/share`, `c:` or `/`
    let (prefix, rest) = if let Some(unc) = s.strip_prefix("//").filter(|u| !u.is_empty() && !u.starts_with('/')) {
        let mut it = unc.splitn(3, '/');
        let (server, share, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
        (format!("//{server}/{share}"), rest.to_string())
    } else if s.len() >= 2 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic() {
        (s[..2].to_ascii_lowercase(), s[2..].to_string())
    } else {
        (String::new(), s.clone())
    };
    let absolute = rest.starts_with('/') || !prefix.is_empty();
    let mut parts: Vec<&str> = Vec::new();
    for c in rest.split('/') {
        match c {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            c => parts.push(c),
        }
    }
    let key = if absolute { format!("{prefix}/{}", parts.join("/")) } else { parts.join("/") };
    if cfg!(windows) { key.to_lowercase() } else { key }
}

/// Whether `path` is folder `root` or lies somewhere inside it, however either is spelled
/// (see [`folder_key`]).
pub fn folder_within(path: &str, root: &str) -> bool {
    let (p, r) = (folder_key(path), folder_key(root));
    p == r || (p.starts_with(&r) && (r.ends_with('/') || p[r.len()..].starts_with('/')))
}

/// The kind of Photo Merge result a file is, from the name merges give it (`IMG_1-HDR.dng`,
/// `IMG_1-Pano.dng`, `IMG_1-HDR-Pano.dng` — also the names other raw editors use):
/// `hdr`, `panorama` or `hdrPanorama`.
pub fn merged_kind(file_name: &str) -> Option<&'static str> {
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s).to_ascii_lowercase();
    let stem = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-' || c == ' ');
    if stem.ends_with("-hdr-pano") {
        Some("hdrPanorama")
    } else if stem.ends_with("-hdr") {
        Some("hdr")
    } else if stem.ends_with("-pano") {
        Some("panorama")
    } else {
        None
    }
}

/// The order of two lower-cased file names: a run of digits counts as one number, so `img_2.jpg`
/// comes before `img_10.jpg`. Numbers of any length compare, as no run is parsed into an integer.
/// Where two names differ only in leading zeros (`a1`, `a01`), the one with fewer comes first.
fn cmp_name(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    // the first difference in leading zeros, said only when the names are otherwise the same
    let mut zeros = Ordering::Equal;
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return zeros,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let (by_value, by_zeros) = cmp_number(&mut x, &mut y);
                if by_value != Ordering::Equal {
                    return by_value;
                }
                zeros = zeros.then(by_zeros);
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Compare the runs of ASCII digits at the front of `x` and `y`, consuming both: → (by value, by
/// leading zeros, fewer first).
fn cmp_number(x: &mut Peekable<Chars<'_>>, y: &mut Peekable<Chars<'_>>) -> (Ordering, Ordering) {
    fn leading_zeros(it: &mut Peekable<Chars<'_>>) -> usize {
        std::iter::from_fn(|| it.next_if_eq(&'0')).count()
    }
    let by_zeros = leading_zeros(x).cmp(&leading_zeros(y));
    // a longer run of significant digits is the larger number; at equal length the first digit that differs decides
    let mut first_difference = Ordering::Equal;
    loop {
        match (x.next_if(char::is_ascii_digit), y.next_if(char::is_ascii_digit)) {
            (Some(c), Some(d)) => first_difference = first_difference.then(c.cmp(&d)),
            (Some(_), None) => return (Ordering::Greater, by_zeros),
            (None, Some(_)) => return (Ordering::Less, by_zeros),
            (None, None) => return (first_difference, by_zeros),
        }
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    /// The allocation-free search matches exactly what lower-casing the whole field did,
    /// including where Unicode lower-casing changes length or yields ASCII.
    #[test]
    fn contains_lower_matches_full_lowercasing() {
        let hay = ["IMG_0042.JPG", "Canon EOS R5", "", "İstanbul", "ΟΔΟΣ ΣΟΦΙΑΣ", "\u{212A}elvin", "Straße", "Ǆemal", "日本 Tokyo", "a"];
        let needles =
            ["", "img", "_0042.j", "eos r5", "i̇stanbul", "istanbul", "οδος", "οδοσ", "kelvin", "strasse", "straße", "ǆemal", "日本", "tokyo", "ab"];
        for h in hay {
            for n in needles {
                let n = n.to_lowercase();
                assert_eq!(contains_lower(h, &n), h.to_lowercase().contains(&n), "{h:?} / {n:?}");
            }
        }
    }

    #[test]
    fn search_tokens_are_case_insensitive() {
        let mut c = Catalog::new();
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, crate::Source::Demo { scene: 0 }, "IMG_0042.JPG", "JPEG", 4, 3, "2026-01-01");
        p.meta.camera = "Canon EOS R5".into();
        p.meta.keywords = vec!["Travel|Italy".into()];
        c.apply(crate::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        for (text, hit) in
            [("img_0042", true), ("ITALY canon", true), ("camera:EOS", true), ("name:0042.jpg", true), ("kw:TRAVEL", true), ("nikon", false)]
        {
            let f = Filter { text: text.into(), ..Default::default() };
            assert_eq!(c.query(&f, &Sort::default()) == vec![id], hit, "{text}");
            assert_eq!(f.matches(c.photo(id).unwrap(), &c), hit, "{text}");
        }
    }

    #[test]
    fn file_name_sort_ignores_case_and_breaks_ties_by_id() {
        let mut c = Catalog::new();
        for name in ["b.jpg", "A.jpg", "a.JPG", "C.jpg"] {
            let id = c.alloc_photo_id();
            c.apply(crate::Op::AddPhoto { photo: Box::new(Photo::new(id, crate::Source::Demo { scene: 0 }, name, "JPEG", 4, 3, "2026-01-01")) })
                .unwrap();
        }
        let sorted = |ascending| c.query(&Filter::default(), &Sort { key: SortKey::FileName, ascending, ..Default::default() });
        assert_eq!(sorted(true), vec![PhotoId(2), PhotoId(3), PhotoId(1), PhotoId(4)]);
        assert_eq!(sorted(false), vec![PhotoId(4), PhotoId(1), PhotoId(3), PhotoId(2)]);
    }

    /// Sorted by file name, numbered files follow their numbers, not their characters: `example2`
    /// comes before `example10`, in both directions.
    #[test]
    fn file_name_sort_orders_numbers_by_value() {
        let mut c = Catalog::new();
        for name in ["example10.jpg", "example2.jpg", "Example1.jpg", "example100.jpg", "example9.jpg"] {
            let id = c.alloc_photo_id();
            c.apply(crate::Op::AddPhoto { photo: Box::new(Photo::new(id, crate::Source::Demo { scene: 0 }, name, "JPEG", 4, 3, "2026-01-01")) })
                .unwrap();
        }
        let sorted = |ascending| c.query(&Filter::default(), &Sort { key: SortKey::FileName, ascending, ..Default::default() });
        assert_eq!(sorted(true), vec![PhotoId(3), PhotoId(2), PhotoId(5), PhotoId(1), PhotoId(4)]);
        assert_eq!(sorted(false), vec![PhotoId(4), PhotoId(1), PhotoId(5), PhotoId(2), PhotoId(3)]);
    }

    /// The edges of comparing numbers inside names: leading zeros, runs too long for any integer,
    /// numbers in several places, and digits against letters.
    #[test]
    fn cmp_name_compares_digit_runs_as_numbers() {
        use Ordering::{Greater, Less};
        // a padded camera counter keeps its order, also against an unpadded one
        assert_eq!(cmp_name("dsc_0009", "dsc_0010"), Less);
        assert_eq!(cmp_name("img_9", "img_0010"), Less);
        // the same number padded differently: never Equal, the shorter padding first
        assert_eq!(cmp_name("a1", "a01"), Less);
        assert_eq!(cmp_name("a01", "a1"), Greater);
        // a later difference outweighs padding seen earlier
        assert_eq!(cmp_name("a01b", "a1c"), Less);
        // longer than u64 or u128, compared digit by digit
        assert_eq!(cmp_name("x99999999999999999999999999999999999999999", "x100000000000000000000000000000000000000000"), Less);
        // each number in a name counts on its own
        assert_eq!(cmp_name("day2-shot10", "day2-shot9"), Greater);
        assert_eq!(cmp_name("day10-shot1", "day2-shot9"), Greater);
        // a name that stops where another goes on comes first
        assert_eq!(cmp_name("photo", "photo2"), Less);
        assert_eq!(cmp_name("photo2", "photo2a"), Less);
    }

    proptest::proptest! {
        /// `cmp_name` is a total order (the standard sort may panic on one that isn't): reversing the
        /// arguments reverses the answer, and it is transitive, on names mixing padding and digits.
        #[test]
        fn cmp_name_is_a_total_order(a in "[ab0-9_.]{0,8}", b in "[ab0-9_.]{0,8}", c in "[ab0-9_.]{0,8}") {
            proptest::prop_assert_eq!(cmp_name(&a, &b), cmp_name(&b, &a).reverse());
            if cmp_name(&a, &b).is_le() && cmp_name(&b, &c).is_le() {
                proptest::prop_assert!(cmp_name(&a, &c).is_le(), "{a} <= {b} <= {c}");
            }
        }
    }

    #[test]
    fn fractional_aperture_and_focal_search_match_at_stored_precision() {
        let mut p = Photo::new(PhotoId(1), crate::Source::Demo { scene: 0 }, "a.jpg", "JPEG", 1, 1, "2026-01-01");
        p.meta.aperture = Some(2.8);
        p.meta.focal_mm = Some(6.7);
        for token in ["f:2.8", "aperture:2.8", "focal:6.7", "f:>2.7", "focal:<6.8"] {
            assert!(token_matches(&p, token), "{token}");
        }
        for token in ["f:<2.8", "aperture:>2.8", "focal:>6.7", "f:2.9"] {
            assert!(!token_matches(&p, token), "{token}");
        }
    }
}
