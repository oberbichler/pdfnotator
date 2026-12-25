//! Responses checked against the official MCP 2026-07-28 JSON schema
//! (`tests/fixtures/mcp-schema-2026-07-28.json`, from
//! github.com/modelcontextprotocol/modelcontextprotocol, `schema/2026-07-28/schema.json`).
//! Strict clients such as opencode validate every result against it.

use std::sync::{Arc, LazyLock};

use serde_json::{Value, json};

use super::{Request, STATELESS_VERSION, answer_static, handle, tasks};
use crate::session::Session;

static SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../tests/fixtures/mcp-schema-2026-07-28.json")).unwrap()
});

/// Fail with the schema errors unless `value` is a valid `definition`.
#[track_caller]
fn assert_valid(definition: &str, value: &Value) {
    let mut schema = SCHEMA.clone();
    assert!(
        schema["$defs"].get(definition).is_some(),
        "no definition {definition}"
    );
    schema["$ref"] = json!(format!("#/$defs/{definition}"));
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(value)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{definition}: {errors:#?}\n{value:#}");
}

fn meta(tasks: bool) -> Value {
    let caps = if tasks {
        json!({ "extensions": { tasks::EXTENSION: {} } })
    } else {
        json!({ "elicitation": { "form": {} } })
    };
    json!({
        "io.modelcontextprotocol/protocolVersion": STATELESS_VERSION,
        "io.modelcontextprotocol/clientInfo": { "name": "strict-client", "version": "1" },
        tasks::META_CAPABILITIES: caps,
    })
}

fn request(id: Value, method: &str, mut params: Value, tasks: bool) -> Value {
    params["_meta"] = meta(tasks);
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn answer(msg: &Value) -> Value {
    answer_static(&Request::parse(msg).unwrap()).unwrap()
}

#[test]
fn static_results_match_the_schema() {
    let review = json!({ "name": "review", "arguments": { "file": "main.typ" } });
    for (method, params, definition) in [
        ("server/discover", json!({}), "DiscoverResultResponse"),
        ("tools/list", json!({}), "ListToolsResultResponse"),
        ("prompts/list", json!({}), "ListPromptsResultResponse"),
        ("prompts/get", review, "GetPromptResultResponse"),
        ("resources/list", json!({}), "ListResourcesResultResponse"),
        (
            "resources/templates/list",
            json!({}),
            "ListResourceTemplatesResultResponse",
        ),
    ] {
        for tasks in [false, true] {
            assert_valid(
                definition,
                &answer(&request(json!(1), method, params.clone(), tasks)),
            );
        }
    }
}

#[test]
fn errors_match_the_schema() {
    let mut old = request(json!(1), "tools/list", json!({}), false);
    old["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
    let version = answer(&old);
    assert_valid("JSONRPCErrorResponse", &version);
    assert_valid("UnsupportedProtocolVersionError", &version);

    let mut no_caps = request(json!(2), "tools/list", json!({}), false);
    no_caps["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove(tasks::META_CAPABILITIES);
    let unknown_tool = request(json!(3), "tools/call", json!({ "name": "nope" }), false);
    for msg in [no_caps, unknown_tool] {
        let r = answer(&msg);
        assert_valid("JSONRPCErrorResponse", &r);
        assert_valid("InvalidParamsError", &r["error"]);
    }

    let null_id = answer(&json!({ "jsonrpc": "2.0", "id": null, "method": "tools/list" }));
    assert_valid("JSONRPCErrorResponse", &null_id);
    assert_valid("InvalidRequestError", &null_id["error"]);
}

#[tokio::test]
async fn viewer_results_match_the_schema() {
    let s = Session::new(0);
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("a.pdf");
    std::fs::write(&pdf, b"%PDF").unwrap();
    s.open(pdf.to_str().unwrap(), None).unwrap();
    let path = pdf.to_str().unwrap();
    let rpc = |msg: Value| {
        let s: Arc<Session> = s.clone();
        async move { handle(&s, Some("agent"), &msg).await.unwrap() }
    };

    for (name, arguments) in [
        ("viewer_status", json!({})),
        ("get_comments", json!({ "path": path })),
        ("wait_for_feedback", json!({ "path": path, "timeout_seconds": 0 })),
        ("get_comments", json!({ "path": "/nowhere/missing.pdf" })),
    ] {
        let msg = request(
            json!(1),
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            false,
        );
        assert_valid("CallToolResultResponse", &rpc(msg).await);
    }

    let unknown = rpc(request(json!(2), "nope/nope", json!({}), false)).await;
    assert_valid("JSONRPCErrorResponse", &unknown);
    assert_valid("MethodNotFoundError", &unknown["error"]);

    // tasks: the extension's results are not in the core schema, but they are results
    let wait = json!({ "name": "wait_for_feedback", "arguments": { "path": path } });
    let created = rpc(request(json!(3), "tools/call", wait, true)).await;
    assert_valid("JSONRPCResultResponse", &created);
    let task = json!({ "taskId": created["result"]["taskId"] });
    for (id, method) in [
        (4, "tasks/get"),
        (5, "tasks/cancel"),
        (6, "tasks/get"),
        (7, "tasks/cancel"),
    ] {
        let r = rpc(request(json!(id), method, task.clone(), true)).await;
        assert_valid("JSONRPCResultResponse", &r);
        assert_valid("Result", &r["result"]);
    }
    let missing = rpc(request(json!(8), "tasks/get", task, false)).await;
    assert_valid("JSONRPCErrorResponse", &missing);
    assert_valid("MissingRequiredClientCapabilityError", &missing);
}

#[test]
fn bridge_results_match_the_schema() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let marker = crate::paths::closed_marker(port);
    std::fs::write(&marker, b"").unwrap();
    let bridge = crate::bridge::Bridge::new(port);
    let msg = request(
        json!(1),
        "tools/call",
        json!({ "name": "get_comments", "arguments": { "path": "/x/a.typ" } }),
        false,
    );
    let r = bridge.forward(&msg.to_string(), json!(1));
    let _ = std::fs::remove_file(&marker);
    assert_valid("CallToolResultResponse", &r);
}
