//! Readers for every place `envsift exposed` looks: tool config in the home directory, shell
//! history, SSH keys, `.env` files and git remotes under the roots, and service account keys in
//! `~/Downloads`. Unreadable files are skipped silently; the scan never writes anything.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{environment_of, is_env_file_name};
use envsift_core::parser::parse;
use envsift_core::rules::{Severity, rules};
use envsift_core::scanner::SKIP_DIRS;
use envsift_crypto::encoding::b64_decode;
use serde_json::Value;

use super::detect::{self, Detection, PRIVATE_KEY_RULE};
use super::exposed::{Hit, Location, Source, display_path};
use super::sshkey::{KeyState, key_state};

/// Files larger than this are not read.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// SSH key files are small; anything larger is not a key.
const MAX_KEY_BYTES: u64 = 64 * 1024;

/// Stop walking a root after this many directory entries.
const MAX_ENTRIES: usize = 500_000;

/// Folders never searched below a root, on top of the scanner's list.
const EXTRA_SKIP_DIRS: &[&str] = &[
    ".cache", ".Trash", "Library", ".npm", ".cargo", ".envsift",
];

/// Tool config files with tokens, relative to the home directory.
const CONFIG_FILES: &[(&str, Source)] = &[
    (".aws/credentials", Source::ConfigFile),
    (".npmrc", Source::ConfigFile),
    (".yarnrc.yml", Source::ConfigFile),
    (".config/gh/hosts.yml", Source::ConfigFile),
    (".kube/config", Source::KubeConfig),
];

/// Shell history files, relative to the home directory.
const HISTORY_FILES: &[&str] = &[
    ".bash_history",
    ".zsh_history",
    ".zhistory",
    ".local/share/fish/fish_history",
];

/// Collects hits from every source.
#[derive(Debug)]
pub struct Collector {
    home: PathBuf,
    hits: Vec<Hit>,
    files: usize,
    entries: usize,
    seen: HashSet<PathBuf>,
}

impl Collector {
    /// A collector for a home directory.
    pub fn new(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            hits: Vec::new(),
            files: 0,
            entries: 0,
            seen: HashSet::new(),
        }
    }

    /// Number of files read.
    pub fn files(&self) -> usize {
        self.files
    }

    /// The hits found so far.
    pub fn into_hits(self) -> Vec<Hit> {
        self.hits
    }

    /// Everything in the home directory except the roots.
    pub fn home_files(&mut self, history: bool) {
        for (relative, source) in CONFIG_FILES {
            let path = self.home.join(relative);
            self.text_file(&path, *source);
        }
        if history {
            for relative in HISTORY_FILES {
                let path = self.home.join(relative);
                self.text_file(&path, Source::ShellHistory);
            }
        }
        self.netrc();
        self.git_credentials();
        self.docker_config();
        self.ssh_keys();
        self.downloads();
    }

    /// `.env` files and git remotes under `root`, up to `max_depth` folders deep.
    pub fn root(&mut self, root: &Path, max_depth: usize) {
        self.walk(root, 0, max_depth);
    }

    fn walk(&mut self, directory: &Path, depth: usize, max_depth: usize) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                return;
            }
            // `file_type` does not follow symlinks, so linked folders are not walked twice.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            if kind.is_dir() {
                if name == ".git" {
                    self.git_config(&path.join("config"));
                } else if depth < max_depth && !skipped_dir(&name) {
                    self.walk(&path, depth + 1, max_depth);
                }
            } else if kind.is_file() && is_secret_env_file(&name) {
                self.env_file(&path);
            }
        }
    }

    fn first_visit(&mut self, path: &Path) -> bool {
        let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.seen.insert(key)
    }

    fn read(&mut self, path: &Path, limit: u64) -> Option<String> {
        let metadata = fs::metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() > limit || !self.first_visit(path) {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        self.files += 1;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn location(&self, source: Source, path: &Path, line: Option<usize>) -> Location {
        Location {
            source,
            path: display_path(path, &self.home),
            line,
        }
    }

    fn push(&mut self, detection: Detection, value: String, location: Location) {
        self.hits.push(Hit {
            detection,
            value,
            location,
        });
    }

    fn text_file(&mut self, path: &Path, source: Source) {
        let Some(text) = self.read(path, MAX_FILE_BYTES) else {
            return;
        };
        for found in detect::scan_text(&text, true) {
            let location = self.location(source, path, Some(found.line));
            self.push(found.detection, found.value, location);
        }
    }

    fn env_file(&mut self, path: &Path) {
        let Some(text) = self.read(path, MAX_FILE_BYTES) else {
            return;
        };
        let rules = rules();
        for entry in parse(&text).entries {
            if entry.value.contains(detect::ALLOW_MARKER) {
                continue;
            }
            let hit = rules
                .find_named(&entry.key, &entry.value)
                .into_iter()
                .find(|found| found.rule.is_secret());
            let Some(hit) = hit else {
                continue;
            };
            let value = if hit.rule.id == PRIVATE_KEY_RULE {
                entry.value.as_str().to_owned()
            } else {
                entry.value[hit.start..hit.end].to_owned()
            };
            let location = self.location(Source::EnvFile, path, Some(entry.line));
            self.push(Detection::from_rule(hit.rule), value, location);
        }
    }

    fn git_config(&mut self, path: &Path) {
        let Some(text) = self.read(path, MAX_FILE_BYTES) else {
            return;
        };
        for (index, line) in text.lines().enumerate() {
            let Some((key, value)) = detect::split_assignment(line) else {
                continue;
            };
            if !key.eq_ignore_ascii_case("url") && !key.eq_ignore_ascii_case("pushurl") {
                continue;
            }
            if let Some((detection, secret)) = url_secret(value) {
                let location = self.location(Source::GitRemote, path, Some(index + 1));
                self.push(detection, secret, location);
            }
        }
    }

    fn git_credentials(&mut self) {
        let path = self.home.join(".git-credentials");
        let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
            return;
        };
        for (index, line) in text.lines().enumerate() {
            if let Some((detection, secret)) = url_secret(line.trim()) {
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
                let label = format!("Password for {machine}");
                if let Some(detection) = detect::classify_value(&password, &label) {
                    let location = self.location(Source::Netrc, &path, None);
                    self.push(detection, password, location);
                }
            }
        }
    }

    fn docker_config(&mut self) {
        let path = self.home.join(".docker").join("config.json");
        let Some(text) = self.read(&path, MAX_FILE_BYTES) else {
            return;
        };
        for (registry, secret) in docker_secrets(&text) {
            let label = format!("Registry login for {registry}");
            if let Some(detection) = detect::classify_value(&secret, &label) {
                let location = self.location(Source::DockerConfig, &path, None);
                self.push(detection, secret, location);
            }
        }
    }

    fn ssh_keys(&mut self) {
        let directory = self.home.join(".ssh");
        let Ok(entries) = fs::read_dir(&directory) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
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
                let detection = unencrypted_key();
                let location = self.location(Source::SshKey, &path, None);
                self.push(detection, text.trim().to_owned(), location);
            }
        }
    }

    fn downloads(&mut self) {
        let directory = self.home.join("Downloads");
        let Ok(entries) = fs::read_dir(&directory) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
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

fn unencrypted_key() -> Detection {
    Detection {
        rule_id: Some(PRIVATE_KEY_RULE.to_owned()),
        label: "SSH private key without a passphrase".to_owned(),
        provider: None,
        severity: Severity::High,
        live: false,
        revoke_url: None,
    }
}

/// The secret in a URL's user info (`https://user:token@host/...`).
///
/// A password is reported when a rule matches or it looks like a credential. A user name alone
/// (`https://ghp_...@github.com`) is reported only when a provider rule matches it.
pub fn url_secret(url: &str) -> Option<(Detection, String)> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (user_info, host) = authority.rsplit_once('@')?;
    let label = format!("Credential in a URL for {host}");
    match user_info.split_once(':') {
        Some((_, password)) if !password.is_empty() => {
            let detection = detect::classify_value(password, &label)?;
            Some((detection, password.to_owned()))
        }
        _ => {
            let user = user_info.split(':').next().unwrap_or(user_info);
            let found = rules()
                .find(user)
                .into_iter()
                .find(|hit| hit.rule.is_secret())?;
            Some((Detection::from_rule(found.rule), user.to_owned()))
        }
    }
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

/// `(registry, secret)` pairs from `~/.docker/config.json`: the password in each `auth` field
/// (base64 of `user:password`) and identity tokens.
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
        if let Some(token) = entry.get("identitytoken").and_then(Value::as_str) {
            secrets.push((registry.clone(), token.to_owned()));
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
        let (detection, secret) = url_secret(&url).unwrap();
        assert_eq!(secret, token);
        assert_eq!(detection.provider.as_deref(), Some("GitHub"));
        let url = format!("https://me:{}@git.example.com/x", "s3cret-passw0rd");
        let password = url_secret(&url).unwrap();
        assert_eq!(password.1, "s3cret-passw0rd");
        assert!(url_secret("https://me@github.com/acme/app.git").is_none());
        assert!(url_secret("git@github.com:acme/app.git").is_none());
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
    fn reads_service_account_keys() {
        let material = ["fake", "key", "material"].join("-");
        let text = format!(r#"{{"type": "service_account", "private_key": "{material}"}}"#);
        let (detection, secret) = service_account(&text).unwrap();
        assert_eq!(secret, material);
        assert_eq!(detection.provider.as_deref(), Some("Google Cloud"));
        assert!(service_account(r#"{"type": "authorized_user"}"#).is_none());
    }

    #[test]
    fn skips_public_ssh_files() {
        assert!(skipped_ssh_file("id_ed25519.pub"));
        assert!(skipped_ssh_file("known_hosts.old"));
        assert!(skipped_ssh_file("config"));
        assert!(!skipped_ssh_file("id_ed25519"));
    }
}
