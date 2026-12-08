//! Confirmations and hidden input.
//!
//! Prompts read from the terminal. Without a terminal (CI, pipes) confirmations fail with a
//! usage error that points at `--yes`, and passphrases come from `ENVSIFT_SSH_PASSPHRASE`.

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::sync::Arc;

use envsift_crypto::identity::PassphrasePrompt;
use zeroize::Zeroizing;

use crate::config::process_env;
use crate::error::CliError;

/// Environment variable with the passphrase of an SSH key, for non-interactive use.
pub const PASSPHRASE_ENV: &str = "ENVSIFT_SSH_PASSPHRASE";

/// Whether stdin is a terminal.
pub fn interactive() -> bool {
    io::stdin().is_terminal()
}

/// Asks a yes/no question on stderr. `yes` answers it in advance (`--yes`).
pub fn confirm(question: &str, yes: bool) -> Result<bool, CliError> {
    if yes {
        return Ok(true);
    }
    if !interactive() {
        return Err(CliError::Usage(format!(
            "{question} (no terminal to ask; pass --yes to confirm)"
        )));
    }
    let mut stderr = io::stderr();
    write!(stderr, "{question} [y/N] ")
        .and_then(|()| stderr.flush())
        .map_err(|error| CliError::io("writing the prompt", error))?;
    let mut answer = String::new();
    io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|error| CliError::io("reading the answer", error))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Reads a value: a hidden prompt on a terminal, otherwise all of stdin without the final
/// line break.
pub fn secret_value(prompt: &str) -> Result<Zeroizing<String>, CliError> {
    if interactive() {
        return rpassword::prompt_password(prompt)
            .map(Zeroizing::new)
            .map_err(|error| CliError::io("reading the value", error));
    }
    let mut value = Zeroizing::new(String::new());
    io::stdin()
        .read_to_string(&mut value)
        .map_err(|error| CliError::io("reading the value from stdin", error))?;
    let trimmed = value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
        .map(str::len);
    if let Some(length) = trimmed {
        value.truncate(length);
    }
    Ok(value)
}

/// Passphrases for SSH keys: `ENVSIFT_SSH_PASSPHRASE`, else a hidden prompt on the terminal.
pub fn passphrase_prompt() -> PassphrasePrompt {
    Arc::new(|prompt: &str| -> Option<Zeroizing<String>> {
        if let Some(passphrase) = process_env(PASSPHRASE_ENV) {
            return Some(Zeroizing::new(passphrase));
        }
        if !interactive() {
            return None;
        }
        rpassword::prompt_password(prompt).ok().map(Zeroizing::new)
    })
}
