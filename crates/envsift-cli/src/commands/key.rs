//! `envsift key`: your envsift key, for receiving encrypted env files.
//!
//! For people whose SSH key cannot decrypt age files (hardware keys, ECDSA keys), who have no SSH
//! key on GitHub, or who want a separate key for secrets. The public key is published as a public
//! gist file named `envsift.pub`, where `envsift send --to <user>` finds it. `envsift init` is
//! the old name of this command.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::{Args, Subcommand};
use envsift_crypto::github::{GIST_FILE, GitHub, KeySource, lookup_user};
use envsift_crypto::identity::{generate, identity_file_text, public_key_of_file_text};
use serde::Serialize;
use zeroize::Zeroizing;

use super::setup::EXAMPLE_FILES;
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{read_optional, write_private};
use crate::share::identities::identity_path;
use crate::share::prompt::confirm;
use crate::share::{failed, hint, note};

/// Most old keys kept next to the current one.
const MAX_OLD_KEYS: u32 = 1000;

/// Arguments for `envsift key`.
#[derive(Debug, Clone, Args)]
pub struct KeyArgs {
    /// Make a new key. The old one is kept next to it.
    #[arg(long)]
    pub force: bool,

    /// What to do with the key. Without one, create it or show it.
    #[command(subcommand)]
    pub command: Option<KeyCommand>,
}

/// Arguments for `envsift init`, the old name of `envsift key`.
#[derive(Debug, Clone, Args)]
pub struct InitArgs {
    /// Make a new key. The old one is kept next to it.
    #[arg(long)]
    pub force: bool,
}

/// Subcommands of `envsift key`.
#[derive(Debug, Clone, Subcommand)]
pub enum KeyCommand {
    /// Print your public key.
    Show,
    /// Publish your public key as a gist, so people can send to your GitHub username.
    Publish {
        /// Do not ask before publishing.
        #[arg(short, long)]
        yes: bool,
    },
    /// Show the keys that a file sent to a GitHub user is encrypted to.
    Check {
        /// GitHub username.
        #[arg(value_name = "USER")]
        user: String,
    },
}

impl KeyArgs {
    /// Full command name used in messages and telemetry.
    pub fn name(&self) -> &'static str {
        match &self.command {
            None => "key",
            Some(KeyCommand::Show) => "key show",
            Some(KeyCommand::Publish { .. }) => "key publish",
            Some(KeyCommand::Check { .. }) => "key check",
        }
    }
}

/// Your key on this machine.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KeyReport {
    path: String,
    public_key: String,
    created: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PublishReport {
    user: String,
    public_key: String,
    published: bool,
    already_published: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// Other envsift keys the user has published before.
    other_keys: Vec<String>,
}

#[derive(Serialize)]
struct CheckReport {
    user: String,
    keys: Vec<CheckedKey>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct CheckedKey {
    #[serde(rename = "type")]
    key_type: &'static str,
    fingerprint: String,
    source: &'static str,
}

/// Runs `envsift key`.
pub fn run(ctx: &Context, args: &KeyArgs) -> CommandResult {
    if args.force && args.command.is_some() {
        return Err(CliError::Usage(
            "--force makes a new key; run `envsift key --force` on its own".into(),
        ));
    }
    match &args.command {
        None => create(ctx, args.force),
        Some(KeyCommand::Show) => show(ctx),
        Some(KeyCommand::Publish { yes }) => publish(ctx, *yes),
        Some(KeyCommand::Check { user }) => check(ctx, user),
    }
}

/// Runs `envsift init`, which people also type to set a project up.
pub fn run_init(ctx: &Context, args: &InitArgs) -> CommandResult {
    let status = create(ctx, args.force)?;
    note(ctx.output, "");
    note(ctx.output, "`envsift init` is now called `envsift key`.");
    if EXAMPLE_FILES
        .iter()
        .any(|name| ctx.root.join(name).is_file())
    {
        note(
            ctx.output,
            "To set this project up, run `envsift setup`: it fills in .env from the example file.",
        );
    }
    Ok(status)
}

/// Creates the key, or shows the one that exists.
fn create(ctx: &Context, force: bool) -> CommandResult {
    let report = ensure_key(ctx, force)?;
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
        return Ok(ExitStatus::Success);
    }
    if report.created {
        ctx.output
            .success(&format!("Created your envsift key in {}", report.path));
    } else {
        note(
            ctx.output,
            &format!("You already have an envsift key in {}", report.path),
        );
    }
    if let Some(previous) = &report.previous {
        note(
            ctx.output,
            &format!(
                "Your old key is in {previous}. Open what was sent to it with `envsift open -i \
                 {previous} <link>`."
            ),
        );
    }
    ctx.output
        .line(&format!("Public key: {}", report.public_key));
    note(ctx.output, "");
    note(
        ctx.output,
        "Next: `envsift key publish` puts the public key on GitHub, so people can run\n\
         `envsift send --to <your GitHub username>`.",
    );
    hint(
        ctx.output,
        "Keep the key file private. Anyone with it can open what is sent to you.",
    );
    Ok(ExitStatus::Success)
}

/// Prints the public key alone on stdout, so it can be piped.
fn show(ctx: &Context) -> CommandResult {
    let path = identity_path(&ctx.paths.config);
    let Some(public_key) = existing_key(&path)? else {
        return Err(failed(
            "no_identity",
            "you have no envsift key yet; run `envsift key` to create one",
        ));
    };
    let path = path.display().to_string();
    if ctx.output.is_json() {
        ctx.output.json(&KeyReport {
            path,
            public_key,
            created: false,
            previous: None,
        })?;
    } else {
        ctx.output.line(&public_key);
        hint(ctx.output, &format!("The private key is in {path}"));
    }
    Ok(ExitStatus::Success)
}

/// Publishes the public key with the GitHub CLI, which already knows who the user is.
fn publish(ctx: &Context, yes: bool) -> CommandResult {
    let key = ensure_key(ctx, false)?;
    if key.created {
        note(
            ctx.output,
            &format!("Created your envsift key in {}", key.path),
        );
    }
    let public_key = key.public_key;
    let user = gh(&["api", "user", "--jq", ".login"], None, &public_key)?;

    let github = GitHub::from_env(&process_env);
    let published = match github.age_keys(&user) {
        Ok(keys) => keys,
        Err(error) => {
            ctx.output
                .warn(&format!("could not read the gists of {user}: {error}"));
            Vec::new()
        }
    };
    let already_published = published.contains(&public_key);
    let mut report = PublishReport {
        user,
        already_published,
        published: already_published,
        url: None,
        other_keys: published
            .into_iter()
            .filter(|key| *key != public_key)
            .collect(),
        public_key,
    };
    if !already_published {
        let question = format!(
            "Publish your public key as a public gist of github.com/{}?",
            report.user
        );
        if !confirm(&question, yes)? {
            note(ctx.output, "Nothing published.");
            if ctx.output.is_json() {
                ctx.output.json(&report)?;
            }
            return Ok(ExitStatus::Success);
        }
        let create = [
            "gist",
            "create",
            "--public",
            "--desc",
            "My public key for envsift",
            "--filename",
            GIST_FILE,
            "-",
        ];
        let text = format!("{}\n", report.public_key);
        report.url = Some(gh(&create, Some(&text), &report.public_key)?);
        report.published = true;
    }

    if ctx.output.is_json() {
        ctx.output.json(&report)?;
        return Ok(ExitStatus::Success);
    }
    if let Some(url) = &report.url {
        ctx.output.success(&format!("Published your key: {url}"));
        note(ctx.output, "GitHub can take a minute to list it.");
    } else {
        ctx.output.success("Your key is already published.");
    }
    if !report.other_keys.is_empty() {
        ctx.output.warn(&format!(
            "you also published {} other envsift key(s); files sent to you can be opened with \
             those too. Delete old ones on https://gist.github.com/{}",
            report.other_keys.len(),
            report.user
        ));
    }
    ctx.output.line(&format!(
        "People can now run: envsift send --to {}",
        report.user
    ));
    Ok(ExitStatus::Success)
}

/// Shows which keys `envsift send --to <user>` would use.
fn check(ctx: &Context, user: &str) -> CommandResult {
    let user = user.trim().trim_start_matches('@');
    let github = GitHub::from_env(&process_env);
    let found = lookup_user(&github, user)?;
    let report = CheckReport {
        user: found.user,
        keys: found
            .keys
            .iter()
            .map(|(key, origin)| CheckedKey {
                key_type: key.key_type().as_str(),
                fingerprint: key.fingerprint().to_owned(),
                source: origin.as_str(),
            })
            .collect(),
        warnings: found.warnings,
    };
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
        return Ok(ExitStatus::Success);
    }
    for warning in &report.warnings {
        ctx.output.warn(warning);
    }
    ctx.output.success(&format!(
        "{} can open what you send. It would be encrypted to:",
        report.user
    ));
    for key in &report.keys {
        let source = if key.source == "gist" {
            "envsift key, from their gist"
        } else {
            "SSH key, from their GitHub profile"
        };
        ctx.output.line(&format!(
            "  {}  {}  ({source})",
            key.key_type, key.fingerprint
        ));
    }
    Ok(ExitStatus::Success)
}

/// The key on this machine, created when there is none or when `force` asks for a new one. An old
/// key goes to another file first: whatever was sent to it can only be opened with it.
fn ensure_key(ctx: &Context, force: bool) -> Result<KeyReport, CliError> {
    let path = identity_path(&ctx.paths.config);
    let shown = path.display().to_string();
    let existing = if force { None } else { existing_key(&path)? };
    if let Some(public_key) = existing {
        return Ok(KeyReport {
            path: shown,
            public_key,
            created: false,
            previous: None,
        });
    }
    let previous = if path.exists() {
        // A copy, so that the old key stays in use when the new one can not be written.
        let old = std::fs::read(&path)
            .map(Zeroizing::new)
            .map_err(|error| CliError::io(format!("reading {shown}"), error))?;
        let backup = free_backup_path(&path)?;
        write_private(&backup, &old)?;
        Some(backup.display().to_string())
    } else {
        None
    };
    let identity = generate();
    write_private(&path, identity_file_text(&identity).as_bytes())?;
    Ok(KeyReport {
        path: shown,
        public_key: identity.public.clone(),
        created: true,
        previous,
    })
}

/// The public key of the key file, or `None` when there is no file.
fn existing_key(path: &Path) -> Result<Option<String>, CliError> {
    let Some(text) = read_optional(path)?.map(Zeroizing::new) else {
        return Ok(None);
    };
    let public_key = public_key_of_file_text(&text).ok_or_else(|| {
        failed(
            "identity",
            format!(
                "{} holds no envsift key; run `envsift key --force` to replace it",
                path.display()
            ),
        )
    })?;
    Ok(Some(public_key))
}

/// `identity.old-1.txt`, or the first number that is free. An old key is never overwritten.
fn free_backup_path(path: &Path) -> Result<PathBuf, CliError> {
    (1..=MAX_OLD_KEYS)
        .map(|number| path.with_extension(format!("old-{number}.txt")))
        .find(|backup| !backup.exists())
        .ok_or_else(|| {
            failed(
                "identity",
                format!(
                    "there are {MAX_OLD_KEYS} old keys next to {}; move some of them away first",
                    path.display()
                ),
            )
        })
}

/// Runs the GitHub CLI and returns its trimmed output.
fn gh(args: &[&str], input: Option<&str>, public_key: &str) -> Result<String, CliError> {
    let by_hand = format!(
        "Or create a public gist on https://gist.github.com with a file named {GIST_FILE} that \
         holds this line:\n  {public_key}"
    );
    let mut child = Command::new("gh")
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                failed(
                    "gh_missing",
                    format!(
                        "publishing needs the GitHub CLI (`gh`): https://cli.github.com\n{by_hand}"
                    ),
                )
            } else {
                CliError::io("starting gh", error)
            }
        })?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin
            .write_all(input.as_bytes())
            .map_err(|error| CliError::io("writing to gh", error))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| CliError::io("waiting for gh", error))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(failed(
            "gh",
            format!(
                "the GitHub CLI failed: {}\nIf you are not signed in, run `gh auth login`. \
                 {by_hand}",
                reason.trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
