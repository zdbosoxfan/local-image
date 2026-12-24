# What's new in Local Image

## Local Image V2

### Develop engine
- A new colour and tone engine for raw processing.
- Raw quality improvements across supported cameras.

### Speed
- Lens corrections run natively on the GPU.
- Capture sharpening runs on the GPU.
- The compositor has a GPU path and stutters less while you edit.
- Faster raw processing.

### Library & Develop
- Save Over Original: export over the original photo.
- A Lightroom-style Export dialog for export settings.
- Live round trip between Library and Compositing — no intermediate save needed.
- Tear-off panels: dock tabs can be torn off and docked back magnetically.
- Long exports no longer time out.
- V2 starts with a fresh Library: catalogs, Library settings and caches from earlier Local Image / LightCraft
  versions are not opened or migrated (an older catalog is refused and left unchanged). Create a new Library and
  import your photos again.

### Compositing
- Blend If, noisy effects, CMYK/Lab tones and wide blurs run on the GPU.
- Contextual menus and pen/shape editing in compositing.
- Content-aware Heal, and healing over removed areas.

### AI & models
- One official on-device model per function, including sky, plus custom ONNX models.
- Model deletion, grouped CPU models, an upscaler picker, LoRAs, and eject/stop.
- AI Remove asks for confirmation before removing.
- Custom-model errors are translated.

### Smart Sort
- **File → Smart Sort & Export…** exposes the guided Library workflow: tag photographs, group faces, stack bursts/duplicates, review and export. Models must be installed/configured for the selected AI steps.

### Release and getting started
- Help → Check for Updates… checks GitHub releases and offers a release-page link. No automatic downloads; startup checks are an opt-in General preference, off by default.
- Linux x86_64 AppImage/tarball and Apple Silicon macOS 13.4+ app/DMG/installer artifact workflows; Developer ID signing and notarization activate when repository secrets are configured. Windows remains experimental.
- [Coming from Lightroom Classic](COMING-FROM-LIGHTROOM-CLASSIC.md) and [Coming from Photoshop / Affinity](COMING-FROM-PHOTOSHOP-AFFINITY.md) guides.
- SAM 3 remains off in the default release packages; AI models are separate downloads.

### Settings
- New Settings → Attributions page for every sampled project.
- Library and Develop translations filled in.

### Stability
- GPU crash on exit fixed: render workers finish before teardown.
- The GPU is quiesced at exit.
