//! Checks run by the installed git hooks and by `envsift guard scan`.
//!
//! `pre-commit` reads the staged version of each file (`git show :path`), so what is checked is
//! exactly what would be committed, and reports only lines the commit adds. Values of the local
//! env files are looked for in any form. `post-merge` and `post-checkout` compare variable names
//! in templates and team files with the local env files.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{self, environment_of, is_env_file_name};
use envsift_core::parser::parse;
use serde::Serialize;

use super::detect::{
    self, DATABASE_RULE, Found, GOOGLE_KEY_RULE, JWT_RULE, Jwt, Names, PRIVATE_KEY_RULE,
};
use super::exposed::masked;
use super::git::{Git, nul_fields};
use super::known::{KnownValues, Searcher};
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

/// Lock files are full of names and versions that look like credentials.
const LOCK_FILES: &[&str] = &[
    "Cargo.lock",
    "Gemfile.lock",
    "Pipfile.lock",
    "bun.lock",
    "composer.lock",
    "go.sum",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "poetry.lock",
    "uv.lock",
    "yarn.lock",
];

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
}

impl Checked {
    fn record(&mut self, level: Level, issue: Issue) {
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

fn is_team_path(path: &str) -> bool {
    path.starts_with(".envsift/") || path.contains("/.envsift/")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn env_file_issue(path: &str, label: &str) -> Issue {
    Issue {
        path: path.to_owned(),
        line: None,
        label: label.to_owned(),
        masked: None,
        used_in: None,
    }
}

/// The work tree, and the main one when this is a linked worktree: env files often live only
/// there.
fn worktrees(git: &Git) -> Vec<PathBuf> {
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
        )
    });
    test_folder
        || [".test.", ".spec.", "_test.", "_spec."]
            .iter()
            .any(|mark| name.contains(mark))
        || name.starts_with("test_")
}

/// Whether a finding blocks the commit, is worth a warning or is neither.
fn judge(found: &Found, path: &str, text: &str) -> Option<Level> {
    let detection = &found.detection;
    if detect::is_harmless(&found.value) {
        return None;
    }
    let template = environment_of(file_name(path)) == "example";
    if found.env.is_some() {
        // A documented default may sit in a template; anything generated may not.
        let default = template && !detection.live && !detect::looks_random(&found.value);
        return Some(if default { Level::Warn } else { Level::Block });
    }
    if detection.test || (detection.rule_id.is_none() && LOCK_FILES.contains(&file_name(path))) {
        return None;
    }
    let tests = is_test_path(path);
    let block_if = |sure: bool| {
        Some(if sure && !tests {
            Level::Block
        } else {
            Level::Warn
        })
    };
    match detection.rule_id.as_deref() {
        Some(PRIVATE_KEY_RULE) => block_if(true),
        Some(JWT_RULE) => match detect::jwt_state(&found.value) {
            Jwt::Usable => block_if(true),
            Jwt::Expired | Jwt::Example => None,
        },
        Some(DATABASE_RULE) => {
            let Some(login) = detect::url_login(&found.value) else {
                return block_if(false);
            };
            let weak = detect::is_weak_password(login.user, login.password);
            if weak && detect::is_local_host(login.host) {
                None
            } else {
                block_if(!weak && !detect::is_local_host(login.host))
            }
        }
        // Firebase and Maps keys ship to browsers.
        Some(GOOGLE_KEY_RULE) => block_if(!detect::mentions_public_google_key(text)),
        _ if detection.live => Some(Level::Block),
        Some(_) => Some(Level::Warn),
        None => block_if(!template && detect::looks_random(&found.value)),
    }
}

fn secret_issue(path: &str, found: Found, top: &Path) -> Issue {
    let used_in = found.env.as_ref().map(|used| {
        let file = used.file.strip_prefix(top).unwrap_or(&used.file);
        format!("{} in {}", used.name, file.display())
    });
    Issue {
        path: path.to_owned(),
        line: Some(found.line),
        masked: Some(masked(&found.detection, &found.value)),
        label: found.detection.label,
        used_in,
    }
}

/// The content of a file that is text and not too large.
fn as_text(bytes: &[u8]) -> Option<Cow<'_, str>> {
    let probe = &bytes[..bytes.len().min(BINARY_PROBE)];
    let small = u64::try_from(bytes.len()).is_ok_and(|length| length <= MAX_CHECKED_BYTES);
    (small && !probe.contains(&0)).then(|| String::from_utf8_lossy(bytes))
}

/// A staged file, and the path it was renamed from.
struct Staged {
    path: String,
    from: Option<String>,
}

fn staged_files(git: &Git) -> Result<Vec<Staged>, CliError> {
    let args = [
        "diff",
        "--cached",
        "--name-status",
        "-z",
        "-M",
        "--diff-filter=ACMR",
        "--ignore-submodules=all",
    ];
    let mut fields = nul_fields(&git.bytes(&args)?).into_iter();
    let mut files = Vec::new();
    while let Some(status) = fields.next() {
        let from = status.starts_with(['R', 'C']).then(|| fields.next());
        let Some(path) = fields.next() else {
            break;
        };
        files.push(Staged {
            path,
            from: from.flatten(),
        });
    }
    Ok(files)
}

/// The numbers of the lines the commit adds to a file.
fn added_lines(git: &Git, file: &Staged) -> Result<Vec<Range<usize>>, CliError> {
    let literal = |path: &str| format!(":(literal){path}");
    let from = file.from.as_deref().map(literal);
    let path = literal(&file.path);
    let mut args = vec![
        "diff",
        "--cached",
        "-M",
        "-U0",
        "--text",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--",
    ];
    args.extend(from.as_deref());
    args.push(&path);
    let diff = git.bytes(&args)?;
    Ok(added_ranges(&String::from_utf8_lossy(&diff)))
}

/// The new-file line ranges of the hunks of a `-U0` diff: `@@ -a,b +c,d @@`.
fn added_ranges(diff: &str) -> Vec<Range<usize>> {
    diff.lines()
        .filter_map(|line| {
            let (_, new) = line.strip_prefix("@@ -")?.split_once(" +")?;
            let new = new.split(' ').next()?;
            let (start, count) = new.split_once(',').unwrap_or((new, "1"));
            let start: usize = start.parse().ok()?;
            let count: usize = count.parse().ok()?;
            (count > 0).then_some(start..start + count)
        })
        .collect()
}

/// Checks what every staged file adds.
pub fn check_staged(git: &Git) -> Result<Checked, CliError> {
    let files = staged_files(git)?;
    let mut checked = Checked::default();
    if files.is_empty() {
        return Ok(checked);
    }
    let changed: HashSet<String> = files.iter().map(|file| file.path.clone()).collect();
    let searcher = searcher(git, &changed);
    for file in files {
        checked.files_checked += 1;
        if is_blocked_env_path(&file.path) {
            let issue = env_file_issue(&file.path, "env file with real values");
            checked.blocked.push(issue);
            continue;
        }
        let bytes = git.bytes(&["show", &format!(":{}", file.path)])?;
        let Some(text) = as_text(&bytes) else {
            continue;
        };
        let found = searcher.find(&text, names_for(&file.path));
        if found.is_empty() {
            continue;
        }
        let added = added_lines(git, &file)?;
        for item in found {
            if !added.iter().any(|range| range.contains(&item.line)) {
                continue;
            }
            if let Some(level) = judge(&item, &file.path, &text) {
                checked.record(level, secret_issue(&file.path, item, git.dir()));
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
    let mut paths = nul_fields(&git.bytes(&args)?);
    // A file with a merge conflict is listed once per version.
    paths.dedup();
    let searcher = searcher(git, &HashSet::new());
    let mut checked = Checked::default();
    for path in paths {
        let full = git.dir().join(&path);
        // Links are not followed: what they point to is checked where it is.
        let plain = fs::symlink_metadata(&full)
            .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_CHECKED_BYTES);
        if !plain || is_team_path(&path) {
            continue;
        }
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        checked.files_checked += 1;
        let Some(text) = as_text(&bytes) else {
            continue;
        };
        let found = searcher.find(&text, names_for(&path));
        let judged = found
            .into_iter()
            .filter_map(|item| Some((judge(&item, &path, &text)?, item)));
        if is_blocked_env_path(&path) {
            // One line for the file says more than one for each of its values.
            if judged.count() > 0 {
                let issue = env_file_issue(&path, "env file with secrets, not ignored by git");
                checked.blocked.push(issue);
            } else {
                let issue = env_file_issue(&path, "env file, not ignored by git");
                checked.warnings.push(issue);
            }
            continue;
        }
        for (level, item) in judged {
            checked.record(level, secret_issue(&path, item, git.dir()));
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
        let found = searcher.find(text, names_for(path));
        found
            .iter()
            .filter_map(|item| judge(item, path, text))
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
        assert_eq!(levels("test/pay.ts", &text), block);
        let text = format!("API_SECRET={secret}\n");
        assert_eq!(levels("deploy/prod.yaml", &text), block);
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
    fn reads_added_lines_from_hunk_headers() {
        let diff =
            "diff --git a/x b/x\n@@ -1 +1,2 @@ fn\n+a\n+b\n@@ -9,2 +10,0 @@\n@@ -20 +21 @@\n";
        assert_eq!(added_ranges(diff), vec![1..3, 21..22]);
    }

    #[test]
    fn knows_test_paths() {
        for path in [
            "test/a.ts",
            "apps/x/__tests__/a.ts",
            "src/a.test.ts",
            "a_test.go",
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
