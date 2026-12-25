/**
 * Measure tool: lengths (click points, double-click or ↵ to finish – or just drag),
 * areas (click the corners, click the first one again to close) and angles
 * (arm, vertex, arm). Results use the document's scale (1:1 paper mm by default),
 * which can be typed as a ratio or calibrated from a line of known length.
 * With measurements on the page, typing opens a comment that carries them.
 */

import { getLocale, t } from "../i18n";
import type { CommentDraft } from "../lib/comments";
import { clamp, type NRect } from "../lib/geometry";
import { locateFor } from "../lib/locate";
import {
  calibrate,
  describeMeasures,
  formatMeasure,
  isComplete,
  labelPoint,
  MEASURE_COLOR,
  MEASURE_TYPES,
  type Measure,
  type MeasureType,
  measureBounds,
  measurePath,
  PAPER_SCALE,
  parseRatio,
  parseScale,
  pathLengthPt,
  realLength,
  type Scale,
  scaleLabel,
  snapPoint,
  UNITS,
  type Unit,
} from "../lib/measure";
import type { PageSize, Point } from "../lib/sketch";
import { load, save } from "../lib/storage";
import { activeDoc, nextCommentId, state, subscribe, update } from "../store";
import type { PageView, Viewer } from "../viewer";
import { textInRect } from "./area-tool";
import { closeComposer, isComposerOpen, openComposer } from "./composer";
import { h, isMac } from "./dom";
import { toast } from "./toast";

const SVG_NS = "http://www.w3.org/2000/svg";
/** Clicking this close (in px) to the first corner closes an area. */
const CLOSE_PX = 9;
/** A drag longer than this (in px) counts as a drag, not a click. */
const DRAG_PX = 6;

interface Layer {
  pv: PageView;
  measures: Measure[];
  el: HTMLDivElement;
  hint: HTMLButtonElement;
}

let viewer: Viewer;
let layer: Layer | null = null;
/** The measurement being drawn; its last point follows the pointer. */
let drawing: Measure | null = null;
/** The next line calibrates the scale instead of measuring. */
let calibrating = false;
let down: { x: number; y: number; fixed: number } | null = null;
let popover: HTMLElement | null = null;
let loupe: HTMLCanvasElement | null = null;
/** Loupe diameter in CSS pixels and its magnification over the page on screen. */
const LOUPE_PX = 132;
const LOUPE_ZOOM = 4;

const pageSize = (pv: PageView): PageSize => ({ w: pv.w, h: pv.h });

// ── scale ────────────────────────────────────────────────────────────────

const scaleKey = () => `measure.scale:${activeDoc()?.path ?? ""}`;

/** The active document's scale (remembered per file). */
export function currentScale(): Scale {
  return parseScale(load(scaleKey())) ?? PAPER_SCALE;
}

export function setScale(scale: Scale): void {
  const isPaper = scale.factor === 1 && scale.unit === "mm";
  save(scaleKey(), isPaper ? null : JSON.stringify(scale));
  syncScaleButton();
  render();
}

function syncScaleButton(): void {
  const b = document.getElementById("measure-scale");
  if (!b) return;
  const s = currentScale();
  b.textContent = `${scaleLabel(s)} · ${s.unit}`;
}

// ── rendering ────────────────────────────────────────────────────────────

/** A layer covering a page with the measurements and their values (also used for sent comments). */
export function measureLayer(
  measures: readonly Measure[],
  page: PageSize,
  scale: Scale,
  cls: string,
): HTMLDivElement {
  const el = h("div", cls);
  fillLayer(el, measures, page, scale);
  return el;
}

function fillLayer(
  el: HTMLElement,
  measures: readonly Measure[],
  page: PageSize,
  scale: Scale,
  live?: Measure,
): void {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", `0 0 ${page.w} ${page.h}`);
  svg.setAttribute("preserveAspectRatio", "none");
  const labels: HTMLElement[] = [];
  const locale = getLocale();
  for (const m of measures) {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", measurePath(m, page));
    path.setAttribute("class", `m-${m.type}`);
    svg.append(path);
    if (m.points.length < 2) continue;
    if (m.type === "angle" && m.points.length < 3) continue;
    const value = formatMeasure(m, page, scale, locale);
    if (!value) continue;
    const [x, y] = labelPoint(m);
    const label = h("span", `measure-label m-${m.type}${m === live ? " live" : ""}`, value);
    label.style.left = `${x * 100}%`;
    label.style.top = `${y * 100}%`;
    labels.push(label);
  }
  if (live && live.type === "area" && live.points.length > 3) {
    // the first corner: click it to close the area
    const [x, y] = live.points[0] as Point;
    const dot = h("span", "measure-close");
    dot.style.left = `${x * 100}%`;
    dot.style.top = `${y * 100}%`;
    labels.push(dot);
  }
  el.replaceChildren(svg, ...labels);
}

function render(): void {
  syncHistory();
  if (!layer) return;
  const page = pageSize(layer.pv);
  fillLayer(layer.el, layer.measures, page, calibrating ? PAPER_SCALE : currentScale(), drawing ?? undefined);
  const done = layer.measures.filter((m) => m !== drawing);
  const hint = layer.hint;
  hint.classList.toggle("passive", !!drawing || calibrating);
  if (drawing || calibrating) {
    hint.textContent = t(
      calibrating
        ? "measure.calibrateHint"
        : drawing?.type === "angle"
          ? "measure.hintAngle"
          : "measure.finish",
    );
  } else {
    const raw = t("sketch.hint");
    hint.textContent = isMac ? raw : raw.replace(/⌘/g, "Ctrl+");
  }
  const anchor = drawing ? [drawing] : done;
  hint.hidden = !anchor.length || isComposerOpen() || !!popover;
  if (anchor.length) {
    const [x, y, , hgt] = measureBounds(anchor);
    hint.style.left = `${x * 100}%`;
    hint.style.top = `calc(${(y + hgt) * 100}% + 14px)`;
  }
}

function layerOn(pv: PageView): Layer {
  if (layer && (layer.pv !== pv || !layer.el.isConnected)) {
    const keep = calibrating;
    clearMeasures();
    if (keep) setCalibrating(true);
  }
  if (!layer) {
    const el = measureLayer([], pageSize(pv), currentScale(), "measure-layer");
    const hint = h("button", "sketch-hint measure-hint");
    hint.type = "button";
    hint.hidden = true;
    hint.addEventListener("pointerdown", (e) => e.stopPropagation());
    hint.addEventListener("click", (e) => {
      e.stopPropagation();
      if (!drawing && !calibrating) commentMeasures();
    });
    pv.overlay.append(el, hint);
    layer = { pv, measures: [], el, hint };
  }
  return layer;
}

/** Finished measurements are waiting for a comment. */
export function hasMeasures(): boolean {
  if (layer && !layer.el.isConnected) {
    // the page was re-created (e.g. after a recompile): drop the stale layer, keep calibrating
    const keep = calibrating;
    clearMeasures();
    if (keep) setCalibrating(true);
  }
  return !!layer?.measures.some((m) => m !== drawing);
}

export const isMeasuring = (): boolean => !!drawing;

/** Remove every measurement (sent, Esc, other tool). */
export function clearMeasures(): void {
  hideLoupe();
  drawing = null;
  down = null;
  setCalibrating(false);
  layer?.el.remove();
  layer?.hint.remove();
  layer = null;
  syncHistory();
}

export const canUndoMeasure = (): boolean => !!layer?.measures.length;

/** Take back the last point of the measurement being drawn, or the last measurement. */
export function undoMeasure(): void {
  if (!layer) return;
  if (drawing) {
    if (drawing.points.length > 2) {
      drawing.points.splice(-2, 1);
      render();
      return;
    }
    cancelDrawing();
    return;
  }
  layer.measures.pop();
  if (layer.measures.length) render();
  else clearMeasures();
}

function syncHistory(): void {
  const undo = document.getElementById("measure-undo") as HTMLButtonElement | null;
  if (undo) undo.disabled = !canUndoMeasure();
}

export function setMeasureType(type: MeasureType): void {
  if (drawing) cancelDrawing();
  update((s) => (s.measure = type));
  for (const b of document.querySelectorAll<HTMLButtonElement>("#measures [data-measure]")) {
    const on = b.dataset.measure === type;
    b.classList.toggle("active", on);
    b.setAttribute("aria-pressed", String(on));
  }
}

export function cycleMeasureType(step: 1 | -1): void {
  const i = MEASURE_TYPES.indexOf(state.measure);
  setMeasureType(MEASURE_TYPES[(i + step + MEASURE_TYPES.length) % MEASURE_TYPES.length] ?? "length");
}

// ── drawing ──────────────────────────────────────────────────────────────

/** Start a measurement at normalised point `p` (also used by the demo). */
export function beginMeasure(pv: PageView, p: Point): void {
  closeComposer();
  closePopover();
  const l = layerOn(pv);
  drawing = { type: calibrating ? "length" : state.measure, points: [p, p] };
  l.measures.push(drawing);
  render();
}

/** Move the free end of the measurement being drawn. */
export function moveMeasure(p: Point, snap = false): void {
  if (!drawing || !layer) return;
  const pts = drawing.points;
  const prev = pts[pts.length - 2];
  pts[pts.length - 1] = snap && prev ? snapPoint(prev, p, pageSize(layer.pv)) : p;
  render();
}

/** Fix the free end where it is and continue; finishes angles and calibration lines by themselves. */
export function addMeasurePoint(): void {
  if (!drawing || !layer) return;
  const pts = drawing.points;
  const end = pts.at(-1) as Point;
  const fixed = pts.length; // after fixing `end`
  if (drawing.type === "area" && fixed > 3 && nearPx(end, pts[0] as Point) < CLOSE_PX) {
    finishMeasure(); // drops the end on the first corner
    return;
  }
  if ((drawing.type === "angle" && fixed >= 3) || (calibrating && fixed >= 2)) {
    finishMeasure();
    return;
  }
  pts.push([...end]);
  render();
}

/** Finish the measurement being drawn (drops the free end). */
export function finishMeasure(): void {
  if (!drawing || !layer) return;
  const m = drawing;
  const pv = layer.pv;
  drawing = null;
  down = null;
  const page = pageSize(pv);
  // the free end follows the pointer – drop it unless the shape needs it (angle, calibration)
  const needsAll = m.type === "angle" || calibrating;
  if (!needsAll || m.points.length > (calibrating ? 2 : 3)) m.points.pop();
  m.points = m.points.filter((p, i, all) => i === 0 || nearPx(p, all[i - 1] as Point) >= 2);
  if (!isComplete(m, page)) {
    layer.measures = layer.measures.filter((x) => x !== m);
    if (calibrating) {
      render();
      return;
    }
  } else if (calibrating) {
    layer.measures = layer.measures.filter((x) => x !== m);
    setCalibrating(false);
    // after the pointer event is done – its pointerdown would close the dialog right away
    const paperPt = pathLengthPt(m.points, page);
    setTimeout(() => openCalibration(paperPt, m, pv), 0);
  }
  if (layer.measures.length || popover) render();
  else clearMeasures();
}

/** Drop the measurement being drawn. */
export function cancelMeasure(): void {
  cancelDrawing();
}

function cancelDrawing(): void {
  if (!layer || !drawing) return;
  const m = drawing;
  drawing = null;
  down = null;
  layer.measures = layer.measures.filter((x) => x !== m);
  if (layer.measures.length || calibrating) render();
  else clearMeasures();
}

/** Distance between two normalised points in screen pixels. */
function nearPx(a: Point, b: Point): number {
  if (!layer) return Number.POSITIVE_INFINITY;
  const r = layer.pv.el.getBoundingClientRect();
  return Math.hypot((a[0] - b[0]) * r.width, (a[1] - b[1]) * r.height);
}

export function attachMeasureTool(pv: PageView): void {
  const overlay = pv.overlay;
  const toPage = (e: PointerEvent | MouseEvent): Point => {
    const r = pv.el.getBoundingClientRect();
    if (!r.width || !r.height) return [0, 0];
    return [clamp((e.clientX - r.left) / r.width, 0, 1), clamp((e.clientY - r.top) / r.height, 0, 1)];
  };
  const ours = () => state.tool === "measure" && (!drawing || layer?.pv === pv);

  overlay.addEventListener("pointerdown", (e) => {
    if (state.tool !== "measure" || e.button !== 0) return;
    if (e.target instanceof Element && e.target.closest(".measure-hint")) return;
    e.preventDefault();
    if (drawing && layer?.pv !== pv) cancelDrawing();
    if (!drawing) beginMeasure(pv, toPage(e));
    else {
      moveMeasure(toPage(e), e.shiftKey);
      addMeasurePoint();
    }
    try {
      overlay.setPointerCapture(e.pointerId);
    } catch {
      // synthetic pointer: works without capture
    }
    down = drawing ? { x: e.clientX, y: e.clientY, fixed: drawing.points.length } : null;
  });
  overlay.addEventListener("pointermove", (e) => {
    if (!ours()) return;
    if (drawing) moveMeasure(toPage(e), e.shiftKey);
    if (e.pointerType === "touch") return; // a finger covers the spot anyway
    // centre on the (possibly snapped) free end while drawing
    const at = drawing && layer?.pv === pv ? (drawing.points.at(-1) as Point) : toPage(e);
    showLoupe(pv, at, e.clientX, e.clientY);
  });
  overlay.addEventListener("pointerleave", () => hideLoupe());
  overlay.addEventListener("pointerup", (e) => {
    if (!ours() || !drawing || !down) return;
    const dragged = Math.hypot(e.clientX - down.x, e.clientY - down.y) > DRAG_PX;
    const started = down.fixed === 2; // the pointer went down on the first point
    down = null;
    if (!dragged || !started) return;
    // a drag from the first point draws a line: lengths (and calibration lines) end there
    moveMeasure(toPage(e), e.shiftKey);
    if (drawing.type === "length") {
      drawing.points.push([...(drawing.points.at(-1) as Point)]);
      finishMeasure();
    } else addMeasurePoint();
  });
  overlay.addEventListener("pointercancel", () => {
    if (ours()) cancelDrawing();
  });
  overlay.addEventListener("dblclick", (e) => {
    if (!ours() || !drawing) return;
    e.preventDefault();
    // the second click of the double-click already added a point at the same spot
    finishMeasure();
  });
}

// ── loupe ────────────────────────────────────────────────────────────────

/**
 * Magnify the page around normalised point `p` next to the pointer at
 * (`clientX`, `clientY`): the rendered page, the measurements and a crosshair.
 */
export function showLoupe(pv: PageView, p: Point, clientX: number, clientY: number): void {
  const src = pv.canvas;
  const r = pv.el.getBoundingClientRect();
  if (!src || !r.width) {
    hideLoupe();
    return;
  }
  if (!loupe) {
    loupe = h("canvas", "measure-loupe");
    document.body.append(loupe);
  }
  const dpr = window.devicePixelRatio || 1;
  const size = Math.round(LOUPE_PX * dpr);
  if (loupe.width !== size) {
    loupe.width = size;
    loupe.height = size;
  }
  loupe.hidden = false;
  // beside the pointer, flipped near the window's edges
  const gap = 24;
  let left = clientX + gap;
  let top = clientY - LOUPE_PX - gap;
  if (left + LOUPE_PX > window.innerWidth - 8) left = clientX - LOUPE_PX - gap;
  if (top < 8) top = clientY + gap;
  loupe.style.left = `${left}px`;
  loupe.style.top = `${top}px`;

  const ctx = loupe.getContext("2d");
  if (!ctx) return;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.fillStyle = "#c4c4ca"; // beyond the page: grey, so its edge shows
  ctx.fillRect(0, 0, size, size);
  // CSS px on screen → loupe pixels, centred on p
  const k = LOUPE_ZOOM * dpr;
  const cx = p[0] * r.width;
  const cy = p[1] * r.height;
  const perCss = src.width / r.width; // backing-store pixels per CSS pixel
  const half = size / 2 / k; // half the visible span in CSS px
  ctx.imageSmoothingEnabled = true;
  // clamp the source to the canvas (WebKit draws nothing for out-of-bounds source rects)
  const sx0 = (cx - half) * perCss;
  const sy0 = (cy - half) * perCss;
  const span = 2 * half * perCss;
  const sx = clamp(sx0, 0, src.width);
  const sy = clamp(sy0, 0, src.height);
  const sw = clamp(sx0 + span, 0, src.width) - sx;
  const sh = clamp(sy0 + span, 0, src.height) - sy;
  if (sw > 0 && sh > 0) {
    const toLoupe = size / span;
    ctx.drawImage(
      src,
      sx,
      sy,
      sw,
      sh,
      (sx - sx0) * toLoupe,
      (sy - sy0) * toLoupe,
      sw * toLoupe,
      sh * toLoupe,
    );
  }
  if (layer?.pv === pv && layer.measures.length) {
    const ptToCss = r.width / (pv.w || 1);
    ctx.setTransform(k * ptToCss, 0, 0, k * ptToCss, size / 2 - cx * k, size / 2 - cy * k);
    ctx.lineWidth = (1.5 * dpr) / (k * ptToCss);
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.strokeStyle = MEASURE_COLOR;
    for (const m of layer.measures) ctx.stroke(new Path2D(measurePath(m, pageSize(pv))));
    ctx.setTransform(1, 0, 0, 1, 0, 0);
  }
  // crosshair with a gap at the exact point
  const c = size / 2;
  const g = 4 * dpr;
  ctx.strokeStyle = MEASURE_COLOR;
  ctx.lineWidth = dpr;
  ctx.beginPath();
  ctx.moveTo(0, c);
  ctx.lineTo(c - g, c);
  ctx.moveTo(c + g, c);
  ctx.lineTo(size, c);
  ctx.moveTo(c, 0);
  ctx.lineTo(c, c - g);
  ctx.moveTo(c, c + g);
  ctx.lineTo(c, size);
  ctx.stroke();
}

export function hideLoupe(): void {
  if (loupe) loupe.hidden = true;
}

// ── comment ──────────────────────────────────────────────────────────────

/** Paint measurements on a canvas whose transform maps page points. */
function paint(
  ctx: CanvasRenderingContext2D,
  measures: readonly Measure[],
  page: PageSize,
  scale: Scale,
): void {
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  ctx.lineWidth = 1.2;
  ctx.strokeStyle = MEASURE_COLOR;
  for (const m of measures) {
    const path = new Path2D(measurePath(m, page));
    if (m.type === "area") {
      ctx.fillStyle = "rgba(37, 99, 235, 0.12)";
      ctx.fill(path);
    }
    ctx.stroke(path);
  }
  ctx.font = `600 8px -apple-system, "Segoe UI", system-ui, sans-serif`;
  ctx.textBaseline = "middle";
  const locale = getLocale();
  for (const m of measures) {
    const text = formatMeasure(m, page, scale, locale);
    const [nx, ny] = labelPoint(m);
    const x = nx * page.w + (m.type === "area" ? -ctx.measureText(text).width / 2 : 5);
    const y = ny * page.h + (m.type === "area" ? 0 : -7);
    const w = ctx.measureText(text).width;
    ctx.fillStyle = MEASURE_COLOR;
    ctx.beginPath();
    ctx.roundRect(x - 2.5, y - 5.5, w + 5, 11, 2.5);
    ctx.fill();
    ctx.fillStyle = "#fff";
    ctx.fillText(text, x, y + 0.5);
  }
}

/** Padded bounds of the measurements, with room for their labels. */
function commentRect(measures: readonly Measure[], page: PageSize): NRect {
  const [x, y, w, hgt] = measureBounds(measures);
  const padX = 50 / (page.w || 1);
  const padY = 24 / (page.h || 1);
  const x1 = clamp(x - padX, 0, 1);
  const y1 = clamp(y - padY, 0, 1);
  return [x1, y1, clamp(x + w + padX, 0, 1) - x1, clamp(y + hgt + padY, 0, 1) - y1];
}

/** Open the composer for the measurements on the page. Returns false if there are none. */
export function commentMeasures(initialText = ""): boolean {
  if (calibrating || !hasMeasures() || !layer || drawing) return false;
  const { pv } = layer;
  const measures = layer.measures.map((m) => ({ ...m, points: m.points.map((p) => [...p] as Point) }));
  const page = pageSize(pv);
  const scale = currentScale();
  const rect = commentRect(measures, page);
  const imagePromise = viewer.captureRegion(pv.index, rect, (ctx) => paint(ctx, measures, page, scale));
  const reach = (p: Point): NRect => {
    const rx = 14 / (page.w || 1);
    const ry = 14 / (page.h || 1);
    return [p[0] - rx, p[1] - ry, 2 * rx, 2 * ry];
  };
  const draft: CommentDraft = {
    id: nextCommentId(),
    kind: "area",
    page: pv.index + 1,
    rect,
    measures,
    measureScale: scale,
    locate: locateFor(pv.canvasVersion, pv.w / pv.h, { kind: "area", rect }),
    measureInfo: [
      `scale ${scaleLabel(scale, true)}, values in ${scale.unit}`,
      ...describeMeasures(measures, page, scale, (p) => textInRect(pv, reach(p), true)),
    ],
    imagePromise,
  };
  const box = pv.el.getBoundingClientRect();
  const anchor = new DOMRect(
    box.left + rect[0] * box.width,
    box.top + rect[1] * box.height,
    rect[2] * box.width,
    rect[3] * box.height,
  );
  const current = layer;
  current.hint.hidden = true;
  hideLoupe();
  openComposer(anchor, draft, {
    label: t("composer.measure", { page: draft.page }),
    icon: "measure",
    image: imagePromise,
    initialText,
    onClose: (sent) => {
      if (sent && layer === current) clearMeasures();
      else render();
    },
  });
  return true;
}

// ── scale popover ────────────────────────────────────────────────────────

export const isPopoverOpen = (): boolean => !!popover;

export function closePopover(): void {
  if (!popover) return;
  popover.remove();
  popover = null;
  render();
}

function unitSelect(selected: Unit): HTMLSelectElement {
  const select = h("select");
  select.setAttribute("aria-label", t("measure.unit"));
  for (const u of UNITS) {
    const o = h("option", "", u);
    o.value = u;
    o.selected = u === selected;
    select.append(o);
  }
  return select;
}

function showPopover(content: HTMLElement[], onEnter: () => void): void {
  closePopover();
  hideLoupe();
  const anchor = document.getElementById("measure-scale");
  const el = h("div", "floating measure-pop");
  el.setAttribute("role", "dialog");
  el.append(...content);
  el.addEventListener("keydown", (e) => {
    e.stopPropagation(); // keys in the dialog (also in its select) are not shortcuts
    if (e.key === "Enter" && !e.isComposing) {
      e.preventDefault();
      onEnter();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closePopover();
    }
  });
  el.addEventListener("pointerdown", (e) => e.stopPropagation());
  document.body.append(el);
  popover = el;
  const r =
    anchor?.getBoundingClientRect() ?? new DOMRect(window.innerWidth / 2, window.innerHeight - 60, 0, 0);
  const pr = el.getBoundingClientRect();
  el.style.left = `${clamp(r.left + r.width / 2 - pr.width / 2, 8, window.innerWidth - pr.width - 8)}px`;
  el.style.top = `${clamp(r.top - pr.height - 10, 8, window.innerHeight - pr.height - 8)}px`;
  el.querySelector<HTMLInputElement>("input")?.select();
  render();
}

function button(label: string, cls: string, action: () => void): HTMLButtonElement {
  const b = h("button", `btn sm ${cls}`, label);
  b.type = "button";
  b.addEventListener("click", action);
  return b;
}

/** The scale dialog: a ratio and the unit results are shown in. */
export function openScale(): void {
  if (popover) {
    closePopover();
    return;
  }
  const s = currentScale();
  const ratio = h("input", "measure-ratio");
  ratio.type = "text";
  ratio.inputMode = "decimal";
  ratio.spellcheck = false;
  const initial = scaleLabel(s, true);
  ratio.value = initial;
  ratio.setAttribute("aria-label", t("measure.ratio"));
  const unit = unitSelect(s.unit);
  const apply = () => {
    // unchanged ratio text: keep the exact (e.g. calibrated) factor, only the unit may change
    const factor = ratio.value.trim() === initial ? s.factor : parseRatio(ratio.value);
    if (factor === null) {
      ratio.classList.add("invalid");
      ratio.focus();
      return;
    }
    setScale({ factor, unit: unit.value as Unit });
    closePopover();
  };
  ratio.addEventListener("input", () => ratio.classList.remove("invalid"));
  const row = h("div", "measure-row");
  row.append(h("label", "", t("measure.ratio")), ratio, unit);
  const actions = h("div", "measure-actions");
  actions.append(
    button(t("measure.calibrate"), "", () => {
      closePopover();
      startCalibration();
    }),
    h("span", "spacer"),
    button(t("measure.reset"), "", () => {
      setScale(PAPER_SCALE);
      closePopover();
    }),
    button(t("measure.apply"), "primary", apply),
  );
  showPopover([h("b", "", t("measure.scale")), row, actions], apply);
}

function setCalibrating(on: boolean): void {
  calibrating = on;
  document.body.classList.toggle("calibrating", on);
}

export const isCalibrating = (): boolean => calibrating;

/** The next line drawn calibrates the scale. */
export function startCalibration(): void {
  if (drawing) cancelDrawing();
  setCalibrating(true);
  toast(t("measure.calibrateHint"));
  render();
}

/** Stop calibrating without changing the scale. */
export function cancelCalibration(): void {
  if (drawing) cancelDrawing();
  setCalibrating(false);
  if (layer?.measures.length) render();
  else clearMeasures();
}

/** Ask for the real length of a calibration line of `paperPt` points. */
function openCalibration(paperPt: number, line: Measure, pv: PageView): void {
  const s = currentScale();
  const isPaper = s.factor === 1 && s.unit === "mm";
  const preselected: Unit = isPaper ? "m" : s.unit;
  const value = h("input", "measure-ratio");
  value.type = "text";
  value.inputMode = "decimal";
  value.spellcheck = false;
  // no scale yet: nothing to suggest – the user types the real length; otherwise the current reading
  value.value = isPaper
    ? ""
    : new Intl.NumberFormat(getLocale(), { maximumFractionDigits: 3, useGrouping: false }).format(
        realLength(paperPt, s),
      );
  value.setAttribute("aria-label", t("measure.realLength"));
  const unit = unitSelect(preselected);
  const apply = () => {
    const real = Number(value.value.trim().replace(",", "."));
    const scale = calibrate(paperPt, real, unit.value as Unit);
    if (!scale) {
      value.classList.add("invalid");
      value.focus();
      return;
    }
    setScale(scale);
    closePopover();
    // keep the line as a length measurement in the new scale
    if (pv.el.isConnected) {
      layerOn(pv).measures.push({ type: "length", points: line.points });
      render();
    }
  };
  value.addEventListener("input", () => value.classList.remove("invalid"));
  const paper = new Intl.NumberFormat(getLocale(), { maximumFractionDigits: 1 }).format(
    (paperPt * 25.4) / 72,
  );
  const row = h("div", "measure-row");
  row.append(h("label", "", t("measure.realLength")), value, unit);
  const actions = h("div", "measure-actions");
  actions.append(h("span", "spacer"), button(t("measure.apply"), "primary", apply));
  showPopover([h("b", "", t("measure.calibrateTitle", { paper: `${paper} mm` })), row, actions], apply);
}

export function initMeasureTool(v: Viewer): void {
  viewer = v;
  for (const b of document.querySelectorAll<HTMLButtonElement>("#measures [data-measure]")) {
    b.addEventListener("click", () => setMeasureType(b.dataset.measure as MeasureType));
  }
  document.getElementById("measure-scale")?.addEventListener("click", openScale);
  document.getElementById("measure-undo")?.addEventListener("click", undoMeasure);
  document.addEventListener("pointerdown", (e) => {
    if (popover && !(e.target instanceof Node && popover.contains(e.target))) {
      const onButton = e.target instanceof Element && e.target.closest("#measure-scale");
      if (!onButton) closePopover();
    }
  });
  let lastDoc: number | null = null;
  subscribe((s) => {
    if (s.activeId === lastDoc) return;
    lastDoc = s.activeId;
    clearMeasures();
    syncScaleButton();
  });
  syncScaleButton();
  syncHistory();
}
