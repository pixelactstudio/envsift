//! Where a value for an app goes: into the env file that the app takes it from.
//!
//! An app loads several env files, and the first one that has a name wins, so a new value in
//! another one has no effect. `envsift why` shows the same order. Files that everybody can read,
//! because they are in git, get no values unless a person wants that.

use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{EnvFile, environment_of};
use envsift_core::parser::Document;
use envsift_core::workspace::{App, Workspace, has_project};

use super::SetupArgs;
use super::apps::{ENV, Repository, join};
use crate::commands::Context;
use crate::config::Paths;
use crate::error::CliError;
use crate::output::Output;
use crate::share::files::{relative, resolve, shown};
use crate::share::gitignore::is_tracked;
use crate::ui::{Spinner, prompt};

/// The env files that the values for one app can go to.
pub struct AppFiles {
    /// Folder with the `.gitignore` that keeps the files out of git.
    pub root: PathBuf,
    /// The files that the app loads, the strongest first.
    loaded: Vec<Loaded>,
    /// For a variable that none of them has.
    new: Place,
    /// Whether a person named the file, and envsift did not pick it.
    pub is_named: bool,
}

/// Where a value goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The env file.
    pub file: PathBuf,
    /// Whether everybody can read the file, because it is in git or an example.
    pub is_public: bool,
    /// The file that would get the value if not everybody could read it. `file` wins over it.
    pub instead_of: Option<PathBuf>,
}

struct Loaded {
    file: PathBuf,
    document: Document,
    /// Where another value for one of its variables goes.
    place: Place,
}

impl Place {
    /// A file that nobody else has, or one that a person named.
    pub(super) fn private(file: PathBuf) -> Self {
        Self {
            file,
            is_public: false,
            instead_of: None,
        }
    }

    /// Whether values may go there. When it is in git, everybody who can read the repository gets
    /// them, so a person has to say yes. Without one the answer is no, see [`in_git`].
    pub fn allows(&self, values: &str, can_ask: bool) -> Result<bool, CliError> {
        if !self.is_public || !can_ask {
            return Ok(!self.is_public);
        }
        let file = shown(&self.file);
        let question =
            format!("{file} is in git, so {values} would be committed. Write there anyway?");
        prompt::confirm(&question, false)
    }
}

/// Says that nothing was written because `files` are in git. `option` names the file to write.
pub fn in_git(files: &str, option: &str) -> CliError {
    let message = format!("{files} is in git, so nothing was written");
    CliError::failed("in_git", message)
        .why("the values would be committed")
        .next_step(format!(
            "take the file out of git with `git rm --cached`, or name the file with `{option}` to \
             write there anyway"
        ))
}

impl AppFiles {
    /// The files of the app that `name` means, or of the one around the folder of the command.
    /// People open links anywhere, also in a folder like `~/Downloads`. Without a project it is
    /// only `.env`, and nothing below the folder is read.
    pub fn of(ctx: &Context, name: Option<&str>) -> Result<Self, CliError> {
        if name.is_none() && !has_project(&ctx.root) {
            return Ok(Self {
                is_named: false,
                ..Self::named(ctx, Path::new(ENV))
            });
        }
        let _spinner = Spinner::start(ctx.output, "Reading the project");
        let args = SetupArgs::default();
        let repository = Repository::read(ctx, &args)?;
        let folder = match name {
            Some(name) => {
                let folder = repository.folder(name);
                folder.ok_or_else(|| repository.unknown(name))?
            }
            None => folder_here(&repository),
        };
        Ok(Self::in_folder(&repository, &folder))
    }

    /// The files of the app in `folder`, relative to the root of the repository.
    pub(super) fn in_folder(repository: &Repository<'_>, folder: &str) -> Self {
        let workspace = &repository.workspace;
        let app = workspace.apps.iter().find(|app| app.dir == folder);
        let paths: Vec<String> = match app {
            Some(app) => {
                let files = workspace.env_files_of(app, None);
                let real = files.iter().map(|file| {
                    let real = workspace.env_file(file.real_path());
                    real.map_or(&file.path, |real| &real.path).clone()
                });
                real.collect()
            }
            None => vec![join(folder, ENV)],
        };
        let files: Vec<&EnvFile> = paths
            .iter()
            .filter_map(|path| workspace.env_file(path))
            .collect();
        let loaded: Vec<Loaded> = files
            .iter()
            .map(|file| Loaded {
                file: repository.path(&file.path),
                document: file.document.clone(),
                place: place_in(repository, app.as_slice(), &file.path),
            })
            .collect();
        Self {
            root: workspace.root.clone(),
            new: place_of_new(repository, app, folder, &loaded),
            loaded,
            is_named: false,
        }
    }

    /// Where a variable goes that no file has.
    pub(super) fn new_place(self) -> Place {
        self.new
    }

    /// Only this file, because a person named it.
    pub fn named(ctx: &Context, file: &Path) -> Self {
        Self {
            root: ctx.root.clone(),
            loaded: Vec::new(),
            new: Place::private(resolve(ctx, file)),
            is_named: true,
        }
    }

    /// Where a value belongs: the strongest file that sets the variable. A file that everybody can
    /// read keeps what it has, so that a private one over it gets the value.
    pub fn place_of(&self, name: &str, value: &str) -> Place {
        let set = self.loaded.iter().find_map(|loaded| {
            let entry = loaded.document.get(name)?;
            Some((loaded, entry.value.as_str() == value))
        });
        match set {
            None => self.new.clone(),
            Some((loaded, true)) => Place::private(loaded.file.clone()),
            Some((loaded, false)) => loaded.place.clone(),
        }
    }

    /// The files that win over `file` for some of these names, with the names.
    pub fn stronger_than(&self, file: &Path, names: &[String]) -> Vec<(PathBuf, String)> {
        let real = |path: &Path| fs::canonicalize(path).ok();
        let wanted = real(file);
        let at = self.loaded.iter().position(|loaded| {
            let path = real(&loaded.file);
            path.is_some() && path == wanted
        });
        let stronger = &self.loaded[..at.unwrap_or_default()];
        let mut found = Vec::new();
        for name in names {
            let first = stronger.iter().find(|it| it.document.get(name).is_some());
            found.extend(first.map(|loaded| (loaded.file.clone(), name.clone())));
        }
        found
    }
}

/// The file that `envsift setup` writes for a variable of `app` that no file has, relative to the
/// root, and whether everybody can read it. Every command that names a file for a new value asks
/// here.
pub fn file_of_new(workspace: &Workspace, app: &App) -> (String, bool) {
    let ctx = Context {
        output: Output::plain().silent(),
        paths: Paths {
            config: PathBuf::new(),
            state: PathBuf::new(),
        },
        root: workspace.root.clone(),
    };
    let args = SetupArgs::default();
    let repository = Repository::of(&ctx, &args, workspace.clone());
    let place = AppFiles::in_folder(&repository, &app.dir).new_place();
    (relative(&workspace.root, &place.file), place.is_public)
}

/// Whether everybody can read the env file at `path`, because it is in git or an example. Git also
/// has one that is only gone here.
fn is_public(repository: &Repository<'_>, path: &str) -> bool {
    match repository.workspace.env_file(path) {
        Some(file) => file.tracked || environment_of(file.file_name()) == "example",
        None => is_tracked(&repository.workspace.root, path),
    }
}

/// The folder whose env files count without `--app`: the one of the command when it has some, else
/// the one of the app around it.
fn folder_here(repository: &Repository<'_>) -> String {
    let workspace = &repository.workspace;
    let here = &repository.here;
    let has_files = workspace.env_files.iter().any(|it| it.directory() == here);
    if has_files || workspace.apps.iter().any(|app| app.dir == *here) {
        return here.clone();
    }
    let app = workspace.app_at(&repository.path(here));
    app.map_or_else(String::new, |app| app.dir.clone())
}

/// Where a value goes that belongs in the env file at `path`, which `apps` load. Many projects have
/// a `.env` with harmless values in git on purpose, so a private file over that one gets it.
pub(super) fn place_in(repository: &Repository<'_>, apps: &[&App], path: &str) -> Place {
    let file = repository.path(path);
    if !is_public(repository, path) {
        return Place::private(file);
    }
    match private_over(repository, apps, path) {
        Some(other) => Place {
            instead_of: Some(file),
            ..Place::private(repository.path(&other))
        },
        None => Place {
            is_public: true,
            ..Place::private(file)
        },
    }
}

/// An env file that is not in git and that wins over `public` in every app that loads that one: the
/// weakest that is there, else a new one.
fn private_over(repository: &Repository<'_>, apps: &[&App], public: &str) -> Option<String> {
    let paths = |workspace: &Workspace, app: &App| -> Vec<String> {
        let files = workspace.env_files_of(app, None);
        files.iter().map(|it| it.real_path().to_owned()).collect()
    };
    let workspace = &repository.workspace;
    let mut readers: Vec<(&App, Vec<String>)> = apps
        .iter()
        .map(|app| (*app, paths(workspace, app)))
        .collect();
    readers.retain(|(_, files)| files.iter().any(|file| file == public));
    let (app, files) = readers.first()?;

    let stronger = files.iter().take_while(|file| *file != public);
    let mut candidates: Vec<String> = stronger.cloned().collect();
    candidates.reverse();
    let mode = app
        .framework
        .map_or("development", |framework| framework.default_mode.as_str());
    let beside = public.rsplit_once('/').map_or("", |(folder, _)| folder);
    for folder in [app.dir.as_str(), beside] {
        let names = [".env.local".to_owned(), format!(".env.{mode}.local")];
        let new = names.iter().map(|name| join(folder, name));
        candidates.extend(new.filter(|path| workspace.env_file(path).is_none()));
    }
    let wins = |path: &String| {
        let with_file = repository.outline_with(path);
        readers.iter().all(|(app, _)| {
            let loaded = paths(&with_file, app);
            let at = |path: &str| loaded.iter().position(|file| file == path);
            matches!((at(path), at(public)), (Some(new), Some(old)) if new < old)
        })
    };
    let mut candidates = candidates.into_iter();
    candidates.find(|path| wins(path) && !is_public(repository, path))
}

/// Where a variable goes that no file has: of the files that are not in git, into the one that the
/// others win over.
fn place_of_new(
    repository: &Repository<'_>,
    app: Option<&App>,
    folder: &str,
    loaded: &[Loaded],
) -> Place {
    let mut weakest = loaded.iter().rev();
    if let Some(known) = weakest.find(|it| it.place.file == it.file && !it.place.is_public) {
        return known.place.clone();
    }
    if let Ok(Some(job)) = repository.with_example(folder) {
        return job.place;
    }
    let elsewhere = app.and_then(App::file_elsewhere);
    let path = elsewhere.map_or_else(|| join(folder, ENV), str::to_owned);
    place_in(repository, app.as_slice(), &path)
}
