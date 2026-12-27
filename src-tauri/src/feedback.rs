//! Comments created in the viewer. The review channel that hands them to the
//! agent comes from notator-core.

use serde::{Deserialize, Serialize};

use crate::compiler::protocol::{Query, SourceHit};

/// What a comment refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedbackKind {
    /// Selected text (quoted).
    Text,
    /// Rectangle on a page (with screenshot).
    Area,
    /// Free-form message not tied to a location.
    General,
}

/// Shape of a sketch drawn on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShapeKind {
    /// Freehand stroke.
    Pen,
    Arrow,
    Rect,
    /// Note typed onto the page.
    Text,
}

/// One shape of a sketch, described for the agent. Positions in mm from the
/// page's top-left corner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackShape {
    #[serde(rename = "type")]
    pub kind: ShapeKind,
    /// Bounding box `[x, y, w, h]`.
    #[serde(default)]
    pub box_mm: [f64; 4],
    #[serde(default)]
    pub from_mm: Option<[f64; 2]>,
    #[serde(default)]
    pub to_mm: Option<[f64; 2]>,
    /// Freehand stroke whose ends meet: it encircles something.
    #[serde(default)]
    pub closed: bool,
    /// Page text inside the shape (pen, rectangle).
    #[serde(default)]
    pub text: Option<String>,
    /// Page text at the arrow's tail and head.
    #[serde(default)]
    pub from_text: Option<String>,
    #[serde(default)]
    pub to_text: Option<String>,
    /// Typed note (text shapes).
    #[serde(default)]
    pub label: Option<String>,
    /// Where in the Typst source the shape points (filled in by pdfnotator).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source: Vec<SourceHit>,
}

/// What the viewer asks pdfnotator to look up in the source for a comment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocateRequest {
    /// Document version the user saw when marking (per gesture).
    pub revision: u64,
    /// Width / height of the page in the viewer.
    #[serde(default)]
    pub aspect: Option<f64>,
    /// Index into `shapes` this belongs to; `None` = the comment itself.
    #[serde(default)]
    pub shape: Option<usize>,
    pub query: Query,
    /// Tried when `query` finds nothing.
    #[serde(default)]
    pub fallback: Option<Query>,
}

/// One comment from the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackItem {
    /// Stable id like `c3`, used by the agent to resolve comments.
    pub id: String,
    pub kind: FeedbackKind,
    /// 1-based page number (0 for general comments).
    #[serde(default)]
    pub page: u32,
    /// Selected text, for [`FeedbackKind::Text`].
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub comment: String,
    /// Normalised rectangle `[x, y, w, h]` (0..1, top-left origin).
    #[serde(default)]
    pub rect: Option<[f64; 4]>,
    /// Full-resolution PNG screenshot as base64 (no `data:` prefix), for [`FeedbackKind::Area`].
    #[serde(default)]
    pub image: Option<String>,
    /// Downscaled PNG sent to the agent by default.
    #[serde(default)]
    pub preview: Option<String>,
    /// Page text around a text selection.
    #[serde(default)]
    pub context: Option<String>,
    /// Text inside an area selection.
    #[serde(default)]
    pub area_text: Option<String>,
    /// Sketch drawn on the page (area comments); `image` shows it, `clean` the region without it.
    #[serde(default)]
    pub shapes: Vec<FeedbackShape>,
    /// Measurements taken with the measure tool, one line each (the first names the scale).
    #[serde(default)]
    pub measurements: Vec<String>,
    /// Full-resolution PNG of a sketch's region without the sketch.
    #[serde(default)]
    pub clean: Option<String>,
    /// Lookups requested by the viewer (consumed when the comment arrives).
    #[serde(default, skip_serializing)]
    pub locate: Vec<LocateRequest>,
    /// Where in the Typst source the comment points (filled in by pdfnotator).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source: Vec<SourceHit>,
    /// Further source ranges left out.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub source_more: u32,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[cfg(test)]
pub(crate) fn item(id: &str) -> FeedbackItem {
    FeedbackItem {
        id: id.into(),
        kind: FeedbackKind::General,
        page: 0,
        quote: None,
        comment: format!("comment {id}"),
        rect: None,
        image: None,
        preview: None,
        context: None,
        area_text: None,
        shapes: Vec::new(),
        measurements: Vec::new(),
        clean: None,
        locate: Vec::new(),
        source: Vec::new(),
        source_more: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_frontend_payload() {
        let json = r#"{"id":"c1","kind":"area","page":2,"comment":"bigger","rect":[0.1,0.2,0.3,0.4],
                       "image":"iVBOR","areaText":"Hello","quote":null}"#;
        let it: FeedbackItem = serde_json::from_str(json).unwrap();
        assert_eq!(it.kind, FeedbackKind::Area);
        assert_eq!(it.rect, Some([0.1, 0.2, 0.3, 0.4]));
        assert_eq!(it.area_text.as_deref(), Some("Hello"));
    }
}
