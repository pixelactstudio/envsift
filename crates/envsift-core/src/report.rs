//! Report model (`packages/rules/report.schema.json`) and [`ReportBuilder`].
//!
//! A report holds names, shapes and salted fingerprints. It never holds a value: the builder
//! reads values only to describe and fingerprint them.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::envfiles::EnvFile;
use crate::findings::{self, Fact, Facts, Finding, FindingKind, is_secret_like};
use crate::fingerprint::{FingerprintError, Fingerprinter};
use crate::inventory::{AppSource, Inventory, Status, label};
use crate::parser::Entry;
use crate::project;
use crate::rules::{Severity, rules};
use crate::scanner::{Unreadable, Usage, UsageContext};
use crate::shape::{Shape, shape};
use crate::time::{iso_from_unix, now_unix};
use crate::workspace::{App, Workspace};

/// Report format version written by this crate. Reports of version 1 can still be read.
pub const SCHEMA_VERSION: u32 = 2;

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

/// A score and what it lost points for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Score {
    /// 0 to 100.
    pub value: u8,
    /// Letter grade.
    pub grade: Grade,
    /// What the missing points were lost for, most points first. Reports of version 1 do not say
    /// it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub losses: Vec<Loss>,
}

/// Points lost for one kind of problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loss {
    /// What the problem is.
    pub kind: FindingKind,
    /// How bad it is.
    pub severity: Severity,
    /// Points lost. Together they can be more than 100.
    pub points: u8,
    /// One line with the count, for example `3 names in no example file`.
    pub title: String,
    /// Ids of the findings.
    pub findings: Vec<String>,
    /// The command that solves all of them. Without one, each finding says what to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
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
        Self {
            value,
            grade,
            losses: Vec::new(),
        }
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

/// Whether an app can start with the env files on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Setup {
    /// There are env files, or the shell has the values.
    Ready,
    /// The code reads variables, and there is no env file with values yet, as in a fresh clone.
    NotSetUp,
}

/// One app or package that reads variables or loads env files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSummary {
    /// Folder, `.` for the root.
    pub app: String,
    /// Package name, else the folder name.
    pub name: String,
    /// Display name of its framework.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    /// Whether it runs by itself. False for libraries.
    pub is_app: bool,
    /// Whether it has its env files.
    pub setup: Setup,
    /// Env files it loads in development, the one that wins first.
    pub env_files: Vec<String>,
    /// The template that documents it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
    /// How many names its code reads.
    pub variables: usize,
    /// How many of them have no value, without those that the code can do without.
    pub without_value: usize,
    /// Score from the findings about it.
    pub score: Score,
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
    /// Whether it is a template. Reports of version 1 do not say it.
    #[serde(default)]
    pub example: bool,
}

impl From<&EnvFile> for EnvFileSummary {
    fn from(file: &EnvFile) -> Self {
        Self {
            path: file.path.clone(),
            environment: file.environment.clone(),
            variables: file.variable_count(),
            gitignored: file.gitignored,
            tracked: file.tracked,
            example: file.is_example(),
        }
    }
}

/// What one env file says about one variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerFile {
    /// Whether the file sets the variable. Reports of version 1 also have the files that do not.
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
    /// Whether it has a value where it is needed. Reports of version 1 do not say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// Whether the code can do without it, because of a schema or a default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// The apps that read it, with the assignment each of them gets.
    #[serde(default)]
    pub apps: Vec<AppSource>,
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
    /// What the search left out. `None` in a report of an older version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Skipped>,
    /// Secrets left out on purpose, from the ignore list. `None` when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored: Option<usize>,
}

/// What a search could not look at, so that silence is not taken for an answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    /// Files larger than their kind is read up to.
    pub too_large: usize,
    /// Files and folders this user may not read, and stores in a format that envsift cannot read.
    pub unreadable: usize,
    /// Whether a search stopped at its limit of files.
    pub cut_short: bool,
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
    /// [`SCHEMA_VERSION`], or 1 for older reports.
    pub schema_version: u32,
    /// ISO 8601 UTC time of the scan.
    pub generated_at: String,
    /// The tool that wrote it.
    pub tool: Tool,
    /// The project.
    pub project: Project,
    /// Whether there are env files with values. Reports of version 1 do not say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    /// The apps, sorted by folder.
    #[serde(default)]
    pub apps: Vec<AppSummary>,
    /// Env files, sorted by path.
    pub env_files: Vec<EnvFileSummary>,
    /// Variables, sorted by name.
    pub variables: Vec<Variable>,
    /// Findings, most severe first.
    pub findings: Vec<Finding>,
    /// Files and folders with code that could not be read, so names in them are missing.
    #[serde(default)]
    pub unreadable: Vec<Unreadable>,
    /// Runtime trace, when one was merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<Trace>,
    /// Team mode. Old reports may have it; new ones do not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<Team>,
    /// Machine exposure, when it was merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Machine>,
    /// Score from the findings.
    pub score: Score,
}

impl Report {
    /// The variable with this name.
    pub fn variable(&self, name: &str) -> Option<&Variable> {
        self.variables.iter().find(|variable| variable.name == name)
    }
}

fn never(_name: &str) -> bool {
    false
}

/// Builds a [`Report`] about a repository or one app of it.
pub struct ReportBuilder<'a> {
    inventory: &'a Inventory,
    app: Option<&'a App>,
    in_shell: &'a dyn Fn(&str) -> bool,
    fingerprinter: Option<Fingerprinter>,
    now: Option<i64>,
    trace: Option<Trace>,
    machine: Option<Machine>,
    extra_findings: Vec<Finding>,
}

impl<'a> ReportBuilder<'a> {
    /// A builder for everything in `inventory`.
    pub fn new(inventory: &'a Inventory) -> Self {
        Self {
            inventory,
            app: None,
            in_shell: &never,
            fingerprinter: None,
            now: None,
            trace: None,
            machine: None,
            extra_findings: Vec::new(),
        }
    }

    /// Looks at one app only.
    #[must_use]
    pub fn app(mut self, app: Option<&'a App>) -> Self {
        self.app = app;
        self
    }

    /// Says whether the shell has a variable, so that it does not count as missing.
    #[must_use]
    pub fn in_shell(mut self, in_shell: &'a dyn Fn(&str) -> bool) -> Self {
        self.in_shell = in_shell;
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

    /// Builds the report. Fails only without a random salt for the fingerprints.
    pub fn build(self) -> Result<Report, FingerprintError> {
        let inventory = self.inventory;
        let workspace = &inventory.workspace;
        let fingerprinter = match self.fingerprinter {
            Some(fingerprinter) => fingerprinter,
            None => Fingerprinter::new()?,
        };
        let now = self.now.unwrap_or_else(now_unix);
        let facts = Facts::new(inventory, self.app, self.in_shell);
        let mut findings = facts.findings(now);
        findings.extend(self.extra_findings);
        findings::sort(&mut findings);
        let apps = facts.apps();
        // With one app to look at, findings do not name it.
        let is_only = apps.len() == 1;
        let apps = apps.into_iter();
        let apps: Vec<AppSummary> = apps
            .map(|app| summary(&facts, app, &findings, is_only))
            .collect();
        let is_ready = |app: &AppSummary| app.setup == Setup::Ready && !app.env_files.is_empty();
        let is_waiting = apps.iter().any(|app| app.setup == Setup::NotSetUp);
        let setup = if is_waiting && !apps.iter().any(is_ready) {
            Setup::NotSetUp
        } else {
            Setup::Ready
        };
        let unreadable = inventory.unreadable.iter().filter(|it| {
            let owner = workspace.app_for_path(&it.file);
            owner.is_none_or(|owner| facts.runs(owner))
        });
        Ok(Report {
            schema_version: SCHEMA_VERSION,
            generated_at: iso_from_unix(now),
            tool: Tool {
                name: "envsift".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            project: Project {
                name: match self.app {
                    Some(app) => app.name.clone(),
                    None => project::name(&workspace.root),
                },
                root: ".".to_owned(),
                frameworks: framework_ids(workspace, self.app),
                package_managers: project::package_managers(&workspace.root),
            },
            setup: Some(setup),
            apps,
            env_files: facts.env_files().map(EnvFileSummary::from).collect(),
            variables: variables(&facts, &fingerprinter),
            score: findings::score(&findings, facts.totals(None)),
            findings,
            unreadable: unreadable.cloned().collect(),
            trace: self.trace,
            team: None,
            machine: self.machine,
        })
    }
}

/// The frameworks of the apps, or of `app`, without repeats.
fn framework_ids(workspace: &Workspace, app: Option<&App>) -> Vec<String> {
    let apps = workspace.apps.iter();
    let apps = apps.filter(|it| app.is_none_or(|app| app.dir == it.dir));
    let mut ids: Vec<String> = Vec::new();
    for framework in apps.filter_map(|app| app.framework) {
        if !ids.contains(&framework.id) {
            ids.push(framework.id.clone());
        }
    }
    ids
}

fn summary(facts: &Facts<'_>, app: &App, findings: &[Finding], is_only: bool) -> AppSummary {
    let name = label(app);
    let is_about = |finding: &&Finding| {
        let is_named = finding.apps.iter().any(|it| it == name);
        is_named || (is_only && finding.kind != FindingKind::Exposed)
    };
    let reads = |fact: &&Fact<'_>| fact.readers.iter().any(|reader| reader.app.dir == app.dir);
    let without_value = facts.names().iter().filter(|(name, fact)| {
        let mut readers = fact.readers.iter();
        let reader = readers.find(|reader| reader.app.dir == app.dir);
        let status = |reader| facts.inventory.status(name, &[reader], fact.in_shell);
        let lacks_a_value = reader.is_some_and(|reader| status(*reader).lacks_a_value());
        lacks_a_value && !facts.inventory.is_optional(name)
    });
    AppSummary {
        app: name.to_owned(),
        name: app.name.clone(),
        framework: app.framework.map(|framework| framework.name.clone()),
        is_app: app.is_app,
        setup: if facts.is_not_set_up(app) {
            Setup::NotSetUp
        } else {
            Setup::Ready
        },
        env_files: app.env_files.iter().map(|file| file.path.clone()).collect(),
        example: app.example.clone(),
        variables: facts.names().values().filter(reads).count(),
        without_value: without_value.count(),
        score: findings::score(findings.iter().filter(is_about), facts.totals(Some(app))),
    }
}

/// Every variable set in an env file or used in code, sorted by name.
fn variables(facts: &Facts<'_>, fingerprinter: &Fingerprinter) -> Vec<Variable> {
    let inventory = facts.inventory;
    // Index entries by name once; looking them up per name is quadratic and shows on large
    // projects.
    let files: Vec<&EnvFile> = facts.env_files().collect();
    let entries_by_file: Vec<HashMap<&str, &Entry>> = files
        .iter()
        .map(|file| {
            let entries = file.document.unique_entries().into_iter();
            entries.map(|entry| (entry.key.as_str(), entry)).collect()
        })
        .collect();
    let rules = rules();
    let mut variables = Vec::with_capacity(facts.names().len());
    for (&name, fact) in facts.names() {
        let mut secret_like = rules.is_secret_name(name);
        let mut per_file = BTreeMap::new();
        for (file, entries) in files.iter().zip(&entries_by_file) {
            // Only the files that have it: every name times every file is too much.
            if let Some(entry) = entries.get(name) {
                secret_like |= is_secret_like(name, &entry.value);
                per_file.insert(file.path.clone(), describe(name, entry, fingerprinter));
            }
        }
        let mentions = inventory.mentions(name);
        let mentions = mentions.filter(|it| facts.runs(it.package));
        let readers = fact.readers.iter();
        variables.push(Variable {
            name: name.to_owned(),
            status: Some(fact.status),
            optional: inventory.is_optional(name),
            apps: readers
                .map(|reader| AppSource {
                    app: label(reader.app).to_owned(),
                    direct: reader.direct,
                    source: inventory.source(reader.app, name).cloned(),
                })
                .collect(),
            per_file,
            usages: mentions.map(|it| it.usage.into()).collect(),
            public: rules.public_prefix(name).is_some(),
            secret_like,
        });
    }
    variables
}

/// What the report says about one assignment: its shape and fingerprint, never the value or a
/// part of it.
fn describe(name: &str, entry: &Entry, fingerprinter: &Fingerprinter) -> PerFile {
    let value = entry.value.as_str();
    let fingerprint = (!value.is_empty()).then(|| fingerprinter.fingerprint(value));
    let mut shape = shape(name, value);
    // A host name is a part of the value.
    shape.host = None;
    PerFile {
        present: true,
        fingerprint,
        shape: Some(shape),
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
        let inventory = Inventory::read(root).unwrap();
        ReportBuilder::new(&inventory)
            .fingerprinter(Fingerprinter::with_salt(&[7; 32]))
            .now(1_700_000_000)
            .build()
            .unwrap()
    }

    #[test]
    fn schema_matches_version() {
        let schema: serde_json::Value = serde_json::from_str(REPORT_SCHEMA_JSON).unwrap();
        let versions = &schema["properties"]["schemaVersion"]["enum"];
        assert_eq!(*versions, serde_json::json!([1, SCHEMA_VERSION]));
    }

    #[test]
    fn reads_a_report_of_version_1() {
        let sample = include_str!("../../../fixtures/reports/sample.json");
        let report: Report = serde_json::from_str(sample).unwrap();
        assert_eq!(report.schema_version, 1);
        assert_eq!(report.variables.len(), 12);
        assert_eq!((report.score.value, report.setup), (58, None));
        assert_eq!(report.variables[0].status, None);
        assert_eq!(report.apps.len() + report.score.losses.len(), 0);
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
        let code = "process.env.API_TOKEN\nprocess.env.UNSET\nprocess.env.LIMIT ?? 5\n";
        write(root, "src/app.ts", code);

        let report = sample_report(root);
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains(&secret));

        assert_eq!(report.schema_version, 2);
        assert_eq!(report.generated_at, "2023-11-14T22:13:20Z");
        assert_eq!(report.project.name, "demo");
        assert_eq!(report.project.frameworks, ["next"]);
        let templates = report.env_files.iter().filter(|file| file.example);
        assert_eq!((report.env_files.len(), templates.count()), (3, 1));

        let names: Vec<&str> = report.variables.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["API_TOKEN", "EMPTY", "LIMIT", "SHARED", "UNSET"]);
        let token = report.variable("API_TOKEN").unwrap();
        assert!(token.secret_like);
        assert_eq!(token.usages.len(), 1);
        assert_eq!(token.status, Some(Status::Set));
        let source = token.apps[0].source.as_ref().unwrap();
        assert_eq!((source.file.as_str(), source.line), (".env", 1));
        let in_env = &token.per_file[".env"];
        assert_eq!(in_env.line, Some(1));
        assert_eq!(in_env.shape.as_ref().unwrap().length, 40);
        assert!(!token.per_file.contains_key(".env.production"));

        let shared = report.variable("SHARED").unwrap();
        let base = shared.per_file[".env"].fingerprint.as_deref();
        let production = shared.per_file[".env.production"].fingerprint.as_deref();
        assert_eq!(base, production);
        assert!(base.is_some_and(crate::fingerprint::is_fingerprint));
        let empty = &report.variable("EMPTY").unwrap().per_file[".env"];
        assert_eq!(empty.fingerprint, None);

        let unset = report.variable("UNSET").unwrap();
        assert_eq!(unset.per_file.len(), 0);
        assert_eq!(unset.status, Some(Status::Missing));
        assert!(!unset.optional);
        assert!(report.variable("LIMIT").unwrap().optional);
        let id = "missing-in-example:.env.example:UNSET";
        assert!(report.findings.iter().any(|finding| finding.id == id));
        // The code has a default for this one.
        let mut about = report.findings.iter().map(|it| it.variable.as_deref());
        assert!(!about.any(|name| name == Some("LIMIT")));

        assert_eq!(report.setup, Some(Setup::Ready));
        let app = &report.apps[0];
        assert_eq!((app.app.as_str(), app.name.as_str()), (".", "demo"));
        assert_eq!(app.framework.as_deref(), Some("Next.js"));
        assert_eq!(app.env_files, [".env"]);
        assert_eq!(app.example.as_deref(), Some(".env.example"));
        assert_eq!((app.variables, app.without_value), (3, 1));
        assert_eq!(app.score, report.score);
    }

    #[test]
    fn a_fresh_clone_says_so_instead_of_listing_everything() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".env.example", "A=\nB=\n");
        write(root, "src/app.ts", "process.env.A;\nprocess.env.B;\n");
        let report = sample_report(root);
        assert_eq!(report.setup, Some(Setup::NotSetUp));
        assert_eq!(report.apps[0].setup, Setup::NotSetUp);
        assert_eq!(report.apps[0].without_value, 2);
        assert_eq!((report.findings.len(), report.score.value), (0, 100));
    }

    #[test]
    fn each_app_has_a_score_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let workspaces = r#"{"name": "acme", "workspaces": ["apps/*"]}"#;
        write(root, "package.json", workspaces);
        for app in ["api", "web"] {
            let manifest = format!(r#"{{"name": "{app}", "scripts": {{"start": "node ."}}}}"#);
            write(root, &format!("apps/{app}/package.json"), &manifest);
            write(root, &format!("apps/{app}/.env"), "A=1\n");
            write(root, &format!("apps/{app}/.env.example"), "A=\n");
            write(root, &format!("apps/{app}/index.js"), "process.env.A;\n");
        }
        write(root, "apps/web/page.js", "process.env.B;\n");
        let report = sample_report(root);
        let apps = report.apps.iter();
        let apps: Vec<(&str, u8)> = apps.map(|it| (it.app.as_str(), it.score.value)).collect();
        // `B` is one of the two names that web needs, and one of the two names of both apps.
        assert_eq!(apps, [("apps/api", 100), ("apps/web", 95)]);
        assert_eq!(report.score.value, 95);
        let losses = &report.score.losses;
        assert_eq!(losses.len(), 1);
        assert_eq!(losses[0].title, "1 name in no example file");
        let command = Some("envsift fix --only example");
        assert_eq!(losses[0].command.as_deref(), command);

        let inventory = Inventory::read(root).unwrap();
        let api = inventory.workspace.app("api");
        let report = ReportBuilder::new(&inventory).app(api).build().unwrap();
        assert_eq!(report.project.name, "api");
        assert_eq!((report.apps.len(), report.score.value), (1, 100));
        assert_eq!(report.variables.len(), 1);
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
            "apps",
            "envFiles",
            "findings",
            "generatedAt",
            "project",
            "schemaVersion",
            "score",
            "setup",
            "tool",
            "unreadable",
            "variables",
        ];
        assert_eq!(keys, expected);
        let variable = &value["variables"][0];
        assert_eq!(variable["public"], true);
        let shape = &variable["perFile"][".env"]["shape"];
        assert_eq!(shape["kind"], "url");
        // The host is a part of the value.
        assert_eq!(shape["host"], serde_json::Value::Null);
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
        let inventory = Inventory::read(dir.path()).unwrap();
        let report = ReportBuilder::new(&inventory)
            .fingerprinter(Fingerprinter::with_salt(&[1; 32]))
            .machine(Machine::default())
            .trace(Trace::default())
            .findings(vec![extra])
            .build()
            .unwrap();
        assert!(report.machine.is_some());
        assert!(report.trace.is_some());
        assert_eq!(report.score.value, 85);
    }
}
