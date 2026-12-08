//! The git commands `check` needs: the base commit, changed files and old file contents.
//!
//! Paths are relative to the project root (`-C`), which may be a folder inside the repository.

use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::process_env;
use crate::error::CliError;
use crate::share::failed;

/// Runs git in `root` and returns stdout, or `None` when it fails.
fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    let bytes = git(root, args)?;
    let text = String::from_utf8_lossy(&bytes).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn is_commit(root: &Path, reference: &str) -> bool {
    let spec = format!("{reference}^{{commit}}");
    git(root, &["rev-parse", "--verify", "--quiet", spec.as_str()]).is_some()
}

/// The commit to compare with, as a full hash, plus a warning when the merge base could not be
/// found (shallow clones) and the base ref itself is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// Full commit hash.
    pub commit: String,
    /// The ref the user or the environment named.
    pub reference: String,
    /// Set when the merge base was not found.
    pub warning: Option<String>,
}

impl Base {
    /// The first 7 characters of the hash.
    pub fn short(&self) -> &str {
        self.commit.get(..7).unwrap_or(&self.commit)
    }
}

/// Finds the base: the merge base of HEAD with `--base`, else with the pull request's base
/// branch (`GITHUB_BASE_REF`), else with `origin`'s default branch.
pub fn base(root: &Path, requested: Option<&str>) -> Result<Base, CliError> {
    if git(root, &["rev-parse", "--is-inside-work-tree"]).is_none() {
        return Err(CliError::Usage(format!(
            "{} is not inside a git repository",
            root.display()
        )));
    }
    let reference = match requested {
        Some(reference) => {
            if !is_commit(root, reference) {
                return Err(CliError::Usage(format!(
                    "`{reference}` is not a commit, branch or tag here"
                )));
            }
            reference.to_owned()
        }
        None => default_base(root).ok_or_else(|| {
            CliError::Usage(
                "could not find the default branch; pass --base <ref> (for example origin/main)"
                    .into(),
            )
        })?,
    };
    if let Some(commit) = git_text(root, &["merge-base", reference.as_str(), "HEAD"]) {
        return Ok(Base {
            commit,
            reference,
            warning: None,
        });
    }
    let spec = format!("{reference}^{{commit}}");
    let commit = git_text(root, &["rev-parse", spec.as_str()])
        .ok_or_else(|| failed("git", format!("could not resolve `{reference}`")))?;
    Ok(Base {
        commit,
        warning: Some(format!(
            "no merge base with {reference} (shallow clone?); comparing with it directly. \
             Use `fetch-depth: 0` in actions/checkout."
        )),
        reference,
    })
}

fn default_base(root: &Path) -> Option<String> {
    if let Some(branch) = process_env("GITHUB_BASE_REF").filter(|branch| !branch.is_empty()) {
        for candidate in [format!("origin/{branch}"), branch] {
            if is_commit(root, &candidate) {
                return Some(candidate);
            }
        }
    }
    let head = git_text(
        root,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    );
    if let Some(branch) = head.and_then(|head| {
        head.strip_prefix("refs/remotes/")
            .map(str::to_owned)
    }) {
        return Some(branch);
    }
    ["origin/main", "origin/master", "main", "master"]
        .into_iter()
        .find(|candidate| is_commit(root, candidate))
        .map(str::to_owned)
}

/// Files changed since `base` (committed, staged, unstaged and untracked), relative to `root`.
pub fn changed_files(root: &Path, base: &str) -> Result<Vec<String>, CliError> {
    let diff = git(
        root,
        &[
            "diff",
            "--relative",
            "--name-only",
            "--diff-filter=ACMR",
            "-z",
            base,
        ],
    )
    .ok_or_else(|| failed("git", format!("git diff against {base} failed")))?;
    let untracked = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])
        .unwrap_or_default();
    let mut files: Vec<String> = diff
        .split(|byte| *byte == 0)
        .chain(untracked.split(|byte| *byte == 0))
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// A file's text at `base`, or `None` when it did not exist.
pub fn show(root: &Path, base: &str, path: &str) -> Option<String> {
    let spec = format!("{base}:./{path}");
    let bytes = git(root, &["show", spec.as_str()])?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
