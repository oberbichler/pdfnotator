# Architecture

PDFnotator is a [Tauri 2](https://v2.tauri.app) app: a Rust backend owns the document, file watching, Typst
compilation and the MCP server; a TypeScript frontend renders the PDF with [pdf.js](https://mozilla.github.io/pdf.js/)
and handles all interaction.

```
 ┌──────────────┐  stdio (JSON-RPC)   ┌──────────────────┐   HTTP (loopback)    ┌───────────────────────────┐
 │  AI agent    │ ──────────────────▶ │ pdfnotator --mcp │ ───────────────────▶ │  PDFnotator app           │
 │ (Copilot, …) │ ◀────────────────── │  (notator-core)  │ ◀─────────────────── │  http.rs → mcp/ → session │
 └──────────────┘                     └──────────────────┘   launches on demand └─────────────┬─────────────┘
                                                                                               │ Tauri events / commands
                                                                                     ┌─────────▼─────────┐
                                                                                     │  WebView (src/)   │
                                                                                     └───────────────────┘
```

## Backend (`src-tauri/src`)

| Module        | Responsibility                                                                                                                                                                                                                 |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `lib.rs`      | CLI parsing (`--mcp`, `--help`, file argument), single instance hand-over, Tauri setup                                                                                                                                         |
| `app.rs`      | pdfnotator as an app of notator-core: `AppSpec`, `App`/`Doc`/`Comment` impls; the core provides MCP, tasks, the `--mcp` stdio bridge and the standard tools                                                                    |
| `session.rs`  | All open documents (tabs); resolves the document a tool call names by its `path`                                                                                                                                               |
| `document.rs` | One document: PDF watcher with debounce, Typst worker and its revisions, review channel, status snapshot                                                                                                                       |
| `anchors.rs`  | Where a comment's source lines are now: snapshot vs. current file, statuses exact / moved / edited / deleted / uncertain                                                                                                       |
| `feedback.rs` | `FeedbackItem` – a comment as the UI sends it                                                                                                                                                                                  |
| `compiler/`   | Embedded Typst: `world` (files, packages, fonts), `worker` (the `--typst-worker` process: watch, compile, write revisions), `client` (start, watchdog, restart), `locate` (PDF position → source lines of a compiled revision) |
| `mcp/`        | The tool `open_pdf`, the agent texts (instructions, review prompt) and rendering feedback for the agent                                                                                                                        |
| `http.rs`     | axum router: notator-core's `POST /mcp` merged with the REST API, both behind the core's Host/Origin guard                                                                                                                     |
| `events.rs`   | pdfnotator's UI event names; `EventSink` and `Emitter` come from notator-core (tests use a recording sink)                                                                                                                     |
| `commands.rs` | Tauri commands called by the frontend                                                                                                                                                                                          |

Design notes (the agent loop, MCP, tasks and the stdio bridge live in notator-core, which also holds their tests):

- **No Tauri in the session.** `Session` only knows `EventSink`, so the whole MCP flow (open → wait → reply) is tested
  in plain `cargo test`, including real Typst compiles (the tests run the worker inside the test binary).
- **Blocking waits are cheap.** `wait_for_feedback` (in notator-core) parks on a `tokio::sync::Notify`; a short grace
  period batches comments sent in quick succession.
- **Tool errors are results.** Failures (from notator-core and from `open_pdf`) are returned as `isError: true`
  content (as recommended by the MCP spec), so the agent can read and react to them.
- **Waits as tasks.** Clients that declare the MCP Tasks extension on a request get `wait_for_feedback` as a task
  (in notator-core) and poll `tasks/get`; the wait runs on its own tokio task and can last much longer (up to 9 min,
  below Copilot CLI's 10-min task deadline), because no request timeout applies. Tasks live in the viewer; the bridge remembers the ones it saw created and, if the viewer
  is gone, answers `tasks/get` with the same "pdfnotator was quit — wait again" result as an interrupted wait.
- **Seamless reload.** The watcher debounces events and waits for a stable file size before telling the UI.
- **Many agents, many documents.** The stdio bridge (in notator-core) sends its own `mcp-session-id`, which names the
  agent in the UI. Because one VS Code window shares a single MCP server process between chats, calls are routed by
  the document `path`, never by the session, and tool results ask the agent to pass it along.

## Frontend (`src`)

| Path         | Responsibility                                                                                                                                           |
| ------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `main.ts`    | Composition root: creates the `Viewer`, initialises UI modules, subscribes to backend events                                                             |
| `viewer.ts`  | pdf.js viewer: lazy page rendering, off-screen re-render and in-place swap on reload, zoom around a point                                                |
| `store.ts`   | Application state and actions; subscribers re-render once per microtask                                                                                  |
| `actions.ts` | Side-effecting user actions (send drafts, commit a comment)                                                                                              |
| `backend.ts` | Typed wrappers for Tauri commands and events                                                                                                             |
| `lib/`       | Pure logic: geometry, comment model and instruction rules, storage                                                                                       |
| `ui/`        | One module per UI area: tabs, navigator (thumbnails/outline), search, dock, selection bar, composer, area tool, marks, thread, sidebar, status, language |
| `i18n/`      | Typed messages (`en.ts` is the source of truth), plural rules via `Intl.PluralRules`, `data-i18n` binding                                                |

Data flow is one-directional: _backend event or user input → action → store → renderers_. Renderers never mutate
state directly.

## Feedback lifecycle

```
draft ──send──▶ sent ──agent fetches──▶ delivered ──reply(resolved_ids)──▶ resolved
```

Status only moves forward. Area comments are not sent before their screenshot is rendered. Resolved comments are
hidden on the page and only shown while selected in the sidebar.

## Testing

- `cargo test` — unit and integration tests for parser, session (temp dirs, real file watching, real typst), the
  agent surface (byte for byte against 0.11.1), pdfnotator's tool results through notator-core's server (also
  against the official MCP schema) and the HTTP router (via `tower::ServiceExt`). The review channel, tasks, the MCP
  protocol and the stdio bridge are tested in notator-core.
- `npm test` — Vitest: geometry, comment rules, store, actions (with mocked backend), composer and status in jsdom,
  and a locale validator that checks every language for missing keys, plural categories, placeholders and product
  names.
