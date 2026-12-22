//! `envsift check`: what a branch changes about the project's variables.
//!
//! Compares the working tree with the merge base of `--base` (default: the pull request's base
//! branch or `origin`'s default branch) and reports variables that the change starts to read and
//! no example file or team file lists, and names in example files that lost their last reader. When
//! platform tokens are set (Vercel, Netlify, Cloudflare, Railway, Fly.io), platform drift is
//! included. Exit code 1 means the check failed.

pub mod comment;
pub mod git;
pub mod markdown;
mod page;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;

use clap::Args;
use envsift_core::automatic;
use envsift_core::envfiles::EnvFile;
use envsift_core::inventory::{Inventory, Place, Reader};
use envsift_core::parser::parse;
use envsift_core::scanner::{Scope, Unreadable, scan_source};
use envsift_core::workspace::App;
use serde::Serialize;
use serde_json::json;

use self::comment::Posted;
use super::drift::http::Http;
use super::drift::providers::Provider;
use super::drift::{self, Drift, Local, Request};
use super::project::{AppArg, Project, label};
use super::setup::EXAMPLE_FILE;
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::note;

/// Files that configure or start things. What they mention does not belong in an example file.
const SKIPPED_LANGUAGES: &[&str] = &[
    "dockerfile",
    "github-actions",
    "kubernetes",
    "shell",
    "toml",
    "vercel",
];

/// Why a name has to be in `turbo.json`.
const TURBO: &str = "Turborepo can reuse a cached build with an old value, and in strict mode \
                     tasks do not get them. Add them to `env` of the task or to `globalEnv`.";

/// Arguments for `envsift check`.
#[derive(Debug, Clone, Default, Args)]
pub struct CheckArgs {
    /// Git ref to compare with (default: merge base with the default branch).
    #[arg(long, value_name = "REF")]
    pub base: Option<String>,

    /// Create or update a sticky pull request comment. Each app that is checked by itself has
    /// its own comment.
    #[arg(long)]
    pub github_comment: bool,

    /// Print the text of the comment.
    #[arg(long)]
    pub markdown: bool,

    #[command(flatten)]
    pub app: AppArg,
}

/// A variable the change starts to read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewVariable {
    /// Variable name.
    pub name: String,
    /// File of the first new usage.
    pub file: String,
    /// Line of the first new usage.
    pub line: usize,
    /// Where the code runs (`server`, `client`, ...).
    pub context: &'static str,
    /// The apps that run the code, by folder. `.` is the root.
    pub apps: Vec<String>,
    /// Whether an example file or a team file lists it.
    pub documented: bool,
    /// The example file it belongs in. `None` when the project has none.
    pub example: Option<String>,
    /// Whether the code stops when it is not set.
    pub required: bool,
    /// The apps that read it and whose `turbo.json` does not list it.
    pub not_in_turbo: Vec<String>,
}

/// A name in an example file that nothing reads any more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleName {
    /// Variable name.
    pub name: String,
    /// Where the example file lists it.
    #[serde(flatten)]
    pub place: Place,
}

/// Everything `check` found. This is the `--json` output, next to `passed`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckOutcome {
    /// Folder of the app that was checked, `None` for the whole repository.
    pub app: Option<String>,
    /// Short hash of the base commit.
    pub base: String,
    /// The ref the base comes from.
    pub base_ref: String,
    /// Main example file of the project.
    pub example: String,
    /// Number of changed files.
    pub changed_files: usize,
    /// Variables the change starts to read.
    pub variables: Vec<NewVariable>,
    /// Names in example files that lost their last reader in this change, or that this change
    /// added without a reader. They do not fail the check.
    pub stale: Vec<StaleName>,
    /// Platform drift, when platform tokens are set.
    pub drift: Vec<Drift>,
    /// Platforms that could not be checked.
    pub drift_errors: Vec<String>,
    /// Changed files that could not be read, so variables in them are missing.
    pub unreadable: Vec<Unreadable>,
    /// Something that makes the result less exact.
    #[serde(skip)]
    pub warning: Option<String>,
}

impl CheckOutcome {
    /// New variables that are not documented.
    pub fn missing(&self) -> Vec<&NewVariable> {
        self.variables
            .iter()
            .filter(|variable| !variable.documented)
            .collect()
    }

    /// New variables that `turbo.json` does not list. They do not fail the check.
    pub fn not_in_turbo(&self) -> Vec<&NewVariable> {
        let variables = self.variables.iter();
        variables
            .filter(|variable| !variable.not_in_turbo.is_empty())
            .collect()
    }

    /// Whether the check passes.
    pub fn passed(&self) -> bool {
        self.missing().is_empty() && !self.drift.iter().any(Drift::has_drift)
    }
}

/// Runs `envsift check`.
pub fn run(ctx: &Context, args: &CheckArgs) -> CommandResult {
    let project = Project::read(ctx, &args.app)?;
    let mut outcome = collect(&project, args.base.as_deref())?;
    if let Some(warning) = &outcome.warning {
        ctx.output.warn(warning);
    }
    add_drift(ctx, &mut outcome)?;

    let body = markdown::render(&outcome);
    if args.github_comment {
        let marker = markdown::marker(outcome.app.as_deref());
        post_comment(ctx, &marker, &body);
    }
    write_step_summary(&body);
    let passed = outcome.passed();
    if ctx.output.is_json() {
        let mut value = serde_json::to_value(&outcome)?;
        value["passed"] = json!(passed);
        ctx.output.json(&value)?;
    } else if args.markdown {
        ctx.output.line(body.trim_end());
    } else {
        let root = &project.inventory.workspace.root;
        ctx.output.page(&page::page(&outcome, root));
        if process_env("GITHUB_ACTIONS").is_some_and(|value| value == "true") {
            for line in markdown::annotations(&outcome) {
                ctx.output.line(&line);
            }
        }
    }
    Ok(if passed {
        ExitStatus::Success
    } else {
        ExitStatus::Findings
    })
}

/// Compares the project with `base`, without asking any platform.
pub fn collect(project: &Project, base: Option<&str>) -> Result<CheckOutcome, CliError> {
    let inventory = &project.inventory;
    let workspace = &inventory.workspace;
    let root = &workspace.root;
    let base = git::base(root, base)?;
    let changed = git::changed_files(root, &base.commit)?;
    let before = Before::read(inventory, &base.commit, &changed)?;
    let templates = envsift_core::envfiles::main_example(&workspace.env_files);
    let example = project.app().and_then(|app| app.example.clone());
    let example = example.or_else(|| templates.map(|file| file.path.clone()));
    let present = changed.iter().filter(|file| root.join(file).is_file());
    let app = project.app().filter(|_| project.has_many());
    let unreadable = inventory.unreadable.iter();
    let unreadable = unreadable.filter(|it| before.changed.contains(&it.file));
    let unreadable = unreadable.filter(|it| project.is_in_focus(&it.file));
    Ok(CheckOutcome {
        app: app.map(|app| label(app).to_owned()),
        base: base.short().to_owned(),
        base_ref: base.reference,
        example: example.unwrap_or_else(|| EXAMPLE_FILE.to_owned()),
        changed_files: present.filter(|file| project.is_in_focus(file)).count(),
        variables: new_variables(project, &before),
        stale: stale_names(project, &before),
        drift: Vec::new(),
        drift_errors: Vec::new(),
        unreadable: unreadable.cloned().collect(),
        warning: base.warning,
    })
}

/// What the changed files looked like at the base commit.
struct Before {
    /// Files that differ from the base, also those that are gone.
    changed: BTreeSet<String>,
    /// Names that code in these files mentioned.
    mentioned: BTreeSet<String>,
    /// Names that the example files among them listed, by file.
    listed: BTreeMap<String, BTreeSet<String>>,
}

impl Before {
    fn read(inventory: &Inventory, base: &str, changed: &[String]) -> Result<Self, CliError> {
        let mut before = Self {
            changed: changed.iter().cloned().collect(),
            mentioned: BTreeSet::new(),
            listed: BTreeMap::new(),
        };
        let workspace = &inventory.workspace;
        for (file, text) in git::contents(&workspace.root, base, changed)? {
            let env_file = workspace.env_file(&file);
            if env_file.is_some_and(EnvFile::is_example) {
                let names = parse(&text).entries.into_iter().map(|entry| entry.key);
                before.listed.insert(file, names.collect());
            } else {
                let usages = scan_source(&file, &text).into_iter();
                before.mentioned.extend(usages.map(|usage| usage.variable));
            }
        }
        Ok(before)
    }

    /// Whether any code mentioned the name at the base commit. A file that did not change says
    /// the same now as it did then.
    fn mentions(&self, inventory: &Inventory, name: &str) -> bool {
        self.mentioned.contains(name)
            || inventory
                .mentions(name)
                .any(|mention| !self.changed.contains(&mention.usage.file))
    }
}

/// Variables that code reads now and that nothing mentioned at the base commit.
fn new_variables(project: &Project, before: &Before) -> Vec<NewVariable> {
    let inventory = &project.inventory;
    let mut found = Vec::new();
    for name in inventory.names() {
        if automatic::set_by(name).is_some() || before.mentions(inventory, name) {
            continue;
        }
        let first = inventory.mentions(name).find(|mention| {
            let usage = mention.usage;
            mention.scope == Scope::App
                && !SKIPPED_LANGUAGES.contains(&usage.language.as_str())
                && (usage.language != "compose" || is_interpolated(inventory, &usage.file, name))
                && project
                    .app()
                    .is_none_or(|app| inventory.runs(app, mention.package))
        });
        let Some(first) = first else {
            continue;
        };
        let readers = inventory.readers(name);
        found.push(NewVariable {
            name: name.to_owned(),
            file: first.usage.file.clone(),
            line: first.usage.line,
            context: first.usage.context.as_str(),
            apps: readers
                .iter()
                .map(|reader| label(reader.app).to_owned())
                .collect(),
            documented: inventory.is_documented(name, &readers),
            example: inventory.template_for(name).map(str::to_owned),
            required: false,
            not_in_turbo: not_in_turbo(inventory, name, &readers),
        });
    }
    let names = found.iter().map(|variable| variable.name.clone());
    let names: BTreeSet<String> = names.collect();
    let needs = inventory.needs(&names);
    for variable in &mut found {
        let need = needs.get(&variable.name);
        variable.required = need.is_some_and(|need| need.required);
    }
    found
}

/// The apps that read `name` without a line in `turbo.json`. Apps that only run a shared package
/// count when no app reads it in its own code.
fn not_in_turbo(inventory: &Inventory, name: &str, readers: &[Reader<'_>]) -> Vec<String> {
    let is_direct = readers.iter().any(|reader| reader.direct);
    let readers = readers.iter().filter(|reader| reader.direct == is_direct);
    readers
        .filter(|reader| inventory.is_missing_in_turbo(reader.app, name))
        .map(|reader| label(reader.app).to_owned())
        .collect()
}

/// Whether a compose file takes the value from outside (`${NAME}`). A name under `environment:`
/// with a value of its own needs no example.
fn is_interpolated(inventory: &Inventory, file: &str, name: &str) -> bool {
    let text = fs::read_to_string(inventory.workspace.root.join(file)).unwrap_or_default();
    let starts = [format!("${{{name}"), format!("${name}")];
    starts.iter().any(|start| {
        text.match_indices(start.as_str()).any(|(at, _)| {
            let after = text[at + start.len()..].chars().next();
            !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    })
}

/// Names in example files that nothing reads, as far as this change is the reason.
fn stale_names(project: &Project, before: &Before) -> Vec<StaleName> {
    let inventory = &project.inventory;
    let belongs_here = |place: &Place| {
        let file = inventory.workspace.env_file(&place.file);
        let app = |app: &App| app.example.as_ref() == Some(&place.file);
        file.is_some_and(EnvFile::is_example) && project.app().is_none_or(app)
    };
    let mut stale = Vec::new();
    for (name, places) in inventory.unread() {
        let lost_its_reader = before.mentioned.contains(name);
        for place in places.into_iter().filter(belongs_here) {
            let is_changed = before.changed.contains(&place.file);
            let was_listed = before
                .listed
                .get(&place.file)
                .is_some_and(|names| names.contains(name));
            if lost_its_reader || (is_changed && !was_listed) {
                let name = name.to_owned();
                stale.push(StaleName { name, place });
            }
        }
    }
    stale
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

fn post_comment(ctx: &Context, marker: &str, body: &str) {
    let target = match comment::target_from_env(&process_env) {
        Ok(target) => target,
        Err(message) => {
            ctx.output.warn(&message);
            return;
        }
    };
    match comment::post(&Http::new(), &target, marker, body) {
        Ok(Posted::Created) => note(ctx.output, "Created the pull request comment."),
        Ok(Posted::Updated) => note(ctx.output, "Updated the pull request comment."),
        Err(message) => ctx.output.warn(&format!(
            "could not post the pull request comment: {message}"
        )),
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
