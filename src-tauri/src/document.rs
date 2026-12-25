//! One open document (= one tab): file watching, typst compilation and the
//! feedback queue between the user and the agent working on it.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use serde_json::json;
use tokio::sync::watch;

use crate::anchors::{self, Now};
use crate::compiler::client::{TypstWorker, WorkerEvent, default_command};
use crate::compiler::protocol::{Dep, Mapping, SourceHit, fingerprint};
use crate::events::{Emitter, name};
use crate::feedback::{FeedbackItem, FeedbackQueue, LocateRequest, WaitOutcome};
use crate::paths::DocKind;

/// Identifier of a document/tab, stable for the lifetime of the app.
pub type DocId = u64;

/// Debounce for file system events (typst writes the PDF in several steps).
const RELOAD_DEBOUNCE: Duration = Duration::from_millis(120);
/// Maximum time to wait for the first compile of a freshly opened `.typ`.
const FIRST_COMPILE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `reply` waits for the compile that covers the agent's edits.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Revisions of a compiled document kept at most (the newest plus those
/// viewers still show).
const MAX_REVISIONS: usize = 8;
/// A viewer's report of the revisions it uses holds this long (it repeats
/// the report while open; a closed tablet stops reporting).
const LEASE_TTL: Duration = Duration::from_mins(2);
/// Time budget for looking up the source of one comment.
const LOCATE_BUDGET: Duration = Duration::from_secs(2);
/// Source ranges reported per comment.
const MAX_SOURCES: usize = 3;
/// File snapshots kept for following source lines through edits.
const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

/// File contents as compiled, by fingerprint.
#[derive(Default)]
struct Snapshots {
    texts: HashMap<u64, Arc<str>>,
    order: VecDeque<u64>,
    bytes: usize,
}

/// Snapshot of one document for UI and agent.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocStatus {
    pub id: DocId,
    pub path: Option<String>,
    /// `.typ` source compiled by pdfnotator itself, if any.
    pub source: Option<String>,
    pub compile_error: Option<String>,
    /// Warnings of the last compile (e.g. a missing font) and other notes.
    pub compile_warning: Option<String>,
    pub version: u64,
    /// Agents currently blocked in `wait_for_feedback` for this document.
    pub listeners: usize,
    /// Names of those agents, as far as they told us (MCP `clientInfo`).
    pub agents: Vec<String>,
    /// Comments waiting to be fetched by the agent.
    pub pending: usize,
    pub current_page: u32,
    pub page_count: u32,
}

/// Result of [`Document::open`].
#[derive(Debug, Clone)]
pub struct Opened {
    pub pdf: PathBuf,
    pub source: Option<PathBuf>,
    pub compile_error: Option<String>,
}

/// Why `wait_for_feedback` returned without comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitEnd {
    TimedOut,
    /// The user closed the tab: the review is over.
    Closed,
    /// pdfnotator quit (update, restart, logout) — not a sign the review is over.
    Quit,
    /// A newer `wait_for_feedback` for this document took over: from the
    /// same agent session (`by` is `None`) or from another one (its name, or
    /// "another agent").
    Superseded {
        by: Option<String>,
    },
    Cancelled,
}

/// One successful compile of a `.typ` document.
#[derive(Debug, Clone)]
struct Revision {
    /// The document version viewers know it by.
    version: u64,
    generation: u64,
    seq: u64,
    pdf: PathBuf,
}

#[derive(Debug, Default)]
struct Inner {
    pdf: Option<PathBuf>,
    source: Option<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    typst: Option<TypstWorker>,
    /// Folder of the worker's revision PDFs.
    rev_dir: Option<PathBuf>,
    revisions: VecDeque<Revision>,
    /// Revisions each viewer still shows (desktop, tablets) and when it said so.
    leases: HashMap<String, (Vec<u64>, Instant)>,
    /// Files the last compile read (also failed ones) and their content then.
    compile_deps: Vec<Dep>,
    compile_error: Option<String>,
    compile_warning: Option<String>,
    current_page: u32,
    page_count: u32,
}

/// Called whenever the document's status changed (to refresh the UI).
pub type OnChange = Arc<dyn Fn() + Send + Sync>;

/// Who is waiting in `wait_for_feedback`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Waiter {
    /// Agent session id.
    pub client: Option<String>,
    /// Agent name for the UI.
    pub name: Option<String>,
}

/// Shared state for a document's single debounced file-reload worker thread.
#[derive(Debug, Default)]
struct ReloadState {
    /// Next debounce deadline (`None` = idle).
    pending_at: Option<Instant>,
    /// Whether the single worker thread has been spawned.
    worker_started: bool,
    /// Set on [`Document::close`] so the worker exits cleanly.
    stopped: bool,
}

/// Removes a waiter when its wait ends (also if the call is dropped) and emits
/// one consistent status update after both `listeners` and `waiters` are updated.
struct WaiterGuard<'a> {
    doc: &'a Document,
    token: u64,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.doc.waiters.lock().unwrap().retain(|(t, _)| *t != self.token);
        self.doc.changed();
    }
}

/// Delivered comments kept for `get_comments` (newest last).
const HISTORY_LIMIT: usize = 200;

pub struct Document {
    pub id: DocId,
    pub feedback: FeedbackQueue,
    /// Comments already handed to the agent, so it can fetch full details later.
    history: Mutex<std::collections::VecDeque<FeedbackItem>>,
    inner: Mutex<Inner>,
    emitter: Arc<Emitter>,
    on_change: OnChange,
    version: AtomicU64,
    /// Single coalescing debouncer for filesystem events (avoids spawning a thread per event).
    reload: Arc<(Mutex<ReloadState>, Condvar)>,
    /// Monotonic compile counter + condvar for synchronous `start_typst` wait.
    compile_wait: (Mutex<u64>, Condvar),
    /// Async compile notification for `settle_compile`.
    compile_tx: watch::Sender<u64>,
    /// Agents in `wait_for_feedback`, oldest first, with a token per wait.
    waiters: Mutex<Vec<(u64, Waiter)>>,
    /// The newest wait's agent: who superseded the older ones.
    latest_waiter: Mutex<Waiter>,
    next_wait: AtomicU64,
    /// Closed because the app quits, not because the user closed the tab.
    quitting: AtomicBool,
    /// Comments waiting for their source lookup, handled in order.
    locator: Mutex<Option<std::sync::mpsc::Sender<Vec<FeedbackItem>>>>,
    snapshots: Mutex<Snapshots>,
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Document")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl Document {
    pub fn new(id: DocId, emitter: Arc<Emitter>, on_change: OnChange) -> Arc<Self> {
        Arc::new(Self {
            id,
            feedback: FeedbackQueue::default(),
            history: Mutex::default(),
            inner: Mutex::new(Inner::default()),
            emitter,
            on_change,
            version: AtomicU64::new(0),
            reload: Arc::new((Mutex::new(ReloadState::default()), Condvar::new())),
            compile_wait: (Mutex::new(0), Condvar::new()),
            compile_tx: watch::channel(0).0,
            waiters: Mutex::default(),
            latest_waiter: Mutex::default(),
            next_wait: AtomicU64::new(0),
            quitting: AtomicBool::new(false),
            locator: Mutex::new(None),
            snapshots: Mutex::new(Snapshots::default()),
        })
    }

    pub fn status(&self) -> DocStatus {
        let inner = self.inner.lock().unwrap();
        DocStatus {
            id: self.id,
            path: inner.pdf.as_ref().map(|p| p.display().to_string()),
            source: inner.source.as_ref().map(|p| p.display().to_string()),
            compile_error: inner.compile_error.clone(),
            compile_warning: inner.compile_warning.clone(),
            version: self.version.load(Ordering::SeqCst),
            listeners: self.feedback.listeners(),
            agents: {
                let mut names: Vec<String> = self
                    .waiters
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|(_, w)| w.name.clone())
                    .collect();
                names.sort();
                names.dedup();
                names
            },
            pending: self.feedback.len(),
            current_page: inner.current_page,
            page_count: inner.page_count,
        }
    }

    pub fn pdf(&self) -> Option<PathBuf> {
        self.inner.lock().unwrap().pdf.clone()
    }

    pub fn source(&self) -> Option<PathBuf> {
        self.inner.lock().unwrap().source.clone()
    }

    /// Path as the agent should pass it (`.typ` source if compiled by pdfnotator, else `.pdf`).
    pub fn display_path(&self) -> String {
        self.source()
            .or_else(|| self.pdf())
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    }

    /// Does `path` (canonical `.typ` or `.pdf`) refer to this document?
    pub fn matches(&self, path: &Path) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.pdf.as_deref() == Some(path) || inner.source.as_deref() == Some(path)
    }

    pub fn set_view(&self, page: u32, page_count: u32) {
        let mut inner = self.inner.lock().unwrap();
        inner.current_page = page;
        inner.page_count = page_count;
    }

    fn changed(&self) {
        (self.on_change)();
    }

    /// (Re)open the document from a canonical path. Blocking: for a `.typ`
    /// source this waits for the first compile.
    pub fn open(self: &Arc<Self>, path: &Path, kind: DocKind, root: Option<&Path>) -> Result<Opened, String> {
        let (pdf, compiled_version) = match kind {
            DocKind::Typst => {
                let already_compiling = {
                    let inner = self.inner.lock().unwrap();
                    inner.source.as_deref() == Some(path) && inner.typst.is_some()
                };
                if !already_compiling {
                    self.start_typst(path, root)?;
                }
                let (latest, err) = {
                    let inner = self.inner.lock().unwrap();
                    (
                        inner.revisions.back().map(|r| r.version),
                        inner.compile_error.clone(),
                    )
                };
                let Some(version) = latest else {
                    return Err(match err {
                        Some(err) => format!("typst could not compile {}:\n{err}", path.display()),
                        None => format!(
                            "{} is still compiling (first compile, maybe downloading packages) – call open_pdf \
                             again in a moment",
                            path.display()
                        ),
                    });
                };
                (path.with_extension("pdf"), Some(version))
            }
            DocKind::Pdf => {
                let mut inner = self.inner.lock().unwrap();
                // keep compiling when the source produces exactly this PDF
                if inner.source.as_ref().map(|s| s.with_extension("pdf")).as_deref() == Some(path) {
                    let version = inner.revisions.back().map(|r| r.version);
                    (path.to_path_buf(), version)
                } else {
                    Self::stop_typst(&mut inner);
                    (path.to_path_buf(), None)
                }
            }
        };

        // compiled documents reload on compile events, plain PDFs on file changes
        let watcher = match compiled_version {
            Some(_) => None,
            None => Some(self.watch_file(&pdf)?),
        };
        let (source, compile_error) = {
            let mut inner = self.inner.lock().unwrap();
            inner.pdf = Some(pdf.clone());
            inner.watcher = watcher;
            if inner.current_page == 0 {
                inner.current_page = 1;
            }
            (inner.source.clone(), inner.compile_error.clone())
        };
        let version = match compiled_version {
            Some(v) => v,
            None => self.version.fetch_add(1, Ordering::SeqCst) + 1,
        };
        self.emitter.emit(
            name::PDF_OPENED,
            json!({ "doc": self.id, "path": pdf.display().to_string(), "version": version }),
        );
        self.changed();
        Ok(Opened {
            pdf,
            source,
            compile_error,
        })
    }

    /// PDF bytes for viewers: for a compiled document the requested revision
    /// (default: the newest), so the bytes always match the version the viewer
    /// labels them with; for a plain PDF the file.
    pub fn pdf_bytes(&self, version: Option<u64>) -> Result<Vec<u8>, String> {
        let path = {
            let inner = self.inner.lock().unwrap();
            if inner.revisions.is_empty() {
                inner.pdf.clone().ok_or("document has no PDF yet")?
            } else {
                let rev = match version {
                    Some(v) => inner.revisions.iter().find(|r| r.version == v),
                    None => inner.revisions.back(),
                };
                rev.ok_or_else(|| format!("version {} is no longer available", version.unwrap_or_default()))?
                    .pdf
                    .clone()
            }
        };
        std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Watch the PDF's directory (tools may replace the file atomically).
    fn watch_file(self: &Arc<Self>, pdf: &Path) -> Result<RecommendedWatcher, String> {
        let dir = pdf.parent().ok_or("PDF has no parent directory")?;
        let file_name = pdf.file_name().map(std::ffi::OsStr::to_os_string);
        let doc = Arc::downgrade(self);
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            if event.paths.iter().any(|p| p.file_name() == file_name.as_deref())
                && let Some(doc) = doc.upgrade()
            {
                doc.schedule_reload();
            }
        })
        .map_err(|e| e.to_string())?;
        watcher
            .watch(dir, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;
        Ok(watcher)
    }

    /// Debounce change events on one reusable worker thread per document and wait
    /// for a stable file size, then notify the UI.
    fn schedule_reload(self: &Arc<Self>) {
        let (lock, cv) = &*self.reload;
        let should_spawn = {
            let mut state = lock.lock().unwrap();
            if state.stopped {
                return;
            }
            state.pending_at = Some(Instant::now() + RELOAD_DEBOUNCE);
            cv.notify_one();
            if state.worker_started {
                false
            } else {
                state.worker_started = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        let weak = Arc::downgrade(self);
        let reload = Arc::clone(&self.reload);
        std::thread::spawn(move || {
            let (lock, cv) = &*reload;
            loop {
                let mut state = lock.lock().unwrap();
                loop {
                    if state.stopped {
                        return;
                    }
                    let Some(deadline) = state.pending_at else {
                        state = cv.wait(state).unwrap();
                        continue;
                    };
                    let now = Instant::now();
                    if now >= deadline {
                        state.pending_at = None;
                        break;
                    }
                    let (guard, _) = cv.wait_timeout(state, deadline - now).unwrap();
                    state = guard;
                }
                drop(state);

                let Some(doc) = weak.upgrade() else {
                    return;
                };
                let Some(pdf) = doc.pdf() else {
                    continue;
                };
                // Wait briefly for a stable non-zero file size; abort early if a newer
                // filesystem event arrives or the document is closed.
                let mut last = None;
                let mut superseded = false;
                for _ in 0..20 {
                    let len = std::fs::metadata(&pdf).map(|m| m.len()).ok();
                    if len.is_some_and(|l| l > 0) && len == last {
                        break;
                    }
                    last = len;
                    let state = lock.lock().unwrap();
                    let (state, _) = cv
                        .wait_timeout_while(state, Duration::from_millis(60), |s| {
                            !s.stopped && s.pending_at.is_none()
                        })
                        .unwrap();
                    if state.stopped {
                        return;
                    }
                    if state.pending_at.is_some() {
                        superseded = true;
                        break;
                    }
                }
                if !superseded {
                    let still_idle = {
                        let s = lock.lock().unwrap();
                        !s.stopped && s.pending_at.is_none()
                    };
                    if still_idle {
                        let version = doc.version.fetch_add(1, Ordering::SeqCst) + 1;
                        doc.emitter.emit(
                            name::PDF_CHANGED,
                            json!({ "doc": doc.id, "path": pdf.display().to_string(), "version": version }),
                        );
                    }
                }
            }
        });
    }

    /// Start the Typst worker and block until the first compile finished (or failed).
    fn start_typst(self: &Arc<Self>, typ: &Path, root: Option<&Path>) -> Result<(), String> {
        {
            let mut inner = self.inner.lock().unwrap();
            Self::stop_typst(&mut inner);
        }
        let root = match root {
            Some(r) => std::fs::canonicalize(r).map_err(|e| format!("root {}: {e}", r.display()))?,
            None => typ.parent().unwrap_or_else(|| Path::new("/")).to_path_buf(),
        };
        let rev_dir =
            crate::compiler::revisions_dir().join(format!("{}-{}", self.id, uuid::Uuid::new_v4().simple()));
        let before = *self.compile_wait.0.lock().unwrap();
        let doc = Arc::downgrade(self);
        let worker = TypstWorker::spawn(default_command()?, typ, &root, &rev_dir, move |event| {
            if let Some(doc) = doc.upgrade() {
                doc.on_worker_event(event);
            }
        })?;
        {
            let mut inner = self.inner.lock().unwrap();
            inner.typst = Some(worker);
            inner.rev_dir = Some(rev_dir);
            inner.source = Some(typ.to_path_buf());
        }
        let (lock, cv) = &self.compile_wait;
        let guard = lock.lock().unwrap();
        let _ = cv.wait_timeout_while(guard, FIRST_COMPILE_TIMEOUT, |c| *c == before);
        Ok(())
    }

    /// Stop the worker and remove its revision PDFs.
    fn stop_typst(inner: &mut Inner) {
        inner.typst = None;
        inner.source = None;
        inner.compile_error = None;
        inner.compile_warning = None;
        inner.compile_deps.clear();
        inner.revisions.clear();
        inner.leases.clear();
        if let Some(dir) = inner.rev_dir.take() {
            // a worker still finishing a compile cannot recreate the folder
            if std::fs::remove_dir_all(&dir).is_err() {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    fn on_worker_event(&self, event: WorkerEvent) {
        match event {
            WorkerEvent::Compiling => {}
            WorkerEvent::Slow { secs } => {
                self.inner.lock().unwrap().compile_warning = Some(format!("still compiling after {secs} s"));
                self.changed();
            }
            WorkerEvent::Crashed { message } => self.on_compiled(Err(message), Vec::new(), Vec::new()),
            WorkerEvent::Compiled {
                generation,
                seq,
                ok,
                pdf,
                errors,
                warnings,
                deps,
            } => {
                let result = match (ok, pdf) {
                    (true, Some(pdf)) => Ok((generation, seq, pdf)),
                    _ => Err(errors.join("\n")),
                };
                self.on_compiled(result, warnings, deps);
            }
        }
    }

    fn on_compiled(
        &self,
        result: Result<(u64, u64, PathBuf), String>,
        warnings: Vec<String>,
        deps: Vec<Dep>,
    ) {
        let mut warnings = warnings;
        let new_version = match result {
            Ok((generation, seq, pdf)) => {
                let mut inner = self.inner.lock().unwrap();
                if let Some(target) = inner.source.as_ref().map(|s| s.with_extension("pdf"))
                    && let Err(e) = copy_atomically(&pdf, &target)
                {
                    warnings.push(format!("could not update {}: {e}", target.display()));
                }
                let version = self.version.fetch_add(1, Ordering::SeqCst) + 1;
                inner.revisions.push_back(Revision {
                    version,
                    generation,
                    seq,
                    pdf,
                });
                Self::prune_revisions(&mut inner);
                inner.compile_error = None;
                Some((version, inner.pdf.clone()))
            }
            Err(error) => {
                self.inner.lock().unwrap().compile_error = Some(error);
                None
            }
        };
        let error = {
            let mut inner = self.inner.lock().unwrap();
            if !deps.is_empty() {
                inner.compile_deps = deps;
            }
            inner.compile_warning = (!warnings.is_empty()).then(|| warnings.join("\n"));
            inner.compile_error.clone()
        };
        let next = {
            let mut count = self.compile_wait.0.lock().unwrap();
            *count += 1;
            *count
        };
        self.compile_wait.1.notify_all();
        let _ = self.compile_tx.send(next);
        self.emitter.emit(
            name::COMPILE,
            json!({ "doc": self.id, "ok": error.is_none(), "error": error }),
        );
        if let Some((version, Some(path))) = new_version {
            self.emitter.emit(
                name::PDF_CHANGED,
                json!({ "doc": self.id, "path": path.display().to_string(), "version": version }),
            );
        }
        self.changed();
    }

    /// Drop revisions nobody shows any more (the newest always stays; at most
    /// [`MAX_REVISIONS`]) and tell the worker which ones to keep.
    fn prune_revisions(inner: &mut Inner) {
        let now = Instant::now();
        inner
            .leases
            .retain(|_, (_, at)| now.duration_since(*at) < LEASE_TTL);
        let leased: std::collections::HashSet<u64> = inner
            .leases
            .values()
            .flat_map(|(v, _)| v.iter().copied())
            .collect();
        let newest = inner.revisions.back().map(|r| r.version);
        let mut kept: VecDeque<Revision> = VecDeque::new();
        for rev in inner.revisions.drain(..) {
            if Some(rev.version) == newest || leased.contains(&rev.version) {
                kept.push_back(rev);
            } else {
                let _ = std::fs::remove_file(&rev.pdf);
            }
        }
        while kept.len() > MAX_REVISIONS {
            if let Some(old) = kept.pop_front() {
                let _ = std::fs::remove_file(&old.pdf);
            }
        }
        inner.revisions = kept;
        if let Some(worker) = &inner.typst {
            let current = worker.generation();
            let seqs = inner
                .revisions
                .iter()
                .filter(|r| r.generation == current)
                .map(|r| r.seq)
                .collect();
            worker.keep(seqs);
        }
    }

    /// A viewer (`client`) reports the document versions it still shows.
    pub fn set_leases(&self, client: &str, versions: Vec<u64>) {
        let mut inner = self.inner.lock().unwrap();
        inner.leases.insert(client.to_owned(), (versions, Instant::now()));
        Self::prune_revisions(&mut inner);
    }

    /// Look up the sources of a comment's marks (blocking, bounded by [`LOCATE_BUDGET`]).
    fn locate(&self, item: &mut FeedbackItem) {
        let requests = std::mem::take(&mut item.locate);
        if requests.is_empty() {
            return;
        }
        let deadline = Instant::now() + LOCATE_BUDGET;
        let mut comment_hits: Vec<SourceHit> = Vec::new();
        let mut comment_more = 0;
        for req in requests {
            let Some(found) = self.lookup(item.page, &req, deadline) else {
                continue;
            };
            self.keep_snapshots(found.texts);
            let (hits, more) = (found.hits, found.more);
            match req.shape.and_then(|i| item.shapes.get_mut(i)) {
                Some(shape) => {
                    for hit in hits {
                        if !shape.source.contains(&hit) {
                            shape.source.push(hit);
                        }
                    }
                }
                None if req.shape.is_none() => {
                    comment_more += more;
                    for hit in hits {
                        let dup = comment_hits.iter().any(|h| {
                            h.file == hit.file && h.line_start == hit.line_start && h.line_end == hit.line_end
                        });
                        if !dup {
                            comment_hits.push(hit);
                        }
                    }
                }
                None => {}
            }
        }
        let extra = comment_hits.len().saturating_sub(MAX_SOURCES);
        comment_hits.truncate(MAX_SOURCES);
        item.source = comment_hits;
        item.source_more = comment_more + u32::try_from(extra).unwrap_or(u32::MAX);
    }

    fn lookup(&self, page: u32, req: &LocateRequest, deadline: Instant) -> Option<Mapping> {
        let (worker, generation, seq) = {
            let inner = self.inner.lock().unwrap();
            // only the revision the user actually saw – never "the newest"
            let rev = inner.revisions.iter().find(|r| r.version == req.revision)?;
            (inner.typst.as_ref()?.handle(), rev.generation, rev.seq)
        };
        let ask = |query: &crate::compiler::protocol::Query| {
            let left = deadline.checked_duration_since(Instant::now())?;
            worker.map(generation, seq, page, req.aspect, query.clone(), left)
        };
        let found = ask(&req.query)?;
        match &req.fallback {
            Some(fallback) if found.hits.is_empty() => ask(fallback),
            _ => Some(found),
        }
    }

    /// Keep file contents as compiled, for following source lines through edits.
    fn keep_snapshots(&self, texts: std::collections::BTreeMap<u64, String>) {
        let mut snap = self.snapshots.lock().unwrap();
        for (hash, text) in texts {
            if snap.texts.contains_key(&hash) {
                continue;
            }
            snap.bytes += text.len();
            snap.texts.insert(hash, Arc::from(text));
            snap.order.push_back(hash);
        }
        // oldest first; their comments then report "uncertain"
        while snap.bytes > MAX_SNAPSHOT_BYTES {
            let Some(old) = snap.order.pop_front() else { break };
            if let Some(text) = snap.texts.remove(&old) {
                snap.bytes -= text.len();
            }
        }
    }

    /// Fill in where each comment's source lines are now. Every file is read
    /// once, so all comments of one delivery see the same state.
    pub fn remap_sources(&self, items: &mut [FeedbackItem]) {
        let snapshots = self.snapshots.lock().unwrap().texts.clone();
        let mut current: HashMap<PathBuf, Option<String>> = HashMap::new();
        let mut remap = |hit: &mut SourceHit| {
            let Some(path) = hit.path.clone() else {
                return; // package files are not edited
            };
            let now = current
                .entry(path)
                .or_insert_with_key(|p| std::fs::read(p).ok().and_then(|b| String::from_utf8(b).ok()))
                .as_deref()
                .zip(snapshots.get(&hit.hash))
                .map_or_else(
                    || Now::uncertain(hit.line_start, hit.line_end),
                    |(new, old)| anchors::remap(old, new, hit.line_start, hit.line_end),
                );
            hit.now = Some(now);
        };
        for item in items {
            item.source.iter_mut().for_each(&mut remap);
            for shape in &mut item.shapes {
                shape.source.iter_mut().for_each(&mut remap);
            }
        }
    }

    /// Whether every file the last compile read still has the content it read.
    fn compile_is_current(&self) -> bool {
        let deps = self.inner.lock().unwrap().compile_deps.clone();
        !deps.is_empty()
            && deps
                .iter()
                .all(|d| std::fs::read(&d.path).map_or(0, |b| fingerprint(&b)) == d.hash)
    }

    /// Wait for the compile that covers the files as they are on disk now
    /// (the agent may just have saved) and return its error, if pdfnotator
    /// compiles the document.
    pub async fn settle_compile(&self) -> Option<String> {
        self.inner.lock().unwrap().typst.as_ref()?;
        let mut rx = self.compile_tx.subscribe();
        let deadline = tokio::time::Instant::now() + SETTLE_TIMEOUT;
        while !self.compile_is_current() {
            if tokio::time::timeout_at(deadline, rx.changed()).await.is_err() {
                let mut err = self
                    .inner
                    .lock()
                    .unwrap()
                    .compile_error
                    .clone()
                    .unwrap_or_default();
                if !err.is_empty() {
                    err.push('\n');
                }
                err.push_str("(still compiling the latest changes – this result may be outdated)");
                return Some(err);
            }
        }
        self.inner.lock().unwrap().compile_error.clone()
    }

    /// Queue comments from the UI. For a compiled document their sources are
    /// looked up first, on one thread per document so the order stays.
    pub fn submit(self: &Arc<Self>, items: Vec<FeedbackItem>) {
        let compiled = self.inner.lock().unwrap().typst.is_some();
        if !compiled {
            let mut items = items;
            for item in &mut items {
                item.locate.clear();
            }
            self.feedback.push(items);
            self.changed();
            return;
        }
        let mut locator = self.locator.lock().unwrap();
        let tx = locator.get_or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Vec<FeedbackItem>>();
            let doc = Arc::downgrade(self);
            std::thread::spawn(move || {
                while let Ok(mut items) = rx.recv() {
                    let Some(doc) = doc.upgrade() else { return };
                    for item in &mut items {
                        doc.locate(item);
                    }
                    doc.feedback.push(items);
                    doc.changed();
                }
            });
            tx
        });
        let _ = tx.send(items);
    }

    /// Block until the user sends feedback, `timeout` elapses, the tab is
    /// closed, `cancel` fires or a newer wait for this document starts.
    #[cfg(test)]
    pub async fn wait_for_feedback(
        &self,
        timeout: Duration,
        cancel: &tokio::sync::Notify,
    ) -> Result<Vec<FeedbackItem>, WaitEnd> {
        self.wait_for_feedback_as(timeout, cancel, Waiter::default())
            .await
    }

    /// Block until the user sends feedback, `timeout` elapses, the tab is
    /// closed, `cancel` fires or a newer wait for this document starts.
    /// `waiter` is the agent (shown in the UI; tells a superseded wait whether
    /// another agent took over).
    pub async fn wait_for_feedback_as(
        &self,
        timeout: Duration,
        cancel: &tokio::sync::Notify,
        waiter: Waiter,
    ) -> Result<Vec<FeedbackItem>, WaitEnd> {
        let token = self.next_wait.fetch_add(1, Ordering::SeqCst);
        *self.latest_waiter.lock().unwrap() = waiter.clone();
        self.waiters.lock().unwrap().push((token, waiter.clone()));
        let guard = WaiterGuard { doc: self, token };
        let outcome = self.feedback.wait(timeout, cancel, || self.changed()).await;
        // WaiterGuard::drop removes the waiter and emits one consistent status update
        drop(guard);
        let items = match outcome {
            WaitOutcome::Items(items) => items,
            WaitOutcome::TimedOut => return Err(WaitEnd::TimedOut),
            WaitOutcome::Closed if self.quitting.load(Ordering::SeqCst) => return Err(WaitEnd::Quit),
            WaitOutcome::Closed => return Err(WaitEnd::Closed),
            WaitOutcome::Superseded => {
                let latest = self.latest_waiter.lock().unwrap().clone();
                let by = (latest.client != waiter.client)
                    .then(|| latest.name.unwrap_or_else(|| "another agent".to_owned()));
                return Err(WaitEnd::Superseded { by });
            }
            WaitOutcome::Cancelled => return Err(WaitEnd::Cancelled),
        };
        {
            let mut history = self.history.lock().unwrap();
            history.extend(items.iter().cloned());
            let excess = history.len().saturating_sub(HISTORY_LIMIT);
            history.drain(..excess);
        }
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        self.emitter
            .emit(name::FEEDBACK_DELIVERED, json!({ "doc": self.id, "ids": ids }));
        Ok(items)
    }

    /// Put comments back that were handed out but never reached the agent
    /// (an MCP task result nobody fetched). They come before newer comments.
    pub fn requeue(&self, items: Vec<FeedbackItem>) {
        if items.is_empty() || self.feedback.is_closed() {
            return;
        }
        self.feedback.push_front(items);
        self.changed();
    }

    /// Delivered comments with these ids (latest version of each), in the requested order.
    pub fn delivered(&self, ids: &[String]) -> Vec<FeedbackItem> {
        let history = self.history.lock().unwrap();
        ids.iter()
            .filter_map(|id| history.iter().rev().find(|i| &i.id == id).cloned())
            .collect()
    }

    /// Show an agent message in the UI and mark comments as resolved.
    pub fn agent_message(&self, message: &str, resolved: &[String]) {
        self.emitter.emit(
            name::AGENT_MESSAGE,
            json!({ "doc": self.id, "message": message, "resolved": resolved }),
        );
    }

    /// Stop because the app quits: waiting agents are told to come back.
    pub fn quit(&self) {
        self.quitting.store(true, Ordering::SeqCst);
        self.close();
    }

    /// Stop watching and release waiting agents.
    pub fn close(&self) {
        self.feedback.close();
        {
            let mut inner = self.inner.lock().unwrap();
            Self::stop_typst(&mut inner);
            inner.watcher = None;
        }
        // ends the locator thread once it has handled what is queued
        self.locator.lock().unwrap().take();
        let (lock, cv) = &*self.reload;
        lock.lock().unwrap().stopped = true;
        cv.notify_all();
    }
}

/// Copy via a temporary file and rename, so readers never see half a PDF.
fn copy_atomically(from: &Path, to: &Path) -> std::io::Result<()> {
    let tmp = to.with_extension("pdf.pdfnotator-tmp");
    std::fs::copy(from, &tmp)?;
    std::fs::rename(&tmp, to).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::RecordingSink;
    use crate::feedback::item;

    fn doc() -> (Arc<Document>, Arc<RecordingSink>) {
        let sink = Arc::new(RecordingSink::default());
        let emitter = Arc::new(Emitter::default());
        emitter.set(sink.clone());
        (Document::new(1, emitter, Arc::new(|| {})), sink)
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !f() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        f()
    }

    #[test]
    fn change_on_disk_triggers_reload_event() {
        let (doc, sink) = doc();
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF-1.7 v1").unwrap();
        doc.open(&pdf.canonicalize().unwrap(), DocKind::Pdf, None)
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(&pdf, b"%PDF-1.7 v2 changed").unwrap();
        assert!(
            wait_until(|| sink.last(name::PDF_CHANGED).is_some()),
            "{:?}",
            sink.names()
        );
        assert_eq!(sink.last(name::PDF_CHANGED).unwrap()["doc"], 1);
    }

    #[tokio::test]
    async fn feedback_roundtrip_and_close() {
        let (doc, sink) = doc();
        doc.submit(vec![item("c1")]);
        let got = doc
            .wait_for_feedback(Duration::from_secs(1), &tokio::sync::Notify::new())
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            sink.last(name::FEEDBACK_DELIVERED),
            Some(json!({ "doc": 1, "ids": ["c1"] }))
        );
        assert_eq!(
            doc.wait_for_feedback(Duration::ZERO, &tokio::sync::Notify::new())
                .await,
            Err(WaitEnd::TimedOut)
        );

        let waiter = {
            let doc = doc.clone();
            tokio::spawn(async move {
                doc.wait_for_feedback(Duration::from_secs(30), &tokio::sync::Notify::new())
                    .await
            })
        };
        while doc.feedback.listeners() == 0 {
            tokio::task::yield_now().await;
        }
        doc.close();
        assert_eq!(waiter.await.unwrap(), Err(WaitEnd::Closed));
    }

    #[test]
    fn typst_source_is_compiled_and_errors_reported() {
        let (doc, sink) = doc();
        let dir = tempfile::tempdir().unwrap();
        let typ = dir.path().join("doc.typ");
        std::fs::write(&typ, "= Title").unwrap();
        let typ = typ.canonicalize().unwrap();
        let opened = doc.open(&typ, DocKind::Typst, None).unwrap();
        assert!(opened.pdf.exists());
        assert!(opened.compile_error.is_none());
        assert!(doc.matches(&typ) && doc.matches(&opened.pdf));

        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&typ, "= Title\n#broken(").unwrap();
        assert!(wait_until(|| doc.status().compile_error.is_some()));
        assert!(doc.status().compile_error.unwrap().contains("unclosed"));
        assert_eq!(sink.last(name::COMPILE).unwrap()["ok"], json!(false));

        // opening the produced PDF keeps compiling the source
        doc.open(&opened.pdf, DocKind::Pdf, None).unwrap();
        assert!(doc.source().is_some());
        doc.close();
    }

    #[test]
    fn broken_typst_without_pdf_is_an_error() {
        let (doc, _) = doc();
        let dir = tempfile::tempdir().unwrap();
        let typ = dir.path().join("bad.typ");
        std::fs::write(&typ, "#broken(").unwrap();
        let err = doc
            .open(&typ.canonicalize().unwrap(), DocKind::Typst, None)
            .unwrap_err();
        assert!(err.contains("could not compile"), "{err}");
        doc.close();
    }

    fn typst_doc(files: &[(&str, &str)]) -> (Arc<Document>, Arc<RecordingSink>, tempfile::TempDir, PathBuf) {
        let (doc, sink) = doc();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for (name, text) in files {
            std::fs::write(root.join(name), text).unwrap();
        }
        (doc, sink, dir, root)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reply_sees_error_saved_in_included_file() {
        let (doc, _, _dir, root) = typst_doc(&[("main.typ", "#include \"part.typ\""), ("part.typ", "fine")]);
        let main = root.join("main.typ");
        tokio::task::block_in_place(|| doc.open(&main, DocKind::Typst, None)).unwrap();
        assert_eq!(doc.settle_compile().await, None);
        // the agent saves a broken include and replies right away
        std::fs::write(root.join("part.typ"), "#broken(").unwrap();
        let err = doc.settle_compile().await.expect("error expected");
        assert!(err.starts_with("part.typ:1:"), "{err}");
        std::fs::write(root.join("part.typ"), "fixed").unwrap();
        assert_eq!(doc.settle_compile().await, None);
        doc.close();
    }

    #[test]
    fn pdf_bytes_match_the_requested_revision() {
        let (doc, sink, _dir, root) = typst_doc(&[("main.typ", "= One")]);
        let main = root.join("main.typ");
        doc.open(&main, DocKind::Typst, None).unwrap();
        let v1 = doc.status().version;
        doc.set_leases("desktop", vec![v1]); // the viewer still shows it
        let one = doc.pdf_bytes(Some(v1)).unwrap();
        assert!(one.starts_with(b"%PDF"));
        assert_eq!(
            std::fs::read(root.join("main.pdf")).unwrap(),
            one,
            "PDF next to the source"
        );

        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(&main, "= Two, a longer title").unwrap();
        // (macOS may report the file's creation late: an extra compile of the
        // old content is fine, so wait for the new content, not just a version)
        assert!(wait_until(|| doc.pdf_bytes(None).is_ok_and(|b| b != one)));
        let v2 = doc.status().version;
        assert!(wait_until(|| sink.last(name::PDF_CHANGED).unwrap()["version"]
            .as_u64()
            == Some(v2)));
        assert_eq!(
            doc.pdf_bytes(Some(v1)).unwrap(),
            one,
            "older revision still served"
        );
        assert_ne!(doc.pdf_bytes(Some(v2)).unwrap(), one);
        assert_eq!(doc.pdf_bytes(None).unwrap(), doc.pdf_bytes(Some(v2)).unwrap());
        assert!(doc.pdf_bytes(Some(999)).is_err());
        doc.close();
    }

    #[test]
    fn closing_removes_revisions() {
        let (doc, _, _dir, root) = typst_doc(&[("main.typ", "= One")]);
        doc.open(&root.join("main.typ"), DocKind::Typst, None).unwrap();
        let rev_dir = doc.inner.lock().unwrap().rev_dir.clone().unwrap();
        assert!(rev_dir.read_dir().unwrap().next().is_some());
        doc.close();
        assert!(
            wait_until(|| !rev_dir.exists()),
            "{} still exists",
            rev_dir.display()
        );
    }

    fn located(id: &str, revision: u64) -> FeedbackItem {
        let mut it = item(id);
        it.kind = crate::feedback::FeedbackKind::Area;
        it.page = 1;
        it.locate = vec![LocateRequest {
            revision,
            aspect: None,
            shape: None,
            query: crate::compiler::protocol::Query::Area {
                rect: [0.0, 0.0, 1.0, 1.0],
                largest: false,
            },
            fallback: None,
        }];
        it
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn comments_get_sources_and_keep_their_order() {
        let (doc, _, _dir, root) = typst_doc(&[
            ("main.typ", "= Title\n#include \"part.typ\"\n"),
            ("part.typ", "Some words in the part.\n"),
        ]);
        tokio::task::block_in_place(|| doc.open(&root.join("main.typ"), DocKind::Typst, None)).unwrap();
        let v = doc.status().version;
        doc.submit(vec![located("c1", v)]);
        doc.submit(vec![item("c2")]);
        doc.submit(vec![located("c3", v + 100)]); // a version nobody has: no source
        let mut got = Vec::new();
        while got.len() < 3 {
            got.extend(
                doc.wait_for_feedback(Duration::from_secs(10), &tokio::sync::Notify::new())
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(
            got.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["c1", "c2", "c3"]
        );
        let files: Vec<&str> = got[0].source.iter().map(|h| h.file.as_str()).collect();
        assert_eq!(files, ["main.typ", "part.typ"], "{:?}", got[0].source);
        assert_eq!(got[0].source[1].line_start, 1);
        assert_eq!(got[2].source, Vec::new());
        doc.close();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn source_lines_follow_later_edits() {
        let (doc, _, _dir, root) = typst_doc(&[
            ("main.typ", "= Title\n#include \"part.typ\"\n"),
            ("part.typ", "First paragraph.\n\nSecond paragraph.\n"),
        ]);
        tokio::task::block_in_place(|| doc.open(&root.join("main.typ"), DocKind::Typst, None)).unwrap();
        let v = doc.status().version;
        doc.submit(vec![located("c1", v)]);
        let mut got = doc
            .wait_for_feedback(Duration::from_secs(10), &tokio::sync::Notify::new())
            .await
            .unwrap();
        let line_of = |items: &[FeedbackItem], snippet: &str| {
            items[0]
                .source
                .iter()
                .find(|h| h.snippet == snippet)
                .map(|h| h.now.map(|n| (n.status, n.line_start)))
        };
        doc.remap_sources(&mut got);
        // the whole page: both paragraphs make one range, lines 1–3
        assert_eq!(
            line_of(&got, "First paragraph."),
            Some(Some((anchors::Status::Exact, 1))),
            "{:?}",
            got[0].source
        );
        // the agent inserts lines above while the comment waits
        std::fs::write(
            root.join("part.typ"),
            "#set par(justify: true)\n\nFirst paragraph.\n\nSecond paragraph.\n",
        )
        .unwrap();
        doc.remap_sources(&mut got);
        assert_eq!(
            line_of(&got, "First paragraph."),
            Some(Some((anchors::Status::Moved, 3)))
        );
        std::fs::write(
            root.join("part.typ"),
            "First paragraph.\n\nSecond one, rewritten.\n",
        )
        .unwrap();
        doc.remap_sources(&mut got);
        assert_eq!(
            line_of(&got, "First paragraph."),
            Some(Some((anchors::Status::Edited, 1)))
        );
        std::fs::remove_file(root.join("part.typ")).unwrap();
        doc.remap_sources(&mut got);
        assert_eq!(
            line_of(&got, "First paragraph."),
            Some(Some((anchors::Status::Uncertain, 1)))
        );
        doc.close();
    }

    #[test]
    fn leased_revisions_survive_newer_compiles() {
        let (doc, _, _dir, root) = typst_doc(&[("main.typ", "= One")]);
        let main = root.join("main.typ");
        doc.open(&main, DocKind::Typst, None).unwrap();
        let v1 = doc.status().version;
        doc.set_leases("desktop", vec![v1]);
        for i in 0..4 {
            std::thread::sleep(Duration::from_millis(150));
            let before = doc.status().version;
            std::fs::write(&main, format!("= Version {i}")).unwrap();
            assert!(wait_until(|| doc.status().version > before));
        }
        assert!(doc.pdf_bytes(Some(v1)).is_ok(), "leased version is kept");
        let unleased = v1 + 1;
        assert!(
            doc.pdf_bytes(Some(unleased)).is_err(),
            "unleased old version is dropped"
        );
        doc.close();
    }

    #[tokio::test]
    async fn requeued_comments_come_first() {
        let (doc, _) = doc();
        doc.submit(vec![item("c2")]);
        doc.requeue(vec![item("c1")]);
        let items = doc
            .wait_for_feedback(Duration::from_secs(1), &tokio::sync::Notify::new())
            .await
            .unwrap();
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["c1", "c2"]
        );
    }

    #[test]
    fn reload_burst_coalesces_on_single_worker() {
        let (doc, sink) = doc();
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("a.pdf");
        std::fs::write(&pdf, b"%PDF-1.7 v0").unwrap();
        doc.open(&pdf.canonicalize().unwrap(), DocKind::Pdf, None)
            .unwrap();
        sink.0.lock().unwrap().clear();

        for i in 0..25 {
            std::fs::write(&pdf, format!("%PDF-1.7 v{i}")).unwrap();
            doc.schedule_reload();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(wait_until(|| sink.last(name::PDF_CHANGED).is_some()));
        let reloads = sink
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(ev, _)| ev == name::PDF_CHANGED)
            .count();
        assert!(reloads <= 2, "expected coalesced reloads, got {reloads}");
        doc.close();
        assert!(doc.reload.0.lock().unwrap().stopped);
    }
}
