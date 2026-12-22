//! `envsift panic`: env files ever committed on any ref, and the secrets in them.
//!
//! Every commit of every ref and stash goes through one `git diff-tree` with a pathspec, and
//! file contents come from blobs. Only names, masked values and rule metadata leave this
//! module.

use std::collections::{BTreeMap, HashSet};

use envsift_core::parser::parse;
use envsift_core::quote::quote_name;
use envsift_core::rules::{Severity, rules};
use serde::Serialize;
use zeroize::Zeroizing;

use super::detect::{Detection, classify_entry, plausible_credential};
use super::exposed::masked;
use super::git::Git;
use super::staged::is_blocked_env_path;
use crate::error::CliError;

/// Pathspecs for every env file at any depth: `.env.local`, `docker.env`, `.dev.vars`.
const ENV_PATHSPECS: &[&str] = &[
    ":(glob)**/.env*",
    ":(glob)**/.dev.vars*",
    ":(glob)**/*.env",
    ":(glob)**/*.env.*",
];

/// One commit that touched an env file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileCommit {
    /// Full commit id.
    pub sha: String,
    /// Author name.
    pub author: String,
    /// Author date (ISO 8601).
    pub date: String,
    /// First line of the message.
    pub subject: String,
    /// `added`, `modified` or `deleted`.
    pub change: &'static str,
}

/// A secret found in a committed version of an env file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Leak {
    /// Variable name.
    pub variable: String,
    /// What it is.
    pub label: String,
    /// Who issued it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// How bad a leak is.
    pub severity: Severity,
    /// Where to revoke or rotate it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoke_url: Option<String>,
    /// Masked values, one per distinct committed value.
    pub masked: Vec<String>,
}

/// An env file found in history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommittedFile {
    /// Path relative to the repository root.
    pub path: String,
    /// Commits that added, changed or deleted it, newest first.
    pub commits: Vec<FileCommit>,
    /// Whether the current commit still contains it.
    pub tracked: bool,
    /// Secrets in its committed versions.
    pub leaks: Vec<Leak>,
}

/// Commit metadata from `git log`.
#[derive(Debug, Clone)]
struct Commit {
    sha: String,
    author: String,
    date: String,
    subject: String,
}

/// A file one commit changed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Changed {
    /// `added`, `modified` or `deleted`.
    change: &'static str,
    path: String,
    /// The blob the commit left there, unless it deleted the file.
    blob: Option<String>,
}

/// Whether the clone lacks older commits, which are then not searched.
pub fn is_shallow(git: &Git) -> bool {
    let answer = git.optional(&["rev-parse", "--is-shallow-repository"]);
    answer.is_some_and(|answer| answer.trim() == "true")
}

/// Finds env files in the history of every ref and stash. With `file`, only that path is
/// searched (and templates are not filtered out).
pub fn committed_env_files(git: &Git, file: Option<&str>) -> Result<Vec<CommittedFile>, CliError> {
    let literal = file.map(|path| format!(":(literal){path}"));
    let pathspecs = literal
        .as_deref()
        .map_or_else(|| ENV_PATHSPECS.to_vec(), |literal| vec![literal]);
    // `--all` has only the newest stash. The older ones are in its reflog.
    let stashes = git.optional(&["rev-list", "--walk-reflogs", "refs/stash"]);
    let mut revisions = vec!["rev-list", "--all"];
    revisions.extend(stashes.as_deref().unwrap_or_default().lines());
    // Each commit is compared with its parents. `git log` with paths would instead skip the
    // side of a merge that left them as the other side had them.
    let mut args = vec![
        "diff-tree",
        "--stdin",
        "-r",
        // A merge, which a stash is too, lists what it has differently from every parent.
        "-c",
        "--root",
        "--no-renames",
        "--raw",
        "--no-abbrev",
        "-z",
        "--format=%x01%H%x00%an%x00%aI%x00%s",
        "--",
    ];
    args.extend(&pathspecs);
    let log = git.piped(&revisions, &args)?;
    let mut files: BTreeMap<String, CommittedFile> = BTreeMap::new();
    let mut blobs: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    for (commit, changes) in parse_log(&log) {
        for Changed { change, path, blob } in changes {
            if file.is_none() && !is_blocked_env_path(&path) {
                continue;
            }
            let entry = files.entry(path.clone());
            let entry = entry.or_insert_with(|| CommittedFile {
                path: path.clone(),
                commits: Vec::new(),
                tracked: false,
                leaks: Vec::new(),
            });
            entry.commits.push(FileCommit {
                sha: commit.sha.clone(),
                author: commit.author.clone(),
                date: commit.date.clone(),
                subject: commit.subject.clone(),
                change,
            });
            if let Some(blob) = blob {
                blobs.entry(path).or_default().insert(blob);
            }
        }
    }
    for (path, committed) in &mut files {
        let blob_ids = blobs.get(path.as_str()).cloned().unwrap_or_default();
        committed.leaks = leaks_in(git, &blob_ids)?;
        let literal = format!(":(literal){path}");
        let tracked = git.bytes(&["ls-files", "-z", "--", &literal])?;
        committed.tracked = !tracked.is_empty();
    }
    Ok(files.into_values().collect())
}

/// Secrets in a set of blobs, merged by variable name.
fn leaks_in(git: &Git, blob_ids: &HashSet<String>) -> Result<Vec<Leak>, CliError> {
    let mut ids: Vec<&String> = blob_ids.iter().collect();
    ids.sort();
    let mut leaks: BTreeMap<String, Leak> = BTreeMap::new();
    for id in ids {
        let bytes = git.bytes(&["cat-file", "blob", id])?;
        let text = String::from_utf8_lossy(&bytes);
        for (variable, detection, value) in secrets_in_env(&text) {
            let shown = masked(&detection, &value);
            let entry = leaks.entry(variable.clone());
            let leak = entry.or_insert_with(|| Leak {
                variable,
                label: detection.label.clone(),
                provider: detection.provider.clone(),
                severity: detection.severity,
                revoke_url: detection.revoke_url.clone(),
                masked: Vec::new(),
            });
            if !leak.masked.contains(&shown) {
                leak.masked.push(shown);
            }
        }
    }
    let mut leaks: Vec<Leak> = leaks.into_values().collect();
    leaks.sort_by_key(|leak| (leak.severity, leak.variable.clone()));
    Ok(leaks)
}

/// `(variable, detection, value)` for each secret in env file text: rule matches, plus values
/// of secret-looking names.
pub fn secrets_in_env(text: &str) -> Vec<(String, Detection, Zeroizing<String>)> {
    let rules = rules();
    let mut found = Vec::new();
    for entry in parse(text).entries {
        let named = rules.is_secret_name(&entry.key) && plausible_credential(&entry.value);
        let detection = match classify_entry(&entry.key, &entry.value) {
            Some(detection) => detection,
            None if named => Detection::credential("Password or token"),
            None => continue,
        };
        found.push((entry.key, detection, entry.value));
    }
    found
}

/// Reads `git diff-tree --stdin -c --raw -z`: for each commit `\x01<id>`, author, date and
/// subject, then the files it changed.
fn parse_log(log: &[u8]) -> Vec<(Commit, Vec<Changed>)> {
    let mut commits: Vec<(Commit, Vec<Changed>)> = Vec::new();
    let mut fields = log
        .split(|byte| *byte == 0)
        .map(|field| String::from_utf8_lossy(field).into_owned());
    while let Some(field) = fields.next() {
        if let Some(sha) = field.strip_prefix('\u{1}') {
            let mut next = || fields.next().unwrap_or_default();
            let commit = Commit {
                sha: sha.to_owned(),
                author: next(),
                date: next(),
                subject: next(),
            };
            commits.push((commit, Vec::new()));
            continue;
        }
        // `:<mode> <mode> <id> <id> <status>`, with one more colon, mode and id for each further
        // parent of a merge. The last mode and id are what the commit left.
        let entry = field.trim_start_matches('\n');
        let rest = entry.trim_start_matches(':');
        let parents = entry.len() - rest.len();
        let parts: Vec<&str> = rest.split(' ').collect();
        let (Some(&mode), Some(&id), Some(&status)) =
            (parts.get(parents), parts.get(2 * parents + 1), parts.last())
        else {
            continue;
        };
        if parents == 0 {
            continue;
        }
        let (Some(path), Some((_, changes))) = (fields.next(), commits.last_mut()) else {
            break;
        };
        // A submodule is a commit of another repository, not a file.
        if mode == "160000" {
            continue;
        }
        let change = match status.chars().next() {
            Some('A') => "added",
            Some('D') => "deleted",
            _ => "modified",
        };
        let blob = (change != "deleted").then(|| id.to_owned());
        changes.push(Changed { change, path, blob });
    }
    commits
}

/// `git filter-repo` command that removes the paths from every commit. `None` when a path cannot
/// be part of a command.
pub fn filter_repo_command(paths: &[String]) -> Option<String> {
    let mut command = "git filter-repo --invert-paths".to_owned();
    for path in paths {
        command.push(' ');
        command.push_str(&option("--path", path)?);
    }
    Some(command)
}

/// BFG alternative (matches file names, not paths). `None` like above.
pub fn bfg_command(paths: &[String]) -> Option<String> {
    let mut names: Vec<&str> = paths
        .iter()
        .map(|path| path.rsplit('/').next().unwrap_or(path))
        .collect();
    names.sort_unstable();
    names.dedup();
    let pattern = if names.len() == 1 {
        names[0].to_owned()
    } else {
        format!("{{{}}}", names.join(","))
    };
    let files = option("--delete-files", &pattern)?;
    Some(format!("bfg {files}"))
}

/// An option with a name from the repository. Both tools compare names as git writes them, so
/// one that looks like an option comes after a `=` and not with `./` in front.
fn option(option: &str, name: &str) -> Option<String> {
    let quoted = quote_name(name)?;
    Some(if name.starts_with(['-', ':']) {
        format!("{option}={}", quoted.replacen("./", "", 1))
    } else {
        format!("{option} {quoted}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_commits_and_what_they_changed() {
        let log = [
            "\u{1}m1\0Dev\0day\0merge\0\0::000000 000000 100644 0 0 c3 AA\0.env\0",
            "\u{1}c1\0Dev\0day\0remove\0\n:100644 000000 a1 0 D\0a b/.env\0",
            "\u{1}c2\0Dev\0day\0nothing\0\0",
            "\u{1}c3\0A\0B\0add\0\n:000000 100644 0 a1 A\0.env\0:000000 160000 0 f1 A\0x.env\0",
        ]
        .concat();
        let commits = parse_log(log.as_bytes());
        let ids: Vec<&str> = commits
            .iter()
            .map(|(commit, _)| commit.sha.as_str())
            .collect();
        assert_eq!(ids, ["m1", "c1", "c2", "c3"]);
        assert_eq!(commits[1].0.subject, "remove");
        let changed = |at: usize| {
            let changes = commits[at].1.iter();
            changes
                .map(|file| (file.change, file.path.as_str(), file.blob.as_deref()))
                .collect::<Vec<_>>()
        };
        assert_eq!(changed(0), [("added", ".env", Some("c3"))]);
        assert_eq!(changed(1), [("deleted", "a b/.env", None)]);
        assert_eq!(changed(2), []);
        assert_eq!(changed(3), [("added", ".env", Some("a1"))]);
    }

    #[test]
    fn builds_purge_commands() {
        let commands = |paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
            (filter_repo_command(&paths), bfg_command(&paths))
        };
        let quote = if cfg!(windows) { '"' } else { '\'' };
        let expected = format!(
            "git filter-repo --invert-paths --path .env --path {quote}apps/x y/.env.local{quote}"
        );
        let bfg = format!("bfg --delete-files {quote}{{.env,.env.local}}{quote}");
        let expected = (Some(expected), Some(bfg));
        assert_eq!(commands(&[".env", "apps/x y/.env.local"]), expected);

        let (filter, bfg) = commands(&["-rf/-x.env"]);
        let expected = "git filter-repo --invert-paths --path=-rf/-x.env";
        assert_eq!(filter.as_deref(), Some(expected));
        assert_eq!(bfg.as_deref(), Some("bfg --delete-files=-x.env"));

        let (filter, bfg) = commands(&["new\nline/.env"]);
        assert_eq!(filter, None);
        assert_eq!(bfg.as_deref(), Some("bfg --delete-files .env"));
    }

    #[test]
    fn finds_secrets_in_env_text() {
        let live = format!("sk_{}_{}", "live", "4eC39HqLyjWDarjtT1zdp7dc");
        let password = "hunter2".repeat(2);
        let text = format!("PORT=3000\nSTRIPE_SECRET_KEY={live}\nDB_PASSWORD={password}\n");
        let found = secrets_in_env(&text);
        let names: Vec<&str> = found.iter().map(|(name, ..)| name.as_str()).collect();
        assert_eq!(names, vec!["STRIPE_SECRET_KEY", "DB_PASSWORD"]);
        assert_eq!(found[0].1.provider.as_deref(), Some("Stripe"));
    }
}
