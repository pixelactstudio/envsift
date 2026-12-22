//! `envsift send`: encrypt an env file to GitHub users' SSH keys.
//!
//! The recipients' keys come from GitHub (`/users/<user>/keys`, plus age keys from an
//! `envsift.pub` gist). The output is a link whose payload lives in the URL fragment, a
//! `.envsift` file, or a raw `.age` file that `age -d` can read.

use std::io::Read;
use std::path::{Path, PathBuf};

use clap::Args;
use envsift_crypto::dotenv;
use envsift_crypto::github::{GitHub, KeySource, lookup_user};
use envsift_crypto::keys::{PublicKey, parse_keys};
use envsift_crypto::send::{Header, Payload, PayloadKind};
use envsift_crypto::sign::SigningKey;
use envsift_crypto::{seal, time};
use serde::Serialize;
use zeroize::Zeroizing;

use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::resolve;
use crate::share::identities::default_signing_key;
use crate::share::prompt::passphrase_prompt;
use crate::share::{github_user, hint, note};

/// Arguments for `envsift send`.
#[derive(Debug, Clone, Args)]
pub struct SendArgs {
    /// File to send, or `-` for stdin (default: `.env`).
    #[arg(value_name = "FILE|-")]
    pub input: Option<String>,

    /// GitHub username of a recipient. Repeat for more recipients.
    #[arg(long = "to", value_name = "USER", required = true)]
    pub recipients: Vec<String>,

    /// Sign the payload with your SSH key.
    #[arg(long)]
    pub sign: bool,

    /// SSH key used for `--sign` (default: ~/.ssh/id_ed25519).
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Write the encrypted payload to FILE (`.age` writes a raw age file).
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,

    /// Print the link even when writing a file.
    #[arg(long)]
    pub print_link: bool,

    /// Your GitHub username, shown to recipients (default: ENVSIFT_GITHUB_USER or
    /// `git config github.user`). Needed for `--sign`.
    #[arg(long, value_name = "USER")]
    pub from: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecipientReport {
    user: String,
    #[serde(rename = "type")]
    key_type: &'static str,
    fingerprint: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SendReport {
    to: Vec<String>,
    recipients: Vec<RecipientReport>,
    kind: PayloadKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    vars: Option<usize>,
    signed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    out: Option<String>,
}

/// Runs `envsift send`.
pub fn run(ctx: &Context, args: &SendArgs) -> CommandResult {
    refuse_agents("send values to other people")?;
    let out = args.out.as_deref().map(|path| resolve(ctx, path));
    if args.sign && out.as_deref().is_some_and(is_age_path) {
        return Err(CliError::Usage(
            ".age files cannot carry a signature; use --out <name>.envsift with --sign".into(),
        ));
    }
    let plaintext = read_input(ctx, args.input.as_deref())?;
    let text = std::str::from_utf8(&plaintext)
        .map_err(|_| CliError::Usage("the input is not UTF-8 text".into()))?;
    let (kind, vars) = classify(text);

    let users = unique(&args.recipients);
    let github = GitHub::from_env(&process_env);
    let (recipients, report) = find_recipients(ctx, &github, &users)?;

    let age = seal::encrypt(&recipients, &plaintext)?;
    let mut header = Header::new(users.clone(), kind, time::now_iso8601());
    header.vars = vars;
    header.from = args.from.clone().or_else(github_user);
    if args.sign {
        let Some(from) = header.from.clone() else {
            return Err(CliError::Usage(
                "--sign needs your GitHub username so recipients can check it: pass --from <USER> \
                 or set ENVSIFT_GITHUB_USER"
                    .into(),
            ));
        };
        let signer = load_signer(ctx, args.identity.as_deref())?;
        warn_if_key_not_on_github(ctx, &github, &from, signer.public_key());
        header.set_signature(&signer.sign(&age)?);
    }
    let payload = Payload {
        header: Some(header),
        age,
    };

    if let Some(path) = &out {
        write_payload(path, &payload)?;
    }
    let link = if out.is_none() || args.print_link {
        Some(payload.to_link()?)
    } else {
        None
    };

    if ctx.output.is_json() {
        ctx.output.json(&SendReport {
            to: users,
            recipients: report,
            kind,
            vars,
            signed: args.sign,
            link,
            out: out.map(|path| path.display().to_string()),
        })?;
        return Ok(ExitStatus::Success);
    }
    if let Some(path) = &out {
        ctx.output.success(&format!(
            "Encrypted to {}: {}",
            users.join(", "),
            path.display()
        ));
    }
    if let Some(link) = &link {
        ctx.output.line(link);
        hint(
            ctx.output,
            "The secret is in the part after #, which browsers never send to a server.",
        );
    }
    Ok(ExitStatus::Success)
}

fn read_input(ctx: &Context, input: Option<&str>) -> Result<Zeroizing<Vec<u8>>, CliError> {
    let mut bytes = Zeroizing::new(Vec::new());
    if input == Some("-") {
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|error| CliError::io("reading stdin", error))?;
        return Ok(bytes);
    }
    let path = resolve(ctx, Path::new(input.unwrap_or(".env")));
    std::fs::read(&path)
        .map(Zeroizing::new)
        .map_err(|error| CliError::io(format!("reading {}", path.display()), error))
}

/// `env` with the number of variables when the text has assignments, `value` otherwise.
fn classify(text: &str) -> (PayloadKind, Option<usize>) {
    let pairs = dotenv::to_pairs(dotenv::parse(text));
    if pairs.is_empty() {
        (PayloadKind::Value, None)
    } else {
        (PayloadKind::Env, Some(pairs.len()))
    }
}

fn unique(users: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for user in users {
        let user = user.trim().trim_start_matches('@');
        if !seen
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(user))
        {
            seen.push(user.to_owned());
        }
    }
    seen
}

fn find_recipients(
    ctx: &Context,
    source: &dyn KeySource,
    users: &[String],
) -> Result<(Vec<PublicKey>, Vec<RecipientReport>), CliError> {
    let mut recipients = Vec::new();
    let mut report = Vec::new();
    note(ctx.output, "Encrypting to:");
    for user in users {
        let found = lookup_user(source, user)?;
        for warning in &found.warnings {
            ctx.output.warn(warning);
        }
        for (key, _) in &found.keys {
            note(
                ctx.output,
                &format!("  {user}  {}  {}", key.key_type(), key.fingerprint()),
            );
            report.push(RecipientReport {
                user: user.clone(),
                key_type: key.key_type().as_str(),
                fingerprint: key.fingerprint().to_owned(),
            });
            recipients.push(key.clone());
        }
    }
    Ok((recipients, report))
}

fn load_signer(ctx: &Context, identity: Option<&Path>) -> Result<SigningKey, CliError> {
    let path = identity
        .map(|path| resolve(ctx, path))
        .or_else(default_signing_key)
        .ok_or_else(|| CliError::Usage("pass -i <ssh key> to sign".into()))?;
    let pem = std::fs::read_to_string(&path)
        .map(Zeroizing::new)
        .map_err(|error| CliError::io(format!("reading {}", path.display()), error))?;
    let label = path.display().to_string();
    Ok(SigningKey::from_openssh(
        &pem,
        &label,
        &passphrase_prompt(),
    )?)
}

/// Recipients check signatures against the sender's GitHub keys, so warn early when the
/// signing key is not one of them. Lookup failures are only shown with `--verbose`.
fn warn_if_key_not_on_github(ctx: &Context, source: &dyn KeySource, from: &str, key: &PublicKey) {
    match source.ssh_keys(from) {
        Ok(lines) => {
            let keys = parse_keys(lines.iter().map(String::as_str)).keys;
            if !keys.contains(key) {
                ctx.output.warn(&format!(
                    "your signing key {} is not on github.com/{from}.keys, so recipients will \
                     see an invalid signature",
                    key.fingerprint()
                ));
            }
        }
        Err(error) => {
            ctx.output
                .detail(&format!("could not check your GitHub keys: {error}"));
        }
    }
}

fn is_age_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("age"))
}

fn write_payload(path: &Path, payload: &Payload) -> Result<(), CliError> {
    let bytes = if is_age_path(path) {
        payload.age.clone()
    } else {
        let mut text = payload.encode()?;
        text.push('\n');
        text.into_bytes()
    };
    std::fs::write(path, bytes)
        .map_err(|error| CliError::io(format!("writing {}", path.display()), error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_env_files_and_single_values() {
        assert_eq!(classify("A=1\nB=2\nA=3\n"), (PayloadKind::Env, Some(2)));
        assert_eq!(classify("just a token"), (PayloadKind::Value, None));
    }

    #[test]
    fn deduplicates_users() {
        let users = ["octocat", "@Octocat", " devtalan "].map(String::from);
        assert_eq!(unique(&users), ["octocat", "devtalan"]);
    }
}
