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
        ];
        let mut buf = Vec::new();
        for r in &reqs {
            send(&mut buf, r).unwrap();
        }
        for e in &evs {
            send(&mut buf, e).unwrap();
        }
        assert_eq!(buf.iter().filter(|&&b| b == b'\n').count(), 5);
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
