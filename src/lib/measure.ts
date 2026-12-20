/**
 * Measurements on a page: lengths (polylines), areas (polygons) and angles,
 * plus the drawing scale that turns paper millimetres into real-world units.
 * Points are normalised page coordinates (`0..1`, origin top-left); page sizes
 * are PDF points (1/72 in).
 */
import type { NRect } from "./geometry";
import type { PageSize, Point } from "./sketch";

export type MeasureType = "length" | "area" | "angle";
export const MEASURE_TYPES: readonly MeasureType[] = ["length", "area", "angle"];

export interface Measure {
  type: MeasureType;
  /** Length: the polyline; area: the polygon's corners; angle: arm end, vertex, arm end. */
  points: Point[];
}

export type Unit = "mm" | "cm" | "m" | "km" | "in" | "ft";
export const UNITS: readonly Unit[] = ["mm", "cm", "m", "km", "in", "ft"];
const UNIT_MM: Record<Unit, number> = { mm: 1, cm: 10, m: 1000, km: 1e6, in: 25.4, ft: 304.8 };

/** Real-world millimetres per millimetre on paper, and the unit results are shown in. */
export interface Scale {
  factor: number;
  unit: Unit;
}
export const PAPER_SCALE: Scale = { factor: 1, unit: "mm" };

export const MEASURE_COLOR = "#2563eb";
const MM_PER_PT = 25.4 / 72;

const toPt = (p: Point, page: PageSize): [number, number] => [p[0] * page.w, p[1] * page.h];
const distPt = (a: Point, b: Point, page: PageSize) =>
  Math.hypot((a[0] - b[0]) * page.w, (a[1] - b[1]) * page.h);

/** Minimum number of points a finished measurement needs. */
export const minPoints = (type: MeasureType): number => (type === "area" ? 3 : type === "angle" ? 3 : 2);

/** True if the measurement has enough points and is not a stray click. */
export function isComplete(m: Measure, page: PageSize): boolean {
  if (m.points.length < minPoints(m.type)) return false;
  if (m.type === "length") return pathLengthPt(m.points, page) >= 1;
  if (m.type === "area") return polygonAreaPt2(m.points, page) >= 1;
  return m.points.length === 3;
}

export function pathLengthPt(points: readonly Point[], page: PageSize, closed = false): number {
  let sum = 0;
  for (let i = 1; i < points.length; i++) sum += distPt(points[i - 1] as Point, points[i] as Point, page);
  if (closed && points.length > 2) sum += distPt(points.at(-1) as Point, points[0] as Point, page);
  return sum;
}

/** Area of the polygon (shoelace formula), in square points. */
export function polygonAreaPt2(points: readonly Point[], page: PageSize): number {
  let twice = 0;
  for (let i = 0; i < points.length; i++) {
    const [x1, y1] = toPt(points[i] as Point, page);
    const [x2, y2] = toPt(points[(i + 1) % points.length] as Point, page);
    twice += x1 * y2 - x2 * y1;
  }
  return Math.abs(twice) / 2;
}

/** Angle at `vertex` between the arms to `a` and `b`, in degrees (0–180). */
export function angleDeg(a: Point, vertex: Point, b: Point, page: PageSize): number {
  const [vx, vy] = toPt(vertex, page);
  const [ax, ay] = toPt(a, page);
  const [bx, by] = toPt(b, page);
  const d = Math.atan2(by - vy, bx - vx) - Math.atan2(ay - vy, ax - vx);
  const deg = Math.abs((d * 180) / Math.PI) % 360;
  return deg > 180 ? 360 - deg : deg;
}

/** Move `to` so the line from `from` runs at a multiple of `stepDeg` (Shift while measuring). */
export function snapPoint(from: Point, to: Point, page: PageSize, stepDeg = 15): Point {
  const [fx, fy] = toPt(from, page);
  const [tx, ty] = toPt(to, page);
  const len = Math.hypot(tx - fx, ty - fy);
  if (!len || !page.w || !page.h) return to;
  const step = (stepDeg * Math.PI) / 180;
  const a = Math.round(Math.atan2(ty - fy, tx - fx) / step) * step;
  return [(fx + Math.cos(a) * len) / page.w, (fy + Math.sin(a) * len) / page.h];
}

/** Paper length in points as a real length in the scale's unit. */
export const realLength = (pt: number, scale: Scale): number =>
  (pt * MM_PER_PT * scale.factor) / UNIT_MM[scale.unit];
export const realArea = (pt2: number, scale: Scale): number =>
  (pt2 * MM_PER_PT ** 2 * scale.factor ** 2) / UNIT_MM[scale.unit] ** 2;

/** About three significant digits, at most three decimals. */
export function formatNumber(v: number, locale?: string): string {
  const abs = Math.abs(v);
  const digits = abs ? Math.max(0, Math.min(3, 2 - Math.floor(Math.log10(abs)))) : 0;
  return new Intl.NumberFormat(locale, { maximumFractionDigits: digits }).format(v);
}

/** The measured value as shown on the page, e.g. `4.2 m`, `12.5 m²`, `37.5°`. */
export function formatMeasure(m: Measure, page: PageSize, scale: Scale, locale?: string): string {
  if (m.type === "angle") {
    const [a, v, b] = m.points;
    if (!a || !v || !b) return "";
    return `${new Intl.NumberFormat(locale, { maximumFractionDigits: 1 }).format(angleDeg(a, v, b, page))}°`;
  }
  if (m.type === "area")
    return `${formatNumber(realArea(polygonAreaPt2(m.points, page), scale), locale)} ${scale.unit}²`;
  return `${formatNumber(realLength(pathLengthPt(m.points, page), scale), locale)} ${scale.unit}`;
}

/**
 * Scale as a ratio label: `1:100`, `1:1`, `2:1`. Rounded to about three digits
 * for display; `precise` keeps seven significant digits (calibrated scales).
 */
export function scaleLabel(scale: Scale, precise = false): string {
  const n = (v: number) =>
    precise ? String(Number(v.toPrecision(7))) : formatNumber(v, "en").replace(/,/g, "");
  return scale.factor >= 1 ? `1:${n(scale.factor)}` : `${n(1 / scale.factor)}:1`;
}

/** Parse `1:100`, `1/100`, `100` or `2:1` into real mm per paper mm; null if invalid. */
export function parseRatio(input: string): number | null {
  const s = input.trim().replace(/,/g, ".").replace(/\s+/g, "");
  const m = /^(?:(\d*\.?\d+)[:/])?(\d*\.?\d+)$/.exec(s);
  if (!m) return null;
  const left = m[1] === undefined ? 1 : Number(m[1]);
  const right = Number(m[2]);
  if (!(left > 0) || !(right > 0)) return null;
  return right / left;
}

/** Scale from a line of `paperPt` points on the page that is `real` units long in reality. */
export function calibrate(paperPt: number, real: number, unit: Unit): Scale | null {
  if (!(paperPt > 0) || !(real > 0)) return null;
  return { factor: (real * UNIT_MM[unit]) / (paperPt * MM_PER_PT), unit };
}

export function parseScale(json: string | null): Scale | null {
  if (!json) return null;
  try {
    const v = JSON.parse(json) as Partial<Scale>;
    if (typeof v.factor === "number" && v.factor > 0 && UNITS.includes(v.unit as Unit)) {
      return { factor: v.factor, unit: v.unit as Unit };
    }
  } catch {
    // ignore broken preferences
  }
  return null;
}

/** Where a measurement's value label goes: the end of a length, the middle of an area, the vertex of an angle. */
export function labelPoint(m: Measure): Point {
  const pts = m.points;
  if (m.type === "angle") return pts[1] ?? pts[0] ?? [0, 0];
  if (m.type === "area" && pts.length) {
    const sx = pts.reduce((s, p) => s + p[0], 0);
    const sy = pts.reduce((s, p) => s + p[1], 0);
    return [sx / pts.length, sy / pts.length];
  }
  return pts.at(-1) ?? [0, 0];
}

export function measureBounds(measures: readonly Measure[]): NRect {
  const pts = measures.flatMap((m) => m.points);
  if (!pts.length) return [0, 0, 0, 0];
  const xs = pts.map((p) => p[0]);
  const ys = pts.map((p) => p[1]);
  const x = Math.min(...xs);
  const y = Math.min(...ys);
  return [x, y, Math.max(...xs) - x, Math.max(...ys) - y];
}

/** SVG path data in page points: the lines, ticks at length ends and the arc of an angle. */
export function measurePath(m: Measure, page: PageSize): string {
  const pts = m.points.map((p) => toPt(p, page));
  const f = (v: number) => Math.round(v * 100) / 100;
  if (!pts.length) return "";
  let d = pts.map((p, i) => `${i ? "L" : "M"}${f(p[0])} ${f(p[1])}`).join("");
  if (m.type === "area" && pts.length > 2) d += "Z";
  if (m.type === "length" && pts.length > 1) {
    // perpendicular ticks at both ends, like a dimension line
    const tick = (p: [number, number], q: [number, number]) => {
      const len = Math.hypot(q[0] - p[0], q[1] - p[1]) || 1;
      const nx = (-(q[1] - p[1]) / len) * 4;
      const ny = ((q[0] - p[0]) / len) * 4;
      return `M${f(p[0] + nx)} ${f(p[1] + ny)}L${f(p[0] - nx)} ${f(p[1] - ny)}`;
    };
    const [a, b] = [pts[0], pts[1]] as [[number, number], [number, number]];
    const [y, z] = [pts.at(-2), pts.at(-1)] as [[number, number], [number, number]];
    d += tick(a, b) + tick(z, y);
  }
  if (m.type === "angle" && pts.length === 3) {
    const [a, v, b] = pts as [[number, number], [number, number], [number, number]];
    const r = Math.min(
      18,
      Math.hypot(a[0] - v[0], a[1] - v[1]) / 2,
      Math.hypot(b[0] - v[0], b[1] - v[1]) / 2,
    );
    if (r > 1) {
      const a1 = Math.atan2(a[1] - v[1], a[0] - v[0]);
      const a2 = Math.atan2(b[1] - v[1], b[0] - v[0]);
      let delta = a2 - a1;
      while (delta > Math.PI) delta -= 2 * Math.PI;
      while (delta < -Math.PI) delta += 2 * Math.PI;
      const sweep = delta > 0 ? 1 : 0;
      d += `M${f(v[0] + r * Math.cos(a1))} ${f(v[1] + r * Math.sin(a1))}A${f(r)} ${f(r)} 0 0 ${sweep} ${f(v[0] + r * Math.cos(a2))} ${f(v[1] + r * Math.sin(a2))}`;
    }
  }
  return d;
}

const mmPos = (p: Point, page: PageSize) =>
  `(${Math.round(p[0] * page.w * MM_PER_PT)}, ${Math.round(p[1] * page.h * MM_PER_PT)})`;

/**
 * One line per measurement for the agent (English, like the sketch description).
 * `textNear` returns the page text around a normalised point.
 */
export function describeMeasures(
  measures: readonly Measure[],
  page: PageSize,
  scale: Scale,
  textNear: (p: Point) => string = () => "",
): string[] {
  const near = (p: Point) => {
    const s = textNear(p).replace(/\s+/g, " ").trim();
    return s ? ` near "${s}"` : "";
  };
  const real = scale.factor !== 1 || scale.unit !== "mm";
  return measures.map((m) => {
    const value = formatMeasure(m, page, scale, "en").replace(/,/g, "");
    const first = m.points[0] as Point;
    const last = m.points.at(-1) as Point;
    if (m.type === "angle") {
      const v = m.points[1] as Point;
      return `angle ${value} at ${mmPos(v, page)} mm${near(v)}`;
    }
    if (m.type === "area") {
      const perimeter = formatNumber(realLength(pathLengthPt(m.points, page, true), scale), "en").replace(
        /,/g,
        "",
      );
      const paper = real
        ? `, ${formatNumber(polygonAreaPt2(m.points, page) * MM_PER_PT ** 2, "en").replace(/,/g, "")} mm² on paper`
        : "";
      const corners = m.points.map((p) => mmPos(p, page)).join(" ");
      return `area ${value} (perimeter ${perimeter} ${scale.unit}${paper}), corners ${corners} mm`;
    }
    const segments = m.points.length > 2 ? ` over ${m.points.length - 1} segments` : "";
    const paper = real
      ? `, ${formatNumber(pathLengthPt(m.points, page) * MM_PER_PT, "en").replace(/,/g, "")} mm on paper`
      : "";
    return `length ${value}${segments}${paper}, from ${mmPos(first, page)}${near(first)} to ${mmPos(last, page)}${near(last)} mm`;
  });
}
