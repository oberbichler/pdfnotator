# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- The agent connection comes from [nitkit](https://github.com/oberbichler/nitkit) 0.1.0, shared with the other notator
  apps. Tools and agent texts are unchanged.

### Fixed

- On Windows, `open_pdf` starts the viewer again when it is not running: a closed port there times out instead of
  refusing the connection, which the bridge took for a busy viewer.
- Comments taken for a `wait_for_feedback` result are queued again if the connection drops before they are sent.

## [0.11.1] - 2026-12-25

### Fixed

- MCP 2026-07-28 conformance, checked against the official schema in the tests:
  - Results the bridge builds itself (viewer closed or not reachable) carry `resultType`, so strict clients such as
    opencode accept them.
  - `tasks/cancel` on a task that already finished is acknowledged instead of answered with an error.
  - A finished task announces when it really expires: if its comments go back to the queue after a minute, its
    `ttlMs` says so.
  - Malformed requests are rejected: `"id": null`, a 2026-07-28 request without `clientCapabilities`, a call of an
    unknown tool (`-32602` instead of a tool error).
  - Results name the server (`io.modelcontextprotocol/serverInfo` in `_meta`).
  - Agents talking to `http://127.0.0.1:4747/mcp` directly: `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name`
    must match the request (`-32020`), an unknown method is HTTP 404 and other protocol errors HTTP 400.

## [0.11.0] - 2026-12-25

### Added

- Comments on a Typst document tell the agent where in the source the marked text, area or sketch shape comes from
  (`Source: chapter.typ:12–14 – "…"`), including included files. Text that Typst generates (numbering, `#lorem`,
  a bibliography) points at the call that produced it, text shown twice (table of contents, running header) is marked
  as such, and package internals point the agent at the call in your document. The lookup uses exactly the version
  the user saw when marking, even if the document recompiled meanwhile.
- Source lines follow the agent's own edits: when a comment is fetched (or looked up again with `get_comments`),
  its lines are given as they are now – unchanged, `moved` (with the old lines), `edited` or `deleted` since the
  comment. Where repeated lines make the position ambiguous, pdfnotator says so instead of guessing.

### Changed

- Typst is built in: `.typ` files compile without a separate Typst installation (Typst 0.15.1), and a little
  faster than with `typst watch`. Packages, fonts and the `TYPST_FONT_PATHS` / `TYPST_PACKAGE_PATH` /
  `TYPST_PACKAGE_CACHE_PATH` variables work as in the Typst CLI.
- Compiling runs in a separate process per document: a crash or a compile that never ends no longer affects the
  app, it is reported and the next save tries again.
- Compile errors are one line each (`file:line:col: error: …`) and include the file of an included source; compile
  warnings such as a missing font are reported to the agent.
- `reply` waits for the compile that covers the agent's latest edits – also in included files – before it reports
  whether the document compiles.

### Removed

- `PDFNOTATOR_TYPST` – there is no external Typst binary any more.

### Fixed

- opencode 2.6 and other clients that check MCP 2026-07-28 list results strictly can use pdfnotator again: tool,
  prompt and resource lists now carry the cache hints `ttlMs` and `cacheScope`.

## [0.10.0] - 2026-12-20

### Added

- Measure tool (`L`): lengths (polylines), areas and angles, with a loupe at the pointer and Shift to snap to 15°.
  Results use the document's scale – typed as a ratio (`1:100`) with a unit, or calibrated from a line of known
  length – remembered per file. Typing sends the measurements as a comment: the agent gets a screenshot with them
  drawn in plus one line per measurement (value, scale, paper size, position and nearby text).

### Security

- Updated `serde_json` to 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659) and `serde` to 1.0.230
  (1.0.229 was yanked).

## [0.9.1] - 2026-12-06

### Fixed

- Restored full native Retina sharpness on wide desktop windows and high zoom levels: raised the desktop canvas
  pixel ceiling to 100 MP (keeping the 16.7 MP cap for remote iPad Safari only), aligned canvas backing-store
  dimensions 1:1 with CSS page pixels, and re-rendered automatically when moving windows across displays with
  different DPI.
- Added consistent "do not end your turn / call `wait_for_feedback` directly without chat messages" instructions
  to `reply`, empty `wait_for_feedback` timeouts, `quit_note`, and server instructions so Copilot CLI autopilot
  sessions don't burn through `--max-autopilot-continues` between feedback rounds.

## [0.9.0] - 2026-12-05

### Added

- Tab right-click context menu: copy path (`⌥⌘C` / `Alt+Ctrl+C`), copy file name, copy agent prompt, reveal in
  Finder / File Explorer / file manager, open in default app, and close other / right / all tabs (translated into
  all 24 EU languages).
- Native Tauri clipboard plugin (`tauri-plugin-clipboard-manager`) on desktop for reliable clipboard writes without
  WebKit permission prompts, plus multi-file selection in the Open dialog.
- Clickable comment pins on PDF pages (opens the sidebar and scrolls the card into view).
- Collapsible and copyable Typst compile-error banner, loading pill while opening/compiling `.typ` files,
  drag-and-drop overlay when a document is already open, and click-to-dismiss toasts.
- Rust agent-integration benchmarks (`bench.rs`), `proptest` fuzzing for Unicode shortening/sanitization, and CI
  checks for `cargo doc -D warnings` and `cargo audit`.

### Changed

- Closing the window or quitting manually (`⌘Q`) now ends the review (`closed_marker`), so waiting agents stop
  instead of immediately relaunching PDFnotator; signal/update exits still let agents resume and reconnect.
- Removed the unauthenticated loopback `GET /api/feedback` endpoint (feedback is served exclusively via `POST /mcp`),
  added a `Sec-Fetch-Site` cross-site guard, moved agent screenshots into a private `0700` per-run directory, and
  percent-decoded `file://` URLs.

### Performance

- Stdio MCP bridge: direct HTTP/1.1 keep-alive fast path (zero per-call TCP probe accepts), 3-tier HTTP timeouts,
  cross-process `launch.lock`, `Condvar`-backed progress keep-alive, and JSON-RPC batch support.
- Backend: immediate feedback delivery when comments are already queued (skipping the 300 ms batch grace),
  single-worker `Condvar` file-watcher debouncer, smart `settle_compile` and `Condvar`-driven first Typst compile,
  `spawn_blocking` for PNG I/O with disk cache reuse on `get_comments`, and async `read_pdf`.
- Frontend: LRU off-screen canvas/textLayer eviction and 16 MP canvas pixel cap (preventing Retina/iPad WebKit OOM),
  rAF-throttled scroll/resize/zoom with horizontal scroll preservation, parallel page fetching with bounded render
  concurrency, signature-gated DOM updates using `preview` thumbnails in sidebar cards, incremental SVG drawing in
  the sketch tool, fast-path `textInRect`, and cached folded text + binary search + lightweight stepping in search.

### Fixed

- MCP Tasks reliability: 30 s abandonment detection for crashed clients, 1 m requeue of unfetched comments without
  double delivery, immediate background sleeper wake-up, and EOF cancellation cleanup in the stdio bridge.
- `FeedbackQueue` timeout/supersede race, graceful HTTP server drain on exit, concurrent `Session::open` race, early
  cancellation race, bounded agent cache, and Typst startup crash fast-fail.
- Tablet remote mode: raised `/remote/feedback` body limit to 64 MiB (fixes HTTP 413 on pen sketches), immediate SSE
  teardown on `remote_stop`, and automatic PDF reload + connection toasts on SSE reconnect.
- Frontend races & usability: `loadGen` and ref-counted `PDFDocumentProxy` cleanup, composer stale-image guard,
  repositioning on preview load, outside-click dismiss in replace mode, `⌘Enter` double-trigger prevention, sticky
  text-selection fix, stack-safe `shapeBounds`, Escape layering, `inert` collapsed sidebars, touch-visible card/tab
  actions, and corrected `⌫` delete shortcut hint.

## [0.8.3] - 2026-11-23

### Fixed

- Copilot CLI failed `wait_for_feedback` tasks after 10 minutes without comments ("did not complete before its
  deadline"), and agents then often stopped waiting. A wait run as a task now ends after at most 9 minutes with
  the usual "no comments yet, wait again" result.
- A comment could reach the agent twice: Cmd/Ctrl+Enter in the comment box triggered two overlapping sends. Drafts
  in flight are no longer sent again, and the queue keeps one entry per comment id (a resend replaces the queued
  copy).

## [0.8.2] - 2026-11-22

### Fixed

- Copilot CLI with experimental features (1.0.114 and later) failed every `wait_for_feedback` call with
  "expected CallToolResult … got CreateTaskResult". Clients that declare MCP Tasks now see `wait_for_feedback`
  marked `execution.taskSupport: "required"` in `tools/list`, so Copilot CLI runs the wait as a background task
  and polls it. Other clients see the tool unchanged.

## [0.8.1] - 2026-11-22

### Changed

- macOS 13 (Ventura) or later is required. The bundled pdf.js 6 needs Safari 18's WebKit, which macOS 11 and 12 do
  not get.
- Dependencies: pdf.js 6.5, Tauri 2.12.7, GitHub Actions setup-node/checkout 7, tauri-action 1.

## [0.8.0] - 2026-11-22

### Added

- MCP Tasks (`io.modelcontextprotocol/tasks`, revision 2026-07-28): clients that declare the extension get
  `wait_for_feedback` as a task they poll with `tasks/get` instead of a call that blocks. Nothing stays open, so
  client timeouts can no longer cut a wait short; waits last up to 30 minutes by default. If pdfnotator quits
  meanwhile, the stdio bridge answers for the lost task and tells the agent to wait again. Clients without the
  extension are served exactly as before.
- MCP protocol revision 2026-07-28: `server/discover`, version, client and capabilities per request,
  `resultType` on results, `MCP-Protocol-Version` header check over HTTP.

## [0.7.1] - 2026-11-20

### Fixed

- Agents stopped receiving comments after pdfnotator quit (an update, `⌘Q`, logout): quitting closed every tab
  and told waiting agents “the review is finished — stop calling wait_for_feedback”. They are now told the app
  was quit and to call again; that call restarts pdfnotator and reopens the document, as does any call with a
  path that is no longer open.
- Agents dropped out of the feedback loop when their client aborted a long `wait_for_feedback` (many abort tool
  calls after about 60 s). Waits now return after 50 s by default with “keep waiting”, and the stdio bridge sends
  progress notifications so clients that honour them keep longer waits alive. If the viewer disappears during a
  wait, the bridge restarts it and retries.

## [0.7.0] - 2026-11-16

### Added

- Select tool (`V`, arrow icon): mark and copy text without opening the comment box. On a tablet the pen selects
  text in this mode instead of drawing. The text tool is now called “Comment on text”.

## [0.6.0] - 2026-11-16

### Added

- Tablets: annotate with a pen (Apple Pencil) in a tablet's browser. Agent menu → **Connect tablet** shows a QR
  code; the tablet then sees the open tabs and sends comments and sketches to the same agents. The pen always
  draws, fingers scroll and zoom, tapping the sketch pill opens the comment box. Off by default; access needs the
  pairing token from the QR code (stored as a cookie), and **Stop sharing** locks the tablet out again.
  `PDFNOTATOR_REMOTE=1` starts sharing on launch and prints the URL, `PDFNOTATOR_REMOTE_PORT` sets the port
  (default 4748).
- Draw tool: undo and redo buttons next to the shapes (`⌘Z` / `⇧⌘Z`); redo also brings back shapes after the last
  one was undone.

## [0.5.0] - 2026-11-16

### Changed

- Agent calls are routed by the document `path` only: `wait_for_feedback`, `reply` and `get_comments` require
  it. Before, a call without `path` went to the document the agent session had opened last — but VS Code runs
  one MCP server for all its chats, so one chat could wait on, and take the comments of, another chat's tab.
- When another agent starts waiting on a tab, the agent it replaces is told who took over and to stop waiting,
  instead of retrying and pushing the other one out again.
- The status chip and the tab show which agent is listening (e.g. "GitHub Copilot CLI listening").

## [0.4.0] - 2026-11-16

### Added

- Draw tool: typed notes. Pick **Text** (`⇥` cycles through the shapes), click on the page and type; `↩` places
  the note, `Esc` drops it. Notes are part of the sketch on the screenshot and reach the agent as text.

## [0.3.0] - 2026-11-15

### Added

- Windows install via Scoop: `scoop bucket add oberbichler https://github.com/oberbichler/scoop-bucket`, then
  `scoop install oberbichler/pdfnotator`. Releases update the manifest automatically.
- The comment sidebar and the pages/outline panel can be resized by dragging their inner edge (double-click
  resets); the width is remembered.

### Fixed

- Starting an agent session could launch the viewer: the stdio bridge forwarded every request it did not know
  (e.g. `logging/setLevel`) to the viewer. Now only tool calls start it.

## [0.2.0] - 2026-11-14

### Added

- Draw tool (`D`): sketch on the page with freehand strokes, arrows and rectangles (`⇥` switches, `⌘Z` undoes),
  then start typing to comment. The agent gets the screenshot with the sketch in red plus a description of each
  shape — the words it encircles or points at and its position and size in mm — and, via `get_comments`, the
  region without the sketch.
- Tabs: several documents at once, each with its own comments, agent thread, zoom and scroll position. Agent
  sessions are bound to the document they opened; `wait_for_feedback`, `reply` and `viewer_status` accept an
  optional `path`. Closing a tab ends the agent's feedback loop.
- Optional left sidebar with page thumbnails (with open-comment badges) and the PDF outline (`⌥⌘S`).
- Find in document (`⌘F`, `⌘G`/`⇧⌘G`), ignoring case, accents and line breaks.

- “Send again” on sent comments, as a manual fallback if a delivery got lost.
- `get_comments` MCP tool: full quotes, surrounding page text and full-resolution screenshots on demand.

### Changed

- Selecting text opens the comment box immediately with the cursor in the input field (no extra click).
- MCP results are compact by default to save tokens: small screenshot previews (≤ 640 px), quotes, area text
  and compile errors are shortened (with a hint to `get_comments`), `viewer_status` is plain text, tool
  descriptions are shorter, tools carry `readOnlyHint` and related annotations.

### Fixed

- Comments could get lost and stop reaching the agent until PDFnotator was restarted: when an agent cancelled
  `wait_for_feedback` (e.g. Copilot's tool timeout), the call kept waiting in the viewer and swallowed later
  comments. Cancellations (`notifications/cancelled`) are now forwarded by the stdio bridge, only the newest wait
  per document can take comments, and cancelled calls get no response.
- `typst watch` kept running when PDFnotator was terminated by a signal.
- The comment box kept the text of the previous comment.

## [0.1.0] - 2026-11-13

### Added

- PDF viewer with continuous scrolling, pinch-to-zoom around the cursor and seamless in-place reload that keeps
  scroll position, zoom and active text selections.
- Built-in `typst watch` for `.typ` sources with compile errors shown in the viewer and reported to the agent.
- Text comments with _Comment_, _Replace_ and _Delete_ actions; area comments with high-resolution screenshots and
  the text inside the region.
- Feedback thread with status per comment (draft → sent → delivered → resolved) and agent replies; resolved
  comments are hidden on the page until selected.
- MCP server with `open_pdf`, `wait_for_feedback`, `reply` and `viewer_status` tools and a `review` prompt —
  via stdio (`pdfnotator --mcp`, launches the viewer on demand) or streamable HTTP on `127.0.0.1:4747`.
- Connect menu that copies a ready-made VS Code / Claude Code configuration and a start prompt.
- User interface in all 24 official EU languages.
- File associations for `.typ` and `.pdf`, single-instance hand-over from the command line.

[Unreleased]: ../../compare/v0.11.1...HEAD
[0.11.1]: ../../compare/v0.11.0...v0.11.1
[0.11.0]: ../../compare/v0.10.0...v0.11.0
[0.10.0]: ../../compare/v0.9.1...v0.10.0
[0.9.1]: ../../compare/v0.9.0...v0.9.1
[0.9.0]: ../../compare/v0.8.3...v0.9.0
[0.8.3]: ../../compare/v0.8.2...v0.8.3
[0.8.2]: ../../compare/v0.8.1...v0.8.2
[0.8.1]: ../../compare/v0.8.0...v0.8.1
[0.8.0]: ../../compare/v0.7.1...v0.8.0
[0.7.1]: ../../compare/v0.7.0...v0.7.1
[0.7.0]: ../../compare/v0.6.0...v0.7.0
[0.6.0]: ../../compare/v0.5.0...v0.6.0
[0.5.0]: ../../compare/v0.4.0...v0.5.0
[0.4.0]: ../../compare/v0.3.0...v0.4.0
[0.3.0]: ../../compare/v0.2.0...v0.3.0
[0.2.0]: ../../compare/v0.1.0...v0.2.0
[0.1.0]: ../../releases/tag/v0.1.0
