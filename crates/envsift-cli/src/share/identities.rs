//! Finding the private keys that decrypt: `-i`, `ENVSIFT_IDENTITY`, or the defaults (the envsift
//! identity from `envsift key`, `~/.ssh/id_ed25519` and `~/.ssh/id_rsa`).

use std::path::{Path, PathBuf};

use directories::BaseDirs;
use envsift_crypto::identity::Identities;

use super::files::resolve;
use super::prompt::passphrase_prompt;
use crate::commands::Context;
use crate::config::process_env;
use crate::error::CliError;

/// Environment variable with the path of the identity to use.
pub const IDENTITY_ENV: &str = "ENVSIFT_IDENTITY";

/// File name of the envsift identity inside the config directory.
pub const IDENTITY_FILE: &str = "identity.txt";

/// Path of the envsift identity.
pub fn identity_path(config: &Path) -> PathBuf {
    config.join(IDENTITY_FILE)
}

/// `~/.ssh/id_ed25519` and `~/.ssh/id_rsa`.
pub fn default_ssh_keys() -> Vec<PathBuf> {
    let Some(base) = BaseDirs::new() else {
        return Vec::new();
    };
    let ssh = base.home_dir().join(".ssh");
    vec![ssh.join("id_ed25519"), ssh.join("id_rsa")]
}

/// The default SSH key for signing: `~/.ssh/id_ed25519`.
pub fn default_signing_key() -> Option<PathBuf> {
    default_ssh_keys().into_iter().next()
}

/// The identity file named by `-i` or `ENVSIFT_IDENTITY`, resolved against the project root.
pub fn explicit_identity(ctx: &Context, flag: Option<&Path>) -> Option<PathBuf> {
    flag.map(Path::to_path_buf)
        .or_else(|| {
            process_env(IDENTITY_ENV)
                .filter(|path| !path.trim().is_empty())
                .map(PathBuf::from)
        })
        .map(|path| resolve(ctx, &path))
}

/// The envsift keys that `envsift key --force` replaced. What was sent to them needs them.
fn old_keys(config: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(config).into_iter().flatten().flatten();
    let mut old: Vec<PathBuf> = files
        .filter(|file| {
            let name = file.file_name();
            let name = name.to_string_lossy();
            name.starts_with("identity.old-") && name.ends_with(".txt")
        })
        .map(|file| file.path())
        .collect();
    old.sort();
    old
}

/// Loads the identities to decrypt with.
///
/// An explicit identity (`-i` or `ENVSIFT_IDENTITY`) is the only one used and must load. Without
/// one, every default that exists is tried; unreadable defaults are skipped with a detail line.
pub fn load(ctx: &Context, flag: Option<&Path>) -> Result<Identities, CliError> {
    load_with(ctx, flag, &[])
}

/// Like [`load`], with the replaced envsift keys: everything on this machine that opens what
/// people send.
pub fn load_all(ctx: &Context, flag: Option<&Path>) -> Result<Identities, CliError> {
    load_with(ctx, flag, &old_keys(&ctx.paths.config))
}

fn load_with(ctx: &Context, flag: Option<&Path>, more: &[PathBuf]) -> Result<Identities, CliError> {
    let prompt = passphrase_prompt();
    let mut identities = Identities::new();
    if let Some(path) = explicit_identity(ctx, flag) {
        identities.add_file(&path, &prompt)?;
        return Ok(identities);
    }
    let mut candidates = vec![identity_path(&ctx.paths.config)];
    candidates.extend(default_ssh_keys());
    candidates.extend_from_slice(more);
    let mut skipped = Vec::new();
    for path in candidates.iter().filter(|path| path.is_file()) {
        if let Err(error) = identities.add_file(path, &prompt) {
            skipped.push(error.to_string());
            ctx.output
                .detail(&format!("skipped {}: {error}", path.display()));
        }
    }
    if identities.is_empty() {
        let why = if skipped.is_empty() {
            "there is no envsift key and no SSH key in ~/.ssh on this machine".to_owned()
        } else {
            skipped.join("; ")
        };
        return Err(CliError::failed("no_identity", "no key to decrypt with")
            .why(why)
            .next_step(
                "pass the private key with `-i`, or run `envsift key publish` and ask for it to be \
                 sent again",
            ));
    }
    Ok(identities)
}
