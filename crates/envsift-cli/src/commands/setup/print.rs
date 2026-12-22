//! What `envsift setup` prints, and the same result as JSON. Names and sources only: a value is
//! shown when [`Entry::shown`](super::plan::Entry::shown) says that everybody may read it.

use std::collections::{BTreeMap, BTreeSet};

use envsift_core::quote::quote_name;
use envsift_core::schema::service_word;
use serde::Serialize;

use super::plan::{Entry, Plan, Proposal, Source, State, docs_for};
use super::probe::{Check, Status};
use super::session::{Session, groups};
use crate::error::{Advice, CliError};
use crate::output::Output;
use crate::ui::{Column, Page, Table, Text, Tone, dim, link, mark, next_step, plural, strong};

/// Up to this many names or values are listed; more are counted by group or source.
const MAX_LISTED: usize = 12;

/// Names in a line that counts values by source.
const MAX_NAMES: usize = 3;

/// Result of one run, as `--json` prints it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupReport {
    /// The app, when `--app` or `--all` picked it.
    #[serde(skip_serializing_if = "Option::is_none")]
    app: Option<String>,
    /// The example file. `None` when there is none.
    example: Option<String>,
    /// The file to write.
    file: String,
    /// Whether this only shows what would happen.
    dry_run: bool,
    /// Whether the file was changed.
    written: bool,
    /// Values written, or that would be written.
    filled: Vec<Filled>,
    /// Variables that had a value already.
    kept: Vec<String>,
    /// The files that have these values: the one to write, then the strongest first.
    kept_in: Vec<String>,
    /// How many of them are not in the file to write.
    #[serde(skip)]
    elsewhere: usize,
    /// Variables the app needs that have no value yet.
    missing: Vec<Missing>,
    /// Variables left blank that nothing says the app needs.
    skipped: Vec<String>,
    /// Variables with a value from the example that only stands in for a key of one's own.
    stand_ins: Vec<String>,
    /// Variables that the code reads and that no example file has.
    unlisted: Vec<String>,
    gitignore_updated: bool,
    /// Results of `--check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    checks: Option<Vec<Check>>,
    /// Why nothing could be written.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Refusal>,
}

#[derive(Serialize)]
struct Refusal {
    kind: &'static str,
    message: String,
    why: Option<String>,
    next: Option<String>,
}

#[derive(Serialize)]
struct Filled {
    name: String,
    source: String,
}

#[derive(Serialize)]
struct Missing {
    name: String,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    section: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    docs: Option<String>,
}

impl SetupReport {
    /// Sums up a session. A dry run counts every value that is ready as filled.
    pub fn new(
        session: &Session<'_>,
        plan: &Plan,
        checks: Option<Vec<Check>>,
        dry_run: bool,
    ) -> Self {
        let mut report = Self {
            app: plan.app.clone(),
            example: (!plan.is_from_code).then(|| plan.example.clone()),
            file: plan.file.clone(),
            dry_run,
            written: !session.filled.is_empty(),
            filled: Vec::new(),
            kept: Vec::new(),
            kept_in: Vec::new(),
            elsewhere: 0,
            missing: Vec::new(),
            skipped: Vec::new(),
            stand_ins: Vec::new(),
            unlisted: plan.unlisted.clone(),
            gitignore_updated: session.gitignore_updated,
            checks,
            error: None,
        };
        let mut holders: BTreeSet<&str> = BTreeSet::new();
        for (at, entry) in plan.entries.iter().enumerate() {
            let name = entry.item.name.clone();
            let would_fill = entry
                .proposal
                .as_ref()
                .filter(|_| dry_run && entry.is_ready());
            if let Some(proposal) = session.filled.get(&at).or(would_fill) {
                if entry.is_stand_in && proposal.source == Source::Default {
                    report.stand_ins.push(name.clone());
                }
                let source = proposal.source.label();
                report.filled.push(Filled { name, source });
                continue;
            }
            if session.found.contains_key(&at) {
                holders.insert(&plan.file);
                report.kept.push(name);
                continue;
            }
            match &entry.state {
                State::Set(file) => {
                    holders.insert(file);
                    report.elsewhere += usize::from(*file != plan.file);
                    if entry.is_stand_in {
                        report.stand_ins.push(name.clone());
                    }
                    report.kept.push(name);
                }
                State::Needed(reason) | State::Ready(reason) => report.missing.push(Missing {
                    name,
                    reason: reason.clone(),
                    section: entry.item.section.clone(),
                    docs: docs_for(&entry.item).map(str::to_owned),
                }),
                State::Optional => report.skipped.push(name),
            }
        }
        let others = plan.files.iter().filter(|file| **file != plan.file);
        let files = std::iter::once(&plan.file).chain(others);
        let files = files.filter(|file| holders.contains(file.as_str()));
        report.kept_in = files.cloned().collect();
        report
    }

    /// The report of a run that `error` stopped before it wrote anything.
    pub fn stopped_by(session: &Session<'_>, plan: &Plan, error: &CliError) -> Self {
        let Advice { why, next, .. } = error.advice();
        Self {
            error: Some(Refusal {
                kind: error.kind(),
                message: error.message(),
                why,
                next,
            }),
            ..Self::new(session, plan, None, false)
        }
    }

    /// Whether the user still has something to do.
    pub fn has_problems(&self) -> bool {
        if self.error.is_some() {
            return true;
        }
        let silent = |check: &Check| check.status == Status::Silent;
        let unreachable = self.checks.iter().flatten().any(silent);
        !self.dry_run && (!self.missing.is_empty() || unreachable)
    }

    /// The report for people.
    pub fn page(&self, plan: &Plan, session: &Session<'_>) -> Page {
        let mut page = Page::new();
        let written = plural(self.filled.len(), "value");
        let elsewhere = self.elsewhere(plan);
        if self.dry_run && self.filled.is_empty() {
            page.line(format!("Nothing to write to {}.", self.file));
        } else if self.dry_run {
            page.section(&format!("Would write to {}", self.file), &written);
            page.add(overview(plan, &plan.positions(Entry::is_ready)));
            if self.filled.len() > MAX_LISTED {
                let how = "--json names all of them, --only <NAME> shows single values.";
                page.line(dim(how));
            }
            page.end_section();
        } else if self.nothing_done(session) {
            page.line(format!("Nothing written to {}.", self.file));
            self.add_checks(&mut page);
            return page;
        } else if self.written {
            let sources = by_source(session.filled.values());
            page.line(
                mark(Tone::Good)
                    + format!(" Wrote {written} to {}", self.file)
                    + dim(format!("  {sources}")),
            );
        } else if self.missing.is_empty() && self.kept.is_empty() {
            page.line(format!("Nothing to write to {}.", self.file));
        } else if self.missing.is_empty() && elsewhere.is_none() {
            let files = holding(&self.kept_in);
            page.line(
                mark(Tone::Good)
                    + format!(" {files} every value the app needs")
                    + dim(format!("  {} set", self.kept.len())),
            );
        }
        if let Some(elsewhere) = elsewhere {
            page.line(elsewhere);
        }
        self.add_missing(&mut page);
        self.add_stand_ins(&mut page);
        self.add_skipped(&mut page, plan, session);
        self.add_checks(&mut page);
        page
    }

    /// The files with values that are not in the file that the person named.
    fn other_files(&self, plan: &Plan) -> Vec<String> {
        let others = self.kept_in.iter().filter(|file| **file != self.file);
        others.filter(|_| plan.is_named).cloned().collect()
    }

    /// What the file that the person named does not have, because the app takes it from other ones.
    /// Those can be secrets, so nobody gets a copy without asking for one.
    fn elsewhere(&self, plan: &Plan) -> Option<String> {
        let others = self.other_files(plan);
        if others.is_empty() {
            return None;
        }
        let is_all = self.filled.is_empty() && self.missing.is_empty();
        let what = if is_all && self.elsewhere == self.kept.len() {
            "every value the app needs".to_owned()
        } else {
            format!("{} of the values", self.elsewhere)
        };
        let text = format!("{} {what}.", holding(&others));
        Some(if self.written || self.dry_run {
            text
        } else {
            format!("Nothing written to {}: {text}", self.file)
        })
    }

    /// The command that also writes those values into the file that the person named.
    fn copy_command(&self, plan: &Plan) -> Option<String> {
        let others = self.other_files(plan);
        let mut command = plan.command.clone().filter(|_| !others.is_empty())?;
        for file in others {
            command = format!("{command} --from {}", quote_name(&file)?);
        }
        Some(command)
    }

    /// Whether the person stopped before anything was written.
    fn nothing_done(&self, session: &Session<'_>) -> bool {
        session.stopped && !self.written
    }

    fn add_missing(&self, page: &mut Page) {
        if self.missing.is_empty() {
            return;
        }
        page.section("Still needed", &plural(self.missing.len(), "value"));
        for missing in &self.missing {
            page.line(strong(&missing.name) + dim(format!("  {}", missing.reason)));
            if let Some(docs) = &missing.docs {
                // On a line of its own, so that it can be copied on a narrow terminal too.
                page.line(Text::from("  ") + link(docs, docs));
            }
        }
        page.end_section();
    }

    fn add_stand_ins(&self, page: &mut Page) {
        let Some(example) = self.example.as_ref().filter(|_| !self.stand_ins.is_empty()) else {
            return;
        };
        page.section("Stand-ins", &plural(self.stand_ins.len(), "value"));
        page.line(dim(format!(
            "{example} has no real key for these. Replace them when you use this."
        )));
        page.line(self.stand_ins.join(", "));
        page.end_section();
    }

    fn add_skipped(&self, page: &mut Page, plan: &Plan, session: &Session<'_>) {
        if self.skipped.is_empty() {
            return;
        }
        let names = if self.skipped.len() <= MAX_LISTED {
            Text::from(self.skipped.join(", "))
        } else {
            let counts = groups(plan).into_iter().filter_map(|group| {
                let blank = |at: &&usize| session.is_blank(**at);
                let count = group.entries.iter().filter(blank).count();
                (count > 0).then(|| Text::from(group.title) + dim(format!(" {count}")))
            });
            Text::join(counts, ", ")
        };
        page.section("Left blank", &plural(self.skipped.len(), "value"));
        page.line(dim(if plan.is_from_code {
            "Nothing in the code says that the app needs them."
        } else {
            "Nothing in the code or the example file says that the app needs them."
        }));
        page.line(names);
        page.end_section();
    }

    fn add_checks(&self, page: &mut Page) {
        let Some(checks) = &self.checks else {
            return;
        };
        page.section("Services", "");
        if checks.is_empty() {
            page.line("No address of a database or another service to check.");
        }
        for check in checks {
            let address = strong(&check.address);
            let names = dim(format!("  {}", check.names.join(", ")));
            page.line(match check.status {
                Status::Answers => mark(Tone::Good) + " " + address + " answers" + names,
                Status::NotLocal => {
                    let why = " is not on this machine, so it was not checked";
                    mark(Tone::Dim) + " " + address + why + names
                }
                Status::Silent => mark(Tone::Bad) + " nothing answers on " + address + names,
            });
            if let Some(start) = &check.start {
                page.line(Text::from("  ") + next_step(start, "starts it"));
            }
        }
        page.end_section();
    }

    /// What to know besides, and what to run next.
    pub fn print_notes(&self, out: Output, plan: &Plan, session: &Session<'_>) {
        let live = session.live_keys();
        if !live.is_empty() {
            out.warn(&format!(
                "{} works on live data. Use a test key on a developer's machine.",
                live.join(", ")
            ));
        }
        if self.gitignore_updated {
            out.note(&format!("Added {} to .gitignore", self.file));
        }
        if self.filled.iter().any(|value| value.source == "generated") {
            out.hint("Random secrets are for this machine, never for production.");
        }
        let Some(command) = &plan.command else {
            return;
        };
        if session.stopped {
            out.next_step(command, "goes on where you stopped");
        } else if self.dry_run && !self.filled.is_empty() {
            out.next_step(command, "writes these and asks for the rest");
        } else if !self.missing.is_empty() {
            out.next_step(command, "asks for what is still needed");
        } else if !self.stand_ins.is_empty() {
            out.next_step(command, "asks for your own keys");
        }
        if let Some(copy) = self.copy_command(plan).filter(|_| !session.stopped) {
            let what = format!("copies the values to {} too", self.file);
            out.next_step(&copy, &what);
        }
        let first = groups(plan)
            .into_iter()
            .flat_map(|group| group.entries)
            .find(|at| session.is_blank(*at));
        let many = self.skipped.len() > MAX_LISTED && !session.stopped;
        if let Some(first) = first.filter(|_| many) {
            let word = service_word(&plan.entries[first].item.name);
            if let Some(pattern) = quote_name(&format!("*{word}*")) {
                let command = format!("{command} --only {pattern}");
                out.next_step(&command, "asks for blank ones by name");
            }
        }
    }
}

/// `.env has`, or `.env.local and .env have`.
fn holding(files: &[String]) -> String {
    let has = if files.len() == 1 { "has" } else { "have" };
    format!("{} {has}", files.join(" and "))
}

/// The proposals at `positions`, one per row.
pub fn values(plan: &Plan, positions: &[usize]) -> Table {
    let mut table = Table::new([
        Column::new("Variable"),
        Column::new("Value").shorten(),
        Column::new("Source").shorten().optional(),
    ]);
    for entry in positions.iter().map(|at| &plan.entries[*at]) {
        if let Some((value, source)) = suggestion(entry) {
            table.row([strong(&entry.item.name), value, dim(origin(source))]);
        }
    }
    table
}

/// The proposals at `positions`: one per row, or counted by source when there are many.
pub fn overview(plan: &Plan, positions: &[usize]) -> Table {
    if positions.len() <= MAX_LISTED {
        return values(plan, positions);
    }
    let mut sources: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for entry in positions.iter().map(|at| &plan.entries[*at]) {
        if let Some(proposal) = &entry.proposal {
            let names = sources.entry(phrase(&proposal.source)).or_default();
            names.push(entry.item.name.as_str());
        }
    }
    let mut table = Table::new([
        Column::new("").right(),
        Column::new(""),
        Column::new("").shorten().optional(),
    ]);
    for (source, names) in sources {
        let count = names.len();
        let first = names[..count.min(MAX_NAMES)].join(", ");
        let more = count.saturating_sub(MAX_NAMES);
        let names = if more == 0 {
            Text::from(first)
        } else {
            Text::from(first) + dim(format!(" and {more} more"))
        };
        table.row([strong(count.to_string()), source.into(), names]);
    }
    table
}

/// A suggested value as it may be shown, and where it comes from.
pub fn suggestion(entry: &Entry) -> Option<(Text, &Source)> {
    let source = &entry.proposal.as_ref()?.source;
    let value = entry.shown().map_or_else(|| dim("hidden"), Text::from);
    Some((value, source))
}

/// Where a value comes from as a part of a sentence: `from the team`, `random`.
pub fn phrase(source: &Source) -> String {
    match source {
        Source::Generated | Source::Input | Source::Current => origin(source),
        _ => format!("from {}", origin(source)),
    }
}

/// Where a value comes from.
fn origin(source: &Source) -> String {
    match source {
        Source::File(name) => name.clone(),
        Source::Team => "the team".to_owned(),
        Source::Compose(service) => format!("Compose service {service}"),
        Source::Generated => "random".to_owned(),
        Source::Default => "the example file".to_owned(),
        Source::Input => "typed".to_owned(),
        Source::Current => "already there".to_owned(),
    }
}

/// `39 from the example file, 2 random`.
fn by_source<'a>(filled: impl Iterator<Item = &'a Proposal>) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for proposal in filled {
        let source = match &proposal.source {
            Source::Compose(_) => "from Compose".to_owned(),
            source => phrase(source),
        };
        *counts.entry(source).or_default() += 1;
    }
    let parts: Vec<String> = counts
        .into_iter()
        .map(|(source, count)| format!("{count} {source}"))
        .collect();
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;

    use super::*;
    use crate::commands::Context;
    use crate::commands::setup::{SetupArgs, apps, plan};
    use crate::config::Paths;

    #[test]
    fn fits_a_narrow_terminal() {
        let mut example = String::from(
            "PORT=3000\n\n# Required. Get it at https://pay.example/keys\nPAY_TOKEN=\n\n\
             # Stripe\nSTRIPE_KEY=\nSTRIPE_HOOK=\n\n",
        );
        for number in 0..11 {
            writeln!(example, "X{number}_FLAG=\n").unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env.example"), example).unwrap();
        let ctx = Context {
            output: Output::plain(),
            paths: Paths {
                config: dir.path().join("config"),
                state: dir.path().join("state"),
            },
            root: dir.path().to_path_buf(),
        };
        let args = SetupArgs::default();
        let picked = apps::pick(&ctx, &args).unwrap();
        let plan = plan::collect(&ctx, &args, &picked.jobs[0]).unwrap();
        let session = Session::new(&ctx, &plan);
        let report = SetupReport::new(&session, &plan, None, true);
        let expected = "\
Would write to .env  1 value
  Variable  Value  Source
  PORT      3000   the example file

Still needed  1 value
  PAY_TOKEN  .env.example says it is required
    https://pay.example/keys

Left blank  13 values
  Nothing in the code or the example file says that the app
  needs them.
  Stripe 2, Other 11
";
        assert_eq!(report.page(&plan, &session).to_plain(60), expected);
    }
}
