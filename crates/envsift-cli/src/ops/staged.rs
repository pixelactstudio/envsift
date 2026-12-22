//! Checks run by the installed git hooks and by `envsift guard scan`.
//!
//! `pre-commit` reads the staged version of each file from the index, so what is checked is
//! exactly what would be committed, and reports only lines the commit adds. It runs `git` a few
//! times, not once per file. Values of the local env files are looked for in any form.
//! `post-merge` and `post-checkout` compare variable names in templates and team files with the
//! local env files.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead};
use std::ops::Range;
use std::path::{Path, PathBuf};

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
use super::git::{Git, nul_fields};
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

/// The rule of a finding by name, and of a whole env file, in `.guard-allow`.
const NAMED_RULE: &str = "credential";
const ENV_FILE_RULE: &str = "env-file";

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
/// `unchanged` templates is a documented default.
fn searcher(git: &Git, changed: &HashSet<String>) -> Searcher {
    let mut env_files = Vec::new();
    let mut templates = Vec::new();
    for root in worktrees(git) {
        for file in envfiles::discover(&root).unwrap_or_default() {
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
    Searcher::new(KnownValues::load(&env_files, &templates))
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
    }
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

/// The files that differ from `parent`, or from HEAD, and the lines each adds: one `git diff`
/// for all of them.
fn staged_changes(git: &Git, parent: Option<&str>) -> Result<Vec<Staged>, CliError> {
    let mut args = vec!["diff", "--cached"];
    args.extend(parent);
    args.extend([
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
    ]);
    git.stream(&args, |mut diff| read_diff(&mut diff))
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
    let mut files = staged_changes(git, None)?;
    let mut checked = Checked::default();
    if git
        .optional(&["rev-parse", "-q", "--verify", MERGE_PARENT])
        .is_some()
    {
        let theirs: HashMap<String, Vec<Range<usize>>> = staged_changes(git, Some(MERGE_PARENT))?
            .into_iter()
            .map(|file| (file.path, file.added))
            .collect();
        files.retain_mut(|file| {
            let Some(ranges) = theirs.get(&file.path) else {
                return false;
            };
            file.added = both(&file.added, ranges);
            true
        });
    }
    let changed: HashSet<String> = files.iter().map(|file| file.path.clone()).collect();
    // Nothing added, as in a rename or a deletion, so nothing new to find. An env file is
    // judged whole.
    let staged = files.len();
    files.retain(|file| !file.added.is_empty() || is_blocked_env_path(&file.path));
    checked.files_checked = staged - files.len();
    if files.is_empty() {
        return Ok(checked);
    }
    let searcher = searcher(git, &changed);
    let allowed = AllowList::load(git.dir());
    let mut blobs = git.blobs()?;
    for file in files {
        let env = is_blocked_env_path(&file.path);
        let bytes = blobs.read(&file.id, MAX_CHECKED_BYTES)?;
        let held = bytes.as_deref().map_or(Content::TooLarge, content);
        let text = match held {
            Content::Text(text) => text,
            Content::Binary if is_media(&file.path) => continue,
            // An env file that cannot be checked is not let through.
            Content::Binary | Content::TooLarge if env => {
                let issue = unread_env_file(file.path);
                checked.record(&allowed, Level::Block, issue);
                continue;
            }
            Content::Binary | Content::TooLarge => {
                checked.skipped.push(file.path);
                continue;
            }
        };
        checked.files_checked += 1;
        let lines: Vec<&str> = text.lines().collect();
        let line_of = |found: &Found| {
            let line = lines.get(found.line.saturating_sub(1));
            line.copied().unwrap_or_default()
        };
        let found = searcher.find(&text, names_for(&file.path));
        if env {
            let blocks = found
                .iter()
                .any(|item| judge(item, &file.path, line_of(item), &text) == Some(Level::Block));
            if let Some((level, issue)) = env_file(&file.path, &text, blocks) {
                checked.record(&allowed, level, issue);
            }
            continue;
        }
        for item in found {
            if !file.added.iter().any(|added| added.contains(&item.line)) {
                continue;
            }
            if let Some(level) = judge(&item, &file.path, line_of(&item), &text) {
                let issue = secret_issue(&file.path, item, git.dir());
                checked.record(&allowed, level, issue);
            }
        }
    }
    Ok(checked)
}

/// Checks every file git tracks or would add, in `below` or in the whole repository.
pub fn check_tree(git: &Git, below: Option<&str>) -> Result<Checked, CliError> {
    let spec = below.map(|path| format!(":(literal){path}"));
    let mut args = vec!["ls-files", "-z", "-c", "-o", "--exclude-standard", "--"];
    args.extend(spec.as_deref());
    let (listed, unopened) = git.listing(&args)?;
    let mut paths = nul_fields(&listed);
    // A file with a merge conflict is listed once per version.
    paths.dedup();
    let searcher = searcher(git, &HashSet::new());
    let allowed = AllowList::load(git.dir());
    let mut checked = Checked {
        skipped: unopened,
        ..Checked::default()
    };
    for path in paths {
        let full = git.dir().join(&path);
        // Links are not followed: what they point to is checked where it is.
        let meta = match fs::symlink_metadata(&full) {
            Ok(meta) => meta,
            // Still listed, but gone: a file that was deleted and not yet staged.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                checked.skipped.push(path);
                continue;
            }
        };
        if !meta.is_file() || is_team_path(&path) {
            continue;
        }
        if meta.len() > MAX_CHECKED_BYTES {
            checked.skipped.push(path);
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            checked.skipped.push(path);
            continue;
        };
        let text = match content(&bytes) {
            Content::Text(text) => text,
            Content::Binary if is_media(&path) => continue,
            Content::Binary | Content::TooLarge => {
                checked.skipped.push(path);
                continue;
            }
        };
        checked.files_checked += 1;
        let lines: Vec<&str> = text.lines().collect();
        let found = searcher.find(&text, names_for(&path));
        let mut judged = found.into_iter().filter_map(|item| {
            let line = lines.get(item.line.saturating_sub(1));
            let line = line.copied().unwrap_or_default();
            Some((judge(&item, &path, line, &text)?, item))
        });
        if is_blocked_env_path(&path) {
            let blocks = judged.any(|(level, _)| level == Level::Block);
            if let Some((level, mut issue)) = env_file(&path, &text, blocks) {
                issue.label.push_str(", not ignored by git");
                checked.record(&allowed, level, issue);
            }
            continue;
        }
        for (level, item) in judged {
            let issue = secret_issue(&path, item, git.dir());
            checked.record(&allowed, level, issue);
        }
    }
    Ok(checked)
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
