//! App side of a Typst worker process: starts it, forwards its events,
//! restarts it after a crash or a hang and stops it on drop.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::protocol::{Dep, Event, MapRequest, Mapping, Query, Request, recv, send};

/// A compile running longer than this is reported as slow.
const SLOW_AFTER: Duration = Duration::from_secs(30);
/// A compile running longer than this is aborted.
const KILL_AFTER: Duration = Duration::from_mins(5);
const WATCHDOG_TICK: Duration = Duration::from_millis(250);
/// More restarts than this within [`RESTART_WINDOW`] → give up until reopened.
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_mins(1);
/// Kept from the worker's stderr for crash reports.
const STDERR_TAIL: usize = 4096;

/// What the document hears from its worker.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkerEvent {
    Compiling,
    Compiled {
        /// Identifies the worker instance; `seq` is only unique within it.
        generation: u64,
        seq: u64,
        ok: bool,
        pdf: Option<PathBuf>,
        errors: Vec<String>,
        warnings: Vec<String>,
        deps: Vec<Dep>,
    },
    /// The current compile has been running for `secs` seconds.
    Slow {
        secs: u64,
    },
    /// The worker died or was killed; the message is meant for the user.
    Crashed {
        message: String,
    },
}

/// How to start a worker process.
#[derive(Debug, Clone)]
pub struct WorkerCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl WorkerCommand {
    /// This executable with `--typst-worker`.
    #[cfg_attr(test, allow(dead_code))]
    pub fn current_exe() -> Result<Self, String> {
        Ok(Self {
            program: std::env::current_exe().map_err(|e| format!("cannot locate pdfnotator: {e}"))?,
            args: vec!["--typst-worker".into()],
            env: Vec::new(),
        })
    }
}

/// The worker command of this build (tests run the worker inside the test binary).
#[cfg_attr(test, allow(clippy::unnecessary_wraps))]
pub fn default_command() -> Result<WorkerCommand, String> {
    #[cfg(test)]
    return Ok(tests::test_command("real"));
    #[cfg(not(test))]
    WorkerCommand::current_exe()
}

type OnEvent = Box<dyn Fn(WorkerEvent) + Send + Sync>;

struct Shared {
    command: WorkerCommand,
    main: PathBuf,
    root: PathBuf,
    rev_dir: PathBuf,
    on_event: OnEvent,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    generation: u64,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    compiling_since: Option<Instant>,
    slow_reported_secs: u64,
    changed_while_compiling: bool,
    last_deps: Vec<PathBuf>,
    restarts: VecDeque<Instant>,
    stopped: bool,
    /// Mapping requests waiting for their answer.
    pending_maps: std::collections::HashMap<u64, std::sync::mpsc::Sender<Mapping>>,
    next_map: u64,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
}

/// A running worker; stopped (and its process ended) on drop.
pub struct TypstWorker {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for TypstWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypstWorker")
            .field("main", &self.shared.main)
            .finish_non_exhaustive()
    }
}

impl TypstWorker {
    pub fn spawn(
        command: WorkerCommand,
        main: &Path,
        root: &Path,
        rev_dir: &Path,
        on_event: impl Fn(WorkerEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let shared = Arc::new(Shared {
            command,
            main: main.to_path_buf(),
            root: root.to_path_buf(),
            rev_dir: rev_dir.to_path_buf(),
            on_event: Box::new(on_event),
            state: Mutex::default(),
        });
        start(&shared, true)?;
        let weak = Arc::downgrade(&shared);
        std::thread::spawn(move || watchdog(&weak));
        Ok(Self { shared })
    }

    /// Keep only these compiles (and the newest) of the current worker.
    pub fn keep(&self, seqs: Vec<u64>) {
        let mut st = self.shared.state.lock().unwrap();
        if let Some(stdin) = st.stdin.as_mut() {
            let _ = send(stdin, &Request::Keep { seqs });
        }
    }

    /// A handle for lookups that does not own the process.
    pub fn handle(&self) -> WorkerHandle {
        WorkerHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Generation of the running worker instance.
    pub fn generation(&self) -> u64 {
        self.shared.state.lock().unwrap().generation
    }
}

/// Shared access to a worker for lookups; dropping it does not stop the worker.
#[derive(Clone)]
pub struct WorkerHandle {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for WorkerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerHandle").finish_non_exhaustive()
    }
}

impl WorkerHandle {
    /// Find the source of something on `page` of compile `seq` of worker
    /// `generation`. Blocks up to `timeout`; `None` when the worker is gone,
    /// was restarted meanwhile or does not answer in time.
    pub fn map(
        &self,
        generation: u64,
        seq: u64,
        page: u32,
        aspect: Option<f64>,
        query: Query,
        timeout: Duration,
    ) -> Option<Mapping> {
        let (tx, rx) = std::sync::mpsc::channel();
        let id = {
            let mut st = self.shared.state.lock().unwrap();
            if st.generation != generation {
                return None;
            }
            st.next_map += 1;
            let id = st.next_map;
            st.pending_maps.insert(id, tx);
            let req = Request::Map(MapRequest {
                id,
                seq,
                page,
                aspect,
                query,
            });
            if send(st.stdin.as_mut()?, &req).is_err() {
                st.pending_maps.remove(&id);
                return None;
            }
            id
        };
        let answer = rx.recv_timeout(timeout).ok();
        self.shared.state.lock().unwrap().pending_maps.remove(&id);
        answer
    }
}

impl Drop for TypstWorker {
    fn drop(&mut self) {
        let child = {
            let mut st = self.shared.state.lock().unwrap();
            st.stopped = true;
            st.stdin = None; // closing stdin asks the worker to clean up and exit
            st.child.take()
        };
        if let Some(mut child) = child {
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(1);
                while Instant::now() < deadline {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
        }
    }
}

/// Start a worker process (generation + 1). `compile_now = false` waits for
/// the first change of the previous dependencies (restart after a crash).
fn start(shared: &Arc<Shared>, compile_now: bool) -> Result<(), String> {
    let mut st = shared.state.lock().unwrap();
    if st.stopped {
        return Ok(());
    }
    if let Some(mut old) = st.child.take() {
        let _ = old.kill();
        let _ = old.wait();
    }
    st.stdin = None;
    st.pending_maps.clear();
    st.generation += 1;
    let generation = st.generation;
    st.compiling_since = None;
    st.slow_reported_secs = 0;
    st.changed_while_compiling = false;

    let mut cmd = Command::new(&shared.command.program);
    cmd.args(&shared.command.args)
        .envs(shared.command.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start the Typst worker: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("worker stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("worker stdout unavailable")?;
    let stderr = child.stderr.take().ok_or("worker stderr unavailable")?;
    send(
        &mut stdin,
        &Request::Open {
            main: shared.main.clone(),
            root: shared.root.clone(),
            rev_dir: shared.rev_dir.clone(),
            deps_hint: st.last_deps.clone(),
            compile_now,
        },
    )
    .map_err(|e| format!("cannot talk to the Typst worker: {e}"))?;
    st.child = Some(child);
    st.stdin = Some(stdin);
    let tail = Arc::new(Mutex::new(Vec::new()));
    st.stderr_tail = Arc::clone(&tail);
    drop(st);

    std::thread::spawn(move || collect_stderr(stderr, &tail));
    let weak = Arc::downgrade(shared);
    std::thread::spawn(move || read_events(stdout, generation, &weak));
    Ok(())
}

fn collect_stderr(stderr: impl Read, tail: &Mutex<Vec<u8>>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        let mut t = tail.lock().unwrap();
        t.extend_from_slice(&line);
        if t.len() > STDERR_TAIL {
            let cut = t.len() - STDERR_TAIL;
            t.drain(..cut);
        }
        line.clear();
    }
}

fn read_events(stdout: impl Read, generation: u64, shared: &Weak<Shared>) {
    let mut reader = BufReader::new(stdout);
    while let Some(ev) = recv::<Event>(&mut reader) {
        let Some(shared) = shared.upgrade() else { return };
        let forward = {
            let mut st = shared.state.lock().unwrap();
            if st.generation != generation || st.stopped {
                return;
            }
            match ev {
                Event::Compiling => {
                    st.compiling_since = Some(Instant::now());
                    st.slow_reported_secs = 0;
                    st.changed_while_compiling = false;
                    Some(WorkerEvent::Compiling)
                }
                Event::Changed => {
                    if st.compiling_since.is_some() {
                        st.changed_while_compiling = true;
                    }
                    None
                }
                Event::Mapped {
                    id,
                    hits,
                    more,
                    texts,
                } => {
                    if let Some(tx) = st.pending_maps.remove(&id) {
                        let _ = tx.send(Mapping {
                            hits,
                            more,
                            texts: texts.into_iter().collect(),
                        });
                    }
                    None
                }
                Event::Compiled {
                    seq,
                    ok,
                    pdf,
                    errors,
                    warnings,
                    deps,
                } => {
                    st.compiling_since = None;
                    st.last_deps = deps.iter().map(|d| d.path.clone()).collect();
                    Some(WorkerEvent::Compiled {
                        generation,
                        seq,
                        ok,
                        pdf,
                        errors,
                        warnings,
                        deps,
                    })
                }
            }
        };
        if let Some(ev) = forward {
            (shared.on_event)(ev);
        }
    }
    // stdout closed: the worker exited
    let Some(shared) = shared.upgrade() else { return };
    let message = {
        let mut st = shared.state.lock().unwrap();
        if st.generation != generation || st.stopped {
            return;
        }
        if let Some(mut child) = st.child.take() {
            let _ = child.wait();
        }
        st.stdin = None;
        st.compiling_since = None;
        let tail = String::from_utf8_lossy(&st.stderr_tail.lock().unwrap())
            .trim()
            .to_owned();
        crash_message(&tail)
    };
    (shared.on_event)(WorkerEvent::Crashed { message });
    restart(&shared, false);
}

/// The user-facing part of a crash: Rust prints `thread … panicked at …:\nmessage`.
fn crash_message(stderr: &str) -> String {
    let detail = stderr
        .rsplit_once("panicked at ")
        .map_or(stderr, |(_, rest)| rest)
        .trim();
    if detail.is_empty() {
        "error: internal Typst error (the compiler stopped unexpectedly)".into()
    } else {
        let detail: String = detail.lines().take(6).collect::<Vec<_>>().join("\n  ");
        format!("error: internal Typst error: {detail}")
    }
}

/// Restart unless it keeps crashing.
fn restart(shared: &Arc<Shared>, compile_now: bool) {
    {
        let mut st = shared.state.lock().unwrap();
        let now = Instant::now();
        st.restarts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
        if st.restarts.len() >= MAX_RESTARTS {
            return;
        }
        st.restarts.push_back(now);
    }
    if let Err(e) = start(shared, compile_now) {
        (shared.on_event)(WorkerEvent::Crashed {
            message: format!("error: {e}"),
        });
    }
}

fn watchdog(shared: &Weak<Shared>) {
    enum Action {
        None,
        Slow(u64),
        Restart,
        Kill,
    }
    loop {
        std::thread::sleep(WATCHDOG_TICK);
        let Some(shared) = shared.upgrade() else { return };
        let action = {
            let mut st = shared.state.lock().unwrap();
            if st.stopped {
                return;
            }
            match st.compiling_since.map(|t| t.elapsed()) {
                Some(d) if d >= KILL_AFTER => Action::Kill,
                Some(d) if d >= SLOW_AFTER && st.changed_while_compiling => Action::Restart,
                Some(d) if d >= SLOW_AFTER && d.as_secs() >= st.slow_reported_secs + 10 => {
                    st.slow_reported_secs = d.as_secs();
                    Action::Slow(d.as_secs())
                }
                _ => Action::None,
            }
        };
        match action {
            Action::None => {}
            Action::Slow(secs) => (shared.on_event)(WorkerEvent::Slow { secs }),
            // a newer change is waiting: start over so it gets compiled
            Action::Restart => restart(&shared, true),
            Action::Kill => {
                (shared.on_event)(WorkerEvent::Crashed {
                    message: format!(
                        "error: compiling took longer than {} minutes and was stopped",
                        KILL_AFTER.as_secs() / 60
                    ),
                });
                restart(&shared, false);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Runs the worker inside this test binary: `worker_main` below is
    /// started with the variable set and serves stdin/stdout.
    pub(crate) fn test_command(mode: &str) -> WorkerCommand {
        WorkerCommand {
            program: std::env::current_exe().unwrap(),
            args: vec![
                "--exact".into(),
                "compiler::client::tests::worker_main".into(),
                "--ignored".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ],
            env: vec![("PDFNOTATOR_TEST_WORKER".into(), mode.into())],
        }
    }

    /// Not a test: the entry point of worker processes spawned by tests.
    #[test]
    #[ignore = "started by other tests as a worker process"]
    fn worker_main() {
        match std::env::var("PDFNOTATOR_TEST_WORKER").as_deref() {
            Ok("real") => crate::compiler::worker::run_worker(),
            Ok("crash") => {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                eprintln!("thread 'main' panicked at src/x.rs:1:1:\nboom in layout");
                std::process::exit(101);
            }
            Ok("hang") => {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                println!("{{\"ev\":\"compiling\"}}");
                std::thread::sleep(Duration::from_mins(10));
            }
            _ => {}
        }
    }

    fn spawn(mode: &str, root: &Path) -> (TypstWorker, mpsc::Receiver<WorkerEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let worker = TypstWorker::spawn(
            test_command(mode),
            &root.join("main.typ"),
            root,
            &root.join("rev"),
            move |ev| {
                let _ = tx.lock().unwrap().send(ev);
            },
        )
        .unwrap();
        (worker, rx)
    }

    fn project() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("main.typ"), "= Hello").unwrap();
        (dir, root)
    }

    #[test]
    fn real_worker_compiles() {
        let (_dir, root) = project();
        let (_worker, rx) = spawn("real", &root);
        loop {
            match rx.recv_timeout(Duration::from_mins(1)).unwrap() {
                WorkerEvent::Compiled { ok, pdf, .. } => {
                    assert!(ok);
                    assert!(pdf.unwrap().exists());
                    break;
                }
                WorkerEvent::Compiling => {}
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn crash_is_reported_with_the_panic_message() {
        let (_dir, root) = project();
        let (_worker, rx) = spawn("crash", &root);
        let ev = rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let WorkerEvent::Crashed { message } = ev else {
            panic!("{ev:?}")
        };
        assert!(message.contains("internal Typst error"), "{message}");
        assert!(message.contains("boom in layout"), "{message}");
    }

    #[test]
    fn repeated_crashes_stop_restarting() {
        let (_dir, root) = project();
        let (worker, rx) = spawn("crash", &root);
        let mut crashes = 0;
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(5)) {
            if matches!(ev, WorkerEvent::Crashed { .. }) {
                crashes += 1;
            }
        }
        // the first start plus MAX_RESTARTS restarts
        assert_eq!(crashes, MAX_RESTARTS + 1);
        assert_eq!(worker.generation(), (MAX_RESTARTS + 1) as u64);
    }

    #[cfg(unix)]
    #[test]
    fn drop_ends_the_process() {
        let (_dir, root) = project();
        let (worker, _rx) = spawn("hang", &root);
        std::thread::sleep(Duration::from_millis(500));
        let pid = worker.shared.state.lock().unwrap().child.as_ref().unwrap().id();
        drop(worker);
        std::thread::sleep(Duration::from_millis(1500));
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "worker {pid} still running");
    }

    #[test]
    fn crash_message_extracts_the_panic() {
        assert_eq!(
            crash_message("thread 'main' panicked at a.rs:1:2:\nindex out of bounds"),
            "error: internal Typst error: a.rs:1:2:\n  index out of bounds"
        );
        assert!(crash_message("").contains("stopped unexpectedly"));
    }
}
