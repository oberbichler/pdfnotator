//! `pdfnotator --mcp`: stdio MCP server for agents (VS Code Copilot, Copilot CLI,
//! Claude Code, …).
//!
//! Static requests (`initialize`, `server/discover`, `tools/list`, …) are
//! answered locally, so the agent can connect without the viewer running. Only
//! tool calls are forwarded to the viewer's HTTP endpoint; the viewer is
//! launched for the first one. MCP task requests (`tasks/*`) go to a running
//! viewer only: if it was quit, the bridge answers for the tasks it lost.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::mcp::{self, Request};
use crate::paths;

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Timeouts for HTTP requests from the stdio bridge to the viewer.
const FAST_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const FAST_CALL_TIMEOUT: Duration = Duration::from_secs(15);
const NOTIFY_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const NOTIFY_CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// Default TTL for tracked MCP tasks in the bridge if the viewer did not specify `ttlMs`.
const DEFAULT_TASK_TTL: Duration = Duration::from_mins(20);
/// How often a running tool call reports progress (when the client asked for
/// it): clients that reset their timeout on progress keep long waits alive.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(15);

/// Run the bridge on stdin/stdout until stdin closes.
pub fn run(port: u16) {
    let bridge = Arc::new(Bridge::new(port));
    let stdout = Arc::new(Mutex::new(std::io::stdout()));
    let write = move |v: &Value| {
        let mut out = stdout.lock().unwrap();
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        bridge.note_client(&line);
        match Bridge::route(&line) {
            Route::Done(Some(resp)) => write(&resp),
            Route::Done(None) => {}
            Route::Task(req) => {
                let bridge = bridge.clone();
                let write = write.clone();
                std::thread::spawn(move || write(&bridge.task_request(&line, &req)));
            }
            Route::Forward(req) => {
                // tool calls may block for minutes (wait_for_feedback) → own thread
                let bridge = bridge.clone();
                let write = write.clone();
                bridge.begin(&req.id);
                std::thread::spawn(move || {
                    let stop = Arc::new(StopSignal::default());
                    let progress = req.params.pointer("/_meta/progressToken").cloned().map(|token| {
                        let (stop, write) = (stop.clone(), write.clone());
                        std::thread::spawn(move || keep_alive(&token, &stop, PROGRESS_INTERVAL, write))
                    });
                    let resp = bridge.forward(&line, req.id.clone());
                    bridge.track_task(&req, &resp);
                    stop.stop();
                    // no progress notification may follow the response
                    if let Some(progress) = progress {
                        let _ = progress.join();
                    }
                    // the client must not get a response for a call it cancelled
                    if !bridge.finish(&req.id) {
                        write(&resp);
                    }
                });
            }
            Route::Batch(messages) => {
                let bridge = bridge.clone();
                let write = write.clone();
                std::thread::spawn(move || {
                    let replies = bridge.batch(&messages);
                    if !replies.is_empty() {
                        write(&Value::Array(replies));
                    }
                });
            }
            Route::Cancel(request_id) => {
                bridge.mark_cancelled(&request_id);
                let bridge = bridge.clone();
                std::thread::spawn(move || bridge.notify_viewer(&line));
            }
        }
    }
    bridge.shutdown();
}

/// Condvar-backed stop signal so `keep_alive` wakes immediately when a tool call
/// finishes instead of polling every 50 ms.
#[derive(Debug, Default)]
pub(crate) struct StopSignal {
    done: Mutex<bool>,
    cv: Condvar,
}

impl StopSignal {
    pub(crate) fn stop(&self) {
        *self.done.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        let guard = self.done.lock().unwrap();
        let (guard, _) = self.cv.wait_timeout_while(guard, timeout, |done| !*done).unwrap();
        *guard
    }
}

/// Send `notifications/progress` for `token` until `stop` is signalled.
pub(crate) fn keep_alive(token: &Value, stop: &StopSignal, interval: Duration, write: impl Fn(&Value)) {
    let mut ticks = 0u64;
    let mut next = Instant::now() + interval;
    loop {
        let left = next.saturating_duration_since(Instant::now());
        if stop.wait_timeout(left) {
            return;
        }
        if Instant::now() < next {
            continue;
        }
        next += interval;
        ticks += 1;
        write(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": { "progressToken": token, "progress": ticks, "message": "waiting for the user" }
        }));
    }
}

/// What to do with one incoming line.
#[derive(Debug)]
pub enum Route {
    /// Answered locally (or nothing to answer).
    Done(Option<Value>),
    /// Needs the viewer.
    Forward(Request),
    /// `tasks/get` / `tasks/update` / `tasks/cancel`: needs a running viewer.
    Task(Request),
    /// `notifications/cancelled` for this request id: stop it in the viewer too.
    Cancel(Value),
    /// A JSON-RPC batch (2025-03-26): answered as a whole.
    Batch(Vec<Value>),
}

/// An MCP task tracked by the bridge so it can answer if the viewer quits or
/// cancel it if the agent disconnects.
#[derive(Debug, Clone)]
struct TrackedTask {
    path: String,
    created_at: String,
    expires_at: Instant,
}

#[derive(Debug)]
pub struct Bridge {
    port: u16,
    /// Bounded timeout for fast calls (`tasks/*`, `viewer_status`, `reply`, `get_comments`).
    http_fast: ureq::Agent,
    /// No global timeout for blocking `wait_for_feedback` and `open_pdf` (first Typst compile).
    http_long: ureq::Agent,
    /// Short timeout for best-effort notifications (`notifications/cancelled`, EOF cleanup).
    http_notify: ureq::Agent,
    launch: Mutex<()>,
    /// Identifies this agent session towards the viewer (one bridge process per session).
    client_id: String,
    /// Forwarded requests still running: serialized id → original JSON id.
    running: Mutex<HashMap<String, Value>>,
    /// Running request ids the client cancelled (their responses are dropped).
    cancelled: Mutex<HashSet<String>>,
    /// The agent's name from `initialize` (`clientInfo`), passed on so the viewer can show it.
    agent: Mutex<Option<String>>,
    /// MCP tasks the viewer created for this client, to answer if the viewer quits
    /// or cancel when stdin closes.
    tasks: Mutex<HashMap<String, TrackedTask>>,
}

impl Bridge {
    pub fn new(port: u16) -> Self {
        Self::with_timeouts(port, FAST_CALL_TIMEOUT, NOTIFY_CALL_TIMEOUT)
    }

    pub(crate) fn with_timeouts(port: u16, fast_timeout: Duration, notify_timeout: Duration) -> Self {
        let http_fast = ureq::Agent::config_builder()
            .timeout_connect(Some(FAST_CONNECT_TIMEOUT.min(fast_timeout)))
            .timeout_global(Some(fast_timeout))
            .http_status_as_error(false)
            .build()
            .into();
        // no global timeout: blocking wait_for_feedback legitimately blocks for minutes
        // and first Typst compile in open_pdf can take up to 30 s
        let http_long = ureq::Agent::config_builder()
            .timeout_connect(Some(FAST_CONNECT_TIMEOUT))
            .timeout_global(None)
            .http_status_as_error(false)
            .build()
            .into();
        let http_notify = ureq::Agent::config_builder()
            .timeout_connect(Some(NOTIFY_CONNECT_TIMEOUT.min(notify_timeout)))
            .timeout_global(Some(notify_timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            port,
            http_fast,
            http_long,
            http_notify,
            launch: Mutex::new(()),
            client_id: uuid::Uuid::new_v4().to_string(),
            running: Mutex::default(),
            cancelled: Mutex::default(),
            agent: Mutex::default(),
            tasks: Mutex::default(),
        }
    }

    /// Cancel all in-flight calls and tracked tasks when stdin closes (agent exited/crashed),
    /// so no orphaned waiters remain in the viewer.
    pub(crate) fn shutdown(&self) {
        let running: Vec<Value> = self.running.lock().unwrap().drain().map(|(_, id)| id).collect();
        let tasks: Vec<String> = self.tasks.lock().unwrap().drain().map(|(id, _)| id).collect();
        if (running.is_empty() && tasks.is_empty()) || !self.alive() {
            return;
        }
        for id in running {
            let msg = json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": id, "reason": "client disconnected" }
            })
            .to_string();
            let _ = self.post_with(&self.http_notify, &msg);
        }
        for (i, task_id) in tasks.into_iter().enumerate() {
            let msg = json!({
                "jsonrpc": "2.0",
                "id": format!("eof-cancel-{i}"),
                "method": "tasks/cancel",
                "params": {
                    "taskId": task_id,
                    "_meta": {
                        mcp::tasks::META_CAPABILITIES: {
                            "extensions": { mcp::tasks::EXTENSION: {} }
                        }
                    }
                }
            })
            .to_string();
            let _ = self.post_with(&self.http_notify, &msg);
        }
    }

    /// Remember the agent's name when the client introduces itself (in
    /// `initialize`, or since 2026-07-28 in every request's `_meta`).
    fn note_client(&self, line: &str) {
        if !line.contains("clientInfo") {
            return;
        }
        if let Ok(msg) = serde_json::from_str::<Value>(line)
            && let Some(name) = mcp::client_name(msg.get("params").unwrap_or(&Value::Null))
        {
            *self.agent.lock().unwrap() = Some(name);
        }
    }

    pub fn route(line: &str) -> Route {
        if line.trim().is_empty() {
            return Route::Done(None);
        }
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return Route::Done(Some(mcp::response(
                Value::Null,
                Err((mcp::code::PARSE_ERROR, "parse error".into())),
            )));
        };
        if let Value::Array(messages) = msg {
            return Route::Batch(messages);
        }
        if msg.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
            && let Some(id) = msg.pointer("/params/requestId")
        {
            return Route::Cancel(id.clone());
        }
        let Some(req) = Request::parse(&msg) else {
            return Route::Done(None);
        };
        if let Some(resp) = mcp::answer_static(&req) {
            return Route::Done(Some(resp));
        }
        match req.method.as_str() {
            // only tool calls need the viewer; anything else must not launch it
            // (clients send e.g. `logging/setLevel` when a session starts)
            "tools/call" => Route::Forward(req),
            "tasks/get" | "tasks/update" | "tasks/cancel" => Route::Task(req),
            _ => Route::Done(Some(mcp::response(
                req.id,
                Err((
                    mcp::code::METHOD_NOT_FOUND,
                    format!("method not found: {}", req.method),
                )),
            ))),
        }
    }

    /// Remember a task the viewer created for a forwarded tool call.
    fn track_task(&self, req: &Request, resp: &Value) {
        if resp.pointer("/result/resultType").and_then(Value::as_str) != Some("task") {
            return;
        }
        let field = |p: &str| {
            resp.pointer(p)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let path = req
            .params
            .pointer("/arguments/path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let ttl = resp
            .pointer("/result/ttlMs")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_TASK_TTL, Duration::from_millis);
        let now = Instant::now();
        let mut tasks = self.tasks.lock().unwrap();
        tasks.retain(|_, t| t.expires_at > now);
        tasks.insert(
            field("/result/taskId"),
            TrackedTask {
                path,
                created_at: field("/result/createdAt"),
                expires_at: now + ttl,
            },
        );
    }

    /// Pass a `tasks/*` request to a running viewer. Never launches it: a
    /// freshly started viewer would not know the task anyway.
    pub fn task_request(&self, line: &str, req: &Request) -> Value {
        if !mcp::tasks::declared(&req.params) {
            return mcp::tasks::missing_capability(req.id.clone());
        }
        let id = mcp::tasks::task_id(&req.params).unwrap_or_default();
        if let Ok(resp) = self.post(&self.http_fast, line)
            && resp.pointer("/error/code").and_then(Value::as_i64) != Some(mcp::code::INVALID_PARAMS)
        {
            let finished = req.method == "tasks/cancel"
                || resp
                    .pointer("/result/status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s != "working" && s != "input_required");
            if finished {
                self.tasks.lock().unwrap().remove(id);
            }
            return resp;
        }
        self.lost_task(req, id)
    }

    /// Answer for a task whose viewer is gone: the wait ended like any wait
    /// interrupted by quitting (or user close), so the agent knows what to do.
    fn lost_task(&self, req: &Request, id: &str) -> Value {
        let now = Instant::now();
        let tracked = {
            let mut tasks = self.tasks.lock().unwrap();
            tasks.retain(|_, t| t.expires_at > now);
            tasks.remove(id)
        };
        let Some(TrackedTask {
            path,
            created_at: created,
            ..
        }) = tracked
        else {
            return mcp::reply(
                req,
                Err((
                    mcp::code::INVALID_PARAMS,
                    format!("task {id:?} not found (unknown or expired)"),
                )),
            );
        };
        if req.method != "tasks/get" {
            return mcp::reply(req, Ok(json!({ "resultType": "complete" })));
        }
        let note = if paths::closed_by_user(self.port) {
            mcp::text::closed_note(&path)
        } else {
            mcp::text::quit_note(&path)
        };
        let now = mcp::tasks::rfc3339(std::time::SystemTime::now());
        mcp::reply(
            req,
            Ok(json!({
                "resultType": "complete",
                "taskId": id,
                "status": "completed",
                "createdAt": if created.is_empty() { now.clone() } else { created },
                "lastUpdatedAt": now,
                "ttlMs": 0,
                "result": {
                    "resultType": "complete",
                    "content": [{ "type": "text", "text": note }],
                    "isError": false
                }
            })),
        )
    }

    /// A forwarded request starts.
    fn begin(&self, id: &Value) {
        self.running.lock().unwrap().insert(id.to_string(), id.clone());
    }

    /// A forwarded request ended; returns whether the client cancelled it.
    fn finish(&self, id: &Value) -> bool {
        let key = id.to_string();
        self.running.lock().unwrap().remove(&key);
        self.cancelled.lock().unwrap().remove(&key)
    }

    /// Remember a cancel for a running request (others have nothing to drop).
    fn mark_cancelled(&self, id: &Value) {
        let key = id.to_string();
        if self.running.lock().unwrap().contains_key(&key) {
            self.cancelled.lock().unwrap().insert(key);
        }
    }

    /// Answer a batch message by message, in order.
    fn batch(&self, messages: &[Value]) -> Vec<Value> {
        let mut replies = Vec::new();
        for msg in messages {
            let line = msg.to_string();
            self.note_client(&line);
            match Self::route(&line) {
                Route::Done(reply) => replies.extend(reply),
                Route::Forward(req) => {
                    self.begin(&req.id);
                    let resp = self.forward(&line, req.id.clone());
                    self.track_task(&req, &resp);
                    if !self.finish(&req.id) {
                        replies.push(resp);
                    }
                }
                Route::Task(req) => replies.push(self.task_request(&line, &req)),
                Route::Cancel(id) => {
                    self.mark_cancelled(&id);
                    self.notify_viewer(&line);
                }
                Route::Batch(_) => replies.push(mcp::response(
                    Value::Null,
                    Err((mcp::code::INVALID_REQUEST, "nested batch".into())),
                )),
            }
        }
        replies
    }

    /// Pass a notification on to a running viewer (never launches it).
    fn notify_viewer(&self, line: &str) {
        let _ = self.post_with(&self.http_notify, line);
    }

    /// Forward a raw request to the viewer, launching it if necessary — unless
    /// the user closed it: then only `open_pdf` starts it again.
    pub fn forward(&self, line: &str, id: Value) -> Value {
        let msg = serde_json::from_str::<Value>(line).unwrap_or_default();
        let params = msg.get("params").unwrap_or(&Value::Null);
        let tool_name = params.get("name").and_then(Value::as_str);
        let reopens = tool_name == Some("open_pdf");
        let safe_to_retry = retry_safe_tool(tool_name);
        let needs_long_timeout =
            reopens || (tool_name == Some("wait_for_feedback") && !mcp::tasks::declared(params));
        let agent = if needs_long_timeout {
            &self.http_long
        } else {
            &self.http_fast
        };
        let closed = || !reopens && paths::closed_by_user(self.port);
        // results built here get the same protocol fields as the viewer's (`resultType`, …)
        let tool_result = |id: Value, text: String, is_error: bool| {
            let req = Request {
                id,
                method: "tools/call".into(),
                params: params.clone(),
            };
            mcp::reply(
                &req,
                Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })),
            )
        };
        let closed_result = |id: Value| {
            let path = params
                .pointer("/arguments/path")
                .and_then(Value::as_str)
                .unwrap_or("the document");
            tool_result(id, mcp::text::closed_note(path), false)
        };
        // Fast path: post directly over the pooled HTTP/1.1 keep-alive connection.
        // Only launch the viewer if nothing is listening on the port yet.
        let result = match self.post(agent, line) {
            Ok(resp) => Ok(resp),
            Err(PostError::Unreachable(_)) => {
                if closed() {
                    Ok(closed_result(id.clone()))
                } else {
                    {
                        let _launching = self.launch.lock().unwrap();
                        self.ensure_viewer()
                    }
                    .and_then(|()| self.post(agent, line).map_err(PostError::into_message))
                }
            }
            Err(PostError::Other(e)) => {
                if closed() {
                    // the user closed pdfnotator while this call was running
                    Ok(closed_result(id.clone()))
                } else if safe_to_retry {
                    std::thread::sleep(Duration::from_millis(500));
                    {
                        let _launching = self.launch.lock().unwrap();
                        self.ensure_viewer()
                    }
                    .and_then(|()| self.post(agent, line).map_err(PostError::into_message))
                } else {
                    Err(e)
                }
            }
        };
        result.unwrap_or_else(|e| tool_result(id, format!("pdfnotator viewer not reachable: {e}"), true))
    }

    fn post(&self, agent: &ureq::Agent, body: &str) -> Result<Value, PostError> {
        let mut resp = self.post_with(agent, body)?;
        if resp.status() != 200 {
            return Err(PostError::Other(format!(
                "viewer answered HTTP {}",
                resp.status()
            )));
        }
        resp.body_mut()
            .read_json::<Value>()
            .map_err(|e| PostError::Other(e.to_string()))
    }

    fn post_with(
        &self,
        http: &ureq::Agent,
        body: &str,
    ) -> Result<ureq::http::Response<ureq::Body>, PostError> {
        let url = format!("http://127.0.0.1:{}/mcp", self.port);
        // copy the name: a guard held across `send` would block every other
        // request while a wait_for_feedback is in flight
        let agent = self.agent.lock().unwrap().clone().unwrap_or_default();
        http.post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header(crate::http::SESSION_HEADER, &self.client_id)
            .header(crate::http::AGENT_HEADER, &agent)
            .send(body)
            .map_err(|e| match &e {
                ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused => {
                    PostError::Unreachable(e.to_string())
                }
                _ => PostError::Other(e.to_string()),
            })
    }

    fn alive(&self) -> bool {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
    }

    fn ensure_viewer(&self) -> Result<(), String> {
        self.ensure_viewer_with(launch_viewer)
    }

    pub(crate) fn ensure_viewer_with(
        &self,
        launcher: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.alive() {
            return Ok(());
        }
        let deadline = Instant::now() + LAUNCH_TIMEOUT;
        // Serialise launches across independent `--mcp` bridge processes so two
        // simultaneous starts do not spawn a second viewer instance.
        let _lock = match acquire_launch_lock(self.port, deadline, || self.alive()) {
            LockOutcome::Acquired(guard) => guard,
            LockOutcome::ViewerReady => return Ok(()),
            LockOutcome::TimedOut => {
                return Err(format!(
                    "viewer did not start within {} s",
                    LAUNCH_TIMEOUT.as_secs()
                ));
            }
        };
        if self.alive() {
            return Ok(());
        }
        launcher()?;
        while Instant::now() < deadline {
            if self.alive() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!(
            "viewer did not start within {} s",
            LAUNCH_TIMEOUT.as_secs()
        ))
    }
}

enum LockOutcome {
    Acquired(LaunchLockGuard),
    ViewerReady,
    TimedOut,
}

struct LaunchLockGuard(PathBuf);

impl Drop for LaunchLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Atomically acquire the cross-process launch lock for `port`, waiting if another
/// bridge is currently starting the viewer and removing stale lock files left by crashes.
fn acquire_launch_lock(port: u16, deadline: Instant, is_alive: impl Fn() -> bool) -> LockOutcome {
    let path = paths::launch_lock(port);
    let stale_after = LAUNCH_TIMEOUT + Duration::from_secs(5);
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return LockOutcome::Acquired(LaunchLockGuard(path));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if is_alive() {
                    return LockOutcome::ViewerReady;
                }
                let stale = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > stale_after);
                if stale {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return LockOutcome::TimedOut;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // If we cannot create a lock file in temp_dir, proceed without cross-process locking.
            Err(_) => return LockOutcome::Acquired(LaunchLockGuard(PathBuf::new())),
        }
    }
}

enum PostError {
    /// Nothing was listening (`ConnectionRefused`) — the request never reached the viewer.
    Unreachable(String),
    /// Connected and failed mid-call, timed out, or returned a non-200 response.
    Other(String),
}

impl PostError {
    fn into_message(self) -> String {
        match self {
            Self::Unreachable(s) | Self::Other(s) => s,
        }
    }
}

fn retry_safe_tool(name: Option<&str>) -> bool {
    matches!(name, Some("wait_for_feedback" | "get_comments" | "viewer_status"))
}

/// Tool calls that can run twice without side effects.
#[cfg(test)]
fn retry_safe(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .is_ok_and(|msg| retry_safe_tool(msg.pointer("/params/name").and_then(Value::as_str)))
}

/// Start the GUI. Inside a macOS bundle `LaunchServices` is used so the app
/// behaves like a normally started application.
fn launch_viewer() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_str = exe.to_string_lossy();
    if cfg!(target_os = "macos")
        && let Some(idx) = exe_str.find(".app/Contents/MacOS/")
    {
        let bundle = &exe_str[..idx + ".app".len()];
        let mut open = std::process::Command::new("open");
        // LaunchServices does not inherit our environment; forward the settings explicitly
        for var in [
            "PDFNOTATOR_PORT",
            "TYPST_FONT_PATHS",
            "TYPST_IGNORE_SYSTEM_FONTS",
            "TYPST_PACKAGE_PATH",
            "TYPST_PACKAGE_CACHE_PATH",
            "PDFNOTATOR_REMOTE",
            "PDFNOTATOR_REMOTE_PORT",
        ] {
            if let Ok(value) = std::env::var(var) {
                open.arg("--env").arg(format!("{var}={value}"));
            }
        }
        return open
            .arg(bundle)
            .status()
            .map_err(|e| e.to_string())
            .and_then(|s| {
                if s.success() {
                    Ok(())
                } else {
                    Err(format!("open {bundle} failed"))
                }
            });
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0); // keep running when the agent stops the MCP server
    }
    cmd.spawn()
        .map(drop)
        .map_err(|e| format!("failed to launch viewer: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;

    #[test]
    fn answers_static_requests_locally() {
        let Route::Done(Some(r)) = Bridge::route(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#) else {
            panic!("expected local answer")
        };
        assert_eq!(r["id"], 1);
        assert!(r["result"]["tools"].is_array());
        assert!(matches!(
            Bridge::route(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            Route::Done(None)
        ));
        assert!(matches!(Bridge::route(""), Route::Done(None)));
        let Route::Done(Some(err)) = Bridge::route("{not json") else {
            panic!()
        };
        assert_eq!(err["error"]["code"], mcp::code::PARSE_ERROR);
        assert!(matches!(
            Bridge::route(
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"viewer_status"}}"#
            ),
            Route::Forward(_)
        ));
    }

    const TASKS_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}}}"#;

    #[test]
    fn answers_discovery_locally_and_routes_tasks_to_the_viewer() {
        let Route::Done(Some(r)) = Bridge::route(&format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{{{TASKS_META}}}}}"#
        )) else {
            panic!("discovery must not launch the viewer")
        };
        assert_eq!(r["result"]["resultType"], "complete");
        assert!(r["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/tasks"].is_object());
        let get = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{{"taskId":"x",{TASKS_META}}}}}"#
        );
        assert!(matches!(Bridge::route(&get), Route::Task(_)));
    }

    #[test]
    fn task_wait_is_polled_and_survives_the_viewer() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let session = Session::new(port);
        let server = rt.spawn({
            let session = session.clone();
            async move { axum::serve(listener, crate::http::router(session)).await }
        });
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        let path = pdf.to_str().unwrap().to_owned();
        session.open(&path, None).unwrap();
        let doc = session.documents()[0].clone();
        let bridge = Bridge::new(port);

        let call = |id: i64| {
            let line = format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"wait_for_feedback","arguments":{{"path":{path:?}}},{TASKS_META}}}}}"#
            );
            let Route::Forward(req) = Bridge::route(&line) else {
                panic!()
            };
            let resp = bridge.forward(&line, req.id.clone());
            bridge.track_task(&req, &resp);
            resp
        };
        let task = |method: &str, id: &str| {
            let line = format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"{method}","params":{{"taskId":"{id}",{TASKS_META}}}}}"#
            );
            let Route::Task(req) = Bridge::route(&line) else {
                panic!()
            };
            bridge.task_request(&line, &req)
        };

        let created = call(1);
        assert_eq!(created["result"]["resultType"], "task", "{created}");
        let id = created["result"]["taskId"].as_str().unwrap().to_owned();
        assert_eq!(task("tasks/get", &id)["result"]["status"], "working");

        doc.submit(vec![crate::feedback::item("c1")]);
        let deadline = Instant::now() + Duration::from_secs(5);
        let done = loop {
            let r = task("tasks/get", &id);
            if r["result"]["status"] != "working" || Instant::now() > deadline {
                break r;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(done["result"]["status"], "completed", "{done}");
        let text = done["result"]["result"]["content"].to_string();
        assert!(text.contains("[c1]"), "{text}");

        // a second wait, then the viewer quits for good
        let id = call(2)["result"]["taskId"].as_str().unwrap().to_owned();
        session.shutdown(false);
        server.abort();
        rt.shutdown_background();
        let deadline = Instant::now() + Duration::from_secs(5);
        while bridge.alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let lost = task("tasks/get", &id);
        assert_eq!(lost["result"]["status"], "completed", "{lost}");
        let text = lost["result"]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("was quit") && text.contains(&path), "{text}");
        assert_eq!(
            task("tasks/get", &id)["error"]["code"],
            mcp::code::INVALID_PARAMS,
            "answered once"
        );
    }

    #[test]
    fn answers_batches_as_a_whole() {
        let Route::Batch(messages) = Bridge::route(
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":2,"method":"tools/list"}]"#,
        ) else {
            panic!("expected a batch")
        };
        let replies = Bridge::new(1).batch(&messages);
        assert_eq!(replies.len(), 2, "notifications get no reply");
        assert_eq!(replies[0]["id"], 1);
        assert!(replies[1]["result"]["tools"].is_array());
    }

    #[test]
    fn a_viewer_closed_by_the_user_is_not_restarted_for_waiting_agents() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let marker = paths::closed_marker(port);
        std::fs::write(&marker, b"").unwrap();
        let bridge = Bridge::new(port);
        for tool in ["wait_for_feedback", "get_comments", "reply", "viewer_status"] {
            let line = json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": tool, "arguments": { "path": "/x/a.typ" } }
            })
            .to_string();
            let r = bridge.forward(&line, json!(5));
            let text = r["result"]["content"][0]["text"].as_str().unwrap_or_default();
            assert!(text.contains("The user closed /x/a.typ"), "{tool}: {r}");
            assert_eq!(r["result"]["isError"], false);
        }
        bridge.tasks.lock().unwrap().insert(
            "t1".into(),
            TrackedTask {
                path: "/x/a.typ".into(),
                created_at: String::new(),
                expires_at: Instant::now() + DEFAULT_TASK_TTL,
            },
        );
        let get = Request::parse(&json!({
            "jsonrpc": "2.0", "id": 6, "method": "tasks/get", "params": { "taskId": "t1" }
        }))
        .unwrap();
        let r = bridge.lost_task(&get, "t1");
        let text = r["result"]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("review is finished"), "{text}");
        std::fs::remove_file(marker).unwrap();
    }

    #[test]
    fn unknown_methods_do_not_launch_the_viewer() {
        for method in ["logging/setLevel", "completion/complete", "frobnicate"] {
            let line = format!(r#"{{"jsonrpc":"2.0","id":3,"method":"{method}","params":{{}}}}"#);
            let Route::Done(Some(r)) = Bridge::route(&line) else {
                panic!("{method} must be answered locally")
            };
            assert_eq!(r["error"]["code"], mcp::code::METHOD_NOT_FOUND, "{method}");
        }
    }

    #[test]
    fn retries_only_calls_without_side_effects() {
        let call = |name: &str| {
            format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}"}}}}"#)
        };
        assert!(retry_safe(&call("wait_for_feedback")));
        assert!(retry_safe(&call("get_comments")));
        assert!(!retry_safe(&call("reply")), "a retried reply could show twice");
        assert!(!retry_safe(&call("open_pdf")));
    }

    #[test]
    fn reports_progress_until_the_call_ends() {
        let stop = Arc::new(StopSignal::default());
        let sent = Arc::new(Mutex::new(Vec::new()));
        let worker = {
            let (stop, sent) = (stop.clone(), sent.clone());
            std::thread::spawn(move || {
                keep_alive(&json!("tok"), &stop, Duration::from_millis(300), |v: &Value| {
                    sent.lock().unwrap().push(v.clone());
                });
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        assert!(sent.lock().unwrap().is_empty());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while sent.lock().unwrap().is_empty() {
            assert!(std::time::Instant::now() < deadline, "no progress notification");
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.stop();
        worker.join().unwrap();
        let first = sent.lock().unwrap().clone();
        assert_eq!(first[0]["method"], "notifications/progress");
        assert_eq!(first[0]["params"]["progressToken"], "tok");
        assert_eq!(first[0]["params"]["progress"], 1);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(sent.lock().unwrap().len(), first.len());
    }

    #[test]
    fn recognises_cancellations() {
        let line = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7,"reason":"timeout"}}"#;
        assert!(matches!(Bridge::route(line), Route::Cancel(id) if id == 7));
        let b = Bridge::new(1);
        b.mark_cancelled(&json!(7));
        assert!(!b.finish(&json!(7)), "not running: nothing to remember");
        b.begin(&json!(7));
        b.mark_cancelled(&json!(7));
        assert!(b.finish(&json!(7)));
        assert!(!b.finish(&json!(7)), "forgotten after use");
    }

    #[test]
    fn cancellation_reaches_the_viewer() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let session = Session::new(port);
        rt.spawn({
            let session = session.clone();
            async move { axum::serve(listener, crate::http::router(session)).await }
        });
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        session.open(pdf.to_str().unwrap(), None).unwrap();
        let doc = session.documents()[0].clone();

        let bridge = Arc::new(Bridge::new(port));
        bridge.begin(&json!(3));
        let wait = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"wait_for_feedback","arguments":{}}}"#;
        let waiter = std::thread::spawn({
            let bridge = bridge.clone();
            move || bridge.forward(wait, json!(3))
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while doc.feedback.listeners() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(doc.feedback.listeners(), 1);

        let cancel = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#;
        let Route::Cancel(id) = Bridge::route(cancel) else {
            panic!()
        };
        bridge.mark_cancelled(&id);
        bridge.notify_viewer(cancel);
        let resp = waiter.join().unwrap();
        assert_eq!(resp["result"]["content"][0]["text"], "Cancelled.");
        assert!(bridge.finish(&json!(3)), "response would be dropped");
        assert_eq!(doc.feedback.listeners(), 0);
    }

    #[test]
    fn forwards_tool_calls_to_running_viewer() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let session = Session::new(port);
        rt.spawn({
            let session = session.clone();
            async move { axum::serve(listener, crate::http::router(session)).await }
        });

        let b = Bridge::new(port);
        b.note_client(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"copilot-cli","title":"GitHub Copilot CLI"}}}"#,
        );
        let line = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"viewer_status"}}"#;
        let Route::Forward(req) = Bridge::route(line) else {
            panic!()
        };
        let resp = b.forward(line, req.id);
        assert_eq!(resp["id"], 5);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Open documents (0)"), "{text}");
        assert_eq!(
            session.agent_name(Some(&b.client_id)).as_deref(),
            Some("GitHub Copilot CLI"),
            "the viewer learns the agent's name"
        );
    }

    #[test]
    fn shutdown_cancels_running_calls_and_tasks_in_viewer() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let session = Session::new(port);
        rt.spawn({
            let session = session.clone();
            async move { axum::serve(listener, crate::http::router(session)).await }
        });
        let dir = tempfile::tempdir().unwrap();
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        std::fs::write(&pdf_a, b"%PDF").unwrap();
        std::fs::write(&pdf_b, b"%PDF").unwrap();
        let path_a = pdf_a.canonicalize().unwrap().to_str().unwrap().to_owned();
        let path_b = pdf_b.canonicalize().unwrap().to_str().unwrap().to_owned();
        session.open(&path_a, None).unwrap();
        session.open(&path_b, None).unwrap();
        let doc_a = session.documents()[0].clone();
        let doc_b = session.documents()[1].clone();

        let bridge = Arc::new(Bridge::new(port));
        bridge.begin(&json!(42));
        let wait_a = format!(
            r#"{{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{{"name":"wait_for_feedback","arguments":{{"path":{path_a:?}}}}}}}"#
        );
        let waiter = std::thread::spawn({
            let bridge = bridge.clone();
            move || bridge.forward(&wait_a, json!(42))
        });
        let wait_b = format!(
            r#"{{"jsonrpc":"2.0","id":43,"method":"tools/call","params":{{"name":"wait_for_feedback","arguments":{{"path":{path_b:?}}},{TASKS_META}}}}}"#
        );
        let Route::Forward(req_b) = Bridge::route(&wait_b) else {
            panic!()
        };
        let resp_b = bridge.forward(&wait_b, json!(43));
        bridge.track_task(&req_b, &resp_b);

        let deadline = Instant::now() + Duration::from_secs(5);
        while (doc_a.feedback.listeners() == 0 || doc_b.feedback.listeners() == 0)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(doc_a.feedback.listeners(), 1);
        assert_eq!(doc_b.feedback.listeners(), 1);

        bridge.shutdown();
        let resp = waiter.join().unwrap();
        assert_eq!(resp["result"]["content"][0]["text"], "Cancelled.");
        let deadline = Instant::now() + Duration::from_secs(5);
        while (doc_a.feedback.listeners() > 0 || doc_b.feedback.listeners() > 0) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(doc_a.feedback.listeners(), 0);
        assert_eq!(doc_b.feedback.listeners(), 0);
        session.shutdown(false);
        rt.shutdown_background();
    }

    #[test]
    fn fast_calls_and_notifications_time_out_on_hanging_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hold = Arc::new(Mutex::new(Vec::new()));
        let hold_bg = hold.clone();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                hold_bg.lock().unwrap().push(stream);
            }
        });

        let bridge = Bridge::with_timeouts(port, Duration::from_millis(200), Duration::from_millis(150));
        let status = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"viewer_status","arguments":{}}}"#;
        let t0 = Instant::now();
        let resp = bridge.forward(status, json!(1));
        assert!(t0.elapsed() < Duration::from_secs(3), "must not hang");
        assert_eq!(resp["result"]["isError"], true);

        let t0 = Instant::now();
        bridge.notify_viewer(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
        );
        assert!(t0.elapsed() < Duration::from_secs(2), "notify must not hang");
    }

    #[test]
    fn concurrent_launches_only_spawn_viewer_once() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let _ = std::fs::remove_file(paths::launch_lock(port));

        let launches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_holder = Arc::new(Mutex::new(None));
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (launches, holder, barrier) = (launches.clone(), server_holder.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let b = Bridge::new(port);
                    barrier.wait();
                    b.ensure_viewer_with(|| {
                        launches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(120));
                        let listener =
                            std::net::TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
                        *holder.lock().unwrap() = Some(listener);
                        Ok(())
                    })
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap().unwrap();
        }
        assert_eq!(
            launches.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "only one bridge should spawn the viewer"
        );
        assert!(!paths::launch_lock(port).exists(), "lock file cleaned up");
        rt.shutdown_background();
    }

    #[test]
    fn graceful_shutdown_flushes_closed_note_to_waiting_bridge() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let session = Session::new(port);
        let mut shutdown = session.shutdown_signal();
        let server = rt.spawn({
            let session = session.clone();
            async move {
                axum::serve(listener, crate::http::router(session))
                    .with_graceful_shutdown(async move {
                        let _ = shutdown.wait_for(|v| *v).await;
                    })
                    .await
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF").unwrap();
        let path = pdf.canonicalize().unwrap().to_str().unwrap().to_owned();
        session.open(&path, None).unwrap();
        let doc = session.documents()[0].clone();

        let bridge = Arc::new(Bridge::new(port));
        let wait = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"wait_for_feedback","arguments":{{"path":{path:?}}}}}}}"#
        );
        let waiter = std::thread::spawn({
            let bridge = bridge.clone();
            move || bridge.forward(&wait, json!(7))
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while doc.feedback.listeners() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        session.shutdown(true);
        rt.block_on(server).unwrap().unwrap();
        let resp = waiter.join().unwrap();
        let text = resp["result"]["content"][0]["text"].as_str().unwrap_or_default();
        assert!(text.contains("review is finished"), "got: {resp}");
    }
}
