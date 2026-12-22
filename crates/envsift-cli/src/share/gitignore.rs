//! Keeping decrypted env files out of git.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};

use super::files::{folder_of, name_in, read_optional, write_public};
use crate::error::CliError;

/// Makes sure that git ignores a file with secrets, when it is in the project. Returns whether
/// `.gitignore` changed.
pub fn keep_out(root: &Path, file: &Path) -> Result<bool, CliError> {
    name_in(root, file).map_or(Ok(false), |name| ensure_ignored(root, &name))
}

/// Makes sure `name` (a file in `root`) is ignored by git. Returns whether `.gitignore` changed.
///
/// Uses `git check-ignore` when git is available, so existing patterns like `.env*` count.
/// Otherwise it looks for the exact name in `.gitignore`.
pub fn ensure_ignored(root: &Path, name: &str) -> Result<bool, CliError> {
    let refused = |why: &str| {
        CliError::failed(
            "gitignore",
            format!("could not tell git to ignore {name:?}"),
        )
        .why(why)
        .next_step("add it to `.git/info/exclude` yourself, then run this again")
    };
    if git_ignores(root, name) == Some(true) {
        return Ok(false);
    }
    // The rest of the name would be a pattern of its own.
    if name.contains(['\n', '\r']) {
        return Err(refused("its name has a line break"));
    }
    let path = root.join(".gitignore");
    // Git does not follow such a link, and it can lead to any file on this machine.
    if path.is_symlink() {
        return Err(refused("`.gitignore` is a link"));
    }
    let existing = read_optional(&path)?.unwrap_or_default();
    let pattern = pattern(name);
    let listed = existing
        .lines()
        .map(str::trim)
        .any(|line| line.strip_prefix('/').unwrap_or(line) == pattern);
    if listed {
        return Ok(false);
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("# Decrypted env values (envsift)\n/");
    text.push_str(&pattern);
    text.push('\n');
    write_public(&path, text.as_bytes())?;
    Ok(true)
}

/// The pattern for exactly this name, also for a folder like `[id]`.
fn pattern(name: &str) -> String {
    let mut pattern = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '\\' | '*' | '?' | '[') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// Whether git tracks `name`, which no ignore rule changes.
pub fn is_tracked(root: &Path, name: &str) -> bool {
    git(root, &["ls-files", "--error-unmatch", "--", name]) == Some(0)
}

/// Whether `file` is under version control, wherever its repository is.
pub fn is_in_git(file: &Path) -> bool {
    let name = file.file_name().and_then(OsStr::to_str);
    name.is_some_and(|name| is_tracked(folder_of(file), name))
}

/// Whether `git add .` would take `file`: it is in a repository, and nothing ignores it.
pub fn is_exposed(file: &Path) -> bool {
    let name = file.file_name().and_then(OsStr::to_str);
    name.is_some_and(|name| git_ignores(folder_of(file), name) == Some(false))
}

/// `Some(true)` when git ignores `name`, `Some(false)` when it does not, `None` without git or
/// outside a repository.
pub(crate) fn git_ignores(root: &Path, name: &str) -> Option<bool> {
    match git(root, &["check-ignore", "-q", "--no-index", "--", name]) {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Runs git in `root` and returns its exit code, or `None` without git.
fn git(root: &Path, args: &[&str]) -> Option<i32> {
    let status = Command::new("git")
        // A command that the config of the repository names, which must not run here.
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    status.ok()?.code()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn adds_the_file_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".gitignore"), "node_modules").unwrap();
        assert!(ensure_ignored(dir.path(), ".env").unwrap());
        assert!(!ensure_ignored(dir.path(), ".env").unwrap());
        let text = fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert!(text.starts_with("node_modules\n"));
        assert_eq!(text.matches("/.env\n").count(), 1);
    }

    #[test]
    fn adds_one_pattern_for_exactly_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let read = || fs::read_to_string(dir.path().join(".gitignore")).unwrap_or_default();
        assert!(ensure_ignored(dir.path(), "a\n!keys/.env").is_err());
        assert_eq!(read(), "");
        assert!(ensure_ignored(dir.path(), "app/[id]/.env").unwrap());
        assert!(!ensure_ignored(dir.path(), "app/[id]/.env").unwrap());
        assert!(read().ends_with("\n/app/\\[id]/.env\n"), "{}", read());
    }

    #[cfg(unix)]
    #[test]
    fn starts_no_program_that_the_repository_names() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let mut git = Command::new("git");
            let status = git.arg("-C").arg(dir.path()).args(args).status();
            assert!(status.unwrap().success(), "{args:?}");
        };
        let program = dir.path().join("program");
        let started = dir.path().join("started");
        let script = format!("#!/bin/sh\ntouch '{}'\n", started.display());
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.path().join(".env"), "A=1\n").unwrap();
        run(&["init", "-q"]);
        run(&["add", ".env"]);
        run(&["config", "core.fsmonitor", program.to_str().unwrap()]);

        assert!(is_tracked(dir.path(), ".env"));
        assert!(!is_tracked(dir.path(), "program"));
        assert_eq!(git_ignores(dir.path(), ".env"), Some(false));
        assert!(!started.exists());
    }

    #[cfg(unix)]
    #[test]
    fn never_writes_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::write(dir.path().join("notes"), "mine\n").unwrap();
        std::os::unix::fs::symlink("../notes", project.join(".gitignore")).unwrap();
        assert!(ensure_ignored(&project, ".env").is_err());
        let notes = fs::read_to_string(dir.path().join("notes")).unwrap();
        assert_eq!(notes, "mine\n");
    }
}
