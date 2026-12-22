//! What `check` prints in a terminal.

use std::path::Path;

use super::{CheckOutcome, TURBO};
use crate::commands::scan::not_read;
use crate::ui::{
    Callout, Column, Page, Table, Text, Tone, bad, dim, location, mark, marked, more, plural,
    strong, warn,
};

/// Names of a platform that are listed before the rest is counted.
const NAMES: usize = 12;

pub(super) fn page(outcome: &CheckOutcome, root: &Path) -> Page {
    let mut page = Page::new();
    variables(outcome, root, &mut page);
    turbo(outcome, &mut page);
    if !outcome.stale.is_empty() {
        let count = plural(outcome.stale.len(), "name");
        let title = format!("{count} in an example file without a reader");
        page.add(Callout::new(Tone::Warn, &title).detail(
            "This change removed the last code that reads them, or added them without any. \
             Remove the lines if nothing outside the project needs them.",
        ));
        let mut table = Table::new([Column::new("Variable"), Column::new("Listed in").path()]);
        for name in &outcome.stale {
            let place = location(root, &name.place.file, name.place.line);
            table.row([strong(&name.name), place]);
        }
        page.add(table);
    }
    platforms(outcome, &mut page);
    if !outcome.unreadable.is_empty() {
        page.add(not_read(&outcome.unreadable));
    }
    let files = plural(outcome.changed_files, "changed file");
    let scope = match &outcome.app {
        Some(app) => format!(" of {app}"),
        None => String::new(),
    };
    page.add(dim(format!(
        "Compared {files}{scope} with {} ({}).",
        outcome.base_ref, outcome.base
    )));
    page
}

fn variables(outcome: &CheckOutcome, root: &Path, page: &mut Page) {
    let missing = outcome.missing();
    let others = outcome.variables.len() - missing.len();
    if missing.is_empty() {
        let title = match others {
            0 => "No new variables".to_owned(),
            count => format!("{}, none is missing", plural(count, "new variable")),
        };
        page.add(Callout::new(Tone::Good, &title));
        return;
    }
    let title = match missing.len() {
        1 => "1 new variable is in no example file".to_owned(),
        count => format!("{count} new variables are in no example file"),
    };
    page.add(
        Callout::new(Tone::Bad, &title)
            .detail("Add them with a safe placeholder, so that the next person knows to set them."),
    );
    let mut table = Table::new([
        Column::new("Variable"),
        Column::new("Add to").path(),
        Column::new("First read").path(),
        Column::new("Where").optional(),
        Column::new("").optional(),
    ]);
    for variable in missing {
        let example = match &variable.example {
            Some(example) => Text::from(example),
            None => warn(format!("a new {}", outcome.example)),
        };
        let required = if variable.required {
            bad("needed to start")
        } else {
            Text::new()
        };
        table.row([
            strong(&variable.name),
            example,
            location(root, &variable.file, variable.line),
            Text::from(variable.context),
            required,
        ]);
    }
    if others > 0 {
        let count = plural(others, "new variable");
        table.footer(dim(format!(
            "{count} more in an example file already, or optional"
        )));
    }
    page.add(table);
}

/// New variables that Turborepo does not know.
fn turbo(outcome: &CheckOutcome, page: &mut Page) {
    let variables = outcome.not_in_turbo();
    if variables.is_empty() {
        return;
    }
    let count = plural(variables.len(), "new variable");
    let title = format!("{count} missing in turbo.json");
    page.add(Callout::new(Tone::Warn, &title).detail(marked(TURBO)));
    let mut table = Table::new([Column::new("Variable"), Column::new("Read by").shorten()]);
    for variable in variables {
        let apps = variable.not_in_turbo.join(", ");
        table.row([strong(&variable.name), Text::from(apps)]);
    }
    page.add(table);
}

fn platforms(outcome: &CheckOutcome, page: &mut Page) {
    if outcome.drift.is_empty() && outcome.drift_errors.is_empty() {
        return;
    }
    page.section("Platforms", "");
    for drift in &outcome.drift {
        if !drift.has_drift() {
            page.line(mark(Tone::Good) + format!(" {} matches", drift.label()));
            continue;
        }
        page.line(mark(Tone::Bad) + " " + strong(drift.label()));
        for (what, names) in [("missing", &drift.missing), ("only there", &drift.extra)] {
            if !names.is_empty() {
                let listed: Vec<&str> = names.iter().take(NAMES).map(String::as_str).collect();
                let mut line = dim(format!("  {what}: ")) + listed.join(", ");
                if names.len() > NAMES {
                    line += " ";
                    line += more(names.len() - NAMES, "see `envsift drift`");
                }
                page.line(line);
            }
        }
    }
    for error in &outcome.drift_errors {
        page.line(mark(Tone::Warn) + " " + marked(error));
    }
    for note in &outcome.drift_notes {
        page.line(mark(Tone::Info) + " " + dim(note));
    }
    page.end_section();
}
