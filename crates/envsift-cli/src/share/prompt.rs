//! Confirmations and hidden input.
//!
//! Without a terminal (CI, pipes) confirmations fail with a usage error that points at `--yes`,
//! and passphrases come from `ENVSIFT_SSH_PASSPHRASE`.

use std::io::{self, IsTerminal, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use envsift_crypto::identity::PassphrasePrompt;
use inquire::list_option::ListOption;
use inquire::validator::Validation;
use inquire::{CustomUserError, MultiSelect};
use ratatui_crossterm::crossterm::cursor::MoveToColumn;
use ratatui_crossterm::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use ratatui_crossterm::crossterm::execute;
use ratatui_crossterm::crossterm::style::Print;
use ratatui_crossterm::crossterm::terminal::{self, Clear, ClearType};
use zeroize::Zeroizing;

use crate::config::process_env;
use crate::error::CliError;
use crate::ui::{Text, Theme, accent, dim, prompt, stderr_width, strong};

/// Environment variable with the passphrase of an SSH key, for non-interactive use.
pub const PASSPHRASE_ENV: &str = "ENVSIFT_SSH_PASSPHRASE";

/// Options shown at once.
const ROWS: usize = 12;

/// The next key of a paste comes sooner than this, one from a person later.
const PASTE_PAUSE: Duration = Duration::from_millis(50);

/// An answer with more characters than this is a link, of which only the length says something.
const LONG: usize = 250;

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
        .with_help_message("space: pick · enter: go on · type to search")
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

/// Asks for something that can be very long, and shows the end of what is typed or only how long it
/// is. A terminal cuts a line that it reads itself at 4096 characters or fewer, and the other
/// prompts look at the whole text again for every character.
pub fn pasted(question: &str) -> Result<Zeroizing<String>, CliError> {
    let failed = |error| CliError::io("reading the answer", error);
    let theme = Theme::stderr();
    let asked = accent("?") + " " + strong(question);
    writeln!(io::stderr(), "{}", theme.paint(&asked)).map_err(failed)?;
    let raw = RawMode::start().map_err(failed)?;
    let text = read_line(|text| show_line(theme, text));
    drop(raw);
    writeln!(io::stderr()).map_err(failed)?;
    text.map_err(failed)?
        .ok_or_else(|| CliError::failed("cancelled", "cancelled"))
}

/// Reads keys up to Enter, and calls `show` when there is something new to see. `None` when the
/// person stopped.
fn read_line(show: impl Fn(&str) -> io::Result<()>) -> io::Result<Option<Zeroizing<String>>> {
    let mut text = Zeroizing::new(String::new());
    show(&text)?;
    loop {
        match event::read()? {
            Event::Paste(pasted) => text.push_str(&Zeroizing::new(pasted)),
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let has = |modifier| key.modifiers.contains(modifier);
                // AltGr is Ctrl and Alt on Windows.
                let is_control = has(KeyModifiers::CONTROL) && !has(KeyModifiers::ALT);
                match key.code {
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('c' | 'd') if is_control => return Ok(None),
                    KeyCode::Char(c) if !is_control => text.push(c),
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    // A line break inside of a paste, from a terminal that does not mark pastes.
                    KeyCode::Enter if event::poll(PASTE_PAUSE)? => {}
                    KeyCode::Enter if !text.trim().is_empty() => return Ok(Some(text)),
                    _ => {}
                }
            }
            Event::Resize(..) => {}
            _ => continue,
        }
        // The keys of a paste come one by one from such a terminal.
        if !event::poll(Duration::ZERO)? {
            show(&text)?;
        }
    }
}

/// Draws the line with the answer again.
fn show_line(theme: Theme, text: &str) -> io::Result<()> {
    let length = text.chars().count();
    let shown = if length > LONG {
        dim(format!("{length} characters"))
    } else {
        let text = Text::from(text.replace(['\n', '\r', '\t'], " "));
        // Room for the sign in front and the cursor behind it.
        text.shorten_path(stderr_width().saturating_sub(3))
    };
    let line = theme.paint(&(accent("›") + " " + shown));
    execute!(
        io::stderr(),
        MoveToColumn(0),
        Clear(ClearType::CurrentLine),
        Print(line)
    )
}

/// The terminal hands over every key and shows none, until this is dropped.
struct RawMode;

impl RawMode {
    fn start() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        // An old Windows console cannot mark pastes.
        let _marked = execute!(io::stderr(), EnableBracketedPaste);
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _marked = execute!(io::stderr(), DisableBracketedPaste);
        let _restored = terminal::disable_raw_mode();
    }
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
