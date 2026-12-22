//! Confirmations and hidden input.
//!
//! Without a terminal (CI, pipes) confirmations fail with a usage error that points at `--yes`,
//! and passphrases come from `ENVSIFT_SSH_PASSPHRASE`.

use std::io::{self, IsTerminal, Read};
use std::sync::Arc;

use envsift_crypto::identity::PassphrasePrompt;
use inquire::list_option::ListOption;
use inquire::validator::Validation;
use inquire::{CustomUserError, MultiSelect};
use zeroize::Zeroizing;

use crate::config::process_env;
use crate::error::CliError;
use crate::ui::prompt;

/// Environment variable with the passphrase of an SSH key, for non-interactive use.
pub const PASSPHRASE_ENV: &str = "ENVSIFT_SSH_PASSPHRASE";

/// Options shown at once.
const ROWS: usize = 12;

/// Whether stdin is a terminal.
pub fn interactive() -> bool {
    io::stdin().is_terminal()
}

/// Asks a yes or no question; Enter means no. `yes` answers it in advance (`--yes`).
pub fn confirm(question: &str, yes: bool) -> Result<bool, CliError> {
    if yes {
        return Ok(true);
    }
    if !prompt::interactive() {
        return Err(CliError::Usage(question.to_owned())
            .why("there is no terminal to ask in")
            .next_step("pass `--yes` to confirm"));
    }
    prompt::confirm(question, false)
}

/// Asks to pick one or more options, and returns their positions.
pub fn choose(question: &str, options: Vec<String>) -> Result<Vec<usize>, CliError> {
    let answer = MultiSelect::new(question, options)
        .with_page_size(ROWS)
        .with_help_message("space: pick · →: all · enter: go on · type to search")
        .with_validator(is_picked)
        .with_formatter(&|picked| format!("{} picked", picked.len()))
        .raw_prompt();
    Ok(prompt::answer(answer)?
        .into_iter()
        .map(|option| option.index)
        .collect())
}

/// Refuses Enter without a pick, which people press to take the highlighted one.
fn is_picked(picked: &[ListOption<&String>]) -> Result<Validation, CustomUserError> {
    Ok(if picked.is_empty() {
        Validation::Invalid("press space to pick one".into())
    } else {
        Validation::Valid
    })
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
