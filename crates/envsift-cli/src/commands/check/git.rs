//! The git commands `check` needs: the base commit, changed files and old file contents.
//!
//! Paths are relative to the project root (`-C`), which may be a folder inside the repository.

use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use envsift_core::envfiles::is_env_file_name;
use envsift_core::scanner::Language;

use crate::broker::unattended;
use crate::config::process_env;
use crate::error::CliError;
use crate::share::failed;

/// The protocols that git may use to load something.
const PROTOCOLS: &str = "GIT_ALLOW_PROTOCOL";

/// git in `root`, also without the hooks that a repository from somebody else brings along. Only
/// in a CI job, where the service made the clone, it may load what a partial clone lacks.
fn command(root: &Path) -> Command {
    let mut command = envsift_core::git::command(root);
    command
        .args(["-c", "core.hooksPath=/dev/null"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    if unattended::is_requested() {
        // What the job itself allows stays.
        if let Some(allowed) = env::var_os(PROTOCOLS) {
            command.env(PROTOCOLS, allowed);
        } else {
            command.env_remove(PROTOCOLS);
        }
    }
    command
}

/// Runs git in `root` and returns stdout, or `None` when it fails.
fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = command(root).args(args).output().ok()?;
    output.status.success().then_some(output.stdout)
}

/// The same for commands that read changed files or write the index. For these, the git config can
/// also name filters and more hooks, which are turned off here. Says why when git fails.
pub fn quiet(root: &Path, args: &[&str]) -> Result<Vec<u8>, CliError> {
    let keys = git(root, &["config", "--null", "--name-only", "--list"])
        .ok_or_else(|| failed("git", "could not read the git config"))?;
    let settings = without_programs(&keys)?;
    let output = command(root)
        .args(settings.iter().flat_map(|setting| ["-c", setting.as_str()]))
        .args(args)
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| CliError::io("could not run git", error))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let command = args.first().copied().unwrap_or_default();
    let reason = String::from_utf8_lossy(&output.stderr);
    let reason = reason.lines().next().unwrap_or("no message").trim();
    Err(failed("git", format!("git {command} failed: {reason}")))
}

/// The settings that turn off every filter and hook among the `keys` of a git config.
fn without_programs(keys: &[u8]) -> Result<BTreeSet<String>, CliError> {
    let mut settings = BTreeSet::new();
    for key in keys.split(|byte| *byte == 0) {
        let key = String::from_utf8_lossy(key);
        let Some((section, _)) = key.rsplit_once('.') else {
            continue;
        };
        let off: &[&str] = match section.split_once('.') {
            Some(("filter", _)) => &["clean=", "process=", "required=false"],
            Some(("hook", _)) => &["enabled=false"],
            _ => continue,
        };
        // `git -c` cannot name these, so they would stay on.
        if section.contains(['=', char::REPLACEMENT_CHARACTER]) {
            let message = "rename the filter or hook with an odd name in the git config";
            return Err(failed("git", message));
        }
        settings.extend(off.iter().map(|setting| format!("{section}.{setting}")));
    }
    Ok(settings)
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
    if let Some(branch) =
        head.and_then(|head| head.strip_prefix("refs/remotes/").map(str::to_owned))
    {
        return Some(branch);
    }
    ["origin/main", "origin/master", "main", "master"]
        .into_iter()
        .find(|candidate| is_commit(root, candidate))
        .map(str::to_owned)
}

/// Files that differ from `base` (committed, staged, unstaged and untracked), relative to `root`.
/// Files that are gone are in the list too, and a renamed file is there with both names.
pub fn changed_files(root: &Path, base: &str) -> Result<Vec<String>, CliError> {
    let diff = quiet(
        root,
        &[
            "diff",
            "--relative",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            // git would look into them with their own settings.
            "--ignore-submodules",
            "-z",
            base,
        ],
    )
    .map_err(|error| explain(root, error))?;
    let untracked =
        git(root, &["ls-files", "--others", "--exclude-standard", "-z"]).unwrap_or_default();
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

/// Says what to do when git failed because the clone has only a part of the history.
fn explain(root: &Path, error: CliError) -> CliError {
    let partial = ["config", "--get-regexp", r"^remote\..*\.promisor$"];
    if git(root, &partial).is_none() {
        return error;
    }
    failed("git", "this clone lacks files of the base commit")
        .why("it is a partial clone, and envsift lets git load the rest only in CI")
        .next_step("run `git fetch --refetch --no-filter`")
}

/// The text of `files` at `base`, for code and env files that existed then.
pub fn contents(
    root: &Path,
    base: &str,
    files: &[String],
) -> Result<Vec<(String, String)>, CliError> {
    let is_wanted = |file: &&String| {
        let name = file.rsplit('/').next().unwrap_or(file);
        (Language::detect(file).is_some() || is_env_file_name(name)) && !file.contains('\n')
    };
    let files: Vec<&String> = files.iter().filter(is_wanted).collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = command(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| CliError::io("could not run git", error))?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let mut request = String::new();
    for file in &files {
        let _ = writeln!(request, "{base}:./{file}");
    }
    let mut output = Vec::new();
    // git answers while it still reads, so both ends have to move at the same time.
    let read = thread::scope(|scope| {
        scope.spawn(|| {
            if let Some(mut stdin) = stdin {
                // When git stops early, the missing answers say so.
                let _written = stdin.write_all(request.as_bytes());
            }
        });
        stdout.map_or(Ok(0), |mut stdout| stdout.read_to_end(&mut output))
    });
    let status = child.wait();
    read.map_err(|error| CliError::io("could not read from git", error))?;
    if !status.is_ok_and(|status| status.success()) {
        let error = failed("git", format!("git could not read the files of {base}"));
        return Err(explain(root, error));
    }
    Ok(answers(&files, &output))
}

/// Reads what `git cat-file --batch` prints for `files`: `<hash> <type> <size>`, the content and a
/// line break, or a line that ends in `missing`.
fn answers(files: &[&String], output: &[u8]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = output;
    for file in files {
        let Some(end) = rest.iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        let size = header.rsplit(' ').next().and_then(|size| size.parse().ok());
        let Some(content) = size.and_then(|size: usize| rest.get(..size)) else {
            continue;
        };
        let text = String::from_utf8_lossy(content).into_owned();
        found.push(((*file).clone(), text));
        rest = rest.get(content.len() + 1..).unwrap_or_default();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_off_the_filters_and_hooks_of_a_config() {
        let keys = b"core.bare\0filter.a.b c.clean\0filter.a.b c.smudge\0hook.x.event\0filter.x\0";
        let settings = without_programs(keys).unwrap();
        let expected = [
            "filter.a.b c.clean=",
            "filter.a.b c.process=",
            "filter.a.b c.required=false",
            "hook.x.enabled=false",
        ];
        assert_eq!(settings.into_iter().collect::<Vec<_>>(), expected);
        assert!(without_programs(b"filter.a=b.clean\0").is_err());
        assert!(without_programs(b"hook.\xff.command\0").is_err());
        assert!(without_programs(b"alias.a=b.x\0").is_ok());
    }

    #[test]
    fn reads_the_answers_of_git() {
        let files = ["a.ts", "gone.ts", "empty.ts", "b.ts"].map(str::to_owned);
        let output = b"1f blob 5\none\n2\nbase:./gone.ts missing\n2f blob 0\n\n3f blob 3\ntwo\n";
        let answers = answers(&files.iter().collect::<Vec<_>>(), output);
        let expected = [("a.ts", "one\n2"), ("empty.ts", ""), ("b.ts", "two")];
        let expected = expected.map(|(file, text)| (file.to_owned(), text.to_owned()));
        assert_eq!(answers, expected);
    }
}
