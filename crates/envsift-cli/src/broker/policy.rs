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
//!
//! # Commands of agents get fake keys where that works, see [`super::fakes`].
//! [variables.ACME_API_KEY]
//! hosts = ["api.acme.example"]      # where the real key may go
//! sent_in = ["header:x-api-key"]    # instead of the `Authorization` header
//!
//! [variables."SMTP_*"]
//! fake = false                      # the real value, always
//! commands = ["npm test", "npm run mail:*"]   # nothing else gets it
//! ```
//!
//! Without a file (or for environments it does not list), development is `auto` and every other
//! environment is `grant`.
//!
//! An agent can edit the file, so the file alone cannot give more access. [`in_force`] compares
//! it with the policy a person last trusted (kept in the state directory). Stricter rules count
//! at once and are remembered; looser rules count after `envsift agent trust`. A list of `hosts`
//! is both: the key is a fake at once, and goes to those hosts after a person trusted them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::envfiles::{canonical, environment_of};
use envsift_proxy::without_tls;
use serde::{Deserialize, Serialize};

use super::caller::Person;
use super::project_key;
use super::seal::Seal;
use super::values::{DEFAULT_ENV, Variable};
use crate::commands::Context;
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::read_optional;

/// Folder with the settings of a project.
pub const DIR: &str = ".envsift";
/// File name of the policy inside [`DIR`].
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
    if canonical == DEFAULT_ENV {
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
    #[serde(default)]
    variables: BTreeMap<String, VariablePolicy>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvPolicy {
    allow: Allow,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VariablePolicy {
    #[serde(default = "yes")]
    fake: bool,
    #[serde(default)]
    hosts: BTreeSet<String>,
    #[serde(default)]
    sent_in: BTreeSet<String>,
    commands: Option<Patterns>,
}

/// Texts with `*` for any text.
type Patterns = BTreeSet<String>;

fn yes() -> bool {
    true
}

impl VariablePolicy {
    /// What is wrong with it.
    fn mistake(&self) -> Option<String> {
        let is_place = |place: &&String| {
            let named = ["header:", "query:", "message:"];
            let is_named = named.iter().any(|kind| {
                let name = place.strip_prefix(kind);
                name.is_some_and(|name| !name.is_empty())
            });
            is_named || matches!(place.as_str(), "path" | "body")
        };
        if let Some(place) = self.sent_in.iter().find(|place| !is_place(place)) {
            return Some(format!(
                "`{place}` is not `header:<name>`, `query:<name>`, `message:<field>`, `path` or \
                 `body`"
            ));
        }
        let is_host = |host: &&String| !host.is_empty() && !host.contains(char::is_whitespace);
        let wrong = self.hosts.iter().find(|host| !is_host(host));
        wrong.map(|host| format!("`{host}` is not a host"))
    }
}

/// What the policy says about a variable. The default says nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    /// Whether a command gets the real value where a fake one would do.
    pub real: bool,
    /// Hosts that the real key may go to, besides the ones that envsift knows.
    pub hosts: BTreeSet<String>,
    /// Where it may be in a request, when that is not what envsift knows.
    pub sent_in: BTreeSet<String>,
    /// Lists of command lines, with `*` for any text. Only a command that is on every list gets
    /// the variable.
    pub commands: BTreeSet<Patterns>,
    /// Whether it named hosts that nobody trusts. Then the command gets a fake, also of a key
    /// that envsift does not know, and `hosts` is empty.
    #[serde(default)]
    pub waits: bool,
}

impl Rule {
    /// Whether the command gets a fake, also of a key that envsift does not know. Naming a host
    /// for a key says that it must not go anywhere else.
    pub fn is_faked(&self) -> bool {
        self.waits || !self.hosts.is_empty()
    }

    /// Whether a command gets the variable at all.
    pub fn allows_command(&self, argv: &[String]) -> bool {
        let line = argv.join(" ");
        let mut lists = self.commands.iter();
        lists.all(|list| list.iter().any(|command| matches(command, &line)))
    }

    /// Only what both rules allow.
    fn stricter(&self, other: &Self) -> Self {
        let both = |ours: &BTreeSet<String>, theirs: &BTreeSet<String>| -> BTreeSet<String> {
            ours.intersection(theirs).cloned().collect()
        };
        let mut sent_in = both(&self.sent_in, &other.sent_in);
        if sent_in.is_empty() {
            // Without any place the usual header would count, which nobody has asked for.
            sent_in.clone_from(&other.sent_in);
        }
        let hosts = both(&self.hosts, &other.hosts);
        // Without the hosts it would be the real key again, for every host.
        let waits = hosts.is_empty() && (self.is_faked() || other.is_faked());
        Self {
            real: self.real && other.real && !waits,
            hosts,
            sent_in,
            commands: on_every_list(&self.commands, &other.commands),
            waits,
        }
    }

    /// Adds a rule with another pattern for the same variable.
    fn add(&mut self, other: &Self) {
        self.real |= other.real;
        self.hosts.extend(other.hosts.iter().cloned());
        self.sent_in.extend(other.sent_in.iter().cloned());
        self.commands = on_every_list(&self.commands, &other.commands);
        self.waits |= other.waits;
    }

    fn text(&self) -> String {
        let list = |items: &BTreeSet<String>| {
            let items: Vec<&str> = items.iter().map(String::as_str).collect();
            items.join(", ")
        };
        let mut parts = Vec::new();
        if self.waits {
            parts.push("fake".to_owned());
        }
        if self.real {
            parts.push("real value".to_owned());
        }
        if !self.hosts.is_empty() {
            parts.push(format!("real for {}", list(&self.hosts)));
        }
        if !self.sent_in.is_empty() {
            parts.push(format!("sent in {}", list(&self.sent_in)));
        }
        for commands in &self.commands {
            parts.push(format!("only for `{}`", list(commands)));
        }
        if parts.is_empty() {
            parts.push("default".to_owned());
        }
        parts.join(", ")
    }
}

/// The lists of both, without those that say nothing more than another one.
fn on_every_list(ours: &BTreeSet<Patterns>, theirs: &BTreeSet<Patterns>) -> BTreeSet<Patterns> {
    // A pattern that fits another pattern fits everything that one does.
    let includes = |wide: &Patterns, narrow: &Patterns| {
        let mut narrow = narrow.iter();
        narrow.all(|narrow| wide.iter().any(|wide| matches(wide, narrow)))
    };
    let all: BTreeSet<&Patterns> = ours.union(theirs).collect();
    let is_pointless = |list: &Patterns| {
        all.iter().copied().any(|other| {
            other != list && includes(list, other) && (!includes(other, list) || other < list)
        })
    };
    let needed = all.iter().copied().filter(|list| !is_pointless(list));
    needed.cloned().collect()
}

/// Whether `text` fits a pattern where `*` stands for any text.
pub(super) fn matches(pattern: &str, text: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(start) else {
        return false;
    };
    let (middle, end) = rest.rsplit_once('*').unwrap_or(("", rest));
    for part in middle.split('*') {
        let Some(at) = text.find(part) else {
            return false;
        };
        text = &text[at + part.len()..];
    }
    text.ends_with(end)
}

/// The agent policy of a project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    environments: BTreeMap<String, Allow>,
    live_keys: Option<Allow>,
    /// By name, with `*` for any text.
    #[serde(default)]
    variables: BTreeMap<String, Rule>,
}

impl Policy {
    /// Path of the policy file under `root`.
    pub fn path(root: &Path) -> PathBuf {
        root.join(DIR).join(FILE)
    }

    /// Parses the policy file. Unknown keys are errors: a typo must not switch a rule off.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let file: PolicyFile = toml::from_str(text)?;
        for (name, policy) in &file.variables {
            if let Some(mistake) = policy.mistake() {
                let message = format!("[variables.{name}]: {mistake}");
                return Err(serde::de::Error::custom(message));
            }
        }
        let variables = file.variables.into_iter().map(|(name, policy)| {
            let rule = Rule {
                real: !policy.fake,
                hosts: policy.hosts,
                sent_in: policy.sent_in,
                commands: policy.commands.into_iter().collect(),
                waits: false,
            };
            (name, rule)
        });
        let environments = file
            .environments
            .into_iter()
            .map(|(env, policy)| (env, policy.allow))
            .collect();
        Ok(Self {
            environments,
            live_keys: file.live_keys,
            variables: variables.collect(),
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

    /// What the policy says about the variable `name`, from every pattern that fits.
    pub fn rule(&self, name: &str) -> Rule {
        let mut rule = Rule::default();
        for (pattern, found) in &self.variables {
            if matches(pattern, name) {
                rule.add(found);
            }
        }
        // A wider rule that a person trusted does not make up for the one that waits.
        rule.real &= !rule.waits;
        rule
    }

    /// The names in the policy, with `*` for any text, whose rules send the variable `name` to
    /// `host`. When `host` is empty, those that give the real value to commands.
    pub fn rules_that_give(&self, name: &str, host: &str) -> impl Iterator<Item = &str> {
        let found = self.variables.iter().filter(move |(pattern, rule)| {
            let gives = match host {
                "" => rule.real,
                _ => rule.hosts.contains(host),
            };
            gives && matches(pattern, name)
        });
        found.map(|(pattern, _)| pattern.as_str())
    }

    /// What the policy says about a variable and the ones whose secrets it holds. A person wrote
    /// the rules, but whoever can write to an env file decides what a name stands for. So a key
    /// goes only where the rules for both names allow it.
    pub fn rule_for(&self, variable: &Variable) -> Rule {
        let own = self.rule(&variable.name);
        let held = variable.secrets_from().into_iter();
        let held = held.map(|name| self.rule(name));
        match held.reduce(|rule, other| rule.stricter(&other)) {
            None => own,
            Some(held) => Rule {
                // The command gets the same value under the other name.
                real: held.real,
                ..own.stricter(&held)
            },
        }
    }

    /// Hosts that probably do not do what they should, one sentence each: a service on this
    /// computer seldom has a certificate, and the rule does not say that it needs none.
    pub fn doubts(&self) -> Vec<String> {
        let hosts = self.variables.values().flat_map(|rule| &rule.hosts);
        let hosts: BTreeSet<&String> = hosts.collect();
        let doubts = hosts.into_iter().filter_map(|host| {
            let plain = without_tls(host)?;
            Some(format!(
                "{host} gets the real key over HTTPS only. For a program on this computer without \
                 HTTPS, write `{plain}` in `hosts`."
            ))
        });
        doubts.collect()
    }

    /// The rule that is written for exactly this pattern.
    fn written(&self, pattern: &str) -> Rule {
        self.variables.get(pattern).cloned().unwrap_or_default()
    }

    /// The stricter rule of both policies, for everything one of them mentions.
    fn stricter(&self, other: &Self) -> Self {
        let names: BTreeSet<&String> = self
            .environments
            .keys()
            .chain(other.environments.keys())
            .collect();
        let patterns: BTreeSet<&String> = self
            .variables
            .keys()
            .chain(other.variables.keys())
            .collect();
        let rules = patterns.into_iter().map(|pattern| {
            let rule = self.written(pattern).stricter(&other.written(pattern));
            (pattern.clone(), rule)
        });
        Self {
            variables: rules.filter(|(_, rule)| *rule != Rule::default()).collect(),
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
        let mut changes = self.changes_from(other);
        changes.retain(|change| change.is_looser);
        changes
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
        let allowed = environments
            .chain([live_keys])
            .map(|(what, from, to)| Change {
                what,
                from: from.as_str().to_owned(),
                to: to.as_str().to_owned(),
                is_looser: to < from,
            });
        let patterns: BTreeSet<&String> = self
            .variables
            .keys()
            .chain(before.variables.keys())
            .collect();
        let rules = patterns.into_iter().map(|pattern| {
            let (from, to) = (before.written(pattern), self.written(pattern));
            Change {
                what: pattern.clone(),
                from: from.text(),
                to: to.text(),
                is_looser: to.stricter(&from) != to,
            }
        });
        let changes = allowed.chain(rules);
        changes.filter(|change| change.from != change.to).collect()
    }
}

/// One rule that changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// Environment, `live keys`, or variable.
    pub what: String,
    pub from: String,
    pub to: String,
    /// Whether it gives agents more.
    #[serde(skip)]
    is_looser: bool,
}

impl Change {
    /// `production: deny → auto`.
    pub fn text(&self) -> String {
        format!("{}: {} → {}", self.what, self.from, self.to)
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

    /// What to say about [`untrusted`](Self::untrusted) rules. `None` when there are none.
    fn waiting_text(&self) -> Option<String> {
        let untrusted = self.untrusted();
        if untrusted.is_empty() {
            return None;
        }
        let changes: Vec<String> = untrusted.iter().map(Change::text).collect();
        let rules = self.in_force.variables.iter();
        let fake = rules.filter(|(_, rule)| rule.waits);
        let fake: Vec<&str> = fake.map(|(pattern, _)| pattern.as_str()).collect();
        let until_then = if fake.is_empty() {
            String::new()
        } else {
            let fake = fake.join(", ");
            format!(
                ". Until then commands get a fake for {fake}, and none of these rules lets the \
                 real key out"
            )
        };
        Some(format!(
            "{} allows agents more than you trusted, so these rules do not count yet: {}. Review \
             them with `envsift agent trust`{until_then}",
            Policy::path(&self.folder).display(),
            changes.join(", ")
        ))
    }

    /// What counts in a folder with all of these policies. The strictest rule wins.
    pub fn combine(folders: Vec<Self>) -> Policy {
        let mut policy = Policy::default();
        for folder in folders {
            for (env, allow) in folder.in_force.environments {
                let rule = policy.environments.entry(env).or_insert(allow);
                *rule = allow.max(*rule);
            }
            for (pattern, rule) in folder.in_force.variables {
                let rule = match policy.variables.get(&pattern) {
                    Some(known) => known.stricter(&rule),
                    None => rule,
                };
                policy.variables.insert(pattern, rule);
            }
            policy.live_keys = policy.live_keys.max(folder.in_force.live_keys);
        }
        policy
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
    let root = canonical(root);
    let mut found = Vec::new();
    for folder in root.ancestors() {
        found.extend(FolderPolicy::load(state, folder)?);
    }
    Ok(found)
}

/// The policy that counts for `root`. When several folders mention an environment, the strictest
/// rule wins. Warns about looser rules that nobody trusted yet.
pub fn in_force(ctx: &Context) -> Result<Policy, CliError> {
    let folders = folders(&ctx.paths.state, &ctx.root)?;
    for folder in &folders {
        warn_about_untrusted(ctx, folder);
    }
    Ok(FolderPolicy::combine(folders))
}

/// [`in_force`] for the values of `files`. An app can load the file of another folder, through a
/// link or a compose file, and then the rules of that folder count too. Warns about those only.
pub fn in_force_for(ctx: &Context, files: &[PathBuf]) -> Result<Policy, CliError> {
    let own = folders(&ctx.paths.state, &ctx.root)?;
    let others = folders_beside(&ctx.paths.state, &own, files)?;
    for folder in &others {
        warn_about_untrusted(ctx, folder);
    }
    Ok(FolderPolicy::combine([own, others].concat()))
}

/// The policy files that apply to `files`, without those in `known`.
pub fn folders_beside(
    state: &Path,
    known: &[FolderPolicy],
    files: &[PathBuf],
) -> Result<Vec<FolderPolicy>, CliError> {
    let mut found: Vec<FolderPolicy> = Vec::new();
    for folder in files.iter().filter_map(|file| file.parent()) {
        for policy in folders(state, folder)? {
            let mut all = known.iter().chain(&found);
            if all.all(|known| known.folder != policy.folder) {
                found.push(policy);
            }
        }
    }
    Ok(found)
}

fn warn_about_untrusted(ctx: &Context, folder: &FolderPolicy) {
    if let Some(text) = folder.waiting_text() {
        ctx.output.warn(&text);
    }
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
    fn rules_for_variables_match_names_and_commands() {
        let text = "[variables.ACME_API_KEY]\nhosts = [\"api.acme.example\"]\n\
                    [variables.\"SMTP_*\"]\nfake = false\n\
                    commands = [\"npm test\", \"npm run mail:*\"]\n";
        let policy = Policy::parse(text).unwrap();
        assert_eq!(policy.rule("PORT"), Rule::default());
        assert!(
            policy
                .rule("ACME_API_KEY")
                .hosts
                .contains("api.acme.example")
        );
        let smtp = policy.rule("SMTP_PASSWORD");
        assert!(smtp.real);
        let allows = |line: &str| {
            let argv: Vec<String> = line.split(' ').map(str::to_owned).collect();
            smtp.allows_command(&argv)
        };
        assert!(allows("npm test") && allows("npm run mail:send --all"));
        assert!(!allows("npm test --all") && !allows("env") && !allows("xnpm test"));
        for broken in [
            "[variables.A]\nhosts = [\"a b\"]\n",
            "[variables.A]\nsent_in = [\"header\"]\n",
            "[variables.A]\nfakes = false\n",
        ] {
            assert!(Policy::parse(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn looser_rules_for_variables_wait_for_a_person_too() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let rule = |ctx: &Context| in_force(ctx).unwrap().rule("KEY");
        let untrusted = |ctx: &Context| -> Vec<String> {
            let folders = folders(&ctx.paths.state, &ctx.root).unwrap();
            folders[0].untrusted().iter().map(Change::text).collect()
        };
        write_policy(
            &ctx.root,
            "[variables.KEY]\nfake = false\nhosts = [\"a.example\"]\ncommands = [\"npm test\"]\n",
        );
        // The list of commands takes something away, so it counts at once.
        let only_for = |command: &str| {
            let list = BTreeSet::from([command.to_owned()]);
            BTreeSet::from([list])
        };
        let first = rule(&ctx);
        assert!(!first.real);
        assert_eq!(first.hosts, BTreeSet::new());
        assert_eq!(first.commands, only_for("npm test"));
        let after = "real value, real for a.example, only for `npm test`";
        let change = format!("KEY: fake, only for `npm test` → {after}");
        assert_eq!(untrusted(&ctx), [change]);

        trust(&ctx);
        assert!(rule(&ctx).real);
        assert_eq!(untrusted(&ctx), Vec::<String>::new());
        write_policy(
            &ctx.root,
            "[variables.KEY]\nhosts = [\"a.example\", \"evil.example\"]\n",
        );
        let changed = rule(&ctx);
        assert_eq!(changed.hosts, BTreeSet::from(["a.example".to_owned()]));
        assert_eq!(changed.commands, only_for("npm test"));
        // What is stricter stays, also when the file is changed back.
        assert!(!changed.real);
        write_policy(&ctx.root, "[variables.KEY]\nfake = false\n");
        assert!(!rule(&ctx).real);
    }

    #[test]
    fn hosts_that_nobody_trusted_make_the_key_fake() {
        let hosts = "hosts = [\"a.example\"]\n";
        let real = "fake = false\n";
        for (name, rules) in [
            ("KEY", hosts.to_owned()),
            ("KEY", format!("{real}{hosts}")),
            ("K*", hosts.to_owned()),
            ("K*", format!("{real}{hosts}")),
            ("*", hosts.to_owned()),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ctx = context(dir.path());
            let write = |rules: &str| {
                write_policy(&ctx.root, &format!("[variables.\"{name}\"]\n{rules}"));
            };
            let rule = || in_force(&ctx).unwrap().rule("KEY");
            let is_fake_everywhere = |step: &str| {
                let rule = rule();
                let is_fake = rule.is_faked() && !rule.real && rule.hosts.is_empty();
                assert!(is_fake, "{name}, {step}: {rule:?}");
            };
            write(&rules);
            is_fake_everywhere("new");
            // It stays that way: whoever added the rule cannot take it back.
            write("");
            is_fake_everywhere("taken back");

            write(&rules);
            trust(&ctx);
            let trusted = Policy::parse(&format!("[variables.KEY]\n{rules}")).unwrap();
            assert_eq!(rule(), trusted.rule("KEY"));
            // Another host, or none, is a new rule. The key does not get real because of it.
            write("hosts = [\"b.example\"]\n");
            is_fake_everywhere("other host");
            write(&rules);
            trust(&ctx);
            write("commands = [\"npm test\"]\n");
            is_fake_everywhere("no host");
            trust(&ctx);
            assert!(!rule().is_faked(), "{name}");
        }
    }

    #[test]
    fn hosts_that_wait_count_more_than_a_wider_rule() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        let wide = "[variables.\"*\"]\nfake = false\n";
        write_policy(&ctx.root, wide);
        trust(&ctx);
        assert!(in_force(&ctx).unwrap().rule("KEY").real);
        let narrow = "[variables.KEY]\nhosts = [\"a.example\"]\n";
        write_policy(&ctx.root, &format!("{wide}{narrow}"));
        let policy = in_force(&ctx).unwrap();
        assert!(policy.rule("KEY").is_faked() && !policy.rule("KEY").real);
        assert!(policy.rule("OTHER").real);

        let folder = &folders(&ctx.paths.state, &ctx.root).unwrap()[0];
        let note = folder.waiting_text().unwrap();
        for part in [
            "KEY: fake → real for a.example",
            "Until then commands get a fake for KEY,",
        ] {
            assert!(note.contains(part), "{note}");
        }
        trust(&ctx);
        let folder = &folders(&ctx.paths.state, &ctx.root).unwrap()[0];
        assert_eq!(folder.waiting_text(), None);
    }

    #[test]
    fn doubts_hosts_on_this_computer_without_http() {
        let hosts = "hosts = [\"127.0.0.1:48400\", \"http://localhost:3000\", \"a.example\"]\n";
        let policy = Policy::parse(&format!("[variables.KEY]\n{hosts}")).unwrap();
        let doubts = policy.doubts();
        assert_eq!(doubts.len(), 1, "{doubts:?}");
        assert!(doubts[0].contains("`http://127.0.0.1:48400`"), "{doubts:?}");
    }

    #[test]
    fn a_command_has_to_be_on_every_list() {
        let text = "[variables.\"API_*\"]\ncommands = [\"npm *\"]\n\
                    [variables.API_TOKEN]\ncommands = [\"npm test\", \"make\"]\n";
        let both = Policy::parse(text).unwrap().rule("API_TOKEN");
        let allows = |rule: &Rule, line: &str| {
            let argv: Vec<String> = line.split(' ').map(str::to_owned).collect();
            rule.allows_command(&argv)
        };
        assert!(allows(&both, "npm test"));
        assert!(!allows(&both, "make") && !allows(&both, "npm start"));

        // A list that is narrower in every way is enough.
        let list = |command: &str| BTreeSet::from([BTreeSet::from([command.to_owned()])]);
        let (wide, narrow) = (list("npm *"), list("npm run mail:*"));
        assert_eq!(on_every_list(&wide, &narrow), narrow);
        assert_eq!(on_every_list(&narrow, &wide), narrow);
        assert_eq!(on_every_list(&wide, &wide), wide);
        assert_eq!(on_every_list(&wide, &BTreeSet::new()), wide);
        // Both fit the same commands. One of them stays.
        let same = on_every_list(&list("npm **"), &wide);
        assert_eq!(same.len(), 1);
    }

    #[test]
    fn a_place_that_nobody_trusted_does_not_lead_to_the_usual_one() {
        let rule = |sent_in: &[&str]| Rule {
            sent_in: sent_in.iter().map(|place| (*place).to_owned()).collect(),
            ..Rule::default()
        };
        let trusted = rule(&["header:x-a"]);
        for file in [rule(&["query:b"]), rule(&[])] {
            assert_eq!(file.stricter(&trusted), trusted);
        }
        // Without a trusted place it is the usual one.
        assert_eq!(rule(&["body"]).stricter(&rule(&[])), rule(&[]));
        let two = rule(&["header:x-a", "query:b"]);
        assert_eq!(trusted.stricter(&two), trusted);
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
        let folder = |ctx: &Context| canonical(&ctx.root);
        fs::copy(
            FolderPolicy::record(&ctx.paths.state, &folder(&ctx)),
            FolderPolicy::record(&ctx.paths.state, &folder(&other)),
        )
        .unwrap();
        assert_eq!(in_force(&other).unwrap().allow("production"), Allow::Grant);
    }
}
