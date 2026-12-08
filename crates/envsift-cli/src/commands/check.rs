//! `envsift check`: pull request check for new variables missing from `.env.example`.
//!
//! Compares the working tree with the merge base of `--base` (default: the pull request's base
//! branch or `origin`'s default branch), scans the changed files for variables they start
//! reading, and reports the ones that neither `.env.example` nor the team files list. When
//! platform tokens are set (Vercel, Netlify, Cloudflare, Railway, Fly.io), platform drift is
//! included. Prints GitHub-flavored markdown; exit code 1 means the check failed.

pub mod comment;
pub mod git;
pub mod markdown;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::Path;

use clap::Args;
use envsift_core::findings::is_builtin;
use envsift_core::scanner::{MAX_FILE_BYTES, scan_source};
use envsift_crypto::dotenv;
use serde_json::json;

use self::comment::Posted;
use self::markdown::{CheckOutcome, NewVariable};
use super::drift::http::Http;
use super::drift::providers::Provider;
use super::drift::{self, Local, Request};
use super::setup::{self, EXAMPLE_FILES};
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::note;

/// Arguments for `envsift check`.
#[derive(Debug, Clone, Args)]
pub struct CheckArgs {
    /// Git ref to compare with (default: merge base with the default branch).
    #[arg(long, value_name = "REF")]
    pub base: Option<String>,

    /// Create or update a sticky pull request comment.
    #[arg(long)]
    pub github_comment: bool,
}

/// Runs `envsift check`.
pub fn run(ctx: &Context, args: &CheckArgs) -> CommandResult {
    let base = git::base(&ctx.root, args.base.as_deref())?;
    if let Some(warning) = &base.warning {
        ctx.output.warn(warning);
    }
    let files = git::changed_files(&ctx.root, &base.commit)?;
    let documented = documented_names(&ctx.root)?;
    let mut outcome = CheckOutcome {
        base: base.short().to_owned(),
        example: example_name(&ctx.root).to_owned(),
        changed_files: files.len(),
        variables: new_variables(&ctx.root, &base.commit, &files, &documented),
        ..CheckOutcome::default()
    };
    add_drift(ctx, &mut outcome)?;

    let body = markdown::render(&outcome);
    if args.github_comment {
        post_comment(ctx, &body);
    }
    write_step_summary(&body);
    let passed = outcome.passed();
    if ctx.output.is_json() {
        let mut value = serde_json::to_value(&outcome)?;
        value["passed"] = json!(passed);
        ctx.output.json(&value)?;
    } else {
        ctx.output.line(body.trim_end());
    }
    Ok(if passed {
        ExitStatus::Success
    } else {
        ExitStatus::Findings
    })
}

/// The example file in use, or `.env.example` when there is none.
fn example_name(root: &Path) -> &'static str {
    EXAMPLE_FILES
        .iter()
        .find(|name| root.join(name).is_file())
        .copied()
        .unwrap_or(EXAMPLE_FILES[0])
}

/// Names listed in the example/schema files and in the team files (`.envsift/*.env`).
fn documented_names(root: &Path) -> Result<BTreeSet<String>, CliError> {
    let mut names: BTreeSet<String> = setup::read_schema(root)?
        .map_or_else(BTreeSet::new, |schema| {
            schema.items.into_iter().map(|item| item.name).collect()
        });
    if let Ok(entries) = fs::read_dir(root.join(".envsift")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "env") {
                continue;
            }
            // Team files keep names in plain text; only the values are encrypted.
            if let Ok(text) = fs::read_to_string(&path) {
                names.extend(dotenv::parse(&text).into_iter().map(|entry| entry.key));
            }
        }
    }
    Ok(names)
}

/// Variables the changed files read now but did not read at `base`.
fn new_variables(
    root: &Path,
    base: &str,
    files: &[String],
    documented: &BTreeSet<String>,
) -> Vec<NewVariable> {
    let mut found: BTreeMap<String, NewVariable> = BTreeMap::new();
    for file in files {
        let path = root.join(file);
        let small = fs::metadata(&path).is_ok_and(|meta| meta.len() <= MAX_FILE_BYTES);
        let Some(text) = small.then(|| fs::read(&path).ok()).flatten() else {
            continue;
        };
        let usages = scan_source(file, &String::from_utf8_lossy(&text));
        if usages.is_empty() {
            continue;
        }
        let before: BTreeSet<String> = git::show(root, base, file)
            .map_or_else(BTreeSet::new, |old| {
                scan_source(file, &old)
                    .into_iter()
                    .map(|usage| usage.variable)
                    .collect()
            });
        for usage in usages {
            let skip = usage.language == "github-actions"
                || is_builtin(&usage.variable)
                || before.contains(&usage.variable)
                || found.contains_key(&usage.variable);
            if skip {
                continue;
            }
            let variable = NewVariable {
                documented: documented.contains(&usage.variable),
                name: usage.variable.clone(),
                file: usage.file,
                line: usage.line,
                context: usage.context.as_str(),
            };
            found.insert(usage.variable, variable);
        }
    }
    found.into_values().collect()
}

/// Whether a platform token is set.
fn has_token(provider: Provider) -> bool {
    provider
        .token_envs()
        .iter()
        .any(|name| process_env(name).is_some_and(|value| !value.trim().is_empty()))
}

/// Adds platform drift for every platform with a token, except GitHub: the workflow token
/// cannot list repository secrets.
fn add_drift(ctx: &Context, outcome: &mut CheckOutcome) -> Result<(), CliError> {
    let providers: Vec<Provider> = Provider::ALL
        .into_iter()
        .filter(|provider| *provider != Provider::Github && has_token(*provider))
        .collect();
    if providers.is_empty() {
        return Ok(());
    }
    let local = Local::read(&ctx.root)?;
    let request = Request {
        providers: &providers,
        environment: None,
    };
    for (provider, result) in drift::detect(&ctx.root, &request, &local) {
        match result {
            Ok(drift) => outcome.drift.push(drift),
            Err(message) => outcome.drift_errors.push(format!("{provider}: {message}")),
        }
    }
    Ok(())
}

fn post_comment(ctx: &Context, body: &str) {
    let target = match comment::target_from_env(&process_env) {
        Ok(target) => target,
        Err(message) => {
            ctx.output.warn(&message);
            return;
        }
    };
    match comment::post(&Http::new(), &target, body) {
        Ok(Posted::Created) => note(ctx.output, "Created the pull request comment."),
        Ok(Posted::Updated) => note(ctx.output, "Updated the pull request comment."),
        Err(message) => ctx
            .output
            .warn(&format!("could not post the pull request comment: {message}")),
    }
}

/// Appends the result to the GitHub Actions job summary when running in Actions.
fn write_step_summary(body: &str) {
    let Some(path) = process_env("GITHUB_STEP_SUMMARY").filter(|path| !path.is_empty()) else {
        return;
    };
    let file = fs::OpenOptions::new().append(true).create(true).open(path);
    if let Ok(mut file) = file {
        // The summary is a convenience; a failed write must not fail the check.
        let _written = file.write_all(body.as_bytes());
    }
}
