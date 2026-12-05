/**
 * Text search that ignores case, diacritics and whitespace differences
 * ("Resume" finds "Résumé", "foo  bar" finds "foo\nbar") while reporting
 * matches as offsets into the original text.
 */

/** A match as `[start, end)` offsets into the original text. */
export type Match = readonly [start: number, end: number];

export interface Folded {
  text: string;
  /** For every character of `text`, its index in the original string. */
  map: number[];
}

const MARKS = /\p{M}/gu;

/** Fold text for matching and keep a map back to the original offsets. */
export function fold(original: string): Folded {
  const chars: string[] = [];
  const map: number[] = [];
  let lastWasSpace = true; // trims leading whitespace
  for (let i = 0; i < original.length; i++) {
    const code = original.charCodeAt(i);
    if (code === 32 || (code >= 9 && code <= 13)) {
      if (!lastWasSpace) {
        chars.push(" ");
        map.push(i);
        lastWasSpace = true;
      }
      continue;
    }
    if (code < 128) {
      lastWasSpace = false;
      chars.push(code >= 65 && code <= 90 ? String.fromCharCode(code + 32) : (original[i] ?? ""));
      map.push(i);
      continue;
    }
    const ch = original[i] ?? "";
    if (/\s/.test(ch)) {
      if (!lastWasSpace) {
        chars.push(" ");
        map.push(i);
        lastWasSpace = true;
      }
      continue;
    }
    lastWasSpace = false;
    for (const f of ch.normalize("NFD").replace(MARKS, "").toLocaleLowerCase()) {
      chars.push(f);
      map.push(i);
    }
  }
  return { text: chars.join(""), map };
}

/** Normalise a query like the searched text (and trim it). */
export const foldQuery = (query: string): string => fold(query).text.trimEnd();

/** Find all non-overlapping matches of a pre-folded query `q` in a pre-folded haystack. */
export function findInFolded(folded: Folded, original: string, q: string): Match[] {
  if (!q) return [];
  const { text: hay, map } = folded;
  const out: Match[] = [];
  let from = 0;
  for (;;) {
    const at = hay.indexOf(q, from);
    if (at < 0) break;
    const start = map[at] ?? 0;
    let end = (map[at + q.length - 1] ?? start) + 1;
    // include combining marks that belong to the last matched letter
    while (end < original.length && /\p{M}/u.test(original[end] ?? "")) end++;
    out.push([start, end]);
    from = at + q.length;
  }
  return out;
}

/** All non-overlapping matches of `query` in `text`. */
export function findAll(text: string, query: string): Match[] {
  const q = foldQuery(query);
  if (!q) return [];
  return findInFolded(fold(text), text, q);
}

/** A match located in a multi-page document. */
export interface PageMatch {
  page: number;
  /** Index of the match among the matches on its page. */
  index: number;
  match: Match;
}

/** Search pre-folded pages; results are ordered by page, then position. */
export function searchFoldedPages(
  originals: readonly string[],
  folded: readonly Folded[],
  query: string,
): PageMatch[] {
  const q = foldQuery(query);
  if (!q) return [];
  const out: PageMatch[] = [];
  for (let page = 0; page < folded.length; page++) {
    const f = folded[page];
    const orig = originals[page] ?? "";
    if (!f) continue;
    const matches = findInFolded(f, orig, q);
    for (let index = 0; index < matches.length; index++) {
      const match = matches[index];
      if (match) out.push({ page, index, match });
    }
  }
  return out;
}

/** Search every page; results are ordered by page, then position. */
export function searchPages(pages: readonly string[], query: string): PageMatch[] {
  const q = foldQuery(query);
  if (!q) return [];
  return pages.flatMap((text, page) =>
    findInFolded(fold(text), text, q).map((match, index) => ({ page, index, match })),
  );
}

/**
 * Text around `[offset, offset + length)`, about `radius` characters on each
 * side, cut at word boundaries and with whitespace collapsed. Marked with "…"
 * where it was cut.
 */
export function contextAround(text: string, offset: number, length: number, radius = 240): string {
  let start = Math.max(0, offset - radius);
  let end = Math.min(text.length, offset + length + radius);
  if (start > 0) start = text.indexOf(" ", start) + 1 || start;
  if (end < text.length)
    end = text.lastIndexOf(" ", end) > offset + length ? text.lastIndexOf(" ", end) : end;
  const body = text.slice(start, end).replace(/\s+/g, " ").trim();
  return `${start > 0 ? "…" : ""}${body}${end < text.length ? "…" : ""}`;
}
