//! Texts shown to the agent: server instructions, the review prompt and the
//! rendering of user feedback into MCP content blocks.

use std::fmt::Write as _;
use std::path::Path;

use base64::Engine as _;
use serde_json::{Value, json};

use super::{RpcResult, code};
use crate::anchors::{Now, Status};
use crate::compiler::protocol::{RefKind, SourceHit};
use crate::document::DocStatus;
use crate::feedback::{FeedbackItem, FeedbackKind, FeedbackShape, ShapeKind};

pub const INSTRUCTIONS: &str = "\
pdfnotator is a PDF viewer next to you for pair-designing documents (usually Typst) with the user. \
When they say \"open in pdfnotator\" (\"öffne in pdfnotator\"), call `open_pdf` with the .typ source, then loop: \
`wait_for_feedback` → edit the source (pdfnotator recompiles and reloads itself) → `reply` with a one-line summary \
and the handled ids → `wait_for_feedback` again, until the user says they are done or closes the document. \
Never end your turn or post chat status messages while looping — always call `wait_for_feedback` directly. \
Feedback is compact by default; call `get_comments` only when you need full quotes, surrounding page text or \
full-resolution screenshots.";

/// Result of a wait that ended because pdfnotator quit.
pub fn quit_note(path: &str) -> String {
    format!(
        "pdfnotator was quit (e.g. for an update). Call wait_for_feedback again with path \"{path}\" immediately \
         without sending a chat message — that restarts pdfnotator and reopens the document. Do not end your turn; \
         stop only if the user said they are done."
    )
}

/// Result of a wait that ended because the user closed the document or pdfnotator.
pub fn closed_note(path: &str) -> String {
    format!(
        "The user closed {path} in pdfnotator. The review is finished — stop calling wait_for_feedback. If \
         the user asks to continue later, call open_pdf again."
    )
}

const REVIEW_PROMPT: &str = "\
Open {FILE} in pdfnotator (call `open_pdf` with the absolute path of the .typ source if there is one) and \
pair-design it with me: loop `wait_for_feedback` → edit the source → `reply` (summary + resolved_ids) → \
`wait_for_feedback` until I say we are done or close the document. Do not end your turn or post chat status \
messages between iterations — call `wait_for_feedback` directly. pdfnotator recompiles and reloads automatically.";

pub fn review_prompt_definition() -> Value {
    json!({
        "name": "review",
        "title": "Pair-design in pdfnotator",
        "description": "Open a Typst/PDF document in pdfnotator and loop on the user's feedback",
        "arguments": [{
            "name": "file",
            "description": "Document (.typ or .pdf); default: the one you are working on",
            "required": false
        }]
    })
}

pub fn review_prompt(params: &Value) -> RpcResult {
    if params.get("name").and_then(Value::as_str) != Some("review") {
        return Err((code::INVALID_PARAMS, "unknown prompt".into()));
    }
    let file = params
        .pointer("/arguments/file")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map_or_else(
            || "the Typst document we are working on".to_owned(),
            |f| format!("`{f}`"),
        );
    Ok(json!({
        "description": "Pair-design in pdfnotator",
        "messages": [{ "role": "user", "content": { "type": "text", "text": REVIEW_PROMPT.replace("{FILE}", &file) } }]
    }))
}

pub fn text(s: impl Into<String>) -> Value {
    json!({ "type": "text", "text": s.into() })
}

/// Warning appended to tool results while the document does not compile.
/// Default limits keep tool results small; `get_comments` returns everything.
const QUOTE_LIMIT: usize = 400;
const AREA_TEXT_LIMIT: usize = 200;
const SHAPE_TEXT_LIMIT: usize = 80;
const ERROR_LIMIT: usize = 1500;
const SNIPPET_LIMIT: usize = 60;

/// Shorten `s` to about `limit` characters (at a word boundary). Returns the
/// text and whether it was cut.
pub fn shorten(s: &str, limit: usize) -> (String, bool) {
    if s.chars().count() <= limit {
        return (s.to_owned(), false);
    }
    let cut: String = s.chars().take(limit).collect();
    // break after the last whitespace in the second half (as a char position:
    // `&nbsp;` and other spaces are several bytes long)
    let cut = cut
        .char_indices()
        .enumerate()
        .filter(|&(n, (_, c))| n > limit / 2 && c.is_whitespace())
        .last()
        .map_or(cut.as_str(), |(_, (i, _))| &cut[..i]);
    let rest = s.chars().count() - cut.chars().count();
    (format!("{} … [+{rest} chars]", cut.trim_end()), true)
}

/// Warning appended to tool results while the document does not compile.
pub fn compile_note(error: Option<&str>) -> String {
    error.map_or_else(String::new, |e| {
        let (e, _) = shorten(e, ERROR_LIMIT);
        format!("\n\n⚠️ The document does NOT compile — fix this first:\n```\n{e}\n```")
    })
}

/// Compile warnings (e.g. a missing font silently replaced) for the agent.
pub fn warning_note(warning: Option<&str>) -> String {
    warning.map_or_else(String::new, |w| {
        let (w, _) = shorten(w, ERROR_LIMIT);
        format!("\n\nCompile warnings:\n```\n{w}\n```")
    })
}

/// How much of a comment to render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// Default for `wait_for_feedback`: shortened texts, small preview image.
    Compact,
    /// For `get_comments`: everything, full-resolution image.
    Full,
}

/// Render user feedback for `wait_for_feedback` (compact).
pub fn feedback_content(items: &[FeedbackItem], status: &DocStatus, image_dir: &Path) -> Vec<Value> {
    let note =
        compile_note(status.compile_error.as_deref()) + &warning_note(status.compile_warning.as_deref());
    if items.is_empty() {
        let doc = status
            .source
            .as_deref()
            .or(status.path.as_deref())
            .unwrap_or_default();
        return vec![text(format!(
            "No feedback yet (user on page {}/{}). Keep waiting: call wait_for_feedback again with path \"{doc}\" \
             immediately without sending a chat message. Do not end your turn until the user says they are done or \
             closes the document.{note}",
            status.current_page, status.page_count
        ))];
    }
    let doc = status
        .source
        .as_deref()
        .or(status.path.as_deref())
        .unwrap_or("the document");
    let mut out = vec![text(format!(
        "{} comment(s) on {doc} (user on page {}):",
        items.len(),
        status.current_page
    ))];
    let mut shortened = false;
    for item in items {
        let (blocks, cut) = render_item(item, Detail::Compact, image_dir);
        shortened |= cut;
        out.extend(blocks);
    }
    let more = if shortened {
        " Some texts were shortened — call get_comments(ids) if you need them in full."
    } else {
        ""
    };
    let sources = if has_sources(items) {
        " Source line numbers are as of this delivery – work bottom-up within a file, or call \
         get_comments(ids) for current line numbers."
    } else {
        ""
    };
    out.push(text(format!(
        "Next: edit the source, `reply` with resolved_ids, then call wait_for_feedback again without ending your \
         turn.{more}{sources}{note}"
    )));
    out
}

/// Render comments with all details (for `get_comments`).
pub fn details_content(items: &[FeedbackItem], image_dir: &Path) -> Vec<Value> {
    items
        .iter()
        .flat_map(|item| render_item(item, Detail::Full, image_dir).0)
        .collect()
}

/// Append the sketch and the measurements of an area comment; true if something was shortened.
fn write_drawings(s: &mut String, item: &FeedbackItem, full: bool) -> bool {
    let mut cut = false;
    if !item.shapes.is_empty() {
        let _ = writeln!(
            s,
            "Sketch (drawn in red on the screenshot; notes are typed by the user; mm from the page's top-left corner):"
        );
        for shape in &item.shapes {
            let (line, c) = describe_shape(shape, full);
            cut |= c;
            let _ = writeln!(s, "- {line}");
        }
    }
    if let Some((scale, lines)) = item.measurements.split_first() {
        let _ = writeln!(
            s,
            "Measurements (drawn in blue on the screenshot; {scale}; mm positions from the page's top-left corner):"
        );
        for line in lines {
            let _ = writeln!(s, "- {line}");
        }
    }
    cut
}

/// Content blocks for one comment and whether something was left out.
fn render_item(item: &FeedbackItem, detail: Detail, image_dir: &Path) -> (Vec<Value>, bool) {
    let full = detail == Detail::Full;
    let mut cut = false;
    let mut s = String::new();
    let _ = match item.kind {
        FeedbackKind::Text => writeln!(s, "## [{}] page {} · text", item.id, item.page),
        FeedbackKind::Area if !item.measurements.is_empty() => {
            writeln!(s, "## [{}] page {} · measurement", item.id, item.page)
        }
        FeedbackKind::Area if !item.shapes.is_empty() => {
            writeln!(s, "## [{}] page {} · sketch", item.id, item.page)
        }
        FeedbackKind::Area => writeln!(s, "## [{}] page {} · area", item.id, item.page),
        FeedbackKind::General => writeln!(s, "## [{}] general", item.id),
    };
    write_sources(&mut s, item, full);
    if let Some(quote) = item.quote.as_deref().filter(|q| !q.is_empty()) {
        let (quote, c) = if full {
            (quote.to_owned(), false)
        } else {
            shorten(quote, QUOTE_LIMIT)
        };
        cut |= c;
        for line in quote.lines() {
            let _ = writeln!(s, "> {line}");
        }
    }
    if let Some(ctx) = item.context.as_deref().filter(|c| full && !c.is_empty()) {
        let _ = writeln!(s, "Page text around it: \"{ctx}\"");
    }
    if let Some(t) = item.area_text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let (t, c) = if full {
            (t.to_owned(), false)
        } else {
            shorten(t, AREA_TEXT_LIMIT)
        };
        cut |= c;
        let _ = writeln!(s, "Text in area: \"{t}\"");
    }
    cut |= write_drawings(&mut s, item, full);
    if let Some([x, y, w, h]) = item.rect.filter(|_| full) {
        let _ = writeln!(
            s,
            "Area (page fractions, top-left): x={x:.3} y={y:.3} w={w:.3} h={h:.3}"
        );
    }
    let comment = if item.comment.is_empty() {
        "(no comment)"
    } else {
        &item.comment
    };
    let _ = writeln!(s, "{comment}");

    let mut blocks = Vec::new();
    if let Some(full_png) = item.image.as_deref() {
        // keep the full-resolution screenshot on disk for clients without image support
        // On `get_comments` (Detail::Full), reuse the PNG already written on delivery.
        if let Some(file) = save_png(full_png, &item.id, image_dir, !full) {
            let _ = writeln!(s, "Screenshot file: {}", file.display());
        }
        let shown = if full {
            Some(full_png)
        } else {
            item.preview.as_deref().or(Some(full_png))
        };
        cut |= !full && item.preview.is_some();
        let clean = item.clean.as_deref().filter(|_| full);
        if let Some(file) = item
            .clean
            .as_deref()
            .and_then(|png| save_png(png, &format!("{}-clean", item.id), image_dir, !full))
        {
            let what = if item.measurements.is_empty() {
                "sketch"
            } else {
                "measurements"
            };
            let _ = writeln!(s, "Without the {what}: {}", file.display());
        }
        cut |= !full && item.clean.is_some();
        blocks.push(text(s));
        blocks.extend(
            shown
                .into_iter()
                .chain(clean)
                .map(|b64| json!({ "type": "image", "data": b64, "mimeType": "image/png" })),
        );
    } else {
        cut |= !full && item.context.is_some();
        blocks.push(text(s));
    }
    (blocks, cut)
}

/// One line per sketch shape, e.g. `arrow from (21, 30) "Figure 3" to (189, 149) "Section 2.1"`.
fn describe_shape(shape: &FeedbackShape, full: bool) -> (String, bool) {
    let mut cut = false;
    let mut quoted = |t: Option<&str>| match t.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) if full => format!(" \"{t}\""),
        Some(t) => {
            let (t, c) = shorten(t, SHAPE_TEXT_LIMIT);
            cut |= c;
            format!(" \"{t}\"")
        }
        None => String::new(),
    };
    let at = |[x, y]: [f64; 2]| format!("({x:.0}, {y:.0})");
    let [x, y, w, h] = shape.box_mm;
    let line = match shape.kind {
        ShapeKind::Arrow => {
            let from = quoted(shape.from_text.as_deref());
            let to = quoted(shape.to_text.as_deref());
            format!(
                "arrow from {}{from} to {}{to}",
                at(shape.from_mm.unwrap_or([x, y])),
                at(shape.to_mm.unwrap_or([x + w, y + h]))
            )
        }
        ShapeKind::Rect => {
            let inside = quoted(shape.text.as_deref());
            let inside = if inside.is_empty() {
                " (empty)".to_owned()
            } else {
                format!(" containing{inside}")
            };
            format!("rectangle {w:.0} × {h:.0} mm at {}{inside}", at([x, y]))
        }
        ShapeKind::Text => {
            let label = quoted(shape.label.as_deref());
            let label = if label.is_empty() {
                " \"\"".to_owned()
            } else {
                label
            };
            format!("note{label} at {}", at([x, y]))
        }
        ShapeKind::Pen => {
            let what = if shape.closed {
                "loop around"
            } else {
                "freehand stroke over"
            };
            let text = quoted(shape.text.as_deref());
            let text = if text.is_empty() {
                " empty space".to_owned()
            } else {
                text
            };
            format!("{what}{text}, {w:.0} × {h:.0} mm at {}", at([x, y]))
        }
    };
    let line = match shape.source.as_slice() {
        [] => line,
        hits => format!(
            "{line} → {}",
            hits.iter()
                .map(|h| source_ref(h, full))
                .collect::<Vec<_>>()
                .join(" / ")
        ),
    };
    (line, cut)
}

/// `12` or `12–14`.
fn line_range(start: u32, end: u32) -> String {
    if start == end {
        start.to_string()
    } else {
        format!("{start}–{end}")
    }
}

/// `chapter.typ:12–14 – "first line"`, with where the lines are now (they may
/// have moved or changed since the user commented) and how sure that is.
fn source_ref(hit: &SourceHit, full: bool) -> String {
    let snippet = if full {
        hit.snippet.clone()
    } else {
        shorten(&hit.snippet, SNIPPET_LIMIT).0
    };
    if hit.kind == RefKind::Package {
        let lines = line_range(hit.line_start, hit.line_end);
        return format!(
            "{}:{lines} (package – change the call in your document)",
            hit.file
        );
    }
    let was = line_range(hit.line_start, hit.line_end);
    let now = hit.now.unwrap_or(Now {
        status: Status::Exact,
        line_start: hit.line_start,
        line_end: hit.line_end,
    });
    let at = format!("{}:{}", hit.file, line_range(now.line_start, now.line_end));
    let shared = if hit.kind == RefKind::Shared {
        " (this text is shown elsewhere too, e.g. in a table of contents or header)"
    } else {
        ""
    };
    if hit.kind == RefKind::Generated {
        let note = match now.status {
            Status::Exact => String::new(),
            Status::Moved => format!(" (moved; was {was})"),
            Status::Edited => " (edited since the comment)".to_owned(),
            Status::Deleted => " (deleted since the comment)".to_owned(),
            Status::Uncertain => format!(" (uncertain – as of the comment; search for `{snippet}`)"),
        };
        return format!("generated by `{snippet}` at {at}{note}");
    }
    match now.status {
        Status::Exact => format!("{at} – \"{snippet}\"{shared}"),
        Status::Moved => format!("{at} (moved; was {was}) – \"{snippet}\"{shared}"),
        Status::Edited => format!("{at} (edited since the comment; was: \"{snippet}\")"),
        Status::Deleted => format!("{at} (deleted since the comment; was: \"{snippet}\")"),
        Status::Uncertain => format!("{at} (uncertain – as of the comment; search for: \"{snippet}\")"),
    }
}

fn write_sources(s: &mut String, item: &FeedbackItem, full: bool) {
    for hit in &item.source {
        let _ = writeln!(s, "Source: {}", source_ref(hit, full));
    }
    if item.source_more > 0 {
        let _ = writeln!(s, "Source: +{} more ranges", item.source_more);
    }
}

/// Whether any comment comes with a source location.
fn has_sources(items: &[FeedbackItem]) -> bool {
    items
        .iter()
        .any(|i| !i.source.is_empty() || i.shapes.iter().any(|s| !s.source.is_empty()))
}

fn save_png(b64: &str, id: &str, dir: &Path, overwrite: bool) -> Option<std::path::PathBuf> {
    let file = dir.join(format!("{}.png", sanitize(id)));
    if !overwrite && file.is_file() {
        return Some(file);
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    if !dir.is_dir() {
        std::fs::create_dir_all(dir).ok()?;
    }
    std::fs::write(&file, bytes).ok()?;
    Some(file)
}

/// Ids come from the UI; never let them escape the image directory.
fn sanitize(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::item;

    fn status() -> DocStatus {
        DocStatus {
            id: 1,
            path: Some("/d/a.pdf".into()),
            source: Some("/d/a.typ".into()),
            compile_error: None,
            compile_warning: None,
            version: 1,
            listeners: 0,
            agents: Vec::new(),
            pending: 0,
            current_page: 2,
            page_count: 5,
        }
    }

    fn joined(blocks: &[Value]) -> String {
        blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn empty_feedback_mentions_page_and_compile_error() {
        let mut st = status();
        st.compile_error = Some("error: boom".into());
        let out = feedback_content(&[], &st, Path::new("/nonexistent"));
        let t = out[0]["text"].as_str().unwrap();
        assert!(t.contains("page 2/5"));
        assert!(t.contains("does NOT compile") && t.contains("error: boom"));
    }

    #[test]
    fn long_texts_are_shortened_by_default_and_complete_on_request() {
        let mut it = item("c1");
        it.kind = FeedbackKind::Text;
        it.page = 3;
        it.quote = Some("word ".repeat(300));
        it.context = Some("before word word after".into());
        let compact = joined(&feedback_content(&[it.clone()], &status(), Path::new("/tmp")));
        assert!(compact.contains("[+"), "quote should be cut");
        assert!(compact.len() < 900, "{}", compact.len());
        assert!(!compact.contains("Page text around it"));
        assert!(compact.contains("get_comments"));

        let full = joined(&details_content(&[it], Path::new("/tmp")));
        assert!(full.matches("word").count() >= 300);
        assert!(full.contains("Page text around it: \"before word word after\""));
    }

    #[test]
    fn measurements_are_listed_with_their_scale() {
        let mut it = item("c4");
        it.kind = FeedbackKind::Area;
        it.page = 2;
        it.comment = "should be 4 m".into();
        it.measurements = vec![
            "scale 1:100, values in m".into(),
            "length 4.2 m, from (10, 20) to (52, 20) mm".into(),
        ];
        let out = joined(&feedback_content(&[it], &status(), Path::new("/tmp")));
        assert!(out.contains("## [c4] page 2 · measurement"));
        assert!(out.contains("Measurements (drawn in blue on the screenshot; scale 1:100, values in m;"));
        assert!(out.contains("- length 4.2 m, from (10, 20) to (52, 20) mm"));
        assert!(out.contains("should be 4 m"));
    }

    #[test]
    fn measurements_deserialize_from_the_viewer() {
        let json = r#"{"id":"c1","kind":"area","page":1,"comment":"x","measurements":["scale 1:1, values in mm","angle 90° at (0, 0) mm"]}"#;
        let it: FeedbackItem = serde_json::from_str(json).unwrap();
        assert_eq!(it.measurements.len(), 2);
    }

    #[test]
    fn area_comments_send_the_preview_unless_details_are_requested() {
        let dir = tempfile::tempdir().unwrap();
        let mut area = item("c2");
        area.kind = FeedbackKind::Area;
        area.rect = Some([0.1, 0.2, 0.3, 0.4]);
        area.area_text = Some("  Hello ".into());
        area.image = Some(base64::engine::general_purpose::STANDARD.encode(b"FULL"));
        area.preview = Some(base64::engine::general_purpose::STANDARD.encode(b"SMALL"));

        let out = feedback_content(&[area.clone()], &status(), dir.path());
        assert!(
            out[0]["text"]
                .as_str()
                .unwrap()
                .starts_with("1 comment(s) on /d/a.typ")
        );
        let image = out.iter().find(|b| b["type"] == "image").unwrap();
        assert_eq!(image["data"], area.preview.clone().unwrap());
        assert!(joined(&out).contains("\"Hello\""));
        assert!(!joined(&out).contains("x=0.100"), "coordinates only on request");
        assert!(dir.path().join("c2.png").exists(), "full image saved to disk");

        let full = details_content(&[area.clone()], dir.path());
        let image = full.iter().find(|b| b["type"] == "image").unwrap();
        assert_eq!(image["data"], area.image.unwrap());
        assert!(joined(&full).contains("x=0.100 y=0.200"));
    }

    #[test]
    fn shortens_at_word_boundaries() {
        assert_eq!(shorten("short", 10), ("short".into(), false));
        let (s, cut) = shorten("alpha beta gamma delta", 12);
        assert!(cut);
        assert_eq!(s, "alpha beta … [+12 chars]");
        let (s, _) = shorten("ääääääääää", 4); // multi-byte safe
        assert!(s.starts_with("ääää"));
        // multibyte whitespace (&nbsp;) in the first half must not be mistaken for second half
        let (s, cut) = shorten("ää\u{a0}bbbbbbbbbb", 8);
        assert!(cut);
        assert!(s.starts_with("ää\u{a0}bbbbb"));
    }

    #[test]
    fn details_content_reuses_cached_png_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut area = item("c8");
        area.kind = FeedbackKind::Area;
        area.image = Some(base64::engine::general_purpose::STANDARD.encode(b"FULL"));
        feedback_content(&[area.clone()], &status(), dir.path());
        let file = dir.path().join("c8.png");
        assert_eq!(std::fs::read(&file).unwrap(), b"FULL");
        // Overwrite disk file with sentinel to prove Detail::Full reuses it without rewriting
        std::fs::write(&file, b"CACHED").unwrap();
        let _ = details_content(&[area], dir.path());
        assert_eq!(std::fs::read(&file).unwrap(), b"CACHED");
    }

    proptest::proptest! {
        #[test]
        fn shorten_never_panics_on_arbitrary_unicode(s in "\\PC{0,300}", limit in 1usize..100) {
            let (out, cut) = shorten(&s, limit);
            if cut {
                proptest::prop_assert!(out.contains("… [+"));
            } else {
                proptest::prop_assert_eq!(out, s);
            }
        }

        #[test]
        fn sanitize_stays_within_directory_and_length(id in "\\PC{0,200}") {
            let clean = sanitize(&id);
            proptest::prop_assert!(clean.len() <= 64);
            proptest::prop_assert!(!clean.contains('/') && !clean.contains('\\') && !clean.contains(".."));
        }
    }

    #[test]
    fn compile_errors_are_capped() {
        let note = compile_note(Some(&"x".repeat(5000)));
        assert!(note.len() < 1700);
    }

    #[test]
    fn image_ids_cannot_escape_directory() {
        assert_eq!(sanitize("../../etc/passwd"), "etcpasswd");
        assert_eq!(sanitize("c-1_x"), "c-1_x");
    }

    fn shape(kind: ShapeKind) -> FeedbackShape {
        FeedbackShape {
            kind,
            box_mm: [20.0, 30.0, 60.0, 40.0],
            from_mm: None,
            to_mm: None,
            closed: false,
            text: None,
            from_text: None,
            to_text: None,
            label: None,
            source: Vec::new(),
        }
    }

    fn hit(file: &str, lines: (u32, u32), kind: RefKind, snippet: &str) -> SourceHit {
        SourceHit {
            file: file.into(),
            path: None,
            kind,
            line_start: lines.0,
            line_end: lines.1,
            byte_start: 0,
            byte_end: 1,
            snippet: snippet.into(),
            hash: 0,
            now: None,
        }
    }

    #[test]
    fn source_locations_are_listed_under_the_header() {
        let dir = tempfile::tempdir().unwrap();
        let mut it = item("c4");
        it.kind = FeedbackKind::Text;
        it.page = 1;
        it.quote = Some("tiles".into());
        it.source = vec![
            hit(
                "chapter.typ",
                (12, 14),
                RefKind::Exact,
                "The tiles are laid diagonally.",
            ),
            hit("main.typ", (3, 3), RefKind::Shared, "= Introduction"),
            hit(
                "refs.typ",
                (2, 2),
                RefKind::Generated,
                "#bibliography(\"refs.bib\")",
            ),
        ];
        it.source_more = 2;
        let mut arrow = shape(ShapeKind::Arrow);
        arrow.source = vec![hit(
            "@preview/cetz:0.4.2/src/draw.typ",
            (40, 40),
            RefKind::Package,
            "x",
        )];
        let mut sketch = item("c5");
        sketch.kind = FeedbackKind::Area;
        sketch.page = 1;
        sketch.shapes = vec![arrow];
        let t = joined(&feedback_content(&[it, sketch], &status(), dir.path()));
        assert!(
            t.contains(
                "## [c4] page 1 · text\nSource: chapter.typ:12–14 – \"The tiles are laid diagonally.\"\n"
            ),
            "{t}"
        );
        assert!(
            t.contains("Source: main.typ:3 – \"= Introduction\" (this text is shown elsewhere too"),
            "{t}"
        );
        assert!(
            t.contains("Source: generated by `#bibliography(\"refs.bib\")` at refs.typ:2"),
            "{t}"
        );
        assert!(t.contains("Source: +2 more ranges"), "{t}");
        assert!(
            t.contains("→ @preview/cetz:0.4.2/src/draw.typ:40 (package – change the call in your document)"),
            "{t}"
        );
        assert!(t.contains("work bottom-up within a file"), "{t}");
    }

    #[test]
    fn source_lines_say_where_they_are_now() {
        let dir = tempfile::tempdir().unwrap();
        let now = |status, a, b| {
            Some(Now {
                status,
                line_start: a,
                line_end: b,
            })
        };
        let mut it = item("c9");
        it.kind = FeedbackKind::Text;
        it.page = 1;
        let mut moved = hit(
            "chapter.typ",
            (118, 120),
            RefKind::Exact,
            "Die Fliesen werden diagonal verlegt.",
        );
        moved.now = now(Status::Moved, 131, 133);
        let mut edited = hit("chapter.typ", (140, 140), RefKind::Exact, "Fugen grau.");
        edited.now = now(Status::Edited, 152, 153);
        let mut deleted = hit("chapter.typ", (160, 160), RefKind::Exact, "Alter Satz.");
        deleted.now = now(Status::Deleted, 170, 170);
        let mut unsure = hit("chapter.typ", (5, 5), RefKind::Exact, "]");
        unsure.now = now(Status::Uncertain, 5, 5);
        let mut generated = hit("main.typ", (12, 12), RefKind::Generated, "#outline()");
        generated.now = now(Status::Moved, 14, 14);
        it.source = vec![moved, edited, deleted, unsure, generated];
        let t = joined(&feedback_content(&[it], &status(), dir.path()));
        for line in [
            "Source: chapter.typ:131–133 (moved; was 118–120) – \"Die Fliesen werden diagonal verlegt.\"",
            "Source: chapter.typ:152–153 (edited since the comment; was: \"Fugen grau.\")",
            "Source: chapter.typ:170 (deleted since the comment; was: \"Alter Satz.\")",
            "Source: chapter.typ:5 (uncertain – as of the comment; search for: \"]\")",
            "Source: generated by `#outline()` at main.typ:14 (moved; was 12)",
        ] {
            assert!(t.contains(line), "missing {line:?} in {t}");
        }
    }

    #[test]
    fn no_source_hint_without_sources() {
        let dir = tempfile::tempdir().unwrap();
        let t = joined(&feedback_content(&[item("c1")], &status(), dir.path()));
        assert!(!t.contains("Source"), "{t}");
    }

    #[test]
    fn sketches_are_described_shape_by_shape() {
        let dir = tempfile::tempdir().unwrap();
        let mut it = item("c7");
        it.kind = FeedbackKind::Area;
        it.page = 2;
        it.image = Some(base64::engine::general_purpose::STANDARD.encode(b"SKETCH"));
        it.clean = Some(base64::engine::general_purpose::STANDARD.encode(b"CLEAN"));
        let mut arrow = shape(ShapeKind::Arrow);
        arrow.from_mm = Some([21.0, 30.0]);
        arrow.to_mm = Some([189.0, 149.0]);
        arrow.from_text = Some("Figure 3".into());
        arrow.to_text = Some("Section 2.1".into());
        let mut loop_ = shape(ShapeKind::Pen);
        loop_.closed = true;
        loop_.text = Some("Q3 revenue ".repeat(20));
        let mut note = shape(ShapeKind::Text);
        note.label = Some("bigger".into());
        it.shapes = vec![arrow, shape(ShapeKind::Rect), loop_, note];

        let out = feedback_content(&[it.clone()], &status(), dir.path());
        let t = joined(&out);
        assert!(t.contains("## [c7] page 2 · sketch"), "{t}");
        assert!(
            t.contains(r#"- arrow from (21, 30) "Figure 3" to (189, 149) "Section 2.1""#),
            "{t}"
        );
        assert!(t.contains("- rectangle 60 × 40 mm at (20, 30) (empty)"), "{t}");
        assert!(t.contains("- loop around \"Q3 revenue"), "{t}");
        assert!(t.contains("- note \"bigger\" at (20, 30)"), "{t}");
        assert!(t.contains("[+"), "long shape text is shortened: {t}");
        assert_eq!(out.iter().filter(|b| b["type"] == "image").count(), 1);
        assert!(dir.path().join("c7-clean.png").exists());

        let full = details_content(&[it], dir.path());
        let images: Vec<_> = full.iter().filter(|b| b["type"] == "image").collect();
        assert_eq!(images.len(), 2, "with and without the sketch");
        assert!(!joined(&full).contains("[+"));
    }

    #[test]
    fn sketch_shapes_deserialize_from_the_viewer() {
        let json = r#"{"id":"c1","kind":"area","page":1,"comment":"x","shapes":[
            {"type":"arrow","boxMm":[1,2,3,4],"fromMm":[1,2],"toMm":[4,6],"toText":"Hi"},
            {"type":"pen","boxMm":[0,0,9,9],"closed":true},
            {"type":"text","boxMm":[5,5,20,4],"label":"bigger"}]}"#;
        let it: FeedbackItem = serde_json::from_str(json).unwrap();
        assert_eq!(it.shapes.len(), 3);
        assert_eq!(it.shapes[2].kind, ShapeKind::Text);
        assert_eq!(it.shapes[2].label.as_deref(), Some("bigger"));
        assert_eq!(it.shapes[0].kind, ShapeKind::Arrow);
        assert_eq!(it.shapes[0].to_text.as_deref(), Some("Hi"));
        assert!(it.shapes[1].closed);
    }
}
