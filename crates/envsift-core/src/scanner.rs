//! Static scanner: finds every env var mention in code and config.
//!
//! [`scan`] walks a project in parallel with the `ignore` crate (respecting `.gitignore` and
//! skipping dependency and build folders) and runs the extractor for each file's language.
//! [`scan_source`] does the same for one file already in memory.

mod clues;
mod extract;
mod go;
mod javascript;
mod python;
mod shell;

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;

use ignore::{DirEntry, WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};

pub use extract::Language;

use self::clues::Clues;
use crate::envfiles::tracked_but_ignored;

/// Files larger than this are not read by default.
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
    ".yarn",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "target",
    "vendor",
    "venv",
];

/// Folders with tests.
const TEST_DIRS: &[&str] = &[
    "__checks__",
    "__e2e__",
    "__fixtures__",
    "__mocks__",
    "__tests__",
    "cypress",
    "e2e",
    "fixtures",
    "playwright",
    "spec",
    "test",
    "testdata",
    "testing",
    "tests",
];

/// First words of the config and setup files of test runners.
const TEST_RUNNERS: &[&str] = &["cypress", "jest", "karma", "playwright", "vitest"];

/// Folders with the config of a CI service.
const CI_DIRS: &[&str] = &[".buildkite", ".circleci", ".github", ".gitlab"];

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

/// What the code around a usage is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// The app: its code, build and deployment.
    App,
    /// Tests and their setup.
    Test,
    /// CI workflows.
    Ci,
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

impl Usage {
    /// What the file is for. Someone who runs the app does not need a variable whose usages are
    /// all [`Scope::Test`] or [`Scope::Ci`], so the smallest scope of a name tells.
    pub fn scope(&self) -> Scope {
        Scope::of(&self.file)
    }
}

impl Scope {
    /// What a file is for, from its path relative to the root.
    pub(crate) fn of(path: &str) -> Self {
        let path = path.to_ascii_lowercase();
        let (folders, name) = path.rsplit_once('/').unwrap_or(("", &path));
        let is_in = |names: &[&str]| folders.split('/').any(|folder| names.contains(&folder));
        if is_in(CI_DIRS) || matches!(name, "action.yml" | "action.yaml") {
            return Self::Ci;
        }
        let word = name.split(['.', '-']).next().unwrap_or_default();
        let is_marked = |marks: &[&str]| marks.iter().any(|mark| name.contains(mark));
        let is_test = is_in(TEST_DIRS)
            || TEST_RUNNERS.contains(&word)
            || is_marked(&[
                ".test.",
                ".spec.",
                ".e2e.",
                "_test.",
                "_spec.",
                ".e2e-spec.",
            ])
            || name.starts_with("test_")
            || matches!(name, "tests.rs" | "tests.py")
            || word == "conftest";
        if is_test { Self::Test } else { Self::App }
    }
}

/// A file or folder with code that could not be read, so usages in it are missing.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unreadable {
    /// Path relative to the project root, `.` for the root itself.
    pub file: String,
    /// Why, for example `no permission` or `larger than 1024 KB`.
    pub reason: String,
}

/// Options for [`scan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    /// Files larger than this many bytes are not read, see [`ScanResult::unreadable`].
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
    /// Files and folders that should have been read but were not, sorted.
    pub unreadable: Vec<Unreadable>,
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
        .filter_entry(|entry| !is_skipped_dir(entry));

    let collected: Mutex<(ScanResult, Clues)> = Mutex::default();
    let add = |path: &str| scan_file(root, path, options, &collected);
    thread::scope(|scope| {
        // Git takes about as long as the walk, so it runs at the same time.
        let tracked = scope.spawn(|| respect.then(|| tracked_but_ignored(root)));
        builder.build_parallel().run(|| {
            Box::new(|result| {
                match result {
                    Ok(entry) if entry.file_type().is_some_and(|kind| kind.is_file()) => {
                        if let Some(path) = relative_path(root, entry.path()) {
                            add(&path);
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let missing = walk_error(root, &error);
                        lock(&collected).0.unreadable.extend(missing);
                    }
                }
                WalkState::Continue
            })
        });
        for path in tracked.join().ok().flatten().unwrap_or_default() {
            let is_file = fs::symlink_metadata(root.join(&path)).is_ok_and(|meta| meta.is_file());
            if is_file && !path.split('/').any(|folder| SKIP_DIRS.contains(&folder)) {
                add(&path);
            }
        }
    });

    let result = collected.into_inner();
    let (mut result, clues) = result.unwrap_or_else(PoisonError::into_inner);
    let (usages, foreign) = clues.finish();
    result.usages = usages;
    result.unreadable.extend(foreign);
    sort_usages(&mut result.usages);
    result.unreadable.sort();
    Ok(result)
}

/// Adds what one file holds, if the scanner reads that kind of file.
fn scan_file(
    root: &Path,
    path: &str,
    options: &ScanOptions,
    collected: &Mutex<(ScanResult, Clues)>,
) {
    let language = Language::detect(path);
    let foreign = clues::foreign_language(path);
    if language.is_none() && foreign.is_none() {
        return;
    }
    let bytes = read(&root.join(path), options.max_file_bytes);
    match (bytes, language, foreign) {
        (Ok(bytes), Some(language), _) => {
            let source = extract::extract(language, path, &String::from_utf8_lossy(&bytes));
            let mut collected = lock(collected);
            collected.0.files_scanned += 1;
            collected.1.add(source);
        }
        (Ok(bytes), None, Some(foreign)) => {
            if clues::mentions_env(foreign, &String::from_utf8_lossy(&bytes)) {
                lock(collected).1.add_foreign(foreign, path);
            }
        }
        (Err(reason), Some(_), _) => {
            let file = path.to_owned();
            lock(collected)
                .0
                .unreadable
                .push(Unreadable { file, reason });
        }
        _ => {}
    }
}

fn lock(collected: &Mutex<(ScanResult, Clues)>) -> MutexGuard<'_, (ScanResult, Clues)> {
    collected.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The bytes of a file, or why there are none.
fn read(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let size = fs::metadata(path).map_err(|error| reason(&error))?.len();
    if size > max_bytes {
        return Err(format!("larger than {} KB", max_bytes / 1024));
    }
    fs::read(path).map_err(|error| reason(&error))
}

fn reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "no permission".to_owned(),
        _ => error.to_string(),
    }
}

/// The folder or file that the walk could not open.
fn walk_error(root: &Path, error: &ignore::Error) -> Option<Unreadable> {
    let mut error = error;
    let mut path = root;
    loop {
        match error {
            ignore::Error::WithPath { path: at, err } => {
                path = at;
                error = err;
            }
            ignore::Error::WithDepth { err, .. } => error = err,
            ignore::Error::Io(error) => {
                let file = relative_path(root, path).unwrap_or_else(|| ".".to_owned());
                let reason = reason(error);
                return Some(Unreadable { file, reason });
            }
            _ => return None,
        }
    }
}

/// Finds env var mentions in one file. `path` is relative to the project root and decides the
/// language and the client or server context. Other files are not known here, so a call of a
/// function from one of them is no mention.
pub fn scan_source(path: &str, text: &str) -> Vec<Usage> {
    let path = path.replace('\\', "/");
    let Some(language) = Language::detect(&path) else {
        return Vec::new();
    };
    let mut clues = Clues::default();
    clues.add(extract::extract(language, &path, text));
    let (mut usages, _) = clues.finish();
    sort_usages(&mut usages);
    usages
}

/// Names that one file mentions or may mention: also those that only count when another file says
/// so, such as `requireEnv("API_KEY")` with a function that is imported.
pub fn possible_names(path: &str, text: &str) -> BTreeSet<String> {
    let path = path.replace('\\', "/");
    let Some(language) = Language::detect(&path) else {
        return BTreeSet::new();
    };
    let source = extract::extract(language, &path, text);
    let open = source.open.into_iter().map(|(_, usage)| usage);
    let usages = source.usages.into_iter().chain(open);
    usages.map(|usage| usage.variable).collect()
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
        write(root, ".yarn/releases/yarn.cjs", "process.env.YARN\n");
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
    fn reads_ignored_files_that_git_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            let status = git.arg("-C").arg(root).args(args).status();
            assert!(status.unwrap().success(), "{args:?}");
        };
        write(root, ".gitignore", "env/\ndist/\n");
        write(root, "src/env/index.ts", "process.env.TRACKED\n");
        write(root, "dist/index.js", "process.env.BUILT\n");
        git(&["init", "-q"]);
        git(&["add", "-f", "."]);
        write(root, "src/env/local.ts", "process.env.NOT_TRACKED\n");

        let result = scan(root, &ScanOptions::default()).unwrap();
        assert_eq!(result.variables(), ["TRACKED"]);
        assert_eq!(result.files_scanned, 1);
        let below = scan(&root.join("src"), &ScanOptions::default()).unwrap();
        assert_eq!(below.usages[0].file, "env/index.ts");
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
        let expected = Unreadable {
            file: "big.js".to_owned(),
            reason: "larger than 1 KB".to_owned(),
        };
        assert_eq!(result.unreadable, [expected]);
    }

    #[cfg(unix)]
    #[test]
    fn tells_what_it_could_not_read() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "src/a.js", "process.env.A\n");
        write(root, "src/b.js", "process.env.B\n");
        write(root, "secret/c.js", "process.env.C\n");
        write(root, "notes.txt", "");
        let lock = |path: &str, mode: u32| {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(root.join(path), mode).unwrap();
        };
        for path in ["src/b.js", "secret", "notes.txt"] {
            lock(path, 0o000);
        }
        // Root can read everything.
        let is_root = fs::read(root.join("src/b.js")).is_ok();
        let result = scan(root, &ScanOptions::default()).unwrap();
        lock("secret", 0o700);
        if is_root {
            return;
        }
        assert_eq!(result.variables(), ["A"]);
        let unreadable: Vec<(&str, &str)> = result
            .unreadable
            .iter()
            .map(|each| (each.file.as_str(), each.reason.as_str()))
            .collect();
        let expected = [("secret", "no permission"), ("src/b.js", "no permission")];
        assert_eq!(unreadable, expected);
    }

    #[test]
    fn files_decide_the_scope() {
        let cases = [
            ("src/app.ts", Scope::App),
            ("src/latest.ts", Scope::App),
            ("Dockerfile", Scope::App),
            ("scripts/test.sh", Scope::App),
            ("src/a.test.ts", Scope::Test),
            ("tests/run.py", Scope::Test),
            ("__checks__/home.ts", Scope::Test),
            ("src/testing/setup.ts", Scope::Test),
            ("src/hook.controller.e2e-spec.ts", Scope::Test),
            ("spec/pay_spec.rb", Scope::Test),
            ("api/conftest.py", Scope::Test),
            ("api/test_app.py", Scope::Test),
            ("shop/tests.py", Scope::Test),
            ("src/http/tests.rs", Scope::Test),
            ("app/__e2e__/pay.ts", Scope::Test),
            ("pkg/env_test.go", Scope::Test),
            ("apps/web/playwright.config.ts", Scope::Test),
            (".github/workflows/ci.yml", Scope::Ci),
            ("actions/setup/action.yml", Scope::Ci),
        ];
        for (path, scope) in cases {
            let usage = Usage {
                variable: "A".to_owned(),
                file: path.to_owned(),
                line: 1,
                language: String::new(),
                context: UsageContext::Unknown,
            };
            assert_eq!(usage.scope(), scope, "{path}");
        }
        assert!(Scope::App < Scope::Test && Scope::Test < Scope::Ci);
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

        // Only the other file knows whether this is a read.
        let text = "import { need } from './env'\nneed('A') + process.env.B";
        assert_eq!(scan_source("a.ts", text).len(), 1);
        let names: Vec<String> = possible_names("a.ts", text).into_iter().collect();
        assert_eq!(names, ["A", "B"]);
    }

    #[test]
    fn contexts_serialize_lowercase() {
        let context = serde_json::to_string(&UsageContext::Client).unwrap();
        assert_eq!(context, "\"client\"");
        assert_eq!(UsageContext::Config.as_str(), "config");
    }
}
