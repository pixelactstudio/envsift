//! Whether each name has a value where it is needed, and which lists it is missing from.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{Inventory, Place, Reader};
use crate::automatic;
use crate::envfiles::EnvFile;
use crate::needs::{Need, runs_at_start};
use crate::rules::known_var;
use crate::scanner::{Scope, Usage};
use crate::suggest::is_misspelling;
use crate::workspace::{App, Workspace};

/// Languages whose files configure or start things. A name in them does not have to be set.
pub const CONFIG_LANGUAGES: &[&str] = &[
    "compose",
    "dockerfile",
    "github-actions",
    "kubernetes",
    "shell",
    "toml",
    "vercel",
];

/// Whether a variable has a value where it is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Whether an app that reads the variable goes without a value. That alone is no problem: the
    /// code may do without it. See [`Inventory::missing_in`].
    pub fn lacks_a_value(self) -> bool {
        matches!(self, Self::Missing | Self::Partly)
    }
}

/// Where one app gets a variable from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSource {
    /// Folder of the app, `.` for the root.
    pub app: String,
    /// Whether the app's own code reads it, not only a package it depends on.
    pub direct: bool,
    /// The assignment it gets. `None` when no env file it loads has one.
    pub source: Option<Place>,
}

/// A name in an env file or a template that nothing reads, and the one that was probably meant:
/// the code reads it, and it is missing there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misspelled<'a> {
    /// The name in the file.
    pub name: &'a str,
    /// The name in the code.
    pub meant: &'a str,
    /// Where the file has it.
    pub place: Place,
}

/// Names that nothing reads, with every place that lists them.
pub type Unread<'a> = BTreeMap<&'a str, Vec<Place>>;

/// For each app the assignment it gets for each name in development.
pub(super) fn sources(workspace: &Workspace) -> Vec<BTreeMap<String, Place>> {
    let sources = |app: &App| {
        let variables = workspace.variables_of(app, None).into_iter();
        let places = variables.map(|variable| {
            // The file with the values, not the link to it.
            let file = variable.file.link_to.as_ref();
            let file = file.unwrap_or(&variable.file.path).clone();
            let line = variable.entry.line;
            (variable.entry.key.clone(), Place { file, line })
        });
        places.collect()
    };
    workspace.apps.iter().map(sources).collect()
}

impl Inventory {
    /// The apps to talk about when it comes to `name`. That is `app`, when only one is looked at
    /// and it runs code which reads the name. A library counts only when no app reads the name,
    /// because nobody runs it by itself.
    pub fn readers_in(&self, app: Option<&App>, name: &str) -> Vec<Reader<'_>> {
        let mut readers = self.readers(name);
        if let Some(app) = app {
            readers.retain(|reader| reader.app.dir == app.dir);
        } else if readers.iter().any(|reader| reader.app.is_app) {
            readers.retain(|reader| reader.app.is_app);
        }
        readers
    }

    /// The assignment `app` gets for `name` in development. `None` when no env file it loads has
    /// one.
    pub fn source(&self, app: &App, name: &str) -> Option<&Place> {
        let mut apps = self.workspace.apps.iter();
        let position = apps.position(|it| it.dir == app.dir)?;
        self.sources[position].get(name)
    }

    /// Whether `name` has a value for `readers`. `in_shell` says whether the shell has one.
    pub fn status(&self, name: &str, readers: &[Reader<'_>], in_shell: bool) -> Status {
        let has_source = |reader: &Reader<'_>| self.source(reader.app, name).is_some();
        let has_value = if readers.is_empty() {
            // Only scripts, tests or CI mention it, and nobody knows which files they load.
            !self.set_in(name).is_empty()
        } else {
            readers.iter().any(has_source)
        };
        let mut direct = readers.iter().filter(|reader| reader.direct);
        let is_lacking = direct.any(|reader| !has_source(reader));
        let is_read = self.is_read(name, readers);
        if has_value && is_read && is_lacking && !in_shell {
            Status::Partly
        } else if has_value {
            Status::Set
        } else if automatic::set_by(name).is_some() {
            Status::Automatic
        } else if in_shell {
            Status::Set
        } else if is_read {
            Status::Missing
        } else {
            Status::Unset
        }
    }

    /// The apps among `readers` where `name` is missing: they do not start without it, as `need`
    /// says, and get no value. This is what "missing" means everywhere. A name without a value
    /// that no code asks for in this way is only "not set".
    ///
    /// An app may never run the code of a shared package that another app needs, so apps that only
    /// depend on the package count when no app reads the name in its own code.
    pub fn missing_in<'a>(
        &self,
        name: &str,
        readers: &[Reader<'a>],
        need: Option<&Need>,
    ) -> Vec<&'a App> {
        let need = need.filter(|need| need.required && automatic::set_by(name).is_none());
        let Some(file) = need.map(|need| need.file.as_str()) else {
            return Vec::new();
        };
        let Some(package) = self.workspace.app_for_path(file) else {
            return Vec::new();
        };
        let is_direct = readers.iter().any(|reader| reader.direct);
        let readers = readers.iter().filter(|it| it.direct == is_direct);
        let lacks_it = |app: &&'a App| {
            self.runs_code(app, package, file) && self.source(app, name).is_none()
        };
        let apps = readers.map(|reader| reader.app);
        apps.filter(lacks_it).collect()
    }

    /// Whether the app of `reader` goes without a value, for a name that the code does not call
    /// optional. This is what counts as "not set" for an app.
    pub fn is_not_set(&self, name: &str, reader: Reader<'_>, in_shell: bool) -> bool {
        self.status(name, &[reader], in_shell).lacks_a_value() && !self.is_optional(name)
    }

    /// Whether code that one of `readers` runs reads `name`. Files that configure or start things
    /// do not count.
    pub fn is_read(&self, name: &str, readers: &[Reader<'_>]) -> bool {
        self.is_read_in(name, readers, |_| true)
    }

    fn is_read_in(
        &self,
        name: &str,
        readers: &[Reader<'_>],
        is_wanted: impl Fn(&Usage) -> bool,
    ) -> bool {
        self.mentions(name).any(|mention| {
            let language = mention.usage.language.as_str();
            let mut readers = readers.iter();
            mention.scope == Scope::App
                && !CONFIG_LANGUAGES.contains(&language)
                && is_wanted(mention.usage)
                && readers.any(|reader| self.runs_mention(reader.app, &mention))
        })
    }

    /// Whether `name` belongs in a template: people have to set it, for code of an app that cannot
    /// do without, or for a config file. What a file in git sets already is nothing to ask for.
    pub fn belongs_in_template(&self, name: &str, readers: &[Reader<'_>]) -> bool {
        let is_in_git = |place: &Place| {
            let file = self.workspace.env_file(&place.file);
            file.is_some_and(|file| file.tracked)
        };
        // Nobody sets up a library that no app here uses.
        let readers = readers.iter().copied();
        let readers: Vec<Reader<'_>> = readers
            .filter(|reader| reader.app.is_app || reader.app.dir.is_empty())
            .collect();
        if readers.is_empty() || automatic::set_by(name).is_some() {
            return false;
        }
        let is_wanted = if self.is_read_in(name, &readers, |usage| runs_at_start(&usage.file)) {
            let mut sources = readers.iter().map(|reader| self.source(reader.app, name));
            !sources.all(|source| source.is_some_and(is_in_git))
        } else {
            let set_in = self.set_in(name);
            !set_in.is_empty() && !set_in.iter().any(is_in_git)
        };
        is_wanted && !self.is_optional(name)
    }

    /// Whether `name` belongs in a template and is in none.
    pub fn is_undocumented(&self, name: &str, readers: &[Reader<'_>]) -> bool {
        self.belongs_in_template(name, readers) && !self.is_documented(name, readers)
    }

    /// The apps among `readers` whose tasks do not get `name`, because no `turbo.json` lists it.
    /// Apps that only run a shared package count when no app reads it in its own code. Nobody
    /// misses a name where turbo passes on every variable or where the project lists none.
    pub fn not_in_turbo<'a>(&self, name: &str, readers: &[Reader<'a>]) -> Vec<&'a App> {
        let Some(turbo) = &self.turbo else {
            return Vec::new();
        };
        let is_direct = readers.iter().any(|reader| reader.direct);
        let readers = readers.iter().filter(|reader| reader.direct == is_direct);
        let apps = readers.map(|reader| reader.app);
        apps.filter(|app| turbo.has_lists(&app.dir) && !turbo.is_loose(&app.dir))
            .filter(|app| self.is_missing_in_turbo(app, name))
            .collect()
    }

    /// Whether an env file or a template at `path` is about `app`: it is in its folder, the app
    /// loads it, or it documents the app.
    pub fn concerns(&self, app: &App, path: &str) -> bool {
        // Files in the app's folder count in every mode, not only those it loads now.
        let owner = self.workspace.app_for_path(path);
        let mut loaded = app.env_files.iter();
        owner.is_some_and(|owner| owner.dir == app.dir)
            || loaded.any(|file| file.real_path() == path)
            || app.example.as_deref() == Some(path)
    }

    /// The names among `unread` (from [`Inventory::unread`]) that are probably misspelled.
    pub fn misspelled<'a>(&'a self, unread: &Unread<'a>) -> Vec<Misspelled<'a>> {
        let is_template = |place: &Place| {
            let file = self.workspace.env_file(&place.file);
            file.is_some_and(EnvFile::is_example)
        };
        let mut found = Vec::new();
        for (&name, places) in unread {
            let templates = places.iter().filter(|place| is_template(place)).count();
            let is_established = templates > 0 && templates < places.len();
            if is_established || known_var(name).is_some() {
                // Then the code has the mistake.
                continue;
            }
            let is_meant = |meant: &&str| {
                let readers = self.readers_in(None, meant);
                let is_missing = if templates > 0 {
                    !self.is_documented(meant, &readers)
                } else {
                    self.set_in(meant).is_empty()
                };
                is_missing && automatic::set_by(meant).is_none() && self.is_read(meant, &readers)
            };
            let similar = self.names().filter(|it| is_misspelling(name, it));
            let similar: Vec<&str> = similar.filter(is_meant).collect();
            if let [meant] = similar[..] {
                found.extend(places.iter().map(|place| Misspelled {
                    name,
                    meant,
                    place: place.clone(),
                }));
            }
        }
        found
    }
}
