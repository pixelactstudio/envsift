//! What a repository, or one app of it, has to fix.

use std::collections::{BTreeMap, BTreeSet};

use super::score::Totals;
use super::values::{
    Secrets, is_secret_like, is_shared_by_design, place_for_secrets, value_findings,
};
use super::{DEPLOYED_ENVIRONMENTS, Finding, FindingKind, plural, sort};
use crate::automatic;
use crate::envfiles::{EnvFile, in_git_repo};
use crate::inventory::{Inventory, Misspelled, Reader, Status, Unread, label};
use crate::parser;
use crate::quote::quote_name;
use crate::rules::{Severity, rules};
use crate::scanner::Scope;
use crate::workspace::App;

/// One name and what [`Facts`] knows about it.
#[derive(Debug, Clone)]
pub struct Fact<'a> {
    /// The apps that run code which reads it.
    pub readers: Vec<Reader<'a>>,
    /// Whether it has a value.
    pub status: Status,
    /// Whether the shell has it.
    pub in_shell: bool,
}

/// What findings are about: a repository or one app of it, with everything that takes a walk
/// through the files to find out.
#[derive(Debug)]
pub struct Facts<'a> {
    pub(crate) inventory: &'a Inventory,
    app: Option<&'a App>,
    names: BTreeMap<&'a str, Fact<'a>>,
    unread: Unread<'a>,
    misspelled: Vec<Misspelled<'a>>,
    in_git_repo: bool,
}

impl<'a> Facts<'a> {
    /// Looks at `app`, or at everything without one. `in_shell` says whether the shell has a
    /// variable.
    pub fn new(
        inventory: &'a Inventory,
        app: Option<&'a App>,
        in_shell: &dyn Fn(&str) -> bool,
    ) -> Self {
        let unread = inventory.unread();
        let names = inventory.variables(app).into_iter().map(|name| {
            let readers = inventory.readers_in(app, name);
            let in_shell = in_shell(name);
            let status = if unread.contains_key(name) {
                Status::Unused
            } else {
                inventory.status(name, &readers, in_shell)
            };
            let fact = Fact {
                readers,
                status,
                in_shell,
            };
            (name, fact)
        });
        Self {
            names: names.collect(),
            in_git_repo: in_git_repo(&inventory.workspace.root),
            misspelled: inventory.misspelled(&unread),
            inventory,
            app,
            unread,
        }
    }

    /// Knows only the env files and does not go through the code, so it is there at once. Its
    /// findings are about files and values.
    pub fn of_env_files(inventory: &'a Inventory) -> Self {
        Self {
            in_git_repo: in_git_repo(&inventory.workspace.root),
            inventory,
            app: None,
            names: BTreeMap::new(),
            unread: Unread::new(),
            misspelled: Vec::new(),
        }
    }

    /// The names it is about, sorted.
    pub fn names(&self) -> &BTreeMap<&'a str, Fact<'a>> {
        &self.names
    }

    /// Names in the env files it is about that are probably misspelled.
    pub fn misspelled(&self) -> impl Iterator<Item = &Misspelled<'a>> {
        let misspelled = self.misspelled.iter();
        misspelled.filter(|found| self.is_here(&found.place.file))
    }

    /// The env files it is about, sorted by path.
    pub fn env_files(&self) -> impl Iterator<Item = &'a EnvFile> {
        let files = self.inventory.workspace.env_files.iter();
        files.filter(|file| self.is_here(&file.path))
    }

    /// The apps it is about, sorted by folder: those that read variables or load env files.
    pub fn apps(&self) -> Vec<&'a App> {
        let apps = self.inventory.workspace.apps.iter();
        let reads = |app: &App| {
            let mut readers = self.names.values().flat_map(|fact| &fact.readers);
            readers.any(|reader| reader.app.dir == app.dir)
        };
        apps.filter(|app| match self.app {
            Some(only) => only.dir == app.dir,
            None => reads(app) || !app.env_files.is_empty(),
        })
        .collect()
    }

    /// Whether `app` reads variables but has no env file yet, as in a fresh clone.
    pub fn is_not_set_up(&self, app: &App) -> bool {
        // Some frameworks load no env file at all. Then the shell has to have the values.
        let loads_files = app.framework.is_none_or(|it| !it.load_order.is_empty());
        if !app.is_app || !app.env_files.is_empty() || !loads_files {
            return false;
        }
        let mut wanted = self.names.iter().filter(|(name, fact)| {
            let mut readers = fact.readers.iter();
            let reader = readers.find(|reader| reader.app.dir == app.dir);
            automatic::set_by(name).is_none()
                && !self.inventory.is_optional(name)
                && reader.is_some_and(|reader| self.inventory.is_read(name, &[*reader]))
        });
        let first = wanted.next();
        first.is_some_and(|(_, fact)| !fact.in_shell) && wanted.all(|(_, fact)| !fact.in_shell)
    }

    /// How many names the code reads and the templates list, for one app or for everything.
    pub fn totals(&self, app: Option<&App>) -> Totals {
        let is_about = |fact: &Fact<'_>| {
            let mut readers = fact.readers.iter();
            app.is_none_or(|app| readers.any(|reader| reader.app.dir == app.dir))
        };
        let read = self.names.iter().filter(|(name, fact)| {
            is_about(fact) && self.inventory.belongs_in_template(name, &fact.readers)
        });
        let templates = self.env_files().filter(|file| {
            let is_about = app.is_none_or(|app| self.inventory.concerns(app, &file.path));
            is_about && file.is_example()
        });
        let listed: BTreeSet<&str> = templates.flat_map(|file| file.document.keys()).collect();
        Totals {
            read: read.count(),
            listed: listed.len(),
        }
    }

    /// Every finding, most severe first. `now` is in Unix seconds.
    pub fn findings(&self, now: i64) -> Vec<Finding> {
        let mut findings = Vec::new();
        // A link has the problems of the file behind it; one report is enough.
        for file in self.env_files().filter(|file| !file.is_link()) {
            self.file_findings(file, &mut findings);
            if !file.is_example() {
                for entry in file.document.unique_entries() {
                    value_findings(file, entry, now, &mut findings);
                }
            }
        }
        self.same_secret_findings(&mut findings);
        self.misspelled_findings(&mut findings);
        self.template_findings(&mut findings);
        self.unused_findings(&mut findings);
        self.missing_value_findings(&mut findings);
        self.turbo_findings(&mut findings);
        for finding in &mut findings {
            if finding.apps.is_empty() {
                finding.apps = self.apps_with(finding.file.as_deref());
            }
        }
        sort(&mut findings);
        findings
    }

    /// Whether it is about code in `package`.
    pub fn runs(&self, package: &App) -> bool {
        let app = self.app;
        app.is_none_or(|app| self.inventory.runs(app, package))
    }

    fn is_here(&self, path: &str) -> bool {
        let app = self.app;
        app.is_none_or(|app| self.inventory.concerns(app, path))
    }

    /// Whether findings have to say which app they are about.
    fn has_many(&self) -> bool {
        self.app.is_none() && self.inventory.workspace.apps.len() > 1
    }

    /// Folders of the apps an env file is about.
    fn apps_with(&self, path: Option<&str>) -> Vec<String> {
        let Some(path) = path.filter(|_| self.has_many()) else {
            return Vec::new();
        };
        let apps = self.inventory.workspace.apps.iter();
        let mut apps: Vec<&App> = apps
            .filter(|app| self.inventory.concerns(app, path))
            .collect();
        if apps.iter().any(|app| app.is_app) {
            apps.retain(|app| app.is_app);
        }
        labels(apps)
    }

    fn file_findings(&self, file: &EnvFile, findings: &mut Vec<Finding>) {
        let path = file.path.as_str();
        // Files for tests are broken on purpose.
        let is_for_tests = Scope::of(path) == Scope::Test;
        let severity = |usual| if is_for_tests { Severity::Info } else { usual };
        for issue in &file.document.issues {
            if issue.severity != parser::Severity::Error {
                continue;
            }
            let new = |title: String, fix: &str| {
                let (kind, detail) = (FindingKind::InvalidLine, issue.message.clone());
                let finding = Finding::new(kind, severity(Severity::Medium), title, detail);
                finding.file(path).line(issue.line).fix(fix)
            };
            let mut keys = file.document.key_texts.iter();
            let key = keys.find(|text| text.line == issue.line);
            findings.push(match key.and_then(|text| text.key.as_deref()) {
                Some(name) => new(
                    format!("{name} in {path} is a key without quotes"),
                    "Put a double quote before -----BEGIN and one behind the END line.",
                )
                .variable(name),
                None => new(
                    format!("Line {} of {path} cannot be parsed", issue.line),
                    "Use KEY=value, quote values that contain spaces or #, and close quotes.",
                ),
            });
        }
        for key in &file.document.duplicate_keys {
            let entries = &file.document.entries;
            let count = entries.iter().filter(|entry| entry.key == *key).count();
            let line = file.document.get(key).map_or(1, |entry| entry.line);
            let title = format!("{key} is set {count} times in {path}");
            let detail = format!("The one on line {line} wins; the others are ignored.");
            let (kind, severity) = (FindingKind::DuplicateKey, severity(Severity::Low));
            let finding = Finding::new(kind, severity, title, detail);
            let fix = "Keep one assignment.";
            findings.push(finding.variable(key).file(path).line(line).fix(fix));
        }
        findings.extend(self.git_finding(file));
    }

    /// An env file that is in git or can get there, and a template with a key in it.
    fn git_finding(&self, file: &EnvFile) -> Option<Finding> {
        let path = file.path.as_str();
        let kind = FindingKind::CommittedEnvFile;
        let secrets = Secrets::of(file);
        let is_shared = is_shared_by_design(file);
        if file.is_example() && (secrets.names.is_empty() || !file.tracked) {
            return None;
        }
        if file.tracked && secrets.names.is_empty() {
            let title = format!("{path} is in git");
            let detail = "Nothing in it looks like a secret. Everyone with access to the \
                          repository can read it, so keep it that way.";
            let finding = Finding::new(kind, Severity::Info, title, detail.into());
            return Some(finding.file(path));
        }
        if file.tracked {
            let severity = if secrets.has_key {
                Severity::Critical
            } else {
                Severity::High
            };
            let count = plural(secrets.names.len(), "secret");
            let title = format!("{path} is in git with {count}");
            let detail = "Everyone with access to the repository, and to its history, can read \
                          them.";
            let mut finding = Finding::new(kind, severity, title, detail.into()).file(path);
            finding.variables = secrets.names.iter().map(|&it| it.to_owned()).collect();
            // The app needs a file like this from git, so it has to stay.
            return Some(if is_shared {
                let place = place_for_secrets(file);
                let fix = format!("Move the secrets to {place}, then replace them.");
                let mut finding = finding.fix(fix);
                finding.command = quote_name(path).map(|it| format!("envsift panic --file {it}"));
                finding
            } else {
                let fix = "Take the file out of git, then replace every secret in it.";
                finding.fix(fix).command("envsift fix --only git")
            });
        }
        let is_harmless = secrets.names.is_empty();
        if !self.in_git_repo || file.gitignored || (is_harmless && is_shared) {
            return None;
        }
        // In a file that people share, only the keys of a provider count.
        let is_test_key = is_shared && !secrets.has_key;
        let severity = if is_harmless || is_test_key {
            Severity::Low
        } else {
            Severity::Medium
        };
        let title = match secrets.names.as_slice() {
            [] => format!("{path} is not ignored by git"),
            [name] => format!("{path} holds {name}, and git does not ignore it"),
            names => {
                let count = plural(names.len(), "secret");
                format!("{path} holds {count}, and git does not ignore it")
            }
        };
        let detail = "One `git add .` away from being committed.";
        let mut finding = Finding::new(kind, severity, title, detail.into()).file(path);
        finding.variables = secrets.names.iter().map(|&it| it.to_owned()).collect();
        let finding = if is_shared {
            let place = place_for_secrets(file);
            finding.fix(format!(
                "Move the secrets to {place}, or add the file to .gitignore if nobody shares it."
            ))
        } else {
            finding.fix("Add it to .gitignore.")
        };
        Some(finding.command("envsift fix --only gitignore"))
    }

    /// Development and production sharing a secret value.
    fn same_secret_findings(&self, findings: &mut Vec<Finding>) {
        let rules = rules();
        // name -> value -> (environments, files). Values stay in memory only.
        let mut groups: BTreeMap<&str, ValueGroups<'_>> = BTreeMap::new();
        let files = self.env_files();
        for file in files.filter(|file| !file.is_example() && !file.is_link()) {
            let is_deployed = DEPLOYED_ENVIRONMENTS.contains(&file.environment.as_str());
            for entry in file.document.unique_entries() {
                let (name, value) = (entry.key.as_str(), entry.value.as_str());
                if !is_secret_like(name, value) || rules.is_weak_value(value) {
                    continue;
                }
                let group = groups.entry(name).or_default().entry(value).or_default();
                group.0.insert(is_deployed);
                group.1.push(file.path.as_str());
            }
        }
        for (name, values) in groups {
            for (environments, files) in values.into_values() {
                if environments.len() < 2 {
                    continue;
                }
                let title = format!("{name} has the same value in {}", files.join(" and "));
                let detail = "A leaked development value would also unlock production.";
                let severity = Severity::High;
                let kind = FindingKind::SameSecretAcrossEnvs;
                let finding = Finding::new(kind, severity, title, detail.into());
                let fix = "Generate a separate value for each environment.";
                let last = files.last().copied().unwrap_or_default();
                findings.push(finding.variable(name).file(last).fix(fix));
            }
        }
    }

    fn misspelled_findings(&self, findings: &mut Vec<Finding>) {
        for Misspelled { name, meant, place } in self.misspelled() {
            let title = format!("{name} in {} looks misspelled", place.file);
            let detail = format!("Nothing reads it, and {meant} is missing.");
            let kind = FindingKind::Misspelled;
            let finding = Finding::new(kind, Severity::Medium, title, detail);
            let finding = finding.variable(name).file(&place.file).line(place.line);
            let finding = finding.fix(format!("Rename it to {meant}."));
            let mut finding = finding.command("envsift fix --only rename");
            // It is about both names.
            finding.variable = None;
            finding.variables = vec![(*name).to_owned(), (*meant).to_owned()];
            findings.push(finding);
        }
    }

    /// Names that people have to set but that no template lists, also not misspelled.
    fn template_findings(&self, findings: &mut Vec<Finding>) {
        let is_template = |path: &str| {
            let file = self.inventory.workspace.env_file(path);
            file.is_some_and(EnvFile::is_example)
        };
        let listed = self.misspelled.iter();
        let listed = listed.filter(|found| is_template(&found.place.file));
        let listed: BTreeSet<&str> = listed.map(|found| found.meant).collect();
        let kind = FindingKind::MissingInExample;
        let command = "envsift fix --only example";
        let mut homeless = Vec::new();
        for (&name, fact) in &self.names {
            let is_missing = self.inventory.is_undocumented(name, &fact.readers);
            if !is_missing || listed.contains(name) {
                continue;
            }
            let template = match self.app {
                Some(app) => app.example.as_deref(),
                None => self.inventory.template_for(name),
            };
            let Some(path) = template else {
                homeless.push(name.to_owned());
                continue;
            };
            let title = format!("{name} is missing from {path}");
            let detail = "New contributors do not know that they need it.";
            let finding = Finding::new(kind, Severity::Low, title, detail.into());
            let mut finding = finding.variable(name).file(path).command(command);
            finding.fix = Some(format!("Add `{name}=` to {path}."));
            finding.apps = self.labels_of(&fact.readers);
            findings.push(finding);
        }
        if homeless.is_empty() {
            return;
        }
        let title = format!("{} in no example file", plural(homeless.len(), "name"));
        let detail = "New contributors do not know what to set.";
        let finding = Finding::new(kind, Severity::Low, title, detail.into());
        let mut finding = finding.command(command);
        let fix = "Create .env.example with every name and no real value.";
        finding.fix = Some(fix.to_owned());
        let readers = homeless.iter().filter_map(|it| self.names.get(it.as_str()));
        let readers = readers.flat_map(|fact| fact.readers.iter().copied());
        finding.apps = self.labels_of(&readers.collect::<Vec<_>>());
        finding.variables = homeless;
        findings.push(finding);
    }

    /// Names that nothing reads. In a template they send people looking for a value.
    fn unused_findings(&self, findings: &mut Vec<Finding>) {
        if self.inventory.usages.is_empty() {
            return;
        }
        let kind = FindingKind::Unused;
        for (name, places) in &self.unread {
            if self.misspelled.iter().any(|found| found.name == *name) {
                continue;
            }
            let mut is_reported = false;
            for place in places.iter().filter(|place| self.is_here(&place.file)) {
                let path = place.file.as_str();
                let file = self.inventory.workspace.env_file(path);
                let is_template = file.is_some_and(EnvFile::is_example);
                let (severity, fix) = if is_template {
                    (Severity::Low, "Remove the name.")
                } else {
                    let fix = "Remove it if nothing outside this project needs it.";
                    (Severity::Info, fix)
                };
                // One of the files with values is enough to find it.
                if !is_template && std::mem::replace(&mut is_reported, true) {
                    continue;
                }
                let place = |finding: Finding| finding.variable(name).file(path).line(place.line);
                if let Some(package) = self.inventory.may_be_read_by(name) {
                    let title = format!("{name} in {path} is not read by code here");
                    let detail = format!("The package `{package}` may read it by itself.");
                    findings.push(place(Finding::new(kind, Severity::Info, title, detail)));
                    continue;
                }
                let title = format!("{name} in {path} is never read");
                let detail = "No code or config in the project mentions it.";
                let finding = Finding::new(kind, severity, title, detail.into());
                let finding = place(finding).fix(fix);
                findings.push(if is_template {
                    finding.command("envsift fix --only stale")
                } else {
                    finding
                });
            }
        }
    }

    /// Names without which the code stops, in apps that have env files.
    fn missing_value_findings(&self, findings: &mut Vec<Finding>) {
        let open = self.names.iter().filter(|(_, fact)| {
            let is_open = fact.status.lacks_a_value();
            is_open && !fact.in_shell
        });
        let open: BTreeSet<String> = open.map(|(name, _)| (*name).to_owned()).collect();
        if open.is_empty() {
            return;
        }
        for (name, need) in self.inventory.needs(&open) {
            let Some(fact) = self.names.get(name.as_str()) else {
                continue;
            };
            let lacking = self.inventory.missing_in(&name, &fact.readers, Some(&need));
            let lacking: Vec<&App> = lacking
                .into_iter()
                .filter(|app| !self.is_not_set_up(app))
                .collect();
            if lacking.is_empty() {
                continue;
            }
            let title = format!("{name} has no value");
            let detail = "The code stops without it.";
            let kind = FindingKind::NeededNotSet;
            let finding = Finding::new(kind, Severity::Medium, title, detail.into());
            let mut finding = finding.variable(&name).file(&need.file).line(need.line);
            finding.fix = Some("Set it in the env file of the app.".to_owned());
            finding.command = match (lacking.as_slice(), self.has_many()) {
                ([app], true) => {
                    quote_name(label(app)).map(|app| format!("envsift setup --app {app}"))
                }
                _ => Some("envsift setup".to_owned()),
            };
            if self.has_many() {
                finding.apps = labels(lacking);
            }
            findings.push(finding);
        }
    }

    fn turbo_findings(&self, findings: &mut Vec<Finding>) {
        for (name, fact) in &self.names {
            let is_wanted =
                automatic::set_by(name).is_none() && self.inventory.is_read(name, &fact.readers);
            if !is_wanted {
                continue;
            }
            let apps = self.inventory.not_in_turbo(name, &fact.readers);
            if apps.is_empty() {
                continue;
            }
            let title = format!("{name} is not in turbo.json");
            let detail = "Turborepo can reuse a build with an old value, and in strict mode \
                          tasks do not get it.";
            let kind = FindingKind::MissingInTurbo;
            let finding = Finding::new(kind, Severity::Low, title, detail.into());
            let mut finding = finding.variable(name);
            if self.has_many() {
                finding.apps = labels(apps);
            }
            let finding = finding.fix("Add it to `env` of the task or to `globalEnv`.");
            findings.push(finding.command("envsift fix --only turbo"));
        }
    }

    /// Folders of the apps whose own code reads a name, or of all that run it when none does.
    fn labels_of(&self, readers: &[Reader<'_>]) -> Vec<String> {
        if !self.has_many() {
            return Vec::new();
        }
        let is_direct = readers.iter().any(|reader| reader.direct);
        let readers = readers.iter().filter(|reader| reader.direct == is_direct);
        labels(readers.map(|reader| reader.app))
    }
}

/// Folders of `apps`, sorted and without repeats.
fn labels<'a>(apps: impl IntoIterator<Item = &'a App>) -> Vec<String> {
    let labels = apps.into_iter().map(|app| label(app).to_owned());
    let labels: BTreeSet<String> = labels.collect();
    labels.into_iter().collect()
}

/// Whether two environments of one value are of both kinds, deployed and not, and the files.
type ValueGroups<'a> = BTreeMap<&'a str, (BTreeSet<bool>, Vec<&'a str>)>;

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    const NOW: i64 = 1_700_000_000;

    fn inventory_of(files: &[(&str, &str)]) -> (TempDir, Inventory) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let inventory = Inventory::read(dir.path()).unwrap();
        (dir, inventory)
    }

    fn findings(inventory: &Inventory, app: Option<&str>) -> Vec<Finding> {
        let app = app.map(|app| inventory.workspace.app(app).unwrap());
        Facts::new(inventory, app, &|_| false).findings(NOW)
    }

    fn ids(findings: &[Finding]) -> Vec<&str> {
        findings.iter().map(|finding| finding.id.as_str()).collect()
    }

    fn find<'a>(findings: &'a [Finding], id: &str) -> &'a Finding {
        let mut all = findings.iter();
        let found = all.find(|finding| finding.id == id);
        found.unwrap_or_else(|| panic!("no {id} in {:?}", ids(findings)))
    }

    #[test]
    fn finds_file_problems() {
        let files = [
            (".env", "A=1\nA=2\nnot a line\n"),
            ("src/app.ts", "process.env.A;\n"),
        ];
        let (_dir, inventory) = inventory_of(&files);
        let mut facts = Facts::new(&inventory, None, &|_| false);
        facts.in_git_repo = true;
        let found = facts.findings(NOW);
        let expected = [
            "invalid-line:.env:3",
            "committed-env-file:.env",
            "duplicate-key:.env:A:2",
            "missing-in-example",
        ];
        assert_eq!(ids(&found), expected);
        assert_eq!(found[1].severity, Severity::Low);
        assert_eq!(found[1].title, ".env is not ignored by git");
        assert_eq!(found[3].variables, ["A"]);
        // One app does not have to be named.
        assert!(found.iter().all(|finding| finding.apps.is_empty()));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_reported_once() {
        let (dir, _) = inventory_of(&[
            (".env", "A=1\nA=2\n"),
            ("apps/web/src/app.ts", "process.env.A;\n"),
        ]);
        std::os::unix::fs::symlink("../../.env", dir.path().join("apps/web/.env")).unwrap();
        let inventory = Inventory::read(dir.path()).unwrap();
        assert_eq!(inventory.workspace.env_files.len(), 2);
        let found = findings(&inventory, None);
        let duplicates = ids(&found).into_iter();
        let duplicates = duplicates.filter(|id| id.starts_with("duplicate"));
        let duplicates: Vec<&str> = duplicates.collect();
        assert_eq!(duplicates, ["duplicate-key:.env:A:2"]);
    }

    #[test]
    fn a_file_in_git_is_as_bad_as_what_it_holds() {
        let password = format!("SESSION_SECRET={}\n", "ab".repeat(16));
        let address = format!("postgres://app:{}@db.acme.dev/app", "ab12".repeat(4));
        let key = format!("{password}DATABASE_URL={address}\n");
        let files = [
            (".env", password.as_str()),
            (".env.development", password.as_str()),
            (".env.production", key.as_str()),
            (".env.staging", "PORT=1\n"),
        ];
        let (_dir, mut inventory) = inventory_of(&files);
        for file in &mut inventory.workspace.env_files {
            file.tracked = true;
        }
        let found = findings(&inventory, None);
        let committed = |path: &str| find(&found, &format!("committed-env-file:{path}"));
        let production = committed(".env.production");
        assert_eq!(production.severity, Severity::Critical);
        assert_eq!(production.variables, ["SESSION_SECRET", "DATABASE_URL"]);
        let command = Some("envsift fix --only git");
        assert_eq!(production.command.as_deref(), command);
        assert_eq!(committed(".env").severity, Severity::High);
        // Projects share these files on purpose.
        for path in [".env.development", ".env.staging"] {
            assert_eq!(committed(path).severity, Severity::Info, "{path}");
            assert_eq!(committed(path).command, None);
        }
    }

    #[test]
    fn a_key_in_a_shared_file_is_reported() {
        let key = |mode: &str| format!("STRIPE_KEY=sk_{mode}_{}\nPORT=1\n", "ab12".repeat(6));
        let (live, test) = (key("live"), key("test"));
        let (_dir, mut inventory) = inventory_of(&[
            (".env.ci", "PORT=1\n"),
            (".env.development", test.as_str()),
            (".env.test", live.as_str()),
        ]);
        let of_files = |inventory: &Inventory| -> Vec<Finding> {
            let mut facts = Facts::of_env_files(inventory);
            facts.in_git_repo = true;
            let mut found = facts.findings(NOW);
            found.retain(|it| it.kind == FindingKind::CommittedEnvFile);
            found
        };
        let found = of_files(&inventory);
        let expected = [
            "committed-env-file:.env.test",
            "committed-env-file:.env.development",
        ];
        assert_eq!(ids(&found), expected);
        assert_eq!(found[0].severity, Severity::Medium);
        assert_eq!(found[1].severity, Severity::Low);
        assert_eq!(found[1].variables, ["STRIPE_KEY"]);
        let title = ".env.development holds STRIPE_KEY, and git does not ignore it";
        assert_eq!(found[1].title, title);
        let fix = found[1].fix.as_deref().unwrap();
        assert!(fix.contains(".env.development.local"), "{fix}");

        for file in &mut inventory.workspace.env_files {
            file.tracked = true;
        }
        let found = of_files(&inventory);
        assert_eq!(found[0].severity, Severity::Critical);
        assert_eq!(found[1].severity, Severity::High);
        // The project needs the file from git, so it stays there.
        let command = "envsift panic --file .env.development";
        assert_eq!(found[1].command.as_deref(), Some(command));
    }

    #[test]
    fn a_template_in_git_is_fine() {
        let text = format!("SESSION_SECRET={}\n", "ab".repeat(16));
        let (_dir, mut inventory) = inventory_of(&[
            (".env.appStore.example", text.as_str()),
            ("src/app.ts", "process.env.SESSION_SECRET;\n"),
        ]);
        inventory.workspace.env_files[0].tracked = true;
        assert_eq!(ids(&findings(&inventory, None)), [""; 0]);

        // Unless somebody pasted a real key.
        let key = format!("STRIPE_KEY=sk_{}_{}\n", "live", "ab12".repeat(6));
        let files = [(".env.example", key.as_str())];
        let (_dir, mut inventory) = inventory_of(&files);
        inventory.workspace.env_files[0].tracked = true;
        let found = findings(&inventory, None);
        assert_eq!(ids(&found), ["committed-env-file:.env.example"]);
        assert_eq!(found[0].severity, Severity::Critical);
        assert_eq!(found[0].variables, ["STRIPE_KEY"]);
    }

    #[test]
    fn finds_shared_secrets_across_environments() {
        let shared = format!("SIGNING_KEY={}\n", "ab12".repeat(8));
        let (_dir, inventory) = inventory_of(&[
            (".env", shared.as_str()),
            (".env.example", shared.as_str()),
            (".env.local", shared.as_str()),
            (".env.production", shared.as_str()),
        ]);
        let found = findings(&inventory, None);
        let id = "same-secret-across-envs:.env.production:SIGNING_KEY";
        let shared = find(&found, id);
        let title = "SIGNING_KEY has the same value in .env and .env.local and .env.production";
        assert_eq!(shared.title, title);
    }

    #[test]
    fn tests_may_share_values_with_development() {
        let shared = format!("SIGNING_KEY={}\n", "ab12".repeat(8));
        let files = [(".env", shared.as_str()), (".env.test", shared.as_str())];
        let (_dir, inventory) = inventory_of(&files);
        let found = findings(&inventory, None);
        let is_shared = |finding: &Finding| finding.kind == FindingKind::SameSecretAcrossEnvs;
        assert!(!found.iter().any(is_shared));
    }

    #[test]
    fn compares_with_the_example() {
        let (_dir, inventory) = inventory_of(&[
            (".env", "A=1\nB=2\nNODE_ENV=development\n"),
            (".env.example", "A=\nOLD=\n"),
            (
                "src/app.ts",
                "process.env.A;\nprocess.env.C;\nprocess.env.GITHUB_SHA;\n",
            ),
        ]);
        let found = findings(&inventory, None);
        let expected = [
            "missing-in-example:.env.example:C",
            "unused:.env.example:OLD:2",
            "unused:.env:B:2",
        ];
        assert_eq!(ids(&found), expected);
        let severities: Vec<Severity> = found.iter().map(|finding| finding.severity).collect();
        assert_eq!(severities, [Severity::Low, Severity::Low, Severity::Info]);
        let facts = Facts::new(&inventory, None, &|_| false);
        let expected = Totals { read: 2, listed: 2 };
        assert_eq!(facts.totals(None), expected);
    }

    #[test]
    fn a_name_that_a_package_may_read_is_not_to_be_removed() {
        let (_dir, inventory) = inventory_of(&[
            ("package.json", r#"{"dependencies": {"stripe": "20"}}"#),
            (".env.example", "A=\nSTRIPE_OLD_PRICE=\nOLD=\n"),
            ("src/app.ts", "process.env.A;\n"),
        ]);
        let found = findings(&inventory, None);
        let expected = [
            "unused:.env.example:OLD:3",
            "unused:.env.example:STRIPE_OLD_PRICE:2",
        ];
        assert_eq!(ids(&found), expected);
        let maybe = &found[1];
        assert_eq!((maybe.severity, &maybe.command), (Severity::Info, &None));
        assert!(maybe.detail.contains("`stripe` may read it"), "{maybe:?}");
    }

    #[test]
    fn a_template_only_asks_for_what_people_have_to_set() {
        let app = r#"{"name": "web", "scripts": {"start": "node ."}}"#;
        let (_dir, mut inventory) = inventory_of(&[
            (
                "package.json",
                r#"{"name": "acme", "workspaces": ["apps/*", "packages/*"]}"#,
            ),
            (".env.example", "A=\n"),
            ("apps/web/package.json", app),
            ("apps/web/.env", "SHARED=1\n"),
            (
                "apps/web/index.js",
                "process.env.A;\nprocess.env.SHARED;\nprocess.env.NEEDED;\n",
            ),
            ("apps/web/public/vendor.js", "process.env.VENDOR;\n"),
            ("apps/web/scripts/seed.js", "process.env.SEED;\n"),
            ("scripts/ci/gate.mjs", "process.env.IS_FORK;\n"),
            // Nobody here runs it.
            ("packages/bench/package.json", r#"{"name": "bench"}"#),
            ("packages/bench/index.js", "process.env.BENCH;\n"),
        ]);
        let missing = |inventory: &Inventory| -> Vec<String> {
            let found = findings(inventory, None).into_iter();
            let found = found.filter(|it| it.kind == FindingKind::MissingInExample);
            found.filter_map(|it| it.variable).collect()
        };
        assert_eq!(missing(&inventory), ["NEEDED", "SHARED"]);
        // Whoever clones the repository gets the value with it.
        inventory.workspace.env_files[1].tracked = true;
        assert_eq!(inventory.workspace.env_files[1].path, "apps/web/.env");
        assert_eq!(missing(&inventory), ["NEEDED"]);
    }

    #[test]
    fn a_typo_is_one_problem_and_not_three() {
        let (_dir, inventory) = inventory_of(&[
            (".env", "STRIPE_KEY=1\n"),
            (".env.example", "DATABSE_URL=\nSTRIPE_KEY=\n"),
            (
                "src/app.ts",
                "process.env.DATABASE_URL;\nprocess.env.STRIPE_KEY;\n",
            ),
        ]);
        let found = findings(&inventory, None);
        assert_eq!(ids(&found), ["misspelled:.env.example:DATABSE_URL:1"]);
        let fix = Some("Rename it to DATABASE_URL.");
        assert_eq!(found[0].fix.as_deref(), fix);
        assert_eq!(found[0].variables, ["DATABSE_URL", "DATABASE_URL"]);
    }

    const NEEDS_KEY: &str = "z.object({\n  API_KEY: z.string(),\n}).parse(process.env);\n";

    #[test]
    fn env_files_can_be_checked_without_the_code() {
        let files = [(".env", "A=1\nA=2\n"), ("app.js", "process.env.NEW;\n")];
        let (_dir, inventory) = inventory_of(&files);
        let found = Facts::of_env_files(&inventory).findings(NOW);
        assert_eq!(ids(&found), ["duplicate-key:.env:A:2"]);
        assert_eq!(found[0].severity, Severity::Low);
    }

    #[test]
    fn a_broken_file_for_tests_is_no_problem() {
        let text = "A=1\nA=2\nno assignment\n";
        let (_dir, inventory) = inventory_of(&[("tests/fixtures/bad.env", text)]);
        let found = Facts::of_env_files(&inventory).findings(NOW);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|it| it.severity == Severity::Info));
    }

    #[test]
    fn says_that_a_key_needs_quotes() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let text = format!("A=1\nTLS_KEY={begin}\nMIIE\ndGFpbA==\n{end}\nB=2\n");
        let (_dir, inventory) = inventory_of(&[(".env", &text)]);
        let found = findings(&inventory, None);
        let is_broken = |finding: &&Finding| finding.kind == FindingKind::InvalidLine;
        let broken: Vec<&Finding> = found.iter().filter(is_broken).collect();
        assert_eq!(broken.len(), 1);
        assert_eq!(broken[0].id, "invalid-line:.env:TLS_KEY:2");
        assert_eq!(broken[0].title, "TLS_KEY in .env is a key without quotes");
        assert!(broken[0].fix.as_ref().unwrap().contains("quote"));
        assert_eq!(broken[0].command, None);
        let shown = serde_json::to_string(&found).unwrap();
        assert!(!shown.contains("MIIE"), "{shown}");
        assert!(!shown.contains("dGFpbA"), "{shown}");
    }

    #[test]
    fn a_fresh_clone_is_not_a_list_of_problems() {
        let files = [(".env.example", "API_KEY=\n"), ("src/env.ts", NEEDS_KEY)];
        let (dir, inventory) = inventory_of(&files);
        assert_eq!(ids(&findings(&inventory, None)), [""; 0]);
        let root = &inventory.workspace.apps[0];
        assert!(Facts::new(&inventory, None, &|_| false).is_not_set_up(root));
        // The code can do without these, so nothing has to be set up.
        let (_other, optional) = inventory_of(&[("env.ts", "use(process.env.PORT ?? 3000);\n")]);
        let root_of_other = &optional.workspace.apps[0];
        let facts = Facts::new(&optional, None, &|_| false);
        assert!(!facts.is_not_set_up(root_of_other));
        // The shell can have the values, as in a container.
        assert!(!Facts::new(&inventory, None, &|_| true).is_not_set_up(root));

        fs::write(dir.path().join(".env"), "OTHER=1\n").unwrap();
        let inventory = Inventory::read(dir.path()).unwrap();
        let found = findings(&inventory, None);
        let needed = find(&found, "needed-not-set:src/env.ts:API_KEY:2");
        assert_eq!(needed.command.as_deref(), Some("envsift setup"));
        assert_eq!(found.len(), 2, "{:?}", ids(&found));
    }

    #[test]
    fn the_folder_of_an_app_is_quoted_in_a_command() {
        let package = r#"{"name": "x", "scripts": {"start": "node index.js"}}"#;
        let (_dir, inventory) = inventory_of(&[
            (
                "package.json",
                r#"{"name": "acme", "workspaces": ["apps/*"]}"#,
            ),
            ("apps/a b/package.json", package),
            ("apps/a b/.env", "OTHER=1\n"),
            ("apps/a b/env.ts", NEEDS_KEY),
            ("apps/c/package.json", package),
        ]);
        let found = findings(&inventory, None);
        let needed = find(&found, "needed-not-set:apps/a b/env.ts:API_KEY:2");
        let quote = if cfg!(windows) { '"' } else { '\'' };
        let command = format!("envsift setup --app {quote}apps/a b{quote}");
        assert_eq!(needed.command, Some(command));
    }

    #[test]
    fn findings_name_their_apps() {
        let (_dir, inventory) = inventory_of(&[
            (
                "package.json",
                r#"{"name": "acme", "workspaces": ["apps/*", "packages/*"]}"#,
            ),
            (
                "turbo.json",
                r#"{"globalEnv": ["DATABASE_URL", "API_KEY"]}"#,
            ),
            (
                "apps/web/package.json",
                r#"{"name": "web", "scripts": {"start": "next start"},
                    "dependencies": {"next": "15", "db": "*"}}"#,
            ),
            ("apps/web/.env", "WEB_KEY=1\n"),
            ("apps/web/.env.example", "WEB_KEY=\nDATABASE_URL=\n"),
            (
                "apps/web/app/page.ts",
                "process.env.WEB_KEY;\nprocess.env.WEB_URL;\n",
            ),
            (
                "apps/api/package.json",
                r#"{"name": "api", "scripts": {"start": "node src/main.js"},
                    "dependencies": {"db": "*", "dotenv": "16"}}"#,
            ),
            ("apps/api/src/main.js", "import \"dotenv/config\";\n"),
            ("apps/api/.env", "PORT=1\n"),
            ("apps/api/.env.example", "API_KEY=\nDATABASE_URL=\n"),
            ("apps/api/src/env.ts", NEEDS_KEY),
            ("packages/db/package.json", r#"{"name": "db"}"#),
            ("packages/db/index.ts", "process.env.DATABASE_URL;\n"),
        ]);
        let found = findings(&inventory, None);
        let example = find(&found, "missing-in-example:apps/web/.env.example:WEB_URL");
        assert_eq!(example.apps, ["apps/web"]);
        let turbo = find(&found, "missing-in-turbo:WEB_KEY");
        assert_eq!(turbo.apps, ["apps/web"]);
        let needed = find(&found, "needed-not-set:apps/api/src/env.ts:API_KEY:2");
        assert_eq!(needed.apps, ["apps/api"]);
        let command = Some("envsift setup --app apps/api");
        assert_eq!(needed.command.as_deref(), command);

        // With one app to look at, the others do not count, and it does not have to be named.
        let found = findings(&inventory, Some("web"));
        let expected = [
            "missing-in-example:apps/web/.env.example:WEB_URL",
            "missing-in-turbo:WEB_KEY",
            "missing-in-turbo:WEB_URL",
        ];
        assert_eq!(ids(&found), expected);
        assert!(found.iter().all(|finding| finding.apps.is_empty()));
    }
}
