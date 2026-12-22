//! Every variable of a repository, app by app: whose code reads it, which file gives it a value
//! and which template documents it.
//!
//! A [`Workspace`] knows which env files an app loads, and the scanner knows where names are
//! mentioned. [`Inventory`] puts the two together. Code in a shared package runs in every app that
//! depends on the package, so each of those apps counts as a [`Reader`].

mod imports;
mod status;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::{LazyLock, OnceLock};

use aho_corasick::AhoCorasick;
use regex::Regex;
use serde::{Deserialize, Serialize};

use self::imports::Imported;
pub use self::status::{AppSource, CONFIG_LANGUAGES, Misspelled, Status, Unread};
use crate::automatic;
use crate::comments::{Syntax, blank_comments};
use crate::envfiles::{EnvFile, EnvFilesError};
use crate::frameworks::dependencies;
use crate::needs::{self, Need, runs_at_start};
use crate::parser::parse;
use crate::scanner::{
    Language, MAX_FILE_BYTES, ScanError, ScanOptions, ScanResult, Scope, Unreadable, Usage,
    UsageContext, read, read_code,
};
use crate::schema::constant_regex;
use crate::tree::in_parallel;
use crate::turbo::Turbo;
use crate::workspace::{App, Workspace};

/// Folder with the encrypted files of team mode. Their names are plain text.
const TEAM_FOLDER: &str = ".envsift";

/// A place in a file of the repository.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Place {
    /// Path relative to the root of the workspace, with `/` separators.
    pub file: String,
    /// 1-based line.
    pub line: usize,
}

/// One mention of a variable and the package it is in.
#[derive(Debug, Clone, Copy)]
pub struct Mention<'a> {
    /// Where it is.
    pub usage: &'a Usage,
    /// The app or package the file belongs to.
    pub package: &'a App,
    /// What kind of code it is.
    pub scope: Scope,
}

/// An app that runs code which reads a variable.
#[derive(Debug, Clone, Copy)]
pub struct Reader<'a> {
    /// The app. A library when no app uses it.
    pub app: &'a App,
    /// Whether code in the app's own folder reads it. Otherwise only a package the app depends on
    /// does, and the app may never run that code.
    pub direct: bool,
}

/// Errors from [`Inventory::read`].
#[derive(Debug, thiserror::Error)]
pub enum InventoryError {
    /// Env files could not be read.
    #[error(transparent)]
    EnvFiles(#[from] EnvFilesError),
    /// The code could not be read.
    #[error(transparent)]
    Scan(#[from] ScanError),
}

/// A repository with its apps, its env files and every mention of a variable.
#[derive(Debug, Clone)]
pub struct Inventory {
    /// The apps and env files. Holds values.
    pub workspace: Workspace,
    /// Every mention, sorted by file. Paths are relative to the root of the workspace.
    pub usages: Vec<Usage>,
    /// How many files the scanner read.
    pub files_scanned: usize,
    /// Files that can read a variable, also in a way that the scanner does not understand.
    pub files: Vec<String>,
    /// Files and folders with code that could not be read, so names in them are missing.
    pub unreadable: Vec<Unreadable>,
    /// What `turbo.json` lists, when the workspace uses it.
    pub turbo: Option<Turbo>,
    /// Names in the team files of [`TEAM_FOLDER`].
    team: BTreeSet<String>,
    /// Package and scope of each usage. The package is its position in `workspace.apps`.
    owners: Vec<(usize, Scope)>,
    /// Positions in `usages` by name.
    by_name: BTreeMap<String, Vec<usize>>,
    /// For each package the apps that run its code, as positions in `workspace.apps`.
    runs_in: Vec<Vec<usize>>,
    /// The code that apps run besides, because they import it.
    imported: Imported,
    /// For each app the assignment it gets for each name.
    sources: Vec<BTreeMap<String, Place>>,
    /// What the code says about the names it reads, once somebody asked for all of them.
    needs: OnceLock<BTreeMap<String, Need>>,
    /// The answer of [`Inventory::unread`], which has to search the whole code.
    unread: OnceLock<BTreeMap<String, Vec<Place>>>,
    /// The packages from elsewhere that the manifests ask for, with their versions.
    dependencies: OnceLock<Vec<(String, String)>>,
}

impl Inventory {
    /// Reads the repository around `start`, which may be any folder inside it.
    pub fn read(start: &Path) -> Result<Self, InventoryError> {
        let options = ScanOptions::default();
        let (workspace, code) = Workspace::discover_with_code(start, &options)?;
        let scanned = read_code(&workspace.root, code, &options);
        Ok(Self::new(workspace, scanned))
    }

    /// Joins a workspace with a scan of its root.
    pub fn new(workspace: Workspace, scanned: ScanResult) -> Self {
        let imported = imports::follow(&workspace, &scanned.files, &scanned.imports);
        let positions = positions(&workspace.apps);
        let owners = scanned
            .usages
            .iter()
            .map(|usage| (package_of(&positions, &usage.file), usage.scope()))
            .collect();
        let runs_in = runs_in(&workspace.apps, &positions);
        let mut by_name: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (position, usage) in scanned.usages.iter().enumerate() {
            let known = by_name.entry(usage.variable.clone()).or_default();
            known.push(position);
        }
        Self {
            team: team_names(&workspace),
            turbo: Turbo::read(&workspace),
            sources: status::sources(&workspace),
            needs: OnceLock::new(),
            unread: OnceLock::new(),
            dependencies: OnceLock::new(),
            workspace,
            usages: scanned.usages,
            files_scanned: scanned.files_scanned,
            files: scanned.files,
            unreadable: scanned.unreadable,
            owners,
            by_name,
            runs_in,
            imported,
        }
    }

    /// Every name the code mentions, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.by_name.keys().map(String::as_str)
    }

    /// Whether anything in the repository mentions `name`.
    pub fn mentions_name(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// Every mention of `name`, sorted by file.
    pub fn mentions(&self, name: &str) -> impl Iterator<Item = Mention<'_>> {
        let positions = self.by_name.get(name).into_iter().flatten();
        positions.map(move |&position| {
            let (package, scope) = self.owners[position];
            Mention {
                usage: &self.usages[position],
                package: &self.workspace.apps[package],
                scope,
            }
        })
    }

    /// The names that count as variables of `app`, or of the repository: an env file or a template
    /// about it has them, or code of an app mentions them. Every number of variables comes from
    /// here. Names that only tests, scripts or CI use are not among them.
    pub fn variables(&self, app: Option<&App>) -> BTreeSet<&str> {
        let files = self.workspace.env_files.iter();
        let files = files.filter(|file| app.is_none_or(|app| self.concerns(app, &file.path)));
        let mut names: BTreeSet<&str> = files.flat_map(|file| file.document.keys()).collect();
        names.extend(self.names().filter(|name| {
            self.mentions(name).any(|mention| {
                // Without what only code of other apps mentions.
                let is_here = app.is_none_or(|app| self.runs_mention(app, &mention));
                mention.scope == Scope::App && is_here
            })
        }));
        names
    }

    /// The most important kind of code that mentions `name`. `None` when nothing does.
    pub fn scope(&self, name: &str) -> Option<Scope> {
        let positions = self.by_name.get(name)?;
        let scopes = positions.iter().map(|&position| self.owners[position].1);
        scopes.min()
    }

    /// The apps that run code which reads `name`, sorted by folder. Tests, scripts and CI do not
    /// count.
    pub fn readers(&self, name: &str) -> Vec<Reader<'_>> {
        // Position of the app -> whether its own code reads the name.
        let mut found: BTreeMap<usize, bool> = BTreeMap::new();
        // Libraries of which apps run other files.
        let mut idle: BTreeMap<usize, bool> = BTreeMap::new();
        for &position in self.by_name.get(name).into_iter().flatten() {
            let (package, scope) = self.owners[position];
            if scope != Scope::App {
                continue;
            }
            let mut packages = self.imported.packages.iter();
            let is_idle = self.runs_in[package] == [package]
                && packages.any(|(_, imported)| *imported == package);
            let readers = if is_idle { &mut idle } else { &mut found };
            for &app in &self.runs_in[package] {
                *readers.entry(app).or_default() |= app == package;
            }
            let importing = self.imported.files.get(&self.usages[position].file);
            for &app in importing.into_iter().flatten() {
                found.entry(app).or_default();
            }
        }
        if found.is_empty() {
            found = idle;
        }
        let found = found.into_iter();
        found
            .map(|(app, direct)| Reader {
                app: &self.workspace.apps[app],
                direct,
            })
            .collect()
    }

    /// Whether `app` runs code of `package`, which can be only a part of it.
    pub fn runs(&self, app: &App, package: &App) -> bool {
        let apps = &self.workspace.apps;
        let is_it = |&(by, library): &(usize, usize)| {
            apps[by].dir == app.dir && apps[library].dir == package.dir
        };
        uses(app, package) || self.imported.packages.iter().any(is_it)
    }

    /// Whether `app` runs the code with this mention.
    pub fn runs_mention(&self, app: &App, mention: &Mention<'_>) -> bool {
        self.runs_code(app, mention.package, &mention.usage.file)
    }

    /// Whether `app` runs the code in `file`.
    pub fn runs_file(&self, app: &App, file: &str) -> bool {
        let package = self.workspace.app_for_path(file);
        package.is_some_and(|package| self.runs_code(app, package, file))
    }

    fn runs_code(&self, app: &App, package: &App, file: &str) -> bool {
        let imported = self.imported.files.get(file).into_iter().flatten();
        let mut imported = imported.map(|&by| &self.workspace.apps[by]);
        uses(app, package) || imported.any(|by| by.dir == app.dir)
    }

    /// Whether `turbo.json` does not list `name` for an app whose tasks turbo runs.
    pub fn is_missing_in_turbo(&self, app: &App, name: &str) -> bool {
        let Some(turbo) = &self.turbo else {
            return false;
        };
        turbo.runs(&app.dir) && turbo.lists(&app.dir, name).is_none()
    }

    /// The templates that list `name` for `app`: those in its folder, also further down, as in
    /// `docker/envs/middleware.env.example`, and in the folders above.
    pub fn documented_in(&self, app: &App, name: &str) -> Vec<Place> {
        // One for the tests tells nobody what the app needs.
        let is_own = |file: &EnvFile| {
            let owner = self.workspace.app_for_path(&file.path);
            let is_for_tests = Scope::of(&file.path) == Scope::Test;
            !is_for_tests && owner.is_some_and(|owner| owner.dir == app.dir)
        };
        let templates = self.workspace.env_files.iter();
        templates
            .filter(|file| file.is_example())
            .filter_map(|file| Some((file, place_in(file, name)?)))
            .filter(|(file, _)| is_above(file.directory(), &app.dir) || is_own(file))
            .map(|(_, place)| place)
            .collect()
    }

    /// Whether a template or a team file lists `name` for the apps that read it: for every app
    /// whose own code does, or for one of the apps when only shared packages do. For an app
    /// without a template any template is enough, because it cannot list the name itself.
    pub fn is_documented(&self, name: &str, readers: &[Reader<'_>]) -> bool {
        let is_listed = |reader: &Reader<'_>| {
            let has_template = reader.app.example.is_some();
            !self.documented_in(reader.app, name).is_empty()
                || (!has_template && !self.listed_in(name).is_empty())
        };
        let mut direct = readers.iter().filter(|reader| reader.direct).peekable();
        if self.team.contains(name) || readers.is_empty() {
            true
        } else if direct.peek().is_some() {
            direct.all(is_listed)
        } else {
            readers.iter().any(is_listed)
        }
    }

    /// The template where `name` belongs: the one of the app whose own code reads it. When
    /// several apps do, the first one that does not list it yet, closest to the root. `None` when
    /// there is no template.
    pub fn template_for(&self, name: &str) -> Option<&str> {
        let readers = self.readers(name);
        let is_direct = readers.iter().any(|reader| reader.direct);
        readers
            .iter()
            .filter(|reader| reader.direct == is_direct)
            .filter_map(|reader| {
                let path = reader.app.example.as_deref()?;
                let is_listed = !self.documented_in(reader.app, name).is_empty();
                Some((is_listed, path.matches('/').count(), path))
            })
            .min()
            .map(|(_, _, path)| path)
    }

    /// Env files with values that set `name`, sorted by path. Links are left out, because the
    /// file behind them is in the list too.
    pub fn set_in(&self, name: &str) -> Vec<Place> {
        let files = self.workspace.env_files.iter();
        files
            .filter(|file| !file.is_example() && !file.is_link())
            .filter_map(|file| place_in(file, name))
            .collect()
    }

    /// Whether there is a template but no env file with values yet.
    pub fn is_fresh_clone(&self) -> bool {
        let files = &self.workspace.env_files;
        !files.is_empty() && files.iter().all(EnvFile::is_example)
    }

    /// Templates that list `name`, sorted by path and without links.
    pub fn listed_in(&self, name: &str) -> Vec<Place> {
        let files = self.workspace.env_files.iter();
        files
            .filter(|file| file.is_example() && !file.is_link())
            .filter_map(|file| place_in(file, name))
            .collect()
    }

    /// Names that an env file or a template has but that nothing in the repository seems to read,
    /// with every place that lists them. Names that a system or a library reads by itself are not
    /// among them, and neither is a name that appears anywhere in the code, for example in a
    /// schema that the scanner does not understand. Files that only containers get are left out.
    /// About some of them only [`Inventory::may_be_read_by`] knows more.
    pub fn unread(&self) -> Unread<'_> {
        let unread = self.unread.get_or_init(|| {
            let found = self.find_unread().into_iter();
            found
                .map(|(name, places)| (name.to_owned(), places))
                .collect()
        });
        let unread = unread.iter();
        unread
            .map(|(name, places)| (name.as_str(), places.clone()))
            .collect()
    }

    /// A package that the project depends on and that `name` is called after, for a name that
    /// nothing here reads. The package may read it by itself, as many do, so nobody can say that
    /// it is useless.
    pub fn may_be_read_by(&self, name: &str) -> Option<&str> {
        let mut packages = self.dependencies().iter();
        let package = packages.find(|(package, _)| automatic::is_named_like(package, name));
        package.map(|(package, _)| package.as_str())
    }

    /// The packages from elsewhere that the manifests of the repository ask for.
    fn dependencies(&self) -> &[(String, String)] {
        self.dependencies.get_or_init(|| {
            let apps = &self.workspace.apps;
            let root = &self.workspace.root;
            let all = apps
                .iter()
                .flat_map(|app| dependencies(&root.join(&app.dir)));
            let own: BTreeSet<&str> = apps.iter().map(|app| app.name.as_str()).collect();
            let is_own = |package: &str| {
                // A Go module next to this one is called after the end of its path.
                let end = package.rsplit('/').next().unwrap_or(package);
                own.contains(package) || (!package.starts_with('@') && own.contains(end))
            };
            let mut found: Vec<_> = all.filter(|(it, _)| !is_own(it)).collect();
            found.sort_unstable();
            found.dedup();
            found
        })
    }

    fn find_unread(&self) -> Unread<'_> {
        let mut unread = Unread::new();
        let packages = self.dependencies();
        let is_for_package = |name: &str| {
            let mut packages = packages.iter();
            packages.any(|(package, version)| automatic::is_read_by(package, version, name))
        };
        let files = self.workspace.env_files.iter();
        for file in files.filter(|file| !file.is_link() && !self.is_for_containers(file)) {
            for entry in file.document.unique_entries() {
                let name = entry.key.as_str();
                let is_explained = self.mentions_name(name)
                    || automatic::set_by(name).is_some()
                    || automatic::is_read_by_libraries(name)
                    || is_for_package(name);
                if !is_explained {
                    unread.entry(name).or_default().push(Place {
                        file: file.path.clone(),
                        line: entry.line,
                    });
                }
            }
        }
        let referenced = self.references_in_env_files(&unread);
        unread.retain(|name, _| !referenced.contains(*name));
        let names: Vec<&str> = unread.keys().copied().collect();
        let found = named_in_code(&self.workspace.root, &self.files, &names);
        unread.retain(|name, _| !found.contains_key(*name));
        unread
    }

    /// Whether only containers get the file, or the one that people make from a template.
    fn is_for_containers(&self, file: &EnvFile) -> bool {
        let path = file.path.as_str();
        let made = match path.rsplit_once(['.', '-', '_']) {
            Some((made, _)) if file.is_example() => made,
            _ => path,
        };
        self.workspace.is_only_for_containers(made)
    }

    /// What the code says about which of `names` it needs to start. See [`needs::find`].
    pub fn needs(&self, names: &BTreeSet<String>) -> BTreeMap<String, Need> {
        let is_read = |name: &String| self.by_name.contains_key(name);
        let Some(known) = self.needs.get().filter(|_| names.iter().all(is_read)) else {
            return needs::find(&self.workspace.root, &self.usages, &self.files, names, &[]);
        };
        let found = names.iter().filter_map(|name| known.get_key_value(name));
        found
            .map(|(name, need)| (name.clone(), need.clone()))
            .collect()
    }

    /// Whether the code can do without `name`: a schema calls it optional, or a schema or every
    /// read has a default. An empty line for it in an env file would take the place of the default.
    pub fn is_optional(&self, name: &str) -> bool {
        let needs = self.needs.get_or_init(|| {
            let names: BTreeSet<String> = self.by_name.keys().cloned().collect();
            needs::find(&self.workspace.root, &self.usages, &self.files, &names, &[])
        });
        needs.get(name).is_some_and(|need| !need.required)
    }

    /// The first place in the code that has `name` as a word. Finds names that the scanner does
    /// not take for a variable, such as the keys of a validation schema.
    pub fn named_in_code(&self, name: &str) -> Option<Place> {
        named_in_code(&self.workspace.root, &self.files, &[name]).remove(name)
    }

    /// The same for many names at once.
    pub fn all_named_in_code(&self, names: &[&str]) -> BTreeMap<String, Place> {
        named_in_code(&self.workspace.root, &self.files, names)
    }

    /// Every place where the code that runs in `app`, or in any app for `None`, has one of the
    /// names as a word: `getEnv("NAME")` with a function of the app itself. For names without a
    /// read that the scanner knows, so nobody can tell whether it is one. Comments, tests, scripts
    /// and config files do not count, and a type only when nothing else has the name.
    pub fn named_in_app(&self, app: Option<&App>, names: &[&str]) -> Vec<Usage> {
        let search = AhoCorasick::new(names).ok();
        let Some(search) = search.filter(|_| !names.is_empty()) else {
            return Vec::new();
        };
        let positions = positions(&self.workspace.apps);
        let is_running = |file: &&String| {
            let package = &self.workspace.apps[package_of(&positions, file)];
            app.is_none_or(|app| self.runs_code(app, package, file))
                && runs_at_start(file)
                && Scope::of(file) == Scope::App
        };
        let files: Vec<String> = self.files.iter().filter(is_running).cloned().collect();
        let found = in_parallel(&files, 0, |file| {
            let language = Language::detect(file)?;
            if CONFIG_LANGUAGES.contains(&language.as_str()) {
                return None;
            }
            let bytes = read(&self.workspace.root.join(file), MAX_FILE_BYTES).ok()?;
            if !search.is_match(&bytes) {
                return None;
            }
            let syntax = match language {
                Language::Python => Syntax::Hash,
                Language::Ruby | Language::Elixir => Syntax::Words,
                _ => Syntax::Slashes,
            };
            let text = String::from_utf8_lossy(&bytes);
            let text = blank_comments(&text, syntax);
            let mut places = Vec::new();
            for (at, line) in text.lines().enumerate() {
                let is_type = TYPE.is_match(line);
                for word in words(line).filter(|word| names.contains(word)) {
                    let place = Usage {
                        variable: word.to_owned(),
                        file: file.to_owned(),
                        line: at + 1,
                        language: language.as_str().to_owned(),
                        context: UsageContext::Unknown,
                    };
                    places.push((is_type, place));
                }
            }
            Some(places)
        });
        let found = found.into_iter().flatten();
        let (mut types, mut places): (Vec<_>, Vec<_>) = found.partition(|(is_type, _)| *is_type);
        let used: BTreeSet<String> = places.iter().map(|(_, it)| it.variable.clone()).collect();
        types.retain(|(_, it)| !used.contains(&it.variable));
        places.extend(types);
        places.into_iter().map(|(_, place)| place).collect()
    }

    /// Which of the names are used by another value, as in `URL=http://$HOST`.
    fn references_in_env_files(&self, names: &Unread<'_>) -> BTreeSet<String> {
        let files = self.workspace.env_files.iter();
        let entries = files.flat_map(|file| &file.document.entries);
        let with_reference = entries.filter(|entry| entry.value.contains('$'));
        let words = with_reference.flat_map(|entry| words(&entry.value));
        words
            .filter(|word| names.contains_key(*word))
            .map(str::to_owned)
            .collect()
    }
}

/// `API_KEY: string;`, `readonly API_KEY?: string;`: says that there is a name, not who reads it.
static TYPE: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex(r"^\s*(?:\w+\s+)*\w+[?!]?\s*:\s*(?:string|number|boolean|undefined|unknown)\b")
});

/// How an app is written in output and after `--app`: its folder, `.` for the root.
pub fn label(app: &App) -> &str {
    if app.dir.is_empty() { "." } else { &app.dir }
}

/// The position of each package by its folder.
fn positions(apps: &[App]) -> HashMap<&str, usize> {
    let apps = apps.iter().enumerate();
    apps.map(|(position, app)| (app.dir.as_str(), position))
        .collect()
}

/// The package a file belongs to: the closest one above it. The first one is the root.
fn package_of(positions: &HashMap<&str, usize>, file: &str) -> usize {
    let mut path = file;
    while let Some((folder, _)) = path.rsplit_once('/') {
        if let Some(&position) = positions.get(folder) {
            return position;
        }
        path = folder;
    }
    0
}

/// Whether `package` is `app` itself or a library that its manifest leads to.
fn uses(app: &App, package: &App) -> bool {
    app.dir == package.dir || app.uses.contains(&package.dir)
}

/// For each package the apps whose manifests lead to it. A library that no app uses runs by itself.
fn runs_in(apps: &[App], positions: &HashMap<&str, usize>) -> Vec<Vec<usize>> {
    let mut runs_in: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); apps.len()];
    for (position, app) in apps.iter().enumerate().filter(|(_, app)| app.is_app) {
        runs_in[position].insert(position);
        for used in &app.uses {
            if let Some(&used) = positions.get(used.as_str()) {
                runs_in[used].insert(position);
            }
        }
    }
    let runs_in = runs_in.into_iter().enumerate();
    runs_in
        .map(|(position, apps)| {
            if apps.is_empty() {
                vec![position]
            } else {
                apps.into_iter().collect()
            }
        })
        .collect()
}

/// Whether `folder` is `dir` or above it.
fn is_above(folder: &str, dir: &str) -> bool {
    folder.is_empty()
        || dir
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn place_in(file: &EnvFile, name: &str) -> Option<Place> {
    let entry = file.document.get(name)?;
    Some(Place {
        file: file.path.clone(),
        line: entry.line,
    })
}

/// Names in the team files at the root and in the apps. The values in them are encrypted.
fn team_names(workspace: &Workspace) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for app in &workspace.apps {
        let folder = workspace.root.join(&app.dir).join(TEAM_FOLDER);
        let Ok(files) = fs::read_dir(folder) else {
            continue;
        };
        for path in files.flatten().map(|file| file.path()) {
            let is_env = path.extension().is_some_and(|extension| extension == "env");
            if let Some(text) = is_env.then(|| fs::read_to_string(&path).ok()).flatten() {
                names.extend(parse(&text).entries.into_iter().map(|entry| entry.key));
            }
        }
    }
    names
}

/// The first place in `files` that has each name as a word.
fn named_in_code(root: &Path, files: &[String], names: &[&str]) -> BTreeMap<String, Place> {
    let search = AhoCorasick::new(names).ok();
    let Some(search) = search.filter(|_| !names.is_empty()) else {
        return BTreeMap::new();
    };
    let is_part =
        |byte: Option<&u8>| byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
    let found = in_parallel(files, 0, |path| {
        let bytes = read(&root.join(path), MAX_FILE_BYTES).ok()?;
        // Hits come in the order of the text, so the first one of a name is the one to keep.
        let mut first: BTreeMap<usize, usize> = BTreeMap::new();
        for hit in search.find_overlapping_iter(&bytes) {
            let before = hit.start().checked_sub(1).and_then(|at| bytes.get(at));
            if !is_part(before) && !is_part(bytes.get(hit.end())) {
                first.entry(hit.pattern().as_usize()).or_insert(hit.start());
            }
        }
        if first.is_empty() {
            return None;
        }
        let line = |at: usize| bytes[..at].split(|byte| *byte == b'\n').count();
        let lines = first.into_iter().map(|(name, at)| (name, line(at)));
        Some((path.to_owned(), lines.collect::<Vec<_>>()))
    });
    let mut places: BTreeMap<String, Place> = BTreeMap::new();
    for (file, lines) in &found {
        for (name, line) in lines {
            let place = Place {
                file: file.clone(),
                line: *line,
            };
            let first = places
                .entry(names[*name].to_owned())
                .or_insert_with(|| place.clone());
            if place < *first {
                *first = place;
            }
        }
    }
    places
}

/// The words of a text that can be names.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The web app loads the env file at the root, the API has a template of its own, and both
    /// use the database package.
    const REPOSITORY: &[(&str, &str)] = &[
        (
            "package.json",
            r#"{"name": "acme", "workspaces": ["apps/*", "packages/*"]}"#,
        ),
        (
            ".env",
            "DATABASE_URL=postgres://localhost/app\nSITE_HOST=localhost\n\
             APP_URL=http://$SITE_HOST\nPGHOST=db\nIMAGE_TAG=1\nSCHEMA_KEY=2\nOLD_KEY=3\n",
        ),
        (".env.example", "DATABASE_URL=\nSTALE_KEY=\n"),
        (".envsift/production.env", "TEAM_KEY=sealed\n"),
        ("turbo.json", r#"{"globalEnv": ["DATABASE_URL"]}"#),
        (
            "docker/compose.yaml",
            "services:\n  search:\n    image: search:1\n    env_file: search.env\n",
        ),
        ("docker/search.env.example", "SEARCH_PASSWORD=\n"),
        ("Makefile", "up:\n\tdocker run app:$(IMAGE_TAG)\n"),
        (
            ".github/workflows/ci.yml",
            "env:\n  CI_KEY: ${{ secrets.CI_KEY }}\n",
        ),
        (
            "apps/web/package.json",
            r#"{"name": "@acme/web", "scripts": {"start": "next start"},
                "dependencies": {"next": "15", "@acme/db": "*"}}"#,
        ),
        (
            "apps/web/next.config.js",
            "require(\"dotenv\").config({ path: \"../../.env\" });\n",
        ),
        (
            "apps/web/lib/keys.ts",
            "process.env.WEB_KEY;\nprocess.env.TEAM_KEY;\n",
        ),
        (
            "apps/web/lib/keys.test.ts",
            "process.env.WEB_KEY;\nprocess.env.TEST_KEY;\n",
        ),
        (
            "apps/web/env.ts",
            "z.object({\n  SCHEMA_KEY: z.string(),\n}).parse(process.env);\n",
        ),
        (
            "apps/api/package.json",
            r#"{"name": "@acme/api", "scripts": {"start": "node src/main.js"},
                "dependencies": {"@acme/db": "*"}}"#,
        ),
        ("apps/api/.env.example", "API_KEY=\n"),
        ("apps/api/src/main.js", "process.env.API_KEY;\n"),
        ("packages/db/package.json", r#"{"name": "@acme/db"}"#),
        ("packages/db/index.ts", "process.env.DATABASE_URL;\n"),
    ];

    fn inventory() -> (tempfile::TempDir, Inventory) {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in REPOSITORY {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let inventory = Inventory::read(dir.path()).unwrap();
        (dir, inventory)
    }

    fn place(file: &str, line: usize) -> Place {
        let file = file.to_owned();
        Place { file, line }
    }

    #[test]
    fn code_in_a_package_runs_in_every_app_that_uses_it() {
        let (_dir, inventory) = inventory();
        let readers = |name: &str| -> Vec<(String, bool)> {
            let readers = inventory.readers(name).into_iter();
            readers
                .map(|reader| (reader.app.dir.clone(), reader.direct))
                .collect()
        };
        let web = "apps/web".to_owned();
        let api = "apps/api".to_owned();
        assert_eq!(readers("WEB_KEY"), [(web.clone(), true)]);
        assert_eq!(readers("DATABASE_URL"), [(api, false), (web, false)]);
        // Tests and CI are not an app that needs a value.
        assert_eq!(readers("TEST_KEY").len(), 0);
        assert_eq!(readers("CI_KEY").len(), 0);
    }

    #[test]
    fn the_most_important_mention_decides_the_scope() {
        let (_dir, inventory) = inventory();
        assert_eq!(inventory.scope("WEB_KEY"), Some(Scope::App));
        assert_eq!(inventory.scope("TEST_KEY"), Some(Scope::Test));
        assert_eq!(inventory.scope("CI_KEY"), Some(Scope::Ci));
        assert_eq!(inventory.scope("NOBODY"), None);
    }

    #[test]
    fn each_app_has_its_own_template() {
        let (_dir, inventory) = inventory();
        let is_documented = |name: &str| {
            let readers = inventory.readers(name);
            inventory.is_documented(name, &readers)
        };
        assert!(is_documented("DATABASE_URL"));
        assert!(is_documented("API_KEY"));
        assert!(is_documented("TEAM_KEY"));
        assert!(!is_documented("WEB_KEY"));
        assert_eq!(inventory.template_for("WEB_KEY"), Some(".env.example"));
        let own = Some("apps/api/.env.example");
        assert_eq!(inventory.template_for("API_KEY"), own);
        assert_eq!(inventory.template_for("DATABASE_URL"), Some(".env.example"));
        assert_eq!(inventory.set_in("DATABASE_URL"), [place(".env", 1)]);
    }

    #[test]
    fn an_app_without_a_template_does_not_ask_for_a_name_again() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let workspaces = r#"{"name": "acme", "workspaces": ["apps/*"]}"#;
        write("package.json", workspaces);
        for app in ["api", "web"] {
            let manifest = format!(r#"{{"name": "{app}", "scripts": {{"start": "node ."}}}}"#);
            write(&format!("apps/{app}/package.json"), &manifest);
            let code = "process.env.SHARED;\nprocess.env.NEW;\n";
            write(&format!("apps/{app}/index.js"), code);
        }
        write("apps/web/.env.example", "SHARED=\n");
        let is_documented = |inventory: &Inventory, name: &str| {
            let readers = inventory.readers(name);
            assert_eq!(readers.len(), 2);
            inventory.is_documented(name, &readers)
        };
        let web = Some("apps/web/.env.example");
        let inventory = Inventory::read(dir.path()).unwrap();
        assert!(is_documented(&inventory, "SHARED"));
        assert!(!is_documented(&inventory, "NEW"));
        assert_eq!(inventory.template_for("NEW"), web);

        // With a template of its own the app has to list it there.
        write("apps/api/.env.example", "NEW=\n");
        let inventory = Inventory::read(dir.path()).unwrap();
        assert!(!is_documented(&inventory, "SHARED"));
        let api = Some("apps/api/.env.example");
        assert_eq!(inventory.template_for("SHARED"), api);
        assert!(!is_documented(&inventory, "NEW"));
        assert_eq!(inventory.template_for("NEW"), web);
    }

    #[test]
    fn a_name_with_a_default_does_not_belong_in_a_template() {
        let dir = tempfile::tempdir().unwrap();
        let schema = "z.object({\n  API_KEY: z.string(),\n  LIMIT: z.number().default(5),\n})\n\
                      .parse(process.env);\nuse(process.env.API_KEY, process.env.LIMIT);\n\
                      use(process.env.TIMEOUT ?? 5);\n";
        fs::write(dir.path().join("env.ts"), schema).unwrap();
        let inventory = Inventory::read(dir.path()).unwrap();
        let is_undocumented = |name: &str| {
            let readers = inventory.readers(name);
            inventory.is_undocumented(name, &readers)
        };
        assert!(is_undocumented("API_KEY"));
        assert!(!is_undocumented("LIMIT"));
        assert!(!is_undocumented("TIMEOUT"));
        assert!(inventory.is_optional("LIMIT"));
        // The same answer as without the names that were asked for before.
        let names = BTreeSet::from(["API_KEY".to_owned(), "LIMIT".to_owned()]);
        let fresh = Inventory::read(dir.path()).unwrap();
        assert_eq!(inventory.needs(&names), fresh.needs(&names));
    }

    #[test]
    fn knows_what_turbo_does_not_list() {
        let (dir, inventory) = inventory();
        let web = inventory.workspace.app("apps/web").unwrap();
        assert!(!inventory.is_missing_in_turbo(web, "DATABASE_URL"));
        assert!(inventory.is_missing_in_turbo(web, "WEB_KEY"));

        let missing = |inventory: &Inventory| {
            let readers = inventory.readers("WEB_KEY");
            inventory.not_in_turbo("WEB_KEY", &readers).len()
        };
        assert_eq!(missing(&inventory), 1);
        for config in [
            // Nobody lists names here, or turbo passes all of them on.
            r#"{"tasks": {"build": {"outputs": ["dist/**"]}}}"#,
            r#"{"envMode": "loose", "globalEnv": ["DATABASE_URL"]}"#,
        ] {
            fs::write(dir.path().join("turbo.json"), config).unwrap();
            let inventory = Inventory::read(dir.path()).unwrap();
            assert_eq!(missing(&inventory), 0, "{config}");
        }
    }

    #[test]
    fn unread_leaves_out_names_that_something_uses() {
        let (_dir, inventory) = inventory();
        // `SITE_HOST` is part of another value, libpq reads `PGHOST`, the Makefile has
        // `IMAGE_TAG`, and the image of a container may read `SEARCH_PASSWORD`.
        let expected = [
            ("APP_URL", vec![place(".env", 3)]),
            ("OLD_KEY", vec![place(".env", 7)]),
            ("STALE_KEY", vec![place(".env.example", 2)]),
        ];
        assert_eq!(inventory.unread(), BTreeMap::from(expected));
        let image = inventory.named_in_code("IMAGE_TAG");
        assert_eq!(image, Some(place("Makefile", 2)));
    }

    #[test]
    fn a_template_for_the_tests_documents_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("package.json", r#"{"name": "acme"}"#);
        write("app.js", "process.env.HOST_KEY;\nprocess.env.FAKE_KEY;\n");
        write("docker/middleware.env.example", "HOST_KEY=\n");
        write("test/.env.example", "FAKE_KEY=\n");
        let inventory = Inventory::read(dir.path()).unwrap();
        let root = &inventory.workspace.apps[0];
        assert_eq!(inventory.documented_in(root, "HOST_KEY").len(), 1);
        assert_eq!(inventory.documented_in(root, "FAKE_KEY").len(), 0);
    }

    #[test]
    fn a_name_that_a_package_reads_is_not_unread() {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| fs::write(dir.path().join(path), text).unwrap();
        write(
            "package.json",
            r#"{"name": "acme", "dependencies": {"ai": "^7.0.1", "stripe": "20"}}"#,
        );
        write("app.js", "process.env.API_KEY;\n");
        write(
            ".env.example",
            "API_KEY=\nAI_GATEWAY_API_KEY=\nSTRIPE_OLD_PRICE=\nACME_OLD=\n",
        );
        let inventory = Inventory::read(dir.path()).unwrap();
        let unread: Vec<&str> = inventory.unread().into_keys().collect();
        assert_eq!(unread, ["ACME_OLD", "STRIPE_OLD_PRICE"]);
        // Nobody knows about this one, and the project itself is no package that reads.
        assert_eq!(inventory.may_be_read_by("STRIPE_OLD_PRICE"), Some("stripe"));
        assert_eq!(inventory.may_be_read_by("ACME_OLD"), None);

        write("package.json", r#"{"dependencies": {"ai": "^4.3.1"}}"#);
        let inventory = Inventory::read(dir.path()).unwrap();
        assert!(inventory.unread().contains_key("AI_GATEWAY_API_KEY"));
        assert_eq!(inventory.may_be_read_by("AI_GATEWAY_API_KEY"), Some("ai"));
    }

    #[test]
    fn finds_names_in_the_code_that_runs_in_an_app() {
        let (dir, _) = inventory();
        let files = [
            (
                "apps/api/src/env.ts",
                "type Env = {\n  JWT_KEY: string;\n  TYPE_KEY?: string;\n};\n",
            ),
            (
                "apps/api/src/app.ts",
                "// OLD_KEY\nuse(getEnv(\"JWT_KEY\"), \"MY_JWT_KEY\");\n",
            ),
            ("apps/api/src/app.test.ts", "getEnv(\"TEST_KEY\");\n"),
            ("apps/api/scripts/start.ts", "getEnv(\"TEST_KEY\");\n"),
            ("apps/api/README.md", "Set DOCS_KEY.\n"),
            (
                "apps/api/compose.yaml",
                "services:\n  db:\n    image: ${IMAGE_KEY}\n",
            ),
            ("apps/web/lib/env.ts", "getEnv(\"WEB_ONLY\");\n"),
            ("packages/db/pool.ts", "getEnv(\"POOL_SIZE\");\n"),
        ];
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let inventory = Inventory::read(dir.path()).unwrap();
        let names = [
            "JWT_KEY",
            "TYPE_KEY",
            "OLD_KEY",
            "TEST_KEY",
            "DOCS_KEY",
            "IMAGE_KEY",
            "WEB_ONLY",
            "POOL_SIZE",
        ];
        let found = |app: Option<&str>| -> BTreeSet<(String, Place)> {
            let app = app.map(|dir| inventory.workspace.app(dir).unwrap());
            let found = inventory.named_in_app(app, &names).into_iter();
            found
                .map(|it| (it.variable, place(&it.file, it.line)))
                .collect()
        };
        let api = [
            ("JWT_KEY".to_owned(), place("apps/api/src/app.ts", 2)),
            ("POOL_SIZE".to_owned(), place("packages/db/pool.ts", 1)),
            ("TYPE_KEY".to_owned(), place("apps/api/src/env.ts", 3)),
        ];
        assert_eq!(found(Some("apps/api")), BTreeSet::from(api.clone()));
        let web = ("WEB_ONLY".to_owned(), place("apps/web/lib/env.ts", 1));
        let all: BTreeSet<_> = api.into_iter().chain([web]).collect();
        assert_eq!(found(None), all);
    }

    #[test]
    fn a_validation_schema_reads_its_keys() {
        let (_dir, inventory) = inventory();
        let mut mentions = inventory.mentions("SCHEMA_KEY");
        let usage = mentions.next().unwrap().usage;
        assert_eq!((usage.file.as_str(), usage.line), ("apps/web/env.ts", 2));
        let needs = inventory.needs(&BTreeSet::from(["SCHEMA_KEY".to_owned()]));
        assert!(needs["SCHEMA_KEY"].required);
    }
}
