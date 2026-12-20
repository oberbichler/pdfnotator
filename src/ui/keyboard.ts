/** Global keyboard shortcuts. */
import { closeDocument, sendDrafts } from "../actions";
import { activeDoc, selectComment, state } from "../store";
import type { Viewer } from "../viewer";
import { closeComposer, isComposerOpen } from "./composer";
import { setTool, zoomIn, zoomOut } from "./dock";
import { isEditing } from "./dom";
import {
  cancelCalibration,
  cancelMeasure,
  canUndoMeasure,
  clearMeasures,
  commentMeasures,
  cycleMeasureType,
  finishMeasure,
  hasMeasures,
  isCalibrating,
  isMeasuring,
  isPopoverOpen,
  undoMeasure,
} from "./measure-tool";
import { isMenuOpen } from "./menu";
import { toggleNavigator } from "./navigator";
import { closeSearch, isSearchOpen, openSearch, step } from "./search";
import { pdfSelection, selectionAction } from "./selection";
import { focusMessageBox, toggleSidebar } from "./sidebar";
import {
  canRedo,
  canUndo,
  clearSketch,
  commentSketch,
  cycleShape,
  hasSketch,
  redoShape,
  undoShape,
} from "./sketch-tool";
import { copyDocumentPath, cycleTab, selectTab } from "./tabs";

/** Shortcuts with ⌘ (macOS) / Ctrl, matched on `KeyboardEvent.code` where layouts differ. */
function modifierShortcut(e: KeyboardEvent, viewer: Viewer, openFile: () => void): (() => void) | undefined {
  if (e.altKey) {
    if (e.code === "KeyS") return () => toggleNavigator();
    if (e.code === "KeyC") return () => void copyDocumentPath();
    return undefined;
  }
  if (/^Digit[1-9]$/.test(e.code)) {
    const n = Number(e.code.slice(5));
    return () => selectTab(n === 9 ? -1 : n - 1); // ⌘9 = last tab, like browsers
  }
  switch (e.key.toLowerCase()) {
    case "o":
      return openFile;
    case "f":
      return openSearch;
    case "g":
      return () => step(e.shiftKey ? -1 : 1);
    case "w":
      return () => {
        const doc = activeDoc();
        if (doc) void closeDocument(doc.id);
      };
    case "=":
    case "+":
      return () => zoomIn(viewer);
    case "-":
      return () => zoomOut(viewer);
    case "0":
      return () => viewer.fit();
    case "\\":
      return () => toggleSidebar();
    case "enter":
      return () => void sendDrafts();
    case "z":
      if (isEditing(e.target)) return undefined;
      if (state.tool === "measure") return !e.shiftKey && canUndoMeasure() ? undoMeasure : undefined;
      if (e.shiftKey) return canRedo() ? redoShape : undefined;
      return canUndo() ? undoShape : undefined;
    default:
      return undefined;
  }
}

/**
 * Keys of the draw tool: ⇥ switches the shape; with a sketch on the page,
 * typing opens the comment box (the keystroke becomes its first character)
 * and Esc discards the sketch. Returns true if the key was handled.
 */
function drawKey(e: KeyboardEvent): boolean {
  if (e.key === "Tab") {
    cycleShape(e.shiftKey ? -1 : 1);
    return true;
  }
  if (isComposerOpen() || !hasSketch()) return false;
  if (e.key === "Escape") {
    clearSketch();
    return true;
  }
  if (e.key === "Enter") return commentSketch();
  if (e.key.length === 1 && e.key !== " ") return commentSketch(e.key);
  return false;
}

/**
 * Keys of the measure tool: ⇥ switches length / area / angle, ↵ finishes,
 * Esc cancels the measurement being drawn (then discards all), ⌫ takes back
 * a point; with measurements on the page, typing opens the comment box.
 */
function measureKey(e: KeyboardEvent): boolean {
  if (isPopoverOpen()) return false;
  if (e.key === "Tab") {
    cycleMeasureType(e.shiftKey ? -1 : 1);
    return true;
  }
  if (isComposerOpen()) return false;
  if (e.key === "Escape") {
    if (isCalibrating()) cancelCalibration();
    else if (isMeasuring()) cancelMeasure();
    else if (hasMeasures()) clearMeasures();
    else return false;
    return true;
  }
  if (e.key === "Backspace" || e.key === "Delete") {
    if (!canUndoMeasure()) return false;
    undoMeasure();
    return true;
  }
  if (e.key === "Enter") {
    // while calibrating, ↵ only finishes the line – never comments
    if (isCalibrating()) {
      if (isMeasuring()) finishMeasure();
      return true;
    }
    if (isMeasuring()) {
      finishMeasure();
      return true;
    }
    return commentMeasures();
  }
  if (e.key.length !== 1 || e.key === " " || isCalibrating()) return false;
  // typing finishes the measurement being drawn and comments on all of them
  if (isMeasuring()) finishMeasure();
  return hasMeasures() && commentMeasures(e.key);
}

export function initKeyboard(viewer: Viewer, openFile: () => void): void {
  document.addEventListener("keydown", (e) => {
    // WebKit interprets Backspace inside <select> as browser Back navigation
    if (e.key === "Backspace" && e.target instanceof HTMLSelectElement) {
      e.preventDefault();
      return;
    }
    // Ctrl+Tab / Ctrl+Shift+Tab switch tabs on every platform
    if (e.ctrlKey && e.key === "Tab") {
      e.preventDefault();
      cycleTab(e.shiftKey ? -1 : 1);
      return;
    }
    if (e.metaKey || e.ctrlKey) {
      const handler = modifierShortcut(e, viewer, openFile);
      if (handler) {
        e.preventDefault();
        handler();
      }
      return;
    }
    if (isEditing(e.target) || e.altKey || isMenuOpen()) return;

    const key = e.key.toLowerCase();
    if (state.tool === "draw" && drawKey(e)) {
      e.preventDefault();
      return;
    }
    if (state.tool === "measure" && measureKey(e)) {
      e.preventDefault();
      return;
    }
    const selection = pdfSelection();
    if (key === "escape") {
      if (isComposerOpen()) closeComposer();
      else if (isSearchOpen()) closeSearch();
      else if (selection) selection.removeAllRanges();
      else if (activeDoc()?.selectedId) selectComment(null);
      else if (state.tool !== "text") setTool("text");
      return;
    }
    if (selection && state.tool === "text") {
      const action = {
        c: "comment",
        e: "replace",
        d: "delete",
        backspace: "delete",
        delete: "delete",
      } as const;
      const act = action[key as keyof typeof action];
      if (act) {
        e.preventDefault();
        selectionAction(act);
        return;
      }
    }
    switch (key) {
      case "r":
        setTool(state.tool === "area" ? "text" : "area");
        break;
      case "d":
        setTool(state.tool === "draw" ? "text" : "draw");
        break;
      case "l":
        setTool(state.tool === "measure" ? "text" : "measure");
        break;
      case "t":
        setTool("text");
        break;
      case "v":
        setTool(state.tool === "select" ? "text" : "select");
        break;
      case "/":
      case "m":
        e.preventDefault();
        focusMessageBox();
        break;
    }
  });
}
