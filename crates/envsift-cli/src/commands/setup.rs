//! `envsift setup`: fill in `.env` from `.env.example`, compose services and team values.
//!
//! Reads `.env.example` (and `.env.schema`) with its decorator comments, proposes a value for
//! every variable that `.env` does not have yet, asks for the rest (hidden input for secrets),
//! then adds the answers to `.env` without touching existing lines and keeps `.env` out of git.
//! Values are never printed.

mod plan;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_core::compose::{self, COMPOSE_FILES, Service};
use envsift_core::schema::{self, Generate, Schema, SchemaItem};
use envsift_crypto::dotenv;
use inquire::validator::Validation;
use inquire::{CustomUserError, InquireError, Password, PasswordDisplayMode, Text};
use serde::Serialize;
use zeroize::Zeroizing;

use self::plan::{Proposal, Source, Sources};
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{read_optional, write_private};
use crate::share::team_values::{self, TeamValues};
use crate::share::{failed, gitignore, hint, merge, note, prompt};

/// Example files, in the order they are looked for.
pub const EXAMPLE_FILES: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// Schema file read on top of the example file.
pub const SCHEMA_FILE: &str = ".env.schema";

/// The file `setup` writes.
pub const TARGET_FILE: &str = ".env";

/// Arguments for `envsift setup`.
#[derive(Debug, Clone, Args)]
pub struct SetupArgs {
    /// Accept suggested values without prompting; fail when a required value has none.
    #[arg(short, long)]
    pub yes: bool,

    /// Team environment to take values from (default: development).
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    /// SSH key or envsift identity that opens team values.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SetupReport {
    file: &'static str,
    written: bool,
    filled: Vec<Filled>,
    kept: Vec<String>,
    skipped: Vec<String>,
    gitignore_updated: bool,
}

#[derive(Serialize)]
struct Filled {
    name: String,
    source: String,
}

/// Runs `envsift setup`.
pub fn run(ctx: &Context, args: &SetupArgs) -> CommandResult {
    let schema = load_schema(ctx)?;
    if schema.items.is_empty() {
        return Err(CliError::Usage(
            "the example file lists no variables; nothing to set up".into(),
        ));
    }
    let interactive = !args.yes && prompt::interactive();
    if !args.yes && !interactive {
        return Err(CliError::Usage(
            "no terminal to ask questions; pass --yes to accept the suggested values".into(),
        ));
    }

    let target = ctx.root.join(TARGET_FILE);
    let existing_text = Zeroizing::new(read_optional(&target)?.unwrap_or_default());
    let existing = dotenv::to_pairs(dotenv::parse(&existing_text));
    let services = load_services(ctx, &existing);
    let team = load_team(ctx, args);
    let sources = Sources {
        team: team.as_ref().map(|team| team.values.as_slice()),
        services: &services,
    };

    let mut filled: Vec<(String, Zeroizing<String>, Source)> = Vec::new();
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    let mut missing: Vec<&SchemaItem> = Vec::new();
    for item in &schema.items {
        if !plan::needs_value(&existing, &item.name) {
            kept.push(item.name.clone());
            continue;
        }
        let proposal = plan::propose(item, &sources, &generate)
            .map_err(|error| failed("generate", error.to_string()))?;
        let answer = if interactive {
            ask(item, proposal)?
        } else {
            proposal.map(|proposal| (proposal.value, proposal.source))
        };
        match answer {
            Some((value, source)) => filled.push((item.name.clone(), value, source)),
            None if item.required && !interactive => missing.push(item),
            None => skipped.push(item.name.clone()),
        }
    }
    if !missing.is_empty() {
        return Err(failed("setup_incomplete", missing_message(&missing)));
    }

    let written = !filled.is_empty();
    if written {
        let values: Vec<(String, Zeroizing<String>)> = filled
            .iter()
            .map(|(name, value, _)| (name.clone(), value.clone()))
            .collect();
        let text = merge::apply(&existing_text, &values);
        write_private(&target, text.as_bytes())?;
    }
    let gitignore_updated = gitignore::ensure_ignored(&ctx.root, TARGET_FILE)?;

    let report = SetupReport {
        file: TARGET_FILE,
        written,
        filled: filled
            .iter()
            .map(|(name, _, source)| Filled {
                name: name.clone(),
                source: source.label(),
            })
            .collect(),
        kept,
        skipped,
        gitignore_updated,
    };
    print_report(ctx, &report)?;
    Ok(ExitStatus::Success)
}

fn generate(spec: Generate) -> Result<String, schema::GenerateError> {
    spec.generate()
}

/// The first example file and `.env.schema`, each parsed, in that order.
fn schema_files(root: &Path) -> Result<Vec<(&'static str, Schema)>, CliError> {
    let mut files = Vec::new();
    for name in EXAMPLE_FILES {
        if let Some(text) = read_optional(&root.join(name))? {
            files.push((*name, schema::parse(&text)));
            break;
        }
    }
    if let Some(text) = read_optional(&root.join(SCHEMA_FILE))? {
        files.push((SCHEMA_FILE, schema::parse(&text)));
    }
    Ok(files)
}

fn merge_files(files: Vec<(&'static str, Schema)>) -> Option<Schema> {
    files
        .into_iter()
        .map(|(_, schema)| schema)
        .reduce(|mut base, next| {
            base.merge(next);
            base
        })
}

/// The project's example and schema files merged, or `None` when there are none. Decorator
/// warnings are dropped; `setup` prints them.
pub fn read_schema(root: &Path) -> Result<Option<Schema>, CliError> {
    Ok(merge_files(schema_files(root)?))
}

/// Reads the example file and `.env.schema` (one is required) and prints decorator warnings.
fn load_schema(ctx: &Context) -> Result<Schema, CliError> {
    let files = schema_files(&ctx.root)?;
    for (name, parsed) in &files {
        print_warnings(ctx, name, parsed);
    }
    merge_files(files).ok_or_else(|| {
        CliError::Usage(format!(
            "no {} or {SCHEMA_FILE} in {}; create one that lists every variable",
            EXAMPLE_FILES[0],
            ctx.root.display()
        ))
    })
}

fn print_warnings(ctx: &Context, file: &str, schema: &Schema) {
    for warning in &schema.warnings {
        ctx.output
            .warn(&format!("{file}:{}: {}", warning.line, warning.message));
    }
}

/// Services from the compose files, with `${VAR}` resolved from the shell and `.env`.
fn load_services(ctx: &Context, existing: &[(String, Zeroizing<String>)]) -> Vec<Service> {
    let lookup = |name: &str| {
        process_env(name).or_else(|| {
            existing
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str().to_owned())
        })
    };
    let mut services = Vec::new();
    for name in COMPOSE_FILES {
        let path = ctx.root.join(name);
        let Ok(Some(text)) = read_optional(&path) else {
            continue;
        };
        match compose::parse(&text, &lookup) {
            Ok(found) => services.extend(found),
            Err(error) => ctx.output.warn(&format!("{name}: {error}")),
        }
    }
    services
}

/// Team values when the project uses team mode and this machine can open them.
fn load_team(ctx: &Context, args: &SetupArgs) -> Option<TeamValues> {
    if !team_values::exists(&ctx.root) {
        return None;
    }
    match team_values::decrypt(ctx, args.identity.as_deref(), args.env.as_deref()) {
        Ok(values) => {
            ctx.output.detail(&format!(
                "Using {} team values from {}",
                values.values.len(),
                values.env
            ));
            Some(values)
        }
        Err(error) => {
            ctx.output
                .warn(&format!("team values are not available: {error}"));
            None
        }
    }
}

/// Asks for one value. Returns `None` when an optional variable is left empty.
fn ask(
    item: &SchemaItem,
    proposal: Option<Proposal>,
) -> Result<Option<(Zeroizing<String>, Source)>, CliError> {
    let message = if item.required {
        item.name.clone()
    } else {
        format!("{} (optional)", item.name)
    };
    let help = help_text(item, proposal.as_ref());
    let has_proposal = proposal.is_some();
    let rule = item.clone();
    let validator = move |input: &str| -> Result<Validation, CustomUserError> {
        if input.is_empty() && has_proposal {
            return Ok(Validation::Valid);
        }
        Ok(match rule.validate(input) {
            Ok(()) => Validation::Valid,
            Err(message) => Validation::Invalid(message.into()),
        })
    };

    let answer = if item.sensitive {
        let mut question = Password::new(&message)
            .without_confirmation()
            .with_display_mode(PasswordDisplayMode::Hidden)
            .with_validator(validator);
        if let Some(help) = help.as_deref() {
            question = question.with_help_message(help);
        }
        question.prompt()
    } else {
        let default = proposal.as_ref().map(|proposal| proposal.value.as_str());
        let mut question = Text::new(&message).with_validator(validator);
        if let Some(default) = default {
            question = question.with_default(default);
        }
        if let Some(help) = help.as_deref() {
            question = question.with_help_message(help);
        }
        question.prompt()
    };
    let answer = Zeroizing::new(answer.map_err(prompt_error)?);
    if answer.is_empty() {
        return Ok(proposal.map(|proposal| (proposal.value, proposal.source)));
    }
    let unchanged = proposal
        .as_ref()
        .is_some_and(|proposal| proposal.value.as_str() == answer.as_str());
    let source = match proposal {
        Some(proposal) if unchanged => proposal.source,
        _ => Source::Input,
    };
    Ok(Some((answer, source)))
}

fn help_text(item: &SchemaItem, proposal: Option<&Proposal>) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(description) = plan::description_for(item) {
        parts.push(description.to_owned());
    }
    if let Some(docs) = plan::docs_for(item) {
        parts.push(format!("docs: {docs}"));
    }
    if let Some(proposal) = proposal {
        if item.sensitive {
            parts.push(format!("Enter keeps the {} value", proposal.source.label()));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn prompt_error(error: InquireError) -> CliError {
    match error {
        InquireError::OperationCanceled | InquireError::OperationInterrupted => {
            failed("cancelled", "setup cancelled; nothing was written")
        }
        InquireError::IO(source) => CliError::io("reading the answer", source),
        other => failed("prompt", other.to_string()),
    }
}

/// `cannot fill 2 required variables: ...` with docs links where known.
fn missing_message(missing: &[&SchemaItem]) -> String {
    let mut message = format!(
        "cannot fill {} required variable(s) without a prompt:",
        missing.len()
    );
    for item in missing {
        let _written = match plan::docs_for(item) {
            Some(docs) => write!(message, "\n  {} (see {docs})", item.name),
            None => write!(message, "\n  {}", item.name),
        };
    }
    message.push_str("\nAdd them to .env, or run `envsift setup` in a terminal.");
    message
}

fn print_report(ctx: &Context, report: &SetupReport) -> Result<(), CliError> {
    if ctx.output.is_json() {
        return ctx.output.json(report);
    }
    for filled in &report.filled {
        ctx.output
            .line(&format!("+ {} ({})", filled.name, filled.source));
    }
    for name in &report.skipped {
        ctx.output.line(&format!("- {name} (left empty)"));
    }
    if report.written {
        ctx.output.success(&format!(
            "Wrote {} new value(s) to {}; kept {} existing",
            report.filled.len(),
            report.file,
            report.kept.len()
        ));
    } else {
        ctx.output.success(&format!(
            "{} already has every value ({} kept)",
            report.file,
            report.kept.len()
        ));
    }
    if report.gitignore_updated {
        note(ctx.output, &format!("Added {} to .gitignore", report.file));
    }
    if report
        .filled
        .iter()
        .any(|filled| filled.source == "generated")
    {
        hint(
            ctx.output,
            "Generated secrets are for local use only; never reuse them in production.",
        );
    }
    Ok(())
}
