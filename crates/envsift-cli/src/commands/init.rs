//! `envsift init`: create an envsift age identity.
//!
//! For people whose SSH key cannot decrypt age files (hardware keys, ECDSA keys) or who want a
//! separate key for secrets. The public key is published as a public gist file named
//! `envsift.pub`, where `envsift send --to <user>` finds it.

use clap::Args;
use envsift_crypto::github::GIST_FILE;
use envsift_crypto::identity::{generate, identity_file_text, public_key_of_file_text};
use serde::Serialize;

use super::{CommandResult, Context};
use crate::error::ExitStatus;
use crate::share::files::{read_optional, write_private};
use crate::share::identities::identity_path;
use crate::share::{failed, hint, note};

/// Arguments for `envsift init`.
#[derive(Debug, Clone, Args)]
pub struct InitArgs {
    /// Replace an existing identity.
    #[arg(long)]
    pub force: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitReport {
    path: String,
    public_key: String,
    created: bool,
}

/// Runs `envsift init`.
pub fn run(ctx: &Context, args: &InitArgs) -> CommandResult {
    let path = identity_path(&ctx.paths.config);
    let existing = read_optional(&path)?;
    let (public_key, created) = match existing {
        Some(text) if !args.force => {
            let public = public_key_of_file_text(&text).ok_or_else(|| {
                failed(
                    "identity",
                    format!(
                        "{} exists but holds no age identity; use --force to replace it",
                        path.display()
                    ),
                )
            })?;
            (public, false)
        }
        previous => {
            if previous.is_some() {
                ctx.output.warn(
                    "Replacing your envsift identity. Payloads encrypted to the old key can no \
                     longer be opened.",
                );
            }
            let identity = generate();
            write_private(&path, identity_file_text(&identity).as_bytes())?;
            (identity.public.clone(), true)
        }
    };

    if ctx.output.is_json() {
        ctx.output.json(&InitReport {
            path: path.display().to_string(),
            public_key,
            created,
        })?;
        return Ok(ExitStatus::Success);
    }
    if created {
        ctx.output.success(&format!(
            "Created your envsift identity in {}",
            path.display()
        ));
    } else {
        note(
            ctx.output,
            &format!("You already have an envsift identity in {}", path.display()),
        );
    }
    ctx.output.line(&format!("Public key: {public_key}"));
    note(ctx.output, "");
    note(
        ctx.output,
        &format!("Publish it as a public gist file named {GIST_FILE} so people can send to you:"),
    );
    note(
        ctx.output,
        &format!("  echo {public_key} | gh gist create --public --filename {GIST_FILE} -"),
    );
    hint(
        ctx.output,
        "Keep the identity file private. Anyone with it can open what is sent to you.",
    );
    Ok(ExitStatus::Success)
}
