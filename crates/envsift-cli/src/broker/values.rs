//! Where the broker gets values from: team mode (preferred) or the project's `.env*` files, and
//! what has to stay out of the output of the commands that get them.
//!
//! Values stay in memory (zeroized on drop) and only ever reach a child process's environment.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{self, EnvFile, environment_of};
use envsift_core::frameworks::{self, Framework};
use envsift_core::rules;
use envsift_core::scrub::{Scrubber, is_secret_name, is_sensitive};
use envsift_core::workspace::Workspace;
use envsift_crypto::identity::Identities;
use envsift_crypto::team::{self, Team};
use serde::Serialize;
use zeroize::Zeroizing;

use super::policy::canonical_env;
use super::project_base;
use crate::commands::Context;
use crate::commands::team::resolve_env;
use crate::config::process_env;
use crate::error::CliError;
use crate::share::{failed, identities, team_env};

/// Environment used when a command gets no `--env`.
pub const DEFAULT_ENV: &str = team::DEFAULT_ENV;

/// Stands for a secret in an env file that has no name.
const UNNAMED: &str = "SECRET";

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
    /// The value as other tools read the same line, when they disagree. Hide it too.
    pub other_reading: Option<Zeroizing<String>>,
    /// Files that define it, the one that wins first.
    pub defined_in: Vec<String>,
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
}

impl EnvValues {
    /// Variable names, sorted.
    pub fn names(&self) -> Vec<String> {
        self.variables
            .iter()
            .map(|variable| variable.name.clone())
            .collect()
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
        };
        by_name.insert(name, variable);
    }
    EnvValues {
        env: env.to_owned(),
        source: Source::Team,
        variables: by_name.into_values().collect(),
        files: Vec::new(),
    }
}

/// Loads `env` from the env files in the project root, in the load order of the detected
/// framework (see [`load_order`]). An environment without a file of its own is an error: loading
/// `.env` instead would run a production command with development values.
pub fn from_files(root: &Path, env: &str) -> Result<EnvValues, CliError> {
    let files = discover(root)?;
    let candidates: Vec<&EnvFile> = files
        .iter()
        .filter(|file| file.directory().is_empty() && !file.is_example())
        .collect();
    let detected = frameworks::detect(root);
    let framework = frameworks::primary(&detected);
    let order = load_order(framework, env);
    let canonical = canonical_env(env);
    // `.env.prod` and `production.env` belong to `production` too, although no framework lists
    // them. Only Cloudflare's tools read `.dev.vars`.
    let mut loaded: Vec<&EnvFile> = candidates
        .iter()
        .copied()
        .filter(|file| file.environment == canonical && !order.contains(&file.path))
        .filter(|file| !file.path.starts_with(".dev.vars"))
        .collect();
    // A plain `.dev.vars` holds development values.
    let order = order.iter();
    let order = order.filter(|path| canonical == DEFAULT_ENV || *path != ".dev.vars");
    loaded.extend(order.filter_map(|path| {
        let mut files = candidates.iter().copied();
        files.find(|file| file.path == *path)
    }));
    if canonical != DEFAULT_ENV && !loaded.iter().any(|file| file.environment == canonical) {
        return Err(missing_env(root, env, &candidates));
    }
    let alone = framework.and_then(|framework| {
        let mut files = loaded.iter();
        files.position(|file| framework.loads_alone(&file.path))
    });
    if let Some(last) = alone {
        loaded.truncate(last + 1);
    }

    let mut by_name: BTreeMap<String, Variable> = BTreeMap::new();
    for file in &loaded {
        for entry in file.document.unique_entries() {
            by_name
                .entry(entry.key.clone())
                .and_modify(|variable| variable.defined_in.push(file.path.clone()))
                .or_insert_with(|| Variable {
                    name: entry.key.clone(),
                    value: entry.value.clone(),
                    other_reading: entry.other_reading.clone(),
                    defined_in: vec![file.path.clone()],
                });
        }
    }
    Ok(EnvValues {
        env: env.to_owned(),
        source: Source::Files,
        variables: by_name.into_values().collect(),
        files: loaded.iter().map(|file| file.path.clone()).collect(),
    })
}

fn missing_env(root: &Path, env: &str, files: &[&EnvFile]) -> CliError {
    let mut known: BTreeSet<String> = files
        .iter()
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
pub fn linked_envs(root: &Path, values: &EnvValues) -> Vec<String> {
    let own = canonical_env(&values.env);
    let linked: BTreeSet<String> = values
        .files
        .iter()
        .filter_map(|file| std::fs::canonicalize(root.join(file)).ok())
        .filter_map(|target| {
            let name = target.file_name()?.to_str()?;
            Some(environment_of(name))
        })
        .filter(|env| *env != own && !matches!(env.as_str(), "default" | "local" | "example"))
        .filter(|env| team::is_valid_env_name(env))
        .collect();
    linked.into_iter().collect()
}

/// Env files that make up `env`, highest precedence first: the framework's load order for that
/// mode, with `.env.<env>.local` and `.env.<env>` added in front and `.env` at the end when the
/// framework does not list them (for example the generic framework only loads `.env`).
pub fn load_order(framework: Option<&Framework>, env: &str) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    if let Some(framework) = framework {
        for (template, path) in framework.load_order.iter().zip(framework.files_for(env)) {
            let skipped = env == "test" && framework.skip_in_test.contains(template);
            if !skipped && !order.contains(&path) {
                order.push(path);
            }
        }
    }
    let mut front: Vec<String> = [format!(".env.{env}.local"), format!(".env.{env}")]
        .into_iter()
        .filter(|path| !order.contains(path))
        .collect();
    front.append(&mut order);
    if !front.iter().any(|path| path == ".env") {
        front.push(".env".to_owned());
    }
    front
}

fn discover(root: &Path) -> Result<Vec<EnvFile>, CliError> {
    envfiles::discover(root).map_err(|error| failed("env_files", error.to_string()))
}

/// The one scrubber for every command that runs something: the secrets in `loaded`, in every env
/// file of the repository (templates excluded), in every team environment the user can open, and
/// in the current process environment. `identities` are keys that are open already.
pub fn scrub_set(
    ctx: &Context,
    identity: Option<&Path>,
    identities: Option<&Identities>,
    loaded: &[Variable],
) -> Result<Scrubber, CliError> {
    let mut pairs: team_env::Values = Vec::new();
    for variable in loaded {
        for value in std::iter::once(&variable.value).chain(&variable.other_reading) {
            pairs.push((variable.name.clone(), value.clone()));
        }
    }
    let mut folders = scrubbed_folders(&ctx.root);
    for folder in &folders {
        let workspace =
            Workspace::discover(folder).map_err(|error| failed("env_files", error.to_string()))?;
        for file in &workspace.env_files {
            if file.is_example() {
                continue;
            }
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
    }
    let root = std::fs::canonicalize(&ctx.root).unwrap_or_else(|_| ctx.root.clone());
    if !folders.contains(&root) {
        folders.push(root);
    }
    for folder in folders.iter().filter(|folder| Team::exists(folder)) {
        pairs.extend(team_pairs(ctx, folder, identity, identities)?);
    }
    let process = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    pairs.extend(secret_process_env(process));
    let pairs = pairs
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()));
    Scrubber::for_variables(pairs).map_err(|error| failed("scrub", error.to_string()))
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
            let secrets = line
                .split_whitespace()
                .filter(|word| is_sensitive("", word));
            found.extend(secrets.map(|word| (UNNAMED.to_owned(), Zeroizing::new(word.to_owned()))));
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

/// Whether `name` is set in envsift's own environment.
pub fn in_process_env(name: &str) -> bool {
    process_env(name).is_some()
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

    #[test]
    fn adds_env_specific_files_to_the_generic_order() {
        let generic = frameworks::framework("generic");
        assert_eq!(
            load_order(generic, "production"),
            [".env.production.local", ".env.production", ".env"]
        );
        let next = frameworks::framework("next");
        assert_eq!(
            load_order(next, "development"),
            [
                ".env.development.local",
                ".env.local",
                ".env.development",
                ".env"
            ]
        );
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
        };
        assert_eq!(linked_envs(root, &values), ["production"]);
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
