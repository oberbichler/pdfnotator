//! Model Context Protocol (JSON-RPC 2.0) handling, transport independent.
//!
//! Used by the streamable-HTTP endpoint ([`crate::http`]) and the stdio bridge
//! ([`crate::bridge`]). Requests that do not need a running viewer are answered
//! by [`handle_static`], so the bridge can reply without launching the app.

#[cfg(test)]
mod conformance;
pub mod tasks;
pub mod text;
mod tools;

use std::sync::Arc;

use serde_json::{Value, json};

use crate::session::Session;

/// Protocol revisions this server speaks, newest first.
pub const PROTOCOL_VERSIONS: &[&str] = &[
    STATELESS_VERSION,
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];
/// Revisions negotiated with `initialize` (all before 2026-07-28).
const INITIALIZE_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Revision used when the client asks for one we don't know.
const FALLBACK_VERSION: &str = "2025-06-18";
/// From this revision on there is no `initialize`: every request names its
/// version, client and capabilities in `_meta`, and results carry `resultType`.
pub const STATELESS_VERSION: &str = "2026-07-28";
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC error codes.
pub mod code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const HEADER_MISMATCH: i64 = -32020;
    pub const MISSING_REQUIRED_CLIENT_CAPABILITY: i64 = -32021;
    pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
}

/// Result of a JSON-RPC method: a result value or `(code, message)`.
pub type RpcResult = Result<Value, (i64, String)>;

/// Build a JSON-RPC response object.
pub fn response(id: Value, result: RpcResult) -> Value {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    }
}

/// A JSON-RPC error response with `data`.
pub fn error_response(id: Value, code: i64, message: &str, data: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message, "data": data } })
}

/// The protocol version a 2026-07-28+ request names in its `_meta`.
pub fn request_version(params: &Value) -> Option<&str> {
    params.get("_meta")?.get(META_VERSION)?.as_str()
}

/// A request as far as routing is concerned.
#[derive(Debug)]
pub struct Request {
    pub id: Value,
    pub method: String,
    pub params: Value,
}

impl Request {
    /// Parse a message. Returns `None` for notifications and responses (no reply needed).
    pub fn parse(msg: &Value) -> Option<Self> {
        let id = msg.get("id")?.clone();
        let method = msg.get("method")?.as_str()?.to_owned();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
        Some(Self { id, method, params })
    }
}

/// The agent's display name (`clientInfo.title`, else `clientInfo.name`) from
/// `initialize` params or, since 2026-07-28, any request's `_meta`; reduced to
/// printable ASCII so it fits in a header.
pub fn client_name(params: &Value) -> Option<String> {
    let info = params
        .get("clientInfo")
        .or_else(|| params.get("_meta")?.get(META_CLIENT))?;
    let raw = ["title", "name"]
        .iter()
        .filter_map(|k| info.get(*k).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())?;
    let name: String = raw
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(60)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn capabilities() -> Value {
    json!({
        "tools": { "listChanged": false },
        "prompts": { "listChanged": false },
        "extensions": { tasks::EXTENSION: {} },
    })
}

fn server_info() -> Value {
    json!({ "name": "pdfnotator", "title": "PDFnotator", "version": env!("CARGO_PKG_VERSION") })
}

/// `-32022` if the request names a protocol version we don't speak.
fn version_error(req: &Request) -> Option<Value> {
    let requested = request_version(&req.params)?;
    if PROTOCOL_VERSIONS.contains(&requested) {
        return None;
    }
    Some(error_response(
        req.id.clone(),
        code::UNSUPPORTED_PROTOCOL_VERSION,
        "Unsupported protocol version",
        json!({ "supported": PROTOCOL_VERSIONS, "requested": requested }),
    ))
}

/// `-32600` for a request with `"id": null`, `-32602` for a 2026-07-28
/// request without `clientCapabilities` in `_meta` or a call of an unknown tool.
fn invalid(req: &Request) -> Option<Value> {
    let error = |code, message: String| Some(response(req.id.clone(), Err((code, message))));
    if req.id.is_null() {
        // error responses carry no id when the request's id is unusable
        return Some(json!({ "jsonrpc": "2.0", "error": {
            "code": code::INVALID_REQUEST, "message": "request id must not be null" } }));
    }
    if request_version(&req.params) == Some(STATELESS_VERSION)
        && !req
            .params
            .pointer("/_meta")
            .and_then(|m| m.get(tasks::META_CAPABILITIES))
            .is_some_and(Value::is_object)
    {
        return error(
            code::INVALID_PARAMS,
            format!("_meta is missing {}", tasks::META_CAPABILITIES),
        );
    }
    if req.method == "tools/call" {
        let name = req.params.get("name").and_then(Value::as_str);
        if !name.is_some_and(tools::exists) {
            return error(
                code::INVALID_PARAMS,
                format!("unknown tool: {}", name.unwrap_or("(none)")),
            );
        }
    }
    None
}

/// How long clients may cache list results (they only change with an update).
const LIST_TTL_MS: u64 = 3_600_000;

/// Build the response; 2026-07-28 results carry `resultType` and the server's
/// identity in `_meta`, and list results the cache hints `ttlMs` and
/// `cacheScope` (required by clients that validate strictly, e.g. opencode).
pub fn reply(req: &Request, result: RpcResult) -> Value {
    let stateless = request_version(&req.params) == Some(STATELESS_VERSION);
    let result = result.map(|mut v| {
        if stateless && let Some(obj) = v.as_object_mut() {
            obj.entry("resultType").or_insert_with(|| "complete".into());
            if let Some(meta) = obj.entry("_meta").or_insert_with(|| json!({})).as_object_mut() {
                meta.entry(META_SERVER).or_insert_with(server_info);
            }
            let scope = match req.method.as_str() {
                // the tool list depends on the client's capabilities (tasks)
                "tools/list" => Some("private"),
                "prompts/list" | "resources/list" | "resources/templates/list" => Some("public"),
                _ => None,
            };
            if let Some(scope) = scope {
                obj.entry("ttlMs").or_insert_with(|| LIST_TTL_MS.into());
                obj.entry("cacheScope").or_insert_with(|| scope.into());
            }
        }
        v
    });
    response(req.id.clone(), result)
}

/// Answer a request that needs no viewer (or has an unsupported version).
/// `None` = needs the viewer.
pub fn answer_static(req: &Request) -> Option<Value> {
    version_error(req)
        .or_else(|| invalid(req))
        .or_else(|| handle_static(&req.method, &req.params).map(|r| reply(req, r)))
}

/// Handle methods that don't need the viewer. `None` = not a static method.
pub fn handle_static(method: &str, params: &Value) -> Option<RpcResult> {
    let result = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let version = INITIALIZE_VERSIONS
                .iter()
                .find(|v| **v == requested)
                .copied()
                .unwrap_or(FALLBACK_VERSION);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": capabilities(),
                "serverInfo": server_info(),
                "instructions": text::INSTRUCTIONS,
            }))
        }
        "server/discover" => Ok(json!({
            "supportedVersions": PROTOCOL_VERSIONS,
            "capabilities": capabilities(),
            "instructions": text::INSTRUCTIONS,
            "ttlMs": 3_600_000,
            "cacheScope": "public",
            "_meta": { META_SERVER: server_info() },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::definitions_for(params) })),
        "prompts/list" => Ok(json!({ "prompts": [text::review_prompt_definition()] })),
        "prompts/get" => text::review_prompt(params),
        "resources/list" => Ok(json!({ "resources": [] })),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
        _ => return None,
    };
    Some(result)
}

/// Handle one JSON-RPC message from the agent session `client`.
/// Returns `None` when no response is due.
pub async fn handle(session: &Arc<Session>, client: Option<&str>, msg: &Value) -> Option<Value> {
    if msg.get("id").is_none() && msg.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
    {
        if let Some(request_id) = msg.pointer("/params/requestId") {
            session.cancel_call(client, request_id);
        }
        return None;
    }
    let req = Request::parse(msg)?;
    if let Some(resp) = answer_static(&req) {
        return Some(resp);
    }
    let result = match req.method.as_str() {
        "tools/call" if tools::runs_as_task(&req.params) => Ok(start_task(session, client, &req.params)),
        "tools/call" => {
            let call = session.begin_call(client, &req.id);
            Ok(tools::call(session, client, &req.params, &call.cancel).await)
        }
        "tasks/get" | "tasks/update" | "tasks/cancel" => return Some(task_request(session, &req)),
        _ => Err((
            code::METHOD_NOT_FOUND,
            format!("method not found: {}", req.method),
        )),
    };
    Some(reply(&req, result))
}

/// Run a long tool call as a task and return its `CreateTaskResult`.
fn start_task(session: &Arc<Session>, client: Option<&str>, params: &Value) -> Value {
    let params = tools::task_params(params);
    let (id, cancel, created) = session.tasks.create(tools::task_duration(&params));
    let (session, client) = (session.clone(), client.map(str::to_owned));
    tokio::spawn(async move {
        let work = tools::call_delivering(&session, client.as_deref(), &params, &cancel);
        tokio::pin!(work);
        // a client that stopped polling (crashed, restarted) must not keep the
        // wait, which would take the user's next comments
        let (mut result, delivery) = loop {
            tokio::select! {
                r = &mut work => break r,
                () = tokio::time::sleep(tasks::ABANDONED / 6) => {
                    if session.tasks.idle(&id).is_some_and(|idle| idle > tasks::ABANDONED) {
                        session.tasks.cancel(&id);
                    }
                }
            }
        };
        result["resultType"] = "complete".into();
        let requeue = delivery.map(|(doc, items)| Box::new(move || doc.requeue(items)) as tasks::Requeue);
        if let Some(settled) = session.tasks.complete(&id, result, requeue) {
            tokio::select! {
                () = settled.notified() => {}
                () = tokio::time::sleep(tasks::UNFETCHED) => {
                    session.tasks.release_unfetched(&id);
                }
            }
        }
    });
    created
}

/// `tasks/get`, `tasks/update` and `tasks/cancel`.
fn task_request(session: &Session, req: &Request) -> Value {
    if !tasks::declared(&req.params) {
        return tasks::missing_capability(req.id.clone());
    }
    let id = tasks::task_id(&req.params).unwrap_or_default();
    let known = match req.method.as_str() {
        "tasks/get" => match session.tasks.get(id) {
            Some(task) => return reply(req, Ok(task)),
            None => false,
        },
        // a task that finished first is acknowledged too: cancelling is eventually consistent
        "tasks/cancel" => session.tasks.cancel(id) != tasks::Cancel::Unknown,
        // wait_for_feedback never asks for input; nothing to update
        _ => session.tasks.contains(id),
    };
    let result = if known {
        Ok(json!({}))
    } else {
        Err((
            code::INVALID_PARAMS,
            format!("task {id:?} not found (unknown or expired)"),
        ))
    };
    reply(req, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(method: &str, params: Value) -> Value {
        handle_static(method, &params).unwrap().unwrap()
    }

    #[test]
    fn reads_the_client_name() {
        let named = |info: Value| client_name(&json!({ "clientInfo": info }));
        assert_eq!(
            named(json!({ "name": "copilot", "title": "GitHub Copilot" })).as_deref(),
            Some("GitHub Copilot")
        );
        assert_eq!(
            named(json!({ "name": "claude-code" })).as_deref(),
            Some("claude-code")
        );
        assert_eq!(
            named(json!({ "name": "Visual Studio Code ✓" })).as_deref(),
            Some("Visual Studio Code")
        );
        assert_eq!(named(json!({ "name": " " })), None);
        assert_eq!(client_name(&json!({})), None);
    }

    #[test]
    fn negotiates_protocol_version() {
        assert_eq!(
            call("initialize", json!({ "protocolVersion": "2025-03-26" }))["protocolVersion"],
            "2025-03-26"
        );
        assert_eq!(
            call("initialize", json!({ "protocolVersion": "1999-01-01" }))["protocolVersion"],
            FALLBACK_VERSION
        );
        let init = call("initialize", json!({}));
        assert!(
            init["instructions"]
                .as_str()
                .unwrap()
                .contains("open in pdfnotator")
        );
        assert!(init["capabilities"]["prompts"].is_object());
    }

    #[test]
    fn lists_tools_with_schemas() {
        let tools = call("tools/list", json!({}));
        let names: Vec<_> = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "open_pdf",
                "wait_for_feedback",
                "get_comments",
                "reply",
                "viewer_status"
            ]
        );
        for tool in tools["tools"].as_array().unwrap() {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        }
    }

    #[test]
    fn review_prompt_uses_file_argument() {
        let p = call(
            "prompts/get",
            json!({ "name": "review", "arguments": { "file": "/a/b.typ" } }),
        );
        assert!(
            p["messages"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("`/a/b.typ`")
        );
        let p = call("prompts/get", json!({ "name": "review" }));
        assert!(
            p["messages"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("the Typst document")
        );
        assert!(
            handle_static("prompts/get", &json!({ "name": "nope" }))
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn notifications_and_responses_are_not_requests() {
        assert!(
            Request::parse(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none()
        );
        assert!(Request::parse(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} })).is_none());
    }

    #[tokio::test]
    async fn unknown_method_is_an_error() {
        let s = Session::new(0);
        let r = handle(&s, None, &json!({ "jsonrpc": "2.0", "id": 7, "method": "nope" }))
            .await
            .unwrap();
        assert_eq!(r["id"], 7);
        assert_eq!(r["error"]["code"], code::METHOD_NOT_FOUND);
    }

    /// Open a PDF for `client` and start a blocking `wait_for_feedback` as request `id`.
    async fn start_wait(
        s: &Arc<Session>,
        client: &'static str,
        id: i64,
    ) -> tokio::task::JoinHandle<Option<Value>> {
        let before = s.documents()[0].feedback.waits_started();
        let task = tokio::spawn({
            let s = s.clone();
            async move {
                let msg = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": "wait_for_feedback", "arguments": {} } });
                handle(&s, Some(client), &msg).await
            }
        });
        while s.documents()[0].feedback.waits_started() == before {
            tokio::task::yield_now().await;
        }
        task
    }

    /// All text blocks of a tool result, joined.
    fn text_of(v: &Value) -> String {
        let blocks = v["result"]["content"].as_array().cloned().unwrap_or_default();
        blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Regression: a cancelled wait used to keep listening and swallow the next comments.
    #[tokio::test]
    async fn cancelled_wait_stops_and_keeps_comments_for_the_next_call() {
        let s = Session::new(0);
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        s.open(pdf.to_str().unwrap(), None).unwrap();
        let doc = s.documents()[0].clone();

        let waiting = start_wait(&s, "agent", 1).await;
        // another client cannot cancel it
        let cancel = |client| {
            let s = s.clone();
            async move {
                let msg = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1 } });
                assert!(handle(&s, Some(client), &msg).await.is_none());
            }
        };
        cancel("someone-else").await;
        assert_eq!(doc.feedback.listeners(), 1);
        cancel("agent").await;
        assert_eq!(text_of(&waiting.await.unwrap().unwrap()), "Cancelled.");
        assert_eq!(doc.feedback.listeners(), 0);

        doc.submit(vec![crate::feedback::item("c1")]);
        let next = start_wait(&s, "agent", 2).await;
        assert!(text_of(&next.await.unwrap().unwrap()).contains("[c1]"));
    }

    fn meta(tasks: bool) -> Value {
        let caps = if tasks {
            json!({ "extensions": { tasks::EXTENSION: {} } })
        } else {
            json!({})
        };
        json!({
            "io.modelcontextprotocol/protocolVersion": STATELESS_VERSION,
            "io.modelcontextprotocol/clientInfo": { "name": "claude-code", "version": "1" },
            tasks::META_CAPABILITIES: caps,
        })
    }

    #[test]
    fn discovery_advertises_tasks_and_versions() {
        let req = Request::parse(&json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover",
            "params": { "_meta": meta(false) } }))
        .unwrap();
        let r = answer_static(&req).unwrap();
        assert_eq!(r["result"]["resultType"], "complete");
        assert_eq!(r["result"]["supportedVersions"][0], STATELESS_VERSION);
        assert!(r["result"]["capabilities"]["extensions"][tasks::EXTENSION].is_object());
        // initialize-based clients never get the stateless revision
        assert_eq!(
            call("initialize", json!({ "protocolVersion": STATELESS_VERSION }))["protocolVersion"],
            FALLBACK_VERSION
        );
        // older clients' results stay as they were
        assert!(call("tools/list", json!({})).get("resultType").is_none());
        assert_eq!(
            client_name(&json!({ "_meta": meta(false) })).as_deref(),
            Some("claude-code")
        );
    }

    #[test]
    fn marks_the_wait_as_task_only_for_clients_that_declare_tasks() {
        let support = |tasks: bool| {
            let tools = call("tools/list", json!({ "_meta": meta(tasks) }));
            let tools = tools["tools"].as_array().unwrap().clone();
            let marked: Vec<_> = tools.iter().filter(|t| t.get("execution").is_some()).collect();
            assert!(marked.len() <= 1);
            marked
                .first()
                .map(|t| (t["name"].clone(), t["execution"]["taskSupport"].clone()))
        };
        assert_eq!(
            support(true),
            Some((json!("wait_for_feedback"), json!("required")))
        );
        assert_eq!(support(false), None);
    }

    #[test]
    fn list_results_carry_cache_hints_for_stateless_clients() {
        for (method, scope) in [
            ("tools/list", "private"),
            ("prompts/list", "public"),
            ("resources/list", "public"),
            ("resources/templates/list", "public"),
        ] {
            let req = Request::parse(&json!({ "jsonrpc": "2.0", "id": 1, "method": method,
                "params": { "_meta": meta(false) } }))
            .unwrap();
            let r = answer_static(&req).unwrap();
            assert_eq!(r["result"]["ttlMs"], LIST_TTL_MS, "{method}");
            assert_eq!(r["result"]["cacheScope"], scope, "{method}");
        }
        // older clients' results stay as they were
        assert!(call("tools/list", json!({})).get("cacheScope").is_none());
    }

    #[test]
    fn rejects_unknown_protocol_versions() {
        let req = Request::parse(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list",
            "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": "2099-01-01" } } }))
        .unwrap();
        let r = answer_static(&req).unwrap();
        assert_eq!(r["error"]["code"], code::UNSUPPORTED_PROTOCOL_VERSION);
        assert_eq!(r["error"]["data"]["requested"], "2099-01-01");
    }

    #[tokio::test]
    async fn wait_runs_as_a_task_for_clients_that_declare_it() {
        let s = Session::new(0);
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        s.open(pdf.to_str().unwrap(), None).unwrap();
        let doc = s.documents()[0].clone();
        let rpc = |method: &str, params: Value| {
            let s = s.clone();
            let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            async move { handle(&s, Some("agent"), &msg).await.unwrap() }
        };
        let wait =
            |tasks: bool| json!({ "name": "wait_for_feedback", "arguments": {}, "_meta": meta(tasks) });

        let created = rpc("tools/call", wait(true)).await;
        assert_eq!(created["result"]["resultType"], "task");
        assert_eq!(created["result"]["status"], "working");
        let id = created["result"]["taskId"].as_str().unwrap().to_owned();
        let get = |tasks: bool| json!({ "taskId": id, "_meta": meta(tasks) });

        assert_eq!(
            rpc("tasks/get", get(false)).await["error"]["code"],
            code::MISSING_REQUIRED_CLIENT_CAPABILITY
        );
        assert_eq!(
            rpc("tasks/get", json!({ "taskId": "nope", "_meta": meta(true) })).await["error"]["code"],
            code::INVALID_PARAMS
        );
        while doc.feedback.listeners() == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rpc("tasks/get", get(true)).await["result"]["status"], "working");

        doc.submit(vec![crate::feedback::item("c1")]);
        let done = loop {
            let r = rpc("tasks/get", get(true)).await;
            if r["result"]["status"] != "working" {
                break r;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(done["result"]["status"], "completed");
        assert_eq!(done["result"]["result"]["resultType"], "complete");
        assert!(done["result"]["result"]["content"].to_string().contains("[c1]"));

        // cancelling releases the user's comments for the next wait
        let id = rpc("tools/call", wait(true)).await["result"]["taskId"]
            .as_str()
            .unwrap()
            .to_owned();
        while doc.feedback.listeners() == 0 {
            tokio::task::yield_now().await;
        }
        let cancel = json!({ "taskId": id, "_meta": meta(true) });
        assert_eq!(
            rpc("tasks/cancel", cancel.clone()).await["result"]["resultType"],
            "complete"
        );
        while doc.feedback.listeners() > 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rpc("tasks/get", cancel).await["result"]["status"], "cancelled");
    }

    /// Regression: comments in a task result the client never fetched were lost.
    #[tokio::test]
    async fn comments_of_an_unfetched_task_result_are_not_lost() {
        let s = Session::new(0);
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        s.open(pdf.to_str().unwrap(), None).unwrap();
        let doc = s.documents()[0].clone();
        let rpc = |method: &str, params: Value| {
            let s = s.clone();
            let msg = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            async move { handle(&s, Some("agent"), &msg).await.unwrap() }
        };
        let wait = json!({ "name": "wait_for_feedback", "arguments": {}, "_meta": meta(true) });
        let id = rpc("tools/call", wait.clone()).await["result"]["taskId"]
            .as_str()
            .unwrap()
            .to_owned();
        while doc.feedback.listeners() == 0 {
            tokio::task::yield_now().await;
        }
        doc.submit(vec![crate::feedback::item("c1")]);
        while doc.feedback.listeners() > 0 {
            tokio::task::yield_now().await;
        }
        // the task completed with c1, but the client gives up without fetching it
        let cancel = rpc("tasks/cancel", json!({ "taskId": id, "_meta": meta(true) })).await;
        // acknowledged although the task already finished (eventually consistent)
        assert_eq!(cancel["result"]["resultType"], "complete", "{cancel}");
        let plain = json!({ "name": "wait_for_feedback", "arguments": { "timeout_seconds": 0 } });
        let next = rpc("tools/call", plain).await;
        assert!(text_of(&next).contains("[c1]"), "{next}");
    }

    /// Stress test: concurrent multi-agent task waits, submits, polls and cancels lose no comments.
    #[tokio::test]
    async fn concurrent_multi_agent_stress_preserves_all_comments() {
        let s = Session::new(0);
        let dir = tempfile::tempdir().unwrap();
        let mut docs = Vec::new();
        for i in 0..6 {
            let p = dir.path().join(format!("d{i}.pdf"));
            std::fs::write(&p, b"%PDF").unwrap();
            let path = p.canonicalize().unwrap().to_str().unwrap().to_owned();
            let (doc, _) = s.open(&path, None).unwrap();
            docs.push((path, doc));
        }
        let mut handles = Vec::new();
        for (idx, (path, doc)) in docs.into_iter().enumerate() {
            let s = s.clone();
            handles.push(tokio::spawn(async move {
                let client = format!("agent-{idx}");
                let wait = json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": { "name": "wait_for_feedback", "arguments": { "path": path }, "_meta": meta(true) }
                });
                let first = handle(&s, Some(&client), &wait).await.unwrap();
                let first_id = first["result"]["taskId"].as_str().unwrap().to_owned();
                while doc.feedback.listeners() == 0 {
                    tokio::task::yield_now().await;
                }
                let cancel = json!({
                    "jsonrpc": "2.0", "id": 2, "method": "tasks/cancel",
                    "params": { "taskId": first_id, "_meta": meta(true) }
                });
                let _ = handle(&s, Some(&client), &cancel).await.unwrap();
                while doc.feedback.listeners() > 0 {
                    tokio::task::yield_now().await;
                }

                let second = handle(&s, Some(&client), &wait).await.unwrap();
                let task_id = second["result"]["taskId"].as_str().unwrap().to_owned();
                while doc.feedback.listeners() == 0 {
                    tokio::task::yield_now().await;
                }
                doc.submit(vec![
                    crate::feedback::item(&format!("c{idx}-1")),
                    crate::feedback::item(&format!("c{idx}-2")),
                ]);
                let get = json!({
                    "jsonrpc": "2.0", "id": 3, "method": "tasks/get",
                    "params": { "taskId": task_id, "_meta": meta(true) }
                });
                let done = loop {
                    let r = handle(&s, Some(&client), &get).await.unwrap();
                    if r["result"]["status"] != "working" {
                        break r;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                };
                assert_eq!(done["result"]["status"], "completed");
                let text = done["result"]["result"]["content"].to_string();
                assert!(text.contains(&format!("[c{idx}-1]")), "{text}");
                assert!(text.contains(&format!("[c{idx}-2]")), "{text}");
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        for doc in s.documents() {
            assert_eq!(doc.feedback.listeners(), 0);
            assert_eq!(doc.feedback.len(), 0);
        }
        s.shutdown(false);
    }

    /// Regression: a stale wait that was never cancelled must not take the comments.
    #[tokio::test]
    async fn newer_wait_takes_over_from_a_stale_one() {
        let s = Session::new(0);
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        s.open(pdf.to_str().unwrap(), None).unwrap();
        let doc = s.documents()[0].clone();

        let stale = start_wait(&s, "agent", 1).await;
        let fresh = tokio::spawn({
            let s = s.clone();
            async move {
                let msg = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": { "name": "wait_for_feedback", "arguments": {} } });
                handle(&s, Some("agent"), &msg).await
            }
        });
        assert!(text_of(&stale.await.unwrap().unwrap()).contains("took over"));
        while doc.feedback.waits_started() < 2 {
            tokio::task::yield_now().await;
        }
        doc.submit(vec![crate::feedback::item("c1")]);
        assert!(text_of(&fresh.await.unwrap().unwrap()).contains("[c1]"));
    }

    #[test]
    fn rejects_malformed_requests_without_the_viewer() {
        let answer = |msg: Value| answer_static(&Request::parse(&msg).unwrap()).unwrap();
        let r = answer(json!({ "jsonrpc": "2.0", "id": null, "method": "tools/list" }));
        assert_eq!(r["error"]["code"], code::INVALID_REQUEST);
        assert!(r.get("id").is_none(), "{r}");

        let mut no_caps = meta(false);
        no_caps.as_object_mut().unwrap().remove(tasks::META_CAPABILITIES);
        let r = answer(
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": no_caps } }),
        );
        assert_eq!(r["error"]["code"], code::INVALID_PARAMS, "{r}");

        for params in [
            json!({ "name": "nope" }),
            json!({}),
            json!({ "name": "nope", "_meta": meta(false) }),
        ] {
            let r = answer(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params }));
            assert_eq!(r["error"]["code"], code::INVALID_PARAMS, "{r}");
        }
        // known tools and older clients without _meta go on to the viewer
        let call = Request::parse(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "viewer_status" } }))
        .unwrap();
        assert!(answer_static(&call).is_none());
    }

    #[test]
    fn stateless_results_name_the_server() {
        let req = Request::parse(&json!({ "jsonrpc": "2.0", "id": 1, "method": "prompts/list",
            "params": { "_meta": meta(false) } }))
        .unwrap();
        let r = answer_static(&req).unwrap();
        assert_eq!(r["result"]["_meta"][META_SERVER]["name"], "pdfnotator");
        assert!(call("prompts/list", json!({})).get("_meta").is_none());
    }
}
