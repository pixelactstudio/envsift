//! Which env files `envsift setup` fills in.
//!
//! In a folder with an example file that is the one here. `--app` picks an app of the repository
//! and `--all` every folder with an example file; at the root of a repository with several of them
//! the person picks. The file to write is the one the app really loads, which several apps may
//! share. Without any example file, the code of an app says which variables there are.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{EnvFile, canonical, environment_of, main_example};
use envsift_core::inventory::label;
use envsift_core::loader::Loader;
use envsift_core::parser::{Document, parse};
use envsift_core::quote::quote_name;
use envsift_core::schema::{self, Schema};
use envsift_core::suggest::suggestions;
use envsift_core::workspace::{App, AppEnvFile, LoadReason, Workspace};
use zeroize::Zeroizing;

use super::SetupArgs;
use super::code::Code;
use super::files::{AppFiles, Place, place_in};
use super::template::{
    EXAMPLE_FILE, MAX_LISTED, SCHEMA_FILE, Template, no_example, other_examples, without_ending,
};
use crate::commands::Context;
use crate::error::CliError;
use crate::share::files::{read_optional, real, relative, resolve};
use crate::share::gitignore::is_in_git;
use crate::share::prompt::choose;
use crate::share::select::matches;
use crate::ui::{self, plural, prompt};

/// The file `setup` writes when nothing says otherwise.
pub(super) const ENV: &str = ".env";

/// Env files for a developer's machine. The example file of another one, such as
/// `.env.docker.example`, is only filled in when somebody names it.
const LOCAL_FILES: &[&str] = &[
    ENV,
    ".dev.vars",
    ".env.dev",
    ".env.development",
    ".env.development.local",
    ".env.local",
];

/// Files that are loaded over `.env` on a developer's machine, the strongest first.
const OVERRIDES: &[&str] = &[".env.development.local", ".env.local", ".env.development"];

/// Folders whose example files are not for an app that people set up.
const NOT_APPS: &[&str] = &[
    "__tests__",
    "e2e",
    "example",
    "example-apps",
    "examples",
    "fixtures",
    "test",
    "testdata",
    "tests",
];

/// Room for the marks in front of a row and the longest [`Job::status`].
const STATUS_WIDTH: usize = 40;

/// One env file to fill in.
pub struct Job {
    /// Names of the apps as `--app` takes them. Empty for the folder the command runs in.
    pub apps: Vec<String>,
    /// The example file and the file to write.
    pub template: Template,
    /// What there is to know about the file to write.
    pub place: Place,
    /// Folder that file names are shown relative to.
    pub base: PathBuf,
    /// Folder with the `.gitignore` that keeps the file out of git.
    pub repository: PathBuf,
    /// Env files that are loaded together, the strongest first. The file to write is one of them.
    pub loaded: Vec<PathBuf>,
    /// Env files of the other apps.
    pub others: Vec<PathBuf>,
    /// Env files with values that everybody can read, because they are examples or in git.
    pub public: Vec<PathBuf>,
    /// Folders with the code that reads the values.
    pub code: Vec<PathBuf>,
    /// Folders in there with code of other apps.
    pub skipped: Vec<PathBuf>,
    /// Folders that may have compose files.
    pub services: Vec<PathBuf>,
    /// Whether the example is for other apps too, so that only what the code reads counts.
    pub only_read: bool,
    /// What reads the file. dotenv when nothing says so.
    pub loader: Loader,
    /// Whether everything that the code reads belongs in the example.
    pub lists_code: bool,
    /// The app, when it is only one, as `envsift fix --app` takes it.
    pub only_app: Option<String>,
    /// The code, when picking the job took a look at it already.
    pub scanned: Option<Code>,
}

/// What to set up.
pub struct Picked {
    /// The files, in the order to go through them.
    pub jobs: Vec<Job>,
    /// Names of other apps that have no env file yet.
    pub more: Vec<String>,
}

impl Job {
    /// The command that sets up the same file again. `None` when a name in it is not safe to
    /// copy.
    pub fn command(&self, ctx: &Context, args: &SetupArgs) -> Option<String> {
        let mut command = base_command(ctx, "setup")?;
        if let Some(example) = &args.example {
            command = format!("{command} {}", quote_path(example)?);
        }
        if !self.apps.is_empty() {
            command = format!("{command} --app {}", quote_name(&self.apps.join(","))?);
        }
        if let Some(out) = &args.out {
            command = format!("{command} --out {}", quote_path(out)?);
        }
        Some(command)
    }

    /// `12 variables, not set up yet` or `10 of 12 set`.
    fn status(&self) -> String {
        let items = &self.template.schema.items;
        let text = read_optional(&self.template.target).ok().flatten();
        let Some(text) = text.map(Zeroizing::new) else {
            return format!("{}, not set up yet", plural(items.len(), "variable"));
        };
        let document = parse(&text);
        let is_set = |name: &str| {
            document
                .get(name)
                .is_some_and(|entry| !entry.value.is_empty())
        };
        let set = items.iter().filter(|item| is_set(&item.name)).count();
        format!("{set} of {} set", items.len())
    }

    /// The file to write, relative to the folder of the command.
    pub fn file(&self) -> String {
        relative(&self.base, &self.template.target)
    }
}

fn quote_path(path: &Path) -> Option<String> {
    quote_name(&path.display().to_string())
}

fn base_command(ctx: &Context, name: &str) -> Option<String> {
    if ctx.root == Path::new(".") {
        return Some(format!("envsift {name}"));
    }
    let root = quote_path(&ctx.root)?;
    Some(format!("envsift -C {root} {name}"))
}

/// The command that sets up every app.
pub fn all_command(ctx: &Context) -> Option<String> {
    let base = base_command(ctx, "setup")?;
    Some(format!("{base} --all"))
}

/// The command that adds the names that only the code has to the example file of a job.
pub fn fix_command(ctx: &Context, job: &Job) -> Option<String> {
    let base = base_command(ctx, "fix --only example")?;
    let Some(app) = job.only_app.as_ref().filter(|_| !job.apps.is_empty()) else {
        return Some(base);
    };
    Some(format!("{base} --app {}", quote_name(app)?))
}

/// Decides what to set up, and asks when that is not clear.
pub fn pick(ctx: &Context, args: &SetupArgs) -> Result<Picked, CliError> {
    if let Some(example) = &args.example {
        let job = named_example(ctx, args, example)?;
        return Ok(Picked {
            jobs: vec![job],
            more: Vec::new(),
        });
    }
    let repository = Repository::read(ctx, args)?;
    let mut picked = if args.all {
        let jobs = repository.all()?;
        Picked {
            jobs: if jobs.is_empty() {
                repository.without_example()?
            } else {
                jobs
            },
            more: Vec::new(),
        }
    } else if args.app.is_empty() {
        repository.here()?
    } else {
        let jobs: Result<Vec<Job>, CliError> =
            args.app.iter().map(|name| repository.app(name)).collect();
        Picked {
            jobs: joined(jobs?),
            more: Vec::new(),
        }
    };
    if args.out.is_some() && picked.jobs.len() > 1 {
        return Err(CliError::Usage(
            "`--out` names one file, but there are several to write".into(),
        )
        .next_step("pick one app with `--app`"));
    }
    let has_match = |job: &Job| {
        let items = &job.template.schema.items;
        items
            .iter()
            .any(|item| args.only.iter().any(|only| matches(only, &item.name)))
    };
    if picked.jobs.len() > 1 && picked.jobs.iter().any(has_match) {
        picked.jobs.retain(has_match);
    }
    repository.add_others(&mut picked.jobs);
    Ok(picked)
}

/// The example file that the person names.
fn named_example(ctx: &Context, args: &SetupArgs, path: &Path) -> Result<Job, CliError> {
    let name = path.display().to_string();
    let source = resolve(ctx, path);
    if !source.exists() {
        return Err(CliError::Usage(format!("{name} does not exist")));
    }
    let out = args.out.as_deref().map(|out| resolve(ctx, out));
    let target = out.or_else(|| without_ending(&source)).ok_or_else(|| {
        CliError::Usage(format!("{name} does not end in .example"))
            .next_step("say which file to write with `--out`")
    })?;
    let place = Place {
        is_public: args.out.is_none() && is_in_git(&target),
        ..Place::private(target.clone())
    };
    Ok(Job {
        apps: Vec::new(),
        place,
        loaded: with_overrides(&target, Vec::new()),
        template: Template::read(&ctx.root, target, &[(name, source)])?,
        base: ctx.root.clone(),
        repository: ctx.root.clone(),
        others: Vec::new(),
        public: Vec::new(),
        code: vec![ctx.root.clone()],
        skipped: Vec::new(),
        services: vec![ctx.root.clone()],
        only_read: false,
        loader: Loader::Dotenv,
        lists_code: false,
        only_app: None,
        scanned: None,
    })
}

/// Apps that share an env file are set up together.
fn joined(jobs: Vec<Job>) -> Vec<Job> {
    let mut joined: Vec<Job> = Vec::new();
    for job in jobs {
        let same = |known: &&mut Job| {
            known.template.target == job.template.target && known.template.name == job.template.name
        };
        let Some(known) = joined.iter_mut().find(same) else {
            joined.push(job);
            continue;
        };
        for (known, new) in [
            (&mut known.code, job.code),
            (&mut known.services, job.services),
            (&mut known.skipped, job.skipped),
        ] {
            for folder in new {
                if !known.contains(&folder) {
                    known.push(folder);
                }
            }
        }
        for app in job.apps {
            if !known.apps.contains(&app) {
                known.apps.push(app);
            }
        }
        known.only_read &= job.only_read;
        known.only_app = None;
    }
    joined
}

/// `target` and the files next to it that win over it, in front of the files known already.
fn with_overrides(target: &Path, mut loaded: Vec<PathBuf>) -> Vec<PathBuf> {
    if !loaded.iter().any(|path| path == target) {
        loaded.insert(0, target.to_path_buf());
    }
    if target.file_name().is_some_and(|name| name == ENV) {
        for name in OVERRIDES.iter().rev() {
            let path = target.with_file_name(name);
            if !loaded.contains(&path) {
                loaded.insert(0, path);
            }
        }
    }
    loaded
}

/// The env file a template stands for, when it is one for a developer's machine.
fn local_name(example: &str) -> Option<&'static str> {
    let name = without_ending(Path::new(example))?;
    LOCAL_FILES
        .iter()
        .copied()
        .find(|known| Path::new(known) == name)
}

pub(super) fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// The env files `app` loads, when `path` is one of them.
fn loaded_by(workspace: &Workspace, app: &App, path: &str) -> Option<Vec<String>> {
    let is_it = |file: &AppEnvFile| file.path == path || file.real_path() == path;
    let mut loaded = workspace.env_files_of(app, None);
    if !loaded.iter().any(is_it) {
        // `dotenv -- turbo dev` in the root package hands its file to every app.
        let root = workspace.env_files_of(workspace.apps.first()?, None);
        let is_shared =
            |file: &AppEnvFile| is_it(file) && matches!(file.reason, LoadReason::Script { .. });
        loaded.push(root.into_iter().find(is_shared)?);
    }
    let real = loaded.iter().map(|file| file.real_path().to_owned());
    Some(real.collect())
}

/// Characters in the longest text.
fn widest<'a>(texts: impl Iterator<Item = &'a String>) -> usize {
    let lengths = texts.map(|text| text.chars().count());
    lengths.max().unwrap_or_default()
}

/// The apps of the repository around the folder of the command.
pub(super) struct Repository<'a> {
    ctx: &'a Context,
    args: &'a SetupArgs,
    pub(super) workspace: Workspace,
    /// The same without the content of the env files, which makes it quick to copy.
    outline: Workspace,
    /// Folder of the command, relative to the root of the repository.
    pub(super) here: String,
}

impl<'a> Repository<'a> {
    pub(super) fn read(ctx: &'a Context, args: &'a SetupArgs) -> Result<Self, CliError> {
        let workspace =
            Workspace::discover(&ctx.root).map_err(|error| CliError::Usage(error.to_string()))?;
        Ok(Self::of(ctx, args, workspace))
    }

    /// A repository that was read already.
    pub(super) fn of(ctx: &'a Context, args: &'a SetupArgs, workspace: Workspace) -> Self {
        let mut outline = workspace.clone();
        for file in &mut outline.env_files {
            file.document = Document::default();
        }
        Self {
            here: relative(&canonical(&workspace.root), &canonical(&ctx.root)),
            ctx,
            args,
            workspace,
            outline,
        }
    }

    pub(super) fn path(&self, relative: &str) -> PathBuf {
        if relative.is_empty() {
            self.workspace.root.clone()
        } else {
            self.workspace.root.join(relative)
        }
    }

    /// What to set up without `--app`.
    fn here(&self) -> Result<Picked, CliError> {
        let app = self.workspace.app_at(&self.ctx.root);
        let job = if let Some(example) = self.example_in(&self.here) {
            Some(self.place(example)?)
        } else if let Some(example) = app.and_then(|app| self.example_for(app)) {
            app.map(|app| self.job_for(app, example)).transpose()?
        } else if let Some(app) = app.filter(|app| app.is_app && !app.dir.is_empty()) {
            // Inside an app the answer is never another app, as with `--app`.
            Some(self.app(&self.name_of(&app.dir))?)
        } else {
            None
        };
        let mut all = self.all()?;
        if job.is_none() && all.is_empty() {
            all = self.without_example()?;
        }
        if let [only] = all.as_mut_slice() {
            // The same command finds it again without a name.
            only.apps.clear();
        }
        if let Some(mut job) = job {
            job.apps.clear();
            all.retain(|other| {
                let target = &other.template.target;
                self.here.is_empty() && *target != job.template.target && !target.exists()
            });
            return Ok(Picked {
                jobs: vec![job],
                more: all.into_iter().flat_map(|job| job.apps).collect(),
            });
        }
        let jobs = if all.len() == 1 {
            all
        } else {
            self.choose(all)?
        };
        Ok(Picked {
            jobs,
            more: Vec::new(),
        })
    }

    /// Every folder with an example file.
    fn all(&self) -> Result<Vec<Job>, CliError> {
        let folders: BTreeSet<&str> = self
            .workspace
            .env_files
            .iter()
            .filter(|file| file.is_example())
            .map(EnvFile::directory)
            .filter(|folder| !folder.split('/').any(|part| NOT_APPS.contains(&part)))
            .collect();
        let jobs: Result<Vec<Job>, CliError> = folders
            .into_iter()
            .filter_map(|folder| self.example_in(folder))
            .map(|example| self.place(example))
            .collect();
        Ok(joined(jobs?))
    }

    /// The app that `--app` names.
    pub(super) fn app(&self, name: &str) -> Result<Job, CliError> {
        let Some(folder) = self.folder(name) else {
            return Err(self.unknown(name));
        };
        if let Some(job) = self.with_example(&folder)? {
            return Ok(job);
        }
        let app = self.workspace.apps.iter().find(|app| app.dir == folder);
        let job = app.map(|app| self.job_of_code(app)).transpose()?;
        job.flatten().ok_or_else(|| {
            CliError::Usage(format!("{name} has no example file"))
                .why("its code reads no variables that you have to set")
                .next_step("it needs no env file")
        })
    }

    /// How to fill in the example file for a folder. `None` when it has none.
    pub(super) fn with_example(&self, folder: &str) -> Result<Option<Job>, CliError> {
        let app = self.workspace.apps.iter().find(|app| app.dir == folder);
        let example = match app {
            // Whoever names an app means it, whatever its example file is called.
            Some(app) => self.example_for(app).or_else(|| self.any_example_of(app)),
            None => self.example_in(folder),
        };
        let Some(example) = example else {
            return Ok(None);
        };
        let job = match app {
            Some(app) => self.job_for(app, example),
            None => self.place(example),
        };
        job.map(Some)
    }

    /// The apps of a repository without an example file: the one around the folder of the command,
    /// else all that read variables.
    fn without_example(&self) -> Result<Vec<Job>, CliError> {
        let others = other_examples(self.ctx);
        let mut jobs = Vec::new();
        if others.is_empty() {
            let here = self.workspace.app_at(&self.ctx.root);
            let apps = self.workspace.apps.iter();
            let is_wanted = |app: &&App| here.map_or(app.is_app, |here| here.dir == app.dir);
            for app in apps.filter(is_wanted) {
                jobs.extend(self.job_of_code(app)?);
            }
        }
        if jobs.is_empty() {
            return Err(no_example(self.ctx, &others));
        }
        Ok(jobs)
    }

    /// How to set up an app without an example file. `None` when its code reads no variables.
    fn job_of_code(&self, app: &App) -> Result<Option<Job>, CliError> {
        let place = self.named_place();
        let place = place.unwrap_or_else(|| AppFiles::in_folder(self, &app.dir).new_place());
        let loaded = self.workspace.env_files_of(app, None);
        let loaded = loaded.iter().map(|file| self.path(file.real_path()));
        let base = self.path(&self.here);
        let example = self.path(&join(&app.dir, EXAMPLE_FILE));
        let template = Template {
            name: relative(&base, &example),
            target: place.file.clone(),
            schema: Schema::default(),
            warnings: Vec::new(),
            is_from_code: true,
        };
        let mut job = self.job_with(template, place, loaded.collect(), &app.dir, &[app]);
        let code = Code::read(&job)?;
        let names: Vec<String> = code.reads().keys().map(|it| format!("{it}=")).collect();
        job.template.schema = schema::parse(&names.join("\n"));
        job.scanned = Some(code);
        Ok((!names.is_empty()).then_some(job))
    }

    /// The file that `--out` names. It is the one to write, whatever there is to say about it.
    fn named_place(&self) -> Option<Place> {
        let out = self.args.out.as_ref()?;
        Some(Place::private(real(&self.path(&self.here).join(out))))
    }

    /// The folder `--app` means: one of an app, or one with an example file.
    pub(super) fn folder(&self, name: &str) -> Option<String> {
        if let Some(app) = self.workspace.app(name) {
            return Some(app.dir.clone());
        }
        let name = name.trim_start_matches("./").trim_end_matches('/');
        let suffix = format!("/{name}");
        self.workspace
            .env_files
            .iter()
            .filter(|file| file.is_example())
            .map(EnvFile::directory)
            .find(|folder| *folder == name || folder.ends_with(&suffix))
            .map(str::to_owned)
    }

    /// The shortest name for a folder that `--app` understands.
    fn name_of(&self, folder: &str) -> String {
        let last = folder.rsplit('/').next().unwrap_or(folder);
        match last {
            "" => ".".to_owned(),
            last if self.folder(last).as_deref() == Some(folder) => last.to_owned(),
            _ => folder.to_owned(),
        }
    }

    /// The best example file in a folder.
    fn example_in(&self, folder: &str) -> Option<&EnvFile> {
        main_example(self.workspace.env_files.iter().filter(|file| {
            file.directory() == folder && !file.is_link() && local_name(file.file_name()).is_some()
        }))
    }

    /// The example file for an app: its own, else the closest one above it.
    fn example_for(&self, app: &App) -> Option<&EnvFile> {
        Path::new(&app.dir)
            .ancestors()
            .filter_map(Path::to_str)
            .find_map(|folder| self.example_in(folder))
    }

    /// The example file in the folder of an app, also one that is not for a developer's machine.
    fn any_example_of(&self, app: &App) -> Option<&EnvFile> {
        let example = self.workspace.env_file(app.example.as_deref()?)?;
        (example.directory() == app.dir).then_some(example)
    }

    fn job_for(&self, app: &App, example: &EnvFile) -> Result<Job, CliError> {
        // The code of a library runs in the apps that use it, with their values, and the root of
        // a repository stands for everything that has no example file of its own.
        if !app.is_app {
            return self.place(example);
        }
        self.job(example, &app.dir, &[app])
    }

    /// Everything that an example file is for.
    fn place(&self, example: &EnvFile) -> Result<Job, CliError> {
        let is_for = |app: &&App| {
            let found = self.example_for(app);
            found.is_some_and(|found| found.path == example.path)
        };
        let apps: Vec<&App> = self.workspace.apps.iter().filter(is_for).collect();
        self.job(example, example.directory(), &apps)
    }

    /// How to fill in the env file of `apps`, which have their code in `folder` or below.
    fn job(&self, example: &EnvFile, folder: &str, apps: &[&App]) -> Result<Job, CliError> {
        let home = example.directory();
        let own = local_name(example.file_name()).unwrap_or(ENV);
        let candidates = [join(home, own), join(home, ENV), join(folder, ENV)];
        let elsewhere = apps.iter().filter_map(|app| app.file_elsewhere());
        let elsewhere = elsewhere.map(str::to_owned);
        let found = candidates.into_iter().chain(elsewhere).find_map(|path| {
            let workspace = self.outline_with(&path);
            let loaded = apps
                .iter()
                .find_map(|app| loaded_by(&workspace, app, &path))?;
            Some((path, loaded))
        });
        let (file, loaded) = found.unwrap_or_else(|| {
            // `.env.dev` is only a name for the example here; most loaders want `.env`.
            let is_dev = matches!(own, ".env.dev" | ".env.development");
            let name = if home == folder && !is_dev { own } else { ENV };
            (join(folder, name), Vec::new())
        });
        let read_by = apps.iter().find_map(|app| app.loader(&file));
        let mut only_read = file.rsplit_once('/').map_or("", |(folder, _)| folder) != home;
        let link = self.workspace.env_file(&file);
        let link = link.and_then(|file| file.link_to.clone());
        let place = self.named_place();
        let place = place.unwrap_or_else(|| place_in(self, apps, &link.unwrap_or(file)));
        // A private file that an app has over the shared one is its own.
        let is_beside = place.file.parent().is_some_and(|it| it == self.path(home));
        only_read |= place.instead_of.is_some() && !is_beside;
        let loaded: Vec<PathBuf> = loaded
            .iter()
            .filter(|path| **path != example.path)
            .map(|path| self.path(path))
            .collect();

        let base = self.path(&self.here);
        let mut sources = vec![self.path(&example.path)];
        let schema = self.path(&join(home, SCHEMA_FILE));
        if schema.is_file() && !sources.contains(&schema) {
            sources.push(schema);
        }
        let sources: Vec<(String, PathBuf)> = sources
            .into_iter()
            .map(|path| (relative(&base, &path), path))
            .collect();
        let template = Template::read(&base, place.file.clone(), &sources)?;
        Ok(Job {
            only_read,
            lists_code: local_name(example.file_name()).is_some(),
            loader: read_by.unwrap_or(Loader::Dotenv),
            ..self.job_with(template, place, loaded, folder, apps)
        })
    }

    /// A job for `apps`, which have their code in `folder` or below.
    fn job_with(
        &self,
        template: Template,
        place: Place,
        loaded: Vec<PathBuf>,
        folder: &str,
        apps: &[&App],
    ) -> Job {
        let base = self.path(&self.here);
        let target = &template.target;
        let file = relative(&self.workspace.root, target);
        let read_by = apps.iter().find_map(|app| app.loader(&file));
        let mut code = vec![folder];
        let used = apps.iter().flat_map(|app| &app.uses).map(String::as_str);
        let used: BTreeSet<&str> = used.collect();
        code.extend(
            used.iter()
                .filter(|used| !Path::new(used).starts_with(folder)),
        );
        let skipped = self.workspace.apps.iter().filter(|other| {
            other.dir != folder
                && Path::new(&other.dir).starts_with(folder)
                && !used.contains(other.dir.as_str())
                && !apps.iter().any(|app| app.dir == other.dir)
        });
        let skipped = skipped.map(|other| self.path(&other.dir)).collect();
        let mut services = vec![
            target
                .parent()
                .map_or_else(|| base.clone(), Path::to_path_buf),
            self.path(folder),
            base.clone(),
            self.workspace.root.clone(),
        ];
        let mut seen = BTreeSet::new();
        services.retain(|folder| seen.insert(folder.clone()));
        Job {
            apps: vec![self.name_of(folder)],
            loaded: with_overrides(target, loaded),
            only_read: false,
            lists_code: true,
            only_app: match apps {
                [app] => Some(label(app).to_owned()),
                _ => None,
            },
            scanned: None,
            template,
            place,
            base,
            repository: self.workspace.root.clone(),
            others: Vec::new(),
            public: Vec::new(),
            code: code.into_iter().map(|folder| self.path(folder)).collect(),
            skipped,
            services,
            loader: read_by.unwrap_or(Loader::Dotenv),
        }
    }

    /// The repository as it is when there is an env file at `path`.
    pub(super) fn outline_with(&self, path: &str) -> Workspace {
        let mut workspace = self.outline.clone();
        let files = &mut workspace.env_files;
        if let Err(at) = files.binary_search_by(|file| file.path.as_str().cmp(path)) {
            let name = path.rsplit('/').next().unwrap_or(path);
            let missing = EnvFile {
                path: path.to_owned(),
                environment: environment_of(name),
                link_to: None,
                document: Document::default(),
                gitignored: false,
                tracked: false,
            };
            files.insert(at, missing);
        }
        workspace
    }

    /// Lets every job know the env files of the other apps, also the ones that come first now.
    fn add_others(&self, jobs: &mut [Job]) {
        let (public, private): (Vec<&EnvFile>, Vec<&EnvFile>) = self
            .workspace
            .env_files
            .iter()
            .filter(|file| !file.is_link())
            .partition(|file| file.is_example() || file.tracked);
        let public: Vec<PathBuf> = public.iter().map(|file| self.path(&file.path)).collect();
        let loaded: BTreeSet<&str> = self
            .workspace
            .apps
            .iter()
            .flat_map(|app| &app.env_files)
            .map(AppEnvFile::real_path)
            .collect();
        let mut known: BTreeSet<PathBuf> = private
            .iter()
            .filter(|file| loaded.contains(file.path.as_str()))
            .map(|file| self.path(&file.path))
            .collect();
        known.extend(jobs.iter().map(|job| job.template.target.clone()));
        for job in jobs {
            let is_other = |path: &&PathBuf| !job.loaded.contains(path);
            job.others = known.iter().filter(is_other).cloned().collect();
            job.public.clone_from(&public);
        }
    }

    /// Lets the person pick from several.
    fn choose(&self, jobs: Vec<Job>) -> Result<Vec<Job>, CliError> {
        if self.args.yes || !prompt::interactive() {
            let count = plural(jobs.len(), "env file");
            let error = CliError::Usage(format!("there are {count} to set up here"));
            return Err(error.next_step(self.commands(&jobs)));
        }
        let rows: Vec<(String, String)> = jobs
            .iter()
            .map(|job| (job.apps.join(", "), job.file()))
            .collect();
        let name_width = widest(rows.iter().map(|(name, _)| name));
        let file_width = widest(rows.iter().map(|(_, file)| file));
        // A row that is too long goes on in the next line, which is hard to read.
        let has_room = name_width + file_width + STATUS_WIDTH <= ui::stderr_width();
        let options: Vec<String> = rows
            .iter()
            .zip(&jobs)
            .map(|((name, file), job)| {
                let file = if has_room { file.as_str() } else { "" };
                let file_width = if has_room { file_width + 2 } else { 0 };
                let status = job.status();
                format!("{name:<name_width$}  {file:<file_width$}{status}")
            })
            .collect();
        let picked = choose("Which ones do you want to set up?", options)?;
        Ok(jobs
            .into_iter()
            .enumerate()
            .filter(|(at, _)| picked.contains(at))
            .map(|(_, job)| job)
            .collect())
    }

    /// One command per app, for people and scripts that have to be told.
    fn commands(&self, jobs: &[Job]) -> String {
        let Some(base) = base_command(self.ctx, "setup") else {
            return "pick them with `--app` or take `--all`".to_owned();
        };
        let all = format!("`{base} --all`");
        let apps = jobs.iter().take(MAX_LISTED).filter_map(|job| {
            let apps = quote_name(&job.apps.join(","))?;
            Some(format!("`{base} --app {apps}`"))
        });
        let mut lines: Vec<String> = std::iter::once(all).chain(apps).collect();
        if jobs.len() > MAX_LISTED {
            lines.push(format!("and {} more", jobs.len() - MAX_LISTED));
        }
        format!("run one of these:\n{}", lines.join("\n"))
    }

    pub(super) fn unknown(&self, name: &str) -> CliError {
        let error = CliError::Usage(format!("there is no app {name} in this repository"));
        let names = self.workspace.apps.iter().map(|app| self.name_of(&app.dir));
        let names: BTreeSet<String> = names.collect();
        let close = suggestions(name, names.iter().map(String::as_str), 3);
        if !close.is_empty() {
            return error.next_step(format!("did you mean `{}`?", close.join("` or `")));
        }
        if names.is_empty() {
            return error.next_step("name a folder with an example file");
        }
        let known: Vec<&str> = names.iter().map(String::as_str).take(MAX_LISTED).collect();
        let more = match names.len().saturating_sub(MAX_LISTED) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        error.next_step(format!("the apps are {}{more}", known.join(", ")))
    }
}
