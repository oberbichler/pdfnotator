import { describe, expect, it } from "vitest";
import {
  angleDeg,
  calibrate,
  describeMeasures,
  formatMeasure,
  formatNumber,
  isComplete,
  PAPER_SCALE,
  parseRatio,
  parseScale,
  pathLengthPt,
  polygonAreaPt2,
  realArea,
  realLength,
  type Scale,
  scaleLabel,
  snapPoint,
} from "./measure";

// A4 in points; 72 pt = 25.4 mm
const A4 = { w: 595.28, h: 841.89 };
const square = { w: 720, h: 720 }; // 10 in × 10 in

describe("geometry", () => {
  it("measures polylines in points, also on non-square pages", () => {
    expect(
      pathLengthPt(
        [
          [0, 0],
          [0.5, 0],
        ],
        square,
      ),
    ).toBeCloseTo(360);
    expect(
      pathLengthPt(
        [
          [0, 0],
          [0.1, 0],
          [0.1, 0.1],
        ],
        square,
      ),
    ).toBeCloseTo(144);
    expect(
      pathLengthPt(
        [
          [0, 0],
          [0, 0.5],
        ],
        A4,
      ),
    ).toBeCloseTo(A4.h / 2);
  });

  it("measures polygon areas with the shoelace formula", () => {
    expect(
      polygonAreaPt2(
        [
          [0, 0],
          [0.1, 0],
          [0.1, 0.1],
          [0, 0.1],
        ],
        square,
      ),
    ).toBeCloseTo(72 * 72);
    // winding order does not matter
    expect(
      polygonAreaPt2(
        [
          [0, 0],
          [0, 0.1],
          [0.1, 0],
        ],
        square,
      ),
    ).toBeCloseTo((72 * 72) / 2);
  });

  it("measures angles in page space", () => {
    expect(angleDeg([0.5, 0], [0, 0], [0, 0.5], square)).toBeCloseTo(90);
    expect(angleDeg([0.5, 0], [0, 0], [0.5, 0.5], square)).toBeCloseTo(45);
    expect(angleDeg([0.5, 0.5], [0.4, 0.5], [0.3, 0.5], square)).toBeCloseTo(180);
    // a 45° line on a non-square page is not 45° in normalised coordinates
    const wide = { w: 200, h: 100 };
    expect(angleDeg([1, 0], [0, 0], [0.5, 1], wide)).toBeCloseTo(45);
  });

  it("snaps to 15° steps and keeps the length", () => {
    const p = snapPoint([0, 0], [0.5, 0.02], square);
    expect(p[1]).toBeCloseTo(0);
    expect(p[0]).toBeCloseTo(Math.hypot(0.5, 0.02));
    const q = snapPoint([0, 0], [0.3, 0.29], square);
    expect(angleDeg([1, 0], [0, 0], q, square)).toBeCloseTo(45);
  });

  it("rejects stray clicks", () => {
    expect(isComplete({ type: "length", points: [[0.1, 0.1]] }, A4)).toBe(false);
    expect(
      isComplete(
        {
          type: "length",
          points: [
            [0.1, 0.1],
            [0.1, 0.1],
          ],
        },
        A4,
      ),
    ).toBe(false);
    expect(
      isComplete(
        {
          type: "length",
          points: [
            [0.1, 0.1],
            [0.2, 0.1],
          ],
        },
        A4,
      ),
    ).toBe(true);
    expect(
      isComplete(
        {
          type: "area",
          points: [
            [0, 0],
            [0.1, 0],
            [0.2, 0],
          ],
        },
        A4,
      ),
    ).toBe(false);
    expect(
      isComplete(
        {
          type: "angle",
          points: [
            [0, 0],
            [0.1, 0],
          ],
        },
        A4,
      ),
    ).toBe(false);
  });
});

describe("scale", () => {
  it("converts paper points into real units", () => {
    expect(realLength(72, PAPER_SCALE)).toBeCloseTo(25.4);
    expect(realLength(72, { factor: 100, unit: "m" })).toBeCloseTo(2.54);
    expect(realLength(72, { factor: 1, unit: "in" })).toBeCloseTo(1);
    expect(realArea(72 * 72, { factor: 100, unit: "m" })).toBeCloseTo(2.54 * 2.54);
  });

  it("parses ratios", () => {
    expect(parseRatio("1:100")).toBe(100);
    expect(parseRatio(" 1 / 50 ")).toBe(50);
    expect(parseRatio("200")).toBe(200);
    expect(parseRatio("2:1")).toBe(0.5);
    expect(parseRatio("1:2,5")).toBe(2.5);
    expect(parseRatio("0")).toBeNull();
    expect(parseRatio("abc")).toBeNull();
    expect(parseRatio("1:")).toBeNull();
  });

  it("labels ratios", () => {
    expect(scaleLabel(PAPER_SCALE)).toBe("1:1");
    expect(scaleLabel({ factor: 100, unit: "m" })).toBe("1:100");
    expect(scaleLabel({ factor: 0.5, unit: "mm" })).toBe("2:1");
    expect(scaleLabel({ factor: 1234.5, unit: "m" })).toBe("1:1235");
    expect(scaleLabel({ factor: 123.456789, unit: "m" })).toBe("1:123");
    expect(scaleLabel({ factor: 123.456789, unit: "m" }, true)).toBe("1:123.4568");
    expect(scaleLabel({ factor: 100, unit: "m" }, true)).toBe("1:100");
  });

  it("calibrates from a line of known length", () => {
    // a 72 pt (25.4 mm) line that is 2.54 m in reality: 1:100
    const s = calibrate(72, 2.54, "m") as Scale;
    expect(s.factor).toBeCloseTo(100);
    expect(s.unit).toBe("m");
    expect(realLength(72, s)).toBeCloseTo(2.54);
    expect(calibrate(0, 1, "m")).toBeNull();
    expect(calibrate(10, -1, "m")).toBeNull();
  });

  it("restores saved scales and ignores broken ones", () => {
    expect(parseScale(JSON.stringify({ factor: 50, unit: "cm" }))).toEqual({ factor: 50, unit: "cm" });
    expect(parseScale(JSON.stringify({ factor: 50, unit: "parsec" }))).toBeNull();
    expect(parseScale("{")).toBeNull();
    expect(parseScale(null)).toBeNull();
  });
});

describe("formatting", () => {
  it("keeps about three significant digits", () => {
    expect(formatNumber(42.345, "en")).toBe("42.3");
    expect(formatNumber(4.2345, "en")).toBe("4.23");
    expect(formatNumber(0.12345, "en")).toBe("0.123");
    expect(formatNumber(1234.5, "en")).toBe("1,235");
    expect(formatNumber(4.5, "de")).toBe("4,5");
  });

  it("formats each kind with its unit", () => {
    const scale = { factor: 100, unit: "m" } as const;
    expect(
      formatMeasure(
        {
          type: "length",
          points: [
            [0, 0],
            [0.1, 0],
          ],
        },
        square,
        scale,
        "en",
      ),
    ).toBe("2.54 m");
    expect(
      formatMeasure(
        {
          type: "area",
          points: [
            [0, 0],
            [0.1, 0],
            [0.1, 0.1],
            [0, 0.1],
          ],
        },
        square,
        scale,
        "en",
      ),
    ).toBe("6.45 m²");
    expect(
      formatMeasure(
        {
          type: "angle",
          points: [
            [0.5, 0],
            [0, 0],
            [0, 0.5],
          ],
        },
        square,
        scale,
        "de",
      ),
    ).toBe("90°");
  });

  it("describes measurements for the agent", () => {
    const lines = describeMeasures(
      [
        {
          type: "length",
          points: [
            [0, 0],
            [0.1, 0],
          ],
        },
        {
          type: "angle",
          points: [
            [0.5, 0],
            [0, 0],
            [0, 0.5],
          ],
        },
      ],
      square,
      { factor: 100, unit: "m" },
      (p) => (p[0] === 0 ? "Kitchen" : ""),
    );
    expect(lines[0]).toBe('length 2.54 m, 25.4 mm on paper, from (0, 0) near "Kitchen" to (25, 0) mm');
    expect(lines[1]).toBe('angle 90° at (0, 0) mm near "Kitchen"');
  });
});
