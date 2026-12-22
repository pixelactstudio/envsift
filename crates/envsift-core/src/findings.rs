//! Findings about env files and usages, and the score they add up to.
//!
//! Findings name variables and files but never contain values.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::automatic;
use crate::envfiles::{EnvFile, main_example};
use crate::parser::{self, Entry};
use crate::report::Score;
use crate::rules::{Severity, rules};
use crate::scanner::Usage;
use crate::shape::{KeyMode, shape};
use crate::time::iso_from_unix;

/// Days before an expiry that a JWT or certificate gets a finding.
pub const EXPIRY_WARNING_DAYS: i64 = 30;

/// Environments where a live key should not appear.
const DEVELOPMENT_ENVIRONMENTS: &[&str] = &["development", "local", "test"];

/// What a finding is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FindingKind {
    MissingInExample,
    Unused,
    PublicSecret,
    SameSecretAcrossEnvs,
    WeakValue,
    Expiring,
    DuplicateKey,
    CommittedEnvFile,
    InvalidLine,
    LiveKeyInDev,
    Exposed,
    TraceUnexpectedRead,
}

impl FindingKind {
    /// Kebab-case name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingInExample => "missing-in-example",
            Self::Unused => "unused",
            Self::PublicSecret => "public-secret",
            Self::SameSecretAcrossEnvs => "same-secret-across-envs",
            Self::WeakValue => "weak-value",
            Self::Expiring => "expiring",
            Self::DuplicateKey => "duplicate-key",
            Self::CommittedEnvFile => "committed-env-file",
            Self::InvalidLine => "invalid-line",
            Self::LiveKeyInDev => "live-key-in-dev",
            Self::Exposed => "exposed",
            Self::TraceUnexpectedRead => "trace-unexpected-read",
        }
    }
}

/// One problem worth fixing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    /// Stable id: kind, file, variable and line joined with `:`.
    pub id: String,
    /// How bad it is.
    pub severity: Severity,
    /// What it is about.
    pub kind: FindingKind,
    /// One line summary.
    pub title: String,
    /// Why it matters.
    pub detail: String,
    /// Variable concerned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variable: Option<String>,
    /// File concerned, relative to the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// 1-based line in `file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// How to fix it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    /// A command that fixes it or helps to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl Finding {
    /// A finding with an id computed from its kind; add details with the other methods.
    pub fn new(kind: FindingKind, severity: Severity, title: String, detail: String) -> Self {
        Self {
            id: kind.as_str().to_owned(),
            severity,
            kind,
            title,
            detail,
            variable: None,
            file: None,
            line: None,
            fix: None,
            command: None,
        }
        .with_id()
    }

    /// Sets the variable.
    #[must_use]
    pub fn variable(mut self, variable: &str) -> Self {
        self.variable = Some(variable.to_owned());
        self.with_id()
    }

    /// Sets the file.
    #[must_use]
    pub fn file(mut self, file: &str) -> Self {
        self.file = Some(file.to_owned());
        self.with_id()
    }

    /// Sets the line.
    #[must_use]
    pub fn line(mut self, line: usize) -> Self {
        self.line = Some(line);
        self.with_id()
    }

    /// Sets the fix.
    #[must_use]
    pub fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// Sets the command.
    #[must_use]
    pub fn command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    fn with_id(mut self) -> Self {
        let mut parts = vec![self.kind.as_str().to_owned()];
        parts.extend(self.file.clone());
        parts.extend(self.variable.clone());
        parts.extend(self.line.as_ref().map(ToString::to_string));
        self.id = parts.join(":");
        self
    }
}

/// What [`compute`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct FindingInput<'a> {
    /// Discovered env files.
    pub env_files: &'a [EnvFile],
    /// Scanner usages.
    pub usages: &'a [Usage],
    /// Whether the project is inside a git repository.
    pub in_git_repo: bool,
    /// Current time in Unix seconds, for expiry checks.
    pub now: i64,
}

/// Every finding for a project, most severe first.
pub fn compute(input: &FindingInput<'_>) -> Vec<Finding> {
    let mut findings = Vec::new();
    // A link has the problems of the file behind it; one report is enough.
    for file in input.env_files.iter().filter(|file| !file.is_link()) {
        file_findings(file, input, &mut findings);
        if !file.is_example() {
            for entry in file.document.unique_entries() {
                value_findings(file, entry, input.now, &mut findings);
            }
        }
    }
    same_secret_findings(input.env_files, &mut findings);
    example_findings(input, &mut findings);
    unused_findings(input, &mut findings);
    sort(&mut findings);
    findings
}

/// Sorts findings by severity, kind, file, variable and line.
pub fn sort(findings: &mut [Finding]) {
    findings.sort_by(|left, right| sort_key(left).cmp(&sort_key(right)));
}

fn sort_key(finding: &Finding) -> (Severity, &str, &str, &str, usize) {
    (
        finding.severity,
        finding.kind.as_str(),
        finding.file.as_deref().unwrap_or_default(),
        finding.variable.as_deref().unwrap_or_default(),
        finding.line.unwrap_or_default(),
    )
}

/// Whether a value must stay secret: a provider rule says so, a generic secret shape matched
/// (private key, JWT, URL with a password), or the name says so.
pub fn is_secret_like(name: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let rules = rules();
    match rules.provider_rule(name, value) {
        Some(rule) => rule.is_secret(),
        None => rules.is_secret_value(name, value) || rules.is_secret_name(name),
    }
}

/// Whether a value must not reach the browser. Keys meant for browsers (publishable keys,
/// Firebase web keys) are fine.
pub fn is_public_secret(name: &str, value: &str) -> bool {
    let rules = rules();
    match rules.provider_rule(name, value) {
        Some(rule) => rule.severity <= Severity::High,
        None => rules.is_secret_value(name, value) || rules.is_secret_name(name),
    }
}

/// Whether the system, a platform or a tool sets the variable, so that it does not belong in
/// `.env.example`. See [`automatic::set_by`].
pub fn is_builtin(name: &str) -> bool {
    automatic::set_by(name).is_some()
}

fn file_findings(file: &EnvFile, input: &FindingInput<'_>, findings: &mut Vec<Finding>) {
    let path = file.path.as_str();
    for issue in &file.document.issues {
        if issue.severity != parser::Severity::Error {
            continue;
        }
        let new = |title: String, fix: &str| {
            let detail = issue.message.clone();
            let finding = Finding::new(FindingKind::InvalidLine, Severity::Medium, title, detail);
            finding.file(path).line(issue.line).fix(fix)
        };
        let mut keys = file.document.key_texts.iter();
        let key = keys.find(|text| text.line == issue.line);
        findings.push(match key.and_then(|text| text.key.as_deref()) {
            Some(name) => new(
                format!("{name} in {path} is a key without quotes"),
                "Put a double quote before -----BEGIN and one behind the END line.",
            )
            .variable(name),
            None => new(
                format!("Line {} of {path} cannot be parsed", issue.line),
                "Use KEY=value, quote values that contain spaces or #, and close quotes.",
            ),
        });
    }
    for key in &file.document.duplicate_keys {
        let entries = &file.document.entries;
        let count = entries.iter().filter(|entry| entry.key == *key).count();
        let line = file.document.get(key).map_or(1, |entry| entry.line);
        let title = format!("{key} is set {count} times in {path}");
        let detail = format!("The one on line {line} wins; the others are ignored.");
        let finding = Finding::new(FindingKind::DuplicateKey, Severity::Low, title, detail);
        let fix = "Keep one assignment.";
        findings.push(finding.variable(key).file(path).line(line).fix(fix));
    }
    if file.is_example() {
        return;
    }
    if file.tracked {
        let has_secrets = file
            .document
            .unique_entries()
            .iter()
            .any(|entry| is_secret_like(&entry.key, &entry.value));
        let severity = if has_secrets {
            Severity::Critical
        } else {
            Severity::High
        };
        let title = format!("{path} is committed to git");
        let detail = "Everyone with access to the repository, and its history, can read it.";
        let fix = "Remove it from git, add it to .gitignore and rotate every secret in it.";
        let kind = FindingKind::CommittedEnvFile;
        let finding = Finding::new(kind, severity, title, detail.into());
        let command = format!("git rm --cached {path}");
        findings.push(finding.file(path).fix(fix).command(command));
    } else if input.in_git_repo && !file.gitignored {
        let title = format!("{path} is not ignored by git");
        let detail = "One `git add .` away from being committed.";
        let fix = "Add it to .gitignore.";
        let severity = Severity::Medium;
        let kind = FindingKind::CommittedEnvFile;
        let finding = Finding::new(kind, severity, title, detail.into());
        let command = format!("echo '{path}' >> .gitignore");
        findings.push(finding.file(path).fix(fix).command(command));
    }
}

fn value_findings(file: &EnvFile, entry: &Entry, now: i64, findings: &mut Vec<Finding>) {
    let name = entry.key.as_str();
    let value = entry.value.as_str();
    let path = file.path.as_str();
    if value.is_empty() {
        return;
    }
    let rules = rules();
    let located = |finding: Finding| finding.variable(name).file(path).line(entry.line);
    if rules.is_weak_value(value) && rules.is_secret_name(name) {
        let title = format!("{name} in {path} is a placeholder");
        let detail = "Well-known values like this are the first thing attackers try.";
        let kind = FindingKind::WeakValue;
        let finding = Finding::new(kind, Severity::Medium, title, detail.into());
        let fix = "Generate a random value.";
        findings.push(located(finding).fix(fix).command("openssl rand -base64 32"));
    }
    let shape = shape(name, value);
    let development = DEVELOPMENT_ENVIRONMENTS.contains(&file.environment.as_str());
    if shape.mode == Some(KeyMode::Live) && development {
        let provider = shape.provider.as_deref().unwrap_or("provider");
        let title = format!("Live {provider} key in {path}");
        let detail = format!(
            "{name} holds a live key in a {} env file. Use a test key so mistakes during \
             development do not touch real data.",
            file.environment
        );
        let finding = Finding::new(FindingKind::LiveKeyInDev, Severity::High, title, detail);
        let fix = "Use a test key here and keep live keys in production secrets.";
        findings.push(located(finding).fix(fix));
    }
    let expires_at = shape.expires_at.as_deref().unwrap_or_default();
    if let Some(severity) = expiry_severity(expires_at, now) {
        let state = if severity == Severity::High {
            "has expired"
        } else {
            "expires soon"
        };
        let title = format!("{name} in {path} {state}");
        let detail = format!("It expires at {expires_at}.");
        let finding = Finding::new(FindingKind::Expiring, severity, title, detail);
        findings.push(located(finding).fix("Issue a new one and replace it."));
    }
    let prefix = rules
        .public_prefix(name)
        .map(|prefix| prefix.prefix.as_str());
    if let Some(prefix) = prefix.filter(|_| is_public_secret(name, value)) {
        let title = format!("{name} is a secret with a public prefix");
        let detail = format!(
            "{prefix} variables are bundled into client code, so anyone can read this value \
             in the browser."
        );
        let finding = Finding::new(FindingKind::PublicSecret, Severity::Critical, title, detail);
        let fix = format!("Drop {prefix}, use it on the server only, then rotate it.");
        findings.push(located(finding).fix(fix));
    }
}

/// `High` when `expires_at` (ISO 8601) is past, `Medium` when it is within
/// [`EXPIRY_WARNING_DAYS`].
fn expiry_severity(expires_at: &str, now: i64) -> Option<Severity> {
    if expires_at.is_empty() {
        None
    } else if expires_at <= iso_from_unix(now).as_str() {
        Some(Severity::High)
    } else if expires_at <= iso_from_unix(now + EXPIRY_WARNING_DAYS * 86_400).as_str() {
        Some(Severity::Medium)
    } else {
        None
    }
}

/// Environments and files that hold one value, keyed by the value.
type ValueGroups<'a> = BTreeMap<&'a str, (BTreeSet<&'a str>, Vec<&'a str>)>;

/// Development and production sharing a secret value.
fn same_secret_findings(env_files: &[EnvFile], findings: &mut Vec<Finding>) {
    let rules = rules();
    // name -> value -> (environments, files). Values stay in memory only.
    let mut groups: BTreeMap<&str, ValueGroups<'_>> = BTreeMap::new();
    let real_files = env_files
        .iter()
        .filter(|file| !file.is_example() && !file.is_link());
    for file in real_files {
        let environment = match file.environment.as_str() {
            "default" | "local" => "development",
            other => other,
        };
        for entry in file.document.unique_entries() {
            let (name, value) = (entry.key.as_str(), entry.value.as_str());
            if !is_secret_like(name, value) || rules.is_weak_value(value) {
                continue;
            }
            let group = groups.entry(name).or_default().entry(value).or_default();
            group.0.insert(environment);
            group.1.push(file.path.as_str());
        }
    }
    for (name, values) in groups {
        for (environments, files) in values.into_values() {
            if environments.len() < 2 {
                continue;
            }
            let title = format!("{name} has the same value in {}", files.join(" and "));
            let detail = "A leaked development value would also unlock production.";
            let severity = Severity::High;
            let kind = FindingKind::SameSecretAcrossEnvs;
            let finding = Finding::new(kind, severity, title, detail.into());
            let fix = "Generate a separate value for each environment.";
            let last = files.last().copied().unwrap_or_default();
            findings.push(finding.variable(name).file(last).fix(fix));
        }
    }
}

/// Variables that code or env files need but `.env.example` does not list.
fn example_findings(input: &FindingInput<'_>, findings: &mut Vec<Finding>) {
    let mut needed: BTreeSet<&str> = input
        .usages
        .iter()
        .filter(|usage| usage.language != "github-actions")
        .map(|usage| usage.variable.as_str())
        .collect();
    for file in input.env_files.iter().filter(|file| !file.is_example()) {
        needed.extend(file.document.keys());
    }
    needed.retain(|name| !is_builtin(name));
    if needed.is_empty() {
        return;
    }
    let Some(example) = main_example(input.env_files) else {
        let title = "No .env.example".to_owned();
        let detail = format!(
            "The project uses {} variables but does not list them for new contributors.",
            needed.len()
        );
        let finding = Finding::new(FindingKind::MissingInExample, Severity::Low, title, detail);
        let fix = "Create .env.example with every variable name and safe placeholder values.";
        findings.push(finding.fix(fix));
        return;
    };
    let documented: BTreeSet<&str> = input
        .env_files
        .iter()
        .filter(|file| file.is_example())
        .flat_map(|file| file.document.keys())
        .collect();
    let path = example.path.as_str();
    for name in needed.difference(&documented) {
        let title = format!("{name} is missing from {path}");
        let detail = "It is used or set, but new contributors will not know they need it.";
        let kind = FindingKind::MissingInExample;
        let finding = Finding::new(kind, Severity::Low, title, detail.into());
        let fix = format!("Add `{name}=` to {path}.");
        findings.push(finding.variable(name).file(path).fix(fix));
    }
}

/// Variables set in env files that nothing reads.
fn unused_findings(input: &FindingInput<'_>, findings: &mut Vec<Finding>) {
    if input.usages.is_empty() {
        return;
    }
    let used: BTreeSet<&str> = input
        .usages
        .iter()
        .map(|usage| usage.variable.as_str())
        .collect();
    let mut reported = BTreeSet::new();
    for file in input.env_files.iter().filter(|file| !file.is_example()) {
        for entry in file.document.unique_entries() {
            let name = entry.key.as_str();
            if used.contains(name) || is_builtin(name) || !reported.insert(name) {
                continue;
            }
            let title = format!("{name} is never read");
            let detail = "No code or config in the project mentions it.";
            let finding = Finding::new(FindingKind::Unused, Severity::Info, title, detail.into());
            let finding = finding.variable(name).file(&file.path).line(entry.line);
            let fix = "Remove it if nothing outside this project needs it.";
            findings.push(finding.fix(fix));
        }
    }
}

/// Score from findings: 100 minus 25 per critical, 12 per high, 5 per medium and 2 per low.
pub fn score(findings: &[Finding]) -> Score {
    let penalty: u32 = findings
        .iter()
        .map(|finding| match finding.severity {
            Severity::Critical => 25,
            Severity::High => 12,
            Severity::Medium => 5,
            Severity::Low => 2,
            Severity::Info => 0,
        })
        .sum();
    let value = u8::try_from(100_u32.saturating_sub(penalty)).unwrap_or(0);
    Score::from_value(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envfiles::environment_of;
    use crate::parser::parse;
    use crate::report::Grade;
    use crate::scanner::UsageContext;

    fn env_file(path: &str, text: &str) -> EnvFile {
        let file_name = path.rsplit('/').next().unwrap();
        EnvFile {
            path: path.to_owned(),
            environment: environment_of(file_name),
            link_to: None,
            document: parse(text),
            gitignored: true,
            tracked: false,
        }
    }

    fn usage(variable: &str) -> Usage {
        Usage {
            variable: variable.to_owned(),
            file: "src/app.ts".to_owned(),
            line: 1,
            language: "typescript".to_owned(),
            context: UsageContext::Server,
        }
    }

    fn kinds(findings: &[Finding]) -> Vec<(FindingKind, Option<&str>)> {
        findings
            .iter()
            .map(|finding| (finding.kind, finding.variable.as_deref()))
            .collect()
    }

    fn compute_for(files: &[EnvFile], usages: &[Usage]) -> Vec<Finding> {
        let input = FindingInput {
            env_files: files,
            usages,
            in_git_repo: true,
            now: 1_700_000_000,
        };
        compute(&input)
    }

    fn has(findings: &[Finding], kind: FindingKind, variable: &str) -> bool {
        kinds(findings).contains(&(kind, Some(variable)))
    }

    #[test]
    fn finds_file_problems() {
        let mut env = env_file(".env", "A=1\nA=2\nnot a line\n");
        env.gitignored = false;
        let findings = compute_for(&[env], &[usage("A")]);
        let found = kinds(&findings);
        assert!(found.contains(&(FindingKind::DuplicateKey, Some("A"))));
        assert!(found.contains(&(FindingKind::InvalidLine, None)));
        assert!(found.contains(&(FindingKind::CommittedEnvFile, None)));
        assert!(found.contains(&(FindingKind::MissingInExample, None)));
        let ids: Vec<&str> = findings.iter().map(|finding| finding.id.as_str()).collect();
        assert!(ids.contains(&"duplicate-key:.env:A:2"));
        assert!(ids.contains(&"invalid-line:.env:3"));
    }

    #[test]
    fn says_that_a_key_needs_quotes() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let text = format!("A=1\nTLS_KEY={begin}\nMIIE\ndGFpbA==\n{end}\nB=2\n");
        let env = env_file(".env", &text);
        let findings = compute_for(&[env], &[]);
        let mut broken = findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::InvalidLine);
        let finding = broken.next().unwrap();
        assert_eq!(finding.id, "invalid-line:.env:TLS_KEY:2");
        assert_eq!(finding.title, "TLS_KEY in .env is a key without quotes");
        assert!(finding.fix.as_ref().unwrap().contains("quote"));
        assert!(broken.next().is_none());
        let shown = serde_json::to_string(&findings).unwrap();
        assert!(
            !shown.contains("MIIE") && !shown.contains("dGFpbA"),
            "{shown}"
        );
    }

    #[test]
    fn a_linked_file_is_reported_once() {
        let env = env_file(".env", "A=1\nA=2\n");
        let mut link = env_file("apps/web/.env", "A=1\nA=2\n");
        link.link_to = Some(".env".to_owned());
        link.tracked = true;
        let findings = compute_for(&[env, link], &[usage("A")]);
        let duplicates = findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::DuplicateKey);
        assert_eq!(duplicates.count(), 1);
        let committed = FindingKind::CommittedEnvFile;
        assert!(findings.iter().all(|finding| finding.kind != committed));
    }

    #[test]
    fn committed_files_with_secrets_are_critical() {
        let text = format!("SESSION_SECRET={}\n", "ab".repeat(16));
        let mut env = env_file(".env", &text);
        env.tracked = true;
        let findings = compute_for(&[env], &[]);
        assert_eq!(findings[0].kind, FindingKind::CommittedEnvFile);
        assert_eq!(findings[0].severity, Severity::Critical);
        let command = findings[0].command.as_deref();
        assert_eq!(command, Some("git rm --cached .env"));
    }

    #[test]
    fn finds_value_problems() {
        let live = format!("STRIPE_SECRET_KEY=sk_live_{}\n", "x".repeat(24));
        let weak = "SESSION_SECRET=changeme\n";
        let public = "NEXT_PUBLIC_TOKEN=abcabcabcabc\n";
        let text = format!("{live}{weak}{public}");
        let local = compute_for(&[env_file(".env.local", &text)], &[]);
        assert!(has(&local, FindingKind::LiveKeyInDev, "STRIPE_SECRET_KEY"));
        assert!(has(&local, FindingKind::WeakValue, "SESSION_SECRET"));
        assert!(has(&local, FindingKind::PublicSecret, "NEXT_PUBLIC_TOKEN"));
        let production = compute_for(&[env_file(".env.production", &text)], &[]);
        let kind = FindingKind::LiveKeyInDev;
        assert!(!has(&production, kind, "STRIPE_SECRET_KEY"));
    }

    #[test]
    fn publishable_keys_may_be_public() {
        let text = format!("NEXT_PUBLIC_STRIPE_KEY=pk_live_{}\n", "x".repeat(24));
        let findings = compute_for(&[env_file(".env", &text)], &[]);
        let kind = FindingKind::PublicSecret;
        assert!(!has(&findings, kind, "NEXT_PUBLIC_STRIPE_KEY"));
    }

    #[test]
    fn finds_expiring_tokens() {
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let token = |exp: i64| {
            let header = engine.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
            let payload = engine.encode(format!("{{\"exp\":{exp}}}"));
            format!("{header}.{payload}.sig")
        };
        let now = 1_700_000_000;
        let text = format!(
            "OLD_TOKEN={}\nSOON_TOKEN={}\nLATER_TOKEN={}\n",
            token(now - 10),
            token(now + 86_400),
            token(now + 365 * 86_400)
        );
        let findings = compute_for(&[env_file(".env.production", &text)], &[]);
        let expiring: Vec<(&str, Severity)> = findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::Expiring)
            .map(|f| (f.variable.as_deref().unwrap(), f.severity))
            .collect();
        let expected = [
            ("OLD_TOKEN", Severity::High),
            ("SOON_TOKEN", Severity::Medium),
        ];
        assert_eq!(expiring, expected);
    }

    #[test]
    fn finds_shared_secrets_across_environments() {
        let shared = format!("SIGNING_KEY={}\n", "ab12".repeat(8));
        let files = [
            env_file(".env", &shared),
            env_file(".env.local", &shared),
            env_file(".env.production", &shared),
            env_file(".env.example", &shared),
        ];
        let findings = compute_for(&files, &[]);
        let shared: Vec<&Finding> = findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::SameSecretAcrossEnvs)
            .collect();
        assert_eq!(shared.len(), 1);
        let title = "SIGNING_KEY has the same value in .env and .env.local and .env.production";
        assert_eq!(shared[0].title, title);
        let local_only = compute_for(&files[..2], &[]);
        let kind = FindingKind::SameSecretAcrossEnvs;
        assert!(!has(&local_only, kind, "SIGNING_KEY"));
    }

    #[test]
    fn compares_with_the_example() {
        let files = [
            env_file(".env", "A=1\nB=2\nNODE_ENV=development\n"),
            env_file(".env.example", "A=\n"),
        ];
        let usages = [usage("A"), usage("C"), usage("GITHUB_SHA")];
        let findings = compute_for(&files, &usages);
        let missing = FindingKind::MissingInExample;
        assert!(has(&findings, missing, "B"));
        assert!(has(&findings, missing, "C"));
        assert!(!has(&findings, missing, "A"));
        assert!(!has(&findings, missing, "NODE_ENV"));
        assert!(has(&findings, FindingKind::Unused, "B"));
        assert!(!has(&findings, FindingKind::Unused, "A"));
    }

    #[test]
    fn scores_findings() {
        assert_eq!(score(&[]).value, 100);
        assert_eq!(score(&[]).grade, Grade::A);
        let critical = Finding::new(
            FindingKind::PublicSecret,
            Severity::Critical,
            String::new(),
            String::new(),
        );
        let many = vec![critical; 5];
        assert_eq!(score(&many).value, 0);
        assert_eq!(score(&many).grade, Grade::F);
        let kind = serde_json::to_string(&FindingKind::SameSecretAcrossEnvs).unwrap();
        assert_eq!(kind, "\"same-secret-across-envs\"");
    }
}
