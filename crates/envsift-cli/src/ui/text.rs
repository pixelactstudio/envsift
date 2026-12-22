//! Styled text: pieces with a meaning, measured, wrapped and shortened by display width.

use std::fmt::Write as _;
use std::ops::{Add, AddAssign};
use std::path::Path;

use unicode_width::UnicodeWidthChar;

use super::{Block, UNLIMITED};

/// Widest paragraph, so that lines stay readable on wide terminals.
const PARAGRAPH: usize = 100;

/// What a piece of text means. The theme picks the color, so the meaning must also be clear
/// from the words or from a [`mark`](super::mark).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tone {
    /// Normal text.
    #[default]
    Plain,
    /// The thing the line is about: a variable name, a command to type.
    Strong,
    /// Secondary: labels, units, explanations.
    Dim,
    /// EnvSift green: headings and what the eye should find first.
    Accent,
    /// Fine, present, passed.
    Good,
    /// Worth a look.
    Warn,
    /// Broken, missing or leaked.
    Bad,
    /// Neutral fact that should stand out, for example a framework name.
    Info,
}

/// A run of characters with one look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) text: String,
    pub(super) tone: Tone,
    pub(super) badge: bool,
    pub(super) link: Option<String>,
}

/// Text with meaning. Build it from plain strings and the helpers in [`ui`](super), and glue
/// pieces with `+`:
///
/// ```
/// use envsift_cli::ui::{Text, dim, strong};
///
/// let line: Text = strong("DATABASE_URL") + " is set in " + dim(".env.local");
/// ```
///
/// Control and invisible characters in the input are shown escaped, so names and paths from a
/// repository cannot move the cursor, recolor the terminal or hide text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[must_use]
pub struct Text {
    pub(super) spans: Vec<Span>,
}

impl Text {
    /// Empty text.
    pub fn new() -> Self {
        Self::default()
    }

    /// Text with a tone chosen at runtime. Prefer [`strong`], [`dim`] and the others.
    pub fn toned(tone: Tone, text: impl AsRef<str>) -> Self {
        Self {
            spans: vec![Span {
                text: escape(text.as_ref()).replace('\t', "    "),
                tone,
                badge: false,
                link: None,
            }],
        }
    }

    /// The parts with `separator` between them.
    pub fn join(parts: impl IntoIterator<Item = Self>, separator: &str) -> Self {
        let mut joined = Self::new();
        for (index, part) in parts.into_iter().enumerate() {
            if index > 0 {
                joined += separator;
            }
            joined += part;
        }
        joined
    }

    /// Columns the text takes in a terminal, with wide characters counted as two.
    pub fn width(&self) -> usize {
        let chars = self.spans.iter().flat_map(|span| span.text.chars());
        chars.map(columns).sum()
    }

    /// Whether there is nothing to show.
    pub fn is_empty(&self) -> bool {
        self.spans.iter().all(|span| span.text.is_empty())
    }

    /// Breaks the text at spaces into lines of at most `width` columns. Words longer than a
    /// line are not cut, so that commands and links can still be copied.
    pub fn wrap(&self, width: usize) -> Vec<Self> {
        let glyphs = self.glyphs();
        let mut lines = Vec::new();
        let mut start = 0;
        let mut used = 0;
        let mut words = false;
        let mut space = None;
        for (at, &(c, span)) in glyphs.iter().enumerate() {
            if c == '\n' {
                lines.push(self.slice(&glyphs[start..at]).trim_end());
                (start, used, words, space) = (at + 1, 0, false, None);
                continue;
            }
            used += columns(c);
            if c == ' ' && !self.spans[span].badge {
                // Spaces before the first word are indentation, not a place to break.
                if words {
                    space = Some(at);
                }
                continue;
            }
            words = true;
            if used <= width {
                continue;
            }
            if let Some(cut) = space.take() {
                lines.push(self.slice(&glyphs[start..cut]).trim_end());
                start = cut + 1;
                used = measure(&glyphs[start..=at]);
            }
        }
        lines.push(self.slice(&glyphs[start..]).trim_end());
        lines
    }

    /// Shortens the text to `width` columns by cutting its end.
    pub fn shorten(&self, width: usize) -> Self {
        if self.width() <= width {
            return self.clone();
        }
        let glyphs = self.glyphs();
        let end = fitting(glyphs.iter(), width.saturating_sub(1));
        self.slice(&glyphs[..end]) + dim("…")
    }

    /// Shortens a path to `width` columns by cutting folders out of its middle, so that the
    /// file name and line stay readable.
    pub fn shorten_path(&self, width: usize) -> Self {
        if self.width() <= width {
            return self.clone();
        }
        let glyphs = self.glyphs();
        let room = width.saturating_sub(1);
        if let Some((head, tail)) = folder_cut(&glyphs, room) {
            return self.slice(&glyphs[..head]) + dim("…") + self.slice(&glyphs[tail..]);
        }
        // Not even the file name fits: keep its start and more of its end.
        let slash = glyphs.iter().rposition(|&(c, _)| is_slash(c));
        let start = slash.filter(|_| width > 12).map_or(0, |at| at + 1);
        let folders = if start > 0 { dim("…/") } else { Self::new() };
        let name = &glyphs[start..];
        let room = room.saturating_sub(folders.width());
        let tail = name.len() - fitting(name.iter().rev(), room - room / 3);
        let head = fitting(name.iter(), room - measure(&name[tail..]));
        folders + self.slice(&name[..head]) + dim("…") + self.slice(&name[tail..])
    }

    /// Without spaces at the end, except those that belong to a badge.
    pub(super) fn trim_end(mut self) -> Self {
        while let Some(span) = self.spans.last_mut() {
            if span.badge {
                break;
            }
            span.text.truncate(span.text.trim_end().len());
            if !span.text.is_empty() {
                break;
            }
            self.spans.pop();
        }
        self
    }

    /// On one line, for table cells.
    pub(super) fn single_line(mut self) -> Self {
        for span in &mut self.spans {
            if span.text.contains('\n') {
                span.text = span.text.replace('\n', " ");
            }
        }
        self
    }

    /// Every character with the index of its span.
    fn glyphs(&self) -> Vec<(char, usize)> {
        let spans = self.spans.iter().enumerate();
        spans
            .flat_map(|(index, span)| span.text.chars().map(move |c| (c, index)))
            .collect()
    }

    /// The given characters of this text, with their look.
    fn slice(&self, glyphs: &[(char, usize)]) -> Self {
        let mut text = Self::new();
        let mut current = None;
        for &(c, index) in glyphs {
            if current != Some(index) {
                current = Some(index);
                let span = &self.spans[index];
                text.spans.push(Span {
                    text: String::new(),
                    tone: span.tone,
                    badge: span.badge,
                    link: span.link.clone(),
                });
            }
            if let Some(span) = text.spans.last_mut() {
                span.text.push(c);
            }
        }
        text
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self::toned(Tone::Plain, text)
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        Self::toned(Tone::Plain, text)
    }
}

impl From<&String> for Text {
    fn from(text: &String) -> Self {
        Self::toned(Tone::Plain, text)
    }
}

impl From<usize> for Text {
    fn from(number: usize) -> Self {
        Self::toned(Tone::Plain, number.to_string())
    }
}

impl<T: Into<Text>> Add<T> for Text {
    type Output = Self;

    fn add(mut self, other: T) -> Self {
        self += other;
        self
    }
}

impl<T: Into<Text>> AddAssign<T> for Text {
    fn add_assign(&mut self, other: T) {
        self.spans.extend(other.into().spans);
    }
}

/// A paragraph: wrapped at the width, or at 100 columns on wide terminals.
impl Block for Text {
    fn lines(&self, width: usize) -> Vec<Text> {
        if width == UNLIMITED {
            self.wrap(width)
        } else {
            self.wrap(width.min(PARAGRAPH))
        }
    }
}

/// The thing the line is about: a variable name, a command to type.
pub fn strong(text: impl AsRef<str>) -> Text {
    Text::toned(Tone::Strong, text)
}

/// Secondary text: labels, units, explanations.
pub fn dim(text: impl AsRef<str>) -> Text {
    Text::toned(Tone::Dim, text)
}

/// EnvSift green, for what the eye should find first.
pub fn accent(text: impl AsRef<str>) -> Text {
    Text::toned(Tone::Accent, text)
}

/// Fine, present, passed.
pub fn good(text: impl AsRef<str>) -> Text {
    Text::toned(Tone::Good, text)
}

/// Worth a look.
pub fn warn(text: impl AsRef<str>) -> Text {
    Text::toned(Tone::Warn, text)
}

/// Broken, missing or leaked.
pub fn bad(text: impl AsRef<str>) -> Text {
    Text::toned(Tone::Bad, text)
}

/// A neutral fact that should stand out, for example a framework name.
pub fn info(text: impl AsRef<str>) -> Text {
    Text::toned(Tone::Info, text)
}

/// Text with `code` between backticks set off, for messages written as plain strings.
pub fn marked(text: &str) -> Text {
    let parts: Vec<&str> = text.split('`').collect();
    if parts.len() % 2 == 0 {
        return Text::from(text);
    }
    let mut marked = Text::new();
    for (index, part) in parts.into_iter().enumerate() {
        if index % 2 == 0 {
            marked += part;
        } else {
            marked += dim("`") + strong(part) + dim("`");
        }
    }
    marked
}

/// A small label such as `live` or `missing`: a colored chip, or `[live]` without color.
pub fn badge(tone: Tone, label: impl AsRef<str>) -> Text {
    let mut text = Text::toned(tone, format!(" {} ", label.as_ref()));
    for span in &mut text.spans {
        span.badge = true;
    }
    text
}

/// Text that opens `url` when clicked, in terminals that support links.
pub fn link(text: impl AsRef<str>, url: &str) -> Text {
    let mut text = Text::from(text.as_ref());
    let safe = url.chars().all(|c| c.is_ascii_graphic());
    for span in &mut text.spans {
        span.link = safe.then(|| url.to_owned());
    }
    text
}

/// `file:line` that opens the file when clicked. `file` is relative to `root`.
pub fn location(root: &Path, file: &str, line: usize) -> Text {
    let shown = format!("{file}:{line}");
    match std::path::absolute(root.join(file)) {
        Ok(path) => link(shown, &file_url(&path)),
        Err(_) => Text::from(shown),
    }
}

fn file_url(path: &Path) -> String {
    let mut path = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        path = path.replace('\\', "/");
    }
    let mut url = String::from("file://");
    if !path.starts_with('/') {
        url.push('/');
    }
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:-._~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            let _ = write!(url, "%{byte:02X}");
        }
    }
    url
}

/// Columns one character takes.
fn columns(c: char) -> usize {
    c.width().unwrap_or(0)
}

fn measure(glyphs: &[(char, usize)]) -> usize {
    glyphs.iter().map(|&(c, _)| columns(c)).sum()
}

/// How many of the characters fit in `width` columns.
fn fitting<'a>(glyphs: impl Iterator<Item = &'a (char, usize)>, width: usize) -> usize {
    let mut used = 0;
    glyphs
        .take_while(|(c, _)| {
            used += columns(*c);
            used <= width
        })
        .count()
}

/// Where to cut whole folders out of a path: keeps the first folder when there is room, and as
/// many of the last parts as fit.
fn folder_cut(glyphs: &[(char, usize)], room: usize) -> Option<(usize, usize)> {
    let slashes: Vec<usize> = glyphs
        .iter()
        .enumerate()
        .filter_map(|(at, &(c, _))| is_slash(c).then_some(at))
        .collect();
    let first_folder = slashes.first()? + 1;
    [first_folder, 0].into_iter().find_map(|head| {
        let left = room.checked_sub(measure(&glyphs[..head]))?;
        let tail = slashes
            .iter()
            .find(|&&at| at >= head && measure(&glyphs[at..]) <= left)?;
        Some((head, *tail))
    })
}

fn is_slash(c: char) -> bool {
    matches!(c, '/' | '\\')
}

/// Shows characters that control the terminal or that nobody can see as `\u{1b}`. Keeps line
/// breaks, tabs and the invisible parts of emoji.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut before = '\0';
    while let Some(c) = chars.next() {
        let next = chars.peek().copied().unwrap_or('\0');
        let keep = match c {
            '\n' | '\t' => true,
            '\u{200d}' => (is_emoji(before) || before == '\u{fe0f}') && is_emoji(next),
            '\u{fe0f}' => is_emoji(before),
            _ => !c.is_control() && !is_invisible(c),
        };
        if keep {
            escaped.push(c);
        } else if (c, next) != ('\r', '\n') {
            escaped.extend(c.escape_unicode());
        }
        before = c;
    }
    escaped
}

fn is_emoji(c: char) -> bool {
    matches!(c, '\u{2190}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}')
}

/// Characters without a shape of their own: what Unicode calls default ignorable (zero-width
/// spaces, text direction, variation selectors, tags), line separators and annotations.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Theme;

    fn plain(text: &Text) -> String {
        Theme::plain().paint(text)
    }

    fn wrapped(text: &Text, width: usize) -> Vec<String> {
        text.wrap(width).iter().map(plain).collect()
    }

    #[test]
    fn measures_wide_characters() {
        assert_eq!(Text::from("名前").width(), 4);
        assert_eq!(Text::from("e\u{301}").width(), 1);
        assert_eq!((strong("ab") + "cd").width(), 4);
    }

    #[test]
    fn wraps_at_spaces_and_keeps_long_words_whole() {
        let text = Text::from("run ") + strong("envsift why DATABASE_URL") + " to see it";
        assert_eq!(
            wrapped(&text, 14),
            ["run envsift", "why", "DATABASE_URL", "to see it"]
        );
        let url = Text::from("https://example.com/a/very/long/path x");
        assert_eq!(
            wrapped(&url, 10),
            ["https://example.com/a/very/long/path", "x"]
        );
        assert_eq!(wrapped(&"  a  b\n\nc".into(), 80), ["  a  b", "", "c"]);
        assert_eq!(wrapped(&"a b".into(), UNLIMITED), ["a b"]);
    }

    #[test]
    fn does_not_break_inside_a_badge() {
        let text = Text::from("key ") + badge(Tone::Bad, "live");
        assert_eq!(wrapped(&text, 6), ["key", "[live]"]);
    }

    #[test]
    fn shortens_the_end() {
        assert_eq!(plain(&Text::from("DATABASE_URL").shorten(8)), "DATABAS…");
        assert_eq!(plain(&Text::from("名前名前").shorten(6)), "名前…");
        assert_eq!(plain(&Text::from("PORT").shorten(4)), "PORT");
    }

    #[test]
    fn shortens_paths_in_the_middle() {
        let path = Text::from("packages/app-store/stripepayment/lib/server.ts:31");
        let shorten = |width| plain(&path.shorten_path(width));
        assert_eq!(shorten(49), plain(&path));
        assert_eq!(shorten(40), "packages/…/lib/server.ts:31");
        assert_eq!(shorten(20), "…/lib/server.ts:31");
        assert_eq!(shorten(13), "…/ser…r.ts:31");
        let name = Text::from("a-single-long-file-name.ts:7");
        assert_eq!(plain(&name.shorten_path(16)), "a-sin…-name.ts:7");
    }

    #[test]
    fn escapes_control_characters() {
        let text = Text::from("a\u{1b}[31mb\u{7}\tc\r\n\u{202e}d");
        assert_eq!(plain(&text), "a\\u{1b}[31mb\\u{7}    c\n\\u{202e}d");
    }

    #[test]
    fn escapes_what_nobody_can_see() {
        let shown = |text: &str| escape(text);
        assert_eq!(shown("PO\u{200b}RT"), "PO\\u{200b}RT");
        assert_eq!(shown("a\u{2060}\u{feff}b"), "a\\u{2060}\\u{feff}b");
        assert_eq!(shown("a\u{e0041}\u{fe01}"), "a\\u{e0041}\\u{fe01}");
        assert_eq!(shown("名\u{200d}前"), "名\\u{200d}前");
        assert_eq!(shown("a\u{2028}b\rc"), "a\\u{2028}b\\u{d}c");
        // Emoji are made of several characters, some of them invisible.
        let emoji = "👩\u{200d}💻 ❤\u{fe0f} 🏳\u{fe0f}\u{200d}🌈";
        assert_eq!(shown(emoji), emoji);
        assert_eq!(shown("❤\u{fe0f}\u{fe0f}"), "❤\u{fe0f}\\u{fe0f}");
    }

    #[test]
    fn marks_code_without_changing_the_words() {
        let text = marked("run `envsift key` first");
        assert_eq!(plain(&text), "run `envsift key` first");
        assert!(text.spans.contains(&strong("envsift key").spans[0]));
        assert_eq!(marked("it`s fine"), Text::from("it`s fine"));
    }

    #[test]
    fn links_only_to_safe_addresses() {
        let link_of = |text: &Text| text.spans[0].link.clone();
        assert!(link_of(&link("docs", "https://example.com/a?b=c")).is_some());
        assert!(link_of(&link("docs", "https://example.com/\u{1b}]8;;x")).is_none());
        let here = location(Path::new("/srv/my app"), "src/é.ts", 3);
        assert_eq!(plain(&here), "src/é.ts:3");
        let url = link_of(&here).unwrap();
        assert!(url.ends_with("/srv/my%20app/src/%C3%A9.ts"), "{url}");
    }
}
