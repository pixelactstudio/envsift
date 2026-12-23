//! The look of EnvSift: every command prints through this module.
//!
//! # Usage
//!
//! A command collects data first and then describes it as a [`Page`]. The page knows the
//! terminal's width and colors; the command does not.
//!
//! ```
//! use envsift_cli::ui::{Callout, Column, Page, Table, Text, Tone, badge, dim, plural, strong};
//!
//! fn page(names: &[(&str, usize)]) -> Page {
//!     let mut page = Page::new();
//!     if names.is_empty() {
//!         page.add(Callout::new(Tone::Dim, "No variables found").detail("Looked at 12 files."));
//!         return page;
//!     }
//!     let mut table = Table::new([
//!         Column::new("Variable"),
//!         Column::new("Uses").right().optional(),
//!         Column::new("First seen").path(),
//!     ]);
//!     for (name, uses) in names {
//!         table.row([strong(name), Text::from(*uses), dim("src/config/env.ts:3")]);
//!     }
//!     page.section("Needs attention", &plural(names.len(), "variable"));
//!     page.add(table);
//!     page.line(badge(Tone::Bad, "live") + " key in a development file");
//!     page
//! }
//!
//! assert!(page(&[("PORT", 2)]).to_plain(80).contains("PORT"));
//! ```
//!
//! Then `ctx.output.page(&page)` prints it. Test the page, not the process:
//! `page.to_plain(80)` is the output without color at 80 columns.
//!
//! | Need | Use |
//! | --- | --- |
//! | Words with meaning | [`strong`], [`dim`], [`good`], [`warn`], [`bad`], [`info`], [`accent`], joined with `+` |
//! | A message with `` `code` `` in it | [`marked`] |
//! | Status sign, chip, score, meter | [`mark`], [`badge`], [`score`], [`bar`] |
//! | `file:line` that opens on click, web link | [`location`], [`link`] |
//! | Columns, the name first | [`Table`] with [`Column`] |
//! | Label and value | [`Pairs`] |
//! | What contains or overrides what | [`Tree`] |
//! | A problem, a success or an empty state | [`Callout`], with the next step |
//! | "and 12 more" | [`more`], for example as [`Table::footer`] |
//! | A command to run next | [`next_step`], or `ctx.output.next_step` after the page |
//! | Something slow | [`Spinner`] |
//! | Questions | [`prompt`] |
//! | An error | `CliError::failed(..).why(..).next_step(..)`; it is printed for you, as JSON too |
//!
//! # Rules
//!
//! - Data goes to stdout ([`Page`], JSON). Notes, warnings and hints go to stderr.
//! - The most important thing comes first, and every problem ends with the next step.
//! - Color repeats what the words say. Without color a badge reads `[live]` and a mark is a
//!   different sign for each meaning.
//! - Where only ASCII arrives, [`Theme`] replaces the signs and lines of this module. A new one
//!   needs a place in its table.
//! - Piped output is never shortened or wrapped, unless `COLUMNS` is set.
//! - Text from a repository is safe to pass in: control and invisible characters are shown
//!   escaped.

mod blocks;
pub mod input;
pub mod prompt;
mod spinner;
mod table;
mod text;
mod theme;

use std::io::{self, IsTerminal};

use terminal_size::{Width, terminal_size_of};

pub(crate) use self::blocks::hang;
pub use self::blocks::{Callout, Pairs, Tree, bar, mark, more, next_step, score};
pub use self::spinner::Spinner;
pub(crate) use self::spinner::clear_line;
pub use self::table::{Column, Table};
pub(crate) use self::text::escape;
pub use self::text::{
    Text, Tone, accent, bad, badge, dim, good, info, link, location, marked, strong, warn,
};
pub use self::theme::Theme;
pub(crate) use self::theme::ascii;
use crate::config::process_env;

/// The width of output that is not limited, such as a pipe.
pub const UNLIMITED: usize = usize::MAX;

/// Narrower terminals are laid out as if they had this many columns.
const NARROWEST: usize = 20;

/// Width of a terminal that does not report one.
const USUAL: usize = 80;

/// Something that takes one or more lines on a [`Page`].
pub trait Block {
    /// The lines at `width` columns.
    fn lines(&self, width: usize) -> Vec<Text>;
}

/// What a [`Page`] ended with, to know whether a blank line comes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    Nothing,
    Heading,
    Line,
    Block,
}

struct Part {
    space: bool,
    indent: usize,
    block: Box<dyn Block>,
}

/// Everything a command prints, as blocks with even spacing.
pub struct Page {
    parts: Vec<Part>,
    indent: usize,
    last: Last,
}

impl Default for Page {
    fn default() -> Self {
        Self::new()
    }
}

impl Page {
    /// An empty page.
    pub fn new() -> Self {
        Self {
            parts: Vec::new(),
            indent: 0,
            last: Last::Nothing,
        }
    }

    /// Starts a section. What follows is indented below it. `note` is shown dimmed next to the
    /// title, for example a count; pass `""` for none.
    pub fn section(&mut self, title: &str, note: &str) {
        let mut heading = accent(title);
        if !note.is_empty() {
            heading += dim(format!("  {note}"));
        }
        self.indent = 0;
        self.push(self.last != Last::Nothing, heading);
        self.indent = 2;
        self.last = Last::Heading;
    }

    /// Ends the section, so that what follows is not indented.
    pub fn end_section(&mut self) {
        self.indent = 0;
        self.last = Last::Block;
    }

    /// Adds a block, with a blank line before it unless it comes first.
    pub fn add(&mut self, block: impl Block + 'static) {
        self.push(matches!(self.last, Last::Line | Last::Block), block);
        self.last = Last::Block;
    }

    /// Adds a line of text. Lines that follow each other are not separated.
    pub fn line(&mut self, text: impl Into<Text>) {
        self.push(self.last == Last::Block, text.into());
        self.last = Last::Line;
    }

    /// Adds a line behind a sign such as `✗ `, like [`line`](Self::line): what wraps stays below
    /// the text, not below the sign.
    pub fn item(&mut self, sign: impl Into<Text>, text: impl Into<Text>) {
        let block = blocks::Item {
            sign: sign.into(),
            text: text.into(),
        };
        self.push(self.last == Last::Block, block);
        self.last = Last::Line;
    }

    /// Whether nothing was added.
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// The lines of the page at this width.
    pub fn lines(&self, width: usize) -> Vec<Text> {
        let mut all = Vec::new();
        for part in &self.parts {
            let lines = part.block.lines(inset(width, part.indent));
            if part.space && !lines.is_empty() && !all.is_empty() {
                all.push(Text::new());
            }
            for line in lines {
                let line = line.trim_end();
                all.push(if line.is_empty() {
                    line
                } else {
                    Text::from(" ".repeat(part.indent)) + line
                });
            }
        }
        all
    }

    /// The page for a theme and width.
    pub fn render(&self, theme: Theme, width: usize) -> String {
        let mut rendered = String::new();
        for line in self.lines(width) {
            rendered.push_str(&theme.paint(&line));
            rendered.push('\n');
        }
        rendered
    }

    /// The page without color, for tests.
    pub fn to_plain(&self, width: usize) -> String {
        self.render(Theme::plain(), width)
    }

    fn push(&mut self, space: bool, block: impl Block + 'static) {
        self.parts.push(Part {
            space,
            indent: self.indent,
            block: Box::new(block),
        });
    }
}

/// `1 file`, `2 files`.
pub fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Columns for stdout: the terminal's width, else `COLUMNS`, else [`UNLIMITED`].
pub fn stdout_width() -> usize {
    let stream = io::stdout();
    let size = terminal_size_of(&stream);
    columns(stream.is_terminal(), size, process_env("COLUMNS"))
}

/// Columns for stderr, like [`stdout_width`].
pub fn stderr_width() -> usize {
    let stream = io::stderr();
    let size = terminal_size_of(&stream);
    columns(stream.is_terminal(), size, process_env("COLUMNS"))
}

fn columns(
    terminal: bool,
    size: Option<(Width, terminal_size::Height)>,
    variable: Option<String>,
) -> usize {
    let measured = size.map(|(Width(width), _)| usize::from(width));
    let asked = variable.and_then(|value| value.trim().parse().ok());
    let fallback = if terminal { USUAL } else { UNLIMITED };
    let width = measured.or(asked).filter(|width| *width > 0);
    width.unwrap_or(fallback).max(NARROWEST)
}

/// What is left of `width` after `columns` are taken.
pub(crate) fn inset(width: usize, columns: usize) -> usize {
    if width == UNLIMITED {
        UNLIMITED
    } else {
        width.saturating_sub(columns).max(1)
    }
}

#[cfg(test)]
mod tests {
    use terminal_size::Height;

    use super::*;

    #[test]
    fn pluralises() {
        assert_eq!(plural(1, "file"), "1 file");
        assert_eq!(plural(0, "file"), "0 files");
    }

    #[test]
    fn spaces_blocks_evenly() {
        let mut page = Page::new();
        page.line("first");
        page.line("second");
        page.section("Apps", "2");
        page.line("web");
        page.add(Table::new([Column::new("Empty")]));
        page.add(strong("api"));
        page.end_section();
        page.line("last");
        let expected = "first\nsecond\n\nApps  2\n  web\n\n  api\n\nlast\n";
        assert_eq!(page.to_plain(80), expected);
        assert!(Page::new().is_empty());
        assert_eq!(Page::new().to_plain(80), "");
    }

    #[test]
    fn finds_the_width() {
        let size = |width| Some((Width(width), Height(24)));
        let asked = || Some("60".to_owned());
        assert_eq!(columns(true, size(120), asked()), 120);
        assert_eq!(columns(true, None, None), USUAL);
        assert_eq!(columns(false, None, asked()), 60);
        assert_eq!(columns(false, None, None), UNLIMITED);
        assert_eq!(columns(false, None, Some("no".to_owned())), UNLIMITED);
        assert_eq!(columns(true, size(5), None), NARROWEST);
    }

    /// Every kind of block, to see changes to the look in one place.
    fn gallery() -> Page {
        let mut page = Page::new();
        page.add(
            Callout::new(Tone::Bad, "STRIPE_SECRET_KEY is in git history")
                .detail(
                    "Anyone who can read the repository can use it. Rotate it first, then \
                     remove the file from history.",
                )
                .next_step("envsift panic", "see what to rotate"),
        );
        page.section("Needs attention", "3 variables");
        let mut table = Table::new([
            Column::new("Variable"),
            Column::new("Where").shorten().optional(),
            Column::new("Uses").right().optional(),
            Column::new("First seen").path(),
        ]);
        table.row([
            strong("STRIPE_SECRET_KEY"),
            Text::from("server") + ", " + info("client"),
            Text::from(18),
            Text::from("packages/app-store/stripepayment/lib/server.ts:31"),
        ]);
        table.row([
            strong("DATABASE_URL"),
            Text::from("server"),
            Text::from(4),
            Text::from("packages/prisma/index.ts:7"),
        ]);
        table.footer(more(12, "add --all"));
        page.add(table);
        page.section("STRIPE_SECRET_KEY", "");
        let mut pairs = Pairs::new();
        pairs.row(
            "Value",
            Text::from("sk_l••••d20 ") + badge(Tone::Bad, "live"),
        );
        pairs.row(
            "Read",
            "18 places, for example packages/app-store/stripepayment/lib/server.ts",
        );
        pairs.row("Health", score(82));
        page.add(pairs);
        let mut tree = Tree::new(strong("apps/web"));
        let mut local = Tree::new(Text::from(".env.local:3 ") + good("wins"));
        local.push(Tree::new(dim("linked to ../../.env")));
        tree.push(local);
        tree.push(Tree::new(dim(".env:12 overridden")));
        page.add(tree);
        page
    }

    #[test]
    fn gallery_at_60_columns() {
        insta::assert_snapshot!(gallery().to_plain(60));
    }

    #[test]
    fn gallery_at_80_columns() {
        insta::assert_snapshot!(gallery().to_plain(80));
    }

    #[test]
    fn gallery_at_120_columns() {
        insta::assert_snapshot!(gallery().to_plain(120));
    }

    #[test]
    fn no_line_is_wider_than_the_terminal() {
        for width in [60, 80, 120] {
            for line in gallery().to_plain(width).lines() {
                assert!(Text::from(line).width() <= width, "{width}: {line}");
            }
        }
    }
}
