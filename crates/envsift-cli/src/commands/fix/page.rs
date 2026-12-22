//! A change as people see it before they say yes.

use super::Fix;
use crate::ui::{Page, Text, bad, dim, good, marked, more, warn};

/// Changed lines shown for one change.
const LINES: usize = 40;

/// The change with its lines and what to know about it.
pub fn page(fix: &Fix) -> Page {
    let mut page = Page::new();
    let note = if fix.is_safe { "only adds names" } else { "" };
    page.section(&fix.title, note);
    for change in fix.changes.iter().take(LINES) {
        let line = || dim(format!("{:>4} ", change.line));
        if let Some(before) = &change.before {
            page.line(line() + bad("- ") + Text::from(before));
        }
        if let Some(after) = &change.after {
            page.line(line() + good("+ ") + Text::from(after));
        }
    }
    let left = fix.changes.len().saturating_sub(LINES);
    if left > 0 {
        page.line(more(left, "add --json"));
    }
    if let Some(command) = &fix.command {
        page.line(dim("   $ ") + Text::from(command));
    }
    if let Some(warning) = &fix.warning {
        page.line(warn("! ") + marked(warning));
    }
    page.end_section();
    page
}
