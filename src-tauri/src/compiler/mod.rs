//! Typst compilation inside pdfnotator: the [`world`] the compiler reads
//! from and the package [`downloader`].

pub mod client;
mod downloader;
pub mod locate;
pub mod protocol;
pub mod worker;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// This process's folder for revision PDFs (below the temp folder).
///
/// Each running app holds a lock on `<pid>/.lock`; folders whose lock can be
/// taken belong to an app that is gone (crashed or killed) and are removed.
pub fn revisions_dir() -> &'static Path {
    static DIR: OnceLock<(PathBuf, Option<File>)> = OnceLock::new();
    let (dir, _lock) = DIR.get_or_init(|| {
        let base = std::env::temp_dir().join("pdfnotator-revisions");
        sweep(&base);
        let dir = base.join(std::process::id().to_string());
        let _ = std::fs::create_dir_all(&dir);
        let lock = File::create(dir.join(".lock"))
            .ok()
            .filter(|f| f.try_lock().is_ok());
        (dir, lock)
    });
    dir
}

/// Remove folders of apps that no longer run.
fn sweep(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let own = std::process::id().to_string();
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy() == own || !path.is_dir() {
            continue;
        }
        let abandoned = match File::open(path.join(".lock")) {
            Ok(f) => f.try_lock().is_ok(),
            // older layouts or a folder without a lock: nobody owns it
            Err(_) => true,
        };
        if abandoned {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}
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
    fn abandoned_revision_folders_are_swept() {
        let base = tempfile::tempdir().unwrap();
        let live = base.path().join("1");
        let dead = base.path().join("2");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&dead).unwrap();
        let held = std::fs::File::create(live.join(".lock")).unwrap();
        held.try_lock().unwrap();
        std::fs::File::create(dead.join(".lock")).unwrap();
        super::sweep(base.path());
        assert!(live.exists(), "a running app keeps its folder");
        assert!(!dead.exists(), "a gone app's folder is removed");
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
