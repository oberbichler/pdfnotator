//! pdfnotator as an app of nitkit: its static description ([`SPEC`])
//! and the runtime side – the open documents ([`Session`]), each with its
//! review channel ([`Document`]), and the comments ([`FeedbackItem`]).

use std::fmt::Write as _;
use std::sync::Arc;

use nitkit::review::Channel;
use nitkit::text::image_dir;
use nitkit::{App, AppSpec, BoxFuture, CallCtx, Comment, Doc, ReplyNotes, Texts, ToolPolicy};
use serde_json::{Value, json};

use crate::document::Document;
use crate::feedback::FeedbackItem;
use crate::mcp::{text, tools};
use crate::paths;
use crate::session::Session;

/// What agents see of pdfnotator.
pub static SPEC: AppSpec = AppSpec {
    name: "pdfnotator",
    title: "PDFnotator",
    version: env!("CARGO_PKG_VERSION"),
    default_port: 4747,
    env_prefix: "PDFNOTATOR",
    // LaunchServices does not inherit the bridge's environment (`PDFNOTATOR_PORT` comes from the core)
    forward_env: &[
        "TYPST_FONT_PATHS",
        "TYPST_IGNORE_SYSTEM_FONTS",
        "TYPST_PACKAGE_PATH",
        "TYPST_PACKAGE_CACHE_PATH",
        "PDFNOTATOR_REMOTE",
        "PDFNOTATOR_REMOTE_PORT",
    ],
    policy: ToolPolicy {
        open_tool: "open_pdf",
        long_timeout: &["open_pdf"],
        retry_safe: &["wait_for_feedback", "get_comments", "viewer_status"],
    },
    texts: Texts {
        instructions: text::INSTRUCTIONS,
        prompts: || json!([text::review_prompt_definition()]),
        get_prompt: text::review_prompt,
        wait_description: WAIT_DESCRIPTION,
        get_comments_description: GET_COMMENTS_DESCRIPTION,
        reply_description: REPLY_DESCRIPTION,
        status_description: STATUS_DESCRIPTION,
    },
    app_tools: tools::definitions,
};

const WAIT_DESCRIPTION: &str = "Block until the user comments in pdfnotator; returns the comments (compact: quote, page, \
                comment, small screenshot for areas and sketches — a sketch is drawn in red by the user and comes \
                with a description of each shape and its size in mm). Handle them, call reply, then call this again until the user \
                is done.";

const GET_COMMENTS_DESCRIPTION: &str = "Full details of delivered comments: complete quote, page text around it (to locate \
                ambiguous quotes in the source), full area text and full-resolution screenshot (for sketches also without the sketch). Use only when the \
                compact feedback is not enough.";

const REPLY_DESCRIPTION: &str = "After editing: show a short message to the user and mark comment ids as done. Reports \
                compile errors — fix them before waiting again.";

const STATUS_DESCRIPTION: &str =
    "Compile status, current page and queued comments of a document, plus all open documents.";

impl Comment for FeedbackItem {
    fn id(&self) -> &str {
        &self.id
    }
}

impl Doc for Document {
    type Comment = FeedbackItem;

    fn channel(&self) -> &Channel<FeedbackItem> {
        &self.channel
    }

    fn display_path(&self) -> String {
        Document::display_path(self)
    }

    fn prepare(&self, items: &mut [FeedbackItem]) {
        self.remap_sources(items);
    }

    fn feedback_content(&self, items: &[FeedbackItem]) -> Vec<Value> {
        text::feedback_content(items, &self.status(), &image_dir(SPEC.name))
    }

    fn details_content(&self, items: &[FeedbackItem]) -> Vec<Value> {
        text::details_content(items, &image_dir(SPEC.name))
    }

    fn after_reply(&self) -> BoxFuture<'_, ReplyNotes> {
        Box::pin(async move {
            let error = self.settle_compile().await;
            let warning = self.status().compile_warning;
            let ok = if self.source().is_some() && error.is_none() {
                " Document compiles fine."
            } else {
                ""
            };
            ReplyNotes {
                ok: ok.to_owned(),
                notes: text::compile_note(error.as_deref()) + &text::warning_note(warning.as_deref()),
            }
        })
    }

    fn shutdown(&self, by_user: bool) {
        if by_user {
            self.close();
        } else {
            self.quit();
        }
    }

    fn status_text(&self) -> String {
        let mut out = String::new();
        let st = self.status();
        let _ = writeln!(out, "Document: {}", Document::display_path(self));
        let _ = writeln!(out, "User is on page {}/{}", st.current_page, st.page_count);
        let _ = writeln!(out, "Queued comments: {}", st.pending);
        let _ = writeln!(
            out,
            "Compiles: {}",
            if st.source.is_none() {
                "n/a (PDF is watched, not compiled by pdfnotator)"
            } else if st.compile_error.is_some() {
                "NO"
            } else {
                "yes"
            }
        );
        out.push_str(&text::compile_note(st.compile_error.as_deref()));
        out.push_str(&text::warning_note(st.compile_warning.as_deref()));
        out
    }
}

impl App for Session {
    type Doc = Document;

    fn spec(&self) -> &'static AppSpec {
        &SPEC
    }

    fn resolve(&self, path: Option<&str>) -> Result<Arc<Document>, String> {
        Session::resolve(self, path)
    }

    /// Reopen an existing file (pdfnotator was restarted, or the tab closed
    /// by a crash), so the agent's loop survives instead of failing with
    /// "not open".
    fn reopen<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Option<Arc<Document>>, String>> {
        let (session, raw) = (self.this(), path.to_owned());
        Box::pin(async move {
            let Some(session) = session else {
                return Ok(None);
            };
            tokio::task::spawn_blocking(move || {
                let Ok(normalized) = paths::normalize(&raw) else {
                    return Ok(None);
                };
                if !normalized.is_file() {
                    return Ok(None);
                }
                session.open(&raw, None).map(|(doc, _)| Some(doc))
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn documents(&self) -> Vec<Arc<Document>> {
        Session::documents(self)
    }

    fn call<'a>(
        &'a self,
        _ctx: CallCtx<'a>,
        name: &'a str,
        args: Value,
    ) -> BoxFuture<'a, Result<Vec<Value>, String>> {
        let session = self.this();
        Box::pin(async move {
            match name {
                "open_pdf" => match session {
                    Some(session) => tools::open_pdf(&session, &args).await,
                    None => Err("pdfnotator is shutting down".into()),
                },
                _ => Err(format!("unknown tool: {name}")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use nitkit::protocol::{Request, STATELESS_VERSION};
    use nitkit::testkit::assert_conformance;
    use nitkit::text::{closed_note, quit_note};
    use nitkit::{McpServer, tasks};

    use super::*;
    use crate::events::{RecordingSink, name};
    use crate::feedback::{FeedbackKind, item};

    /// `tools/call` through the core's server; the result (or the error).
    async fn call(server: &Arc<McpServer<Session>>, client: Option<&str>, params: &Value) -> Value {
        let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        let resp = server.handle(client, &msg).await.unwrap();
        resp.get("result").cloned().unwrap_or(resp)
    }

    fn result_text(v: &Value) -> String {
        v["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The agent surface is byte for byte what pdfnotator 0.11.1 had before it
    /// used nitkit: tool definitions (with and without the tasks
    /// extension), instructions, prompts and the notes ending a wait.
    #[test]
    fn spec_matches_previous_behaviour() {
        const FIXTURE: &str = include_str!("../tests/fixtures/agent-surface-0.11.1.json");
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let exchanges: Vec<Value> = fixture["exchanges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let req = Request::parse(&e["request"]).unwrap();
                json!({ "request": e["request"], "response": nitkit::answer_static(&SPEC, &req).unwrap() })
            })
            .collect();
        let surface = json!({
            "exchanges": exchanges,
            "quit_note": quit_note(&SPEC, "/d/a.typ"),
            "closed_note": closed_note(&SPEC, "/d/a.typ"),
        });
        // only the version may differ from 0.11.1
        let actual = (serde_json::to_string_pretty(&surface).unwrap() + "\n").replace(
            &format!("\"version\": \"{}\"", env!("CARGO_PKG_VERSION")),
            "\"version\": \"0.11.1\"",
        );
        // Git may check the fixture out with CRLF on Windows
        assert_eq!(actual, FIXTURE.replace("\r\n", "\n"));
    }

    #[test]
    fn spec_is_valid() {
        assert_eq!(SPEC.validate(), Ok(()));
    }

    /// pdfnotator's own results, checked against the official MCP schema as
    /// strict clients such as opencode do.
    #[tokio::test]
    async fn results_match_the_mcp_schema() {
        const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        let dir = tempfile::tempdir().unwrap();
        let file = pdf(&dir, "a.pdf");
        let path = file.to_str().unwrap();
        let rpc = |name: &str, arguments: Value| {
            let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                "name": name,
                "arguments": arguments,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": STATELESS_VERSION,
                    "io.modelcontextprotocol/clientInfo": { "name": "strict-client", "version": "1" },
                    tasks::META_CAPABILITIES: { "elicitation": { "form": {} } },
                },
            } });
            let server = server.clone();
            async move { server.handle(Some("agent"), &msg).await.unwrap() }
        };
        let check = |r: &Value| {
            assert_conformance(r, "CallToolResultResponse");
            assert_eq!(r["result"]["isError"], false, "{r}");
        };

        check(&rpc("open_pdf", json!({ "path": path })).await);

        let mut area = item("c1");
        area.kind = FeedbackKind::Area;
        area.rect = Some([0.1, 0.2, 0.3, 0.4]);
        area.image = Some(PNG.into());
        area.preview = Some(PNG.into());
        session.documents()[0].submit(vec![area]);
        let r = rpc("wait_for_feedback", json!({ "path": path, "timeout_seconds": 0 })).await;
        check(&r);
        let content = r["result"]["content"].as_array().unwrap();
        assert!(content.iter().any(|c| c["type"] == "image"), "{r}");

        check(
            &rpc(
                "reply",
                json!({ "path": path, "message": "done", "resolved_ids": ["c1"] }),
            )
            .await,
        );
        check(&rpc("viewer_status", json!({ "path": path })).await);
    }

    fn pdf(dir: &tempfile::TempDir, file: &str) -> PathBuf {
        let p = dir.path().join(file);
        std::fs::write(&p, b"%PDF").unwrap();
        p.canonicalize().unwrap()
    }

    #[tokio::test]
    async fn open_wait_reply_cycle() {
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        let sink = Arc::new(RecordingSink::default());
        session.set_sink(sink.clone());
        let dir = tempfile::tempdir().unwrap();
        let file = pdf(&dir, "x.pdf");

        let r = call(
            &server,
            Some("a"),
            &json!({ "name": "open_pdf", "arguments": { "path": file } }),
        )
        .await;
        assert_eq!(r["isError"], false, "{r}");
        assert!(result_text(&r).contains(&format!("wait_for_feedback with path \"{}\"", file.display())));

        session.documents()[0].submit(vec![item("c1")]);
        let r = call(
            &server,
            Some("a"),
            &json!({ "name": "wait_for_feedback", "arguments": { "timeout_seconds": 0, "path": file } }),
        )
        .await;
        assert!(result_text(&r).contains("[c1] general"));

        let args = json!({ "name": "reply", "arguments": { "message": "done", "resolved_ids": ["c1"] } });
        let r = call(&server, Some("a"), &args).await;
        assert!(result_text(&r).contains("Shown to the user"));
        let msg = sink.last(name::AGENT_MESSAGE).unwrap();
        assert_eq!(msg["resolved"], json!(["c1"]));
        assert_eq!(msg["doc"], session.documents()[0].id);
    }

    #[tokio::test]
    async fn two_agents_two_documents() {
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (pdf(&dir, "a.pdf"), pdf(&dir, "b.pdf"));
        call(
            &server,
            Some("one"),
            &json!({ "name": "open_pdf", "arguments": { "path": a } }),
        )
        .await;
        call(
            &server,
            Some("two"),
            &json!({ "name": "open_pdf", "arguments": { "path": b } }),
        )
        .await;
        let docs = session.documents();
        docs[0].submit(vec![item("c1")]);
        docs[1].submit(vec![item("c2")]);

        let wait = |p: &PathBuf| json!({ "name": "wait_for_feedback", "arguments": { "timeout_seconds": 0, "path": p } });
        // chats sharing one connection ("same") still reach their own document
        assert!(result_text(&call(&server, Some("same"), &wait(&b)).await).contains("[c2]"));
        assert!(result_text(&call(&server, Some("same"), &wait(&a)).await).contains("[c1]"));

        // without a path there is no guessing, not even for the agent that opened a document
        let no_path = json!({ "name": "wait_for_feedback", "arguments": { "timeout_seconds": 0 } });
        let r = call(&server, Some("one"), &no_path).await;
        assert_eq!(r["isError"], true);
        assert!(result_text(&r).contains("pass `path`"));

        let r = call(
            &server,
            None,
            &json!({ "name": "viewer_status", "arguments": { "path": a } }),
        )
        .await;
        let status = result_text(&r);
        assert!(status.contains("Open documents (2)"), "{status}");
        assert!(status.contains(&format!("Document: {}", a.display())), "{status}");
    }

    #[tokio::test]
    async fn a_restarted_viewer_reopens_the_document() {
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        let dir = tempfile::tempdir().unwrap();
        let file = pdf(&dir, "x.pdf");
        // pdfnotator was restarted: the agent still waits with the path it got from open_pdf
        assert!(session.documents().is_empty());
        let wait =
            json!({ "name": "wait_for_feedback", "arguments": { "path": file, "timeout_seconds": 0 } });
        let r = call(&server, Some("a"), &wait).await;
        assert_eq!(r["isError"], false, "{r}");
        assert!(result_text(&r).contains("Keep waiting"), "{r}");
        assert!(result_text(&r).contains(&format!("path \"{}\"", file.display())));
        assert_eq!(session.documents().len(), 1, "the tab is back");

        let missing = dir.path().join("gone.pdf");
        let r = call(
            &server,
            Some("a"),
            &json!({ "name": "wait_for_feedback", "arguments": { "path": missing, "timeout_seconds": 0 } }),
        )
        .await;
        assert_eq!(r["isError"], true, "a missing file is not reopened");
    }

    #[tokio::test]
    async fn quitting_the_app_does_not_end_the_review() {
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        let dir = tempfile::tempdir().unwrap();
        let file = pdf(&dir, "x.pdf");
        call(
            &server,
            Some("a"),
            &json!({ "name": "open_pdf", "arguments": { "path": file } }),
        )
        .await;
        let doc = session.documents()[0].clone();
        let waiter = {
            let (server, file) = (server.clone(), file.clone());
            tokio::spawn(async move {
                let wait = json!({ "name": "wait_for_feedback", "arguments": { "path": file } });
                call(&server, Some("a"), &wait).await
            })
        };
        while doc.channel.listeners() == 0 {
            tokio::task::yield_now().await;
        }
        server.shutdown(false); // app quits (update, signal, logout)
        let text = result_text(&waiter.await.unwrap());
        assert!(
            text.contains("was quit") && text.contains("Call wait_for_feedback again"),
            "{text}"
        );
        assert!(!text.contains("stop calling"), "{text}");
    }

    #[tokio::test]
    async fn another_agent_taking_over_is_reported() {
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        server.set_agent_name("cli", "GitHub Copilot CLI");
        let dir = tempfile::tempdir().unwrap();
        let file = pdf(&dir, "x.pdf");
        call(
            &server,
            Some("vscode"),
            &json!({ "name": "open_pdf", "arguments": { "path": file } }),
        )
        .await;
        let doc = session.documents()[0].clone();
        let wait = json!({ "name": "wait_for_feedback", "arguments": { "path": file } });
        let first = {
            let (server, wait) = (server.clone(), wait.clone());
            tokio::spawn(async move { call(&server, Some("vscode"), &wait).await })
        };
        while doc.channel.listeners() == 0 {
            tokio::task::yield_now().await;
        }
        let second = {
            let (server, wait) = (server.clone(), wait.clone());
            tokio::spawn(async move { call(&server, Some("cli"), &wait).await })
        };
        let text = result_text(&first.await.unwrap());
        assert!(text.contains("GitHub Copilot CLI is now waiting"), "{text}");
        assert!(text.contains("Stop calling wait_for_feedback"), "{text}");
        assert_eq!(doc.status().agents, vec!["GitHub Copilot CLI".to_owned()]);
        doc.submit(vec![item("c1")]);
        assert!(result_text(&second.await.unwrap()).contains("[c1]"));
        assert_eq!(doc.status().agents, Vec::<String>::new());
    }

    #[tokio::test]
    async fn details_are_available_after_delivery() {
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        let dir = tempfile::tempdir().unwrap();
        let file = pdf(&dir, "x.pdf");
        call(
            &server,
            Some("a"),
            &json!({ "name": "open_pdf", "arguments": { "path": file } }),
        )
        .await;
        let mut long = item("c9");
        long.quote = Some("lorem ".repeat(200));
        long.context = Some("intro lorem outro".into());
        session.documents()[0].submit(vec![long]);

        let wait = json!({ "name": "wait_for_feedback", "arguments": { "timeout_seconds": 0 } });
        let compact = result_text(&call(&server, Some("a"), &wait).await);
        assert!(compact.contains("get_comments") && !compact.contains("intro lorem outro"));

        let get = json!({ "name": "get_comments", "arguments": { "ids": ["c9", "c404"] } });
        let full = result_text(&call(&server, Some("a"), &get).await);
        assert!(full.matches("lorem").count() >= 200);
        assert!(full.contains("intro lorem outro"));
        assert!(full.contains("Unknown ids: [\"c404\"]"));

        let r = call(
            &server,
            Some("a"),
            &json!({ "name": "get_comments", "arguments": {} }),
        )
        .await;
        assert_eq!(r["isError"], true);
    }

    #[tokio::test]
    async fn closed_document_ends_the_loop() {
        let session = Session::new(0);
        let server = McpServer::new(session.clone());
        let dir = tempfile::tempdir().unwrap();
        let file = pdf(&dir, "x.pdf");
        call(
            &server,
            Some("a"),
            &json!({ "name": "open_pdf", "arguments": { "path": file } }),
        )
        .await;
        let doc = session.documents()[0].clone();
        let waiter = {
            let server = server.clone();
            tokio::spawn(async move {
                call(
                    &server,
                    Some("a"),
                    &json!({ "name": "wait_for_feedback", "arguments": {} }),
                )
                .await
            })
        };
        while doc.channel.listeners() == 0 {
            tokio::task::yield_now().await;
        }
        session.close(doc.id);
        assert!(result_text(&waiter.await.unwrap()).contains("stop calling wait_for_feedback"));
    }

    #[tokio::test]
    async fn tool_errors_are_reported_in_result() {
        let server = McpServer::new(Session::new(0));
        let r = call(&server, None, &json!({ "name": "open_pdf", "arguments": {} })).await;
        assert_eq!(r["isError"], true);
        let r = call(
            &server,
            None,
            &json!({ "name": "open_pdf", "arguments": { "path": "relative.pdf" } }),
        )
        .await;
        assert!(result_text(&r).contains("absolute"));
        let r = call(
            &server,
            None,
            &json!({ "name": "wait_for_feedback", "arguments": {} }),
        )
        .await;
        assert!(result_text(&r).contains("No document is open"));
        let r = call(&server, None, &json!({ "name": "frobnicate" })).await;
        assert!(
            r["error"]["message"].as_str().unwrap().contains("unknown tool"),
            "{r}"
        );
    }
}
