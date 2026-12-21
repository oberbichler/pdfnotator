//! Typst compilation inside pdfnotator: the [`world`] the compiler reads
//! from and the package [`downloader`].

pub mod client;
mod downloader;
pub mod protocol;
pub mod worker;
pub mod world;

#[cfg(test)]
mod tests {
    use super::world::ProjectWorld;

    #[test]
    fn compiles_the_example_report() {
        let main = std::fs::canonicalize("../examples/report.typ").unwrap();
        let root = main.parent().unwrap().to_path_buf();
        let mut world = ProjectWorld::new(&main, &root).unwrap();
        let out = world.compile();
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        let doc = out.document.unwrap();
        assert!(!doc.pages().is_empty());
        let pdf = typst_pdf::pdf(&doc, &typst_pdf::PdfOptions::default()).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        assert!(out.dependencies.iter().any(|d| d.path == main && d.hash != 0));
    }

    #[test]
    fn errors_carry_file_line_and_column() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("main.typ"), "= Hi\n#include \"part.typ\"\n").unwrap();
        std::fs::write(root.join("part.typ"), "ok\n#foo(\n").unwrap();
        let mut world = ProjectWorld::new(&root.join("main.typ"), &root).unwrap();
        let out = world.compile();
        assert!(out.document.is_none());
        assert!(out.errors[0].starts_with("part.typ:2:"), "{:?}", out.errors);
        assert!(out.errors[0].contains("error:"), "{:?}", out.errors);
    }
}
