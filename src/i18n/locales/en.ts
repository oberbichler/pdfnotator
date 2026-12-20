/**
 * English UI strings — the source of truth for all other locales.
 *
 * Conventions:
 * - `{name}` placeholders are replaced at runtime and must be kept verbatim.
 * - Plural messages are objects keyed by `Intl.PluralRules` categories
 *   (`zero`, `one`, `two`, `few`, `many`, `other`); `other` is required.
 * - Keyboard symbols (⌘, ↵, ⇧, ⇥, Esc) and product names stay untranslated.
 */
const en = {
  "app.name": "PDFnotator",

  "agent.none": "No agent",
  "agent.noneHint": "Tell your agent “open in pdfnotator” or paste the start prompt.",
  "agent.listening": "Agent listening",
  "agent.listeningAs": "{name} listening",
  "agent.listeningHint": "Comments reach the agent immediately.",
  "agent.working": "Agent working",
  "agent.workingHint": "New comments are collected and handed over with the next fetch.",
  "agent.serverError": "Server error",
  "agent.pending": { one: "{n} comment waiting to be fetched", other: "{n} comments waiting to be fetched" },
  "agent.name": "Agent",

  "connect.copyUrl": "Copy URL",
  "connect.copyPrompt": "Copy start prompt",
  "connect.copyPromptHint": "Paste into your agent chat",
  "connect.copyVscode": "Copy VS Code mcp.json",
  "connect.copyVscodeHint": "Connect Copilot once",
  "connect.copyClaude": "Copy Claude Code command",
  "connect.copyClaudeHint": "claude mcp add …",
  "connect.copyCopilotCli": "Copy Copilot CLI command",
  "connect.copyCopilotCliHint": "copilot mcp add …",
  "connect.copied": "Copied",
  "connect.promptCopied": "Prompt copied — paste it into your agent chat",
  "connect.copyFailed": "Copy failed: {error}",

  "language.title": "Language",
  "language.system": "System default",

  "empty.title": "Drop a document here",
  "empty.subtitle": ".typ or .pdf — or tell your agent “open in pdfnotator”",
  "empty.open": "Open file",
  "dialog.filter": "Typst / PDF",

  "tool.select": "Select",
  "tool.text": "Comment on text",
  "tool.area": "Mark area",
  "tool.draw": "Draw",
  "shape.pen": "Freehand",
  "shape.arrow": "Arrow",
  "shape.rect": "Rectangle",
  "shape.text": "Text",
  "tool.measure": "Measure",
  "measure.length": "Length",
  "measure.area": "Area",
  "measure.angle": "Angle",
  "measure.scale": "Scale",
  "measure.ratio": "Ratio",
  "measure.unit": "Unit",
  "measure.calibrate": "Calibrate",
  "measure.calibrateHint": "Draw a line along a distance you know",
  "measure.calibrateTitle": "Line of {paper} on paper",
  "measure.realLength": "Real length",
  "measure.apply": "Apply",
  "measure.reset": "Reset",
  "measure.finish": "Double-click or ↵ to finish · Esc cancel",
  "measure.hintAngle": "Click arm, vertex, arm · Esc cancel",
  "composer.measure": "Measurement · p. {page}",
  "hint.measure": "Measure lengths, areas and angles",
  "zoom.in": "Zoom in",
  "zoom.out": "Zoom out",
  "zoom.fit": "Fit width",
  "page.jump": "Go to page",

  "sidebar.title": "Feedback",
  "sidebar.toggle": "Toggle sidebar",
  "resize.handle": "Drag to resize · double-click to reset",
  "resolved.hide": "Hide resolved",
  "resolved.show": "Show resolved",
  "hint.select": "Select text without commenting",
  "hint.text": "Comment on text",
  "hint.area": "Mark an area",
  "hint.draw": "Draw on the page",
  "hint.delete": "Delete selection",
  "hint.body": "Every comment goes straight to the agent — the PDF updates by itself.",

  "drafts.count": { one: "{n} draft", other: "{n} drafts" },
  "drafts.sendAll": "Send all",
  "general.placeholder": "Message to the agent …",
  "live.label": "Instant",
  "live.on": "Instant send is on: every comment goes straight to the agent",
  "live.off": "Instant send is off: collect comments, then send them all with ⌘↵",
  send: "Send",

  "action.comment": "Comment",
  "action.replace": "Replace",
  "action.delete": "Delete",

  "composer.cancel": "Cancel",
  "composer.placeholder.comment": "What should change?",
  "composer.placeholder.replace": "New text …",
  "composer.placeholder.delete": "Reason (optional) …",
  "composer.verb.send": "send",
  "composer.verb.add": "add",
  "composer.verb.delete": "delete",
  "composer.mode": "mode",
  "composer.area": "Area · p. {page}",
  "composer.sketch": "Sketch · p. {page}",
  "sketch.hint": "Type to comment · ⌘Z undo · Esc discard",
  "tablet.connect": "Connect tablet",
  "tablet.connectHint": "Annotate with a pen in the tablet’s browser",
  "tablet.title": "Connect a tablet",
  "tablet.scan": "Scan the code with the tablet’s camera. Both devices must be on the same network.",
  "tablet.note":
    "The tablet shows the open tabs: draw with the pen, scroll with a finger. Stop sharing to lock it out again.",
  "tablet.stop": "Stop sharing",
  "tablet.done": "Done",
  "tablet.failed": "Could not connect a tablet: {error}",
  "tablet.stopped": "Tablet sharing stopped",
  "sketch.hintTouch": "Tap to comment",
  "sketch.undo": "Undo",
  "sketch.redo": "Redo",

  "comment.deleteText": "Delete this text.",
  "comment.deleteArea": "Delete this area.",
  "comment.replaceWith": "Replace with: «{text}»",

  "card.general": "General",
  "card.page": "p. {page}",
  "card.noComment": "no comment",
  "card.delete": "Delete",
  "card.resend": "Send again",
  "status.draft": "draft",
  "status.draftTitle": "Not sent yet",
  "status.sent": "sent",
  "status.sentTitle": "Waiting for the agent to fetch it",
  "status.delivered": "with agent",
  "status.deliveredTitle": "The agent received this comment",
  "status.resolved": "done",
  "status.resolvedTitle": "Marked as done by the agent",

  "tab.close": "Close tab",
  "tab.new": "Open document",
  "tab.closedByUser": "Document closed",
  "tab.copyPath": "Copy path",
  "tab.copyName": "Copy file name",
  "tab.copyPrompt": "Copy prompt for agent",
  "tab.revealMac": "Reveal in Finder",
  "tab.revealWin": "Show in File Explorer",
  "tab.revealLinux": "Open containing folder",
  "tab.openDefault": "Open in default app",
  "tab.closeOthers": "Close other tabs",
  "tab.closeRight": "Close tabs to the right",
  "tab.closeAll": "Close all tabs",

  "nav.toggle": "Pages & outline",
  "nav.pages": "Pages",
  "nav.outline": "Outline",
  "nav.noOutline": "This document has no outline",
  "nav.page": "Page {page}",
  "nav.comments": { one: "{n} open comment", other: "{n} open comments" },

  "search.open": "Find",
  "search.placeholder": "Find in document",
  "search.count": "{current} of {total}",
  "search.none": "No matches",
  "search.next": "Next match",
  "search.prev": "Previous match",
  "search.close": "Close search",

  "compile.title": "Typst error",
  "compile.hint": "showing the last good version",
  "compile.copy": "Copy error",
  "compile.collapse": "Collapse",
  "compile.expand": "Expand",
  "loading.opening": "Opening {file} …",
  "remote.disconnected": "Connection to computer lost — reconnecting …",
  "remote.reconnected": "Reconnected to computer",
  "drop.hint": "Drop .typ or .pdf to open",
  "live.typst": "Live — pdfnotator compiles {file} automatically",
  "live.pdf": "Live — reloads automatically when the file changes",

  "error.loadPdf": "Could not load the PDF: {error}",
  "error.screenshot": "Screenshot failed: {error}",
  "error.send": "Sending failed: {error}",
  "error.unsupportedDrop": "Only .typ and .pdf files are supported",
} as const;

/** A plural message keyed by `Intl.PluralRules` category. */
export type Plural = Partial<Record<Intl.LDMLPluralRule, string>> & { other: string };

/** Shape every locale must implement: same keys, strings or plurals. */
export type Messages = {
  [K in keyof typeof en]: (typeof en)[K] extends string ? string : Plural;
};

export type MessageKey = keyof Messages;

export default en satisfies Messages;
