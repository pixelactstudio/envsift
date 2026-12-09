//! Static scanner: finds every env var mention in code and config.
//!
//! [`scan`] walks a project in parallel with the `ignore` crate (respecting `.gitignore` and
//! skipping dependency and build folders) and runs the extractor for each file's language.
//! [`scan_source`] does the same for one file already in memory.

mod extract;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use ignore::{DirEntry, WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};

pub use extract::Language;

/// Files larger than this are skipped by default.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Folders that are never scanned: dependencies, build output, caches and virtualenvs.
pub const SKIP_DIRS: &[&str] = &[
    ".git",
    ".next",
    ".nuxt",
    ".output",
    ".svelte-kit",
    ".turbo",
    ".venv",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "target",
    "vendor",
    "venv",
];

/// Where a usage runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageContext {
    /// Server code: API routes, server components, backends.
    Server,
    /// Code shipped to the browser.
    Client,
    /// Build time: bundler config, Docker `ARG`, CI workflows, `env!`.
    Build,
    /// Deployment or runtime config: compose, Kubernetes, wrangler, Laravel config.
    Config,
    /// Not known, for example a shell script.
    Unknown,
}

impl UsageContext {
    /// Lowercase name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Client => "client",
            Self::Build => "build",
            Self::Config => "config",
            Self::Unknown => "unknown",
        }
    }
}

/// One mention of an env var.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Variable name.
    pub variable: String,
    /// File relative to the project root, with `/` separators.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// Language or file kind, for example `typescript` or `dockerfile`.
    pub language: String,
    /// Where the code runs.
    pub context: UsageContext,
}

/// Options for [`scan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    /// Files larger than this many bytes are skipped.
    pub max_file_bytes: u64,
    /// Worker threads; 0 picks a number from the available CPUs.
    pub threads: usize,
    /// Whether `.gitignore` and `.ignore` files are respected.
    pub respect_gitignore: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            max_file_bytes: MAX_FILE_BYTES,
            threads: 0,
            respect_gitignore: true,
        }
    }
}

/// What [`scan`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    /// Usages sorted by file, line and variable.
    pub usages: Vec<Usage>,
    /// Number of files read.
    pub files_scanned: usize,
}

impl ScanResult {
    /// Names of every variable used, sorted and without duplicates.
    pub fn variables(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .usages
            .iter()
            .map(|usage| usage.variable.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// Usages of one variable.
    pub fn usages_of<'a>(&'a self, variable: &'a str) -> impl Iterator<Item = &'a Usage> + 'a {
        self.usages
            .iter()
            .filter(move |usage| usage.variable == variable)
    }
}

/// Errors from [`scan`].
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// The root is not a directory.
    #[error("{} is not a directory", .0.display())]
    NotADirectory(PathBuf),
}

/// Finds every env var mention under `root`.
pub fn scan(root: &Path, options: &ScanOptions) -> Result<ScanResult, ScanError> {
    if !root.is_dir() {
        return Err(ScanError::NotADirectory(root.to_path_buf()));
    }
    let respect = options.respect_gitignore;
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(respect)
        .git_exclude(respect)
        .git_global(false)
        .ignore(respect)
        .parents(respect)
        .require_git(false)
        .threads(options.threads)
        .max_filesize(Some(options.max_file_bytes))
        .filter_entry(|entry| !is_skipped_dir(entry));

    let collected: Mutex<Vec<Usage>> = Mutex::new(Vec::new());
    let files_scanned = AtomicUsize::new(0);
    builder.build_parallel().run(|| {
        let collected = &collected;
        let files_scanned = &files_scanned;
        Box::new(move |result| {
            let Ok(entry) = result else {
                return WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                return WalkState::Continue;
            }
            let Some(relative) = relative_path(root, entry.path()) else {
                return WalkState::Continue;
            };
            let Some(language) = Language::detect(&relative) else {
                return WalkState::Continue;
            };
            let Ok(bytes) = fs::read(entry.path()) else {
                return WalkState::Continue;
            };
            files_scanned.fetch_add(1, Ordering::Relaxed);
            let text = String::from_utf8_lossy(&bytes);
            let usages = extract::extract(language, &relative, &text);
            if !usages.is_empty() {
                let mut all = collected.lock().unwrap_or_else(PoisonError::into_inner);
                all.extend(usages);
            }
            WalkState::Continue
        })
    });

    let usages = collected.into_inner();
    let mut usages = usages.unwrap_or_else(PoisonError::into_inner);
    sort_usages(&mut usages);
    Ok(ScanResult {
        usages,
        files_scanned: files_scanned.into_inner(),
    })
}

/// Finds env var mentions in one file. `path` is relative to the project root and decides the
/// language and the client or server context.
pub fn scan_source(path: &str, text: &str) -> Vec<Usage> {
    let path = path.replace('\\', "/");
    let Some(language) = Language::detect(&path) else {
        return Vec::new();
    };
    let mut usages = extract::extract(language, &path, text);
    sort_usages(&mut usages);
    usages
}

fn sort_usages(usages: &mut Vec<Usage>) {
    usages.sort_by(|left, right| sort_key(left).cmp(&sort_key(right)));
    usages.dedup();
}

fn sort_key(usage: &Usage) -> (&str, usize, &str) {
    (usage.file.as_str(), usage.line, usage.variable.as_str())
}

fn is_skipped_dir(entry: &DirEntry) -> bool {
    let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
    let name = entry.file_name().to_string_lossy();
    entry.depth() > 0 && is_dir && SKIP_DIRS.contains(&name.as_ref())
}

/// `path` relative to `root`, with `/` separators.
pub(crate) fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    #[test]
    fn scans_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let client = "'use client'\nprocess.env.NEXT_PUBLIC_URL;\n";
        write(root, "src/server.ts", "process.env.API_KEY;\n");
        write(root, "src/app.tsx", client);
        write(root, "node_modules/pkg/index.js", "process.env.DEP\n");
        write(root, "dist/out.js", "process.env.BUILT\n");
        write(root, "ignored/file.js", "process.env.IGNORED\n");
        write(root, ".gitignore", "ignored/\n");
        write(root, "README.md", "process.env.NOT_CODE\n");

        let result = scan(root, &ScanOptions::default()).unwrap();
        assert_eq!(result.variables(), ["API_KEY", "NEXT_PUBLIC_URL"]);
        assert_eq!(result.files_scanned, 2);
        let client: Vec<&Usage> = result.usages_of("NEXT_PUBLIC_URL").collect();
        assert_eq!(client[0].file, "src/app.tsx");
        assert_eq!(client[0].line, 2);
        assert_eq!(client[0].context, UsageContext::Client);
        assert_eq!(client[0].language, "typescript");
    }

    #[test]
    fn options_change_what_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".gitignore", "ignored/\n");
        write(root, "ignored/file.js", "process.env.FROM_IGNORED\n");
        let big = format!("process.env.BIG\n{}", " ".repeat(2048));
        write(root, "big.js", &big);

        let options = ScanOptions {
            max_file_bytes: 1024,
            respect_gitignore: false,
            ..ScanOptions::default()
        };
        let result = scan(root, &options).unwrap();
        assert_eq!(result.variables(), ["FROM_IGNORED"]);
    }

    #[test]
    fn rejects_missing_roots() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert!(matches!(
            scan(&missing, &ScanOptions::default()),
            Err(ScanError::NotADirectory(_))
        ));
    }

    #[test]
    fn scans_single_sources() {
        let usages = scan_source("app\\api\\route.ts", "process.env.B;\nprocess.env.A;\n");
        let names: Vec<&str> = usages.iter().map(|usage| usage.variable.as_str()).collect();
        assert_eq!(names, ["B", "A"]);
        assert_eq!(usages[0].file, "app/api/route.ts");
        assert_eq!(scan_source("notes.txt", "process.env.A"), []);
    }

    #[test]
    fn contexts_serialize_lowercase() {
        let context = serde_json::to_string(&UsageContext::Client).unwrap();
        assert_eq!(context, "\"client\"");
        assert_eq!(UsageContext::Config.as_str(), "config");
    }
}
