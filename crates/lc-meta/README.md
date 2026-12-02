# lightcraft-meta (L1)

Photo metadata: EXIF, XMP (read + write), IPTC-IIM, and the containers that carry them.

## API

| Function | Purpose |
|---|---|
| `read_exif(&[u8]) -> Metadata` | TIFF-structured Exif block (whole TIFF/DNG/raw file, or JPEG APP1 payload with/without `Exif\0\0`). `try_read_exif` reports header errors. |
| `from_tiff(&Tiff) -> Metadata` | Same, from an already parsed stream (used by `lightcraft-raw`). |
| `embedded(&[u8]) -> Embedded` | Sniffs JPEG / PNG / WebP / TIFF / PSD / PSB, plus HEIF / HEIC / AVIF best-effort, and returns the Exif, XMP (+ extended XMP), ICC and IPTC blocks. `jpeg_segments`, `png_chunks`, `webp_chunks` are the per-container walkers. `Embedded::unread` names the first block a walker met and could not read. |
| `reads_container(&[u8]) -> bool` | Whether `embedded` has a reader for this file. HEIF is refused: its items are read best-effort. Without one, finding no metadata proves nothing about it, so a check that promises a file holds no metadata must refuse it. |
| `try_extract(&[u8]) -> Result<Metadata, ExtractError>` | For a promise about what a file does not hold. Reports malformed PSD/PSB resources, a malformed XMP packet or one past the parser's hard limits in any container, and blocks named by `Embedded::unread`. Corrupt Exif outside PSD/PSB stays best-effort and reads as no Exif, so a location inside it goes unseen; so does anything no walker looks at (see its doc comment). |
| `parse_xmp(&str) -> Result<XmpData>` | Metadata + the opaque `lc:settings` JSON + flattened properties (`prefix:name`, structs as `a:b/c:d`). When the 1 MiB flattened-key retention budget is reached, `property_keys_truncated` reports omitted keys; the 64 MiB complexity ceiling remains an error. Only for develop presets, listings and validation. |
| `parse_whole_xmp(&str) -> Result<XmpData>` | `parse_xmp` without the retention budget, for everything that can reach a catalog, sidecar, save or export (`read_exif`, `from_tiff` and `extract` included); only the 64 MiB ceiling applies. |
| `write_xmp(&Metadata, Option<&str>) -> String` | Complete `<?xpacket?>` packet; the second argument is LightCraft's full develop settings JSON. |
| `parse_iptc(&[u8]) -> Metadata` | IIM record 2: title (2:5), keywords (2:25), by-line (2:80), copyright (2:116), caption (2:120), date/time created (2:55/2:60). |
| `extract(&[u8]) -> Metadata` | Everything for a whole file. Precedence: EXIF → IPTC fills gaps → XMP overrides user fields (rating, label, title, caption, artist, copyright, keywords, GPS) and fills the rest. |
| `write_xmp_lc(&Metadata, &[(&str, &str)]) -> String` | `write_xmp` with any number of simple `lc:<name>` properties. |
| `merge_xmp(existing, fresh, MergeRules)` | Merges a freshly written packet into an existing sidecar, keeping everything the writer does not own byte for byte. `normalize_xmp_geometry` rewrites only the pixel-geometry values of a packet for upright replacement pixels. |
| `upright_xmp(&str) -> Cow<str>` | Sets TIFF orientation in a packet to 1 and leaves every other byte alone. |
| `read_file_info` / `try_write_file_info` / `copyright_xmp` | File Info for the Library and editor: read, apply a partial edit without losing unedited properties, and build Save for Web's privacy-limited packet. |
| `write_exif(&Metadata) -> Vec<u8>` | A TIFF-structured Exif block (IFD0, Exif IFD, GPS IFD). `exif_ifd` is its Exif IFD alone, for writers such as DNG that build their own IFD0. |
| `preserve_tiff_metadata(original, encoded)` | Carries the original EXIF/GPS, IPTC and private metadata into an already encoded flat TIFF. |
| `tag_rows(&Tiff)` / `file_tag_rows(&[u8])` | Every EXIF / TIFF / GPS tag as readable rows (the Info panel's "All Metadata"). |
| `parse_gpx(&str) -> Result<Tracklog>` | GPX 1.0 / 1.1 track logs; `Tracklog` gives the position at a capture time for geotagging. |
| `cr3` | The Canon CR3 container: metadata blocks, XMP, and the JPEG and raw tracks. |

`Metadata` carries camera (make, model, serial, software), lens (make, model, serial, specification), capture
(date-time with UTC offset and milliseconds, exposure time, f-number, ISO incl. extended ISO, focal length and
35 mm equivalent, flash, exposure bias, program, metering, white balance), orientation, GPS, dimensions and the
user fields (artist, copyright, title, caption, keywords, hierarchical keywords, rating −1…5, colour label).
Sony maker notes (`SonyMetadata`) and DJI's XMP namespace (`DjiMetadata`) are read into `Metadata::sony` and
`Metadata::dji`.

## XMP namespaces

Written: `dc`, `xmp`, `xmpRights`, `photoshop`, `exif`, `exifEX`, `tiff`, `Iptc4xmpCore`, `lr`
(`hierarchicalSubject`), `drone-dji` (DJI telemetry read from the source) and ours,
`lc` = `http://ns.lightcraft.app/lc/1.0/` (`lc:settings`, an opaque JSON string, and other `lc:` flags). The
packet also declares `aux`, `mwg-rs`, `stArea` and `stDim`. Read only: `crs` (other raw developers' settings),
`Iptc4xmpExt` (location structures, for privacy checks) and `xmpNote` (the Extended XMP link). Reading canonicalises
prefixes by namespace URI, handles attribute and element forms, `rdf:Seq`/`Bag`/`Alt` (x-default first),
`rdf:parseType="Resource"` and nested-description structs, predefined and numeric entities. Nesting depth
and node count are limited.

## Robustness

No panics on malformed input: proptests feed random bytes to every container walker and random text to the
XMP parser; truncation tests cut a sample JPEG at every byte.

## Sources

CIPA DC-008 (Exif 2.32), TIFF 6.0, Adobe DNG 1.7 (tag numbers), ISO 16684-1 / Adobe XMP Specification
Parts 1–3 (packet, RDF serialisation, standard schemas, JPEG extended XMP), IPTC-IIM 4.2 and the IPTC Photo
Metadata Standard, ITU-T T.81 (JPEG markers), ICC.1 (APP2 embedding), PNG Specification 3rd ed. (`eXIf`,
`iTXt`), the WebP RIFF container specification, Adobe Photoshop File Format Specification (image resource
blocks). XML parsing: `quick-xml` (MIT). The Sony maker-note layouts and DJI namespace semantics were
implemented independently with ExifTool as a reference; [`docs/PORTS.md`](../../docs/PORTS.md) records the version
and licence.
