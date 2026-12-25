/**
 * Continuous-scroll PDF viewer built on pdf.js.
 *
 * Reloads are seamless: a new version of the document is rendered off-screen
 * page by page and swapped in place, keeping scroll position and zoom. Text
 * layers are only swapped when the user is not selecting text on that page.
 */

import type { PDFDocumentProxy, RenderTask } from "pdfjs-dist";
import * as pdfjs from "pdfjs-dist";
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import { isDesktop } from "./backend";
import type { NRect } from "./lib/geometry";

pdfjs.GlobalWorkerOptions.workerSrc = workerUrl;

export type { NRect };

export interface PageView {
  index: number;
  el: HTMLDivElement;
  canvas: HTMLCanvasElement | null;
  textLayer: HTMLDivElement | null;
  overlay: HTMLDivElement;
  w: number; // PDF points at scale 1
  h: number;
  renderedKey: string;
  renderingKey: string;
  task: RenderTask | null;
  pendingText: HTMLDivElement | null; // text layer waiting to be swapped in
  /** Document version of the canvas and of the text layer shown (0 = unknown). */
  canvasVersion: number;
  textVersion: number;
  pendingTextVersion: number;
  lastTouched: number;
}

interface Anchor {
  index: number;
  frac: number;
  xFrac?: number;
}

/** Zoom and scroll position — saved per tab and restored when switching back. */
export interface ViewState {
  scale: number;
  fitWidth: boolean;
  page: number;
  frac: number;
  xFrac?: number;
}

/** Entry of the PDF outline (bookmarks), resolved to a page. */
export interface OutlineItem {
  title: string;
  /** 0-based page index, or -1 if the destination could not be resolved. */
  page: number;
  /** Vertical position on the page (0 = top). */
  frac: number;
  children: OutlineItem[];
}

const PAGE_GAP = 16;
const PADDING = 24;
export const MIN_SCALE = 0.25;
export const MAX_SCALE = 6;
/** Longest side of area previews sent to the agent by default (≈ 450 image tokens). */
export const PREVIEW_SIZE = 640;
/** Re-render this long after the last pinch step (canvases are CSS-stretched meanwhile). */
const ZOOM_RENDER_DELAY = 140;
/**
 * Canvas backing-store caps: iPad/iOS Safari blanks canvases above 16.7 MP,
 * while desktop keeps full native Retina sharpness up to MAX_SCALE (6x on A4 ≈ 72 MP).
 */
const MAX_CANVAS_PIXELS_DESKTOP = 100_000_000;
const MAX_CANVAS_PIXELS_REMOTE = 16_777_216;
const MAX_CANVAS_DIM = 16_384;
/** Maximum off-screen rendered pages kept in memory before LRU eviction. */
const MAX_RESIDENT_PAGES = 16;
/** Maximum concurrent pdf.js page renders. */
const MAX_CONCURRENT_RENDERS = 3;

interface DocHandle {
  doc: PDFDocumentProxy;
  refs: number;
  disposed: boolean;
  version: number;
}

export class Viewer {
  doc: PDFDocumentProxy | null = null;
  pages: PageView[] = [];
  scale = 1;
  fitWidth = true;
  currentPage = 1;

  private worker = new pdfjs.PDFWorker();
  private handle: DocHandle | null = null;
  private docKey = 0;
  private loadGen = 0;
  private touchSeq = 0;
  private visible = new Set<PageView>();
  private pageByEl = new WeakMap<Element, PageView>();
  private observer: IntersectionObserver;
  private resizeObserver: ResizeObserver;
  private renderScheduled = false;
  private scrollRaf = 0;
  private resizeTimer = 0;
  private lastReportedPage = -1;
  private lastReportedCount = -1;
  /** while true, text layer swaps are deferred so selections survive reloads */
  textSwapBlocked: (textLayer: HTMLElement) => boolean = () => false;

  constructor(
    public scrollEl: HTMLElement,
    private pagesEl: HTMLElement,
    private hooks: {
      onPageChange?: (page: number, count: number) => void;
      onPageCreated?: (pv: PageView) => void;
      onScaleChange?: (scale: number) => void;
      /** A document finished loading (`isReload`: same document, new version). */
      onDocumentLoaded?: (isReload: boolean) => void;
      /** A page's text layer was (re)placed — overlays depending on text can refresh. */
      onTextLayer?: (pv: PageView) => void;
    } = {},
  ) {
    this.observer = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          const pv = this.pageByEl.get(e.target);
          if (!pv) continue;
          if (e.isIntersecting) {
            this.visible.add(pv);
            pv.lastTouched = ++this.touchSeq;
          } else {
            this.visible.delete(pv);
          }
        }
        this.scheduleRender();
      },
      { root: scrollEl, rootMargin: "75% 0px" },
    );
    scrollEl.addEventListener(
      "scroll",
      () => {
        if (this.scrollRaf) return;
        this.scrollRaf = requestAnimationFrame(() => {
          this.scrollRaf = 0;
          this.updateCurrentPage();
        });
      },
      { passive: true },
    );
    this.resizeObserver = new ResizeObserver(() => {
      if (!this.fitWidth || !this.doc) return;
      clearTimeout(this.resizeTimer);
      this.resizeTimer = window.setTimeout(() => {
        if (this.fitWidth && this.doc) this.setScale(this.computeFitScale(), true);
      }, 60);
    });
    this.resizeObserver.observe(scrollEl);
    this.watchDpr();
  }

  /** Re-render visible pages when the window moves between displays with different DPR. */
  private watchDpr(): void {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const dpr = window.devicePixelRatio || 1;
    window.matchMedia(`(resolution: ${dpr}dppx)`).addEventListener(
      "change",
      () => {
        if (this.doc) this.scheduleRender();
        this.watchDpr();
      },
      { once: true },
    );
  }

  /** Borrow the active document so a concurrent reload won't destroy it mid-operation. */
  private async withDoc<T>(fn: (doc: PDFDocumentProxy) => Promise<T>): Promise<T> {
    const h = this.handle;
    if (!h) throw new Error("no document loaded");
    h.refs++;
    try {
      return await fn(h.doc);
    } finally {
      h.refs--;
      if (h.disposed && h.refs === 0) void h.doc.loadingTask.destroy();
    }
  }

  private releaseDoc(h: DocHandle | null): void {
    if (!h) return;
    h.disposed = true;
    if (h.refs === 0) void h.doc.loadingTask.destroy();
  }

  /** Load a PDF. On reload the visible pages are re-rendered off-screen and swapped in place. */
  async load(data: Uint8Array, isReload: boolean, restore?: ViewState | null, version = 0): Promise<void> {
    const gen = ++this.loadGen;
    const doc = await pdfjs.getDocument({ data, worker: this.worker }).promise;
    if (gen !== this.loadGen) {
      void doc.loadingTask.destroy();
      return;
    }
    const sizes: [number, number][] = await Promise.all(
      Array.from({ length: doc.numPages }, async (_, i) => {
        const vp = (await doc.getPage(i + 1)).getViewport({ scale: 1 });
        return [vp.width, vp.height] as [number, number];
      }),
    );
    if (gen !== this.loadGen) {
      void doc.loadingTask.destroy();
      return;
    }

    const sizesChanged =
      sizes.length !== this.pages.length ||
      sizes.some(([w, h], i) => this.pages[i]?.w !== w || this.pages[i]?.h !== h);
    const anchor = isReload && sizesChanged ? this.captureAnchor() : null;

    const oldHandle = this.handle;
    this.handle = { doc, refs: 0, disposed: false, version };
    this.doc = doc;
    this.docKey++;

    if (!isReload) {
      for (const pv of this.pages) this.teardownPage(pv);
      this.pages = [];
      this.visible.clear();
    }

    // grow / shrink page list
    for (const pv of this.pages.splice(sizes.length)) {
      this.teardownPage(pv);
      this.visible.delete(pv);
    }
    sizes.forEach(([w, h], i) => {
      let pv = this.pages[i];
      if (!pv) {
        pv = this.createPage(i, w, h);
        this.pages.push(pv);
      }
      pv.w = w;
      pv.h = h;
    });

    if (!isReload) {
      this.fitWidth = restore?.fitWidth ?? true;
      this.scale = this.fitWidth || !restore ? this.computeFitScale() : restore.scale;
      this.hooks.onScaleChange?.(this.scale);
    }
    this.layout();
    if (anchor) this.restoreAnchor(anchor);
    if (!isReload) {
      if (restore) this.restoreAnchor({ index: restore.page, frac: restore.frac, xFrac: restore.xFrac });
      else {
        this.scrollEl.scrollTop = 0;
        this.scrollEl.scrollLeft = 0;
      }
    }

    this.textCache = null;
    await this.renderVisibleNow();
    // old document's canvases are already painted; safe to free once in-flight ops finish
    this.releaseDoc(oldHandle);
    if (gen !== this.loadGen) return;
    this.updateCurrentPage(true);
    this.hooks.onDocumentLoaded?.(isReload);
  }

  private teardownPage(pv: PageView): void {
    pv.task?.cancel();
    pv.task = null;
    this.observer.unobserve(pv.el);
    this.pageByEl.delete(pv.el);
    if (pv.canvas) {
      pv.canvas.width = 0;
      pv.canvas.height = 0;
      pv.canvas.remove();
      pv.canvas = null;
    }
    pv.el.remove();
  }

  private createPage(index: number, w: number, h: number): PageView {
    const el = document.createElement("div");
    el.className = "page";
    el.dataset.page = String(index + 1);
    const overlay = document.createElement("div");
    overlay.className = "overlay";
    el.append(overlay);
    this.pagesEl.append(el);
    const pv: PageView = {
      index,
      el,
      canvas: null,
      textLayer: null,
      overlay,
      w,
      h,
      renderedKey: "",
      renderingKey: "",
      task: null,
      pendingText: null,
      canvasVersion: 0,
      textVersion: 0,
      pendingTextVersion: 0,
      lastTouched: 0,
    };
    this.pageByEl.set(el, pv);
    this.observer.observe(el);
    this.hooks.onPageCreated?.(pv);
    return pv;
  }

  private layout() {
    for (const pv of this.pages) {
      pv.el.style.width = `${Math.floor(pv.w * this.scale)}px`;
      pv.el.style.height = `${Math.floor(pv.h * this.scale)}px`;
      pv.el.style.setProperty("--total-scale-factor", String(this.scale));
      pv.el.style.setProperty("--scale-round-x", "1px");
      pv.el.style.setProperty("--scale-round-y", "1px");
    }
  }

  computeFitScale(): number {
    if (!this.pages.length) return 1;
    let maxW = 1;
    for (const p of this.pages) if (p.w > maxW) maxW = p.w;
    const avail = this.scrollEl.clientWidth - PADDING * 2;
    return Math.max(MIN_SCALE, Math.min(4, avail / maxW));
  }

  setScale(scale: number, keepFit = false) {
    scale = Math.max(MIN_SCALE, Math.min(MAX_SCALE, scale));
    if (!keepFit) this.fitWidth = false;
    if (Math.abs(scale - this.scale) < 0.001) return;
    const anchor = this.captureAnchor();
    this.scale = scale;
    this.layout();
    if (anchor) this.restoreAnchor(anchor);
    this.hooks.onScaleChange?.(scale);
    this.scheduleRender();
  }

  zoomBy(f: number) {
    this.setScale(this.scale * f);
  }

  private zoomRenderTimer = 0;

  /**
   * Zoom around a point on screen (pinch / ctrl+wheel). The document point under
   * the cursor stays under the cursor. Re-rendering is deferred until the gesture
   * pauses; meanwhile the existing canvases are stretched by CSS.
   */
  zoomAt(factor: number, clientX: number, clientY: number) {
    const scale = Math.max(MIN_SCALE, Math.min(MAX_SCALE, this.scale * factor));
    if (Math.abs(scale - this.scale) < 0.0005 || !this.pages.length) return;
    this.fitWidth = false;
    const box = this.scrollEl.getBoundingClientRect();
    const vx = clientX - box.left;
    const vy = clientY - box.top;
    const cx = this.scrollEl.scrollLeft + vx;
    const cy = this.scrollEl.scrollTop + vy;
    // page under the cursor (or nearest in vertical direction)
    let pv = this.pages[this.pages.length - 1];
    for (const p of this.pages) {
      if (p.el.offsetTop + p.el.offsetHeight + PAGE_GAP / 2 >= cy) {
        pv = p;
        break;
      }
    }
    if (!pv) return;
    const fx = pv.el.offsetWidth > 0 ? (cx - pv.el.offsetLeft) / pv.el.offsetWidth : 0;
    const fy = pv.el.offsetHeight > 0 ? (cy - pv.el.offsetTop) / pv.el.offsetHeight : 0;

    this.scale = scale;
    this.layout();
    this.scrollEl.scrollLeft = pv.el.offsetLeft + fx * pv.el.offsetWidth - vx;
    this.scrollEl.scrollTop = pv.el.offsetTop + fy * pv.el.offsetHeight - vy;
    this.hooks.onScaleChange?.(scale);

    clearTimeout(this.zoomRenderTimer);
    this.zoomRenderTimer = window.setTimeout(() => this.scheduleRender(), ZOOM_RENDER_DELAY);
  }

  fit() {
    this.fitWidth = true;
    this.setScale(this.computeFitScale(), true);
  }

  /** Current zoom and scroll position. */
  viewState(): ViewState | null {
    const a = this.captureAnchor();
    return a
      ? { scale: this.scale, fitWidth: this.fitWidth, page: a.index, frac: a.frac, xFrac: a.xFrac }
      : null;
  }

  /** Version of the loaded document; changes on every (re)load. */
  get version(): number {
    return this.docKey;
  }

  /** Remove all pages (no document open). */
  clear(): void {
    this.loadGen++;
    clearTimeout(this.zoomRenderTimer);
    clearTimeout(this.resizeTimer);
    if (this.scrollRaf) {
      cancelAnimationFrame(this.scrollRaf);
      this.scrollRaf = 0;
    }
    for (const pv of this.pages) this.teardownPage(pv);
    this.pages = [];
    this.visible.clear();
    this.releaseDoc(this.handle);
    this.handle = null;
    this.doc = null;
    this.docKey++;
    this.textCache = null;
    this.lastReportedPage = 0;
    this.lastReportedCount = 0;
    this.hooks.onPageChange?.(0, 0);
  }

  private captureAnchor(): Anchor | null {
    const top = this.scrollEl.scrollTop;
    const maxScrollX = Math.max(0, this.scrollEl.scrollWidth - this.scrollEl.clientWidth);
    const xFrac = maxScrollX > 0 ? this.scrollEl.scrollLeft / maxScrollX : 0;
    for (const pv of this.pages) {
      const bottom = pv.el.offsetTop + pv.el.offsetHeight + PAGE_GAP;
      if (bottom > top) {
        const h = pv.el.offsetHeight || 1;
        return { index: pv.index, frac: (top - pv.el.offsetTop) / h, xFrac };
      }
    }
    return null;
  }

  private restoreAnchor(a: Anchor) {
    const pv = this.pages[Math.min(a.index, this.pages.length - 1)];
    if (!pv) return;
    this.scrollEl.scrollTop = pv.el.offsetTop + a.frac * pv.el.offsetHeight;
    if (a.xFrac !== undefined) {
      const maxScrollX = Math.max(0, this.scrollEl.scrollWidth - this.scrollEl.clientWidth);
      this.scrollEl.scrollLeft = a.xFrac * maxScrollX;
    }
  }

  private updateCurrentPage(force = false) {
    const mid = this.scrollEl.scrollTop + this.scrollEl.clientHeight / 3;
    let cur = 1;
    for (const pv of this.pages) {
      if (pv.el.offsetTop <= mid) cur = pv.index + 1;
      else break;
    }
    const count = this.pages.length;
    if (cur !== this.currentPage || !this.doc) {
      this.currentPage = cur;
    }
    if (force || cur !== this.lastReportedPage || count !== this.lastReportedCount) {
      this.lastReportedPage = cur;
      this.lastReportedCount = count;
      this.hooks.onPageChange?.(cur, count);
    }
  }

  scrollToPage(page: number, frac = 0) {
    const pv = this.pages[page - 1];
    if (pv)
      this.scrollEl.scrollTo({ top: pv.el.offsetTop + frac * pv.el.offsetHeight - 40, behavior: "smooth" });
  }

  scheduleRender() {
    if (this.renderScheduled) return;
    this.renderScheduled = true;
    requestAnimationFrame(() => {
      this.renderScheduled = false;
      void this.renderVisibleNow();
    });
  }

  private evictDistantPages() {
    const candidates = this.pages.filter(
      (pv) =>
        pv.canvas &&
        !this.visible.has(pv) &&
        !pv.renderingKey &&
        (!pv.textLayer || !this.textSwapBlocked(pv.textLayer)),
    );
    const totalRendered = this.pages.reduce((n, pv) => n + (pv.canvas ? 1 : 0), 0);
    let excess = totalRendered - MAX_RESIDENT_PAGES;
    if (excess <= 0 || !candidates.length) return;
    candidates.sort((a, b) => a.lastTouched - b.lastTouched);
    for (const pv of candidates) {
      if (excess <= 0) break;
      if (pv.canvas) {
        pv.canvas.width = 0;
        pv.canvas.height = 0;
        pv.canvas.remove();
        pv.canvas = null;
      }
      pv.textLayer?.remove();
      pv.textLayer = null;
      pv.pendingText = null;
      pv.renderedKey = "";
      excess--;
    }
  }

  private async renderVisibleNow() {
    const viewMid = this.scrollEl.scrollTop + this.scrollEl.clientHeight / 2;
    const list = [...this.visible].sort(
      (a, b) =>
        Math.abs(a.el.offsetTop + a.el.offsetHeight / 2 - viewMid) -
        Math.abs(b.el.offsetTop + b.el.offsetHeight / 2 - viewMid),
    );
    let next = 0;
    const worker = async () => {
      while (next < list.length) {
        const pv = list[next++];
        if (pv) await this.renderPage(pv);
      }
    };
    const count = Math.min(MAX_CONCURRENT_RENDERS, list.length);
    await Promise.all(Array.from({ length: count }, worker));
    this.evictDistantPages();
  }

  private async renderPage(pv: PageView) {
    const h = this.handle;
    if (!h) return;
    const scale = this.scale;
    const rawDpr = window.devicePixelRatio || 1;
    const key = `${this.docKey}@${scale}@${rawDpr}`;
    if (pv.renderedKey === key || pv.renderingKey === key) return;
    pv.renderingKey = key;
    pv.lastTouched = ++this.touchSeq;
    pv.task?.cancel();

    try {
      await this.withDoc(async (doc) => {
        const page = await doc.getPage(pv.index + 1);
        if (pv.renderingKey !== key) return;
        const vp = page.getViewport({ scale });
        const maxPixels = isDesktop ? MAX_CANVAS_PIXELS_DESKTOP : MAX_CANVAS_PIXELS_REMOTE;
        const cssW = Math.max(1, Math.floor(pv.w * scale));
        const cssH = Math.max(1, Math.floor(pv.h * scale));
        const maxDprByArea = Math.sqrt(maxPixels / (cssW * cssH));
        const maxDprByDim = Math.min(MAX_CANVAS_DIM / cssW, MAX_CANVAS_DIM / cssH);
        const dpr = Math.max(0.5, Math.min(rawDpr, maxDprByArea, maxDprByDim));
        const canvas = document.createElement("canvas");
        canvas.width = Math.max(1, Math.round(cssW * dpr));
        canvas.height = Math.max(1, Math.round(cssH * dpr));
        const scaleX = canvas.width / vp.width;
        const scaleY = canvas.height / vp.height;
        const task = page.render({
          canvas,
          viewport: vp,
          transform: scaleX !== 1 || scaleY !== 1 ? [scaleX, 0, 0, scaleY, 0, 0] : undefined,
        });
        pv.task = task;
        await task.promise;
        if (pv.renderingKey !== key) {
          canvas.width = 0;
          canvas.height = 0;
          return;
        }

        const tl = document.createElement("div");
        tl.className = "textLayer";
        const textLayer = new pdfjs.TextLayer({
          textContentSource: page.streamTextContent(),
          container: tl,
          viewport: vp,
        });
        await textLayer.render();
        if (pv.renderingKey !== key) {
          canvas.width = 0;
          canvas.height = 0;
          return;
        }
        const eoc = document.createElement("div");
        eoc.className = "endOfContent";
        tl.append(eoc);

        // swap canvas in a single frame — no blank state in between
        const oldCanvas = pv.canvas;
        if (oldCanvas) {
          oldCanvas.replaceWith(canvas);
          oldCanvas.width = 0;
          oldCanvas.height = 0;
        } else {
          pv.el.prepend(canvas);
        }
        pv.canvas = canvas;
        pv.canvasVersion = h.version;
        pv.pendingText = tl;
        pv.pendingTextVersion = h.version;
        this.flushTextSwap(pv);
        pv.renderedKey = key;
      });
    } catch (e: unknown) {
      if ((e as { name?: string })?.name !== "RenderingCancelledException") console.warn(e);
    } finally {
      if (pv.renderingKey === key) pv.renderingKey = "";
    }
  }

  /** Swap pending text layers unless the user is selecting text on that page. */
  flushTextSwap(pv?: PageView) {
    const list = pv ? [pv] : this.pages;
    for (const p of list) {
      if (!p.pendingText) continue;
      if (p.textLayer && this.textSwapBlocked(p.textLayer)) continue;
      if (p.textLayer) p.textLayer.replaceWith(p.pendingText);
      else p.overlay.before(p.pendingText);
      p.textLayer = p.pendingText;
      p.textVersion = p.pendingTextVersion;
      p.pendingText = null;
      this.hooks.onTextLayer?.(p);
    }
  }

  pageOf(node: Node | null): PageView | undefined {
    const el = (node instanceof Element ? node : node?.parentElement)?.closest(".page");
    return el ? this.pageByEl.get(el) : undefined;
  }

  private textCache: Promise<string[]> | null = null;

  /**
   * Plain text of every page, as the text layer will contain it (text items
   * concatenated, line ends as a space). Cached per document version.
   */
  pageTexts(): Promise<string[]> {
    if (!this.handle) return Promise.resolve([]);
    this.textCache ??= this.withDoc(async (doc) =>
      Promise.all(
        Array.from({ length: doc.numPages }, async (_, i) => {
          const content = await (await doc.getPage(i + 1)).getTextContent();
          return content.items
            .map((item) => ("str" in item ? item.str + (item.hasEOL ? " " : "") : ""))
            .join("");
        }),
      ),
    );
    return this.textCache;
  }

  /** The document outline (bookmarks) with destinations resolved to pages. */
  async outline(): Promise<OutlineItem[]> {
    if (!this.handle) return [];
    return this.withDoc(async (doc) => {
      const raw = await doc.getOutline();
      if (!raw) return [];
      type RawItem = (typeof raw)[number];
      const resolve = async (item: RawItem): Promise<OutlineItem> => {
        let page = -1;
        let frac = 0;
        try {
          const dest = typeof item.dest === "string" ? await doc.getDestination(item.dest) : item.dest;
          const ref = dest?.[0];
          if (ref && typeof ref === "object") page = await doc.getPageIndex(ref);
          else if (typeof ref === "number") page = ref;
          // [ref, {name: "XYZ"}, left, top, zoom] — top is in PDF units from the bottom
          const top = dest?.[3];
          const height = this.pages[page]?.h;
          if (typeof top === "number" && height) frac = Math.min(1, Math.max(0, 1 - top / height));
        } catch {
          page = -1;
        }
        return { title: item.title, page, frac, children: await Promise.all(item.items.map(resolve)) };
      };
      return Promise.all(raw.map(resolve));
    });
  }

  /** Document versions the rendered pages show (kept by the backend for source lookups). */
  shownVersions(): number[] {
    const out = new Set<number>();
    for (const pv of this.pages) {
      if (pv.canvas && pv.canvasVersion) out.add(pv.canvasVersion);
      if (pv.textLayer && pv.textVersion) out.add(pv.textVersion);
    }
    return [...out];
  }

  /** Render a small preview of a page into a new canvas `cssWidth` px wide. */
  async thumbnail(index: number, cssWidth: number): Promise<HTMLCanvasElement> {
    return this.withDoc(async (doc) => {
      const page = await doc.getPage(index + 1);
      const base = page.getViewport({ scale: 1 });
      const dpr = window.devicePixelRatio || 1;
      const vp = page.getViewport({ scale: (cssWidth / base.width) * dpr });
      const canvas = document.createElement("canvas");
      canvas.width = Math.max(1, Math.floor(vp.width));
      canvas.height = Math.max(1, Math.floor(vp.height));
      await page.render({ canvas, viewport: vp }).promise;
      return canvas;
    });
  }

  /**
   * Render a page region as PNG. `draw` paints on top of it in page points
   * (the result then also carries the region without the drawing).
   */
  async captureRegion(
    pageIndex: number,
    r: NRect,
    draw?: (ctx: CanvasRenderingContext2D) => void,
  ): Promise<{ image: string; preview: string; clean?: string }> {
    return this.withDoc(async (doc) => {
      const page = await doc.getPage(pageIndex + 1);
      const base = page.getViewport({ scale: 1 });
      let s = Math.min(6, Math.max(2, 1400 / Math.max(1, r[2] * base.width)));
      s = Math.min(s, 10000 / Math.max(1, base.width), 10000 / Math.max(1, base.height));
      const vp = page.getViewport({ scale: s });
      const canvas = document.createElement("canvas");
      canvas.width = Math.max(1, Math.ceil(r[2] * vp.width));
      canvas.height = Math.max(1, Math.ceil(r[3] * vp.height));
      await page.render({
        canvas,
        viewport: vp,
        transform: [1, 0, 0, 1, -r[0] * vp.width, -r[1] * vp.height],
      }).promise;
      const toBase64 = (c: HTMLCanvasElement) => c.toDataURL("image/png").split(",")[1] ?? "";
      let clean: string | undefined;
      const ctx2d = draw && canvas.getContext("2d");
      if (draw && ctx2d) {
        clean = toBase64(canvas);
        ctx2d.save();
        ctx2d.translate(-r[0] * vp.width, -r[1] * vp.height);
        ctx2d.scale(s, s);
        draw(ctx2d);
        ctx2d.restore();
      }
      const shrink = Math.min(1, PREVIEW_SIZE / Math.max(canvas.width, canvas.height));
      let preview = canvas;
      if (shrink < 1) {
        preview = document.createElement("canvas");
        preview.width = Math.max(1, Math.round(canvas.width * shrink));
        preview.height = Math.max(1, Math.round(canvas.height * shrink));
        const ctx = preview.getContext("2d");
        if (ctx) {
          ctx.imageSmoothingQuality = "high";
          ctx.drawImage(canvas, 0, 0, preview.width, preview.height);
        }
      }
      const imageB64 = toBase64(canvas);
      const previewB64 = preview === canvas ? imageB64 : toBase64(preview);
      canvas.width = 0;
      canvas.height = 0;
      if (preview !== canvas) {
        preview.width = 0;
        preview.height = 0;
      }
      return { image: imageB64, preview: previewB64, clean };
    });
  }
}

export function selectionTouches(el: HTMLElement): boolean {
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || sel.rangeCount === 0) return false;
  return sel.getRangeAt(0).intersectsNode(el);
}
