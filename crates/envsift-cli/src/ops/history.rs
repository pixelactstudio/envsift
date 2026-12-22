//! `envsift panic`: env files ever committed on any ref, and the secrets in them.
//!
//! Every commit of every ref and stash goes through one `git diff-tree` with a pathspec, and
//! file contents come from blobs. Only names, masked values and rule metadata leave this
//! module.

use std::collections::{BTreeMap, BTreeSet};

use envsift_core::envfiles;
use envsift_core::parser::parse;
use envsift_core::quote::quote_name;
use envsift_core::rules::Severity;
use serde::Serialize;
use zeroize::Zeroizing;

use super::detect::{Detection, classify_entry};
use super::exposed::masked;
use super::git::Git;
use super::known::is_secret_entry;
use super::sources::worth_reporting;
use super::staged::{is_blocked_env_path, is_team_path, worktrees};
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
    /// An env file that holds one of these values today.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_use: Option<String>,
}

/// Where the committed versions of a file can still be got from, as far as this clone knows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Reach {
    /// Branches of remotes, as of the last fetch: others can have the file.
    pub pushed: Vec<String>,
    /// Tags, which releases are made from.
    pub tags: Vec<String>,
    /// Branches that are only here, and the stash.
    pub local: Vec<String>,
    /// Those of the refs above whose files still hold it, not only their history.
    pub holding: Vec<String>,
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
    /// Where those versions still are.
    pub reach: Reach,
    /// Versions that a partial clone does not have, so they were not read.
    pub unread: usize,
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

/// Whether there is a stash, which rewriting history can delete.
pub fn has_stash(git: &Git) -> bool {
    let found = git.optional(&["rev-parse", "-q", "--verify", "refs/stash"]);
    found.is_some()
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
    // For each path the versions committed: (commit, blob).
    let mut versions: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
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
                reach: Reach::default(),
                unread: 0,
            });
            entry.commits.push(FileCommit {
                sha: commit.sha.clone(),
                author: commit.author.clone(),
                date: commit.date.clone(),
                subject: commit.subject.clone(),
                change,
            });
            if let Some(blob) = blob {
                let version = (commit.sha.clone(), blob);
                versions.entry(path).or_default().push(version);
            }
        }
    }
    let current = current_values(git);
    for (path, committed) in &mut files {
        let versions = versions.get(path.as_str()).map_or(&[][..], Vec::as_slice);
        let ids: BTreeSet<&str> = versions.iter().map(|(_, blob)| blob.as_str()).collect();
        let (leaks, secret, unread) = leaks_in(git, &ids, &current);
        committed.leaks = leaks;
        committed.unread = unread;
        // Without a known secret, any version may be the one that matters.
        let wanted = if secret.is_empty() { ids } else { secret };
        let commits = versions
            .iter()
            .filter(|(_, blob)| wanted.contains(blob.as_str()));
        let commits: BTreeSet<&str> = commits.map(|(commit, _)| commit.as_str()).collect();
        committed.reach = reach(git, path, &commits, &wanted)?;
        let literal = format!(":(literal){path}");
        let tracked = git.bytes(&["ls-files", "-z", "--", &literal])?;
        committed.tracked = !tracked.is_empty();
    }
    Ok(files.into_values().collect())
}

/// Each value that an env file of this repository holds today, with the file.
fn current_values(git: &Git) -> Vec<(Zeroizing<String>, String)> {
    let mut values = Vec::new();
    for (index, root) in worktrees(git).into_iter().enumerate() {
        for file in envfiles::discover(&root).unwrap_or_default() {
            if file.is_example() || is_team_path(&file.path) {
                continue;
            }
            // The first folder is the one `panic` runs in.
            let shown = if index == 0 {
                file.path.clone()
            } else {
                root.join(&file.path).display().to_string()
            };
            for entry in &file.document.entries {
                for reading in entry.readings() {
                    values.push((Zeroizing::new(reading.to_owned()), shown.clone()));
                }
            }
        }
    }
    values
}

/// Secrets in a set of blobs, merged by variable name, the blobs that hold one, and how many
/// blobs could not be read.
fn leaks_in<'a>(
    git: &Git,
    blob_ids: &BTreeSet<&'a str>,
    current: &[(Zeroizing<String>, String)],
) -> (Vec<Leak>, BTreeSet<&'a str>, usize) {
    let mut leaks: BTreeMap<String, Leak> = BTreeMap::new();
    let mut secret = BTreeSet::new();
    let mut unread = 0;
    for &id in blob_ids {
        // One process each: git gives up at the first one a partial clone lacks.
        let Ok(bytes) = git.bytes(&["cat-file", "blob", id]) else {
            unread += 1;
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        for (variable, detection, value) in secrets_in_env(&text) {
            secret.insert(id);
            let shown = masked(&detection, &value);
            let held = current
                .iter()
                .find(|(held, _)| held.as_str() == value.as_str());
            let entry = leaks.entry(variable.clone());
            let leak = entry.or_insert_with(|| Leak {
                variable,
                label: detection.label.clone(),
                provider: detection.provider.clone(),
                severity: detection.severity,
                revoke_url: detection.revoke_url.clone(),
                masked: Vec::new(),
                in_use: None,
            });
            if !leak.masked.contains(&shown) {
                leak.masked.push(shown);
            }
            if leak.in_use.is_none() {
                leak.in_use = held.map(|(_, file)| file.clone());
            }
        }
    }
    let mut leaks: Vec<Leak> = leaks.into_values().collect();
    leaks.sort_by_key(|leak| (leak.severity, leak.variable.clone()));
    (leaks, secret, unread)
}

/// The refs that lead to one of `commits`, and those of them where `path` is one of `blobs`.
fn reach(
    git: &Git,
    path: &str,
    commits: &BTreeSet<&str>,
    blobs: &BTreeSet<&str>,
) -> Result<Reach, CliError> {
    let commits: Vec<&str> = commits.iter().copied().collect();
    let mut refs = BTreeSet::new();
    // In batches, as a command line has a limit.
    for batch in commits.chunks(200) {
        let mut args = vec!["for-each-ref", "--format=%(refname)"];
        for &commit in batch {
            args.extend(["--contains", commit]);
        }
        refs.extend(git.text(&args)?.lines().map(str::to_owned));
    }
    // `origin/HEAD` only points at a branch that is listed by its own name.
    refs.retain(|name| !(name.starts_with("refs/remotes/") && name.ends_with("/HEAD")));
    let mut wanted = String::new();
    for name in &refs {
        wanted.push_str(name);
        wanted.push(':');
        wanted.push_str(path);
        wanted.push('\n');
    }
    // One line per ref: the blob at `path` in its files, or that there is none. A path with a
    // line break cannot be asked for.
    let found = if path.contains('\n') {
        Vec::new()
    } else {
        // Fails in a partial clone that lacks one of them: then no ref is said to hold it.
        let args = ["cat-file", "--batch-check=%(objectname)"];
        git.fed(&args, wanted.as_bytes()).unwrap_or_default()
    };
    let found = String::from_utf8_lossy(&found);
    let mut reach = Reach::default();
    for (name, blob) in refs.iter().zip(found.lines()) {
        if blobs.contains(blob) {
            reach.holding.push(short_ref(name).to_owned());
        }
    }
    for name in &refs {
        let short = short_ref(name).to_owned();
        if name.starts_with("refs/remotes/") || name.starts_with("refs/pull/") {
            reach.pushed.push(short);
        } else if name.starts_with("refs/tags/") {
            reach.tags.push(short);
        } else if name.starts_with("refs/heads/") {
            reach.local.push(short);
        } else if name == "refs/stash" {
            reach.local.push("the stash".to_owned());
        }
    }
    Ok(reach)
}

/// A ref as people write it.
fn short_ref(name: &str) -> &str {
    let prefixes = ["refs/heads/", "refs/remotes/", "refs/tags/"];
    let short = prefixes.iter().find_map(|prefix| name.strip_prefix(prefix));
    short.unwrap_or(name)
}

/// `(variable, detection, value)` for each secret in env file text: rule matches, plus what
/// `guard` keeps out of a commit because of its name.
pub fn secrets_in_env(text: &str) -> Vec<(String, Detection, Zeroizing<String>)> {
    let mut found = Vec::new();
    for entry in parse(text).entries {
        let known = classify_entry(&entry.key, &entry.value);
        let known = known.filter(|it| worth_reporting(it, &entry.value));
        let detection = match known {
            Some(detection) => detection,
            None if is_secret_entry(&entry.key, &entry.value) => {
                Detection::credential("Password or token")
            }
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
        // A submodule is a commit of another repository, and a link only holds a path.
        if mode == "160000" || mode == "120000" {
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

/// What follows `git` to remove the paths from every commit of a throwaway clone. `None` when a
/// path cannot be part of a command.
pub fn filter_repo_command(paths: &[String]) -> Option<String> {
    let mut command = "filter-repo --force --invert-paths".to_owned();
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
    // BFG reads a name as a pattern, so one with these would match other files too.
    let is_pattern = |name: &&str| name.contains(['*', '?', '[', ']', '{', '}', ',']);
    if names.iter().any(is_pattern) {
        return None;
    }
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
            "\u{1}c3\0A\0B\0add\0\n:000000 100644 0 a1 A\0.env\0:000000 160000 0 f1 A\0x.env\0\
             :000000 120000 0 b1 A\0link/.env\0",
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
            "filter-repo --force --invert-paths --path .env --path \
             {quote}apps/x y/.env.local{quote}"
        );
        let bfg = format!("bfg --delete-files {quote}{{.env,.env.local}}{quote}");
        let expected = (Some(expected), Some(bfg));
        assert_eq!(commands(&[".env", "apps/x y/.env.local"]), expected);

        let (filter, bfg) = commands(&["-rf/-x.env"]);
        let expected = "filter-repo --force --invert-paths --path=-rf/-x.env";
        assert_eq!(filter.as_deref(), Some(expected));
        assert_eq!(bfg.as_deref(), Some("bfg --delete-files=-x.env"));

        let (filter, bfg) = commands(&["new\nline/.env"]);
        assert_eq!(filter, None);
        assert_eq!(bfg.as_deref(), Some("bfg --delete-files .env"));

        let (filter, bfg) = commands(&["a*.env"]);
        assert!(filter.is_some());
        assert_eq!(bfg, None);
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

        // Settings, and logins that everybody knows.
        let harmless = "NEXT_PUBLIC_WEBAPP_URL=http://localhost:3000\nDB_PASSWORD=postgres\n\
                        DATABASE_URL=postgres://postgres:postgres@localhost:5432/app\n";
        assert_eq!(secrets_in_env(harmless).len(), 0);
    }
}
