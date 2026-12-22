//! Questions to the person at the terminal, in the EnvSift look.
//!
//! Questions appear on stderr, so stdout stays clean. Without a terminal every question fails
//! with a usage error. Say what to pass instead with
//! [`CliError::next_step`](crate::error::CliError::next_step).
//!
//! For validation or suggestions build an `inquire` prompt directly. It has the same look, and
//! [`answer`] turns its result into ours. `inquire` prints texts as they are, so help lines and
//! options with signs in them go through [`shown`].

use std::fmt::Display;
use std::io::{self, IsTerminal};

use anstyle::{AnsiColor, Color as Shade};
use inquire::ui::{Attributes, Color, ErrorMessageRenderConfig, RenderConfig, StyleSheet, Styled};
use inquire::{Confirm, InquireError, Password, PasswordDisplayMode, Select, Text};
use zeroize::Zeroizing;

use super::{Theme, Tone};
use crate::error::CliError;

/// Whether there is a person to ask: stdin and stderr are terminals.
pub fn interactive() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Asks a yes or no question. Enter picks `default`.
pub fn confirm(question: &str, default: bool) -> Result<bool, CliError> {
    ready(question)?;
    answer(Confirm::new(question).with_default(default).prompt())
}

/// Asks to pick one option. Typing filters the list.
pub fn select<T: Display>(question: &str, options: Vec<T>) -> Result<T, CliError> {
    ready(question)?;
    // The words of `inquire`, whose arrows do not arrive in every terminal.
    let help = shown("↑↓ to move, enter to select, type to filter");
    answer(
        Select::new(question, options)
            .with_help_message(&help)
            .prompt(),
    )
}

/// Asks for a line of text. Enter picks `default`, if there is one.
pub fn text(question: &str, default: Option<&str>) -> Result<String, CliError> {
    ready(question)?;
    let mut prompt = Text::new(question);
    if let Some(default) = default {
        prompt = prompt.with_default(default);
    }
    answer(prompt.prompt())
}

/// Asks for a secret. Nothing is shown while typing.
pub fn hidden(question: &str) -> Result<Zeroizing<String>, CliError> {
    ready(question)?;
    let prompt = Password::new(question)
        .without_confirmation()
        .with_display_mode(PasswordDisplayMode::Hidden);
    answer(prompt.prompt()).map(Zeroizing::new)
}

/// The text of a prompt as this terminal shows it.
pub fn shown(text: &str) -> String {
    Theme::stderr().readable(text)
}

/// Turns the result of an `inquire` prompt into ours. Esc and Ctrl-C become the error kind
/// `cancelled`.
pub fn answer<T>(result: Result<T, InquireError>) -> Result<T, CliError> {
    result.map_err(|error| match error {
        InquireError::OperationCanceled | InquireError::OperationInterrupted => {
            CliError::failed("cancelled", "cancelled")
        }
        InquireError::IO(source) => CliError::io("could not read the answer", source),
        other => CliError::failed("prompt", other.to_string()),
    })
}

/// Fails when there is no person to ask.
pub fn ready(question: &str) -> Result<(), CliError> {
    if interactive() {
        return Ok(());
    }
    Err(CliError::Usage(question.to_owned())
        .why("there is no terminal to ask in")
        .next_step("run it in a terminal, or pass the answer as a flag"))
}

/// Gives every `inquire` prompt of this process the EnvSift look.
pub(crate) fn apply_theme() {
    inquire::set_global_render_config(look(Theme::stderr()));
}

fn look(theme: Theme) -> RenderConfig<'static> {
    let accent = sheet(theme, Tone::Accent);
    let dim = sheet(theme, Tone::Dim);
    let bad = sheet(theme, Tone::Bad);
    RenderConfig {
        prompt_prefix: Styled::new("?").with_style_sheet(accent),
        answered_prompt_prefix: Styled::new(theme.sign("✓")).with_style_sheet(accent),
        prompt: sheet(theme, Tone::Strong),
        default_value: dim,
        placeholder: dim,
        help_message: dim,
        answer: accent,
        canceled_prompt_indicator: Styled::new("cancelled").with_style_sheet(dim),
        error_message: ErrorMessageRenderConfig::empty()
            .with_prefix(Styled::new(theme.sign("✗")).with_style_sheet(bad))
            .with_message(bad),
        highlighted_option_prefix: Styled::new(theme.sign("›")).with_style_sheet(accent),
        scroll_up_prefix: Styled::new(theme.sign("↑")).with_style_sheet(dim),
        scroll_down_prefix: Styled::new(theme.sign("↓")).with_style_sheet(dim),
        selected_checkbox: Styled::new(theme.sign("◉")).with_style_sheet(accent),
        unselected_checkbox: Styled::new(theme.sign("○")).with_style_sheet(dim),
        selected_option: Some(accent),
        ..RenderConfig::empty()
    }
}

fn sheet(theme: Theme, tone: Tone) -> StyleSheet {
    let mut sheet = StyleSheet::empty();
    if !theme.has_color() {
        return sheet;
    }
    sheet.fg = theme.color(tone).map(color);
    match tone {
        Tone::Strong | Tone::Accent => sheet.with_attr(Attributes::BOLD),
        // `inquire` cannot dim, and the "bright black" of the 16 colors is invisible in some
        // color schemes, so gray needs the 256 color palette.
        Tone::Dim if has_gray(theme) => sheet.with_fg(Color::AnsiValue(244)),
        _ => sheet,
    }
}

fn has_gray(theme: Theme) -> bool {
    !matches!(theme.color(Tone::Accent), Some(Shade::Ansi(_)))
}

fn color(shade: Shade) -> Color {
    match shade {
        Shade::Rgb(rgb) => Color::Rgb {
            r: rgb.r(),
            g: rgb.g(),
            b: rgb.b(),
        },
        Shade::Ansi256(indexed) => Color::AnsiValue(indexed.index()),
        Shade::Ansi(AnsiColor::Red) => Color::DarkRed,
        Shade::Ansi(AnsiColor::Yellow) => Color::DarkYellow,
        Shade::Ansi(AnsiColor::Cyan) => Color::DarkCyan,
        Shade::Ansi(_) => Color::DarkGreen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_no_colors_without_a_theme() {
        let plain = look(Theme::plain());
        assert!(plain.prompt.is_empty() && plain.answer.is_empty());
        assert!(plain.prompt_prefix.style.is_empty());
    }

    #[test]
    fn gray_text_is_visible_in_every_color_scheme() {
        let basic = Theme::detect(true, true, &|_| None);
        assert!(sheet(basic, Tone::Dim).is_empty());
        let indexed = Theme::detect(true, true, &|name| {
            (name == "TERM").then(|| "xterm-256color".to_owned())
        });
        assert_eq!(sheet(indexed, Tone::Dim).fg, Some(Color::AnsiValue(244)));
    }

    #[test]
    fn maps_colors() {
        assert_eq!(color(Shade::Ansi(AnsiColor::Cyan)), Color::DarkCyan);
        let rgb = Shade::Rgb(anstyle::RgbColor(1, 2, 3));
        assert_eq!(color(rgb), Color::Rgb { r: 1, g: 2, b: 3 });
    }

    #[test]
    fn cancelling_is_an_error_of_its_own() {
        let error = answer::<()>(Err(InquireError::OperationInterrupted)).unwrap_err();
        assert_eq!(error.kind(), "cancelled");
    }
}
