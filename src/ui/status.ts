/** Agent status chip, connect menu and compile-error banner (for the active tab). */
import { onLocaleChange, t } from "../i18n";
import { activeDoc, type State, state, subscribe } from "../store";
import { copyText } from "./clipboard";
import { byId, h } from "./dom";
import { icon } from "./icons";
import { toast } from "./toast";

interface AgentState {
  cls: string;
  icon: string;
  label: string;
  hint: string;
}

/** "Agent listening", or with the agents' names when they told us. */
export function listeningLabel(agents: readonly string[] | undefined): string {
  return agents?.length ? t("agent.listeningAs", { name: agents.join(", ") }) : t("agent.listening");
}

/** Derive what the agent of the active tab is currently doing. */
export function agentState(s: State): AgentState {
  const doc = activeDoc(s);
  if (s.serverError)
    return { cls: "err", icon: "unplug", label: t("agent.serverError"), hint: s.serverError };
  if (doc && doc.listeners > 0) {
    return {
      cls: "on",
      icon: "listening",
      label: listeningLabel(doc.agents),
      hint: t("agent.listeningHint"),
    };
  }
  if (doc?.agentSeen)
    return { cls: "busy", icon: "spinner", label: t("agent.working"), hint: t("agent.workingHint") };
  return { cls: "", icon: "plug", label: t("agent.none"), hint: t("agent.noneHint") };
}

const mcpUrl = (s: State) => `http://127.0.0.1:${s.port}/mcp`;

/** Path of the app binary; set at startup (used for the stdio MCP config). */
let executable: string | null = null;
export const setExecutable = (path: string | null) => {
  executable = path;
};

/**
 * Text copied by the connect menu entries. The stdio variant is preferred:
 * the agent then starts the viewer on demand. Without a known executable
 * path the HTTP endpoint is used.
 */
export const SNIPPETS = {
  url: mcpUrl,
  // English on purpose: this is the trigger phrase the agent's tool description knows
  prompt: (s: State) => {
    const doc = activeDoc(s);
    return `open ${doc?.source ?? doc?.path ?? "the document"} in pdfnotator`;
  },
  vscode: (s: State) =>
    JSON.stringify(
      {
        servers: {
          pdfnotator: executable
            ? { type: "stdio", command: executable, args: ["--mcp"] }
            : { type: "http", url: mcpUrl(s) },
        },
      },
      null,
      2,
    ),
  copilotCli: (s: State) =>
    executable
      ? `copilot mcp add pdfnotator -- "${executable}" --mcp`
      : `copilot mcp add --transport http pdfnotator ${mcpUrl(s)}`,
  claude: (s: State) =>
    executable
      ? `claude mcp add --scope user pdfnotator -- "${executable}" --mcp`
      : `claude mcp add --transport http --scope user pdfnotator ${mcpUrl(s)}`,
} as const;

let lastIcon = "";
let errorCollapsed = false;
let lastErrorDoc: number | null = null;
let lastErrorText: string | null = null;

function syncCompileErrorToggle(): void {
  const banner = byId("compile-error");
  const btn = byId("ce-toggle");
  banner.classList.toggle("collapsed", errorCollapsed);
  btn.setAttribute("aria-expanded", String(!errorCollapsed));
  const label = t(errorCollapsed ? "compile.expand" : "compile.collapse");
  btn.title = label;
  btn.setAttribute("aria-label", label);
  btn.replaceChildren(icon(errorCollapsed ? "down" : "up", 14));
}

function render(s: State): void {
  const st = agentState(s);
  const chip = byId("agent-chip");
  chip.className = `chip ${st.cls}`;
  chip.title = st.hint;
  if (lastIcon !== st.icon) {
    lastIcon = st.icon;
    chip.querySelector(".chip-icon")?.replaceChildren(icon(st.icon, 14));
    byId("menu-status-icon").replaceChildren(icon(st.icon, 16));
  }
  const label = chip.querySelector(".chip-label");
  if (label) label.textContent = st.label;
  chip.querySelector(".chip-badge")?.remove();
  const doc = activeDoc(s);
  if (doc && doc.pending > 0 && doc.listeners === 0) {
    const badge = h("span", "chip-badge", String(doc.pending));
    badge.title = t("agent.pending", { n: doc.pending });
    chip.append(badge);
  }

  const head = byId("connect-menu").querySelector(".menu-head");
  if (head) head.className = `menu-head ${st.cls}`;
  byId("menu-status-title").textContent = st.label;
  byId("menu-status-sub").textContent = st.hint;
  byId("mcp-url").textContent = mcpUrl(s);

  const error = doc?.compileError ?? null;
  const docId = doc?.id ?? null;
  if (docId !== lastErrorDoc || (error && error !== lastErrorText)) {
    errorCollapsed = false;
  }
  lastErrorDoc = docId;
  lastErrorText = error;
  byId("compile-error").classList.toggle("hidden", !error);
  byId("compile-error-text").textContent = error ?? "";
  syncCompileErrorToggle();
}

function initCompileErrorBanner(): void {
  byId("ce-toggle").addEventListener("click", () => {
    errorCollapsed = !errorCollapsed;
    syncCompileErrorToggle();
  });
  byId("ce-copy").addEventListener("click", async () => {
    const text = byId("compile-error-text").textContent ?? "";
    if (!text) return;
    try {
      await copyText(text);
      toast(t("connect.copied"), "ok");
    } catch (error) {
      toast(t("connect.copyFailed", { error: String(error) }), "error");
    }
  });
}

function initConnectMenu(): void {
  const chip = byId("agent-chip");
  const menu = byId("connect-menu");
  const close = (restoreFocus = false) => {
    if (menu.classList.contains("hidden")) return;
    menu.classList.add("hidden");
    chip.setAttribute("aria-expanded", "false");
    if (restoreFocus) chip.focus({ preventScroll: true });
  };
  chip.addEventListener("click", (e) => {
    e.stopPropagation();
    if (!menu.classList.contains("hidden")) return close(true);
    menu.classList.remove("hidden");
    chip.setAttribute("aria-expanded", "true");
    const r = chip.getBoundingClientRect();
    menu.style.top = `${r.bottom + 6}px`;
    menu.style.left = `${Math.max(8, Math.min(r.right - menu.offsetWidth, window.innerWidth - menu.offsetWidth - 8))}px`;
    menu.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus({ preventScroll: true });
  });
  document.addEventListener("mousedown", (e) => {
    if (!menu.contains(e.target as Node) && !chip.contains(e.target as Node)) close();
  });
  document.addEventListener("keydown", (e) => {
    if (menu.classList.contains("hidden")) return;
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close(true);
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      const items = [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
      if (!items.length) return;
      e.preventDefault();
      const cur = items.indexOf(document.activeElement as HTMLButtonElement);
      const next = (cur + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
      items[next]?.focus();
    }
  });

  for (const b of menu.querySelectorAll<HTMLButtonElement>("[data-copy]")) {
    b.addEventListener("click", async () => {
      const key = b.dataset.copy as keyof typeof SNIPPETS;
      try {
        await copyText(SNIPPETS[key](state));
        toast(t(key === "prompt" ? "connect.promptCopied" : "connect.copied"), "ok");
      } catch (error) {
        toast(t("connect.copyFailed", { error: String(error) }), "error");
      }
      close();
    });
  }
}

export function initStatus(): void {
  initConnectMenu();
  initCompileErrorBanner();
  subscribe(render);
  onLocaleChange(() => render(state));
  render(state);
}
