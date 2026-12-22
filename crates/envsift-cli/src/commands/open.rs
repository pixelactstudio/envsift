//! `envsift open`: decrypt a link or file sent with `envsift send`.
//!
//! Accepts a link, a `.envsift` file or a raw `.age` file. Signed payloads are checked against
//! the sender's GitHub keys before anything is decrypted.

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_crypto::dotenv;
use envsift_crypto::github::{GitHub, KeySource};
use envsift_crypto::keys::parse_keys;
use envsift_crypto::seal;
use envsift_crypto::send::{Header, Payload, PayloadKind};
use envsift_crypto::sign;
use serde::Serialize;
use zeroize::Zeroizing;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::{read_optional, resolve, write_private};
use crate::share::merge::{self, MergePlan};
use crate::share::prompt::confirm;
use crate::share::{failed, identities, note};

/// Arguments for `envsift open`.
#[derive(Debug, Clone, Args)]
pub struct OpenArgs {
    /// Link, `.envsift` file or `.age` file.
    #[arg(value_name = "LINK|FILE")]
    pub input: String,

    /// SSH key or envsift identity used to decrypt.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Print the decrypted text to stdout (the default).
    #[arg(long, conflicts_with_all = ["write", "merge"])]
    pub print: bool,

    /// Write the decrypted text to FILE.
    #[arg(long, value_name = "FILE", conflicts_with = "merge")]
    pub write: Option<PathBuf>,

    /// Preview and merge the decrypted values into FILE.
    #[arg(long, value_name = "FILE")]
    pub merge: Option<PathBuf>,

    /// Do not ask before writing or merging.
    #[arg(short, long)]
    pub yes: bool,
}

/// Result of the signature check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Signature {
    Verified,
    Unsigned,
    Unchecked,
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
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    written: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    merge: Option<MergePlan>,
}

/// Runs `envsift open`.
pub fn run(ctx: &Context, args: &OpenArgs) -> CommandResult {
    refuse_agents("show decrypted values")?;
    let payload = load_payload(ctx, &args.input)?;
    let signature = match &payload.header {
        Some(header) => check_header(ctx, header, &payload.age)?,
        None => Signature::Unsigned,
    };
    let identities = identities::load(ctx, args.identity.as_deref())?;
    let plaintext = seal::decrypt(&identities, &payload.age)?;

    let mut report = OpenReport {
        from: payload
            .header
            .as_ref()
            .and_then(|header| header.from.clone()),
        to: payload
            .header
            .as_ref()
            .map(|header| header.to.clone())
            .unwrap_or_default(),
        kind: payload.header.as_ref().map(|header| header.kind),
        signature,
        text: None,
        written: None,
        merge: None,
    };

    if let Some(target) = &args.merge {
        let text = utf8(&plaintext)?;
        let path = resolve(ctx, target);
        report.merge = merge_into(ctx, &path, text, args.yes)?;
        report.written = report.merge.as_ref().map(|_| path.display().to_string());
    } else if let Some(target) = &args.write {
        let path = resolve(ctx, target);
        if write_file(ctx, &path, &plaintext, args.yes)? {
            report.written = Some(path.display().to_string());
        }
    } else if ctx.output.is_json() {
        report.text = Some(utf8(&plaintext)?.to_owned());
    } else {
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(&plaintext)
            .and_then(|()| stdout.flush())
            .map_err(|error| CliError::io("writing to stdout", error))?;
    }
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
    }
    Ok(ExitStatus::Success)
}

fn utf8(bytes: &[u8]) -> Result<&str, CliError> {
    std::str::from_utf8(bytes)
        .map_err(|_| failed("not_text", "the payload is not text; use --write <file>"))
}

fn load_payload(ctx: &Context, input: &str) -> Result<Payload, CliError> {
    let trimmed = input.trim();
    let looks_like_text = trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("v1.");
    if looks_like_text {
        return Ok(Payload::decode_text(trimmed)?);
    }
    let path = resolve(ctx, Path::new(input));
    let bytes = std::fs::read(&path)
        .map_err(|error| CliError::io(format!("reading {}", path.display()), error))?;
    Ok(Payload::decode(&bytes)?)
}

/// Shows who the payload is for and checks the signature against the sender's GitHub keys.
fn check_header(ctx: &Context, header: &Header, age: &[u8]) -> Result<Signature, CliError> {
    let from = header.from.as_deref();
    let from_part = from
        .map(|from| format!(", from {from}"))
        .unwrap_or_default();
    let summary = format!(
        "For {}{from_part}, made {}",
        header.to.join(", "),
        header.created_at
    );
    note(ctx.output, &summary);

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
    if path.exists() && !confirm(&format!("Overwrite {}?", path.display()), yes)? {
        note(ctx.output, "Nothing written.");
        return Ok(false);
    }
    write_private(path, plaintext)?;
    if !ctx.output.is_json() {
        ctx.output.success(&format!("Wrote {}", path.display()));
    }
    Ok(true)
}

/// Shows `+ new ~ changed = same`, asks, and merges. Returns the plan when it wrote.
fn merge_into(
    ctx: &Context,
    path: &Path,
    text: &str,
    yes: bool,
) -> Result<Option<MergePlan>, CliError> {
    let incoming = dotenv::to_pairs(dotenv::parse(text));
    if incoming.is_empty() {
        return Err(failed(
            "not_env",
            "the payload has no KEY=value lines to merge; use --print or --write",
        ));
    }
    let existing = read_optional(path)?.map(Zeroizing::new);
    let current = existing.as_ref().map_or("", |text| text.as_str());
    let plan = merge::plan(current, &incoming);
    if !ctx.output.is_json() {
        for line in plan.preview(false) {
            ctx.output.line(&line);
        }
    }
    if !plan.has_changes() {
        note(ctx.output, &format!("{} is up to date.", path.display()));
        return Ok(None);
    }
    let question = format!("Merge into {} ({})?", path.display(), plan.summary());
    if !confirm(&question, yes)? {
        note(ctx.output, "Nothing written.");
        return Ok(None);
    }
    let merged = merge::apply(current, &incoming);
    write_private(path, merged.as_bytes())?;
    if !ctx.output.is_json() {
        ctx.output.success(&format!(
            "Merged into {} ({})",
            path.display(),
            plan.summary()
        ));
    }
    Ok(Some(plan))
}
