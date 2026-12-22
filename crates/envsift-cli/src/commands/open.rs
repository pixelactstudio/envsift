//! `envsift open`: decrypt a link or file sent with `envsift send`.
//!
//! Accepts a link, a `.envsift` file or a raw `.age` file. Signed payloads are checked against
//! the sender's GitHub keys before anything is decrypted. The values go to stdout, to a file, or
//! into the env files of an app after a preview of what changes there, see [`apply`].

mod apply;

use std::io::{IsTerminal, Read, Write};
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

use self::apply::{Written, merge_into, parts, whole_values};
use super::setup::AppFiles;
use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{is_inside, relative, resolve, shown, write_private};
use crate::share::merge::MergePlan;
use crate::share::prompt::{confirm, interactive, pasted};
use crate::share::select::{Selection, assignments};
use crate::share::{failed, gitignore, identities, moment, note};
use crate::ui::{Page, Pairs, dim, plural, prompt, strong};

/// Answers to what to do with the values.
const SHOW: &str = "Show them here";
const STOP: &str = "Stop, write nothing";

/// Arguments for `envsift open`.
#[derive(Debug, Clone, Args)]
pub struct OpenArgs {
    /// Link, `.envsift` file or `.age` file. Without it envsift asks for the link, or reads it
    /// from stdin when there is no terminal, like `-`.
    #[arg(value_name = "LINK|FILE|-")]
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

    /// Preview and merge the decrypted values, each into the env file that your app takes it
    /// from, or all of them into FILE.
    #[arg(long, value_name = "FILE", num_args = 0..=1)]
    #[allow(clippy::option_option)]
    pub merge: Option<Option<PathBuf>>,

    /// The same for another app of a monorepo: its name or folder.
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
    /// What to open, and the file that `--merge` names. In `open --merge <LINK>` the parser takes
    /// the link for that name.
    fn input_and_file(&self) -> (Option<&Path>, Option<&Path>) {
        let named = self.merge.as_ref().and_then(Option::as_deref);
        match (&self.input, named) {
            (None, Some(named)) if is_payload(named) => (Some(named), None),
            (input, named) => (input.as_deref().map(Path::new), named),
        }
    }
}

/// Whether an argument is something to open, and not an env file to write.
fn is_payload(argument: &Path) -> bool {
    let has = |wanted: &str| {
        let extension = argument.extension();
        extension.is_some_and(|it| it.eq_ignore_ascii_case(wanted))
    };
    argument == Path::new("-")
        || argument.to_str().is_some_and(Payload::is_encoded)
        || has("envsift")
        || has("age")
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
    /// They are merged into these files.
    Merge(AppFiles),
    /// Nothing.
    Nowhere,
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
    /// The same per file, for a merge.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<Written>,
}

/// Runs `envsift open`.
pub fn run(ctx: &Context, args: &OpenArgs) -> CommandResult {
    refuse_agents("show decrypted values")?;
    let (input, file) = args.input_and_file();
    let place = place(ctx, args, file)?;
    let payload = load_payload(ctx, input)?;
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
        files: Vec::new(),
    };
    match place {
        Place::Merge(files) => {
            let values = whole_values(ctx, utf8(&content)?)?;
            let parts = parts(&files, values)?;
            report.files = merge_into(ctx, &files, parts, signature, args.yes)?;
            if let Some(first) = report.files.first() {
                report.written = Some(first.file.clone());
                let plans = report.files.iter().map(|written| &written.plan);
                report.merge = Some(apply::total(plans));
            }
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
fn place(ctx: &Context, args: &OpenArgs, file: Option<&Path>) -> Result<Option<Place>, CliError> {
    Ok(if let Some(file) = file {
        Some(Place::Merge(AppFiles::named(ctx, file)))
    } else if args.merge.is_some() || args.app.is_some() {
        Some(Place::Merge(AppFiles::of(ctx, args.app.as_deref())?))
    } else if let Some(path) = &args.write {
        Some(Place::Write(resolve(ctx, path)))
    } else {
        args.print.then_some(Place::Print)
    })
}

/// Asks what to do with variables, when there is a person who would otherwise see them on the
/// screen. Everything else is printed.
fn ask_place(ctx: &Context, content: &[u8]) -> Result<Place, CliError> {
    let text = std::str::from_utf8(content).unwrap_or_default();
    let values = parse(text).into_pairs();
    let has_reader = prompt::interactive() && std::io::stdout().is_terminal();
    if values.is_empty() || !has_reader || ctx.output.is_json() || ctx.output.is_quiet() {
        return Ok(Place::Print);
    }
    let files = AppFiles::of(ctx, None)?;
    let count = plural(values.len(), "variable");
    let parts = parts(&files, values)?;
    let merge = match apply::file_names(&parts) {
        names if names.is_empty() => {
            "Compare them with your env files, which have them all".to_owned()
        }
        names => format!("Merge them into {names} ({})", apply::summary(&parts)),
    };
    let question = format!("What do you want to do with {count}?");
    let options = vec![merge, SHOW.to_owned(), STOP.to_owned()];
    Ok(match prompt::select(&question, options)?.as_str() {
        SHOW => Place::Print,
        STOP => Place::Nowhere,
        _ => Place::Merge(files),
    })
}

fn utf8(bytes: &[u8]) -> Result<&str, CliError> {
    std::str::from_utf8(bytes)
        .map_err(|_| failed("not_text", "the payload is not text; use --write <file>"))
}

/// Only the variables that the flags name, without the comments around them.
fn selected(content: &[u8], select: &Selection) -> Result<Zeroizing<Vec<u8>>, CliError> {
    let text = utf8(content)?;
    let document = parse(text);
    let names: Vec<String> = document.keys().into_iter().map(str::to_owned).collect();
    if names.is_empty() {
        return Err(not_env().next_step("leave out `--only` and `--except`"));
    }
    let picked = assignments(text, &select.pick(&names)?);
    Ok(Zeroizing::new(picked.as_bytes().to_vec()))
}

fn not_env() -> CliError {
    CliError::failed("not_env", "the payload has no KEY=value lines")
}

fn load_payload(ctx: &Context, input: Option<&Path>) -> Result<Payload, CliError> {
    let is_stdin = input.map_or_else(|| !interactive(), |input| input == Path::new("-"));
    if is_stdin {
        let mut bytes = Vec::new();
        let read = std::io::stdin().read_to_end(&mut bytes);
        read.map_err(|error| CliError::io("reading stdin", error))?;
        if bytes.trim_ascii().is_empty() {
            return Err(CliError::Usage("say what to open".into())
                .next_step("pass the link or the file, or send it to stdin")
                .usage("envsift open <LINK|FILE>"));
        }
        return Ok(Payload::decode(&bytes)?);
    }
    // The shell keeps what people type after a command, and some shells cut a long one.
    let asked;
    let input = if let Some(input) = input {
        input
    } else {
        prompt::ready("What do you want to open?")?;
        asked = pasted("Paste the link, or type the name of a file:")?;
        Path::new(asked.trim())
    };
    if let Some(link) = input
        .to_str()
        .filter(|text| Payload::is_encoded(text.trim()))
    {
        // Some chats break a long link into lines.
        let link: String = link.split_whitespace().collect();
        return Ok(Payload::decode_text(&link)?);
    }
    let path = resolve(ctx, input);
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
    let signature = header.signature()?;
    let mut rows = Pairs::new();
    // Without a signature the name is only what the link says about itself.
    let mark = if signature.is_none() {
        ", not signed"
    } else {
        ""
    };
    rows.row(
        "From",
        from.map_or_else(|| "unknown".into(), strong) + dim(mark),
    );
    rows.row("For", header.to.join(", "));
    rows.row("Made", moment(&header.created_at));
    if let Some(vars) = header.vars {
        rows.row("Holds", plural(vars, "variable"));
    }
    let mut page = Page::new();
    page.add(rows);
    ctx.output.aside(&page);

    let Some(armored) = signature else {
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
