# Library, Develop and Preferences

Library and Develop use Lightroom Classic's familiar terms: **Catalog** for the source panel,
**Collections** for groups of photos, and **Loupe** for single-photo viewing. Collections do not
move files. Commands and widget IDs keep the internal names, for example `album.create`,
`view.detail`, `sidebarSection:albums` and `icon:detail`.

Develop's own rows use Local Image's names, not Lightroom's, so that "Profile" means one thing.
Develop starts with **Rendering**: Camera Profile (the DCP, raw only), Tone (Soft Film, Sigmoid or
Camera, with its base curve and hue preservation, raw only), Highlight Reconstruction (raw only)
and Style (a creative look and its amount, which Lightroom calls a profile; the Styles browser
shows them all). Then **Basic**: White Balance (preset, picker, Temperature, Tint), followed by
Tone (Exposure, Contrast, Highlights, Shadows, Whites, Blacks). Curve remains available below Tone.
Color contains the color-specific tools. **Raw (Advanced)** holds demosaic and capture
sharpening; its switch leaves highlight reconstruction alone, and the older demosaic methods
(AHD, VNG4, PPG, Bilinear) are listed after **More Methods**. **Calibration** is last: chromatic
adaptation, then the primaries and shadows tint, under one switch. **Negative** appears below Detail and Optics when a photo
has conversion enabled, or when revealed using **Add tool → Negative**. Revealing a tool does not
change a photo; Convert Negative enables conversion. Display order does not change engine order
or saved settings, and section IDs, eye switches and slider commands do not depend on it.

The module picker occupies the same top-right position in Library, Develop and both Compositing
personas, immediately before custom window captions where present. Workspace controls sit to
its left. Each module also has a keyboard shortcut (Ctrl+Alt+1…3, ⌘⌥1…3 on macOS).

There is one **Preferences** window, using the editor's Preferences shell.
It contains application pages, Library & Develop pages, AI pages, shortcuts and attributions.
Library's `app.settings {tab}` route opens the matching page in this shell. Application
changes commit on **Apply** or **OK**; **Cancel** discards unapplied changes. Catalog-specific
import defaults, XMP and maintenance actions apply immediately and travel with that
catalog; their pages state this. Language and theme are set through the shared Interface page.

All application settings use one `preferences.json`: Library UI state and settings live under
`library.*` (including `library.settings` and `library.module`); typed AI settings live under `ai.*`.
The editor sections share this file. Every application settings write uses the host's
checked atomic writer, with durable backups and merge/retry protection against concurrent edits.
`lightcraft_sysmem::app_dirs` resolves one configuration directory, including portable mode. Camera
profiles are read only from the current Local Image folder (override: `LOCAL_IMAGE_CAMERA_PROFILES`).
AI, Compositing selections and Develop masks use one effective models root: `ai.model_directory`
when configured, otherwise `LOCAL_IMAGE_MODELS_DIR` or `LOCAL_IMAGE_SEG_MODELS` if set, else `<config>/models`.
Changes update already-open Develop sessions; SAM 3 remains optional and disabled by default.

Local Image reads only `preferences.json`; it does not import settings from older Local Image, LightCraft or
PhotoCraft files. If the `library` section is damaged or unreadable, the app shows the Library-problem
screen and never opens or creates a different Library. A damaged `preferences.json` is kept as
`<config>/preference-backups/preferences.corrupt-*` so it can be recovered. Catalog-specific settings
live with their catalogs.

References: Adobe's [workspace basics](https://helpx.adobe.com/lightroom-classic/desktop/workspace/workspace-basics.html)
places the module picker at the upper right; [tone and color](https://helpx.adobe.com/lightroom-classic/desktop/process-and-develop-photos/image-tone-color.html)
and [Develop options](https://helpx.adobe.com/lightroom-classic/desktop/process-and-develop-photos/develop-module-options.html)
describe Basic's white balance and tone controls; [Collections](https://helpx.adobe.com/lightroom-classic/desktop/organize-photos-in-lightroom-classic/photo-collections.html)
describes collection groups and the Collections panel.
