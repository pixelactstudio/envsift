//! Keeping decrypted env files out of git.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};

use super::files::{is_inside, read_optional, relative, write_public};
use crate::error::CliError;

/// Makes sure that git ignores a file with secrets, when it is in the project. Returns whether
/// `.gitignore` changed.
pub fn keep_out(root: &Path, file: &Path) -> Result<bool, CliError> {
    if is_inside(root, file) {
        ensure_ignored(root, &relative(root, file))
    } else {
        Ok(false)
    }
}

/// Makes sure `name` (a file in `root`) is ignored by git. Returns whether `.gitignore` changed.
///
/// Uses `git check-ignore` when git is available, so existing patterns like `.env*` count.
/// Otherwise it looks for the exact name in `.gitignore`.
pub fn ensure_ignored(root: &Path, name: &str) -> Result<bool, CliError> {
    if git_ignores(root, name) == Some(true) {
        return Ok(false);
    }
    let path = root.join(".gitignore");
    let existing = read_optional(&path)?.unwrap_or_default();
    let listed = existing
        .lines()
        .map(str::trim)
        .any(|line| line == name || line.strip_prefix('/') == Some(name));
    if listed {
        return Ok(false);
    }
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("# Decrypted env values (envsift)\n/");
    text.push_str(name);
    text.push('\n');
    write_public(&path, text.as_bytes())?;
    Ok(true)
}

/// Whether git tracks `name`, which no ignore rule changes.
pub fn is_tracked(root: &Path, name: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--error-unmatch", "--", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether `git add .` would take `file`: it is in a repository, and nothing ignores it.
pub fn is_exposed(file: &Path) -> bool {
    let folder = file
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let name = file.file_name().and_then(OsStr::to_str);
    name.is_some_and(|name| git_ignores(folder.unwrap_or(Path::new(".")), name) == Some(false))
}

/// `Some(true)` when git ignores `name`, `Some(false)` when it does not, `None` without git or
/// outside a repository.
pub(crate) fn git_ignores(root: &Path, name: &str) -> Option<bool> {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "-q", "--no-index", "--", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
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
}
