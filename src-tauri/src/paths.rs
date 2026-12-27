//! Path handling for documents passed in by agents and the CLI; the generic
//! parts come from notator-core.

use std::path::Path;

pub use notator_core::paths::{absolutize, normalize};

/// Kind of document the viewer can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    /// A Typst source file — compiled by pdfnotator itself.
    Typst,
    /// A ready-made PDF — only watched for changes.
    Pdf,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_kind_case_insensitively() {
        assert_eq!(kind_of(Path::new("/a/b.TYP")).unwrap(), DocKind::Typst);
        assert_eq!(kind_of(Path::new("/a/b.pdf")).unwrap(), DocKind::Pdf);
        assert!(kind_of(Path::new("/a/b.docx")).is_err());
        assert!(kind_of(Path::new("/a/b")).is_err());
    }
}
