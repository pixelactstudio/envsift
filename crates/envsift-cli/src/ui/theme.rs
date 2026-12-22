//! Colors for the current terminal.

use std::fmt::Write as _;
use std::io::{self, IsTerminal};

use anstream::{AutoStream, ColorChoice};
use anstyle::{Ansi256Color, AnsiColor, Color, RgbColor, Style};

use super::text::{Span, Text, Tone};
use crate::config::process_env;

/// How many colors the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Depth {
    None,
    Basic,
    Indexed,
    True,
}

/// The terminal's background, when it says so (`COLORFGBG`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Background {
    Unknown,
    Dark,
    Light,
}

/// Turns [`Text`] into what the terminal can show: 24-bit, 256 or 16 colors, or plain text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    depth: Depth,
    background: Background,
    links: bool,
    /// Whether only ASCII characters arrive on the screen.
    is_ascii: bool,
}

impl Theme {
    /// No colors and no links.
    pub fn plain() -> Self {
        Self {
            depth: Depth::None,
            background: Background::Unknown,
            links: false,
            is_ascii: false,
        }
    }

    /// The theme for stdout. Follows `--no-color`, `NO_COLOR`, `CLICOLOR_FORCE` and `TERM`.
    pub fn stdout() -> Self {
        let stream = io::stdout();
        let color = AutoStream::choice(&stream) != ColorChoice::Never;
        Self::detect(color, stream.is_terminal(), &process_env)
    }

    /// The theme for stderr, like [`Theme::stdout`].
    pub fn stderr() -> Self {
        let stream = io::stderr();
        let color = AutoStream::choice(&stream) != ColorChoice::Never;
        Self::detect(color, stream.is_terminal(), &process_env)
    }

    /// Whether anything is colored.
    pub fn has_color(self) -> bool {
        self.depth != Depth::None
    }

    pub(crate) fn detect(
        color: bool,
        terminal: bool,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        // A pipe takes every character.
        let is_ascii = terminal && !shows_unicode(env);
        if !color {
            return Self {
                is_ascii,
                ..Self::plain()
            };
        }
        let get = |name: &str| env(name).unwrap_or_default();
        let set = |name: &str| !get(name).is_empty();
        let term = get("TERM");
        let true_color = matches!(get("COLORTERM").as_str(), "truecolor" | "24bit")
            || set("WT_SESSION")
            || ["kitty", "ghostty", "alacritty", "direct"]
                .iter()
                .any(|name| term.contains(name));
        // GNU screen passes COLORTERM on but garbles 24-bit colors.
        let depth = if true_color && !set("STY") {
            Depth::True
        } else if true_color || term.contains("256color") {
            Depth::Indexed
        } else {
            Depth::Basic
        };
        let old_terminal = term.starts_with("screen") || term.starts_with("linux");
        // A `file://` link names a file on this machine, not on the one with the terminal.
        let links = terminal && !old_terminal && !set("SSH_CONNECTION");
        Self {
            depth,
            background: background(&get("COLORFGBG")),
            links,
            is_ascii,
        }
    }

    /// Whether signs and lines have to be ASCII characters.
    pub(crate) fn is_ascii(self) -> bool {
        self.is_ascii
    }

    /// A sign as this terminal shows it.
    pub(crate) fn sign(self, sign: &'static str) -> &'static str {
        ascii(sign).filter(|_| self.is_ascii).unwrap_or(sign)
    }

    /// Text as this terminal shows it.
    pub(super) fn readable(self, text: &str) -> String {
        if !self.is_ascii {
            return text.to_owned();
        }
        let mut readable = String::new();
        for c in text.chars() {
            let mut bytes = [0; 4];
            let shown = &*c.encode_utf8(&mut bytes);
            readable.push_str(ascii(shown).unwrap_or(shown));
        }
        readable
    }

    /// The color of a tone, if it has one.
    pub fn color(self, tone: Tone) -> Option<Color> {
        // Shades for an unknown, a dark and a light background. The first one has a contrast
        // of at least 3 on both white and black.
        let (basic, shades) = match tone {
            Tone::Plain | Tone::Strong | Tone::Dim => return None,
            Tone::Accent | Tone::Good => (
                AnsiColor::Green,
                [(0x22, 0xa0, 0x6b), (0x3d, 0xdc, 0x97), (0x0f, 0x7a, 0x4d)],
            ),
            Tone::Warn => (
                AnsiColor::Yellow,
                [(0xb8, 0x7d, 0x00), (0xe8, 0xc2, 0x68), (0x8a, 0x5a, 0x00)],
            ),
            Tone::Bad => (
                AnsiColor::Red,
                [(0xe5, 0x48, 0x4d), (0xff, 0x7b, 0x72), (0xc6, 0x28, 0x28)],
            ),
            Tone::Info => (
                AnsiColor::Cyan,
                [(0x3b, 0x82, 0xf6), (0x79, 0xb8, 0xff), (0x1f, 0x5f, 0xd0)],
            ),
        };
        let (red, green, blue) = match self.background {
            Background::Unknown => shades[0],
            Background::Dark => shades[1],
            Background::Light => shades[2],
        };
        match self.depth {
            Depth::None => None,
            Depth::Basic => Some(Color::Ansi(basic)),
            Depth::Indexed => Some(Color::Ansi256(nearest(red, green, blue))),
            Depth::True => Some(Color::Rgb(RgbColor(red, green, blue))),
        }
    }

    /// The full look of a tone.
    pub fn style(self, tone: Tone) -> Style {
        if !self.has_color() {
            return Style::new();
        }
        let style = Style::new().fg_color(self.color(tone));
        match tone {
            Tone::Strong | Tone::Accent => style.bold(),
            Tone::Dim => style.dimmed(),
            _ => style,
        }
    }

    /// The colors of a selected row, text and background. They are readable on every terminal,
    /// because the row brings its own background. `None` with 16 colors or fewer: reverse the
    /// row there.
    pub(crate) fn selection(self) -> Option<(Color, Color)> {
        // The cube has no green as quiet as these; the numbers are the closest ones.
        let (indexed, colors) = if self.background == Background::Light {
            ((16, 194), [(0x10, 0x20, 0x18), (0xd3, 0xef, 0xe0)])
        } else {
            ((231, 23), [(0xff, 0xff, 0xff), (0x17, 0x3a, 0x2d)])
        };
        match self.depth {
            Depth::None | Depth::Basic => None,
            Depth::Indexed => Some((
                Color::Ansi256(Ansi256Color(indexed.0)),
                Color::Ansi256(Ansi256Color(indexed.1)),
            )),
            Depth::True => {
                let [text, row] = colors.map(|it| Color::Rgb(RgbColor(it.0, it.1, it.2)));
                Some((text, row))
            }
        }
    }

    /// The colors for words in a selected row, see [`Theme::selection`].
    pub(crate) fn on_selection(self) -> Self {
        let background = match self.background {
            Background::Light => Background::Light,
            Background::Unknown | Background::Dark => Background::Dark,
        };
        Self { background, ..self }
    }

    /// The pieces of a text as this terminal shows them: a badge is a colored chip, or
    /// `[live]` without color.
    pub(crate) fn pieces(self, text: &Text) -> Vec<(String, Style)> {
        let spans = text.spans.iter().filter(|span| !span.text.is_empty());
        spans.map(|span| self.piece(span)).collect()
    }

    fn piece(self, span: &Span) -> (String, Style) {
        let style = self.style(span.tone);
        let shown = self.readable(&span.text);
        if span.badge && self.has_color() {
            (shown, style.bold().invert())
        } else if span.badge && shown.len() > 1 && shown.ends_with(' ') {
            (format!("[{}]", shown.trim()), style)
        } else {
            (shown, style)
        }
    }

    /// The text with escape codes for this terminal.
    pub fn paint(self, text: &Text) -> String {
        let mut painted = String::new();
        for span in text.spans.iter().filter(|span| !span.text.is_empty()) {
            let (shown, style) = self.piece(span);
            let link = span.link.as_deref().filter(|_| self.links);
            if let Some(url) = link {
                let _ = write!(painted, "\x1b]8;;{url}\x1b\\");
            }
            let _ = write!(painted, "{style}{shown}{style:#}");
            if link.is_some() {
                painted.push_str("\x1b]8;;\x1b\\");
            }
        }
        painted
    }
}

/// Whether characters outside of ASCII arrive on the screen. tmux writes `_` for them when the
/// locale is not a UTF-8 one, so a check mark and a cross would look the same.
fn shows_unicode(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"].into_iter();
    let mut locale = locale.filter_map(env).filter(|locale| !locale.is_empty());
    match locale.next() {
        Some(locale) => {
            let locale = locale.to_ascii_lowercase();
            locale.contains("utf-8") || locale.contains("utf8")
        }
        // Terminals show them without a locale too.
        None => env("TMUX").is_none(),
    }
}

/// The ASCII character for a sign or line that envsift draws with, always one for one. Letters of
/// other languages stay as they are.
pub(crate) fn ascii(symbol: &str) -> Option<&'static str> {
    Some(match symbol {
        "─" => "-",
        "│" | "├" => "|",
        "└" => "`",
        "╭" | "╮" | "╰" | "╯" => "+",
        "┃" | "█" | "■" => "#",
        "✓" | "↓" => "v",
        "✗" | "×" => "x",
        "›" | "→" => ">",
        "↵" | "⏎" => "<",
        "↑" => "^",
        "○" => "o",
        "…" => "~",
        "░" | "·" => ".",
        "•" | "●" | "◉" | "⠋" | "⠙" | "⠹" | "⠸" | "⠼" | "⠴" | "⠦" | "⠧" | "⠇" | "⠏" => {
            "*"
        }
        _ => return None,
    })
}

/// Reads `COLORFGBG`, for example `15;0`: the last number is the background color.
fn background(variable: &str) -> Background {
    let color = variable.rsplit(';').next().unwrap_or_default();
    match color.parse::<u8>() {
        Ok(0..=6 | 8) => Background::Dark,
        Ok(7 | 9..=15) => Background::Light,
        _ => Background::Unknown,
    }
}

/// The nearest color of the 6×6×6 cube in the 256 color palette.
fn nearest(red: u8, green: u8, blue: u8) -> Ansi256Color {
    let level = |value: u8| match value {
        0..=47 => 0,
        48..=114 => 1,
        _ => (value - 35) / 40,
    };
    Ansi256Color(16 + 36 * level(red) + 6 * level(green) + level(blue))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{Callout, Page, Tree, accent, bad, badge, bar, dim, link, more, score, strong};

    fn theme(variables: &[(&str, &str)]) -> Theme {
        Theme::detect(true, true, &|name| {
            let found = variables.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn picks_the_colors_the_terminal_has() {
        let paint = |variables: &[(&str, &str)]| theme(variables).paint(&bad("x"));
        assert_eq!(paint(&[("TERM", "xterm")]), "\x1b[31mx\x1b[0m");
        assert_eq!(
            paint(&[("TERM", "xterm-256color")]),
            "\x1b[38;5;167mx\x1b[0m"
        );
        let modern = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];
        assert_eq!(paint(&modern), "\x1b[38;2;229;72;77mx\x1b[0m");
        let screen = [("STY", "1.pts"), ("COLORTERM", "truecolor")];
        assert_eq!(paint(&screen), "\x1b[38;5;167mx\x1b[0m");
        assert_eq!(Theme::plain().paint(&bad("x")), "x");
    }

    #[test]
    fn the_locale_says_whether_only_ascii_arrives() {
        let shows = |variables: &[(&str, &str)]| {
            shows_unicode(&|name| {
                let found = variables.iter().find(|(known, _)| *known == name);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        assert!(shows(&[]));
        assert!(shows(&[("LANG", "de_DE.UTF-8"), ("TMUX", "/tmp/tmux")]));
        assert!(shows(&[
            ("LC_ALL", ""),
            ("LC_CTYPE", "C.utf8"),
            ("LANG", "C")
        ]));
        assert!(!shows(&[("LANG", "C")]));
        assert!(!shows(&[("LC_ALL", "POSIX"), ("LANG", "de_DE.UTF-8")]));
        assert!(!shows(&[("TMUX", "/tmp/tmux")]));
    }

    #[test]
    fn signs_are_ascii_where_nothing_else_arrives() {
        let mut page = Page::new();
        for tone in [Tone::Good, Tone::Bad, Tone::Warn, Tone::Dim, Tone::Info] {
            page.add(
                Callout::new(tone, "title")
                    .detail("why")
                    .next_step("envsift", "what"),
            );
        }
        let mut tree = Tree::new("root");
        let mut branch = Tree::new("a");
        branch.push(Tree::new("deep"));
        tree.push(branch);
        tree.push(Tree::new("b"));
        page.add(tree);
        page.line(bar(3, 5, Tone::Good) + " " + score(80));
        page.line(more(3, "use --all"));
        page.line(Text::from("sk_l••••abc in caf\u{e9}/…/.env"));
        let locale = |name: &str| (name == "LANG").then(|| "C".to_owned());
        let shown = page.render(Theme::detect(false, true, &locale), 60);
        assert!(shown.contains("sk_l****abc in caf\u{e9}/~/.env"), "{shown}");
        assert!(shown.replace('\u{e9}', "e").is_ascii(), "{shown}");
        let piped = page.render(Theme::detect(false, false, &locale), 60);
        assert_eq!(piped, page.to_plain(60));
        assert_eq!(shown.lines().count(), piped.lines().count());
        let help = Theme::detect(false, true, &locale).readable("↑↓ to move · esc: skip");
        assert_eq!(help, "^v to move . esc: skip");
    }

    #[test]
    fn adapts_to_the_background() {
        let shade = |value: &str| {
            let variables = [("COLORTERM", "24bit"), ("COLORFGBG", value)];
            theme(&variables).color(Tone::Accent)
        };
        let rgb = |red, green, blue| Some(Color::Rgb(RgbColor(red, green, blue)));
        assert_eq!(shade("15;0"), rgb(0x3d, 0xdc, 0x97));
        assert_eq!(shade("0;default;15"), rgb(0x0f, 0x7a, 0x4d));
        assert_eq!(shade("default"), rgb(0x22, 0xa0, 0x6b));
    }

    #[test]
    fn selects_rows_in_every_terminal() {
        let true_color = |background: &str| {
            theme(&[("COLORTERM", "truecolor"), ("COLORFGBG", background)]).selection()
        };
        assert_ne!(true_color("0;15"), true_color("15;0"));
        assert_eq!(true_color("default"), true_color("15;0"));
        assert!(theme(&[("TERM", "xterm-256color")]).selection().is_some());
        // Reversed there.
        assert_eq!(theme(&[("TERM", "xterm")]).selection(), None);
    }

    #[test]
    fn styles_weight_and_badges() {
        let theme = theme(&[("TERM", "xterm")]);
        assert_eq!(theme.paint(&strong("x")), "\x1b[1mx\x1b[0m");
        assert_eq!(theme.paint(&dim("x")), "\x1b[2mx\x1b[0m");
        assert_eq!(theme.paint(&accent("x")), "\x1b[1m\x1b[32mx\x1b[0m");
        let live = badge(Tone::Bad, "live");
        assert_eq!(theme.paint(&live), "\x1b[1m\x1b[7m\x1b[31m live \x1b[0m");
        assert_eq!(Theme::plain().paint(&live), "[live]");
    }

    #[test]
    fn writes_links_only_where_they_work() {
        let docs = link("docs", "https://example.com");
        let expected = "\x1b]8;;https://example.com\x1b\\docs\x1b]8;;\x1b\\";
        assert_eq!(theme(&[("TERM", "xterm")]).paint(&docs), expected);
        let remote = [
            ("TERM", "xterm"),
            ("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22"),
        ];
        assert_eq!(theme(&remote).paint(&docs), "docs");
        assert_eq!(theme(&[("TERM", "screen")]).paint(&docs), "docs");
        let piped = Theme::detect(true, false, &|_| None);
        assert_eq!(piped.paint(&docs), "docs");
    }
}
