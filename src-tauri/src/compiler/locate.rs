//! Maps positions on a compiled page back to the Typst source.
//!
//! The frame tree of the page is flattened into elements (glyphs, images,
//! filled shapes) with their page-space boxes and source spans. A query picks
//! elements; their spans become byte ranges, merged into a few line ranges.
//! Text is only reported as [`RefKind::Exact`] when the glyphs literally match
//! the source at their span – otherwise it was generated somewhere.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use typst::layout::{Abs, Frame, FrameItem, Point, Transform};
use typst::syntax::{FileId, LinkedNode, Source, Span, SyntaxKind};
use typst_layout::PagedDocument;

use super::protocol::{Mapping, Query, RefKind, SourceHit, fingerprint};
use super::world::Sources;

/// Ranges reported per query; the rest is counted.
const MAX_HITS: usize = 3;
/// Line ranges of one file closer than this are merged.
const MERGE_GAP: usize = 3;
/// Vertical tolerance for text selection boxes (pt).
const LINE_TOLERANCE: f64 = 1.0;
/// Search radius around a point when nothing is directly under it (pt).
const POINT_RADIUS: f64 = 2.0;
/// Viewer and compile must agree on the page shape this closely.
const ASPECT_TOLERANCE: f64 = 0.005;
const SNIPPET_CHARS: usize = 80;

/// A compiled revision kept for mapping.
#[derive(Debug)]
pub struct Revision {
    pub document: Arc<PagedDocument>,
    pub sources: Sources,
    /// How often each glyph span occurs in the whole document (lazily built).
    occurrences: OnceLock<HashMap<(Span, u16), u32>>,
}

impl Revision {
    pub fn new(document: Arc<PagedDocument>, sources: Sources) -> Self {
        Self {
            document,
            sources,
            occurrences: OnceLock::new(),
        }
    }

    fn occurrences(&self) -> &HashMap<(Span, u16), u32> {
        self.occurrences.get_or_init(|| {
            let mut counts = HashMap::new();
            for page in self.document.pages() {
                for el in elements(&page.frame) {
                    if let Origin::Glyph { span, offset, .. } = el.origin {
                        *counts.entry((span, offset)).or_insert(0) += 1;
                    }
                }
            }
            counts
        })
    }
}

/// Axis-aligned box in page points.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Rect {
    fn area(&self) -> f64 {
        (self.x1 - self.x0).max(0.0) * (self.y1 - self.y0).max(0.0)
    }

    fn intersection(&self, o: &Rect) -> f64 {
        let w = self.x1.min(o.x1) - self.x0.max(o.x0);
        let h = self.y1.min(o.y1) - self.y0.max(o.y0);
        if w <= 0.0 || h <= 0.0 { 0.0 } else { w * h }
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    fn distance(&self, x: f64, y: f64) -> f64 {
        let dx = (self.x0 - x).max(x - self.x1).max(0.0);
        let dy = (self.y0 - y).max(y - self.y1).max(0.0);
        dx.hypot(dy)
    }

    fn center(&self) -> (f64, f64) {
        (f64::midpoint(self.x0, self.x1), f64::midpoint(self.y0, self.y1))
    }

    fn intersects(&self, o: &Rect) -> bool {
        self.x0 <= o.x1 && o.x0 <= self.x1 && self.y0 <= o.y1 && o.y0 <= self.y1
    }
}

#[derive(Debug, Clone)]
enum Origin {
    Glyph {
        span: Span,
        offset: u16,
        text: String,
    },
    /// Image or filled shape.
    Element(Span),
}

#[derive(Debug, Clone)]
struct Element {
    rect: Rect,
    origin: Origin,
}

/// Flatten a frame into elements with page-space boxes.
fn elements(frame: &Frame) -> Vec<Element> {
    let mut out = Vec::new();
    collect(frame, Transform::identity(), None, &mut out);
    out
}

fn transformed(ts: Transform, x0: Abs, y0: Abs, x1: Abs, y1: Abs) -> Rect {
    let corners = [
        Point::new(x0, y0),
        Point::new(x1, y0),
        Point::new(x0, y1),
        Point::new(x1, y1),
    ]
    .map(|p| p.transform(ts));
    let xs = corners.map(|p| p.x.to_pt());
    let ys = corners.map(|p| p.y.to_pt());
    Rect {
        x0: xs.iter().copied().fold(f64::INFINITY, f64::min),
        y0: ys.iter().copied().fold(f64::INFINITY, f64::min),
        x1: xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        y1: ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
    }
}

fn collect(frame: &Frame, ts: Transform, clip: Option<Rect>, out: &mut Vec<Element>) {
    let visible = |r: &Rect| clip.is_none_or(|c| c.intersects(r));
    for (pos, item) in frame.items() {
        let here = ts.pre_concat(Transform::translate(pos.x, pos.y));
        match item {
            FrameItem::Group(group) => {
                let inner = here.pre_concat(group.transform);
                let clip = match &group.clip {
                    Some(curve) => {
                        let b = curve.bbox(None);
                        let r = transformed(inner, b.min.x, b.min.y, b.max.x, b.max.y);
                        Some(clip.map_or(r, |c| Rect {
                            x0: c.x0.max(r.x0),
                            y0: c.y0.max(r.y0),
                            x1: c.x1.min(r.x1),
                            y1: c.y1.min(r.y1),
                        }))
                    }
                    None => clip,
                };
                collect(&group.frame, inner, clip, out);
            }
            FrameItem::Text(text) => {
                let mut x = Abs::zero();
                for glyph in &text.glyphs {
                    let width = glyph.x_advance.at(text.size);
                    let rect = transformed(here, x, -text.size * 0.8, x + width, text.size * 0.25);
                    x += width;
                    let (span, offset) = glyph.span;
                    let piece = text.text.get(glyph.range()).unwrap_or_default();
                    if span.is_detached() || !visible(&rect) {
                        continue;
                    }
                    out.push(Element {
                        rect,
                        origin: Origin::Glyph {
                            span,
                            offset,
                            text: piece.to_owned(),
                        },
                    });
                }
            }
            FrameItem::Image(_, size, span) => {
                let rect = transformed(here, Abs::zero(), Abs::zero(), size.x, size.y);
                if !span.is_detached() && visible(&rect) {
                    out.push(Element {
                        rect,
                        origin: Origin::Element(*span),
                    });
                }
            }
            FrameItem::Shape(shape, span) if shape.fill.is_some() => {
                let b = shape.geometry.bbox(None);
                let rect = transformed(here, b.min.x, b.min.y, b.max.x, b.max.y);
                if !span.is_detached() && visible(&rect) && rect.area() > 0.0 {
                    out.push(Element {
                        rect,
                        origin: Origin::Element(*span),
                    });
                }
            }
            _ => {}
        }
    }
}

/// Where an element comes from, as a byte range of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Resolved {
    file: FileId,
    start: usize,
    end: usize,
    kind: RefKind,
}

/// Normalise text for the literal comparison: typography differs between
/// source and output (smart quotes, dashes, case transforms, whitespace).
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{ad}')
        .map(|c| match c {
            '‘' | '’' | '‚' | '‹' | '›' => '\'',
            '“' | '”' | '„' | '«' | '»' => '"',
            '–' | '—' | '‐' | '‑' | '−' => '-',
            c => c,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether the glyph text literally appears in the source at `byte`.
fn literal_at(source: &str, byte: usize, glyph: &str) -> bool {
    let want = normalize(glyph);
    if want.is_empty() {
        return true;
    }
    let Some(rest) = source.get(byte..) else {
        return false;
    };
    // compare as many source characters as the glyph has (ligatures cover several)
    let have: String = normalize(&rest.chars().take(want.chars().count() + 2).collect::<String>());
    have.starts_with(&want)
}

fn resolve(rev: &Revision, origin: &Origin) -> Option<Resolved> {
    let span = match origin {
        Origin::Glyph { span, .. } | Origin::Element(span) => *span,
    };
    let id = span.id()?;
    let file = rev.sources.files.get(&id)?;
    let node: LinkedNode = file.source.find(span)?;
    let range = node.range();
    let package = file.package;
    let mut res = match origin {
        Origin::Element(_) => Resolved {
            file: id,
            start: range.start,
            end: range.end,
            kind: RefKind::Exact,
        },
        Origin::Glyph { offset, text, .. } => match node.kind() {
            SyntaxKind::Text | SyntaxKind::MathText | SyntaxKind::Str | SyntaxKind::RawTrimmed => {
                let start = (range.start + usize::from(*offset)).min(range.end);
                let text_ok = text.trim() == "-" || literal_at(file.source.text(), start, text);
                if text_ok {
                    let end = (start + text.len().max(1)).min(range.end.max(start + 1));
                    let shared = rev.occurrences().get(&(span, *offset)).copied().unwrap_or(1) > 1;
                    Resolved {
                        file: id,
                        start,
                        end,
                        kind: if shared { RefKind::Shared } else { RefKind::Exact },
                    }
                } else {
                    Resolved {
                        file: id,
                        start: range.start,
                        end: range.end,
                        kind: RefKind::Generated,
                    }
                }
            }
            // literal syntax that renders differently from how it is written
            SyntaxKind::Shorthand
            | SyntaxKind::SmartQuote
            | SyntaxKind::Escape
            | SyntaxKind::Space
            | SyntaxKind::Linebreak
            | SyntaxKind::MathShorthand
            | SyntaxKind::MathIdent => Resolved {
                file: id,
                start: range.start,
                end: range.end,
                kind: RefKind::Exact,
            },
            _ => Resolved {
                file: id,
                start: range.start,
                end: range.end,
                kind: RefKind::Generated,
            },
        },
    };
    if package {
        res.kind = RefKind::Package;
    }
    Some(res)
}

/// Answer a query; `None` page or a shape mismatch yields nothing.
pub fn locate(rev: &Revision, page: u32, aspect: Option<f64>, query: &Query) -> Mapping {
    let Some(page) = page
        .checked_sub(1)
        .and_then(|i| rev.document.pages().get(i as usize))
    else {
        return Mapping::default();
    };
    // the PDF page includes the bleed, the frame does not
    let bleed = page.bleed;
    let size = page.frame.size();
    let (w, h) = (
        (size.x + bleed.left + bleed.right).to_pt(),
        (size.y + bleed.top + bleed.bottom).to_pt(),
    );
    if w <= 0.0 || h <= 0.0 {
        return Mapping::default();
    }
    if let Some(a) = aspect
        && ((w / h) - a).abs() / a > ASPECT_TOLERANCE
    {
        return Mapping::default();
    }
    let to_pt = |nx: f64, ny: f64| (nx * w - bleed.left.to_pt(), ny * h - bleed.top.to_pt());
    let to_rect = |r: &[f64; 4]| {
        let (x0, y0) = to_pt(r[0], r[1]);
        let (x1, y1) = to_pt(r[0] + r[2], r[1] + r[3]);
        Rect { x0, y0, x1, y1 }
    };

    let all = elements(&page.frame);
    let (picked, largest): (Vec<&Element>, bool) = match query {
        Query::Text { rects } => {
            let boxes: Vec<Rect> = rects
                .iter()
                .map(|r| {
                    let mut b = to_rect(r);
                    b.y0 -= LINE_TOLERANCE;
                    b.y1 += LINE_TOLERANCE;
                    b
                })
                .collect();
            let hit = |e: &&Element| {
                let (cx, cy) = e.rect.center();
                boxes.iter().any(|b| b.contains(cx, cy))
            };
            (all.iter().filter(hit).collect(), false)
        }
        Query::Area { rect, largest } => {
            let area = to_rect(rect);
            let hit = |e: &&Element| {
                let a = e.rect.area();
                a > 0.0 && e.rect.intersection(&area) >= 0.5 * a
            };
            (all.iter().filter(hit).collect(), *largest)
        }
        Query::Point { at } => {
            let (x, y) = to_pt(at[0], at[1]);
            // topmost (last drawn) element under the point, else the nearest close by
            let under = all.iter().rev().find(|e| e.rect.contains(x, y));
            let near = || {
                all.iter()
                    .map(|e| (e.rect.distance(x, y), e))
                    .filter(|(d, _)| *d <= POINT_RADIUS)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, e)| e)
            };
            (under.or_else(near).into_iter().collect(), false)
        }
    };

    // resolve in reading order (top to bottom, left to right)
    let mut ordered = picked;
    ordered.sort_by(|a, b| {
        (a.rect.y0.round(), a.rect.x0)
            .partial_cmp(&(b.rect.y0.round(), b.rect.x0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let resolved: Vec<Resolved> = ordered.iter().filter_map(|e| resolve(rev, &e.origin)).collect();
    merge(rev, &resolved, largest)
}

/// A line range under construction.
struct Group {
    file: FileId,
    kind: RefKind,
    lines: (usize, usize),
    bytes: (usize, usize),
    elements: usize,
}

fn merge(rev: &Revision, resolved: &[Resolved], largest: bool) -> Mapping {
    let mut groups: Vec<Group> = Vec::new();
    for r in resolved {
        let Some(file) = rev.sources.files.get(&r.file) else {
            continue;
        };
        let lines = file.source.lines();
        let (Some(l0), Some(l1)) = (
            lines.byte_to_line(r.start),
            lines.byte_to_line(r.end.saturating_sub(1).max(r.start)),
        ) else {
            continue;
        };
        // generated text is reported once per producing location
        let kind_key = |k: RefKind| matches!(k, RefKind::Generated);
        if let Some(g) = groups.iter_mut().find(|g| {
            g.file == r.file
                && kind_key(g.kind) == kind_key(r.kind)
                && l0 <= g.lines.1 + MERGE_GAP
                && l1 + MERGE_GAP >= g.lines.0
        }) {
            g.lines = (g.lines.0.min(l0), g.lines.1.max(l1));
            g.bytes = (g.bytes.0.min(r.start), g.bytes.1.max(r.end));
            g.elements += 1;
            // one exact glyph makes a shared range exact
            if g.kind == RefKind::Shared && r.kind == RefKind::Exact {
                g.kind = RefKind::Exact;
            }
        } else {
            groups.push(Group {
                file: r.file,
                kind: r.kind,
                lines: (l0, l1),
                bytes: (r.start, r.end),
                elements: 1,
            });
        }
    }
    if largest && groups.len() > 1 {
        let best = groups
            .iter()
            .enumerate()
            .max_by_key(|(i, g)| (g.elements, std::cmp::Reverse(*i)))
            .map_or(0, |(i, _)| i);
        groups = vec![groups.swap_remove(best)];
    }
    // exact text first, generated after
    groups.sort_by_key(|g| matches!(g.kind, RefKind::Generated));
    let more = u32::try_from(groups.len().saturating_sub(MAX_HITS)).unwrap_or(u32::MAX);
    let mut texts = std::collections::BTreeMap::new();
    let hits = groups
        .into_iter()
        .take(MAX_HITS)
        .filter_map(|g| {
            let file = rev.sources.files.get(&g.file)?;
            Some(SourceHit {
                file: file.display.clone(),
                path: file.path.clone(),
                kind: g.kind,
                line_start: u32::try_from(g.lines.0 + 1).ok()?,
                line_end: u32::try_from(g.lines.1 + 1).ok()?,
                byte_start: g.bytes.0,
                byte_end: g.bytes.1,
                snippet: snippet(&file.source, g.lines.0),
                hash: {
                    let text = file.source.text();
                    let hash = fingerprint(text.as_bytes());
                    texts.entry(hash).or_insert_with(|| text.to_owned());
                    hash
                },
                now: None,
            })
        })
        .collect();
    Mapping { hits, more, texts }
}

fn snippet(source: &Source, line: usize) -> String {
    let Some(range) = source.lines().line_to_range(line) else {
        return String::new();
    };
    let text = source.text()[range].trim();
    if text.chars().count() > SNIPPET_CHARS {
        let cut: String = text.chars().take(SNIPPET_CHARS).collect();
        format!("{cut}…")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::world::ProjectWorld;

    struct Fixture {
        _dir: tempfile::TempDir,
        rev: Revision,
    }

    fn compile(files: &[(&str, &str)]) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for (name, text) in files {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let mut world = ProjectWorld::new(&root.join("main.typ"), &root).unwrap();
        let out = world.compile();
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        Fixture {
            _dir: dir,
            rev: Revision::new(out.document.unwrap(), out.sources),
        }
    }

    /// Page box (normalised) of the first glyph run containing `needle`.
    fn find_text(rev: &Revision, page: usize, needle: &str) -> [f64; 4] {
        let p = &rev.document.pages()[page];
        let (w, h) = (p.frame.size().x.to_pt(), p.frame.size().y.to_pt());
        let els = elements(&p.frame);
        let text: String = els
            .iter()
            .map(|e| match &e.origin {
                Origin::Glyph { text, .. } => text.as_str(),
                Origin::Element(_) => "\u{0}",
            })
            .collect();
        // map char positions back to elements
        let mut starts = Vec::new();
        let mut pos = 0;
        for e in &els {
            starts.push(pos);
            pos += match &e.origin {
                Origin::Glyph { text, .. } => text.len(),
                Origin::Element(_) => 1,
            };
        }
        let at = text
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} not on page: {text}"));
        let first = starts.iter().rposition(|&s| s <= at).unwrap();
        let last = starts.iter().rposition(|&s| s < at + needle.len()).unwrap();
        let r = els[first..=last].iter().fold(els[first].rect, |acc, e| Rect {
            x0: acc.x0.min(e.rect.x0),
            y0: acc.y0.min(e.rect.y0),
            x1: acc.x1.max(e.rect.x1),
            y1: acc.y1.max(e.rect.y1),
        });
        [r.x0 / w, r.y0 / h, (r.x1 - r.x0) / w, (r.y1 - r.y0) / h]
    }

    fn text_query(rev: &Revision, needle: &str) -> Vec<SourceHit> {
        let rect = find_text(rev, 0, needle);
        locate(rev, 1, None, &Query::Text { rects: vec![rect] }).hits
    }

    #[test]
    fn text_maps_to_its_line_in_an_included_file() {
        let f = compile(&[
            ("main.typ", "= Title\n#include \"chapter.typ\"\n"),
            ("chapter.typ", "First line.\n\nThe tiles are laid diagonally.\n"),
        ]);
        let hits = text_query(&f.rev, "tiles are laid");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].file, "chapter.typ");
        assert_eq!((hits[0].line_start, hits[0].line_end), (3, 3));
        assert_eq!(hits[0].kind, RefKind::Exact);
        assert_eq!(hits[0].snippet, "The tiles are laid diagonally.");
    }

    #[test]
    fn markup_and_smart_quotes_still_match_literally() {
        let f = compile(&[("main.typ", "Some *bold* and \"quoted\" words.\n")]);
        let hits = text_query(&f.rev, "bold");
        assert_eq!(hits[0].kind, RefKind::Exact, "{hits:?}");
        let hits = text_query(&f.rev, "quoted");
        assert_eq!(hits[0].kind, RefKind::Exact, "{hits:?}");
        assert_eq!(hits[0].line_start, 1);
    }

    #[test]
    fn a_footnote_does_not_widen_the_range() {
        let filler = "Filler line.\n\n".repeat(20);
        let mut body = format!("#footnote[The note text.]\n{filler}");
        body.push_str("Main text here#footnote[x].\n");
        let f = compile(&[("main.typ", &body)]);
        let hits = text_query(&f.rev, "Main text here");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].line_start, hits[0].line_end, "{hits:?}");
    }

    #[test]
    fn heading_numbers_are_generated_and_toc_entries_shared() {
        let f = compile(&[(
            "main.typ",
            "#set heading(numbering: \"1.\")\n#outline()\n\n= Introduction\nBody.\n",
        )]);
        let hits = text_query(&f.rev, "Introduction");
        assert!(
            hits.iter().all(|h| h.kind == RefKind::Shared),
            "outline entry and heading share the text: {hits:?}"
        );
        assert_eq!(hits[0].line_start, 4);
    }

    #[test]
    fn images_and_empty_areas() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><rect width='10' height='10'/></svg>";
        let f = compile(&[
            ("main.typ", "Text above.\n\n#image(\"plan.svg\", width: 5cm)\n"),
            ("plan.svg", svg),
        ]);
        // an area on the image (below the text line) maps to the image call
        let hits = locate(
            &f.rev,
            1,
            None,
            &Query::Point {
                at: [0.2, find_text(&f.rev, 0, "Text above")[1] + 0.06],
            },
        )
        .hits;
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].line_start, 3);
        assert!(hits[0].snippet.starts_with("#image"));
        // nothing in the bottom corner of the page
        let Mapping { hits, more, .. } = locate(
            &f.rev,
            1,
            None,
            &Query::Area {
                rect: [0.9, 0.9, 0.05, 0.05],
                largest: false,
            },
        );
        assert!(hits.is_empty() && more == 0);
    }

    #[test]
    fn mismatched_page_shape_or_page_yields_nothing() {
        let f = compile(&[("main.typ", "Hello world.\n")]);
        let rect = find_text(&f.rev, 0, "Hello");
        let q = Query::Text { rects: vec![rect] };
        assert_eq!(locate(&f.rev, 1, Some(1.5), &q).hits, Vec::new());
        assert_eq!(locate(&f.rev, 2, None, &q).hits, Vec::new());
        let a4 = 210.0 / 297.0;
        assert_ne!(locate(&f.rev, 1, Some(a4), &q).hits, Vec::new());
    }

    #[test]
    fn large_areas_are_capped() {
        let f = compile(&[
            (
                "main.typ",
                "#include \"a.typ\"\n#include \"b.typ\"\n#include \"c.typ\"\n#include \"d.typ\"\n",
            ),
            ("a.typ", "Alpha text.\n"),
            ("b.typ", "Beta text.\n"),
            ("c.typ", "Gamma text.\n"),
            ("d.typ", "Delta text.\n"),
        ]);
        let Mapping { hits, more, .. } = locate(
            &f.rev,
            1,
            None,
            &Query::Area {
                rect: [0.0, 0.0, 1.0, 1.0],
                largest: false,
            },
        );
        assert_eq!(hits.len(), 3);
        assert_eq!(more, 1);
        assert_eq!(
            hits.iter().map(|h| h.file.as_str()).collect::<Vec<_>>(),
            ["a.typ", "b.typ", "c.typ"]
        );
    }

    #[test]
    fn rotated_text_is_found() {
        let f = compile(&[("main.typ", "#rotate(90deg, reflow: true)[Turned words]\n")]);
        let Mapping { hits, .. } = locate(
            &f.rev,
            1,
            None,
            &Query::Area {
                rect: [0.0, 0.0, 0.5, 0.5],
                largest: false,
            },
        );
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].kind, RefKind::Exact);
    }
}
