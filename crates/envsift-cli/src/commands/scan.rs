//! `envsift scan`: every env variable the code and config mention, app by app, with the file that
//! sets it.

use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::Args;
use envsift_core::automatic;
use envsift_core::envfiles::EnvFile;
use envsift_core::inventory::{AppSource, Mention, Place, Status};
use envsift_core::quote::quote_name;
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

/// What `envsift setup` does in a repository without env files.
pub(super) const FRESH_CLONE: &str = "there is no env file here yet, this makes one";

/// Files that could not be read and are listed by name.
const UNREADABLE: usize = 5;

/// With more variables than this the page is a summary, unless somebody asks for all of them.
const FULL: usize = 40;

/// Variables of each group in the summary.
const LISTED: usize = 10;

/// Arguments for `envsift scan`.
#[derive(Debug, Clone, Default, Args)]
pub struct ScanArgs {
    /// Only names with this text in them. `*` stands for anything, as in `STRIPE_*`.
    #[arg(value_name = "NAME")]
    pub names: Vec<String>,

    /// Only what the code does not start without, and nothing sets.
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

    /// List every variable, also names that only tests, scripts or CI workflows use.
    #[arg(long)]
    pub all: bool,

    /// List every usage under its variable.
    #[arg(long)]
    pub details: bool,

    #[command(flatten)]
    pub app: AppArg,
}

impl ScanArgs {
    /// Whether the arguments leave something out, besides tests, scripts and CI.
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
    /// How many variables there are, whatever the arguments leave out: those that code of the apps
    /// mentions, and those that only env files and templates have.
    pub total: usize,
    /// Names left out because only tests, scripts or CI use them.
    pub hidden: Hidden,
    /// Files and folders with code that could not be read, so names in them are missing.
    pub unreadable: Vec<Unreadable>,
}

/// How many names were left out, by who uses them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Hidden {
    /// Only used by scripts that people start by hand.
    pub scripts: usize,
    /// Only used by tests.
    pub tests: usize,
    /// Only used by CI workflows.
    pub ci: usize,
    /// Without a value, but optional. Only `--missing` leaves these out.
    pub optional: usize,
    /// Without a value, and the code does not say whether it needs one. Only `--missing` leaves
    /// these out.
    pub unclear: usize,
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
    /// False when a template should list it and none does for the apps that read it.
    pub documented: bool,
    /// Whether the code can do without it, because of a schema or a default.
    pub optional: bool,
    /// Where the code stops when it is not set. Only looked up for variables without a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needed_by: Option<Place>,
    /// The apps that do not start without it and get no value. Empty: it is not missing.
    pub missing_in: Vec<String>,
    /// The apps that get no value for it, those of `missing_in` included.
    #[serde(skip)]
    pub not_set_in: Vec<String>,
    /// A package that may read it by itself, when nothing here does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maybe_read_by: Option<String>,
    /// The most important code that mentions it: the app, scripts, tests or CI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    /// Where the code that mentions it runs, without repeats.
    pub contexts: Vec<UsageContext>,
    /// Every mention, those in the app first.
    pub usages: Vec<Usage>,
}

impl ScannedVariable {
    /// Whether an app does not start because it has no value.
    fn is_missing(&self) -> bool {
        !self.missing_in.is_empty()
    }

    /// Whether an app goes without a value, and the code does not say what that means.
    fn is_unclear(&self) -> bool {
        self.status.lacks_a_value() && !self.optional && !self.is_missing()
    }

    /// Whether `app` goes without a value, and the code does not say what that means.
    fn is_unclear_in(&self, app: &str) -> bool {
        let is_in = |apps: &[String]| apps.iter().any(|it| it == app);
        is_in(&self.not_set_in) && !is_in(&self.missing_in)
    }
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
    let is_long = scan.variables.len() > FULL;
    let mut page = if is_empty {
        nothing_left(&project, args, scan.hidden)
    } else if is_long && !args.is_filtered() && !args.all && !args.details {
        overview(&scan, &unused(&project, args), args)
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
    let mut variables = scan.variables.iter();
    let lacks_values = variables.any(|it| it.is_missing() || it.is_unclear());
    if lacks_values && project.inventory.is_fresh_clone() {
        ctx.output.next_step("envsift setup", FRESH_CLONE);
        return Ok(ExitStatus::Success);
    }
    let variables = scan.variables.iter();
    let most_used = variables.max_by_key(|variable| variable.usages.len());
    let most_used = most_used.filter(|_| !args.unused);
    if let Some(name) = most_used.and_then(|variable| quote_name(&variable.name)) {
        ctx.output.next_step(
            &format!("envsift why {name}"),
            "see where a value comes from",
        );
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
        let names = inventory.names().filter(|name| args.matches(name));
        variables.extend(names.filter_map(|name| describe(project, name, in_shell(name))));
        add_needs(project, &mut variables);
        variables.retain(|variable| {
            if !args.keeps(variable) {
                return false;
            }
            let count = match variable.scope {
                Some(Scope::Script) if !args.all => &mut hidden.scripts,
                Some(Scope::Test) if !args.all => &mut hidden.tests,
                Some(Scope::Ci) if !args.all => &mut hidden.ci,
                _ if args.missing && variable.optional => &mut hidden.optional,
                _ if args.missing && !variable.is_missing() => &mut hidden.unclear,
                _ => return true,
            };
            *count += 1;
            false
        });
    }
    let readers: BTreeSet<&str> = variables
        .iter()
        .flat_map(|variable| variable.apps.iter().map(|reader| reader.app.as_str()))
        .collect();
    let apps = inventory.workspace.apps.iter();
    let apps = apps.filter(|app| readers.contains(label(app)));
    let unreadable = inventory.unreadable.iter();
    let unreadable = unreadable.filter(|it| project.is_in_focus(&it.file));
    let mut unreadable: Vec<Unreadable> = unreadable.cloned().collect();
    // Show unread env files only for the focused app when scoped with --app.
    let env_unread = inventory.workspace.not_read_env_files.iter();
    let env_unread = env_unread.filter(|it| {
        project
            .app()
            .is_none_or(|app| inventory.concerns(app, &it.file))
    });
    unreadable.extend(env_unread.cloned());
    Scan {
        root: inventory.workspace.root.clone(),
        files_scanned: inventory.files_scanned,
        apps: apps.map(ScannedApp::from).collect(),
        variables,
        total: inventory.variables(project.app()).len(),
        hidden,
        unreadable,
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

/// Says where the code stops without the variables that have no value, and in which apps.
fn add_needs(project: &Project, variables: &mut [ScannedVariable]) {
    let open = variables.iter().filter(|it| it.status.lacks_a_value());
    let open: BTreeSet<String> = open.map(|it| it.name.clone()).collect();
    if open.is_empty() {
        return;
    }
    let inventory = &project.inventory;
    let mut needs = inventory.needs(&open);
    for variable in variables {
        let need = needs.remove(&variable.name).filter(|need| need.required);
        let readers = project.readers(&variable.name);
        let apps = inventory.missing_in(&variable.name, &readers, need.as_ref());
        variable.missing_in = apps.into_iter().map(|app| label(app).to_owned()).collect();
        variable.needed_by = need.map(|need| Place {
            file: need.file,
            line: need.line,
        });
    }
}

/// Everything known about one name. `None` when the app that is looked at does not run any code
/// that mentions it.
fn describe(project: &Project, name: &str, in_shell: bool) -> Option<ScannedVariable> {
    let inventory = &project.inventory;
    let is_wanted = |mention: &Mention<'_>| {
        let app = project.app();
        app.is_none_or(|app| inventory.runs_mention(app, mention))
    };
    let mentions = inventory.mentions(name).filter(is_wanted);
    let mut mentions: Vec<Mention<'_>> = mentions.collect();
    let scope = mentions.iter().map(|mention| mention.scope).min()?;
    // Stable, so files stay sorted inside each scope.
    mentions.sort_by_key(|mention| mention.scope);

    let readers = project.readers(name);
    let apps: Vec<AppSource> = readers
        .iter()
        .map(|reader| AppSource {
            app: label(reader.app).to_owned(),
            direct: reader.direct,
            source: inventory.source(reader.app, name).cloned(),
        })
        .collect();
    let not_set = readers.iter().copied();
    let not_set = not_set.filter(|reader| inventory.is_not_set(name, *reader, in_shell));
    let mut contexts: Vec<_> = mentions
        .iter()
        .map(|mention| mention.usage.context)
        .collect();
    contexts.sort_unstable();
    contexts.dedup();
    Some(ScannedVariable {
        name: name.to_owned(),
        status: inventory.status(name, &readers, in_shell),
        set_by: automatic::set_by(name),
        in_shell,
        apps,
        set_in: inventory.set_in(name),
        documented_in: inventory.listed_in(name),
        documented: !inventory.is_undocumented(name, &readers),
        optional: inventory.is_optional(name),
        needed_by: None,
        missing_in: Vec::new(),
        not_set_in: not_set.map(|it| label(it.app).to_owned()).collect(),
        maybe_read_by: None,
        scope: Some(scope),
        contexts,
        usages: mentions
            .into_iter()
            .map(|mention| mention.usage.clone())
            .collect(),
    })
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
        let app = project.app();
        app.is_none_or(|app| inventory.concerns(app, &place.file))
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
            optional: false,
            needed_by: None,
            missing_in: Vec::new(),
            not_set_in: Vec::new(),
            maybe_read_by: inventory.may_be_read_by(name).map(str::to_owned),
            scope: None,
            contexts: Vec::new(),
            usages: Vec::new(),
        });
    }
    found
}

/// Whether `name` has the pattern in it, or matches all of it when there is a `*`. Upper and
/// lower case are the same.
pub(crate) fn matches(pattern: &str, name: &str) -> bool {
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
fn nothing_left(project: &Project, args: &ScanArgs, hidden: Hidden) -> Page {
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
        "Nothing that the code needs to start is missing"
    } else if args.unused {
        "Nothing in your env files is unused"
    } else if args.undocumented {
        "The example files list everything the code reads"
    } else {
        "No code in the browser reads a variable"
    };
    page.add(Callout::new(Tone::Good, title));
    if let Some(line) = not_shown(hidden) {
        page.line(line);
    }
    page
}

/// Says how many names without a value `--missing` leaves out, and why.
fn not_shown(hidden: Hidden) -> Option<Text> {
    let kinds = [
        (hidden.optional, "not set but optional"),
        (hidden.unclear, "not set, and maybe not needed"),
    ];
    let kinds = kinds.iter().filter(|(count, _)| *count > 0);
    let kinds: Vec<String> = kinds
        .map(|(count, what)| format!("{}, {what}", plural(*count, "variable")))
        .collect();
    (!kinds.is_empty()).then(|| dim(format!("Not shown: {}", kinds.join("; "))))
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
    page.add(total(scan, args));
    if let Some(line) = not_shown(scan.hidden) {
        page.line(line);
    }
    let steps = more_to_see(scan, args);
    if !steps.is_empty() {
        page.add(steps);
    }
    page
}

/// The page for a repository with many variables: the apps with their numbers, and the names that
/// need attention.
fn overview(scan: &Scan, unused: &[ScannedVariable], args: &ScanArgs) -> Page {
    let mut page = Page::new();
    let (apps, others): (Vec<_>, Vec<_>) = scan.apps.iter().partition(|app| app.is_app);
    let mut note = plural(apps.len(), "app");
    if !others.is_empty() {
        note = format!("{note}, {}", plural(others.len(), "other package"));
    }
    page.section("Apps", &note);
    let mut table = Table::new([
        Column::new("App").path(),
        Column::new("").shorten().optional(),
        Column::new("Variables").right(),
        Column::new("Missing").right(),
        Column::new("Not set").right(),
    ]);
    for app in apps.into_iter().chain(others) {
        let count = |is_wanted: &dyn Fn(&ScannedVariable) -> bool| {
            scan.variables.iter().filter(|it| is_wanted(it)).count()
        };
        let number = |count: usize, tone: fn(String) -> Text| match count {
            0 => dim("-"),
            count => tone(count.to_string()),
        };
        let missing = count(&|it| it.missing_in.contains(&app.app));
        table.row([
            strong(title(app)),
            dim(kind(app)),
            count(&|it| it.apps.iter().any(|reader| reader.app == app.app)).into(),
            number(missing, bad),
            number(count(&|it| it.is_unclear_in(&app.app)), Text::from),
        ]);
    }
    page.add(table);
    if scan.variables.iter().any(ScannedVariable::is_unclear) {
        let text = "Not set: code reads it, and does not say whether it needs it.";
        page.line(dim(text));
    }

    let command = |flag: &str| Some(format!("{} {flag}", command(args)?));
    let missing = pick(scan, ScannedVariable::is_missing);
    let undocumented = pick(scan, |variable| !variable.documented);
    let unused: Vec<&ScannedVariable> = unused.iter().collect();
    for (title, note, variables, flag) in [
        ("Missing", "the code stops without it", missing, "--missing"),
        (
            "In no example file",
            "code reads it, and people do not know",
            undocumented,
            "--undocumented",
        ),
        ("Unused", "no code here reads it", unused, "--unused"),
    ] {
        if variables.is_empty() {
            continue;
        }
        page.section(title, &format!("{}, {note}", variables.len()));
        let mut table = Table::new([
            Column::new(""),
            Column::new("").path(),
            Column::new("").shorten().optional(),
        ]);
        for variable in variables.iter().take(LISTED) {
            let cells = [strong(&variable.name), reason(variable, scan)];
            table.row(cells.into_iter().chain(maybe(variable)));
        }
        let left = variables.len().saturating_sub(LISTED);
        if left > 0 {
            let command = command(flag).unwrap_or_else(|| format!("add {flag}"));
            table.footer(more(left, &command));
        }
        page.add(table);
    }
    page.end_section();
    page.add(total(scan, args));
    if let Some(command) = command("--all") {
        page.add(next_step(&command, "every variable"));
    }
    page
}

/// Where to look for a variable that needs attention.
fn reason(variable: &ScannedVariable, scan: &Scan) -> Text {
    let first = variable.usages.first();
    let read = first.map(|first| location(&scan.root, &first.file, first.line));
    match (&variable.needed_by, read) {
        (Some(place), _) if variable.is_missing() => location(&scan.root, &place.file, place.line),
        (_, Some(read)) => read,
        (_, None) => origin(variable, scan),
    }
}

/// Variables that belong together: read by one app, shared by several, or only in scripts, tests
/// or CI.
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
    for (title, scope) in [
        ("Scripts", Scope::Script),
        ("Tests", Scope::Test),
        ("CI", Scope::Ci),
    ] {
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
    Group {
        title: title(app).to_owned(),
        note: format!("{} · {}", kind(app), summary(&variables)),
        is_shared: false,
        variables,
    }
}

/// The folder of an app, or the name of the project for its root.
fn title(app: &ScannedApp) -> &str {
    if app.app == "." { &app.name } else { &app.app }
}

/// What kind of package an app is.
fn kind(app: &ScannedApp) -> &str {
    match app.framework.as_deref() {
        Some(framework) => framework,
        None if app.is_app => "app",
        None if app.app == "." => "root of the repository",
        None => "library no app uses",
    }
}

fn pick(scan: &Scan, is_wanted: impl Fn(&ScannedVariable) -> bool) -> Vec<&ScannedVariable> {
    let variables = scan.variables.iter();
    variables.filter(|variable| is_wanted(variable)).collect()
}

/// `12 variables, 1 missing, 3 not set`.
fn summary(variables: &[&ScannedVariable]) -> String {
    let mut text = plural(variables.len(), "variable");
    let missing = variables.iter().filter(|it| it.is_missing()).count();
    let unclear = variables.iter().filter(|it| it.is_unclear()).count();
    for (count, what) in [(missing, "missing"), (unclear, "not set")] {
        if count > 0 {
            text = format!("{text}, {count} {what}");
        }
    }
    text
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
        let mut variables = self.variables.iter();
        if variables.any(|it| it.maybe_read_by.is_some()) {
            columns.push(Column::new("").shorten());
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
            row.extend(maybe(variable));
            table.row(row);
        }
        table
    }
}

/// The package that may read a variable that nothing here reads.
fn maybe(variable: &ScannedVariable) -> Option<Text> {
    let package = variable.maybe_read_by.as_deref()?;
    Some(dim(format!("maybe read by {package}")))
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
            let text = match lacking.as_slice() {
                [app] => format!("not in {app}"),
                _ => format!("not in {}", plural(lacking.len(), "app")),
            };
            if variable.optional {
                dim(text)
            } else {
                warn(text)
            }
        }
        Status::Missing => match variable.set_in.first() {
            _ if variable.optional => dim("not set, optional"),
            Some(place) => warn(format!("only in {}", place.file)),
            None if variable.is_missing() => bad("missing"),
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

/// `7 variables, 8 mentions in 6 files · 2 client, 5 server`. Without a filter it counts all of
/// them: `9 variables, 2 of them not in the code of an app, 8 mentions in 6 files`.
fn total(scan: &Scan, args: &ScanArgs) -> Text {
    let listed = scan.variables.len();
    let is_all = !args.is_filtered() && !args.all;
    // Env files have them. Nothing reads them, or only tests, scripts and CI do.
    let others = scan.total.saturating_sub(listed);
    let variables = if is_all && others > 0 {
        let rest = format!(", {others} of them not in the code of an app");
        strong(plural(scan.total, "variable")) + rest
    } else {
        strong(plural(listed, "variable"))
    };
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
    let mut pairs = Pairs::new();
    let Some(command) = command(args) else {
        return pairs;
    };
    let mut add = |count: usize, what: &str, flag: &str| {
        if count > 0 {
            let command = next_step(&format!("{command} {flag}"), "");
            pairs.entry(format!("{count} {what}"), command);
        }
    };
    let variables = || scan.variables.iter();
    if !args.is_filtered() {
        let missing = variables().filter(|variable| variable.is_missing());
        add(missing.count(), "missing", "--missing");
        let undocumented = variables().filter(|variable| !variable.documented);
        add(undocumented.count(), "in no example file", "--undocumented");
    }
    let Hidden {
        scripts, tests, ci, ..
    } = scan.hidden;
    let hidden = scripts + tests + ci;
    add(hidden, "only in tests, scripts or CI", "--all");
    pairs
}

/// `envsift scan` with the names and the app that were asked for. `None` when one of them is not
/// safe to copy.
fn command(args: &ScanArgs) -> Option<String> {
    let mut command = "envsift scan".to_owned();
    let names = args.names.iter().map(|name| (" ", name));
    let app = args.app.app.iter().map(|app| (" --app ", app));
    for (before, word) in names.chain(app) {
        command.push_str(before);
        command.push_str(&quote_name(word)?);
    }
    Some(command)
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
