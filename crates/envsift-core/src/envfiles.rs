//! A project's env files: discovery, parsing and git status.
//!
//! [`EnvFile`] holds parsed values, so it is for local use only. Reports carry
//! [`EnvFile::summary`] and shapes, never the document.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use ignore::{DirEntry, WalkBuilder, WalkState};
use zeroize::Zeroizing;

use crate::parser::{Document, parse};
use crate::scanner::{MAX_FILE_BYTES, SKIP_DIRS, relative_path};

/// How many folders deep [`discover`] looks below the root.
pub const MAX_DEPTH: usize = 8;

/// The same for the home folder and the top of a disk, where a full walk would take minutes.
const HOME_DEPTH: usize = 3;

/// Extensions of encrypted or vault files that look like env files but are not plain text.
const ENCRYPTED_EXTENSIONS: &[&str] = &["age", "enc", "gpg", "vault"];

/// Last part of a template's name, best documented first.
const TEMPLATE_WORDS: &[&str] = &[
    "example", "sample", "template", "dist", "defaults", "schema",
];

/// What stands between the words of a name: `.env.example`, `.env-example`, `.env_example`.
const SEPARATORS: [char; 3] = ['.', '-', '_'];

/// One parsed env file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFile {
    /// Path relative to the project root, with `/` separators.
    pub path: String,
    /// Environment the file belongs to, from its name: `default` for `.env`, `local`,
    /// `development`, `production`, `test`, `example` or the name as written.
    pub environment: String,
    /// The file behind this one when it is a symbolic link, relative to the root. Many
    /// monorepos link one `.env` into every app.
    pub link_to: Option<String>,
    /// Parsed content. Holds values: never serialize it into a report.
    pub document: Document,
    /// Whether git ignores the file (for a link: the file behind it).
    pub gitignored: bool,
    /// Whether git tracks the file (for a link: the file behind it).
    pub tracked: bool,
}

impl EnvFile {
    /// File name without folders, for example `.env.local`.
    pub fn file_name(&self) -> &str {
        file_name(&self.path)
    }

    /// Folder of the file relative to the root, empty for the root itself.
    pub fn directory(&self) -> &str {
        self.path
            .rsplit_once('/')
            .map_or("", |(directory, _)| directory)
    }

    /// Number of distinct variables.
    pub fn variable_count(&self) -> usize {
        self.document.keys().len()
    }

    /// Whether this is a template such as `.env.example` or `.env.staging.example`.
    pub fn is_example(&self) -> bool {
        self.environment == "example"
    }

    /// Whether this is a link to another file.
    pub fn is_link(&self) -> bool {
        self.link_to.is_some()
    }
}

/// Errors from [`discover`].
#[derive(Debug, thiserror::Error)]
pub enum EnvFilesError {
    /// The root is not a directory.
    #[error("{} is not a directory", .0.display())]
    NotADirectory(PathBuf),
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_template_word(word: &str) -> bool {
    TEMPLATE_WORDS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(word))
}

/// The environment that a word in a file name stands for.
fn known_environment(word: &str) -> Option<&'static str> {
    match word.to_ascii_lowercase().as_str() {
        "local" => Some("local"),
        "dev" | "develop" | "development" => Some("development"),
        "prod" | "production" => Some("production"),
        "test" | "testing" => Some("test"),
        "stage" | "staging" => Some("staging"),
        _ => None,
    }
}

/// Whether a file name is an env file's: `.env`, `.env.<something>`, `.dev.vars` (Cloudflare),
/// `.dev.vars.<something>`, `<something>.env`, `.env-<environment>` and their templates, also
/// without the first dot (`env.example`), but not an encrypted copy.
pub fn is_env_file_name(name: &str) -> bool {
    let (_, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let dotted = [".env", ".dev.vars"].into_iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    });
    if dotted {
        return !ENCRYPTED_EXTENSIONS.contains(&extension);
    }
    if extension == "env" {
        return true;
    }
    let Some((base, word)) = name.rsplit_once(SEPARATORS) else {
        return false;
    };
    if is_template_word(word) {
        // `env.example`, `env.production.example`
        let environment = base.strip_prefix("env").map(|rest| {
            let rest = rest.strip_prefix(SEPARATORS).unwrap_or(rest);
            rest.is_empty() || known_environment(rest).is_some()
        });
        return environment == Some(true) || is_env_file_name(base);
    }
    // Other words can mean anything, such as the `.env-cmdrc` of env-cmd.
    let is_dotted = matches!(base, ".env" | ".dev.vars");
    (is_dotted && known_environment(word).is_some()) || (word == "local" && is_env_file_name(base))
}

/// Whether an env file name is a template's: `.env.example`, `.env-staging.sample`,
/// `docker.env.template` or `.example.env`.
fn is_template_name(name: &str) -> bool {
    let label = name.strip_suffix(".env").unwrap_or(name);
    let mut words = label.rsplit(SEPARATORS);
    words.next().is_some_and(is_template_word)
}

/// Environment of an env file from its name.
///
/// `.env` is `default`, `.env.local` is `local`, `.env.production.local` is `production`,
/// `.dev.vars` is `development` and every template is `example`. `docker.env` names a service,
/// not an environment, so it is `default`; `production.env` is `production`.
pub fn environment_of(file_name: &str) -> String {
    if is_template_name(file_name) {
        return "example".to_owned();
    }
    let (label, is_environment) = if let Some(rest) = file_name.strip_prefix(".env") {
        (rest, true)
    } else if let Some(rest) = file_name.strip_prefix(".dev.vars") {
        (if rest.is_empty() { "development" } else { rest }, true)
    } else {
        let stem = file_name.strip_suffix(".env").unwrap_or(file_name);
        (stem, false)
    };
    let label = label.strip_prefix(SEPARATORS).unwrap_or(label);
    let base = label.strip_suffix(".local").unwrap_or(label);
    let environment = known_environment(base).unwrap_or(match base {
        "" => "default",
        word if is_template_word(word) => "local",
        _ if is_environment => base,
        _ => "default",
    });
    environment.to_owned()
}

/// The template that documents the project best: the one closest to the root, and there
/// `.env.example`, then the plain development template (`.env.dev.example`), then the shortest
/// name.
pub fn main_example<'a>(files: impl IntoIterator<Item = &'a EnvFile>) -> Option<&'a EnvFile> {
    files
        .into_iter()
        .filter(|file| file.is_example())
        .min_by_key(|file| {
            let name = file.file_name();
            // `example` for `.env.example`, `.env-example` and `env.example`.
            let word = name.trim_start_matches('.').strip_prefix("env");
            let word = word.and_then(|rest| rest.strip_prefix(SEPARATORS));
            let word = word.unwrap_or(name);
            let rank = TEMPLATE_WORDS.iter().position(|known| *known == word);
            let label = word
                .rsplit_once(SEPARATORS)
                .map_or(word, |(label, _)| label);
            let fallback = if matches!(label, "dev" | "development" | "local") {
                TEMPLATE_WORDS.len()
            } else if label.contains("test") || label.contains("e2e") {
                TEMPLATE_WORDS.len() + 2
            } else {
                TEMPLATE_WORDS.len() + 1
            };
            let depth = file.path.matches('/').count();
            (depth, rank.unwrap_or(fallback), name.len())
        })
}

/// Finds and parses every env file under `root`, sorted by path.
///
/// Looks [`MAX_DEPTH`] folders deep and skips dependency and build folders. Links count when
/// they lead to a file in the same repository. Git status comes from the `git` command when the
/// root is inside a repository; otherwise both flags are false.
pub fn discover(root: &Path) -> Result<Vec<EnvFile>, EnvFilesError> {
    if !root.is_dir() {
        return Err(EnvFilesError::NotADirectory(root.to_path_buf()));
    }
    let paths = walk_files(root, |path, _| {
        is_env_file_name(file_name(path)).then(|| path.to_owned())
    });
    Ok(read_all(root, paths))
}

/// Reads the env files at `paths` (relative to `root`), sorted by path. Leaves out links that
/// are broken or leave the repository.
pub(crate) fn read_all(root: &Path, mut paths: Vec<String>) -> Vec<EnvFile> {
    paths.sort();
    let here = canonical(root);
    let repository = repository_of(&here);
    let mut files: Vec<EnvFile> = Vec::with_capacity(paths.len());
    for path in paths {
        let full = root.join(&path);
        let link_to = if full.is_symlink() {
            let target = canonical(&full);
            if !target.starts_with(repository) {
                continue;
            }
            relative_between(&here, &target)
        } else {
            None
        };
        let readable =
            fs::metadata(&full).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_FILE_BYTES);
        let Some(bytes) = readable.then(|| fs::read(&full).ok()).flatten() else {
            continue;
        };
        let bytes = Zeroizing::new(bytes);
        let text = Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned());
        files.push(EnvFile {
            environment: environment_of(file_name(&path)),
            link_to,
            document: parse(&text),
            gitignored: false,
            tracked: false,
            path,
        });
    }
    // Git only tracks where a link points. What matters is the file with the values.
    let real_path = |file: &EnvFile| file.link_to.clone().unwrap_or_else(|| file.path.clone());
    let real_paths: Vec<String> = files.iter().map(real_path).collect();
    let status = GitStatus::read(root, &real_paths);
    for (file, real_path) in files.iter_mut().zip(&real_paths) {
        file.gitignored = status.ignored.contains(real_path);
        file.tracked = status.tracked.contains(real_path);
    }
    files
}

/// Walks the files below `root` in parallel, without dependency, build and virtualenv folders,
/// and collects what `pick` returns for each relative path and full path. Links come up like
/// files; linked folders are not entered.
pub(crate) fn walk_files<T, F>(root: &Path, pick: F) -> Vec<T>
where
    T: Send,
    F: Fn(&str, &Path) -> Option<T> + Sync,
{
    let depth = if is_home_or_top(root) {
        HOME_DEPTH
    } else {
        MAX_DEPTH
    };
    let collected: Mutex<Vec<T>> = Mutex::new(Vec::new());
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(false)
        .max_depth(Some(depth + 1))
        .filter_entry(|entry| !is_skipped_folder(entry));
    builder.build_parallel().run(|| {
        let collected = &collected;
        let pick = &pick;
        Box::new(move |entry| {
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            if entry.file_type().is_none_or(|kind| kind.is_dir()) {
                return WalkState::Continue;
            }
            let picked =
                relative_path(root, entry.path()).and_then(|path| pick(&path, entry.path()));
            if let Some(picked) = picked {
                let mut all = collected.lock().unwrap_or_else(PoisonError::into_inner);
                all.push(picked);
            }
            WalkState::Continue
        })
    });
    collected
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
}

fn is_skipped_folder(entry: &DirEntry) -> bool {
    let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
    let name = entry.file_name().to_string_lossy();
    // `.env` as a folder is a Python virtualenv; `.envsift` holds encrypted team files.
    let skipped = SKIP_DIRS.contains(&name.as_ref()) || name.starts_with(".env");
    entry.depth() > 0 && is_folder && skipped
}

/// Whether a folder is the user's home or the top of a disk.
pub(crate) fn is_home_or_top(folder: &Path) -> bool {
    let folder = canonical(folder);
    let is_home = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .any(|home| canonical(Path::new(&home)) == folder);
    is_home || folder.parent().is_none()
}

/// The absolute path with links resolved, or `path` as it is when it does not exist.
pub(crate) fn canonical(path: &Path) -> PathBuf {
    let full = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // Windows returns `\\?\C:\...`, which git and most other tools do not take.
    let plain = full.to_str().and_then(|text| text.strip_prefix(r"\\?\"));
    match plain {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => full,
    }
}

/// The closest folder with a `.git`, else `folder`.
pub(crate) fn repository_of(folder: &Path) -> &Path {
    folder
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .unwrap_or(folder)
}

/// `target` as seen from `folder`, with `..` where it needs them. Both are canonical.
fn relative_between(folder: &Path, target: &Path) -> Option<String> {
    let (ups, relative) = folder
        .ancestors()
        .enumerate()
        .find_map(|(ups, ancestor)| Some((ups, relative_path(ancestor, target)?)))?;
    Some(format!("{}{relative}", "../".repeat(ups)))
}

/// Whether `root` is inside a git work tree.
pub fn in_git_repo(root: &Path) -> bool {
    git(root, &["rev-parse", "--is-inside-work-tree"]).is_some_and(|output| output.trim() == "true")
}

/// Tracked and ignored paths among the env files.
#[derive(Debug, Default)]
struct GitStatus {
    tracked: HashSet<String>,
    ignored: HashSet<String>,
}

impl GitStatus {
    fn read(root: &Path, paths: &[String]) -> Self {
        if paths.is_empty() || !in_git_repo(root) {
            return Self::default();
        }
        let mut tracked_args = vec!["ls-files", "-z", "--"];
        tracked_args.extend(paths.iter().map(String::as_str));
        // `ls-files --others --ignored` handles paths like the call above. `check-ignore`
        // missed ignored files on Windows when the root was an 8.3 short path.
        let mut ignored_args = vec!["ls-files", "-z", "--others", "--ignored"];
        ignored_args.extend(["--exclude-standard", "--"]);
        ignored_args.extend(paths.iter().map(String::as_str));
        Self {
            tracked: nul_separated(git(root, &tracked_args)),
            ignored: nul_separated(git(root, &ignored_args)),
        }
    }
}

fn nul_separated(output: Option<String>) -> HashSet<String> {
    output
        .unwrap_or_default()
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(|path| path.replace('\\', "/"))
        .collect()
}

/// Files below `root` that git tracks although a `.gitignore` names them.
pub(crate) fn tracked_but_ignored(root: &Path) -> HashSet<String> {
    let args = [
        "ls-files",
        "-z",
        "--cached",
        "--ignored",
        "--exclude-per-directory=.gitignore",
    ];
    nul_separated(git(root, &args))
}

/// Runs git in `root` and returns its output, or `None` when git cannot start or fails.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        // A command that the config of the repository names, which must not run here.
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    fn git_ok(root: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .status()
            .is_ok_and(|status| status.success())
    }

    /// What git reports for ignored files, for assertion messages.
    fn git_debug(root: &Path) -> String {
        let args = ["ls-files", "-z", "--others", "--ignored"];
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .arg("--exclude-standard")
            .output();
        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let status = output.status;
                format!("git ls-files {status}\nout: {stdout:?}\nerr: {stderr}")
            }
            Err(error) => format!("git did not start: {error}"),
        }
    }

    #[test]
    fn names_environments() {
        let cases = [
            (".env", "default"),
            (".env.local", "local"),
            (".env.development", "development"),
            (".env.dev", "development"),
            (".env.production.local", "production"),
            (".env.test", "test"),
            (".env.example", "example"),
            (".env.sample", "example"),
            (".env.preview", "preview"),
            (".env.staging.example", "example"),
            (".env.local.template", "example"),
            (".env.example.local", "local"),
            (".env.appStore.example", "example"),
            (".example.env", "example"),
            ("docker.env.example", "example"),
            ("docker.env", "default"),
            ("prod.env", "production"),
            ("docker.env.local", "default"),
            (".dev.vars", "development"),
            (".dev.vars.production", "production"),
            (".dev.vars.example", "example"),
            (".env-template", "example"),
            (".env_example", "example"),
            (".env.dist", "example"),
            (".env-production.sample", "example"),
            ("env.example", "example"),
            ("env-sample", "example"),
            ("example.env", "example"),
            (".env-local", "local"),
            (".env-prod", "production"),
            (".env_staging.local", "staging"),
        ];
        for (name, environment) in cases {
            assert_eq!(environment_of(name), environment, "{name}");
        }
    }

    #[test]
    fn recognises_env_file_names() {
        let env_files = [
            ".env",
            ".env.production",
            ".env.staging.example",
            ".dev.vars",
            ".dev.vars.staging",
            "docker.env",
            "docker.env.example",
            "docker.env.local",
            ".example.env",
            "example.env",
            ".env-template",
            ".env-example",
            ".env_example",
            ".env.dist",
            ".env.sample",
            ".env.production-example",
            ".env-staging.example",
            "env.example",
            "env-sample",
            "env.production.template",
            ".env-local",
            ".env-production",
            ".env_dev.local",
        ];
        for name in env_files {
            assert!(is_env_file_name(name), "{name}");
        }
        for name in [
            ".envrc",
            ".env.age",
            "env",
            "env.ts",
            "docker.env.ts",
            ".dev.varsity",
            ".env-cmdrc",
            ".env-cmdrc.example",
            "env.d.ts",
            "env.local",
            "env.js.example",
            "environment.example",
            "example",
        ] {
            assert!(!is_env_file_name(name), "{name}");
        }
    }

    #[test]
    fn picks_the_main_example() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".env.dev-azure.example", "A=\n");
        write(root, ".env.staging.example", "A=\n");
        write(root, ".env.test.example", "A=\n");
        write(root, "apps/web/.env.example", "A=\n");
        write(root, ".env", "A=\n");
        let best = |files: &[EnvFile]| main_example(files).map(|file| file.path.clone());
        let files = discover(root).unwrap();
        assert_eq!(best(&files).as_deref(), Some(".env.staging.example"));
        write(root, ".env.dev.example", "A=\n");
        let files = discover(root).unwrap();
        assert_eq!(best(&files).as_deref(), Some(".env.dev.example"));
        write(root, ".env.example", "A=\n");
        let files = discover(root).unwrap();
        assert_eq!(best(&files).as_deref(), Some(".env.example"));
        assert_eq!(best(&files[..1]), None);

        fs::remove_file(root.join(".env.example")).unwrap();
        write(root, ".env-template", "A=\n");
        let files = discover(root).unwrap();
        assert_eq!(best(&files).as_deref(), Some(".env-template"));
    }

    #[test]
    fn discovers_env_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".env", "A=1\nB=2\nA=3\n");
        write(root, ".env.example", "A=\n");
        write(root, "apps/web/.env.local", "C=1\n");
        write(root, "node_modules/pkg/.env", "IGNORED=1\n");
        write(root, "a/b/c/d/.env", "DEEP=1\n");
        write(root, "1/2/3/4/5/6/7/8/9/.env", "TOO_DEEP=1\n");
        write(root, ".env.age", "binary");

        let files = discover(root).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        let expected = [
            ".env",
            ".env.example",
            "a/b/c/d/.env",
            "apps/web/.env.local",
        ];
        assert_eq!(paths, expected);
        assert_eq!(files[0].variable_count(), 2);
        assert_eq!(files[0].document.get("A").unwrap().value.as_str(), "3");
        assert!(files[1].is_example());
        assert_eq!(files[3].directory(), "apps/web");
        assert_eq!(files[3].file_name(), ".env.local");
        assert_eq!(files[3].environment, "local");
        assert_eq!((files[0].tracked, files[0].gitignored), (false, false));
    }

    #[cfg(unix)]
    #[test]
    fn follows_links_inside_the_repository() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        write(dir.path(), "outside.env", "OUTSIDE=1\n");
        write(&root, ".env", "A=1\n");
        write(&root, "apps/web/package.json", "{}");
        write(&root, "packages/db/package.json", "{}");
        symlink("../../.env", root.join("apps/web/.env")).unwrap();
        symlink("../../missing", root.join("apps/web/.env.local")).unwrap();
        symlink("../../../outside.env", root.join("apps/web/.env.test")).unwrap();
        symlink("../apps", root.join("packages/apps")).unwrap();
        symlink("..", root.join("packages/db/.env")).unwrap();

        let files = discover(&root).unwrap();
        let found: Vec<(&str, Option<&str>)> = files
            .iter()
            .map(|file| (file.path.as_str(), file.link_to.as_deref()))
            .collect();
        assert_eq!(found, [(".env", None), ("apps/web/.env", Some(".env"))]);
        assert!(files[1].is_link());
        assert_eq!(files[1].document.keys(), ["A"]);

        // From inside the app, the link still counts: the repository is the limit.
        fs::create_dir(root.join(".git")).unwrap();
        let files = discover(&root.join("apps/web")).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].link_to.as_deref(), Some("../../.env"));
    }

    #[test]
    fn rejects_missing_roots() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert!(matches!(
            discover(&missing),
            Err(EnvFilesError::NotADirectory(_))
        ));
    }

    #[test]
    fn reads_git_status() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        if !git_ok(root, &["init", "-q"]) {
            return;
        }
        write(root, ".gitignore", ".env.local\n");
        write(root, ".env", "A=1\n");
        write(root, ".env.local", "A=2\n");
        write(root, ".env.example", "A=\n");
        assert!(git_ok(root, &["add", ".env.example", ".gitignore"]));

        assert!(in_git_repo(root));
        let files = discover(root).unwrap();
        let status: Vec<(&str, bool, bool)> = files
            .iter()
            .map(|file| (file.path.as_str(), file.tracked, file.gitignored))
            .collect();
        let expected = [
            (".env", false, false),
            (".env.example", true, false),
            (".env.local", false, true),
        ];
        assert_eq!(status, expected, "{}", git_debug(root));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_has_the_git_status_of_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        if !git_ok(root, &["init", "-q"]) {
            return;
        }
        write(root, ".gitignore", "/.env\n");
        write(root, ".env", "A=1\n");
        write(root, "db/schema.sql", "");
        std::os::unix::fs::symlink("../.env", root.join("db/.env")).unwrap();
        assert!(git_ok(root, &["add", "db/.env", ".gitignore"]));

        for folder in [root.to_path_buf(), root.join("db")] {
            let files = discover(&folder).unwrap();
            let link = files.iter().find(|file| file.is_link()).unwrap();
            let status = (link.tracked, link.gitignored);
            assert_eq!(status, (false, true), "{}", folder.display());
        }
    }
}
