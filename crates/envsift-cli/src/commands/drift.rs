//! `envsift drift`: which variables the hosting platforms lack, and which nobody needs any more.
//!
//! A repository says itself where its apps are deployed (`links`). For each app and each
//! environment there, names are *missing* when the app needs them (`local`) and *extra* when nothing
//! in the repository mentions them. GitHub is compared with the `secrets.X` and `vars.X` of the
//! workflows. Only names are kept. Exit code 1 means drift was found.

mod commands;
pub mod http;
mod links;
mod local;
mod page;
pub mod providers;

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use clap::Args;
use envsift_core::automatic;
use envsift_core::envfiles::EnvFile;
use serde::Serialize;

use self::commands::Place;
use self::http::Http;
use self::links::Link;
use self::local::Needed;
use self::providers::{Lookup, Platform, Provider, Target};
use super::project::{AppArg, Project};
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, EXIT_RUNTIME, ExitStatus};
use crate::share::failed;
use crate::ui::Spinner;

/// Arguments for `envsift drift`.
#[derive(Debug, Clone, Args)]
pub struct DriftArgs {
    /// Check Vercel (VERCEL_TOKEN).
    #[arg(long)]
    pub vercel: bool,

    /// Check Netlify (NETLIFY_AUTH_TOKEN).
    #[arg(long)]
    pub netlify: bool,

    /// Check Cloudflare Pages or Workers (CLOUDFLARE_API_TOKEN).
    #[arg(long)]
    pub cloudflare: bool,

    /// Check Railway (RAILWAY_TOKEN).
    #[arg(long)]
    pub railway: bool,

    /// Check Fly.io (FLY_API_TOKEN).
    #[arg(long)]
    pub fly: bool,

    /// Check GitHub Actions secrets and variables (GITHUB_TOKEN).
    #[arg(long)]
    pub github: bool,

    /// Platform environment to compare, for example production.
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    #[command(flatten)]
    pub app: AppArg,
}

impl DriftArgs {
    /// Providers named by flags.
    fn selected(&self) -> Vec<Provider> {
        let flags = [
            (self.vercel, Provider::Vercel),
            (self.netlify, Provider::Netlify),
            (self.cloudflare, Provider::Cloudflare),
            (self.railway, Provider::Railway),
            (self.fly, Provider::Fly),
            (self.github, Provider::Github),
        ];
        flags
            .into_iter()
            .filter_map(|(on, provider)| on.then_some(provider))
            .collect()
    }
}

/// Which platforms to ask, and about what.
pub struct Request<'a> {
    /// Platforms that have to answer. Empty for every one that is found and has a token.
    pub providers: &'a [Provider],
    /// Platform environment. `None` for all that are deployed.
    pub environment: Option<&'a str>,
}

/// What the platforms said. This is the `--json` output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// Whether anything is missing or extra.
    pub drift: bool,
    /// One entry for each app, platform and environment.
    pub providers: Vec<Drift>,
    /// Platforms that were found but not asked.
    pub not_checked: Vec<NotChecked>,
    /// Platforms, or parts of them, that were asked without an answer.
    pub errors: Vec<NotChecked>,
    /// What people should know about the answers.
    pub notes: Vec<String>,
    /// Whether the project has an example file, where people can mark a name as optional.
    #[serde(skip)]
    pub has_example: bool,
}

/// One environment of an app on a platform.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Drift {
    /// Platform name.
    pub provider: &'static str,
    /// Folder of the app, `.` for the root or the whole repository.
    pub app: String,
    /// Project, site, app, Worker or repository.
    pub target: String,
    /// The file or variable that names the target.
    pub found_in: String,
    /// Platform environment, when there is more than one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// Number of names on the platform.
    pub names: usize,
    /// Needed by the app, not on the platform.
    pub missing: Vec<String>,
    /// Those of `missing` that the app does not start without.
    pub needed_to_start: Vec<String>,
    /// Those of `missing` that the code only names, in a way that EnvSift does not know.
    pub named_in_code: Vec<String>,
    /// Not on the platform either, but the app can do without them.
    pub optional: Vec<String>,
    /// On the platform, unknown to the repository.
    pub extra: Vec<String>,
    /// The commands that add what is missing.
    pub commands: Vec<String>,
}

impl Drift {
    /// Whether anything differs.
    pub fn has_drift(&self) -> bool {
        !self.missing.is_empty() || !self.extra.is_empty()
    }

    /// `vercel (production)`, or `vercel for apps/web (production)`.
    pub fn label(&self) -> String {
        let mut label = self.provider.to_owned();
        if self.app != "." {
            label = format!("{label} for {}", self.app);
        }
        match &self.environment {
            Some(environment) => format!("{label} ({environment})"),
            None => label,
        }
    }
}

/// A platform that was not compared, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotChecked {
    /// The platform.
    pub provider: Provider,
    /// Folder of the app, `.` for the root or the whole repository.
    pub app: String,
    /// What says that the app is deployed there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found_in: Option<String>,
    /// What is wrong, or what to do.
    pub reason: String,
}

impl fmt::Display for NotChecked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.provider)?;
        if self.app != "." {
            write!(f, " for {}", self.app)?;
        }
        write!(f, ": {}", self.reason)
    }
}

/// Finds the platforms of the project and compares their variables. `folder` is where the user is.
pub fn collect(
    project: &Project,
    folder: &Path,
    request: &Request<'_>,
) -> Result<Report, CliError> {
    let workspace = &project.inventory.workspace;
    let here = workspace.relative(folder).unwrap_or_default();
    let http = Http::new();
    let lookup = Lookup {
        root: &workspace.root,
        env: &process_env,
        http: &http,
        environment: request.environment,
    };
    let links = links::find(project, &here, &lookup, request.providers);
    let mut report = Report {
        has_example: workspace.env_files.iter().any(EnvFile::is_example),
        ..Report::default()
    };
    for &provider in request.providers {
        if !links.iter().any(|link| link.provider == provider) {
            report.errors.push(NotChecked {
                provider,
                app: ".".to_owned(),
                found_in: None,
                reason: provider.no_link().to_owned(),
            });
        }
    }
    for link in &links {
        let is_asked = request.providers.contains(&link.provider);
        if !is_asked && !request.providers.is_empty() {
            continue;
        }
        let problem = |reason: String| NotChecked {
            provider: link.provider,
            app: link.label().to_owned(),
            found_in: Some(link.found_in.clone()),
            reason,
        };
        let has_token = lookup.token(link.provider).is_some();
        let target = match &link.target {
            Ok(target) if has_token => target,
            target => {
                let mut steps: Vec<String> = target.as_ref().err().cloned().into_iter().collect();
                if !has_token {
                    steps.push(link.provider.token_hint());
                }
                let problem = problem(steps.join(", and "));
                if is_asked {
                    report.errors.push(problem);
                } else {
                    report.not_checked.push(problem);
                }
                continue;
            }
        };
        let wanted = Wanted::read(project, link)?;
        match providers::fetch(link, target, &lookup, &wanted.names) {
            Ok(platform) => {
                let found = compare(project, link, target, &platform, &wanted, &here);
                report.providers.extend(found);
                // Several platforms can run the same app.
                let note = wanted.note.filter(|note| !report.notes.contains(note));
                report.notes.extend(note);
                report.notes.extend(platform.notes);
                let errors = platform.errors.into_iter().map(problem);
                report.errors.extend(errors);
            }
            Err(message) => report.errors.push(problem(message)),
        }
    }
    report.drift = report.providers.iter().any(Drift::has_drift);
    Ok(report)
}

/// What a link should have.
#[derive(Default)]
struct Wanted {
    names: BTreeSet<String>,
    /// Those that the app does not start without.
    to_start: BTreeSet<String>,
    /// Those that the code only names, in a way that the scanner does not know.
    named: BTreeSet<String>,
    /// Further names, which the app can do without.
    optional: BTreeSet<String>,
    /// Those that GitHub keeps as variables, not as secrets.
    variables: BTreeSet<String>,
    /// What to know about where the names come from.
    note: Option<String>,
}

impl Wanted {
    fn read(project: &Project, link: &Link<'_>) -> Result<Self, CliError> {
        if link.provider == Provider::Github {
            let references = local::workflow_references(&project.inventory.workspace.root);
            return Ok(Self {
                names: references.names(),
                variables: references.variables,
                ..Self::default()
            });
        }
        let needed = Needed::read(&project.inventory, link.app)?;
        let note = needed.is_unread.then(|| {
            let place = match link.label() {
                "." => String::new(),
                app => format!(" in {app}"),
            };
            let result = if needed.required.is_empty() && needed.optional.is_empty() {
                "nothing is known to be missing"
            } else {
                "the names come from the example file"
            };
            format!("No code that reads variables was found{place}, so {result}")
        });
        let mut wanted = Self {
            names: needed.required,
            to_start: needed.to_start,
            named: needed.named,
            optional: needed.optional,
            note,
            ..Self::default()
        };
        for names in [&mut wanted.names, &mut wanted.optional] {
            names.retain(|name| !link.provider.is_managed(name));
        }
        Ok(wanted)
    }
}

fn compare(
    project: &Project,
    link: &Link<'_>,
    target: &Target,
    platform: &Platform,
    wanted: &Wanted,
    here: &str,
) -> Vec<Drift> {
    let is_github = link.provider == Provider::Github;
    let environments = &platform.environments;
    let names = environments.iter().flat_map(|it| &it.names);
    let names = names.filter(|name| {
        !platform.shared.contains(*name)
            && !link.provider.is_managed(name)
            && automatic::set_by(name).is_none()
    });
    let names: BTreeSet<String> = names.cloned().collect();
    let unknown = if is_github {
        names.difference(&wanted.names).cloned().collect()
    } else {
        local::unknown(&project.inventory, &names)
    };
    let drifts = environments.iter().map(|environment| {
        let missing = |names: &BTreeSet<String>| -> Vec<String> {
            names.difference(&environment.names).cloned().collect()
        };
        let all = missing(&wanted.names);
        let by_word = all.iter().filter(|&name| wanted.named.contains(name));
        let by_word = by_word.cloned().collect();
        let is_urgent = |name: &&String| wanted.to_start.contains(*name);
        let (urgent, others): (Vec<&String>, Vec<&String>) = all.iter().partition(is_urgent);
        // What the app does not start without comes first.
        let commands = urgent.iter().chain(&others).copied();
        let commands = commands.filter_map(|name| {
            let place = Place {
                link,
                target,
                service: platform.service.as_deref(),
                environment: environment.name.as_deref(),
                is_variable: wanted.variables.contains(name),
                here,
            };
            place.add(name)
        });
        Drift {
            provider: link.provider.as_str(),
            app: link.label().to_owned(),
            target: platform.target.clone(),
            found_in: link.found_in.clone(),
            environment: environment.name.clone(),
            names: environment.names.len(),
            commands: commands.collect(),
            extra: unknown.intersection(&environment.names).cloned().collect(),
            needed_to_start: urgent.into_iter().cloned().collect(),
            named_in_code: by_word,
            optional: missing(&wanted.optional),
            missing: all,
        }
    });
    drifts.collect()
}

/// Runs `envsift drift`.
pub fn run(ctx: &Context, args: &DriftArgs) -> CommandResult {
    let project = Project::read(ctx, &args.app)?;
    let selected = args.selected();
    let request = Request {
        providers: &selected,
        environment: args.env.as_deref(),
    };
    let spinner = Spinner::start(ctx.output, "Asking the platforms");
    let report = collect(&project, &ctx.root, &request)?;
    drop(spinner);
    if report.providers.is_empty() {
        return Err(nothing_compared(&report));
    }
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
    } else {
        ctx.output.page(&page::page(&report));
        for error in &report.errors {
            ctx.output.warn(&error.to_string());
        }
    }
    // An incomplete answer is no answer for a script.
    Ok(if !report.errors.is_empty() {
        ExitStatus::Code(EXIT_RUNTIME)
    } else if report.drift {
        ExitStatus::Findings
    } else {
        ExitStatus::Success
    })
}

/// Says why there is nothing to compare, and what to do about it.
fn nothing_compared(report: &Report) -> CliError {
    if !report.errors.is_empty() {
        let errors = report.errors.iter().map(NotChecked::to_string);
        let message = errors.collect::<Vec<_>>().join("; ");
        // Nobody was asked when the project is not linked to the platform.
        if report.errors.iter().all(|it| it.found_in.is_none()) {
            return CliError::Usage(message);
        }
        return failed("drift_provider", message);
    }
    if report.not_checked.is_empty() {
        let error = CliError::Usage("nothing here says where it is deployed".to_owned());
        return error
            .why(
                "envsift looks for .vercel/project.json, .netlify/state.json, a wrangler config, \
                 fly.toml, railway.json and secrets in GitHub workflows",
            )
            .next_step(
                "link the project, for example with `vercel link`, and set the token of the \
                 platform, such as VERCEL_TOKEN",
            );
    }
    let found = report.not_checked.iter().map(|it| {
        let file = it.found_in.as_deref().unwrap_or_default();
        format!("{} ({file})", it.provider.title())
    });
    let found = found.collect::<Vec<_>>().join(", ");
    let steps = report.not_checked.iter().map(|it| it.reason.as_str());
    let steps: BTreeSet<&str> = steps.collect();
    let steps: Vec<&str> = steps.into_iter().collect();
    CliError::Usage("no platform could be asked".to_owned())
        .why(format!("found {found}"))
        .next_step(steps.join("; "))
}
