//! Font database: bundled fonts (always available, also on the web), the optional craft-fonts
//! Manifest-declared fonts ([`crate::craft_fonts`], when built with `CRAFT_FONTS_DIR`), optional system
//! fonts found by scanning platform directories (plus Fontconfig's file list on Linux, via
//! `fc-list`), user-registered font data, and PostScript-name lookup for PSD import.

use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;
use std::sync::Arc;

use parley::FontContext;
use parley::fontique::{Blob, Collection, CollectionOptions, FontStyle, GenericFamily, SourceCache};
use skrifa::raw::FileRef;
use skrifa::{MetadataProvider, string::StringId};

/// Family used when a style names no family or an unknown one.
pub const DEFAULT_FAMILY: &str = "Inter";
/// Bundled monospace family.
pub const MONO_FAMILY: &str = "JetBrains Mono";

// The font files are embedded once, here. The UI (`ui-egui` theme) uses these same statics:
// a second `include_bytes!` of the same file elsewhere put a second 1.5 MB copy into the wasm.
pub static INTER_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
pub static INTER_MEDIUM: &[u8] = include_bytes!("../../../assets/fonts/Inter-Medium.ttf");
pub static INTER_SEMIBOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf");
pub static JETBRAINS_MONO_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

/// Fonts shipped with Photocraft (OFL; licences in `assets/fonts`).
pub static BUNDLED: &[(&str, &[u8])] = &[
    ("Inter-Regular.ttf", INTER_REGULAR),
    ("Inter-Medium.ttf", INTER_MEDIUM),
    ("Inter-SemiBold.ttf", INTER_SEMIBOLD),
    ("JetBrainsMono-Regular.ttf", JETBRAINS_MONO_REGULAR),
];

/// Families tried (if installed) after the requested one, for missing glyphs. The CJK families
/// ([`crate::cjk::families`]) go between these two lists, in the UI locale's script order.
const FALLBACK_CANDIDATES: &[&str] =
    &["Noto Sans", "Segoe UI", "DejaVu Sans", "Geeza Pro", "Arial Hebrew", "Noto Sans Arabic", "Noto Sans Hebrew", "Noto Sans Thai"];
/// Broad-coverage and emoji fonts, tried after the CJK script fonts so shared Han characters get
/// the locale's forms instead of Arial Unicode's.
const FALLBACK_LAST: &[&str] = &["Arial Unicode MS", "Apple Color Emoji", "Segoe UI Emoji", "Noto Color Emoji"];
/// Symbol and math families for signs no text face has, such as ⌖ (U+2316) and ⤒ (U+2912):
/// Windows (Segoe UI Symbol), macOS (Apple Symbols) and Linux (Noto, under the name fontconfig
/// gives, "Noto Sans Symbols 2", and the "Noto Sans Symbols2" some packages use). They come after
/// every other candidate, the emoji fonts included, so they only draw what those lack and an emoji
/// keeps its colour face.
pub const SYMBOL_FAMILIES: &[&str] = &["Segoe UI Symbol", "Apple Symbols", "Noto Sans Symbols", "Noto Sans Symbols 2", "Noto Sans Symbols2", "Noto Sans Math"];

/// Every fallback family candidate, CJK ordered for `order` (see [`crate::cjk::script_order`]),
/// with the [`SYMBOL_FAMILIES`] last.
pub fn fallback_candidates(order: &[crate::cjk::CjkScript; 4]) -> Vec<&'static str> {
    let mut v = FALLBACK_CANDIDATES.to_vec();
    for s in order {
        // craft-fonts' Japanese fonts (if built in) go ahead of the installed Japanese fonts, in
        // the Japanese slot of the locale order, so shared Han keeps the locale's forms.
        if *s == crate::cjk::CjkScript::Japanese {
            v.extend(crate::craft_fonts::japanese_families());
        }
        v.extend_from_slice(crate::cjk::families(*s));
    }
    v.extend_from_slice(FALLBACK_LAST);
    v.extend_from_slice(SYMBOL_FAMILIES);
    v
}

/// Reorder only CJK fallback slots for explicit text language, or an unambiguous
/// kana/hangul/bopomofo clue. Requested fonts stay first at the call site; ordinary
/// Latin text and ambiguous Han-only text keep the cached UI-locale ordering.
pub(crate) fn fallback_for_text<'a>(fallback: &'a [String], language: Option<&str>, text: &str) -> std::borrow::Cow<'a, [String]> {
    use crate::cjk::{CjkChar, CjkScript};
    let explicit = language.filter(|language| {
        let base = language.split(['-', '_', '.', '@']).next().unwrap_or("");
        ["ja", "ko", "zh", "yue"].iter().any(|name| base.eq_ignore_ascii_case(name))
    });
    let inferred = if explicit.is_none() {
        let (mut kana, mut hangul, mut bopomofo) = (false, false, false);
        for ch in text.chars() {
            match crate::cjk::classify(ch) {
                Some(CjkChar::Kana) => kana = true,
                Some(CjkChar::Hangul) => hangul = true,
                Some(CjkChar::Bopomofo) => bopomofo = true,
                _ => {}
            }
        }
        match (kana, hangul, bopomofo) {
            (true, false, false) => Some("ja"),
            (false, true, false) => Some("ko"),
            (false, false, true) => Some("zh-Hant"),
            _ => None,
        }
    } else {
        None
    };
    let Some(locale) = explicit.or(inferred) else { return std::borrow::Cow::Borrowed(fallback) };
    let order = crate::cjk::script_order(Some(locale));
    let belongs = |name: &str, script: CjkScript| {
        if crate::cjk::families(script).contains(&name) {
            return true;
        }
        let tag = match script {
            CjkScript::Japanese => "Jpan",
            CjkScript::SimplifiedChinese => "Hans",
            CjkScript::TraditionalChinese => "Hant",
            CjkScript::Korean => "Kore",
        };
        crate::craft_fonts::CRAFT_FONTS
            .iter()
            .any(|font| font.family == name && (font.scripts.contains(&tag) || (script == CjkScript::Korean && font.scripts.contains(&"Hang"))))
    };
    let slots: Vec<_> = fallback.iter().enumerate().filter(|(_, name)| order.iter().any(|script| belongs(name, *script))).map(|(i, _)| i).collect();
    let mut faces: Vec<_> = slots.iter().map(|i| fallback[*i].clone()).collect();
    faces.sort_by_key(|name| order.iter().position(|script| belongs(name, *script)).unwrap_or(order.len()));
    let mut output = fallback.to_vec();
    for (slot, face) in slots.into_iter().zip(faces) {
        output[slot] = face;
    }
    std::borrow::Cow::Owned(output)
}

/// One face in the database (for font menus).
#[derive(Clone, Debug, PartialEq)]
pub struct FaceInfo {
    pub family: String,
    /// CSS weight (100–900); variable fonts report their default.
    pub weight: f32,
    pub italic: bool,
    /// Variation axes: (tag, min, default, max).
    pub axes: Vec<(String, f32, f32, f32)>,
}

/// Result of a PostScript-name lookup.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedFont {
    pub family: String,
    pub weight: u16,
    pub italic: bool,
    /// True when the exact face was found; false for a heuristic family guess.
    pub exact: bool,
}

#[derive(Clone)]
pub struct FontDb {
    pub(crate) fcx: FontContext,
    system_loaded: bool,
    /// PostScript name → (family, weight, italic), filled lazily.
    ps_cache: HashMap<String, Option<ResolvedFont>>,
    fallbacks: Vec<String>,
}

impl Default for FontDb {
    fn default() -> Self {
        Self::new()
    }
}

impl FontDb {
    /// Bundled fonts only (deterministic: used by tests and the web build).
    pub fn new() -> Self {
        let collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        let mut db = FontDb {
            fcx: FontContext { collection, source_cache: SourceCache::default() },
            system_loaded: false,
            ps_cache: HashMap::new(),
            fallbacks: Vec::new(),
        };
        for (_, bytes) in BUNDLED {
            db.register_font_data(bytes.to_vec());
        }
        // The optional craft-fonts (empty unless built with CRAFT_FONTS_DIR; always empty on
        // wasm32), before any system font.
        for f in crate::craft_fonts::CRAFT_FONTS {
            db.register_static_font(f.bytes);
        }
        db.refresh_generics();
        db
    }

    /// Bundled fonts plus the fonts installed on this machine (no-op on the web).
    pub fn with_system_fonts() -> Self {
        let mut db = Self::new();
        db.load_system_fonts();
        db
    }

    /// Scans the platform font directories (once). Font files are memory-mapped lazily by
    /// fontique when a face is first used.
    pub fn load_system_fonts(&mut self) {
        if self.system_loaded {
            return;
        }
        self.system_loaded = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            // One call per file: fontique's directory scan is much slower on large folders.
            let mut files = Vec::new();
            for d in system_font_dirs() {
                collect_font_files(&d, 0, &mut files);
            }
            // Fonts in directories only Fontconfig knows about (upstream PhotoCraft 82c58fab, #2330).
            #[cfg(target_os = "linux")]
            files.extend(fontconfig_font_paths());
            // PingFang (the macOS Chinese UI font) lives outside the font folders.
            if cfg!(target_os = "macos") {
                files.extend(crate::cjk::mac_pingfang());
            }
            // A file found by both the scan and Fontconfig (or through a symlink) loads once.
            let mut seen = HashSet::new();
            for path in files {
                let key = path.canonicalize().unwrap_or_else(|_| path.clone());
                if seen.insert(key) {
                    self.fcx.collection.load_fonts_from_paths([path]);
                }
            }
            self.ps_cache.clear();
            self.refresh_generics();
        }
    }

    /// Registers font data (TTF/OTF, or every face of a TTC/OTC). Returns the family names added.
    pub fn register_font_data(&mut self, bytes: Vec<u8>) -> Vec<String> {
        self.register_blob(Blob::new(Arc::new(bytes)))
    }

    /// Registers embedded font data without copying it.
    fn register_static_font(&mut self, bytes: &'static [u8]) -> Vec<String> {
        self.register_blob(Blob::new(Arc::new(bytes)))
    }

    fn register_blob(&mut self, blob: Blob<u8>) -> Vec<String> {
        let added = self.fcx.collection.register_fonts(blob, None);
        let mut names = Vec::new();
        for (id, _) in added {
            if let Some(n) = self.fcx.collection.family_name(id)
                && !names.iter().any(|x: &String| x == n)
            {
                names.push(n.to_string());
            }
        }
        // Deterministic order, user-facing families first: a collection's registration order isn't
        // stable, and macOS ships private UI faces (".Hiragino Kaku Gothic Interface") whose
        // metrics differ from the public family's.
        names.sort_by_key(|n| (is_hidden_family(n), n.to_lowercase()));
        self.ps_cache.clear();
        self.refresh_generics();
        names
    }

    fn refresh_generics(&mut self) {
        let c = &mut self.fcx.collection;
        if let Some(inter) = c.family_id(DEFAULT_FAMILY) {
            for g in [GenericFamily::SansSerif, GenericFamily::Serif, GenericFamily::SystemUi, GenericFamily::UiSansSerif] {
                if c.generic_families(g).next().is_none() {
                    c.set_generic_families(g, std::iter::once(inter));
                }
            }
        }
        if let Some(mono) = c.family_id(MONO_FAMILY) {
            for g in [GenericFamily::Monospace, GenericFamily::UiMonospace] {
                if c.generic_families(g).next().is_none() {
                    c.set_generic_families(g, std::iter::once(mono));
                }
            }
        }
        let order = crate::cjk::ui_script_order();
        self.fallbacks = fallback_candidates(&order).into_iter().filter(|f| c.family_id(f).is_some()).map(str::to_string).collect();
    }

    /// Families available after the requested one (bundled default + installed coverage fonts).
    pub(crate) fn fallback_stack(&self) -> impl Iterator<Item = &str> {
        std::iter::once(DEFAULT_FAMILY).chain(self.fallbacks.iter().map(String::as_str))
    }

    /// All family names, sorted.
    pub fn families(&mut self) -> Vec<String> {
        // Private system faces (a leading '.', e.g. macOS ".SF NS") are hidden, as in Photoshop.
        let mut v: Vec<String> = self.fcx.collection.family_names().filter(|n| !is_hidden_family(n)).map(str::to_string).collect();
        v.sort_by_key(|s| s.to_lowercase());
        v.dedup();
        v
    }

    pub fn has_family(&mut self, name: &str) -> bool {
        self.fcx.collection.family_id(name).is_some()
    }

    /// Faces of a family (weights, italics, variation axes).
    pub fn faces(&mut self, family: &str) -> Vec<FaceInfo> {
        let Some(info) = self.fcx.collection.family_by_name(family) else {
            return Vec::new();
        };
        info.fonts()
            .iter()
            .map(|f| FaceInfo {
                family: info.name().to_string(),
                weight: f.weight().value(),
                italic: !matches!(f.style(), FontStyle::Normal),
                axes: f.axes().iter().map(|a| (a.tag.to_string(), a.min, a.default, a.max)).collect(),
            })
            .collect()
    }

    /// Whether `family` has a face that draws `weight` and `italic` as asked: a face of that weight
    /// and slant, or a variable face whose axes reach them. A family with only other faces draws
    /// such text in a different face.
    pub fn family_draws_face(&mut self, family: &str, weight: u16, italic: bool) -> bool {
        let w = f32::from(weight);
        self.faces(family).iter().any(|f| {
            let slants = f.axes.iter().any(|(tag, ..)| tag == "ital" || tag == "slnt");
            let weighs = f.axes.iter().any(|(tag, min, _, max)| tag == "wght" && (*min..=*max).contains(&w));
            (f.italic == italic || (italic && slants)) && (f.weight.round() as u16 == weight || weighs)
        })
    }

    /// Finds a face by PostScript name (as stored in PSD files): exact match by reading the
    /// `name` table of candidate faces, else a heuristic split (`Arial-BoldMT` → Arial, 700).
    pub fn resolve_postscript(&mut self, ps: &str) -> ResolvedFont {
        if let Some(Some(r)) = self.ps_cache.get(ps) {
            return r.clone();
        }
        let guess = guess_from_postscript(ps);
        let exact = self.find_exact(ps, &guess.family);
        let r = exact.unwrap_or_else(|| {
            // Keep the guessed family only if we have it; otherwise let fallback pick.
            let mut g = guess.clone();
            if !self.has_family(&g.family)
                && let Some(f) = self.families().into_iter().find(|f| f.replace(' ', "").eq_ignore_ascii_case(&g.family.replace(' ', "")))
            {
                g.family = f;
            }
            g
        });
        self.ps_cache.insert(ps.to_string(), Some(r.clone()));
        r
    }

    fn find_exact(&mut self, ps: &str, family_guess: &str) -> Option<ResolvedFont> {
        let first_word = family_guess.split(' ').next().unwrap_or(family_guess).to_lowercase();
        let candidates: Vec<String> = self.families().into_iter().filter(|f| f.to_lowercase().replace(' ', "").starts_with(&first_word)).collect();
        for fam in candidates {
            let Some(info) = self.fcx.collection.family_by_name(&fam) else {
                continue;
            };
            for font in info.fonts() {
                let Some(blob) = font.load(Some(&mut self.fcx.source_cache)) else {
                    continue;
                };
                let Ok(fr) = skrifa::FontRef::from_index(blob.as_ref(), font.index()) else {
                    continue;
                };
                let name = fr.localized_strings(StringId::POSTSCRIPT_NAME).english_or_first().map(|s| s.to_string());
                if name.as_deref() == Some(ps) {
                    return Some(ResolvedFont {
                        family: info.name().to_string(),
                        weight: font.weight().value().round() as u16,
                        italic: !matches!(font.style(), FontStyle::Normal),
                        exact: true,
                    });
                }
            }
        }
        None
    }
}

/// Style name ("Regular", "Bold Italic", …) of a face of this weight and slant.
pub fn fallback_style(weight: f32, italic: bool) -> String {
    let name = match weight.round() as i32 {
        ..=150 => "Thin",
        151..=250 => "ExtraLight",
        251..=350 => "Light",
        351..=450 => "Regular",
        451..=550 => "Medium",
        551..=650 => "SemiBold",
        651..=750 => "Bold",
        751..=850 => "ExtraBold",
        _ => "Black",
    };
    match (name, italic) {
        ("Regular", true) => "Italic".into(),
        (_, true) => format!("{name} Italic"),
        (_, false) => name.into(),
    }
}

/// Number of faces in a font file (1 for TTF/OTF, n for TTC/OTC, 0 if unreadable).
pub fn face_count(bytes: &[u8]) -> usize {
    match FileRef::new(bytes) {
        Ok(FileRef::Font(_)) => 1,
        Ok(FileRef::Collection(c)) => c.len() as usize,
        Err(_) => 0,
    }
}

// CamelCase style suffix of a name without a hyphen (`GmarketSansBold`). Only a capitalised word
// counts ("Daylight" keeps its "light"), and one after a vendor tag stays in a legacy family name
// (`ArialRoundedMTBold` is the family "Arial Rounded MT Bold").
fn split_trailing_style(ps: &str) -> (&str, &str) {
    let base = ps.trim_end_matches("MT").trim_end_matches("PS");
    let mut family = base;
    for suffix in ["Italic", "Oblique"] {
        if let Some(rest) = family.strip_suffix(suffix).filter(|s| !s.is_empty()) {
            family = rest;
            break;
        }
    }
    for suffix in [
        "ExtraLight",
        "UltraLight",
        "ExtraBold",
        "UltraBold",
        "SemiBold",
        "DemiBold",
        "Hairline",
        "Regular",
        "Medium",
        "Normal",
        "Heavy",
        "Black",
        "Light",
        "Thin",
        "Bold",
        "Demi",
    ] {
        if let Some(rest) = family.strip_suffix(suffix).filter(|s| !s.is_empty()) {
            family = rest;
            break;
        }
    }
    if family.len() < base.len() && !family.ends_with("MT") { (family, ps.get(family.len()..).unwrap_or("")) } else { (ps, "") }
}

/// Heuristic PostScript-name split: `MyriadPro-BoldIt` → ("Myriad Pro", 700, italic).
pub fn guess_from_postscript(ps: &str) -> ResolvedFont {
    // A vendor or family name may contain hyphens; start with the final face suffix.
    let (mut pro, mut style) = ps.rsplit_once('-').unwrap_or_else(|| split_trailing_style(ps));
    // Keep compound style suffixes such as Bold-It. Regular alone must not consume a family
    // component named Bold or Black.
    if matches!(style.to_ascii_lowercase().as_str(), "it" | "italic" | "oblique")
        && let Some((family, weight)) = pro.rsplit_once('-')
        && matches!(
            weight.to_ascii_lowercase().as_str(),
            "thin"
                | "hairline"
                | "extralight"
                | "ultralight"
                | "light"
                | "regular"
                | "roman"
                | "book"
                | "medium"
                | "semibold"
                | "demibold"
                | "demi"
                | "bold"
                | "extrabold"
                | "ultrabold"
                | "heavy"
                | "black"
        )
    {
        pro = family;
        style = ps.strip_prefix(family).and_then(|s| s.strip_prefix('-')).unwrap_or(style);
    }
    let fam = pro.trim_end_matches("MT").trim_end_matches("PS").trim_end_matches("Std").trim_end_matches("Pro");
    let suffix = if pro.ends_with("Pro") {
        " Pro"
    } else if pro.ends_with("Std") {
        " Std"
    } else {
        ""
    };
    // Split camel case: "TimesNewRoman" → "Times New Roman".
    let mut family = String::new();
    let chars: Vec<char> = fam.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() && (chars[i - 1].is_lowercase() || chars.get(i + 1).is_some_and(|n| n.is_lowercase()) && chars[i - 1].is_uppercase()) {
            family.push(' ');
        }
        family.push(c);
    }
    family.push_str(suffix);
    let s = style.to_lowercase();
    let weight = if s.contains("thin") || s.contains("hairline") {
        100
    } else if s.contains("extralight") || s.contains("ultralight") {
        200
    } else if s.contains("light") {
        300
    } else if s.contains("medium") {
        500
    } else if s.contains("semibold") || s.contains("demibold") || s.contains("demi") {
        600
    } else if s.contains("extrabold") || s.contains("ultrabold") || s.contains("heavy") {
        800
    } else if s.contains("black") {
        900
    } else if s.contains("bold") {
        700
    } else {
        400
    };
    let italic = s.contains("italic") || s.ends_with("it") || s.contains("oblique");
    ResolvedFont { family: family.trim().to_string(), weight, italic, exact: false }
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_font_files(dir: &std::path::Path, depth: u32, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 8 {
                collect_font_files(&p, depth + 1, out);
            }
        } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| matches!(x.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc")) {
            out.push(p);
        }
    }
}

/// Fontconfig knows about configured font directories that are not in our portable path list.
/// Optional: the directory scan remains the fallback when `fc-list` is not installed or
/// Fontconfig cannot enumerate fonts (no new dependency; it runs the `fc-list` program).
#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
fn fontconfig_font_paths() -> Vec<std::path::PathBuf> {
    let Ok(output) = std::process::Command::new("fc-list").arg("--format=%{file}\\n").output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    fontconfig_paths_from_output(&output.stdout).into_iter().filter(|path| path.is_file()).collect()
}

/// The unique absolute font-file paths in `fc-list --format=%{file}\n` output.
#[cfg(all(target_os = "linux", not(target_arch = "wasm32")))]
fn fontconfig_paths_from_output(output: &[u8]) -> Vec<std::path::PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let mut seen = HashSet::new();
    output
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| std::path::PathBuf::from(OsString::from_vec(line.to_vec())))
        .filter(|path| {
            path.is_absolute()
                && path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
        })
        .map(|path| path.canonicalize().unwrap_or(path))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

#[cfg(all(test, target_os = "linux", not(target_arch = "wasm32")))]
mod fontconfig_tests {
    use super::fontconfig_paths_from_output;
    use std::path::PathBuf;

    /// Upstream 82c58fab (#2330): only unique absolute font files are taken from `fc-list`.
    #[test]
    fn parses_unique_absolute_font_paths_from_fontconfig() {
        let paths = fontconfig_paths_from_output(
            b"/nonexistent-li/fonts/example.ttf\nrelative.otf\n/nonexistent-li/fonts/README.txt\n/nonexistent-li/local/collection.OTC\n/nonexistent-li/fonts/example.ttf\n\n",
        );
        assert_eq!(paths, vec![PathBuf::from("/nonexistent-li/fonts/example.ttf"), PathBuf::from("/nonexistent-li/local/collection.OTC")]);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn system_font_dirs() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut v = Vec::new();
    if cfg!(target_os = "macos") {
        v.push(PathBuf::from("/System/Library/Fonts"));
        v.push(PathBuf::from("/Library/Fonts"));
        if let Some(h) = &home {
            v.push(h.join("Library/Fonts"));
        }
    } else if cfg!(target_os = "windows") {
        let windir = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
        v.push(windir.join("Fonts"));
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            v.push(PathBuf::from(l).join("Microsoft\\Windows\\Fonts"));
        }
    } else {
        v.push(PathBuf::from("/usr/share/fonts"));
        v.push(PathBuf::from("/usr/local/share/fonts"));
        // Inside a Flatpak sandbox the host's system and per-user fonts are mounted here
        // (`/usr/share/fonts` is the runtime's own small set). Missing dirs are skipped.
        v.push(PathBuf::from("/run/host/fonts"));
        v.push(PathBuf::from("/run/host/user-fonts"));
        if let Some(d) = std::env::var_os("XDG_DATA_HOME") {
            v.push(PathBuf::from(d).join("fonts"));
        }
        if let Some(h) = &home {
            v.push(h.join(".local/share/fonts"));
            v.push(h.join(".fonts"));
        }
    }
    v
}

/// A platform-private family (macOS names its UI faces with a leading '.'): never listed or
/// picked by default.
pub fn is_hidden_family(name: &str) -> bool {
    name.starts_with('.')
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    #[test]
    fn hidden_families_sort_last_and_are_not_listed() {
        assert!(super::is_hidden_family(".Hiragino Kaku Gothic Interface"));
        assert!(!super::is_hidden_family("Hiragino Sans"));
        let mut v = [".Hiragino Kaku Gothic Interface".to_string(), "Hiragino Kaku Gothic ProN".to_string()];
        v.sort_by_key(|n| (super::is_hidden_family(n), n.to_lowercase()));
        assert_eq!(v[0], "Hiragino Kaku Gothic ProN");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn scans_flatpak_host_fonts() {
        let dirs = super::system_font_dirs();
        assert!(dirs.iter().any(|d| d.ends_with("run/host/fonts")));
        assert!(dirs.iter().any(|d| d.ends_with("run/host/user-fonts")));
    }

    #[test]
    fn release_craft_fonts_shape_chinese_arabic_and_thai_without_system_fonts() {
        use photocraft_doc::{PixelFormat, TextLayer};
        for (family, text) in [("Noto Sans CJK SC", "图层编辑导出"), ("Noto Sans Arabic", "العربية"), ("Noto Sans Thai", "ภาพถ่าย")]
        {
            if !crate::craft_fonts::CRAFT_FONTS.iter().any(|font| font.family == family) {
                assert!(std::env::var_os("CRAFT_FONTS_REQUIRED").is_none(), "required release font missing: {family}");
                continue;
            }
            let mut engine = crate::TextEngine::new();
            assert!(engine.fonts.has_family(family), "bundled face unavailable in document font picker: {family}");
            for requested in [family, "Inter"] {
                let layer = TextLayer { text: text.into(), font_family: requested.into(), size_pt: 24., ..Default::default() };
                let (layout, rendered) = engine.render(&layer, 72., PixelFormat::RGBA8);
                assert!(!layout.glyphs.is_empty());
                assert!(layout.glyphs.iter().all(|glyph| glyph.id != 0), "{family} via{requested}: missing glyphs");
                assert!(rendered.rect.width() > 0 && rendered.rect.height() > 0, "{family} empty render");
                assert!(rendered.surface.read_region(rendered.rect).as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0.), "{family} invisible render");
            }
        }
    }

    /// The bundled UI fonts cover Czech (the `cs` UI language) on their own: every letter with a
    /// diacritic and the Czech quotation marks, so no system fallback font is needed.
    #[test]
    fn bundled_fonts_cover_czech() {
        use skrifa::MetadataProvider;
        let czech = "aábcčdďeéěfghiíjklmnňoópqrřsštťuúůvwxyýzž„“";
        let letters: String = czech.chars().chain(czech.chars().flat_map(char::to_uppercase)).collect();
        for (name, bytes) in super::BUNDLED {
            let font = skrifa::FontRef::new(bytes).expect("bundled font parses");
            let cmap = font.charmap();
            let missing: String = letters.chars().filter(|c| cmap.map(*c).is_none_or(|g| g.to_u32() == 0)).collect();
            assert!(missing.is_empty(), "{name} lacks Czech glyphs: {missing}");
        }
    }

    /// The bundled UI fonts cover French (the `fr` UI language) on their own: every accented
    /// letter, the ligatures, the guillemets and the no-break space used before `: ; ? !`.
    #[test]
    fn bundled_fonts_cover_french() {
        use skrifa::MetadataProvider;
        let french = "àâæçéèêëîïôœùûüÿ";
        let letters: String = french.chars().chain(french.chars().flat_map(char::to_uppercase)).chain("«»\u{a0}’".chars()).collect();
        for (name, bytes) in super::BUNDLED {
            let font = skrifa::FontRef::new(bytes).expect("bundled font parses");
            let cmap = font.charmap();
            let missing: String = letters.chars().filter(|c| cmap.map(*c).is_none_or(|g| g.to_u32() == 0)).collect();
            assert!(missing.is_empty(), "{name} lacks French glyphs: {missing:?}");
        }
    }

    #[test]
    fn missing_font_dirs_are_skipped() {
        let mut files = Vec::new();
        super::collect_font_files(std::path::Path::new("/nonexistent/photocraft/fonts"), 0, &mut files);
        assert!(files.is_empty());
    }
}

#[cfg(test)]
#[test]
fn export_font_snapshot_keeps_registered_families_and_independent_layout() {
    let mut original = crate::TextEngine::new();
    let family = "Export private registered family";
    original.fonts.fcx.collection.register_fonts(
        Blob::new(Arc::new(INTER_REGULAR.to_vec())),
        Some(parley::fontique::FontInfoOverride { family_name: Some(family), ..Default::default() }),
    );
    assert!(original.fonts.has_family(family));
    let mut fork = original.fork();
    assert!(fork.fonts.has_family(family));
    let text = photocraft_doc::TextLayer { text: "Wide café".into(), font_family: family.into(), size_pt: 18., ..Default::default() };
    let expected = original.layout(&text, 96.);
    let actual = fork.layout(&text, 96.);
    assert_eq!(actual.lines, expected.lines);
    assert_eq!(actual.clusters, expected.clusters);
    assert_eq!(actual.glyphs.iter().map(|glyph| glyph.id).collect::<Vec<_>>(), expected.glyphs.iter().map(|glyph| glyph.id).collect::<Vec<_>>());
    assert!(!crate::TextEngine::new().fonts.has_family(family), "fixture must exercise a non-bundled registration");
}

#[cfg(test)]
#[test]
fn hyphenated_postscript_names_preserve_family_weight_and_slant() {
    for (ps, family, weight, italic) in [
        ("FOT-NewRodinPro-Regular", "FOT-New Rodin Pro", 400, false),
        ("Vendor-FamilyPro-BoldIt", "Vendor-Family Pro", 700, true),
        ("MyriadPro-Bold-It", "Myriad Pro", 700, true),
        ("FOT-NewRodinPro-Bold-It", "FOT-New Rodin Pro", 700, true),
        ("Vendor-Bold-Regular", "Vendor-Bold", 400, false),
    ] {
        let guessed = guess_from_postscript(ps);
        assert_eq!((guessed.family.as_str(), guessed.weight, guessed.italic), (family, weight, italic));
    }
}

#[cfg(test)]
#[test]
fn hyphenless_postscript_styles_keep_legacy_vendor_families() {
    for (name, family, weight, italic) in [
        ("GmarketSansBold", "Gmarket Sans", 700, false),
        ("GmarketSansLight", "Gmarket Sans", 300, false),
        ("ArialBoldItalicMT", "Arial", 700, true),
        ("ArialRoundedMTBold", "Arial Rounded MT Bold", 400, false),
        ("Daylight", "Daylight", 400, false),
    ] {
        let font = guess_from_postscript(name);
        assert_eq!((font.family.as_str(), font.weight, font.italic), (family, weight, italic));
    }
}
