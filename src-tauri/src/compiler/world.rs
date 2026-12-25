//! The Typst [`World`]: project files, packages, fonts and the current date.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use typst::diag::{FileResult, Severity, SourceDiagnostic, Warned};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World, WorldExt};
use typst_kit::datetime::Time;
use typst_kit::files::{FileStore, FsRoot, SystemFiles};
use typst_kit::fonts::FontStore;
use typst_kit::packages::{FsPackages, SystemPackages, UniversePackages};
use typst_layout::PagedDocument;

use super::downloader::HttpDownloader;
use super::protocol::{Dep, fingerprint};

/// Fonts are searched once per process and shared.
fn fonts() -> &'static FontStore {
    static FONTS: OnceLock<FontStore> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut store = FontStore::new();
        if std::env::var_os("TYPST_IGNORE_SYSTEM_FONTS").is_none_or(|v| v.is_empty()) {
            store.extend(typst_kit::fonts::system());
        }
        if let Some(paths) = std::env::var_os("TYPST_FONT_PATHS") {
            for dir in std::env::split_paths(&paths) {
                store.extend(typst_kit::fonts::scan(&dir));
            }
        }
        store.extend(typst_kit::fonts::embedded());
        store
    })
}

fn library() -> &'static LazyHash<Library> {
    static LIBRARY: OnceLock<LazyHash<Library>> = OnceLock::new();
    LIBRARY.get_or_init(|| LazyHash::new(Library::default()))
}

fn packages() -> SystemPackages {
    let env_dir = |name: &str| std::env::var_os(name).map(FsPackages::new);
    SystemPackages::from_parts(
        env_dir("TYPST_PACKAGE_PATH").or_else(FsPackages::system_data),
        env_dir("TYPST_PACKAGE_CACHE_PATH").or_else(FsPackages::system_cache),
        UniversePackages::new(HttpDownloader::new()),
    )
}

/// One project: a main `.typ` file below a root directory.
pub struct ProjectWorld {
    root: PathBuf,
    main: FileId,
    files: FileStore<SystemFiles>,
    time: Time,
}

impl std::fmt::Debug for ProjectWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectWorld")
            .field("root", &self.root)
            .field("main", &self.main)
            .finish_non_exhaustive()
    }
}

/// Result of [`ProjectWorld::compile`].
#[derive(Debug)]
pub struct Compiled {
    /// The document, if there were no errors.
    pub document: Option<Arc<PagedDocument>>,
    /// Errors (when `document` is `None`) and warnings, formatted one per line.
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    /// Files read during this compilation with the fingerprint of the content
    /// Typst used (project and `@local` files only; downloaded packages are
    /// not watched).
    pub dependencies: Vec<Dep>,
    /// The `.typ` sources of this compilation (also of packages), as Typst
    /// read them – kept with the document for mapping positions back.
    pub sources: Sources,
}

/// Sources of one compilation by file, with what the agent is shown for each.
#[derive(Debug, Clone, Default)]
pub struct Sources {
    pub files: HashMap<FileId, SourceFile>,
}

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub source: Source,
    /// Relative to the root for project files, absolute for `@local`
    /// packages, `@ns/name:version/file` for other packages.
    pub display: String,
    /// Absolute path of an editable file (project or `@local`).
    pub path: Option<PathBuf>,
    /// From a downloaded package: not to be edited.
    pub package: bool,
}

/// Most diagnostics reported per compile.
const MAX_ERRORS: usize = 10;
const MAX_WARNINGS: usize = 5;

impl ProjectWorld {
    /// `main` must lie inside `root` (both canonical).
    pub fn new(main: &Path, root: &Path) -> Result<Self, String> {
        let vpath = VirtualPath::virtualize(root, main)
            .map_err(|_| format!("{} is not inside the root {}", main.display(), root.display()))?;
        let main = RootedPath::new(VirtualRoot::Project, vpath).intern();
        let files = FileStore::new(SystemFiles::new(FsRoot::new(root.to_path_buf()), packages()));
        Ok(Self {
            root: root.to_path_buf(),
            main,
            files,
            time: Time::system(),
        })
    }

    /// Compile the project from the current files on disk.
    pub fn compile(&mut self) -> Compiled {
        self.files.reset();
        self.time.reset();
        let Warned { output, warnings } = typst::compile::<PagedDocument>(self);
        let warnings = warnings
            .iter()
            .take(MAX_WARNINGS)
            .map(|d| self.format(d))
            .collect();
        let (document, errors) = match output {
            Ok(doc) => (Some(Arc::new(doc)), Vec::new()),
            Err(errors) => (
                None,
                errors.iter().take(MAX_ERRORS).map(|d| self.format(d)).collect(),
            ),
        };
        let dependencies = self.dependencies();
        let sources = self.sources();
        comemo::evict(10);
        Compiled {
            document,
            errors,
            warnings,
            dependencies,
            sources,
        }
    }

    /// Absolute path of a file id (packages resolve to their cache folder).
    pub fn path_of(&self, id: FileId) -> Option<PathBuf> {
        self.files.loader().resolve(id).ok()
    }

    /// Absolute path of the main file.
    pub fn main_path(&self) -> Option<PathBuf> {
        self.path_of(self.main)
    }

    /// Path as shown to the agent: relative to the root for project files,
    /// `@ns/name:version/file` for packages.
    pub fn display_path(id: FileId) -> String {
        let vpath = id.vpath().get_without_slash();
        match id.root() {
            VirtualRoot::Project => vpath.to_owned(),
            VirtualRoot::Package(spec) => format!("{spec}/{vpath}"),
        }
    }

    fn dependencies(&mut self) -> Vec<Dep> {
        let ids: Vec<FileId> = {
            let (_, ids) = self.files.dependencies();
            ids.filter(|id| match id.root() {
                VirtualRoot::Project => true,
                VirtualRoot::Package(spec) => spec.namespace == "local",
            })
            .collect()
        };
        let mut out: Vec<Dep> = ids
            .into_iter()
            .filter_map(|id| {
                let path = self.files.loader().resolve(id).ok()?;
                // missing files are dependencies too: creating them must recompile
                let hash = self.files.file(id).map_or(0, |b| fingerprint(&b));
                Some(Dep { path, hash })
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out.dedup_by(|a, b| a.path == b.path);
        out
    }

    fn sources(&mut self) -> Sources {
        let ids: Vec<FileId> = {
            let (_, ids) = self.files.dependencies();
            ids.filter(|id| {
                id.vpath()
                    .get_without_slash()
                    .rsplit('.')
                    .next()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("typ"))
            })
            .collect()
        };
        let files = ids
            .into_iter()
            .filter_map(|id| {
                let source = self.files.source(id).ok()?;
                let local = matches!(id.root(), VirtualRoot::Package(spec) if spec.namespace == "local");
                let package = matches!(id.root(), VirtualRoot::Package(_)) && !local;
                let path = (!package).then(|| self.path_of(id)).flatten();
                let display = match (&path, local) {
                    (Some(p), true) => p.display().to_string(),
                    _ => Self::display_path(id),
                };
                Some((
                    id,
                    SourceFile {
                        source,
                        display,
                        path,
                        package,
                    },
                ))
            })
            .collect();
        Sources { files }
    }

    /// `file:line:col: error: message` plus indented `hint:` lines.
    fn format(&self, diag: &SourceDiagnostic) -> String {
        let kind = match diag.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let location = diag.span.id().and_then(|id| {
            let range = self.range(diag.span)?;
            let source = self.source(id).ok()?;
            let (line, col) = source.lines().byte_to_line_column(range.start)?;
            Some(format!("{}:{}:{}: ", Self::display_path(id), line + 1, col + 1))
        });
        let mut out = format!("{}{kind}: {}", location.unwrap_or_default(), diag.message);
        for hint in &diag.hints {
            out.push_str("\n  hint: ");
            out.push_str(&hint.v);
        }
        out
    }
}

impl World for ProjectWorld {
    fn library(&self) -> &LazyHash<Library> {
        library()
    }

    fn book(&self) -> &LazyHash<FontBook> {
        fonts().book()
    }

    fn main(&self) -> FileId {
        self.main
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        self.files.source(id)
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.files.file(id)
    }

    fn font(&self, index: usize) -> Option<Font> {
        fonts().font(index)
    }

    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        self.time.today(offset)
    }
}
