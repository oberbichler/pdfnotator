//! Local HTTP server: MCP over streamable HTTP (JSON responses) and a small REST API.
//!
//! Only loopback clients are served. `Host` and `Origin` are validated to defend
//! against DNS-rebinding attacks from web pages.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::mcp;
use crate::session::Session;

type AppState = Arc<Session>;

pub fn router(session: Arc<Session>) -> Router {
    Router::new()
        .route(
            "/mcp",
            post(mcp_post)
                // no server-initiated SSE stream; sessions are stateless
                .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
                .delete(|| async { StatusCode::OK }),
        )
        .route("/api/status", get(status))
        .route("/api/open", post(open))
        .layer(middleware::from_fn(guard))
        .with_state(session)
}

/// Reject requests whose `Host` or `Origin` is not loopback, or cross-site browser requests.
async fn guard(req: Request, next: Next) -> Response {
    if !host_ok(req.headers()) || !origin_ok(req.headers()) || cross_site(req.headers()) {
        return (StatusCode::FORBIDDEN, "forbidden: only local clients are allowed").into_response();
    }
    next.run(req).await
}

fn is_loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default() // [::1]:port
    } else if host.matches(':').count() > 1 {
        host // bare IPv6
    } else {
        host.split(':').next().unwrap_or_default() // name[:port]
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

fn host_ok(headers: &HeaderMap) -> bool {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_none_or(is_loopback_host)
}

/// Browsers mark requests a web page makes to us (`<img src=…>`, fetch, forms)
/// as `cross-site`/`same-site`; such requests carry no `Origin` when simple.
fn cross_site(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "cross-site" || v == "same-site")
}

fn origin_ok(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) else {
        return true; // non-browser clients
    };
    if origin.starts_with("vscode-") || origin.starts_with("tauri://") || origin == "null" {
        return true;
    }
    origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .is_some_and(is_loopback_host)
}

/// Header identifying an MCP session (set by us on `initialize`, echoed by clients).
pub const SESSION_HEADER: &str = "mcp-session-id";
/// Agent name sent by the stdio bridge (it answers `initialize` itself).
pub const AGENT_HEADER: &str = "x-pdfnotator-agent";
/// Must match the version in the body of 2026-07-28+ requests.
const VERSION_HEADER: &str = "mcp-protocol-version";
const METHOD_HEADER: &str = "mcp-method";
const NAME_HEADER: &str = "mcp-name";

/// A 2026-07-28 request sent over HTTP by the agent itself. The stdio bridge
/// (which sends `AGENT_HEADER`) is the MCP server towards its agent; its hop
/// to the viewer is internal and keeps the plain JSON-RPC conventions.
fn direct_stateless(headers: &HeaderMap, msg: &Value) -> bool {
    !headers.contains_key(AGENT_HEADER)
        && msg.get("params").and_then(mcp::request_version) == Some(mcp::STATELESS_VERSION)
}

/// What `Mcp-Name` must carry for this request, if anything.
fn expected_name<'a>(method: &str, params: &'a Value) -> Option<&'a str> {
    let key = match method {
        "tools/call" | "prompts/get" => "name",
        "resources/read" => "uri",
        "tasks/get" | "tasks/update" | "tasks/cancel" => "taskId",
        _ => return None,
    };
    params.get(key).and_then(Value::as_str)
}

/// A header value, decoding the `=?base64?…?=` form.
fn decoded(value: &HeaderValue) -> Option<String> {
    use base64::Engine;
    let raw = value.to_str().ok()?;
    match raw.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) {
        Some(b64) => String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64).ok()?).ok(),
        None => Some(raw.to_owned()),
    }
}

/// Reject a request whose MCP headers don't match its body (`-32020`): the
/// version always when sent; for direct 2026-07-28 requests also a missing
/// `MCP-Protocol-Version`, `Mcp-Method` or `Mcp-Name`.
fn header_mismatch(headers: &HeaderMap, msg: &Value) -> Option<Response> {
    let params = msg.get("params")?;
    let body = mcp::request_version(params)?;
    let strict = direct_stateless(headers, msg) && msg.get("id").is_some();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
    let mut checks = vec![(VERSION_HEADER, Some(body.to_owned()))];
    if strict {
        checks.push((METHOD_HEADER, Some(method.to_owned())));
        if let Some(name) = expected_name(method, params) {
            checks.push((NAME_HEADER, Some(name.to_owned())));
        }
    }
    let (header, problem) = checks
        .into_iter()
        .find_map(|(header, want)| match headers.get(header) {
            None if strict => Some((header, "is missing".to_owned())),
            None => None,
            Some(value) => {
                let got = if header == NAME_HEADER {
                    decoded(value)
                } else {
                    value.to_str().ok().map(str::to_owned)
                };
                (got != want).then(|| {
                    (
                        header,
                        format!("does not match the request body ({})", want.unwrap_or_default()),
                    )
                })
            }
        })?;
    let err = mcp::error_response(
        msg.get("id").cloned().unwrap_or(Value::Null),
        mcp::code::HEADER_MISMATCH,
        &format!("Header mismatch: {header} {problem}"),
        json!({ "header": header }),
    );
    Some((StatusCode::BAD_REQUEST, Json(err)).into_response())
}

/// HTTP status of a reply. Direct 2026-07-28 clients get `404` for an unknown
/// method and `400` for every other protocol error; otherwise only version and
/// header errors are `400`.
fn http_status(reply: &Value, direct: bool) -> StatusCode {
    match reply.pointer("/error/code").and_then(Value::as_i64) {
        Some(mcp::code::UNSUPPORTED_PROTOCOL_VERSION | mcp::code::HEADER_MISMATCH) => StatusCode::BAD_REQUEST,
        Some(mcp::code::METHOD_NOT_FOUND) if direct => StatusCode::NOT_FOUND,
        Some(_) if direct => StatusCode::BAD_REQUEST,
        _ => StatusCode::OK,
    }
}

async fn mcp_post(State(session): State<AppState>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    if let Some(resp) = header_mismatch(&headers, &msg) {
        return resp;
    }
    // 2026-07-28 clients have no session: they name themselves in every request
    let meta_name = msg.get("params").and_then(mcp::client_name);
    let client = headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| {
            let name = meta_name.as_deref()?;
            let id = format!("client:{name}");
            session.set_agent_name(&id, name);
            Some(id)
        });
    let client = client.as_deref();
    if let (Some(client), Some(name)) = (client, headers.get(AGENT_HEADER).and_then(|v| v.to_str().ok())) {
        session.set_agent_name(client, name);
    }
    if let Value::Array(batch) = &msg {
        let mut out = Vec::new();
        for m in batch {
            out.extend(mcp::handle(&session, client, m).await);
        }
        return if out.is_empty() {
            StatusCode::ACCEPTED.into_response()
        } else {
            Json(out).into_response()
        };
    }
    let is_init = msg.get("method").and_then(Value::as_str) == Some("initialize");
    let direct = direct_stateless(&headers, &msg);
    match mcp::handle(&session, client, &msg).await {
        None => StatusCode::ACCEPTED.into_response(),
        Some(reply) => {
            let status = http_status(&reply, direct);
            let mut resp = (status, Json(reply)).into_response();
            let id = uuid::Uuid::new_v4().to_string();
            if is_init && let Ok(value) = HeaderValue::from_str(&id) {
                // direct HTTP clients introduce themselves in `initialize`
                if let Some(name) = msg.get("params").and_then(mcp::client_name) {
                    session.set_agent_name(&id, &name);
                }
                resp.headers_mut().insert(SESSION_HEADER, value);
            }
            resp
        }
    }
}

async fn status(State(session): State<AppState>) -> impl IntoResponse {
    Json(session.status())
}

#[derive(Debug, Deserialize)]
struct OpenRequest {
    path: String,
    root: Option<String>,
}

async fn open(State(session): State<AppState>, Json(req): Json<OpenRequest>) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        session.open(&req.path, req.root.as_deref().map(std::path::Path::new))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    match result {
        Ok((doc, opened)) => Json(json!({ "ok": true, "doc": doc.id, "path": opened.pdf })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn send(app: &Router, req: axum::http::Request<Body>) -> (StatusCode, HeaderMap, Value) {
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn rpc(body: &Value) -> axum::http::Request<Body> {
        axum::http::Request::post("/mcp")
            .header(header::HOST, "127.0.0.1:4747")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[test]
    fn loopback_detection() {
        for ok in ["127.0.0.1", "127.0.0.1:4747", "localhost:1", "[::1]:4747", "::1"] {
            assert!(is_loopback_host(ok), "{ok}");
        }
        for bad in [
            "evil.com",
            "evil.com:4747",
            "127.0.0.1.evil.com",
            "localhost.evil.com:80",
        ] {
            assert!(!is_loopback_host(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn rejects_foreign_host_and_origin() {
        let app = router(Session::new(0));
        let req = axum::http::Request::get("/api/status")
            .header(header::HOST, "evil.com:4747")
            .body(Body::empty());
        assert_eq!(send(&app, req.unwrap()).await.0, StatusCode::FORBIDDEN);

        let mut req = rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }));
        req.headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static("https://evil.com"));
        assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN);

        let mut req = rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }));
        req.headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static("http://localhost:1420"));
        assert_eq!(send(&app, req).await.0, StatusCode::OK);

        let mut req = axum::http::Request::get("/api/status")
            .header(header::HOST, "127.0.0.1:4747")
            .body(Body::empty())
            .unwrap();
        req.headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert_eq!(send(&app, req).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn mcp_initialize_notification_and_batch() {
        let app = router(Session::new(0));
        let (st, headers, body) = send(
            &app,
            rpc(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(headers.contains_key("mcp-session-id"));
        assert_eq!(body["result"]["serverInfo"]["name"], "pdfnotator");

        let (st, ..) = send(
            &app,
            rpc(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })),
        )
        .await;
        assert_eq!(st, StatusCode::ACCEPTED);

        let batch = json!([
            { "jsonrpc": "2.0", "id": 1, "method": "ping" },
            { "jsonrpc": "2.0", "method": "notifications/initialized" },
            { "jsonrpc": "2.0", "id": 2, "method": "tools/list" }
        ]);
        let (_, _, body) = send(&app, rpc(&batch)).await;
        assert_eq!(body.as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn rest_open_status_feedback() {
        let session = Session::new(4747);
        let app = router(session.clone());
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("r.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();

        let req = axum::http::Request::post("/api/open")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "path": pdf }).to_string()))
            .unwrap();
        let (st, _, body) = send(&app, req).await;
        assert_eq!(st, StatusCode::OK, "{body}");

        let (_, _, body) = send(
            &app,
            axum::http::Request::get("/api/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(body["port"], 4747);
        assert!(body["documents"][0]["path"].as_str().unwrap().ends_with("r.pdf"));

        let (st, _, _) = send(
            &app,
            axum::http::Request::get("/api/feedback")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        let req = axum::http::Request::post("/api/open")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "path": "/nope.pdf" }).to_string()))
            .unwrap();
        let (st, _, body) = send(&app, req).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(body["ok"], false);
    }

    fn stateless(id: Value, method: &str, params: Value) -> Value {
        let mut params = params;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": mcp::STATELESS_VERSION,
            mcp::tasks::META_CAPABILITIES: {},
        });
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    fn with_headers(body: &Value, headers: &[(&'static str, &str)]) -> axum::http::Request<Body> {
        let mut req = rpc(body);
        for (name, value) in headers {
            req.headers_mut()
                .insert(*name, HeaderValue::from_str(value).unwrap());
        }
        req
    }

    #[tokio::test]
    async fn direct_stateless_requests_must_carry_matching_mcp_headers() {
        let app = router(Session::new(0));
        let list = stateless(json!(1), "tools/list", json!({}));
        let version = ("mcp-protocol-version", mcp::STATELESS_VERSION);

        let (st, _, body) = send(
            &app,
            with_headers(&list, &[version, ("mcp-method", "tools/list")]),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{body}");

        for headers in [
            vec![version],
            vec![("mcp-method", "tools/list")],
            vec![version, ("mcp-method", "prompts/list")],
        ] {
            let (st, _, body) = send(&app, with_headers(&list, &headers)).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{headers:?}");
            assert_eq!(body["error"]["code"], mcp::code::HEADER_MISMATCH, "{headers:?}");
        }

        // Mcp-Name, also in its base64 form
        let call = stateless(json!(2), "tools/call", json!({ "name": "nope" }));
        let base = [version, ("mcp-method", "tools/call")];
        let (st, _, body) = send(&app, with_headers(&call, &base)).await;
        assert_eq!(
            (st, &body["error"]["code"]),
            (StatusCode::BAD_REQUEST, &json!(mcp::code::HEADER_MISMATCH))
        );
        let (st, _, body) = send(
            &app,
            with_headers(&call, &[base[0], base[1], ("mcp-name", "=?base64?bm9wZQ==?=")]),
        )
        .await;
        // headers match; the unknown tool itself is the error
        assert_eq!(
            (st, &body["error"]["code"]),
            (StatusCode::BAD_REQUEST, &json!(mcp::code::INVALID_PARAMS))
        );
    }

    #[tokio::test]
    async fn direct_stateless_errors_use_http_status_codes() {
        let app = router(Session::new(0));
        let version = ("mcp-protocol-version", mcp::STATELESS_VERSION);
        let unknown = stateless(json!(1), "nope/nope", json!({}));
        let (st, _, body) = send(
            &app,
            with_headers(&unknown, &[version, ("mcp-method", "nope/nope")]),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], mcp::code::METHOD_NOT_FOUND);

        let get = stateless(json!(2), "tasks/get", json!({ "taskId": "x" }));
        let (st, _, body) = send(
            &app,
            with_headers(&get, &[version, ("mcp-method", "tasks/get"), ("mcp-name", "x")]),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(
            body["error"]["code"],
            mcp::code::MISSING_REQUIRED_CLIENT_CAPABILITY
        );
    }

    #[tokio::test]
    async fn the_bridge_hop_keeps_plain_json_rpc() {
        let app = router(Session::new(0));
        let unknown = stateless(json!(1), "nope/nope", json!({}));
        let (st, _, body) = send(&app, with_headers(&unknown, &[(AGENT_HEADER, "opencode")])).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["error"]["code"], mcp::code::METHOD_NOT_FOUND);
    }
}
