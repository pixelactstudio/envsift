//! `envsift open`: decrypt a link or file sent with `envsift send`.
//!
//! Accepts a link, a `.envsift` file or a raw `.age` file. Signed payloads are checked against
//! the sender's GitHub keys before anything is decrypted. The values go to stdout, to a file, or
//! into an env file after a preview of what changes there.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_core::envfiles::in_git_repo;
use envsift_core::parser::parse;
use envsift_crypto::github::{GitHub, KeySource};
use envsift_crypto::keys::parse_keys;
use envsift_crypto::send::{Header, Payload, PayloadKind, Terms};
use envsift_crypto::{Error, sign, time};
use serde::Serialize;
use zeroize::Zeroizing;

use super::{CommandResult, Context, setup};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{is_inside, read_optional, relative, resolve, shown, write_private};
use crate::share::merge::{self, MergePlan};
use crate::share::prompt::{choose, confirm};
use crate::share::select::{Selection, assignments};
use crate::share::{failed, gitignore, identities, live_keys, moment, note};
use crate::ui::{Page, Pairs, Text, Tone, plural, prompt, strong};

/// The file that `--merge` changes when it names none.
const ENV: &str = ".env";

/// Answers to what to do with the values.
const SHOW: &str = "Show them here";
const NEW_ONLY: &str = "Only add the new ones";
const CHOOSE: &str = "Choose which ones";
const STOP: &str = "Stop, write nothing";

/// Names and values.
type Values = Vec<(String, Zeroizing<String>)>;

/// Arguments for `envsift open`.
#[derive(Debug, Clone, Args)]
pub struct OpenArgs {
    /// Link, `.envsift` file or `.age` file.
    #[arg(value_name = "LINK|FILE", required_unless_present = "merge")]
    pub input: Option<String>,

    /// SSH key or envsift identity used to decrypt.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Print the decrypted text to stdout (the default without a terminal).
    #[arg(long, conflicts_with_all = ["write", "merge", "app"])]
    pub print: bool,

    /// Write the decrypted text to FILE.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["merge", "app"])]
    pub write: Option<PathBuf>,

    /// Preview and merge the decrypted values into FILE (default: `.env`).
    #[arg(long, value_name = "FILE", num_args = 0..=1, default_missing_value = ENV)]
    pub merge: Option<PathBuf>,

    /// Preview and merge them into the env file of this app of a monorepo: its name or folder.
    #[arg(long, value_name = "NAME", conflicts_with = "merge")]
    pub app: Option<String>,

    /// Which variables to take.
    #[command(flatten)]
    pub select: Selection,

    /// Do not ask before writing or merging.
    #[arg(short, long)]
    pub yes: bool,
}

impl OpenArgs {
    /// What to open and the file to merge into. In `open --merge <LINK>` the parser takes the link
    /// for the name of that file.
    fn input_and_merge(&self) -> (String, Option<PathBuf>) {
        match (&self.input, &self.merge) {
            (Some(input), merge) => (input.clone(), merge.clone()),
            (None, Some(input)) => (input.to_string_lossy().into_owned(), Some(ENV.into())),
            (None, None) => (String::new(), None),
        }
    }
}

/// Result of the signature check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Signature {
    Verified,
    Unsigned,
    Unchecked,
}

/// What happens to the values.
enum Place {
    /// They go to stdout.
    Print,
    /// The text becomes this file.
    Write(PathBuf),
    /// They are merged into this file.
    Merge(Target),
    /// Nothing.
    Nowhere,
}

/// An env file and the root of its project.
struct Target {
    root: PathBuf,
    file: PathBuf,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    to: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<PayloadKind>,
    signature: Signature,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    written: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    merge: Option<MergePlan>,
}

/// Runs `envsift open`.
pub fn run(ctx: &Context, args: &OpenArgs) -> CommandResult {
    refuse_agents("show decrypted values")?;
    let (input, merge) = args.input_and_merge();
    let place = place(ctx, args, merge.as_deref())?;
    let payload = load_payload(ctx, &input)?;
    let signature = match &payload.header {
        Some(header) => check_header(ctx, header, &payload.age)?,
        None => Signature::Unsigned,
    };
    let (terms, mut content) = decrypt(ctx, args, &payload)?;
    let expires_at = terms.expires.map(time::iso8601_from_unix);
    show_terms(ctx, &terms, expires_at.as_deref());
    if !args.select.is_empty() {
        content = selected(&content, &args.select)?;
    }
    let place = match place {
        Some(place) => place,
        None => ask_place(ctx, &content)?,
    };

    let header = payload.header.as_ref();
    let mut report = OpenReport {
        from: header.and_then(|header| header.from.clone()),
        to: header.map_or_else(Vec::new, |header| header.to.clone()),
        kind: header.map(|header| header.kind),
        signature,
        note: terms.note,
        expires_at,
        text: None,
        written: None,
        merge: None,
    };
    match place {
        Place::Merge(target) => {
            report.merge = merge_into(ctx, &target, utf8(&content)?, args.yes)?;
            let written = report.merge.is_some();
            report.written = written.then(|| target.file.display().to_string());
        }
        Place::Write(path) => {
            if write_file(ctx, &path, &content, args.yes)? {
                report.written = Some(path.display().to_string());
            }
        }
        Place::Print if ctx.output.is_json() => report.text = Some(utf8(&content)?.to_owned()),
        Place::Print => {
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(&content)
                .and_then(|()| stdout.flush())
                .map_err(|error| CliError::io("writing to stdout", error))?;
        }
        Place::Nowhere => note(ctx.output, "Nothing written."),
    }
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
    }
    Ok(ExitStatus::Success)
}

/// Where the flags want the values, or `None` when they do not say.
fn place(ctx: &Context, args: &OpenArgs, merge: Option<&Path>) -> Result<Option<Place>, CliError> {
    if let Some(name) = &args.app {
        let (root, file) = setup::env_file_of(ctx, name)?;
        return Ok(Some(Place::Merge(Target { root, file })));
    }
    Ok(if let Some(path) = merge {
        Some(Place::Merge(target(ctx, path)))
    } else if let Some(path) = &args.write {
        Some(Place::Write(resolve(ctx, path)))
    } else {
        args.print.then_some(Place::Print)
    })
}

fn target(ctx: &Context, path: &Path) -> Target {
    Target {
        root: ctx.root.clone(),
        file: resolve(ctx, path),
    }
}

/// Asks what to do with variables, when there is a person who would otherwise see them on the
/// screen. Everything else is printed.
fn ask_place(ctx: &Context, content: &[u8]) -> Result<Place, CliError> {
    let values = std::str::from_utf8(content).map_or_else(|_| Vec::new(), values_of);
    let has_reader = prompt::interactive() && std::io::stdout().is_terminal();
    if values.is_empty() || !has_reader || ctx.output.is_json() || ctx.output.is_quiet() {
        return Ok(Place::Print);
    }
    let target = target(ctx, Path::new(ENV));
    let plan = merge::plan(&read(&target.file)?, &values);
    let merge = if plan.has_changes() {
        format!("Merge them into {ENV} ({})", plan.summary())
    } else {
        format!("Compare them with {ENV}, which has them all")
    };
    let count = plural(values.len(), "variable");
    let question = format!("What do you want to do with {count}?");
    let options = vec![merge, SHOW.to_owned(), STOP.to_owned()];
    Ok(match prompt::select(&question, options)?.as_str() {
        SHOW => Place::Print,
        STOP => Place::Nowhere,
        _ => Place::Merge(target),
    })
}

fn values_of(text: &str) -> Values {
    parse(text).into_pairs()
}

fn utf8(bytes: &[u8]) -> Result<&str, CliError> {
    std::str::from_utf8(bytes)
        .map_err(|_| failed("not_text", "the payload is not text; use --write <file>"))
}

/// Only the variables that the flags name, without the comments around them.
fn selected(content: &[u8], select: &Selection) -> Result<Zeroizing<Vec<u8>>, CliError> {
    let text = utf8(content)?;
    let names: Vec<String> = values_of(text).into_iter().map(|(name, _)| name).collect();
    if names.is_empty() {
        return Err(not_env().next_step("leave out `--only` and `--except`"));
    }
    let picked = assignments(text, &select.pick(&names)?);
    Ok(Zeroizing::new(picked.as_bytes().to_vec()))
}

fn not_env() -> CliError {
    CliError::failed("not_env", "the payload has no KEY=value lines")
}

fn load_payload(ctx: &Context, input: &str) -> Result<Payload, CliError> {
    let trimmed = input.trim();
    if Payload::is_encoded(trimmed) {
        return Ok(Payload::decode_text(trimmed)?);
    }
    let path = resolve(ctx, Path::new(input));
    let bytes = std::fs::read(&path)
        .map_err(|error| CliError::io(format!("reading {}", shown(&path)), error))?;
    Ok(Payload::decode(&bytes)?)
}

/// Decrypts the payload, unless its end date has passed.
fn decrypt(
    ctx: &Context,
    args: &OpenArgs,
    payload: &Payload,
) -> Result<(Terms, Zeroizing<Vec<u8>>), CliError> {
    let header = payload.header.as_ref();
    let identities = identities::load_all(ctx, args.identity.as_deref())?;
    let (terms, content) =
        payload.open(&identities).map_err(|error| match error {
            Error::NoMatchingKey => {
                let users = header.map(|header| header.to.join(", "));
                let made_for = users.map_or_else(String::new, |users| {
                    format!("it was made for the keys that {users} had on GitHub; ")
                });
                CliError::failed("no_matching_key", "none of your keys opens this")
                .why(format!("{made_for}tried {}", identities.labels().join(", ")))
                .next_step(
                    "pass another private key with `-i`, or run `envsift key publish` and ask for \
                     a new link",
                )
            }
            other => other.into(),
        })?;
    if let Some(expires) = terms.expires.filter(|at| *at <= time::now_unix()) {
        let sender = header.and_then(|header| header.from.as_deref());
        return Err(CliError::failed(
            "expired",
            format!(
                "this expired on {}",
                moment(&time::iso8601_from_unix(expires))
            ),
        )
        .why("the sender set an end date for it")
        .next_step(format!(
            "ask {} to send it again",
            sender.unwrap_or("the sender")
        )));
    }
    Ok((terms, content))
}

/// Shows what the sender says about the values.
fn show_terms(ctx: &Context, terms: &Terms, expires_at: Option<&str>) {
    let mut rows = Pairs::new();
    if let Some(note) = &terms.note {
        rows.row("Note", note);
    }
    if let Some(expires_at) = expires_at {
        rows.row("Expires", moment(expires_at));
    }
    if !rows.is_empty() {
        let mut page = Page::new();
        page.add(rows);
        ctx.output.aside(&page);
    }
}

/// Shows who the payload is for and checks the signature against the sender's GitHub keys.
fn check_header(ctx: &Context, header: &Header, age: &[u8]) -> Result<Signature, CliError> {
    let from = header.from.as_deref();
    let mut rows = Pairs::new();
    if let Some(from) = from {
        rows.row("From", strong(from));
    }
    rows.row("For", header.to.join(", "));
    rows.row("Made", moment(&header.created_at));
    if let Some(vars) = header.vars {
        rows.row("Holds", plural(vars, "variable"));
    }
    let mut page = Page::new();
    page.add(rows);
    ctx.output.aside(&page);

    let Some(armored) = header.signature()? else {
        ctx.output
            .warn("Not signed: check with the sender that this link really comes from them.");
        return Ok(Signature::Unsigned);
    };
    let Some(from) = from else {
        ctx.output
            .warn("Signed, but the sender is unknown, so the signature cannot be checked.");
        return Ok(Signature::Unchecked);
    };
    let github = GitHub::from_env(&process_env);
    let lines = match github.ssh_keys(from) {
        Ok(lines) => lines,
        Err(error) => {
            ctx.output
                .warn(&format!("Could not check the signature of {from}: {error}"));
            return Ok(Signature::Unchecked);
        }
    };
    let keys = parse_keys(lines.iter().map(String::as_str)).keys;
    match sign::verify(&armored, age, &keys)? {
        Some(key) => {
            // stderr: stdout may be the decrypted text.
            note(
                ctx.output,
                &format!(
                    "✓ Signed by {from} ({} {})",
                    key.key_type(),
                    key.fingerprint()
                ),
            );
            Ok(Signature::Verified)
        }
        None => Err(failed(
            "signature",
            format!(
                "the signature does not match any of {from}'s keys on GitHub; do not trust this \
                 payload"
            ),
        )),
    }
}

/// Writes the plaintext to `path` (0600). Returns whether it wrote.
fn write_file(ctx: &Context, path: &Path, plaintext: &[u8], yes: bool) -> Result<bool, CliError> {
    let name = shown(path);
    if path.exists() && !confirm(&format!("Overwrite {name}?"), yes)? {
        note(ctx.output, "Nothing written.");
        return Ok(false);
    }
    keep_out_of_git(ctx, &ctx.root, path)?;
    write_private(path, plaintext)?;
    if !ctx.output.is_json() {
        ctx.output.success(&format!("Wrote {name}"));
    }
    Ok(true)
}

/// Tells git to ignore a file in the project before values go in, or says that it is too late.
fn keep_out_of_git(ctx: &Context, root: &Path, file: &Path) -> Result<(), CliError> {
    if !in_git_repo(root) || !is_inside(root, file) {
        return Ok(());
    }
    let name = shown(file);
    if gitignore::is_tracked(root, &relative(root, file)) {
        ctx.output.warn(&format!(
            "{name} is tracked by git, so these values would be committed"
        ));
    } else if gitignore::keep_out(root, file)? {
        note(ctx.output, &format!("Added {name} to .gitignore"));
    }
    Ok(())
}

/// The text of an env file, empty when there is none.
fn read(path: &Path) -> Result<Zeroizing<String>, CliError> {
    Ok(Zeroizing::new(read_optional(path)?.unwrap_or_default()))
}

/// Shows what changes, asks, and merges. Returns the changes when it wrote.
fn merge_into(
    ctx: &Context,
    target: &Target,
    text: &str,
    yes: bool,
) -> Result<Option<MergePlan>, CliError> {
    let name = shown(&target.file);
    let mut incoming = values_of(text);
    if incoming.is_empty() {
        return Err(not_env().next_step("use `--print` or `--write <file>`"));
    }
    let plan = merge::plan(&read(&target.file)?, &incoming);
    if !ctx.output.is_json() {
        ctx.output.page(&preview(&plan, &name));
    }
    if !plan.has_changes() {
        note(ctx.output, &format!("{name} is up to date."));
        return Ok(None);
    }
    let picked = pick_changes(&plan, &name, yes)?;
    if picked.is_empty() {
        note(ctx.output, "Nothing written.");
        return Ok(None);
    }
    incoming.retain(|(name, _)| picked.contains(name) || plan.same.contains(name));

    keep_out_of_git(ctx, &target.root, &target.file)?;
    // The file may have changed while the question was open.
    let current = read(&target.file)?;
    let plan = merge::plan(&current, &incoming);
    let merged = merge::apply(&current, &incoming)?;
    write_private(&target.file, merged.as_bytes())?;
    if !ctx.output.is_json() {
        let summary = plan.summary();
        ctx.output
            .success(&format!("Merged into {name} ({summary})"));
    }
    let written = incoming
        .iter()
        .filter(|(name, _)| picked.contains(name))
        .map(|(name, value)| (name.as_str(), value.as_str()));
    let live = live_keys(written);
    if !live.is_empty() {
        ctx.output.warn(&format!(
            "{} works on live data. Use a test key on a developer's machine.",
            live.join(", ")
        ));
    }
    Ok(Some(plan))
}

/// The names that are new, that change and that stay, with a sign for each.
fn preview(plan: &MergePlan, name: &str) -> Page {
    let mut page = Page::new();
    page.section(name, &plan.summary());
    for (tone, sign, names) in [
        (Tone::Good, "+ ", &plan.added),
        (Tone::Warn, "~ ", &plan.changed),
        (Tone::Dim, "= ", &plan.same),
    ] {
        if !names.is_empty() {
            page.line(Text::toned(tone, sign) + names.join(", "));
        }
    }
    page
}

/// Asks which changes to make. `yes` makes all of them.
fn pick_changes(plan: &MergePlan, name: &str, yes: bool) -> Result<Vec<String>, CliError> {
    let changes: Vec<String> = plan.added.iter().chain(&plan.changed).cloned().collect();
    let question = format!("Merge into {name}?");
    if yes || !prompt::interactive() {
        return Ok(if confirm(&question, yes)? {
            changes
        } else {
            Vec::new()
        });
    }
    let mut options = vec![format!("Merge {}", plural(changes.len(), "variable"))];
    if !plan.added.is_empty() && !plan.changed.is_empty() {
        options.push(NEW_ONLY.to_owned());
    }
    if changes.len() > 1 {
        options.push(CHOOSE.to_owned());
    }
    options.push(STOP.to_owned());
    Ok(match prompt::select(&question, options)?.as_str() {
        NEW_ONLY => plan.added.clone(),
        CHOOSE => {
            let is_new = |name: &String| plan.added.contains(name);
            let rows = changes.iter().map(|name| {
                let sign = if is_new(name) { '+' } else { '~' };
                format!("{sign} {name}")
            });
            let picked = choose("Which ones do you want to merge?", rows.collect())?;
            picked.into_iter().map(|at| changes[at].clone()).collect()
        }
        STOP => Vec::new(),
        _ => changes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_every_name_with_a_sign() {
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        let plan = MergePlan {
            added: names(&["A", "B"]),
            changed: names(&["C"]),
            ..MergePlan::default()
        };
        assert_eq!(
            preview(&plan, ".env").to_plain(80).trim_end(),
            ".env  2 new, 1 changed, 0 same\n  + A, B\n  ~ C"
        );
    }
}
