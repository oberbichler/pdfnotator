//! Path handling for documents passed in by agents and the CLI.

use std::path::{Path, PathBuf};

/// Kind of document the viewer can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    /// A Typst source file — compiled by pdfnotator itself.
    Typst,
    /// A ready-made PDF — only watched for changes.
    Pdf,
}

/// Normalise a user/agent supplied path: trims whitespace, turns `file://`
/// URLs into paths, expands a leading `~` and requires the result to be absolute.
pub fn normalize(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    let decoded;
    let raw = match raw.strip_prefix("file://") {
        Some(url) => {
            // `file://localhost/…` = `file:///…`; percent escapes (`%20`) are decoded
            let url = url.strip_prefix("localhost").unwrap_or(url);
            decoded = percent_decode(url)?;
            // `file:///C:/x` → `C:/x` on Windows
            let bytes = decoded.as_bytes();
            if cfg!(windows) && bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':' {
                &decoded[1..]
            } else {
                decoded.as_str()
            }
        }
        None => raw,
    };
    if raw.is_empty() {
        return Err("path is empty".into());
    }
    let mut path = PathBuf::from(raw);
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = home_dir()
    {
        path = home.join(rest);
    }
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {raw}"));
    }
    Ok(path)
}

fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3).ok_or("invalid file URL")?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| "invalid file URL")?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid file URL".into())
}

/// Decide how to treat a document based on its extension.
pub fn kind_of(path: &Path) -> Result<DocKind, String> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("typ") => Ok(DocKind::Typst),
        Some("pdf") => Ok(DocKind::Pdf),
        _ => Err(format!(
            "unsupported file type (expected .typ or .pdf): {}",
            path.display()
        )),
    }
}

/// Marker file: the user closed pdfnotator (port `port`). While it exists the
/// stdio bridge does not restart the app for a waiting agent; only `open_pdf`
/// does. The app removes it when it starts.
pub fn closed_marker(port: u16) -> PathBuf {
    std::env::temp_dir().join(format!("pdfnotator-{port}.closed"))
}

/// Did the user close pdfnotator (see [`closed_marker`])?
pub fn closed_by_user(port: u16) -> bool {
    closed_marker(port).exists()
}

/// Lock file serialising on-demand viewer launches across `--mcp` bridge processes.
pub fn launch_lock(port: u16) -> PathBuf {
    std::env::temp_dir().join(format!("pdfnotator-{port}.launch.lock"))
}

/// Resolve CLI arguments relative to the current directory.
pub fn absolutize(raw: &str) -> String {
    std::fs::canonicalize(raw).map_or_else(|_| raw.to_owned(), |p| p.display().to_string())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_relative_and_empty_paths() {
        assert!(normalize("doc.pdf").unwrap_err().contains("absolute"));
        assert!(normalize("   ").unwrap_err().contains("empty"));
    }

    #[cfg(unix)]
    #[test]
    fn strips_file_scheme_and_whitespace() {
        assert_eq!(
            normalize("  file:///tmp/a.pdf \n").unwrap(),
            PathBuf::from("/tmp/a.pdf")
        );
    }

    #[cfg(unix)]
    #[test]
    fn decodes_file_urls() {
        assert_eq!(
            normalize("file:///tmp/My%20Docs/%C3%BCber.typ").unwrap(),
            PathBuf::from("/tmp/My Docs/über.typ")
        );
        assert_eq!(
            normalize("file://localhost/tmp/a.pdf").unwrap(),
            PathBuf::from("/tmp/a.pdf")
        );
        assert!(normalize("file:///tmp/%zz.pdf").is_err());
        // a plain path keeps its percent signs
        assert_eq!(
            normalize("/tmp/100%.pdf").unwrap(),
            PathBuf::from("/tmp/100%.pdf")
        );
    }

    #[cfg(unix)]
    #[test]
    fn expands_home() {
        let home = home_dir().unwrap();
        assert_eq!(normalize("~/x/a.typ").unwrap(), home.join("x/a.typ"));
    }

    #[test]
    fn detects_kind_case_insensitively() {
        assert_eq!(kind_of(Path::new("/a/b.TYP")).unwrap(), DocKind::Typst);
        assert_eq!(kind_of(Path::new("/a/b.pdf")).unwrap(), DocKind::Pdf);
        assert!(kind_of(Path::new("/a/b.docx")).is_err());
        assert!(kind_of(Path::new("/a/b")).is_err());
    }
}
