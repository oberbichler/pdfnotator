//! Performance benchmarks for pdfnotator's part of the agent pipeline (the
//! bridge, the server and the review channel are benchmarked in notator-core).
//!
//! Run in release mode for accurate numbers:
//! `cargo test --release --manifest-path src-tauri/Cargo.toml bench:: -- --ignored --nocapture --test-threads=1`

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::json;

use notator_core::McpServer;

use crate::events::{RecordingSink, name};
use crate::feedback::{FeedbackKind, item};
use crate::session::Session;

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
    let server = McpServer::new(session.clone());

    sink.0.lock().unwrap().clear();
    let wait_task = rt.spawn({
        let server = server.clone();
        let path = path.clone();
        async move {
            let msg = json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "wait_for_feedback", "arguments": { "path": path } }
            });
            server.handle(Some("a"), &msg).await
        }
    });
    while doc.channel.listeners() == 0 {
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
    rt.block_on(server.handle(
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
        let resp = rt.block_on(server.handle(Some("img"), &msg)).unwrap();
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
    McpServer::new(s_burst).shutdown(false);
    server.shutdown(false);
}
