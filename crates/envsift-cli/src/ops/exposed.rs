//! `envsift exposed`: secrets lying around on this machine, and the ones AI tools have seen.
//!
//! Everything is read-only and offline. Each secret is fingerprinted with a per-run salt so the
//! same key found in several places is reported once ("found in 3 places"), and only a masked
//! form is ever shown.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use clap::ValueEnum;
use envsift_core::findings::{Finding, FindingKind};
use envsift_core::fingerprint::Fingerprinter;
use envsift_core::redact::{MASK, mask};
use envsift_core::report::{Machine, MachineFinding, Score};
use envsift_core::rules::Severity;
use envsift_core::time::iso_from_unix;
use serde::Serialize;
use zeroize::Zeroizing;

use super::ai::{self, AiFile, AiHit, Discovery, How, Overrides, Seen, Tool};
use super::detect::{self, Detection, EnvUse};
use super::ignored;
use super::known::{KnownValues, Searcher};
use super::redact;
use super::sources::Collector;
use crate::ui::plural;

pub use envsift_core::report::Skipped;

/// Code folders under the home directory searched for `.env` files when they exist.
pub const CODE_DIRS: &[&str] = &["code", "projects", "dev", "src", "Developer", "work"];

/// How deep `.env` files are searched below each root.
pub const MAX_ROOT_DEPTH: usize = 6;

/// Places named in a report finding.
const LISTED_PLACES: usize = 10;

/// Skipped paths that are named.
const LISTED_SKIPPED: usize = 10;

/// Kinds of places that only the search of the AI tools and the clipboard finds.
const AI_SEARCH: [Source; 5] = [
    Source::AiChat,
    Source::AiCache,
    Source::AiConfig,
    Source::EditorHistory,
    Source::Clipboard,
];

/// Where a secret was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// A `.env` file under one of the roots.
    EnvFile,
    /// Shell and database client history.
    ShellHistory,
    /// An exported key in a shell startup file.
    ShellProfile,
    /// A private key without a passphrase in `~/.ssh`.
    SshKey,
    /// A token in a git remote URL.
    GitRemote,
    /// `~/.git-credentials`.
    GitCredentials,
    /// Tool config with a token (`~/.npmrc`, `~/.aws/credentials`, gh, cloud CLIs).
    ConfigFile,
    /// `~/.pgpass` and `~/.my.cnf`.
    DatabaseLogin,
    /// `~/.docker/config.json` registry logins.
    DockerConfig,
    /// `~/.netrc` passwords.
    Netrc,
    /// `~/.kube/config` tokens and keys.
    KubeConfig,
    /// Terraform variables and state.
    Terraform,
    /// A Google service account key in `~/Downloads`.
    ServiceAccount,
    /// Another downloaded export that holds keys.
    Download,
    /// A chat of an AI coding tool.
    AiChat,
    /// A log or a copy of a file that an AI coding tool keeps, outside its chats.
    AiCache,
    /// A config or saved approval of an AI coding tool.
    AiConfig,
    /// VS Code's local history of edited files.
    EditorHistory,
    /// Clipboard history.
    Clipboard,
    /// A folder of copies that `--redact` kept before it changed AI files.
    KeptCopy,
}

impl Source {
    /// Kebab-case name, as in JSON and in the report.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EnvFile => "env-file",
            Self::ShellHistory => "shell-history",
            Self::ShellProfile => "shell-profile",
            Self::SshKey => "ssh-key",
            Self::GitRemote => "git-remote",
            Self::GitCredentials => "git-credentials",
            Self::ConfigFile => "config-file",
            Self::DatabaseLogin => "database-login",
            Self::DockerConfig => "docker-config",
            Self::Netrc => "netrc",
            Self::KubeConfig => "kube-config",
            Self::Terraform => "terraform",
            Self::ServiceAccount => "service-account",
            Self::Download => "download",
            Self::AiChat => "ai-chat",
            Self::AiCache => "ai-cache",
            Self::AiConfig => "ai-config",
            Self::EditorHistory => "editor-history",
            Self::Clipboard => "clipboard",
            Self::KeptCopy => "kept-copy",
        }
    }

    /// How to stop the secret from lying around in this kind of place.
    pub fn fix(self) -> &'static str {
        match self {
            Self::EnvFile => FIX_ENV_FILE,
            Self::ShellHistory => FIX_SHELL_HISTORY,
            Self::ShellProfile => FIX_SHELL_PROFILE,
            Self::SshKey => FIX_SSH_KEY,
            Self::GitRemote => FIX_GIT_REMOTE,
            Self::GitCredentials => FIX_GIT_CREDENTIALS,
            Self::ConfigFile => FIX_CONFIG_FILE,
            Self::DatabaseLogin => FIX_DATABASE_LOGIN,
            Self::DockerConfig => FIX_DOCKER_CONFIG,
            Self::Netrc => FIX_NETRC,
            Self::KubeConfig => FIX_KUBE_CONFIG,
            Self::Terraform => FIX_TERRAFORM,
            Self::ServiceAccount => FIX_SERVICE_ACCOUNT,
            Self::Download => FIX_DOWNLOAD,
            Self::AiChat => FIX_AI_CHAT,
            Self::AiCache => FIX_AI_CACHE,
            Self::AiConfig => FIX_AI_CONFIG,
            Self::EditorHistory => FIX_EDITOR_HISTORY,
            Self::Clipboard => FIX_CLIPBOARD,
            Self::KeptCopy => FIX_KEPT_COPY,
        }
    }
}

const FIX_ENV_FILE: &str = "Delete stale copies and keep one .env per project, or share it \
                            with `envsift team`.";
const FIX_ONE_ENV_FILE: &str = "It is only in its env file, where it belongs. Keep that file out \
                                of git and away from AI agents (`envsift agent init`).";
const FIX_SHELL_HISTORY: &str = "Delete the line from the history file. Pass secrets with \
                                 `envsift exec`, and start sensitive commands with a space \
                                 (HISTCONTROL=ignorespace).";
const FIX_SHELL_PROFILE: &str = "Move it out of the shell profile into the project's .env: every \
                                 program you start can read it there.";
const FIX_DATABASE_LOGIN: &str = "Keep database passwords in a password manager, or use \
                                  short-lived ones.";
const FIX_TERRAFORM: &str = "Keep state in an encrypted remote backend, and pass secrets as \
                             TF_VAR_ variables.";
const FIX_DOWNLOAD: &str = "Delete the downloaded file, or move the key into a password manager.";
const FIX_AI_CHAT: &str = "Rotate it, then delete the chat: the model provider has received it.";
const FIX_AI_CACHE: &str = "Delete the tool's copy or log: it keeps the value on disk.";
const FIX_EDITOR_HISTORY: &str = "Delete the copy from VS Code's local history (Timeline view), \
                                  or turn off workbench.localHistory for secret files.";
const FIX_AI_CONFIG: &str = "Refer to an environment variable in the tool's config instead, or \
                             delete the saved approval.";
const FIX_CLIPBOARD: &str = "Clear your clipboard history.";
const FIX_KEPT_COPY: &str = "Delete the folder once you are sure: it holds what `--redact` took \
                             out.";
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
    /// Which AI tool holds it and how it got there.
    #[serde(flatten)]
    pub seen: Option<Seen>,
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
    /// Names it for `--ignore`: the same from run to run on this machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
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
    /// Env variables that hold it today: `DATABASE_URL in ~/code/app/.env`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub in_use: Vec<String>,
    /// The one thing to do about it.
    pub action: String,
    /// The day it was ignored, when it is listed all the same: an AI got it since, and it is
    /// still in use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored_on: Option<String>,
}

impl Exposure {
    /// The latest day of an AI tool's chat that holds it.
    pub fn last_chat(&self) -> Option<&str> {
        let chats = self
            .locations
            .iter()
            .filter(|at| at.source == Source::AiChat);
        chats
            .filter_map(|at| at.seen.as_ref()?.date.as_deref())
            .max()
    }

    /// Whether it is listed although it was ignored on `day`: a chat got it after that, and an
    /// env file still holds it.
    fn is_back(&self, day: &str) -> bool {
        !self.in_use.is_empty() && self.last_chat().is_some_and(|chat| chat > day)
    }

    /// The AI tools whose chats hold it, so their model providers have received it.
    pub fn seen_by(&self) -> BTreeSet<Tool> {
        let chats = self
            .locations
            .iter()
            .filter(|at| at.source == Source::AiChat);
        let seen = chats.filter_map(|at| at.seen.as_ref());
        seen.map(|seen| seen.tool).collect()
    }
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
    /// Only look at what AI tools hold.
    pub ai_only: bool,
    /// Where `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `COPILOT_HOME` moved tool folders.
    pub overrides: Overrides,
    /// Kinds of places to report; all of them when empty.
    pub only: Vec<Source>,
    /// Report only what was seen or changed on or after this day, such as `2026-11-03`.
    pub since: Option<String>,
    /// Makes the ids of secrets; none are given without it.
    pub ids: Option<Fingerprinter>,
    /// Ids of the secrets a person chose to leave out, with the day they were.
    pub ignored: HashMap<String, Option<String>>,
    /// The folder `--redact` keeps its copies in.
    pub copies: Option<PathBuf>,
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
    /// What was read of the AI tools.
    pub ai: AiSummary,
    /// Fake keys made by envsift, which are not leaks and were left out.
    pub fakes: usize,
    /// Secrets left out because they are on the ignore list.
    pub ignored: usize,
    /// What could not be looked at.
    pub skipped: Skipped,
    /// The first of the paths left out, for `--verbose`. Never told to an agent.
    #[serde(rename = "skippedPaths")]
    pub skipped_paths: Vec<String>,
}

/// The paths a search leaves out, noted while it runs. A path counts once.
#[derive(Debug, Default)]
pub struct LeftOut {
    too_large: HashSet<PathBuf>,
    unreadable: HashSet<PathBuf>,
    cut_short: bool,
}

impl LeftOut {
    pub fn too_large(&mut self, path: &Path) {
        self.too_large.insert(path.to_path_buf());
    }

    /// Notes what `error` kept from being read, unless there is just nothing there.
    pub fn failed(&mut self, path: &Path, error: &io::Error) {
        let absent = [io::ErrorKind::NotFound, io::ErrorKind::NotADirectory];
        if !absent.contains(&error.kind()) {
            self.unreadable.insert(path.to_path_buf());
        }
    }

    pub fn cut_short(&mut self) {
        self.cut_short = true;
    }

    fn add(&mut self, other: &Self) {
        self.too_large.extend(other.too_large.iter().cloned());
        self.unreadable.extend(other.unreadable.iter().cloned());
        self.cut_short |= other.cut_short;
    }

    fn counts(&self) -> Skipped {
        Skipped {
            too_large: self.too_large.len(),
            unreadable: self.unreadable.len(),
            cut_short: self.cut_short,
        }
    }

    /// The first paths left out, as the user writes them.
    fn listed(&self, home: &Path) -> Vec<String> {
        let mut paths: Vec<&PathBuf> = self.too_large.iter().chain(&self.unreadable).collect();
        paths.sort();
        paths.truncate(LISTED_SKIPPED);
        paths
            .into_iter()
            .map(|path| display_path(path, home))
            .collect()
    }
}

/// The AI tools found on this machine and how much of them was read.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AiSummary {
    /// Tools whose files were found.
    pub tools: Vec<&'static str>,
    /// Files of theirs that were read.
    pub files: usize,
    /// Their size.
    pub bytes: u64,
    /// Stores in a format envsift cannot read, so they are not checked.
    pub unreadable: Vec<String>,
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
        let mut skipped = self.skipped;
        skipped.unreadable += self.ai.unreadable.len();
        Machine {
            findings,
            skipped: Some(skipped),
            ignored: (self.ignored > 0).then_some(self.ignored),
        }
    }

    /// One report finding per secret.
    pub fn findings(&self) -> Vec<Finding> {
        self.exposures
            .iter()
            .map(|exposure| {
                let count = exposure.locations.len();
                let title = format!("{} found in {}", exposure.label, places(count));
                let shown = exposure.locations.iter().take(LISTED_PLACES);
                let mut labels: Vec<String> = shown.map(Location::label).collect();
                if count > LISTED_PLACES {
                    labels.push(format!("and {} more", count - LISTED_PLACES));
                }
                let detail = labels.join(", ");
                let severity = exposure.severity;
                let finding = Finding::new(FindingKind::Exposed, severity, title, detail);
                let mut finding = finding.fix(exposure.action.clone());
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
    scan_with(options, fingerprinter, &mut |_, _| {})
}

/// Scans the machine. `progress` gets the bytes of AI files read so far and in total.
pub fn scan_with(
    options: &ScanOptions,
    fingerprinter: &Fingerprinter,
    progress: &mut dyn FnMut(u64, u64),
) -> Exposed {
    search(options, fingerprinter, progress).0
}

/// A secret that AI files hold.
pub struct Held {
    /// The value. Only for taking it out of files: never printed.
    pub value: Zeroizing<String>,
    /// The files it was found in.
    pub files: HashSet<PathBuf>,
}

/// What a search read of the AI tools.
pub struct AiSecrets {
    /// The secrets their files hold, by id. None without ids.
    pub held: HashMap<String, Held>,
    /// Every file of theirs.
    pub files: Vec<AiFile>,
    /// What found them, to check a file again.
    pub searcher: Searcher,
}

/// Like [`scan_with`], with what taking a secret out of the AI files needs.
pub fn search(
    options: &ScanOptions,
    fingerprinter: &Fingerprinter,
    progress: &mut dyn FnMut(u64, u64),
) -> (Exposed, AiSecrets) {
    let home = options.home.as_path();
    let everything = !options.ai_only;
    let wanted = |source: &Source| options.only.is_empty() || options.only.contains(source);
    let mut collector = Collector::new(home, everything);
    if everything {
        collector.home_files(options.history);
    }
    for root in &options.roots {
        collector.root(root, MAX_ROOT_DEPTH);
    }
    collector.worktrees(&options.roots, MAX_ROOT_DEPTH);
    // Projects the tools remember may lie outside the roots. Their env files say which values
    // are still in use.
    let mut beyond = LeftOut::default();
    let referenced = ai::referenced_projects(home, &options.overrides, &mut beyond);
    for project in referenced.iter().filter(|project| *project != home) {
        collector.survey_folder(project);
    }
    let files = collector.files();
    let (mut hits, survey, mut left_out) = collector.into_parts();

    let env_files: Vec<PathBuf> = survey.env_files.into_iter().collect();
    let templates: Vec<PathBuf> = survey.templates.into_iter().collect();
    let searcher = Searcher::new(KnownValues::load(&env_files, &templates));
    let mut projects = survey.projects;
    projects.extend(referenced);
    let projects: Vec<PathBuf> = projects.into_iter().collect();
    // Clipboard histories belong to no AI tool.
    let discovery = if AI_SEARCH.iter().any(wanted) {
        ai::discover(home, &projects, &options.overrides, everything)
    } else {
        Discovery::default()
    };
    left_out.add(&beyond);
    left_out.add(&discovery.left_out);
    let (ai_hits, ai_fakes) = ai::scan(&discovery.files, &searcher, progress);
    let held = held(&ai_hits, options.ids.as_ref());
    hits.extend(ai_hits.into_iter().map(|hit| ai_hit(hit, home)));
    hits.retain(|hit| wanted(&hit.location.source));
    if let Some(day) = &options.since {
        keep_since(&mut hits, day, home);
    }

    let mut fakes = HashSet::new();
    hits.retain(|hit| {
        let fake = detect::is_harmless(&hit.value);
        if fake {
            fakes.insert(hit.value.clone());
        }
        !fake
    });
    let ids = options.ids.as_ref();
    let mut exposures = group(hits, fingerprinter, &searcher.known, ids, home);
    exposures.extend(kept_copies(options, fingerprinter));
    let found = exposures.len();
    exposures.retain_mut(|exposure| {
        let entry = exposure.id.as_ref().and_then(|id| options.ignored.get(id));
        let Some(day) = entry else {
            return true;
        };
        let back = day.as_ref().filter(|day| exposure.is_back(day));
        exposure.ignored_on = back.cloned();
        exposure.ignored_on.is_some()
    });
    let hidden = found - exposures.len();
    let roots = options.roots.iter().map(|root| display_path(root, home));
    let ai = ai_summary(&discovery, home);
    let exposed = Exposed {
        score: score(&exposures),
        exposures,
        files: files + ai.files,
        roots: roots.collect(),
        ai,
        fakes: fakes.len() + ai_fakes,
        ignored: hidden,
        skipped: left_out.counts(),
        skipped_paths: left_out.listed(home),
    };
    let secrets = AiSecrets {
        held,
        files: discovery.files,
        searcher,
    };
    (exposed, secrets)
}

/// Each folder of copies that `--redact` kept holds secrets until it is deleted, whether or not a
/// search would still know them.
fn kept_copies(options: &ScanOptions, fingerprinter: &Fingerprinter) -> Vec<Exposure> {
    let wanted = options.only.is_empty() || options.only.contains(&Source::KeptCopy);
    let Some(copies) = options.copies.as_deref().filter(|_| wanted) else {
        return Vec::new();
    };
    let entries = fs::read_dir(copies).into_iter().flatten().flatten();
    let mut folders: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    folders.sort();
    let kept = folders.into_iter().filter_map(|folder| {
        let entries = fs::read_dir(&folder).ok()?.flatten();
        let files = entries.filter(|entry| entry.file_name() != *redact::MANIFEST);
        let files = files.count();
        let path = display_path(&folder, &options.home);
        let day = changed_on(&path, &options.home);
        let old = options.since.as_ref().zip(day.as_ref());
        if files == 0 || old.is_some_and(|(since, day)| day < since) {
            return None;
        }
        let day = day.map_or_else(String::new, |day| format!(", from {day}"));
        Some(Exposure {
            fingerprint: fingerprinter.fingerprint(&path),
            id: options.ids.as_ref().map(|ids| ignored::id(ids, &path)),
            label: format!("Copies that envsift kept{day}"),
            provider: None,
            severity: Severity::High,
            masked: plural(files, "file"),
            revoke_url: None,
            locations: vec![Location {
                source: Source::KeptCopy,
                path,
                line: None,
                seen: None,
            }],
            fixes: vec![FIX_KEPT_COPY.to_owned()],
            in_use: Vec::new(),
            action: FIX_KEPT_COPY.to_owned(),
            ignored_on: None,
        })
    });
    kept.collect()
}

/// The values the AI files hold, by id, and in which files.
fn held(hits: &[AiHit], ids: Option<&Fingerprinter>) -> HashMap<String, Held> {
    let mut held = HashMap::new();
    let Some(ids) = ids else {
        return held;
    };
    for hit in hits {
        let id = ignored::id(ids, &hit.found.value);
        let secret = held.entry(id).or_insert_with(|| Held {
            value: Zeroizing::new(hit.found.value.clone()),
            files: HashSet::new(),
        });
        secret.files.insert(hit.path.clone());
    }
    held
}

/// Drops what was not seen or changed since `day`. A chat says when; other places go by the
/// date of their file, and one whose date cannot be read stays.
fn keep_since(hits: &mut Vec<Hit>, day: &str, home: &Path) {
    let mut dates: HashMap<String, Option<String>> = HashMap::new();
    hits.retain(|hit| {
        let seen = hit.location.seen.as_ref();
        if let Some(seen) = seen.and_then(|seen| seen.date.as_deref()) {
            return seen >= day;
        }
        let path = &hit.location.path;
        let changed = dates
            .entry(path.clone())
            .or_insert_with(|| changed_on(path, home));
        changed.as_deref().is_none_or(|changed| changed >= day)
    });
}

/// The day a file was last written, from its path as it is shown.
fn changed_on(shown: &str, home: &Path) -> Option<String> {
    let under_home = shown.strip_prefix("~/").map(|rest| home.join(rest));
    let path = under_home.unwrap_or_else(|| PathBuf::from(shown));
    let changed = fs::metadata(path).and_then(|metadata| metadata.modified());
    let seconds = changed.ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let day = iso_from_unix(i64::try_from(seconds).ok()?);
    day.get(..10).map(str::to_owned)
}

fn ai_hit(hit: AiHit, home: &Path) -> Hit {
    let source = match hit.seen.as_ref().map(|seen| (seen.tool, seen.how)) {
        None => Source::Clipboard,
        Some((Tool::VsCode, _)) => Source::EditorHistory,
        Some((_, How::Config | How::Approval)) => Source::AiConfig,
        Some((_, How::FileCopy | How::Local)) => Source::AiCache,
        Some(_) => Source::AiChat,
    };
    // VS Code's history is no AI tool's.
    let seen = hit.seen.filter(|_| source != Source::EditorHistory);
    Hit {
        detection: hit.found.detection,
        value: hit.found.value,
        location: Location {
            source,
            path: display_path(&hit.path, home),
            line: hit.line,
            seen,
        },
    }
}

fn ai_summary(discovery: &Discovery, home: &Path) -> AiSummary {
    let ai = |tool: Option<Tool>| tool.is_some_and(|tool| tool != Tool::VsCode);
    let theirs = || discovery.files.iter().filter(move |file| ai(file.tool));
    let tools: BTreeSet<Tool> = theirs().filter_map(|file| file.tool).collect();
    let unreadable = discovery.unreadable.iter();
    AiSummary {
        tools: tools.into_iter().map(Tool::name).collect(),
        files: theirs().count(),
        bytes: theirs().map(|file| file.bytes).sum(),
        unreadable: unreadable.map(|path| display_path(path, home)).collect(),
    }
}

/// Groups hits by fingerprint. The most severe come first, then what AI tools have seen and is
/// still in use.
pub fn group(
    hits: Vec<Hit>,
    fingerprinter: &Fingerprinter,
    known: &KnownValues,
    ids: Option<&Fingerprinter>,
    home: &Path,
) -> Vec<Exposure> {
    let described = |used: &EnvUse| {
        let file = display_path(&used.file, home);
        format!("{} in {file}", used.name)
    };
    let mut groups: BTreeMap<String, Exposure> = BTreeMap::new();
    for hit in hits {
        let fingerprint = fingerprinter.fingerprint(&hit.value);
        let detection = &hit.detection;
        let entry = groups.entry(fingerprint.clone());
        let exposure = entry.or_insert_with(|| Exposure {
            fingerprint,
            id: ids.map(|ids| ignored::id(ids, &hit.value)),
            label: detection.label.clone(),
            provider: detection.provider.clone(),
            severity: detection.severity,
            masked: masked(detection, &hit.value),
            revoke_url: detection.revoke_url.clone(),
            locations: Vec::new(),
            fixes: Vec::new(),
            in_use: known.uses_of(&hit.value).iter().map(&described).collect(),
            action: String::new(),
            ignored_on: None,
        });
        // A provider rule says more than a generic "credential" label.
        if exposure.provider.is_none() && detection.provider.is_some() {
            exposure.label.clone_from(&detection.label);
            exposure.provider.clone_from(&detection.provider);
            exposure.revoke_url.clone_from(&detection.revoke_url);
            exposure.masked = masked(detection, &hit.value);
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
    for exposure in &mut exposures {
        let env_files = exposure.locations.iter();
        let env_files = env_files.filter(|at| at.source == Source::EnvFile);
        if env_files.count() == 1 {
            // Nothing is stale about the only copy.
            for fix in exposure.fixes.iter_mut().filter(|fix| *fix == FIX_ENV_FILE) {
                FIX_ONE_ENV_FILE.clone_into(fix);
            }
        }
        exposure.action = action(exposure);
    }
    exposures.sort_by_key(|item| {
        let seen = !item.seen_by().is_empty();
        let live = seen && !item.in_use.is_empty();
        let count = Reverse(item.locations.len());
        (item.severity, !live, !seen, count, item.label.clone())
    });
    exposures
}

/// The one thing to do about a secret: rotate what a model provider has, else move it.
fn action(exposure: &Exposure) -> String {
    let at = |source: Source| exposure.locations.iter().any(|at| at.source == source);
    if at(Source::AiChat) {
        let place = exposure.revoke_url.as_ref();
        let place = place.map_or_else(String::new, |url| format!(" at {url}"));
        return format!("Rotate it{place}: it is in AI chats, so its provider has received it.");
    }
    if at(Source::AiConfig) {
        return FIX_AI_CONFIG.to_owned();
    }
    let mut elsewhere = exposure.locations.iter();
    // Its env file is where it may stay.
    if let Some(at) = elsewhere.find(|at| at.source != Source::EnvFile) {
        return at.source.fix().to_owned();
    }
    exposure.fixes.first().cloned().unwrap_or_default()
}

/// The masked form of a secret for display. Private keys and values that no provider rule
/// knows, which are mostly passwords, show no characters at all.
pub fn masked(detection: &Detection, value: &str) -> String {
    if detection.is_private_key() {
        "(private key)".to_owned()
    } else if detection.rule_id.is_none() {
        MASK.to_owned()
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
                seen: None,
            },
        }
    }

    fn grouped(hits: Vec<Hit>, fingerprinter: &Fingerprinter) -> Vec<Exposure> {
        let known = KnownValues::default();
        group(hits, fingerprinter, &known, None, Path::new("/home/me"))
    }

    #[test]
    fn groups_the_same_value_and_prefers_rule_labels() {
        let fingerprinter = Fingerprinter::with_salt(&[3; SALT_LEN]);
        let cred = Detection::credential("Credential (token)");
        let mut stripe = Detection::credential("Stripe live secret key");
        stripe.rule_id = Some("stripe-live-secret".to_owned());
        stripe.provider = Some("Stripe".to_owned());
        stripe.severity = Severity::Critical;
        let value = "0123456789abcdefgXYZ";
        let hits = vec![
            hit(value, Source::ShellHistory, "~/.zsh_history", cred.clone()),
            hit(value, Source::EnvFile, "~/code/a/.env", stripe),
            hit("another-value-123", Source::Netrc, "~/.netrc", cred),
        ];
        let exposures = grouped(hits, &fingerprinter);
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
        let exposures = grouped(hits, &fingerprinter);
        let exposed = Exposed {
            score: score(&exposures),
            exposures,
            files: 2,
            roots: Vec::new(),
            ai: AiSummary::default(),
            fakes: 0,
            ignored: 0,
            skipped: Skipped::default(),
            skipped_paths: Vec::new(),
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
    fn says_what_ai_saw_and_what_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join(".env");
        let password = ["Vd8!pLq2", "+xWm5rTz"].concat();
        std::fs::write(&env, format!("DB_PASSWORD={password}\n")).unwrap();
        let known = KnownValues::load(std::slice::from_ref(&env), &[]);
        let cred = Detection::credential("Credential (DB_PASSWORD)");
        let mut chat = hit(&password, Source::AiChat, "~/chat.jsonl", cred.clone());
        chat.location.seen = Some(Seen {
            tool: Tool::ClaudeCode,
            project: None,
            date: None,
            how: How::Typed,
            file: None,
        });
        let other = hit("another-value-123", Source::Netrc, "~/.netrc", cred);
        let fingerprinter = Fingerprinter::with_salt(&[5; SALT_LEN]);
        let exposures = group(vec![other, chat], &fingerprinter, &known, None, dir.path());
        assert_eq!(exposures[0].in_use, ["DB_PASSWORD in ~/.env"]);
        assert!(exposures[0].action.starts_with("Rotate it"));
        assert_eq!(exposures[0].seen_by().len(), 1);
        assert_eq!(exposures[1].in_use.len(), 0);
        // Ignored before the chat got it, it is back; ignored since, or unused, it is not.
        let mut first = exposures[0].clone();
        first.locations[0].seen.as_mut().unwrap().date = Some("2026-11-03".to_owned());
        assert!(first.is_back("2026-11-02"));
        assert!(!first.is_back("2026-11-03"));
        first.in_use.clear();
        assert!(!first.is_back("2026-11-02"));
        let json = serde_json::to_string(&exposures).unwrap();
        assert!(json.contains(r#""tool":"claude-code""#), "{json}");
        assert!(!json.contains(&password));
    }

    #[test]
    fn leaves_out_what_is_older_than_a_day() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".netrc"), "x").unwrap();
        let cred = Detection::credential("Credential (pw)");
        let mut chat = hit("long-password-1", Source::AiChat, "~/a.jsonl", cred.clone());
        chat.location.seen = Some(Seen {
            tool: Tool::ClaudeCode,
            project: None,
            date: Some("2026-11-03".to_owned()),
            how: How::Typed,
            file: None,
        });
        // Without a date of its own, a place goes by its file, written just now.
        let file = hit("long-password-2", Source::Netrc, "~/.netrc", cred);
        let kept = |day: &str| {
            let mut hits = vec![chat.clone(), file.clone()];
            keep_since(&mut hits, day, home.path());
            hits.len()
        };
        assert_eq!(kept("2026-11-03"), 2);
        assert_eq!(kept("2026-11-04"), 1);
        assert_eq!(kept("2999-01-01"), 0);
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
