//! What the screens show about a repository. Everything about variables that comes from another
//! part of envsift goes through this file, so the screens do not depend on it.
//!
//! [`read`] sends a [`Project`] as soon as the env files are known and better ones after it has
//! read the code. They hold names, places and what values look like, never values.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::EnvFile;
use envsift_core::findings::{Facts, Finding, FindingKind, is_secret_like};
pub use envsift_core::inventory::Place;
use envsift_core::inventory::{Inventory, Status};
use envsift_core::rules::{Severity, known_var, rules};
use envsift_core::scanner::{ScanOptions, ScanResult, Scope, UsageContext, scan};
use envsift_core::schema::{self, SchemaItem};
use envsift_core::shape::{Shape, shape_among};
use envsift_core::time::now_unix;
use envsift_core::turbo::Listed;
use envsift_core::workspace::{App, Workspace};

use crate::commands::fix::{self, FixKind};
use crate::commands::project::{self, inventory_error};
use crate::commands::scan::{Scan, ScanArgs, collect};
use crate::commands::setup::can_be_random;
use crate::config::process_env;
use crate::error::CliError;
use crate::ui::{Tone, plural};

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
    /// Whether nothing has a value yet although the code reads variables, as in a fresh clone.
    pub is_new: bool,
    /// Whether turbo runs the packages.
    pub has_turbo: bool,
    /// Folders where an env file can appear, change or go away.
    pub folders: BTreeSet<PathBuf>,
}

impl Project {
    /// Whether an app has no env file although it needs values.
    pub fn is_app_new(&self, app: usize) -> bool {
        let Some(info) = self.apps.get(app) else {
            return false;
        };
        let has_example = || {
            let example = info.example.as_ref();
            example.is_some_and(|it| it.rsplit_once('/').map_or("", |(dir, _)| dir) == info.dir)
        };
        let mut variables = self.variables.iter();
        info.is_app
            && info.files.is_empty()
            && if has_example() {
                variables.any(|it| it.is_open(app))
            } else {
                variables.any(|it| it.cell(app) == Cell::Missing)
            }
    }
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
    /// Whether it neither reads variables nor loads env files.
    pub is_idle: bool,
    /// Files with values it loads, highest precedence first.
    pub files: Vec<AppFile>,
    /// The template that documents its variables.
    pub example: Option<String>,
}

impl AppInfo {
    /// Whether it stands in lists of apps, which leave out the libraries.
    pub fn is_listed(&self) -> bool {
        !self.is_idle && (self.is_app || !self.files.is_empty())
    }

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
    /// Whether the code can do without it, because of a schema or a default.
    pub is_optional: bool,
    /// Who sets it when no env file does: the system, a platform or the shell.
    pub elsewhere: Option<&'static str>,
    /// The template that should list it and does not. `None` when it is listed, when it does
    /// not have to be, and when there is no template.
    pub missing_in: Option<String>,
    /// Whether an env file or a template has it, but nothing in the repository reads it and no
    /// package is called like it.
    pub is_unused: bool,
    /// A package that may read it by itself, when nothing in the repository does.
    pub maybe_read_by: Option<String>,
    /// Whether a list in turbo.json has it, for any app.
    pub is_in_turbo: bool,
    pub random: Random,
    pub about: Option<About>,
}

/// What is known about a common variable.
#[derive(Debug, Clone)]
pub struct About {
    pub description: String,
    pub url: Option<String>,
}

/// How well a random value does for a variable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Random {
    /// Its value comes from a provider or says something about the project.
    #[default]
    Never,
    /// It can be one, for a person who asks for it.
    OnRequest,
    /// It usually is one.
    Always,
}

impl Random {
    fn of(item: &SchemaItem) -> Self {
        let known = known_var(&item.name);
        let is_usual = item.generate.or(item.generate_hint).is_some()
            || known.is_some_and(|known| known.generate.is_some());
        match (can_be_random(item), is_usual) {
            (false, _) => Self::Never,
            (true, false) => Self::OnRequest,
            (true, true) => Self::Always,
        }
    }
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
    /// Whether it does not start without a value and has none.
    pub is_missing: bool,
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
    /// Whether it must stay secret. A publishable key does not have to, also a live one.
    pub is_secret: bool,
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
    /// No env file sets it, but something else does.
    Elsewhere,
    /// Nothing sets it, and the code can do without it.
    Optional,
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
            None if self.elsewhere.is_some() => Cell::Elsewhere,
            None if self.is_optional => Cell::Optional,
            None if in_app.is_missing && self.needed_by.is_some() => Cell::Missing,
            None => Cell::Unset,
        }
    }

    /// Whether the app's own code reads it, nothing sets it, and it may need it.
    fn is_open(&self, app: usize) -> bool {
        let reads = self.apps.get(&app).is_some_and(|it| it.read == Read::Own);
        reads && matches!(self.cell(app), Cell::Unset | Cell::Missing)
    }

    /// The apps whose tasks need it in turbo.json, with whether it is listed for them. Apps that
    /// only run a package which reads it count when no app does so itself, as in `envsift fix`.
    pub fn turbo_apps(&self) -> impl Iterator<Item = (usize, bool)> {
        let strongest = self.apps.values().map(|it| it.read).max();
        let apps = self.apps.iter();
        let apps = apps.filter(move |(_, it)| it.read != Read::No && Some(it.read) == strongest);
        apps.filter_map(|(app, it)| Some((*app, it.in_turbo?)))
    }

    /// Whether an app does not start without it.
    pub fn is_missing(&self) -> bool {
        self.apps.keys().any(|app| self.cell(*app) == Cell::Missing)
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
        tone(self.severity)
    }
}

/// The tone of a mark for something this bad.
pub fn tone(severity: Severity) -> Tone {
    match severity {
        Severity::Critical | Severity::High => Tone::Bad,
        Severity::Medium | Severity::Low => Tone::Warn,
        Severity::Info => Tone::Dim,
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
    /// Set up the env file of an app, or of the apps that the person picks.
    SetUp { app: Option<usize> },
    /// Show the lines that `envsift fix` would change, and change them.
    Change(Box<fix::Fix>),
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
            Self::SetUp { .. } => "set up",
            Self::Change(change) => match change.kind {
                FixKind::Example | FixKind::Turbo => "add",
                FixKind::Gitignore => "ignore",
                FixKind::Git | FixKind::Stale => "remove",
                FixKind::Rename => "rename",
            },
            Self::Run(words) if *words == ["scan"] => "list",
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
    /// Nothing reads it.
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
            Self::Unused => variable.is_unused,
            Self::Undocumented => variable.missing_in.is_some(),
            Self::Secrets => variable.secret,
        }
    }
}

/// Reads the repository around `start`. `report` gets a project after each step that finds
/// something new, and stops the work by returning `false`.
pub fn read(start: &Path, report: &dyn Fn(Project) -> bool) -> Result<(), CliError> {
    let workspace = Workspace::discover(start).map_err(|error| inventory_error(error.into()))?;
    let files = Inventory::new(workspace, ScanResult::default());
    let files = project::Project::whole(files);
    if !report(build(&files, start, None)) {
        return Ok(());
    }

    let workspace = files.inventory.workspace;
    let scanned = scan(&workspace.root, &ScanOptions::default());
    let scanned = scanned.map_err(|error| inventory_error(error.into()))?;
    let repository = project::Project::whole(Inventory::new(workspace, scanned));
    let args = ScanArgs {
        all: true,
        ..ScanArgs::default()
    };
    let mut code = Code {
        scan: collect(&repository, &args, &|name| process_env(name).is_some()),
        unread: BTreeMap::new(),
        changes: Vec::new(),
    };
    if !report(build(&repository, start, Some(&code))) {
        return Ok(());
    }

    let inventory = &repository.inventory;
    let unread = inventory.unread().into_keys();
    code.unread = unread
        .map(|name| {
            let package = inventory.may_be_read_by(name);
            (name.to_owned(), package.map(str::to_owned))
        })
        .collect();
    if !code.unread.is_empty() && !report(build(&repository, start, Some(&code))) {
        return Ok(());
    }

    // Goes through the code once more. Without it every problem still has another way out.
    code.changes = fix::plan(&repository, &fix::Filter::default()).unwrap_or_default();
    if !code.changes.is_empty() {
        report(build(&repository, start, Some(&code)));
    }
    Ok(())
}

/// What the code says.
struct Code {
    scan: Scan,
    /// Names that nothing in the repository reads, with a package that may do so by itself.
    unread: BTreeMap<String, Option<String>>,
    /// What envsift can change about the problems, once that is known.
    changes: Vec<fix::Fix>,
}

fn build(repository: &project::Project, start: &Path, code: Option<&Code>) -> Project {
    let inventory = &repository.inventory;
    let workspace = &inventory.workspace;
    let mut variables = Variables::default();
    for file in workspace.env_files.iter().filter(|file| !file.is_link()) {
        variables.add_file(file);
    }
    for (position, app) in workspace.apps.iter().enumerate() {
        variables.add_values(workspace, position, app);
    }
    if let Some(code) = code {
        variables.add_code(inventory, code);
        variables.add_turbo(inventory);
        let counted = inventory.variables(None);
        variables
            .0
            .retain(|name, _| counted.contains(name.as_str()));
    }

    variables.add_random(workspace);

    let apps = workspace.apps.iter().map(|app| describe(workspace, app));
    let mut apps: Vec<AppInfo> = apps.collect();
    if let Some(code) = code {
        for (info, app) in apps.iter_mut().zip(&workspace.apps) {
            let mut readers = code.scan.apps.iter();
            let is_reader = readers.any(|it| it.app == project::label(app));
            info.is_idle = !is_reader && info.files.is_empty();
        }
    }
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
        files_scanned: code.map(|_| inventory.files_scanned),
        is_new: false,
        has_turbo: code.is_some() && inventory.turbo.is_some(),
        folders: folders(workspace),
    };
    let is_open = |app| project.variables.iter().any(|it| it.is_open(app));
    // A repository can have env files for tests or tools that no app loads.
    let has_none = project.apps.iter().all(|app| app.files.is_empty());
    project.is_new = has_none && (0..project.apps.len()).any(is_open);
    let changes = code.map_or(&[][..], |code| code.changes.as_slice());
    project.problems = problems(inventory, &project, changes);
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
        is_idle: false,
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
            is_optional: false,
            elsewhere: None,
            missing_in: None,
            is_unused: false,
            maybe_read_by: None,
            is_in_turbo: false,
            random: Random::default(),
            about: known_var(name).map(|known| About {
                description: known.description.clone(),
                url: known.docs_url.clone(),
            }),
        })
    }

    fn add_file(&mut self, file: &EnvFile) {
        for entry in file.document.unique_entries() {
            let place = place(&file.path, entry.line);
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
        let values = workspace.values_of(app, None, &process_env);
        for found in workspace.variables_of(app, None) {
            let entry = found.entry;
            let value = values.get(&entry.key).unwrap_or(&entry.value);
            let overridden = found.overridden.iter();
            let in_app = self.get(&entry.key).apps.entry(position).or_default();
            in_app.value = Some(Value {
                shape: shape_among(&entry.key, value, &values),
                is_secret: is_secret_like(&entry.key, value),
                place: place(
                    found.file.link_to.as_ref().unwrap_or(&found.file.path),
                    entry.line,
                ),
                overridden: overridden.map(|file| file.path.clone()).collect(),
            });
        }
    }

    fn add_code(&mut self, inventory: &Inventory, code: &Code) {
        let positions = inventory.workspace.apps.iter().enumerate();
        let positions: BTreeMap<&str, usize> = positions
            .map(|(position, app)| (project::label(app), position))
            .collect();
        for found in &code.scan.variables {
            let variable = self.get(&found.name);
            variable.scope = found.scope;
            let uses = found.usages.iter().map(|usage| Use {
                place: place(&usage.file, usage.line),
                scope: usage.scope(),
                context: usage.context,
            });
            variable.uses = uses.collect();
            variable.needed_by.clone_from(&found.needed_by);
            variable.is_optional = found.optional;
            let shell = found.in_shell.then_some("your shell");
            variable.elsewhere = found.set_by.or(shell);
            if !found.documented && found.scope == Some(Scope::App) {
                // Another app without a template may read it too.
                let is_new = |file: &&str| variable.documented_in.iter().all(|it| it.file != *file);
                let template = inventory.template_for(&found.name).filter(is_new);
                variable.missing_in = template.map(str::to_owned);
            }
            // Only configuration files have it, and a name in them does not have to be set.
            if found.status == Status::Unset {
                continue;
            }
            for reader in &found.apps {
                if let Some(&app) = positions.get(reader.app.as_str()) {
                    let in_app = variable.apps.entry(app).or_default();
                    in_app.is_missing = found.missing_in.contains(&reader.app);
                    in_app.read = if reader.direct {
                        Read::Own
                    } else {
                        Read::Shared
                    };
                }
            }
        }
        for (name, package) in &code.unread {
            if let Some(variable) = self.0.get_mut(name) {
                variable.is_unused = package.is_none();
                variable.maybe_read_by.clone_from(package);
            }
        }
    }

    /// Decides like `envsift setup`, which reads the comments in the template of an app. When
    /// templates disagree, the more careful one counts.
    fn add_random(&mut self, workspace: &Workspace) {
        let templates = workspace.apps.iter().filter_map(|app| app.example.as_ref());
        let templates: BTreeSet<&String> = templates.collect();
        let mut found: BTreeMap<String, Random> = BTreeMap::new();
        for file in templates {
            let text = fs::read_to_string(workspace.root.join(file)).unwrap_or_default();
            for item in schema::parse(&text).items {
                let random = Random::of(&item);
                let known = found.entry(item.name).or_insert(random);
                *known = random.min(*known);
            }
        }
        // The others by their name alone.
        let names = self.0.keys().flat_map(|name| [name.as_str(), "=\n"]);
        for item in schema::parse(&names.collect::<String>()).items {
            let random = Random::of(&item);
            found.entry(item.name).or_insert(random);
        }
        for (name, variable) in &mut self.0 {
            variable.random = found.get(name).copied().unwrap_or_default();
        }
    }

    fn add_turbo(&mut self, inventory: &Inventory) {
        let Some(turbo) = &inventory.turbo else {
            return;
        };
        for (position, app) in inventory.workspace.apps.iter().enumerate() {
            if !turbo.runs(&app.dir) || turbo.is_loose(&app.dir) {
                continue;
            }
            for variable in self.0.values_mut() {
                if variable.is_in_turbo && !variable.apps.contains_key(&position) {
                    continue;
                }
                let listed = turbo.lists(&app.dir, &variable.name);
                variable.is_in_turbo |= matches!(
                    listed,
                    Some(Listed::Env { .. } | Listed::PassThrough { .. })
                );
                if let Some(in_app) = variable.apps.get_mut(&position) {
                    in_app.in_turbo = Some(listed.is_some());
                }
            }
        }
    }
}

fn place(file: &str, line: usize) -> Place {
    Place {
        file: file.to_owned(),
        line,
    }
}

fn problems(inventory: &Inventory, project: &Project, changes: &[fix::Fix]) -> Vec<Problem> {
    let mut problems = not_set_up(project);
    if !project.is_new {
        for variable in &project.variables {
            problems.extend(missing(project, variable));
        }
        problems.extend(not_in_turbo(project, changes));
    }
    let findings = Facts::of_env_files(inventory).findings(now_unix());
    for finding in &findings {
        let is_broken = finding.kind == FindingKind::InvalidLine;
        let mut broken = findings
            .iter()
            .filter(|other| is_broken && other.kind == finding.kind && other.file == finding.file);
        // The first broken line of a file stands for all of them.
        if broken
            .next()
            .is_some_and(|first| first.line != finding.line)
        {
            continue;
        }
        let mut problem = from_finding(finding, project, changes);
        if let (Some(problem), others @ 1..) = (&mut problem, broken.count()) {
            problem.what = format!("{} +{others} more", problem.what);
            "lines that no app can read".clone_into(&mut problem.why);
        }
        if finding.kind == FindingKind::LiveKeyInDev && is_publishable(inventory, finding) {
            if let Some(problem) = &mut problem {
                problem.severity = Severity::Low;
                problem.why = format!("public, but {}", problem.why);
            }
        }
        problems.extend(problem);
    }
    problems.extend(misspelled(project, changes));
    problems.extend(undocumented(project, changes));
    problems.extend(unused(project, changes));
    problems.extend(not_read(inventory));
    problems.sort_by_key(|problem| problem.severity);
    problems
}

/// Whether the value that a finding is about may be public.
fn is_publishable(inventory: &Inventory, finding: &Finding) -> bool {
    let mut files = inventory.workspace.env_files.iter();
    let file = files.find(|file| Some(&file.path) == finding.file.as_ref());
    let entry = file.and_then(|file| file.document.get(finding.variable.as_deref()?));
    entry.is_some_and(|entry| !is_secret_like(&entry.key, &entry.value))
}

/// One line for everything that has no value yet, instead of one per variable.
fn not_set_up(project: &Project) -> Vec<Problem> {
    if project.is_new {
        return vec![Problem {
            severity: Severity::Critical,
            what: "This project is not set up yet".to_owned(),
            why: "setup finds out what it needs and asks you".to_owned(),
            fix: Fix::SetUp { app: None },
            apps: BTreeSet::new(),
        }];
    }
    let apps = project.apps.iter().enumerate();
    let apps = apps.filter(|(position, _)| project.is_app_new(*position));
    apps.map(|(position, app)| Problem {
        severity: Severity::High,
        what: format!("{} is not set up yet", app.label),
        why: "it has no env file, setup makes one".to_owned(),
        fix: Fix::SetUp {
            app: Some(position),
        },
        apps: BTreeSet::from([position]),
    })
    .collect()
}

/// Code or env files that could not be read.
fn not_read(inventory: &Inventory) -> Option<Problem> {
    let first = inventory
        .unreadable
        .first()
        .or_else(|| inventory.workspace.not_read_env_files.first())?;
    let count = inventory.unreadable.len() + inventory.workspace.not_read_env_files.len();
    let count = plural(count, "file");
    Some(Problem {
        severity: Severity::Low,
        what: format!("{count} not read"),
        why: format!("{} is {}", first.file, first.reason),
        fix: Fix::Run(&["scan"]),
        apps: BTreeSet::new(),
    })
}

/// A variable that an app does not start without.
fn missing(project: &Project, variable: &Variable) -> Option<Problem> {
    let apps = variable.apps.keys().copied();
    let apps: BTreeSet<usize> = apps
        .filter(|app| variable.cell(*app) == Cell::Missing && !project.is_app_new(*app))
        .collect();
    let app = apps.first().copied();
    app?;
    let name = variable.name.clone();
    Some(Problem {
        severity: Severity::Critical,
        what: variable.name.clone(),
        why: format!("{} not start without it", readers(project, &apps)),
        fix: if variable.random == Random::Always {
            Fix::Generate { name, app }
        } else {
            Fix::Set { name, app }
        },
        apps,
    })
}

/// `web does`, `web and api do`, or `the app does` when there is only one.
fn readers(project: &Project, apps: &BTreeSet<usize>) -> String {
    if project.apps.iter().filter(|app| app.is_app).count() < 2 {
        return "the app does".to_owned();
    }
    let names = apps.iter().map(|app| project.apps[*app].label.as_str());
    let names: Vec<&str> = names.collect();
    match names.as_slice() {
        [name] => format!("{name} does"),
        [first, second] => format!("{first} and {second} do"),
        [first, others @ ..] => format!("{first} and {} more do", others.len()),
        [] => "the app does".to_owned(),
    }
}

/// The change of a kind that `is_wanted`, or something else to do as long as there is none.
fn change_or(
    changes: &[fix::Fix],
    kind: FixKind,
    is_wanted: impl Fn(&fix::Fix) -> bool,
    other: Fix,
) -> Fix {
    let mut changes = changes.iter();
    let change = changes.find(|change| change.kind == kind && is_wanted(change));
    change.map_or(other, |change| Fix::Change(Box::new(change.clone())))
}

/// Variables that have a value, but that turbo keeps from the tasks that read them. One problem
/// per change that solves it, and per app as long as there is none.
fn not_in_turbo(project: &Project, changes: &[fix::Fix]) -> Vec<Problem> {
    let mut problems: Vec<Problem> = Vec::new();
    for (position, app) in project.apps.iter().enumerate() {
        let hidden = project.variables.iter().filter(|variable| {
            let in_app = variable.apps.get(&position);
            in_app.is_some_and(|it| {
                it.read == Read::Own && it.value.is_some() && it.in_turbo == Some(false)
            })
        });
        let names: Vec<&str> = hidden.map(|variable| variable.name.as_str()).collect();
        let Some(first) = names.first() else {
            continue;
        };
        let mut changes = changes.iter().filter(|it| it.kind == FixKind::Turbo);
        let change = changes.find(|change| change.names.iter().any(|name| name == first));
        if let Some(change) = change {
            let fix = Fix::Change(Box::new(change.clone()));
            if let Some(problem) = problems.iter_mut().find(|problem| problem.fix == fix) {
                problem.apps.insert(position);
                continue;
            }
            // It adds all names that are missing there, so the number is that of the change.
            let others = change.names.iter().map(String::as_str);
            let others = others.filter(|name| name != first);
            let names: Vec<&str> = std::iter::once(*first).chain(others).collect();
            let (file, them) = (&change.file, them(&names));
            problems.push(Problem {
                severity: Severity::Medium,
                what: title(&names),
                why: format!("not in {file}, so tasks do not get {them}"),
                fix,
                apps: BTreeSet::from([position]),
            });
            continue;
        }
        let config = ["turbo.json", "turbo.jsonc"].into_iter();
        let mut config = config.filter(|file| project.root.join(file).is_file());
        problems.push(Problem {
            severity: Severity::Medium,
            what: title(&names),
            why: format!("turbo.json hides {} from {}", them(&names), app.label),
            fix: Fix::Edit(place(config.next().unwrap_or("turbo.json"), 1)),
            apps: BTreeSet::from([position]),
        });
    }
    problems
}

/// The first name and how many more there are.
fn title(names: &[&str]) -> String {
    match names {
        [name] => (*name).to_owned(),
        [first, others @ ..] => format!("{first} +{} more", others.len()),
        [] => String::new(),
    }
}

fn them(names: &[&str]) -> &'static str {
    if names.len() == 1 { "it" } else { "them" }
}

fn from_finding(finding: &Finding, project: &Project, changes: &[fix::Fix]) -> Option<Problem> {
    let name = finding.variable.clone().unwrap_or_default();
    let file = finding.file.clone().unwrap_or_default();
    let place = place(&file, finding.line.unwrap_or(1));
    let app = project.apps.iter().position(|app| app.loads(&file));
    let mut variables = project.variables.iter();
    let random = variables.find(|it| it.name == name);
    let random = random.map_or(Random::Never, |it| it.random);
    let (what, why, fix) = match finding.kind {
        FindingKind::PublicSecret => (
            name.clone(),
            "a secret that goes to every browser".to_owned(),
            Fix::Look { name },
        ),
        FindingKind::LiveKeyInDev => (
            name.clone(),
            format!("a live key in {file}"),
            Fix::Look { name },
        ),
        FindingKind::SameSecretAcrossEnvs => (
            name.clone(),
            "the same secret as in production".to_owned(),
            Fix::Look { name },
        ),
        FindingKind::WeakValue => (
            name.clone(),
            format!("a placeholder in {file}"),
            if random == Random::Never {
                Fix::Set { name, app }
            } else {
                Fix::Generate { name, app }
            },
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
        // In git and without a secret in it.
        FindingKind::CommittedEnvFile if finding.severity == Severity::Info => return None,
        FindingKind::CommittedEnvFile if finding.severity > Severity::High => (
            file.clone(),
            "not ignored by git".to_owned(),
            // It can be about several files at once.
            change_or(
                changes,
                FixKind::Gitignore,
                |change| change.ignores(&file),
                Fix::Edit(self::place(".gitignore", 1)),
            ),
        ),
        FindingKind::CommittedEnvFile => (
            file.clone(),
            "in git, so everybody with access has it".to_owned(),
            Fix::Run(&["panic"]),
        ),
        // Found without the core, see `missing`, `not_in_turbo`, `misspelled`, `undocumented` and
        // `unused`; the others belong to reports.
        FindingKind::MissingInExample
        | FindingKind::MissingInTurbo
        | FindingKind::Misspelled
        | FindingKind::NeededNotSet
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

/// Names in env files that nothing reads and that look like one that is missing.
fn misspelled(project: &Project, changes: &[fix::Fix]) -> Vec<Problem> {
    let changes = changes.iter().filter(|it| it.kind == FixKind::Rename);
    let problems = changes.filter_map(|change| {
        let [name, meant] = change.names.as_slice() else {
            return None;
        };
        let apps = project.apps.iter().enumerate();
        let apps = apps.filter(|(_, app)| app.loads(&change.file));
        Some(Problem {
            severity: Severity::Medium,
            what: name.clone(),
            why: format!("looks like a misspelled {meant}"),
            fix: Fix::Change(Box::new(change.clone())),
            apps: apps.map(|(position, _)| position).collect(),
        })
    });
    problems.collect()
}

/// Names that code reads and that belong in a template, one problem per template.
fn undocumented(project: &Project, changes: &[fix::Fix]) -> Vec<Problem> {
    // Template -> names and the apps that read them.
    let mut found: BTreeMap<&str, (Vec<&str>, BTreeSet<usize>)> = BTreeMap::new();
    for variable in &project.variables {
        if let Some(template) = &variable.missing_in {
            let (names, apps) = found.entry(template).or_default();
            names.push(&variable.name);
            apps.extend(variable.apps.keys());
        }
    }
    let found = found.into_iter();
    found
        .map(|(file, (names, apps))| {
            let fix = change_or(
                changes,
                FixKind::Example,
                |change| change.file == file,
                Fix::List(Filter::Undocumented),
            );
            // The change can be about other names than the list.
            let names = match &fix {
                Fix::Change(change) => change.names.iter().map(String::as_str).collect(),
                _ => names,
            };
            Problem {
                severity: Severity::Low,
                what: title(&names),
                why: format!("not in {file}"),
                fix,
                apps,
            }
        })
        .collect()
}

/// Names in env files and templates that nothing reads, without the misspelled ones.
fn unused(project: &Project, changes: &[fix::Fix]) -> Option<Problem> {
    let renamed = changes.iter().filter(|it| it.kind == FixKind::Rename);
    let renamed: Vec<&String> = renamed.filter_map(|it| it.names.first()).collect();
    let variables = project.variables.iter();
    let variables = variables.filter(|it| it.is_unused && !renamed.contains(&&it.name));
    let names: Vec<&str> = variables.map(|it| it.name.as_str()).collect();
    if names.is_empty() {
        return None;
    }
    Some(Problem {
        severity: Severity::Info,
        what: title(&names),
        why: format!("no code reads {}", them(&names)),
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
    Some(
        name.unwrap_or_else(|| head.get(..8).unwrap_or(head))
            .to_owned(),
    )
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Reads a repository with these files.
    pub fn read_files(files: &[(&str, &str)]) -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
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

    /// A repository with two apps and a few problems.
    pub fn sample() -> (tempfile::TempDir, Project) {
        let live = format!("sk_{}_{}", "live", "FAKE0000000000000000");
        read_files(&[
            ("package.json", r#"{"name":"shop","workspaces":["apps/*"]}"#),
            (
                "turbo.json",
                r#"{"tasks":{"build":{"env":["DATABASE_URL"]}}}"#,
            ),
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
            (
                "apps/web/.env.example",
                "DATABASE_URL=\nSTRIPE_SECRET_KEY=\n",
            ),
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
        ])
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
        assert!(
            matches!(key.cell(web), Cell::Set(value) if value.place.file == "apps/web/.env.local")
        );
        assert_eq!(key.cell(api), Cell::None);
        assert!(key.secret);
        let url = variable(&project, "DATABASE_URL");
        assert!(matches!(url.cell(api), Cell::Set(_)));
        assert_eq!(url.apps[&web].in_turbo, Some(true));
        assert_eq!(key.apps[&web].in_turbo, Some(false));
        assert_eq!(variable(&project, "PORT").cell(api), Cell::Unset);
        assert!(variable(&project, "OLD_FLAG").is_unused);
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
        // The number is that of the names that the change adds.
        is_there(
            "STRIPE_SECRET_KEY +2 more",
            &|fix| matches!(fix, Fix::Change(it) if it.kind == FixKind::Turbo && it.names.len() == 3),
        );
        is_there("NEXT_PUBLIC_API_URL +1 more", &|fix| {
            let names = ["NEXT_PUBLIC_API_URL", "SESSION_SECRET"];
            matches!(fix, Fix::Change(it) if it.kind == FixKind::Example && it.names == names)
        });
        is_there("OLD_FLAG", &|fix| *fix == Fix::List(Filter::Unused));
    }

    #[test]
    fn knows_what_turbo_lists() {
        let (_dir, project) = read_files(&[
            (
                "package.json",
                r#"{"name":"shop","workspaces":["apps/*","packages/*"]}"#,
            ),
            ("turbo.json", r#"{"globalEnv":["ALLOWED_HOSTS","FROM_CI"]}"#),
            (
                "apps/web/package.json",
                r#"{"name":"web","dependencies":{"next":"15","lib":"*"}}"#,
            ),
            ("apps/web/.env.example", "ALLOWED_HOSTS=\nFROM_CI=\nOLD=\n"),
            ("apps/web/env.ts", "import 'lib'\nuse(process.env.WEB_KEY)"),
            ("packages/lib/package.json", r#"{"name":"lib"}"#),
            (
                "packages/lib/index.ts",
                "use(process.env.ALLOWED_HOSTS, process.env.LIB_KEY, process.env.WEB_KEY)\n",
            ),
        ]);
        let states = |name: &str| {
            let variable = variable(&project, name);
            let states: Vec<bool> = variable.turbo_apps().map(|(_, listed)| listed).collect();
            (variable.is_in_turbo, states)
        };
        // Only a package reads the first two, and `fix` adds the second one for the app.
        assert_eq!(states("ALLOWED_HOSTS"), (true, vec![true]));
        assert_eq!(states("LIB_KEY"), (false, vec![false]));
        assert_eq!(states("WEB_KEY"), (false, vec![false]));
        // Nothing reads these.
        assert_eq!(states("FROM_CI"), (true, vec![]));
        assert_eq!(states("OLD"), (false, vec![]));
    }

    #[test]
    fn finds_misspelled_names() {
        let (_dir, project) = read_files(&[
            ("package.json", r#"{"scripts":{"dev":"node a.js"}}"#),
            ("a.js", "connect(process.env.DATABASE_URL)\n"),
            (".env", "DATABSE_URL=postgres://localhost/a\n"),
        ]);
        let problems = project.problems.iter();
        let problems: Vec<&Problem> = problems.filter(|it| it.what == "DATABSE_URL").collect();
        let [problem] = problems.as_slice() else {
            panic!("{problems:?}");
        };
        assert_eq!(problem.why, "looks like a misspelled DATABASE_URL");
        assert_eq!(problem.fix.label(), "rename");
        assert_eq!(problem.apps, BTreeSet::from([0]));
    }

    const WEB: &[(&str, &str)] = &[
        ("package.json", r#"{"name":"shop","workspaces":["apps/*"]}"#),
        (
            "apps/web/package.json",
            r#"{"name":"web","dependencies":{"next":"15"},"scripts":{"dev":"next dev"}}"#,
        ),
        ("apps/web/.env.example", "ONE=\nTWO=\n"),
        (
            "apps/web/env.ts",
            "if (!process.env.ONE) throw new Error('no ONE')\nuse(process.env.TWO)\n",
        ),
    ];

    #[test]
    fn a_fresh_clone_has_one_problem() {
        let (_dir, project) = read_files(WEB);
        assert!(project.is_new);
        let fixes: Vec<&Fix> = project.problems.iter().map(|it| &it.fix).collect();
        assert_eq!(fixes, [&Fix::SetUp { app: None }]);

        let mut with_tests = WEB.to_vec();
        with_tests.push(("tools/test/.env.test", "ONE=1\n"));
        assert!(read_files(&with_tests).1.is_new);
    }

    #[test]
    fn an_app_without_an_env_file_has_one_problem() {
        let mut files = WEB.to_vec();
        files.extend([
            (
                "apps/api/package.json",
                r#"{"name":"api","scripts":{"start":"node index.js"}}"#,
            ),
            ("apps/api/index.js", "use(process.env.THREE)\n"),
            ("apps/api/.env", "THREE=3\n"),
        ]);
        let (_dir, project) = read_files(&files);
        assert!(!project.is_new);
        let web = app(&project, "web");
        assert_eq!(project.problems[0].what, "web is not set up yet");
        assert_eq!(project.problems[0].fix, Fix::SetUp { app: Some(web) });
        let mut problems = project.problems.iter();
        assert!(
            problems.all(|it| it.what != "ONE"),
            "{:?}",
            project.problems
        );
    }

    #[test]
    fn broken_lines_of_a_file_are_one_problem() {
        let (_dir, project) = read_files(&[
            ("package.json", r#"{"scripts":{"dev":"node a.js"}}"#),
            ("a.js", "use(process.env.A)\n"),
            (".env", "A=1\nB=\"\";\nC=\"\";\nD=\"\";\n"),
        ]);
        let problems = project.problems.iter();
        let broken: Vec<&Problem> = problems
            .filter(|it| it.why.contains("no app can read"))
            .collect();
        assert_eq!(broken.len(), 1, "{broken:?}");
        assert_eq!(broken[0].what, ".env:2 +2 more");
        assert!(matches!(&broken[0].fix, Fix::Edit(place) if place.line == 2));
    }

    #[test]
    fn a_key_of_a_provider_is_not_made_up() {
        let (_dir, project) = read_files(&[
            ("package.json", r#"{"scripts":{"dev":"node a.js"}}"#),
            (
                "a.js",
                "use(process.env.OPENAI_API_KEY, process.env.JWT_SECRET)\n",
            ),
            (".env", "OPENAI_API_KEY=changeme\nJWT_SECRET=changeme\n"),
        ]);
        let fix = |name: &str| {
            let mut problems = project.problems.iter();
            let weak = problems.find(|it| it.what == name && it.why.contains("placeholder"));
            weak.map(|it| it.fix.label())
        };
        assert_eq!(fix("OPENAI_API_KEY"), Some("set"));
        assert_eq!(fix("JWT_SECRET"), Some("generate"));
    }

    #[test]
    fn offers_random_values_like_setup() {
        let (_dir, project) = read_files(&[
            ("package.json", r#"{"scripts":{"dev":"node a.js"}}"#),
            (
                "a.js",
                "if (!process.env.RESEND_API_KEY) throw new Error('no RESEND_API_KEY')\n\
                 use(process.env.DATABASE_URL, process.env.HOOK_SECRET, process.env.PAY_TOKEN)\n",
            ),
            (".env", "PAY_TOKEN=\n"),
            (
                ".env.example",
                "# @generate hex:8\nRESEND_API_KEY=\nDATABASE_URL=\n# @type=url\nHOOK_SECRET=\n",
            ),
        ]);
        let random = |name: &str| variable(&project, name).random;
        assert_eq!(random("RESEND_API_KEY"), Random::Always);
        assert_eq!(random("PAY_TOKEN"), Random::OnRequest);
        assert_eq!(random("DATABASE_URL"), Random::Never);
        assert_eq!(random("HOOK_SECRET"), Random::Never);
        let mut problems = project.problems.iter();
        let missing = problems.find(|it| it.what == "RESEND_API_KEY").unwrap();
        assert!(matches!(missing.fix, Fix::Generate { .. }), "{missing:?}");
    }

    #[test]
    fn a_live_key_for_browsers_is_no_leak() {
        let live = |prefix: &str| format!("{prefix}_{}_{}", "live", "FAKE0000000000000000");
        let (_dir, project) = read_files(&[
            ("package.json", r#"{"dependencies":{"next":"15"}}"#),
            (
                ".env.local",
                &format!(
                    "NEXT_PUBLIC_STRIPE_KEY={}\nSTRIPE_KEY={}\n",
                    live("pk"),
                    live("sk")
                ),
            ),
            (
                "pay.ts",
                "use(process.env.NEXT_PUBLIC_STRIPE_KEY, process.env.STRIPE_KEY)\n",
            ),
        ]);
        let tone = |name: &str| {
            let mut problems = project.problems.iter();
            let problem = problems.find(|it| it.what == name && it.why.contains("live"));
            problem.unwrap().tone()
        };
        assert_eq!(tone("NEXT_PUBLIC_STRIPE_KEY"), Tone::Warn);
        assert_eq!(tone("STRIPE_KEY"), Tone::Bad);
        let is_secret = |name: &str| match variable(&project, name).cell(0) {
            Cell::Set(value) => value.is_secret,
            other => panic!("{other:?}"),
        };
        assert!(!is_secret("NEXT_PUBLIC_STRIPE_KEY"));
        assert!(is_secret("STRIPE_KEY"));
    }

    #[test]
    fn names_the_apps_that_do_not_start() {
        let mut files = WEB.to_vec();
        files.push(("apps/web/.env", "TWO=2\n"));
        let why = |files: &[(&str, &str)]| {
            let project = read_files(files).1;
            let mut problems = project.problems.into_iter();
            problems.find(|it| it.what == "ONE").unwrap().why
        };
        assert_eq!(why(&files), "the app does not start without it");
        files.extend([
            (
                "apps/api/package.json",
                r#"{"name":"api","scripts":{"start":"node index.js"}}"#,
            ),
            ("apps/api/index.js", "use(process.env.THREE)\n"),
            ("apps/api/.env", "THREE=3\n"),
        ]);
        assert_eq!(why(&files), "web does not start without it");
    }

    #[test]
    fn counts_like_the_commands() {
        let mut files = WEB.to_vec();
        files.extend([
            ("apps/web/.env", "TWO=2\nOLD=1\n"),
            (
                "apps/docs/package.json",
                r#"{"name":"docs","scripts":{"start":"serve"}}"#,
            ),
            ("scripts/seed.ts", "use(process.env.SEED)\n"),
            (
                ".github/workflows/ci.yml",
                "env:\n  TOKEN: ${{ secrets.TOKEN }}\n",
            ),
        ]);
        let (dir, project) = read_files(&files);
        let names: Vec<&str> = project
            .variables
            .iter()
            .map(|it| it.name.as_str())
            .collect();
        assert_eq!(names, ["OLD", "ONE", "TWO"]);
        let missing = project.variables.iter().filter(|it| it.is_missing());
        assert_eq!(missing.count(), 1);
        // One that has nothing to do with variables is no news.
        let listed = project.apps.iter().filter(|app| app.is_listed());
        let listed: Vec<&str> = listed.map(|app| app.dir.as_str()).collect();
        assert_eq!(listed, ["apps/web"]);

        let inventory = Inventory::read(dir.path()).unwrap();
        let repository = project::Project::whole(inventory);
        let scan = collect(&repository, &ScanArgs::default(), &|_| false);
        assert_eq!(scan.total, names.len());
        let missing = scan.variables.iter().filter(|it| !it.missing_in.is_empty());
        assert_eq!(missing.count(), 1);
        let facts = Facts::new(&repository.inventory, None, &|_| false);
        assert_eq!(facts.names().len(), names.len());
    }

    #[test]
    fn what_something_else_sets_is_not_missing() {
        let (_dir, project) = read_files(&[
            (
                "package.json",
                r#"{"scripts":{"dev":"next dev"},"dependencies":{"next":"15"}}"#,
            ),
            ("env.ts", "use(process.env.NODE_ENV, process.env.OTHER)\n"),
        ]);
        let node = variable(&project, "NODE_ENV");
        assert_eq!(node.cell(0), Cell::Elsewhere);
        assert_eq!(node.elsewhere, Some("Node tools"));
        assert_eq!(variable(&project, "OTHER").cell(0), Cell::Unset);
    }

    #[test]
    fn what_the_code_can_do_without_is_optional() {
        let schema = "export const env = z.object({\n  API_KEY: z.string(),\n  \
                      REGION: z.string().optional(),\n  LIMIT: z.coerce.number().default(5),\n  \
                      HOST: z.string(),\n}).parse(process.env)\n\
                      use(process.env.API_KEY, process.env.REGION, process.env.LIMIT)\n\
                      use(process.env.HOST, process.env.TIMEOUT ?? 5, process.env.OTHER)\n";
        let package = ("package.json", r#"{"scripts":{"dev":"node env.js"}}"#);
        let (_dir, project) = read_files(&[package, ("env.ts", schema), (".env", "HOST=a\n")]);
        let cell = |name: &str| variable(&project, name).cell(0);
        assert_eq!(cell("API_KEY"), Cell::Missing);
        for name in ["REGION", "LIMIT", "TIMEOUT"] {
            assert_eq!(cell(name), Cell::Optional, "{name}");
        }
        assert_eq!(cell("OTHER"), Cell::Unset);
        assert!(matches!(cell("HOST"), Cell::Set(_)));

        // Without a value that it needs there is nothing to set up.
        let code = ("env.ts", "use(process.env.LIMIT ?? 5)\n");
        let (_dir, project) = read_files(&[package, code]);
        assert!(!project.is_new);
        assert!(project.problems.is_empty(), "{:?}", project.problems);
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
