//! Readers for the places `envsift exposed` looks besides AI tools: shell profiles and history,
//! tool config and credential stores in the home directory, SSH keys, `.env` files and git
//! remotes under the roots, and downloads. Unreadable files are skipped silently; the scan never
//! writes anything.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{environment_of, is_env_file_name};
use envsift_core::parser::parse;
use envsift_core::rules::rules;
use envsift_core::scanner::SKIP_DIRS;
use envsift_crypto::encoding::b64_decode;
use serde_json::Value;

use super::detect::{
    self, ALLOW_MARKER, DATABASE_RULE, Detection, JWT_RULE, Jwt, Names, PRIVATE_KEY_RULE,
};
use super::exposed::{Hit, LeftOut, Location, Source, display_path};
use super::sshkey::{KeyState, key_state};

/// Files larger than this are not read.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Histories and Terraform state grow large.
const MAX_LARGE_BYTES: u64 = 32 * 1024 * 1024;

/// SSH key files are small; anything larger is not a key.
const MAX_KEY_BYTES: u64 = 64 * 1024;

/// Stop walking a root after this many directory entries.
const MAX_ENTRIES: usize = 500_000;

/// Folders never searched below a root, on top of the scanner's list.
const EXTRA_SKIP_DIRS: &[&str] = &[".cache", ".Trash", "Library", ".npm", ".cargo", ".envsift"];

/// Tool config files that hold tokens, relative to the home directory. The paths of every
/// platform are listed, so that a copied home reads the same everywhere.
const CONFIG_FILES: &[&str] = &[
    ".aws/credentials",
    ".npmrc",
    ".yarnrc.yml",
    ".config/gh/hosts.yml",
    "AppData/Roaming/GitHub CLI/hosts.yml",
    ".pypirc",
    ".pip/pip.conf",
    ".config/pip/pip.conf",
    "pip/pip.ini",
    "AppData/Roaming/pip/pip.ini",
    "Library/Application Support/pip/pip.conf",
    ".terraformrc",
    "terraform.rc",
    "AppData/Roaming/terraform.rc",
    ".terraform.d/credentials.tfrc.json",
    ".azure/service_principal_entries.json",
    ".azure/accessTokens.json",
    ".config/stripe/config.toml",
    ".local/share/com.vercel.cli/auth.json",
    ".config/com.vercel.cli/auth.json",
    "Library/Application Support/com.vercel.cli/auth.json",
    "AppData/Roaming/com.vercel.cli/Data/auth.json",
    ".vercel/auth.json",
    ".wrangler/config/default.toml",
    ".config/.wrangler/config/default.toml",
    "Library/Preferences/.wrangler/config/default.toml",
    "AppData/Roaming/xdg.config/.wrangler/config/default.toml",
    ".fly/config.yml",
    ".supabase/access-token",
    ".cargo/credentials.toml",
    ".cargo/credentials",
    ".cache/huggingface/token",
    ".cache/huggingface/stored_tokens",
    ".composer/auth.json",
    ".config/composer/auth.json",
    "AppData/Roaming/Composer/auth.json",
    ".gem/credentials",
];

/// Shell startup files, relative to the home directory.
const PROFILE_FILES: &[&str] = &[
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_aliases",
    ".profile",
    ".kshrc",
    ".config/fish/config.fish",
    ".config/fish/fish_variables",
    ".config/powershell/profile.ps1",
    ".config/powershell/Microsoft.PowerShell_profile.ps1",
    "Documents/PowerShell/profile.ps1",
    "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
    "Documents/WindowsPowerShell/profile.ps1",
    "Documents/WindowsPowerShell/Microsoft.PowerShell_profile.ps1",
];

/// Folders of further startup files.
const PROFILE_FOLDERS: &[&str] = &[".config/fish/conf.d", ".oh-my-zsh/custom"];

/// Shell and database client history files, relative to the home directory.
const HISTORY_FILES: &[&str] = &[
    ".bash_history",
    ".zsh_history",
    ".zhistory",
    ".local/share/fish/fish_history",
    ".local/share/powershell/PSReadLine/ConsoleHost_history.txt",
    "AppData/Roaming/Microsoft/Windows/PowerShell/PSReadLine/ConsoleHost_history.txt",
    ".psql_history",
    ".mysql_history",
    ".sqlite_history",
    ".rediscli_history",
    ".python_history",
    ".node_repl_history",
    ".irb_history",
];

/// Google Cloud application default credentials.
const GCLOUD_FILES: &[&str] = &[
    ".config/gcloud/application_default_credentials.json",
    "AppData/Roaming/gcloud/application_default_credentials.json",
];

/// Entries of a folder that show an AI tool may keep project files there.
const PROJECT_MARKS: &[&str] = &[
    ".git",
    ".mcp.json",
    ".claude",
    ".codex",
    ".cursor",
    ".vscode",
    ".gemini",
    ".continue",
    ".zed",
    ".roo",
    ".devin",
    "opencode.json",
    "opencode.jsonc",
];

/// What walking the folders saw, besides secrets.
#[derive(Debug, Default)]
pub struct Survey {
    /// Env files that may hold real values.
    pub env_files: BTreeSet<PathBuf>,
    /// Templates, whose values are documented defaults.
    pub templates: BTreeSet<PathBuf>,
    /// Folders the AI tools may keep project files in.
    pub projects: BTreeSet<PathBuf>,
}

/// Collects hits from every source.
#[derive(Debug)]
pub struct Collector {
    home: PathBuf,
    /// Report what is found; otherwise only survey the env files.
    report: bool,
    hits: Vec<Hit>,
    survey: Survey,
    /// Linked git worktrees of the repositories seen.
    worktrees: Vec<PathBuf>,
    files: usize,
    entries: usize,
    seen: HashSet<PathBuf>,
    left_out: LeftOut,
}

impl Collector {
    /// A collector for a home directory. With `report` off it only surveys.
    pub fn new(home: &Path, report: bool) -> Self {
        Self {
            home: home.to_path_buf(),
            report,
            hits: Vec::new(),
            survey: Survey::default(),
            worktrees: Vec::new(),
            files: 0,
            entries: 0,
            seen: HashSet::new(),
            left_out: LeftOut::default(),
        }
    }

    /// Number of files read.
    pub fn files(&self) -> usize {
        self.files
    }

    /// The hits found and what the walk saw.
    pub fn into_parts(self) -> (Vec<Hit>, Survey, LeftOut) {
        (self.hits, self.survey, self.left_out)
    }

    /// Everything in the home directory except the roots.
    pub fn home_files(&mut self, history: bool) {
        for relative in CONFIG_FILES {
            let path = self.home.join(relative);
            self.text_file(&path, Source::ConfigFile, MAX_FILE_BYTES);
        }
        if history {
            for relative in HISTORY_FILES {
                let path = self.home.join(relative);
                self.text_file(&path, Source::ShellHistory, MAX_LARGE_BYTES);
            }
        }
        self.profiles();
        self.netrc();
        self.git_credentials();
        self.pgpass();
        self.my_cnf();
        self.docker_config();
        self.kube_config();
        self.gcloud();
        self.ssh_keys();
        self.home_env_files();
        self.downloads();
    }

    /// `.env` files and git remotes under `root`, up to `max_depth` folders deep.
    pub fn root(&mut self, root: &Path, max_depth: usize) {
        self.walk(root, 0, max_depth);
    }

    /// Linked worktrees of the repositories seen that lie outside `roots`.
    pub fn worktrees(&mut self, roots: &[PathBuf], max_depth: usize) {
        for folder in std::mem::take(&mut self.worktrees) {
            let folder = fs::canonicalize(&folder).unwrap_or(folder);
            if !roots.iter().any(|root| folder.starts_with(root)) {
                self.walk(&folder, 0, max_depth);
            }
        }
    }

    /// Notes the env files directly in `folder`, without reporting anything in it.
    pub fn survey_folder(&mut self, folder: &Path) {
        let report = std::mem::replace(&mut self.report, false);
        self.walk(folder, 0, 0);
        self.report = report;
    }

    fn walk(&mut self, directory: &Path, depth: usize, max_depth: usize) {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) => {
                self.left_out.failed(directory, &error);
                return;
            }
        };
        for entry in entries.flatten() {
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                self.left_out.cut_short();
                return;
            }
            // `file_type` does not follow symlinks, so linked folders are not walked twice.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            if PROJECT_MARKS.contains(&name.as_ref()) || name.starts_with(".aider") {
                self.survey.projects.insert(directory.to_path_buf());
            }
            if kind.is_dir() {
                if name == ".git" {
                    self.repository(&path);
                } else if depth < max_depth && !skipped_dir(&name) {
                    self.walk(&path, depth + 1, max_depth);
                }
            } else if kind.is_file() {
                self.project_file(&path, &name);
            } else if kind.is_symlink() && path.is_file() {
                // A link is no copy: the file it leads to is the place.
                self.project_file(&canonical(&path), &name);
            }
        }
    }

    fn project_file(&mut self, path: &Path, name: &str) {
        if is_secret_env_file(name) {
            self.survey.env_files.insert(canonical(path));
            self.env_file(path);
        } else if name == ".envrc" {
            self.survey.env_files.insert(canonical(path));
            self.text_file(path, Source::EnvFile, MAX_FILE_BYTES);
        } else if is_env_file_name(name) {
            self.survey.templates.insert(canonical(path));
        } else if name == ".npmrc" {
            self.text_file(path, Source::ConfigFile, MAX_FILE_BYTES);
        } else if is_terraform_file(name) {
            self.text_file(path, Source::Terraform, MAX_LARGE_BYTES);
        }
    }

    fn repository(&mut self, git: &Path) {
        self.git_config(&git.join("config"));
        let Ok(entries) = fs::read_dir(git.join("worktrees")) else {
            return;
        };
        for entry in entries.flatten() {
            let folder = entry.path();
            let Ok(link) = fs::read_to_string(folder.join("gitdir")) else {
                continue;
            };
            // The link names the worktree's `.git` file, absolute or relative to this folder.
            if let Some(worktree) = folder.join(link.trim()).parent() {
                self.worktrees.push(worktree.to_path_buf());
            }
        }
    }

    fn first_visit(&mut self, path: &Path) -> bool {
        self.seen.insert(canonical(path))
    }

    fn read(&mut self, path: &Path, limit: u64) -> Option<String> {
        if !self.report {
            return None;
        }
        let metadata = fs::metadata(path)
            .map_err(|error| self.left_out.failed(path, &error))
            .ok()?;
        if !metadata.is_file() {
            return None;
        }
        if metadata.len() > limit {
            self.left_out.too_large(path);
            return None;
        }
        if !self.first_visit(path) {
            return None;
        }
        let bytes = fs::read(path)
            .map_err(|error| self.left_out.failed(path, &error))
            .ok()?;
        self.files += 1;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn location(&self, source: Source, path: &Path, line: Option<usize>) -> Location {
        Location {
            source,
            path: display_path(path, &self.home),
            line,
            seen: None,
        }
    }

    fn push(&mut self, detection: Detection, value: String, location: Location) {
        if worth_reporting(&detection, &value) {
            self.hits.push(Hit {
                detection,
                value,
                location,
            });
        }
    }

    fn text(&mut self, path: &Path, source: Source, text: &str, names: Names) {
        for found in detect::scan_text(text, names) {
            let location = self.location(source, path, Some(found.line));
            self.push(found.detection, found.value, location);
        }
    }

    fn text_file(&mut self, path: &Path, source: Source, limit: u64) {
        if let Some(text) = self.read(path, limit) {
            self.text(path, source, &text, Names::Settings);
        }
    }

    /// Something a credential store holds, whatever it looks like.
    fn stored(&mut self, value: &str, label: &str, location: Location) {
        if let Some(detection) = detect::classify_stored(value, label) {
            self.push(detection, value.to_owned(), location);
        }
    }

    fn env_file(&mut self, path: &Path) {
        let Some(text) = self.read(path, MAX_FILE_BYTES) else {
            return;
        };
        let rules = rules();
        let lines: Vec<&str> = text.lines().collect();
        for entry in parse(&text).entries {
            let line = lines.get(entry.line.saturating_sub(1));
            if line.is_some_and(|line| line.contains(ALLOW_MARKER)) {
                continue;
            }
            let secret = entry.readings().find_map(|value| {
                let hit = rules
                    .find_named(&entry.key, value)
                    .into_iter()
                    .find(|found| detect::is_real(found.rule, &value[found.start..found.end]))?;
                let detection = Detection::from_rule(hit.rule);
                let secret = if detection.is_private_key() {
                    value
                } else {
                    &value[hit.start..hit.end]
                };
                Some((detection, secret.to_owned()))
            });
            if let Some((detection, value)) = secret {
                let location = self.location(Source::EnvFile, path, Some(entry.line));
                self.push(detection, value, location);
            }
        }
    }

    fn profiles(&mut self) {
        let mut paths: Vec<PathBuf> = PROFILE_FILES
            .iter()
            .map(|relative| self.home.join(relative))
            .collect();
        for folder in PROFILE_FOLDERS {
            paths.extend(files_in(&self.home.join(folder), &mut self.left_out));
        }
        for path in paths {
            let Some(mut text) = self.read(&path, MAX_FILE_BYTES) else {
                continue;
            };
            let name = path.file_name().map(|name| name.to_string_lossy());
            if name.is_some_and(|name| name.ends_with(".fish") || name == "fish_variables") {
                text = fish_text(&text);
            }
            self.text(&path, Source::ShellProfile, &text, Names::Settings);
        }
    }

    fn git_config(&mut self, path: &Path) {
        // Only quoted values count by name: `signingkey = 1A2B3C4D` is not a secret.
        if let Some(text) = self.read(path, MAX_FILE_BYTES) {
            self.text(path, Source::GitRemote, &text, Names::Source);
        }
    }

    fn git_credentials(&mut self) {
        let path = self.home.join(".git-credentials");
        let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
            return;
        };
        for (index, line) in text.lines().enumerate() {
            if let Some((detection, secret)) = stored_login(line.trim()) {
                let location = self.location(Source::GitCredentials, &path, Some(index + 1));
                self.push(detection, secret, location);
            }
        }
    }

    fn netrc(&mut self) {
        for name in [".netrc", "_netrc"] {
            let path = self.home.join(name);
            let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
                continue;
            };
            for (machine, password) in netrc_passwords(&text) {
                let location = self.location(Source::Netrc, &path, None);
                self.stored(&password, &format!("Password for {machine}"), location);
            }
        }
    }

    fn pgpass(&mut self) {
        for relative in [".pgpass", "AppData/Roaming/postgresql/pgpass.conf"] {
            let path = self.home.join(relative);
            let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
                continue;
            };
            for (line, host, password) in pgpass_passwords(&text) {
                let location = self.location(Source::DatabaseLogin, &path, Some(line));
                self.stored(
                    &password,
                    &format!("PostgreSQL password for {host}"),
                    location,
                );
            }
        }
    }

    fn my_cnf(&mut self) {
        let path = self.home.join(".my.cnf");
        let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
            return;
        };
        for (index, line) in text.lines().enumerate() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "password" {
                let value = value.trim().trim_matches(['"', '\'']);
                let location = self.location(Source::DatabaseLogin, &path, Some(index + 1));
                self.stored(value, "MySQL password", location);
            }
        }
    }

    fn docker_config(&mut self) {
        let path = self.home.join(".docker").join("config.json");
        let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
            return;
        };
        for (registry, secret) in docker_secrets(&text) {
            let location = self.location(Source::DockerConfig, &path, None);
            self.stored(&secret, &format!("Registry login for {registry}"), location);
        }
    }

    fn kube_config(&mut self) {
        let path = self.home.join(".kube").join("config");
        let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
            return;
        };
        for found in detect::scan_text(&text, Names::Settings) {
            // The encoded key is read below.
            if found.variable.as_deref() != Some("client-key-data") {
                let location = self.location(Source::KubeConfig, &path, Some(found.line));
                self.push(found.detection, found.value, location);
            }
        }
        for (index, line) in text.lines().enumerate() {
            let data = line.trim().strip_prefix("client-key-data:");
            let bytes = data.and_then(|data| b64_decode(data.trim()).ok());
            let Some(pem) = bytes.and_then(|bytes| String::from_utf8(bytes).ok()) else {
                continue;
            };
            if key_state(&pem) == Some(KeyState::Unencrypted) {
                let location = self.location(Source::KubeConfig, &path, Some(index + 1));
                let detection = private_key("Kubernetes client key");
                self.push(detection, pem.trim().to_owned(), location);
            }
        }
    }

    fn gcloud(&mut self) {
        for relative in GCLOUD_FILES {
            let path = self.home.join(relative);
            let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
                continue;
            };
            let location = self.location(Source::ConfigFile, &path, None);
            if let Some((detection, secret)) = service_account(&text) {
                self.push(detection, secret, location);
            } else if let Some(token) = refresh_token(&text) {
                // `client_secret` next to it is the public one of the gcloud tool.
                self.stored(&token, "Google Cloud login (refresh token)", location);
            }
        }
    }

    fn ssh_keys(&mut self) {
        for path in files_in(&self.home.join(".ssh"), &mut self.left_out) {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            if name.as_deref().is_none_or(skipped_ssh_file) {
                continue;
            }
            let Some(text) = self.read(&path, MAX_KEY_BYTES) else {
                continue;
            };
            if key_state(&text) == Some(KeyState::Unencrypted) {
                let detection = private_key("SSH private key without a passphrase");
                let location = self.location(Source::SshKey, &path, None);
                self.push(detection, text.trim().to_owned(), location);
            }
        }
    }

    /// `~/.env` and its relatives, which no root holds.
    fn home_env_files(&mut self) {
        for path in files_in(&self.home, &mut self.left_out) {
            let name = path.file_name().map(|name| name.to_string_lossy());
            if name.is_some_and(|name| is_secret_env_file(&name)) {
                self.survey.env_files.insert(canonical(&path));
                self.env_file(&path);
            }
        }
    }

    fn downloads(&mut self) {
        for path in files_in(&self.home.join("Downloads"), &mut self.left_out) {
            let name = path.file_name().map(|name| name.to_string_lossy());
            if name.is_some_and(|name| is_secret_env_file(&name)) {
                self.survey.env_files.insert(canonical(&path));
                self.env_file(&path);
                continue;
            }
            let is_json = path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
            if !is_json {
                continue;
            }
            let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
                continue;
            };
            if let Some((detection, secret)) = service_account(&text) {
                let location = self.location(Source::ServiceAccount, &path, None);
                self.push(detection, secret, location);
                continue;
            }
            for (variable, value) in postman_values(&text) {
                let name = detect::normalize_name(&variable);
                let detection = detect::classify_entry(&name, &value).or_else(|| {
                    let label = format!("Postman variable {variable}");
                    let secret = detect::is_secret_variable(&name);
                    secret
                        .then(|| detect::classify_value(&value, &label))
                        .flatten()
                });
                if let Some(detection) = detection {
                    let location = self.location(Source::Download, &path, None);
                    self.push(detection, value, location);
                }
            }
        }
    }
}

/// Files in `~/.ssh` that never hold a private key.
const SSH_NON_KEYS: &[&str] = &["config", "known_hosts", "authorized_keys"];

/// Whether a file name is an env file that may hold real values (not a template).
pub fn is_secret_env_file(name: &str) -> bool {
    is_env_file_name(name) && environment_of(name) != "example"
}

fn is_terraform_file(name: &str) -> bool {
    let mut parts = name.rsplit('.');
    match parts.next() {
        Some("tfvars" | "tfstate") => true,
        Some("backup") => parts.next() == Some("tfstate"),
        Some("json") => parts.next() == Some("tfvars"),
        _ => false,
    }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The files directly in `folder`, sorted.
fn files_in(folder: &Path, left_out: &mut LeftOut) -> Vec<PathBuf> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) => {
            left_out.failed(folder, &error);
            return Vec::new();
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    paths
}

fn skipped_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name) || EXTRA_SKIP_DIRS.contains(&name)
}

fn skipped_ssh_file(name: &str) -> bool {
    let known = SSH_NON_KEYS.iter().any(|prefix| name.starts_with(prefix));
    let public = Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pub"));
    public || known || name.starts_with('.')
}

/// Expired and sample tokens, and the default login of a local database, are not worth a report.
pub fn worth_reporting(detection: &Detection, value: &str) -> bool {
    match detection.rule_id.as_deref() {
        Some(JWT_RULE) => detect::jwt_state(value) == Jwt::Usable,
        Some(DATABASE_RULE) => detect::url_login(value).is_none_or(|login| {
            let local = detect::is_local_host(login.host);
            !(local && detect::is_weak_password(login.user, login.password))
        }),
        _ => true,
    }
}

fn private_key(label: &str) -> Detection {
    Detection {
        rule_id: Some(PRIVATE_KEY_RULE.to_owned()),
        ..Detection::credential(label)
    }
}

/// The secret of a stored git login, however weak it looks.
fn stored_login(url: &str) -> Option<(Detection, String)> {
    detect::url_secret(url).or_else(|| {
        let login = detect::url_login(url)?;
        let label = format!("Credential in a URL for {}", login.host);
        let detection = detect::classify_stored(login.password, &label)?;
        Some((detection, login.password.to_owned()))
    })
}

/// A fish file in the form the assignment reader knows, line for line: `set -gx NAME value`
/// becomes `NAME=value`, and the `\x2d` escapes of `fish_variables` are resolved.
fn fish_text(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let setting = line.trim().strip_prefix("set ").and_then(|rest| {
                let mut words = rest.split_whitespace();
                let name = words.find(|word| !word.starts_with('-'))?;
                Some(format!("{name}={}", words.next()?))
            });
            unescape_hex(setting.as_deref().unwrap_or(line))
        })
        .collect();
    lines.join("\n")
}

fn unescape_hex(line: &str) -> String {
    let mut parts = line.split("\\x");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let byte = part
            .get(..2)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = byte.filter(u8::is_ascii) {
            text.push(char::from(byte));
            text.push_str(&part[2..]);
        } else {
            text.push_str("\\x");
            text.push_str(part);
        }
    }
    text
}

/// `(machine, password)` pairs from `.netrc` text.
pub fn netrc_passwords(text: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut machine = "default".to_owned();
    let mut words = text.split_whitespace();
    while let Some(word) = words.next() {
        match word {
            "machine" => {
                if let Some(name) = words.next() {
                    name.clone_into(&mut machine);
                }
            }
            "password" => {
                if let Some(password) = words.next() {
                    pairs.push((machine.clone(), password.to_owned()));
                }
            }
            _ => {}
        }
    }
    pairs
}

/// `(line, host, password)` of `.pgpass` lines: `host:port:database:user:password`, with `\:`
/// escapes. Default passwords of local databases are left out.
pub fn pgpass_passwords(text: &str) -> Vec<(usize, String, String)> {
    let mut passwords = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let mut fields = vec![String::new()];
        let mut escaped = false;
        for character in line.trim_end().chars() {
            match character {
                '\\' if !escaped => escaped = true,
                ':' if !escaped && fields.len() < 5 => fields.push(String::new()),
                _ => {
                    escaped = false;
                    if let Some(field) = fields.last_mut() {
                        field.push(character);
                    }
                }
            }
        }
        let [host, _, _, user, password] = fields.as_slice() else {
            continue;
        };
        let default = detect::is_local_host(host) && detect::is_weak_password(user, password);
        if !default {
            passwords.push((index + 1, host.clone(), password.clone()));
        }
    }
    passwords
}

/// `(registry, secret)` pairs from `~/.docker/config.json`: the password in each `auth` field
/// (base64 of `user:password`), plain passwords and tokens.
pub fn docker_secrets(text: &str) -> Vec<(String, String)> {
    let Ok(config) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(auths) = config.get("auths").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut secrets = Vec::new();
    for (registry, entry) in auths {
        let auth = entry.get("auth").and_then(Value::as_str);
        let decoded = auth.and_then(|auth| b64_decode(auth).ok());
        let decoded = decoded.and_then(|bytes| String::from_utf8(bytes).ok());
        if let Some((_, password)) = decoded.as_deref().and_then(|text| text.split_once(':')) {
            secrets.push((registry.clone(), password.to_owned()));
        }
        for field in ["password", "identitytoken", "registrytoken"] {
            if let Some(secret) = entry.get(field).and_then(Value::as_str) {
                secrets.push((registry.clone(), secret.to_owned()));
            }
        }
    }
    secrets
}

/// A Google service account key file: the private key, labelled from the secret rules.
pub fn service_account(text: &str) -> Option<(Detection, String)> {
    let key = serde_json::from_str::<Value>(text).ok()?;
    if key.get("type").and_then(Value::as_str) != Some("service_account") {
        return None;
    }
    let private_key = key.get("private_key").and_then(Value::as_str)?;
    let detection = match rules().rule("google-service-account") {
        Some(rule) => Detection::from_rule(rule),
        None => Detection::credential("Google service account key"),
    };
    Some((detection, private_key.to_owned()))
}

fn refresh_token(text: &str) -> Option<String> {
    let credentials = serde_json::from_str::<Value>(text).ok()?;
    let token = credentials.get("refresh_token")?.as_str()?;
    Some(token.to_owned())
}

/// `(variable, value)` pairs of a Postman environment or globals export.
pub fn postman_values(text: &str) -> Vec<(String, String)> {
    let Ok(export) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    if export.get("_postman_variable_scope").is_none() {
        return Vec::new();
    }
    let values = export.get("values").and_then(Value::as_array);
    values
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let key = entry.get("key")?.as_str()?;
            let value = entry.get("value")?.as_str()?;
            Some((key.to_owned(), value.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github_token() -> String {
        format!("ghp_{}", "abcdefghijklmnopqrstuvwxyz0123456789")
    }

    #[test]
    fn reads_secrets_from_urls() {
        let token = github_token();
        let url = format!("https://{token}@github.com/acme/app.git");
        let (detection, secret) = detect::url_secret(&url).unwrap();
        assert_eq!(secret, token);
        assert_eq!(detection.provider.as_deref(), Some("GitHub"));
        let url = format!("https://me:{}@git.example.com/x", "s3cret-passw0rd");
        let password = detect::url_secret(&url).unwrap();
        assert_eq!(password.1, "s3cret-passw0rd");
        assert!(detect::url_secret("https://me@github.com/acme/app.git").is_none());
        assert!(detect::url_secret("git@github.com:acme/app.git").is_none());
        // A stored login counts however short it is.
        let stored = stored_login("https://me:pw12@git.example.com").unwrap();
        assert_eq!(stored.1, "pw12");
    }

    #[test]
    fn reads_netrc_passwords() {
        let text = "machine a.example\n login me\n password pw-one\nmachine b password two";
        let pairs = netrc_passwords(text);
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0], ("a.example".to_owned(), "pw-one".to_owned()));
        assert_eq!(pairs[1].0, "b");
    }

    #[test]
    fn reads_docker_logins() {
        let auth = envsift_crypto::encoding::b64_encode_no_pad(b"me:registry-pass-1");
        let text = format!(r#"{{"auths":{{"ghcr.io":{{"auth":"{auth}"}},"x.io":{{}}}}}}"#);
        let secrets = docker_secrets(&text);
        let expected = vec![("ghcr.io".to_owned(), "registry-pass-1".to_owned())];
        assert_eq!(secrets, expected);
        assert_eq!(docker_secrets("not json"), Vec::<(String, String)>::new());
    }

    #[test]
    fn reads_pgpass_lines() {
        let text =
            "# h:p:d:u:pw\ndb.acme.io:5432:app:me:a\\:b\\\\c\nlocalhost:5432:*:postgres:postgres\n";
        let passwords = pgpass_passwords(text);
        let expected = vec![(2, "db.acme.io".to_owned(), "a:b\\c".to_owned())];
        assert_eq!(passwords, expected);
    }

    #[test]
    fn reads_fish_settings() {
        let text = "set -gx API_NAME Acme\nSETUVAR --export KEY_A:a\\x2db\nset -e X";
        let plain = fish_text(text);
        let lines: Vec<&str> = plain.lines().collect();
        assert_eq!(
            lines,
            ["API_NAME=Acme", "SETUVAR --export KEY_A:a-b", "set -e X"]
        );
    }

    #[test]
    fn reads_postman_environments() {
        let text = r#"{"_postman_variable_scope":"environment",
            "values":[{"key":"api_token","value":"v"},{"key":"n","value":3}]}"#;
        let values = postman_values(text);
        assert_eq!(values, vec![("api_token".to_owned(), "v".to_owned())]);
        assert_eq!(postman_values(r#"{"values":[]}"#).len(), 0);
    }

    #[test]
    fn reads_service_account_keys() {
        let material = ["fake", "key", "material"].join("-");
        let text = format!(r#"{{"type": "service_account", "private_key": "{material}"}}"#);
        let (detection, secret) = service_account(&text).unwrap();
        assert_eq!(secret, material);
        assert_eq!(detection.provider.as_deref(), Some("Google Cloud"));
        assert!(service_account(r#"{"type": "authorized_user"}"#).is_none());
    }

    #[test]
    fn knows_terraform_files() {
        assert!(is_terraform_file("prod.tfvars"));
        assert!(is_terraform_file("prod.tfvars.json"));
        assert!(is_terraform_file("terraform.tfstate.backup"));
        assert!(!is_terraform_file("main.tf"));
        assert!(!is_terraform_file("db.backup"));
    }

    #[test]
    fn skips_public_ssh_files() {
        assert!(skipped_ssh_file("id_ed25519.pub"));
        assert!(skipped_ssh_file("known_hosts.old"));
        assert!(skipped_ssh_file("config"));
        assert!(!skipped_ssh_file("id_ed25519"));
    }
}
