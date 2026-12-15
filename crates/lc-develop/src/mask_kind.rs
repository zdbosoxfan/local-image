//! The kinds of mask shape, in one table: the command id, the one label every surface shows, the
//! tool icon, how a shape is made, the models it needs and its group in Add to Mask. The engine
//! builds and names shapes from it and the UI lists it, so no other list of kinds is kept.

use crate::MaskShape;

/// How a shape is made once its button is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Making {
    /// Made at once, from the photo (Subject, Sky, Depth, Luminance).
    AtOnce,
    /// Placed or painted on the photo (Linear, Radial, Brush).
    Placed,
    /// Picked by clicks on the photo, which stay in hand until put down (Object, Color).
    Picked,
    /// Chosen from a menu first (People's parts, Landscape's classes, Describe's parts).
    Menu,
}

/// The models a kind uses, by `li_seg::Group::key()` ("subject", "sky", "objects", ...):
/// `required` to make it at all, `optional` for a better result when installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Needs {
    pub required: &'static [&'static str],
    pub optional: &'static [&'static str],
}

const NONE: Needs = Needs { required: &[], optional: &[] };

/// Where a kind sits in Add to Mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Draw,
    Ai,
    Range,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaskKind {
    /// The command's `kind` (`mask.add`, `mask.addComponent`).
    pub id: &'static str,
    /// The kind's name, and the prefix of a mask it starts ("Subject 1").
    pub label: &'static str,
    /// The tool icon's name (`assets/icons/tools`).
    pub icon: &'static str,
    pub making: Making,
    pub models: Needs,
    pub group: Group,
}

const fn row(id: &'static str, label: &'static str, icon: &'static str, making: Making, models: Needs, group: Group) -> MaskKind {
    MaskKind { id, label, icon, making, models, group }
}

const fn needs(required: &'static [&'static str]) -> Needs {
    Needs { required, optional: &[] }
}

/// Every kind of shape a mask is made of, in Add to Mask's order.
pub const KINDS: &[MaskKind] = &[
    row("linear", "Linear Gradient", "linear-mask", Making::Placed, NONE, Group::Draw),
    row("radial", "Radial Gradient", "radial-mask", Making::Placed, NONE, Group::Draw),
    row("brush", "Brush", "brush", Making::Placed, NONE, Group::Draw),
    row("subject", "Subject", "subject-mask", Making::AtOnce, needs(&["subject"]), Group::Ai),
    row("background", "Background", "background-mask", Making::AtOnce, needs(&["subject"]), Group::Ai),
    // the object model traces a finer outline of the sky when it is installed
    row("sky", "Sky", "sky-mask", Making::AtOnce, Needs { required: &["sky"], optional: &["objects"] }, Group::Ai),
    row("landscape", "Landscape", "landscape-mask", Making::Menu, needs(&["sky"]), Group::Ai),
    row("object", "Object", "object-mask", Making::Picked, needs(&["objects"]), Group::Ai),
    row("people", "People", "people-mask", Making::Menu, needs(&["people"]), Group::Ai),
    row("luminanceRange", "Luminance Range", "luminance-range", Making::AtOnce, NONE, Group::Range),
    row("colorRange", "Color Range", "color-range", Making::Picked, NONE, Group::Range),
    row("depth", "Depth Range", "depth-range", Making::AtOnce, needs(&["depth"]), Group::Range),
    row("prompt", "Describe", "prompt-mask", Making::Menu, needs(&["people"]), Group::Ai),
];

/// A Filled Layer's shape: it starts a layer and is never added to a mask, so it is not in
/// [`KINDS`].
pub const FILLED: MaskKind = row("full", "Filled Layer", "mask", Making::AtOnce, NONE, Group::Draw);

/// The kind with command id `id` (`depthRange` is read as `depth`).
pub fn kind(id: &str) -> Option<&'static MaskKind> {
    let id = if id == "depthRange" { "depth" } else { id };
    KINDS.iter().find(|k| k.id == id)
}

pub fn kind_of(shape: &MaskShape) -> &'static MaskKind {
    let id = match shape {
        MaskShape::Full => return &FILLED,
        MaskShape::Brush { .. } => "brush",
        MaskShape::Linear { .. } => "linear",
        MaskShape::Radial { .. } => "radial",
        MaskShape::ColorRange { .. } => "colorRange",
        MaskShape::LuminanceRange { .. } => "luminanceRange",
        MaskShape::DepthRange { .. } => "depth",
        MaskShape::Subject { .. } => "subject",
        MaskShape::Sky { .. } => "sky",
        MaskShape::Background { .. } => "background",
        MaskShape::Object { .. } => "object",
        MaskShape::Prompt { .. } => "prompt",
        MaskShape::People { .. } => "people",
        MaskShape::Landscape { .. } => "landscape",
    };
    kind(id).unwrap_or(&FILLED)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind is found by its id and its shape, and ids are unique.
    #[test]
    fn kinds_are_found_by_id_and_shape() {
        for k in KINDS {
            assert_eq!(kind(k.id), Some(k));
            assert_eq!(KINDS.iter().filter(|o| o.id == k.id).count(), 1, "{}", k.id);
        }
        assert_eq!(kind("depthRange").map(|k| k.id), Some("depth"));
        assert_eq!(kind_of(&MaskShape::Full), &FILLED);
        assert_eq!(kind_of(&MaskShape::Subject { seg: None }).label, "Subject");
        let people = MaskShape::People { person: 0, parts: vec![], seg: None, pick: None, detail: vec![] };
        assert_eq!(kind_of(&people).models.required, ["people"]);
    }
}
