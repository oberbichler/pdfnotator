//! Tauri commands invoked by the viewer UI (`src/backend.ts`).

use std::sync::Arc;

use serde::Serialize;
use tauri::State;

use crate::document::{DocId, Document};
use crate::feedback::FeedbackItem;
use crate::session::{Session, Status};

type SessionState<'a> = State<'a, Arc<Session>>;

fn doc(session: &Session, id: DocId) -> Result<Arc<Document>, String> {
    session
        .document(id)
        .ok_or_else(|| format!("document {id} is not open"))
}

/// Open a `.typ` or `.pdf` file chosen in the UI (dialog or drag & drop).
/// Returns the id of its tab.
#[tauri::command]
pub async fn open_document(session: SessionState<'_>, path: String) -> Result<DocId, String> {
    let session = Arc::clone(&session);
    tauri::async_runtime::spawn_blocking(move || session.open(&path, None))
        .await
        .map_err(|e| e.to_string())?
        .map(|(doc, _)| doc.id)
}

/// Close a tab.
#[tauri::command]
pub fn close_document(session: SessionState<'_>, doc: DocId) {
    session.close(doc);
}

/// What the tab menu does with a document's file.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reveal {
    /// Show it in Finder / Explorer / the file manager.
    Folder,
    /// Open it with the system's default app.
    App,
}

/// Show a tab's file in the file manager, or open it with its default app.
#[tauri::command]
pub fn reveal_document(session: SessionState<'_>, doc: DocId, how: Reveal) -> Result<(), String> {
    let doc = self::doc(&session, doc)?;
    let path = doc
        .source()
        .or_else(|| doc.pdf())
        .ok_or_else(|| "the document has no file".to_owned())?;
    reveal_command(&path, how)
        .spawn()
        .map(drop)
        .map_err(|e| format!("could not open {}: {e}", path.display()))
}

/// The platform's command for [`reveal_document`].
fn reveal_command(path: &std::path::Path, how: Reveal) -> std::process::Command {
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("open");
        if matches!(how, Reveal::Folder) {
            c.arg("-R");
        }
        c.arg(path);
        c
    }
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("explorer");
        match how {
            Reveal::Folder => c.arg(format!("/select,{}", path.display())),
            Reveal::App => c.arg(path),
        };
        c
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let mut c = std::process::Command::new("xdg-open");
        match how {
            Reveal::Folder => c.arg(path.parent().unwrap_or(path)),
            Reveal::App => c.arg(path),
        };
        c
    }
}

/// Raw bytes of a document's PDF (sent as binary IPC payload).
#[tauri::command]
pub async fn read_pdf(
    session: SessionState<'_>,
    doc: DocId,
    version: Option<u64>,
) -> Result<tauri::ipc::Response, String> {
    let doc = self::doc(&session, doc)?;
    let bytes = tokio::task::spawn_blocking(move || doc.pdf_bytes(version))
        .await
        .map_err(|e| e.to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub fn get_status(session: SessionState<'_>) -> Status {
    session.status()
}

/// Queue comments for the agent working on `doc`.
#[tauri::command]
pub fn submit_feedback(
    session: SessionState<'_>,
    doc: DocId,
    items: Vec<FeedbackItem>,
) -> Result<(), String> {
    self::doc(&session, doc)?.submit(items);
    Ok(())
}

/// Page the user is looking at (reported to the agent).
#[tauri::command]
pub fn set_view(session: SessionState<'_>, doc: DocId, page: u32, page_count: u32) {
    if let Some(d) = session.document(doc) {
        d.set_view(page, page_count);
    }
}

/// Document versions this viewer still shows (keeps them for source lookups).
#[tauri::command]
pub fn set_leases(session: SessionState<'_>, doc: DocId, client: String, versions: Vec<u64>) {
    if let Some(d) = session.document(doc) {
        d.set_leases(&client, versions);
    }
}

/// Static information for the "connect your agent" menu.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: &'static str,
    /// Command line that runs the stdio MCP bridge (`<exe> --mcp`).
    pub executable: Option<String>,
    /// `PDFNOTATOR_DEMO`: `1` stages a screenshot, `animate` plays the scripted demo.
    pub demo: Option<String>,
}

#[tauri::command]
pub fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        executable: std::env::current_exe().ok().map(|p| p.display().to_string()),
        demo: std::env::var("PDFNOTATOR_DEMO").ok().filter(|v| !v.is_empty()),
    }
}

/// Start serving the UI to tablets on the local network; returns the pairing URL and QR code.
#[tauri::command]
pub async fn remote_start(
    app: tauri::AppHandle,
    session: SessionState<'_>,
    remote: State<'_, Arc<crate::remote::Remote>>,
) -> Result<crate::remote::RemoteInfo, String> {
    remote
        .start(Arc::clone(&session), remote_assets(app), remote_port())
        .await
}

/// The bundled UI, served to tablets.
pub fn remote_assets(app: tauri::AppHandle) -> crate::remote::Assets {
    Arc::new(move |path: &str| {
        app.asset_resolver()
            .get(path.to_owned())
            .map(|a| (a.bytes, a.mime_type))
    })
}

/// `PDFNOTATOR_REMOTE_PORT` or the default.
pub fn remote_port() -> u16 {
    std::env::var("PDFNOTATOR_REMOTE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(crate::remote::DEFAULT_PORT)
}

/// Stop serving tablets (their pairing becomes invalid).
#[tauri::command]
pub fn remote_stop(remote: State<'_, Arc<crate::remote::Remote>>) {
    remote.stop();
}

/// Pairing info of the running remote server, if any.
#[tauri::command]
pub fn remote_info(remote: State<'_, Arc<crate::remote::Remote>>) -> Option<crate::remote::RemoteInfo> {
    remote.info()
}
