//! Findings about env files and usages, and the score they add up to.
//!
//! Findings name variables and files but never contain values.

mod facts;
mod score;
mod values;

use serde::{Deserialize, Serialize};

pub use self::facts::{Fact, Facts};
pub use self::score::{Totals, score};
pub use self::values::{
    EXPIRY_WARNING_DAYS, is_builtin, is_public_secret, is_secret_like, is_shared_by_design,
    place_for_secrets,
};
use crate::rules::Severity;

/// Environments that other people use. A value from development must not work there.
const DEPLOYED_ENVIRONMENTS: &[&str] = &["preview", "production", "staging"];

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
    NeededNotSet,
    Misspelled,
    MissingInTurbo,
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
            Self::NeededNotSet => "needed-not-set",
            Self::Misspelled => "misspelled",
            Self::MissingInTurbo => "missing-in-turbo",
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
    /// Variables concerned, when there are several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<String>,
    /// Folders of the apps it is about, `.` for the root. Empty when there is only one app, or
    /// when it is not about an app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<String>,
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
            variables: Vec::new(),
            apps: Vec::new(),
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

/// `1 name`, `3 names`.
fn plural(count: usize, noun: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{end}")
}
