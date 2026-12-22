//! Tables that fit the terminal.

use super::blocks::spaces;
use super::text::{Text, dim};
use super::{Block, UNLIMITED};

/// Columns between two columns.
const GAP: usize = 2;

/// A column that may be shortened keeps at least this much.
const LEAST: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    Whole,
    End,
    Path,
}

/// A column of a [`Table`] and what may happen to it on a narrow terminal. Without any of the
/// options the column is always shown whole.
#[derive(Debug, Clone)]
#[must_use]
pub struct Column {
    title: String,
    right: bool,
    optional: bool,
    fit: Fit,
}

impl Column {
    /// A column with its title. Leave all titles empty for a table without a header.
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            right: false,
            optional: false,
            fit: Fit::Whole,
        }
    }

    /// Aligns the column to the right, for numbers.
    pub fn right(mut self) -> Self {
        self.right = true;
        self
    }

    /// Lets the column lose the end of its text.
    pub fn shorten(mut self) -> Self {
        self.fit = Fit::End;
        self
    }

    /// Lets the column lose folders in the middle of its paths.
    pub fn path(mut self) -> Self {
        self.fit = Fit::Path;
        self
    }

    /// Lets the column be left out. The last optional column goes first.
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// The least width of the column when its widest text has `natural` columns.
    fn least(&self, natural: usize) -> usize {
        if self.fit == Fit::Whole {
            natural
        } else {
            natural.min(LEAST)
        }
    }
}

/// Rows with aligned columns that fit the terminal: columns are shortened first, then the
/// optional ones are left out. In a pipe everything is shown whole.
#[derive(Debug, Clone)]
#[must_use]
pub struct Table {
    columns: Vec<Column>,
    rows: Vec<Vec<Text>>,
    footer: Option<Text>,
}

impl Table {
    /// A table without rows. It prints nothing until there is one.
    pub fn new(columns: impl IntoIterator<Item = Column>) -> Self {
        Self {
            columns: columns.into_iter().collect(),
            rows: Vec::new(),
            footer: None,
        }
    }

    /// Adds a row with one text per column.
    pub fn row(&mut self, cells: impl IntoIterator<Item = Text>) {
        let cells = cells.into_iter().map(Text::single_line);
        self.rows.push(cells.collect());
    }

    /// Sets a line right below the rows, for example [`more`](super::more).
    pub fn footer(&mut self, text: impl Into<Text>) {
        self.footer = Some(text.into());
    }

    /// Whether there are no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The width of each column, `None` for columns that are left out.
    fn layout(&self, width: usize) -> Vec<Option<usize>> {
        let natural = |index: usize| {
            let cells = self.rows.iter().filter_map(|row| row.get(index));
            let title = Text::from(self.columns[index].title.as_str()).width();
            cells.map(Text::width).fold(title, usize::max)
        };
        let mut widths: Vec<usize> = (0..self.columns.len()).map(natural).collect();
        let least: Vec<usize> = self
            .columns
            .iter()
            .zip(&widths)
            .map(|(column, natural)| column.least(*natural))
            .collect();
        let mut shown: Vec<usize> = (0..self.columns.len()).collect();
        if width != UNLIMITED {
            // Leave columns out until the rest fits at its least width.
            while total(&shown, &least) > width {
                let optional = shown.iter().rposition(|&at| self.columns[at].optional);
                let Some(position) = optional else { break };
                shown.remove(position);
            }
            // Take the missing room from the widest column that may shrink, and from any
            // column when that is not enough.
            for floor in [least, vec![1; widths.len()]] {
                while total(&shown, &widths) > width {
                    let shrinking = shown.iter().filter(|&&at| widths[at] > floor[at]);
                    let Some(&widest) = shrinking.max_by_key(|&&at| widths[at]) else {
                        break;
                    };
                    widths[widest] -= 1;
                }
            }
        }
        let widths = widths.into_iter().enumerate();
        widths
            .map(|(at, width)| shown.contains(&at).then_some(width))
            .collect()
    }

    fn line<'a>(&self, cells: impl Iterator<Item = &'a Text>, layout: &[Option<usize>]) -> Text {
        let mut line = Text::new();
        for ((cell, column), width) in cells.zip(&self.columns).zip(layout) {
            let Some(width) = *width else { continue };
            if !line.is_empty() {
                line += spaces(GAP);
            }
            let cell = match column.fit {
                Fit::Path => cell.shorten_path(width),
                Fit::Whole | Fit::End => cell.shorten(width),
            };
            let padding = spaces(width.saturating_sub(cell.width()));
            line += if column.right {
                padding + cell
            } else {
                cell + padding
            };
        }
        line.trim_end()
    }
}

/// The width of the shown columns with the gaps between them.
fn total(shown: &[usize], widths: &[usize]) -> usize {
    let gaps = shown.len().saturating_sub(1) * GAP;
    shown.iter().map(|&at| widths[at]).sum::<usize>() + gaps
}

impl Block for Table {
    fn lines(&self, width: usize) -> Vec<Text> {
        if self.is_empty() {
            return Vec::new();
        }
        let layout = self.layout(width);
        let mut lines = Vec::new();
        if self.columns.iter().any(|column| !column.title.is_empty()) {
            let columns = self.columns.iter();
            let titles: Vec<Text> = columns.map(|column| dim(&column.title)).collect();
            lines.push(self.line(titles.iter(), &layout));
        }
        for row in &self.rows {
            lines.push(self.line(row.iter(), &layout));
        }
        if let Some(footer) = &self.footer {
            lines.extend(footer.lines(width));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{Theme, strong};

    fn table() -> Table {
        let mut table = Table::new([
            Column::new("Variable"),
            Column::new("Where").optional(),
            Column::new("Uses").right().optional(),
            Column::new("First seen").path(),
        ]);
        table.row([
            strong("DATABASE_URL"),
            Text::from("server"),
            Text::from(12),
            Text::from("packages/db/src/client.ts:4"),
        ]);
        table.row([strong("PORT"), Text::new(), Text::from(1), "a.js:1".into()]);
        table
    }

    fn plain(table: &Table, width: usize) -> Vec<String> {
        let lines = table.lines(width).into_iter();
        lines.map(|line| Theme::plain().paint(&line)).collect()
    }

    #[test]
    fn shows_everything_in_a_pipe() {
        let expected = [
            "Variable      Where   Uses  First seen",
            "DATABASE_URL  server    12  packages/db/src/client.ts:4",
            "PORT                     1  a.js:1",
        ];
        assert_eq!(plain(&table(), UNLIMITED), expected);
        assert_eq!(plain(&table(), 55), expected);
    }

    #[test]
    fn shortens_paths_before_leaving_columns_out() {
        let expected = [
            "Variable      Where   Uses  First seen",
            "DATABASE_URL  server    12  …/client.ts:4",
            "PORT                     1  a.js:1",
        ];
        assert_eq!(plain(&table(), 42), expected);
    }

    #[test]
    fn leaves_out_the_last_optional_column_first() {
        let lines = plain(&table(), 38);
        assert_eq!(lines[0], "Variable      Where   First seen");
        assert_eq!(lines[1], "DATABASE_URL  server  …/client.ts:4");
        let lines = plain(&table(), 30);
        assert_eq!(lines[0], "Variable      First seen");
        assert_eq!(lines[1], "DATABASE_URL  …/client.ts:4");
    }

    #[test]
    fn cuts_even_whole_columns_when_nothing_else_helps() {
        for width in 5..30 {
            for line in table().lines(width) {
                assert!(line.width() <= width, "{width}: {line:?}");
            }
        }
    }

    #[test]
    fn aligns_wide_characters() {
        let mut table = Table::new([Column::new(""), Column::new("")]);
        table.row(["名前".into(), "x".into()]);
        table.row(["ab".into(), "two\nlines".into()]);
        assert_eq!(plain(&table, 80), ["名前  x", "ab    two lines"]);
    }

    #[test]
    fn prints_nothing_without_rows() {
        let mut table = Table::new([Column::new("Variable")]);
        table.footer("and 2 more");
        assert!(table.lines(80).is_empty());
    }
}
