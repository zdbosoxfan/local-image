//! The Masking panel's UI state (`UiState::mask`): the tool in hand and what it adds to, the brush
//! mode, the overlay state to restore when the tool goes down, retries of model-made shapes, and
//! the hooks the panel, the photo and the model status share ([`take_tool`], [`put_down`],
//! [`overlay_on_landed`], [`overlay_off_for_look`]).

use std::collections::{HashMap, HashSet};

use lightcraft_catalog::PhotoId;
use lightcraft_develop::MaskOp;
use lightcraft_geom::Point;
use serde::{Deserialize, Serialize};

use crate::LightcraftApp;

/// Automatic retries of a model-made shape before its row shows it failed for good.
pub const MASK_TRIES: u8 = 3;

/// A mask tool that can be in hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    None,
    Brush,
    Linear,
    Radial,
    Object,
    SkyPick,
    ColorPick,
}

impl Tool {
    const NAMES: [(Tool, &'static str); 7] = [
        (Tool::None, ""),
        (Tool::Brush, "brush"),
        (Tool::Linear, "linear"),
        (Tool::Radial, "radial"),
        (Tool::Object, "object"),
        (Tool::SkyPick, "skyPick"),
        (Tool::ColorPick, "colorRange"),
    ];

    /// The tool's name in `UiState::tool`.
    pub fn as_str(self) -> &'static str {
        Self::NAMES.iter().find(|(t, _)| *t == self).map_or("", |(_, name)| name)
    }

    /// The mask tool `UiState::tool` names (`None` for another tool, or none).
    pub fn from_str(name: &str) -> Tool {
        Self::NAMES.iter().find(|(_, n)| *n == name).map_or(Tool::None, |(t, _)| *t)
    }
}

/// What the brush does: add to the mask, subtract from the shapes above its component, or erase
/// its own strokes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BrushMode {
    #[default]
    Add,
    Subtract,
    Erase,
}

// Settings written before the three modes hold `brushErase: true|false`.
impl<'de> Deserialize<'de> for BrushMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Erase(bool),
            Mode(String),
        }
        Ok(match Stored::deserialize(d)? {
            Stored::Erase(true) => BrushMode::Erase,
            Stored::Erase(false) => BrushMode::Add,
            Stored::Mode(m) => match m.as_str() {
                "subtract" => BrushMode::Subtract,
                "erase" => BrushMode::Erase,
                _ => BrushMode::Add,
            },
        })
    }
}

/// A tool in hand on the photo.
#[derive(Clone, Debug, PartialEq)]
pub struct Placing {
    pub tool: Tool,
    pub mask: u32,
    /// The shape being added to (Object, Pick Sky); `None` until it exists.
    pub component: Option<usize>,
    /// Where the pointer went down (normalized).
    pub press: Option<Point>,
    /// The press travelled far enough to be a box.
    pub boxed: bool,
}

/// The landscape classes found on the photo, offered for a new Landscape shape.
#[derive(Clone, Debug, PartialEq)]
pub struct LandscapeOffer {
    pub mask: u32,
    pub op: MaskOp,
    /// Each class with its share of the photo.
    pub offers: Vec<(String, f32)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MaskUi {
    #[serde(skip)]
    pub placing: Option<Placing>,
    #[serde(skip)]
    pub landscape: Option<LandscapeOffer>,
    #[serde(skip)]
    pub landscape_pending: bool,
    /// The op of the next shape added (Add / Subtract / Intersect).
    #[serde(skip)]
    pub next_op: MaskOp,
    #[serde(alias = "brushErase")]
    pub brush_mode: BrushMode,
    /// A mask New Mask made and nothing changed since.
    #[serde(skip)]
    pub fresh_mask: Option<u32>,
    #[serde(skip)]
    pub chosen_component: Option<usize>,
    /// The list row under the pointer: the overlay shows its mask.
    #[serde(skip)]
    pub hover_mask: Option<u32>,
    /// The pointer is on that row's dot: no hover overlay.
    #[serde(skip)]
    pub hover_dot: bool,
    /// The overlay state to restore when the tool in hand goes down.
    #[serde(skip)]
    pub overlay_kept: Option<bool>,
    /// Automatic retries made of each model-made shape (photo, mask, component).
    #[serde(skip)]
    pub tries: HashMap<(PhotoId, u32, usize), u8>,
    /// Shapes whose runs failed for good: their rows offer a retry.
    #[serde(skip)]
    pub failed: HashSet<(PhotoId, u32, usize)>,
    pub list_folded: bool,
}

/// Put `tool` in hand on component `component` of mask `mask`: the overlay turns on, and its
/// state is kept to restore when the tool goes down.
pub fn take_tool(app: &mut LightcraftApp, tool: Tool, mask: u32, component: Option<usize>) {
    let kept = app.ui.mask.placing.as_ref().and(app.ui.mask.overlay_kept).unwrap_or(app.ui.mask_overlay);
    app.ui.mask.overlay_kept = Some(kept);
    app.ui.mask_overlay = true;
    app.ui.mask.placing = Some(Placing { tool, mask, component, press: None, boxed: false });
    app.ui.tool = tool.as_str().to_string();
}

/// Put the tool in hand down: the overlay goes back to how it was.
pub fn put_down(app: &mut LightcraftApp) {
    let Some(placing) = app.ui.mask.placing.take() else { return };
    if let Some(kept) = app.ui.mask.overlay_kept.take() {
        app.ui.mask_overlay = kept;
    }
    if Tool::from_str(&app.ui.tool) == placing.tool {
        app.ui.tool.clear();
    }
}

/// A model-made shape the user asked for has its selection: show it.
pub fn overlay_on_landed(app: &mut LightcraftApp) {
    if app.ui.mask.placing.is_none() {
        app.ui.mask_overlay = true;
    }
}

/// A slider of the mask's look moved: hide the overlay so the look shows (a tool in hand keeps
/// it, and restores the state it kept).
pub fn overlay_off_for_look(app: &mut LightcraftApp) {
    if app.ui.mask.placing.is_some() {
        app.ui.mask.overlay_kept = Some(false);
    } else {
        app.ui.mask_overlay = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_map_to_the_tool_names() {
        for (tool, name) in Tool::NAMES {
            assert_eq!((tool.as_str(), Tool::from_str(name)), (name, tool));
        }
        assert_eq!(Tool::from_str("wbPicker"), Tool::None);
    }

    /// Settings written with the two-mode brush load into the three modes.
    #[test]
    fn the_brush_mode_reads_the_old_erase_switch() {
        let read = |json: &str| serde_json::from_str::<MaskUi>(json).unwrap().brush_mode;
        assert_eq!(read(r#"{"brushErase": true}"#), BrushMode::Erase);
        assert_eq!(read(r#"{"brushErase": false}"#), BrushMode::Add);
        assert_eq!(read(r#"{"brushMode": "subtract"}"#), BrushMode::Subtract);
        let ui = MaskUi { brush_mode: BrushMode::Erase, ..Default::default() };
        assert_eq!(serde_json::to_value(&ui).unwrap(), serde_json::json!({"brushMode": "erase", "listFolded": false}));
    }
}
