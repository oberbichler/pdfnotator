/**
 * Find in document (⌘F): searches the text of all pages, highlights matches on
 * rendered pages and jumps between them. Survives reloads and tab switches.
 */
import { onLocaleChange, t } from "../i18n";
import { mergeLineRects, normalizeBox } from "../lib/geometry";
import { type Folded, findAll, fold, type PageMatch, searchFoldedPages } from "../lib/search";
import type { PageView, Viewer } from "../viewer";
import { byId, h } from "./dom";
import { placeRect } from "./marks";

let viewer: Viewer;
let bar: HTMLElement;
let input: HTMLInputElement;
let hits: PageMatch[] = [];
let current = -1;
let query = "";
let runId = 0;
let foldedVersion = -1;
let foldedTexts: string[] = [];
let foldedPages: Folded[] = [];
/** Scroll to the current hit once its page has a text layer. */
let pendingScroll = false;
let prevFocus: HTMLElement | null = null;

export const isSearchOpen = (): boolean => !bar.classList.contains("hidden");

export function openSearch(): void {
  if (!isSearchOpen())
    prevFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const selected = window.getSelection()?.toString().trim();
  bar.classList.remove("hidden");
  if (selected && selected.length < 200 && !selected.includes("\n")) input.value = selected;
  input.focus();
  input.select();
  if (input.value.trim() !== query) void run(input.value, true);
}

export function closeSearch(): void {
  bar.classList.add("hidden");
  query = "";
  hits = [];
  current = -1;
  clearHighlights();
  if (prevFocus?.isConnected) prevFocus.focus({ preventScroll: true });
  prevFocus = null;
}

/** Go to the next (+1) or previous (-1) match. */
export function step(direction: 1 | -1): void {
  if (!isSearchOpen()) {
    openSearch();
    return;
  }
  if (!hits.length) return;
  const prev = current;
  current = (current + direction + hits.length) % hits.length;
  updateCount();
  updateCurrentHighlight(prev, current);
  reveal();
}

async function run(raw: string, fromCurrentPage: boolean): Promise<void> {
  const id = ++runId;
  query = raw.trim();
  if (!query) {
    hits = [];
    current = -1;
    updateCount();
    clearHighlights();
    return;
  }
  const version = viewer.version;
  if (foldedVersion !== version) {
    const texts = await viewer.pageTexts();
    if (id !== runId) return;
    foldedVersion = version;
    foldedTexts = texts;
    foldedPages = texts.map(fold);
  }
  hits = searchFoldedPages(foldedTexts, foldedPages, query);
  if (!hits.length) current = -1;
  else if (fromCurrentPage || current < 0) {
    const page = viewer.currentPage - 1;
    current = Math.max(
      0,
      hits.findIndex((hit) => hit.page >= page),
    );
  } else {
    current = Math.min(current, hits.length - 1);
  }
  updateCount();
  highlightAll();
  if (fromCurrentPage) reveal();
}

function updateCount(): void {
  const count = byId("search-count");
  count.textContent = !query
    ? ""
    : hits.length
      ? t("search.count", { current: current + 1, total: hits.length })
      : t("search.none");
  bar.classList.toggle("no-match", !!query && hits.length === 0);
}

// ---------- highlighting ----------

/** Text of a page's text layer with a map from offsets to text nodes. */
function layerText(layer: HTMLElement): { text: string; nodes: { node: Text; start: number }[] } {
  const parts: string[] = [];
  let len = 0;
  const nodes: { node: Text; start: number }[] = [];
  const walker = document.createTreeWalker(layer, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    if (n.nodeType === Node.TEXT_NODE) {
      const s = n.textContent ?? "";
      nodes.push({ node: n as Text, start: len });
      parts.push(s);
      len += s.length;
    } else if ((n as Element).tagName === "BR") {
      parts.push(" ");
      len += 1;
    }
  }
  return { text: parts.join(""), nodes };
}

function locate(nodes: { node: Text; start: number }[], offset: number): [Text, number] | null {
  let lo = 0;
  let hi = nodes.length - 1;
  let best = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const entry = nodes[mid];
    if (entry && entry.start <= offset) {
      best = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  const entry = best >= 0 ? nodes[best] : undefined;
  return entry ? [entry.node, Math.min(offset - entry.start, entry.node.length)] : null;
}

function clearHighlights(): void {
  for (const el of document.querySelectorAll(".search-hit")) el.remove();
}

function updateCurrentHighlight(prev: number, next: number): void {
  if (prev >= 0) {
    for (const el of document.querySelectorAll(`.search-hit[data-hit="${prev}"]`)) {
      el.classList.remove("current");
    }
  }
  if (next >= 0) {
    for (const el of document.querySelectorAll(`.search-hit[data-hit="${next}"]`)) {
      el.classList.add("current");
    }
  }
}

function highlightPage(pv: PageView): void {
  for (const el of pv.overlay.querySelectorAll(".search-hit")) el.remove();
  if (!query || !pv.textLayer) return;
  const onPage: { hit: PageMatch; globalIndex: number }[] = [];
  for (let i = 0; i < hits.length; i++) {
    const hit = hits[i];
    if (hit && hit.page === pv.index) onPage.push({ hit, globalIndex: i });
  }
  if (!onPage.length) return;
  const { text, nodes } = layerText(pv.textLayer);
  const local = findAll(text, query);
  const page = pv.el.getBoundingClientRect();
  const range = document.createRange();
  for (const { hit, globalIndex } of onPage) {
    const match = local[hit.index];
    const start = match && locate(nodes, match[0]);
    const end = match && locate(nodes, match[1]);
    if (!start || !end) continue;
    range.setStart(...start);
    range.setEnd(...end);
    const boxes = [...range.getClientRects()].filter((r) => r.width > 0.5 && r.height > 0.5);
    const isCurrent = globalIndex === current;
    for (const r of mergeLineRects(boxes.map((b) => normalizeBox(b, page)))) {
      const el = h("div", `search-hit${isCurrent ? " current" : ""}`);
      el.dataset.hit = String(globalIndex);
      placeRect(el, r);
      pv.overlay.append(el);
    }
  }
}

function highlightAll(): void {
  clearHighlights();
  for (const pv of viewer.pages) highlightPage(pv);
}

/** Scroll the current match into view (exactly, once its text layer exists). */
function reveal(): void {
  const hit = hits[current];
  if (!hit) return;
  const pv = viewer.pages[hit.page];
  if (!pv) return;
  const el = pv.overlay.querySelector<HTMLElement>(".search-hit.current");
  if (el) {
    pendingScroll = false;
    const y = pv.el.offsetTop + el.offsetTop - viewer.scrollEl.clientHeight / 3;
    viewer.scrollEl.scrollTo({ top: y });
  } else {
    pendingScroll = true;
    viewer.scrollToPage(hit.page + 1);
  }
}

export function initSearch(v: Viewer): {
  onTextLayer: (pv: PageView) => void;
  onDocumentLoaded: () => void;
} {
  viewer = v;
  bar = byId("search");
  input = byId<HTMLInputElement>("search-input");

  let timer = 0;
  input.addEventListener("input", () => {
    clearTimeout(timer);
    timer = window.setTimeout(() => void run(input.value, true), 120);
  });
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      step(e.shiftKey ? -1 : 1);
    } else if (e.key === "Escape") {
      e.preventDefault();
      closeSearch();
    }
  });
  byId("search-next").addEventListener("click", () => step(1));
  byId("search-prev").addEventListener("click", () => step(-1));
  byId("search-close").addEventListener("click", closeSearch);
  onLocaleChange(updateCount);

  return {
    onTextLayer(pv) {
      if (!query) return;
      highlightPage(pv);
      if (pendingScroll && hits[current]?.page === pv.index) reveal();
    },
    onDocumentLoaded() {
      // text changed (reload) or another tab: search again, keep the position
      if (query) void run(query, false);
    },
  };
}
