//! What the screens show about a repository. Everything about variables that comes from another
//! part of envsift goes through this file, so the screens do not depend on it.
//!
//! [`read`] sends a [`Project`] as soon as the env files are known and better ones after it has
//! read the code. They hold names, places and what values look like, never values.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{EnvFile, in_git_repo};
use envsift_core::findings::{self, Finding, FindingInput, FindingKind, is_builtin, is_secret_like};
use envsift_core::needs::{self, Need};
use envsift_core::rules::{Severity, known_var, rules};
use envsift_core::scanner::{ScanOptions, ScanResult, Scope, Usage, UsageContext, scan};
use envsift_core::shape::{Shape, shape};
use envsift_core::time::now_unix;
use envsift_core::turbo::Turbo;
use envsift_core::workspace::{App, Workspace};

use crate::error::CliError;
use crate::ui::{Tone, plural};

/// Languages whose files configure or start things. A name in them does not have to be set.
const CONFIG_LANGUAGES: &[&str] = &[
    "compose",
    "dockerfile",
    "kubernetes",
    "shell",
    "toml",
    "vercel",
];

/// A place in a file of the repository.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    /// Path relative to the root.
    pub file: String,
    /// 1-based line.
    pub line: usize,
}

impl Place {
    fn new(file: &str, line: usize) -> Self {
        Self {
            file: file.to_owned(),
            line,
        }
    }
}

/// A repository as the screens show it.
#[derive(Debug, Clone, Default)]
pub struct Project {
    pub root: PathBuf,
    /// The apps, without libraries that have no variables. The root comes first.
    pub apps: Vec<AppInfo>,
    /// The app around the folder envsift was started in.
    pub here: Option<usize>,
    /// Every variable, sorted by name.
    pub variables: Vec<Variable>,
    /// What needs attention, the worst first.
    pub problems: Vec<Problem>,
    /// Env files with values, links left out.
    pub env_files: usize,
    /// Files with code, `None` while they are not read yet.
    pub files_scanned: Option<usize>,
    /// Files that could not be read.
    pub unreadable: usize,
    /// Whether turbo runs the packages.
    pub has_turbo: bool,
    /// Folders where an env file can appear, change or go away.
    pub folders: BTreeSet<PathBuf>,
}

/// One app.
#[derive(Debug, Clone)]
pub struct AppInfo {
    /// Short name for lists: the folder without `apps/` or `packages/`.
    pub label: String,
    /// Folder relative to the root, empty for the root.
    pub dir: String,
    /// Display name of the framework.
    pub framework: Option<String>,
    pub is_app: bool,
    /// Files with values it loads, highest precedence first.
    pub files: Vec<AppFile>,
    /// The template that documents its variables.
    pub example: Option<String>,
}

impl AppInfo {
    fn loads(&self, path: &str) -> bool {
        self.files.iter().any(|file| file.path == path)
    }
}

/// An env file that an app loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppFile {
    pub path: String,
    /// Whether git has it, so that everybody with access can read what is written there.
    pub tracked: bool,
}

/// One variable.
#[derive(Debug, Clone)]
pub struct Variable {
    pub name: String,
    /// Whether the name or a value says that it is a secret.
    pub secret: bool,
    /// The most important code that reads it. `None` when nothing does.
    pub scope: Option<Scope>,
    /// By position in [`Project::apps`]. Apps that neither read nor set it are left out.
    pub apps: BTreeMap<usize, InApp>,
    /// Where code mentions it, the app's own code first.
    pub uses: Vec<Use>,
    /// Env files that set it.
    pub set_in: Vec<Place>,
    /// Templates that list it.
    pub documented_in: Vec<Place>,
    /// Where the code stops without it.
    pub needed_by: Option<Place>,
    pub about: Option<About>,
}

/// What is known about a common variable.
#[derive(Debug, Clone)]
pub struct About {
    pub description: String,
    pub url: Option<String>,
}

/// A mention in code.
#[derive(Debug, Clone)]
pub struct Use {
    pub place: Place,
    pub scope: Scope,
    pub context: UsageContext,
}

/// A variable in one app.
#[derive(Debug, Clone, Default)]
pub struct InApp {
    /// Who reads it.
    pub read: Read,
    /// The value it gets.
    pub value: Option<Value>,
    /// Whether turbo.json lists it. `None` when turbo does not run the app.
    pub in_turbo: Option<bool>,
}

/// Who reads a variable in an app, from strong to weak.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Read {
    #[default]
    No,
    /// Only a package the app depends on. The app may never run that code.
    Shared,
    /// The app's own code.
    Own,
}

/// What a value looks like and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Value {
    pub shape: Shape,
    pub place: Place,
    /// Other files the app loads that set it too, but lose.
    pub overridden: Vec<String>,
}

/// How a variable is doing in an app, for one cell of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cell<'a> {
    /// The app has nothing to do with it.
    None,
    Set(&'a Value),
    /// It has an empty value.
    Empty,
    /// Code reads it, nothing sets it, and nothing says that this is a problem.
    Unset,
    /// The app does not start without it.
    Missing,
}

impl Variable {
    /// How it is doing in an app.
    pub fn cell(&self, app: usize) -> Cell<'_> {
        let Some(in_app) = self.apps.get(&app) else {
            return Cell::None;
        };
        match &in_app.value {
            Some(value) if value.shape.length == 0 => Cell::Empty,
            Some(value) => Cell::Set(value),
            None if in_app.read == Read::Own && self.needed_by.is_some() => Cell::Missing,
            None => Cell::Unset,
        }
    }

    /// Whether an app does not start without it.
    pub fn is_missing(&self) -> bool {
        self.apps.keys().any(|app| self.cell(*app) == Cell::Missing)
    }

    /// Whether a value is set that no code reads.
    pub fn is_unused(&self) -> bool {
        self.scope.is_none() && !self.set_in.is_empty() && !is_builtin(&self.name)
    }

    /// Whether code reads it that no template lists it for.
    pub fn is_undocumented(&self) -> bool {
        self.scope == Some(Scope::App) && self.documented_in.is_empty() && !is_builtin(&self.name)
    }
}

/// Something that needs attention.
#[derive(Debug, Clone)]
pub struct Problem {
    pub severity: Severity,
    /// What it is about: a variable, a file or a number of variables.
    pub what: String,
    /// Why it matters, in a few words.
    pub why: String,
    pub fix: Fix,
    /// The apps it concerns, by position. Empty: the whole repository.
    pub apps: BTreeSet<usize>,
}

impl Problem {
    /// The tone of its mark.
    pub fn tone(&self) -> Tone {
        match self.severity {
            Severity::Critical | Severity::High => Tone::Bad,
            Severity::Medium | Severity::Low => Tone::Warn,
            Severity::Info => Tone::Dim,
        }
    }
}

/// What Enter does about a problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    /// Type a value.
    Set { name: String, app: Option<usize> },
    /// Fill in a random value and save it.
    Generate { name: String, app: Option<usize> },
    /// Show the variable.
    Look { name: String },
    /// Show all variables of a kind.
    List(Filter),
    /// Open a file in the editor.
    Edit(Place),
    /// Add names to a template.
    Document { file: String, names: Vec<String> },
    /// Add a file to `.gitignore`.
    Ignore { file: String },
    /// Run an envsift command outside the app.
    Run(&'static [&'static str]),
}

impl Fix {
    /// The word next to the problem.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Set { .. } => "set",
            Self::Generate { .. } => "generate",
            Self::Look { .. } => "look",
            Self::List(_) => "list",
            Self::Edit(_) => "open",
            Self::Document { .. } => "add",
            Self::Ignore { .. } => "ignore",
            Self::Run(_) => "run",
        }
    }
}

/// Which variables a list shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    /// An app does not start without it.
    Missing,
    /// Set, but nothing reads it.
    Unused,
    /// No template lists it.
    Undocumented,
    Secrets,
}

impl Filter {
    /// Every filter, in the order a key goes through them.
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Missing,
        Self::Undocumented,
        Self::Unused,
        Self::Secrets,
    ];

    /// The name above the list.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Missing => "missing",
            Self::Unused => "never read",
            Self::Undocumented => "not in the example",
            Self::Secrets => "secrets",
        }
    }

    /// Whether it shows a variable.
    pub fn keeps(self, variable: &Variable) -> bool {
        match self {
            Self::All => true,
            Self::Missing => variable.is_missing(),
            Self::Unused => variable.is_unused(),
            Self::Undocumented => variable.is_undocumented(),
            Self::Secrets => variable.secret,
        }
    }
}

/// Reads the repository around `start`. `report` gets a project after each step that finds
/// something new, and stops the work by returning `false`.
pub fn read(start: &Path, report: &dyn Fn(Project) -> bool) -> Result<(), CliError> {
    let workspace =
        Workspace::discover(start).map_err(|error| CliError::Usage(error.to_string()))?;
    if !report(build(&workspace, start, None, &BTreeMap::new())) {
        return Ok(());
    }
    let scanned = scan(&workspace.root, &ScanOptions::default())
        .map_err(|error| CliError::Usage(error.to_string()))?;
    let code = Code {
        turbo: Turbo::read(&workspace),
        scanned,
    };
    let project = build(&workspace, start, Some(&code), &BTreeMap::new());
    let open = without_value(&project);
    if !report(project) || open.is_empty() {
        return Ok(());
    }
    let mut needs = needs::find(&workspace.root, &open)
        .map_err(|error| CliError::Usage(error.to_string()))?;
    needs.retain(|_, need| need.required);
    if !needs.is_empty() {
        report(build(&workspace, start, Some(&code), &needs));
    }
    Ok(())
}

/// What the code says.
struct Code {
    scanned: ScanResult,
    turbo: Option<Turbo>,
}

/// Names that an app's own code reads and that have no value there.
fn without_value(project: &Project) -> BTreeSet<String> {
    let variables = project.variables.iter();
    let open = variables.filter(|variable| {
        let mut apps = variable.apps.values();
        apps.any(|app| app.read == Read::Own && app.value.is_none())
    });
    open.map(|variable| variable.name.clone()).collect()
}

fn build(
    workspace: &Workspace,
    start: &Path,
    code: Option<&Code>,
    needs: &BTreeMap<String, Need>,
) -> Project {
    let mut variables = Variables::default();
    for file in workspace.env_files.iter().filter(|file| !file.is_link()) {
        variables.add_file(file);
    }
    for (position, app) in workspace.apps.iter().enumerate() {
        variables.add_values(workspace, position, app);
    }
    if let Some(code) = code {
        variables.add_uses(workspace, &code.scanned.usages);
        if let Some(turbo) = &code.turbo {
            variables.add_turbo(workspace, turbo);
        }
    }
    for (name, need) in needs {
        if let Some(variable) = variables.0.get_mut(name) {
            variable.needed_by = Some(Place::new(&need.file, need.line));
        }
    }

    let apps = workspace.apps.iter().map(|app| describe(workspace, app));
    let mut apps: Vec<AppInfo> = apps.collect();
    shorten_labels(&mut apps);
    let real_files = workspace.env_files.iter();
    let real_files = real_files.filter(|file| !file.is_example() && !file.is_link());
    let mut project = Project {
        root: workspace.root.clone(),
        here: workspace
            .app_at(start)
            .and_then(|app| workspace.apps.iter().position(|it| it.dir == app.dir)),
        apps,
        variables: variables.0.into_values().collect(),
        problems: Vec::new(),
        env_files: real_files.count(),
        files_scanned: code.map(|code| code.scanned.files_scanned),
        unreadable: code.map_or(0, |code| code.scanned.unreadable.len()),
        has_turbo: code.is_some_and(|code| code.turbo.is_some()),
        folders: folders(workspace),
    };
    let usages = code.map(|code| code.scanned.usages.as_slice());
    project.problems = problems(workspace, &project, usages.unwrap_or_default());
    project
}

fn describe(workspace: &Workspace, app: &App) -> AppInfo {
    let files = app.env_files.iter().filter_map(|file| {
        let path = file.real_path();
        Some(AppFile {
            path: path.to_owned(),
            tracked: workspace.env_file(path)?.tracked,
        })
    });
    AppInfo {
        label: app.dir.clone(),
        dir: app.dir.clone(),
        framework: app.framework.map(|framework| framework.name.clone()),
        is_app: app.is_app,
        files: files.collect(),
        example: app.example.clone(),
    }
}

fn folders(workspace: &Workspace) -> BTreeSet<PathBuf> {
    let files = workspace.env_files.iter().map(EnvFile::directory);
    let apps = workspace.apps.iter().map(|app| app.dir.as_str());
    let folders = files.chain(apps);
    folders.map(|dir| workspace.root.join(dir)).collect()
}

/// `web` for `apps/web`, unless another app would get the same name.
fn shorten_labels(apps: &mut [AppInfo]) {
    let short: Vec<String> = apps
        .iter()
        .map(|app| match app.dir.split_once('/') {
            _ if app.dir.is_empty() => "root".to_owned(),
            Some(("apps" | "packages" | "services", rest)) => rest.to_owned(),
            _ => app.dir.clone(),
        })
        .collect();
    for (app, label) in apps.iter_mut().zip(&short) {
        if short.iter().filter(|other| *other == label).count() == 1 {
            app.label.clone_from(label);
        }
    }
}

/// The variables that were found so far, by name.
#[derive(Default)]
struct Variables(BTreeMap<String, Variable>);

impl Variables {
    fn get(&mut self, name: &str) -> &mut Variable {
        self.0.entry(name.to_owned()).or_insert_with(|| Variable {
            name: name.to_owned(),
            secret: rules().is_secret_name(name) && rules().public_prefix(name).is_none(),
            scope: None,
            apps: BTreeMap::new(),
            uses: Vec::new(),
            set_in: Vec::new(),
            documented_in: Vec::new(),
            needed_by: None,
            about: known_var(name).map(|known| About {
                description: known.description.clone(),
                url: known.docs_url.clone(),
            }),
        })
    }

    fn add_file(&mut self, file: &EnvFile) {
        for entry in file.document.unique_entries() {
            let place = Place::new(&file.path, entry.line);
            let variable = self.get(&entry.key);
            if file.is_example() {
                variable.documented_in.push(place);
            } else {
                variable.set_in.push(place);
                variable.secret |= is_secret_like(&entry.key, &entry.value);
            }
        }
    }

    fn add_values(&mut self, workspace: &Workspace, position: usize, app: &App) {
        for found in workspace.variables_of(app, None) {
            let entry = found.entry;
            let overridden = found.overridden.iter();
            let in_app = self.get(&entry.key).apps.entry(position).or_default();
            in_app.value = Some(Value {
                shape: shape(&entry.key, &entry.value),
                place: Place::new(
                    found.file.link_to.as_ref().unwrap_or(&found.file.path),
                    entry.line,
                ),
                overridden: overridden.map(|file| file.path.clone()).collect(),
            });
        }
    }

    fn add_uses(&mut self, workspace: &Workspace, usages: &[Usage]) {
        let runs_in = runs_in(workspace);
        for usage in usages {
            let variable = self.get(&usage.variable);
            let scope = usage.scope();
            variable.scope = Some(variable.scope.map_or(scope, |known| known.min(scope)));
            variable.uses.push(Use {
                place: Place::new(&usage.file, usage.line),
                scope,
                context: usage.context,
            });
            let is_config = CONFIG_LANGUAGES.contains(&usage.language.as_str());
            if scope != Scope::App || is_config {
                continue;
            }
            let Some(package) = workspace.app_for_path(&usage.file) else {
                continue;
            };
            for &app in runs_in.get(package.dir.as_str()).into_iter().flatten() {
                let read = if workspace.apps[app].dir == package.dir {
                    Read::Own
                } else {
                    Read::Shared
                };
                let known = &mut variable.apps.entry(app).or_default().read;
                *known = read.max(*known);
            }
        }
        for variable in self.0.values_mut() {
            variable.uses.sort_by_key(|usage| usage.scope);
        }
    }

    fn add_turbo(&mut self, workspace: &Workspace, turbo: &Turbo) {
        for (position, app) in workspace.apps.iter().enumerate() {
            if !turbo.runs(&app.dir) || turbo.is_loose(&app.dir) {
                continue;
            }
            for variable in self.0.values_mut() {
                if let Some(in_app) = variable.apps.get_mut(&position) {
                    in_app.in_turbo = Some(turbo.lists(&app.dir, &variable.name).is_some());
                }
            }
        }
    }
}

/// For the folder of each package the apps that run its code. A library that no app uses runs
/// by itself.
fn runs_in(workspace: &Workspace) -> BTreeMap<&str, Vec<usize>> {
    let mut found: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (position, app) in workspace.apps.iter().enumerate() {
        if app.is_app {
            let used = app.uses.iter().map(String::as_str);
            for dir in used.chain([app.dir.as_str()]) {
                found.entry(dir).or_default().push(position);
            }
        }
    }
    for (position, app) in workspace.apps.iter().enumerate() {
        found.entry(&app.dir).or_insert_with(|| vec![position]);
    }
    found
}

fn problems(workspace: &Workspace, project: &Project, usages: &[Usage]) -> Vec<Problem> {
    let mut problems = Vec::new();
    for variable in &project.variables {
        problems.extend(missing(variable));
    }
    problems.extend(not_in_turbo(project));
    let input = FindingInput {
        env_files: &workspace.env_files,
        usages,
        in_git_repo: in_git_repo(&workspace.root),
        now: now_unix(),
    };
    let findings = findings::compute(&input);
    for finding in &findings {
        problems.extend(from_finding(finding, project));
    }
    problems.extend(undocumented(project));
    problems.extend(unused(project));
    problems.sort_by_key(|problem| problem.severity);
    problems
}

/// A variable that an app does not start without.
fn missing(variable: &Variable) -> Option<Problem> {
    let apps = variable.apps.keys().copied();
    let apps: BTreeSet<usize> = apps
        .filter(|app| variable.cell(*app) == Cell::Missing)
        .collect();
    let app = apps.first().copied();
    app?;
    let name = variable.name.clone();
    let can_generate = known_var(&name).is_some_and(|known| known.generate.is_some());
    Some(Problem {
        severity: Severity::Critical,
        what: variable.name.clone(),
        why: "the app does not start without it".to_owned(),
        fix: if can_generate {
            Fix::Generate { name, app }
        } else {
            Fix::Set { name, app }
        },
        apps,
    })
}

/// Variables that have a value, but that turbo keeps from the tasks that read them.
fn not_in_turbo(project: &Project) -> Vec<Problem> {
    let mut problems = Vec::new();
    for (position, app) in project.apps.iter().enumerate() {
        let hidden = project.variables.iter().filter(|variable| {
            let in_app = variable.apps.get(&position);
            in_app.is_some_and(|it| {
                it.read == Read::Own && it.value.is_some() && it.in_turbo == Some(false)
            })
        });
        let names: Vec<&str> = hidden.map(|variable| variable.name.as_str()).collect();
        if names.is_empty() {
            continue;
        }
        let config = ["turbo.json", "turbo.jsonc"].into_iter();
        let mut config = config.filter(|file| project.root.join(file).is_file());
        problems.push(Problem {
            severity: Severity::Medium,
            what: title(&names),
            why: format!("not listed in turbo.json, so {} may not get it", app.label),
            fix: Fix::Edit(Place::new(config.next().unwrap_or("turbo.json"), 1)),
            apps: BTreeSet::from([position]),
        });
    }
    problems
}

/// The name, or how many there are.
fn title(names: &[&str]) -> String {
    match names {
        [name] => (*name).to_owned(),
        names => plural(names.len(), "variable"),
    }
}

fn from_finding(finding: &Finding, project: &Project) -> Option<Problem> {
    let name = finding.variable.clone().unwrap_or_default();
    let file = finding.file.clone().unwrap_or_default();
    let place = Place::new(&file, finding.line.unwrap_or(1));
    let app = project
        .apps
        .iter()
        .position(|app| app.loads(&file));
    let (what, why, fix) = match finding.kind {
        FindingKind::PublicSecret => (
            name.clone(),
            format!("a secret that everybody can read in the browser, in {file}"),
            Fix::Look { name },
        ),
        FindingKind::LiveKeyInDev => (
            name.clone(),
            format!("a live key in {file}"),
            Fix::Look { name },
        ),
        FindingKind::SameSecretAcrossEnvs => (
            name.clone(),
            "the same secret in development and production".to_owned(),
            Fix::Look { name },
        ),
        FindingKind::WeakValue => (
            name.clone(),
            format!("a placeholder instead of a secret, in {file}"),
            Fix::Generate { name, app },
        ),
        FindingKind::Expiring => (
            name.clone(),
            lower_first(&finding.detail),
            Fix::Set { name, app },
        ),
        FindingKind::DuplicateKey => (
            name,
            format!("set more than once in {file}"),
            Fix::Edit(place),
        ),
        FindingKind::InvalidLine => (
            format!("{file}:{}", place.line),
            "a line that no app can read".to_owned(),
            Fix::Edit(place),
        ),
        FindingKind::CommittedEnvFile if finding.severity > Severity::High => (
            file.clone(),
            "not ignored by git".to_owned(),
            Fix::Ignore { file: file.clone() },
        ),
        FindingKind::CommittedEnvFile => (
            file.clone(),
            "committed to git, everybody with access can read it".to_owned(),
            Fix::Run(&["panic"]),
        ),
        // Counted together, see `undocumented` and `unused`; the others belong to reports.
        FindingKind::MissingInExample
        | FindingKind::Unused
        | FindingKind::Exposed
        | FindingKind::TraceUnexpectedRead => return None,
    };
    let apps = project.apps.iter().enumerate();
    let apps = apps.filter(|(_, app)| app.loads(&file));
    Some(Problem {
        severity: finding.severity,
        what,
        why,
        fix,
        apps: apps.map(|(position, _)| position).collect(),
    })
}

fn lower_first(text: &str) -> String {
    let mut chars = text.trim_end_matches('.').chars();
    let first = chars.next().map(|first| first.to_ascii_lowercase());
    first.into_iter().chain(chars).collect()
}

/// Names that code reads and that belong in a template, one problem per template.
fn undocumented(project: &Project) -> Vec<Problem> {
    // Template -> names and the apps that read them.
    let mut found: BTreeMap<&str, (Vec<&str>, BTreeSet<usize>)> = BTreeMap::new();
    for variable in project.variables.iter().filter(|it| it.is_undocumented()) {
        let readers = variable.apps.iter();
        let own = readers.filter(|(_, in_app)| in_app.read == Read::Own);
        let own: Vec<usize> = own.map(|(app, _)| *app).collect();
        let examples = own.iter().filter_map(|app| {
            let example = project.apps[*app].example.as_deref()?;
            Some((example.matches('/').count(), example))
        });
        if let Some((_, example)) = examples.min() {
            let (names, apps) = found.entry(example).or_default();
            names.push(&variable.name);
            apps.extend(own);
        }
    }
    let found = found.into_iter();
    found
        .map(|(file, (names, apps))| Problem {
            severity: Severity::Low,
            what: title(&names),
            why: format!("not in {file}, so nobody new will know"),
            fix: Fix::Document {
                file: file.to_owned(),
                names: names.into_iter().map(str::to_owned).collect(),
            },
            apps,
        })
        .collect()
}

fn unused(project: &Project) -> Option<Problem> {
    project.files_scanned?;
    let variables = project.variables.iter();
    let names: Vec<&str> = variables
        .filter(|variable| variable.is_unused())
        .map(|variable| variable.name.as_str())
        .collect();
    if names.is_empty() {
        return None;
    }
    Some(Problem {
        severity: Severity::Info,
        what: title(&names),
        why: "set, but no code reads it".to_owned(),
        fix: Fix::List(Filter::Unused),
        apps: BTreeSet::new(),
    })
}

/// The branch that is checked out, from `.git/HEAD`. Also works in a worktree, where `.git` is a
/// file that names the folder.
pub fn branch(root: &Path) -> Option<String> {
    let git = root.join(".git");
    let folder = match fs::read_to_string(&git) {
        Ok(text) => root.join(text.strip_prefix("gitdir:")?.trim()),
        Err(_) => git,
    };
    let head = fs::read_to_string(folder.join("HEAD")).ok()?;
    let head = head.trim();
    let name = head.strip_prefix("ref: refs/heads/");
    // A commit without a branch.
    Some(name.unwrap_or_else(|| head.get(..8).unwrap_or(head)).to_owned())
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A repository with two apps and a few problems.
    pub fn sample() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().unwrap();
        let live = format!("sk_{}_{}", "live", "FAKE0000000000000000");
        for (path, text) in [
            ("package.json", r#"{"name":"shop","workspaces":["apps/*"]}"#),
            ("turbo.json", r#"{"tasks":{"build":{"env":["DATABASE_URL"]}}}"#),
            (".gitignore", ".env*\n!.env.example\n"),
            (
                "apps/web/package.json",
                r#"{"name":"web","dependencies":{"next":"15"},"scripts":{"dev":"next dev"}}"#,
            ),
            (
                "apps/web/.env",
                "DATABASE_URL=postgres://localhost/web\nSTRIPE_SECRET_KEY=\nOLD_FLAG=1\n",
            ),
            (
                "apps/web/.env.local",
                &format!("STRIPE_SECRET_KEY={live}\nNEXT_PUBLIC_API_URL=http://localhost:3000\n"),
            ),
            ("apps/web/.env.example", "DATABASE_URL=\nSTRIPE_SECRET_KEY=\n"),
            (
                "apps/web/src/env.ts",
                "if (!process.env.SESSION_SECRET) throw new Error('no SESSION_SECRET')\n\
                 export const url = process.env.DATABASE_URL\n\
                 export const key = process.env.STRIPE_SECRET_KEY\n\
                 export const api = process.env.NEXT_PUBLIC_API_URL\n",
            ),
            (
                "apps/api/package.json",
                r#"{"name":"api","dependencies":{"express":"5"},"scripts":{"start":"node index.js"}}"#,
            ),
            ("apps/api/.env", "DATABASE_URL=postgres://localhost/api\n"),
            (
                "apps/api/index.js",
                "connect(process.env.DATABASE_URL)\nlisten(process.env.PORT)\n",
            ),
        ] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let last = RefCell::new(Project::default());
        read(dir.path(), &|project| {
            last.replace(project);
            true
        })
        .unwrap();
        (dir, last.into_inner())
    }

    fn app(project: &Project, label: &str) -> usize {
        let mut apps = project.apps.iter();
        apps.position(|app| app.label == label).unwrap()
    }

    fn variable<'a>(project: &'a Project, name: &str) -> &'a Variable {
        let mut variables = project.variables.iter();
        variables.find(|variable| variable.name == name).unwrap()
    }

    #[test]
    fn knows_each_app() {
        let (_dir, project) = sample();
        let labels: Vec<&str> = project.apps.iter().map(|app| app.label.as_str()).collect();
        assert_eq!(labels, ["root", "api", "web"]);
        let (web, api) = (app(&project, "web"), app(&project, "api"));
        let key = variable(&project, "STRIPE_SECRET_KEY");
        assert!(matches!(key.cell(web), Cell::Set(value) if value.place.file.ends_with(".local")));
        assert_eq!(key.cell(api), Cell::None);
        assert!(key.secret);
        let url = variable(&project, "DATABASE_URL");
        assert!(matches!(url.cell(api), Cell::Set(_)));
        assert_eq!(url.apps[&web].in_turbo, Some(true));
        assert_eq!(key.apps[&web].in_turbo, Some(false));
        assert_eq!(variable(&project, "PORT").cell(api), Cell::Unset);
        assert!(variable(&project, "OLD_FLAG").is_unused());
    }

    #[test]
    fn finds_what_needs_attention() {
        let (_dir, project) = sample();
        let web = app(&project, "web");
        let found: Vec<(&str, &Fix)> = project
            .problems
            .iter()
            .map(|problem| (problem.what.as_str(), &problem.fix))
            .collect();
        let generate = Fix::Generate {
            name: "SESSION_SECRET".to_owned(),
            app: Some(web),
        };
        assert_eq!(found[0], ("SESSION_SECRET", &generate));
        let is_there = |what: &str, wanted: &dyn Fn(&Fix) -> bool| {
            assert!(
                found.iter().any(|(it, fix)| *it == what && wanted(fix)),
                "{what}: {found:?}"
            );
        };
        is_there("STRIPE_SECRET_KEY", &|fix| matches!(fix, Fix::Look { .. }));
        is_there("STRIPE_SECRET_KEY", &|fix| matches!(fix, Fix::Edit(_)));
        is_there("2 variables", &|fix| {
            let names = ["NEXT_PUBLIC_API_URL", "SESSION_SECRET"];
            matches!(fix, Fix::Document { names: found, .. } if *found == names)
        });
        is_there("OLD_FLAG", &|fix| *fix == Fix::List(Filter::Unused));
    }

    #[test]
    fn holds_no_values() {
        let (_dir, project) = sample();
        let text = format!("{project:?}");
        assert!(!text.contains("FAKE0000"), "{text}");
        assert!(!text.contains("postgres://"), "{text}");
    }

    #[test]
    fn reads_the_branch() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(branch(dir.path()), None);
        let git = dir.path().join(".git");
        fs::create_dir(&git).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/feat/tui\n").unwrap();
        assert_eq!(branch(dir.path()).as_deref(), Some("feat/tui"));
        fs::write(git.join("HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(branch(dir.path()).as_deref(), Some("01234567"));
        let worktree = dir.path().join("worktree");
        fs::create_dir(&worktree).unwrap();
        fs::write(worktree.join(".git"), "gitdir: ../.git\n").unwrap();
        assert_eq!(branch(&worktree).as_deref(), Some("01234567"));
    }
}
