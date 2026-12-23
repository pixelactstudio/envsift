//! `envsift why`: where each app gets a variable from, or why it does not get it.
//!
//! Shows names, files and what values look like. Values, also parts of them, are never shown.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_core::automatic;
use envsift_core::envfiles::EnvFile;
use envsift_core::findings::{is_public_secret, is_secret_like};
use envsift_core::inventory::{Inventory, Mention, Place};
use envsift_core::loader::Loader;
use envsift_core::parser::{Entry, is_env_name};
use envsift_core::quote::quote_name;
use envsift_core::rules::{known_var, rules};
use envsift_core::scanner::{Scope, UsageContext};
use envsift_core::shape::{KeyMode, Shape, ShapeKind, shape, shape_among};
use envsift_core::suggest::{is_misspelling, suggestions};
use envsift_core::workspace::{App, AppEnvFile, LoadReason};
use serde::Serialize;
use serde_json::Value;

use super::project::{AppArg, Project, label};
use super::scan::{FRESH_CLONE, context};
use super::setup::file_of_new;
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::ui::{
    Callout, Column, Page, Pairs, Table, Text, Tone, badge, dim, good, link, location, mark,
    marked, more, next_step, plural, prompt, strong, warn,
};

/// Modes that decide which env files a framework loads.
const MODES: &[&str] = &["development", "production", "test"];

/// Default mode of frameworks that run without one until something sets it, as the rules write it.
const NO_MODE: &str = "unset";

/// Places listed one by one. More are counted per package.
const PLACES: usize = 6;

/// Packages listed when a variable is used in many places.
const PACKAGES: usize = 8;

/// Arguments for `envsift why`.
#[derive(Debug, Clone, Default, Args)]
pub struct WhyArgs {
    /// Variables to explain. Without one you pick it from a list.
    #[arg(value_name = "VAR")]
    pub variables: Vec<String>,

    /// Mode that picks the env files, for example `production` or `test`. Without it, the mode
    /// of local development.
    #[arg(long, value_name = "MODE")]
    pub mode: Option<String>,

    /// List every place that reads the variable.
    #[arg(long)]
    pub details: bool,

    #[command(flatten)]
    pub app: AppArg,
}

/// Whether a variable has a value where it is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// Every app that reads it gets a value.
    Set,
    /// Some apps that read it do not get a value.
    Partly,
    /// No app gets a value.
    Missing,
    /// The system, a platform or a tool sets it, not the project.
    Automatic,
    /// No code, env file or template has the name.
    Unknown,
}

/// What happened to one env file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case", tag = "status")]
pub enum FileStatus {
    /// The app uses this value.
    Used,
    /// The app loads the file, but a file above it or the shell wins.
    Overridden,
    /// The app loads the file, which does not have the variable.
    Unset,
    /// The app loads the file in other modes only.
    OtherMode {
        /// These modes.
        modes: Vec<String>,
    },
    /// Only other apps load the file.
    OtherApp {
        /// Folders of these apps.
        apps: Vec<String>,
    },
    /// No app loads the file.
    NotLoaded,
}

/// One env file, seen from one app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileLine {
    /// Path relative to the root, as the app opens it.
    pub file: String,
    /// The real file, when `file` is a link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_to: Option<String>,
    /// What happened to it.
    #[serde(flatten)]
    pub status: FileStatus,
    /// Why the app loads it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<LoadReason>,
    /// Line of the assignment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// What the value looks like.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape: Option<Shape>,
}

/// The variable in the shell that runs envsift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShellValue {
    /// What the value looks like.
    pub shape: Shape,
    /// Whether it wins over env files.
    pub wins: bool,
}

/// Where one app gets the variable from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppAnswer {
    /// Folder of the app, `.` for the root.
    pub app: String,
    /// Package name, else the folder name.
    pub name: String,
    /// Framework id, for example `next`.
    pub framework: Option<String>,
    /// Display name of the framework.
    pub framework_name: Option<String>,
    /// Mode that picked the env files, if the framework has modes.
    pub mode: Option<String>,
    /// Whether code reads the variable in the app itself (`true`), only in a package the app
    /// depends on (`false`), or nowhere (`null`).
    pub direct: Option<bool>,
    /// `shell`, the path of an env file, or `null` when the app gets no value.
    pub source: Option<String>,
    /// Line in the env file.
    pub line: Option<usize>,
    /// What the app gets, with `$VAR` filled in when its framework does that.
    pub shape: Option<Shape>,
    /// The shell's value, if it has one.
    pub shell: Option<ShellValue>,
    /// Env files the app loads, highest precedence first, then other files that set it.
    pub files: Vec<FileLine>,
    /// What to know and what to do.
    pub hints: Vec<Hint>,
}

/// A fact about the value that people should know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hint {
    /// Whether this is probably a mistake.
    pub warning: bool,
    /// The message. Code is in backticks.
    pub text: String,
}

impl Hint {
    fn warning(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            warning: true,
            text,
        }
    }

    fn note(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            warning: false,
            text,
        }
    }
}

/// How often one package mentions the variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageUse {
    /// Folder of the package, `.` for the root.
    pub package: String,
    /// The app itself, scripts, tests or CI.
    pub scope: Scope,
    /// Every place.
    pub places: Vec<UsePlace>,
}

/// One place that mentions the variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsePlace {
    /// File relative to the root.
    pub file: String,
    /// 1-based line.
    pub line: usize,
    /// Where the code runs.
    pub context: UsageContext,
}

/// What envsift knows about a common variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Known {
    /// What it is for.
    pub description: String,
    /// Who it belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Where to read more or to get a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
}

/// Everything about one variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Explanation {
    /// Variable name.
    pub variable: String,
    /// The answer in one word.
    pub verdict: Verdict,
    /// Who sets it, when that is the system, a platform or a tool.
    pub set_by: Option<&'static str>,
    /// Names that were probably meant.
    pub suggestions: Vec<String>,
    /// The apps that read it, or the one that was asked about.
    pub apps: Vec<AppAnswer>,
    /// Apps that get a value, when the ones above do not.
    pub other_apps: Vec<AppPlace>,
    /// Code and config that mentions it, the most important first.
    pub used_in: Vec<PackageUse>,
    /// A place in the code with the name, when nothing reads it in a way envsift knows.
    pub named_in: Option<Place>,
    /// Where the code stops when it is not set.
    pub needed_by: Option<Place>,
    /// Where a schema calls it optional, or where the code has a default for it.
    pub optional_by: Option<Place>,
    /// Templates that list it.
    pub documented_in: Vec<Place>,
    /// Prefix that makes a framework send it to the browser.
    pub public_prefix: Option<String>,
    /// Whether it looks like a secret.
    pub secret_like: bool,
    /// What envsift knows about it.
    pub known: Option<Known>,
}

/// An app and the assignment it uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppPlace {
    /// Folder of the app, `.` for the root.
    pub app: String,
    /// The assignment.
    #[serde(flatten)]
    pub place: Place,
}

/// The `--json` output.
#[derive(Debug, Clone, Serialize)]
pub struct Why {
    /// The folder that paths are relative to.
    pub root: PathBuf,
    /// One explanation per variable that was asked about.
    pub variables: Vec<Explanation>,
}

/// Runs `envsift why`.
pub fn run(ctx: &Context, args: &WhyArgs) -> CommandResult {
    if args.variables.is_empty() && !prompt::interactive() {
        return Err(CliError::Usage("`envsift why` needs a variable".to_owned())
            .next_step("name one, such as `envsift why DATABASE_URL`")
            .usage("envsift why <VAR>..."));
    }
    let project = Project::read(ctx, &args.app)?;
    let picked = if args.variables.is_empty() {
        vec![pick(&project)?]
    } else {
        args.variables.clone()
    };
    let why = collect(&project, &picked, args.mode.as_deref(), &process_env);
    if ctx.output.is_json() {
        ctx.output.json(&why)?;
    } else {
        ctx.output.page(&page(&why, &project, args));
    }
    let is_fine = |it: &Explanation| match it.verdict {
        Verdict::Set | Verdict::Automatic => true,
        // An app may never run the code of a shared package.
        Verdict::Partly => it
            .apps
            .iter()
            .all(|app| app.source.is_some() || app.direct == Some(false)),
        Verdict::Missing | Verdict::Unknown => false,
    };
    if why.variables.iter().all(is_fine) {
        Ok(ExitStatus::Success)
    } else {
        Ok(ExitStatus::Findings)
    }
}

/// Asks which variable to explain. Typing filters the list.
fn pick(project: &Project) -> Result<String, CliError> {
    let inventory = &project.inventory;
    let is_wanted = |name: &str| {
        inventory.scope(name) == Some(Scope::App)
            && project.app().is_none_or(|app| {
                let mut mentions = inventory.mentions(name);
                mentions.any(|mention| inventory.runs_mention(app, &mention))
            })
    };
    let mut names: Vec<String> = inventory
        .names()
        .filter(|name| is_wanted(name))
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        let files = inventory.workspace.env_files.iter();
        let set = files.flat_map(|file| file.document.keys());
        names.extend(set.map(str::to_owned));
        names.sort_unstable();
        names.dedup();
    }
    if names.is_empty() {
        return Err(
            CliError::failed("no_variables", "there are no env variables here")
                .why("no code mentions one, and there is no env file"),
        );
    }
    prompt::select("Which variable?", names)
}

/// Explains `names` for the app the user looks at, or for every app that reads them. `shell`
/// returns the value of a variable that is set in the shell.
pub fn collect(
    project: &Project,
    names: &[String],
    mode: Option<&str>,
    shell: &dyn Fn(&str) -> Option<String>,
) -> Why {
    let names = names.iter();
    Why {
        root: project.inventory.workspace.root.clone(),
        variables: names
            .map(|name| explain(project, name, mode, shell))
            .collect(),
    }
}

/// Whether the variable counts as set, as in `Inventory::status`: an app that only depends on a
/// package that reads it may never run that code, so it does not have to have a value.
fn is_set(apps: &[AppAnswer]) -> bool {
    let lacks_it = |app: &AppAnswer| app.source.is_none() && app.direct == Some(true);
    apps.iter().any(|app| app.source.is_some()) && !apps.iter().any(lacks_it)
}

fn explain(
    project: &Project,
    name: &str,
    mode: Option<&str>,
    shell: &dyn Fn(&str) -> Option<String>,
) -> Explanation {
    let inventory = &project.inventory;
    let workspace = &inventory.workspace;
    let mut asked: Vec<(&App, Option<bool>)> = project
        .readers(name)
        .into_iter()
        .map(|reader| (reader.app, Some(reader.direct)))
        .collect();
    let loads = |app: &App| {
        let mut files = app.env_files.iter();
        files.any(|file| assignment(inventory, &file.path, name).is_some())
    };
    if let Some(app) = project.app() {
        let direct = asked.first().and_then(|(_, direct)| *direct);
        asked = vec![(app, direct)];
    } else if asked.is_empty() {
        let apps = workspace.apps.iter();
        asked.extend(apps.filter(|app| loads(app)).map(|app| (app, None)));
    }

    let apps: Vec<AppAnswer> = asked
        .iter()
        .map(|(app, direct)| answer(inventory, app, *direct, name, mode, shell))
        .collect();
    let has_value = |app: &AppAnswer| app.source.is_some();
    let other_apps = if apps.iter().any(has_value) {
        Vec::new()
    } else {
        other_apps(inventory, &asked, name)
    };
    let set_in = inventory.set_in(name);
    let documented_in = inventory.listed_in(name);
    let is_known_here =
        inventory.mentions_name(name) || !set_in.is_empty() || !documented_in.is_empty();
    let named_in = (!inventory.mentions_name(name))
        .then(|| inventory.named_in_code(name))
        .flatten();
    let set_by = automatic::set_by(name);
    let verdict = if is_set(&apps) {
        Verdict::Set
    } else if apps.iter().any(has_value) {
        Verdict::Partly
    } else if set_by.is_some() {
        Verdict::Automatic
    } else if is_known_here || named_in.is_some() {
        Verdict::Missing
    } else {
        Verdict::Unknown
    };

    let need = inventory
        .needs(&BTreeSet::from([name.to_owned()]))
        .remove(name);
    let is_required = need.as_ref().is_some_and(|need| need.required);
    let need = need.map(|need| Place {
        file: need.file,
        line: need.line,
    });
    let (needed_by, optional_by) = if is_required {
        (need, None)
    } else {
        (None, need)
    };
    let public_prefix = asked
        .iter()
        .find_map(|(app, _)| public_prefix(inventory, app, name))
        .or_else(|| {
            let is_open = asked.iter().all(|(app, _)| app.framework.is_none());
            let prefix = rules().public_prefix(name).filter(|_| is_open);
            prefix.map(|it| it.prefix.as_str())
        });
    let mut files = workspace.env_files.iter();
    let secret_like = rules().is_secret_name(name)
        || files.any(|file| {
            let entry = file.document.get(name);
            entry.is_some_and(|entry| is_secret_like(name, &entry.value))
        });
    let suggestions = match verdict {
        Verdict::Missing | Verdict::Unknown => similar_names(inventory, name),
        _ => Vec::new(),
    };
    Explanation {
        variable: name.to_owned(),
        verdict,
        set_by,
        suggestions,
        apps,
        other_apps,
        used_in: used_in(project, name),
        named_in,
        needed_by,
        optional_by,
        documented_in,
        public_prefix: public_prefix.map(str::to_owned),
        secret_like,
        known: known_var(name).map(|known| Known {
            description: known.description.clone(),
            provider: known.provider.clone(),
            docs_url: known.docs_url.clone(),
        }),
    }
}

/// The assignment of `name` in the env file at `path`.
fn assignment<'a>(inventory: &'a Inventory, path: &str, name: &str) -> Option<&'a Entry> {
    inventory.workspace.env_file(path)?.document.get(name)
}

/// Apps outside the answer that get a value.
fn other_apps(inventory: &Inventory, asked: &[(&App, Option<bool>)], name: &str) -> Vec<AppPlace> {
    let is_asked = |app: &App| asked.iter().any(|(it, _)| it.dir == app.dir);
    let apps = inventory.workspace.apps.iter();
    apps.filter(|app| app.is_app && !is_asked(app))
        .filter_map(|app| {
            let mut files = app.env_files.iter();
            files.find_map(|file| {
                let entry = assignment(inventory, &file.path, name)?;
                Some(AppPlace {
                    app: label(app).to_owned(),
                    place: Place {
                        file: file.real_path().to_owned(),
                        line: entry.line,
                    },
                })
            })
        })
        .collect()
}

/// Names that were probably meant. When the code reads the name it is right, so then only an
/// assignment that nothing reads can be the misspelled one.
fn similar_names(inventory: &Inventory, name: &str) -> Vec<String> {
    let files = inventory.workspace.env_files.iter();
    let set = files.flat_map(|file| file.document.keys());
    let similar: Vec<&str> = if inventory.mentions_name(name) {
        let is_read = |it: &str| inventory.mentions_name(it) || automatic::is_read_by_libraries(it);
        set.filter(|it| !is_read(it) && is_misspelling(it, name))
            .collect()
    } else {
        suggestions(name, set.chain(inventory.names()), 6)
    };
    let mut names: Vec<String> = Vec::new();
    for similar in similar {
        if names.len() < 3 && !names.iter().any(|known| known == similar) {
            names.push(similar.to_owned());
        }
    }
    names
}

/// Mentions by package: the app that is looked at first, then other apps, then shared packages,
/// each with the most places first. Tests and CI come last.
fn used_in(project: &Project, name: &str) -> Vec<PackageUse> {
    let mut packages: BTreeMap<(Scope, &str), Vec<Mention<'_>>> = BTreeMap::new();
    for mention in project.inventory.mentions(name) {
        let key = (mention.scope, label(mention.package));
        packages.entry(key).or_default().push(mention);
    }
    let mut packages: Vec<_> = packages.into_iter().collect();
    packages.sort_by_key(|((scope, package), mentions)| {
        let is_here = project.app().is_some_and(|app| label(app) == *package);
        let is_app = mentions.iter().any(|mention| mention.package.is_app);
        (*scope, !is_here, !is_app, Reverse(mentions.len()))
    });
    packages
        .into_iter()
        .map(|((scope, package), mentions)| PackageUse {
            package: package.to_owned(),
            scope,
            places: mentions
                .into_iter()
                .map(|mention| UsePlace {
                    file: mention.usage.file.clone(),
                    line: mention.usage.line,
                    context: mention.usage.context,
                })
                .collect(),
        })
        .collect()
}

/// What `app` gets for `name`, and from which file.
fn answer(
    inventory: &Inventory,
    app: &App,
    direct: Option<bool>,
    name: &str,
    mode: Option<&str>,
    shell: &dyn Fn(&str) -> Option<String>,
) -> AppAnswer {
    let workspace = &inventory.workspace;
    let loaded = workspace.env_files_of(app, mode);
    let shell_wins = app.framework.is_none_or(|framework| framework.shell_wins);
    let shell_value = shell(name).map(|value| ShellValue {
        shape: shape(name, &value),
        wins: shell_wins,
    });
    let from_shell = shell_value.as_ref().is_some_and(|_| shell_wins);
    let mut files: Vec<FileLine> = Vec::new();
    let mut winner: Option<(&AppEnvFile, &Entry)> = None;
    for file in &loaded {
        let entry = assignment(inventory, &file.path, name);
        let status = match entry {
            None => FileStatus::Unset,
            Some(entry) if winner.is_none() => {
                winner = Some((file, entry));
                if from_shell {
                    FileStatus::Overridden
                } else {
                    FileStatus::Used
                }
            }
            Some(_) => FileStatus::Overridden,
        };
        files.push(FileLine {
            file: file.path.clone(),
            link_to: file.link_to.clone(),
            status,
            reason: Some(file.reason.clone()),
            line: entry.map(|entry| entry.line),
            shape: entry.map(|entry| shape(name, read(app, &file.path, entry))),
        });
    }
    files.extend(files_not_loaded(inventory, app, &loaded, name));

    let (source, line) = match winner {
        _ if from_shell => (Some("shell".to_owned()), None),
        Some((file, entry)) => (Some(file.real_path().to_owned()), Some(entry.line)),
        None => match &shell_value {
            Some(_) => (Some("shell".to_owned()), None),
            None => (None, None),
        },
    };
    let is_shell = source.as_deref() == Some("shell");
    let shape = if is_shell {
        shell_value.as_ref().map(|value| value.shape.clone())
    } else if winner.is_some() {
        let values = workspace.values_of(app, mode, shell);
        values
            .get(name)
            .map(|value| shape_among(name, value, &values))
    } else {
        None
    };
    let default_mode = default_mode(app);
    let mut answer = AppAnswer {
        app: label(app).to_owned(),
        name: app.name.clone(),
        framework: app.framework.map(|framework| framework.id.clone()),
        framework_name: app.framework.map(|framework| framework.name.clone()),
        mode: mode.or(default_mode).map(str::to_owned),
        direct,
        source,
        line,
        shape,
        shell: shell_value,
        files,
        hints: Vec::new(),
    };
    let subject = Subject {
        inventory,
        app,
        name,
        winner: winner.filter(|_| !is_shell),
        shell,
    };
    answer.hints = subject.hints(&answer);
    answer
}

/// The mode an app is in when nobody names one. `None` when no env file depends on it.
fn default_mode(app: &App) -> Option<&str> {
    let framework = app.framework?;
    let has_modes = framework.load_order.iter().any(|it| it.contains("{mode}"));
    let mode = framework.default_mode.as_str();
    (has_modes && mode != NO_MODE).then_some(mode)
}

/// The prefix that makes the framework of `app` send `name` to the browser.
fn public_prefix(inventory: &Inventory, app: &App, name: &str) -> Option<&'static str> {
    let prefix = app.framework?.public_prefix(name)?;
    (!ignores_prefixes(inventory, app)).then_some(prefix)
}

/// Whether the names of variables do not decide what the browser gets. From SvelteKit 3 on,
/// `src/env.ts` does.
fn ignores_prefixes(inventory: &Inventory, app: &App) -> bool {
    if app.framework.is_none_or(|it| it.id != "sveltekit") {
        return false;
    }
    let path = inventory.workspace.root.join(&app.dir).join("package.json");
    let text = fs::read_to_string(path).unwrap_or_default();
    let package: Value = serde_json::from_str(&text).unwrap_or_default();
    ["devDependencies", "dependencies"].iter().any(|section| {
        let version = package[section]["@sveltejs/kit"].as_str();
        let version = version.map(|it| it.trim_start_matches(|c: char| !c.is_ascii_digit()));
        let major = version.and_then(|it| it.split('.').next()?.parse::<u32>().ok());
        major.is_some_and(|major| major >= 3)
    })
}

/// The value of `entry` as `app` would read it, before anything is filled in.
fn read<'a>(app: &App, path: &str, entry: &'a Entry) -> &'a str {
    let loader = app.loader(path);
    loader.map_or(entry.value.as_str(), |loader| loader.read(entry))
}

/// Env files with the variable that the app does not load in this mode.
fn files_not_loaded(
    inventory: &Inventory,
    app: &App,
    loaded: &[AppEnvFile],
    name: &str,
) -> Vec<FileLine> {
    let workspace = &inventory.workspace;
    let has = |files: &[AppEnvFile], path: &str| files.iter().any(|it| it.real_path() == path);
    let is_loaded = |file: &EnvFile| has(loaded, &file.path);
    let mut modes: BTreeSet<&str> = MODES.iter().copied().collect();
    modes.extend(default_mode(app));
    let mut lines = Vec::new();
    for file in &workspace.env_files {
        if file.is_example() || file.is_link() || is_loaded(file) {
            continue;
        }
        let Some(entry) = file.document.get(name) else {
            continue;
        };
        let modes: Vec<String> = modes
            .iter()
            .filter(|mode| has(&workspace.env_files_of(app, Some(mode)), &file.path))
            .map(|mode| (*mode).to_owned())
            .collect();
        let others = workspace.apps.iter();
        let others = others.filter(|it| it.is_app && has(&it.env_files, &file.path));
        let others: Vec<String> = others.map(|app| label(app).to_owned()).collect();
        let status = if !modes.is_empty() {
            FileStatus::OtherMode { modes }
        } else if !others.is_empty() {
            FileStatus::OtherApp { apps: others }
        } else {
            FileStatus::NotLoaded
        };
        lines.push(FileLine {
            file: file.path.clone(),
            link_to: None,
            status,
            reason: None,
            line: Some(entry.line),
            shape: Some(shape(name, read(app, &file.path, entry))),
        });
    }
    // Files of this app in another mode say more than files of other apps.
    lines.sort_by_key(|line| match line.status {
        FileStatus::OtherMode { .. } => 0,
        FileStatus::OtherApp { .. } => 1,
        _ => 2,
    });
    lines
}

/// What [`answer`] knows when it looks for mistakes.
struct Subject<'a> {
    inventory: &'a Inventory,
    app: &'a App,
    name: &'a str,
    /// The assignment the app uses, unless the shell wins.
    winner: Option<(&'a AppEnvFile, &'a Entry)>,
    shell: &'a dyn Fn(&str) -> Option<String>,
}

impl Subject<'_> {
    fn hints(&self, answer: &AppAnswer) -> Vec<Hint> {
        let mut hints = Vec::new();
        self.value_hints(answer, &mut hints);
        self.browser_hints(answer, &mut hints);
        self.turbo_hint(answer, &mut hints);
        let Some(framework) = self.app.framework else {
            return hints;
        };
        // What a framework without env files says about them is why the app gets nothing.
        if self.winner.is_some() || framework.load_order.is_empty() {
            hints.push(Hint::note(&framework.restart_hint));
        }
        if self.winner.is_some() && self.public_prefix().is_some() {
            hints.extend(framework.rebuild_hint.as_ref().map(Hint::note));
        }
        hints
    }

    fn public_prefix(&self) -> Option<&str> {
        public_prefix(self.inventory, self.app, self.name)
    }

    /// Turborepo in strict mode drops variables from outside the app that it does not know.
    fn turbo_hint(&self, answer: &AppAnswer, hints: &mut Vec<Hint>) {
        let dir = self.app.dir.as_str();
        // A script of the root loads the file before turbo starts the app.
        let is_from_root = self.winner.is_some_and(|(file, _)| match &file.reason {
            LoadReason::Script { file, .. } => file == "package.json" && !dir.is_empty(),
            _ => false,
        });
        let is_from_outside = is_from_root || answer.source.as_deref() == Some("shell");
        let turbo = self.inventory.turbo.as_ref();
        let is_strict = turbo.is_some_and(|turbo| !turbo.is_loose(dir));
        if is_from_outside && is_strict && self.inventory.is_missing_in_turbo(self.app, self.name) {
            hints.push(Hint::warning(format!(
                "`turbo.json` does not list {}, so tasks that Turborepo runs do not get it. Add \
                 it to `env` or `globalEnv`.",
                self.name
            )));
        }
    }

    /// Mistakes in the assignment that wins.
    fn value_hints(&self, answer: &AppAnswer, hints: &mut Vec<Hint>) {
        let name = self.name;
        let first_file = answer.files.iter().find(|file| file.line.is_some());
        if answer.source.as_deref() == Some("shell") {
            let overridden = first_file.filter(|file| file.status == FileStatus::Overridden);
            if let Some(file) = overridden {
                hints.push(Hint::warning(format!(
                    "Your shell sets {name}, so changing it in `{}` does nothing. Run \
                     `unset {name}` to use the file.",
                    file.file
                )));
            }
        }
        if automatic::set_by(name) == Some("Node tools") && first_file.is_some() {
            hints.push(Hint::warning(format!(
                "Leave {name} out of env files. The dev server, the build and the test runner \
                 each set the right value."
            )));
        }
        let Some((file, entry)) = self.winner else {
            return;
        };
        let path = file.real_path();
        let loader = self.app.loader(&file.path);
        if read(self.app, &file.path, entry).is_empty() {
            let mut lines = answer.files.iter();
            let hidden = lines.find(|line| {
                let kind = line.shape.as_ref().map(|shape| shape.kind);
                line.status == FileStatus::Overridden && kind != Some(ShapeKind::Empty)
            });
            hints.push(Hint::warning(match hidden {
                Some(hidden) => format!(
                    "The empty line in `{path}` hides the value in `{}`. Remove the line or fill \
                     it in.",
                    hidden.file
                ),
                None => {
                    format!("`{path}` has the name but no value, so the app gets an empty string.")
                }
            }));
        }
        let Some(document) = self.inventory.workspace.env_file(path) else {
            return;
        };
        let document = &document.document;
        let count = document.entries.iter().filter(|it| it.key == name).count();
        if count > 1 {
            hints.push(Hint::warning(format!(
                "`{path}` sets it {count} times. The last one, on line {}, wins.",
                entry.line
            )));
        }
        if let Some(hint) = reading_hint(loader, path, entry) {
            hints.push(hint);
        }
        self.expansion_hints(loader, path, entry, hints);
    }

    /// `$VAR` in the value.
    fn expansion_hints(
        &self,
        loader: Option<Loader>,
        path: &str,
        entry: &Entry,
        hints: &mut Vec<Hint>,
    ) {
        if !entry.readings().any(|value| value.contains('$')) {
            return;
        }
        let loader = loader.unwrap_or(Loader::Dotenv);
        let used = loader.references(entry);
        let framework = self.app.framework;
        let variables = self.inventory.workspace.variables_of(self.app, None);
        let has_value = |name: &str| {
            (self.shell)(name).is_some() || variables.iter().any(|it| it.entry.key == name)
        };
        // The text after a `$` can be a piece of a password, so only names that are variables of
        // the app are shown.
        let known = used.iter().map(|it| it.name.as_str());
        let known: BTreeSet<&str> = known.filter(|name| has_value(name)).collect();
        let tool = framework.map_or("the app", |framework| framework.name.as_str());
        if used.is_empty() {
            // Whoever writes single quotes for a loader that fills in the rest wants the `$`.
            let is_meant = entry.quote == Some('\'') && loader != Loader::Dotenv;
            let mut names = references(&entry.value).into_iter();
            if let Some(name) = names.find(|name| !is_meant && has_value(name)) {
                hints.push(Hint::warning(format!(
                    "The value has `${name}` in it, but {tool} does not fill that in: the app \
                     gets the text as it is."
                )));
            }
            return;
        }
        if !known.is_empty() {
            let known = known.into_iter().collect::<Vec<_>>().join(", ");
            let text = format!("{tool} fills in {known} from the other variables.");
            hints.push(Hint::note(text));
        }
        if used.iter().any(|it| it.drops && !has_value(&it.name)) {
            let fix = match loader {
                Loader::PythonDotenv => "python-dotenv has no sign that keeps it.",
                Loader::Compose
                | Loader::RubyDotenv
                | Loader::Godotenv
                | Loader::Phpdotenv
                | Loader::Symfony => "Single quotes keep it.",
                _ => "Write `\\$` for a plain dollar sign.",
            };
            hints.push(Hint::warning(format!(
                "Line {} of `{path}` has a `$` with a name behind it that is not set, so {tool} \
                 drops that part. {fix}",
                entry.line
            )));
        }
    }

    /// Browser code that reads the variable, and secrets that reach the browser.
    fn browser_hints(&self, answer: &AppAnswer, hints: &mut Vec<Hint>) {
        let Some(framework) = self.app.framework else {
            return;
        };
        let name = self.name;
        if ignores_prefixes(self.inventory, self.app) {
            return;
        }
        let is_public = self.public_prefix().is_some();
        let files = answer.files.iter();
        let entries = files.filter_map(|file| assignment(self.inventory, &file.file, name));
        let mut values = entries
            .map(|entry| entry.value.as_str())
            .filter(|value| !value.is_empty())
            .peekable();
        // Keys such as `pk_live_...` are made for the browser, whatever their name says.
        let is_secret = if values.peek().is_some() {
            values.any(|value| is_public_secret(name, value))
        } else {
            rules().is_secret_name(name)
        };
        if is_public && is_secret {
            hints.push(Hint::warning(format!(
                "{name} goes into the browser bundle, where everyone can read it. Move it to \
                 server code under a name without the prefix, then replace the key."
            )));
        }
        let mut mentions = self.inventory.mentions(name);
        let in_browser = mentions.find(|mention| {
            mention.usage.context == UsageContext::Client
                && mention.scope == Scope::App
                && self.inventory.runs_mention(self.app, mention)
        });
        let prefix = framework.public_prefixes.first();
        let (Some(mention), Some(prefix)) = (in_browser, prefix.filter(|_| !is_public)) else {
            return;
        };
        let place = format!("`{}:{}`", mention.usage.file, mention.usage.line);
        let framework = &framework.name;
        hints.push(if rules().public_prefix(name).is_some() {
            // Only its prefix, which is the one of another framework, speaks of the browser.
            Hint::note(format!(
                "By default {framework} only sends names that start with {prefix} to the browser. \
                 Code there has {name} only when the project passes it on."
            ))
        } else if is_secret {
            Hint::warning(format!(
                "Browser code reads it in {place}, where {framework} leaves it undefined. Read it \
                 on the server and pass on only what the page needs."
            ))
        } else if self.is_read_on_server() {
            Hint::note(format!(
                "Browser code reads it in {place}, where {framework} leaves it undefined unless \
                 the server passes it on. By default only names that start with {prefix} get there."
            ))
        } else {
            Hint::warning(format!(
                "Browser code reads it in {place}, but {framework} only sends names that start \
                 with {prefix} there. Rename it to {prefix}{name}."
            ))
        });
    }

    /// Whether code that the app runs on the server reads the variable. Then another name would
    /// take it away from there.
    fn is_read_on_server(&self) -> bool {
        self.inventory.mentions(self.name).any(|mention| {
            mention.usage.context == UsageContext::Server
                && mention.scope == Scope::App
                && self.inventory.runs_mention(self.app, &mention)
        })
    }
}

/// A hint when the loader reads something else than the line seems to say.
fn reading_hint(loader: Option<Loader>, path: &str, entry: &Entry) -> Option<Hint> {
    let other = entry.other_reading.as_ref()?;
    let line = entry.line;
    let is_cut = entry.quote.is_none() && other.starts_with(entry.value.as_str());
    match loader {
        Some(loader) if is_cut && loader.stops_at_every_hash() => Some(Hint::warning(format!(
            "The value on line {line} of `{path}` stops at the first `#`. Put it in quotes to \
             keep the rest."
        ))),
        None => Some(Hint::warning(format!(
            "Tools do not agree on the value on line {line} of `{path}`{}, and nothing here says \
             which one reads it. Put it in single quotes.",
            if is_cut {
                ": some stop at the first `#`"
            } else {
                ""
            }
        ))),
        Some(_) => None,
    }
}

/// Names behind a `$` in a value.
fn references(value: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for (at, _) in value.match_indices('$') {
        if value[..at].ends_with(['\\', '$']) {
            continue;
        }
        let rest = &value[at + 1..];
        let rest = rest.strip_prefix('{').unwrap_or(rest);
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
        let name = &rest[..end.unwrap_or(rest.len())];
        if is_env_name(name) {
            found.push(name);
        }
    }
    found
}

/// Whether nobody starts `app` by itself, so that it has no env file of its own.
fn is_library(app: &App) -> bool {
    !app.is_app && !app.dir.is_empty()
}

/// The file to add a missing variable to, and whether it is in git. `None` for a library, which
/// gets its values from the app that runs it, and when nothing in the app reads env files.
fn file_to_edit(inventory: &Inventory, app: &App) -> Option<(String, bool)> {
    let loads_none = app.env_files.is_empty()
        && app.file_elsewhere().is_none()
        && app.framework.is_some_and(|it| it.load_order.is_empty());
    (!is_library(app) && !loads_none).then(|| file_of_new(&inventory.workspace, app))
}

/// Who has to set a variable that only a library reads.
fn who_sets_it(inventory: &Inventory, library: &App) -> String {
    let apps = inventory.workspace.apps.iter();
    let apps = apps.filter(|app| app.is_app && inventory.runs(app, library));
    let apps: Vec<String> = apps.map(|app| format!("`{}`", label(app))).collect();
    let name = label(library);
    if apps.is_empty() {
        return format!(
            "`{name}` is a library, and no app here is known to use it. Whatever runs its code has \
             to set the variable."
        );
    }
    format!(
        "`{name}` is a library, so the apps that use it have to set the variable: {}.",
        apps.join(", ")
    )
}

fn page(why: &Why, project: &Project, args: &WhyArgs) -> Page {
    let mut page = Page::new();
    for explanation in &why.variables {
        page.end_section();
        let view = View {
            it: explanation,
            root: &why.root,
            project,
            details: args.details,
        };
        view.add_to(&mut page);
    }
    let not_read = &project.inventory.workspace.not_read_env_files;
    if !not_read.is_empty() {
        page.add(super::scan::not_read(not_read));
    }
    page
}

/// One explanation on its way to the terminal.
struct View<'a> {
    it: &'a Explanation,
    root: &'a Path,
    project: &'a Project,
    details: bool,
}

impl View<'_> {
    fn add_to(&self, page: &mut Page) {
        self.headline(page);
        let apps: &[AppAnswer] = match self.it.verdict {
            // The files of the project have nothing to say about it.
            Verdict::Automatic | Verdict::Unknown => &[],
            _ => &self.it.apps,
        };
        if let [app] = apps {
            let facts = self.facts(app);
            if !facts.is_empty() {
                page.line(facts);
            }
        }
        self.hints(true, page);
        match apps {
            [] => {}
            [app] => self.one_app(app, page),
            apps => self.many_apps(apps, page),
        }
        self.places(page);
        self.hints(false, page);
        self.about(page);
    }

    /// The answer, and what to do when there is none.
    fn headline(&self, page: &mut Page) {
        let it = self.it;
        let name = &it.variable;
        let count = it.apps.len();
        let with_value = it.apps.iter().filter(|app| app.source.is_some()).count();
        match it.verdict {
            Verdict::Set => {
                let from = match it.apps.as_slice() {
                    [app] => Text::from(" comes from ") + self.source(app),
                    _ => Text::from(format!(" is set for all {count} apps that read it")),
                };
                page.line(mark(Tone::Good) + " " + strong(name) + from);
            }
            Verdict::Partly => {
                let text = format!(" is set for {with_value} of {count} apps that read it");
                page.line(mark(Tone::Warn) + " " + strong(name) + text);
            }
            Verdict::Automatic => {
                let who = it.set_by.unwrap_or("the system");
                let callout = Callout::new(Tone::Info, &format!("{name} is set by {who}"));
                page.add(callout.detail("It does not belong in an env file."));
            }
            Verdict::Missing | Verdict::Unknown => page.add(self.not_set()),
        }
    }

    fn not_set(&self) -> Callout {
        let it = self.it;
        let name = &it.variable;
        let is_optional = it.optional_by.is_some();
        let title = match it.verdict {
            Verdict::Unknown => format!("There is no {name} in this project"),
            _ if is_optional => format!("{name} is not set, but optional"),
            _ => format!("{name} is not set"),
        };
        let tone = if is_optional { Tone::Warn } else { Tone::Bad };
        let mut callout = Callout::new(tone, &title);
        if let [first, others @ ..] = it.suggestions.as_slice() {
            let is_read = it.used_in.iter().any(|package| package.scope == Scope::App);
            if is_read {
                let places = self.project.inventory.set_in(first);
                let first_place = places.first();
                let file = first_place.map_or("an env file", |place| place.file.as_str());
                let text =
                    format!("`{file}` has `{first}`, which nothing reads. A typing mistake?");
                callout = callout.detail(marked(&text));
                return match quote_name(first) {
                    Some(first) => callout.next_step(&format!("envsift fix {first}"), "renames it"),
                    None => callout,
                };
            }
            let mut question = Text::from("Did you mean ") + strong(first);
            for other in others {
                question += " or ";
                question += strong(other);
            }
            callout = callout.detail(question + "?");
            return match quote_name(first) {
                Some(first) => callout.next_step(&format!("envsift why {first}"), ""),
                None => callout,
            };
        }
        if it.verdict == Verdict::Unknown {
            return callout.detail("No code, env file or example file has this name.");
        }
        let app = match it.apps.as_slice() {
            [app] => self.project.inventory.workspace.app(&app.app),
            _ => None,
        };
        let own = app.and_then(|app| file_to_edit(&self.project.inventory, app));
        if let Some(app) = app.filter(|app| is_library(app)) {
            callout = callout.detail(marked(&who_sets_it(&self.project.inventory, app)));
        } else if let Some(place) = it.other_apps.first() {
            let mut text = format!("`{}` gets it from `{}`.", place.app, place.place.file);
            if let Some((own, _)) = own {
                let _ = write!(
                    text,
                    " This app does not load that file: add it to `{own}` too."
                );
            }
            callout = callout.detail(marked(&text));
        } else if let Some((file, is_in_git)) = own {
            let add = if is_optional {
                "If you need it, add"
            } else {
                "Add"
            };
            let mut text = format!("{add} `{name}=` to `{file}`, then restart the app.");
            if is_in_git && it.secret_like {
                text += " That file is in git, so the value of a secret belongs somewhere else.";
            }
            callout = callout.detail(marked(&text));
        }
        if let Some(place) = &it.optional_by {
            let place = location(self.root, &place.file, place.line);
            let text = Text::from("The code can do without it: ");
            callout = callout.detail(text + place);
        }
        if let Some(place) = &it.needed_by {
            let place = location(self.root, &place.file, place.line);
            callout = callout.detail(Text::from("The app does not start without it: ") + place);
        }
        if let Some(place) = it.documented_in.first() {
            let listed = Text::from("Described in ");
            callout = callout.detail(listed + location(self.root, &place.file, place.line));
        }
        if self.project.inventory.is_fresh_clone() {
            callout = callout.next_step("envsift setup", FRESH_CLONE);
        }
        callout
    }

    fn source(&self, app: &AppAnswer) -> Text {
        match (app.source.as_deref(), app.line) {
            (Some(file), Some(line)) => location(self.root, file, line),
            (Some(_), None) => Text::from("your shell"),
            (None, _) => warn("not set"),
        }
    }

    /// `apps/web · Next.js · development mode`.
    fn facts(&self, app: &AppAnswer) -> Text {
        let mut facts = Vec::new();
        if self.project.has_many() {
            let is_root = app.app == ".";
            let name = if is_root { &app.name } else { &app.app };
            facts.push(name.clone());
        }
        facts.extend(app.framework_name.clone());
        facts.extend(app.mode.as_ref().map(|mode| format!("{mode} mode")));
        dim(facts.join(" · "))
    }

    /// The files of one app in the order it reads them.
    fn one_app(&self, app: &AppAnswer, page: &mut Page) {
        let (unset, lines): (Vec<&FileLine>, Vec<&FileLine>) = app
            .files
            .iter()
            .partition(|file| file.status == FileStatus::Unset);
        if app.files.is_empty() {
            page.section("Env files", "");
            let inventory = &self.project.inventory;
            let owner = inventory.workspace.app(&app.app);
            let could_load = owner.is_some_and(|it| file_to_edit(inventory, it).is_some());
            page.line(dim(if owner.is_some_and(is_library) {
                "A library gets its values from the app that runs it."
            } else if could_load {
                "None of the env files that this app loads exists yet."
            } else {
                "This app loads no env file."
            }));
        } else {
            page.section("Env files", "the first one with the variable wins");
        }
        let mut table = Table::new([
            Column::new("").path(),
            Column::new("").shorten().optional(),
            Column::new("").shorten(),
        ]);
        for file in lines {
            let tone = match file.status {
                FileStatus::Used => Tone::Good,
                FileStatus::Overridden => Tone::Warn,
                _ => Tone::Dim,
            };
            let place = location(self.root, &file.file, file.line.unwrap_or(1));
            let looks = file.shape.as_ref().map(describe).unwrap_or_default();
            table.row([mark(tone) + " " + place, looks, status_text(file)]);
        }
        page.add(table);
        if !unset.is_empty() {
            page.line(not_in(&unset));
        }
        if let Some(shell) = &app.shell {
            let text = if shell.wins {
                " has it too, and wins over env files: "
            } else {
                " has it too, but env files win: "
            };
            page.line(mark(Tone::Warn) + " your shell" + text + describe(&shell.shape));
        }
        page.end_section();
    }

    /// Which app gets it from where.
    fn many_apps(&self, apps: &[AppAnswer], page: &mut Page) {
        let mut table = Table::new([
            Column::new("App"),
            Column::new("Comes from").path(),
            Column::new("Value").shorten().optional(),
        ]);
        for app in apps {
            let looks = match (&app.shape, app.direct) {
                (Some(shape), _) => describe(shape),
                (None, Some(false)) => dim("read only in shared packages"),
                (None, _) => Text::new(),
            };
            table.row([strong(&app.app), self.source(app), looks]);
        }
        page.add(table);
    }

    /// Who reads it: each place when there are few, else a count per package.
    fn places(&self, page: &mut Page) {
        let it = self.it;
        if it.used_in.is_empty() {
            if let Some(place) = &it.named_in {
                page.section("Read by", "");
                let place = location(self.root, &place.file, place.line);
                page.line(place + dim("  names it, for example in a schema"));
                page.end_section();
            } else if it.verdict != Verdict::Unknown {
                page.section("Read by", "");
                let package = self.project.inventory.may_be_read_by(&it.variable);
                let text = if let Some(package) = package {
                    format!(
                        "No code here mentions it. The package {package} may read it by itself."
                    )
                } else if automatic::is_read_by_libraries(&it.variable) {
                    "No code here mentions it. A library may read it by itself.".to_owned()
                } else {
                    "Nothing in the code or config mentions it.".to_owned()
                };
                page.line(dim(text));
                page.end_section();
            }
            return;
        }
        let total: usize = it.used_in.iter().map(|package| package.places.len()).sum();
        let packages = plural(it.used_in.len(), "package");
        let note = if it.used_in.len() > 1 {
            format!("{} in {packages}", plural(total, "place"))
        } else {
            plural(total, "place")
        };
        page.section("Read by", &note);
        if self.details || total <= PLACES {
            page.add(self.every_place());
        } else {
            page.add(self.per_package());
        }
        page.end_section();
    }

    fn every_place(&self) -> Table {
        let mut table = Table::new([Column::new("").path(), Column::new("")]);
        for package in &self.it.used_in {
            for place in &package.places {
                let file = location(self.root, &place.file, place.line);
                table.row([file, kind(package.scope, place.context)]);
            }
        }
        table
    }

    fn per_package(&self) -> Table {
        let mut table = Table::new([
            Column::new("Package"),
            Column::new("Uses").right(),
            Column::new("First place").path(),
            Column::new("Runs in").optional(),
        ]);
        for package in self.it.used_in.iter().take(PACKAGES) {
            let Some(first) = package.places.first() else {
                continue;
            };
            let name = if package.package == "." {
                "(root)"
            } else {
                &package.package
            };
            table.row([
                strong(name),
                package.places.len().into(),
                location(self.root, &first.file, first.line),
                kind(package.scope, first.context),
            ]);
        }
        let left = self.it.used_in.len().saturating_sub(PACKAGES);
        if left > 0 {
            table.footer(more(left, "add --details"));
        } else {
            table.footer(dim("Every place: add --details"));
        }
        table
    }

    /// Warnings or notes of every app, each one once.
    fn hints(&self, warnings: bool, page: &mut Page) {
        let apps = &self.it.apps;
        let mut hints: Vec<(&Hint, Vec<&str>)> = Vec::new();
        for app in apps {
            for hint in app.hints.iter().filter(|hint| hint.warning == warnings) {
                match hints.iter_mut().find(|(known, _)| *known == hint) {
                    Some((_, apps)) => apps.push(app.app.as_str()),
                    None => hints.push((hint, vec![app.app.as_str()])),
                }
            }
        }
        if apps.len() > 1 && !warnings {
            // The facts about each framework belong to the answer for one app.
            let names = (quote_name(&self.it.variable), quote_name(&apps[0].app));
            if let (Some(name), Some(app)) = names {
                let command = format!("envsift why {name} --app {app}");
                page.add(next_step(&command, "every file of one app"));
            }
            return;
        }
        let tone = if warnings { Tone::Warn } else { Tone::Dim };
        let mut list = Pairs::new();
        for (hint, affected) in hints {
            let mut text = marked(&hint.text);
            if affected.len() < apps.len() {
                text += dim(format!(" ({})", affected.join(", ")));
            }
            list.entry(mark(tone), text);
        }
        if !list.is_empty() {
            page.add(list);
        }
    }

    fn about(&self, page: &mut Page) {
        let Some(known) = &self.it.known else {
            return;
        };
        let mut pairs = Pairs::new();
        pairs.row("About", known.description.as_str());
        if let Some(url) = &known.docs_url {
            pairs.row("Docs", link(url, url));
        }
        page.add(pairs);
    }
}

fn kind(scope: Scope, runs_in: UsageContext) -> Text {
    match scope {
        Scope::App => context(runs_in),
        Scope::Script => dim("script"),
        Scope::Test => dim("test"),
        Scope::Ci => dim("CI"),
    }
}

fn status_text(file: &FileLine) -> Text {
    let reason = file.reason.as_ref().and_then(reason_text);
    let status = match &file.status {
        FileStatus::Used => good("used"),
        FileStatus::Overridden => warn("overridden"),
        FileStatus::Unset => dim("not in it"),
        FileStatus::OtherMode { modes } => {
            return dim(format!("only in {} mode", modes.join(" and ")));
        }
        FileStatus::OtherApp { apps } => match apps.as_slice() {
            [app] => return dim(format!("only loaded by {app}")),
            _ => {
                return dim(format!(
                    "only loaded by {}",
                    plural(apps.len(), "other app")
                ));
            }
        },
        FileStatus::NotLoaded => return dim("no app loads it"),
    };
    match reason {
        Some(reason) => status + dim(format!(", {reason}")),
        None => status,
    }
}

/// Why an app loads a file, when it is not simply what its framework does.
fn reason_text(reason: &LoadReason) -> Option<String> {
    match reason {
        LoadReason::Framework => None,
        LoadReason::Code { file } => Some(format!("loaded in {file}")),
        LoadReason::Script { script, .. } => Some(format!("loaded by script {script}")),
        LoadReason::Compose { service, .. } => Some(format!("loaded for service {service}")),
        LoadReason::Workspace => Some("loaded for every app".to_owned()),
    }
}

/// `Not in .env.local, .env` for the files an app loads that do not have the variable.
fn not_in(files: &[&FileLine]) -> Text {
    let names: Vec<&str> = files.iter().map(|file| file.file.as_str()).collect();
    let listed = names.iter().take(4).copied().collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(4) {
        0 => dim(format!("Also loaded, without it: {listed}")),
        left => dim(format!("Also loaded, without it: {listed} and {left} more")),
    }
}

/// What a value looks like: `Stripe live key`, `Postgres URL on localhost`, `text, 12 long`.
pub(crate) fn describe(shape: &Shape) -> Text {
    if shape.hidden {
        return dim("hidden in this lock");
    }
    let on_host = |what: &str| match &shape.host {
        Some(host) => format!("{what} on {host}"),
        None => what.to_owned(),
    };
    let long = |what: &str| format!("{what}, {} long", shape.length);
    if let Some(provider) = &shape.provider {
        let key = Text::from(format!("{provider} key"));
        return match shape.mode {
            Some(KeyMode::Live) => key + " " + badge(Tone::Warn, "live"),
            Some(KeyMode::Test) => key + " " + badge(Tone::Info, "test"),
            None => key,
        };
    }
    match shape.kind {
        ShapeKind::Empty => warn("empty"),
        ShapeKind::Url => on_host("URL").into(),
        ShapeKind::PostgresUrl => on_host("Postgres URL").into(),
        ShapeKind::MysqlUrl => on_host("MySQL URL").into(),
        ShapeKind::RedisUrl => on_host("Redis URL").into(),
        ShapeKind::MongoUrl => on_host("MongoDB URL").into(),
        ShapeKind::Jwt => match &shape.expires_at {
            Some(time) => format!("JWT until {}", time.get(..10).unwrap_or(time)).into(),
            None => "JWT".into(),
        },
        ShapeKind::PemPrivateKey => "private key".into(),
        ShapeKind::PemCertificate => "certificate".into(),
        ShapeKind::Json => "JSON".into(),
        ShapeKind::Uuid => "UUID".into(),
        ShapeKind::Boolean => "true or false".into(),
        ShapeKind::Number => "number".into(),
        ShapeKind::Email => "email address".into(),
        ShapeKind::Secret => long("secret").into(),
        ShapeKind::Base64 | ShapeKind::Hex | ShapeKind::Text => long("text").into(),
    }
}

#[cfg(test)]
mod tests {
    use envsift_core::shape::HIDDEN_VALUE;

    use super::*;

    #[test]
    fn finds_names_behind_a_dollar_sign() {
        assert_eq!(references("plain text, 5$").len(), 0);
        let url = "http://$HOST:${PORT:-3000}/${PATH_PREFIX}";
        assert_eq!(references(url), ["HOST", "PORT", "PATH_PREFIX"]);
        // Escaped, and not a name.
        assert_eq!(references(r"pa\$WORD $$ESCAPED $1").len(), 0);
    }

    #[test]
    fn describes_values_without_showing_them() {
        let looks = |name: &str, value: &str| {
            let mut page = Page::new();
            page.line(describe(&shape(name, value)));
            page.to_plain(80).trim_end().to_owned()
        };
        assert_eq!(looks("PORT", ""), "empty");
        assert_eq!(looks("PORT", "3000"), "number");
        assert_eq!(looks("API_TOKEN", HIDDEN_VALUE), "hidden in this lock");
        assert_eq!(looks("DEBUG", "true"), "true or false");
        let url = "postgres://app:hunter2@localhost:5432/app";
        assert_eq!(looks("DATABASE_URL", url), "Postgres URL on localhost");
        assert_eq!(looks("GREETING", "hello world"), "text, 11 long");
        let key = format!("sk_live_{}", "FAKE".repeat(6));
        assert_eq!(looks("STRIPE_SECRET_KEY", &key), "Stripe key [live]");
    }
}
