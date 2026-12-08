//! `envsift exposed`: secrets lying around on this machine.
//!
//! Everything is read-only and offline. Each secret is fingerprinted with a per-run salt so the
//! same key found in several places is reported once ("found in 3 places"), and only a masked
//! form is ever shown.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use envsift_core::findings::{Finding, FindingKind};
use envsift_core::fingerprint::Fingerprinter;
use envsift_core::redact::mask;
use envsift_core::report::{Machine, MachineFinding, Score};
use envsift_core::rules::Severity;
use serde::Serialize;

use super::detect::Detection;
use super::sources::Collector;

/// Code folders under the home directory searched for `.env` files when they exist.
pub const CODE_DIRS: &[&str] = &["code", "projects", "dev", "src", "Developer", "work"];

/// How deep `.env` files are searched below each root.
pub const MAX_ROOT_DEPTH: usize = 6;

/// Where a secret was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// A `.env` file under one of the roots.
    EnvFile,
    /// Shell history (bash, zsh, fish).
    ShellHistory,
    /// A private key without a passphrase in `~/.ssh`.
    SshKey,
    /// A token in a git remote URL.
    GitRemote,
    /// `~/.git-credentials`.
    GitCredentials,
    /// Tool config with a token (`~/.npmrc`, `~/.aws/credentials`, gh, yarn).
    ConfigFile,
    /// `~/.docker/config.json` registry logins.
    DockerConfig,
    /// `~/.netrc` passwords.
    Netrc,
    /// `~/.kube/config` tokens and keys.
    KubeConfig,
    /// A Google service account key in `~/Downloads`.
    ServiceAccount,
}

impl Source {
    /// Kebab-case name, as in JSON and in the report.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EnvFile => "env-file",
            Self::ShellHistory => "shell-history",
            Self::SshKey => "ssh-key",
            Self::GitRemote => "git-remote",
            Self::GitCredentials => "git-credentials",
            Self::ConfigFile => "config-file",
            Self::DockerConfig => "docker-config",
            Self::Netrc => "netrc",
            Self::KubeConfig => "kube-config",
            Self::ServiceAccount => "service-account",
        }
    }

    /// How to stop the secret from lying around in this kind of place.
    pub fn fix(self) -> &'static str {
        match self {
            Self::EnvFile => FIX_ENV_FILE,
            Self::ShellHistory => FIX_SHELL_HISTORY,
            Self::SshKey => FIX_SSH_KEY,
            Self::GitRemote => FIX_GIT_REMOTE,
            Self::GitCredentials => FIX_GIT_CREDENTIALS,
            Self::ConfigFile => FIX_CONFIG_FILE,
            Self::DockerConfig => FIX_DOCKER_CONFIG,
            Self::Netrc => FIX_NETRC,
            Self::KubeConfig => FIX_KUBE_CONFIG,
            Self::ServiceAccount => FIX_SERVICE_ACCOUNT,
        }
    }
}

const FIX_ENV_FILE: &str = "Delete stale copies and keep one .env per project, or share it \
                            with `envsift team`.";
const FIX_SHELL_HISTORY: &str = "Delete the line from the history file. Pass secrets via files \
                                 or `envsift run`, and start sensitive commands with a space \
                                 (HISTCONTROL=ignorespace).";
const FIX_SSH_KEY: &str = "Add a passphrase: ssh-keygen -p -f <key file>.";
const FIX_GIT_REMOTE: &str = "Remove the token from the URL (git remote set-url origin <url>) \
                              and use a credential helper.";
const FIX_GIT_CREDENTIALS: &str = "Switch to an OS credential helper (git config --global \
                                   credential.helper manager|osxkeychain|libsecret) and delete \
                                   ~/.git-credentials.";
const FIX_CONFIG_FILE: &str = "Prefer short-lived logins (aws sso login, gh auth login, npm \
                               login) over long-lived tokens in config files.";
const FIX_DOCKER_CONFIG: &str = "Use a credential store: set credsStore in \
                                 ~/.docker/config.json and log in again.";
const FIX_NETRC: &str = "Use a credential helper instead of plain passwords in ~/.netrc.";
const FIX_KUBE_CONFIG: &str = "Use an exec auth plugin instead of static tokens in kubeconfig.";
const FIX_SERVICE_ACCOUNT: &str = "Delete downloaded service account keys, or keep them outside \
                                   Downloads and prefer workload identity.";

/// One place a secret was found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Location {
    /// What kind of place.
    pub source: Source,
    /// Path, with the home directory shown as `~`.
    pub path: String,
    /// 1-based line, for text files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

impl Location {
    /// `~/.zsh_history:12`.
    pub fn label(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        }
    }
}

/// One secret, found in one or more places.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Exposure {
    /// Salted fingerprint; only comparable within one run.
    pub fingerprint: String,
    /// What it is, for example `Stripe live secret key`.
    pub label: String,
    /// Who issued it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// How bad a leak is.
    pub severity: Severity,
    /// Masked form, for example `sk_l••••9F2`.
    pub masked: String,
    /// Where to revoke or rotate it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoke_url: Option<String>,
    /// Every place it was found.
    pub locations: Vec<Location>,
    /// How to clean up, one hint per kind of place.
    pub fixes: Vec<String>,
}

/// A secret found in one place, before grouping.
#[derive(Debug, Clone)]
pub struct Hit {
    /// What was found.
    pub detection: Detection,
    /// The value. Fingerprinted and masked, never printed.
    pub value: String,
    /// Where.
    pub location: Location,
}

/// What to scan.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Home directory (`ENVSIFT_HOME` overrides it in tests).
    pub home: PathBuf,
    /// Folders searched for `.env` files and git repositories.
    pub roots: Vec<PathBuf>,
    /// Whether to read shell history.
    pub history: bool,
}

/// Result of a scan.
#[derive(Debug, Clone, Serialize)]
pub struct Exposed {
    /// Exposure score (100 means nothing found).
    pub score: Score,
    /// Secrets, most severe first.
    pub exposures: Vec<Exposure>,
    /// Number of files read.
    pub files: usize,
    /// Folders searched for `.env` files.
    pub roots: Vec<String>,
}

impl Exposed {
    /// Number of places across all secrets.
    pub fn places(&self) -> usize {
        self.exposures.iter().map(|item| item.locations.len()).sum()
    }

    /// The report's `machine` section: one entry per place, no values.
    pub fn machine(&self) -> Machine {
        let mut findings = Vec::new();
        for exposure in &self.exposures {
            for location in &exposure.locations {
                findings.push(MachineFinding {
                    location: location.label(),
                    kind: location.source.as_str().to_owned(),
                    provider: exposure.provider.clone(),
                    fingerprint: exposure.fingerprint.clone(),
                    severity: exposure.severity.as_str().to_owned(),
                });
            }
        }
        Machine { findings }
    }

    /// One report finding per secret.
    pub fn findings(&self) -> Vec<Finding> {
        self.exposures
            .iter()
            .map(|exposure| {
                let count = exposure.locations.len();
                let title = format!("{} found in {}", exposure.label, places(count));
                let labels: Vec<String> = exposure.locations.iter().map(Location::label).collect();
                let detail = labels.join(", ");
                let severity = exposure.severity;
                let finding = Finding::new(FindingKind::Exposed, severity, title, detail);
                let mut finding = finding.fix(exposure.fixes.join(" "));
                if let Some(first) = exposure.locations.first() {
                    finding = finding.file(&first.label());
                }
                finding
            })
            .collect()
    }
}

/// `1 place`, `3 places`.
pub fn places(count: usize) -> String {
    if count == 1 {
        "1 place".to_owned()
    } else {
        format!("{count} places")
    }
}

/// Scans the machine.
pub fn scan(options: &ScanOptions, fingerprinter: &Fingerprinter) -> Exposed {
    let mut collector = Collector::new(&options.home);
    collector.home_files(options.history);
    for root in &options.roots {
        collector.root(root, MAX_ROOT_DEPTH);
    }
    let files = collector.files();
    let exposures = group(collector.into_hits(), fingerprinter);
    let home = options.home.as_path();
    let roots = options.roots.iter().map(|root| display_path(root, home));
    Exposed {
        score: score(&exposures),
        exposures,
        files,
        roots: roots.collect(),
    }
}

/// Groups hits by fingerprint, most severe and most widespread first.
pub fn group(hits: Vec<Hit>, fingerprinter: &Fingerprinter) -> Vec<Exposure> {
    let mut groups: BTreeMap<String, Exposure> = BTreeMap::new();
    for hit in hits {
        let fingerprint = fingerprinter.fingerprint(&hit.value);
        let detection = &hit.detection;
        let entry = groups.entry(fingerprint.clone());
        let exposure = entry.or_insert_with(|| Exposure {
            fingerprint,
            label: detection.label.clone(),
            provider: detection.provider.clone(),
            severity: detection.severity,
            masked: masked(detection, &hit.value),
            revoke_url: detection.revoke_url.clone(),
            locations: Vec::new(),
            fixes: Vec::new(),
        });
        // A provider rule says more than a generic "credential" label.
        if exposure.provider.is_none() && detection.provider.is_some() {
            exposure.label.clone_from(&detection.label);
            exposure.provider.clone_from(&detection.provider);
            exposure.revoke_url.clone_from(&detection.revoke_url);
        }
        exposure.severity = exposure.severity.min(detection.severity);
        let fix = hit.location.source.fix().to_owned();
        if !exposure.fixes.contains(&fix) {
            exposure.fixes.push(fix);
        }
        if !exposure.locations.contains(&hit.location) {
            exposure.locations.push(hit.location);
        }
    }
    let mut exposures: Vec<Exposure> = groups.into_values().collect();
    exposures.sort_by_key(|item| {
        let count = Reverse(item.locations.len());
        (item.severity, count, item.label.clone())
    });
    exposures
}

/// The masked form of a secret for display. Private keys show no characters at all.
pub fn masked(detection: &Detection, value: &str) -> String {
    if detection.is_private_key() {
        "(private key)".to_owned()
    } else {
        mask(value)
    }
}

/// 100 minus a penalty per secret: critical 25, high 15, medium 8, low 3.
pub fn score(exposures: &[Exposure]) -> Score {
    let penalty: u32 = exposures
        .iter()
        .map(|exposure| match exposure.severity {
            Severity::Critical => 25,
            Severity::High => 15,
            Severity::Medium => 8,
            Severity::Low => 3,
            Severity::Info => 0,
        })
        .sum();
    let value = 100_u32.saturating_sub(penalty);
    Score::from_value(u8::try_from(value).unwrap_or(0))
}

/// A path for display, with the home directory as `~` and `/` separators.
pub fn display_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => {
            let parts: Vec<String> = rest
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            if parts.is_empty() {
                "~".to_owned()
            } else {
                format!("~/{}", parts.join("/"))
            }
        }
        Err(_) => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use envsift_core::fingerprint::SALT_LEN;

    use super::*;

    fn hit(value: &str, source: Source, path: &str, detection: Detection) -> Hit {
        Hit {
            detection,
            value: value.to_owned(),
            location: Location {
                source,
                path: path.to_owned(),
                line: Some(1),
            },
        }
    }

    #[test]
    fn groups_the_same_value_and_prefers_rule_labels() {
        let fingerprinter = Fingerprinter::with_salt(&[3; SALT_LEN]);
        let cred = Detection::credential("Credential (token)");
        let mut stripe = Detection::credential("Stripe live secret key");
        stripe.provider = Some("Stripe".to_owned());
        stripe.severity = Severity::Critical;
        let value = "0123456789abcdefXYZ";
        let hits = vec![
            hit(value, Source::ShellHistory, "~/.zsh_history", cred.clone()),
            hit(value, Source::EnvFile, "~/code/a/.env", stripe),
            hit("another-value-123", Source::Netrc, "~/.netrc", cred),
        ];
        let exposures = group(hits, &fingerprinter);
        assert_eq!(exposures.len(), 2);
        let first = &exposures[0];
        assert_eq!(first.label, "Stripe live secret key");
        assert_eq!(first.severity, Severity::Critical);
        assert_eq!(first.locations.len(), 2);
        assert_eq!(first.masked, "0123••••XYZ");
        assert_eq!(first.fixes.len(), 2);
        assert_eq!(score(&exposures).value, 60);
    }

    #[test]
    fn converts_to_report_sections() {
        let fingerprinter = Fingerprinter::with_salt(&[4; SALT_LEN]);
        let cred = Detection::credential("Credential (pw)");
        let hits = vec![
            hit("long-password-1", Source::Netrc, "~/.netrc", cred.clone()),
            hit("long-password-1", Source::ConfigFile, "~/.npmrc", cred),
        ];
        let exposures = group(hits, &fingerprinter);
        let exposed = Exposed {
            score: score(&exposures),
            exposures,
            files: 2,
            roots: Vec::new(),
        };
        assert_eq!(exposed.places(), 2);
        let machine = exposed.machine();
        assert_eq!(machine.findings.len(), 2);
        assert_eq!(machine.findings[0].location, "~/.netrc:1");
        assert_eq!(machine.findings[0].kind, "netrc");
        let json = serde_json::to_string(&machine).unwrap();
        assert!(!json.contains("long-password-1"));
        let findings = exposed.findings();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].title, "Credential (pw) found in 2 places");
    }

    #[test]
    fn displays_paths_under_home() {
        let home = Path::new("/home/me");
        let path = home.join(".aws").join("credentials");
        assert_eq!(display_path(&path, home), "~/.aws/credentials");
        assert_eq!(display_path(home, home), "~");
        assert_eq!(display_path(Path::new("/etc/x"), home), "/etc/x");
    }
}
