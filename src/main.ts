/**
 * Entry point: wires the PDF viewer, the UI modules and the backend events.
 *
 * Data flow: backend events / user input → actions → `store` → subscribed
 * renderers. The viewer shows the active tab; switching tabs saves and
 * restores zoom and scroll position per document.
 */
import "pdfjs-dist/web/pdf_viewer.css";
import "./styles.css";

import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { openDocument } from "./actions";
import { backend, isDesktop, on, onRemoteConnection, type ServerStatus } from "./backend";
import { t } from "./i18n";
import { revisionsOf } from "./lib/locate";
import {
  activate,
  activeDoc,
  addAgentMessage,
  applyServerStatus,
  docById,
  markAgentSeen,
  removeDoc,
  setStatus,
  state,
  subscribe,
} from "./store";
import { attachAreaTool } from "./ui/area-tool";
import { closeComposer, composerRevisions, initComposer } from "./ui/composer";
import { initDock, showScale } from "./ui/dock";
import { byId, isMac, shortcut } from "./ui/dom";
import { hydrateIcons } from "./ui/icons";
import { initKeyboard } from "./ui/keyboard";
import { initLanguagePicker, initLocale } from "./ui/language";
import { initMarks, renderMarks } from "./ui/marks";
import { attachMeasureTool, initMeasureTool } from "./ui/measure-tool";
import { initNavigator } from "./ui/navigator";
import { initResize } from "./ui/resize";
import { initSearch } from "./ui/search";
import { initSelection, isSelecting } from "./ui/selection";
import { initSidebar } from "./ui/sidebar";
import {
  attachSketchTool,
  clearSketch,
  initSketchTool,
  sketchRevisions,
  syncSketchLayout,
} from "./ui/sketch-tool";
import { initStatus, setExecutable } from "./ui/status";
import { initTablet } from "./ui/tablet";
import { initTabs, pulseActiveTab } from "./ui/tabs";
import { initThread } from "./ui/thread";
import { toast } from "./ui/toast";
import { selectionTouches, Viewer } from "./viewer";

// ---------- static markup ----------

document.body.classList.toggle("macos", isMac);
document.body.classList.toggle("remote", !isDesktop);
for (const el of document.querySelectorAll<HTMLElement>("[data-shortcut]")) {
  el.dataset.shortcut = shortcut(el.dataset.shortcut ?? "");
}
for (const el of document.querySelectorAll<HTMLElement>("kbd[data-kbd]")) {
  el.textContent = shortcut(el.dataset.kbd ?? "");
}
hydrateIcons();
initLocale();

// ---------- viewer ----------

/** Document currently requested for the viewer (may lag behind `loadedDocId` while loading). */
let shownDoc: number | null = null;
/** Document currently rendered in the viewer (only its viewState is safe to save). */
let loadedDocId: number | null = null;
/** Version last loaded into the viewer for `loadedDocId`. */
let loadedVersion = 0;
let reportTimer = 0;

const viewerScroll = byId("viewer-scroll");
const viewer = new Viewer(viewerScroll, byId("pages"), {
  onPageChange(page, count) {
    dock.onPageChange(page, count);
    navigatorPanel.onPageChange(page);
    const doc = shownDoc;
    if (doc === null) return;
    clearTimeout(reportTimer);
    reportTimer = window.setTimeout(() => backend.setView(doc, page, count).catch(() => {}), 250);
  },
  onPageCreated: (pv) => {
    attachAreaTool(viewer, pv);
    attachSketchTool(pv);
    attachMeasureTool(pv);
  },
  onScaleChange: showScale,
  onTextLayer: (pv) => search.onTextLayer(pv),
  onDocumentLoaded(isReload) {
    navigatorPanel.onDocumentLoaded(isReload);
    search.onDocumentLoaded();
    if (isReload) syncSketchLayout();
  },
});
// keep the text layer stable while the user selects text, so a reload never kills a selection
viewer.textSwapBlocked = (layer) => isSelecting() || selectionTouches(layer);

// WKWebView: clicking the PDF stage blurs active form controls outside it so shortcuts work right away
viewerScroll.addEventListener(
  "pointerdown",
  (e) => {
    const active = document.activeElement;
    if (
      active instanceof HTMLElement &&
      active.matches("input, select, textarea") &&
      !viewerScroll.contains(active) &&
      !(e.target instanceof Node && active.contains(e.target))
    ) {
      active.blur();
    }
  },
  true,
);

const dock = initDock(viewer);
const navigatorPanel = initNavigator(viewer);
const search = initSearch(viewer);
initComposer({ afterClose: () => viewer.flushTextSwap() });
initSelection(viewer);
initMarks(viewer);
initSketchTool(viewer);
initMeasureTool(viewer);
initThread(viewer);
initSidebar();
initResize();
initStatus();
initTablet();
initTabs(() => void pickFile());
initLanguagePicker();
initKeyboard(viewer, () => void pickFile());

// ---------- documents ----------

const MAX_LOAD_ATTEMPTS = 10;
let loadGeneration = 0;

// ---------- revisions in use ----------

/** Tells the viewers apart: a tablet tab has its own id. */
const LEASE_CLIENT = isDesktop ? "desktop" : Math.random().toString(36).slice(2);
/** Re-reported this often; the backend forgets a report after two minutes. */
const LEASE_INTERVAL_MS = 30_000;
let leaseKey = "";

/**
 * Report the document versions this viewer still needs: what the pages show
 * and what open comments were made on, so their source lookups find them.
 */
function reportLeases(force = false): void {
  const doc = loadedDocId;
  if (doc === null) return;
  const versions = new Set([...viewer.shownVersions(), ...composerRevisions(), ...sketchRevisions()]);
  for (const c of docById(doc)?.comments ?? []) {
    if (c.status === "draft" || c.status === "sent") for (const v of revisionsOf(c.locate)) versions.add(v);
  }
  const list = [...versions].sort((a, b) => a - b);
  const key = `${doc}:${list.join(",")}`;
  if (!force && key === leaseKey) return;
  leaseKey = key;
  backend.setLeases(doc, LEASE_CLIENT, list).catch(() => {});
}
window.setInterval(() => reportLeases(true), LEASE_INTERVAL_MS);
subscribe(() => reportLeases());

/** Load a document's PDF into the viewer. Retries quietly: the compiler may still be writing it. */
async function loadDocument(id: number, isReload: boolean, targetVersion?: number): Promise<void> {
  const generation = ++loadGeneration;
  for (let attempt = 1; attempt <= MAX_LOAD_ATTEMPTS; attempt++) {
    // the backend returns exactly this version of a compiled document; a retry
    // takes the newest one (an old version may have been dropped meanwhile)
    const version = attempt === 1 ? (targetVersion ?? docById(id)?.version) : docById(id)?.version;
    try {
      const data = await backend.readPdf(id, version);
      if (generation !== loadGeneration || shownDoc !== id) return;
      await viewer.load(data, isReload, isReload ? null : docById(id)?.view, version ?? 0);
      if (generation !== loadGeneration || shownDoc !== id) return;
      loadedDocId = id;
      loadedVersion = version ?? loadedVersion;
      document.body.classList.add("has-doc");
      renderMarks(viewer, state, true);
      if (isReload) pulseActiveTab();
      // pages switch to the new version as they finish rendering
      window.setTimeout(() => reportLeases(), 1500);
      return;
    } catch (error) {
      if (generation !== loadGeneration) return;
      if (attempt === MAX_LOAD_ATTEMPTS) {
        toast(t("error.loadPdf", { error: String(error) }), "error");
        return;
      }
      await new Promise((r) => setTimeout(r, 120 * attempt));
    }
  }
}

/** Show the active tab in the viewer (saving the view of the previous one). */
function showActive(): void {
  const id = state.activeId;
  if (id === shownDoc) return;
  if (loadedDocId !== null && loadedDocId === shownDoc) {
    const previous = docById(loadedDocId);
    if (previous) previous.view = viewer.viewState();
  }
  shownDoc = id;
  closeComposer();
  clearSketch();
  if (id === null) {
    loadGeneration++;
    loadedDocId = null;
    loadedVersion = 0;
    viewer.clear();
    document.body.classList.remove("has-doc");
    return;
  }
  void loadDocument(id, false);
}
subscribe(showActive);

async function pickFile(): Promise<void> {
  if (!isDesktop) return; // a tablet shows the computer's tabs; files are opened there
  const picked = await openDialog({
    multiple: true,
    filters: [{ name: t("dialog.filter"), extensions: ["typ", "pdf"] }],
  });
  const paths = Array.isArray(picked) ? picked : typeof picked === "string" ? [picked] : [];
  for (const path of paths) void openDocument(path);
}
byId("btn-open").addEventListener("click", () => void pickFile());

/** Merge backend status and reload the active tab if its version advanced while disconnected. */
function handleStatus(status: ServerStatus): void {
  applyServerStatus(status);
  if (shownDoc !== null && loadedDocId === shownDoc) {
    const serverDoc = status.documents.find((d) => d.id === shownDoc);
    if (serverDoc && serverDoc.version > loadedVersion) {
      void loadDocument(shownDoc, true, serverDoc.version);
    }
  }
}

/** Re-read the backend status (e.g. before focusing a tab we don't know yet). */
const refreshStatus = () =>
  backend
    .getStatus()
    .then(handleStatus)
    .catch((error) => console.warn("status refresh failed:", error));

// ---------- backend events ----------

const listenersReady = Promise.all([
  on("status", handleStatus),
  on("focus", ({ doc }) => {
    if (docById(doc)) activate(doc);
    else void refreshStatus().then(() => activate(doc));
  }),
  on("pdf-opened", ({ doc, version }) => {
    if (doc === shownDoc) void loadDocument(doc, true, version); // re-opened: refresh in place
  }),
  on("pdf-changed", ({ doc, version }) => {
    if (doc === shownDoc) void loadDocument(doc, true, version);
  }),
  on("doc-closed", ({ doc }) => removeDoc(doc)),
  on("feedback-delivered", ({ doc, ids }) => {
    markAgentSeen(doc);
    setStatus(doc, ids, "delivered");
  }),
  on("agent-message", ({ doc, message, resolved }) => {
    addAgentMessage(doc, message, resolved);
    const hidden = document.body.classList.contains("sidebar-hidden") || document.hidden;
    if (message && (hidden || doc !== activeDoc()?.id)) {
      const name = (docById(doc)?.path ?? "").split(/[\\/]/).pop();
      toast(doc === activeDoc()?.id || !name ? message : `${name}: ${message}`, "agent");
    }
  }),
]);

onRemoteConnection((connected) => {
  toast(t(connected ? "remote.reconnected" : "remote.disconnected"), connected ? "ok" : "error");
  if (connected) void refreshStatus();
});

if (isDesktop) {
  void getCurrentWebview().onDragDropEvent(({ payload }) => {
    document.body.classList.toggle("drag-over", payload.type === "enter" || payload.type === "over");
    if (payload.type !== "drop") return;
    const files = payload.paths.filter((p) => /\.(pdf|typ)$/i.test(p));
    if (!files.length) toast(t("error.unsupportedDrop"), "error");
    for (const file of files) void openDocument(file);
  });
}

// ---------- startup ----------

void backend
  .appInfo()
  .then((info) => {
    setExecutable(info.executable);
    const mode = info.demo;
    if (mode) void import("./demo").then((demo) => demo.runDemo(viewer, mode === "animate"));
  })
  .catch((error) => console.warn("appInfo failed:", error));
void listenersReady.then(refreshStatus);
