//! Where the broker gets values from: team mode (preferred) or the project's `.env*` files.
//!
//! Values stay in memory (zeroized on drop) and only ever reach a child process's environment.

use std::collections::BTreeMap;
use std::path::Path;

use envsift_core::envfiles::{self, EnvFile};
use envsift_core::frameworks::{self, Framework};
use envsift_core::rules;
use envsift_core::scrub::Scrubber;
use envsift_crypto::team::{self, Team};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::commands::Context;
use crate::config::process_env;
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
#[derive(Debug, Clone)]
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

/// The values of one environment.
#[derive(Debug, Clone)]
pub struct EnvValues {
    /// Environment name, for example `development`.
    pub env: String,
    /// Where the values come from.
    pub source: Source,
    /// Variables sorted by name.
    pub variables: Vec<Variable>,
}

impl EnvValues {
    /// Variable names, sorted.
    pub fn names(&self) -> Vec<String> {
        self.variables
            .iter()
            .map(|variable| variable.name.clone())
            .collect()
    }

    /// A scrubber that hides every value.
    pub fn scrubber(&self) -> Result<Scrubber, CliError> {
        let pairs = self.variables.iter().flat_map(|variable| {
            std::iter::once(&variable.value)
                .chain(&variable.other_reading)
                .map(move |value| (variable.name.as_str(), value.as_str()))
        });
        scrubber(pairs)
    }
}

/// Builds a scrubber from `(name, value)` pairs.
pub fn scrubber<'a, I>(pairs: I) -> Result<Scrubber, CliError>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    Scrubber::new(pairs).map_err(|error| failed("scrub", error.to_string()))
}

/// The environment name from `--env`, else [`DEFAULT_ENV`].
pub fn env_name(env: Option<&str>) -> Result<String, CliError> {
    let env = env.unwrap_or(DEFAULT_ENV);
    if !team::is_valid_env_name(env) {
        return Err(CliError::Usage(format!(
            "`{env}` is not a valid environment name"
        )));
    }
    Ok(env.to_owned())
}

/// Loads the values of `env`: from team mode when the team has that environment, else from
/// the project's env files in the framework's load order.
pub fn load(ctx: &Context, env: &str, identity: Option<&Path>) -> Result<EnvValues, CliError> {
    if let Some(team) = team_with_env(&ctx.root, env)? {
        let values = team_env::decrypt_env(ctx, &team, env, identity)?;
        return Ok(from_team(env, values));
    }
    from_files(&ctx.root, env)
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
    }
}

/// Loads `env` from the env files in the project root, in the load order of the detected
/// framework (see [`load_order`]).
pub fn from_files(root: &Path, env: &str) -> Result<EnvValues, CliError> {
    let files = discover(root)?;
    let detected = frameworks::detect(root);
    let framework = frameworks::primary(&detected);
    let order = load_order(framework, env);
    let mut loaded: Vec<&EnvFile> = order
        .iter()
        .filter_map(|path| files.iter().find(|file| file.path == *path))
        .collect();
    if framework.is_some_and(|framework| framework.exclusive) {
        loaded.truncate(1);
    }

    let mut by_name: BTreeMap<String, Variable> = BTreeMap::new();
    for file in loaded {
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
    })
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

/// Everything `envsift mask` hides: values from every env file in the project (templates
/// excluded), every team environment the user can decrypt, and secret-looking variables of
/// the current process environment.
pub fn mask_pairs(ctx: &Context, identity: Option<&Path>) -> Result<team_env::Values, CliError> {
    let mut pairs: team_env::Values = Vec::new();
    for file in discover(&ctx.root)? {
        if file.is_example() {
            continue;
        }
        for entry in &file.document.entries {
            for value in entry.readings() {
                pairs.push((entry.key.clone(), Zeroizing::new(value.to_owned())));
            }
        }
    }
    if Team::exists(&ctx.root) {
        pairs.extend(team_mask_pairs(ctx, identity)?);
    }
    let process = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    pairs.extend(secret_process_env(process));
    Ok(pairs)
}

/// Values of every team environment the user can decrypt. Environments that fail are skipped.
fn team_mask_pairs(ctx: &Context, identity: Option<&Path>) -> Result<team_env::Values, CliError> {
    let team = Team::load(&ctx.root)?;
    let identities = match identities::load(ctx, identity) {
        Ok(identities) => identities,
        Err(error) => {
            ctx.output.detail(&format!("skipped team values: {error}"));
            return Ok(Vec::new());
        }
    };
    let mut pairs = Vec::new();
    for env in team.environments()? {
        match team_env::decrypt_with(&team, &env, &identities) {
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
        if rules.is_secret_name(&name) || rules.is_secret_value(&name, &value) {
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
        assert_eq!(env_name(None).unwrap(), "development");
        assert_eq!(env_name(Some("production")).unwrap(), "production");
        assert!(env_name(Some("../x")).is_err());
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

        let development = from_files(root, "development").unwrap();
        assert_eq!(development.names(), ["A", "B"]);
        assert_eq!(development.variables[0].value.as_str(), "base");
        let (source, names) = defined_names(root, "development").unwrap();
        assert_eq!(source, Source::Files);
        assert_eq!(names, ["A", "B"]);
    }

    #[test]
    fn finds_secret_looking_process_variables() {
        let vars = vec![
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("MY_API_TOKEN".to_owned(), "abcdefghijkl".to_owned()),
            ("HOME".to_owned(), "/home/me".to_owned()),
        ];
        let found = secret_process_env(vars);
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["MY_API_TOKEN"]);
    }
}
