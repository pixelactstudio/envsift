//! Checks run by the installed git hooks and by `envsift guard scan`.
//!
//! `pre-commit` reads the staged version of each file from the index, so what is checked is
//! exactly what would be committed, and reports only lines the commit adds. It runs `git` a few
//! times, not once per file. `commit-msg` reads the message. `pre-push` reads what each commit
//! adds that the remote does not have, so a secret that a later commit removed is found too.
//! Values of the local env files are looked for in any form. `post-merge` and `post-checkout`
//! compare variable names in templates and team files with the local env files.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead};
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use envsift_core::envfiles::{self, environment_of, is_env_file_name};
use envsift_core::parser::parse;
use serde::Serialize;
use zeroize::Zeroizing;

use super::ai::MEDIA;
use super::allow::{self, AllowList};
use super::detect::{
    self, ALLOW_MARKER, DATABASE_RULE, Found, GOOGLE_KEY_RULE, JWT_RULE, Jwt, Names,
    PRIVATE_KEY_RULE, SERVICE_ACCOUNT_RULE,
};
use super::exposed::masked;
use super::git::{Blobs, Git, nul_fields};
use super::known::{KnownValues, Searcher, is_secret_entry};
use super::sources::is_secret_env_file;
use crate::error::CliError;

/// Files larger than this are not checked for secrets.
const MAX_CHECKED_BYTES: u64 = 10 * 1024 * 1024;

/// Bytes checked for NUL to tell binary files apart.
const BINARY_PROBE: usize = 8000;

/// Extensions of program source and prose, where only quoted values count by name.
const SOURCE_EXTENSIONS: &[&str] = &[
    "astro", "c", "cc", "cjs", "cpp", "cs", "cts", "dart", "ex", "exs", "go", "h", "hpp", "java",
    "js", "jsx", "kt", "md", "mdx", "mjs", "mts", "php", "py", "rb", "rs", "scala", "svelte",
    "swift", "ts", "tsx", "vue",
];

/// Lock files that do not end in `.lock`.
const LOCK_FILES: &[&str] = &[
    "go.sum",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "pnpm-lock.yaml",
];

/// Folders of translations and of code somebody else wrote.
const NOISE_FOLDERS: &[&str] = &[
    ".yarn",
    "dist",
    "i18n",
    "lang",
    "locale",
    "locales",
    "node_modules",
    "translations",
    "vendor",
];

/// Lines longer than this are minified or generated.
const MAX_WRITTEN_LINE: usize = 1000;

/// Lines searched on both sides of the added ones: more than a private key takes.
const CONTEXT: usize = 60;

/// The rule of a finding by name, and of a whole env file, in `.guard-allow`.
const NAMED_RULE: &str = "credential";
const ENV_FILE_RULE: &str = "env-file";

/// The most commits of one push that are checked.
pub const MAX_PUSHED: usize = 500;

/// Where a finding in a commit message is said to be.
const MESSAGE: &str = "commit message";

/// What `git commit --verbose` puts above the diff, which git cuts off the message again.
const SCISSORS: &str = "------------------------ >8 ------------------------";

/// Whether a finding stops the commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Clearly a secret.
    Block,
    /// Maybe one: said, but not blocked.
    Warn,
}

/// One thing found in one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    /// Path relative to the repository root, with `/` separators.
    pub path: String,
    /// 1-based line; none when the whole file is the problem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// What it is.
    pub label: String,
    /// Masked value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub masked: Option<String>,
    /// The env variable the value is a copy of: `DB_PASSWORD in .env`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_in: Option<String>,
    /// The commit that added it, when the commits of a push are checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The rule, as `.guard-allow` names it.
    pub rule: String,
    /// Fingerprint of the value for `.guard-allow`. Not in JSON: it is the same on every
    /// machine, so a weak value could be guessed from it.
    #[serde(skip)]
    pub fingerprint: String,
}

/// The result of a check.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Checked {
    /// What must not be committed.
    pub blocked: Vec<Issue>,
    /// What is worth a look.
    pub warnings: Vec<Issue>,
    /// Number of files looked at.
    pub files_checked: usize,
    /// Findings that `.guard-allow` lets through.
    pub allowed: usize,
    /// What was not checked: binary or oversized files, and what cannot be read.
    pub skipped: Vec<String>,
    /// Commits of a push that were not checked: the older ones, past [`MAX_PUSHED`].
    pub commits_not_checked: usize,
}

impl Checked {
    fn record(&mut self, allowed: &AllowList, level: Level, issue: Issue) {
        if allowed.allows(&issue.path, &issue.rule, &issue.fingerprint) {
            self.allowed += 1;
            return;
        }
        match level {
            Level::Block => self.blocked.push(issue),
            Level::Warn => self.warnings.push(issue),
        }
    }

    /// Adds what one commit holds, naming the commit. What an older commit showed already is not
    /// listed again.
    fn add_commit(&mut self, commit: &str, found: Checked) {
        let lists = [
            (&mut self.blocked, found.blocked),
            (&mut self.warnings, found.warnings),
        ];
        for (list, new) in lists {
            let seen = list.len();
            for mut issue in new {
                let known = list[..seen].iter().any(|old| {
                    old.path == issue.path
                        && old.rule == issue.rule
                        && old.fingerprint == issue.fingerprint
                });
                if !known {
                    issue.commit = Some(commit.to_owned());
                    list.push(issue);
                }
            }
        }
        for path in found.skipped {
            if !self.skipped.contains(&path) {
                self.skipped.push(path);
            }
        }
        self.files_checked += found.files_checked;
        self.allowed += found.allowed;
    }
}

/// Whether a path is an env file that must not be committed. Templates (`.env.example`,
/// `.env.sample`, `.env.template`) and encrypted team files in `.envsift/` are fine.
pub fn is_blocked_env_path(path: &str) -> bool {
    !is_team_path(path) && is_secret_env_file(file_name(path))
}

pub fn is_team_path(path: &str) -> bool {
    path.starts_with(".envsift/") || path.contains("/.envsift/")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The finding for an env file: one line for the file says more than one for each value.
/// `blocks` says that a value in it was found to be a secret. None when all is encrypted.
fn env_file(path: &str, text: &str, blocks: bool) -> Option<(Level, Issue)> {
    let lines: Vec<&str> = text.lines().collect();
    let entries = parse(text).entries;
    let marked = |line: usize| {
        let line = lines.get(line.saturating_sub(1));
        line.is_some_and(|line| line.contains(ALLOW_MARKER))
    };
    let secrets: Zeroizing<Vec<String>> = Zeroizing::new(
        entries
            .iter()
            .filter(|entry| !marked(entry.line) && is_secret_entry(&entry.key, &entry.value))
            .map(|entry| format!("{}={}", entry.key, entry.value.as_str()))
            .collect(),
    );
    // A file as dotenvx writes it: encrypted values and the public key.
    let locked = entries
        .iter()
        .any(|entry| detect::is_encrypted(&entry.value));
    let encrypted = locked
        && entries.iter().all(|entry| {
            let public = detect::is_public_name(&detect::normalize_name(&entry.key));
            public || entry.value.is_empty() || detect::is_encrypted(&entry.value)
        });
    let (level, label) = if blocks || !secrets.is_empty() {
        (Level::Block, "env file with real values")
    } else if encrypted {
        return None;
    } else {
        (Level::Warn, "env file, check that it holds no secrets")
    };
    // A new secret in the file gives a new fingerprint, so it is reported again.
    let content = if secrets.is_empty() {
        Zeroizing::new(text.to_owned())
    } else {
        Zeroizing::new(secrets.join("\n"))
    };
    let issue = Issue {
        path: path.to_owned(),
        line: None,
        label: label.to_owned(),
        masked: None,
        used_in: None,
        commit: None,
        rule: ENV_FILE_RULE.to_owned(),
        fingerprint: allow::fingerprint(ENV_FILE_RULE, &content),
    };
    Some((level, issue))
}

fn unread_env_file(path: String) -> Issue {
    Issue {
        fingerprint: allow::fingerprint(ENV_FILE_RULE, &path),
        path,
        line: None,
        label: "env file that cannot be read".to_owned(),
        masked: None,
        used_in: None,
        commit: None,
        rule: ENV_FILE_RULE.to_owned(),
    }
}

/// The work tree, and the main one when this is a linked worktree: env files often live only
/// there.
pub fn worktrees(git: &Git) -> Vec<PathBuf> {
    let mut roots = vec![git.dir().to_path_buf()];
    let Some(common) = git.optional(&["rev-parse", "--git-common-dir"]) else {
        return roots;
    };
    let common = git.dir().join(common.trim());
    let dot_git = common.file_name().is_some_and(|name| name == ".git");
    if let Some(main) = common.parent().filter(|_| dot_git) {
        if fs::canonicalize(main).ok() != fs::canonicalize(git.dir()).ok() {
            roots.push(main.to_path_buf());
        }
    }
    roots
}

/// Looks for secrets and for the values of the repository's env files. A value in one of the
/// `unchanged` templates is a documented default. Also gives the env files that could not be read:
/// nobody looks for their values.
fn searcher(git: &Git, changed: &HashSet<String>) -> (Searcher, Vec<String>) {
    let mut env_files = Vec::new();
    let mut templates = Vec::new();
    let mut not_read = Vec::new();
    for root in worktrees(git) {
        let (env_found, unreadable) = envfiles::discover_all(&root).unwrap_or_default();
        not_read.extend(unreadable.into_iter().map(|file| file.file));
        for file in env_found {
            if is_team_path(&file.path) {
                continue;
            }
            let path = root.join(&file.path);
            if !file.is_example() {
                env_files.push(path);
            } else if !changed.contains(&file.path) {
                templates.push(path);
            }
        }
    }
    not_read.sort();
    not_read.dedup();
    let known = KnownValues::load(&env_files, &templates);
    (Searcher::new(known), not_read)
}

fn names_for(path: &str) -> Names {
    let extension = file_name(path)
        .rsplit_once('.')
        .map(|(_, extension)| extension);
    let source = extension.is_some_and(|extension| {
        let extension = extension.to_ascii_lowercase();
        SOURCE_EXTENSIONS.contains(&extension.as_str())
    });
    if source {
        Names::Source
    } else {
        Names::Settings
    }
}

/// Lock files, translations and vendored code are full of names and values that look like
/// credentials. Only provider keys and env copies count there.
fn is_noise_path(path: &str) -> bool {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    let extension = Path::new(name).extension();
    extension.is_some_and(|extension| extension.eq_ignore_ascii_case("lock"))
        // Such as the compiled `ci.lock.yml` of agent workflows.
        || name.contains(".lock.")
        || LOCK_FILES.contains(&name)
        || name.contains(".min.")
        || folders
            .split('/')
            .any(|folder| NOISE_FOLDERS.contains(&folder))
}

/// Documentation, examples and API descriptions, whose values are mostly samples.
fn is_sample_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let (folders, name) = lower.rsplit_once('/').unwrap_or(("", &lower));
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    matches!(extension, Some("md" | "mdx" | "rst" | "adoc" | "defaults"))
        || name.contains("openapi")
        || name.contains("swagger")
        || folders
            .split('/')
            .any(|folder| matches!(folder, "docs" | "doc" | "example" | "examples"))
}

/// Whether a path holds tests or fixtures, which are full of made up values.
fn is_test_path(path: &str) -> bool {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    let name = name.to_ascii_lowercase();
    let test_folder = folders.split('/').any(|folder| {
        matches!(
            folder.to_ascii_lowercase().as_str(),
            "test"
                | "tests"
                | "__tests__"
                | "__mocks__"
                | "fixtures"
                | "__fixtures__"
                | "testdata"
                | "spec"
                | "e2e"
                | "mocks"
                | "playwright"
                | "cypress"
        )
    });
    let marks = [
        ".test.",
        ".spec.",
        "_test.",
        "_spec.",
        ".e2e.",
        ".e2e-spec.",
        ".servertest.",
        ".clienttest.",
        ".stories.",
    ];
    test_folder
        || marks.iter().any(|mark| name.contains(mark))
        || name.starts_with("test_")
        || name.starts_with("tests.")
        || matches!(name.as_str(), "conftest.py" | "pytest.ini")
}

/// Whether a finding blocks the commit, is worth a warning or is neither. `written` is its
/// line and `text` the whole file.
fn judge(found: &Found, path: &str, written: &str, text: &str) -> Option<Level> {
    if detect::is_harmless(&found.value) {
        return None;
    }
    let Some(used) = &found.env else {
        return weigh(found, path, written, text);
    };
    // A documented default may sit in a template; anything generated may not.
    let template = environment_of(file_name(path)) == "example";
    if template && !found.detection.live && !detect::looks_random(&found.value) {
        Some(Level::Warn)
    } else if used.secret {
        Some(Level::Block)
    } else {
        Some(weigh(found, path, written, text).unwrap_or(Level::Warn))
    }
}

/// [`judge`] for a value that is no copy of a secret from an env file.
fn weigh(found: &Found, path: &str, written: &str, text: &str) -> Option<Level> {
    let detection = &found.detection;
    if detection.test {
        return None;
    }
    let tests = is_test_path(path);
    let samples = tests || is_sample_path(path);
    // Where made up values are written.
    let unsure = samples || environment_of(file_name(path)) == "example";
    let block_if = |sure: bool| {
        Some(if sure && !samples {
            Level::Block
        } else {
            Level::Warn
        })
    };
    match detection.rule_id.as_deref() {
        Some(PRIVATE_KEY_RULE | SERVICE_ACCOUNT_RULE) => block_if(true),
        Some(JWT_RULE) => match detect::jwt_state(&found.value) {
            Jwt::Usable => block_if(true),
            Jwt::Expired | Jwt::Example => None,
        },
        Some(DATABASE_RULE) => {
            let Some(login) = detect::url_login(&found.value) else {
                return block_if(false);
            };
            let weak = detect::is_weak_password(login.user, login.password);
            let local = detect::is_local_host(login.host);
            if local && (weak || unsure) {
                None
            } else {
                block_if(!weak && !local)
            }
        }
        // Firebase and Maps keys ship to browsers.
        Some(GOOGLE_KEY_RULE) => block_if(!detect::mentions_public_google_key(text)),
        // Test data is full of made up keys in a provider's format.
        Some(_) if detection.live && !tests => Some(Level::Block),
        Some(_) => Some(Level::Warn),
        // Found by its name only: weaker evidence than a provider format or an env copy, so it
        // never blocks.
        None => {
            let noise = written.len() > MAX_WRITTEN_LINE || is_noise_path(path);
            let made_up = unsure && !detect::has_random_run(&found.value);
            (!noise && !made_up).then_some(Level::Warn)
        }
    }
}

fn secret_issue(path: &str, found: Found, top: &Path) -> Issue {
    let used_in = found.env.as_ref().map(|used| {
        let file = used.file.strip_prefix(top).unwrap_or(&used.file);
        format!("{} in {}", used.name, file.display())
    });
    let rule = found.detection.rule_id.as_deref();
    let rule = rule.unwrap_or(NAMED_RULE).to_owned();
    Issue {
        path: path.to_owned(),
        line: Some(found.line),
        masked: Some(masked(&found.detection, &found.value)),
        fingerprint: allow::fingerprint(&rule, &found.value),
        rule,
        label: found.detection.label,
        used_in,
        commit: None,
    }
}

/// The line a finding is on.
fn written<'a>(lines: &[&'a str], found: &Found) -> &'a str {
    let line = lines.get(found.line.saturating_sub(1));
    line.copied().unwrap_or_default()
}

/// What a file holds, as far as it can be checked.
enum Content<'a> {
    Text(Cow<'a, str>),
    Binary,
    TooLarge,
}

fn content(bytes: &[u8]) -> Content<'_> {
    if !u64::try_from(bytes.len()).is_ok_and(|length| length <= MAX_CHECKED_BYTES) {
        return Content::TooLarge;
    }
    // Windows tools often save UTF-16, which is full of NUL bytes.
    let order: Option<fn([u8; 2]) -> u16> = match bytes {
        [0xff, 0xfe, ..] => Some(u16::from_le_bytes),
        [0xfe, 0xff, ..] => Some(u16::from_be_bytes),
        _ => None,
    };
    if let Some(order) = order {
        let pairs = bytes[2..].chunks_exact(2);
        let units = pairs.map(|pair| order([pair[0], pair[1]]));
        let decoded = char::decode_utf16(units);
        let text = decoded.map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER));
        return Content::Text(Cow::Owned(text.collect()));
    }
    if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
        Content::Binary
    } else {
        Content::Text(String::from_utf8_lossy(bytes))
    }
}

/// Pictures, archives and programs, which nobody expects to be checked.
fn is_media(path: &str) -> bool {
    let extension = Path::new(path).extension();
    let extension = extension.map(|extension| extension.to_string_lossy().to_ascii_lowercase());
    extension.is_some_and(|extension| MEDIA.contains(&extension.as_str()) && extension != "lock")
}

/// A staged file.
struct Staged {
    path: String,
    /// The blob in the index.
    id: String,
    /// The numbers of the lines it adds.
    added: Vec<Range<usize>>,
    /// It is a commit of another repository, so there is no content to read.
    submodule: bool,
}

/// What the diffs are read with, whatever git is set to.
const DIFF_FLAGS: [&str; 14] = [
    "--raw",
    "--no-abbrev",
    "-z",
    "--patch",
    "--unified=0",
    "--inter-hunk-context=0",
    "--find-renames",
    "--diff-filter=ACMRT",
    "--ignore-submodules=all",
    "--submodule=short",
    "--text",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
];

/// The files a diff changes and the lines each adds: one run of git for all of them.
fn changes(git: &Git, command: &[&str], trees: &[&str]) -> Result<Vec<Staged>, CliError> {
    let mut args = command.to_vec();
    args.extend(DIFF_FLAGS);
    args.extend(trees);
    git.stream(&args, |mut diff| read_diff(&mut diff))
}

/// What a commit adds. For a merge, only what differs from every parent: the rest came with one
/// of them.
fn commit_changes(git: &Git, commit: &str, parents: &[&str]) -> Result<Vec<Staged>, CliError> {
    let command = ["diff-tree", "-r", "--no-commit-id"];
    match parents {
        [] => changes(git, &command, &["--root", commit]),
        &[parent] => changes(git, &command, &[parent, commit]),
        _ => merged_changes(git, &command, parents, Some(commit)),
    }
}

/// The files that differ from every parent of a merge, and the lines each adds to all of them.
/// Paths are compared before contents are asked for: a partial clone may lack what only one side
/// changed, and envsift fetches nothing. Without `commit`, the index is compared.
fn merged_changes(
    git: &Git,
    command: &[&str],
    parents: &[&str],
    commit: Option<&str>,
) -> Result<Vec<Staged>, CliError> {
    let mut differ: Option<HashSet<String>> = None;
    for &parent in parents {
        let mut args = command.to_vec();
        args.extend(["--name-only", "--no-renames", "-z", parent]);
        args.extend(commit);
        let paths: HashSet<String> = nul_fields(&git.bytes(&args)?).into_iter().collect();
        match &mut differ {
            Some(differ) => differ.retain(|path| paths.contains(path)),
            None => differ = Some(paths),
        }
    }
    let differ = differ.unwrap_or_default().into_iter();
    let specs: Vec<String> = differ.map(|path| format!(":(literal){path}")).collect();
    let mut files = Vec::new();
    // In parts, because a command line has a limit.
    for part in specs.chunks(200) {
        let mut new: Option<Vec<Staged>> = None;
        for &parent in parents {
            let mut trees = vec![parent];
            trees.extend(commit);
            trees.push("--");
            trees.extend(part.iter().map(String::as_str));
            let added = changes(git, command, &trees)?;
            match &mut new {
                Some(new) => only_new(new, added),
                None => new = Some(added),
            }
        }
        files.extend(new.unwrap_or_default());
    }
    Ok(files)
}

/// Keeps what is also new compared with another parent of a merge.
fn only_new(files: &mut Vec<Staged>, other: Vec<Staged>) {
    let other: HashMap<String, Vec<Range<usize>>> = other
        .into_iter()
        .map(|file| (file.path, file.added))
        .collect();
    files.retain_mut(|file| {
        let Some(ranges) = other.get(&file.path) else {
            return false;
        };
        file.added = both(&file.added, ranges);
        true
    });
}

/// Reads `git diff --raw -z --patch`: an entry for every file, an empty field, then the patches
/// in the same order.
fn read_diff(diff: &mut impl BufRead) -> io::Result<Vec<Staged>> {
    let unexpected = || {
        let message = "git printed a diff that envsift cannot read";
        io::Error::new(io::ErrorKind::InvalidData, message)
    };
    let mut files = Vec::new();
    // The file each patch is of. A file that became a link, or the reverse, has two.
    let mut patches = Vec::new();
    while let Some(entry) = nul_field(diff)?.filter(|entry| !entry.is_empty()) {
        // `:<mode> <mode> <id> <id> <status>`
        let parts: Vec<&str> = entry.split(' ').collect();
        let &[first, mode, _, id, status] = parts.as_slice() else {
            return Err(unexpected());
        };
        if !first.starts_with(':') {
            return Err(unexpected());
        }
        if status.starts_with(['R', 'C']) {
            nul_field(diff)?;
        }
        let path = nul_field(diff)?.ok_or_else(unexpected)?;
        if status == "T" {
            patches.push(files.len());
        }
        patches.push(files.len());
        files.push(Staged {
            path,
            id: id.to_owned(),
            added: Vec::new(),
            submodule: mode == SUBMODULE_MODE,
        });
    }
    let mut patches = patches.into_iter();
    let mut file = None;
    let mut line = Vec::new();
    while line_start(diff, &mut line)? {
        if line.starts_with(b"diff --git ") {
            file = Some(patches.next().ok_or_else(unexpected)?);
        } else if let Some(added) = added_range(&String::from_utf8_lossy(&line)) {
            let file = file.and_then(|at| files.get_mut(at));
            file.ok_or_else(unexpected)?.added.push(added);
        }
    }
    // A missing patch would hide what its file adds.
    if patches.next().is_some() {
        return Err(unexpected());
    }
    // A file that became a submodule is listed even though submodules are ignored.
    files.retain(|file| !file.submodule);
    Ok(files)
}

/// The next field that ends in NUL.
fn nul_field(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut field = Vec::new();
    if input.read_until(0, &mut field)? == 0 {
        return Ok(None);
    }
    if field.last() == Some(&0) {
        field.pop();
    }
    Ok(Some(String::from_utf8_lossy(&field).into_owned()))
}

/// Reads a line and keeps only its start: with `--text`, one line of a binary file can be huge.
fn line_start(input: &mut impl BufRead, start: &mut Vec<u8>) -> io::Result<bool> {
    start.clear();
    let mut read = false;
    loop {
        let buffer = input.fill_buf()?;
        if buffer.is_empty() {
            return Ok(read);
        }
        read = true;
        let end = buffer.iter().position(|&byte| byte == b'\n');
        let room = LINE_START.saturating_sub(start.len());
        let length = end.unwrap_or(buffer.len()).min(room);
        start.extend_from_slice(&buffer[..length]);
        let used = end.map_or(buffer.len(), |end| end + 1);
        input.consume(used);
        if end.is_some() {
            return Ok(true);
        }
    }
}

/// The new-file lines of a hunk header of a `-U0` diff: `@@ -a,b +c,d @@`.
fn added_range(line: &str) -> Option<Range<usize>> {
    let (_, new) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let new = new.split(' ').next()?;
    let (start, count) = new.split_once(',').unwrap_or((new, "1"));
    let start: usize = start.parse().ok()?;
    let count: usize = count.parse().ok()?;
    (count > 0).then_some(start..start + count)
}

/// The lines that are in both lists.
fn both(first: &[Range<usize>], second: &[Range<usize>]) -> Vec<Range<usize>> {
    let overlaps = first.iter().flat_map(|one| {
        second
            .iter()
            .map(move |two| one.start.max(two.start)..one.end.min(two.end))
    });
    overlaps.filter(|overlap| !overlap.is_empty()).collect()
}

/// The other parent of a merge that is being committed.
const MERGE_PARENT: &str = "MERGE_HEAD";

/// The file mode git gives a submodule.
const SUBMODULE_MODE: &str = "160000";

/// How much of a diff line is read: enough for any hunk header.
const LINE_START: usize = 128;

/// Checks what every staged file adds. In a merge, only what differs from both parents: the
/// rest is history of one of them.
pub fn check_staged(git: &Git) -> Result<Checked, CliError> {
    let command = ["diff", "--cached"];
    let merging = ["rev-parse", "-q", "--verify", MERGE_PARENT];
    let mut files = if git.optional(&merging).is_some() {
        merged_changes(git, &command, &["HEAD", MERGE_PARENT], None)?
    } else {
        changes(git, &command, &[])?
    };
    let changed: HashSet<String> = files.iter().map(|file| file.path.clone()).collect();
    let mut checked = Checked::default();
    keep_additions(&mut files, &mut checked);
    if files.is_empty() {
        return Ok(checked);
    }
    let mut versions = Versions::new(git, &changed)?;
    checked.skipped.append(&mut versions.not_read);
    versions.check(files, &mut checked)?;
    Ok(checked)
}

/// Drops what adds nothing, as in a rename or a deletion: there is nothing new to find in it. An
/// env file is judged whole.
fn keep_additions(files: &mut Vec<Staged>, checked: &mut Checked) {
    let before = files.len();
    files.retain(|file| !file.added.is_empty() || is_blocked_env_path(&file.path));
    checked.files_checked += before - files.len();
}

/// Checks versions of files that git has.
struct Versions<'a> {
    top: &'a Path,
    searcher: Searcher,
    /// The env files that could not be read.
    not_read: Vec<String>,
    allowed: AllowList,
    blobs: Blobs,
}

impl<'a> Versions<'a> {
    fn new(git: &'a Git, changed: &HashSet<String>) -> Result<Self, CliError> {
        let (searcher, not_read) = searcher(git, changed);
        Ok(Self {
            top: git.dir(),
            searcher,
            not_read,
            allowed: AllowList::load(git.dir()),
            blobs: git.blobs()?,
        })
    }

    /// Looks at the added lines of each file, in the version that has them.
    fn check(&mut self, files: Vec<Staged>, checked: &mut Checked) -> Result<(), CliError> {
        for file in files {
            let env = is_blocked_env_path(&file.path);
            let bytes = self.blobs.read(&file.id, MAX_CHECKED_BYTES)?;
            let held = bytes.as_deref().map_or(Content::TooLarge, content);
            let text = match held {
                Content::Text(text) => text,
                Content::Binary if is_media(&file.path) => continue,
                // An env file that cannot be checked is not let through.
                Content::Binary | Content::TooLarge if env => {
                    let issue = unread_env_file(file.path);
                    checked.record(&self.allowed, Level::Block, issue);
                    continue;
                }
                Content::Binary | Content::TooLarge => {
                    checked.skipped.push(file.path);
                    continue;
                }
            };
            checked.files_checked += 1;
            let lines: Vec<&str> = text.lines().collect();
            let names = names_for(&file.path);
            // An env file is judged whole.
            let found = if env {
                self.searcher.find(&text, names)
            } else {
                find_added(&self.searcher, &lines, &file.added, names)
            };
            if env {
                let blocks = found.iter().any(|item| {
                    let level = judge(item, &file.path, written(&lines, item), &text);
                    level == Some(Level::Block)
                });
                if let Some((level, issue)) = env_file(&file.path, &text, blocks) {
                    checked.record(&self.allowed, level, issue);
                }
                continue;
            }
            for item in found {
                if !file.added.iter().any(|added| added.contains(&item.line)) {
                    continue;
                }
                let line = written(&lines, &item);
                if let Some(level) = judge(&item, &file.path, line, &text) {
                    let issue = secret_issue(&file.path, item, self.top);
                    checked.record(&self.allowed, level, issue);
                }
            }
        }
        Ok(())
    }
}

/// Searches the lines around what a version adds. The rest of the file can hold no new
/// finding, and it is most of what a commit would have searched.
fn find_added(
    searcher: &Searcher,
    lines: &[&str],
    added: &[Range<usize>],
    names: Names,
) -> Vec<Found> {
    let mut found = Vec::new();
    for window in windows(added, lines.len()) {
        let start = window.start;
        let mut here = searcher.find(&lines[window].join("\n"), names);
        for item in &mut here {
            item.line += start;
        }
        found.append(&mut here);
    }
    found
}

/// The added lines with [`CONTEXT`] lines on both sides, as ranges of indices that do not
/// overlap. `added` counts lines from 1, in order.
fn windows(added: &[Range<usize>], lines: usize) -> Vec<Range<usize>> {
    let mut windows: Vec<Range<usize>> = Vec::new();
    for range in added {
        let start = range.start.saturating_sub(1 + CONTEXT).min(lines);
        let end = (range.end + CONTEXT).saturating_sub(1).min(lines);
        match windows.last_mut() {
            Some(last) if start <= last.end => last.end = last.end.max(end),
            _ => windows.push(start..end),
        }
    }
    windows
}

/// Checks the message of a commit that is being made, in the file git hands the hook.
pub fn check_message(git: &Git, file: &Path) -> Result<Checked, CliError> {
    let bytes =
        fs::read(file).map_err(|error| CliError::io("could not read the commit message", error))?;
    let message = String::from_utf8_lossy(&bytes);
    let message: String = message
        .split_inclusive('\n')
        .take_while(|line| !line.contains(SCISSORS))
        .collect();
    let lines: Vec<&str> = message.lines().collect();
    let allowed = AllowList::load(git.dir());
    let mut checked = Checked {
        files_checked: 1,
        ..Checked::default()
    };
    let (searcher, _) = searcher(git, &HashSet::new());
    for found in searcher.find(&message, Names::Source) {
        let line = written(&lines, &found);
        if let Some(level) = judge(&found, MESSAGE, line, &message) {
            let issue = secret_issue(MESSAGE, found, git.dir());
            checked.record(&allowed, level, issue);
        }
    }
    Ok(checked)
}

/// One ref that a push updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// The commit that is sent, as git names it.
    pub local: String,
    /// What the remote has now; none when the ref is new there.
    pub remote: Option<String>,
}

/// Checks what each commit of a push adds, oldest first. A secret that a later commit removed is
/// sent all the same. `remote` is the remote as git names it: a name or an address.
pub fn check_pushed(
    git: &Git,
    updates: &[Update],
    remote: Option<&str>,
) -> Result<Checked, CliError> {
    let mut checked = Checked::default();
    if updates.is_empty() {
        return Ok(checked);
    }
    // An address has no branches to compare with, so what any remote has counts as sent.
    let named = remote.filter(|name| {
        let url = format!("remote.{name}.url");
        git.optional(&["config", "--get", &url]).is_some()
    });
    let known = named.map_or_else(
        || "--remotes".to_owned(),
        |name| format!("--remotes={name}"),
    );
    let mut args = vec!["rev-list", "--parents", "--topo-order", "--ignore-missing"];
    args.extend(updates.iter().map(|update| update.local.as_str()));
    args.push("--not");
    args.extend(updates.iter().filter_map(|update| update.remote.as_deref()));
    args.extend([known.as_str(), "--"]);
    let listed = git.text(&args)?;
    // Each line is a commit and its parents, the newest first.
    let commits: Vec<&str> = listed.lines().collect();
    checked.commits_not_checked = commits.len().saturating_sub(MAX_PUSHED);
    let mut found = Vec::new();
    let mut changed = HashSet::new();
    for line in commits.iter().take(MAX_PUSHED).rev() {
        let mut ids = line.split(' ');
        let Some(commit) = ids.next() else {
            continue;
        };
        let parents: Vec<&str> = ids.collect();
        let mut files = commit_changes(git, commit, &parents)?;
        changed.extend(files.iter().map(|file| file.path.clone()));
        let mut part = Checked::default();
        keep_additions(&mut files, &mut part);
        found.push((commit, files, part));
    }
    if found.is_empty() {
        return Ok(checked);
    }
    let mut versions = Versions::new(git, &changed)?;
    checked.skipped.append(&mut versions.not_read);
    for (commit, files, mut part) in found {
        versions.check(files, &mut part)?;
        checked.add_commit(commit, part);
    }
    Ok(checked)
}

/// What [`check_tree`] found in one file.
enum Looked {
    /// It has to be checked and cannot be.
    Unread,
    Read(Vec<(Level, Issue)>),
}

/// Checks every file git tracks or would add, in `below` or in the whole repository, several at a
/// time. `progress` gets the number of files that are done, which only goes up, and of all files.
pub fn check_tree(
    git: &Git,
    below: Option<&str>,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<Checked, CliError> {
    let spec = below.map(|path| format!(":(literal){path}"));
    let mut args = vec!["ls-files", "-z", "-c", "-o", "--exclude-standard", "--"];
    args.extend(spec.as_deref());
    let (listed, mut skipped) = git.listing(&args)?;
    let mut paths = nul_fields(&listed);
    // A file with a merge conflict is listed once per version.
    paths.dedup();
    let (searcher, not_read) = searcher(git, &HashSet::new());
    skipped.extend(not_read);
    let allowed = AllowList::load(git.dir());
    let mut checked = Checked {
        skipped,
        ..Checked::default()
    };
    let next = AtomicUsize::new(0);
    // Locked while it is told, so that no thread tells an older number after a newer one.
    let done = Mutex::new(0);
    let work = || {
        let mut looked = Vec::new();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(path) = paths.get(at) else {
                return looked;
            };
            looked.extend(look_at(git.dir(), path, &searcher).map(|found| (at, found)));
            let mut done = done.lock().unwrap_or_else(PoisonError::into_inner);
            *done += 1;
            progress(*done, paths.len());
        }
    };
    let workers = thread::available_parallelism().map_or(4, NonZeroUsize::get);
    let mut looked = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers.min(8)).map(|_| scope.spawn(work)).collect();
        let mut looked = Vec::new();
        for handle in handles {
            match handle.join() {
                Ok(found) => looked.extend(found),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        looked
    });
    // In the order of the list, whichever thread was first.
    looked.sort_by_key(|(at, _)| *at);
    for (at, found) in looked {
        match found {
            Looked::Unread if checked.skipped.contains(&paths[at]) => {}
            Looked::Unread => checked.skipped.push(paths[at].clone()),
            Looked::Read(issues) => {
                checked.files_checked += 1;
                for (level, issue) in issues {
                    checked.record(&allowed, level, issue);
                }
            }
        }
    }
    Ok(checked)
}

/// Checks one file of the repository at `top`. `None` when there is nothing to check in it.
fn look_at(top: &Path, path: &str, searcher: &Searcher) -> Option<Looked> {
    let full = top.join(path);
    // Links are not followed: what they point to is checked where it is.
    let meta = match fs::symlink_metadata(&full) {
        Ok(meta) => meta,
        // Still listed, but gone: a file that was deleted and not yet staged.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(_) => return Some(Looked::Unread),
    };
    if !meta.is_file() || is_team_path(path) {
        return None;
    }
    if meta.len() > MAX_CHECKED_BYTES {
        return Some(Looked::Unread);
    }
    let Ok(bytes) = fs::read(&full) else {
        return Some(Looked::Unread);
    };
    let text = match content(&bytes) {
        Content::Text(text) => text,
        Content::Binary if is_media(path) => return None,
        Content::Binary | Content::TooLarge => return Some(Looked::Unread),
    };
    let lines: Vec<&str> = text.lines().collect();
    let found = searcher.find(&text, names_for(path));
    let mut judged = found.into_iter().filter_map(|item| {
        let line = written(&lines, &item);
        Some((judge(&item, path, line, &text)?, item))
    });
    if is_blocked_env_path(path) {
        let blocks = judged.any(|(level, _)| level == Level::Block);
        let issue = env_file(path, &text, blocks).map(|(level, mut issue)| {
            issue.label.push_str(", not ignored by git");
            (level, issue)
        });
        return Some(Looked::Read(issue.into_iter().collect()));
    }
    let issues = judged.map(|(level, item)| (level, secret_issue(path, item, top)));
    Some(Looked::Read(issues.collect()))
}

/// Variables listed in templates or team files but set in no local env file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Missing {
    /// Files the names come from, for example `.env.example`.
    pub sources: Vec<String>,
    /// Local env files that were read.
    pub local: Vec<String>,
    /// Names missing locally, sorted.
    pub names: Vec<String>,
}

/// Compares the names in `.env.example`-style templates and `.envsift/*.env` team files at the
/// repository root with the local env files there.
pub fn missing_locally(root: &Path) -> Missing {
    let mut expected = BTreeSet::new();
    let mut present = BTreeSet::new();
    let mut missing = Missing::default();
    for name in sorted_names(root) {
        if !is_env_file_name(&name) {
            continue;
        }
        let keys = keys_of(&root.join(&name));
        if environment_of(&name) == "example" {
            expected.extend(keys);
            missing.sources.push(name);
        } else {
            present.extend(keys);
            missing.local.push(name);
        }
    }
    let team = root.join(".envsift");
    for name in sorted_names(&team) {
        if Path::new(&name).extension().is_some_and(|ext| ext == "env") {
            expected.extend(keys_of(&team.join(&name)));
            missing.sources.push(format!(".envsift/{name}"));
        }
    }
    missing.names = expected.difference(&present).cloned().collect();
    missing
}

fn sorted_names(directory: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn keys_of(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let entries = parse(&text).entries;
    entries.into_iter().map(|entry| entry.key).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(path: &str, text: &str) -> Vec<Level> {
        let searcher = Searcher::new(KnownValues::default());
        let lines: Vec<&str> = text.lines().collect();
        let found = searcher.find(text, names_for(path));
        found
            .iter()
            .filter_map(|item| judge(item, path, lines[item.line - 1], text))
            .collect()
    }

    /// Made up, and nothing a provider rule knows.
    fn random() -> String {
        ["q7Rk2mXw", "9PzL4vNs", "T6hYb3Jd"].concat()
    }

    #[test]
    fn counts_the_files_that_are_done() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::new(dir.path());
        git.bytes(&["init", "-q"]).unwrap();
        for at in 0..200 {
            // The first ones take longer than those after them.
            let text = "nothing to see\n".repeat(if at < 8 { 20_000 } else { 1 });
            fs::write(dir.path().join(format!("{at:03}.txt")), text).unwrap();
        }
        let told = Mutex::new(Vec::new());
        let progress = |done: usize, total: usize| told.lock().unwrap().push((done, total));
        let checked = check_tree(&git, None, &progress).unwrap();
        assert_eq!(checked.files_checked, 200);
        let expected: Vec<(usize, usize)> = (1..=200).map(|done| (done, 200)).collect();
        assert_eq!(told.into_inner().unwrap(), expected);
    }

    #[test]
    fn blocks_real_env_files_only() {
        for path in [".env", ".env.local", "apps/web/.env.production"] {
            assert!(is_blocked_env_path(path), "{path}");
        }
        let allowed = [
            ".env.example",
            ".env.sample",
            ".env.template",
            ".envsift/production.env",
            "apps/api/.envsift/development.env",
            "src/env.ts",
            ".envrc",
        ];
        for path in allowed {
            assert!(!is_blocked_env_path(path), "{path}");
        }
    }

    #[test]
    fn blocks_clear_secrets_and_warns_about_unsure_ones() {
        let live = format!("sk_{}_{}", "live", "4eC39HqLyjWDarjtT1zdp7dc");
        let test_key = format!("sk_{}_{}", "test", "4eC39HqLyjWDarjtT1zdp7dc");
        let secret = random();
        let url = format!("postgres://app:{secret}@db.acme.io/app");
        let google = format!("AIza{}", "Sy7a9".repeat(7));
        let block = [Level::Block];
        let warn = [Level::Warn];
        let text = format!("const a = \"{test_key}\";\nconst b = \"{live}\";\n");
        assert_eq!(levels("src/pay.ts", &text), block);
        assert_eq!(levels("test/pay.ts", &text), warn);
        assert_eq!(levels("src/Key.stories.tsx", &text), warn);
        assert_eq!(levels("README.md", &text), block);
        // Found by its name only: never more than a warning.
        let text = format!("API_SECRET={secret}\n");
        assert_eq!(levels("deploy/prod.yaml", &text), warn);
        assert_eq!(levels("test/prod.yaml", &text), warn);
        assert_eq!(
            levels("docker-compose.yml", "password: SuperPassword1\n"),
            warn
        );
        assert_eq!(levels("src/db.ts", &format!("connect(\"{url}\")")), block);
        let local = "DATABASE_URL=postgres://postgres:postgres@localhost:5432/app\n";
        assert_eq!(levels("docker-compose.yml", local), Vec::<Level>::new());
        let text = format!("const key = \"{google}\";\n");
        assert_eq!(levels("src/maps.ts", &text), block);
        let firebase = format!("{text}const authDomain = \"a.firebaseapp.com\";\n");
        assert_eq!(levels("src/firebase.ts", &firebase), warn);
        assert_eq!(
            levels("yarn.lock", "  auth-token: ^5.1.0-canary.1\n").len(),
            0
        );
    }

    #[test]
    fn leaves_locks_translations_and_vendored_code_alone() {
        let hash = random();
        let lock = format!("    reset_password_subject: {hash}\n");
        assert_eq!(levels("i18n.lock", &lock), Vec::<Level>::new());
        let words = "\"client_secret\": \"Klientgeheimnis-Wert\"\n";
        let translation = "apps/web/locales/de/common.json";
        assert_eq!(levels(translation, words), Vec::<Level>::new());
        let vendored = format!("apiKey:\"{hash}\"");
        assert_eq!(levels(".yarn/releases/yarn.cjs", &vendored).len(), 0);
        let minified = format!("{}apiKey:\"{hash}\"", "a();".repeat(300));
        assert_eq!(levels("public/app.js", &minified).len(), 0);
        let bearer = format!("Authorization: Bearer {hash}\n");
        assert_eq!(levels("docs/api.md", &bearer), [Level::Warn]);
        let mock = "access_token: \"mock-token-123\"\n";
        assert_eq!(levels("src/a.test.ts", mock).len(), 0);
    }

    #[test]
    fn judges_env_files_by_what_they_hold() {
        let level = |text: &str| env_file(".env", text, false).map(|(level, _)| level);
        let secret = format!("API_SECRET={}\n", random());
        assert_eq!(level(&secret), Some(Level::Block));
        assert_eq!(level("PORT=3000\nDB_HOST=db\n"), Some(Level::Warn));
        let marked = format!("API_SECRET={} # envsift:allow\n", random());
        assert_eq!(level(&marked), Some(Level::Warn));
        let dotenvx = "DOTENV_PUBLIC_KEY_PRODUCTION=03a1b2c3\nAPI_SECRET=encrypted:BDqDBJiC\n";
        assert_eq!(level(dotenvx), None);
        let blocked = env_file(".env", "PORT=1\n", true).map(|(level, _)| level);
        assert_eq!(blocked, Some(Level::Block));
    }

    #[test]
    fn reads_utf16_and_names_what_it_cannot_read() {
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend("KEY=value\n".encode_utf16().flat_map(u16::to_le_bytes));
        assert!(matches!(content(&bytes), Content::Text(text) if text == "KEY=value\n"));
        assert!(matches!(content(&[1, 0, 2]), Content::Binary));
        let large = vec![b'a'; 11 * 1024 * 1024];
        assert!(matches!(content(&large), Content::TooLarge));
        assert!(is_media("a/logo.PNG") && !is_media("a/yarn.lock"));
    }

    #[test]
    fn reads_the_files_and_added_lines_of_a_diff() {
        let entry = |status: &str| format!(":100644 100644 0a1 {status}b2 {status}\0");
        let long = "x".repeat(2 * LINE_START);
        let diff = [
            entry("M") + "x\0",
            entry("T") + "link\0",
            entry("R100") + "old\0new\0",
            "\0diff --git a/x b/x\n@@ -1 +1,2 @@ fn\n+a\n+b\n".to_owned(),
            format!("@@ -9,2 +10,0 @@\n@@ -20 +21 @@ {long}\n+{long}\n"),
            "diff --git a/link b/link\n@@ -1 +0,0 @@\n-x\n".to_owned(),
            "diff --git a/link b/link\n@@ -0,0 +1 @@\n+y".to_owned(),
            "\ndiff --git a/old b/new\nrename from old\nrename to new\n".to_owned(),
        ]
        .concat();
        let files = read_diff(&mut diff.as_bytes()).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["x", "link", "new"]);
        assert_eq!(files[0].id, "Mb2");
        assert_eq!(files[0].added, vec![1..3, 21..22]);
        assert_eq!(files[1].added.len(), 1);
        assert_eq!(files[1].added[0], 1..2);
        assert_eq!(files[2].added.len(), 0);
        // A file that became a submodule has a commit, not content.
        let diff = [
            ":100644 160000 a1 b2 T\0x\0\0".to_owned(),
            "diff --git a/x b/x\n@@ -1 +0,0 @@\n-x\n".to_owned(),
            "diff --git a/x b/x\n@@ -0,0 +1 @@\n+Subproject commit b2\n".to_owned(),
        ]
        .concat();
        assert_eq!(read_diff(&mut diff.as_bytes()).unwrap().len(), 0);
        // A patch that is missing is an error, not a file that adds nothing.
        let cut = entry("M") + "x\0\0";
        assert!(read_diff(&mut cut.as_bytes()).is_err());
    }

    #[test]
    fn searches_around_the_added_lines() {
        let close = [10..11, 100..101, 500..501];
        assert_eq!(windows(&close, 520), [0..160, 439..520]);
        let key = format!("sk_{}_{}", "live", "4eC39HqLyjWDarjtT1zdp7dc");
        let secret = format!("const key = \"{key}\";");
        let mut lines = vec!["const a = 1;"; 1000];
        lines[9] = &secret;
        lines[699] = &secret;
        let searcher = Searcher::new(KnownValues::default());
        let added = 700..701;
        let added = std::slice::from_ref(&added);
        let found = find_added(&searcher, &lines, added, Names::Source);
        let at: Vec<usize> = found.iter().map(|item| item.line).collect();
        assert_eq!(at, [700]);
    }

    #[test]
    fn keeps_the_lines_new_to_both_parents() {
        let first = [1..5, 9..12];
        assert_eq!(both(&first, &[4..10, 20..21]), vec![4..5, 9..10]);
        assert_eq!(both(&first, &[]).len(), 0);
    }

    #[test]
    fn knows_test_paths() {
        for path in [
            "test/a.ts",
            "apps/x/__tests__/a.ts",
            "src/a.test.ts",
            "a_test.go",
            "src/a.servertest.ts",
            "src/guardrails/tests.rs",
            "api/conftest.py",
        ] {
            assert!(is_test_path(path), "{path}");
        }
        for path in ["src/latest/a.ts", "contest.ts", "src/testimonials.tsx"] {
            assert!(!is_test_path(path), "{path}");
        }
    }

    #[test]
    fn lists_names_missing_locally() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".env.example"), "A=\nB=\nC=\n").unwrap();
        fs::write(root.join(".env"), "A=1\n").unwrap();
        fs::write(root.join(".env.local"), "B=2\n").unwrap();
        fs::create_dir(root.join(".envsift")).unwrap();
        let team = "# envsift:v1 env=development\nD=enc:v1:abc\n";
        fs::write(root.join(".envsift").join("development.env"), team).unwrap();
        let missing = missing_locally(root);
        assert_eq!(missing.names, vec!["C", "D"]);
        let sources = vec![".env.example", ".envsift/development.env"];
        assert_eq!(missing.sources, sources);
        assert_eq!(missing.local, vec![".env", ".env.local"]);
    }
}
