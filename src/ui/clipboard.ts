/** Native Tauri clipboard on desktop (no WebKit permission quirks), browser API on tablets. */
import { writeText as writeNativeText } from "@tauri-apps/plugin-clipboard-manager";
import { isDesktop } from "../backend";

export async function copyText(text: string): Promise<void> {
  if (isDesktop) {
    await writeNativeText(text);
    return;
  }
  await navigator.clipboard.writeText(text);
}
