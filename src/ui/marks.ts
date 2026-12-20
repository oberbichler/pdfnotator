/**
 * Comment marks drawn on top of the PDF pages. Resolved comments are hidden
 * unless selected in the sidebar. Clicking a pin focuses the comment in the sidebar.
 */
import { displayNumber } from "../lib/comments";
import type { NRect } from "../lib/geometry";
import { measureBounds, PAPER_SCALE } from "../lib/measure";
import { shapeBounds } from "../lib/sketch";
import { activeDoc, type State, selectComment, subscribe } from "../store";
import type { Viewer } from "../viewer";
import { h } from "./dom";
import { measureLayer } from "./measure-tool";
import { toggleSidebar } from "./sidebar";
import { sketchSvg } from "./sketch-tool";
import { scrollCardIntoView } from "./thread";

let lastSig = "";
const flashTimers = new Map<string, number>();

export function placeRect(el: HTMLElement, r: NRect): void {
  el.style.left = `${r[0] * 100}%`;
  el.style.top = `${r[1] * 100}%`;
  el.style.width = `${r[2] * 100}%`;
  el.style.height = `${r[3] * 100}%`;
}

function makePin(id: string): HTMLButtonElement {
  const pin = h("button", "pin", displayNumber(id));
  pin.type = "button";
  pin.addEventListener("pointerdown", (e) => e.stopPropagation());
  pin.addEventListener("mousedown", (e) => e.stopPropagation());
  pin.addEventListener("click", (e) => {
    e.stopPropagation();
    selectComment(id);
    toggleSidebar(true);
    requestAnimationFrame(() => scrollCardIntoView(id));
    flashMarks(id);
  });
  return pin;
}

function marksSignature(viewer: Viewer, s: State): string {
  const doc = activeDoc(s);
  if (!doc) return `none|${viewer.version}`;
  const visible = doc.comments
    .filter((c) => c.status !== "resolved" || c.id === doc.selectedId)
    .map((c) => `${c.id}:${c.status}:${c.page}:${c.sketch?.length ?? 0}:${c.measures?.length ?? 0}`)
    .join(",");
  return `${doc.id}|${viewer.version}|${viewer.pages.length}|${doc.selectedId ?? ""}|${visible}`;
}

export function renderMarks(viewer: Viewer, s: State, force = false): void {
  const sig = marksSignature(viewer, s);
  if (!force && sig === lastSig) return;
  lastSig = sig;
  for (const pv of viewer.pages) {
    for (const m of pv.overlay.querySelectorAll(".mark")) m.remove();
  }
  const doc = activeDoc(s);
  for (const c of doc?.comments ?? []) {
    if (c.status === "resolved" && c.id !== doc?.selectedId) continue;
    const pv = viewer.pages[c.page - 1];
    if (!pv) continue;
    if (c.measures && c.rect) {
      const layer = measureLayer(
        c.measures,
        { w: pv.w, h: pv.h },
        c.measureScale ?? PAPER_SCALE,
        `mark measure-strokes ${c.status}`,
      );
      layer.classList.toggle("selected", c.id === doc?.selectedId);
      layer.dataset.id = c.id;
      const [px, py] = measureBounds(c.measures);
      const box = h("div", `mark sketch ${c.status}`);
      box.dataset.id = c.id;
      placeRect(box, [px, py, 0, 0]);
      box.append(makePin(c.id));
      pv.overlay.append(layer, box);
      continue;
    }
    if (c.sketch && c.rect) {
      // the strokes themselves, plus an invisible box carrying the pin
      const strokes = sketchSvg(c.sketch, { w: pv.w, h: pv.h }, `mark sketch-strokes ${c.status}`);
      strokes.classList.toggle("selected", c.id === doc?.selectedId);
      strokes.dataset.id = c.id;
      // pin at the top-left corner of the first shape, like area marks
      const [px, py] = c.sketch[0] ? shapeBounds(c.sketch[0]) : c.rect;
      const box = h("div", `mark sketch ${c.status}`);
      box.dataset.id = c.id;
      placeRect(box, [px, py, 0, 0]);
      box.append(makePin(c.id));
      pv.overlay.append(strokes, box);
      continue;
    }
    const rects = c.kind === "area" && c.rect ? [c.rect] : (c.rects ?? []);
    rects.forEach((r, i) => {
      const mark = h("div", `mark ${c.kind} ${c.status}`);
      mark.classList.toggle("selected", c.id === doc?.selectedId);
      mark.dataset.id = c.id;
      placeRect(mark, r);
      if (i === 0) mark.append(makePin(c.id));
      pv.overlay.append(mark);
    });
  }
}

/** Highlight the marks of a comment (sidebar hover). */
export function focusMarks(id: string, on: boolean): void {
  for (const m of document.querySelectorAll(`.mark[data-id="${CSS.escape(id)}"]`)) {
    m.classList.toggle("focus", on);
  }
}

export function flashMarks(id: string): void {
  const prev = flashTimers.get(id);
  if (prev !== undefined) clearTimeout(prev);
  focusMarks(id, true);
  flashTimers.set(
    id,
    window.setTimeout(() => {
      flashTimers.delete(id);
      focusMarks(id, false);
    }, 900),
  );
}

export function initMarks(viewer: Viewer): void {
  subscribe((s) => renderMarks(viewer, s));
}
