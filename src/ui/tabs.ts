/** Document tabs in the title bar. Each tab shows its agent's state and supports a context menu. */
import { closeDocument } from "../actions";
import { backend, isDesktop } from "../backend";
import { onLocaleChange, t } from "../i18n";
import { activate, type DocState, type State, state, subscribe } from "../store";
import { copyText } from "./clipboard";
import { byId, h, isMac, shortcut } from "./dom";
import { icon } from "./icons";
import { type MenuItem, showMenu } from "./menu";
import { listeningLabel } from "./status";
import { toast } from "./toast";

let root: HTMLElement;
let lastSig = "";

export const docDisplayPath = (doc: DocState): string => doc.source ?? doc.path ?? "";
const fileName = (doc: DocState) => docDisplayPath(doc).split(/[\\/]/).pop() || t("app.name");

/** Agent activity of a tab: listening, working or none. */
export function tabActivity(doc: DocState): "on" | "busy" | "" {
  if (doc.listeners > 0) return "on";
  return doc.agentSeen ? "busy" : "";
}

function revealLabel(): string {
  if (isMac) return t("tab.revealMac");
  if (typeof navigator !== "undefined" && /Win/i.test(navigator.platform)) return t("tab.revealWin");
  return t("tab.revealLinux");
}

/** Copy the active (or specified) document's path to clipboard. */
export async function copyDocumentPath(doc?: DocState): Promise<void> {
  const target = doc ?? state.docs.find((d) => d.id === state.activeId);
  const path = target ? docDisplayPath(target) : "";
  if (!path) return;
  try {
    await copyText(path);
    toast(t("connect.copied"), "ok");
  } catch (error) {
    toast(t("connect.copyFailed", { error: String(error) }), "error");
  }
}

function openTabMenu(doc: DocState, x: number, y: number): void {
  const path = docDisplayPath(doc);
  const name = fileName(doc);
  const idx = state.docs.findIndex((d) => d.id === doc.id);
  const others = state.docs.filter((d) => d.id !== doc.id);
  const right = idx >= 0 ? state.docs.slice(idx + 1) : [];

  const copy =
    (text: string, prompt = false) =>
    () => {
      void copyText(text)
        .then(() => toast(t(prompt ? "connect.promptCopied" : "connect.copied"), "ok"))
        .catch((error) => toast(t("connect.copyFailed", { error: String(error) }), "error"));
    };
  const reveal = (how: "folder" | "app") => () => {
    void backend.revealDocument(doc.id, how).catch((error) => toast(String(error), "error"));
  };
  const closeMany = (docs: readonly DocState[]) => () => {
    for (const d of docs) void closeDocument(d.id);
  };

  const items: MenuItem[] = [
    { label: t("tab.copyPath"), shortcut: shortcut("Mod+Alt+C"), action: copy(path), disabled: !path },
    { label: t("tab.copyName"), action: copy(name), disabled: !name },
    {
      label: t("tab.copyPrompt"),
      action: copy(`open ${path || "the document"} in pdfnotator`, true),
      disabled: !path,
    },
  ];
  if (isDesktop) {
    items.push(
      "-",
      { label: revealLabel(), action: reveal("folder"), disabled: !path },
      { label: t("tab.openDefault"), action: reveal("app"), disabled: !path },
    );
  }
  items.push(
    "-",
    { label: t("tab.close"), shortcut: shortcut("Mod+W"), action: () => void closeDocument(doc.id) },
    { label: t("tab.closeOthers"), action: closeMany(others), disabled: !others.length },
    { label: t("tab.closeRight"), action: closeMany(right), disabled: !right.length },
    { label: t("tab.closeAll"), action: closeMany([...state.docs]), danger: true },
  );
  showMenu(x, y, items);
}

function tab(doc: DocState, active: boolean): HTMLElement {
  const el = h("div", `tab${active ? " active" : ""}`);
  el.setAttribute("role", "tab");
  el.setAttribute("aria-selected", String(active));
  el.tabIndex = active ? 0 : -1;
  el.dataset.doc = String(doc.id);
  const live = doc.source ? t("live.typst", { file: fileName(doc) }) : t("live.pdf");
  el.title = `${docDisplayPath(doc)}\n${live}`;

  const activity = tabActivity(doc);
  const dot = h("span", `tab-dot ${activity}`);
  dot.title = activity === "on" ? listeningLabel(doc.agents) : activity === "busy" ? t("agent.working") : "";
  const name = h("span", "tab-name", fileName(doc));
  el.append(dot, name);
  if (doc.compileError) el.append(icon("alert", 12, "tab-error"));
  if (doc.pending > 0 && doc.listeners === 0) {
    const badge = h("span", "tab-badge", String(doc.pending));
    badge.title = t("agent.pending", { n: doc.pending });
    el.append(badge);
  }
  const close = h("button", "tab-close");
  close.title = t("tab.close");
  close.setAttribute("aria-label", t("tab.close"));
  close.append(icon("x", 12));
  close.addEventListener("click", (e) => {
    e.stopPropagation();
    void closeDocument(doc.id);
  });
  el.append(close);

  el.addEventListener("click", () => activate(doc.id));
  el.addEventListener("auxclick", (e) => {
    if (e.button === 1) void closeDocument(doc.id); // middle click
  });
  el.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    e.stopPropagation();
    openTabMenu(doc, e.clientX, e.clientY);
  });
  el.addEventListener("keydown", (e) => {
    if (e.key === "ArrowRight") {
      e.preventDefault();
      cycleTab(1);
    } else if (e.key === "ArrowLeft") {
      e.preventDefault();
      cycleTab(-1);
    } else if (e.key === "Home") {
      e.preventDefault();
      selectTab(0);
    } else if (e.key === "End") {
      e.preventDefault();
      selectTab(-1);
    } else if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      activate(doc.id);
    }
  });
  return el;
}

function tabsSignature(s: State): string {
  return `${s.activeId ?? ""}|${s.docs
    .map(
      (d) =>
        `${d.id}:${d.source ?? ""}:${d.path ?? ""}:${d.listeners}:${d.agentSeen ? 1 : 0}:${d.pending}:${d.compileError ? 1 : 0}:${d.agents.join(",")}`,
    )
    .join(";")}`;
}

function render(s: State, force = false): void {
  const sig = tabsSignature(s);
  if (!force && sig === lastSig) return;
  lastSig = sig;
  root.replaceChildren(...s.docs.map((d) => tab(d, d.id === s.activeId)));
  root.classList.toggle("empty", s.docs.length === 0);
  root.querySelector(".tab.active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
}

/** Briefly highlight the active tab after its PDF was reloaded. */
export function pulseActiveTab(): void {
  const el = root.querySelector(".tab.active .tab-name");
  if (!el) return;
  el.classList.remove("reloaded");
  void (el as HTMLElement).offsetWidth; // restart the animation
  el.classList.add("reloaded");
}

/** Select the tab `offset` positions away from the active one (wraps around). */
export function cycleTab(offset: number): void {
  const n = state.docs.length;
  if (!n) return;
  const i = state.docs.findIndex((d) => d.id === state.activeId);
  activate(state.docs[(((i + offset) % n) + n) % n]?.id ?? null);
}

export function selectTab(index: number): void {
  const doc = index < 0 ? state.docs.at(-1) : state.docs[index];
  if (doc) activate(doc.id);
}

export function initTabs(openFile: () => void): void {
  root = byId("tabs");
  root.setAttribute("role", "tablist");
  byId("btn-new-tab").addEventListener("click", openFile);
  subscribe((s) => render(s));
  onLocaleChange(() => render(state, true));
  render(state, true);
}
