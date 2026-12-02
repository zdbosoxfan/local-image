# Greycard

Copyright Jess Olmstead. Greycard is GPL-3.0-or-later (the licence text is in
`greycard-LICENSE`): https://github.com/jessolmstead/greycard

Local Image's ports of Greycard code are listed in `docs/PORTS.md`, each with the Greycard file
and the commit it was taken from. Each ported file keeps Greycard's credit, and the credits of
the authors Greycard's own file names, in its header. Ported code stays under
GPL-3.0-or-later, compatible with Local Image's GPL-3.0-or-later.

**Greycard denoise** (fast v19, balanced v15, best v20, and their X-Trans twins) is Greycard's
learned raw denoise and demosaic, GPL-3.0-or-later. Training code: `tools/denoise` in the
Greycard repository. Weights: https://huggingface.co/jessolmstead/greycard-denoise. No weights
are bundled with Local Image; the AI Denoise panel downloads a tier when asked, and every file's
URL at a fixed revision, size and SHA-256 are pinned in `li_seg::MODELS`.
