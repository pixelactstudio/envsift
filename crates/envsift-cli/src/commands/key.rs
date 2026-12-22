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
use crate::ui::{Column, Page, Pairs, Table, Text, Tone, dim, link, mark, strong};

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
        return Err(CliError::Usage("--force makes a new key".into())
            .next_step("run `envsift key --force` on its own"));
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
    let out = ctx.output;
    out.note("\n`envsift init` is now called `envsift key`.");
    if EXAMPLE_FILES
        .iter()
        .any(|name| ctx.root.join(name).is_file())
    {
        out.next_step("envsift setup", "fills in .env from the example file");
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
    let mut page = Page::new();
    page.line(if report.created {
        mark(Tone::Good) + " Created your envsift key"
    } else {
        Text::from("You already have an envsift key")
    });
    let mut rows = Pairs::new();
    rows.row("Public key", strong(&report.public_key));
    rows.row("Private key", &report.path);
    if let Some(previous) = &report.previous {
        rows.row("Old key", previous);
    }
    page.add(rows);
    let out = ctx.output;
    out.page(&page);
    out.hint("Keep the private key to yourself. Anyone with it can open what is sent to you.");
    if let Some(previous) = &report.previous {
        let open = format!("envsift open -i {previous} <link>");
        out.next_step(&open, "opens what was sent to the old key");
    }
    out.next_step(
        "envsift key publish",
        "puts the public key on GitHub, so that people can send to you",
    );
    Ok(ExitStatus::Success)
}

/// Prints the public key alone on stdout, so it can be piped.
fn show(ctx: &Context) -> CommandResult {
    let path = identity_path(&ctx.paths.config);
    let Some(public_key) = existing_key(&path)? else {
        return Err(
            CliError::failed("no_identity", "you have no envsift key yet")
                .next_step("run `envsift key` to create one"),
        );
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
        ctx.output.hint(&format!("The private key is in {path}"));
    }
    Ok(ExitStatus::Success)
}

/// Publishes the public key with the GitHub CLI, which already knows who the user is.
fn publish(ctx: &Context, yes: bool) -> CommandResult {
    let key = ensure_key(ctx, false)?;
    if key.created {
        let path = &key.path;
        ctx.output
            .note(&format!("Created your envsift key in {path}"));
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
            ctx.output.note("Nothing published.");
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
    let mut page = Page::new();
    page.line(match &report.url {
        Some(url) => mark(Tone::Good) + " Published your key: " + link(url, url),
        None => mark(Tone::Good) + " Your key is already published",
    });
    let send = format!("envsift send --to {}", report.user);
    page.line(Text::from("People can now run ") + strong(send));
    ctx.output.page(&page);
    if report.url.is_some() {
        ctx.output.note("GitHub can take a minute to list it.");
    }
    if !report.other_keys.is_empty() {
        ctx.output.warn(&format!(
            "you also published {} other envsift key(s); files sent to you can be opened with \
             those too. Delete old ones on https://gist.github.com/{}",
            report.other_keys.len(),
            report.user
        ));
    }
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
    let mut page = Page::new();
    page.line(mark(Tone::Good) + format!(" {} can open what you send", report.user));
    let mut table = Table::new([
        Column::new("Key"),
        Column::new("Fingerprint"),
        Column::new("Found in").shorten().optional(),
    ]);
    for key in &report.keys {
        let source = if key.source == "gist" {
            "their public gist"
        } else {
            "their GitHub profile"
        };
        table.row([strong(key.key_type), (&key.fingerprint).into(), dim(source)]);
    }
    page.add(table);
    ctx.output.page(&page);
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
        CliError::failed(
            "identity",
            format!("{} holds no envsift key", path.display()),
        )
        .next_step("run `envsift key --force` to replace it")
    })?;
    Ok(Some(public_key))
}

/// `identity.old-1.txt`, or the first number that is free. An old key is never overwritten.
fn free_backup_path(path: &Path) -> Result<PathBuf, CliError> {
    (1..=MAX_OLD_KEYS)
        .map(|number| path.with_extension(format!("old-{number}.txt")))
        .find(|backup| !backup.exists())
        .ok_or_else(|| {
            let message = format!(
                "there are {MAX_OLD_KEYS} old keys next to {}",
                path.display()
            );
            CliError::failed("identity", message).next_step("move some of them away first")
        })
}

/// Runs the GitHub CLI and returns its trimmed output.
fn gh(args: &[&str], input: Option<&str>, public_key: &str) -> Result<String, CliError> {
    let by_hand = format!(
        "or create a public gist on https://gist.github.com with a file named {GIST_FILE} that \
         holds this line:\n{public_key}"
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
                CliError::failed("gh_missing", "publishing needs the GitHub CLI (`gh`)")
                    .next_step(format!("install it from https://cli.github.com, {by_hand}"))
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
        return Err(CliError::failed("gh", "the GitHub CLI failed")
            .why(reason.trim())
            .next_step(format!(
                "run `gh auth login` if you are not signed in, {by_hand}"
            )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
