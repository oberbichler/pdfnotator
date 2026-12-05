//! Performance benchmarks for the agent integration pipeline.
//!
//! Run in release mode for accurate numbers:
//! `cargo test --release --manifest-path src-tauri/Cargo.toml bench:: -- --ignored --nocapture --test-threads=1`

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::json;

use crate::bridge::{Bridge, Route};
use crate::events::{RecordingSink, name};
use crate::feedback::{FeedbackKind, item};
use crate::mcp;
use crate::session::Session;

struct CountingListener {
    inner: tokio::net::TcpListener,
    accepts: Arc<AtomicUsize>,
}

impl axum::serve::Listener for CountingListener {
    type Io = tokio::net::TcpStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok(conn) => {
                    self.accepts.fetch_add(1, Ordering::Relaxed);
                    return conn;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let max_idx = sorted.len() - 1;
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let idx = ((max_idx as f64) * p).round() as usize;
    sorted[idx.min(max_idx)]
}

fn report(label: &str, samples: &mut [Duration], extra: &str) {
    samples.sort_unstable();
    let total: Duration = samples.iter().copied().sum();
    let mean = total / u32::try_from(samples.len().max(1)).unwrap_or(1);
    let p50 = percentile(samples, 0.50);
    let p95 = percentile(samples, 0.95);
    let p99 = percentile(samples, 0.99);
    eprintln!(
        "[BENCH] {label:<42} n={:<4} mean={:>8.3}ms p50={:>8.3}ms p95={:>8.3}ms p99={:>8.3}ms total={:>8.2}ms {extra}",
        samples.len(),
        mean.as_secs_f64() * 1000.0,
        p50.as_secs_f64() * 1000.0,
        p95.as_secs_f64() * 1000.0,
        p99.as_secs_f64() * 1000.0,
        total.as_secs_f64() * 1000.0,
    );
}

fn sample_pdf(dir: &tempfile::TempDir, name: &str) -> String {
    let p = dir.path().join(name);
    std::fs::write(&p, b"%PDF-1.7\n%%EOF\n").unwrap();
    p.canonicalize().unwrap().display().to_string()
}

const TASKS_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}}}"#;

#[test]
#[ignore = "performance benchmark"]
fn b1_bridge_http_roundtrip() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let session = Session::new(port);
    let counting = CountingListener {
        inner: listener,
        accepts: accepts.clone(),
    };
    rt.spawn({
        let session = session.clone();
        async move { axum::serve(counting, crate::http::router(session)).await }
    });

    let dir = tempfile::tempdir().unwrap();
    let path = sample_pdf(&dir, "a.pdf");
    session.open(&path, None).unwrap();

    let bridge = Bridge::new(port);
    let status_line = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"viewer_status","arguments":{{"path":{path:?}}}}}}}"#
    );

    // Warmup
    for _ in 0..10 {
        let _ = bridge.forward(&status_line, json!(1));
    }

    let before_accepts = accepts.load(Ordering::Relaxed);
    let mut status_samples = Vec::with_capacity(200);
    for _ in 0..200 {
        let t0 = Instant::now();
        let resp = bridge.forward(&status_line, json!(1));
        status_samples.push(t0.elapsed());
        assert_eq!(resp["result"]["isError"], false);
    }
    let status_accepts = accepts.load(Ordering::Relaxed) - before_accepts;
    report(
        "B1a bridge forward(viewer_status)",
        &mut status_samples,
        &format!("tcp_accepts={status_accepts}"),
    );

    // Create a running task and poll tasks/get 200 times
    let wait_line = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"wait_for_feedback","arguments":{{"path":{path:?}}},{TASKS_META}}}}}"#
    );
    let created = bridge.forward(&wait_line, json!(2));
    let task_id = created["result"]["taskId"].as_str().unwrap().to_owned();
    let get_line = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tasks/get","params":{{"taskId":"{task_id}",{TASKS_META}}}}}"#
    );
    let Route::Task(get_req) = Bridge::route(&get_line) else {
        panic!("expected Route::Task");
    };

    let before_accepts = accepts.load(Ordering::Relaxed);
    let mut poll_samples = Vec::with_capacity(200);
    for _ in 0..200 {
        let t0 = Instant::now();
        let resp = bridge.task_request(&get_line, &get_req);
        poll_samples.push(t0.elapsed());
        assert_eq!(resp["result"]["status"], "working");
    }
    let poll_accepts = accepts.load(Ordering::Relaxed) - before_accepts;
    report(
        "B1b bridge task_request(tasks/get)",
        &mut poll_samples,
        &format!("tcp_accepts={poll_accepts}"),
    );

    session.shutdown(false);
    rt.shutdown_background();
}

#[test]
#[ignore = "performance benchmark"]
fn b2_wait_delivery_and_progress_latency() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    let session = Session::new(port);
    rt.spawn({
        let session = session.clone();
        async move { axum::serve(listener, crate::http::router(session)).await }
    });
    let dir = tempfile::tempdir().unwrap();
    let path = sample_pdf(&dir, "a.pdf");
    session.open(&path, None).unwrap();
    let doc = session.documents()[0].clone();
    let bridge = Arc::new(Bridge::new(port));

    let mut queued_zero = Vec::with_capacity(5);
    let zero_line = format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"wait_for_feedback","arguments":{{"path":{path:?},"timeout_seconds":0}}}}}}"#
    );
    for i in 0..5 {
        doc.submit(vec![item(&format!("q{i}"))]);
        let t0 = Instant::now();
        let resp = bridge.forward(&zero_line, json!(10));
        queued_zero.push(t0.elapsed());
        assert!(resp.to_string().contains(&format!("[q{i}]")));
    }
    report("B2a wait(queued, timeout=0)", &mut queued_zero, "");

    let mut queued_default = Vec::with_capacity(5);
    let default_line = format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"wait_for_feedback","arguments":{{"path":{path:?}}}}}}}"#
    );
    for i in 0..5 {
        doc.submit(vec![item(&format!("d{i}"))]);
        let t0 = Instant::now();
        let resp = bridge.forward(&default_line, json!(11));
        queued_default.push(t0.elapsed());
        assert!(resp.to_string().contains(&format!("[d{i}]")));
    }
    report("B2b wait(queued, default timeout)", &mut queued_default, "");

    let mut progress_join = Vec::with_capacity(10);
    for _ in 0..10 {
        let stop = Arc::new(crate::bridge::StopSignal::default());
        let waiter_stop = stop.clone();
        let progress = std::thread::spawn(move || {
            crate::bridge::keep_alive(&json!("tok"), &waiter_stop, Duration::from_secs(15), |_| {});
        });
        std::thread::sleep(Duration::from_millis(7));
        let t0 = Instant::now();
        stop.stop();
        progress.join().unwrap();
        progress_join.push(t0.elapsed());
    }
    report("B2c keep_alive shutdown join", &mut progress_join, "");

    session.shutdown(false);
    rt.shutdown_background();
}

#[test]
#[ignore = "performance benchmark"]
fn b3_events_png_cache_and_watcher_burst() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let session = Session::new(0);
    let sink = Arc::new(RecordingSink::default());
    session.set_sink(sink.clone());
    let dir = tempfile::tempdir().unwrap();
    let path = sample_pdf(&dir, "a.pdf");
    session.open(&path, None).unwrap();
    let doc = session.documents()[0].clone();

    sink.0.lock().unwrap().clear();
    let wait_task = rt.spawn({
        let session = session.clone();
        let path = path.clone();
        async move {
            let msg = json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wait_for_feedback", "arguments": { "path": path } }
            });
            mcp::handle(&session, Some("a"), &msg).await
        }
    });
    while doc.feedback.listeners() == 0 {
        std::thread::sleep(Duration::from_millis(2));
    }
    doc.submit(vec![item("c1")]);
    rt.block_on(wait_task).unwrap().unwrap();
    let status_events = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(ev, _)| ev == name::STATUS)
        .count();
    eprintln!("[BENCH] B3a STATUS events per wait cycle          count={status_events}");

    let fake_png = base64::engine::general_purpose::STANDARD.encode(vec![42u8; 512 * 1024]);
    let mut img_item = item("img1");
    img_item.kind = FeedbackKind::Area;
    img_item.image = Some(fake_png.clone());
    img_item.clean = Some(fake_png);
    doc.submit(vec![img_item]);
    rt.block_on(mcp::handle(
        &session,
        Some("img"),
        &json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "wait_for_feedback", "arguments": { "path": path, "timeout_seconds": 0 } }
        }),
    ));

    let mut get_comment_samples = Vec::with_capacity(20);
    for i in 0..20 {
        let msg = json!({
            "jsonrpc": "2.0", "id": i, "method": "tools/call",
            "params": { "name": "get_comments", "arguments": { "path": path, "ids": ["img1"] } }
        });
        let t0 = Instant::now();
        let resp = rt.block_on(mcp::handle(&session, Some("img"), &msg)).unwrap();
        get_comment_samples.push(t0.elapsed());
        assert_eq!(resp["result"]["isError"], false);
    }
    report("B3b get_comments (2x 512KB PNG)", &mut get_comment_samples, "");

    // Watcher burst (20 rapid writes)
    let burst_path = dir.path().join("burst.pdf");
    std::fs::write(&burst_path, b"%PDF-1.7 init").unwrap();
    let burst_str = burst_path.canonicalize().unwrap().display().to_string();
    let s_burst = Session::new(0);
    let burst_sink = Arc::new(RecordingSink::default());
    s_burst.set_sink(burst_sink.clone());
    s_burst.open(&burst_str, None).unwrap();
    burst_sink.0.lock().unwrap().clear();
    let t_burst = Instant::now();
    for i in 0..20 {
        std::fs::write(&burst_path, format!("%PDF-1.7 version {i}")).unwrap();
        std::thread::sleep(Duration::from_millis(8));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while burst_sink.last(name::PDF_CHANGED).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let burst_elapsed = t_burst.elapsed();
    let reloads = burst_sink
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(ev, _)| ev == name::PDF_CHANGED)
        .count();
    eprintln!(
        "[BENCH] B3c watcher burst (20 writes)             elapsed={:>8.2}ms reloads={reloads}",
        burst_elapsed.as_secs_f64() * 1000.0
    );
    s_burst.shutdown(false);
    session.shutdown(false);
}
