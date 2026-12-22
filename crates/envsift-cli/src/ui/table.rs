//! Tables that fit the terminal.

use std::cmp::Reverse;

use super::Block;
use super::blocks::spaces;
use super::text::{Text, dim};

/// Columns between two columns.
const GAP: usize = 2;

/// The least width of a column that may be shortened.
const LEAST: usize = 14;

/// The least width of names and paths, which say little in less.
const LEAST_NAME: usize = 24;

/// A name on a line of its own costs this many shortened cells.
const OWN_LINE: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    Whole,
    End,
    Path,
}

/// A column of a [`Table`] and what may happen to it on a narrow terminal. Without any of the
/// options the column is shown whole.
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
}

/// Rows with aligned columns that fit the terminal. A few long cells do not take the room of all
/// others: widths are chosen so that as few cells as possible are shortened. When there is still
/// too little room, optional columns are left out. In a pipe everything is shown whole.
///
/// The first column names the row. A long name gets a line of its own instead of being cut, so
/// that it can be read and copied.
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

    /// Whether the first column holds names that are never cut.
    fn has_names(&self) -> bool {
        self.columns.first().is_some_and(|it| it.fit == Fit::Whole)
    }

    /// The width of each column, `None` for columns that are left out.
    fn layout(&self, width: usize) -> Vec<Option<usize>> {
        let titles = self.columns.iter().map(|column| dim(&column.title).width());
        let titles: Vec<usize> = titles.collect();
        let rows = self.rows.iter().map(|row| row.iter().map(Text::width));
        let rows: Vec<Vec<usize>> = rows.map(Iterator::collect).collect();
        let mut widths = titles.clone();
        for row in &rows {
            for (widest, cell) in widths.iter_mut().zip(row) {
                *widest = (*widest).max(*cell);
            }
        }
        let mut shown: Vec<usize> = (0..self.columns.len()).collect();
        if total(&shown, &widths) > width {
            let natural = widths.clone();
            // How many cells of each column have exactly a certain width: the ones that are
            // shortened when the column becomes narrower than that.
            let mut cells: Vec<Vec<usize>> = widths.iter().map(|it| vec![0; it + 1]).collect();
            for row in &rows {
                for (counts, cell) in cells.iter_mut().zip(row) {
                    counts[*cell] += 1;
                }
            }
            let least: Vec<usize> = (0..widths.len())
                .map(|at| {
                    let enough = match self.columns[at].fit {
                        Fit::Whole if at > 0 => widths[at],
                        Fit::Whole | Fit::Path => LEAST_NAME,
                        Fit::End => LEAST,
                    };
                    widths[at].min(enough).max(titles[at])
                })
                .collect();
            while total(&shown, &least) > width {
                let optional = shown.iter().rposition(|&at| self.columns[at].optional);
                let Some(position) = optional else { break };
                shown.remove(position);
            }
            // Take the missing room where it costs least, and below the least widths only when
            // that is not enough.
            let cost = |at: usize, width: usize| {
                let price = if at == 0 && self.has_names() {
                    OWN_LINE
                } else {
                    1
                };
                (cells[at][width] * price, Reverse(width), Reverse(at))
            };
            for floor in [least, vec![1; widths.len()]] {
                while total(&shown, &widths) > width {
                    let shrinking = shown.iter().filter(|&&at| widths[at] > floor[at]);
                    let Some(&cheapest) = shrinking.min_by_key(|&&at| cost(at, widths[at])) else {
                        break;
                    };
                    widths[cheapest] -= 1;
                }
            }
            // Names with a line of their own need no room in the column. The others get it back.
            while self.has_names() && widths[0] > titles[0] && cells[0][widths[0]] == 0 {
                widths[0] -= 1;
            }
            for &at in shown.iter().rev().filter(|&&at| at > 0) {
                let room = width.saturating_sub(total(&shown, &widths));
                widths[at] = natural[at].min(widths[at] + room);
            }
        }
        let widths = widths.into_iter().enumerate();
        widths
            .map(|(at, width)| shown.contains(&at).then_some(width))
            .collect()
    }

    /// A row as one line, or two when its name does not fit the first column.
    fn lines_of(&self, cells: &[Text], layout: &[Option<usize>], width: usize) -> Vec<Text> {
        let mut lines = Vec::new();
        let mut line = Text::new();
        let mut gap = 0;
        for (at, (cell, column)) in cells.iter().zip(&self.columns).enumerate() {
            let Some(room) = layout[at] else { continue };
            line += spaces(gap);
            gap = GAP;
            if at == 0 && self.has_names() && cell.width() > room {
                lines.push(cell.shorten(width));
                line += spaces(room);
                continue;
            }
            let cell = match column.fit {
                Fit::Path => cell.shorten_path(room),
                Fit::Whole | Fit::End => cell.shorten(room),
            };
            let padding = spaces(room.saturating_sub(cell.width()));
            line += if column.right {
                padding + cell
            } else {
                cell + padding
            };
        }
        let line = line.trim_end();
        if lines.is_empty() || !line.is_empty() {
            lines.push(line);
        }
        lines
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
            lines.extend(self.lines_of(&titles, &layout, width));
        }
        for row in &self.rows {
            lines.extend(self.lines_of(row, &layout, width));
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
    use crate::ui::{Theme, UNLIMITED, strong};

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
            "DATABASE_URL  server    12  packages/…/client.ts:4",
            "PORT                     1  a.js:1",
        ];
        assert_eq!(plain(&table(), 52), expected);
    }

    #[test]
    fn leaves_out_the_last_optional_column_first() {
        let lines = plain(&table(), 50);
        assert_eq!(lines[0], "Variable      Where   First seen");
        assert_eq!(
            lines[1],
            "DATABASE_URL  server  packages/db/src/client.ts:4"
        );
        let lines = plain(&table(), 42);
        assert_eq!(lines[0], "Variable      First seen");
        assert_eq!(lines[1], "DATABASE_URL  packages/db/src/client.ts:4");
    }

    fn table_with_a_long_name() -> Table {
        let mut table = table();
        table.row([
            strong("NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY_FOR_TESTS"),
            Text::from("client"),
            Text::from(3),
            Text::from("src/pay.ts:9"),
        ]);
        table
    }

    #[test]
    fn one_long_name_does_not_squeeze_the_other_rows() {
        let expected = [
            "Variable      Where   Uses  First seen",
            "DATABASE_URL  server    12  packages/db/src/client.ts:4",
            "PORT                     1  a.js:1",
            "NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY_FOR_TESTS",
            "              client     3  src/pay.ts:9",
        ];
        assert_eq!(plain(&table_with_a_long_name(), 80), expected);
    }

    #[test]
    fn no_line_is_wider_than_asked() {
        for width in 5..90 {
            for table in [table(), table_with_a_long_name()] {
                for line in table.lines(width) {
                    assert!(line.width() <= width, "{width}: {line:?}");
                }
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
        assert_eq!(table.lines(80).len(), 0);
    }
}
