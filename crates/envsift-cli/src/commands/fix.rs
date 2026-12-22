//! `envsift fix`: does what the findings of `report` say, one change at a time.
//!
//! [`plan`] reads the project and says which lines would change; it changes nothing. [`apply`]
//! makes one of these changes. Values are never changed or shown. Changes that only add names are
//! safe, as long as they are few and no guess: `--yes` and AI agents may make them. For everything
//! else a person is asked.

mod edit;
mod lists;
mod page;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use clap::{Args, ValueEnum};
use envsift_core::envfiles::EnvFile;
use envsift_core::findings::{Facts, Finding, is_shared_by_design, place_for_secrets};
use envsift_core::inventory::Reader;
use envsift_core::quote::quote_name;
use envsift_core::rules::known_var;
use envsift_core::time::now_unix;
use envsift_core::workspace::App;
use serde::Serialize;
use serde_json::json;

pub use self::edit::Change;
use self::edit::Edit;
pub use self::page::page;
use super::check::git;
use super::project::{AppArg, Project};
use super::scan::matches;
use super::setup::EXAMPLE_FILE;
use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::error::{Advice, CliError, ExitStatus};
use crate::share::files::{is_in_project, read_optional, write_private, write_public};
use crate::share::gitignore::{git_ignores, is_tracked};
use crate::ui::{Callout, Page, Tone, plural, prompt};

const GITIGNORE: &str = ".gitignore";

/// More names than this are not added to an example file without a person who looks at them.
const FEW: usize = 10;

/// Arguments for `envsift fix`.
#[derive(Debug, Clone, Default, Args)]
pub struct FixArgs {
    /// Only what is about these variables. `*` stands for anything, as in `STRIPE_*`.
    #[arg(value_name = "NAME")]
    pub names: Vec<String>,

    /// Only this kind of change. Repeat it for more kinds.
    #[arg(long, value_name = "KIND", value_delimiter = ',')]
    pub only: Vec<FixKind>,

    /// Show every change and make none.
    #[arg(long)]
    pub dry_run: bool,

    /// Make the changes that only add a few names without asking. Others still ask.
    #[arg(short, long, conflicts_with = "dry_run")]
    pub yes: bool,

    #[command(flatten)]
    pub app: AppArg,
}

/// A kind of change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum FixKind {
    /// Add names that the code reads to the example file.
    Example,
    /// Add env files to .gitignore.
    Gitignore,
    /// Add names that the code reads to turbo.json.
    Turbo,
    /// Take env files with secrets out of git and keep them here.
    Git,
    /// Rename misspelled variables.
    Rename,
    /// Remove names that nothing reads from example files.
    Stale,
}

impl FixKind {
    /// Whether the change only adds names, so that nothing can get lost.
    pub fn is_safe(self) -> bool {
        matches!(self, Self::Example | Self::Gitignore | Self::Turbo)
    }

    /// The kind that solves a finding, from the command the finding names.
    fn of(finding: &Finding) -> Option<Self> {
        let command = finding.command.as_deref()?;
        let kind = command.strip_prefix("envsift fix --only ")?;
        Self::from_str(kind, false).ok()
    }
}

/// Which changes to plan. The default is all of them.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Only what is about these names or patterns. Empty means everything.
    pub names: Vec<String>,
    /// Only these kinds. Empty means all.
    pub only: Vec<FixKind>,
}

impl Filter {
    fn has_name(&self, name: &str) -> bool {
        self.names.is_empty() || self.names.iter().any(|it| matches(it, name))
    }

    fn has_kind(&self, kind: FixKind) -> bool {
        self.only.is_empty() || self.only.contains(&kind)
    }
}

/// One change that a person can say yes to. It has no values in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fix {
    /// What kind of change it is.
    pub kind: FixKind,
    /// One line that says it, for example `Add 3 names to .env.example`.
    pub title: String,
    /// The file it is about, relative to the root of the repository.
    pub file: String,
    /// The variables it is about.
    pub names: Vec<String>,
    /// Whether it only adds names, and few that the app surely reads. Then `--yes` and AI agents
    /// may do it.
    pub is_safe: bool,
    /// What to know before saying yes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The git command that is part of it, when it is safe to copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The file whose lines change. Not `file` when a file goes out of git.
    pub changed_file: String,
    /// The lines that change.
    pub changes: Vec<Change>,
    #[serde(skip)]
    edit: Option<Edit>,
    /// Hash of the lines, to notice when they are not the same any more.
    #[serde(skip)]
    seen: Option<[u8; 32]>,
    /// Whether the file whose lines change holds values.
    #[serde(skip)]
    is_private: bool,
}

impl Fix {
    fn new(kind: FixKind, title: String, file: &str) -> Self {
        let changed_file = if kind == FixKind::Git {
            GITIGNORE
        } else {
            file
        };
        Self {
            kind,
            title,
            file: file.to_owned(),
            names: Vec::new(),
            is_safe: kind.is_safe(),
            warning: None,
            command: None,
            changed_file: changed_file.to_owned(),
            changes: Vec::new(),
            edit: None,
            seen: None,
            is_private: false,
        }
    }

    /// Whether the change keeps `file` out of git.
    pub fn ignores(&self, file: &str) -> bool {
        matches!(&self.edit, Some(Edit::Ignore(paths)) if paths.iter().any(|it| it == file))
    }

    /// Adds the change to the file. `None` when the file has nothing to change, or when the
    /// change does not fit it. A file outside of the repository is not read.
    fn with(mut self, root: &Path, edit: Edit) -> Result<Option<Self>, CliError> {
        let path = root.join(&self.changed_file);
        if !is_in_project(root, &path) {
            let file = &self.changed_file;
            self.warning = Some(format!(
                "A link leads from {file} to a file that is not part of the repository, so \
                 EnvSift does not change it."
            ));
            self.edit = Some(edit);
            return Ok(Some(self));
        }
        let text = read_optional(&path)?;
        let diff = edit.diff(&text.unwrap_or_default());
        let Some(diff) = diff.filter(|diff| !diff.changes.is_empty()) else {
            return Ok(None);
        };
        self.changes = diff.changes;
        self.seen = Some(diff.seen);
        self.edit = Some(edit);
        Ok(Some(self))
    }
}

/// Runs `envsift fix`.
pub fn run(ctx: &Context, args: &FixArgs) -> CommandResult {
    let project = Project::read(ctx, &args.app)?;
    let filter = Filter {
        names: args.names.clone(),
        only: args.only.clone(),
    };
    let fixes = plan(&project, &filter)?;
    let root = &project.inventory.workspace.root;
    // One change that fails does not hide that others were made.
    let mut status = ExitStatus::Success;
    if ctx.output.is_json() {
        let mut list = Vec::new();
        for fix in &fixes {
            let result = (args.yes && fix.is_safe).then(|| apply(root, fix));
            let mut value = serde_json::to_value(fix)?;
            value["done"] = json!(matches!(result, Some(Ok(()))));
            if let Some(Err(error)) = result {
                let Advice { why, next, .. } = error.advice();
                value["error"] = json!({
                    "kind": error.kind(),
                    "message": error.message(),
                    "why": why,
                    "next": next,
                });
                status = ExitStatus::Findings;
            }
            list.push(value);
        }
        ctx.output.json(&json!({ "root": root, "fixes": list }))?;
        return Ok(status);
    }
    if fixes.is_empty() {
        let mut page = Page::new();
        page.add(Callout::new(Tone::Good, "Nothing to fix here"));
        ctx.output.page(&page);
        let what = "see what only a person can fix";
        ctx.output.next_step("envsift report", what);
        return Ok(ExitStatus::Success);
    }
    let can_ask = !args.dry_run && prompt::interactive();
    let mut left: Vec<&Fix> = Vec::new();
    for fix in &fixes {
        ctx.output.page(&page::page(fix));
        let is_wanted = if args.yes && fix.is_safe {
            true
        } else if can_ask {
            prompt::confirm(&format!("{}?", fix.title), fix.is_safe)?
        } else {
            false
        };
        if !is_wanted {
            left.push(fix);
            continue;
        }
        match apply(root, fix) {
            Ok(()) => ctx.output.success(&format!("Done: {}", fix.title)),
            Err(error) => {
                ctx.output.failure(&error);
                status = ExitStatus::Findings;
            }
        }
    }
    say_what_is_left(ctx, args, &left, can_ask);
    Ok(status)
}

/// The next step for changes that were not made.
fn say_what_is_left(ctx: &Context, args: &FixArgs, left: &[&Fix], did_ask: bool) {
    let safe = left.iter().filter(|fix| fix.is_safe).count();
    if left.is_empty() || did_ask {
        return;
    }
    if args.dry_run {
        let what = "asks before each of them";
        ctx.output.next_step("envsift fix", what);
    } else if safe > 0 {
        let what = format!("makes {} that only add names", plural(safe, "change"));
        ctx.output.next_step("envsift fix --yes", &what);
    }
    if left.len() > safe && !args.dry_run {
        let note = match left.len() - safe {
            1 => "1 change needs a person: run `envsift fix` in a terminal.".to_owned(),
            count => format!("{count} changes need a person: run `envsift fix` in a terminal."),
        };
        ctx.output.note(&note);
    }
}

/// The changes that solve findings, the safe ones first. Reads files and changes nothing.
pub fn plan(project: &Project, filter: &Filter) -> Result<Vec<Fix>, CliError> {
    let facts = Facts::new(&project.inventory, project.app(), &|_| false);
    let findings = facts.findings(now_unix());
    let wanted = |kind: FixKind| {
        let is_wanted = filter.has_kind(kind);
        let findings = findings.iter();
        findings.filter(move |it| is_wanted && FixKind::of(it) == Some(kind))
    };
    let planner = Planner {
        project,
        facts: &facts,
        filter,
    };
    let mut fixes = Vec::new();
    planner.templates(wanted(FixKind::Example), &mut fixes)?;
    planner.ignored(wanted(FixKind::Gitignore), &mut fixes)?;
    planner.turbo(wanted(FixKind::Turbo), &mut fixes)?;
    planner.shared(wanted(FixKind::Gitignore), &mut fixes)?;
    planner.untracked(wanted(FixKind::Git), &mut fixes)?;
    if filter.has_kind(FixKind::Rename) {
        planner.renamed(&mut fixes)?;
    }
    planner.removed(wanted(FixKind::Stale), &mut fixes)?;
    Ok(fixes)
}

/// Makes one change. Refuses when the lines are not what the plan saw or when the file is not in
/// the repository, and refuses agents everything that is not safe.
pub fn apply(root: &Path, fix: &Fix) -> Result<(), CliError> {
    if !fix.is_safe {
        refuse_agents(match fix.kind {
            FixKind::Example => "add names to an example file that a person has to look at",
            FixKind::Git => "take files out of git",
            FixKind::Gitignore => "ignore files that a team can share",
            FixKind::Rename => "rename variables",
            _ => "remove names",
        })?;
    }
    if fix.kind == FixKind::Git && !is_tracked(root, &fix.file) {
        return Err(outdated(&fix.file));
    }
    let path = root.join(&fix.changed_file);
    let mut changed = None;
    if let Some(edit) = &fix.edit {
        if !is_in_project(root, &path) {
            return Err(outside(&fix.changed_file));
        }
        let text = read_optional(&path)?.unwrap_or_default();
        let seen = edit.diff(&text).map(|diff| diff.seen);
        changed = edit.apply(&text).filter(|_| seen == fix.seen);
        if changed.is_none() {
            return Err(outdated(&fix.changed_file));
        }
    }
    if fix.kind == FixKind::Git {
        // Git reads a plain name as a pattern, and one with `:` in front as an instruction.
        let file = format!(":(literal){}", fix.file);
        git::quiet(root, &["rm", "--cached", "--quiet", "--", &file])?;
    }
    let Some(text) = changed else {
        return Ok(());
    };
    if fix.is_private {
        write_private(&path, text.as_bytes())
    } else {
        write_public(&path, text.as_bytes())
    }
}

fn outdated(file: &str) -> CliError {
    CliError::failed("changed", format!("{file} has changed since the plan"))
        .why("the lines to change are not the same, so nothing was written")
        .next_step("run `envsift fix` again to see the change as it is now")
}

fn outside(file: &str) -> CliError {
    CliError::failed("outside", format!("{file} is not part of the repository"))
        .why("a link leads to a file somewhere else, so nothing was written")
        .next_step("put a real file in its place, or change the other file yourself")
}

/// Turns findings into changes.
struct Planner<'a> {
    project: &'a Project,
    facts: &'a Facts<'a>,
    filter: &'a Filter,
}

impl Planner<'_> {
    fn root(&self) -> &Path {
        &self.project.inventory.workspace.root
    }

    /// Names that go into a template, or into a new one.
    fn templates<'f>(
        &self,
        findings: impl Iterator<Item = &'f Finding>,
        fixes: &mut Vec<Fix>,
    ) -> Result<(), CliError> {
        let mut by_file: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for finding in findings {
            let names = finding.variables.iter().chain(&finding.variable);
            for name in names.filter(|name| self.filter.has_name(name)) {
                let file = finding.file.clone();
                let file = file.unwrap_or_else(|| self.new_template(name));
                by_file.entry(file).or_default().insert(name.clone());
            }
        }
        for (file, names) in by_file {
            let count = plural(names.len(), "name");
            let is_new = !self.root().join(&file).exists();
            let title = if is_new {
                format!("Create {file} with {count}")
            } else {
                format!("Add {count} to {file}")
            };
            let entries = names.iter().map(|name| {
                let about = known_var(name).map(|known| known.description.clone());
                (name.clone(), about)
            });
            let edit = Edit::Document(entries.collect());
            let fix = Fix::new(FixKind::Example, title, &file);
            let Some(mut fix) = fix.with(self.root(), edit)? else {
                continue;
            };
            if git_ignores(self.root(), &file) == Some(true) && !is_tracked(self.root(), &file) {
                let name = file.rsplit('/').next().unwrap_or(&file);
                fix.warning.get_or_insert(format!(
                    "Git ignores {file}, so nobody else gets it. Add `!{name}` to .gitignore."
                ));
            }
            if let Some(warning) = self.doubt(&names) {
                fix.is_safe = false;
                fix.warning.get_or_insert(warning);
            }
            fix.names = names.into_iter().collect();
            fixes.push(fix);
        }
        Ok(())
    }

    /// Why a person has to look before `names` go into a template. `None` for a few names that an
    /// app reads in its own code or does not start without.
    fn doubt(&self, names: &BTreeSet<String>) -> Option<String> {
        if names.len() > FEW {
            let text = "The code reads all of them, but maybe nobody has to set them. To add only \
                        some, name them, as in `envsift fix 'STRIPE_*'`.";
            return Some(text.to_owned());
        }
        let needs = self.project.inventory.needs(names);
        let is_certain = |name: &&String| {
            let fact = self.facts.names().get(name.as_str());
            fact.is_some_and(|fact| fact.readers.iter().any(|it| it.direct))
                || needs.get(*name).is_some_and(|need| need.required)
        };
        let shared: Vec<&str> = names
            .iter()
            .filter(|name| !is_certain(name))
            .map(String::as_str)
            .collect();
        let is_one = shared.len() == 1;
        (!shared.is_empty()).then(|| {
            format!(
                "Only a shared package reads {}, and an app may never run that code. Is {} \
                 needed here?",
                shared.join(", "),
                if is_one { "it" } else { "one of them" }
            )
        })
    }

    /// The template to make for a name: in the app whose code reads it, else at the root.
    fn new_template(&self, name: &str) -> String {
        let fact = self.facts.names().get(name);
        let readers = fact.map_or(&[][..], |fact| fact.readers.as_slice());
        let direct: Vec<&Reader<'_>> = readers.iter().filter(|it| it.direct).collect();
        let app = match (self.project.app(), direct.as_slice()) {
            (Some(app), _) => Some(app),
            (None, [only]) => Some(only.app),
            _ => None,
        };
        match app {
            Some(app) if !app.dir.is_empty() => format!("{}/{EXAMPLE_FILE}", app.dir),
            _ => EXAMPLE_FILE.to_owned(),
        }
    }

    fn ignored<'f>(
        &self,
        findings: impl Iterator<Item = &'f Finding>,
        fixes: &mut Vec<Fix>,
    ) -> Result<(), CliError> {
        let findings = findings.filter(|finding| self.is_about_names(finding));
        let paths = findings.filter_map(|it| it.file.clone());
        let paths: Vec<String> = paths.filter(|it| self.shared_file(it).is_none()).collect();
        let title = match paths.as_slice() {
            [] => return Ok(()),
            [file] => format!("Keep {file} out of git"),
            paths => format!("Keep {} env files out of git", paths.len()),
        };
        let fix = Fix::new(FixKind::Gitignore, title, GITIGNORE);
        fixes.extend(fix.with(self.root(), Edit::Ignore(paths))?);
        Ok(())
    }

    /// Files such as `.env.development` with a key in them. A team can want them in git, so a
    /// person decides about each of them.
    fn shared<'f>(
        &self,
        findings: impl Iterator<Item = &'f Finding>,
        fixes: &mut Vec<Fix>,
    ) -> Result<(), CliError> {
        for finding in findings.filter(|finding| self.is_about_names(finding)) {
            let path = finding.file.as_deref().unwrap_or_default();
            let Some(file) = self.shared_file(path) else {
                continue;
            };
            let title = format!("Keep {path} out of git");
            let fix = Fix::new(FixKind::Gitignore, title, GITIGNORE);
            let edit = Edit::Ignore(vec![path.to_owned()]);
            let Some(mut fix) = fix.with(self.root(), edit)? else {
                continue;
            };
            fix.is_safe = false;
            fix.names.clone_from(&finding.variables);
            fix.warning.get_or_insert(format!(
                "Does your team share this file? Then say no and move {} to {}.",
                finding.variables.join(", "),
                place_for_secrets(file)
            ));
            fixes.push(fix);
        }
        Ok(())
    }

    /// The env file at `path`, when it is one that projects share.
    fn shared_file(&self, path: &str) -> Option<&EnvFile> {
        let file = self.project.inventory.workspace.env_file(path);
        file.filter(|file| is_shared_by_design(file))
    }

    /// Whether a finding about a file has one of the names that were asked for.
    fn is_about_names(&self, finding: &Finding) -> bool {
        let mut names = finding.variables.iter();
        self.filter.names.is_empty() || names.any(|name| self.filter.has_name(name))
    }

    fn turbo<'f>(
        &self,
        findings: impl Iterator<Item = &'f Finding>,
        fixes: &mut Vec<Fix>,
    ) -> Result<(), CliError> {
        let inventory = &self.project.inventory;
        let mut found: BTreeMap<(String, lists::Place), Vec<String>> = BTreeMap::new();
        for name in findings.filter_map(|finding| finding.variable.as_ref()) {
            let fact = self.facts.names().get(name.as_str());
            let Some(fact) = fact.filter(|_| self.filter.has_name(name)) else {
                continue;
            };
            let apps = inventory.not_in_turbo(name, &fact.readers);
            if let Some(list) = list_for(self.root(), &apps)? {
                found.entry(list).or_default().push(name.clone());
            }
        }
        for ((file, place), names) in found {
            let count = plural(names.len(), "name");
            let title = format!("Add {count} to `{}` in {file}", place.join("."));
            let edit = Edit::List(place, names.clone());
            let fix = Fix::new(FixKind::Turbo, title, &file);
            if let Some(mut fix) = fix.with(self.root(), edit)? {
                fix.names = names;
                fixes.push(fix);
            }
        }
        Ok(())
    }

    fn untracked<'f>(
        &self,
        findings: impl Iterator<Item = &'f Finding>,
        fixes: &mut Vec<Fix>,
    ) -> Result<(), CliError> {
        for finding in findings.filter(|finding| self.is_about_names(finding)) {
            let Some(file) = &finding.file else {
                continue;
            };
            let title = format!("Take {file} out of git and keep it here");
            let mut fix = Fix::new(FixKind::Git, title, file);
            if git_ignores(self.root(), file) != Some(true) {
                let edit = Edit::Ignore(vec![file.clone()]);
                fix = fix.clone().with(self.root(), edit)?.unwrap_or(fix);
            }
            fix.names.clone_from(&finding.variables);
            let quoted = quote_name(file);
            let option = quoted.as_ref().map(|file| format!(" --file {file}"));
            fix.command = quoted.map(|file| format!("git rm --cached -- {file}"));
            fix.warning.get_or_insert(format!(
                "Other people lose their copy when they pull this. The secrets stay in the \
                 history, so replace them: `envsift panic{}` helps.",
                option.unwrap_or_default()
            ));
            fixes.push(fix);
        }
        Ok(())
    }

    fn renamed(&self, fixes: &mut Vec<Fix>) -> Result<(), CliError> {
        let misspelled = self.facts.misspelled();
        for found in misspelled.filter(|it| self.filter.has_name(it.name)) {
            let (name, meant) = (found.name, found.meant);
            let file = found.place.file.as_str();
            let title = format!("Rename {name} to {meant} in {file}");
            let edit = Edit::Rename(name.to_owned(), meant.to_owned());
            let fix = Fix::new(FixKind::Rename, title, file);
            if let Some(mut fix) = fix.with(self.root(), edit)? {
                let env_file = self.project.inventory.workspace.env_file(file);
                fix.is_private = !env_file.is_some_and(EnvFile::is_example);
                fix.names = vec![name.to_owned(), meant.to_owned()];
                if fix.is_private {
                    fix.warning = Some("The value stays as it is.".to_owned());
                }
                fixes.push(fix);
            }
        }
        Ok(())
    }

    fn removed<'f>(
        &self,
        findings: impl Iterator<Item = &'f Finding>,
        fixes: &mut Vec<Fix>,
    ) -> Result<(), CliError> {
        let mut by_file: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for finding in findings {
            let (Some(file), Some(name)) = (&finding.file, &finding.variable) else {
                continue;
            };
            if self.filter.has_name(name) {
                by_file.entry(file).or_default().push(name.clone());
            }
        }
        for (file, names) in by_file {
            let count = plural(names.len(), "name");
            let title = format!("Remove {count} from {file}");
            let edit = Edit::Remove(names.clone());
            let fix = Fix::new(FixKind::Stale, title, file);
            if let Some(mut fix) = fix.with(self.root(), edit)? {
                fix.names = names;
                let text = "No code here reads them. Keep a name that something else needs.";
                fix.warning = Some(text.to_owned());
                fixes.push(fix);
            }
        }
        Ok(())
    }
}

/// The list in a `turbo.json` that gives a name to `apps`: their own when there is only one app
/// and it has one, else the longest list at the root that reaches all of them.
fn list_for(root: &Path, apps: &[&App]) -> Result<Option<(String, lists::Place)>, CliError> {
    let mut has_own_list = false;
    for app in apps {
        let Some((file, text)) = turbo_config(root, &app.dir)? else {
            continue;
        };
        if !is_of_a_package(&text) {
            continue;
        }
        let mut places = lists::BUILD.iter();
        let own = places.find(|place| lists::length(&text, place).is_some());
        if let (Some(place), [_]) = (own, apps) {
            return Ok(Some((file, *place)));
        }
        has_own_list |= own.is_some();
    }
    let Some(app) = apps.first() else {
        return Ok(None);
    };
    let mut folder = app.dir.as_str();
    let (file, text) = loop {
        match turbo_config(root, folder)? {
            Some((file, text)) if !is_of_a_package(&text) => break (file, text),
            _ if folder.is_empty() => return Ok(None),
            _ => folder = folder.rsplit_once('/').map_or("", |(above, _)| above),
        }
    };
    // The list of a package takes the place of the one for the same task at the root.
    let build: &[lists::Place] = if has_own_list { &[] } else { lists::BUILD };
    let places = lists::GLOBAL.iter().chain(build);
    let lengths = places.filter_map(|place| Some((lists::length(&text, place)?, *place)));
    let longest = lengths.max_by_key(|(length, _)| *length);
    Ok(longest.map(|(_, place)| (file, place)))
}

/// The config in a folder, as its path and its text.
fn turbo_config(root: &Path, folder: &str) -> Result<Option<(String, String)>, CliError> {
    for name in ["turbo.json", "turbo.jsonc"] {
        let file = if folder.is_empty() {
            name.to_owned()
        } else {
            format!("{folder}/{name}")
        };
        if let Some(text) = read_optional(&root.join(&file))? {
            return Ok(Some((file, text)));
        }
    }
    Ok(None)
}

/// Whether a config belongs to a package and not to the root.
fn is_of_a_package(text: &str) -> bool {
    lists::length(text, &["extends"]).is_some()
}
