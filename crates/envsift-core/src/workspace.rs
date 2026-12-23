//! The apps of a repository and the env files each one really loads.
//!
//! [`Workspace::discover`] starts anywhere inside a repository. It finds every app and package,
//! and collects the env files an app gets from its framework, from code
//! (`dotenv.config({ path: "../../.env" })`), from scripts (`dotenv -e ../.env -- next dev`,
//! `node --env-file`) and from `env_file:` in compose files.

mod loads;
mod packages;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::Serialize;

use self::loads::{Hint, Load, Target};
use crate::envfiles::{self, EnvFile, EnvFilesError, canonical, is_home_or_top, repository_of};
use crate::frameworks::{Framework, framework, frameworks};
use crate::loader::{self, Loaded, Loader, Shell, Values};
use crate::parser::{Document, Entry};
use crate::scanner::{MAX_FILE_BYTES, ScanOptions, Unreadable};
use crate::tree::{self, Code, relative_path};

/// The tool that ties the packages of a repository together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceKind {
    /// `turbo.json`
    Turborepo,
    /// `nx.json`
    Nx,
    /// `packages:` in `pnpm-workspace.yaml`
    Pnpm,
    /// `workspaces` in `package.json`
    Npm,
    /// The same with a `yarn.lock`
    Yarn,
    /// The same with a `bun.lock`
    Bun,
    /// `[workspace]` in `Cargo.toml`
    Cargo,
    /// `go.work`
    Go,
    /// `[tool.uv.workspace]` in `pyproject.toml`
    Uv,
}

/// A repository, its apps and its env files.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// The repository root, or the workspace root when there is no repository.
    pub root: PathBuf,
    /// The workspace tool, if any.
    pub kind: Option<WorkspaceKind>,
    /// Every app and package, sorted by folder. The root comes first and is always there.
    pub apps: Vec<App>,
    /// Every env file of the repository, sorted by path. Holds values.
    pub env_files: Vec<EnvFile>,
    /// Env files that could not be read (too large or no read permission).
    pub not_read_env_files: Vec<Unreadable>,
}

/// One app or library.
#[derive(Debug, Clone)]
pub struct App {
    /// Package name, else the folder name.
    pub name: String,
    /// Folder relative to the root, `""` for the root itself.
    pub dir: String,
    /// The framework that decides which env files are loaded, else one that loads none itself,
    /// such as Angular. Then the app counts as one that reads `.env`.
    pub framework: Option<&'static Framework>,
    /// Whether this runs by itself. False for libraries, and for the root of a repository that
    /// only holds other packages.
    pub is_app: bool,
    /// Folders of the other packages in the repository this one depends on, also indirectly.
    /// Their code reads the env of this app.
    pub uses: Vec<String>,
    /// Every env file this app loads in the framework's default mode, highest precedence first.
    /// See [`Workspace::env_files_of`] for other modes.
    pub env_files: Vec<AppEnvFile>,
    /// The template that documents its variables: its own, else the closest one above it.
    pub example: Option<String>,
    frameworks: Vec<&'static Framework>,
    loads: Vec<Load>,
}

impl App {
    /// The library that reads the file at `path` for this app. `None` when nothing says which.
    pub fn loader(&self, path: &str) -> Option<Loader> {
        if file_name(path).starts_with(".dev.vars") {
            return Some(Loader::Dotenv);
        }
        let mut loads = self
            .loads
            .iter()
            .filter(|load| load.path == path)
            .peekable();
        let is_compose = |load: &Load| matches!(load.reason, LoadReason::Compose { .. });
        if !self.has_in_load_order(path) && loads.peek().is_some() && loads.all(is_compose) {
            return Some(Loader::Compose);
        }
        let own = self.framework.and_then(|framework| framework.loader);
        // Django has none of its own.
        let mut others = self.frameworks.iter().filter_map(|it| it.loader);
        own.or_else(|| others.find(|loader| *loader == Loader::PythonDotenv))
    }

    /// The env file outside its folder that the code of the app names, with
    /// `dotenv.config({ path: "../../.env" })`. The file does not have to exist. Nothing reads an
    /// env file in the folder then, unless [`Workspace::env_files_of`] has it.
    pub fn file_elsewhere(&self) -> Option<&str> {
        let mut loads = self.loads.iter().filter(|_| !self.loads_itself());
        loads
            .find(|load| load.elsewhere)
            .map(|load| load.path.as_str())
    }

    /// Whether the framework looks for env files without being asked, wherever the app runs.
    fn loads_itself(&self) -> bool {
        self.framework.is_some_and(|framework| {
            !framework.load_order.is_empty() && !LOADS_IN_CODE.contains(&framework.id.as_str())
        })
    }

    /// Whether the framework itself loads `path`, in any mode.
    fn has_in_load_order(&self, path: &str) -> bool {
        let name = file_name(path);
        let is_known = |file: &String| match file.split_once("{mode}") {
            Some((start, end)) => name.starts_with(start) && name.ends_with(end),
            None => name == file,
        };
        let framework = self.framework.filter(|_| join(&self.dir, name) == path);
        framework.is_some_and(|framework| framework.load_order.iter().any(is_known))
    }
}

/// An env file an app loads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppEnvFile {
    /// Path relative to the root, as the app opens it.
    pub path: String,
    /// Why the app loads it.
    pub reason: LoadReason,
    /// The real file when `path` is a link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_to: Option<String>,
}

impl AppEnvFile {
    /// Path of the file with the values: `path`, or what it links to.
    pub fn real_path(&self) -> &str {
        self.link_to.as_deref().unwrap_or(&self.path)
    }
}

/// Why an app loads an env file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum LoadReason {
    /// The load order of its framework.
    Framework,
    /// Code or a config file names it, for example `dotenv.config({ path })`.
    Code {
        /// The file that does, relative to the root.
        file: String,
    },
    /// A script passes it, for example `dotenv -e ../.env -- next dev` or `node --env-file`.
    Script {
        /// The `package.json` with the script, relative to the root.
        file: String,
        /// Name of the script.
        script: String,
    },
    /// `env_file:` of a compose service.
    Compose {
        /// The compose file, relative to the root.
        file: String,
        /// Name of the service.
        service: String,
    },
    /// The workspace tool loads it for every package (Nx).
    Workspace,
}

/// The assignment an app gets for a variable.
#[derive(Debug, Clone)]
pub struct AppVariable<'a> {
    /// The winning assignment. Holds the value.
    pub entry: &'a Entry,
    /// The file it is in.
    pub file: &'a EnvFile,
    /// Other files the app loads that set the variable too, but lose.
    pub overridden: Vec<&'a EnvFile>,
}

/// What `app` gets from env files, highest precedence first, each with its path relative to the
/// root. Without a known loader the values are read like dotenv does it.
pub fn load_in(app: Option<&App>, files: &[(&str, &Document)], shell: Shell<'_>) -> Loaded {
    let mut winners: BTreeMap<&str, Loader> = BTreeMap::new();
    let mut groups: BTreeMap<Loader, Vec<&Document>> = BTreeMap::new();
    for (path, document) in files {
        let loader = app.and_then(|app| app.loader(path));
        let loader = loader.unwrap_or(Loader::Dotenv);
        groups.entry(loader).or_default().push(document);
        for entry in &document.entries {
            winners.entry(&entry.key).or_insert(loader);
        }
    }
    let mut found = Loaded::default();
    for (loader, files) in groups {
        let mut own = loader::load(loader, &files, shell);
        let replaced = &mut own.replaced;
        own.values.retain(|name, value| {
            let wins = winners[name.as_str()] == loader;
            if !wins {
                replaced.push((name.clone(), std::mem::take(value)));
            }
            wins
        });
        found.add(own);
    }
    found
}

/// Frameworks and libraries that load an env file only when the code of the app or a compose file
/// asks for it.
const LOADS_IN_CODE: &[&str] = &[
    "django",
    "docker-compose",
    "dotenv-expand",
    "fastapi",
    "generic",
    "go-godotenv",
    "nestjs",
    "node-dotenv",
    "python-dotenv",
];

/// File names that say something about a package, besides env files.
static MARKERS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    let detected = frameworks()
        .iter()
        .flat_map(|framework| &framework.detect.files)
        .filter_map(|file| file.rsplit('/').next());
    let known = packages::MANIFESTS.iter().chain(packages::APP_FILES);
    detected.chain(known.copied()).collect()
});

/// What one walk over the repository finds.
#[derive(Debug, Default)]
struct Files {
    /// Paths of env files.
    env: Vec<String>,
    /// Paths of manifests, framework configs and other files that describe a package.
    known: BTreeSet<String>,
    /// Code and compose files that load env files.
    loaders: BTreeMap<String, Vec<Hint>>,
}

struct Found {
    path: String,
    is_env: bool,
    is_marker: bool,
    hints: Vec<Hint>,
}

impl Found {
    /// What the file at `path` says, or nothing when it does not matter here.
    fn read(path: &str, full: &Path) -> Option<Self> {
        let name = file_name(path);
        let found = Self {
            is_env: envfiles::is_env_file_name(name),
            is_marker: MARKERS.contains(name),
            hints: loads::hints(path, || read_small(full)),
            path: path.to_owned(),
        };
        (found.is_env || found.is_marker || !found.hints.is_empty()).then_some(found)
    }
}

impl Files {
    fn new(found: Vec<Found>) -> Self {
        let mut files = Self::default();
        for found in found {
            if !found.hints.is_empty() {
                files.loaders.insert(found.path.clone(), found.hints);
            }
            if found.is_marker {
                files.known.insert(found.path.clone());
            }
            if found.is_env {
                files.env.push(found.path);
            }
        }
        files
    }
}

impl Workspace {
    /// Finds the workspace around `start`, which may be any folder inside it.
    pub fn discover(start: &Path) -> Result<Self, EnvFilesError> {
        let root = root_of(start)?;
        let files = tree::walk_files(&root, &Found::read);
        Ok(Self::new(root, Files::new(files)))
    }

    /// The same, and the code of the repository, in one walk.
    pub(crate) fn discover_with_code(
        start: &Path,
        options: &ScanOptions,
    ) -> Result<(Self, Code), EnvFilesError> {
        let root = root_of(start)?;
        let (files, code) = tree::walk_all(&root, &Found::read, options);
        Ok((Self::new(root, Files::new(files)), code))
    }

    fn new(root: PathBuf, mut files: Files) -> Self {
        let (mut env_files, mut not_read) =
            envfiles::read_all(&root, std::mem::take(&mut files.env));
        let apps = packages::read(&root, &files, &env_files);
        let missed = missed_files(&root, &apps, &env_files);
        if !missed.is_empty() {
            let (mut missed, missed_not_read) = envfiles::read_all(&root, missed);
            not_read.extend(missed_not_read);
            // An app really loads these, so their values count, also in `urls.defaults`.
            for file in missed.iter_mut().filter(|file| file.is_example()) {
                "default".clone_into(&mut file.environment);
            }
            env_files.extend(missed);
            env_files.sort_by(|left, right| left.path.cmp(&right.path));
        }
        let mut workspace = Self {
            kind: workspace_kind(&root),
            root,
            apps,
            env_files,
            not_read_env_files: not_read,
        };
        let app_files: Vec<Vec<AppEnvFile>> = workspace
            .apps
            .iter()
            .map(|app| workspace.env_files_of(app, None))
            .collect();
        for (app, env_files) in workspace.apps.iter_mut().zip(app_files) {
            app.env_files = env_files;
        }
        workspace
    }

    /// The app with this folder or name. `web` also finds `apps/web` and `@acme/web`; when
    /// several match, apps come before libraries.
    pub fn app(&self, name_or_dir: &str) -> Option<&App> {
        let wanted = name_or_dir.replace('\\', "/");
        let wanted = wanted.trim_start_matches("./").trim_end_matches('/');
        let wanted = if wanted == "." { "" } else { wanted };
        let suffix = format!("/{wanted}");
        let find = |matches: &dyn Fn(&App) -> bool| {
            let found = self.apps.iter().filter(|app| matches(app));
            found.min_by_key(|app| !app.is_app)
        };
        find(&|app| app.dir == wanted)
            .or_else(|| find(&|app| app.name == wanted))
            .or_else(|| find(&|app| app.dir.ends_with(&suffix) || app.name.ends_with(&suffix)))
    }

    /// The app or package a file belongs to: the closest one above it.
    pub fn app_for_path(&self, path: &str) -> Option<&App> {
        let path = path.replace('\\', "/");
        let path = path.trim_start_matches("./");
        self.apps
            .iter()
            .filter(|app| contains(&app.dir, path))
            .max_by_key(|app| app.dir.len())
    }

    /// A folder on disk relative to the root, with `/` separators. `None` for the root itself and
    /// outside of it.
    pub fn relative(&self, folder: &Path) -> Option<String> {
        relative_path(&self.root, &canonical(folder))
    }

    /// The app around a folder on disk. `None` at the root of a repository with several apps,
    /// where commands look at all of them.
    pub fn app_at(&self, folder: &Path) -> Option<&App> {
        match self.relative(folder) {
            Some(path) => self
                .app_for_path(&path)
                .filter(|app| !app.dir.is_empty() || app.is_app),
            None => self.apps.first().filter(|_| self.apps.len() == 1),
        }
    }

    /// The env file at `path` (relative to the root).
    pub fn env_file(&self, path: &str) -> Option<&EnvFile> {
        let index = self
            .env_files
            .binary_search_by(|file| file.path.as_str().cmp(path));
        index.ok().map(|index| &self.env_files[index])
    }

    /// Whether the file at `path` only reaches containers, through `env_file` of a compose service.
    /// Their images can read names that no code in the repository has. The file does not have to
    /// exist.
    pub fn is_only_for_containers(&self, path: &str) -> bool {
        let loads = self.apps.iter().flat_map(|app| &app.loads);
        let (compose, others): (Vec<&Load>, Vec<&Load>) = loads
            .filter(|load| load.path == path)
            .partition(|load| matches!(load.reason, LoadReason::Compose { .. }));
        let is_in_load_order = |app: &App| {
            let framework = app.framework.or_else(|| framework("generic"));
            let files = framework.map(|it| it.files_for(&it.default_mode));
            let mut files = files.into_iter().flatten();
            files.any(|file| join(&app.dir, &file) == path)
        };
        !compose.is_empty() && others.is_empty() && !self.apps.iter().any(is_in_load_order)
    }

    /// Every env file `app` loads in `mode` (the framework's default when `None`), highest
    /// precedence first. Files that do not exist are left out.
    pub fn env_files_of(&self, app: &App, mode: Option<&str>) -> Vec<AppEnvFile> {
        let mut found = Vec::new();
        for load in app.loads.iter().filter(|load| load.first) {
            self.add_load(&mut found, app, load, mode);
        }
        let is_off = app.loads.iter().any(|load| load.target == Target::Nothing);
        let moved = |load: &&Load| load.target == Target::Folder { replaces: true };
        let mut folders: Vec<&str> = app
            .loads
            .iter()
            .filter(moved)
            .map(|load| load.path.as_str())
            .collect();
        if folders.is_empty() && !is_off {
            folders.push(&app.dir);
        }
        for folder in folders {
            self.add_load_order(&mut found, app, folder, mode, &LoadReason::Framework);
        }
        for load in app.loads.iter().filter(|load| !load.first) {
            self.add_load(&mut found, app, load, mode);
        }
        if !app.loads_itself() {
            order_like_compose(&mut found, app);
        }
        if self.kind == Some(WorkspaceKind::Nx) {
            for path in [".env.local", ".env"] {
                self.add_file(&mut found, path, &LoadReason::Workspace);
            }
        }
        found
    }

    /// The variables `app` gets from its env files in `mode`, sorted by name. Values are as
    /// written; see [`Workspace::values_of`].
    pub fn variables_of(&self, app: &App, mode: Option<&str>) -> Vec<AppVariable<'_>> {
        let mut variables: BTreeMap<&str, AppVariable<'_>> = BTreeMap::new();
        let files = self.env_files_of(app, mode);
        for file in files.iter().filter_map(|file| self.env_file(&file.path)) {
            for entry in file.document.unique_entries() {
                variables
                    .entry(entry.key.as_str())
                    .and_modify(|variable| variable.overridden.push(file))
                    .or_insert_with(|| AppVariable {
                        entry,
                        file,
                        overridden: Vec::new(),
                    });
            }
        }
        variables.into_values().collect()
    }

    /// Names and values as `app` gets them from its env files in `mode`: like
    /// [`Workspace::variables_of`], but read by the loader of the app, with references filled in.
    /// `shell` returns the value of a variable that is set in the shell.
    pub fn values_of(&self, app: &App, mode: Option<&str>, shell: Shell<'_>) -> Values {
        self.load_of(app, mode, shell).values
    }

    /// [`Workspace::values_of`], and what the values are made of.
    pub fn load_of(&self, app: &App, mode: Option<&str>, shell: Shell<'_>) -> Loaded {
        let files = self.env_files_of(app, mode);
        let files = files.iter().filter_map(|file| self.env_file(&file.path));
        let files = files.map(|file| (file.path.as_str(), &file.document));
        load_in(Some(app), &files.collect::<Vec<_>>(), shell)
    }

    fn add_load(&self, found: &mut Vec<AppEnvFile>, app: &App, load: &Load, mode: Option<&str>) {
        match load.target {
            Target::File => self.add_file(found, &load.path, &load.reason),
            Target::Upward => {
                let closest = ancestors(&load.path)
                    .map(|folder| join(folder, ".env"))
                    .find(|path| self.env_file(path).is_some());
                if let Some(path) = closest {
                    self.add_file(found, &path, &load.reason);
                }
            }
            Target::Folder { replaces: false } => {
                self.add_load_order(found, app, &load.path, mode, &load.reason);
            }
            Target::Folder { replaces: true } | Target::Nothing => {}
        }
    }

    fn add_load_order(
        &self,
        found: &mut Vec<AppEnvFile>,
        app: &App,
        folder: &str,
        mode: Option<&str>,
        reason: &LoadReason,
    ) {
        let loads_none = app.framework.is_none_or(|it| it.load_order.is_empty());
        let generic = framework("generic").filter(|_| loads_none);
        let detected = app.frameworks.iter().copied();
        // The folder is only a guess when nothing but the reason `Framework` leads there.
        let is_guess = *reason == LoadReason::Framework && app.file_elsewhere().is_some();
        let is_called = |framework: &Framework| LOADS_IN_CODE.contains(&framework.id.as_str());
        let frameworks = detected.chain(generic);
        for framework in frameworks.filter(|framework| !(is_guess && is_called(framework))) {
            let mode = mode.unwrap_or(&framework.default_mode);
            let paths = framework.files_for(mode);
            for (template, path) in framework.load_order.iter().zip(paths) {
                let path = join(folder, &path);
                let skipped = mode == "test" && framework.skip_in_test.contains(template);
                if skipped || self.env_file(&path).is_none() {
                    continue;
                }
                self.add_file(found, &path, reason);
                if framework.loads_alone(template) {
                    break;
                }
            }
        }
    }

    /// Adds a file that exists, once, also when a link leads to it.
    fn add_file(&self, found: &mut Vec<AppEnvFile>, path: &str, reason: &LoadReason) {
        let Some(file) = self.env_file(path) else {
            return;
        };
        let added = AppEnvFile {
            path: file.path.clone(),
            reason: reason.clone(),
            link_to: file.link_to.clone(),
        };
        let is_known = found
            .iter()
            .any(|known| known.real_path() == added.real_path());
        if !is_known {
            found.push(added);
        }
    }
}

/// Puts the files of `env_file` lists in the order of Compose, where a later file wins also over
/// `.env`. The container has their values before the app starts.
fn order_like_compose(found: &mut [AppEnvFile], app: &App) {
    let is_compose = |load: &&Load| matches!(load.reason, LoadReason::Compose { .. });
    let listed: Vec<&str> = app
        .loads
        .iter()
        .filter(is_compose)
        .map(|load| load.path.as_str())
        .collect();
    let rank = |file: &AppEnvFile| listed.iter().position(|path| *path == file.path);
    let places: Vec<usize> = (0..found.len())
        .filter(|at| rank(&found[*at]).is_some())
        .collect();
    let mut files: Vec<AppEnvFile> = places.iter().map(|at| found[*at].clone()).collect();
    files.sort_by_key(rank);
    for (at, file) in places.into_iter().zip(files) {
        found[at] = file;
    }
}

/// Files that scripts and compose files load as env files although their name says nothing, for
/// example `env_file: ./urls.defaults`.
fn missed_files(root: &Path, apps: &[App], env_files: &[EnvFile]) -> Vec<String> {
    let known: BTreeSet<&str> = env_files.iter().map(|file| file.path.as_str()).collect();
    let missed: BTreeSet<&str> = apps
        .iter()
        .flat_map(|app| &app.loads)
        .filter(|load| {
            matches!(
                load.reason,
                LoadReason::Script { .. } | LoadReason::Compose { .. }
            )
        })
        .map(|load| load.path.as_str())
        .filter(|path| !known.contains(path) && root.join(path).is_file())
        .collect();
    missed.into_iter().map(str::to_owned).collect()
}

/// The root of the workspace around `start`, which may be any folder inside it.
fn root_of(start: &Path) -> Result<PathBuf, EnvFilesError> {
    if !start.is_dir() {
        return Err(EnvFilesError::NotADirectory(start.to_path_buf()));
    }
    Ok(find_root(&canonical(start)))
}

/// The repository around `start`; without one, the highest workspace folder above it. Never
/// the home folder, which some people keep in git.
fn find_root(start: &Path) -> PathBuf {
    let is_fine = |folder: &Path| folder == start || !is_home_or_top(folder);
    let repository = repository_of(start);
    if repository != start && is_fine(repository) {
        return repository.to_path_buf();
    }
    if start.join(".git").exists() {
        return start.to_path_buf();
    }
    start
        .ancestors()
        .take_while(|folder| is_fine(folder))
        .filter(|folder| workspace_kind(folder).is_some())
        .last()
        .unwrap_or(start)
        .to_path_buf()
}

/// Whether `folder` belongs to a project: it or a folder above it is a repository or a package. The
/// home folder is none, also when it is in git. A command that people run anywhere asks this
/// first, because [`Workspace::discover`] reads everything below the folder.
pub fn has_project(folder: &Path) -> bool {
    let is_project = |folder: &Path| {
        let mut names = packages::MANIFESTS.iter();
        folder.join(".git").exists() || names.any(|name| folder.join(name).is_file())
    };
    canonical(folder)
        .ancestors()
        .take_while(|folder| !is_home_or_top(folder))
        .any(is_project)
}

fn workspace_kind(folder: &Path) -> Option<WorkspaceKind> {
    let has = |name: &str| folder.join(name).is_file();
    let read = |name: &str| read_small(&folder.join(name)).unwrap_or_default();
    let has_line = |name: &str, start: &str| read(name).lines().any(|line| line.starts_with(start));
    if has("turbo.json") || has("turbo.jsonc") {
        return Some(WorkspaceKind::Turborepo);
    }
    if has("nx.json") {
        return Some(WorkspaceKind::Nx);
    }
    if has_line("pnpm-workspace.yaml", "packages:") {
        return Some(WorkspaceKind::Pnpm);
    }
    let package: serde_json::Value =
        serde_json::from_str(&read("package.json")).unwrap_or_default();
    if package.get("workspaces").is_some() {
        return Some(if has("bun.lock") || has("bun.lockb") {
            WorkspaceKind::Bun
        } else if has("yarn.lock") {
            WorkspaceKind::Yarn
        } else {
            WorkspaceKind::Npm
        });
    }
    if has_line("Cargo.toml", "[workspace") {
        return Some(WorkspaceKind::Cargo);
    }
    if has("go.work") {
        return Some(WorkspaceKind::Go);
    }
    has_line("pyproject.toml", "[tool.uv.workspace").then_some(WorkspaceKind::Uv)
}

/// Text of a file that is not unreasonably large.
pub(crate) fn read_small(path: &Path) -> Option<String> {
    let is_small = fs::metadata(path).is_ok_and(|meta| meta.len() <= MAX_FILE_BYTES);
    let bytes = is_small.then(|| fs::read(path).ok()).flatten()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Folder of a relative path, `""` for the root.
pub(crate) fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// `folder`, the folder above it, and so on up to the root (`""`).
fn ancestors(folder: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(folder), |folder| {
        (!folder.is_empty()).then(|| folder_of(folder))
    })
}

/// Whether `path` is `folder` or below it. Both are relative to the root.
pub(crate) fn contains(folder: &str, path: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `path` as seen from `folder`, relative to the root. `path` stays inside the root.
pub(crate) fn join(folder: &str, path: &str) -> String {
    resolve(folder, path).unwrap_or_default()
}

/// The same for a path from the user's files: `None` when it leaves the root.
pub(crate) fn resolve(folder: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests;
