# lightcraft-tiff (L0)

TIFF / IFD reader and writer for `lightcraft-raw`, `lightcraft-meta`, the codecs and `pc-io`.

The reader and writer are `craft-tiff` from craft-libs, fetched from the fork pinned in the root
`Cargo.toml` and re-exported here so call sites keep the `lightcraft_tiff::` name. See craft-tiff's own
README for the format coverage and limits.

The fork adds one patch Local Image needs: `ParseOptions::exact_ascii` keeps an ASCII field that
`Value::Ascii` cannot reproduce byte for byte (padding NULs, several strings, non-UTF-8 text, no
terminator) as `Value::AsciiBytes`. Every parse whose values are written back must set it.

Local Image's own modules:

- `directory`: a zero-copy, BigTIFF-capable directory reader that keeps entries in file order and
  leaves values in the original buffer. The pixel codecs share it.
- `exif`: EXIF block helpers built on `directory` (summary, minimal block, thumbnail removal, new
  dimensions, orientation).
