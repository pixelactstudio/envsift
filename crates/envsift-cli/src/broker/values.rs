//! Where the broker gets values from: team mode (preferred) or the project's `.env*` files, and
//! what has to stay out of the output of the commands that get them.
//!
//! Values stay in memory (zeroized on drop) and only ever reach a child process's environment.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{EnvFile, environment_of};
use envsift_core::loader::{Loaded, Loader};
use envsift_core::parser::{Document, is_env_name, parse};
use envsift_core::rules;
use envsift_core::scanner::Unreadable;
use envsift_core::scrub::{
    LOCAL_ENVIRONMENTS, Scrubber, Together, UNNAMED, is_secret_name, is_sensitive,
};
use envsift_core::shape::{Shape, ShapeKind, shape};
use envsift_core::workspace::{App, Workspace, load_in};
use envsift_crypto::identity::Identities;
use envsift_crypto::team::{self, Team};
use serde::Serialize;
use zeroize::Zeroizing;

use super::lock::{self, name_inside};
use super::policy::canonical_env;
use super::project_base;
use crate::commands::Context;
use crate::commands::team::resolve_env;
use crate::error::CliError;
use crate::share::{failed, identities, team_env};

/// Environment used when a command gets no `--env`.
pub const DEFAULT_ENV: &str = team::DEFAULT_ENV;

/// Where the values of an environment come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// `.envsift/<env>.env` (team mode).
    Team,
    /// Plain `.env*` files in the project root.
    Files,
}

impl Source {
    /// Lowercase name, as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Team => "team",
            Self::Files => "files",
        }
    }
}

/// One variable of an environment.
#[derive(Clone)]
pub struct Variable {
    /// Variable name.
    pub name: String,
    /// Value. Never print it.
    pub value: Zeroizing<String>,
    /// The value as other tools read the same line, when nothing says which one the app uses.
    /// Hide it too.
    pub other_reading: Option<Zeroizing<String>>,
    /// Files that define it, the one that wins first.
    pub defined_in: Vec<String>,
    /// Secrets of other variables that are in the value, by name, the longest first. An env file
    /// can say `NOTE=${API_KEY}`: then everything that counts for `API_KEY` counts for `NOTE`.
    pub holds: team_env::Values,
    /// The names of those that are in it in another form, because the loader took a `$` in the
    /// secret for one more reference.
    pub holds_changed: BTreeSet<String>,
}

impl Variable {
    /// The variables whose secrets are in the value. The variable itself is one of them when it
    /// has an older secret of its own, as with `KEY=a${KEY}` in a later file.
    pub fn secrets_from(&self) -> BTreeSet<&str> {
        let holds = self.holds.iter().map(|(name, _)| name);
        holds
            .chain(&self.holds_changed)
            .map(String::as_str)
            .collect()
    }

    /// The name for people and for the log: `NOTE (from API_KEY)`.
    pub fn label(&self) -> String {
        let is_in_another = |value: &str| {
            let mut others = self.holds.iter();
            others.any(|(_, other)| other.len() > value.len() && other.contains(value))
        };
        let holds = self.holds.iter();
        let names: BTreeSet<&str> = holds
            .filter(|(_, value)| !is_in_another(value.trim()))
            .map(|(name, _)| name)
            .chain(&self.holds_changed)
            .map(String::as_str)
            .filter(|name| *name != self.name)
            .collect();
        if names.is_empty() {
            return self.name.clone();
        }
        let names: Vec<&str> = names.into_iter().collect();
        format!("{} (from {})", self.name, names.join(", "))
    }

    /// What the value looks like. A secret of another variable that is in it does not show, as it
    /// would in the host of `http://${API_KEY}/`.
    pub fn shape(&self) -> Shape {
        let holds = self.holds.iter();
        let (copied, inside): (Vec<_>, Vec<_>) = holds.partition(|(_, value)| *value == self.value);
        let mut text = self.value.clone();
        for (_, secret) in inside {
            text = Zeroizing::new(text.replace(secret.trim(), "hidden"));
        }
        let name = copied.first().map_or(&self.name, |(name, _)| name);
        let mut found = shape(name, &text);
        let is_opaque = matches!(
            found.kind,
            ShapeKind::Text | ShapeKind::Base64 | ShapeKind::Hex
        );
        if is_opaque && !self.secrets_from().is_empty() {
            found.kind = ShapeKind::Secret;
        }
        if !self.holds_changed.is_empty() {
            found.host = None;
        }
        found.length = self.value.chars().count();
        found.public = rules::rules().public_prefix(&self.name).is_some();
        found
    }
}

impl fmt::Debug for Variable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Variable")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The values of one environment.
#[derive(Debug, Clone)]
pub struct EnvValues {
    /// Environment name, for example `development`.
    pub env: String,
    /// Where the values come from.
    pub source: Source,
    /// Variables sorted by name.
    pub variables: Vec<Variable>,
    /// Env files the values were read from, highest precedence first. Empty in team mode.
    pub files: Vec<String>,
    /// The same files by their real path, which says more when one is a link.
    pub real_files: Vec<PathBuf>,
    /// The repository with all its env files but the templates, as it was read for these values,
    /// so that [`scrub_set`] does not read it again. `None` in team mode.
    pub workspace: Option<Workspace>,
}

impl EnvValues {
    /// Variable names, sorted.
    pub fn names(&self) -> Vec<String> {
        self.variables
            .iter()
            .map(|variable| variable.name.clone())
            .collect()
    }

    /// [`Variable::label`] of every variable.
    pub fn labels(&self) -> Vec<String> {
        self.variables.iter().map(Variable::label).collect()
    }

    /// Says which values the app may read in another way. `None` when there are none.
    pub fn unclear(&self) -> Option<String> {
        let unclear = self.variables.iter();
        let unclear = unclear.filter(|variable| variable.other_reading.is_some());
        let names: Vec<&str> = unclear.map(|variable| variable.name.as_str()).collect();
        (!names.is_empty()).then(|| {
            format!(
                "tools do not agree on the value of {}, and nothing here says which one reads it. \
                 The command gets what dotenv reads, which ends a value at the first `#`. Put it \
                 in single quotes",
                names.join(", ")
            )
        })
    }
}

/// The environment name from `--env`. Without one it is [`DEFAULT_ENV`], or the only
/// environment of the team when it has no `development`.
pub fn env_name(root: &Path, env: Option<&str>) -> Result<String, CliError> {
    let Some(env) = env else {
        if Team::exists(root) {
            let team = Team::load(root)?;
            if !team.has_env(DEFAULT_ENV) && !team.environments()?.is_empty() {
                return resolve_env(&team, None);
            }
        }
        return Ok(DEFAULT_ENV.to_owned());
    };
    // `.env.example` is a template. Agents may read it, so no value may go in or come from there.
    if !team::is_valid_env_name(env) || canonical_env(env) == "example" {
        return Err(CliError::Usage(format!(
            "`{env}` is not a valid environment name"
        )));
    }
    Ok(env.to_owned())
}

/// Loads the values of `env`: from team mode when the team has that environment, else from the
/// project's env files in the framework's load order. Also returns the keys that opened the team
/// file, so [`scrub_set`] does not ask for a passphrase again.
pub fn load(
    ctx: &Context,
    env: &str,
    identity: Option<&Path>,
) -> Result<(EnvValues, Option<Identities>), CliError> {
    if let Some(team) = team_with_env(&ctx.root, env)? {
        let identities = identities::load(ctx, identity)?;
        let values = team_env::decrypt_with(&team, env, &identities)?;
        return Ok((from_team(env, values), Some(identities)));
    }
    Ok((from_files(&ctx.root, env)?, None))
}

/// Names defined for `env` without decrypting anything, and where they come from.
pub fn defined_names(root: &Path, env: &str) -> Result<(Source, Vec<String>), CliError> {
    if let Some(team) = team_with_env(root, env)? {
        let file = team.read_env(env)?;
        let mut names: Vec<String> = file.names().into_iter().map(str::to_owned).collect();
        names.sort();
        return Ok((Source::Team, names));
    }
    let values = from_files(root, env)?;
    Ok((Source::Files, values.names()))
}

fn team_with_env(root: &Path, env: &str) -> Result<Option<Team>, CliError> {
    if !Team::exists(root) {
        return Ok(None);
    }
    let team = Team::load(root)?;
    Ok(team.has_env(env).then_some(team))
}

fn from_team(env: &str, values: team_env::Values) -> EnvValues {
    let file = format!("{}/{env}.env", team::DIR);
    let mut by_name: BTreeMap<String, Variable> = BTreeMap::new();
    for (name, value) in values {
        let variable = Variable {
            name: name.clone(),
            value,
            other_reading: None,
            defined_in: vec![file.clone()],
            holds: Vec::new(),
            holds_changed: BTreeSet::new(),
        };
        by_name.insert(name, variable);
    }
    let mut variables: Vec<Variable> = by_name.into_values().collect();
    find_held_secrets(&mut variables, Vec::new(), &Loaded::default());
    EnvValues {
        env: env.to_owned(),
        source: Source::Team,
        variables,
        files: Vec::new(),
        real_files: Vec::new(),
        workspace: None,
    }
}

/// Loads `env` from the env files that the app around `root` loads (see [`load_order`]). An
/// environment without a file of its own is an error: loading `.env` instead would run a
/// production command with development values.
pub fn from_files(root: &Path, env: &str) -> Result<EnvValues, CliError> {
    let workspace =
        Workspace::discover(root).map_err(|error| failed("env_files", error.to_string()))?;
    from_workspace(workspace, root, env)
}

/// [`from_files`] when the repository around `root` was read already.
pub(super) fn from_workspace(
    mut workspace: Workspace,
    root: &Path,
    env: &str,
) -> Result<EnvValues, CliError> {
    let here = folder_in(&workspace, root);
    let canonical = canonical_env(env);
    // A script that builds with `.env.production` must not bring it into development.
    let belongs = |file: &EnvFile| {
        matches!(file.environment.as_str(), "default" | "local") || file.environment == canonical
    };
    let (files, others) = std::mem::take(&mut workspace.env_files)
        .into_iter()
        .filter(|file| !file.is_example())
        .partition(belongs);
    workspace.env_files = files;
    let loaded = load_order(&workspace, &here, env);
    if canonical != DEFAULT_ENV && !loaded.iter().any(|file| file.environment == canonical) {
        return Err(missing_env(root, env, &here, &workspace, &others));
    }

    let mut real_files = Vec::new();
    let mut documents = Vec::new();
    for file in &loaded {
        let path = workspace.root.join(&file.path);
        let document = if let Some((real, text)) = lock::read_env_file(&path)? {
            real_files.push(real);
            Cow::Owned(parse(&text))
        } else {
            real_files.push(std::fs::canonicalize(&path).unwrap_or(path));
            Cow::Borrowed(&file.document)
        };
        documents.push((file.path.as_str(), document));
    }
    let app = app_around(&workspace, &here);
    let files: Vec<(&str, &Document)> = documents
        .iter()
        .map(|(path, document)| (*path, &**document))
        .collect();
    let mut found = load_for_command(app, &files);
    let mut by_name: BTreeMap<String, Variable> = BTreeMap::new();
    for (path, document) in &files {
        let is_known = app.is_some_and(|app| app.loader(path).is_some());
        for entry in document.unique_entries() {
            let other = entry.other_reading.clone().filter(|_| !is_known);
            by_name
                .entry(entry.key.clone())
                .and_modify(|variable| variable.defined_in.push((*path).to_owned()))
                .or_insert_with(|| Variable {
                    name: entry.key.clone(),
                    value: found.values.remove(&entry.key).unwrap_or_default(),
                    other_reading: other,
                    defined_in: vec![(*path).to_owned()],
                    holds: Vec::new(),
                    holds_changed: BTreeSet::new(),
                });
        }
    }
    let mut variables: Vec<Variable> = by_name.into_values().collect();
    // Also lines that another one overrides, and this process: a value can refer to all of them.
    let mut known: team_env::Values = process_variables()
        .filter(|(name, _)| is_env_name(name))
        .map(|(name, value)| (name, Zeroizing::new(value)))
        .collect();
    for (path, document) in &files {
        let read_by = app.and_then(|app| app.loader(path));
        let read_by = read_by.unwrap_or(Loader::Dotenv);
        // `A=${KEY}` is no value but says what is in it, and `found` knows that.
        let entries = document.entries.iter();
        for entry in entries.filter(|entry| read_by.references(entry).is_empty()) {
            let readings = entry.readings();
            known.extend(readings.map(|it| (entry.key.clone(), Zeroizing::new(it.to_owned()))));
        }
    }
    known.append(&mut found.replaced);
    find_held_secrets(&mut variables, known, &found);
    let files = loaded.iter().map(|file| file.path.clone()).collect();
    workspace.env_files.extend(others);
    // `Workspace` finds a file by its path in this order.
    workspace
        .env_files
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(EnvValues {
        env: env.to_owned(),
        source: Source::Files,
        variables,
        files,
        real_files,
        workspace: Some(workspace),
    })
}

/// What the loader of `app` makes of `files`. The command gets the values of the files even where
/// the shell has others, so a reference to such a variable finds the value of the files too.
fn load_for_command(app: Option<&App>, files: &[(&str, &Document)]) -> Loaded {
    let entries = files.iter().flat_map(|(_, document)| &document.entries);
    let given: BTreeSet<&str> = entries.map(|entry| entry.key.as_str()).collect();
    let shell = lock::shell();
    let shell = |name: &str| shell(name).filter(|_| !given.contains(name));
    load_in(app, files, &shell)
}

/// Fills in [`Variable::holds`] and [`Variable::holds_changed`]. `known` are the values, by name,
/// that can be in one of `variables`, besides these themselves. `loaded` says what is in which.
fn find_held_secrets(variables: &mut [Variable], known: team_env::Values, loaded: &Loaded) {
    let mut secrets = known;
    // Some only exist once they are put together, such as `KEY=${START}${END}`.
    for variable in variables.iter() {
        secrets.push((variable.name.clone(), variable.value.clone()));
    }
    secrets.retain(|(name, value)| is_sensitive(name, value) && !is_reference(value));
    secrets.sort_by(|(name, value), (other_name, other)| {
        let by_length = other.len().cmp(&value.len());
        by_length.then_with(|| (name, value.as_str()).cmp(&(other_name, other.as_str())))
    });
    secrets.dedup();

    for variable in variables {
        let (own, value) = (&variable.name, &variable.value);
        let sources = loaded.sources_of(own).into_iter();
        let sources: BTreeSet<&str> = sources.map(name_inside).collect();
        // Two variables with the same secret in a file are the choice of a person. In a note, a
        // secret counts however it got there.
        let is_note = !is_sensitive(own, value);
        let is_here = |secret: &str| value.contains(secret.trim());
        let (holds, changed): (Vec<_>, Vec<_>) = secrets
            .iter()
            .filter(|(name, secret)| {
                let is_source = sources.contains(name.as_str());
                if name == own {
                    // What another line for the same variable says.
                    secret != value && (is_source || is_here(secret))
                } else {
                    is_source || is_note && is_here(secret)
                }
            })
            .cloned()
            .partition(|(_, secret)| is_here(secret));
        let mut changed: BTreeSet<String> = changed.into_iter().map(|(name, _)| name).collect();
        changed.retain(|name| !value.is_empty() && holds.iter().all(|(held, _)| held != name));
        // With `A=${KEY}` and `B=${A}`, the value of B is that of KEY.
        let is_source = |name: &str, of: &str| loaded.sources_of(of).contains(name);
        let is_copy = |(name, secret): &(String, Zeroizing<String>)| {
            holds.iter().any(|(other, same)| {
                same == secret && is_source(other, name) && !is_source(name, other)
            })
        };
        variable.holds = holds.iter().filter(|it| !is_copy(it)).cloned().collect();
        variable.holds_changed = changed;
    }
}

/// Whether a value is nothing but `${NAME}`, which a loader left as it is.
fn is_reference(value: &str) -> bool {
    let name = value.trim().strip_prefix("${");
    name.and_then(|name| name.strip_suffix('}'))
        .is_some_and(is_env_name)
}

/// The variables of this process, by the names that a command knows. Leaves out what is not text.
fn process_variables() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .map(|(name, value)| (name_inside(&name).to_owned(), value))
}

/// `folder` as env files name it: relative to the root of the workspace, empty for the root.
fn folder_in(workspace: &Workspace, folder: &Path) -> String {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let folder = real(folder);
    let below = folder
        .strip_prefix(real(&workspace.root))
        .unwrap_or(&folder);
    let parts = below.iter().map(|part| part.to_string_lossy());
    parts.collect::<Vec<_>>().join("/")
}

/// The app around `here`. A folder that has env files but no app is not a part of one.
fn app_around<'a>(workspace: &'a Workspace, here: &str) -> Option<&'a App> {
    let has_files = || {
        let mut files = workspace.env_files.iter();
        files.any(|file| file.directory() == here)
    };
    let app = workspace.app_for_path(here);
    app.filter(|app| app.dir == here || !has_files())
}

/// Env files that make up `env` in the folder `here`, highest precedence first: what the app
/// around it loads in that mode, whether its framework, its code or a script does it.
///
/// Files of that environment which the framework does not know, such as `.env.prod`, count too:
/// whoever names an environment means them. A folder that has env files but no app gets its own.
fn load_order<'a>(workspace: &'a Workspace, here: &str, env: &str) -> Vec<&'a EnvFile> {
    let in_folder = |folder: &str| {
        let files = workspace.env_files.iter();
        let files = files.filter(|file| file.directory() == folder);
        files.collect::<Vec<_>>()
    };
    let app = app_around(workspace, here);
    let own = in_folder(app.map_or(here, |app| app.dir.as_str()));
    let framework = app.and_then(|app| app.framework);
    let framework = framework.filter(|framework| !framework.load_order.is_empty());
    let listed = framework.map(|framework| framework.files_for(env));
    let listed = listed.unwrap_or_default();
    let canonical = canonical_env(env);

    // Only Cloudflare's tools read `.dev.vars`.
    let is_extra = |file: &&&EnvFile| {
        let name = file.file_name();
        let is_listed = listed.iter().any(|known| known == name);
        file.environment == canonical && !is_listed && !name.starts_with(".dev.vars")
    };
    let mut found: Vec<&EnvFile> = own.iter().filter(is_extra).copied().collect();
    found.sort_by_key(|file| file.file_name().strip_suffix(".local").is_none());
    if framework.is_some_and(|framework| framework.exclusive) && !found.is_empty() {
        found.truncate(1);
        return found;
    }
    // Nothing reads the files in the folder when the code names one somewhere else.
    let is_read = app.is_none_or(|app| app.file_elsewhere().is_none());
    let named = |name: &str| {
        let mut own = own.iter().copied().filter(|_| is_read);
        own.find(|file| file.file_name() == name)
    };
    if framework.is_none() && canonical == DEFAULT_ENV {
        found.extend(named(".env.local"));
    }
    if let Some(app) = app {
        let loaded = workspace.env_files_of(app, Some(env));
        found.extend(
            loaded
                .iter()
                .filter_map(|file| workspace.env_file(&file.path)),
        );
    }
    if !listed.iter().any(|name| name == ".env") {
        found.extend(named(".env"));
    }
    let mut seen = BTreeSet::new();
    found.retain(|file| seen.insert(&file.path));
    found
}

fn missing_env(
    root: &Path,
    env: &str,
    here: &str,
    workspace: &Workspace,
    others: &[EnvFile],
) -> CliError {
    let app = workspace.app_for_path(here);
    let app = app.map_or(here, |app| app.dir.as_str());
    let mut known: BTreeSet<String> = workspace
        .env_files
        .iter()
        .chain(others)
        .filter(|file| file.directory() == here || file.directory() == app)
        .map(|file| match file.environment.as_str() {
            "default" | "local" => DEFAULT_ENV.to_owned(),
            other => other.to_owned(),
        })
        .collect();
    if let Ok(team) = Team::load(root) {
        known.extend(team.environments().unwrap_or_default());
    }
    let known: Vec<String> = known.into_iter().collect();
    let known = if known.is_empty() {
        "no environments found".to_owned()
    } else {
        format!("found: {}", known.join(", "))
    };
    CliError::Usage(format!(
        "there is no {env} environment here: .env.{env} does not exist ({known})"
    ))
}

/// Other environments that the loaded files really belong to, because `.env.local` can be a link
/// to `.env.production`.
pub fn linked_envs(values: &EnvValues) -> Vec<String> {
    let own = canonical_env(&values.env);
    let linked: BTreeSet<String> = values
        .real_files
        .iter()
        .filter_map(|target| {
            let name = target.file_name()?.to_str()?;
            Some(environment_of(name))
        })
        .filter(|env| *env != own && !matches!(env.as_str(), "default" | "local" | "example"))
        .filter(|env| team::is_valid_env_name(env))
        .collect();
    linked.into_iter().collect()
}

/// The one scrubber for every command that runs something: the secrets in `loaded`, in every env
/// file of the repository (templates excluded), in every team environment the user can open, and
/// in the current process environment. `identities` are keys that are open already.
pub fn scrub_set(
    ctx: &Context,
    identity: Option<&Path>,
    identities: Option<&Identities>,
    loaded: Option<&EnvValues>,
) -> Result<(Scrubber, Vec<Unreadable>), CliError> {
    // What stands together, and the environment it is for.
    let mut files: Vec<(Option<String>, team_env::Values)> = Vec::new();
    let mut pairs: team_env::Values = Vec::new();
    for variable in loaded.into_iter().flat_map(|loaded| &loaded.variables) {
        for name in &variable.holds_changed {
            pairs.push((name.clone(), variable.value.clone()));
        }
        for value in std::iter::once(&variable.value).chain(&variable.other_reading) {
            pairs.push((variable.name.clone(), value.clone()));
        }
    }
    let environment = loaded
        .filter(|loaded| linked_envs(loaded).is_empty())
        .map(|loaded| canonical_env(&loaded.env));
    files.push((environment, std::mem::take(&mut pairs)));
    let known = loaded.and_then(|loaded| loaded.workspace.as_ref());
    let mut folders = scrubbed_folders(&ctx.root);
    let mut not_read: Vec<Unreadable> = Vec::new();
    for folder in &folders {
        let read;
        let workspace = if let Some(known) = known.filter(|known| known.root == *folder) {
            known
        } else {
            read = Workspace::discover(folder)
                .map_err(|error| failed("env_files", error.to_string()))?;
            &read
        };
        not_read.extend(workspace.not_read_env_files.iter().cloned());
        // The files in a folder say together whether a password is for this computer.
        let mut local: BTreeMap<&str, team_env::Values> = BTreeMap::new();
        for file in &workspace.env_files {
            if file.is_example() {
                continue;
            }
            let pairs = if is_local(file) {
                local.entry(file.directory()).or_default()
            } else {
                &mut pairs
            };
            // Values that a later line overrides are in the file too, and `cat` prints them.
            for entry in &file.document.entries {
                for value in entry.readings() {
                    pairs.push((entry.key.clone(), Zeroizing::new(value.to_owned())));
                }
            }
            for key in &file.document.key_texts {
                let name = key.key.as_deref().unwrap_or(UNNAMED);
                pairs.push((name.to_owned(), key.text.clone()));
            }
            let text = std::fs::read(workspace.root.join(&file.path)).map(Zeroizing::new);
            if let Ok(text) = text {
                pairs.extend(written_values(&String::from_utf8_lossy(&text)));
            }
        }
        for (app, values) in filled_in(workspace) {
            let loaded = workspace.env_files_of(app, None);
            let mut loaded = loaded.iter().filter_map(|it| workspace.env_file(&it.path));
            if loaded.all(is_local) {
                local.entry(&app.dir).or_default().extend(values);
            } else {
                pairs.extend(values);
            }
        }
        let local = local.into_values();
        files.extend(local.map(|values| (Some(DEFAULT_ENV.to_owned()), values)));
    }
    let root = std::fs::canonicalize(&ctx.root).unwrap_or_else(|_| ctx.root.clone());
    if !folders.contains(&root) {
        folders.push(root);
    }
    for folder in folders.iter().filter(|folder| Team::exists(folder)) {
        pairs.extend(team_pairs(ctx, folder, identity, identities)?);
    }
    pairs.extend(secret_process_env(process_variables()));
    files.push((None, pairs));
    let files: Vec<Together<'_>> = files
        .iter()
        .map(|(environment, pairs)| Together {
            environment: environment.as_deref(),
            variables: pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect(),
        })
        .collect();
    let scrubber =
        Scrubber::for_files(&files).map_err(|error| failed("scrub", error.to_string()))?;
    Ok((scrubber, not_read))
}

/// Whether an env file is only for the computer of a developer. A link can lead to any other one.
fn is_local(file: &EnvFile) -> bool {
    !file.is_link() && LOCAL_ENVIRONMENTS.contains(&file.environment.as_str())
}

/// Values that are only complete when the loader of an app has filled in `${NAME}`, with the other
/// values that the app gets.
fn filled_in(workspace: &Workspace) -> Vec<(&App, team_env::Values)> {
    let files = workspace.env_files.iter().filter(|file| !file.is_example());
    let entries = files.flat_map(|file| &file.document.entries);
    let names: BTreeSet<&str> = entries
        .filter(|entry| entry.readings().any(|value| value.contains('$')))
        .map(|entry| entry.key.as_str())
        .collect();
    let mut found = Vec::new();
    if names.is_empty() {
        return found;
    }
    // shortcut: only the default mode. A command that gets values of another one has them in
    // `loaded`; `mask` needs the other modes when it should hide what an app made of them.
    let shell = lock::shell();
    for app in &workspace.apps {
        let loaded = workspace.load_of(app, None, &shell);
        let mut given = loaded.values.keys();
        if !given.any(|name| names.contains(name.as_str())) {
            continue;
        }
        let mut pairs = Vec::new();
        for (name, value) in &loaded.values {
            // The scrubber decides by the name, and this can be a secret with another one.
            let sources = loaded.sources_of(name).into_iter();
            let names = sources.chain([name.as_str()]);
            pairs.extend(names.map(|name| (name.to_owned(), value.clone())));
        }
        found.push((app, pairs));
    }
    found
}

/// `name=value` on every line of an env file, without its grammar. Finds what the parser leaves
/// out: old values in comments, names that are not valid, and lines after a quote that is never
/// closed. From a line without a name, such as a part of a JSON file, it takes the secrets.
fn written_values(text: &str) -> team_env::Values {
    let mut found = Vec::new();
    for line in text.lines() {
        let line = line.trim_start_matches(['#', ' ', '\t']);
        let line = line.strip_prefix("export ").unwrap_or(line);
        let assignment = line
            .split_once('=')
            .map(|(name, value)| (name.trim(), value.trim()))
            .filter(|(name, _)| !name.is_empty() && !name.contains(char::is_whitespace));
        let Some((name, value)) = assignment else {
            // A key has spaces in its first line, so it is one secret with all that follows.
            let (words, key) = line.split_at(line.find("-----BEGIN ").unwrap_or(line.len()));
            let texts = words
                .split_whitespace()
                .chain([key.trim_end_matches(['"', ','])]);
            let secrets = texts.filter(|text| is_sensitive("", text));
            found.extend(secrets.map(|text| (UNNAMED.to_owned(), Zeroizing::new(text.to_owned()))));
            continue;
        };
        let quoted = value
            .chars()
            .next()
            .filter(|quote| matches!(quote, '"' | '\'' | '`'))
            .and_then(|quote| value[1..].split(quote).next());
        let value = quoted.unwrap_or_else(|| value.split(" #").next().unwrap_or(value));
        found.push((name.to_owned(), Zeroizing::new(value.trim().to_owned())));
    }
    found
}

/// Repositories whose env files must not show up in output: the one around the project and the one
/// envsift was started in (`-C` may point somewhere else).
fn scrubbed_folders(root: &Path) -> Vec<PathBuf> {
    let project = project_base(root);
    let started_in = std::env::current_dir().map(|folder| project_base(&folder));
    let other = started_in.ok().filter(|folder| *folder != project);
    std::iter::once(project).chain(other).collect()
}

/// Values of every team environment the user can decrypt. Environments that fail are skipped:
/// what envsift cannot open, a command cannot print either.
fn team_pairs(
    ctx: &Context,
    folder: &Path,
    identity: Option<&Path>,
    open: Option<&Identities>,
) -> Result<team_env::Values, CliError> {
    let team = Team::load(folder)?;
    let loaded;
    let identities = if let Some(open) = open {
        open
    } else {
        loaded = match identities::load(ctx, identity) {
            Ok(identities) => identities,
            Err(error) => {
                ctx.output.detail(&format!("skipped team values: {error}"));
                return Ok(Vec::new());
            }
        };
        &loaded
    };
    let mut pairs = Vec::new();
    for env in team.environments()? {
        match team_env::decrypt_with(&team, &env, identities) {
            Ok(values) => pairs.extend(values),
            Err(error) => {
                let message = format!("skipped team environment {env}: {error}");
                ctx.output.detail(&message);
            }
        }
    }
    Ok(pairs)
}

/// Variables of a process environment whose name or value looks secret.
pub fn secret_process_env<I>(variables: I) -> team_env::Values
where
    I: IntoIterator<Item = (String, String)>,
{
    let rules = rules::rules();
    let mut found = Vec::new();
    for (name, value) in variables {
        if is_secret_name(&name) || rules.is_secret_value(&name, &value) {
            found.push((name, Zeroizing::new(value)));
        }
    }
    found
}

/// Whether `name` is set in the shell that a command is for.
pub fn in_process_env(name: &str) -> bool {
    lock::shell()(name).is_some()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn validates_env_names() {
        let dir = tempfile::tempdir().unwrap();
        let name = |env| env_name(dir.path(), env);
        assert_eq!(name(None).unwrap(), "development");
        assert_eq!(name(Some("production")).unwrap(), "production");
        for bad in ["../x", "", "example", "sample", "template"] {
            assert!(name(Some(bad)).is_err(), "{bad}");
        }
    }

    /// Writes files with `NAME=<path>` in them, and packages with these dependencies.
    fn project(files: &[&str], packages: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        let write = |path: &str, text: &str| {
            let full = dir.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        };
        for path in files {
            write(path, &format!("NAME={path}\n"));
        }
        for (path, package) in packages {
            write(path, package);
        }
        dir
    }

    #[test]
    fn adds_env_specific_files_to_the_generic_order() {
        let names = [
            ".env",
            ".env.development.local",
            ".env.local",
            ".env.production",
            ".env.production.local",
        ];
        let dir = project(&names, &[]);
        let files = |env| from_files(dir.path(), env).unwrap().files;
        assert_eq!(
            files("production"),
            [".env.production.local", ".env.production", ".env"]
        );
        // Without a framework nobody knows whether `.env.local` is loaded. It is there for a
        // reason.
        assert_eq!(
            files("development"),
            [".env.development.local", ".env.local", ".env"]
        );
        fs::write(dir.path().join("package.json"), NEXT).unwrap();
        fs::write(dir.path().join(".env.development"), "A=1\n").unwrap();
        assert_eq!(
            files("development"),
            [
                ".env.development.local",
                ".env.local",
                ".env.development",
                ".env"
            ]
        );
    }

    #[test]
    fn an_app_of_a_repository_gets_the_files_it_loads() {
        let next = r#"{ "name": "web", "dependencies": { "next": "16.0.0" } }"#;
        let api = r#"{ "name": "api", "scripts": {
            "dev": "dotenv -e ../../.env -- tsx index.ts",
            "deploy": "dotenv -e .env.production -- ship"
        } }"#;
        let dir = project(
            &[
                ".env",
                "apps/web/.env.local",
                "apps/web/.env.production",
                "apps/api/.env",
                "apps/api/.env.production",
                "tools/seed/.env.local",
            ],
            &[
                ("package.json", r#"{ "workspaces": ["apps/*"] }"#),
                ("apps/web/package.json", next),
                ("apps/api/package.json", api),
                ("apps/web/src/index.ts", ""),
            ],
        );
        let files = |folder: &str, env| {
            let values = from_files(&dir.path().join(folder), env).unwrap();
            values.files
        };
        assert_eq!(files("", "development"), [".env"]);
        assert_eq!(files("apps/web", "development"), ["apps/web/.env.local"]);
        // Below the app, too.
        let below = files("apps/web/src", "development");
        assert_eq!(below, ["apps/web/.env.local"]);
        assert_eq!(
            files("apps/web", "production"),
            ["apps/web/.env.local", "apps/web/.env.production"]
        );
        // The script that deploys does not bring production values into development.
        let api = files("apps/api", "development");
        assert_eq!(api.len(), 2, "{api:?}");
        assert!(api.contains(&".env".to_owned()), "{api:?}");
        assert!(api.contains(&"apps/api/.env".to_owned()), "{api:?}");
        // A folder without an app.
        let seed = files("tools/seed", "development");
        assert_eq!(seed, ["tools/seed/.env.local"]);
        let error = from_files(&dir.path().join("tools/seed"), "production");
        let error = error.unwrap_err().to_string();
        assert!(error.contains("found: development)"), "{error}");
    }

    #[test]
    fn loads_values_in_precedence_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".env"), "A=base\nB=base\n").unwrap();
        fs::write(root.join(".env.production"), "A=prod\nC=prod\n").unwrap();
        fs::write(root.join(".env.example"), "A=\nD=\n").unwrap();

        let values = from_files(root, "production").unwrap();
        assert_eq!(values.source, Source::Files);
        assert_eq!(values.names(), ["A", "B", "C"]);
        let a = &values.variables[0];
        assert_eq!(a.value.as_str(), "prod");
        assert_eq!(a.defined_in, [".env.production", ".env"]);

        assert_eq!(values.files, [".env.production", ".env"]);

        let development = from_files(root, "development").unwrap();
        assert_eq!(development.names(), ["A", "B"]);
        assert_eq!(development.variables[0].value.as_str(), "base");
        let (source, names) = defined_names(root, "development").unwrap();
        assert_eq!(source, Source::Files);
        assert_eq!(names, ["A", "B"]);
    }

    #[test]
    fn values_are_what_the_loader_of_the_app_reads() {
        let text = "ENVSIFT_A=db\nENVSIFT_B=abc#def\nENVSIFT_C=pg://${ENVSIFT_A}/x\n";
        let npm = |package: &str| format!(r#"{{ "dependencies": {{ "{package}": "1.0.0" }} }}"#);
        let go = "module x\n\nrequire github.com/joho/godotenv v1.5.1\n".to_owned();
        let cases = [
            ("package.json", npm("next"), "abc", "pg://db/x"),
            ("package.json", npm("vite"), "abc", "pg://db/x"),
            ("package.json", npm("dotenv"), "abc", "pg://${ENVSIFT_A}/x"),
            (
                "requirements.txt",
                "python-dotenv\n".into(),
                "abc#def",
                "pg://db/x",
            ),
            ("go.mod", go, "abc#def", "pg://db/x"),
            (
                "compose.yaml",
                "services: {}\n".into(),
                "abc#def",
                "pg://db/x",
            ),
            ("README.md", String::new(), "abc", "pg://${ENVSIFT_A}/x"),
        ];
        for (manifest, content, password, url) in cases {
            let dir = tempfile::tempdir().unwrap();
            // Vite needs no config for a page.
            fs::write(dir.path().join("index.html"), "").unwrap();
            fs::write(dir.path().join(".env"), text).unwrap();
            fs::write(dir.path().join(manifest), &content).unwrap();
            let loaded = from_files(dir.path(), "development").unwrap();
            let values: Vec<&str> = loaded
                .variables
                .iter()
                .map(|it| it.value.as_str())
                .collect();
            assert_eq!(values, ["db", password, url], "{manifest} {content}");
            // Only where nobody knows the loader.
            let unclear = loaded.unclear();
            assert_eq!(unclear.is_some(), manifest == "README.md", "{manifest}");
            assert!(unclear.is_none_or(|text| text.contains("value of ENVSIFT_B,")));
        }
    }

    const NEXT: &str = r#"{ "dependencies": { "next": "16.0.0" } }"#;

    #[test]
    fn a_secret_keeps_its_name_inside_other_values() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("package.json"), NEXT).unwrap();
        let env = "PRICE_TOKEN=ab12\\$cd34-ef56\n\
                   API_TOKEN=a1B2c3D4e5F6\n\
                   AUTH=Bearer ${API_TOKEN}\n\
                   BASE=http://localhost:${PORT}\n\
                   DATABASE_URL=postgres://app:${DB_PASSWORD}@db.example.com/app\n\
                   DB_PASSWORD=hunter2hunter2\n\
                   DIRECT_URL=${DATABASE_URL}\n\
                   FALLBACK=${ENVSIFT_NOT_SET:-$DB_PASSWORD}\n\
                   LINK=http://${DB_PASSWORD}/x\n\
                   MEMO=${NOTE}\n\
                   MIXED=${PRICE_TOKEN}\n\
                   NOTE=${DB_PASSWORD}\n\
                   PORT=3000\n\
                   REPLICA_URL=postgres://app:hunter2hunter2@replica.example.com/app\n";
        fs::write(dir.path().join(".env"), env).unwrap();
        let loaded = from_files(dir.path(), "development").unwrap();
        assert_eq!(
            loaded.labels(),
            [
                "API_TOKEN",
                "AUTH (from API_TOKEN)",
                "BASE",
                "DATABASE_URL (from DB_PASSWORD)",
                "DB_PASSWORD",
                "DIRECT_URL (from DATABASE_URL)",
                "FALLBACK (from DB_PASSWORD)",
                "LINK (from DB_PASSWORD)",
                "MEMO (from DB_PASSWORD)",
                "MIXED (from PRICE_TOKEN)",
                "NOTE (from DB_PASSWORD)",
                "PORT",
                "PRICE_TOKEN",
                "REPLICA_URL",
            ]
        );
        let shape_of = |name: &str| {
            let mut variables = loaded.variables.iter();
            variables.find(|it| it.name == name).unwrap().shape()
        };
        let mut variables = loaded.variables.iter();
        let mixed = variables.find(|it| it.name == "MIXED").unwrap();
        assert_eq!(
            mixed.value.as_str(),
            "ab12-ef56",
            "Next takes $cd34 for a reference"
        );
        assert_eq!(mixed.shape().kind, ShapeKind::Secret);
        assert_eq!(shape_of("NOTE"), shape_of("DB_PASSWORD"));
        assert_eq!(shape_of("AUTH").kind, ShapeKind::Secret);
        assert_eq!(shape_of("AUTH").length, "Bearer a1B2c3D4e5F6".len());
        for (name, host) in [
            ("BASE", "localhost"),
            ("DATABASE_URL", "db.example.com"),
            ("DIRECT_URL", "db.example.com"),
            ("LINK", "hidden"),
        ] {
            assert_eq!(shape_of(name).host.as_deref(), Some(host), "{name}");
        }
    }

    #[test]
    fn a_note_with_a_secret_is_one_however_it_got_there() {
        let variable = |name: &str, value: &str| Variable {
            name: name.into(),
            value: Zeroizing::new(value.into()),
            other_reading: None,
            defined_in: Vec::new(),
            holds: Vec::new(),
            holds_changed: BTreeSet::new(),
        };
        let mut variables = [
            variable("DB_PASSWORD", "hunter2hunter2"),
            variable("NOTE", "it is hunter2hunter2"),
            variable("TEST_PASSWORD", "hunter2hunter2"),
        ];
        find_held_secrets(&mut variables, Vec::new(), &Loaded::default());
        let labels = variables.each_ref().map(Variable::label);
        let note = "NOTE (from DB_PASSWORD, TEST_PASSWORD)";
        assert_eq!(labels, ["DB_PASSWORD", note, "TEST_PASSWORD"]);
    }

    #[test]
    fn a_line_with_a_reference_is_no_secret_itself() {
        let load = |(manifest, content): (&str, &str), text: &str| {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(manifest), content).unwrap();
            fs::write(dir.path().join(".env"), text).unwrap();
            from_files(dir.path(), "development").unwrap()
        };
        let go = "module x\n\nrequire github.com/joho/godotenv v1.5.1\n";
        let circle = "ACME_API_KEY=a1B2c3D4e5F6g7H8\n\
                      ACME_STRIPE=${ACME_API_KEY}\n\
                      ACME_API_KEY=${ACME_STRIPE}\n";
        let loaded = load(("go.mod", go), circle);
        let labels = [
            "ACME_API_KEY (from ACME_STRIPE)",
            "ACME_STRIPE (from ACME_API_KEY)",
        ];
        assert_eq!(loaded.labels(), labels);
        for variable in &loaded.variables {
            assert_eq!(variable.value.as_str(), "a1B2c3D4e5F6g7H8");
            assert_eq!(variable.holds_changed, BTreeSet::new());
        }

        // Only a loader that fills in `$NAME` takes the first line for a reference.
        let old = "q7$ODD_PASSWORDxK9mN2pQ";
        let text = format!("ODD_PASSWORD='{old}'\nODD_PASSWORD=https://${{ODD_PASSWORD}}/\n");
        let loaded = load(("requirements.txt", "python-dotenv\n"), &text);
        let variable = &loaded.variables[0];
        assert_eq!(variable.value.as_str(), format!("https://{old}/"));
        assert_eq!(variable.secrets_from(), BTreeSet::from(["ODD_PASSWORD"]));
        assert_eq!(variable.shape().host.as_deref(), Some("hidden"));
        assert_eq!(variable.label(), "ODD_PASSWORD");
    }

    #[test]
    fn hides_values_that_are_put_together() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("package.json"), NEXT).unwrap();
        let env = "A=x1\nTOKEN=${A}-y2\nB=1\nNOTE=<$TOKEN>\n";
        fs::write(dir.path().join(".env"), env).unwrap();
        let workspace = Workspace::discover(dir.path()).unwrap();
        let found = filled_in(&workspace);
        let found: Vec<(&str, &str)> = found[0]
            .1
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        // The scrubber hides those with the name of a secret.
        for pair in [
            ("TOKEN", "x1-y2"),
            ("TOKEN", "<x1-y2>"),
            ("NOTE", "<x1-y2>"),
        ] {
            assert!(found.contains(&pair), "{pair:?} is not in {found:?}");
        }
        // It can say that a password is for another computer.
        assert!(found.contains(&("B", "1")), "{found:?}");
    }

    #[test]
    fn dev_vars_are_loaded_alone_and_only_for_development() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("wrangler.toml"), "").unwrap();
        fs::write(root.join(".env"), "A=base\n").unwrap();
        fs::write(root.join(".env.local"), "A=local\n").unwrap();
        fs::write(root.join(".env.staging"), "A=staging\n").unwrap();
        let files = |env| from_files(root, env).unwrap().files;
        assert_eq!(files("development"), [".env.local", ".env"]);
        fs::write(root.join(".dev.vars"), "A=vars\n").unwrap();
        assert_eq!(files("development"), [".dev.vars"]);
        assert_eq!(files("staging"), [".env.staging", ".env.local", ".env"]);
        fs::write(root.join(".dev.vars.staging"), "A=vars\n").unwrap();
        assert_eq!(files("staging"), [".dev.vars.staging"]);
    }

    #[test]
    fn a_missing_environment_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let empty = from_files(root, "development").unwrap();
        assert_eq!(empty.names(), Vec::<String>::new());
        fs::write(root.join(".env"), "A=base\n").unwrap();
        fs::write(root.join(".env.staging"), "A=staging\n").unwrap();
        let error = from_files(root, "production").unwrap_err().to_string();
        assert!(error.contains("no production environment"), "{error}");
        assert!(error.contains("development, staging"), "{error}");
        assert!(defined_names(root, "production").is_err());
    }

    #[test]
    fn short_file_names_belong_to_the_same_environment() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".env"), "A=base\nB=base\n").unwrap();
        fs::write(root.join(".env.prod"), "A=prod\n").unwrap();
        for env in ["prod", "production"] {
            let values = from_files(root, env).unwrap();
            assert_eq!(values.files, [".env.prod", ".env"], "{env}");
            assert_eq!(values.variables[0].value.as_str(), "prod", "{env}");
        }
    }

    #[test]
    fn finds_values_that_the_parser_skips() {
        let text = "# OLD_TOKEN=first\n#export B = \"second\" # note\nnot-valid='third'\n\
                    A=\"open\nC=fourth # note\n# a sentence with x = y\n";
        let found = written_values(text);
        let pairs: Vec<(&str, &str)> = found
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("OLD_TOKEN", "first"),
                ("B", "second"),
                ("not-valid", "third"),
                ("A", "open"),
                ("C", "fourth"),
            ]
        );
    }

    #[test]
    fn finds_secrets_on_lines_without_a_name() {
        let token = "a1B2".repeat(6);
        let text = format!("JSON={{\n  \"id\": \"{token}\",\n  \"type\": \"app\"\n}}\n# {token}");
        let found = written_values(&text);
        let secrets = found.iter().filter(|(name, _)| name == UNNAMED);
        let secrets: Vec<&str> = secrets.map(|(_, value)| value.as_str()).collect();
        assert_eq!(secrets, [format!("\"{token}\","), token]);
    }

    #[cfg(unix)]
    #[test]
    fn links_keep_the_environment_of_their_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(".env.production"), "A=prod\n").unwrap();
        std::os::unix::fs::symlink(".env.production", root.join(".env.local")).unwrap();
        let values = EnvValues {
            env: "development".into(),
            source: Source::Files,
            variables: Vec::new(),
            files: vec![".env.local".into()],
            real_files: vec![root.join(".env.production")],
            workspace: None,
        };
        assert_eq!(linked_envs(&values), ["production"]);
        let loaded = from_files(root, "development").unwrap();
        assert_eq!(loaded.files, [".env.local"]);
        // The scrubber hides the values of the other environments too.
        let workspace = loaded.workspace.as_ref().unwrap();
        assert!(workspace.env_file(".env.production").is_some());
        assert_eq!(linked_envs(&loaded), ["production"]);
    }

    #[test]
    fn finds_secret_looking_process_variables() {
        let vars = vec![
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("MY_API_TOKEN".to_owned(), "abcdefghijkl".to_owned()),
            ("HOME".to_owned(), "/home/me".to_owned()),
            ("PWD".to_owned(), "/home/me/project".to_owned()),
            ("SMTP_PASS".to_owned(), "hunter2hunter2".to_owned()),
        ];
        let found = secret_process_env(vars);
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["MY_API_TOKEN", "SMTP_PASS"]);
    }
}
