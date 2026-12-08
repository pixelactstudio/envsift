//! A project's env files: discovery, parsing and git status.
//!
//! [`EnvFile`] holds parsed values, so it is for local use only. Reports carry
//! [`EnvFile::summary`] and shapes, never the document.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::parser::{Document, parse};
use crate::scanner::{SKIP_DIRS, relative_path};

/// How deep [`discover`] looks below the root (the root itself is depth 0).
pub const MAX_DEPTH: usize = 3;

/// Extensions of encrypted or vault files that look like env files but are not plain text.
const ENCRYPTED_EXTENSIONS: &[&str] = &["age", "enc", "gpg", "vault"];

/// One parsed env file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFile {
    /// Path relative to the project root, with `/` separators.
    pub path: String,
    /// Environment the file belongs to, from its name: `default` for `.env`, `local`,
    /// `development`, `production`, `test`, `example` or the name as written.
    pub environment: String,
    /// Parsed content. Holds values: never serialize it into a report.
    pub document: Document,
    /// Whether git ignores the file.
    pub gitignored: bool,
    /// Whether git tracks the file.
    pub tracked: bool,
}

impl EnvFile {
    /// File name without folders, for example `.env.local`.
    pub fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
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

    /// Whether this is a template such as `.env.example`.
    pub fn is_example(&self) -> bool {
        self.environment == "example"
    }
}

/// Errors from [`discover`].
#[derive(Debug, thiserror::Error)]
pub enum EnvFilesError {
    /// The root is not a directory.
    #[error("{} is not a directory", .0.display())]
    NotADirectory(PathBuf),
}

/// Whether a file name is an env file: `.env` or `.env.<something>`, but not an encrypted copy.
pub fn is_env_file_name(name: &str) -> bool {
    let plain = name == ".env" || name.starts_with(".env.");
    let extension = name.rsplit('.').next().unwrap_or_default();
    plain && !ENCRYPTED_EXTENSIONS.contains(&extension)
}

/// Environment of an env file from its name.
///
/// `.env` is `default`, `.env.local` is `local`, `.env.production.local` is `production`, and
/// templates (`.env.example`, `.env.sample`, `.env.template`, `.env.dist`) are `example`.
pub fn environment_of(file_name: &str) -> String {
    let rest = file_name.strip_prefix(".env").unwrap_or(file_name);
    let rest = rest.strip_prefix('.').unwrap_or(rest);
    if rest.is_empty() {
        return "default".to_owned();
    }
    if rest == "local" {
        return "local".to_owned();
    }
    let rest = rest.strip_suffix(".local").unwrap_or(rest);
    let environment = match rest.to_ascii_lowercase().as_str() {
        "example" | "sample" | "template" | "dist" | "defaults" | "schema" => "example",
        "dev" | "develop" | "development" => "development",
        "prod" | "production" => "production",
        "test" | "testing" => "test",
        "stage" | "staging" => "staging",
        _ => rest,
    };
    environment.to_owned()
}

/// Finds and parses every env file under `root`, sorted by path.
///
/// Looks [`MAX_DEPTH`] folders deep and skips dependency and build folders. Git status comes
/// from the `git` command when the root is inside a repository; otherwise both flags are false.
pub fn discover(root: &Path) -> Result<Vec<EnvFile>, EnvFilesError> {
    if !root.is_dir() {
        return Err(EnvFilesError::NotADirectory(root.to_path_buf()));
    }
    let mut paths = Vec::new();
    collect(root, root, 0, &mut paths);
    paths.sort();

    let status = GitStatus::read(root, &paths);
    let files = paths
        .into_iter()
        .filter_map(|path| {
            let bytes = fs::read(root.join(&path)).ok()?;
            let text = String::from_utf8_lossy(&bytes);
            let file_name = path.rsplit('/').next().unwrap_or(&path);
            Some(EnvFile {
                environment: environment_of(file_name),
                document: parse(&text),
                gitignored: status.ignored.contains(&path),
                tracked: status.tracked.contains(&path),
                path,
            })
        })
        .collect();
    Ok(files)
}

fn collect(root: &Path, directory: &Path, depth: usize, paths: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if kind.is_dir() {
            let skipped = SKIP_DIRS.contains(&name.as_ref()) || name.starts_with(".env");
            if depth < MAX_DEPTH && !skipped && name != ".envsift" {
                collect(root, &entry.path(), depth + 1, paths);
            }
        } else if kind.is_file() && is_env_file_name(&name) {
            paths.extend(relative_path(root, &entry.path()));
        }
    }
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

/// Runs git in `root` and returns its output, or `None` when git cannot start or fails.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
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
        ];
        for (name, environment) in cases {
            assert_eq!(environment_of(name), environment, "{name}");
        }
    }

    #[test]
    fn recognises_env_file_names() {
        assert!(is_env_file_name(".env"));
        assert!(is_env_file_name(".env.production"));
        assert!(!is_env_file_name(".envrc"));
        assert!(!is_env_file_name(".env.age"));
        assert!(!is_env_file_name("env"));
    }

    #[test]
    fn discovers_env_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".env", "A=1\nB=2\nA=3\n");
        write(root, ".env.example", "A=\n");
        write(root, "apps/web/.env.local", "C=1\n");
        write(root, "node_modules/pkg/.env", "IGNORED=1\n");
        write(root, "a/b/c/d/.env", "TOO_DEEP=1\n");
        write(root, ".env.age", "binary");

        let files = discover(root).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, [".env", ".env.example", "apps/web/.env.local"]);
        assert_eq!(files[0].variable_count(), 2);
        assert_eq!(files[0].document.get("A").unwrap().value, "3");
        assert!(files[1].is_example());
        assert_eq!(files[2].directory(), "apps/web");
        assert_eq!(files[2].file_name(), ".env.local");
        assert_eq!(files[2].environment, "local");
        assert_eq!((files[0].tracked, files[0].gitignored), (false, false));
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
}
