//! Save for Web and Quick Export of a document that holds linear light.

use photocraft_color::ColorMode;
use photocraft_doc::Document;
use serde_json::json;

use super::WebSettings;
use crate::linear_light::{encode_document, flattened_float, holds_linear_light};
use crate::{EngineError, Result, Session};

/// Whether an export of `doc` turns linear light into sRGB.
pub(super) fn converts(doc: &Document, st: &WebSettings) -> bool {
    st.convert_to_srgb && holds_linear_light(doc)
}

/// The image of a [`web_document`](super::web_document) for the file. Linear light is flattened
/// before anything else and becomes sRGB. Any other document passes
/// unchanged.
pub fn web_image(doc: Document, st: &WebSettings) -> Result<Document> {
    if !converts(&doc, st) {
        return Ok(doc);
    }
    let mut flat = flattened_float(&doc)?;
    let depth = flat.depth;
    encode_document(&mut flat, depth);
    let mut tmp = Session::new();
    tmp.add_document(flat, None);
    if doc.mode != ColorMode::Rgb {
        tmp.execute("image.mode.rgb", json!({}))?;
    }
    tmp.execute("edit.convertToProfile", json!({"profile": "srgb", "intent": "perceptual"}))?;
    Ok((*tmp.active().ok_or(EngineError::NoDocument)?.doc).clone())
}
