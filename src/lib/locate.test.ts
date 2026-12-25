import { describe, expect, it } from "vitest";
import { locateFor, locateShapes, revisionsOf } from "./locate";

describe("locate requests", () => {
  it("skips the lookup when the version is unknown", () => {
    expect(locateFor(0, 0.7, { kind: "area", rect: [0, 0, 1, 1] })).toEqual([]);
    expect(locateFor(4, 0.7, { kind: "area", rect: [0, 0, 1, 1] })).toEqual([
      { revision: 4, aspect: 0.7, query: { kind: "area", rect: [0, 0, 1, 1] } },
    ]);
  });

  it("looks up each shape on the version it was drawn on", () => {
    const reqs = locateShapes(
      [
        {
          type: "arrow",
          points: [
            [0.1, 0.1],
            [0.5, 0.4],
          ],
          revision: 3,
        },
        {
          type: "text",
          points: [
            [0.2, 0.2],
            [0.3, 0.25],
          ],
          label: "x",
          revision: 3,
        },
        {
          type: "rect",
          points: [
            [0.2, 0.3],
            [0.4, 0.5],
          ],
          revision: 4,
        },
        {
          type: "pen",
          points: [
            [0.1, 0.1],
            [0.2, 0.2],
          ],
        },
      ],
      0.5,
    );
    expect(reqs.map((r) => [r.shape, r.revision, r.query.kind])).toEqual([
      [0, 3, "point"],
      [2, 4, "area"],
    ]);
    expect(reqs[0]?.query).toEqual({ kind: "point", at: [0.5, 0.4] });
    const fallback = reqs[0]?.fallback;
    expect(fallback?.kind).toBe("area");
    if (fallback?.kind === "area") {
      // square on paper: the height fraction is the width fraction times the aspect
      expect(fallback.rect[3]).toBeCloseTo(fallback.rect[2] * 0.5);
    }
    expect(reqs[1]?.query).toMatchObject({ kind: "area", largest: true });
    expect(revisionsOf(reqs)).toEqual([3, 4]);
  });
});
