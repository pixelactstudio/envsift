//! Report model (`packages/rules/report.schema.json`) and [`ReportBuilder`].
//!
//! A report holds names, shapes and salted fingerprints. It never holds a value: the builder
//! reads values only to describe and fingerprint them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::envfiles::{EnvFile, EnvFilesError, discover, in_git_repo};
use crate::findings::{self, Finding, FindingInput, is_secret_like};
use crate::fingerprint::{FingerprintError, Fingerprinter};
use crate::frameworks;
use crate::parser::Entry;
use crate::project;
use crate::rules::rules;
use crate::scanner::{ScanError, ScanOptions, Usage, UsageContext, scan};
use crate::shape::{Shape, shape};
use crate::time::{iso_from_unix, now_unix};

/// Report format version written by this crate.
pub const SCHEMA_VERSION: u32 = 1;

/// Raw `packages/rules/report.schema.json`.
pub const REPORT_SCHEMA_JSON: &str = include_str!("../../../packages/rules/report.schema.json");

/// Letter grade derived from the score.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Grade {
    A,
    B,
    C,
    D,
    F,
}

impl Grade {
    /// The letter.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::F => "F",
        }
    }
}

/// Overall score of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Score {
    /// 0 to 100.
    pub value: u8,
    /// Letter grade.
    pub grade: Grade,
}

impl Score {
    /// The score for a value from 0 to 100: A from 90, B from 80, C from 70, D from 55.
    pub fn from_value(value: u8) -> Self {
        let value = value.min(100);
        let grade = match value {
            90.. => Grade::A,
            80..=89 => Grade::B,
            70..=79 => Grade::C,
            55..=69 => Grade::D,
            _ => Grade::F,
        };
        Self { value, grade }
    }
}

/// The tool that wrote a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    /// Always `envsift`.
    pub name: String,
    /// Version of the tool.
    pub version: String,
}

/// The scanned project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// Name from the manifest or the folder.
    pub name: String,
    /// Always `.`: paths in the report are relative to the project root.
    pub root: String,
    /// Detected framework ids.
    pub frameworks: Vec<String>,
    /// Detected package managers.
    pub package_managers: Vec<String>,
}

/// One env file, without its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvFileSummary {
    /// Path relative to the root.
    pub path: String,
    /// Environment from the file name.
    pub environment: String,
    /// Number of distinct variables.
    pub variables: usize,
    /// Whether git ignores the file.
    pub gitignored: bool,
    /// Whether git tracks the file.
    pub tracked: bool,
}

impl From<&EnvFile> for EnvFileSummary {
    fn from(file: &EnvFile) -> Self {
        Self {
            path: file.path.clone(),
            environment: file.environment.clone(),
            variables: file.variable_count(),
            gitignored: file.gitignored,
            tracked: file.tracked,
        }
    }
}

/// What one env file says about one variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerFile {
    /// Whether the file sets the variable.
    pub present: bool,
    /// Salted fingerprint of a non-empty value; equal values have equal fingerprints within
    /// one report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Shape of the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<Shape>,
    /// Line of the winning assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

/// One usage in code or config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariableUsage {
    /// File relative to the root.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// Language or file kind.
    pub language: String,
    /// Where the code runs.
    pub context: UsageContext,
}

impl From<&Usage> for VariableUsage {
    fn from(usage: &Usage) -> Self {
        Self {
            file: usage.file.clone(),
            line: usage.line,
            language: usage.language.clone(),
            context: usage.context,
        }
    }
}

/// Everything known about one variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Variable {
    /// Variable name.
    pub name: String,
    /// Keyed by env file path; every env file of the report appears.
    pub per_file: BTreeMap<String, PerFile>,
    /// Usages in code and config.
    pub usages: Vec<VariableUsage>,
    /// Whether a framework exposes it to client code.
    pub public: bool,
    /// Whether it looks like it holds a secret.
    pub secret_like: bool,
}

/// Runtime trace section (`envsift trace`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    /// Env files loaded at runtime.
    pub loads: Vec<TraceLoad>,
    /// Variables read at runtime.
    pub reads: Vec<TraceRead>,
}

/// One env file load seen at runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceLoad {
    /// File relative to the root.
    pub file: String,
    /// Library that loaded it.
    pub loader: String,
    /// Number of variables it set.
    pub variables: usize,
    /// Variables it overrode.
    pub overrides: Vec<String>,
}

/// Reads of one variable seen at runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceRead {
    /// Variable name.
    pub variable: String,
    /// `app` or the package that read it.
    pub by: String,
    /// Number of reads.
    pub count: usize,
}

/// Team mode section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    /// Shared environments.
    pub environments: Vec<TeamEnvironment>,
}

/// One shared environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamEnvironment {
    /// Environment name.
    pub name: String,
    /// GitHub users with access.
    pub members: Vec<String>,
    /// Number of variables.
    pub variables: usize,
}

/// Machine exposure section (`envsift exposed`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// Secrets found on the machine.
    pub findings: Vec<MachineFinding>,
}

/// One secret found on the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineFinding {
    /// Where it was found, for example a shell history file.
    pub location: String,
    /// What was found.
    pub kind: String,
    /// Provider of the secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Salted fingerprint.
    pub fingerprint: String,
    /// Severity name.
    pub severity: String,
}

/// The report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// Always [`SCHEMA_VERSION`].
    pub schema_version: u32,
    /// ISO 8601 UTC time of the scan.
    pub generated_at: String,
    /// The tool that wrote it.
    pub tool: Tool,
    /// The project.
    pub project: Project,
    /// Env files, sorted by path.
    pub env_files: Vec<EnvFileSummary>,
    /// Variables, sorted by name.
    pub variables: Vec<Variable>,
    /// Findings, most severe first.
    pub findings: Vec<Finding>,
    /// Runtime trace, when one was merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<Trace>,
    /// Team mode, when the project uses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<Team>,
    /// Machine exposure, when it was merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Machine>,
    /// Score from the findings.
    pub score: Score,
}

impl Report {
    /// Sorts the findings and computes the score again, after findings were added.
    pub fn recompute_score(&mut self) {
        findings::sort(&mut self.findings);
        self.score = findings::score(&self.findings);
    }

    /// The variable with this name.
    pub fn variable(&self, name: &str) -> Option<&Variable> {
        self.variables.iter().find(|variable| variable.name == name)
    }
}

/// Errors from [`ReportBuilder::build`].
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// Env files could not be read.
    #[error(transparent)]
    EnvFiles(#[from] EnvFilesError),
    /// The project could not be scanned.
    #[error(transparent)]
    Scan(#[from] ScanError),
    /// No random salt for fingerprints.
    #[error(transparent)]
    Fingerprint(#[from] FingerprintError),
}

/// Builds a [`Report`] for a project.
#[derive(Debug)]
pub struct ReportBuilder {
    root: PathBuf,
    tool_version: String,
    scan_options: ScanOptions,
    fingerprinter: Option<Fingerprinter>,
    now: Option<i64>,
    trace: Option<Trace>,
    team: Option<Team>,
    machine: Option<Machine>,
    extra_findings: Vec<Finding>,
}

impl ReportBuilder {
    /// A builder for the project at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            tool_version: env!("CARGO_PKG_VERSION").to_owned(),
            scan_options: ScanOptions::default(),
            fingerprinter: None,
            now: None,
            trace: None,
            team: None,
            machine: None,
            extra_findings: Vec::new(),
        }
    }

    /// Version written in `tool.version` (defaults to this crate's version).
    #[must_use]
    pub fn tool_version(mut self, version: impl Into<String>) -> Self {
        self.tool_version = version.into();
        self
    }

    /// Scanner options.
    #[must_use]
    pub fn scan_options(mut self, options: ScanOptions) -> Self {
        self.scan_options = options;
        self
    }

    /// Fingerprinter to use; a random salt is drawn when none is given.
    #[must_use]
    pub fn fingerprinter(mut self, fingerprinter: Fingerprinter) -> Self {
        self.fingerprinter = Some(fingerprinter);
        self
    }

    /// Fixed time in Unix seconds, for reproducible reports.
    #[must_use]
    pub fn now(mut self, unix_seconds: i64) -> Self {
        self.now = Some(unix_seconds);
        self
    }

    /// Runtime trace to merge.
    #[must_use]
    pub fn trace(mut self, trace: Trace) -> Self {
        self.trace = Some(trace);
        self
    }

    /// Team section to include.
    #[must_use]
    pub fn team(mut self, team: Team) -> Self {
        self.team = Some(team);
        self
    }

    /// Machine exposure section to merge.
    #[must_use]
    pub fn machine(mut self, machine: Machine) -> Self {
        self.machine = Some(machine);
        self
    }

    /// Findings from other sources (trace, machine scan) to merge and score.
    #[must_use]
    pub fn findings(mut self, findings: Vec<Finding>) -> Self {
        self.extra_findings.extend(findings);
        self
    }

    /// Scans the project and builds the report.
    pub fn build(self) -> Result<Report, ReportError> {
        let root = self.root.as_path();
        let env_files = discover(root)?;
        let scanned = scan(root, &self.scan_options)?;
        let fingerprinter = match self.fingerprinter {
            Some(fingerprinter) => fingerprinter,
            None => Fingerprinter::new()?,
        };
        let now = self.now.unwrap_or_else(now_unix);
        let input = FindingInput {
            env_files: &env_files,
            usages: &scanned.usages,
            in_git_repo: in_git_repo(root),
            now,
        };
        let mut findings = findings::compute(&input);
        findings.extend(self.extra_findings);
        let frameworks = frameworks::detect(root)
            .into_iter()
            .map(|framework| framework.id.clone())
            .collect();
        let mut report = Report {
            schema_version: SCHEMA_VERSION,
            generated_at: iso_from_unix(now),
            tool: Tool {
                name: "envsift".to_owned(),
                version: self.tool_version,
            },
            project: Project {
                name: project::name(root),
                root: ".".to_owned(),
                frameworks,
                package_managers: project::package_managers(root),
            },
            env_files: env_files.iter().map(EnvFileSummary::from).collect(),
            variables: variables(&env_files, &scanned.usages, &fingerprinter),
            findings,
            trace: self.trace,
            team: self.team,
            machine: self.machine,
            score: Score::from_value(100),
        };
        report.recompute_score();
        Ok(report)
    }
}

/// Every variable set in an env file or used in code, sorted by name.
fn variables(
    env_files: &[EnvFile],
    usages: &[Usage],
    fingerprinter: &Fingerprinter,
) -> Vec<Variable> {
    // Index usages and entries by name once; looking them up per name is quadratic and shows
    // on large projects.
    let mut usages_by_name: BTreeMap<&str, Vec<VariableUsage>> = BTreeMap::new();
    for usage in usages {
        usages_by_name
            .entry(usage.variable.as_str())
            .or_default()
            .push(VariableUsage::from(usage));
    }
    let entries_by_file: Vec<HashMap<&str, &Entry>> = env_files
        .iter()
        .map(|file| {
            file.document
                .unique_entries()
                .into_iter()
                .map(|entry| (entry.key.as_str(), entry))
                .collect()
        })
        .collect();
    let mut names: BTreeSet<&str> = usages_by_name.keys().copied().collect();
    for entries in &entries_by_file {
        names.extend(entries.keys().copied());
    }
    let rules = rules();
    let mut variables = Vec::with_capacity(names.len());
    for name in names {
        let mut secret_like = rules.is_secret_name(name);
        let mut per_file = BTreeMap::new();
        for (file, entries) in env_files.iter().zip(&entries_by_file) {
            let entry = entries.get(name).copied();
            secret_like |= entry.is_some_and(|entry| is_secret_like(name, &entry.value));
            per_file.insert(file.path.clone(), describe(name, entry, fingerprinter));
        }
        let used = usages_by_name.remove(name).unwrap_or_default();
        variables.push(Variable {
            name: name.to_owned(),
            per_file,
            usages: used,
            public: rules.public_prefix(name).is_some(),
            secret_like,
        });
    }
    variables
}

/// What the report says about one assignment: its shape and fingerprint, never the value.
fn describe(name: &str, entry: Option<&Entry>, fingerprinter: &Fingerprinter) -> PerFile {
    let Some(entry) = entry else {
        return PerFile {
            present: false,
            fingerprint: None,
            shape: None,
            line: None,
        };
    };
    let value = entry.value.as_str();
    let fingerprint = (!value.is_empty()).then(|| fingerprinter.fingerprint(value));
    PerFile {
        present: true,
        fingerprint,
        shape: Some(shape(name, value)),
        line: Some(entry.line),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    fn sample_report(root: &Path) -> Report {
        ReportBuilder::new(root)
            .tool_version("0.0.0-test")
            .fingerprinter(Fingerprinter::with_salt(&[7; 32]))
            .now(1_700_000_000)
            .build()
            .unwrap()
    }

    #[test]
    fn schema_matches_version() {
        let schema: serde_json::Value = serde_json::from_str(REPORT_SCHEMA_JSON).unwrap();
        let version = &schema["properties"]["schemaVersion"]["const"];
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn grades_scores() {
        let grades: Vec<Grade> = [100, 90, 89, 80, 79, 70, 69, 55, 54, 0]
            .into_iter()
            .map(|value| Score::from_value(value).grade)
            .collect();
        let expected = [
            Grade::A,
            Grade::A,
            Grade::B,
            Grade::B,
            Grade::C,
            Grade::C,
            Grade::D,
            Grade::D,
            Grade::F,
            Grade::F,
        ];
        assert_eq!(grades, expected);
        assert_eq!(Score::from_value(250).value, 100);
        assert_eq!(Grade::B.as_str(), "B");
    }

    #[test]
    fn builds_a_report_without_values() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let secret = "q".repeat(40);
        let env = format!("API_TOKEN={secret}\nSHARED=same\nEMPTY=\n");
        write(root, ".env", &env);
        write(root, ".env.production", "SHARED=same\n");
        write(root, ".env.example", "API_TOKEN=\n");
        let package = r#"{"name":"demo","dependencies":{"next":"15"}}"#;
        write(root, "package.json", package);
        let code = "process.env.API_TOKEN\nprocess.env.UNSET\n";
        write(root, "src/app.ts", code);

        let report = sample_report(root);
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains(&secret));

        assert_eq!(report.schema_version, 1);
        assert_eq!(report.generated_at, "2023-11-14T22:13:20Z");
        assert_eq!(report.project.name, "demo");
        assert_eq!(report.project.frameworks, ["next"]);
        assert_eq!(report.env_files.len(), 3);

        let names: Vec<&str> = report.variables.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["API_TOKEN", "EMPTY", "SHARED", "UNSET"]);
        let token = report.variable("API_TOKEN").unwrap();
        assert!(token.secret_like);
        assert_eq!(token.usages.len(), 1);
        let in_env = &token.per_file[".env"];
        assert_eq!(in_env.line, Some(1));
        assert_eq!(in_env.shape.as_ref().unwrap().length, 40);
        assert!(!token.per_file[".env.production"].present);

        let shared = report.variable("SHARED").unwrap();
        let base = shared.per_file[".env"].fingerprint.as_deref();
        let production = shared.per_file[".env.production"].fingerprint.as_deref();
        assert_eq!(base, production);
        assert!(base.is_some_and(crate::fingerprint::is_fingerprint));
        let empty = &report.variable("EMPTY").unwrap().per_file[".env"];
        assert_eq!(empty.fingerprint, None);

        let unset = report.variable("UNSET").unwrap();
        assert_eq!(unset.per_file.len(), 3);
        let id = "missing-in-example:.env.example:UNSET";
        assert!(report.findings.iter().any(|finding| finding.id == id));
    }

    #[test]
    fn report_json_uses_schema_names() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".env", "NEXT_PUBLIC_URL=https://example.test\n");
        let report = sample_report(dir.path());
        let value = serde_json::to_value(&report).unwrap();
        let object = value.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let expected = [
            "envFiles",
            "findings",
            "generatedAt",
            "project",
            "schemaVersion",
            "score",
            "tool",
            "variables",
        ];
        assert_eq!(keys, expected);
        let variable = &value["variables"][0];
        assert_eq!(variable["public"], true);
        let shape = &variable["perFile"][".env"]["shape"];
        assert_eq!(shape["kind"], "url");
        assert_eq!(shape["host"], "example.test");
        assert_eq!(value["project"]["root"], ".");
    }

    #[test]
    fn merges_extra_sections() {
        let dir = tempfile::tempdir().unwrap();
        let extra = Finding::new(
            findings::FindingKind::Exposed,
            crate::rules::Severity::High,
            "Token in shell history".to_owned(),
            "Found in ~/.bash_history.".to_owned(),
        );
        let report = ReportBuilder::new(dir.path())
            .fingerprinter(Fingerprinter::with_salt(&[1; 32]))
            .machine(Machine::default())
            .trace(Trace::default())
            .findings(vec![extra])
            .build()
            .unwrap();
        assert!(report.machine.is_some());
        assert!(report.trace.is_some());
        assert_eq!(report.score.value, 88);
    }
}
