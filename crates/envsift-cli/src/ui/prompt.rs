//! Questions to the person at the terminal, in the EnvSift look.
//!
//! Questions appear on stderr, so stdout stays clean. Without a terminal every question fails
//! with a usage error. Say what to pass instead with
//! [`CliError::next_step`](crate::error::CliError::next_step).
//!
//! Typed answers go through [`Line`], which edits like the app does. The other questions are
//! `inquire` prompts: they get the same look, and [`answer`] turns their result into ours.

use std::io::{self, BufWriter, IsTerminal, Write};

use anstyle::{AnsiColor, Color as Shade};
use inquire::ui::{Attributes, Color, ErrorMessageRenderConfig, RenderConfig, StyleSheet, Styled};
use inquire::{Confirm, InquireError, Select};
use ratatui_crossterm::crossterm::cursor::{MoveToColumn, MoveUp};
use ratatui_crossterm::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use ratatui_crossterm::crossterm::style::Print;
use ratatui_crossterm::crossterm::terminal::{self, Clear, ClearType};
use ratatui_crossterm::crossterm::{execute, queue};
use zeroize::Zeroizing;

use super::input::Input;
use super::{Text, Theme, Tone, accent, bad, dim, strong};
use crate::error::CliError;

/// Columns that an answer needs behind the question. With fewer it gets a row of its own.
const ANSWER: usize = 20;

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
pub fn select<T: std::fmt::Display>(question: &str, options: Vec<T>) -> Result<T, CliError> {
    ready(question)?;
    // The words of `inquire`, whose arrows do not arrive in every terminal.
    let help = shown("↑↓ to move, enter to select, type to filter");
    answer(
        Select::new(question, options)
            .with_help_message(&help)
            .prompt(),
    )
}

/// Asks for a secret. Nothing is shown while typing.
pub fn hidden(question: &str) -> Result<Zeroizing<String>, CliError> {
    ready(question)?;
    Line::silent(question).answer()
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

/// What came back from a [`Line`].
pub enum Reply {
    /// The text when Enter was pressed. It can be empty.
    Given(Zeroizing<String>),
    /// Esc.
    Skipped,
    /// Ctrl-C or Ctrl-D.
    Stopped,
}

/// How an answer looks while somebody types it.
#[derive(Clone, Copy, PartialEq)]
enum Display {
    Plain,
    /// A dot for every character.
    Dots,
    Nothing,
}

type Check<'a> = Box<dyn Fn(&str) -> Result<(), String> + 'a>;

/// A question with one line of typed text as the answer.
pub struct Line<'a> {
    question: &'a str,
    display: Display,
    help: Option<&'a str>,
    check: Option<Check<'a>>,
}

impl<'a> Line<'a> {
    /// Shows the answer.
    pub fn plain(question: &'a str) -> Self {
        Self::new(question, Display::Plain)
    }

    /// Shows a dot for every character.
    pub fn dots(question: &'a str) -> Self {
        Self::new(question, Display::Dots)
    }

    /// Shows nothing, not even how long the answer is.
    pub fn silent(question: &'a str) -> Self {
        Self::new(question, Display::Nothing)
    }

    fn new(question: &'a str, display: Display) -> Self {
        Self {
            question: question.trim_end_matches([' ', ':']),
            display,
            help: None,
            check: None,
        }
    }

    /// Shows `help` below the question.
    #[must_use]
    pub fn with_help(mut self, help: &'a str) -> Self {
        self.help = Some(help);
        self
    }

    /// Enter gives the answer to `check` first. Its error is shown and the question stays.
    #[must_use]
    pub fn with_check(mut self, check: impl Fn(&str) -> Result<(), String> + 'a) -> Self {
        self.check = Some(Box::new(check));
        self
    }

    /// Asks. Fails when the terminal would show what is typed.
    pub fn ask(self) -> Result<Reply, CliError> {
        self.run()
            .map_err(|error| CliError::io("reading the answer", error))
    }

    /// Asks. Esc and Ctrl-C become the error kind `cancelled`.
    pub fn answer(self) -> Result<Zeroizing<String>, CliError> {
        match self.ask()? {
            Reply::Given(text) => Ok(text),
            Reply::Skipped | Reply::Stopped => Err(CliError::failed("cancelled", "cancelled")),
        }
    }

    fn run(self) -> io::Result<Reply> {
        let _raw = RawMode::start()?;
        let mut asking = Asking::new(self);
        let mut above = 0;
        loop {
            let width = terminal::size().map_or(0, |(width, _)| usize::from(width));
            let width = if width == 0 { 80 } else { width };
            let (rows, cursor) = asking.rows(width);
            above = draw(&rows, Some(cursor), above, width)?;
            if let Some(reply) = asking.on(event::read()?) {
                draw(&[asking.done(&reply, width)], None, above, width)?;
                write!(io::stderr(), "\r\n")?;
                return Ok(reply);
            }
        }
    }
}

/// The terminal hands over every key and shows none, until this is dropped.
pub(crate) struct RawMode;

impl RawMode {
    pub(crate) fn start() -> io::Result<Self> {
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

/// A question that waits for its answer.
struct Asking<'a> {
    line: Line<'a>,
    input: Input,
    error: Option<String>,
}

impl<'a> Asking<'a> {
    fn new(line: Line<'a>) -> Self {
        Self {
            line,
            input: Input::default(),
            error: None,
        }
    }

    /// Handles a key or a paste. Returns the reply when that ends the question.
    fn on(&mut self, event: Event) -> Option<Reply> {
        let key = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Paste(text) => {
                self.input.insert(&Zeroizing::new(text));
                self.error = None;
                return None;
            }
            _ => return None,
        };
        // Windows reports Ctrl and Alt for AltGr, which types characters.
        let control = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('c' | 'd') if control == KeyModifiers::CONTROL => Some(Reply::Stopped),
            KeyCode::Esc => Some(Reply::Skipped),
            KeyCode::Enter => {
                let text = self.input.text();
                self.error = self.line.check.as_ref().and_then(|check| check(text).err());
                let given = || Reply::Given(Zeroizing::new(text.to_owned()));
                self.error.is_none().then(given)
            }
            _ => {
                if self.input.key(key) {
                    self.error = None;
                }
                None
            }
        }
    }

    /// What is on the screen, and the row and column of the cursor in it.
    fn rows(&self, width: usize) -> (Vec<Text>, (usize, usize)) {
        let mut question = accent("?") + " " + strong(self.line.question) + "  ";
        let mut rows = Vec::new();
        let mut room = width.saturating_sub(question.width());
        if room < ANSWER {
            rows = question.wrap(width);
            question = Text::new();
            room = width;
        }
        let (answer, column) = match self.line.display {
            Display::Nothing => (Text::new(), 0),
            display => self.input.shown(room, display == Display::Dots),
        };
        let cursor = (rows.len(), question.width() + column);
        rows.push(question + answer);
        match (&self.error, self.line.help) {
            (Some(error), _) => {
                rows.extend((bad("✗") + " " + bad(error.as_str())).wrap(width));
            }
            (None, Some(help)) => rows.extend(dim(help).wrap(width)),
            (None, None) => {}
        }
        (rows, cursor)
    }

    /// What stays on the screen.
    fn done(&self, reply: &Reply, width: usize) -> Text {
        let (sign, answer) = match reply {
            Reply::Stopped => ("?", dim("cancelled")),
            Reply::Skipped => ("?", dim("skipped")),
            Reply::Given(text) if self.line.display == Display::Plain => {
                ("✓", dim(text.replace('\n', "⏎")))
            }
            Reply::Given(_) => ("✓", Text::new()),
        };
        let question = accent(sign) + " " + strong(self.line.question) + "  ";
        let room = width.saturating_sub(question.width()).max(ANSWER);
        question + answer.shorten(room)
    }
}

/// Draws `rows` over the last drawing. `above` is the number of screen rows above the cursor, and
/// the result is the same number for the new drawing. Without a `cursor` it stays at the end.
fn draw(
    rows: &[Text],
    cursor: Option<(usize, usize)>,
    above: usize,
    width: usize,
) -> io::Result<usize> {
    let theme = Theme::stderr();
    let up = |rows: usize| MoveUp(u16::try_from(rows).unwrap_or(u16::MAX));
    // The terminal breaks a row that is too long, for example one with a path.
    let height = |rows: &[Text]| -> usize {
        let heights = rows.iter().map(|row| row.width().max(1).div_ceil(width));
        heights.sum()
    };
    // In one piece, so that nothing flickers.
    let mut screen = BufWriter::new(io::stderr());
    // Moving up by 0 rows moves up by 1.
    if above > 0 {
        queue!(screen, up(above))?;
    }
    queue!(screen, MoveToColumn(0), Clear(ClearType::FromCursorDown))?;
    for (index, row) in rows.iter().enumerate() {
        let line_break = if index > 0 { "\r\n" } else { "" };
        queue!(screen, Print(line_break), Print(theme.paint(row)))?;
    }
    let mut above = 0;
    if let Some((row, column)) = cursor {
        above = height(&rows[..row]) + column / width;
        let below = height(rows).saturating_sub(above + 1);
        if below > 0 {
            queue!(screen, up(below))?;
        }
        let column = u16::try_from(column % width).unwrap_or(u16::MAX);
        queue!(screen, MoveToColumn(column))?;
    }
    screen.flush()?;
    Ok(above)
}

fn look(theme: Theme) -> RenderConfig<'static> {
    let accent_style = sheet(theme, Tone::Accent);
    let dim_style = sheet(theme, Tone::Dim);
    let bad_style = sheet(theme, Tone::Bad);
    RenderConfig {
        prompt_prefix: Styled::new("?").with_style_sheet(accent_style),
        answered_prompt_prefix: Styled::new(theme.sign("✓")).with_style_sheet(accent_style),
        prompt: sheet(theme, Tone::Strong),
        default_value: dim_style,
        placeholder: dim_style,
        help_message: dim_style,
        answer: accent_style,
        canceled_prompt_indicator: Styled::new("cancelled").with_style_sheet(dim_style),
        error_message: ErrorMessageRenderConfig::empty()
            .with_prefix(Styled::new(theme.sign("✗")).with_style_sheet(bad_style))
            .with_message(bad_style),
        highlighted_option_prefix: Styled::new(theme.sign("›")).with_style_sheet(accent_style),
        scroll_up_prefix: Styled::new(theme.sign("↑")).with_style_sheet(dim_style),
        scroll_down_prefix: Styled::new(theme.sign("↓")).with_style_sheet(dim_style),
        selected_checkbox: Styled::new(theme.sign("◉")).with_style_sheet(accent_style),
        unselected_checkbox: Styled::new(theme.sign("○")).with_style_sheet(dim_style),
        selected_option: Some(accent_style),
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
    use std::cell::RefCell;

    use ratatui_crossterm::crossterm::event::KeyEvent;

    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, modifiers))
    }

    fn key(code: KeyCode) -> Event {
        press(code, KeyModifiers::NONE)
    }

    fn control(letter: char) -> Event {
        press(KeyCode::Char(letter), KeyModifiers::CONTROL)
    }

    fn paste(text: &str) -> Event {
        Event::Paste(text.to_owned())
    }

    /// The rows as plain text, and the cursor.
    fn screen(asking: &Asking<'_>, width: usize) -> (Vec<String>, (usize, usize)) {
        let (rows, cursor) = asking.rows(width);
        let paint = |row: &Text| Theme::plain().paint(row);
        (rows.iter().map(paint).collect(), cursor)
    }

    #[test]
    fn keys_edit_and_end_the_answer() {
        let mut asking = Asking::new(Line::plain("Region"));
        assert!(asking.on(paste("wrong")).is_none());
        assert!(asking.on(control('u')).is_none());
        assert!(asking.on(paste("one two\n")).is_none());
        assert!(asking.on(control('w')).is_none());
        assert!(asking.on(key(KeyCode::Char('3'))).is_none());
        let given = asking.on(key(KeyCode::Enter));
        assert!(matches!(given, Some(Reply::Given(text)) if *text == "one 3"));
        assert!(matches!(asking.on(control('c')), Some(Reply::Stopped)));
        assert!(matches!(asking.on(control('d')), Some(Reply::Stopped)));
        let skipped = asking.on(key(KeyCode::Esc));
        assert!(matches!(skipped, Some(Reply::Skipped)));
    }

    #[test]
    fn a_refused_answer_can_be_given_again() {
        let last = RefCell::new(String::new());
        let check = |text: &str| {
            let again = last.replace(text.to_owned()) == text;
            if again { Ok(()) } else { Err("odd".to_owned()) }
        };
        let mut asking = Asking::new(Line::dots("Key").with_help("esc: skip").with_check(check));
        asking.on(paste("abc"));
        assert_eq!(screen(&asking, 80).0, ["? Key  •••", "esc: skip"]);
        assert!(asking.on(key(KeyCode::Enter)).is_none());
        assert_eq!(screen(&asking, 80).0, ["? Key  •••", "✗ odd"]);
        let given = asking.on(key(KeyCode::Enter));
        assert!(matches!(given, Some(Reply::Given(text)) if *text == "abc"));
    }

    #[test]
    fn fits_into_a_narrow_terminal() {
        let line = Line::plain("Passphrase for the backup: ").with_help("one two three four five");
        let mut asking = Asking::new(line);
        asking.on(paste("abc"));
        let wide = "? Passphrase for the backup  abc";
        let help = "one two three four five";
        assert_eq!(
            screen(&asking, 80),
            (vec![wide.into(), help.into()], (0, 32))
        );
        let rows = [
            "? Passphrase for the",
            "backup",
            "abc",
            "one two three four",
            "five",
        ];
        let rows = rows.map(str::to_owned).to_vec();
        assert_eq!(screen(&asking, 20), (rows, (2, 3)));
    }

    #[test]
    fn hides_secrets() {
        for (line, shown) in [(Line::dots("Key"), "•••"), (Line::silent("Key"), "")] {
            let mut asking = Asking::new(line);
            asking.on(paste("abc"));
            assert_eq!(screen(&asking, 80).0, [format!("? Key  {shown}")]);
            let given = Reply::Given(Zeroizing::new("abc".to_owned()));
            let done = Theme::plain().paint(&asking.done(&given, 80));
            assert_eq!(done, "✓ Key  ");
        }
    }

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
