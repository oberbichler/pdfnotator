//! pdfnotator's own MCP tool `open_pdf`; the standard tools come from
//! notator-core.

use std::path::PathBuf;
use std::sync::Arc;

use notator_core::text::text;
use serde_json::{Value, json};

use super::text::compile_note;
use crate::session::Session;

/// Definitions of pdfnotator's own tools (`AppSpec::app_tools`).
pub fn definitions() -> Value {
    json!([
        {
            "name": "open_pdf",
            "title": "Open in pdfnotator",
            "description": "Open a document in the pdfnotator viewer. Use when the user says 'open in pdfnotator' / \
                'öffne in pdfnotator' or wants to review a Typst/PDF document. Pass the .typ source: pdfnotator \
                compiles it on every save, so never run typst yourself. Then call wait_for_feedback.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute path of the .typ source (preferred) or a .pdf" },
                    "root": { "type": "string", "description": "typst --root, only if the document imports files outside its folder" }
                },
                "required": ["path"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
        }
    ])
}

pub async fn open_pdf(session: &Arc<Session>, args: &Value) -> Result<Vec<Value>, String> {
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or("missing 'path'")?
        .to_owned();
    let root = args.get("root").and_then(Value::as_str).map(PathBuf::from);
    // `open` blocks while typst compiles for the first time.
    let session = Arc::clone(session);
    let (doc, opened) = tokio::task::spawn_blocking(move || session.open(&path, root.as_deref()))
        .await
        .map_err(|e| e.to_string())??;
    let how = match &opened.source {
        Some(src) => format!(
            "pdfnotator compiles {} itself on every save: just edit the source, the viewer updates automatically.",
            src.display()
        ),
        None => {
            "The viewer reloads automatically whenever this PDF changes — recompile it after edits.".into()
        }
    };
    Ok(vec![text(format!(
        "Opened {} in pdfnotator. {how}\nNEXT: call wait_for_feedback with path \"{}\" now and keep looping \
         (wait → edit → reply → wait) until the user says they are done. Pass this exact path to every call — \
         the user may have several documents open with other agents. Do not end your turn.{}",
        opened.pdf.display(),
        doc.display_path(),
        compile_note(opened.compile_error.as_deref())
    ))])
}
