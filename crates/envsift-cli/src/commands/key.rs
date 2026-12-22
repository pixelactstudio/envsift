//! `envsift key`: your envsift key, for receiving encrypted env files.
//!
//! For people whose SSH key cannot decrypt age files (hardware keys, ECDSA keys), who have no SSH
//! key on GitHub, or who want a separate key for secrets. The public key is published as a public
//! gist file named `envsift.pub`, where `envsift send --to <user>` finds it. A backup is an age
//! file with a passphrase, so that it also opens without envsift. `envsift init` is the old name
//! of this command.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::{Args, Subcommand};
use envsift_core::quote::quote_name;
use envsift_core::schema::Generate;
use envsift_crypto::github::{GIST_FILE, GitHub, KeySource, lookup_user};
use envsift_crypto::identity::{generate, identity_file_text, public_key_of_file_text};
use envsift_crypto::seal;
use serde::Serialize;
use zeroize::Zeroizing;

use super::{CommandResult, Context, setup};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{read_optional, resolve, shown, write_private};
use crate::share::identities::{self, identity_path};
use crate::share::prompt::{confirm, secret_value};
use crate::share::{github_login, gitignore};
use crate::ui::{Column, Page, Pairs, Table, Text, Tone, dim, good, link, mark, prompt, strong};

/// Most old keys kept next to the current one.
const MAX_OLD_KEYS: u32 = 1000;

/// Shortest passphrase for a backup, in characters. Whoever finds the file can guess at leisure.
const MIN_PASSPHRASE: usize = 12;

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
        /// GitHub username (default: yours, and which of the keys are on this machine).
        #[arg(value_name = "USER")]
        user: Option<String>,
    },
    /// Write a copy of your private key that only a passphrase opens.
    Backup {
        /// File to write, such as `envsift-key.age`.
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    /// Bring your key back from a backup, or from the key file of another machine.
    Restore {
        /// The backup, or a copy of `identity.txt`.
        #[arg(value_name = "FILE")]
        file: PathBuf,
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
            Some(KeyCommand::Backup { .. }) => "key backup",
            Some(KeyCommand::Restore { .. }) => "key restore",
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
    /// Other keys on this machine that open what people send.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    others: Vec<OtherKey>,
}

#[derive(Serialize)]
struct OtherKey {
    path: String,
    #[serde(rename = "type")]
    key_type: &'static str,
    fingerprint: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BackupReport {
    file: String,
    public_key: String,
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
#[serde(rename_all = "camelCase")]
struct CheckedKey {
    #[serde(rename = "type")]
    key_type: &'static str,
    fingerprint: String,
    source: &'static str,
    on_this_machine: bool,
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
        Some(KeyCommand::Check { user }) => check(ctx, user.as_deref()),
        Some(KeyCommand::Backup { file }) => backup(ctx, file),
        Some(KeyCommand::Restore { file }) => restore(ctx, file),
    }
}

/// Runs `envsift init`, which people also type to set a project up.
pub fn run_init(ctx: &Context, args: &InitArgs) -> CommandResult {
    let status = create(ctx, args.force)?;
    let out = ctx.output;
    out.note("\n`envsift init` is now called `envsift key`.");
    if setup::example_file(&ctx.root).is_some() {
        out.next_step("envsift setup", "fills in .env from the example file");
    }
    Ok(status)
}

/// Creates the key, or shows the one that exists.
fn create(ctx: &Context, force: bool) -> CommandResult {
    if !force && !wants_key(ctx)? {
        ctx.output.note("No key created.");
        return Ok(ExitStatus::Success);
    }
    let mut report = ensure_key(ctx, force)?;
    report.others = other_keys(ctx, &report.path);
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
        return Ok(ExitStatus::Success);
    }
    let title = if report.created {
        mark(Tone::Good) + " Created your envsift key"
    } else {
        Text::from("You already have an envsift key")
    };
    let out = ctx.output;
    out.page(&key_page(title, &report));
    out.hint("Keep the private key to yourself. Anyone with it can open what is sent to you.");
    out.next_step(
        "envsift key publish",
        "puts the public key on GitHub, so that people can send to you",
    );
    out.next_step(
        "envsift key backup ~/envsift-key.age",
        "makes a copy with a passphrase; without the key nobody can open what was sent to it",
    );
    Ok(ExitStatus::Success)
}

/// Asks before a first key is made for somebody whose SSH key already does the same.
fn wants_key(ctx: &Context) -> Result<bool, CliError> {
    let path = identity_path(&ctx.paths.config);
    if !prompt::interactive() || ctx.output.is_json() || existing_key(&path)?.is_some() {
        return Ok(true);
    }
    let keys = other_keys(ctx, &path.display().to_string());
    let Some(ssh) = keys.iter().find(|key| key.key_type.starts_with("ssh-")) else {
        return Ok(true);
    };
    let mut page = Page::new();
    page.line("You may not need an envsift key.");
    page.line(format!(
        "{} opens what people send you when it is on your GitHub profile.",
        ssh.path
    ));
    ctx.output.aside(&page);
    ctx.output
        .next_step("envsift key check", "shows whether it is");
    prompt::confirm("Make a separate key for secrets anyway?", false)
}

fn key_page(title: Text, report: &KeyReport) -> Page {
    let mut page = Page::new();
    page.line(title);
    let mut rows = Pairs::new();
    rows.row("Public key", strong(&report.public_key));
    rows.row("Private key", &report.path);
    if let Some(previous) = &report.previous {
        rows.row("Old key", previous);
    }
    page.add(rows);
    if !report.others.is_empty() {
        page.section("Also opens what people send you", "");
        let mut table = Table::new([Column::new("").path(), Column::new(""), Column::new("")]);
        for key in &report.others {
            table.row([
                Text::from(&key.path),
                Text::from(key.key_type),
                dim(&key.fingerprint),
            ]);
        }
        page.add(table);
    }
    page
}

/// The keys on this machine besides the envsift key in `own`: SSH keys and replaced envsift keys.
fn other_keys(ctx: &Context, own: &str) -> Vec<OtherKey> {
    let Ok(identities) = identities::load_all(ctx, None) else {
        return Vec::new();
    };
    identities
        .labeled_keys()
        .filter(|(label, _)| *label != own)
        .filter_map(|(label, key)| {
            let key = key?;
            Some(OtherKey {
                path: label.to_owned(),
                key_type: key.key_type().as_str(),
                fingerprint: key.fingerprint().to_owned(),
            })
        })
        .collect()
}

fn no_key() -> CliError {
    CliError::failed("no_identity", "you have no envsift key yet")
        .next_step("run `envsift key` to create one")
}

/// Prints the public key alone on stdout, so it can be piped.
fn show(ctx: &Context) -> CommandResult {
    let path = identity_path(&ctx.paths.config);
    let public_key = existing_key(&path)?.ok_or_else(no_key)?;
    let path = path.display().to_string();
    if ctx.output.is_json() {
        ctx.output.json(&KeyReport {
            path,
            public_key,
            created: false,
            previous: None,
            others: Vec::new(),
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

/// Shows which keys `envsift send --to <user>` would use, and which of them are on this machine.
fn check(ctx: &Context, user: Option<&str>) -> CommandResult {
    let me = github_login();
    let user = user.map(|user| user.trim().trim_start_matches('@').to_owned());
    let is_me = |user: &String| me.as_ref().is_some_and(|me| me.eq_ignore_ascii_case(user));
    let is_me = user.as_ref().is_none_or(is_me);
    let Some(user) = user.or(me) else {
        return Err(CliError::Usage("say whose keys to check".into()).next_step(
            "run `envsift key check <user>`, or sign in once with `gh auth login`",
        ));
    };
    let github = GitHub::from_env(&process_env);
    let found = lookup_user(&github, &user)?;
    let here = identities::load_all(ctx, None)
        .map(|identities| identities.public_keys())
        .unwrap_or_default();
    let report = CheckReport {
        user: found.user,
        keys: found
            .keys
            .iter()
            .map(|(key, origin)| CheckedKey {
                key_type: key.key_type().as_str(),
                fingerprint: key.fingerprint().to_owned(),
                source: origin.as_str(),
                on_this_machine: here.contains(key),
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
    page.line(if is_me {
        Text::from(format!("People who send to {} encrypt to:", report.user))
    } else {
        mark(Tone::Good) + format!(" {} can open what you send", report.user)
    });
    let last = if is_me { "On this machine" } else { "" };
    let mut table = Table::new([
        Column::new("Key"),
        Column::new("Fingerprint"),
        Column::new("Found in").shorten().optional(),
        Column::new(last),
    ]);
    for key in &report.keys {
        let source = if key.source == "gist" {
            "public gist"
        } else {
            "GitHub profile"
        };
        let here = match (is_me, key.on_this_machine) {
            (false, _) => Text::new(),
            (true, true) => good("yes"),
            (true, false) => dim("no"),
        };
        table.row([
            strong(key.key_type),
            (&key.fingerprint).into(),
            dim(source),
            here,
        ]);
    }
    page.add(table);
    ctx.output.page(&page);
    if is_me && !report.keys.iter().any(|key| key.on_this_machine) {
        ctx.output
            .warn("Nothing on this machine opens what people send you.");
        ctx.output.next_step(
            "envsift key restore <file>",
            "brings your key from a backup",
        );
        ctx.output
            .next_step("envsift key publish", "publishes the key of this machine");
    }
    Ok(ExitStatus::Success)
}

/// Writes a copy of the key that only a passphrase opens.
fn backup(ctx: &Context, file: &Path) -> CommandResult {
    refuse_agents("copy your private key")?;
    let path = identity_path(&ctx.paths.config);
    let public_key = existing_key(&path)?.ok_or_else(no_key)?;
    let text = Zeroizing::new(read_optional(&path)?.unwrap_or_default());
    let target = resolve(ctx, file);
    let name = shown(&target);
    // Also a link that leads nowhere: writing would follow it.
    if target.symlink_metadata().is_ok() {
        return Err(CliError::Usage(format!("{name} exists already"))
            .next_step("choose another name, so that no backup is lost"));
    }
    let passphrase = new_passphrase(ctx)?;
    let sealed = seal::encrypt_with_passphrase(&passphrase, text.as_bytes())?;
    write_private(&target, &sealed)?;
    if ctx.output.is_json() {
        ctx.output.json(&BackupReport {
            file: target.display().to_string(),
            public_key,
        })?;
        return Ok(ExitStatus::Success);
    }
    let out = ctx.output;
    out.success(&format!("Wrote a backup of your key to {name}"));
    if gitignore::is_exposed(&target) {
        out.warn(&format!(
            "{name} is in a git repository. Do not commit it: whoever has the file can guess the \
             passphrase as often as they like."
        ));
    }
    out.hint("Keep the passphrase somewhere else. Without it nobody can open the backup.");
    if let Some(name) = quote_name(&name) {
        out.next_step(
            &format!("envsift key restore {name}"),
            "brings the key back, also on another machine",
        );
    }
    Ok(ExitStatus::Success)
}

/// Asks for a passphrase twice, or makes one. Without a terminal it comes from stdin.
fn new_passphrase(ctx: &Context) -> Result<Zeroizing<String>, CliError> {
    let passphrase = if prompt::interactive() {
        let typed = prompt::hidden("Passphrase for the backup (Enter: make one)")?;
        if typed.is_empty() {
            let made = random_passphrase()?;
            let mut rows = Pairs::new();
            rows.row("Passphrase", strong(made.as_str()));
            let mut page = Page::new();
            page.add(rows);
            ctx.output.aside(&page);
            return Ok(made);
        }
        if *prompt::hidden("The same passphrase again")? != *typed {
            return Err(CliError::Usage("the passphrases are not the same".into()));
        }
        typed
    } else {
        secret_value("Passphrase for the backup: ")?
    };
    if passphrase.chars().count() < MIN_PASSPHRASE {
        let message = format!("the passphrase needs at least {MIN_PASSPHRASE} characters");
        return Err(
            CliError::Usage(message).why("whoever finds the file can try as many as they like")
        );
    }
    Ok(passphrase)
}

/// 128 random bits in groups that people can copy by hand: `3f0a-91bc-…`.
fn random_passphrase() -> Result<Zeroizing<String>, CliError> {
    let digits = Generate::Hex(16)
        .generate()
        .map(Zeroizing::new)
        .map_err(|error| CliError::failed("generate", error.to_string()))?;
    let groups: Vec<&str> = (0..digits.len())
        .step_by(4)
        .map(|at| &digits[at..at + 4])
        .collect();
    Ok(Zeroizing::new(groups.join("-")))
}

/// Puts the key of a backup in its place. A different key that is there already is kept.
fn restore(ctx: &Context, file: &Path) -> CommandResult {
    refuse_agents("replace your private key")?;
    let source = resolve(ctx, file);
    let name = shown(&source);
    let mut bytes = std::fs::read(&source)
        .map(Zeroizing::new)
        .map_err(|error| CliError::io(format!("reading {name}"), error))?;
    if seal::needs_passphrase(&bytes) {
        let passphrase = secret_value("Passphrase of the backup: ")?;
        bytes = seal::decrypt_with_passphrase(&passphrase, &bytes)?;
    }
    let text = std::str::from_utf8(&bytes).unwrap_or_default();
    let public_key = public_key_of_file_text(text).ok_or_else(|| {
        CliError::failed("identity", format!("{name} holds no envsift key"))
            .next_step("name a file from `envsift key backup`, or a copy of identity.txt")
    })?;
    let path = identity_path(&ctx.paths.config);
    let is_here = existing_key(&path).is_ok_and(|known| known.as_ref() == Some(&public_key));
    let mut previous = None;
    if !is_here {
        previous = keep_old(&path)?;
        write_private(&path, &bytes)?;
    }
    let report = KeyReport {
        path: path.display().to_string(),
        public_key,
        created: !is_here,
        previous,
        others: Vec::new(),
    };
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
        return Ok(ExitStatus::Success);
    }
    let title = if is_here {
        Text::from("This key is on this machine already")
    } else {
        mark(Tone::Good) + " Your key is back"
    };
    ctx.output.page(&key_page(title, &report));
    ctx.output
        .next_step("envsift key check", "shows whether people encrypt to it");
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
            others: Vec::new(),
        });
    }
    let previous = keep_old(&path)?;
    let identity = generate();
    write_private(&path, identity_file_text(&identity).as_bytes())?;
    Ok(KeyReport {
        path: shown,
        public_key: identity.public.clone(),
        created: true,
        previous,
        others: Vec::new(),
    })
}

/// Copies the key file to another name, so that the old key stays in use when the new one can not
/// be written. Returns the copy, or `None` when there is no key file.
fn keep_old(path: &Path) -> Result<Option<String>, CliError> {
    if !path.exists() {
        return Ok(None);
    }
    let old = std::fs::read(path)
        .map(Zeroizing::new)
        .map_err(|error| CliError::io(format!("reading {}", path.display()), error))?;
    let copy = free_backup_path(path)?;
    write_private(&copy, &old)?;
    Ok(Some(copy.display().to_string()))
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
