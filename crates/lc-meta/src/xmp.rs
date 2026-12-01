//! XMP packets (ISO 16684-1 / Adobe XMP Specification Part 1–2): read and write.
//!
//! Reading builds a small namespace-resolved tree with `quick-xml`, then collects every property of every
//! `rdf:Description` (attribute form, element form, `rdf:Seq`/`rdf:Bag`/`rdf:Alt` arrays, `rdf:parseType="Resource"`
//! and nested-description structs, flattened as `parent/field`). Prefixes are canonicalised by namespace URI, so
//! a packet that binds `http://purl.org/dc/elements/1.1/` to `foo:` still yields `dc:title`.
//!
//! Writing emits the interchange subset in standard namespaces (dc, xmp, photoshop, exif, exifEX, tiff, lr) and
//! LightCraft's full develop settings as an opaque JSON string in `lc:settings`.

use crate::xmp_merge::listed;
use crate::{DateTime, Flash, Gps, Metadata, Orientation, Region, RegionKind, parse_number};
use lightcraft_geom::{Point, Rect};
use quick_xml::escape::{escape, partial_escape};
use quick_xml::events::Event;
use std::collections::BTreeMap;

/// LightCraft's XMP namespace URI (prefix `lc`).
pub const LC_NS: &str = "http://ns.lightcraft.app/lc/1.0/";

const NAMESPACES: &[(&str, &str)] = &[
    ("x", "adobe:ns:meta/"),
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("dc", "http://purl.org/dc/elements/1.1/"),
    ("xmp", "http://ns.adobe.com/xap/1.0/"),
    ("xmpRights", "http://ns.adobe.com/xap/1.0/rights/"),
    ("photoshop", "http://ns.adobe.com/photoshop/1.0/"),
    ("exif", "http://ns.adobe.com/exif/1.0/"),
    ("exifEX", "http://cipa.jp/exif/1.0/"),
    ("tiff", "http://ns.adobe.com/tiff/1.0/"),
    ("aux", "http://ns.adobe.com/exif/1.0/aux/"),
    ("lr", "http://ns.adobe.com/lightroom/1.0/"),
    ("Iptc4xmpCore", "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/"),
    // Read-only: its location structures matter to privacy checks under any prefix.
    ("Iptc4xmpExt", "http://iptc.org/std/Iptc4xmpExt/2008-02-29/"),
    // Read-only: the Extended XMP link a JPEG's main packet holds.
    ("xmpNote", "http://ns.adobe.com/xmp/note/"),
    ("lc", LC_NS),
    ("drone-dji", crate::DJI_NS),
    // Read-only: develop settings written by other raw developers (interchange).
    ("crs", CRS_NS),
    // Read-only: face/pet/focus regions written by Lightroom, digiKam, Picasa and others (MWG Region
    // Guidelines v2.0). Canonicalising these three lets a packet use any prefix for them.
    ("mwg-rs", "http://www.metadataworkinggroup.com/schemas/regions/"),
    ("stArea", "http://ns.adobe.com/xmp/sType/Area#"),
    ("stDim", "http://ns.adobe.com/xap/1.0/sType/Dimensions#"),
];

/// The camera-raw-settings namespace URI (prefix `crs`), read for interchange only.
pub const CRS_NS: &str = "http://ns.adobe.com/camera-raw-settings/1.0/";

/// XMP read failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmpError {
    Xml(String),
    /// Nesting / size limits exceeded.
    TooComplex,
}

impl std::fmt::Display for XmpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XmpError::Xml(e) => write!(f, "XMP is not well-formed XML: {e}"),
            XmpError::TooComplex => write!(f, "XMP packet too deeply nested or too large"),
        }
    }
}

impl std::error::Error for XmpError {}

/// Result of [`parse_xmp`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XmpData {
    pub metadata: Metadata,
    /// The opaque `lc:settings` JSON string, if present.
    pub lc_settings: Option<String>,
    /// Every property found, keyed `prefix:name` (struct fields as `prefix:name/prefix:field`); arrays keep
    /// item order, language alternatives put `x-default` first.
    pub properties: BTreeMap<String, Vec<String>>,
    /// Every top-level property with its full structure (arrays of structs such as local
    /// corrections, which [`XmpData::properties`] flattens).
    pub values: BTreeMap<String, XmpValue>,
    /// True when properties were omitted to stay within the flattened-key memory budget.
    pub property_keys_truncated: bool,
}

impl XmpData {
    /// The pixel size the packet's regions were drawn on (`mwg-rs:AppliedToDimensions`), unless one of them says how
    /// the photo was turned (`mwg-rs:Rotation`: Lightroom's boxes, which the reader already turns upright). It tells
    /// boxes drawn on the photo as stored from boxes drawn on it upright: see [`crate::upright_regions`].
    pub fn regions_drawn_on(&self) -> Option<(f64, f64)> {
        let regions = self.values.get("mwg-rs:Regions")?;
        let turned = regions.field("mwg-rs:RegionList").is_some_and(|l| l.items().iter().any(|r| r.field("mwg-rs:Rotation").is_some()));
        if turned { None } else { applied_to(regions) }
    }
}

/// A structured XMP value.
#[derive(Clone, Debug, PartialEq)]
pub enum XmpValue {
    Text(String),
    Array(Vec<XmpValue>),
    Struct(BTreeMap<String, XmpValue>),
}

impl XmpValue {
    /// A struct field (`prefix:name`).
    pub fn field(&self, k: &str) -> Option<&XmpValue> {
        match self {
            XmpValue::Struct(m) => m.get(k),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            XmpValue::Text(s) => Some(s.trim()),
            XmpValue::Array(a) => a.first().and_then(XmpValue::text),
            XmpValue::Struct(_) => None,
        }
    }
    /// Array items (a lone value is a one-item array).
    pub fn items(&self) -> &[XmpValue] {
        match self {
            XmpValue::Array(a) => a,
            other => std::slice::from_ref(other),
        }
    }
}

fn node_struct(n: &Node) -> XmpValue {
    let mut m = BTreeMap::new();
    for (k, v) in &n.attrs {
        if !is_rdf_meta_attr(k) {
            m.insert(k.clone(), XmpValue::Text(v.clone()));
        }
    }
    for c in &n.children {
        m.insert(c.name.clone(), node_value(c));
    }
    XmpValue::Struct(m)
}

fn node_value(n: &Node) -> XmpValue {
    if let Some(arr) = n.children.iter().find(|c| matches!(c.name.as_str(), "rdf:Seq" | "rdf:Bag" | "rdf:Alt")) {
        return XmpValue::Array(arr.children.iter().filter(|li| li.name == "rdf:li").map(node_value).collect());
    }
    if let Some(d) = n.children.iter().find(|c| c.name == "rdf:Description") {
        return node_struct(d);
    }
    if !n.children.is_empty() || n.attrs.iter().any(|(k, _)| !is_rdf_meta_attr(k)) {
        return node_struct(n);
    }
    XmpValue::Text(n.attr("rdf:resource").map(str::to_string).unwrap_or_else(|| n.text.trim().to_string()))
}

#[derive(Debug, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

impl Node {
    fn attr(&self, n: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
    }
}

const MAX_DEPTH: usize = 64;
pub(crate) const MAX_NODES: usize = 200_000;
// Bound amplification from namespace expansion and flattened struct paths separately.
pub(crate) const MAX_OPAQUE_NAME_BYTES: usize = 8 * 1024 * 1024;
// Hard stop for packets whose total flattened paths exceed this budget.
const MAX_PROPERTY_KEY_BYTES: usize = 64 * 1024 * 1024;
// Flattened property keys repeat every ancestor name for each leaf.
const MAX_FLATTENED_PROPERTY_KEY_BYTES: usize = 1 << 20;
/// Properties that say where a photo is, read only while they don't amount to a [`Gps`] position.
/// The other [`Metadata`] location fields have their own properties.
const OTHER_LOCATION_PROPERTIES: &[&str] = &[
    "Iptc4xmpExt:LocationCreated",
    "Iptc4xmpExt:LocationShown",
    "Iptc4xmpCore:CountryCode",
    "exif:GPSAreaInformation",
    "exif:GPSDest*",
    "exif:GPSLatitude",
    "exif:GPSLongitude",
    "exif:GPSAltitude",
];

/// Most namespace declarations in scope at once. Prefix lookup scans them, so declarations times
/// the names of a start tag is the work; real packets declare a few dozen.
const MAX_NS_DECLS: usize = 512;

/// Refuses a scope stack holding more than [`MAX_NS_DECLS`] declarations.
pub(crate) fn check_scopes(scopes: &[Vec<(String, String)>]) -> Result<(), XmpError> {
    if scopes.iter().map(Vec::len).sum::<usize>() > MAX_NS_DECLS {
        return Err(XmpError::TooComplex);
    }
    Ok(())
}

/// Canonical names preserve foreign bindings without allowing unbounded URI expansion.
pub(crate) fn canonical_name(qname: &str, scopes: &[Vec<(String, String)>], opaque_budget: &mut usize) -> Result<String, XmpError> {
    let (prefix, local) = qname.split_once(':').unwrap_or(("", qname));
    if prefix == "xml" || prefix == "xmlns" {
        return Ok(qname.to_string());
    }
    let uri = scopes.iter().rev().flat_map(|s| s.iter().rev()).find(|(p, _)| p == prefix).map(|(_, u)| u.as_str());
    Ok(match uri {
        Some(u) => match NAMESPACES.iter().find(|(_, nu)| *nu == u) {
            Some((p, _)) => format!("{p}:{local}"),
            None if prefix.is_empty() => local.to_string(),
            None if NAMESPACES.iter().any(|(known, _)| *known == prefix) => {
                let size = u.len().checked_add(local.len()).and_then(|n| n.checked_add(2)).ok_or(XmpError::TooComplex)?;
                *opaque_budget = opaque_budget.checked_sub(size).ok_or(XmpError::TooComplex)?;
                format!("{{{u}}}{local}")
            }
            None => qname.to_string(),
        },
        None => qname.to_string(),
    })
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let n = name.strip_prefix('#')?;
            let v = match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(v)?
        }
    })
}

/// Index of the `;` that ends a reference starting at `rest` (its `&`). The scan stops at the first byte that cannot
/// appear in a name or a numeric reference, so each run of name bytes is read once, not once per `&`.
fn entity_end(rest: &str) -> Option<usize> {
    let n = rest.bytes().skip(1).take_while(|b| b.is_ascii_alphanumeric() || *b == b'#').count();
    (rest.as_bytes().get(n + 1) == Some(&b';')).then_some(n + 1)
}

/// Unescape attribute values (predefined + numeric references; unknown references kept verbatim).
fn unescape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match entity_end(rest).and_then(|j| entity(&rest[1..j]).map(|c| (c, j))) {
            Some((c, j)) => {
                out.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn parse_tree(s: &str) -> Result<Node, XmpError> {
    let mut reader = quick_xml::Reader::from_str(s);
    reader.config_mut().check_end_names = false;
    let mut stack: Vec<Node> = vec![Node { name: "#root".into(), ..Default::default() }];
    let mut scopes: Vec<Vec<(String, String)>> = vec![vec![("xml".into(), "http://www.w3.org/XML/1998/namespace".into())]];
    let mut count = 0usize;
    let mut opaque_budget = MAX_OPAQUE_NAME_BYTES;
    loop {
        let ev = reader.read_event().map_err(|e| XmpError::Xml(e.to_string()))?;
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                count += 1;
                if count > MAX_NODES || stack.len() > MAX_DEPTH {
                    return Err(XmpError::TooComplex);
                }
                let mut scope = Vec::new();
                let mut raw_attrs = Vec::new();
                for a in e.attributes().with_checks(false).flatten() {
                    let k = String::from_utf8_lossy(a.key.as_ref()).into_owned();
                    let v = unescape_attr(&String::from_utf8_lossy(&a.value));
                    if k == "xmlns" {
                        scope.push((String::new(), v));
                    } else if let Some(p) = k.strip_prefix("xmlns:") {
                        scope.push((p.to_string(), v));
                    } else {
                        raw_attrs.push((k, v));
                    }
                }
                scopes.push(scope);
                check_scopes(&scopes)?;
                let name = canonical_name(&String::from_utf8_lossy(e.name().as_ref()), &scopes, &mut opaque_budget)?;
                let attrs = raw_attrs
                    .into_iter()
                    .map(|(k, v)| {
                        let name = if k.contains(':') { canonical_name(&k, &scopes, &mut opaque_budget)? } else { k };
                        Ok((name, v))
                    })
                    .collect::<Result<_, XmpError>>()?;
                let node = Node { name, attrs, ..Default::default() };
                if matches!(ev, Event::Empty(_)) {
                    scopes.pop();
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    }
                } else {
                    stack.push(node);
                }
            }
            Event::End(_) => {
                if stack.len() > 1 {
                    let n = stack.pop().expect("len > 1");
                    scopes.pop();
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(n);
                    }
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.decode().map_err(|e| XmpError::Xml(e.to_string()))?);
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Event::GeneralRef(r) => {
                let name = String::from_utf8_lossy(&r).into_owned();
                if let Some(top) = stack.last_mut() {
                    match entity(&name) {
                        Some(c) => top.text.push(c),
                        None => {
                            top.text.push('&');
                            top.text.push_str(&name);
                            top.text.push(';');
                        }
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    // close unterminated elements leniently
    while stack.len() > 1 {
        let n = stack.pop().expect("len > 1");
        stack.last_mut().expect("root").children.push(n);
    }
    Ok(stack.pop().expect("root"))
}

fn is_rdf_meta_attr(k: &str) -> bool {
    matches!(k, "rdf:about" | "rdf:ID" | "rdf:nodeID" | "xml:lang" | "rdf:parseType" | "rdf:resource" | "rdf:datatype") || k.starts_with("xmlns")
}

fn property_key(prefix: &str, name: &str, budget: &mut usize, flattened_budget: &usize, limited: &mut bool) -> Result<Option<String>, XmpError> {
    let size = prefix.len().checked_add(name.len()).ok_or(XmpError::TooComplex)?;
    *budget = budget.checked_sub(size).ok_or(XmpError::TooComplex)?;
    if size > *flattened_budget {
        *limited = true;
        return Ok(None);
    }
    Ok(Some(format!("{prefix}{name}")))
}

fn take_key_bytes(key: &str, budget: &mut usize, limited: &mut bool) -> bool {
    if key.len() > *budget {
        *limited = true;
        return false;
    }
    *budget -= key.len();
    true
}

fn collect_description(
    d: &Node,
    prefix: &str,
    props: &mut BTreeMap<String, Vec<String>>,
    key_budget: &mut usize,
    flattened_budget: &mut usize,
    limited: &mut bool,
) -> Result<(), XmpError> {
    for (k, v) in &d.attrs {
        if !is_rdf_meta_attr(k)
            && let Some(key) = property_key(prefix, k, key_budget, flattened_budget, limited)?
            && take_key_bytes(&key, flattened_budget, limited)
        {
            props.entry(key).or_default().push(v.clone());
        }
    }
    for c in &d.children {
        collect_property(c, prefix, props, key_budget, flattened_budget, limited)?;
    }
    Ok(())
}

fn collect_property(
    p: &Node,
    prefix: &str,
    props: &mut BTreeMap<String, Vec<String>>,
    key_budget: &mut usize,
    flattened_budget: &mut usize,
    limited: &mut bool,
) -> Result<(), XmpError> {
    let Some(key) = property_key(prefix, &p.name, key_budget, flattened_budget, limited)? else { return Ok(()) };
    if let Some(arr) = p.children.iter().find(|c| matches!(c.name.as_str(), "rdf:Seq" | "rdf:Bag" | "rdf:Alt")) {
        let mut items: Vec<(bool, String)> = arr
            .children
            .iter()
            .filter(|li| li.name == "rdf:li")
            .map(|li| {
                (li.attr("xml:lang") == Some("x-default"), li.attr("rdf:resource").map(str::to_string).unwrap_or_else(|| li.text.trim().to_string()))
            })
            .collect();
        if arr.name == "rdf:Alt" {
            items.sort_by_key(|(default, _)| !*default);
        }
        if take_key_bytes(&key, flattened_budget, limited) {
            props.entry(key).or_default().extend(items.into_iter().map(|(_, v)| v));
        }
        return Ok(());
    }
    let struct_prefix = format!("{key}/");
    if p.attr("rdf:parseType") == Some("Resource") {
        for c in &p.children {
            collect_property(c, &struct_prefix, props, key_budget, flattened_budget, limited)?;
        }
        return Ok(());
    }
    if let Some(d) = p.children.iter().find(|c| c.name == "rdf:Description") {
        collect_description(d, &struct_prefix, props, key_budget, flattened_budget, limited)?;
        return Ok(());
    }
    let field_attrs: Vec<&(String, String)> = p.attrs.iter().filter(|(k, _)| !is_rdf_meta_attr(k)).collect();
    if !field_attrs.is_empty() && p.children.is_empty() && p.text.trim().is_empty() {
        for (k, v) in field_attrs {
            if let Some(full) = property_key(&struct_prefix, k, key_budget, flattened_budget, limited)?
                && take_key_bytes(&full, flattened_budget, limited)
            {
                props.entry(full).or_default().push(v.clone());
            }
        }
        return Ok(());
    }
    let v = p.attr("rdf:resource").map(str::to_string).unwrap_or_else(|| p.text.trim().to_string());
    if take_key_bytes(&key, flattened_budget, limited) {
        props.entry(key).or_default().push(v);
    }
    Ok(())
}

fn find_descriptions<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    if n.name == "rdf:Description" {
        out.push(n);
        return;
    }
    for c in &n.children {
        find_descriptions(c, out);
    }
}

fn has_value(n: &Node) -> bool {
    !n.text.trim().is_empty()
        || n.attrs.iter().any(|(k, v)| (k == "rdf:resource" || !is_rdf_meta_attr(k)) && !v.trim().is_empty())
        || n.children.iter().any(has_value)
}

/// Whether any node in the packet, however it is nested, fills an [`OTHER_LOCATION_PROPERTIES`] name.
fn names_other_location(n: &Node) -> bool {
    (listed(OTHER_LOCATION_PROPERTIES, &n.name) && has_value(n))
        || n.attrs.iter().any(|(k, v)| listed(OTHER_LOCATION_PROPERTIES, k) && !v.trim().is_empty())
        || n.children.iter().any(names_other_location)
}

/// XMP GPS coordinate `DDD,MM,SSk` or `DDD,MM.mmk` (k = N/S/E/W) → signed degrees.
fn parse_gps_coord(s: &str) -> Option<f64> {
    let s = s.trim();
    let dir = s.chars().last()?;
    let body = &s[..s.len() - dir.len_utf8()];
    let parts: Vec<f64> = body.split(',').map(|p| p.trim().parse::<f64>().ok()).collect::<Option<_>>()?;
    let v = match parts.as_slice() {
        [d] => *d,
        [d, m] => d + m / 60.0,
        [d, m, sec] => d + m / 60.0 + sec / 3600.0,
        _ => return None,
    };
    let v = match dir.to_ascii_uppercase() {
        'N' | 'E' => v,
        'S' | 'W' => -v,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

/// `mwg-rs:Regions` → every region in its `RegionList`, converted to the full-image normalized frame.
/// Malformed or out-of-range entries are skipped rather than rejecting the whole list: one bad region
/// (from Lightroom, digiKam, Picasa, or a hand-edited file) shouldn't hide the rest.
fn parse_regions(regions: &XmpValue) -> Vec<Region> {
    // `AppliedToDimensions` documents the pixel size regions were authored against. Here it's only consulted
    // for the rare region whose own Area is in pixel units instead of MWG's normalized default below.
    let px_dims = applied_to(regions);
    let Some(list) = regions.field("mwg-rs:RegionList") else { return Vec::new() };
    list.items().iter().filter_map(|item| parse_one_region(item, px_dims)).collect()
}

/// `mwg-rs:AppliedToDimensions` of a `mwg-rs:Regions` struct: (width, height) in pixels, both positive.
fn applied_to(regions: &XmpValue) -> Option<(f64, f64)> {
    regions.field("mwg-rs:AppliedToDimensions").and_then(|d| {
        let w = d.field("stDim:w").and_then(XmpValue::text).and_then(parse_number)?;
        let h = d.field("stDim:h").and_then(XmpValue::text).and_then(parse_number)?;
        (w > 0.0 && h > 0.0).then_some((w, h))
    })
}

fn parse_one_region(item: &XmpValue, px_dims: Option<(f64, f64)>) -> Option<Region> {
    let area = item.field("mwg-rs:Area")?;
    let num_attr = |k: &str| area.field(k).and_then(XmpValue::text).and_then(parse_number);
    // stArea:x/y are the region's CENTER, not its top-left corner (MWG Region Guidelines §Area).
    let (cx, cy, w, h) = (num_attr("stArea:x")?, num_attr("stArea:y")?, num_attr("stArea:w")?, num_attr("stArea:h")?);
    let finite_and_sane = [cx, cy, w, h].iter().all(|v| v.is_finite() && v.abs() <= 1.0e6);
    if !finite_and_sane || w <= 0.0 || h <= 0.0 {
        return None;
    }
    // `stArea:unit` is "normalized" (a fraction of AppliedToDimensions) in every writer we know of, and
    // that needs no cross-referencing at all. Only a region that explicitly says "pixel" gets divided
    // down, and only if AppliedToDimensions is there to divide by; otherwise it's dropped rather than
    // stored as a nonsense fraction.
    let is_pixels = area.field("stArea:unit").and_then(XmpValue::text).is_some_and(|u| u.eq_ignore_ascii_case("pixel"));
    let (cx, cy, w, h) = match (is_pixels, px_dims) {
        (false, _) => (cx, cy, w, h),
        (true, Some((dw, dh))) => (cx / dw, cy / dh, w / dw, h / dh),
        (true, None) => return None,
    };
    // Lightroom Classic stores the box of a photo with Exif orientation 3 / 6 / 8 in the sensor's own
    // frame and writes the orientation as the region's `mwg-rs:Rotation` (π for 3, −π/2 for 6, +π/2 for
    // 8; 0 for 1) while `AppliedToDimensions` names the upright size. Turn it into the upright frame.
    // MWG has no way to say "mirrored", so orientations 2/4/5/7 can't be told apart from their unmirrored
    // twins here; boxes on mirrored photos are taken as written.
    let rotation = item.field("mwg-rs:Rotation").and_then(XmpValue::text).and_then(parse_number).filter(|r| r.is_finite());
    let (quarter, half) = (std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    let (cx, cy, w, h) = match rotation {
        Some(r) if (r + quarter).abs() < 0.05 => (1.0 - cy, cx, h, w),
        Some(r) if (r - quarter).abs() < 0.05 => (cy, 1.0 - cx, h, w),
        Some(r) if (r.abs() - half).abs() < 0.05 => (1.0 - cx, 1.0 - cy, w, h),
        _ => (cx, cy, w, h),
    };
    // Keep only the part of the box inside the photo: a region hanging off an edge (common for faces
    // cut by the frame) is clipped, and one entirely outside it (hostile or stale) is dropped, so every
    // stored rect is within 0..1 and non-empty.
    let rect = Rect::from_center(Point::new(cx, cy), w, h).intersect(&Rect::UNIT);
    if rect.is_empty() {
        return None;
    }
    let name = item.field("mwg-rs:Name").and_then(XmpValue::text).map(str::to_string).filter(|s| !s.is_empty());
    let description = item.field("mwg-rs:Description").and_then(XmpValue::text).map(str::to_string).filter(|s| !s.is_empty());
    let kind = match item.field("mwg-rs:Type").and_then(XmpValue::text).unwrap_or("") {
        t if t.eq_ignore_ascii_case("face") => RegionKind::Face,
        t if t.eq_ignore_ascii_case("pet") => RegionKind::Pet,
        t if t.eq_ignore_ascii_case("focus") => RegionKind::Focus,
        t if t.eq_ignore_ascii_case("barcode") => RegionKind::BarCode,
        t => RegionKind::Other(t.to_string()),
    };
    Some(Region { rect, kind, name, description, auto: false })
}

fn fmt_gps_coord(v: f64, pos: char, neg: char) -> String {
    let a = v.abs();
    let d = a.trunc();
    let m = (a - d) * 60.0;
    format!("{},{:.6}{}", d as i64, m, if v < 0.0 { neg } else { pos })
}

/// Parse an XMP packet (with or without the `<?xpacket?>` wrapper / `x:xmpmeta` element). Properties past the
/// flattened-key budget are omitted ([`XmpData::property_keys_truncated`]), so this is only for develop presets,
/// listings and validation; anything that reaches a catalog, sidecar, image file or export uses [`parse_whole_xmp`].
pub fn parse_xmp(s: &str) -> Result<XmpData, XmpError> {
    parse_xmp_within(s, MAX_FLATTENED_PROPERTY_KEY_BYTES)
}

/// [`parse_xmp`] up to the hard stop alone, for reads that can reach a catalog, sidecar, save or export: the budget
/// would turn into lost properties, or a location a privacy check never sees.
pub fn parse_whole_xmp(s: &str) -> Result<XmpData, XmpError> {
    parse_xmp_within(s, MAX_PROPERTY_KEY_BYTES)
}

/// The GUID a main packet's `xmpNote:HasExtendedXMP` names, if any. Only the XMP Note namespace counts (a
/// foreign `HasExtendedXMP` is not a link). A link that occurs more than once or is not 32 hexadecimal digits is
/// an error, given as the reason the extension is left unread.
pub(crate) fn extended_xmp_reference(data: &XmpData) -> Result<Option<String>, &'static str> {
    let Some(values) = data.properties.get("xmpNote:HasExtendedXMP") else { return Ok(None) };
    let [value] = values.as_slice() else { return Err("a repeated Extended XMP link") };
    if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("an Extended XMP link that isn't 32 hexadecimal digits");
    }
    Ok(Some(value.clone()))
}

fn parse_xmp_within(s: &str, flattened_key_bytes: usize) -> Result<XmpData, XmpError> {
    let s = s.trim_start_matches('\u{feff}');
    let tree = parse_tree(s)?;
    let mut descs = Vec::new();
    find_descriptions(&tree, &mut descs);
    let mut props = BTreeMap::new();
    let mut key_budget = MAX_PROPERTY_KEY_BYTES;
    let mut flattened_budget = flattened_key_bytes;
    let mut property_keys_truncated = false;
    let mut values = BTreeMap::new();
    for d in descs {
        collect_description(d, "", &mut props, &mut key_budget, &mut flattened_budget, &mut property_keys_truncated)?;
        if let XmpValue::Struct(m) = node_struct(d) {
            values.extend(m);
        }
    }
    let first = |k: &str| props.get(k).and_then(|v| v.first()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let num = |k: &str| first(k).and_then(|s| parse_number(&s));
    let mut m = Metadata {
        make: first("tiff:Make"),
        model: first("tiff:Model"),
        serial_number: first("exifEX:BodySerialNumber").or_else(|| first("aux:SerialNumber")),
        software: first("xmp:CreatorTool"),
        lens_corrections_baked: first("lc:lensCorrectionsBaked").is_some_and(|v| v == "true"),
        chromatic_aberration_baked: first("lc:chromaticAberrationBaked").is_some_and(|v| v == "true"),
        lens_make: first("exifEX:LensMake"),
        lens_model: first("exifEX:LensModel").or_else(|| first("aux:Lens")),
        lens_serial_number: first("exifEX:LensSerialNumber").or_else(|| first("aux:LensSerialNumber")),
        exposure_time: num("exif:ExposureTime").filter(|v| *v > 0.0),
        f_number: num("exif:FNumber").filter(|v| *v > 0.0),
        focal_length: num("exif:FocalLength").filter(|v| *v > 0.0),
        focal_length_35mm: num("exif:FocalLengthIn35mmFilm").filter(|v| *v > 0.0),
        exposure_bias: num("exif:ExposureBiasValue"),
        exposure_program: num("exif:ExposureProgram").map(|v| v as u16),
        metering_mode: num("exif:MeteringMode").map(|v| v as u16),
        white_balance: num("exif:WhiteBalance").map(|v| v as u16),
        orientation: num("tiff:Orientation").map(|v| v as u16).filter(|v| (1..=8).contains(v)).map(Orientation::from_exif),
        width: num("tiff:ImageWidth").or_else(|| num("exif:PixelXDimension")).map(|v| v as u32),
        height: num("tiff:ImageLength").or_else(|| num("exif:PixelYDimension")).map(|v| v as u32),
        title: first("dc:title"),
        caption: first("dc:description"),
        author_title: first("photoshop:AuthorsPosition"),
        alt_text: first("Iptc4xmpCore:AltTextAccessibility"),
        extended_description: first("Iptc4xmpCore:ExtDescrAccessibility"),
        sublocation: first("Iptc4xmpCore:Location"),
        city: first("photoshop:City"),
        state: first("photoshop:State"),
        country: first("photoshop:Country"),
        copyright: first("dc:rights"),
        copyright_marked: first("xmpRights:Marked").and_then(|s| match s.to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }),
        usage_terms: first("xmpRights:UsageTerms"),
        copyright_url: first("xmpRights:WebStatement"),
        rating: num("xmp:Rating").map(|v| v.round().clamp(-1.0, 5.0) as i8),
        label: first("xmp:Label"),
        ..Default::default()
    };
    m.iso = [num("exif:ISOSpeedRatings"), num("exifEX:PhotographicSensitivity")].into_iter().flatten().find(|v| *v > 0.0).map(|v| v as u32);
    if let Some(spec) = props.get("exifEX:LensSpecification").filter(|v| v.len() == 4) {
        let v: Vec<f64> = spec.iter().filter_map(|s| parse_number(s)).collect();
        if v.len() == 4 {
            m.lens_spec = Some([v[0], v[1], v[2], v[3]]);
        }
    }
    if let Some(creators) = props.get("dc:creator").filter(|c| !c.is_empty()) {
        m.artist = Some(creators.join("; "));
        if creators.len() > 1 {
            m.creators = creators.clone();
        }
    }
    m.keywords = props.get("dc:subject").cloned().unwrap_or_default().into_iter().filter(|k| !k.is_empty()).collect();
    m.hierarchical_keywords = props.get("lr:hierarchicalSubject").cloned().unwrap_or_default().into_iter().filter(|k| !k.is_empty()).collect();
    m.capture_time =
        ["exif:DateTimeOriginal", "photoshop:DateCreated", "xmp:CreateDate"].iter().find_map(|k| first(k).and_then(|s| DateTime::parse_iso(&s)));
    if let Some(fired) = first("exif:Flash/exif:Fired") {
        let b = |k: &str| first(k).is_some_and(|s| s.eq_ignore_ascii_case("true"));
        let n = |k: &str| num(k).unwrap_or(0.0) as u16;
        let fired = fired.eq_ignore_ascii_case("true");
        let raw = fired as u16
            | (n("exif:Flash/exif:Return") & 3) << 1
            | (n("exif:Flash/exif:Mode") & 3) << 3
            | (b("exif:Flash/exif:Function") as u16) << 5
            | (b("exif:Flash/exif:RedEyeMode") as u16) << 6;
        m.flash = Some(Flash { fired, raw });
    }
    if let (Some(lat), Some(lon)) =
        (first("exif:GPSLatitude").and_then(|s| parse_gps_coord(&s)), first("exif:GPSLongitude").and_then(|s| parse_gps_coord(&s)))
    {
        let altitude = num("exif:GPSAltitude").map(|a| if first("exif:GPSAltitudeRef").as_deref() == Some("1") { -a } else { a });
        m.gps = Some(Gps { latitude: lat, longitude: lon, altitude });
    }
    m.other_location = m.gps.is_none() && names_other_location(&tree);
    m.dji = crate::DjiMetadata::from_properties(&props);
    m.regions = values.get("mwg-rs:Regions").map(parse_regions).unwrap_or_default();
    let lc_settings = props.get("lc:settings").and_then(|v| v.first()).cloned();
    Ok(XmpData { metadata: m, lc_settings, properties: props, values, property_keys_truncated })
}

fn frac(v: f64) -> String {
    if v > 0.0 && v < 1.0 {
        let inv = 1.0 / v;
        if (inv - inv.round()).abs() < 1e-6 {
            return format!("1/{}", inv.round() as u64);
        }
    }
    let (n, d) = lightcraft_tiff::writer::rational(v);
    format!("{n}/{d}")
}

fn sfrac(v: f64) -> String {
    let (n, d) = lightcraft_tiff::writer::srational(v);
    format!("{n}/{d}")
}

/// Serialise the interchange subset of `meta` (plus `lc_settings`, an opaque JSON string, in `lc:settings`)
/// as a complete XMP packet.
pub fn write_xmp(meta: &Metadata, lc_settings: Option<&str>) -> String {
    let lc: Vec<(&str, &str)> = lc_settings.map(|s| ("settings", s)).into_iter().collect();
    write_xmp_lc(meta, &lc)
}

/// Like [`write_xmp`], with any number of simple `lc:<name>` properties (e.g. `settings`, `flag`).
pub fn write_xmp_lc(meta: &Metadata, lc: &[(&str, &str)]) -> String {
    let mut simple: Vec<(&str, String)> = Vec::new();
    let mut push = |k: &'static str, v: Option<String>| {
        if let Some(v) = v {
            simple.push((k, v));
        }
    };
    push("tiff:Make", meta.make.clone());
    push("tiff:Model", meta.model.clone());
    push("tiff:Orientation", meta.orientation.map(|o| o.to_exif().to_string()));
    push("tiff:ImageWidth", meta.width.map(|v| v.to_string()));
    push("tiff:ImageLength", meta.height.map(|v| v.to_string()));
    push("xmp:CreatorTool", meta.software.clone());
    push("lc:lensCorrectionsBaked", meta.lens_corrections_baked.then(|| "true".into()));
    push("lc:chromaticAberrationBaked", meta.chromatic_aberration_baked.then(|| "true".into()));
    push("xmp:Rating", meta.rating.map(|v| v.to_string()));
    push("xmp:Label", meta.label.clone());
    push("exif:DateTimeOriginal", meta.capture_time.map(|d| d.to_iso()));
    push("photoshop:DateCreated", meta.capture_time.map(|d| d.to_iso()));
    push("exif:ExposureTime", meta.exposure_time.map(frac));
    push("exif:FNumber", meta.f_number.map(frac));
    push("exif:FocalLength", meta.focal_length.map(frac));
    push("exif:FocalLengthIn35mmFilm", meta.focal_length_35mm.map(|v| format!("{}", v.round() as i64)));
    push("exif:ExposureBiasValue", meta.exposure_bias.map(sfrac));
    push("exif:ExposureProgram", meta.exposure_program.map(|v| v.to_string()));
    push("exif:MeteringMode", meta.metering_mode.map(|v| v.to_string()));
    push("exif:WhiteBalance", meta.white_balance.map(|v| v.to_string()));
    push("exifEX:BodySerialNumber", meta.serial_number.clone());
    push("exifEX:LensMake", meta.lens_make.clone());
    push("exifEX:LensModel", meta.lens_model.clone());
    push("exifEX:LensSerialNumber", meta.lens_serial_number.clone());
    push("Iptc4xmpCore:Location", meta.sublocation.clone());
    push("photoshop:AuthorsPosition", meta.author_title.clone());
    push("photoshop:City", meta.city.clone());
    push("photoshop:State", meta.state.clone());
    push("photoshop:Country", meta.country.clone());
    push("xmpRights:Marked", meta.copyright_marked.map(|m| if m { "True" } else { "False" }.to_string()));
    push("xmpRights:WebStatement", meta.copyright_url.clone());
    if let Some(g) = meta.gps {
        push("exif:GPSLatitude", Some(fmt_gps_coord(g.latitude, 'N', 'S')));
        push("exif:GPSLongitude", Some(fmt_gps_coord(g.longitude, 'E', 'W')));
        if let Some(a) = g.altitude {
            push("exif:GPSAltitude", Some(frac(a.abs())));
            push("exif:GPSAltitudeRef", Some(if a < 0.0 { "1" } else { "0" }.into()));
        }
    }

    let mut x = String::new();
    x.push_str("<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n");
    x.push_str("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Local Image\">\n");
    x.push_str(" <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n");
    x.push_str("  <rdf:Description rdf:about=\"\"");
    for (p, u) in NAMESPACES.iter().skip(2).filter(|(p, _)| !matches!(*p, "crs" | "Iptc4xmpExt" | "xmpNote")) {
        x.push_str(&format!("\n    xmlns:{p}=\"{u}\""));
    }
    x.push_str(">\n");
    for (k, v) in &simple {
        x.push_str(&format!("   <{k}>{}</{k}>\n", escape(v.as_str())));
    }
    if let Some(dji) = &meta.dji {
        for (k, v) in dji.interchange_properties() {
            x.push_str(&format!("   <drone-dji:{k}>{}</drone-dji:{k}>\n", escape(v.as_str())));
        }
    }
    for (k, v) in lc {
        if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            // element content: quotes needn't be escaped, which keeps the JSON readable
            x.push_str(&format!("   <lc:{k}>{}</lc:{k}>\n", partial_escape(*v)));
        }
    }
    let array = |x: &mut String, k: &str, kind: &str, items: &[String], lang: bool| {
        if items.is_empty() {
            return;
        }
        x.push_str(&format!("   <{k}>\n    <rdf:{kind}>\n"));
        for it in items {
            if lang {
                x.push_str(&format!("     <rdf:li xml:lang=\"x-default\">{}</rdf:li>\n", escape(it.as_str())));
            } else {
                x.push_str(&format!("     <rdf:li>{}</rdf:li>\n", escape(it.as_str())));
            }
        }
        x.push_str(&format!("    </rdf:{kind}>\n   </{k}>\n"));
    };
    let one = |v: &Option<String>| v.iter().cloned().collect::<Vec<_>>();
    array(&mut x, "dc:title", "Alt", &one(&meta.title), true);
    array(&mut x, "dc:description", "Alt", &one(&meta.caption), true);
    array(&mut x, "Iptc4xmpCore:AltTextAccessibility", "Alt", &one(&meta.alt_text), true);
    array(&mut x, "Iptc4xmpCore:ExtDescrAccessibility", "Alt", &one(&meta.extended_description), true);
    array(&mut x, "dc:rights", "Alt", &one(&meta.copyright), true);
    array(&mut x, "xmpRights:UsageTerms", "Alt", &one(&meta.usage_terms), true);
    let creators = if meta.creators.len() > 1 && meta.artist.as_deref() == Some(meta.creators.join("; ").as_str()) {
        meta.creators.clone()
    } else {
        one(&meta.artist)
    };
    array(&mut x, "dc:creator", "Seq", &creators, false);
    array(&mut x, "dc:subject", "Bag", &meta.keywords, false);
    array(&mut x, "lr:hierarchicalSubject", "Bag", &meta.hierarchical_keywords, false);
    array(&mut x, "exif:ISOSpeedRatings", "Seq", &meta.iso.map(|v| vec![v.to_string()]).unwrap_or_default(), false);
    if let Some(s) = meta.lens_spec {
        array(&mut x, "exifEX:LensSpecification", "Seq", &s.iter().map(|&v| frac(v)).collect::<Vec<_>>(), false);
    }
    if let Some(f) = meta.flash {
        let r = f.raw;
        let tf = |b: bool| if b { "True" } else { "False" };
        x.push_str(&format!(
            "   <exif:Flash rdf:parseType=\"Resource\">\n    <exif:Fired>{}</exif:Fired>\n    <exif:Return>{}</exif:Return>\n    <exif:Mode>{}</exif:Mode>\n    <exif:Function>{}</exif:Function>\n    <exif:RedEyeMode>{}</exif:RedEyeMode>\n   </exif:Flash>\n",
            tf(f.fired),
            (r >> 1) & 3,
            (r >> 3) & 3,
            tf(r & 0x20 != 0),
            tf(r & 0x40 != 0)
        ));
    }
    x.push_str("  </rdf:Description>\n </rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>");
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creator_sequences_survive_unrelated_metadata_edits_without_splitting_names() {
        for (items, expected) in [
            ("<r:li>Ann</r:li><r:li>Bob</r:li>", vec!["Ann", "Bob"]),
            ("<r:li>Ann; Bob</r:li>", vec!["Ann; Bob"]),
            ("<r:li>Studio; Team</r:li><r:li>Ann &amp; Bob</r:li>", vec!["Studio; Team", "Ann & Bob"]),
        ] {
            let packet = format!(
                "<r:RDF xmlns:r='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><r:Description xmlns:d='http://purl.org/dc/elements/1.1/'><d:creator><r:Seq>{items}</r:Seq></d:creator></r:Description></r:RDF>"
            );
            let mut metadata = parse_xmp(&packet).unwrap().metadata;
            assert_eq!(metadata.artist.as_deref(), Some(expected.join("; ").as_str()));
            metadata.rating = Some(4);
            let saved = parse_xmp(&write_xmp(&metadata, None)).unwrap();
            assert_eq!(saved.properties["dc:creator"], expected);
            // Setting the scalar intentionally means one literal author, even when
            // its text happens to equal the old multi-author display.
            metadata.set_artist(Some("Ann; Bob".into()));
            assert!(metadata.creators.is_empty());
            assert_eq!(parse_xmp(&write_xmp(&metadata, None)).unwrap().properties["dc:creator"], vec!["Ann; Bob"]);
            metadata.set_artist(None);
            assert!(!parse_xmp(&write_xmp(&metadata, None)).unwrap().properties.contains_key("dc:creator"));
        }
    }

    #[test]
    fn creator_snapshot_merges_and_legacy_metadata_deserialization_stay_coherent() {
        let multi = Metadata { artist: Some("A; B".into()), creators: vec!["A".into(), "B".into()], ..Default::default() };
        let mut filled = Metadata::default();
        filled.fill_missing(&multi);
        assert_eq!(filled.creators, multi.creators);
        let single = Metadata { artist: Some("A; B".into()), ..Default::default() };
        filled.overlay_user_fields(&single);
        assert!(filled.creators.is_empty());
        assert_eq!(parse_xmp(&write_xmp(&filled, None)).unwrap().properties["dc:creator"], vec!["A; B"]);
        filled.overlay_user_fields(&multi);
        assert_eq!(filled.creators, multi.creators);
        let mut legacy = serde_json::to_value(&multi).unwrap();
        legacy.as_object_mut().unwrap().remove("creators");
        let old: Metadata = serde_json::from_value(legacy).unwrap();
        assert!(old.creators.is_empty());
        assert_eq!(parse_xmp(&write_xmp(&old, None)).unwrap().properties["dc:creator"], vec!["A; B"]);
    }

    fn full() -> Metadata {
        Metadata {
            // write_xmp doesn't emit regions yet (read-only interchange), so the
            // roundtrip fixture must leave this empty or `roundtrip_all_fields` can't round-trip it.
            regions: Vec::new(),
            lens_corrections_baked: true,
            chromatic_aberration_baked: true,
            sony: None,
            dji: None,
            make: Some("Maker & Sons".into()),
            model: Some("X <1>".into()),
            serial_number: Some("SN1".into()),
            software: Some("Local Image".into()),
            lens_make: Some("L".into()),
            lens_model: Some("24-70mm".into()),
            lens_serial_number: Some("LS".into()),
            lens_spec: Some([24.0, 70.0, 2.8, 2.8]),
            capture_time: DateTime::parse_iso("2022-05-06T07:08:09.123-04:00"),
            exposure_time: Some(1.0 / 125.0),
            f_number: Some(5.6),
            iso: Some(800),
            focal_length: Some(35.0),
            focal_length_35mm: Some(52.0),
            flash: Some(Flash { fired: true, raw: 0x59 }),
            exposure_bias: Some(-1.0 / 3.0),
            exposure_program: Some(2),
            metering_mode: Some(3),
            white_balance: Some(1),
            orientation: Some(Orientation::Rotate270),
            gps: Some(Gps { latitude: 48.858222, longitude: -2.2945, altitude: Some(-3.5) }),
            other_location: false,
            width: Some(8000),
            height: Some(6000),
            artist: Some("Ann \"Photo\" Lee".into()),
            creators: Vec::new(),
            author_title: None,
            copyright: Some("© 2022".into()),
            copyright_marked: Some(true),
            usage_terms: Some("Editorial use only; no <resale>".into()),
            copyright_url: Some("https://example.com/licence?a=1&b=2".into()),
            title: Some("Tïtle".into()),
            caption: Some("Line one\nline two".into()),
            alt_text: Some("A tree by the sea".into()),
            extended_description: Some("Long <description>".into()),
            sublocation: Some("Champ de Mars".into()),
            city: Some("Paris".into()),
            state: Some("Île-de-France".into()),
            country: Some("France".into()),
            keywords: vec!["tree".into(), "sky & sea".into()],
            hierarchical_keywords: vec!["Places|France|Paris".into()],
            rating: Some(-1),
            label: Some("Green".into()),
        }
    }

    #[test]
    fn roundtrip_all_fields() {
        let m = full();
        let json = r#"{"version":1,"exposure":0.5,"note":"<&>"}"#;
        let x = write_xmp(&m, Some(json));
        let d = parse_xmp(&x).unwrap();
        assert_eq!(d.lc_settings.as_deref(), Some(json));
        let mut got = d.metadata.clone();
        // floats go through rationals
        assert!((got.exposure_bias.unwrap() + 1.0 / 3.0).abs() < 1e-5);
        got.exposure_bias = m.exposure_bias;
        let g = got.gps.unwrap();
        assert!((g.latitude - 48.858222).abs() < 1e-6 && (g.longitude + 2.2945).abs() < 1e-6, "{g:?}");
        got.gps = m.gps;
        assert_eq!(got, m);
    }

    #[test]
    fn empty_metadata_roundtrip() {
        let x = write_xmp(&Metadata::default(), None);
        let d = parse_xmp(&x).unwrap();
        assert_eq!(d.metadata, Metadata::default());
        assert_eq!(d.lc_settings, None);
    }

    #[test]
    fn attribute_form_foreign_prefixes_and_structs() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about="" xmlns:a="http://ns.adobe.com/xap/1.0/" xmlns:d="http://purl.org/dc/elements/1.1/"
               xmlns:e="http://ns.adobe.com/exif/1.0/" a:Rating="4" a:Label="Blue" e:FNumber="40/10" e:GPSLatitude="10,30N" e:GPSLongitude="20,15,36W">
              <d:title><rdf:Alt><rdf:li xml:lang="de">Titel</rdf:li><rdf:li xml:lang="x-default">Title &amp; more &#233;</rdf:li></rdf:Alt></d:title>
              <e:Flash><rdf:Description e:Fired="False" e:Mode="2"/></e:Flash>
              <d:subject><rdf:Bag><rdf:li>k1</rdf:li><rdf:li>k2</rdf:li></rdf:Bag></d:subject>
            </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let d = parse_xmp(x).unwrap();
        let m = d.metadata;
        assert_eq!(m.rating, Some(4));
        assert_eq!(m.label.as_deref(), Some("Blue"));
        assert_eq!(m.f_number, Some(4.0));
        assert_eq!(m.title.as_deref(), Some("Title & more é"));
        assert_eq!(m.keywords, vec!["k1".to_string(), "k2".to_string()]);
        assert_eq!(m.flash, Some(Flash { fired: false, raw: 0x10 }));
        let g = m.gps.unwrap();
        assert!((g.latitude - 10.5).abs() < 1e-9);
        assert!((g.longitude + 20.26).abs() < 1e-9);
        assert_eq!(d.properties["dc:title"], vec!["Title & more é".to_string(), "Titel".to_string()]);
    }

    /// Copyright status, usage terms and info URL (XMP Rights Management schema): written as
    /// `xmpRights:Marked` (Boolean), `xmpRights:UsageTerms` (Lang Alt) and `xmpRights:WebStatement` (URI).
    #[test]
    fn rights_management_fields() {
        let m = Metadata { copyright_marked: Some(false), usage_terms: Some("CC0".into()), ..Default::default() };
        let x = write_xmp(&m, None);
        assert!(x.contains("<xmpRights:Marked>False</xmpRights:Marked>"), "{x}");
        assert!(x.contains("<xmpRights:UsageTerms>\n    <rdf:Alt>\n     <rdf:li xml:lang=\"x-default\">CC0</rdf:li>"), "{x}");
        assert!(!x.contains("WebStatement"), "unset fields are left out");
        assert_eq!(parse_xmp(&x).unwrap().metadata, m);
        // attribute form, other prefixes; anything but True / False is "unknown"
        let read = |marked: &str| {
            let x = format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
                <rdf:Description rdf:about="" xmlns:r="http://ns.adobe.com/xap/1.0/rights/" r:Marked="{marked}" r:WebStatement="https://example.org/c"/>
                </rdf:RDF></x:xmpmeta>"#
            );
            parse_xmp(&x).unwrap().metadata
        };
        assert_eq!(read("True").copyright_marked, Some(true));
        assert_eq!(read("false").copyright_marked, Some(false));
        assert_eq!(read("").copyright_marked, None);
        assert_eq!(read("maybe").copyright_marked, None);
        assert_eq!(read("True").copyright_url.as_deref(), Some("https://example.org/c"));
    }

    /// A zero or negative `exif:ISOSpeedRatings` is "no ISO" (as in the EXIF reader), not `Some(0)`, and
    /// must not hide a valid `exifEX:PhotographicSensitivity`.
    #[test]
    fn non_positive_iso_is_ignored() {
        let read = |attrs: &str| {
            let x = format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
                <rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:exifEX="http://cipa.jp/exif/1.0/" {attrs}/>
                </rdf:RDF></x:xmpmeta>"#
            );
            parse_xmp(&x).unwrap().metadata.iso
        };
        assert_eq!(read(r#"exif:ISOSpeedRatings="0" exifEX:PhotographicSensitivity="400""#), Some(400));
        assert_eq!(read(r#"exif:ISOSpeedRatings="-100""#), None);
        assert_eq!(read(r#"exif:ISOSpeedRatings="0""#), None);
        assert_eq!(read(r#"exif:ISOSpeedRatings="200""#), Some(200));
    }

    #[test]
    fn malformed_inputs() {
        assert!(parse_xmp("<a><b></a>").is_ok() || parse_xmp("<a><b></a>").is_err());
        assert_eq!(parse_xmp("").unwrap().metadata, Metadata::default());
        assert_eq!(parse_xmp("not xml at all").unwrap().metadata, Metadata::default());
        let deep = "<a>".repeat(1000);
        assert_eq!(parse_xmp(&deep), Err(XmpError::TooComplex));
        let x = write_xmp(&full(), Some("{}"));
        for n in (0..x.len()).step_by(7) {
            if x.is_char_boundary(n) {
                let _ = parse_xmp(&x[..n]);
            }
        }
    }

    #[test]
    fn lc_extras_and_crs_prefix() {
        let x = write_xmp_lc(&Metadata::default(), &[("settings", "{\"a\":1}"), ("flag", "pick"), ("bad name", "x")]);
        assert!(!x.contains("xmlns:crs"), "we never write crs:");
        let d = parse_xmp(&x).unwrap();
        assert_eq!(d.lc_settings.as_deref(), Some("{\"a\":1}"));
        assert_eq!(d.properties["lc:flag"], vec!["pick".to_string()]);
        assert!(!x.contains("bad name"));
        let foreign = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
            xmlns:cr="http://ns.adobe.com/camera-raw-settings/1.0/" cr:Exposure2012="+0.5"/>"#;
        assert_eq!(parse_xmp(foreign).unwrap().properties["crs:Exposure2012"], vec!["+0.5".to_string()]);
    }

    #[test]
    fn gps_coords() {
        assert_eq!(parse_gps_coord("45,30N"), Some(45.5));
        assert_eq!(parse_gps_coord("45,30,36S"), Some(-45.51));
        assert_eq!(parse_gps_coord("45X"), None);
        assert_eq!(parse_gps_coord(""), None);
        assert_eq!(parse_gps_coord("é"), None);
        assert_eq!(fmt_gps_coord(-45.51, 'N', 'S'), "45,30.600000S");
    }

    /// MWG Region Guidelines v2.0, element form (`rdf:parseType="Resource"`, self-closing `Area`) — how
    /// Lightroom typically writes it. One named face, one untyped/unnamed region (still usable), one
    /// region with a description. `AppliedToDimensions` is present but irrelevant: normalized areas
    /// (the default, and the only unit real files use) don't need it.
    #[test]
    fn mwg_regions_element_form() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about=""
                xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
                xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#"
                xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
              <mwg-rs:Regions rdf:parseType="Resource">
                <mwg-rs:AppliedToDimensions rdf:parseType="Resource" stDim:w="4000" stDim:h="3000" stDim:unit="pixel"/>
                <mwg-rs:RegionList>
                  <rdf:Bag>
                    <rdf:li rdf:parseType="Resource">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.5" stArea:y="0.4" stArea:w="0.2" stArea:h="0.3" stArea:unit="normalized"/>
                      <mwg-rs:Name>Jane Doe</mwg-rs:Name>
                      <mwg-rs:Type>Face</mwg-rs:Type>
                    </rdf:li>
                    <rdf:li rdf:parseType="Resource">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.1" stArea:y="0.1" stArea:w="0.05" stArea:h="0.05" stArea:unit="normalized"/>
                    </rdf:li>
                    <rdf:li rdf:parseType="Resource">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.8" stArea:y="0.2" stArea:w="0.1" stArea:h="0.1" stArea:unit="normalized"/>
                      <mwg-rs:Type>Pet</mwg-rs:Type>
                      <mwg-rs:Name>Rex</mwg-rs:Name>
                      <mwg-rs:Description>Good boy</mwg-rs:Description>
                    </rdf:li>
                  </rdf:Bag>
                </mwg-rs:RegionList>
              </mwg-rs:Regions>
            </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let regions = parse_xmp(x).unwrap().metadata.regions;
        assert_eq!(regions.len(), 3, "{regions:?}");

        assert_eq!(regions[0].kind, RegionKind::Face);
        assert_eq!(regions[0].name.as_deref(), Some("Jane Doe"));
        assert_eq!(regions[0].description, None);
        let r = regions[0].rect;
        assert!((r.x0 - 0.4).abs() < 1e-9 && (r.x1 - 0.6).abs() < 1e-9, "{r:?}");
        assert!((r.y0 - 0.25).abs() < 1e-9 && (r.y1 - 0.55).abs() < 1e-9, "{r:?}");

        // No mwg-rs:Type or mwg-rs:Name at all: still a usable region, kind falls back to `Other("")`.
        assert_eq!(regions[1].kind, RegionKind::Other(String::new()));
        assert_eq!(regions[1].name, None);

        assert_eq!(regions[2].kind, RegionKind::Pet);
        assert_eq!(regions[2].name.as_deref(), Some("Rex"));
        assert_eq!(regions[2].description.as_deref(), Some("Good boy"));
    }

    /// Lightroom Classic writes a rotated photo's (Exif orientation 3 / 6 / 8) box in the sensor's frame
    /// and records the orientation as `mwg-rs:Rotation` (±π / −π/2 / +π/2); the reader returns the
    /// upright frame.
    #[test]
    fn mwg_regions_quarter_turn_rotation_is_mapped_to_the_upright_frame() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about=""
                xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
                xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
              <mwg-rs:Regions rdf:parseType="Resource">
                <mwg-rs:RegionList>
                  <rdf:Bag>
                    <rdf:li rdf:parseType="Resource" mwg-rs:Rotation="-1.57080" mwg-rs:Type="Face">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.3" stArea:y="0.4" stArea:w="0.2" stArea:h="0.3"/>
                    </rdf:li>
                    <rdf:li rdf:parseType="Resource" mwg-rs:Rotation="1.57080" mwg-rs:Type="Face">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.3" stArea:y="0.4" stArea:w="0.2" stArea:h="0.3"/>
                    </rdf:li>
                    <rdf:li rdf:parseType="Resource" mwg-rs:Rotation="0.00000" mwg-rs:Type="Face">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.3" stArea:y="0.4" stArea:w="0.2" stArea:h="0.3"/>
                    </rdf:li>
                    <rdf:li rdf:parseType="Resource" mwg-rs:Rotation="3.14159" mwg-rs:Type="Face">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.3" stArea:y="0.4" stArea:w="0.2" stArea:h="0.3"/>
                    </rdf:li>
                    <rdf:li rdf:parseType="Resource" mwg-rs:Rotation="-3.14159" mwg-rs:Type="Face">
                      <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.3" stArea:y="0.4" stArea:w="0.2" stArea:h="0.3"/>
                    </rdf:li>
                  </rdf:Bag>
                </mwg-rs:RegionList>
              </mwg-rs:Regions>
            </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let regions = parse_xmp(x).unwrap().metadata.regions;
        assert_eq!(regions.len(), 5, "{regions:?}");
        let near = |r: Rect, b: [f64; 4]| [r.x0 - b[0], r.y0 - b[1], r.x1 - b[2], r.y1 - b[3]].iter().all(|d| d.abs() < 1e-9);
        assert!(near(regions[0].rect, [0.45, 0.2, 0.75, 0.4]), "−π/2 (orientation 6): {:?}", regions[0].rect);
        assert!(near(regions[1].rect, [0.25, 0.6, 0.55, 0.8]), "+π/2 (orientation 8): {:?}", regions[1].rect);
        assert!(near(regions[2].rect, [0.2, 0.25, 0.4, 0.55]), "0 is untouched: {:?}", regions[2].rect);
        assert!(near(regions[3].rect, [0.6, 0.45, 0.8, 0.75]), "π (orientation 3): {:?}", regions[3].rect);
        assert!(near(regions[4].rect, [0.6, 0.45, 0.8, 0.75]), "−π (orientation 3): {:?}", regions[4].rect);
    }

    /// A second, differently-shaped encoding: each region is its own `rdf:Description` (rather than an
    /// `rdf:li rdf:parseType="Resource"`), `mwg-rs:Type` as an attribute instead of an element, and an
    /// unrecognised `mwg-rs:Type` value kept verbatim.
    #[test]
    fn mwg_regions_attribute_form_and_unknown_type() {
        let x = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about=""
                xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
                xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
              <mwg-rs:Regions rdf:parseType="Resource">
                <mwg-rs:RegionList>
                  <rdf:Bag>
                    <rdf:li>
                      <rdf:Description mwg-rs:Type="BarCode">
                        <mwg-rs:Area stArea:x="0.3" stArea:y="0.3" stArea:w="0.1" stArea:h="0.1"/>
                      </rdf:Description>
                    </rdf:li>
                    <rdf:li>
                      <rdf:Description mwg-rs:Type="Sticker">
                        <mwg-rs:Area stArea:x="0.6" stArea:y="0.6" stArea:w="0.1" stArea:h="0.1"/>
                      </rdf:Description>
                    </rdf:li>
                  </rdf:Bag>
                </mwg-rs:RegionList>
              </mwg-rs:Regions>
            </rdf:Description></rdf:RDF>"#;
        let regions = parse_xmp(x).unwrap().metadata.regions;
        assert_eq!(regions.len(), 2, "{regions:?}");
        assert_eq!(regions[0].kind, RegionKind::BarCode);
        assert_eq!(regions[1].kind, RegionKind::Other("Sticker".to_string()));
    }

    /// Hostile/malformed regions are dropped individually, never panic, and never poison the rest of
    /// the list: missing Area, non-finite or absurd numbers, zero/negative size, and a pixel-unit area
    /// with no `AppliedToDimensions` to convert it (so it can't be stored as a nonsense fraction).
    #[test]
    fn mwg_regions_hostile_inputs_are_dropped_not_panicking() {
        let x = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about=""
                xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
                xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
              <mwg-rs:Regions rdf:parseType="Resource">
                <mwg-rs:RegionList>
                  <rdf:Bag>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Name>No Area</mwg-rs:Name></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="NaN" stArea:y="0.1" stArea:w="0.1" stArea:h="0.1"/></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="1e300" stArea:y="0.1" stArea:w="0.1" stArea:h="0.1"/></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="0.5" stArea:y="0.5" stArea:w="0" stArea:h="0.1"/></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="0.5" stArea:y="0.5" stArea:w="-0.1" stArea:h="0.1"/></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="100" stArea:y="100" stArea:w="50" stArea:h="50" stArea:unit="pixel"/></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="0.5" stArea:y="0.5" stArea:w="0.2" stArea:h="0.2"/><mwg-rs:Type>Face</mwg-rs:Type></rdf:li>
                  </rdf:Bag>
                </mwg-rs:RegionList>
              </mwg-rs:Regions>
            </rdf:Description></rdf:RDF>"#;
        let regions = parse_xmp(x).unwrap().metadata.regions;
        assert_eq!(regions.len(), 1, "only the last, well-formed region should survive: {regions:?}");
        assert_eq!(regions[0].kind, RegionKind::Face);
    }

    /// Regions are clipped to the photo frame, and ones that miss the photo entirely are dropped: a
    /// hostile sidecar can't park a box at x=1e5 (or a 1e5-wide one) that the loupe or the People view
    /// would then draw or crop far outside the image.
    #[test]
    fn mwg_regions_are_clipped_to_the_frame_and_off_photo_ones_dropped() {
        let x = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about=""
                xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
                xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
              <mwg-rs:Regions rdf:parseType="Resource">
                <mwg-rs:RegionList>
                  <rdf:Bag>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="1e5" stArea:y="0.5" stArea:w="0.1" stArea:h="0.1"/><mwg-rs:Name>Far right</mwg-rs:Name></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="-3" stArea:y="-3" stArea:w="0.5" stArea:h="0.5"/><mwg-rs:Name>Far left</mwg-rs:Name></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="1.2" stArea:y="0.5" stArea:w="0.2" stArea:h="0.2"/><mwg-rs:Name>Touching edge</mwg-rs:Name></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="0.5" stArea:y="0.5" stArea:w="1e5" stArea:h="1e5"/><mwg-rs:Name>Huge</mwg-rs:Name></rdf:li>
                    <rdf:li rdf:parseType="Resource"><mwg-rs:Area rdf:parseType="Resource" stArea:x="0.95" stArea:y="0.05" stArea:w="0.2" stArea:h="0.2"/><mwg-rs:Name>Corner</mwg-rs:Name></rdf:li>
                  </rdf:Bag>
                </mwg-rs:RegionList>
              </mwg-rs:Regions>
            </rdf:Description></rdf:RDF>"#;
        let regions = parse_xmp(x).unwrap().metadata.regions;
        let names: Vec<_> = regions.iter().map(|r| r.name.as_deref().unwrap_or("")).collect();
        assert_eq!(names, ["Huge", "Corner"], "{regions:?}");
        for r in &regions {
            let q = r.rect;
            assert!(q.x0 >= 0.0 && q.y0 >= 0.0 && q.x1 <= 1.0 && q.y1 <= 1.0 && !q.is_empty(), "{q:?}");
        }
        assert_eq!(regions[0].rect, Rect::UNIT);
        let c = regions[1].rect;
        assert!((c.x0 - 0.85).abs() < 1e-9 && c.x1 == 1.0 && c.y0 == 0.0 && (c.y1 - 0.15).abs() < 1e-9, "{c:?}");
    }

    /// `extract()`'s precedence (EXIF/IPTC never carry regions; XMP is read and filled in like keywords).
    #[test]
    fn regions_merge_like_keywords() {
        let with_region =
            Region { rect: Rect::from_center(Point::new(0.5, 0.5), 0.2, 0.2), kind: RegionKind::Face, name: None, description: None, auto: false };
        let mut a = Metadata::default();
        let b = Metadata { regions: vec![with_region.clone()], ..Default::default() };
        a.fill_missing(&b);
        assert_eq!(a.regions, vec![with_region.clone()]);

        let mut a = Metadata::default();
        a.overlay_user_fields(&b);
        assert_eq!(a.regions, vec![with_region]);
    }
    #[test]
    fn foreign_namespace_cannot_impersonate_known_metadata() {
        for body in [
            r#"xmp:Rating="2" lc:settings="foreign settings"/>"#,
            r#"><xmp:Rating>2</xmp:Rating><lc:settings>foreign settings</lc:settings></rdf:Description>"#,
        ] {
            let packet = format!(
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
                xmlns:xmp="https://example.org/vendor/" xmlns:lc="https://example.org/vendor/" {body}</rdf:RDF>"#
            );
            let d = parse_xmp(&packet).unwrap();
            assert_eq!(d.metadata.rating, None, "foreign rating: {packet}");
            assert_eq!(d.lc_settings, None, "foreign settings: {packet}");
            assert!(!d.properties.contains_key("xmp:Rating"));
            assert!(!d.values.contains_key("lc:settings"));
            assert!(d.properties.values().any(|v| v == &["foreign settings"]));
        }
    }
    #[test]
    fn foreign_namespace_names_are_distinct_and_scoped() {
        let packet = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/">
                <xmp:Rating xmlns:xmp="https://example.org/one/">1</xmp:Rating>
                <xmp:Rating xmlns:xmp="https://example.org/two/">2</xmp:Rating>
                <xmp:Rating>4</xmp:Rating>
            </rdf:Description></rdf:RDF>"#;
        let d = parse_xmp(packet).unwrap();
        assert_eq!(d.metadata.rating, Some(4), "a local rebinding must not escape its scope");
        assert_eq!(d.properties.len(), 3, "different foreign URIs must not collide");
        assert_eq!(d.values.len(), 3);
        assert_eq!(d.properties["xmp:Rating"], vec!["4"]);
        assert!(d.properties.values().any(|v| v == &["1"]));
        assert!(d.properties.values().any(|v| v == &["2"]));
    }

    #[test]
    fn flattened_struct_path_expansion_is_bounded() {
        let name = "a".repeat(4096);
        let packet = format!(
            r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:v="https://example.org/vendor/">
            <v:{name} rdf:parseType="Resource">{}</v:{name}></rdf:Description></rdf:RDF>"#,
            (0..17_000).map(|i| format!("<v:p{i}>value</v:p{i}>")).collect::<String>()
        );
        assert!(matches!(parse_xmp(&packet), Err(XmpError::TooComplex)));
    }

    /// A million `&` then one `;`: each `&` once searched the whole rest of the attribute for the `;`.
    #[test]
    fn many_ampersands_before_one_semicolon_are_read_once() {
        let hostile = format!("{};&amp;", "&".repeat(1_000_000));
        let t = std::time::Instant::now();
        assert_eq!(unescape_attr(&hostile), format!("{};&", "&".repeat(1_000_000)));
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "took {:?}", t.elapsed());
        assert_eq!(unescape_attr("&lt;a&gt; &#x10FFFF; C&#0000000097;non &unknownreference;"), "<a> \u{10FFFF} Canon &unknownreference;");
    }

    #[test]
    fn dji_namespace_aliases_telemetry_and_verbatim_export_roundtrip() {
        let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:d="http://www.dji.com/drone-dji/1.0/" d:AbsoluteAltitude="+100.0" d:RelativeAltitude="+12.500" d:GimbalYawDegree="-45.25" d:FlightYawDegree="+98.1" d:GpsLatitude="43.5" d:GpsLongtitude="-110.4" d:FlightXSpeed="1.2" d:FlightYSpeed="-2.3" d:FlightZSpeed="0.5" d:RtkStdLat="0.012"><d:GimbalPitchDegree>-90</d:GimbalPitchDegree><d:GimbalRollDegree>0</d:GimbalRollDegree><d:CustomValue>a &amp; b</d:CustomValue></rdf:Description>"#;
        let m = parse_xmp(x).unwrap().metadata;
        let d = m.dji.as_ref().unwrap();
        assert_eq!(d.absolute_altitude, Some(100.0));
        assert_eq!(d.relative_altitude, Some(12.5));
        assert_eq!(d.gimbal_yaw, Some(-45.25));
        assert_eq!(d.gimbal_pitch, Some(-90.));
        assert_eq!(d.gimbal_roll, Some(0.));
        assert_eq!(d.flight_yaw, Some(98.1));
        assert_eq!((d.speed_x, d.speed_y, d.speed_z), (Some(1.2), Some(-2.3), Some(0.5)));
        assert!(m.gps.is_none(), "DJI geodetic altitude is not EXIF altitude above sea level");
        let export = write_xmp(&m, None);
        assert!(export.contains("<drone-dji:RelativeAltitude>+12.500"));
        assert!(export.contains("<drone-dji:GpsLongtitude>-110.4"));
        let back = parse_xmp(&export).unwrap().metadata;
        assert_eq!(back.dji, m.dji);
        let aliases = x
            .replace("GpsLatitude", "GPSLatitude")
            .replace("GpsLongtitude", "GPSLongtitude")
            .replace("FlightXSpeed", "SpeedX")
            .replace("FlightYSpeed", "SpeedY")
            .replace("FlightZSpeed", "SpeedZ");
        let alias_metadata = parse_xmp(&aliases).unwrap().metadata;
        let alias_back = parse_xmp(&write_xmp(&alias_metadata, None)).unwrap().metadata;
        assert_eq!(alias_back.dji, alias_metadata.dji, "source aliases must not gain duplicate canonical fields");
    }
    #[test]
    fn dji_invalid_numbers_do_not_poison_gps_and_old_metadata_loads() {
        let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:d="http://www.dji.com/drone-dji/1.0/" d:AbsoluteAltitude="NaN" d:GpsLatitude="91" d:GpsLongitude="181" d:GimbalYawDegree="inf"/>"#;
        let m = parse_xmp(x).unwrap().metadata;
        let d = m.dji.as_ref().unwrap();
        assert!(d.absolute_altitude.is_none() && d.latitude.is_none() && d.longitude.is_none() && d.gimbal_yaw.is_none());
        assert!(m.gps.is_none());
        let mut old = serde_json::to_value(Metadata::default()).unwrap();
        old.as_object_mut().unwrap().remove("sony");
        old.as_object_mut().unwrap().remove("dji");
        let old: Metadata = serde_json::from_value(old).unwrap();
        assert!(old.sony.is_none() && old.dji.is_none());
        let mut target = Metadata::default();
        target.fill_missing(&m);
        assert_eq!(target.dji, m.dji);
    }

    #[test]
    fn flattened_properties_stay_within_the_document_budget() {
        let level = "n".repeat(200);
        let mut doc = String::from(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:lc=\"https://lightcraft.example/lc/\" xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\"><rdf:RDF><rdf:Description tiff:Make=\"Camera\"><lc:root rdf:parseType=\"Resource\">",
        );
        for _ in 0..4 {
            doc.push_str(&format!("<lc:{level} rdf:parseType=\"Resource\">"));
        }
        for i in 0..3000 {
            doc.push_str(&format!("<lc:leaf{i} lc:att=\"v\"/>"));
        }
        doc.push_str("</lc:root>");
        for _ in 0..4 {
            doc.push_str(&format!("</lc:{level}>"));
        }
        doc.push_str("</rdf:Description></rdf:RDF></x:xmpmeta>");
        let parsed = parse_xmp(&doc).unwrap();
        let key_bytes: usize = parsed.properties.keys().map(String::len).sum();
        assert!(key_bytes <= 1 << 20, "flattened keys use {key_bytes} bytes");
        assert!(parsed.properties.len() < 3000);
        assert_eq!(parsed.metadata.make.as_deref(), Some("Camera"));
        assert!(parsed.property_keys_truncated, "the parse result reports omitted flattened properties");
    }

    #[test]
    fn dji_coordinates_fill_missing_gps_without_changing_standard_position_or_altitude() {
        use lightcraft_tiff::{IfdBuilder, TiffWriter, Value, tags};
        let packet = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:d="http://www.dji.com/drone-dji/1.0/" d:GpsLatitude="12" d:GpsLongitude="34" d:AbsoluteAltitude="100"/>"#;
        let mut root = IfdBuilder::new();
        root.set(tags::XMP, Value::Byte(packet.as_bytes().to_vec()));
        let bytes = TiffWriter::default().write(&[root.clone()]).unwrap();
        let missing = crate::extract(&bytes);
        assert_eq!(missing.gps, Some(crate::Gps { latitude: 12., longitude: 34., altitude: None }));
        assert_eq!(missing.dji.as_ref().unwrap().absolute_altitude, Some(100.));
        let mut gps = IfdBuilder::new();
        gps.set(tags::GPS_LATITUDE, Value::Rational(vec![(15, 1), (0, 1), (0, 1)]));
        gps.set(tags::GPS_LATITUDE_REF, Value::Ascii("N".into()));
        gps.set(tags::GPS_LONGITUDE, Value::Rational(vec![(30, 1), (0, 1), (0, 1)]));
        gps.set(tags::GPS_LONGITUDE_REF, Value::Ascii("W".into()));
        gps.set(tags::GPS_ALTITUDE, Value::Rational(vec![(25, 2)]));
        root.set_child(tags::GPS_IFD, gps);
        let standard = crate::extract(&TiffWriter::default().write(&[root]).unwrap());
        assert_eq!(standard.gps, Some(crate::Gps { latitude: 15., longitude: -30., altitude: Some(12.5) }));
        assert_eq!(standard.dji.as_ref().unwrap().latitude, Some(12.));
    }
}
