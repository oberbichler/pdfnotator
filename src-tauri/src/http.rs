//! Local HTTP server: MCP over streamable HTTP from notator-core on `/mcp`,
//! plus a small REST API on `/api/*`.
//!
//! Only loopback clients are served: the core guards `/mcp`, and the API is
//! guarded with the same layer (`Host` and `Origin` are validated to defend
//! against DNS-rebinding attacks from web pages).

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use notator_core::{McpServer, guard_layer, mcp_router};
use serde::Deserialize;
use serde_json::json;

use crate::session::Session;

type AppState = Arc<Session>;

pub fn router(server: Arc<McpServer<Session>>) -> Router {
    let api = Router::new()
        .route("/api/status", get(status))
        .route("/api/open", post(open))
        .with_state(server.app().clone());
    mcp_router(server).merge(api.layer(guard_layer()))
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
    use axum::http::{HeaderMap, HeaderValue, header};
    use http_body_util::BodyExt;
    use serde_json::Value;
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

    #[tokio::test]
    async fn rejects_foreign_host_and_origin() {
        let app = router(McpServer::new(Session::new(0)));
        let req = axum::http::Request::get("/api/status")
            .header(header::HOST, "evil.com:4747")
            .body(Body::empty());
        assert_eq!(send(&app, req.unwrap()).await.0, StatusCode::FORBIDDEN);

        // the API is merged into the core's router: it needs its own guard
        let req = axum::http::Request::post("/api/open")
            .header(header::HOST, "127.0.0.1:4747")
            .header(header::ORIGIN, "https://evil.com")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "path": "/tmp/x.pdf" }).to_string()));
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
        let app = router(McpServer::new(Session::new(0)));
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
        let app = router(McpServer::new(Session::new(4747)));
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
}
