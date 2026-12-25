/**
 * What the viewer asks the backend to look up in the Typst source for a
 * comment. Every mark carries the document version it was made on, so the
 * lookup uses exactly the PDF the user saw – never a newer one.
 */
import type { NRect } from "./geometry";
import { type Point, type Shape, shapeBounds } from "./sketch";

export type LocateQuery =
  | { kind: "text"; rects: NRect[] }
  | { kind: "area"; rect: NRect; largest?: boolean }
  | { kind: "point"; at: Point };

/** Wire format (`LocateRequest` in Rust). */
export interface LocateRequest {
  revision: number;
  /** Width / height of the page as shown. */
  aspect: number | null;
  /** Index into the comment's shapes; absent = the comment itself. */
  shape?: number;
  query: LocateQuery;
  /** Tried when `query` finds nothing. */
  fallback?: LocateQuery;
}

/** Slack around an arrow tip, as a fraction of the page width (≈ 14 pt on A4). */
const TIP_REACH = 0.025;

/** One lookup for the comment itself (skipped without a known version). */
export function locateFor(revision: number, aspect: number, query: LocateQuery): LocateRequest[] {
  return revision ? [{ revision, aspect, query }] : [];
}

/**
 * Lookups for the shapes of a sketch, one per shape that points at
 * something: an arrow at its tip, a rectangle or stroke at what it covers.
 * Typed notes stand next to things and are not looked up.
 */
export function locateShapes(shapes: readonly Shape[], aspect: number): LocateRequest[] {
  const out: LocateRequest[] = [];
  shapes.forEach((shape, index) => {
    const revision = shape.revision ?? 0;
    if (!revision || shape.type === "text") return;
    if (shape.type === "arrow") {
      const tip = shape.points.at(-1) as Point;
      const rx = TIP_REACH;
      const ry = TIP_REACH * aspect;
      out.push({
        revision,
        aspect,
        shape: index,
        query: { kind: "point", at: tip },
        fallback: { kind: "area", rect: [tip[0] - rx, tip[1] - ry, 2 * rx, 2 * ry], largest: true },
      });
      return;
    }
    out.push({
      revision,
      aspect,
      shape: index,
      query: { kind: "area", rect: shapeBounds(shape), largest: true },
    });
  });
  return out;
}

/** Versions a set of comments still needs for their lookups. */
export function revisionsOf(requests: readonly LocateRequest[] | undefined): number[] {
  return (requests ?? []).map((r) => r.revision);
}
