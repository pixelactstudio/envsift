//! `envsift scan`: every env variable the code and config mention, app by app, with the file that
//! sets it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use clap::Args;
use envsift_core::automatic;
use envsift_core::envfiles::EnvFile;
use envsift_core::inventory::{Inventory, Mention, Place, Reader};
use envsift_core::scanner::{Scope, Unreadable, Usage, UsageContext};
use envsift_core::suggest::suggestions;
use envsift_core::workspace::App;
use serde::Serialize;

use super::project::{AppArg, Project, label};
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::ExitStatus;
pub(crate) use crate::ui::plural;
use crate::ui::{
    Callout, Column, Page, Pairs, Table, Text, Tone, bad, dim, info, location, more, next_step,
    strong, warn,
};

/// Languages whose files configure or start things. A name in them does not have to be set.
const CONFIG_LANGUAGES: &[&str] = &[
    "compose",
    "dockerfile",
    "github-actions",
    "kubernetes",
    "shell",
    "toml",
    "vercel",
];

/// Files that could not be read and are listed by name.
const UNREADABLE: usize = 5;

/// Arguments for `envsift scan`.
#[derive(Debug, Clone, Default, Args)]
pub struct ScanArgs {
    /// Only names with this text in them. `*` stands for anything, as in `STRIPE_*`.
    #[arg(value_name = "NAME")]
    pub names: Vec<String>,

    /// Only what code reads but nothing sets.
    #[arg(long)]
    pub missing: bool,

    /// Only what env files have but nothing reads.
    #[arg(long, conflicts_with_all = ["missing", "undocumented", "client", "details"])]
    pub unused: bool,

    /// Only what no example file lists.
    #[arg(long)]
    pub undocumented: bool,

    /// Only what code in the browser reads.
    #[arg(long)]
    pub client: bool,

    /// Also names that only tests or CI workflows use.
    #[arg(long)]
    pub all: bool,

    /// List every usage under its variable.
    #[arg(long)]
    pub details: bool,

    #[command(flatten)]
    pub app: AppArg,
}

impl ScanArgs {
    /// Whether the arguments leave something out, besides tests and CI.
    fn is_filtered(&self) -> bool {
        self.missing || self.unused || self.undocumented || self.client || !self.names.is_empty()
    }

    fn matches(&self, name: &str) -> bool {
        self.names.is_empty() || self.names.iter().any(|pattern| matches(pattern, name))
    }

    fn keeps(&self, variable: &ScannedVariable) -> bool {
        (!self.missing || variable.status.lacks_a_value())
            && (!self.undocumented || !variable.documented)
            && (!self.client || variable.contexts.contains(&UsageContext::Client))
    }
}

/// Whether a variable has a value where it is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Every app whose own code reads it gets a value.
    Set,
    /// Some apps get a value, but not every app whose own code reads it.
    Partly,
    /// Code reads it, and no app gets a value.
    Missing,
    /// The system, a platform or a tool sets it.
    Automatic,
    /// Nothing sets it, but only config files, scripts, tests or CI mention it.
    Unset,
    /// An env file or a template lists it, but nothing reads it.
    Unused,
}

impl Status {
    /// Whether an app that reads the variable goes without a value.
    pub fn lacks_a_value(self) -> bool {
        matches!(self, Self::Missing | Self::Partly)
    }
}

/// What the project's code and env files say about its variables. This is the `--json` output.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scan {
    /// The folder that paths are relative to.
    pub root: PathBuf,
    /// How many files were read.
    pub files_scanned: usize,
    /// The apps that read the variables below.
    pub apps: Vec<ScannedApp>,
    /// Variables sorted by name.
    pub variables: Vec<ScannedVariable>,
    /// Names left out because only tests or CI use them.
    pub hidden: Hidden,
    /// Files and folders with code that could not be read, so names in them are missing.
    pub unreadable: Vec<Unreadable>,
}

/// How many names were left out, by who uses them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Hidden {
    /// Only used by tests.
    pub tests: usize,
    /// Only used by CI workflows.
    pub ci: usize,
}

/// An app or package with code that reads variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedApp {
    /// Folder, `.` for the root.
    pub app: String,
    /// Package name, else the folder name.
    pub name: String,
    /// Display name of its framework.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    /// Whether it runs by itself. False for libraries.
    pub is_app: bool,
}

/// One variable, who reads it and where it is set.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedVariable {
    /// Variable name.
    pub name: String,
    /// Whether it has a value.
    pub status: Status,
    /// Who sets it, when that is the system, a platform or a tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_by: Option<&'static str>,
    /// Whether the shell that runs envsift has it.
    pub in_shell: bool,
    /// The apps that run code which reads it, with the file each of them gets it from.
    pub apps: Vec<AppSource>,
    /// Env files that set it.
    pub set_in: Vec<Place>,
    /// Templates that list it.
    pub documented_in: Vec<Place>,
    /// Whether a template or a team file lists it for the apps that read it.
    pub documented: bool,
    /// Where the code stops when it is not set. Only looked up for variables without a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needed_by: Option<Place>,
    /// The most important code that mentions it: the app, tests or CI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    /// Where the code that mentions it runs, without repeats.
    pub contexts: Vec<UsageContext>,
    /// Every mention, those in the app first.
    pub usages: Vec<Usage>,
}

/// Where one app gets a variable from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppSource {
    /// Folder of the app, `.` for the root.
    pub app: String,
    /// Whether the app's own code reads it, not only a package it depends on.
    pub direct: bool,
    /// The assignment it gets. `None` when no env file it loads has one.
    pub source: Option<Place>,
}

/// Runs `envsift scan`.
pub fn run(ctx: &Context, args: &ScanArgs) -> CommandResult {
    let project = Project::read(ctx, &args.app)?;
    let scan = collect(&project, args, &|name| process_env(name).is_some());
    if ctx.output.is_json() {
        ctx.output.json(&scan)?;
        return Ok(ExitStatus::Success);
    }
    let is_empty = scan.variables.is_empty() && args.is_filtered();
    let mut page = if is_empty {
        nothing_left(&project, args)
    } else {
        page(&scan, args)
    };
    if !scan.unreadable.is_empty() {
        page.add(not_read(&scan.unreadable));
    }
    ctx.output.page(&page);
    if is_empty {
        return Ok(ExitStatus::Success);
    }
    let variables = scan.variables.iter();
    let most_used = variables.max_by_key(|variable| variable.usages.len());
    if let Some(variable) = most_used.filter(|_| !args.unused) {
        let command = format!("envsift why {}", variable.name);
        ctx.output
            .next_step(&command, "see where a value comes from");
    }
    Ok(ExitStatus::Success)
}

/// The variables of the project that match `args`. `in_shell` says whether the shell has a
/// variable.
pub fn collect(project: &Project, args: &ScanArgs, in_shell: &dyn Fn(&str) -> bool) -> Scan {
    let inventory = &project.inventory;
    let mut hidden = Hidden::default();
    let mut variables = Vec::new();
    if args.unused {
        variables.extend(unused(project, args));
    } else {
        let mut sources = Sources::new(inventory);
        for name in inventory.names().filter(|name| args.matches(name)) {
            let Some(variable) = describe(project, &mut sources, name, in_shell(name)) else {
                continue;
            };
            if !args.keeps(&variable) {
                continue;
            }
            match variable.scope {
                Some(Scope::Test) if !args.all => hidden.tests += 1,
                Some(Scope::Ci) if !args.all => hidden.ci += 1,
                _ => variables.push(variable),
            }
        }
    }
    add_needs(inventory, &mut variables);
    let readers: BTreeSet<&str> = variables
        .iter()
        .flat_map(|variable| variable.apps.iter().map(|reader| reader.app.as_str()))
        .collect();
    let apps = inventory.workspace.apps.iter();
    let apps = apps.filter(|app| readers.contains(label(app)));
    let unreadable = inventory.unreadable.iter();
    let unreadable = unreadable.filter(|it| project.is_in_focus(&it.file));
    Scan {
        root: inventory.workspace.root.clone(),
        files_scanned: inventory.files_scanned,
        apps: apps.map(ScannedApp::from).collect(),
        variables,
        hidden,
        unreadable: unreadable.cloned().collect(),
    }
}

impl From<&App> for ScannedApp {
    fn from(app: &App) -> Self {
        Self {
            app: label(app).to_owned(),
            name: app.name.clone(),
            framework: app.framework.map(|framework| framework.name.clone()),
            is_app: app.is_app,
        }
    }
}

/// Says where the code stops without the variables that have no value.
fn add_needs(inventory: &Inventory, variables: &mut [ScannedVariable]) {
    let open = variables.iter().filter(|it| it.status.lacks_a_value());
    let open: BTreeSet<String> = open.map(|it| it.name.clone()).collect();
    if open.is_empty() {
        return;
    }
    let mut needs = inventory.needs(&open);
    for variable in variables {
        let need = needs.remove(&variable.name).filter(|need| need.required);
        variable.needed_by = need.map(|need| Place {
            file: need.file,
            line: need.line,
        });
    }
}

/// Which assignment each app gets, read once per app.
struct Sources<'a> {
    inventory: &'a Inventory,
    by_app: BTreeMap<&'a str, BTreeMap<&'a str, Place>>,
}

impl<'a> Sources<'a> {
    fn new(inventory: &'a Inventory) -> Self {
        Self {
            inventory,
            by_app: BTreeMap::new(),
        }
    }

    fn get(&mut self, app: &'a App, name: &str) -> Option<Place> {
        let inventory = self.inventory;
        let known = self.by_app.entry(app.dir.as_str()).or_insert_with(|| {
            let variables = inventory.workspace.variables_of(app, None);
            let places = variables.into_iter().map(|variable| {
                let place = Place {
                    file: real_path(variable.file.link_to.as_ref(), &variable.file.path),
                    line: variable.entry.line,
                };
                (variable.entry.key.as_str(), place)
            });
            places.collect()
        });
        known.get(name).cloned()
    }
}

/// The file with the values: what a link leads to, else the file itself.
fn real_path(link_to: Option<&String>, path: &str) -> String {
    link_to.cloned().unwrap_or_else(|| path.to_owned())
}

/// Everything known about one name. `None` when the app that is looked at does not run any code
/// that mentions it.
fn describe<'a>(
    project: &'a Project,
    sources: &mut Sources<'a>,
    name: &str,
    in_shell: bool,
) -> Option<ScannedVariable> {
    let inventory = &project.inventory;
    let is_wanted = |package: &App| match project.app() {
        Some(app) => inventory.runs(app, package),
        None => true,
    };
    let mut mentions: Vec<Mention<'_>> = inventory
        .mentions(name)
        .filter(|mention| is_wanted(mention.package))
        .collect();
    let scope = mentions.iter().map(|mention| mention.scope).min()?;
    // Stable, so files stay sorted inside each scope.
    mentions.sort_by_key(|mention| mention.scope);

    let readers = inventory.readers(name).into_iter();
    let readers =
        readers.filter(|reader| project.app().is_none_or(|app| app.dir == reader.app.dir));
    let readers: Vec<Reader<'_>> = readers.collect();
    let apps: Vec<AppSource> = readers
        .iter()
        .map(|reader| AppSource {
            app: label(reader.app).to_owned(),
            direct: reader.direct,
            source: sources.get(reader.app, name),
        })
        .collect();
    let set_in = inventory.set_in(name);

    let set_by = automatic::set_by(name);
    let is_read = mentions.iter().any(|mention| {
        mention.scope == Scope::App && !CONFIG_LANGUAGES.contains(&mention.usage.language.as_str())
    });
    let has_value = if apps.is_empty() {
        // Only tests or CI mention it, and nobody knows which files they load.
        !set_in.is_empty()
    } else {
        apps.iter().any(|reader| reader.source.is_some())
    };
    let is_lacking = apps
        .iter()
        .any(|reader| reader.direct && reader.source.is_none());
    let status = if has_value && is_read && is_lacking && !in_shell {
        Status::Partly
    } else if has_value {
        Status::Set
    } else if set_by.is_some() {
        Status::Automatic
    } else if in_shell {
        Status::Set
    } else if is_read {
        Status::Missing
    } else {
        Status::Unset
    };

    let mut contexts: Vec<_> = mentions
        .iter()
        .map(|mention| mention.usage.context)
        .collect();
    contexts.sort_unstable();
    contexts.dedup();
    let needs_no_entry = matches!(status, Status::Automatic | Status::Unset);
    let documented = needs_no_entry || inventory.is_documented(name, &readers);
    Some(ScannedVariable {
        name: name.to_owned(),
        status,
        set_by,
        in_shell,
        apps,
        set_in,
        documented_in: templates_with(inventory, name),
        documented,
        needed_by: None,
        scope: Some(scope),
        contexts,
        usages: mentions
            .into_iter()
            .map(|mention| mention.usage.clone())
            .collect(),
    })
}

fn templates_with(inventory: &Inventory, name: &str) -> Vec<Place> {
    let files = inventory.workspace.env_files.iter();
    files
        .filter(|file| file.is_example() && !file.is_link())
        .filter_map(|file| {
            let line = file.document.get(name)?.line;
            let file = file.path.clone();
            Some(Place { file, line })
        })
        .collect()
}

/// What env files and templates list although nothing reads it.
fn unused(project: &Project, args: &ScanArgs) -> Vec<ScannedVariable> {
    let inventory = &project.inventory;
    let workspace = &inventory.workspace;
    let is_template = |place: &Place| {
        let file = workspace.env_file(&place.file);
        file.is_some_and(EnvFile::is_example)
    };
    let belongs_here = |place: &Place| {
        project.app().is_none_or(|app| {
            // Files in the app's folder count in every mode, not only those it loads now.
            let owner = workspace.app_for_path(&place.file);
            let mut loaded = app.env_files.iter();
            owner.is_some_and(|owner| owner.dir == app.dir)
                || loaded.any(|file| file.real_path() == place.file)
                || app.example.as_ref() == Some(&place.file)
        })
    };
    let mut found = Vec::new();
    for (name, places) in inventory.unread() {
        let places = places.into_iter().filter(belongs_here);
        let (documented_in, set_in): (Vec<Place>, Vec<Place>) = places.partition(is_template);
        if !args.matches(name) || (documented_in.is_empty() && set_in.is_empty()) {
            continue;
        }
        found.push(ScannedVariable {
            name: name.to_owned(),
            status: Status::Unused,
            set_by: None,
            in_shell: false,
            apps: Vec::new(),
            set_in,
            documented: !documented_in.is_empty(),
            documented_in,
            needed_by: None,
            scope: None,
            contexts: Vec::new(),
            usages: Vec::new(),
        });
    }
    found
}

/// Whether `name` has the pattern in it, or matches all of it when there is a `*`. Upper and
/// lower case are the same.
fn matches(pattern: &str, name: &str) -> bool {
    let pattern = pattern.to_ascii_uppercase();
    let name = name.to_ascii_uppercase();
    let Some((start, rest)) = pattern.split_once('*') else {
        return name.contains(&pattern);
    };
    let Some(mut left) = name.strip_prefix(start) else {
        return false;
    };
    let (middle, end) = rest.rsplit_once('*').unwrap_or(("", rest));
    for part in middle.split('*') {
        let Some(at) = left.find(part) else {
            return false;
        };
        left = &left[at + part.len()..];
    }
    left.ends_with(end)
}

/// What to say when the filters leave nothing.
fn nothing_left(project: &Project, args: &ScanArgs) -> Page {
    let mut page = Page::new();
    if !args.names.is_empty() {
        let wanted = args.names.join("`, `");
        let mut callout = Callout::new(Tone::Dim, &format!("No variable matches `{wanted}`"));
        let names: Vec<&str> = project.inventory.names().collect();
        let similar = args.names.iter();
        let similar = similar.flat_map(|name| suggestions(name, names.iter().copied(), 2));
        let similar: Vec<&str> = similar.collect();
        if !similar.is_empty() {
            callout = callout.detail(format!("Similar names: {}", similar.join(", ")));
        }
        page.add(callout);
        return page;
    }
    let title = if args.missing {
        "Everything the code reads has a value"
    } else if args.unused {
        "Nothing in your env files is unused"
    } else if args.undocumented {
        "The example files list everything the code reads"
    } else {
        "No code in the browser reads a variable"
    };
    page.add(Callout::new(Tone::Good, title));
    page
}

/// Says which files are missing from the result.
pub(super) fn not_read(files: &[Unreadable]) -> Callout {
    let title = "Not every file could be read";
    let detail = "Variables in these files are missing here:";
    let mut callout = Callout::new(Tone::Warn, title).detail(detail);
    for file in files.iter().take(UNREADABLE) {
        let reason = dim(format!("  {}", file.reason));
        callout = callout.detail(Text::from(&file.file) + reason);
    }
    let left = files.len().saturating_sub(UNREADABLE);
    if left > 0 {
        callout = callout.detail(more(left, "add --json"));
    }
    callout
}

fn page(scan: &Scan, args: &ScanArgs) -> Page {
    let mut page = Page::new();
    if scan.variables.is_empty() && scan.hidden == Hidden::default() {
        let files = plural(scan.files_scanned, "file");
        let detail = format!(
            "Looked at {files}. Dependencies, build folders and ignored files are skipped."
        );
        page.add(Callout::new(Tone::Dim, "No env variables found").detail(detail));
        return page;
    }
    if args.details {
        for variable in &scan.variables {
            let uses = plural(variable.usages.len(), "use");
            page.section(&variable.name, &uses);
            page.add(usages(variable, scan));
        }
        page.end_section();
    } else {
        let groups = groups(scan);
        let is_single = groups.len() == 1;
        for group in groups {
            if !is_single || scan.apps.iter().any(|app| app.app != ".") {
                page.section(&group.title, &group.note);
            }
            page.add(group.table(scan));
        }
        page.end_section();
    }
    page.add(total(scan));
    let steps = more_to_see(scan, args);
    if !steps.is_empty() {
        page.add(steps);
    }
    page
}

/// Variables that belong together: read by one app, shared by several, or only in tests or CI.
struct Group<'a> {
    title: String,
    note: String,
    is_shared: bool,
    variables: Vec<&'a ScannedVariable>,
}

fn groups(scan: &Scan) -> Vec<Group<'_>> {
    let apps = scan.apps.iter();
    let (apps, libraries): (Vec<_>, Vec<_>) = apps.partition(|app| app.is_app);
    let mut groups: Vec<Group<'_>> = Vec::new();
    groups.extend(apps.into_iter().map(|app| group_of(scan, app)));
    let shared = pick(scan, |variable| variable.apps.len() > 1);
    groups.push(Group {
        title: "Several apps".to_owned(),
        note: summary(&shared),
        is_shared: true,
        variables: shared,
    });
    groups.extend(libraries.into_iter().map(|app| group_of(scan, app)));
    for (title, scope) in [("Tests", Scope::Test), ("CI", Scope::Ci)] {
        let variables = pick(scan, |variable| {
            variable.apps.is_empty() && variable.scope == Some(scope)
        });
        groups.push(Group {
            title: title.to_owned(),
            note: plural(variables.len(), "variable"),
            is_shared: false,
            variables,
        });
    }
    let unused = pick(scan, |variable| variable.status == Status::Unused);
    groups.push(Group {
        title: "Unused".to_owned(),
        note: plural(unused.len(), "variable"),
        is_shared: false,
        variables: unused,
    });
    groups.retain(|group| !group.variables.is_empty());
    groups
}

/// What only one app or package reads.
fn group_of<'a>(scan: &'a Scan, app: &ScannedApp) -> Group<'a> {
    let variables = pick(scan, |variable| match variable.apps.as_slice() {
        [only] => only.app == app.app,
        _ => false,
    });
    let is_root = app.app == ".";
    let title = if is_root { &app.name } else { &app.app };
    let kind = match app.framework.as_deref() {
        Some(framework) => framework,
        None if app.is_app => "app",
        None if is_root => "root of the repository",
        None => "library that no app here uses",
    };
    Group {
        title: title.clone(),
        note: format!("{kind} · {}", summary(&variables)),
        is_shared: false,
        variables,
    }
}

fn pick(scan: &Scan, is_wanted: impl Fn(&ScannedVariable) -> bool) -> Vec<&ScannedVariable> {
    let variables = scan.variables.iter();
    variables.filter(|variable| is_wanted(variable)).collect()
}

/// `12 variables, 3 not set`.
fn summary(variables: &[&ScannedVariable]) -> String {
    let count = plural(variables.len(), "variable");
    let missing = variables.iter();
    let missing = missing.filter(|variable| variable.status.lacks_a_value());
    match missing.count() {
        0 => count,
        missing => format!("{count}, {missing} not set"),
    }
}

impl Group<'_> {
    /// One row per variable.
    fn table(&self, scan: &Scan) -> Table {
        let mut columns = vec![Column::new("Variable"), Column::new("Set in").path()];
        if self.is_shared {
            columns.push(Column::new("Read by").shorten().optional());
        }
        let is_read = self.variables.iter().any(|it| !it.usages.is_empty());
        if is_read {
            columns.extend([
                Column::new("Where").shorten().optional(),
                Column::new("First read").path().optional(),
                Column::new("Uses").right().optional(),
            ]);
        }
        let mut table = Table::new(columns);
        for variable in &self.variables {
            let mut row = vec![strong(&variable.name), origin(variable, scan)];
            if self.is_shared {
                let apps = variable.apps.iter().map(|reader| reader.app.as_str());
                row.push(dim(apps.collect::<Vec<_>>().join(", ")));
            }
            if let Some(first) = variable.usages.first() {
                let contexts = variable.contexts.iter().copied().map(context);
                row.extend([
                    Text::join(contexts, ", "),
                    location(&scan.root, &first.file, first.line),
                    Text::from(variable.usages.len()),
                ]);
            }
            table.row(row);
        }
        table
    }
}

/// Where a variable gets its value, or that it has none.
fn origin(variable: &ScannedVariable, scan: &Scan) -> Text {
    let places = |places: BTreeSet<&Place>| match places.first() {
        Some(place) if places.len() == 1 => location(&scan.root, &place.file, place.line),
        _ => Text::from(plural(places.len(), "file")),
    };
    match variable.status {
        Status::Set => {
            let sources = variable.apps.iter();
            let sources: BTreeSet<&Place> = sources.filter_map(|app| app.source.as_ref()).collect();
            if !sources.is_empty() {
                places(sources)
            } else if variable.in_shell {
                Text::from("your shell")
            } else {
                places(variable.set_in.iter().collect())
            }
        }
        Status::Partly => {
            let lacking = variable.apps.iter();
            let lacking = lacking.filter(|app| app.direct && app.source.is_none());
            let lacking: Vec<&str> = lacking.map(|app| app.app.as_str()).collect();
            warn(match lacking.as_slice() {
                [app] => format!("not in {app}"),
                _ => format!("not in {}", plural(lacking.len(), "app")),
            })
        }
        Status::Missing => match variable.set_in.first() {
            Some(place) => warn(format!("only in {}", place.file)),
            None if variable.needed_by.is_some() => bad("not set, needed"),
            None => warn("not set"),
        },
        Status::Automatic => dim(format!("by {}", variable.set_by.unwrap_or_default())),
        Status::Unset => dim("-"),
        Status::Unused => {
            let all = variable.set_in.iter().chain(&variable.documented_in);
            places(all.collect())
        }
    }
}

/// `7 variables, 8 mentions in 6 files · 2 client, 5 server`.
fn total(scan: &Scan) -> Text {
    let variables = strong(plural(scan.variables.len(), "variable"));
    let mentions = scan.variables.iter().map(|variable| variable.usages.len());
    let mentions: usize = mentions.sum();
    if mentions == 0 {
        return variables;
    }
    let files = plural(scan.files_scanned, "file");
    let client = count(scan, UsageContext::Client);
    let server = count(scan, UsageContext::Server);
    let mentions = plural(mentions, "mention");
    variables
        + format!(", {mentions} in {files}")
        + dim(format!(" · {client} client, {server} server"))
}

/// Counts of what deserves a look, with the command that lists it.
fn more_to_see(scan: &Scan, args: &ScanArgs) -> Pairs {
    let mut command = "envsift scan".to_owned();
    for name in &args.names {
        let _ = write!(command, " {name}");
    }
    if let Some(app) = &args.app.app {
        let _ = write!(command, " --app {app}");
    }
    let mut pairs = Pairs::new();
    let mut add = |count: usize, what: &str, flag: &str| {
        if count > 0 {
            let command = next_step(&format!("{command} {flag}"), "");
            pairs.entry(format!("{count} {what}"), command);
        }
    };
    let variables = || scan.variables.iter();
    if !args.is_filtered() {
        let missing = variables().filter(|variable| variable.status.lacks_a_value());
        add(missing.count(), "read but not set", "--missing");
        let undocumented = variables().filter(|variable| !variable.documented);
        add(undocumented.count(), "in no example file", "--undocumented");
    }
    let Hidden { tests, ci } = scan.hidden;
    add(tests + ci, "only in tests or CI", "--all");
    pairs
}

/// One row per usage of a variable.
fn usages(variable: &ScannedVariable, scan: &Scan) -> Table {
    let mut table = Table::new([
        Column::new("").path(),
        Column::new(""),
        Column::new("").optional(),
    ]);
    for usage in &variable.usages {
        table.row([
            location(&scan.root, &usage.file, usage.line),
            context(usage.context),
            dim(&usage.language),
        ]);
    }
    table
}

/// Where code runs. Code on the client stands out: everyone can read what it reads.
pub(super) fn context(context: UsageContext) -> Text {
    match context {
        UsageContext::Client => info(context.as_str()),
        UsageContext::Unknown => dim(context.as_str()),
        _ => Text::from(context.as_str()),
    }
}

fn count(scan: &Scan, context: UsageContext) -> usize {
    let variables = scan.variables.iter();
    variables
        .filter(|variable| variable.contexts.contains(&context))
        .count()
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn matches_names_by_text_or_pattern() {
        assert!(matches("stripe", "NEXT_PUBLIC_STRIPE_KEY"));
        assert!(!matches("stripe", "DATABASE_URL"));
        assert!(matches("STRIPE_*", "STRIPE_KEY"));
        assert!(!matches("STRIPE_*", "NEXT_PUBLIC_STRIPE_KEY"));
        assert!(matches("*_URL", "DATABASE_URL"));
        assert!(!matches("*_URL", "URL_BASE"));
        assert!(matches("NEXT_*_KEY", "NEXT_PUBLIC_KEY"));
        assert!(matches("*public*key*", "NEXT_PUBLIC_STRIPE_KEY_ID"));
        assert!(!matches("*key*public*", "NEXT_PUBLIC_STRIPE_KEY"));
        // The start and the end may not share letters.
        assert!(!matches("KEY*KEY", "KEY"));
        assert!(matches("*", "ANY"));
    }
}
