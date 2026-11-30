# photocraft-cms

Pure-Rust ICC colour management for Local Image.

The colour management module is `craft-cms` from craft-libs, fetched from the fork pinned in the root
`Cargo.toml` and re-exported here so call sites keep the `photocraft_cms::` name. See craft-cms's own
README for the API, the built-in profiles and the limits. Its API returns `CmsError` where a caller
argument does not fit (a stride below the channel count, a short buffer), so conversions return a
`Result`.

The fork adds one patch Local Image needs: `Transform::fast_grid` hands out a transform's device-link
grid and output tables as they are, so the GPU's CMYK and Lab Levels and Curves match the CPU's
`eval_fast` exactly.

Local Image's own additions:

- `builtin::from_named`: the built-in profile for each li-color `NamedSpace`, the colorimetry Develop
  shares (a test checks that the two agree).
- `builtin::linear_rec2020`: the scene-referred working profile Library and Compositing share
  (Rec. 2020 primaries, linear curves).
- `from_li_curve` and `to_li_curve`: conversions between li-color's tone curve and craft-cms's.
