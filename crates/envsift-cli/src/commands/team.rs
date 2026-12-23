//! `envsift team`: encrypted env files shared through the repository.
//!
//! Every environment has its own data key, wrapped for each member's pinned keys. Adding a
//! member wraps the key for them; removing one rotates the key and re-encrypts every value.

use std::fs;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use envsift_core::parser::{is_env_name, parse};
use envsift_core::writer::render;
use envsift_crypto::github::{GitHub, Origin, lookup_user, validate_username};
use envsift_crypto::identity::Identities;
use envsift_crypto::keys::{KeyType, PublicKey};
use envsift_crypto::team::{
    DEFAULT_ENV, DataKey, EnvFile, KeysLock, Member, OffboardingItem, Team, TeamConfig,
    is_valid_env_name, is_valid_member_name, offboarding_list, rekey,
};
use envsift_crypto::time;
use serde::Serialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::broker::gate::refuse_plain_copy;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{read_optional, write_private};
use crate::share::hints::RulesHints;
use crate::share::merge;
use crate::share::prompt::{confirm, secret_value};
use crate::share::team_env::{self, TeamValues};
use crate::share::{failed, github_user, gitignore, hint, identities, note};

/// Arguments for `envsift team`.
#[derive(Debug, Clone, Args)]
pub struct TeamArgs {
    #[command(subcommand)]
    pub command: TeamCommand,

    /// SSH key or envsift identity used to decrypt (default: ENVSIFT_IDENTITY, the envsift
    /// identity, ~/.ssh/id_ed25519, ~/.ssh/id_rsa).
    #[arg(short, long, value_name = "FILE", global = true)]
    pub identity: Option<PathBuf>,
}

/// `envsift team` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum TeamCommand {
    /// Start team mode and import the existing `.env`.
    Init {
        /// Environment to create.
        #[arg(long, value_name = "NAME", default_value = "development")]
        env: String,
        /// Your GitHub username (default: ENVSIFT_GITHUB_USER or `git config github.user`).
        /// Without one, your local public keys are used.
        #[arg(long, value_name = "USER")]
        user: Option<String>,
    },
    /// Add a member by GitHub username and pin their keys.
    Add {
        /// GitHub username.
        user: String,
        /// Environments the member can read. Repeat for more.
        #[arg(long = "env", value_name = "NAME")]
        envs: Vec<String>,
        /// Extra age recipient for the member.
        #[arg(long, value_name = "RECIPIENT")]
        age: Option<String>,
        /// Do not look the member up on GitHub; use only --age (CI machines, servers).
        #[arg(long, requires = "age")]
        no_github: bool,
        /// Skip the key fingerprint confirmation.
        #[arg(short, long)]
        yes: bool,
    },
    /// Remove a member, rotate the data keys and print the offboarding list.
    Remove {
        /// GitHub username.
        user: String,
        /// Skip the confirmation.
        #[arg(short, long)]
        yes: bool,
    },
    /// List members and their environments.
    List,
    /// Show pinned keys and warn when they changed on GitHub.
    Status,
    /// Write `.env` (or `.env.<environment>`) from the team files.
    Pull {
        /// Environment to pull.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
        /// Overwrite changed local values without asking.
        #[arg(short, long)]
        yes: bool,
    },
    /// Set a value (hidden prompt or stdin).
    Set {
        /// Variable to set.
        #[arg(value_name = "VAR")]
        variable: String,
        /// Environment to change.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
    /// Remove a variable.
    Unset {
        /// Variable to remove.
        #[arg(value_name = "VAR")]
        variable: String,
        /// Environment to change.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
    /// Edit an environment in $EDITOR and re-encrypt it.
    Edit {
        /// Environment to edit.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
    /// Generate a new data key and re-encrypt every value.
    RotateKey {
        /// Environment to rotate (default: all).
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
}

impl TeamCommand {
    /// Full command name, for example `team add`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Init { .. } => "team init",
            Self::Add { .. } => "team add",
            Self::Remove { .. } => "team remove",
            Self::List => "team list",
            Self::Status => "team status",
            Self::Pull { .. } => "team pull",
            Self::Set { .. } => "team set",
            Self::Unset { .. } => "team unset",
            Self::Edit { .. } => "team edit",
            Self::RotateKey { .. } => "team rotate-key",
        }
    }
}

/// Runs `envsift team`.
pub fn run(ctx: &Context, args: &TeamArgs) -> CommandResult {
    let identity = args.identity.as_deref();
    match &args.command {
        TeamCommand::Init { env, user } => init(ctx, identity, env, user.as_deref()),
        TeamCommand::Add {
            user,
            envs,
            age,
            no_github,
            yes,
        } => add(
            ctx,
            identity,
            &AddOptions {
                user,
                envs,
                age: age.as_deref(),
                github: !no_github,
                yes: *yes,
            },
        ),
        TeamCommand::Remove { user, yes } => remove(ctx, identity, user, *yes),
        TeamCommand::List => list(ctx),
        TeamCommand::Status => status(ctx),
        TeamCommand::Pull { env, yes } => pull(ctx, identity, env.as_deref(), *yes),
        TeamCommand::Set { variable, env } => set(ctx, identity, variable, env.as_deref()),
        TeamCommand::Unset { variable, env } => unset(ctx, variable, env.as_deref()),
        TeamCommand::Edit { env } => edit(ctx, identity, env.as_deref()),
        TeamCommand::RotateKey { env } => rotate_key(ctx, identity, env.as_deref()),
    }
}

/// The environment to use: `--env`, else `development`, else the only environment there is.
pub fn resolve_env(team: &Team, env: Option<&str>) -> Result<String, CliError> {
    if let Some(env) = env {
        if !team.has_env(env) {
            return Err(unknown_env(team, env));
        }
        return Ok(env.to_owned());
    }
    if team.has_env(DEFAULT_ENV) {
        return Ok(DEFAULT_ENV.to_owned());
    }
    let environments = team.environments()?;
    match environments.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(CliError::Usage(format!(
            "pass --env <name> (environments: {})",
            environments.join(", ")
        ))),
    }
}

fn unknown_env(team: &Team, env: &str) -> CliError {
    let known = team.environments().unwrap_or_default().join(", ");
    CliError::Usage(format!(
        "there is no `{env}` environment (environments: {known})"
    ))
}

fn display_env_file(env: &str) -> String {
    format!(".envsift/{env}.env")
}

/// `.env` for development, `.env.<environment>` otherwise.
fn local_file_name(env: &str) -> String {
    if env == DEFAULT_ENV {
        ".env".to_owned()
    } else {
        format!(".env.{env}")
    }
}

fn now() -> String {
    time::now_iso8601()
}

fn print_keys(ctx: &Context, member: &str, keys: &[(PublicKey, String)]) {
    note(ctx.output, &format!("Keys for {member}:"));
    for (key, source) in keys {
        note(
            ctx.output,
            &format!("  {}  {}  ({source})", key.key_type(), key.fingerprint()),
        );
    }
}

// ---------------------------------------------------------------------------------------------
// init

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitReport {
    environment: String,
    member: String,
    keys: usize,
    imported: usize,
}

fn init(ctx: &Context, identity: Option<&Path>, env: &str, user: Option<&str>) -> CommandResult {
    if Team::exists(&ctx.root) {
        return Err(CliError::Usage(
            "team mode is already set up here (.envsift/team.toml)".into(),
        ));
    }
    if !is_valid_env_name(env) {
        return Err(CliError::Usage(format!(
            "`{env}` is not a valid environment name"
        )));
    }
    let identities = identities::load(ctx, identity)?;
    let local_keys = identities.public_keys();
    let user = user.map(str::to_owned).or_else(github_user);
    let (name, keys, github) = if let Some(user) = user {
        let keys = github_keys_for_init(ctx, &user, &local_keys)?;
        (user, keys, true)
    } else {
        if local_keys.is_empty() {
            return Err(failed(
                "no_keys",
                "none of your keys has a known public key; pass --user <GitHub username> \
                 or use an envsift identity (`envsift key`)",
            ));
        }
        let name = local_member_name();
        let keys = local_keys
            .into_iter()
            .map(|key| (key, "local".to_owned()))
            .collect();
        (name, keys, false)
    };
    print_keys(ctx, &name, &keys);

    let mut config = TeamConfig::default();
    config.upsert(Member {
        name: name.clone(),
        envs: vec![env.to_owned()],
        age: None,
        github,
    });
    let mut lock = KeysLock::default();
    lock.pin(&name, &keys, &now());
    let team = Team::new(&ctx.root, config, lock);

    let local_name = local_file_name(env);
    let local_path = ctx.root.join(&local_name);
    let values = match read_optional(&local_path)?.map(Zeroizing::new) {
        Some(text) => parse(&text).into_pairs(),
        None => Vec::new(),
    };
    let readers = team.readers(env)?;
    let file = EnvFile::seal(env, &values, &DataKey::generate(), &readers)?;
    team.save()?;
    team.write_env(&file)?;
    let ignored = gitignore::ensure_ignored(&ctx.root, &local_name)?;

    if ctx.output.is_json() {
        ctx.output.json(&InitReport {
            environment: env.to_owned(),
            member: name,
            keys: keys.len(),
            imported: values.len(),
        })?;
        return Ok(ExitStatus::Success);
    }
    ctx.output.success(&format!(
        "Created .envsift/ with {env} ({} variables from {local_name})",
        values.len()
    ));
    if ignored {
        note(ctx.output, &format!("Added {local_name} to .gitignore"));
    }
    hint(
        ctx.output,
        &format!(
            "Commit .envsift/, then add teammates with `envsift team add <user> --env {env}`."
        ),
    );
    Ok(ExitStatus::Success)
}

/// GitHub keys for the first member, plus local keys when none of the GitHub keys is local
/// (otherwise the creator could not open their own files).
fn github_keys_for_init(
    ctx: &Context,
    user: &str,
    local_keys: &[PublicKey],
) -> Result<Vec<(PublicKey, String)>, CliError> {
    validate_username(user)?;
    let found = lookup_user(&GitHub::from_env(&process_env), user)?;
    for warning in &found.warnings {
        ctx.output.warn(warning);
    }
    let mut keys: Vec<(PublicKey, String)> = found
        .keys
        .iter()
        .map(|(key, origin)| (key.clone(), origin.as_str().to_owned()))
        .collect();
    let has_local = keys.iter().any(|(key, _)| local_keys.contains(key));
    if !has_local {
        if local_keys.is_empty() {
            return Err(failed(
                "no_keys",
                format!(
                    "none of {user}'s GitHub keys is on this machine; pass --identity <private \
                     key>"
                ),
            ));
        }
        ctx.output.warn(&format!(
            "none of {user}'s GitHub keys is on this machine; pinning your local keys too"
        ));
        keys.extend(
            local_keys
                .iter()
                .map(|key| (key.clone(), "local".to_owned())),
        );
    }
    Ok(keys)
}

fn local_member_name() -> String {
    let raw = process_env("USER")
        .or_else(|| process_env("USERNAME"))
        .unwrap_or_default();
    let name: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(39)
        .collect();
    if is_valid_member_name(&name) {
        name
    } else {
        "me".to_owned()
    }
}

// ---------------------------------------------------------------------------------------------
// add

struct AddOptions<'a> {
    user: &'a str,
    envs: &'a [String],
    age: Option<&'a str>,
    github: bool,
    yes: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddReport {
    member: String,
    environments: Vec<String>,
    keys: Vec<KeyReport>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KeyReport {
    #[serde(rename = "type")]
    key_type: KeyType,
    fingerprint: String,
    source: String,
}

fn add(ctx: &Context, identity: Option<&Path>, options: &AddOptions<'_>) -> CommandResult {
    let user = options.user;
    if options.github {
        validate_username(user)?;
    } else if !is_valid_member_name(user) {
        return Err(CliError::Usage(format!(
            "`{user}` is not a valid member name"
        )));
    }
    let mut team = Team::load(&ctx.root)?;
    let mut envs: Vec<String> = if options.envs.is_empty() {
        vec![resolve_env(&team, None)?]
    } else {
        options.envs.to_vec()
    };
    for env in &envs {
        if !team.has_env(env) {
            return Err(unknown_env(&team, env));
        }
    }
    if let Some(existing) = team.config.member(user) {
        envs.extend(
            existing
                .envs
                .iter()
                .filter(|env| team.has_env(env))
                .cloned(),
        );
    }
    envs.sort();
    envs.dedup();

    let identities = identities::load(ctx, identity)?;
    let unlocked = unlock_envs(&team, &envs, &identities)?;
    let keys = member_keys(ctx, user, options)?;
    print_keys(ctx, user, &keys);
    let question = format!("Give {user} access to {}?", envs.join(", "));
    if !confirm(&question, options.yes)? {
        note(ctx.output, "Nothing changed.");
        return Ok(ExitStatus::Success);
    }

    team.lock.pin(user, &keys, &now());
    let previous_age = team
        .config
        .member(user)
        .and_then(|member| member.age.clone());
    team.config.upsert(Member {
        name: user.to_owned(),
        envs: envs.clone(),
        age: options.age.map(str::to_owned).or(previous_age),
        github: options.github,
    });
    let recipients: Vec<PublicKey> = keys.iter().map(|(key, _)| key.clone()).collect();
    let mut files = Vec::with_capacity(unlocked.len());
    for (mut file, key) in unlocked {
        file.wrap_for(user, &key, &recipients)?;
        files.push(file);
    }
    for file in &files {
        team.write_env(file)?;
    }
    team.save()?;

    if ctx.output.is_json() {
        ctx.output.json(&AddReport {
            member: user.to_owned(),
            environments: envs,
            keys: key_reports(&keys),
        })?;
        return Ok(ExitStatus::Success);
    }
    ctx.output
        .success(&format!("{user} can now read {}", envs.join(", ")));
    hint(
        ctx.output,
        "Commit .envsift/ so they can run `envsift team pull`.",
    );
    Ok(ExitStatus::Success)
}

fn key_reports(keys: &[(PublicKey, String)]) -> Vec<KeyReport> {
    keys.iter()
        .map(|(key, source)| KeyReport {
            key_type: key.key_type(),
            fingerprint: key.fingerprint().to_owned(),
            source: source.clone(),
        })
        .collect()
}

/// Opens every environment in `envs`. Fails when the user cannot open one of them.
fn unlock_envs(
    team: &Team,
    envs: &[String],
    identities: &Identities,
) -> Result<Vec<(EnvFile, DataKey)>, CliError> {
    envs.iter()
        .map(|env| -> Result<(EnvFile, DataKey), CliError> {
            let file = team.read_env(env)?;
            let key = file.unlock(identities)?;
            Ok((file, key))
        })
        .collect()
}

/// The keys to pin: GitHub keys (unless `--no-github`) and the `--age` recipient.
fn member_keys(
    ctx: &Context,
    user: &str,
    options: &AddOptions<'_>,
) -> Result<Vec<(PublicKey, String)>, CliError> {
    let mut keys: Vec<(PublicKey, String)> = Vec::new();
    if options.github {
        let found = lookup_user(&GitHub::from_env(&process_env), user)?;
        for warning in &found.warnings {
            ctx.output.warn(warning);
        }
        keys.extend(
            found
                .keys
                .iter()
                .map(|(key, origin)| (key.clone(), origin.as_str().to_owned())),
        );
    }
    if let Some(age) = options.age {
        let not_age = || CliError::Usage(format!("`{age}` is not an age recipient (age1...)"));
        let key = PublicKey::parse(age)
            .ok()
            .filter(|key| key.key_type() == KeyType::Age)
            .ok_or_else(not_age)?;
        if !keys.iter().any(|(existing, _)| *existing == key) {
            keys.push((key, "age".to_owned()));
        }
    }
    if keys.is_empty() {
        return Err(failed(
            "no_keys",
            format!("{user} has no keys to encrypt to"),
        ));
    }
    Ok(keys)
}

// ---------------------------------------------------------------------------------------------
// remove

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoveReport {
    removed: String,
    rotated: Vec<String>,
    offboarding: Vec<OffboardingItem>,
}

fn remove(ctx: &Context, identity: Option<&Path>, user: &str, yes: bool) -> CommandResult {
    let team = Team::load(&ctx.root)?;
    let Some(member) = team.config.member(user).cloned() else {
        return Err(CliError::Usage(format!("{user} is not a member")));
    };
    let envs: Vec<String> = member
        .envs
        .iter()
        .filter(|env| team.has_env(env))
        .cloned()
        .collect();
    let mut remaining = team.clone();
    remaining.config.remove(user);
    remaining.lock.remove_member(user);
    for env in &envs {
        if remaining.config.readers(env).is_empty() {
            return Err(failed(
                "last_member",
                format!("nobody else can read {env}; add someone before removing {user}"),
            ));
        }
    }
    let question = format!(
        "Remove {user} and rotate the keys of {}?",
        if envs.is_empty() {
            "no environments".to_owned()
        } else {
            envs.join(", ")
        }
    );
    if !confirm(&question, yes)? {
        note(ctx.output, "Nothing changed.");
        return Ok(ExitStatus::Success);
    }

    let identities = identities::load(ctx, identity)?;
    let mut readable: Vec<(String, Vec<String>)> = Vec::with_capacity(envs.len());
    let mut rotated = Vec::with_capacity(envs.len());
    for (file, key) in unlock_envs(&team, &envs, &identities)? {
        readable.push((
            file.env.clone(),
            file.names().into_iter().map(str::to_owned).collect(),
        ));
        let readers = remaining.readers(&file.env)?;
        let (sealed, _new_key) = rekey(&file, &key, &readers)?;
        rotated.push(sealed);
    }
    // Also drop stale wrapped keys from environments the member was not listed for.
    let mut others = Vec::new();
    for env in team.environments()? {
        if envs.contains(&env) {
            continue;
        }
        let mut file = team.read_env(&env)?;
        if file.wrapped.remove(user).is_some() {
            others.push(file);
        }
    }
    for file in rotated.iter().chain(&others) {
        remaining.write_env(file)?;
    }
    remaining.save()?;

    let offboarding = offboarding_list(&readable, &RulesHints::load());
    let rotated_envs: Vec<String> = rotated.iter().map(|file| file.env.clone()).collect();
    if ctx.output.is_json() {
        ctx.output.json(&RemoveReport {
            removed: user.to_owned(),
            rotated: rotated_envs,
            offboarding,
        })?;
        return Ok(ExitStatus::Success);
    }
    ctx.output.success(&format!(
        "Removed {user}. New data keys for: {}",
        if rotated_envs.is_empty() {
            "none".to_owned()
        } else {
            rotated_envs.join(", ")
        }
    ));
    print_offboarding(ctx, user, &offboarding);
    let left = remaining.config.members().len();
    ctx.output.detail(&format!("{left} members left"));
    Ok(ExitStatus::Success)
}

fn print_offboarding(ctx: &Context, user: &str, items: &[OffboardingItem]) {
    if items.is_empty() {
        return;
    }
    ctx.output.line(&format!(
        "Rotate these values at the provider, {user} could read them:"
    ));
    for item in items {
        let revoke = item
            .revoke
            .as_ref()
            .map(|revoke| format!("  {} {}", revoke.provider, revoke.url))
            .unwrap_or_default();
        let line = format!("  {}  {}{revoke}", item.environment, item.variable);
        ctx.output.line(&line);
    }
    hint(
        ctx.output,
        "Old values stay in git history and on their machine. Rotating them is the real revoke.",
    );
}

// ---------------------------------------------------------------------------------------------
// list and status

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MemberReport {
    name: String,
    environments: Vec<String>,
    github: bool,
    keys: Vec<KeyReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_check: Option<KeyCheck>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct KeyCheck {
    state: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gone: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    new: Vec<String>,
}

#[derive(Serialize)]
struct StatusReport<'a> {
    members: &'a [MemberReport],
    environments: &'a [EnvReport],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EnvReport {
    name: String,
    variables: usize,
    members: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    missing_keys: Vec<String>,
}

fn member_report(team: &Team, member: &Member) -> MemberReport {
    let keys = team
        .lock
        .keys_of(&member.name)
        .into_iter()
        .map(|pinned| KeyReport {
            key_type: pinned.key_type,
            fingerprint: pinned.fingerprint.clone(),
            source: pinned.source.clone(),
        })
        .collect();
    MemberReport {
        name: member.name.clone(),
        environments: member.envs.clone(),
        github: member.github,
        keys,
        key_check: None,
    }
}

fn list(ctx: &Context) -> CommandResult {
    let team = Team::load(&ctx.root)?;
    let members: Vec<MemberReport> = team
        .config
        .members()
        .iter()
        .map(|member| member_report(&team, member))
        .collect();
    if ctx.output.is_json() {
        ctx.output.json(&members)?;
        return Ok(ExitStatus::Success);
    }
    for member in &members {
        let source = if member.github { "GitHub" } else { "local" };
        ctx.output.line(&format!(
            "{}  {}  {} key(s), {source}",
            member.name,
            member.environments.join(", "),
            member.keys.len()
        ));
    }
    Ok(ExitStatus::Success)
}

/// Compares the pinned GitHub keys of a member with their keys on GitHub now.
fn check_github_keys(team: &Team, github: &GitHub, member: &Member) -> KeyCheck {
    let pinned: Vec<&str> = team
        .lock
        .keys_of(&member.name)
        .into_iter()
        .filter(|key| key.source == Origin::SshKeys.as_str() || key.source == Origin::Gist.as_str())
        .map(|key| key.fingerprint.as_str())
        .collect();
    let current = match lookup_user(github, &member.name) {
        Ok(found) => found.public_keys(),
        Err(envsift_crypto::Error::NoKeys(_)) => Vec::new(),
        Err(_) => {
            return KeyCheck {
                state: "unchecked",
                ..KeyCheck::default()
            };
        }
    };
    let current: Vec<&str> = current.iter().map(PublicKey::fingerprint).collect();
    let gone: Vec<String> = pinned
        .iter()
        .copied()
        .filter(|fingerprint| !current.contains(fingerprint))
        .map(str::to_owned)
        .collect();
    let new: Vec<String> = current
        .iter()
        .copied()
        .filter(|fingerprint| !pinned.contains(fingerprint))
        .map(str::to_owned)
        .collect();
    let state = if gone.is_empty() && new.is_empty() {
        "match"
    } else {
        "changed"
    };
    KeyCheck { state, gone, new }
}

fn status(ctx: &Context) -> CommandResult {
    let team = Team::load(&ctx.root)?;
    let github = GitHub::from_env(&process_env);
    let mut problems = false;
    let mut members = Vec::new();
    for member in team.config.members() {
        let mut report = member_report(&team, member);
        if member.github {
            let check = check_github_keys(&team, &github, member);
            problems |= check.state == "changed";
            report.key_check = Some(check);
        }
        members.push(report);
    }
    let mut environments = Vec::new();
    for env in team.environments()? {
        let file = team.read_env(&env)?;
        let missing_keys: Vec<String> = team
            .config
            .readers(&env)
            .iter()
            .filter(|member| !file.wrapped.contains_key(&member.name))
            .map(|member| member.name.clone())
            .collect();
        problems |= !missing_keys.is_empty();
        environments.push(EnvReport {
            name: env,
            variables: file.values.len(),
            members: file.wrapped.keys().cloned().collect(),
            missing_keys,
        });
    }

    if ctx.output.is_json() {
        ctx.output.json(&StatusReport {
            members: &members,
            environments: &environments,
        })?;
    } else {
        print_status(ctx, &members, &environments);
    }
    Ok(if problems {
        ExitStatus::Findings
    } else {
        ExitStatus::Success
    })
}

fn print_status(ctx: &Context, members: &[MemberReport], environments: &[EnvReport]) {
    ctx.output.line("Members:");
    for member in members {
        ctx.output.line(&format!(
            "  {}  {}",
            member.name,
            member.environments.join(", ")
        ));
        for key in &member.keys {
            ctx.output.line(&format!(
                "    {}  {}  ({})",
                key.key_type.as_str(),
                key.fingerprint,
                key.source
            ));
        }
        let Some(check) = &member.key_check else {
            continue;
        };
        match check.state {
            "match" => ctx
                .output
                .success(&format!("{}: keys match GitHub", member.name)),
            "changed" => {
                for fingerprint in &check.gone {
                    ctx.output.warn(&format!(
                        "{}: pinned key {fingerprint} is no longer on GitHub",
                        member.name
                    ));
                }
                for fingerprint in &check.new {
                    ctx.output.warn(&format!(
                        "{}: new key {fingerprint} on GitHub is not pinned; run `envsift team \
                         add {}` to pin it",
                        member.name, member.name
                    ));
                }
            }
            _ => ctx.output.warn(&format!(
                "{}: could not check the keys on GitHub",
                member.name
            )),
        }
    }
    ctx.output.line("Environments:");
    for env in environments {
        ctx.output.line(&format!(
            "  {}  {} variables  readable by {}",
            env.name,
            env.variables,
            env.members.join(", ")
        ));
        for name in &env.missing_keys {
            ctx.output.warn(&format!(
                "{name} is listed for {} but has no key; run `envsift team add {name} --env {}`",
                env.name, env.name
            ));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// pull

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PullReport {
    environment: String,
    file: String,
    written: bool,
    plan: merge::MergePlan,
}

fn pull(ctx: &Context, identity: Option<&Path>, env: Option<&str>, yes: bool) -> CommandResult {
    let TeamValues { env, values } = team_env::decrypt(ctx, env, identity)?;
    refuse_plain_copy(ctx, &env)?;
    let name = local_file_name(&env);
    let path = ctx.root.join(&name);

    let existing = read_optional(&path)?.map(Zeroizing::new);
    let (text, plan) = match &existing {
        None => {
            let header = [
                format!(
                    "Written by `envsift team pull` from {}.",
                    display_env_file(&env)
                ),
                "Do not commit this file. Change shared values with `envsift team set`.".to_owned(),
            ];
            let header: Vec<&str> = header.iter().map(String::as_str).collect();
            let plan = merge::plan("", &values);
            (render(&header, &values)?, plan)
        }
        Some(current) => {
            let plan = merge::plan(current, &values);
            if !ctx.output.is_json() {
                for line in plan.preview(true) {
                    ctx.output.line(&line);
                }
            }
            if !plan.changed.is_empty() {
                let count = plan.changed.len();
                let question = format!("Overwrite {count} changed value(s) in {name}?");
                if !confirm(&question, yes)? {
                    note(ctx.output, "Nothing written.");
                    return Ok(ExitStatus::Success);
                }
            }
            (merge::apply(current, &values)?, plan)
        }
    };
    let written = existing.is_none() || plan.has_changes();
    if written {
        write_private(&path, text.as_bytes())?;
    }
    let ignored = gitignore::ensure_ignored(&ctx.root, &name)?;

    if ctx.output.is_json() {
        ctx.output.json(&PullReport {
            environment: env,
            file: name,
            written,
            plan,
        })?;
        return Ok(ExitStatus::Success);
    }
    if written {
        ctx.output
            .success(&format!("Wrote {name} from {env} ({})", plan.summary()));
    } else {
        ctx.output
            .success(&format!("{name} is up to date with {env}"));
    }
    if ignored {
        note(ctx.output, &format!("Added {name} to .gitignore"));
    }
    Ok(ExitStatus::Success)
}

// ---------------------------------------------------------------------------------------------
// set, unset, edit, rotate-key

fn set(ctx: &Context, identity: Option<&Path>, variable: &str, env: Option<&str>) -> CommandResult {
    if !is_env_name(variable) {
        return Err(CliError::Usage(format!(
            "`{variable}` is not a valid variable name"
        )));
    }
    let team = Team::load(&ctx.root)?;
    let env = resolve_env(&team, env)?;
    let mut file = team.read_env(&env)?;
    let identities = identities::load(ctx, identity)?;
    let key = file.unlock(&identities)?;
    let value = secret_value(&format!("Value for {variable} in {env} (hidden): "))?;
    file.set_value(&key, variable, &value)?;
    team.write_env(&file)?;
    if ctx.output.is_json() {
        ctx.output
            .json(&json!({"action": "set", "variable": variable, "env": env}))?;
    } else {
        ctx.output.success(&format!(
            "Set {variable} in {env}. Commit {}.",
            display_env_file(&env)
        ));
    }
    Ok(ExitStatus::Success)
}

fn unset(ctx: &Context, variable: &str, env: Option<&str>) -> CommandResult {
    let team = Team::load(&ctx.root)?;
    let env = resolve_env(&team, env)?;
    let mut file = team.read_env(&env)?;
    if !file.remove(variable) {
        return Err(CliError::Usage(format!("{variable} is not set in {env}")));
    }
    team.write_env(&file)?;
    if ctx.output.is_json() {
        ctx.output
            .json(&json!({"action": "unset", "variable": variable, "env": env}))?;
    } else {
        ctx.output.success(&format!(
            "Removed {variable} from {env}. Commit {}.",
            display_env_file(&env)
        ));
    }
    Ok(ExitStatus::Success)
}

fn edit(ctx: &Context, identity: Option<&Path>, env: Option<&str>) -> CommandResult {
    refuse_agents("open an editor with decrypted values")?;
    let team = Team::load(&ctx.root)?;
    let env = resolve_env(&team, env)?;
    let file = team.read_env(&env)?;
    let identities = identities::load(ctx, identity)?;
    let key = file.unlock(&identities)?;
    let values = file.decrypt_all(&key)?;
    let header = [
        format!("Editing {} (environment {env}).", display_env_file(&env)),
        "Save and close the editor to encrypt your changes. This file is wiped afterwards."
            .to_owned(),
    ];
    let header: Vec<&str> = header.iter().map(String::as_str).collect();
    let original = render(&header, &values)?;
    let edited = edit_in_editor(&original)?;
    let updated = parse(&edited).into_pairs();

    let plan = merge::plan(&original, &updated);
    let removed = plan.local_only.clone();
    if !plan.has_changes() && removed.is_empty() {
        note(ctx.output, "No changes.");
        return Ok(ExitStatus::Success);
    }
    let mut sealed = EnvFile::new(&env);
    sealed.wrapped = file.wrapped.clone();
    for (name, value) in &updated {
        sealed.set_value(&key, name, value)?;
    }
    team.write_env(&sealed)?;
    for line in plan
        .preview(false)
        .into_iter()
        .filter(|line| !line.starts_with('='))
    {
        ctx.output.line(&line);
    }
    for name in &removed {
        ctx.output.line(&format!("- {name}"));
    }
    ctx.output
        .success(&format!("Saved {}", display_env_file(&env)));
    Ok(ExitStatus::Success)
}

/// Writes `text` to a private temp file, opens the editor and returns the edited text. The
/// temp file is overwritten with zeros and deleted afterwards, also on errors.
fn edit_in_editor(text: &str) -> Result<Zeroizing<String>, CliError> {
    let temp = tempfile::Builder::new()
        .prefix("envsift-")
        .suffix(".env")
        .tempfile()
        .map_err(|error| CliError::io("creating a temp file", error))?;
    let wiped = WipeOnDrop(temp.into_temp_path());
    write_private(&wiped.0, text.as_bytes())?;

    let editor = process_env("VISUAL")
        .or_else(|| process_env("EDITOR"))
        .filter(|editor| !editor.trim().is_empty())
        .unwrap_or_else(|| default_editor().to_owned());
    let mut parts = editor.split_whitespace();
    let Some(program) = parts.next() else {
        return Err(CliError::Usage("set $EDITOR to edit team values".into()));
    };
    let status = std::process::Command::new(program)
        .args(parts)
        .arg(&*wiped.0)
        .status()
        .map_err(|error| CliError::io(format!("starting the editor `{program}`"), error))?;
    if !status.success() {
        return Err(failed(
            "editor",
            "the editor exited with an error; nothing changed",
        ));
    }
    let edited = fs::read_to_string(&wiped.0)
        .map(Zeroizing::new)
        .map_err(|error| CliError::io("reading the edited file", error))?;
    Ok(edited)
}

fn default_editor() -> &'static str {
    if cfg!(windows) { "notepad" } else { "vi" }
}

/// Overwrites the temp file with zeros before it is deleted.
struct WipeOnDrop(tempfile::TempPath);

impl Drop for WipeOnDrop {
    fn drop(&mut self) {
        if let Ok(metadata) = fs::metadata(&self.0) {
            let length = usize::try_from(metadata.len()).unwrap_or(0);
            let _wiped = fs::write(&self.0, vec![0u8; length]);
        }
    }
}

fn rotate_key(ctx: &Context, identity: Option<&Path>, env: Option<&str>) -> CommandResult {
    let team = Team::load(&ctx.root)?;
    let envs = match env {
        Some(env) => vec![resolve_env(&team, Some(env))?],
        None => team.environments()?,
    };
    let identities = identities::load(ctx, identity)?;
    let mut rotated = Vec::with_capacity(envs.len());
    for (file, key) in unlock_envs(&team, &envs, &identities)? {
        let readers = team.readers(&file.env)?;
        let (sealed, _new_key) = rekey(&file, &key, &readers)?;
        rotated.push(sealed);
    }
    for file in &rotated {
        team.write_env(file)?;
    }
    if ctx.output.is_json() {
        ctx.output
            .json(&json!({"action": "rotate-key", "envs": envs}))?;
    } else {
        ctx.output.success(&format!(
            "New data key for {}. Commit .envsift/.",
            envs.join(", ")
        ));
    }
    Ok(ExitStatus::Success)
}
