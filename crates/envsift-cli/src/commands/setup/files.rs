//! Where a value for an app goes: into the env file that the app takes it from.
//!
//! An app loads several env files, and the first one that has a name wins, so a new value in
//! another one has no effect. `envsift why` shows the same order. Files that everybody can read,
//! because they are in git, get no values unless a person wants that.

use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{EnvFile, environment_of};
use envsift_core::parser::Document;
use envsift_core::workspace::{App, has_project};

use super::SetupArgs;
use super::apps::{ENV, Repository, join};
use crate::commands::Context;
use crate::error::CliError;
use crate::share::files::resolve;
use crate::ui::Spinner;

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
    fn private(file: PathBuf) -> Self {
        Self {
            file,
            is_public: false,
            instead_of: None,
        }
    }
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
            .enumerate()
            .map(|(at, file)| {
                let path = repository.path(&file.path);
                let other = is_public(file).then(|| {
                    let mut stronger = files[..at].iter().rev();
                    let known = stronger.find(|file| !is_public(file));
                    known
                        .map(|file| file.path.clone())
                        .or_else(|| new_file_over(repository, app?, &file.path))
                });
                let place = match other {
                    None => Place::private(path.clone()),
                    Some(None) => Place {
                        is_public: true,
                        ..Place::private(path.clone())
                    },
                    Some(Some(other)) => Place {
                        instead_of: Some(path.clone()),
                        ..Place::private(repository.path(&other))
                    },
                };
                Loaded {
                    file: path,
                    document: file.document.clone(),
                    place,
                }
            })
            .collect();
        Self {
            root: workspace.root.clone(),
            new: place_of_new(repository, folder, &loaded),
            loaded,
            is_named: false,
        }
    }

    /// The file for a variable that no file has.
    pub(super) fn new_file(&self) -> &Path {
        &self.new.file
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

fn is_public(file: &EnvFile) -> bool {
    file.tracked || environment_of(file.file_name()) == "example"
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

/// An env file that does not exist yet and that `app` would load over `public`.
fn new_file_over(repository: &Repository<'_>, app: &App, public: &str) -> Option<String> {
    let mode = app
        .framework
        .map_or("development", |framework| framework.default_mode.as_str());
    let names = [".env.local".to_owned(), format!(".env.{mode}.local")];
    let mut paths = names.iter().map(|name| join(&app.dir, name));
    paths.find(|path| {
        let with_file = repository.outline_with(path);
        let loaded = with_file.env_files_of(app, None);
        let at = |path: &str| loaded.iter().position(|file| file.real_path() == path);
        let is_new = repository.workspace.env_file(path).is_none();
        is_new && matches!((at(path), at(public)), (Some(new), Some(old)) if new < old)
    })
}

/// Where a variable goes that no file has: of the files that are not in git, into the one that the
/// others win over.
fn place_of_new(repository: &Repository<'_>, folder: &str, loaded: &[Loaded]) -> Place {
    let mut weakest = loaded.iter().rev();
    if let Some(known) = weakest.find(|it| it.place.file == it.file && !it.place.is_public) {
        return known.place.clone();
    }
    let file = match repository.with_example(folder) {
        Ok(Some(job)) => job.template.target,
        _ => repository.path(&join(folder, ENV)),
    };
    let known = loaded.iter().find(|loaded| loaded.file == file);
    known.map_or_else(|| Place::private(file.clone()), |known| known.place.clone())
}
