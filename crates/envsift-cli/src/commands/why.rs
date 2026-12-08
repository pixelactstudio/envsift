//! `envsift why`: explain where a value comes from, or why it is undefined.
//!
//! Values are only ever shown masked (`sk_t••••abc`).

use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;

use clap::Args;
use envsift_core::envfiles::{EnvFile, discover};
use envsift_core::findings::is_secret_like;
use envsift_core::frameworks::{self, Candidate, CandidateStatus, Framework, Resolution};
use envsift_core::redact::mask;
use envsift_core::rules::{known_var, rules};
use envsift_core::scanner::{ScanOptions, Usage, UsageContext, scan};
use envsift_core::shape::{KeyMode, Shape, ShapeKind, shape};
use envsift_core::suggest::suggestions;
use serde::Serialize;

use super::scan::{columns, env_files_error, scan_error};
use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};

/// Arguments for `envsift why`.
#[derive(Debug, Clone, Args)]
pub struct WhyArgs {
    /// Variable to explain.
    #[arg(value_name = "VAR")]
    pub variable: String,

    /// Mode that picks the env files, for example `production` or `test`. Defaults to the
    /// framework's development mode.
    #[arg(long, value_name = "MODE")]
    pub mode: Option<String>,
}

/// What happened to one env file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum FileStatus {
    /// Loaded and its value is used.
    Wins,
    /// Loaded, but a file with higher precedence or the shell wins.
    Overridden,
    /// Loaded, without this variable.
    Unset,
    /// The file does not exist.
    Missing,
    /// The framework skips the file in this mode.
    Skipped,
    /// The file exists but is not loaded.
    NotLoaded,
}

impl FileStatus {
    /// Whether the file is loaded and sets the variable.
    fn sets_value(self) -> bool {
        matches!(self, Self::Wins | Self::Overridden)
    }

    fn text(self) -> &'static str {
        match self {
            Self::Wins => "wins",
            Self::Overridden => "overridden",
            Self::Unset => "does not set it",
            Self::Missing => "missing",
            Self::Skipped => "skipped",
            Self::NotLoaded => "not loaded",
        }
    }
}

/// One env file in the explanation.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileLine {
    file: String,
    status: FileStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    masked: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shape: Option<Shape>,
}

/// The shell value, masked.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ShellValue {
    masked: String,
    wins: bool,
}

/// What envsift knows about a common variable.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Known {
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    docs_url: Option<String>,
}

/// The whole explanation, printed as text or JSON.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Explanation {
    variable: String,
    framework: String,
    framework_name: String,
    mode: String,
    defined: bool,
    source: Option<String>,
    shell: Option<ShellValue>,
    files: Vec<FileLine>,
    usages: Vec<Usage>,
    public_prefix: Option<String>,
    secret_like: bool,
    hints: Vec<String>,
    suggestions: Vec<String>,
    known: Option<Known>,
}

/// Runs `envsift why`.
pub fn run(ctx: &Context, args: &WhyArgs) -> CommandResult {
    let name = args.variable.as_str();
    let files = discover(&ctx.root).map_err(env_files_error)?;
    let detected = frameworks::detect(&ctx.root);
    let Some(framework) = frameworks::primary(&detected) else {
        return Err(CliError::Usage("framework rules are missing".to_owned()));
    };
    let resolution = frameworks::resolve_with(framework, &files, name, args.mode.as_deref());
    let scanned = scan(&ctx.root, &ScanOptions::default()).map_err(scan_error)?;
    let shell = env::var(name).ok();
    let explanation = explain(&resolution, &files, &scanned.usages, shell.as_deref());
    if ctx.output.is_json() {
        ctx.output.json(&explanation)?;
    } else {
        ctx.output.line(&render(&explanation));
    }
    if explanation.defined {
        Ok(ExitStatus::Success)
    } else {
        Ok(ExitStatus::Findings)
    }
}

fn explain(
    resolution: &Resolution,
    files: &[EnvFile],
    usages: &[Usage],
    shell: Option<&str>,
) -> Explanation {
    let framework = resolution.framework;
    let name = resolution.variable.as_str();
    let shell_wins = shell.is_some() && framework.shell_wins;
    let winner = resolution.winner().map(|candidate| candidate.file.clone());
    let to_line = |candidate: &Candidate| file_line(name, candidate, winner.as_deref(), shell_wins);
    let lines: Vec<FileLine> = resolution
        .candidates
        .iter()
        .chain(&resolution.others)
        .map(to_line)
        .collect();
    let usages: Vec<Usage> = usages
        .iter()
        .filter(|usage| usage.variable == name)
        .cloned()
        .collect();
    let rules = rules();
    let core_prefix = rules.public_prefix(name).map(|prefix| prefix.prefix.as_str());
    let framework_prefix = framework.public_prefix(name);
    let public_prefix = framework_prefix.or(core_prefix).map(str::to_owned);
    let secret_like = rules.is_secret_name(name)
        || files
            .iter()
            .filter_map(|file| file.document.get(name))
            .any(|entry| is_secret_like(name, &entry.value));
    let source = if shell_wins {
        Some("shell".to_owned())
    } else {
        winner
    };
    let mut explanation = Explanation {
        variable: name.to_owned(),
        framework: framework.id.clone(),
        framework_name: framework.name.clone(),
        mode: resolution.mode.clone(),
        defined: source.is_some(),
        source,
        shell: shell.map(|value| ShellValue {
            masked: masked(value),
            wins: framework.shell_wins,
        }),
        files: lines,
        usages,
        public_prefix,
        secret_like,
        hints: Vec::new(),
        suggestions: Vec::new(),
        known: known_var(name).map(|known| Known {
            description: known.description.clone(),
            provider: known.provider.clone(),
            docs_url: known.docs_url.clone(),
        }),
    };
    explanation.hints = hints(framework, &explanation);
    if !explanation.defined {
        explanation.suggestions = similar_names(name, files, &explanation.usages, resolution);
    }
    explanation
}

fn file_line(
    name: &str,
    candidate: &Candidate,
    winner: Option<&str>,
    shell_wins: bool,
) -> FileLine {
    let entry = candidate.entry.as_ref();
    let is_winner = winner == Some(candidate.file.as_str());
    let (status, reason) = match &candidate.status {
        CandidateStatus::Loaded if entry.is_none() => (FileStatus::Unset, None),
        CandidateStatus::Loaded if is_winner && !shell_wins => (FileStatus::Wins, None),
        CandidateStatus::Loaded => (FileStatus::Overridden, None),
        CandidateStatus::Missing => (FileStatus::Missing, None),
        CandidateStatus::Skipped(reason) => (FileStatus::Skipped, Some(reason.clone())),
        CandidateStatus::NotLoaded(reason) => (FileStatus::NotLoaded, Some(reason.clone())),
    };
    FileLine {
        file: candidate.file.clone(),
        status,
        reason,
        line: entry.map(|entry| entry.line),
        masked: entry.map(|entry| masked(&entry.value)),
        shape: entry.map(|entry| shape(name, &entry.value)),
    }
}

fn masked(value: &str) -> String {
    if value.is_empty() {
        "(empty)".to_owned()
    } else {
        mask(value)
    }
}

/// Names from env files and code that look like a misspelling of the variable.
fn similar_names(
    name: &str,
    files: &[EnvFile],
    usages: &[Usage],
    resolution: &Resolution,
) -> Vec<String> {
    let mut names: BTreeSet<&str> = files.iter().flat_map(|file| file.document.keys()).collect();
    let used = usages.iter().map(|usage| usage.variable.as_str());
    names.extend(used);
    names.remove(name);
    suggestions(name, names, 3)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn hints(framework: &Framework, explanation: &Explanation) -> Vec<String> {
    let name = explanation.variable.as_str();
    let mut hints = Vec::new();
    let from_file = explanation
        .files
        .iter()
        .any(|file| file.status.sets_value());
    let defined_elsewhere: Vec<&str> = explanation
        .files
        .iter()
        .filter(|file| file.status == FileStatus::NotLoaded)
        .filter(|file| file.line.is_some())
        .map(|file| file.file.as_str())
        .collect();
    if from_file {
        hints.push(framework.restart_hint.clone());
    }
    let public = explanation.public_prefix.is_some();
    if let Some(rebuild) = framework.rebuild_hint.as_ref().filter(|_| public) {
        hints.push(rebuild.clone());
    }
    if public && explanation.secret_like {
        hints.push(format!(
            "{name} is bundled into client code, so anyone can read it: move it to server code \
             and rotate it."
        ));
    }
    let client_reads = explanation
        .usages
        .iter()
        .any(|usage| usage.context == UsageContext::Client);
    let prefix = framework.public_prefixes.first();
    if let Some(prefix) = prefix.filter(|_| client_reads && !public) {
        let hint = if explanation.secret_like {
            format!(
                "{name} is read in client code, where {} leaves it undefined. Read it on the \
                 server and pass only what the page needs.",
                framework.name
            )
        } else {
            format!(
                "Client code only sees {prefix} variables: rename it to {prefix}{name}."
            )
        };
        hints.push(hint);
    }
    if !explanation.defined && !defined_elsewhere.is_empty() {
        let mode = &explanation.mode;
        hints.push(format!(
            "It is set in {}, which {} does not load in mode {mode}. Pass --mode to check \
             another mode.",
            defined_elsewhere.join(", "),
            framework.name
        ));
    }
    if !explanation.defined && defined_elsewhere.is_empty() {
        hints.push(format!("Add {name}= to .env or .env.local, then restart."));
    }
    if let Some(docs) = &framework.docs_url {
        hints.push(format!("Docs: {docs}"));
    }
    hints
}

fn render(explanation: &Explanation) -> String {
    let name = &explanation.variable;
    let mut text = String::new();
    let winner = explanation
        .files
        .iter()
        .find(|file| file.status == FileStatus::Wins);
    match (&explanation.source, winner) {
        (Some(source), _) if source == "shell" => {
            let _ = writeln!(text, "✓ {name} comes from the shell");
        }
        (Some(_), Some(file)) => {
            let line = file.line.unwrap_or(1);
            let _ = writeln!(text, "✓ {name} comes from {}:{line}", file.file);
        }
        _ => {
            let _ = writeln!(text, "✗ {name} is not set");
        }
    }
    let framework = &explanation.framework_name;
    let _ = writeln!(text, "  {framework}, mode {}", explanation.mode);

    let _ = writeln!(text, "\nEnv files, highest precedence first");
    let rows: Vec<[String; 3]> = explanation.files.iter().map(file_row).collect();
    text.push_str(&indent(&columns(&rows)));

    let _ = writeln!(text, "\nShell");
    let shell = match &explanation.shell {
        None => "not set".to_owned(),
        Some(shell) if shell.wins => format!("set to {}, wins over env files", shell.masked),
        Some(shell) => format!("set to {}, env files win", shell.masked),
    };
    let _ = writeln!(text, "  {shell}");

    let _ = writeln!(text, "\nUsed in");
    if explanation.usages.is_empty() {
        let _ = writeln!(text, "  nothing in the code or config mentions it");
    } else {
        let rows: Vec<[String; 2]> = explanation
            .usages
            .iter()
            .map(|usage| {
                let location = format!("{}:{}", usage.file, usage.line);
                [location, usage.context.as_str().to_owned()]
            })
            .collect();
        text.push_str(&indent(&columns(&rows)));
    }

    if !explanation.hints.is_empty() {
        let _ = writeln!(text, "\nHints");
        for hint in &explanation.hints {
            let _ = writeln!(text, "  - {hint}");
        }
    }
    if !explanation.suggestions.is_empty() {
        let names = explanation.suggestions.join(" or ");
        let _ = writeln!(text, "\n? Did you mean {names}?");
    }
    if let Some(known) = &explanation.known {
        let _ = writeln!(text, "\nAbout\n  {}", known.description);
        if let Some(docs) = &known.docs_url {
            let _ = writeln!(text, "  {docs}");
        }
    }
    text.trim_end().to_owned()
}

fn file_row(file: &FileLine) -> [String; 3] {
    let marker = match file.status {
        FileStatus::Wins => "✓",
        FileStatus::Overridden => "!",
        FileStatus::NotLoaded if file.line.is_some() => "!",
        _ => " ",
    };
    let location = match file.line {
        Some(line) => format!("{marker} {}:{line}", file.file),
        None => format!("{marker} {}", file.file),
    };
    let value = match (&file.masked, &file.shape) {
        (Some(masked), Some(shape)) if shape.kind == ShapeKind::Empty => masked.clone(),
        (Some(masked), Some(shape)) => format!("{masked} ({})", describe(shape)),
        _ => String::new(),
    };
    let status = match &file.reason {
        Some(reason) => format!("{}: {reason}", file.status.text()),
        None => file.status.text().to_owned(),
    };
    [location, value, status]
}

/// `secret, Stripe test` or `postgres-url`.
fn describe(shape: &Shape) -> String {
    let mut text = shape.kind.as_str().to_owned();
    if let Some(provider) = &shape.provider {
        let _ = write!(text, ", {provider}");
        match shape.mode {
            Some(KeyMode::Live) => text.push_str(" live"),
            Some(KeyMode::Test) => text.push_str(" test"),
            None => {}
        }
    }
    text
}

fn indent(text: &str) -> String {
    text.lines().fold(String::new(), |mut out, line| {
        let _ = writeln!(out, "  {line}");
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_shapes() {
        let key = format!("sk_test_{}", "a".repeat(20));
        let stripe = shape("STRIPE_SECRET_KEY", &key);
        assert_eq!(describe(&stripe), "secret, Stripe test");
        assert_eq!(describe(&shape("PORT", "3000")), "number");
    }

    #[test]
    fn masks_values() {
        assert_eq!(masked(""), "(empty)");
        assert_eq!(masked("short"), "••••");
    }

    #[test]
    fn indents_lines() {
        assert_eq!(indent("a\nb\n"), "  a\n  b\n");
    }
}
