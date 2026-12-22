//! Human-readable trace output. What needs a look comes first: a failed check, or packages
//! that can see secrets. Then what loaded and who read what. Runtime and package manager noise
//! is counted, and listed only with `--verbose`.

use std::collections::BTreeSet;
use std::path::Path;

use envsift_core::trace::{
    Access, CallerKind, CallerSummary, TraceSummary, is_env_loader, is_sensitive_name,
};
use owo_colors::OwoColorize;

use super::{Check, Saved, TraceData};

/// Names shown per list before "and N more".
const MAX_NAMES: usize = 8;

/// Lines are wrapped to fit this many columns.
const WIDTH: usize = 80;

/// Longest caller name the reads table makes room for.
const MAX_LABEL: usize = 24;

/// Shown when the hooks recorded nothing.
const NOTHING_RECORDED: &str = "No env access was recorded. envsift traces Node.js, Python \
                                and, on Linux, native programs.";

/// What the renderer needs besides the data.
pub struct View {
    /// The trace file as the user named it.
    pub trace_file: String,
    /// The allow file as the user named it.
    pub allow_file: String,
    /// The command that accepts what this run did.
    pub save: String,
    /// The command that checks a run against the allow file.
    pub check: String,
}

/// `envsift trace <flag> [FILE] -- <command>`, ready to paste.
pub fn command_line(flag: &str, root: &Path, file: Option<&Path>, command: &[String]) -> String {
    let mut words = vec!["envsift".to_owned()];
    if root != Path::new(".") {
        words.push("-C".to_owned());
        words.push(quote(&root.display().to_string()));
    }
    words.push("trace".to_owned());
    words.push(flag.to_owned());
    if let Some(file) = file {
        words.push(quote(&file.display().to_string()));
    }
    words.push("--".to_owned());
    words.extend(command.iter().map(|word| quote(word)));
    words.join(" ")
}

fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_=./:@,+".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Renders the result as lines of text, with colored marks.
pub fn render(data: &TraceData, view: &View) -> Vec<String> {
    let summary = &data.summary;
    let mut lines = Vec::new();
    if summary.events == 0 && summary.hooked == 0 {
        lines.push(NOTHING_RECORDED.to_owned());
    } else {
        let verdict = verdict(data, view);
        if !verdict.is_empty() {
            lines.extend(verdict);
            lines.push(String::new());
        }
        lines.push(headline(summary));
        loads(summary, &mut lines);
        reads(summary, &mut lines);
        changes(summary, &mut lines);
        if !summary.unused.is_empty() {
            let unused = capped(&summary.unused);
            lines.extend(wrapped("Never read in this run: ", &unused));
        }
        let hidden = noise_names(summary).len();
        if hidden > 0 {
            let variables = plural(hidden, "variable", "variables");
            lines.push(format!(
                "Also {variables} read by Node.js, package managers and native code \
                 (--verbose)."
            ));
        }
    }
    if summary.skipped_lines > 0 {
        let skipped = summary.skipped_lines;
        lines.push(format!("Skipped {skipped} unreadable trace lines."));
    }
    let trace_file = &view.trace_file;
    lines.push(format!("Trace saved to {trace_file}."));
    lines.push(format!(
        "Add it to a report: envsift report --trace {trace_file}"
    ));
    lines
}

/// The part that `--quiet` still shows: what failed a check.
pub fn failures(data: &TraceData, view: &View) -> Vec<String> {
    let failed = |check: &&Check| data.summary.hooked > 0 && !check.violations.is_empty();
    match data.check.as_ref().filter(failed) {
        Some(check) => check_lines(check, view),
        None => Vec::new(),
    }
}

/// The most important lines: how the check or the save went, or what needs a look.
fn verdict(data: &TraceData, view: &View) -> Vec<String> {
    if data.summary.hooked == 0 {
        // Without a hook nothing was checked; saying "nothing new" would be wrong.
        return Vec::new();
    }
    if let Some(check) = &data.check {
        return check_lines(check, view);
    }
    if let Some(saved) = &data.saved {
        return saved_lines(saved, view);
    }
    if data.needs_review.is_empty() {
        let text = if data.allow_file.is_some() {
            format!("Nothing new since {}.", view.allow_file)
        } else {
            "No package read a secret it should not need.".to_owned()
        };
        return vec![format!("{} {text}", "✓".green())];
    }
    let packages: BTreeSet<_> = data
        .needs_review
        .iter()
        .map(|access| (access.runtime, access.package.as_str()))
        .collect();
    let packages = plural(packages.len(), "package", "packages");
    let mut lines = vec![format!(
        "{} {packages} can see secrets. Check that this is expected:",
        "!".yellow()
    )];
    lines.extend(access_lines(&data.needs_review));
    lines.push(format!("  To accept it: {}", view.save));
    lines
}

fn check_lines(check: &Check, view: &View) -> Vec<String> {
    let file = &view.allow_file;
    if check.violations.is_empty() {
        let mut lines = vec![format!("{} Nothing new since {file}.", "✓".green())];
        if check.unused_entries > 0 {
            let entries = plural(check.unused_entries, "entry", "entries");
            lines.push(format!("  {entries} there did not happen in this run."));
        }
        return lines;
    }
    let mut lines = vec![format!("{} New since {file}:", "✗".red())];
    lines.extend(access_lines(&check.violations));
    lines.push(format!("  If it is expected: {}", view.save));
    lines
}

fn saved_lines(saved: &Saved, view: &View) -> Vec<String> {
    let file = &view.allow_file;
    if saved.added.is_empty() {
        let text = format!("{file} already allows everything packages did.");
        return vec![format!("{} {text}", "✓".green())];
    }
    let mut lines = vec![format!("{} Added to {file}:", "✓".green())];
    lines.extend(access_lines(&saved.added));
    lines.push(format!("  Check it in CI: {}", view.check));
    lines
}

/// One entry per package: what it did, and where it did it first.
fn access_lines(accesses: &[Access]) -> Vec<String> {
    let mut lines = Vec::new();
    let same_package = |a: &Access, b: &Access| a.runtime == b.runtime && a.package == b.package;
    for group in accesses.chunk_by(same_package) {
        let Some(first) = group.first() else {
            continue;
        };
        let name = match &first.version {
            Some(version) => format!("{}@{version}", first.package),
            None => first.package.clone(),
        };
        // Listing sorts first, and covers every read.
        if first.variable.is_none() {
            lines.push(format!("  {name} lists every variable"));
        } else {
            let variables: Vec<String> = group.iter().filter_map(|a| a.variable.clone()).collect();
            lines.extend(wrapped(&format!("  {name} reads "), &variables));
        }
        if let Some(file) = &first.file {
            let line = first.line.map(|line| format!(":{line}"));
            lines.push(format!("    {file}{}", line.unwrap_or_default()));
        }
    }
    lines
}

fn headline(summary: &TraceSummary) -> String {
    let runtimes: Vec<String> = summary
        .runtimes
        .iter()
        .map(|runtime| format!("{runtime:?}").to_ascii_lowercase())
        .collect();
    let read: BTreeSet<&str> = summary
        .reads
        .iter()
        .filter(|read| matches!(read.caller, CallerKind::App | CallerKind::Package))
        .map(|read| read.variable.as_str())
        .collect();
    let processes = plural(summary.processes, "process", "processes");
    let variables = plural(read.len(), "variable", "variables");
    let runtimes = runtimes.join(", ");
    format!("Traced {processes} ({runtimes}): {variables} read.")
}

fn loads(summary: &TraceSummary, lines: &mut Vec<String>) {
    if summary.loads.is_empty() {
        return;
    }
    lines.push("Env files loaded:".bold().to_string());
    for load in &summary.loads {
        let file = &load.file;
        let loader = &load.loader;
        let variables = plural(load.variables, "variable", "variables");
        lines.push(format!("  {file} by {loader} ({variables})"));
        if !load.overrides.is_empty() {
            let overrides = capped(&load.overrides);
            lines.extend(wrapped("    overrides ", &overrides));
        }
    }
}

/// Who read what: the app, its packages, and native programs that read secrets.
fn reads(summary: &TraceSummary, lines: &mut Vec<String>) {
    let mut rows: Vec<(String, Vec<String>)> = Vec::new();
    for caller in &summary.callers {
        match caller.caller {
            CallerKind::App => rows.push(("app".to_owned(), capped(&caller.variables))),
            CallerKind::Package => rows.push((caller.by.clone(), package_reads(caller))),
            CallerKind::Program => {
                let secrets: Vec<String> = caller
                    .variables
                    .iter()
                    .filter(|name| is_sensitive_name(name))
                    .cloned()
                    .collect();
                if !secrets.is_empty() {
                    rows.push((format!("{} (native)", caller.by), capped(&secrets)));
                }
            }
            CallerKind::Tool | CallerKind::Runtime => {}
        }
    }
    for listing in &summary.enumerations {
        if !matches!(listing.caller, CallerKind::App | CallerKind::Package) {
            continue;
        }
        let every = "every variable".to_owned();
        match rows.iter_mut().find(|(label, _)| *label == listing.by) {
            Some((_, items)) => items.insert(0, every),
            None => rows.push((listing.by.clone(), vec![every])),
        }
    }
    if rows.is_empty() {
        return;
    }
    lines.push("Reads:".bold().to_string());
    let widest = rows.iter().map(|(label, _)| label.chars().count()).max();
    let width = widest.unwrap_or(0).min(MAX_LABEL);
    for (label, items) in &rows {
        lines.extend(wrapped(&format!("  {label:<width$}  "), items));
    }
}

/// A package's variables, or just their number for a loader doing its job.
fn package_reads(caller: &CallerSummary) -> Vec<String> {
    if is_env_loader(&caller.by) {
        let count = plural(caller.variables.len(), "variable", "variables");
        return vec![format!("{count} while loading env files")];
    }
    capped(&caller.variables)
}

/// Variables the app and its packages set or removed; loaders do that by design.
fn changes(summary: &TraceSummary, lines: &mut Vec<String>) {
    let changed: Vec<String> = summary
        .writes
        .iter()
        .filter(|write| matches!(write.caller, CallerKind::App | CallerKind::Package))
        .filter(|write| !is_env_loader(&write.by))
        .map(|write| format!("{} by {}", write.variable, write.by))
        .collect();
    if !changed.is_empty() {
        lines.extend(wrapped("Set or deleted: ", &capped(&changed)));
    }
}

/// Variables read only by the runtime, package managers and native code.
fn noise_names(summary: &TraceSummary) -> BTreeSet<&str> {
    let noisy = summary.callers.iter().filter(|caller| match caller.caller {
        CallerKind::Tool | CallerKind::Runtime => true,
        CallerKind::Program => !caller.variables.iter().any(|name| is_sensitive_name(name)),
        CallerKind::App | CallerKind::Package => false,
    });
    let mut names = BTreeSet::new();
    for caller in noisy {
        names.extend(caller.variables.iter().map(String::as_str));
    }
    names
}

/// The details `--verbose` adds: what the noise was, and who passed env to child processes.
pub fn noise(summary: &TraceSummary) -> Vec<String> {
    let mut lines = Vec::new();
    for caller in &summary.callers {
        let kind = match caller.caller {
            CallerKind::Tool => "package manager",
            CallerKind::Runtime => "runtime",
            CallerKind::Program => "native",
            CallerKind::App | CallerKind::Package => continue,
        };
        let head = format!("{} ({kind}): ", caller.by);
        lines.extend(wrapped(&head, &caller.variables));
    }
    if !summary.spawns.is_empty() {
        let spawns: Vec<String> = summary.spawns.iter().map(|s| s.by.clone()).collect();
        lines.extend(wrapped(
            "Passed every variable to a child process: ",
            &spawns,
        ));
    }
    lines
}

/// `head`, then `items` separated by commas, wrapped under the first item.
fn wrapped(head: &str, items: &[String]) -> Vec<String> {
    let indent = head.chars().count().min(WIDTH / 2);
    let mut lines = Vec::new();
    let mut line = head.to_owned();
    let mut empty = true;
    for (index, item) in items.iter().enumerate() {
        let comma = if index + 1 < items.len() { "," } else { "" };
        let length = line.chars().count() + item.chars().count() + comma.len() + 1;
        if !empty && length > WIDTH {
            lines.push(line);
            line = " ".repeat(indent);
            empty = true;
        }
        if !empty {
            line.push(' ');
        }
        line.push_str(item);
        line.push_str(comma);
        empty = false;
    }
    lines.push(line);
    lines
}

/// The first [`MAX_NAMES`] items, then how many more there are.
fn capped(list: &[String]) -> Vec<String> {
    let mut shown = list[..list.len().min(MAX_NAMES)].to_vec();
    if list.len() > MAX_NAMES {
        let more = list.len() - MAX_NAMES;
        shown.push(format!("and {more} more"));
    }
    shown
}

fn plural(count: usize, one: &str, many: &str) -> String {
    let word = if count == 1 { one } else { many };
    format!("{count} {word}")
}

#[cfg(test)]
mod tests {
    use envsift_core::trace::{TraceEvent, summarize};

    use super::*;

    fn event(line: &str) -> TraceEvent {
        serde_json::from_str(line).unwrap()
    }

    fn data(events: &[TraceEvent], names: &[&str]) -> TraceData {
        let summary = summarize(events, names.iter().copied(), None);
        let needs_review = summary.accesses.iter().filter(|a| a.unexpected);
        TraceData {
            trace_file: "/p/trace.jsonl".to_owned(),
            exit_code: 0,
            needs_review: needs_review.cloned().collect(),
            check: None,
            saved: None,
            allow_file: None,
            summary,
        }
    }

    fn view() -> View {
        View {
            trace_file: "trace.jsonl".to_owned(),
            allow_file: ".envsift/packages.toml".to_owned(),
            save: "envsift trace --save -- node app.js".to_owned(),
            check: "envsift trace --check -- node app.js".to_owned(),
        }
    }

    fn plain(lines: &[String]) -> String {
        let lines: Vec<String> = lines
            .iter()
            .map(|line| anstream::adapter::strip_str(line).to_string())
            .collect();
        lines.join("\n")
    }

    fn sample() -> Vec<TraceEvent> {
        vec![
            event(r#"{"t":"read","var":"PORT","by":"app","runtime":"node"}"#),
            event(
                r#"{"t":"read","var":"API_TOKEN","by":"fake-pkg","runtime":"node",
                    "file":"node_modules/fake-pkg/index.js","line":3}"#,
            ),
            event(r#"{"t":"load","by":"dotenv","file":".env","keys":["PORT"],"runtime":"node"}"#),
            event(r#"{"t":"read","var":"PORT","by":"dotenv","runtime":"node"}"#),
            event(r#"{"t":"read","var":"LANG","by":"node","runtime":"node"}"#),
            event(r#"{"t":"set","var":"FOO","by":"app","runtime":"python","pid":2}"#),
        ]
    }

    #[test]
    fn puts_what_needs_a_look_first() {
        let lines = render(&data(&sample(), &["PORT", "UNUSED"]), &view());
        let text = plain(&lines);
        let start = "! 1 package can see secrets. Check that this is expected:\n  \
                     fake-pkg reads API_TOKEN\n    node_modules/fake-pkg/index.js:3\n  \
                     To accept it: envsift trace --save -- node app.js\n";
        assert!(text.starts_with(start), "{text}");
        assert!(text.contains("Traced 2 processes (node, python): 2 variables read."));
        assert!(text.contains("  .env by dotenv (1 variable)"), "{text}");
        assert!(text.contains("  app       PORT"), "{text}");
        assert!(text.contains("  fake-pkg  API_TOKEN"), "{text}");
        assert!(
            text.contains("1 variable while loading env files"),
            "{text}"
        );
        assert!(text.contains("Set or deleted: FOO by app"), "{text}");
        assert!(text.contains("Never read in this run: UNUSED"), "{text}");
        assert!(text.contains("Also 1 variable read by Node.js"), "{text}");
        assert!(text.contains("envsift report --trace trace.jsonl"));
        assert_eq!(
            noise(&data(&sample(), &[]).summary),
            ["node (runtime): LANG"]
        );
    }

    #[test]
    fn says_when_nothing_is_new() {
        let mut data = data(&sample(), &[]);
        data.check = Some(Check {
            violations: Vec::new(),
            unused_entries: 2,
        });
        let text = plain(&render(&data, &view()));
        let start = "✓ Nothing new since .envsift/packages.toml.\n  \
                     2 entries there did not happen in this run.\n";
        assert!(text.starts_with(start), "{text}");
        assert_eq!(failures(&data, &view()).len(), 0);
    }

    #[test]
    fn explains_a_failed_check() {
        let mut data = data(&sample(), &[]);
        let access = Access {
            version: Some("4.3.4".to_owned()),
            variable: None,
            ..data.summary.accesses[0].clone()
        };
        data.check = Some(Check {
            violations: vec![access],
            unused_entries: 0,
        });
        let text = plain(&failures(&data, &view()));
        assert_eq!(
            text,
            "✗ New since .envsift/packages.toml:\n  fake-pkg@4.3.4 lists every variable\n    \
             node_modules/fake-pkg/index.js:3\n  \
             If it is expected: envsift trace --save -- node app.js"
        );
    }

    #[test]
    fn renders_an_empty_trace() {
        let text = render(&data(&[], &[]), &view());
        assert_eq!(text[0], NOTHING_RECORDED);
    }

    #[test]
    fn wraps_and_shortens_long_lists() {
        let list: Vec<String> = (0..10)
            .map(|n| format!("A_LONG_VARIABLE_NAME_{n}"))
            .collect();
        let lines = wrapped("  some-package reads ", &list);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|line| line.len() <= WIDTH), "{lines:?}");
        assert!(
            lines[1].starts_with("                     A_LONG"),
            "{lines:?}"
        );
        let short: Vec<String> = (0..10).map(|n| format!("V{n}")).collect();
        assert_eq!(capped(&short).last().unwrap(), "and 2 more");
        assert_eq!(plural(1, "file", "files"), "1 file");
    }

    #[test]
    fn writes_commands_that_can_be_pasted() {
        let command = ["sh".to_owned(), "-c".to_owned(), "echo it's".to_owned()];
        let line = command_line("--check", Path::new("."), None, &command);
        assert_eq!(line, "envsift trace --check -- sh -c 'echo it'\\''s'");
        let file = Path::new("ci/allow.toml");
        let line = command_line("--save", Path::new("apps/web"), Some(file), &command[..1]);
        assert_eq!(line, "envsift -C apps/web trace --save ci/allow.toml -- sh");
    }
}
