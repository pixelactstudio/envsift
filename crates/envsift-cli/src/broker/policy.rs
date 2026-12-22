//! What agents may use: `.envsift/agent.toml`.
//!
//! ```toml
//! # Live keys, such as `sk_live_...`, in any environment: ask first (the default).
//! live_keys = "grant"
//!
//! [environments.development]
//! allow = "auto"   # use the values without asking
//!
//! [environments.production]
//! allow = "grant"  # a person approves
//!
//! [environments.staging]
//! allow = "deny"   # never
//! ```
//!
//! Without a file (or for environments it does not list), development is `auto` and every other
//! environment is `grant`.
//!
//! An agent can edit the file, so the file alone cannot give more access. [`in_force`] compares
//! it with the policy a person last trusted (kept in the state directory). Stricter rules count
//! at once and are remembered; looser rules count after `envsift agent trust`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::environment_of;
use envsift_crypto::team;
use serde::{Deserialize, Serialize};

use super::caller::Person;
use super::project_key;
use super::seal::Seal;
use crate::commands::Context;
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::read_optional;

/// File name of the policy inside `.envsift`.
pub const FILE: &str = "agent.toml";
/// Kind of the sealed records with trusted policies.
const RECORD: &str = "policy";

/// What agents may do with an environment. Sorts from loose to strict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Allow {
    /// Use the values without asking.
    Auto,
    /// Use the values after a person approved, for some minutes or for one run.
    Grant,
    /// Never use the values.
    Deny,
}

impl Allow {
    /// Lowercase name, as in the policy file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Grant => "grant",
            Self::Deny => "deny",
        }
    }
}

/// `production` for `prod`, `development` for `dev`. The policy treats both names the same.
pub fn canonical_env(env: &str) -> String {
    environment_of(&format!(".env.{env}"))
}

/// The default for an environment that the policy file does not list.
fn default_allow(canonical: &str) -> Allow {
    if canonical == team::DEFAULT_ENV {
        Allow::Auto
    } else {
        Allow::Grant
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    live_keys: Option<Allow>,
    #[serde(default)]
    environments: BTreeMap<String, EnvPolicy>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvPolicy {
    allow: Allow,
}

/// The agent policy of a project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    environments: BTreeMap<String, Allow>,
    live_keys: Option<Allow>,
}

impl Policy {
    /// Path of the policy file under `root`.
    pub fn path(root: &Path) -> PathBuf {
        root.join(team::DIR).join(FILE)
    }

    /// Parses the policy file. Unknown keys are errors: a typo must not switch a rule off.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let file: PolicyFile = toml::from_str(text)?;
        let environments = file
            .environments
            .into_iter()
            .map(|(env, policy)| (env, policy.allow))
            .collect();
        Ok(Self {
            environments,
            live_keys: file.live_keys,
        })
    }

    /// What agents may do with `env`.
    pub fn allow(&self, env: &str) -> Allow {
        let canonical = canonical_env(env);
        self.environments
            .iter()
            .filter(|(name, _)| canonical_env(name) == canonical)
            .map(|(_, allow)| *allow)
            .max()
            .unwrap_or_else(|| default_allow(&canonical))
    }

    /// What agents may do with live keys, whatever environment they are in.
    pub fn live_keys(&self) -> Allow {
        self.live_keys.unwrap_or(Allow::Grant)
    }

    /// The stricter rule of both policies, for everything one of them mentions.
    fn stricter(&self, other: &Self) -> Self {
        let names: BTreeSet<&String> = self
            .environments
            .keys()
            .chain(other.environments.keys())
            .collect();
        Self {
            environments: names
                .into_iter()
                .map(|name| (name.clone(), self.allow(name).max(other.allow(name))))
                .collect(),
            live_keys: self
                .live_keys
                .or(other.live_keys)
                .map(|_| self.live_keys().max(other.live_keys())),
        }
    }

    /// Rules where `self` allows more than `other`.
    fn looser_than(&self, other: &Self) -> Vec<Change> {
        self.changes_from(other)
            .into_iter()
            .filter(|change| change.to < change.from)
            .collect()
    }

    /// Rules that differ between `before` and `self`.
    pub fn changes_from(&self, before: &Self) -> Vec<Change> {
        let names: BTreeSet<&String> = self
            .environments
            .keys()
            .chain(before.environments.keys())
            .collect();
        let environments = names
            .into_iter()
            .map(|name| (name.clone(), before.allow(name), self.allow(name)));
        let live_keys = ("live keys".to_owned(), before.live_keys(), self.live_keys());
        environments
            .chain([live_keys])
            .filter(|(_, from, to)| from != to)
            .map(|(what, from, to)| Change { what, from, to })
            .collect()
    }
}

/// One rule that changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// Environment name, or `live keys`.
    pub what: String,
    pub from: Allow,
    pub to: Allow,
}

impl Change {
    /// `production: deny → auto`.
    pub fn text(&self) -> String {
        format!(
            "{}: {} → {}",
            self.what,
            self.from.as_str(),
            self.to.as_str()
        )
    }
}

/// The policy a person trusted for one folder.
#[derive(Debug, Serialize, Deserialize)]
struct Trusted {
    folder: String,
    policy: Policy,
}

/// The policy file of one folder, and what of it counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPolicy {
    /// Absolute path of the folder with `.envsift/`.
    pub folder: PathBuf,
    /// What the file says; the defaults when there is no file.
    pub file: Policy,
    /// What counts: never looser than what a person trusted.
    pub in_force: Policy,
    /// Whether there is a file.
    exists: bool,
}

impl FolderPolicy {
    /// Looser rules in the file that nobody trusted yet.
    pub fn untrusted(&self) -> Vec<Change> {
        self.file.looser_than(&self.in_force)
    }

    fn record(state: &Path, folder: &Path) -> PathBuf {
        let key = project_key(&folder.to_string_lossy());
        state.join("trust").join(format!("{key}.policy"))
    }

    fn load(state: &Path, folder: &Path) -> Result<Option<Self>, CliError> {
        let text = read_optional(&Policy::path(folder))?;
        let record = Self::record(state, folder);
        if text.is_none() && !record.exists() {
            return Ok(None);
        }
        let seal = Seal::open(state)?;
        let trusted = seal
            .read::<Trusted>(&record, RECORD)
            .filter(|trusted| Path::new(&trusted.folder) == folder)
            .map(|trusted| trusted.policy)
            .unwrap_or_default();
        let exists = text.is_some();
        let file = text
            .as_deref()
            .map_or(Ok(Policy::default()), Policy::parse)
            .map_err(|error| {
                let path = Policy::path(folder);
                failed(
                    "agent_policy",
                    format!("{} is not valid: {error}", path.display()),
                )
            })?;
        let in_force = file.stricter(&trusted);
        // Remember rules that got stricter, so an agent cannot take them back.
        if !in_force.changes_from(&trusted).is_empty() {
            Self::save(state, folder, &in_force)?;
        }
        Ok(Some(Self {
            folder: folder.to_path_buf(),
            file,
            in_force,
            exists,
        }))
    }

    fn save(state: &Path, folder: &Path, policy: &Policy) -> Result<(), CliError> {
        let record = Trusted {
            folder: folder.to_string_lossy().into_owned(),
            policy: policy.clone(),
        };
        Seal::open(state)?.write(&Self::record(state, folder), RECORD, &record)
    }

    /// Makes the file count as it is now. Only a person can do this.
    pub fn trust(&self, _person: &Person, state: &Path) -> Result<(), CliError> {
        if self.exists {
            return Self::save(state, &self.folder, &self.file);
        }
        let record = Self::record(state, &self.folder);
        fs::remove_file(&record)
            .map_err(|error| CliError::io(format!("removing {}", record.display()), error))
    }
}

/// The policy files that apply in `root`: its own and those of the folders above it, so running
/// in a subfolder does not avoid the rules of the project.
pub fn folders(state: &Path, root: &Path) -> Result<Vec<FolderPolicy>, CliError> {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut found = Vec::new();
    for folder in root.ancestors() {
        found.extend(FolderPolicy::load(state, folder)?);
    }
    Ok(found)
}

/// The policy that counts for `root`. When several folders mention an environment, the strictest
/// rule wins. Warns about looser rules that nobody trusted yet.
pub fn in_force(ctx: &Context) -> Result<Policy, CliError> {
    let mut policy = Policy::default();
    for folder in folders(&ctx.paths.state, &ctx.root)? {
        let untrusted = folder.untrusted();
        if !untrusted.is_empty() {
            let changes: Vec<String> = untrusted.iter().map(Change::text).collect();
            ctx.output.warn(&format!(
                "{} allows agents more than you trusted, so these rules do not count yet: {}. \
                 Review them with `envsift agent trust`",
                Policy::path(&folder.folder).display(),
                changes.join(", ")
            ));
        }
        for (env, allow) in folder.in_force.environments {
            let rule = policy.environments.entry(env).or_insert(allow);
            *rule = allow.max(*rule);
        }
        policy.live_keys = policy.live_keys.max(folder.in_force.live_keys);
    }
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::output::Output;

    const PRODUCTION: &str = "[environments.production]\nallow = ";

    fn context(root: &Path) -> Context {
        Context {
            output: Output::plain(),
            paths: Paths {
                config: root.join("config"),
                state: root.join("state"),
            },
            root: root.join("project"),
        }
    }

    fn write_policy(folder: &Path, text: &str) {
        let path = Policy::path(folder);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn trust(ctx: &Context) {
        for folder in folders(&ctx.paths.state, &ctx.root).unwrap() {
            let person = Person::for_tests();
            folder.trust(&person, &ctx.paths.state).unwrap();
        }
    }

    #[test]
    fn defaults_to_auto_for_development_only() {
        let policy = Policy::default();
        assert_eq!(policy.allow("development"), Allow::Auto);
        assert_eq!(policy.allow("dev"), Allow::Auto);
        assert_eq!(policy.allow("production"), Allow::Grant);
        assert_eq!(policy.allow("staging"), Allow::Grant);
        assert_eq!(policy.live_keys(), Allow::Grant);
    }

    #[test]
    fn reads_the_policy_file() {
        let text = "live_keys = \"deny\"\n[environments.development]\nallow = \"deny\"\n\n\
                    [environments.preview]\nallow = \"auto\"\n";
        let policy = Policy::parse(text).unwrap();
        assert_eq!(policy.allow("development"), Allow::Deny);
        assert_eq!(policy.allow("preview"), Allow::Auto);
        assert_eq!(policy.allow("production"), Allow::Grant);
        assert_eq!(policy.live_keys(), Allow::Deny);
        assert_eq!(Policy::parse("").unwrap(), Policy::default());
        for broken in [
            "[environments.x]\nallow = \"maybe\"\n",
            "[environment.production]\nallow = \"deny\"\n",
            "[environments.production]\nalow = \"deny\"\n",
        ] {
            assert!(Policy::parse(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn short_names_follow_the_same_rule() {
        let policy = Policy::parse(&format!("{PRODUCTION}\"deny\"\n")).unwrap();
        assert_eq!(policy.allow("prod"), Allow::Deny);
        let policy = Policy::parse("[environments.prod]\nallow = \"deny\"\n").unwrap();
        assert_eq!(policy.allow("production"), Allow::Deny);
    }

    #[test]
    fn looser_rules_wait_for_a_person() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        fs::create_dir_all(&ctx.root).unwrap();
        let production = |ctx: &Context| in_force(ctx).unwrap().allow("production");
        assert_eq!(production(&ctx), Allow::Grant);

        write_policy(
            &ctx.root,
            &format!("live_keys = \"auto\"\n{PRODUCTION}\"auto\"\n"),
        );
        assert_eq!(production(&ctx), Allow::Grant);
        assert_eq!(in_force(&ctx).unwrap().live_keys(), Allow::Grant);
        let waiting = folders(&ctx.paths.state, &ctx.root).unwrap()[0].untrusted();
        let waiting: Vec<String> = waiting.iter().map(Change::text).collect();
        assert_eq!(
            waiting,
            ["production: grant → auto", "live keys: grant → auto"]
        );

        trust(&ctx);
        assert_eq!(production(&ctx), Allow::Auto);
        assert_eq!(in_force(&ctx).unwrap().live_keys(), Allow::Auto);
        let trusted = &folders(&ctx.paths.state, &ctx.root).unwrap()[0];
        assert_eq!(trusted.untrusted(), Vec::<Change>::new());
    }

    #[test]
    fn stricter_rules_count_at_once_and_stay() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        write_policy(&ctx.root, &format!("{PRODUCTION}\"deny\"\n"));
        let production = |ctx: &Context| in_force(ctx).unwrap().allow("production");
        assert_eq!(production(&ctx), Allow::Deny);

        write_policy(&ctx.root, "");
        assert_eq!(production(&ctx), Allow::Deny);
        fs::remove_dir_all(ctx.root.join(".envsift")).unwrap();
        assert_eq!(production(&ctx), Allow::Deny);

        trust(&ctx);
        assert_eq!(production(&ctx), Allow::Grant);
        let left = folders(&ctx.paths.state, &ctx.root).unwrap();
        assert_eq!(left, Vec::<FolderPolicy>::new());
    }

    #[test]
    fn rules_apply_in_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = context(dir.path());
        write_policy(&ctx.root, &format!("{PRODUCTION}\"deny\"\n"));
        let app = ctx.root.join("apps").join("web");
        write_policy(&app, &format!("{PRODUCTION}\"grant\"\n"));
        ctx.root = app;
        assert_eq!(in_force(&ctx).unwrap().allow("production"), Allow::Deny);
    }

    #[test]
    fn a_policy_that_was_trusted_elsewhere_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        write_policy(&ctx.root, &format!("{PRODUCTION}\"auto\"\n"));
        trust(&ctx);
        let mut other = context(dir.path());
        other.root = dir.path().join("other");
        write_policy(&other.root, &format!("{PRODUCTION}\"auto\"\n"));
        let folder = |ctx: &Context| fs::canonicalize(&ctx.root).unwrap();
        fs::copy(
            FolderPolicy::record(&ctx.paths.state, &folder(&ctx)),
            FolderPolicy::record(&ctx.paths.state, &folder(&other)),
        )
        .unwrap();
        assert_eq!(in_force(&other).unwrap().allow("production"), Allow::Grant);
    }
}
