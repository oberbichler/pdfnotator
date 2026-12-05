/** Lightweight context menu (ported from drawionotator): keyboard-accessible, viewport-clamped. */
import { h } from "./dom";

export type MenuItem =
  | { label: string; shortcut?: string; action: () => void; disabled?: boolean; danger?: boolean }
  | "-";

let open: HTMLElement | null = null;
let prevFocus: HTMLElement | null = null;

export const isMenuOpen = (): boolean => open !== null;

export function closeMenu(): void {
  if (!open) return;
  open.remove();
  open = null;
  if (prevFocus?.isConnected) prevFocus.focus({ preventScroll: true });
  prevFocus = null;
}

export function showMenu(x: number, y: number, items: MenuItem[]): void {
  closeMenu();
  prevFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const menu = h("div", "floating ctx-menu");
  menu.setAttribute("role", "menu");
  // drop leading/trailing/double separators
  const clean = items.filter(
    (it, i, all) => it !== "-" || (i > 0 && i < all.length - 1 && all[i - 1] !== "-"),
  );
  const buttons: HTMLButtonElement[] = [];
  for (const item of clean) {
    if (item === "-") {
      menu.append(h("div", "ctx-sep"));
      continue;
    }
    const b = h("button", `ctx-item${item.danger ? " danger" : ""}`);
    b.type = "button";
    b.setAttribute("role", "menuitem");
    b.disabled = !!item.disabled;
    b.append(h("span", "", item.label));
    if (item.shortcut) b.append(h("kbd", "", item.shortcut));
    b.addEventListener("click", () => {
      closeMenu();
      item.action();
    });
    menu.append(b);
    if (!item.disabled) buttons.push(b);
  }
  document.body.append(menu);
  const r = menu.getBoundingClientRect();
  menu.style.left = `${Math.max(8, Math.min(x, window.innerWidth - r.width - 8))}px`;
  menu.style.top = `${Math.max(8, Math.min(y, window.innerHeight - r.height - 8))}px`;
  open = menu;
  buttons[0]?.focus({ preventScroll: true });
}

if (typeof document !== "undefined" && typeof window !== "undefined") {
  document.addEventListener(
    "pointerdown",
    (e) => {
      if (open && !open.contains(e.target as Node)) closeMenu();
    },
    true,
  );
  document.addEventListener("keydown", (e) => {
    if (!open) return;
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeMenu();
      return;
    }
    if (e.key === "ArrowDown" || e.key === "ArrowUp" || e.key === "Home" || e.key === "End") {
      const items = [...open.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
      if (!items.length) return;
      e.preventDefault();
      e.stopPropagation();
      const cur = items.indexOf(document.activeElement as HTMLButtonElement);
      const next =
        e.key === "Home"
          ? 0
          : e.key === "End"
            ? items.length - 1
            : (cur + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
      items[next]?.focus();
    }
  });
  window.addEventListener("blur", closeMenu);
}
