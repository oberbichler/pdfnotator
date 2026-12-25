# Typst eingebettet – Umsetzungsplan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** pdfnotator kompiliert `.typ` selbst (Worker-Prozess) und liefert dem Agenten zu jedem Kommentar die Quellstelle, umgerechnet auf den Stand beim Abholen.

**Architecture:** Ein Worker-Prozess pro Dokument (`pdfnotator --typst-worker`) hält die Typst-`World`, überwacht die Abhängigkeiten, kompiliert, schreibt Revisions-PDFs und beantwortet Zuordnungsanfragen. Der App-Prozess vergibt Revisionen, liefert Viewern Bytes + Revision, verwaltet Anker und rechnet Zeilen um.

**Tech Stack:** Rust (Tauri 2), `typst`/`typst-layout`/`typst-pdf`/`typst-ide`/`typst-kit` 0.15.1, `comemo` 0.5, `similar` 3 (Patience), `notify` 8, `ureq` 3 + rustls; Frontend TypeScript/vitest.

**Spec:** `docs/superpowers/specs/2026-12-21-embedded-typst-design.md`

## Global Constraints

- MSRV `rust-version = "1.92"`; Typst-Crates exakt 0.15.1.
- Release-Profil bleibt `panic = "abort"`, `opt-level = "s"`; Override `opt-level = 3` für `typst*`, `comemo`, `krilla*`, `hayro*`, `rustybuzz`, `ttf-parser`, `skrifa`, `read-fonts`, `wasmi*`; Dev-Profil Abhängigkeiten `opt-level = 2`.
- Kein OpenSSL; Downloads über `ureq` 3 + rustls (Timeouts: Verbindung 10 s, Antwort 30 s, Body 300 s).
- Neue Protokollfelder immer `#[serde(default)]`/optional.
- Texte: en dash (–), nie em dash; keine Erwähnung von Claude/Copilot in Commits/PRs.
- Commits signiert, Autor „Thomas Oberbichler“ (`GIT_AUTHOR_NAME`/`GIT_COMMITTER_NAME`).
- Pflicht-Checks: `npm run check` lokal grün vor jedem PR.

## Review Focus

1. Editor speichert per Umbenennen (vim, VS Code „atomic save“) → Neukompilieren muss trotzdem ausgelöst werden (Test in Task 3).
2. Agent speichert eingebundene Datei mit Fehler und ruft sofort `reply` → `reply` meldet den Fehler (Test in Task 5).
3. Dokument wird geschlossen, während eine Kompilierung läuft → kein verwaister Prozess, keine Revisionsdateien bleiben (Test in Task 4).
4. Kommentar auf Inhaltsverzeichnis/Kopfzeile → `generated`, nie `exact` (Test in Task 8).
5. Wiederholte Zeilen (`]`, Leerzeilen) zwischen Kommentar und Abholung eingefügt → nie `moved` an falscher Stelle (Eigenschaftstest in Task 10).

---

## PR 1 – Kompilieren im Worker-Prozess

### Task 1: World, Downloader, Diagnosen (erledigt im Probelauf)

**Files:** Create `src-tauri/src/compiler/{mod.rs,world.rs,downloader.rs}`; Modify `src-tauri/Cargo.toml`, `src-tauri/src/lib.rs`.

**Interfaces – Produces:**

- `ProjectWorld::new(main: &Path, root: &Path) -> Result<ProjectWorld, String>`
- `ProjectWorld::compile(&mut self) -> Compiled { document: Option<Arc<PagedDocument>>, errors: Vec<String>, warnings: Vec<String>, dependencies: Vec<PathBuf> }`
- `ProjectWorld::source_of(FileId) -> Option<Source>`, `display_path(FileId) -> String`
- Diagnoseformat `pfad:zeile:spalte: error: meldung` + `\n  hint: …`, max. 10 Fehler / 5 Warnungen.

- [x] Tests `compiles_the_example_report`, `errors_carry_file_line_and_column` grün.

### Task 2: Protokoll und Fingerprints

**Files:** Create `src-tauri/src/compiler/protocol.rs`.

**Interfaces – Produces:**

- `enum Request { Open { main, root, rev_dir, deps_hint: Vec<PathBuf>, compile_now: bool }, Keep { seqs: Vec<u64> }, Map(MapRequest) /* PR 2 */ }` – serde, `tag = "cmd"`, eine JSON-Zeile pro Nachricht.
- `enum Event { Compiling, Changed, Compiled { seq: u64, ok: bool, pdf: Option<PathBuf>, errors: Vec<String>, warnings: Vec<String>, deps: Vec<Dep> }, Mapped(MapResponse) /* PR 2 */ }`, `tag = "ev"`.
- `struct Dep { path: PathBuf, hash: u64 }`
- `fn fingerprint(bytes: &[u8]) -> u64` – entfernt UTF-8-BOM, hasht mit `DefaultHasher`.

- [x] Test `fingerprint_ignores_bom`: `fingerprint(b"\xEF\xBB\xBFa") == fingerprint(b"a")`.
- [x] Test `messages_roundtrip`: jede Variante → JSON-Zeile ohne `\n` → zurück gleich.

### Task 3: Worker-Prozess

**Files:** Create `src-tauri/src/compiler/worker.rs`; Modify `src-tauri/src/lib.rs` (`Cli::TypstWorker` für `--typst-worker`).

**Interfaces – Produces:** `pub fn run_worker() -> !` (liest `Request`s von stdin, schreibt `Event`s auf stdout).

Verhalten: Nach `Open` → `ProjectWorld`; überwacht die Ordner der Abhängigkeiten (`notify`, NonRecursive), filtert auf Abhängigkeitspfade, Entprellung 50 ms; sendet `Changed` bei jeder Änderung (auch während einer Kompilierung), `Compiling` vor jedem Lauf; schreibt PDF nach `rev_dir/w<pid>-<seq>.pdf` (temp + rename); `deps` mit Fingerprints der von Typst gelesenen Inhalte; Änderungen während Lauf → genau ein Nachlauf. stdin geschlossen → Prozess endet. `Keep` löscht Revisionsdateien/Dokumente mit anderer `seq` (außer der neuesten).

- [x] Test `worker_compiles_and_recompiles` (startet `run_worker`-Logik über eine In-Process-Schleife mit Pipes): Open → `Compiled{ok}` mit existierender PDF; Datei per Umbenennen ersetzen → zweites `Compiled`.
- [x] Test `worker_reports_errors_and_deps`: Fehler in `part.typ` → `Compiled{ok:false, errors[0] startet mit "part.typ:"}`, `deps` enthält `part.typ`.

### Task 4: Worker-Steuerung im App-Prozess

**Files:** Create `src-tauri/src/compiler/client.rs`.

**Interfaces – Produces:**

- `TypstWorker::spawn(main: &Path, root: &Path, rev_dir: &Path, on_event: impl Fn(WorkerEvent) + Send + Sync + 'static) -> Result<TypstWorker, String>`; Drop beendet den Prozess (stdin schließen, nach 1 s kill).
- `enum WorkerEvent { Compiling, Compiled { seq, ok, pdf, errors, warnings, deps }, Slow { secs: u64 }, Crashed { message: String } }`.
- Watchdog: > 30 s im Lauf → `Slow`; `Changed` während > 30 s Lauf → Neustart mit `compile_now: true`; > 5 min → kill + `Crashed`. Absturz → `Crashed{stderr-Ende}`, Neustart mit `compile_now: false` und `deps_hint` = letzte Abhängigkeiten. Generationsnummer: Events alter Instanzen verwerfen.
- Worker-Binary: `std::env::current_exe()`; in Tests per `PDFNOTATOR_WORKER_EXE` überschreibbar (Cargo setzt `CARGO_BIN_EXE_pdfnotator` nur für Integrationstests – Unit-Tests nutzen eine In-Process-Fabrik `spawn_with(command)`).

- [x] Test `crash_is_reported_and_worker_restarts_on_change` (Fake-Worker-Skript, das abstürzt).
- [x] Test `stale_generation_events_are_ignored`.
- [x] Test `drop_kills_process`.

### Task 5: Document auf Worker + Revisionen umstellen

**Files:** Modify `src-tauri/src/document.rs`, `src-tauri/src/commands.rs` (`read_pdf(doc, version)`), `src-tauri/src/remote.rs` (`/remote/pdf/{doc}?v=`), `src/backend.ts`/`src/main.ts` (Version beim Laden mitgeben), `src-tauri/src/mcp/tools.rs`; Delete `src-tauri/src/typst.rs`.

**Interfaces – Produces:**

- `Document::pdf_bytes(version: Option<u64>) -> Result<(u64, Vec<u8>), String>` – für kompilierte Dokumente aus der Revisionsdatei; reine PDFs wie bisher.
- `Revision { version: u64, seq: u64, pdf: PathBuf, deps: Vec<Dep> }` (letzte 3 behalten, PR 2 ersetzt das durch Leases).
- `settle_compile()` vergleicht Fingerprints der Platte mit `deps` der letzten Kompilierung; bei Abweichung Warten auf das nächste `Compiled` (max. 1,5 s wie bisher, Schleife bis Übereinstimmung).
- `.pdf` neben der Quelle per temp + rename; Fehler → Warnung in `compile_error`-Nachbarfeld `compile_warning`.
- `pdf-changed` kommt vom Worker-Ereignis; PDF-Datei-Beobachter nur noch für reine PDFs.

- [x] Bestehende Tests `typst_source_is_compiled_and_errors_reported`, `broken_typst_without_pdf_is_an_error` ohne `find_typst`-Guard.
- [x] Test `reply_sees_error_saved_in_included_file`: Datei mit Fehler speichern, sofort `settle_compile()` → Fehler enthält `part.typ`.
- [x] Test `read_pdf_returns_bytes_of_requested_revision`.
- [x] Test `closing_document_stops_worker_and_removes_revisions`.

### Task 6: Profile, Doku, CI, Aufräumen

**Files:** `src-tauri/Cargo.toml` (Profile), `src-tauri/src/lib.rs` (HELP ohne `PDFNOTATOR_TYPST`), `README.md`, `.github/workflows/ci.yml` (ohne `setup-typst`), `.github/workflows/release.yml` (Scoop ohne Typst-`notes`/`suggest`), `src-tauri/src/mcp/{text,tools}.rs` (kein „typst watch“), `CHANGELOG.md` (Unreleased).

- [x] `npm run check` grün; Release-Build kompiliert, App startet, `examples/report.typ` per Playwright-Remote geöffnet, Editieren lädt neu, Fehler sichtbar.
- [x] Performance: kleine Änderung an `examples/report.typ` – Kompilierzeit Worker vs. `typst watch` notiert.
- [x] PR 1 öffnen.

## PR 2 – Zuordnung

### Task 7: Viewer – Revision pro Geste, Leases

**Files:** `src/viewer.ts` (Revision pro Canvas/Textebene), `src/ui/selection.ts`, `src/ui/sketch-tool.ts`, `src/ui/measure-tool.ts`, `src/lib/comments.ts` (Payload: `revision`, `rects` mit `page`, `shapes[].revision`, `measurePoints`), `src/backend.ts` (`setLeases(doc, versions)`), `src-tauri/src/commands.rs`, `src-tauri/src/remote.rs`.

- [x] Umgesetzt als `locate`-Anfragen pro Kommentar/Form mit Revision und Seitenverhältnis (`src/lib/locate.ts`), Leases pro Viewer (Desktop und jedes Tablet getrennt, 2 min gültig, alle 30 s erneuert); vitest `locate.test.ts`.

### Task 8: Zuordnung im Worker

**Files:** Create `src-tauri/src/compiler/locate.rs`; Modify `protocol.rs` (`MapRequest { id, seq, page, rects, points }`, `MapResponse { id, refs: Vec<RawRef>, more: u32 }`, `RawRef { file_id_display, path: Option<PathBuf>, start: usize, end: usize, kind: Exact|Generated{via}|Package, snapshot_hash: u64 }`), `worker.rs` (Revisionen nach `seq` halten).

- [x] Tests: Text in eingebundener Datei, Markup/Anführungszeichen, Fußnote, Überschriften-Nummer → `Generated`, Inhaltsverzeichnis → `Shared`, Bild, leere Fläche, große Fläche gekappt, falsches Seitenverhältnis/Seite, gedrehter Text. Offen: `@preview`/`@local` (bräuchte Paket-Cache bzw. globale Umgebungsvariable im Test).

### Task 9: Backend befüllt `source`, Agent-Text

**Files:** `src-tauri/src/feedback.rs` (`SourceRef`, `source`, `source_more`, Form-`source`), `src-tauri/src/document.rs` (`submit` reiht sofort ein, Zuordnung asynchron, Abholung wartet max. 2 s), `src-tauri/src/mcp/text.rs`.

- [x] Ein Zuordnungs-Thread pro Dokument reiht Kommentare nach der Zuordnung (max. 2 s) in Eingangsreihenfolge ein. Tests: `comments_get_sources_and_keep_their_order`, `leased_revisions_survive_newer_compiles`, `source_locations_are_listed_under_the_header`.

## PR 3 – Umrechnung

### Task 10: Anker, Versionskette, Status

**Files:** Create `src-tauri/src/anchors.rs`; Modify `document.rs` (Kette aus `deps` jeder Kompilierung + Plattenstand), `mcp/text.rs`, `mcp/tools.rs` (`get_comments` rechnet neu).

- [x] `src-tauri/src/anchors.rs`: Schnappschuss (vom Worker mit dem Zuordnungsergebnis geliefert, inhaltsadressiert, max. 64 MB) gegen den aktuellen Stand per Patience-Diff; „moved“ nur, wenn Zeilen mit Kontext oder allein in beiden Ständen genau einmal vorkommen. Abweichung vom Spec: ein Diff Schnappschuss → aktueller Stand statt einer Kette von Zwischenständen. Tests: alle Status, Mehrdeutigkeit, BOM/CRLF, Eigenschaftstest (3000 zufällige Edits), 10 000 Zeilen, Ende zu Ende im Dokument.

### Task 11: Ende zu Ende, Release 0.11.0

- [ ] Playwright: c2 während c1-Bearbeitung → `moved` mit richtiger Zeile.
- [ ] CHANGELOG, Versionen, Release-PR, Tag.
