//! The Typst worker process (`pdfnotator --typst-worker`): compiles one
//! project, watches its files and writes a PDF per successful compile.
//!
//! Runs in its own process so a Typst panic (the release build aborts on
//! panic) or a compile that never ends cannot take the app down, and so all
//! memory of a document is freed when its worker exits.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use super::locate::{Revision, locate};
use super::protocol::{Event, Request, recv, send};
use super::world::ProjectWorld;

/// Editors save in several steps; wait this long after the last change.
const DEBOUNCE: Duration = Duration::from_millis(50);

/// Entry point of `pdfnotator --typst-worker`.
pub fn run_worker() {
    let stdout: Arc<Mutex<dyn Write + Send>> = Arc::new(Mutex::new(std::io::stdout()));
    // `stdin().lock()` is not `Send`, and the input is read on its own thread
    #[allow(unknown_lints, clippy::bufreader_stdin)]
    let input = std::io::BufReader::new(std::io::stdin());
    serve(input, &stdout);
}

enum Msg {
    Req(Request),
    Changed,
    InputClosed,
}

type Output = Arc<Mutex<dyn Write + Send>>;

fn emit(out: &Output, ev: &Event) {
    let _ = send(&mut *out.lock().unwrap(), ev);
}

/// Serve requests from `input` until it closes.
pub fn serve(input: impl BufRead + Send + 'static, out: &Output) {
    let (tx, rx) = mpsc::channel::<Msg>();
    let req_tx = tx.clone();
    std::thread::spawn(move || {
        let mut input = input;
        while let Some(req) = recv::<Request>(&mut input) {
            if req_tx.send(Msg::Req(req)).is_err() {
                return;
            }
        }
        let _ = req_tx.send(Msg::InputClosed);
    });

    let mut state = State::new(out.clone(), tx);
    let mut due: Option<Instant> = None;
    loop {
        let msg = match due {
            Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match msg {
            Ok(Msg::Req(Request::Open {
                main,
                root,
                rev_dir,
                deps_hint,
                compile_now,
            })) => {
                state.open(&main, &root, rev_dir, &deps_hint);
                if compile_now {
                    due = Some(Instant::now());
                }
            }
            Ok(Msg::Req(Request::Keep { seqs })) => state.keep(&seqs),
            Ok(Msg::Req(Request::Map(req))) => {
                let found = state
                    .revisions
                    .get(&req.seq)
                    .map(|rev| locate(rev, req.page, req.aspect, &req.query))
                    .unwrap_or_default();
                emit(
                    &state.out,
                    &Event::Mapped {
                        id: req.id,
                        hits: found.hits,
                        more: found.more,
                        texts: found.texts.into_iter().collect(),
                    },
                );
            }
            Ok(Msg::Changed) => due = Some(Instant::now() + DEBOUNCE),
            Err(RecvTimeoutError::Timeout) => {
                due = None;
                state.compile();
            }
            Ok(Msg::InputClosed) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    state.cleanup();
}

struct State {
    out: Output,
    tx: mpsc::Sender<Msg>,
    world: Option<ProjectWorld>,
    rev_dir: PathBuf,
    /// Watched files, shared with the watcher callback.
    watched: Arc<Mutex<HashSet<PathBuf>>>,
    watched_dirs: HashSet<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    /// Set by the watcher; `Changed` is sent once per compile cycle.
    changed: Arc<AtomicBool>,
    seq: u64,
    /// Revision PDFs written by this worker.
    pdfs: BTreeMap<u64, PathBuf>,
    /// Compiled documents with their sources, for mapping.
    revisions: BTreeMap<u64, Revision>,
}

impl State {
    fn new(out: Output, tx: mpsc::Sender<Msg>) -> Self {
        Self {
            out,
            tx,
            world: None,
            rev_dir: PathBuf::new(),
            watched: Arc::default(),
            watched_dirs: HashSet::new(),
            watcher: None,
            changed: Arc::default(),
            seq: 0,
            pdfs: BTreeMap::new(),
            revisions: BTreeMap::new(),
        }
    }

    fn open(&mut self, main: &Path, root: &Path, rev_dir: PathBuf, deps_hint: &[PathBuf]) {
        let _ = std::fs::create_dir_all(&rev_dir);
        self.rev_dir = rev_dir;
        match ProjectWorld::new(main, root) {
            Ok(world) => self.world = Some(world),
            Err(e) => {
                self.seq += 1;
                emit(
                    &self.out,
                    &Event::Compiled {
                        seq: self.seq,
                        ok: false,
                        pdf: None,
                        errors: vec![format!("error: {e}")],
                        warnings: Vec::new(),
                        deps: Vec::new(),
                    },
                );
                return;
            }
        }
        let mut files: Vec<PathBuf> = deps_hint.to_vec();
        files.push(main.to_path_buf());
        self.watch(&files);
    }

    /// Watch exactly `files` (their folders, non-recursively: editors often
    /// save by writing a new file and renaming it over the old one).
    fn watch(&mut self, files: &[PathBuf]) {
        if self.watcher.is_none() {
            let watched = Arc::clone(&self.watched);
            let changed = Arc::clone(&self.changed);
            let out = self.out.clone();
            let tx = self.tx.clone();
            let created = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                let Ok(event) = res else { return };
                if matches!(event.kind, notify::EventKind::Access(_)) {
                    return;
                }
                let hit = {
                    let watched = watched.lock().unwrap();
                    event.paths.iter().any(|p| watched.contains(p))
                };
                if hit {
                    if !changed.swap(true, Ordering::SeqCst) {
                        emit(&out, &Event::Changed);
                    }
                    let _ = tx.send(Msg::Changed);
                }
            });
            match created {
                Ok(w) => self.watcher = Some(w),
                Err(e) => {
                    eprintln!("file watching unavailable: {e}");
                    return;
                }
            }
        }
        let dirs: HashSet<PathBuf> = files
            .iter()
            .filter_map(|f| f.parent().map(Path::to_path_buf))
            .collect();
        let watcher = self.watcher.as_mut().expect("created above");
        for dir in self.watched_dirs.difference(&dirs) {
            let _ = watcher.unwatch(dir);
        }
        for dir in dirs.difference(&self.watched_dirs) {
            if let Err(e) = watcher.watch(dir, RecursiveMode::NonRecursive) {
                eprintln!("cannot watch {}: {e}", dir.display());
            }
        }
        self.watched_dirs = dirs;
        *self.watched.lock().unwrap() = files.iter().cloned().collect();
    }

    fn compile(&mut self) {
        let Some(world) = self.world.as_mut() else { return };
        self.changed.store(false, Ordering::SeqCst);
        emit(&self.out, &Event::Compiling);
        let compiled = world.compile();
        let main = world.main_path();
        self.seq += 1;
        let seq = self.seq;
        let mut errors = compiled.errors;
        let bytes = compiled.document.as_ref().and_then(|doc| {
            match typst_pdf::pdf(doc, &typst_pdf::PdfOptions::default()) {
                Ok(bytes) => Some(bytes),
                Err(diags) => {
                    errors.extend(diags.iter().map(|d| format!("error: {}", d.message)));
                    None
                }
            }
        });
        let pdf = bytes.and_then(|bytes| match self.write_pdf(seq, &bytes) {
            Ok(path) => Some(path),
            Err(e) => {
                errors.push(format!("error: cannot write the PDF: {e}"));
                None
            }
        });
        if pdf.is_some()
            && let Some(doc) = compiled.document
        {
            self.revisions.insert(seq, Revision::new(doc, compiled.sources));
        }
        let mut files: Vec<PathBuf> = compiled.dependencies.iter().map(|d| d.path.clone()).collect();
        files.extend(main);
        self.watch(&files);
        emit(
            &self.out,
            &Event::Compiled {
                seq,
                ok: pdf.is_some(),
                pdf,
                errors,
                warnings: compiled.warnings,
                deps: compiled.dependencies,
            },
        );
    }

    fn write_pdf(&mut self, seq: u64, bytes: &[u8]) -> std::io::Result<PathBuf> {
        let name = format!("w{}-{seq}.pdf", std::process::id());
        let path = self.rev_dir.join(&name);
        let tmp = self.rev_dir.join(format!("{name}.tmp"));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &path)?;
        self.pdfs.insert(seq, path.clone());
        Ok(path)
    }

    fn keep(&mut self, seqs: &[u64]) {
        let newest = self.pdfs.keys().next_back().copied();
        self.revisions
            .retain(|seq, _| seqs.contains(seq) || Some(*seq) == newest);
        self.pdfs.retain(|seq, path| {
            let keep = seqs.contains(seq) || Some(*seq) == newest;
            if !keep {
                let _ = std::fs::remove_file(path);
            }
            keep
        });
    }

    fn cleanup(&mut self) {
        for path in self.pdfs.values() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Read};

    /// A worker served in-process over pipes.
    struct Harness {
        requests: std::io::PipeWriter,
        events: mpsc::Receiver<Event>,
    }

    impl Harness {
        fn start() -> Self {
            let (req_r, req_w) = std::io::pipe().unwrap();
            let (ev_r, ev_w) = std::io::pipe().unwrap();
            let out: Output = Arc::new(Mutex::new(ev_w));
            std::thread::spawn(move || serve(BufReader::new(req_r), &out));
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut r = BufReader::new(ev_r);
                while let Some(ev) = recv::<Event>(&mut r) {
                    if tx.send(ev).is_err() {
                        return;
                    }
                }
            });
            Self {
                requests: req_w,
                events: rx,
            }
        }

        fn send(&mut self, req: &Request) {
            send(&mut self.requests, req).unwrap();
        }

        /// Next `Compiled` event (skipping progress events).
        fn compiled(&self) -> Event {
            loop {
                let ev = self
                    .events
                    .recv_timeout(Duration::from_secs(30))
                    .expect("no event");
                if matches!(ev, Event::Compiled { .. }) {
                    return ev;
                }
            }
        }
    }

    fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for (name, text) in files {
            std::fs::write(root.join(name), text).unwrap();
        }
        (dir, root)
    }

    fn open(h: &mut Harness, root: &Path) {
        h.send(&Request::Open {
            main: root.join("main.typ"),
            root: root.to_path_buf(),
            rev_dir: root.join("rev"),
            deps_hint: Vec::new(),
            compile_now: true,
        });
    }

    #[test]
    fn worker_compiles_and_recompiles_after_atomic_save() {
        let (_dir, root) = project(&[("main.typ", "= One")]);
        let mut h = Harness::start();
        open(&mut h, &root);
        let Event::Compiled { ok, pdf, seq, .. } = h.compiled() else {
            unreachable!()
        };
        assert!(ok);
        let first = pdf.unwrap();
        let mut bytes = Vec::new();
        std::fs::File::open(&first)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.starts_with(b"%PDF"));

        // save like an editor: write a temp file, rename it over the source
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(root.join("main.typ.swp"), "= Two").unwrap();
        std::fs::rename(root.join("main.typ.swp"), root.join("main.typ")).unwrap();
        let Event::Compiled { ok, seq: seq2, .. } = h.compiled() else {
            unreachable!()
        };
        assert!(ok);
        assert!(seq2 > seq);
    }

    #[test]
    fn worker_reports_errors_and_deps() {
        let (_dir, root) = project(&[("main.typ", "#include \"part.typ\""), ("part.typ", "#foo(")]);
        let mut h = Harness::start();
        open(&mut h, &root);
        let Event::Compiled {
            ok,
            errors,
            deps,
            pdf,
            ..
        } = h.compiled()
        else {
            unreachable!()
        };
        assert!(!ok);
        assert!(pdf.is_none());
        assert!(errors[0].starts_with("part.typ:"), "{errors:?}");
        assert!(deps.iter().any(|d| d.path == root.join("part.typ")), "{deps:?}");

        // fixing the included file recompiles
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(root.join("part.typ"), "fixed").unwrap();
        // macOS may report the files' creation late and compile the broken state
        // once more first; the fix must still lead to a good compile
        while !matches!(h.compiled(), Event::Compiled { ok: true, .. }) {}
    }

    #[test]
    fn keep_drops_other_revisions_and_closing_input_cleans_up() {
        let (_dir, root) = project(&[("main.typ", "= One")]);
        let mut h = Harness::start();
        open(&mut h, &root);
        let Event::Compiled { pdf: Some(first), .. } = h.compiled() else {
            panic!()
        };
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(root.join("main.typ"), "= Two").unwrap();
        let Event::Compiled {
            pdf: Some(second), ..
        } = h.compiled()
        else {
            panic!()
        };
        h.send(&Request::Keep { seqs: Vec::new() });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!first.exists(), "older revision is dropped");
        assert!(second.exists(), "newest revision is always kept");
        drop(h.requests);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!second.exists(), "closing the input removes all revisions");
    }
}
