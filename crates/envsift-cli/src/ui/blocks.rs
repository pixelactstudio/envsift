//! Blocks smaller than a table: label and value lists, trees, callouts and one-line helpers.

use super::text::{Text, Tone, accent, dim, strong};
use super::{Block, inset};

/// Cells of a [`bar`].
const BAR: usize = 20;

/// With less room than this next to its label, a value goes below it.
const ROOM: usize = 20;

/// Labels with their values, aligned:
///
/// ```text
/// Value  sk_l••••d20
/// From   .env:192
/// ```
#[derive(Debug, Clone, Default)]
#[must_use]
pub struct Pairs {
    rows: Vec<(Text, Text)>,
}

impl Pairs {
    /// An empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a dimmed label with its value. Long values wrap below themselves.
    pub fn row(&mut self, label: &str, value: impl Into<Text>) {
        self.entry(dim(label), value);
    }

    /// Adds a row whose left side is what matters, for example a command and what it does.
    pub fn entry(&mut self, key: impl Into<Text>, value: impl Into<Text>) {
        self.rows.push((key.into(), value.into()));
    }

    /// Whether there are no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

impl Block for Pairs {
    fn lines(&self, width: usize) -> Vec<Text> {
        let widest = self.rows.iter().map(|(key, _)| key.width()).max();
        let column = widest.unwrap_or(0) + 2;
        let mut lines = Vec::new();
        for (key, value) in &self.rows {
            if inset(width, column) < ROOM {
                let value = value.lines(inset(width, 2));
                lines.extend(key.lines(width));
                lines.extend(hang(&spaces(2), &spaces(2), value));
                continue;
            }
            let first = key.clone() + spaces(column - key.width());
            let value = value.lines(inset(width, column));
            lines.extend(hang(&first, &spaces(column), value));
        }
        lines
    }
}

/// A line behind its sign, for [`Page::item`](super::Page::item).
pub(super) struct Item {
    pub(super) sign: Text,
    pub(super) text: Text,
}

impl Block for Item {
    fn lines(&self, width: usize) -> Vec<Text> {
        let column = self.sign.width();
        let text = self.text.lines(inset(width, column));
        hang(&self.sign, &spaces(column), text)
    }
}

/// Things inside other things:
///
/// ```text
/// apps/web
/// ├─ .env.local:3 wins
/// └─ .env:12 overridden
/// ```
#[derive(Debug, Clone)]
#[must_use]
pub struct Tree {
    label: Text,
    children: Vec<Tree>,
}

impl Tree {
    /// A tree with only its top line.
    pub fn new(label: impl Into<Text>) -> Self {
        Self {
            label: label.into(),
            children: Vec::new(),
        }
    }

    /// Adds a branch below the top line.
    pub fn push(&mut self, child: Self) {
        self.children.push(child);
    }
}

impl Block for Tree {
    fn lines(&self, width: usize) -> Vec<Text> {
        let mut lines = self.label.lines(width);
        for (index, child) in self.children.iter().enumerate() {
            let last = index + 1 == self.children.len();
            let (first, rest) = if last {
                ("└─ ", "   ")
            } else {
                ("├─ ", "│  ")
            };
            let child = child.lines(inset(width, 3));
            lines.extend(hang(&dim(first), &dim(rest), child));
        }
        lines
    }
}

/// A message that must not be missed: a problem, a success, or an empty state
/// ([`Tone::Dim`]).
///
/// ```text
/// ┃ ✗ STRIPE_SECRET_KEY is in git history
/// ┃ Anyone who can read the repository can use it.
/// ┃ → envsift panic  see what to rotate
/// ```
#[derive(Debug, Clone)]
#[must_use]
pub struct Callout {
    tone: Tone,
    texts: Vec<Text>,
}

impl Callout {
    /// A callout with its title.
    pub fn new(tone: Tone, title: &str) -> Self {
        let title = match tone {
            Tone::Good | Tone::Warn | Tone::Bad => mark(tone) + " " + strong(title),
            _ => strong(title),
        };
        Self {
            tone,
            texts: vec![title],
        }
    }

    /// Adds a paragraph that says why it matters.
    pub fn detail(mut self, text: impl Into<Text>) -> Self {
        self.texts.push(text.into());
        self
    }

    /// Adds the command to run next and what it does.
    pub fn next_step(mut self, command: &str, what: &str) -> Self {
        self.texts.push(next_step(command, what));
        self
    }
}

impl Block for Callout {
    fn lines(&self, width: usize) -> Vec<Text> {
        let side = Text::toned(self.tone, "┃ ");
        let texts = self.texts.iter();
        let lines = texts.flat_map(|text| text.lines(inset(width, 2)));
        lines.map(|line| side.clone() + line).collect()
    }
}

/// A sign for a status, different for each meaning so that it works without color:
/// `✓` good, `!` warn, `✗` bad, `•` anything else.
pub fn mark(tone: Tone) -> Text {
    let sign = match tone {
        Tone::Good => "✓",
        Tone::Warn => "!",
        Tone::Bad => "✗",
        _ => "•",
    };
    Text::toned(tone, sign)
}

/// A meter of 20 cells for `part` of `whole`.
pub fn bar(part: usize, whole: usize, tone: Tone) -> Text {
    let full = (part.min(whole) * BAR).checked_div(whole).unwrap_or(0);
    Text::toned(tone, "█".repeat(full)) + dim("░".repeat(BAR - full))
}

/// A score from 0 to 100 as a meter and a number, green from 80 and red below 50.
pub fn score(value: u8) -> Text {
    let tone = match value {
        80.. => Tone::Good,
        50..=79 => Tone::Warn,
        _ => Tone::Bad,
    };
    let number = Text::toned(tone, value.to_string());
    bar(usize::from(value), 100, tone) + " " + number + dim("/100")
}

/// `and 12 more (add --all)`, for lists that were cut.
pub fn more(count: usize, how: &str) -> Text {
    dim(format!("and {count} more ({how})"))
}

/// The command to run next and what it does.
pub fn next_step(command: &str, what: &str) -> Text {
    let step = accent("→ ") + strong(command);
    if what.is_empty() {
        step
    } else {
        step + dim(format!("  {what}"))
    }
}

/// Puts `first` before the first line and `rest` before the others.
pub(crate) fn hang(first: &Text, rest: &Text, lines: Vec<Text>) -> Vec<Text> {
    let mut hung = Vec::with_capacity(lines.len());
    for (index, line) in lines.into_iter().enumerate() {
        let side = if index == 0 { first } else { rest };
        hung.push(side.clone() + line);
    }
    hung
}

pub(super) fn spaces(count: usize) -> Text {
    Text::from(" ".repeat(count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{Theme, UNLIMITED};

    fn plain(block: &dyn Block, width: usize) -> Vec<String> {
        let lines = block.lines(width).into_iter();
        lines
            .map(|line| Theme::plain().paint(&line.trim_end()))
            .collect()
    }

    #[test]
    fn aligns_labels_and_wraps_values() {
        let mut pairs = Pairs::new();
        pairs.row("Value", "sk_l••••d20");
        pairs.row("Read by", "one two three four five");
        assert_eq!(
            plain(&pairs, 29),
            [
                "Value    sk_l••••d20",
                "Read by  one two three four",
                "         five"
            ]
        );
        assert_eq!(
            plain(&pairs, 28),
            [
                "Value",
                "  sk_l••••d20",
                "Read by",
                "  one two three four five"
            ]
        );
        assert_eq!(plain(&pairs, UNLIMITED).len(), 2);
    }

    #[test]
    fn draws_nested_trees() {
        let mut first = Tree::new("a");
        first.push(Tree::new("deep down"));
        let mut tree = Tree::new("root");
        tree.push(first);
        tree.push(Tree::new("b"));
        let expected = ["root", "├─ a", "│  └─ deep", "│     down", "└─ b"];
        assert_eq!(plain(&tree, 11), expected);
    }

    #[test]
    fn callouts_say_what_to_do() {
        let callout = Callout::new(Tone::Warn, "SINK_API_KEY is not set")
            .detail("The app reads it at startup.")
            .next_step("envsift setup", "fill it in");
        let expected = [
            "┃ ! SINK_API_KEY is not set",
            "┃ The app reads it at startup.",
            "┃ → envsift setup  fill it in",
        ];
        assert_eq!(plain(&callout, 80), expected);
        let empty = Callout::new(Tone::Dim, "Nothing here");
        assert_eq!(plain(&empty, 80), ["┃ Nothing here"]);
    }

    #[test]
    fn keeps_wrapped_lines_below_the_text_of_an_item() {
        let item = Item {
            sign: "✗ ".into(),
            text: "one two three".into(),
        };
        assert_eq!(plain(&item, 9), ["✗ one two", "  three"]);
    }

    #[test]
    fn draws_scores() {
        let shown = |value| plain(&score(value), 80).concat();
        assert_eq!(shown(100), "████████████████████ 100/100");
        assert_eq!(shown(52), "██████████░░░░░░░░░░ 52/100");
        assert_eq!(shown(0), "░░░░░░░░░░░░░░░░░░░░ 0/100");
        assert_eq!(bar(1, 0, Tone::Good), bar(0, 1, Tone::Good));
    }
}
