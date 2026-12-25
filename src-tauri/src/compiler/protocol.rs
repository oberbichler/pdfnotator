//! Messages between the app and its Typst worker processes: one JSON object
//! per line on the worker's stdin (requests) and stdout (events).

use std::hash::Hasher;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// App → worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
pub enum Request {
    /// First message: what to compile and where revision PDFs go.
    #[serde(rename_all = "camelCase")]
    Open {
        main: PathBuf,
        root: PathBuf,
        rev_dir: PathBuf,
        /// Files to watch before the first compile (after a restart).
        #[serde(default)]
        deps_hint: Vec<PathBuf>,
        /// Compile right away, or only after the first change of `deps_hint`.
        compile_now: bool,
    },
    /// Keep only these compiles (and the newest); drop the others' PDFs.
    Keep { seqs: Vec<u64> },
    /// Find the source of something on a page of compile `seq`.
    Map(MapRequest),
}

/// A position query on one page of one compile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapRequest {
    /// Echoed in the answer.
    pub id: u64,
    pub seq: u64,
    /// 1-based.
    pub page: u32,
    /// Width / height of the page as the viewer showed it; a mismatch means
    /// the viewer showed something else and nothing is reported.
    #[serde(default)]
    pub aspect: Option<f64>,
    pub query: Query,
}

/// Coordinates are normalised to the page (0..1, top-left origin).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Query {
    /// Line boxes of a text selection.
    Text { rects: Vec<[f64; 4]> },
    /// What lies (mostly) inside a rectangle; `largest` keeps only the
    /// biggest range (sketch shapes).
    Area {
        rect: [f64; 4],
        #[serde(default)]
        largest: bool,
    },
    /// What lies under a point.
    Point { at: [f64; 2] },
}

/// How a source location relates to what the user marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RefKind {
    /// The marked text/element comes from exactly here.
    Exact,
    /// Here, but the same text is shown elsewhere too (table of contents,
    /// running header, …): the user may mean one of the copies.
    Shared,
    /// Produced by this code (numbering, bibliography, generated text).
    Generated,
    /// Inside a downloaded package: change the call in the document instead.
    Package,
}

/// One source range found for a query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceHit {
    pub file: String,
    /// Absolute path of an editable file.
    #[serde(default)]
    pub path: Option<PathBuf>,
    pub kind: RefKind,
    /// 1-based, inclusive.
    pub line_start: u32,
    pub line_end: u32,
    /// Byte range in the file as compiled.
    pub byte_start: usize,
    pub byte_end: usize,
    /// The first line of the range, trimmed.
    pub snippet: String,
    /// Fingerprint of the file content as compiled.
    pub hash: u64,
    /// Where the lines are in the current file (filled in when delivered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<crate::anchors::Now>,
}

/// The source hits for one lookup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mapping {
    pub hits: Vec<SourceHit>,
    /// Ranges left out.
    pub more: u32,
    /// Content of the hit files as compiled, by fingerprint.
    pub texts: std::collections::BTreeMap<u64, String>,
}

/// A file a compilation read, with the fingerprint of the content it used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dep {
    pub path: PathBuf,
    pub hash: u64,
}

/// Worker → app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "camelCase")]
pub enum Event {
    /// A compilation starts.
    Compiling,
    /// A watched file changed (also sent while a compilation runs).
    Changed,
    /// A compilation finished. `seq` counts compiles of this worker.
    Compiled {
        seq: u64,
        ok: bool,
        /// Revision PDF (only when `ok`).
        #[serde(default)]
        pdf: Option<PathBuf>,
        #[serde(default)]
        errors: Vec<String>,
        #[serde(default)]
        warnings: Vec<String>,
        #[serde(default)]
        deps: Vec<Dep>,
    },
    /// Answer to [`Request::Map`] (empty when nothing reliable was found).
    Mapped {
        id: u64,
        hits: Vec<SourceHit>,
        /// Ranges left out (only the first few are reported).
        more: u32,
        /// Content of the hit files as compiled, by fingerprint (for following
        /// the lines through later edits). A list: integer map keys do not
        /// survive serde's tagged enums.
        #[serde(default)]
        texts: Vec<(u64, String)>,
    },
}

/// Fingerprint of file content as Typst sees it (a leading UTF-8 BOM is ignored).
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut h = std::hash::DefaultHasher::new();
    h.write(bytes);
    h.finish()
}

/// Write one message as a JSON line.
pub fn send<T: Serialize>(out: &mut (impl Write + ?Sized), msg: &T) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// Read the next message; `None` at end of input. Malformed lines are skipped.
pub fn recv<T: DeserializeOwned>(input: &mut impl BufRead) -> Option<T> {
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if let Ok(msg) = serde_json::from_str(line.trim_end()) {
            return Some(msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_bom() {
        assert_eq!(fingerprint(b"\xEF\xBB\xBFa"), fingerprint(b"a"));
        assert_ne!(fingerprint(b"a"), fingerprint(b"b"));
    }

    #[test]
    #[allow(clippy::naive_bytecount)]
    fn messages_roundtrip() {
        let reqs = vec![
            Request::Open {
                main: "/p/main.typ".into(),
                root: "/p".into(),
                rev_dir: "/c".into(),
                deps_hint: vec!["/p/a.typ".into()],
                compile_now: true,
            },
            Request::Keep { seqs: vec![1, 2] },
            Request::Map(MapRequest {
                id: 4,
                seq: 2,
                page: 1,
                aspect: Some(0.7),
                query: Query::Area {
                    rect: [0.1, 0.2, 0.3, 0.4],
                    largest: true,
                },
            }),
        ];
        let evs = vec![
            Event::Compiling,
            Event::Changed,
            Event::Compiled {
                seq: 3,
                ok: false,
                pdf: None,
                errors: vec!["a.typ:1:1: error: x\n  hint: y".into()],
                warnings: vec![],
                deps: vec![Dep {
                    path: "/p/a.typ".into(),
                    hash: 7,
                }],
            },
            Event::Mapped {
                id: 4,
                hits: vec![SourceHit {
                    file: "a.typ".into(),
                    path: Some("/p/a.typ".into()),
                    kind: RefKind::Exact,
                    line_start: 3,
                    line_end: 4,
                    byte_start: 10,
                    byte_end: 20,
                    snippet: "Hello".into(),
                    hash: 9,
                    now: None,
                }],
                more: 0,
                texts: vec![(9, "Hello".to_owned())],
            },
        ];
        let mut buf = Vec::new();
        for r in &reqs {
            send(&mut buf, r).unwrap();
        }
        for e in &evs {
            send(&mut buf, e).unwrap();
        }
        assert_eq!(buf.iter().filter(|&&b| b == b'\n').count(), 7);
        let mut input = std::io::Cursor::new(buf);
        for r in &reqs {
            assert_eq!(&recv::<Request>(&mut input).unwrap(), r);
        }
        for e in &evs {
            assert_eq!(&recv::<Event>(&mut input).unwrap(), e);
        }
        assert!(recv::<Event>(&mut input).is_none());
    }
}
