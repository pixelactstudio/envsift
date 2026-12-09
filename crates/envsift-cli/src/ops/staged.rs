//! Checks run by the installed git hooks.
//!
//! `pre-commit` reads the staged version of each file (`git show :path`), so what is checked is
//! exactly what would be committed. `post-merge` and `post-checkout` compare variable names in
//! templates and team files with the local env files.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use super::detect::scan_text;
use super::exposed::masked;
use super::git::{Git, nul_fields};
use super::sources::is_secret_env_file;
use crate::error::CliError;
use envsift_core::envfiles::{environment_of, is_env_file_name};
use envsift_core::parser::parse;

/// Staged files larger than this are not checked for secrets.
const MAX_STAGED_BYTES: usize = 2 * 1024 * 1024;

/// Bytes checked for NUL to tell binary files apart.
const BINARY_PROBE: usize = 8000;

/// Why a staged file blocks the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The file is an env file with real values.
    EnvFile,
    /// A line holds a live secret.
    Secret {
        /// 1-based line.
        line: usize,
        /// What was found.
        label: String,
        /// Masked value.
        masked: String,
    },
}

/// A staged file that blocks the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// Path relative to the repository root, with `/` separators.
    pub path: String,
    /// Why.
    pub problem: Problem,
}

/// Whether a staged path is an env file that must not be committed. Templates
/// (`.env.example`, `.env.sample`, `.env.template`) and encrypted team files in `.envsift/`
/// are fine.
pub fn is_blocked_env_path(path: &str) -> bool {
    let in_team_dir = path.starts_with(".envsift/") || path.contains("/.envsift/");
    let name = path.rsplit('/').next().unwrap_or(path);
    !in_team_dir && is_secret_env_file(name)
}

/// Live secrets in a staged file's text.
pub fn secrets_in(path: &str, text: &str) -> Vec<Blocked> {
    scan_text(text, false)
        .into_iter()
        .filter(|found| found.detection.live)
        .map(|found| Blocked {
            path: path.to_owned(),
            problem: Problem::Secret {
                line: found.line,
                masked: masked(&found.detection, &found.value),
                label: found.detection.label,
            },
        })
        .collect()
}

/// Checks every staged file.
pub fn check_staged(git: &Git) -> Result<Vec<Blocked>, CliError> {
    let args = [
        "diff",
        "--cached",
        "--name-only",
        "-z",
        "--diff-filter=ACMR",
    ];
    let paths = nul_fields(&git.bytes(&args)?);
    let mut blocked = Vec::new();
    for path in paths {
        if is_blocked_env_path(&path) {
            blocked.push(Blocked {
                path,
                problem: Problem::EnvFile,
            });
            continue;
        }
        let spec = format!(":{path}");
        let bytes = git.bytes(&["show", &spec])?;
        let probe = &bytes[..bytes.len().min(BINARY_PROBE)];
        if bytes.len() > MAX_STAGED_BYTES || probe.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        blocked.extend(secrets_in(&path, &text));
    }
    Ok(blocked)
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
    fn finds_live_secrets_but_not_test_keys() {
        let live = format!("sk_{}_{}", "live", "4eC39HqLyjWDarjtT1zdp7dc");
        let test_key = format!("sk_{}_{}", "test", "4eC39HqLyjWDarjtT1zdp7dc");
        let text = format!("const a = \"{test_key}\";\nconst b = \"{live}\";\n");
        let blocked = secrets_in("src/pay.ts", &text);
        assert_eq!(blocked.len(), 1);
        let Problem::Secret { line, masked, .. } = &blocked[0].problem else {
            panic!("expected a secret");
        };
        assert_eq!(*line, 2);
        assert!(!masked.contains(&live));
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
