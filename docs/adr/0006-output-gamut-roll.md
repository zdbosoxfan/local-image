# 0006. Output gamut roll

- Status: Accepted (2026-11-30)
- Scope: Develop output gamut mapping of RAW sources on CPU and GPU
- Supersedes: [0003](0003-blue-band-output-clipping.md)

## Context

0003 clipped every colour outside the output to the first OkLab edge from gray at held lightness
and hue, and left every colour inside untouched. A hard clip has no room before the edge, so
gradients that run out of the output flatten there. Where an OkLab hue line grazes the output's
faces, as at the sRGB and Rec. 2020 blue corners, the first crossing jumps for tiny input changes;
0003 hid this with hand-measured hue windows and a blend toward an RGB ray trace, which cost up to
0.045 rad of hue and had to be kept in step between Rust and WGSL.

Greycard (GPL-3.0-or-later) ships a gamut operation that solves the same problem without windows.

## Decision

1. **Port Greycard's three-part roll** (`crates/greycard-render/src/gamut.rs`) as
   `lightcraft_pipeline::gamut::Op`, mirrored in `gamut.wgsl`. Recorded in `docs/PORTS.md`.
   - *Rail:* each channel's rise over the luminance, as a share of the headroom to white, is
     rolled from 0.9 to white at 2.4, in sRGB primaries for every output, so every export shows
     the same lights.
   - *Bound:* a colour further out than 1.1 of the output edge has its reach rolled toward 1.2 and
     its negative channels moved toward a soft clamp: toward the output's nearest colour.
   - *Roll:* chroma at held OkLab lightness and hue, the identity to 0.85 of the edge and on the
     edge from 1.6, with the ACES reference gamut compression curve (power 1.2).
   - *Edge:* along Ottosson's line from gray, where the line's depth past the lower faces meets a
     spring (0.1) to the chord from gray, found by 20 fixed halvings, so the shader has no
     data-dependent loop. A colour whose smallest channel keeps 0.15 of its brightest, and that the
     rail leaves, returns the output matrix's result to the bit.
2. **Drop the blue hue windows** and the RGB ray-trace blend: the spring holds the edge steady at
   the corners.
3. **Rec. 2020 output** holds the working gamut: no bound, the roll goes straight to the edge, the
   rail still tops it under sRGB's white.
4. **ProPhoto output**, which Greycard does not have, takes the scene thresholds. Its cube holds
   colours past the spectral locus, whose OkLab line is taken at zero cone response, so whatever
   is left past a lower face goes in along the straight line to gray, as Greycard does for what the
   spring leaves, rather than to the final clamp.
5. **Unchanged:** rendered sources keep the luminance clip (`finish::gamut_map`, see
   [0004](0004-rendered-source-gamut-identity.md)); the scene knee keeps its exposure-normalized
   Rec. 2020 compression; profile LUTs read the colour as the sRGB output maps it.

## Consequences

- Colours under every knee are unchanged to the bit. Saturated colours inside the output move by
  design: ColorChecker yellow by dE00 1.10 in sRGB, sRGB's own primaries by up to 2.33, the
  largest move inside sRGB 2.32 in OkLab x100 (a near-pure blue). The bright edge of Rec. 2020
  keeps 0.78 of its chroma in ProPhoto and 0.84 in Rec. 2020 exports, under sRGB's top.
- Past the edge the roll keeps OkLab lightness within 2e-4 and hue within 0.1 degrees; past the
  bound's onset the hue moves toward the output's nearest colour by design. Saturated red, green
  and blue ramps hold their hue within 1.6 degrees in every output. A dark blue chroma ramp at
  sRGB blue's own hue loses up to 0.0075 of OkLab chroma past the edge, over Greycard's 0.002
  gate.
- The roll is no steeper than the per-channel clamp on Greycard's ramp families (at most 1.00 of
  its slope in sRGB and Display P3, 0.89 in Adobe RGB, 1.19 in ProPhoto; 2.67 in Rec. 2020, where
  the clamp has no rail).
- The GPU finish carries the roll's thresholds and matrices in place of the gamut band and the
  LMS matrix; CPU and WGSL parity stays within the existing tolerance.

## Related documents

- Superseded: [0003](0003-blue-band-output-clipping.md)
- Rendered-source scene containment: [0004](0004-rendered-source-gamut-identity.md)
- Decision index: [README](README.md)
