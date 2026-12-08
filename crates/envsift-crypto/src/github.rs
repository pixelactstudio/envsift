//! GitHub public key lookup.
//!
//! SSH keys come from `GET /users/<user>/keys`. age recipients (from `envsift init`) come from
//! a public gist file named `envsift.pub`. Requests are unauthenticated unless `GITHUB_TOKEN` or
//! `GH_TOKEN` is set, which raises the rate limit. `ENVSIFT_GITHUB_API` points the lookups at
//! another API base URL (GitHub Enterprise, or a mock server in tests).

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::keys::{PublicKey, parse_keys};

/// Base URL of the GitHub REST API.
pub const API_BASE: &str = "https://api.github.com";
/// Environment variable that overrides [`API_BASE`].
pub const API_BASE_ENV: &str = "ENVSIFT_GITHUB_API";
/// Environment variables that hold a GitHub token, in order of preference.
pub const TOKEN_ENVS: [&str; 2] = ["GITHUB_TOKEN", "GH_TOKEN"];
/// Name of the gist file that holds a user's envsift age recipients.
pub const GIST_FILE: &str = "envsift.pub";
/// Host that serves raw gist files.
pub const GIST_RAW_PREFIX: &str = "https://gist.githubusercontent.com/";

const TIMEOUT: Duration = Duration::from_secs(15);
const USER_AGENT: &str = concat!("envsift-cli/", env!("CARGO_PKG_VERSION"));

/// Where public keys come from. [`GitHub`] in production; tests can provide their own.
pub trait KeySource {
    /// SSH public key lines of `user`.
    fn ssh_keys(&self, user: &str) -> Result<Vec<String>>;
    /// age recipient lines of `user` (from the `envsift.pub` gist file).
    fn age_keys(&self, user: &str) -> Result<Vec<String>>;
}

/// Checks that `user` looks like a GitHub username (letters, digits and single hyphens).
pub fn validate_username(user: &str) -> Result<()> {
    let valid = !user.is_empty()
        && user.len() <= 39
        && !user.starts_with('-')
        && !user.ends_with('-')
        && !user.contains("--")
        && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidUsername(user.to_owned()))
    }
}

/// URL that lists a user's public SSH keys.
pub fn keys_url(base: &str, user: &str) -> String {
    format!("{}/users/{user}/keys", base.trim_end_matches('/'))
}

/// URL that lists a user's public gists.
pub fn gists_url(base: &str, user: &str) -> String {
    format!("{}/users/{user}/gists", base.trim_end_matches('/'))
}

/// GitHub REST client for key lookups.
pub struct GitHub {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl fmt::Debug for GitHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHub")
            .field("base", &self.base)
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .finish_non_exhaustive()
    }
}

impl GitHub {
    /// A client for `base` (without trailing slash), optionally with a token.
    pub fn new(base: impl Into<String>, token: Option<String>) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            token: token.filter(|token| !token.trim().is_empty()),
            agent,
        }
    }

    /// A client configured from `ENVSIFT_GITHUB_API`, `GITHUB_TOKEN` and `GH_TOKEN`.
    pub fn from_env<F>(lookup: &F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let base = lookup(API_BASE_ENV)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| API_BASE.to_owned());
        let token = TOKEN_ENVS
            .iter()
            .find_map(|name| lookup(name).filter(|value| !value.trim().is_empty()));
        Self::new(base, token)
    }

    /// The API base URL.
    pub fn base(&self) -> &str {
        &self.base
    }

    fn get(&self, url: &str, with_token: bool) -> Result<(u16, String)> {
        let mut request = self
            .agent
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", USER_AGENT)
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let (true, Some(token)) = (with_token, &self.token) {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let mut response = request
            .call()
            .map_err(|error| Error::Http(error.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|error| Error::Http(error.to_string()))?;
        Ok((status, body))
    }

    fn get_api(&self, url: &str, user: &str) -> Result<String> {
        let (status, body) = self.get(url, true)?;
        match status {
            200 => Ok(body),
            404 => Err(Error::UserNotFound(user.to_owned())),
            401 => Err(Error::Http(
                "GitHub rejected the token in GITHUB_TOKEN/GH_TOKEN".into(),
            )),
            403 | 429 => Err(Error::Http(
                "GitHub rate limit reached; set GITHUB_TOKEN or GH_TOKEN and try again".into(),
            )),
            other => Err(Error::Http(format!("GitHub answered with HTTP {other}"))),
        }
    }

    /// Raw gist URLs must point at GitHub's gist host, or at the configured API base (mocks and
    /// GitHub Enterprise). The token is never sent with them.
    fn allowed_raw_url(&self, url: &str) -> bool {
        url.starts_with(GIST_RAW_PREFIX) || url.starts_with(&format!("{}/", self.base))
    }
}

#[derive(Deserialize)]
struct KeyEntry {
    key: String,
}

#[derive(Deserialize)]
struct Gist {
    #[serde(default)]
    files: BTreeMap<String, GistFile>,
}

#[derive(Deserialize)]
struct GistFile {
    #[serde(default)]
    raw_url: Option<String>,
}

impl KeySource for GitHub {
    fn ssh_keys(&self, user: &str) -> Result<Vec<String>> {
        validate_username(user)?;
        let body = self.get_api(&keys_url(&self.base, user), user)?;
        let entries: Vec<KeyEntry> = serde_json::from_str(&body)
            .map_err(|error| Error::BadResponse(format!("key list: {error}")))?;
        Ok(entries.into_iter().map(|entry| entry.key).collect())
    }

    fn age_keys(&self, user: &str) -> Result<Vec<String>> {
        validate_username(user)?;
        let body = self.get_api(&gists_url(&self.base, user), user)?;
        let gists: Vec<Gist> = serde_json::from_str(&body)
            .map_err(|error| Error::BadResponse(format!("gist list: {error}")))?;
        let mut lines = Vec::new();
        let raw_urls = gists
            .into_iter()
            .flat_map(|gist| gist.files)
            .filter(|(name, _)| name == GIST_FILE)
            .filter_map(|(_, file)| file.raw_url);
        for url in raw_urls {
            if !self.allowed_raw_url(&url) {
                continue;
            }
            let (status, text) = self.get(&url, false)?;
            if status != 200 {
                return Err(Error::Http(format!(
                    "GitHub answered with HTTP {status} for {GIST_FILE}"
                )));
            }
            lines.extend(
                text.lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with("age1"))
                    .map(str::to_owned),
            );
        }
        Ok(lines)
    }
}

/// Where a key was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// `https://github.com/<user>.keys`.
    SshKeys,
    /// The `envsift.pub` gist file.
    Gist,
}

impl Origin {
    /// Name stored in `keys.lock`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SshKeys => "github",
            Self::Gist => "gist",
        }
    }
}

/// The keys of one GitHub user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserKeys {
    /// GitHub username.
    pub user: String,
    /// Supported keys with their origin.
    pub keys: Vec<(PublicKey, Origin)>,
    /// Skipped keys and failed optional lookups.
    pub warnings: Vec<String>,
}

impl UserKeys {
    /// Just the keys.
    pub fn public_keys(&self) -> Vec<PublicKey> {
        self.keys.iter().map(|(key, _)| key.clone()).collect()
    }
}

/// Looks up every key envsift can encrypt to for `user`.
///
/// A missing user or a failed SSH key request is an error. A failed gist lookup only adds a
/// warning, because most users have no `envsift.pub` gist.
pub fn lookup_user(source: &dyn KeySource, user: &str) -> Result<UserKeys> {
    validate_username(user)?;
    let ssh = source.ssh_keys(user)?;
    let mut warnings = Vec::new();
    let age = match source.age_keys(user) {
        Ok(lines) => lines,
        Err(error) => {
            warnings.push(format!("could not read {user}'s {GIST_FILE} gist: {error}"));
            Vec::new()
        }
    };
    let parsed_ssh = parse_keys(ssh.iter().map(String::as_str));
    let parsed_age = parse_keys(age.iter().map(String::as_str));
    warnings.extend(
        parsed_ssh
            .warnings
            .into_iter()
            .chain(parsed_age.warnings)
            .map(|warning| format!("{user}: {warning}")),
    );
    let keys: Vec<(PublicKey, Origin)> = parsed_ssh
        .keys
        .into_iter()
        .map(|key| (key, Origin::SshKeys))
        .chain(parsed_age.keys.into_iter().map(|key| (key, Origin::Gist)))
        .collect();
    if keys.is_empty() {
        return Err(Error::NoKeys(user.to_owned()));
    }
    Ok(UserKeys {
        user: user.to_owned(),
        keys,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use ssh_key::private::Ed25519Keypair;

    use super::*;

    fn ed25519_line(seed: u8) -> String {
        let private = ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
        private.public_key().to_openssh().unwrap()
    }

    #[test]
    fn builds_urls() {
        assert_eq!(
            keys_url(API_BASE, "octocat"),
            "https://api.github.com/users/octocat/keys"
        );
        assert_eq!(
            gists_url("http://127.0.0.1:1/", "octocat"),
            "http://127.0.0.1:1/users/octocat/gists"
        );
    }

    #[test]
    fn validates_usernames() {
        for good in ["octocat", "a", "dev-talan", "A1"] {
            assert!(validate_username(good).is_ok(), "{good}");
        }
        let long = "x".repeat(40);
        for bad in ["", "-a", "a-", "a--b", "a/b", "a b", "../x", long.as_str()] {
            assert!(validate_username(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_keys_and_gist_from_the_api() {
        let mut server = mockito::Server::new();
        let ssh = ed25519_line(3);
        let identity = age::x25519::Identity::generate();
        let recipient = identity.to_public().to_string();
        let keys_body = serde_json::json!([
            { "id": 1, "key": ssh },
            { "id": 2, "key": "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY=" },
        ]);
        let raw_url = format!("{}/raw/envsift.pub", server.url());
        let gists_body = serde_json::json!([
            { "files": { "notes.md": { "raw_url": format!("{}/raw/notes.md", server.url()) } } },
            { "files": { "envsift.pub": { "raw_url": raw_url } } },
            { "files": { "envsift.pub": { "raw_url": "https://evil.example/envsift.pub" } } },
        ]);
        let _keys = server
            .mock("GET", "/users/octocat/keys")
            .match_header("authorization", "Bearer test-token")
            .with_status(200)
            .with_body(keys_body.to_string())
            .create();
        let _gists = server
            .mock("GET", "/users/octocat/gists")
            .with_status(200)
            .with_body(gists_body.to_string())
            .create();
        let raw = server
            .mock("GET", "/raw/envsift.pub")
            .match_header("authorization", mockito::Matcher::Missing)
            .with_status(200)
            .with_body(format!("# my key\n{recipient}\n"))
            .expect(1)
            .create();

        let github = GitHub::new(server.url(), Some("test-token".into()));
        let found = lookup_user(&github, "octocat").unwrap();
        raw.assert();
        assert_eq!(found.keys.len(), 2);
        assert_eq!(found.keys[0].1, Origin::SshKeys);
        assert_eq!(found.keys[1].0.text(), recipient);
        assert_eq!(found.keys[1].1, Origin::Gist);
        assert_eq!(found.warnings.len(), 1);
        assert!(found.warnings[0].contains("ecdsa"));
    }

    #[test]
    fn maps_missing_users_and_rate_limits() {
        let mut server = mockito::Server::new();
        let _missing = server
            .mock("GET", "/users/ghost/keys")
            .with_status(404)
            .create();
        let _limited = server
            .mock("GET", "/users/busy/keys")
            .with_status(403)
            .create();
        let github = GitHub::new(server.url(), None);
        assert!(matches!(
            lookup_user(&github, "ghost"),
            Err(Error::UserNotFound(_))
        ));
        let error = lookup_user(&github, "busy").unwrap_err();
        assert!(error.to_string().contains("GITHUB_TOKEN"));
    }

    #[test]
    fn users_without_supported_keys_are_an_error() {
        let mut server = mockito::Server::new();
        let _keys = server
            .mock("GET", "/users/empty/keys")
            .with_status(200)
            .with_body("[]")
            .create();
        let _gists = server
            .mock("GET", "/users/empty/gists")
            .with_status(500)
            .create();
        let github = GitHub::new(server.url(), None);
        assert!(matches!(
            lookup_user(&github, "empty"),
            Err(Error::NoKeys(_))
        ));
    }

    #[test]
    fn reads_settings_from_the_environment() {
        let lookup = |name: &str| match name {
            API_BASE_ENV => Some("http://localhost:9/".to_owned()),
            "GH_TOKEN" => Some("abc".to_owned()),
            _ => None,
        };
        let github = GitHub::from_env(&lookup);
        assert_eq!(github.base(), "http://localhost:9");
        assert_eq!(github.token.as_deref(), Some("abc"));
    }
}
