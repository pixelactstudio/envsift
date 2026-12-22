//! The look of the app: [`ui`](crate::ui) text on a ratatui screen, panels and lists.

use anstyle::{AnsiColor, Color as Shade, Effects};
use ratatui_core::layout::{Margin, Position, Rect};
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};

use crate::ui::{self, Text, Theme, Tone};

/// Turns [`Text`] into what the terminal can show.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    theme: Theme,
    /// Whether only ASCII characters arrive on the screen.
    is_ascii: bool,
}

impl Look {
    /// The look for a theme.
    pub fn new(theme: Theme) -> Self {
        Self {
            theme,
            is_ascii: false,
        }
    }

    /// The same without characters that a terminal with the locale in `env` cannot show.
    pub fn for_locale(self, env: &dyn Fn(&str) -> Option<String>) -> Self {
        Self {
            is_ascii: !shows_unicode(env),
            ..self
        }
    }

    fn style(self, tone: Tone) -> Style {
        convert(self.theme.style(tone))
    }

    fn line(self, text: &Text) -> Line<'static> {
        spans(self.theme, text)
    }

    /// The style of a selected row, and its text.
    fn selected(self, text: &Text) -> (Style, Line<'static>) {
        if let Some((front, back)) = self.theme.selection() {
            let row = Style::new().fg(color(front)).bg(color(back));
            return (row, spans(self.theme.on_selection(), text));
        }
        // With few colors the row is reversed. Colored words would be hard to read there.
        let mut line = spans(Theme::plain(), text);
        for span in &mut line.spans {
            span.style = Style::new();
        }
        (Style::new().add_modifier(Modifier::REVERSED), line)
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

/// The ASCII character for one that envsift draws with. Names and paths stay as they are.
fn ascii(symbol: &str) -> Option<&'static str> {
    Some(match symbol {
        "─" => "-",
        "│" => "|",
        "╭" | "╮" | "╰" | "╯" => "+",
        "┃" | "█" | "■" => "#",
        "✓" | "↓" => "v",
        "✗" | "×" => "x",
        "›" | "→" => ">",
        "↵" | "⏎" => "<",
        "↑" => "^",
        "…" => "~",
        "░" | "·" => ".",
        "•" | "●" | "⠋" | "⠙" | "⠹" | "⠸" | "⠼" | "⠴" | "⠦" | "⠧" | "⠇" | "⠏" => {
            "*"
        }
        _ => return None,
    })
}

fn spans(theme: Theme, text: &Text) -> Line<'static> {
    let pieces = theme.pieces(text).into_iter();
    Line::from_iter(pieces.map(|(shown, style)| Span::styled(shown, convert(style))))
}

fn convert(style: anstyle::Style) -> Style {
    let mut converted = Style::new();
    if let Some(shade) = style.get_fg_color() {
        converted = converted.fg(color(shade));
    }
    let effects = style.get_effects();
    for (effect, modifier) in [
        (Effects::BOLD, Modifier::BOLD),
        (Effects::DIMMED, Modifier::DIM),
        (Effects::INVERT, Modifier::REVERSED),
    ] {
        if effects.contains(effect) {
            converted = converted.add_modifier(modifier);
        }
    }
    converted
}

fn color(shade: Shade) -> Color {
    match shade {
        Shade::Ansi(AnsiColor::Red) => Color::Red,
        Shade::Ansi(AnsiColor::Green) => Color::Green,
        Shade::Ansi(AnsiColor::Yellow) => Color::Yellow,
        Shade::Ansi(AnsiColor::Cyan) => Color::Cyan,
        // The theme uses no other of the 16 colors.
        Shade::Ansi(_) => Color::Reset,
        Shade::Ansi256(index) => Color::Indexed(index.0),
        Shade::Rgb(rgb) => Color::Rgb(rgb.0, rgb.1, rgb.2),
    }
}

/// What a click does: the app gets the same message as for a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// Opens a screen.
    Tab(usize),
    /// Selects a row of a list, or opens it when it is selected already.
    Row { list: ListId, row: usize },
}

/// The lists that can be clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListId {
    Apps,
    Problems,
    Variables,
    Places,
    Activity,
    /// Who read what in a traced command.
    Reads,
    Leaks,
    Picker,
}

/// Where the screens draw. Remembers what can be clicked.
pub struct Canvas<'a, 'b> {
    frame: &'a mut Frame<'b>,
    look: Look,
    /// Areas that react to a click. Later ones lie on top.
    pub hits: Vec<(Rect, Hit)>,
}

impl<'a, 'b> Canvas<'a, 'b> {
    /// A canvas for one frame.
    pub fn new(frame: &'a mut Frame<'b>, look: Look) -> Self {
        Self {
            frame,
            look,
            hits: Vec::new(),
        }
    }

    /// The whole screen.
    pub fn area(&self) -> Rect {
        self.frame.area()
    }

    /// Writes one line, cut at the right edge of `area`.
    pub fn text(&mut self, area: Rect, row: u16, text: &Text) {
        if row < area.height {
            let line = self.look.line(&text.shorten(usize::from(area.width)));
            let buffer = self.frame.buffer_mut();
            buffer.set_line(area.x, area.y + row, &line, area.width);
        }
    }

    /// Writes one line that ends at the right edge of `area`.
    pub fn text_right(&mut self, area: Rect, row: u16, text: &Text) {
        let width = cells(text.width()).min(area.width);
        let right = Rect {
            x: area.right() - width,
            width,
            ..area
        };
        self.text(right, row, text);
    }

    /// Writes lines from the top of `area` down.
    pub fn lines(&mut self, area: Rect, lines: &[Text]) {
        for (row, line) in lines.iter().enumerate() {
            self.text(area, cells(row), line);
        }
    }

    /// Writes a selected row over the whole width.
    fn selected(&mut self, area: Rect, row: u16, text: &Text) {
        if row >= area.height {
            return;
        }
        let (style, line) = self.look.selected(&text.shorten(usize::from(area.width)));
        let line_area = Rect {
            y: area.y + row,
            height: 1,
            ..area
        };
        let buffer = self.frame.buffer_mut();
        buffer.set_line(area.x, area.y + row, &line, area.width);
        // The background fills the row; colors of the words stay.
        for position in line_area.positions() {
            if let Some(cell) = buffer.cell_mut(position) {
                let own = cell.style();
                let front = own.fg.filter(|front| *front != Color::Reset);
                let kept = Style {
                    fg: front.or(style.fg),
                    bg: style.bg,
                    ..style
                };
                cell.set_style(kept.add_modifier(own.add_modifier));
            }
        }
    }

    /// A box with a title. Returns the area inside. For the tone see [`focus`].
    pub fn panel(&mut self, area: Rect, title: &Text, note: &Text, tone: Tone) -> Rect {
        let style = self.look.style(tone);
        // Bold lines look broken in many fonts.
        self.border(area, style.remove_modifier(Modifier::BOLD));
        let room = usize::from(area.width).saturating_sub(6);
        if area.height > 0 && room > 0 {
            let title = title.shorten(room);
            let left = room.saturating_sub(title.width() + 3);
            if !title.is_empty() {
                let style = if tone == Tone::Dim {
                    Style::new()
                } else {
                    style
                };
                self.on_border(area, area.x + 2, &title, style);
            }
            if !note.is_empty() && note.width() <= left {
                let start = area.right() - cells(note.width() + 4);
                self.on_border(area, start, note, Style::new());
            }
        }
        area.inner(Margin::new(2, 1))
    }

    /// Lines with round corners along the edge of `area`.
    fn border(&mut self, area: Rect, style: Style) {
        if area.width < 2 || area.height < 2 {
            return;
        }
        let line = "─".repeat(usize::from(area.width - 2));
        let (right, bottom) = (area.right() - 1, area.bottom() - 1);
        let buffer = self.frame.buffer_mut();
        buffer.set_string(area.x, area.y, format!("╭{line}╮"), style);
        for row in area.y + 1..bottom {
            buffer.set_string(area.x, row, "│", style);
            buffer.set_string(right, row, "│", style);
        }
        buffer.set_string(area.x, bottom, format!("╰{line}╯"), style);
    }

    /// Writes over the top border of `area`, with a space on both sides. `style` is for words
    /// without a color of their own.
    fn on_border(&mut self, area: Rect, x: u16, text: &Text, style: Style) {
        let area = Rect {
            x,
            width: cells(text.width() + 2),
            height: 1,
            ..area
        };
        self.clear(area);
        self.frame.buffer_mut().set_style(area, style);
        self.text(area, 0, &(Text::from(" ") + text.clone() + " "));
    }

    /// Takes away what was drawn in `area`.
    pub fn clear(&mut self, area: Rect) {
        let buffer = self.frame.buffer_mut();
        for position in area.positions() {
            if let Some(cell) = buffer.cell_mut(position) {
                cell.reset();
            }
        }
    }

    /// Ends the frame: replaces what would not arrive on the screen.
    pub fn finish(&mut self) {
        if !self.look.is_ascii {
            return;
        }
        for cell in &mut self.frame.buffer_mut().content {
            if let Some(plain) = ascii(cell.symbol()) {
                cell.set_symbol(plain);
            }
        }
    }

    /// Takes the colors out of everything drawn so far, because something else is in front.
    pub fn fade(&mut self) {
        let dim = self.look.style(Tone::Dim).add_modifier;
        for cell in &mut self.frame.buffer_mut().content {
            cell.fg = Color::Reset;
            cell.bg = Color::Reset;
            cell.modifier = dim;
        }
    }

    /// Sets the tab of the open screen off where no color can do it.
    pub fn mark_tab(&mut self, area: Rect) {
        if !self.look.theme.has_color() {
            let reversed = Style::new().add_modifier(Modifier::REVERSED);
            self.frame.buffer_mut().set_style(area, reversed);
        }
    }

    /// A box on top of everything else, in the middle of the screen.
    pub fn popup(&mut self, width: u16, height: u16, title: &Text, note: &Text) -> Rect {
        let screen = self.area();
        let width = width.min(screen.width);
        let height = height.min(screen.height);
        let area = Rect {
            x: screen.x + (screen.width - width) / 2,
            y: screen.y + (screen.height - height) / 2,
            width,
            height,
        };
        self.clear(area);
        self.panel(area, title, note, Tone::Accent)
    }

    /// Shows the cursor in `area`.
    pub fn cursor(&mut self, area: Rect, column: usize, row: u16) {
        let column = cells(column).min(area.width.saturating_sub(1));
        let at = Position::new(area.x + column, area.y + row);
        self.frame.set_cursor_position(at);
    }

    /// Draws the rows of a list that fit, and what is above and below.
    pub fn list(&mut self, area: Rect, list: &mut List, id: ListId, hot: bool, rows: &Rows<'_>) {
        list.fit(area.height, rows);
        let height = usize::from(rows.height.max(1));
        let shown = usize::from(area.height) / height;
        let end = (list.top + shown).min(rows.count);
        for (place, row) in (list.top..end).enumerate() {
            let y = cells(place * height);
            let lines = (rows.draw)(row, usize::from(area.width).saturating_sub(2));
            for (line, text) in lines.iter().take(height).enumerate() {
                let y = y + cells(line);
                if row != list.at {
                    self.text(area, y, &(Text::from("  ") + text.clone()));
                    continue;
                }
                let mark = match (line, hot) {
                    (0, true) => ui::accent("› "),
                    (0, false) => ui::dim("› "),
                    _ => Text::from("  "),
                };
                if hot {
                    self.selected(area, y, &(mark + text.clone()));
                } else {
                    self.text(area, y, &(mark + text.clone()));
                }
            }
            let hit = Rect {
                y: area.y + y,
                height: rows.height.min(area.height - y),
                ..area
            };
            self.hits.push((hit, Hit::Row { list: id, row }));
        }
        self.scrollbar(area, list.top, shown, rows.count);
    }

    /// A thin bar on the border right of `area` that shows which part of a list is visible.
    pub fn scrollbar(&mut self, area: Rect, top: usize, shown: usize, count: usize) {
        let height = usize::from(area.height);
        if count <= shown || height < 3 {
            return;
        }
        let size = (height * shown / count).clamp(1, height - 1);
        let hidden = count - shown;
        let start = (top * (height - size)).div_ceil(hidden).min(height - size);
        let style = self.look.style(Tone::Accent);
        let screen = self.area();
        let column = area.right() + 1;
        if column >= screen.right() {
            return;
        }
        let buffer = self.frame.buffer_mut();
        for row in start..start + size {
            buffer.set_string(column, area.y + cells(row), "┃", style);
        }
    }
}

/// The rows of a list for [`Canvas::list`].
pub struct Rows<'a> {
    pub count: usize,
    /// Lines per row.
    pub height: u16,
    /// The lines of a row, for a width.
    pub draw: &'a dyn Fn(usize, usize) -> Vec<Text>,
}

/// Which row is selected, and which one is the first that is visible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct List {
    pub at: usize,
    top: usize,
    /// Rows that fit, to move by a page.
    page: usize,
}

impl List {
    /// Moves the selection and stays inside a list of `count` rows.
    pub fn step(&mut self, step: Step, count: usize) {
        let last = count.saturating_sub(1);
        self.at = match step {
            Step::Up => self.at.saturating_sub(1),
            Step::Down => self.at + 1,
            Step::PageUp => self.at.saturating_sub(self.page.max(1)),
            Step::PageDown => self.at + self.page.max(1),
            Step::First => 0,
            Step::Last => last,
        }
        .min(last);
    }

    fn fit(&mut self, height: u16, rows: &Rows<'_>) {
        self.page = usize::from(height / rows.height.max(1)).max(1);
        self.at = self.at.min(rows.count.saturating_sub(1));
        let lowest = (self.at + 1).saturating_sub(self.page);
        let highest = rows.count.saturating_sub(self.page);
        self.top = self.top.clamp(lowest, self.at.max(lowest)).min(highest);
    }
}

/// A move in a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Step {
    /// The first visible line of a text after this step. Who draws the text knows where it ends.
    pub fn scroll(self, top: usize) -> usize {
        match self {
            Self::Up => top.saturating_sub(1),
            Self::Down => top.saturating_add(1),
            Self::PageUp | Self::First => 0,
            Self::PageDown | Self::Last => usize::MAX,
        }
    }
}

/// The tone of a box: the one that takes the keys is set off.
pub fn focus(is_hot: bool) -> Tone {
    if is_hot { Tone::Accent } else { Tone::Dim }
}

/// A number of cells. Screens are never as large as the limit.
pub fn cells(count: usize) -> u16 {
    u16::try_from(count).unwrap_or(u16::MAX)
}

/// Fills `text` with spaces up to `width` columns, after cutting it when it is longer.
pub fn fill(text: &Text, width: usize) -> Text {
    let text = text.shorten(width);
    let missing = width - text.width().min(width);
    text + " ".repeat(missing)
}

/// `left` and `right` at the two ends of a line. When there is no room for both, `left` is cut.
pub fn ends(left: &Text, right: Text, width: usize) -> Text {
    if right.is_empty() {
        return left.shorten(width);
    }
    let room = width.saturating_sub(right.width() + 1);
    fill(left, room) + " " + right
}

/// `text` in lines of `width` columns behind a mark.
pub fn behind(mark: &Text, text: &Text, width: usize) -> Vec<Text> {
    let space = Text::from(" ".repeat(mark.width()));
    let lines = text.wrap(width.saturating_sub(mark.width())).into_iter();
    let lines = lines.enumerate();
    lines
        .map(|(row, line)| if row == 0 { mark } else { &space }.clone() + line)
        .collect()
}

/// Breaks text anywhere into lines of `width` columns, for text that has to be seen completely.
pub fn chunks(text: &str, width: usize) -> Vec<String> {
    let shown = ui::escape(text).replace('\n', "⏎");
    let width = width.max(2);
    let mut lines = vec![String::new()];
    let mut used = 0;
    for c in shown.chars() {
        let wide = Text::from(c.to_string()).width();
        if used + wide > width {
            lines.push(String::new());
            used = 0;
        }
        if let Some(line) = lines.last_mut() {
            line.push(c);
        }
        used += wide;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_selected_row_visible() {
        let draw = |_: usize, _: usize| Vec::new();
        let rows = Rows {
            count: 10,
            height: 2,
            draw: &draw,
        };
        let mut list = List::default();
        list.fit(8, &rows);
        assert_eq!((list.top, list.page), (0, 4));
        list.step(Step::Last, 10);
        list.fit(8, &rows);
        assert_eq!((list.at, list.top), (9, 6));
        list.step(Step::PageUp, 10);
        list.fit(8, &rows);
        assert_eq!((list.at, list.top), (5, 5));
        list.step(Step::First, 10);
        list.step(Step::Up, 10);
        list.fit(8, &rows);
        assert_eq!((list.at, list.top), (0, 0));
        // The list got shorter and the window larger.
        list.at = 9;
        list.fit(40, &Rows { count: 3, ..rows });
        assert_eq!((list.at, list.top), (2, 0));
    }

    #[test]
    fn an_empty_list_has_nothing_to_select() {
        let mut list = List::default();
        for step in [Step::Down, Step::PageDown, Step::Last, Step::Up] {
            list.step(step, 0);
            assert_eq!(list.at, 0);
        }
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
    fn puts_text_at_both_ends() {
        let both = |left: &str, width: usize| {
            let line = ends(&Text::from(left), Text::from("set"), width);
            Theme::plain().paint(&line)
        };
        assert_eq!(both("DATABASE_URL", 18), "DATABASE_URL   set");
        assert_eq!(both("A_VERY_LONG_NAME", 12), "A_VERY_… set");
    }

    #[test]
    fn breaks_text_without_losing_any() {
        assert_eq!(chunks("node app.js", 4), ["node", " app", ".js"]);
        assert_eq!(chunks("名前名", 4), ["名前", "名"]);
        assert_eq!(chunks("a\nb\u{1b}", 40), ["a⏎b\\u{1b}"]);
        assert_eq!(chunks("", 10), [""]);
    }
}
