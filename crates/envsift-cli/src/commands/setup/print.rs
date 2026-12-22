//! What `envsift setup` prints, and the same result as JSON. Names and sources only: a value is
//! shown when [`Entry::shown`](super::plan::Entry::shown) says that everybody may read it.

use std::collections::BTreeMap;

use envsift_core::schema::service_word;
use owo_colors::OwoColorize;
use serde::Serialize;

use super::plan::{Entry, Plan, Proposal, Source, State, docs_for};
use super::probe::{Check, Status};
use super::session::{Session, groups};
use crate::commands::Context;
use crate::share::{hint, note};

/// Up to this many values are listed one per line; more are counted by source.
const MAX_LISTED: usize = 12;

/// Names in a line that counts values by source.
const MAX_NAMES: usize = 3;

/// Widest name column.
const MAX_NAME_WIDTH: usize = 40;

/// Longest value shown, in characters.
const MAX_SHOWN: usize = 48;

/// Result of one run, as `--json` prints it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupReport {
    /// The example file.
    example: String,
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
    /// Variables the app needs that have no value yet.
    missing: Vec<Missing>,
    /// Variables left blank that nothing says the app needs.
    skipped: Vec<String>,
    gitignore_updated: bool,
    /// Results of `--check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    checks: Option<Vec<Check>>,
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
            example: plan.example.clone(),
            file: plan.file.clone(),
            dry_run,
            written: !session.filled.is_empty(),
            filled: Vec::new(),
            kept: Vec::new(),
            missing: Vec::new(),
            skipped: Vec::new(),
            gitignore_updated: session.gitignore_updated,
            checks,
        };
        for (at, entry) in plan.entries.iter().enumerate() {
            let name = entry.item.name.clone();
            let would_fill = entry
                .proposal
                .as_ref()
                .filter(|_| dry_run && entry.is_ready());
            if let Some(proposal) = session.filled.get(&at).or(would_fill) {
                let source = proposal.source.label();
                report.filled.push(Filled { name, source });
                continue;
            }
            if session.found.contains_key(&at) {
                report.kept.push(name);
                continue;
            }
            match &entry.state {
                State::Set(_) => report.kept.push(name),
                State::Needed(reason) | State::Ready(reason) => report.missing.push(Missing {
                    name,
                    reason: reason.clone(),
                    section: entry.item.section.clone(),
                    docs: docs_for(&entry.item).map(str::to_owned),
                }),
                State::Optional => report.skipped.push(name),
            }
        }
        report
    }

    /// Whether the user still has something to do.
    pub fn has_problems(&self) -> bool {
        let silent = |check: &Check| check.status == Status::Silent;
        let unreachable = self.checks.iter().flatten().any(silent);
        !self.dry_run && (!self.missing.is_empty() || unreachable)
    }

    /// Prints the report for people.
    pub fn print(&self, ctx: &Context, plan: &Plan, session: &Session<'_>) {
        let out = ctx.output;
        if self.dry_run {
            let ready = plan.positions(Entry::is_ready);
            if ready.is_empty() {
                out.line(&format!("Nothing to write to {}.", self.file));
            } else {
                out.line(&format!("Would write to {}:", self.file));
            }
            for line in ready_lines(plan, &ready, true) {
                out.line(&line);
            }
        } else if session.stopped && !self.written {
            out.line(&format!("Nothing written to {}.", self.file));
            self.print_checks(ctx);
            self.print_notes(ctx, plan, session);
            return;
        } else if self.written {
            out.success(&format!(
                "Wrote {} to {} ({})",
                values(self.filled.len()),
                self.file,
                by_source(plan, session.filled.values())
            ));
        } else if self.missing.is_empty() {
            out.success(&format!(
                "{} has every value the app needs ({} set)",
                self.file,
                self.kept.len()
            ));
        }
        self.print_missing(ctx, plan);
        self.print_skipped(ctx, plan, session);
        self.print_checks(ctx);
        self.print_notes(ctx, plan, session);
    }

    fn print_missing(&self, ctx: &Context, plan: &Plan) {
        if self.missing.is_empty() {
            return;
        }
        let out = ctx.output;
        out.line("");
        let count = values(self.missing.len());
        out.line(&format!("{} {count} still needed:", "!".yellow()));
        let width = name_width(self.missing.iter().map(|missing| missing.name.as_str()));
        for missing in &self.missing {
            let name = format!("{:<width$}", missing.name);
            out.line(&format!("  {}  {}", name.bold(), missing.reason));
            if let Some(docs) = &missing.docs {
                out.line(&format!("  {:<width$}  get it: {}", "", docs.cyan()));
            }
        }
        let next = format!(
            "Add them to {}, or run `{}` in a terminal.",
            self.file, plan.command
        );
        hint(out, &next);
    }

    fn print_skipped(&self, ctx: &Context, plan: &Plan, session: &Session<'_>) {
        if self.skipped.is_empty() {
            return;
        }
        let out = ctx.output;
        out.line("");
        if self.skipped.len() <= MAX_LISTED {
            out.line(&format!("Left blank: {}", self.skipped.join(", ")));
            return;
        }
        let blank =
            |at: &&usize| !session.filled.contains_key(*at) && !session.found.contains_key(*at);
        let groups = groups(plan);
        let titles: Vec<String> = groups
            .iter()
            .map(|group| (&group.title, group.entries.iter().filter(blank).count()))
            .filter(|(_, count)| *count > 0)
            .map(|(title, count)| format!("{title} {count}"))
            .collect();
        out.line(&format!(
            "Left blank: {}, because nothing says that the app needs them.",
            values(self.skipped.len())
        ));
        for line in wrap(&titles, 76) {
            out.line(&format!("  {line}"));
        }
        let first = groups.iter().flat_map(|group| &group.entries).find(blank);
        if let Some(first) = first {
            let word = service_word(&plan.entries[*first].item.name);
            let command = format!("{} --only \"*{word}*\"", plan.command);
            hint(
                out,
                &format!("Fill some in by name, for example `{command}`."),
            );
        }
    }

    fn print_checks(&self, ctx: &Context) {
        let Some(checks) = &self.checks else {
            return;
        };
        let out = ctx.output;
        out.line("");
        if checks.is_empty() {
            out.line("No address of a database or another service to check.");
        }
        for check in checks {
            let names = check.names.join(", ");
            let address = &check.address;
            match check.status {
                Status::Answers => out.success(&format!("{address} answers ({names})")),
                Status::NotLocal => out.line(&format!(
                    "- {address} is not on this machine, so it was not checked ({names})"
                )),
                Status::Silent => {
                    out.line(&format!(
                        "{} nothing answers on {address} ({names})",
                        "✗".red()
                    ));
                    if let Some(start) = &check.start {
                        out.line(&format!("  start it: {start}"));
                    }
                }
            }
        }
    }

    fn print_notes(&self, ctx: &Context, plan: &Plan, session: &Session<'_>) {
        let out = ctx.output;
        let live = session.live_keys();
        if !live.is_empty() {
            out.warn(&format!(
                "{} works on live data. Use a test key on a developer's machine.",
                live.join(", ")
            ));
        }
        if self.gitignore_updated {
            note(out, &format!("Added {} to .gitignore", self.file));
        }
        if self
            .filled
            .iter()
            .any(|filled| filled.source == "generated")
        {
            hint(
                out,
                "Random secrets are for this machine only; never reuse them in production.",
            );
        }
        if session.stopped {
            let command = &plan.command;
            hint(
                out,
                &format!("Stopped. What you answered is saved; run `{command}` to go on."),
            );
        }
    }
}

/// The values that can be written without asking: one per line, or counted by source when there
/// are many.
pub fn ready_lines(plan: &Plan, ready: &[usize], every: bool) -> Vec<String> {
    let entries: Vec<&Entry> = ready.iter().map(|at| &plan.entries[*at]).collect();
    if every || entries.len() <= MAX_LISTED {
        let width = name_width(entries.iter().map(|entry| entry.item.name.as_str()));
        return entries
            .iter()
            .map(|entry| {
                let what = suggestion(entry).unwrap_or_default();
                format!("  {:<width$}  {what}", entry.item.name)
            })
            .collect();
    }
    let mut sources: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for entry in entries {
        if let Some(proposal) = &entry.proposal {
            let names = sources.entry(phrase(&proposal.source, plan)).or_default();
            names.push(entry.item.name.as_str());
        }
    }
    sources
        .into_iter()
        .map(|(source, names)| {
            let more = names.len().saturating_sub(MAX_NAMES);
            let first = names[..names.len().min(MAX_NAMES)].join(", ");
            let more = if more == 0 {
                String::new()
            } else {
                format!(" and {more} more")
            };
            format!("  {:>3} {source}: {first}{more}", names.len())
        })
        .collect()
}

/// A suggested value in words: `3000`, `a random value` or `from the team`.
pub fn suggestion(entry: &Entry) -> Option<String> {
    let proposal = entry.proposal.as_ref()?;
    let source = match &proposal.source {
        Source::File(name) => format!("from {name}"),
        Source::Team => "from the team".to_owned(),
        Source::Compose(service) => format!("Compose service {service}"),
        Source::Generated => "a random value".to_owned(),
        Source::Default => "from the example file".to_owned(),
        Source::Input => "what you typed".to_owned(),
        Source::Current => "keep the current value".to_owned(),
    };
    Some(match entry.shown() {
        Some(value) => {
            let short: String = value.chars().take(MAX_SHOWN).collect();
            let dots = if short.len() < value.len() { "…" } else { "" };
            format!("{short}{dots}  {}", format!("({source})").dimmed())
        }
        None => source,
    })
}

/// Where values came from, for a group of them.
fn phrase(source: &Source, plan: &Plan) -> String {
    match source {
        Source::File(name) => format!("from {name}"),
        Source::Team => "from the team".to_owned(),
        Source::Compose(_) => "from Compose services".to_owned(),
        Source::Generated => "random".to_owned(),
        Source::Default => format!("from {}", plan.example),
        Source::Input => "typed".to_owned(),
        Source::Current => "kept".to_owned(),
    }
}

/// `39 from .env.example, 2 random`.
fn by_source<'a>(plan: &Plan, filled: impl Iterator<Item = &'a Proposal>) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for proposal in filled {
        *counts.entry(phrase(&proposal.source, plan)).or_default() += 1;
    }
    let parts: Vec<String> = counts
        .into_iter()
        .map(|(source, count)| format!("{count} {source}"))
        .collect();
    parts.join(", ")
}

/// `1 value`, `2 values`.
pub fn values(count: usize) -> String {
    let word = if count == 1 { "value" } else { "values" };
    format!("{count} {word}")
}

fn name_width<'a>(names: impl Iterator<Item = &'a str>) -> usize {
    names.map(str::len).max().unwrap_or(0).min(MAX_NAME_WIDTH)
}

/// Joins words with commas into lines of at most `width` characters.
fn wrap(words: &[String], width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in words {
        match lines.last_mut() {
            Some(line) if line.chars().count() + word.chars().count() + 2 <= width => {
                line.push_str(", ");
                line.push_str(word);
            }
            _ => lines.push(word.clone()),
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_groups() {
        let words = ["Stripe 12", "Sentry 9", "Mail 2"].map(str::to_owned);
        assert_eq!(wrap(&words, 20), ["Stripe 12, Sentry 9", "Mail 2"]);
        assert_eq!(wrap(&[], 20), Vec::<String>::new());
    }

    #[test]
    fn counts_values() {
        assert_eq!(values(1), "1 value");
        assert_eq!(values(41), "41 values");
    }
}
