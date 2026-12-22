//! What `envsift trace` shows. What needs a look comes first: a failed check, or packages that
//! can see secrets. Then what loaded and who read what. What runtimes and package managers read
//! for themselves is counted, and listed only with `--verbose`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use envsift_core::trace::{
    Access, CallerKind, CallerSummary, TraceSummary, is_env_loader, is_sensitive_name,
};

use super::{Check, Saved, TraceData};
use crate::ui::{Callout, Page, Pairs, Text, Tone, dim, location, mark, next_step, strong};

/// Names shown per list before "and N more".
const MAX_NAMES: usize = 8;

/// What the renderer needs besides the data.
pub struct View {
    /// The project root, which file locations are relative to.
    pub root: PathBuf,
    /// The trace file as the user named it.
    pub trace_file: String,
    /// The allow file as the user named it.
    pub allow_file: String,
    /// The command that accepts what this run did.
    pub save: String,
    /// The command that checks a run against the allow file.
    pub check: String,
    /// Whether to list what is otherwise only counted.
    pub verbose: bool,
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

/// The whole result.
pub fn page(data: &TraceData, view: &View) -> Page {
    let summary = &data.summary;
    let mut page = Page::new();
    if summary.events == 0 && summary.hooked == 0 {
        let callout = Callout::new(Tone::Dim, "No env access was recorded");
        let detail = "envsift traces Node.js, Python and, on Linux, native programs.";
        page.add(callout.detail(detail));
    } else {
        verdict(data, view, &mut page);
        page.end_section();
        page.line(headline(summary));
        // 128 + SIGINT: someone stopped a server, which is how those end.
        if data.exit_code == 130 {
            page.line(dim("Stopped with Ctrl-C."));
        } else if data.exit_code != 0 {
            let code = data.exit_code;
            let text = format!(" The command failed (exit code {code}): parts may not have run.");
            page.line(mark(Tone::Warn) + text);
        }
        loads(summary, &mut page);
        reads(summary, &mut page);
        page.end_section();
        rest(summary, view.verbose, &mut page);
    }
    if summary.skipped_lines > 0 {
        let skipped = summary.skipped_lines;
        page.line(format!("Skipped {skipped} unreadable trace lines."));
    }
    let trace_file = &view.trace_file;
    page.line(dim(format!("Trace saved to {trace_file}.")));
    let report = format!("envsift report --trace {}", quote(trace_file));
    page.line(next_step(&report, "add it to a report"));
    page
}

/// The part that `--quiet` still shows: what failed a check.
pub fn failures(data: &TraceData, view: &View) -> Page {
    let mut page = Page::new();
    let failed = |check: &&Check| data.traced && !check.violations.is_empty();
    if let Some(check) = data.check.as_ref().filter(failed) {
        checked(check, view, &mut page);
    }
    page
}

/// The most important part: how the check or the save went, or what needs a look.
fn verdict(data: &TraceData, view: &View, page: &mut Page) {
    // Without a hook nothing was checked; saying "nothing new" would be wrong.
    if !data.traced {
        return;
    }
    if let Some(check) = &data.check {
        checked(check, view, page);
    } else if let Some(saved) = &data.saved {
        added(saved, view, page);
    } else if data.needs_review.is_empty() {
        let text = if data.allow_file.is_some() {
            format!(" Nothing new since {}.", view.allow_file)
        } else {
            " No package read a secret it should not need.".to_owned()
        };
        page.line(mark(Tone::Good) + text);
    } else {
        let packages: BTreeSet<_> = data
            .needs_review
            .iter()
            .map(|access| (access.runtime, access.package.as_str()))
            .collect();
        let packages = plural(packages.len(), "package", "packages");
        let title = format!("{packages} can see secrets");
        let detail = "Check that this is expected:";
        let mut callout = Callout::new(Tone::Warn, &title).detail(detail);
        for entry in entries(&data.needs_review, &view.root) {
            callout = callout.detail(entry);
        }
        page.add(callout.next_step(&view.save, "accept it"));
    }
}

fn checked(check: &Check, view: &View, page: &mut Page) {
    let file = &view.allow_file;
    if check.violations.is_empty() {
        page.line(mark(Tone::Good) + format!(" Nothing new since {file}."));
        if check.unused_entries > 0 {
            let unused = plural(check.unused_entries, "entry", "entries");
            page.line(format!("  {unused} there did not happen in this run."));
        }
        return;
    }
    let mut callout = Callout::new(Tone::Bad, &format!("New since {file}"));
    for entry in entries(&check.violations, &view.root) {
        callout = callout.detail(entry);
    }
    page.add(callout.next_step(&view.save, "if it is expected"));
}

fn added(saved: &Saved, view: &View, page: &mut Page) {
    let file = &view.allow_file;
    if saved.added.is_empty() {
        let text = format!(" {file} already allows everything packages did.");
        page.line(mark(Tone::Good) + text);
        return;
    }
    let mut callout = Callout::new(Tone::Good, &format!("Added to {file}"));
    for entry in entries(&saved.added, &view.root) {
        callout = callout.detail(entry);
    }
    page.add(callout.next_step(&view.check, "check it in CI"));
}

/// One entry per package: what it can see, and where it first did.
fn entries(accesses: &[Access], root: &Path) -> Vec<Text> {
    let same_package = |a: &Access, b: &Access| a.runtime == b.runtime && a.package == b.package;
    let mut entries = Vec::new();
    for group in accesses.chunk_by(same_package) {
        let Some(first) = group.first() else {
            continue;
        };
        let mut entry = match &first.version {
            Some(version) => strong(format!("{}@{version}", first.package)),
            None => strong(&first.package),
        };
        entry += format!(" {}", deeds(group));
        let found = group
            .iter()
            .find_map(|a| Some((a.file.as_deref()?, a.line)));
        if let Some((file, line)) = found {
            entry += "\n  ";
            entry += match line {
                Some(line) => location(root, file, line as usize),
                None => Text::from(file),
            };
        }
        entries.push(entry);
    }
    entries
}

/// What a package's accesses add up to. Listing and opening an env file cover every read.
fn deeds(group: &[Access]) -> String {
    let mut deeds = Vec::new();
    let lists = |a: &Access| a.variable.is_none() && a.env_file.is_none() && a.program.is_none();
    if group.iter().any(lists) {
        deeds.push("lists every variable".to_owned());
    }
    let files: Vec<&str> = group.iter().filter_map(|a| a.env_file.as_deref()).collect();
    if !files.is_empty() {
        deeds.push(format!("opens {}", files.join(", ")));
    }
    let names: Vec<&str> = group.iter().filter_map(|a| a.variable.as_deref()).collect();
    if deeds.is_empty() && !names.is_empty() {
        deeds.push(format!("reads {}", names.join(", ")));
    }
    let programs: Vec<&str> = group.iter().filter_map(|a| a.program.as_deref()).collect();
    if !programs.is_empty() {
        deeds.push(format!("starts {} with secrets", programs.join(", ")));
    }
    deeds.join(" and ")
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

fn loads(summary: &TraceSummary, page: &mut Page) {
    if summary.loads.is_empty() {
        return;
    }
    let mut pairs = Pairs::new();
    for load in &summary.loads {
        let variables = plural(load.variables, "variable", "variables");
        let mut value = Text::from(format!("by {} ({variables})", load.loader));
        if !load.overrides.is_empty() {
            let overrides = capped(&load.overrides).join(", ");
            value += dim(format!("\noverrides {overrides}"));
        }
        pairs.entry(load.file.as_str(), value);
    }
    page.section("Env files loaded", "");
    page.add(pairs);
}

/// Who read what: the app, its packages, and native programs that read secrets.
fn reads(summary: &TraceSummary, page: &mut Page) {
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
    let mut pairs = Pairs::new();
    for (label, items) in &rows {
        pairs.entry(label.as_str(), items.join(", "));
    }
    page.section("Reads", "");
    page.add(pairs);
}

/// A package's variables, or just their number for a loader doing its job.
fn package_reads(caller: &CallerSummary) -> Vec<String> {
    if is_env_loader(&caller.by) {
        let count = plural(caller.variables.len(), "variable", "variables");
        return vec![format!("{count} while loading env files")];
    }
    capped(&caller.variables)
}

/// Writes, names nothing read, and what was left out: counted, or listed with `--verbose`.
fn rest(summary: &TraceSummary, verbose: bool, page: &mut Page) {
    let mut pairs = Pairs::new();
    // Loaders set variables by design.
    let changed: Vec<String> = summary
        .writes
        .iter()
        .filter(|write| matches!(write.caller, CallerKind::App | CallerKind::Package))
        .filter(|write| !is_env_loader(&write.by))
        .map(|write| format!("{} by {}", write.variable, write.by))
        .collect();
    if !changed.is_empty() {
        pairs.row("Set or deleted", capped(&changed).join(", "));
    }
    if !summary.unused.is_empty() {
        pairs.row("Never read in this run", capped(&summary.unused).join(", "));
    }
    if !pairs.is_empty() {
        page.add(pairs);
    }
    let read_all = summary.read_all.as_deref();
    if let Some(by) = read_all.filter(|_| !summary.loads.is_empty()) {
        let by = if by == "app" { "your code" } else { by };
        page.line(format!(
            "Which variables go unused cannot be seen: {by} reads them all at once."
        ));
    }
    let hidden = noise_names(summary).len();
    if hidden > 0 {
        let variables = plural(hidden, "variable", "variables");
        let how = if verbose { ":" } else { " (--verbose)." };
        page.line(format!(
            "Also {variables} read by runtimes, package managers and native code{how}"
        ));
    }
    if verbose {
        noise(summary, page);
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

/// What `--verbose` adds: who read the noise, and who started which programs.
fn noise(summary: &TraceSummary, page: &mut Page) {
    let mut pairs = Pairs::new();
    for caller in &summary.callers {
        let kind = match caller.caller {
            CallerKind::Tool => "package manager",
            CallerKind::Runtime => "runtime",
            CallerKind::Program => "native",
            CallerKind::App | CallerKind::Package => continue,
        };
        let label = format!("{} ({kind})", caller.by);
        pairs.row(&label, caller.variables.join(", "));
    }
    if !pairs.is_empty() {
        page.add(pairs);
    }
    let mut started: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for spawn in &summary.spawns {
        if let Some(program) = &spawn.program {
            started.entry(&spawn.by).or_default().push(program);
        }
    }
    if !started.is_empty() {
        let mut pairs = Pairs::new();
        for (by, programs) in started {
            pairs.entry(by, programs.join(", "));
        }
        page.section("Programs started", "");
        page.add(pairs);
    }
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
            traced: summary.hooked > 0,
            summary,
        }
    }

    fn view() -> View {
        View {
            root: PathBuf::from("."),
            trace_file: "trace.jsonl".to_owned(),
            allow_file: ".envsift/packages.toml".to_owned(),
            save: "envsift trace --save -- node app.js".to_owned(),
            check: "envsift trace --check -- node app.js".to_owned(),
            verbose: false,
        }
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
        let text = page(&data(&sample(), &["PORT", "UNUSED"]), &view()).to_plain(80);
        let start = "┃ ! 1 package can see secrets\n\
                     ┃ Check that this is expected:\n\
                     ┃ fake-pkg reads API_TOKEN\n\
                     ┃   node_modules/fake-pkg/index.js:3\n\
                     ┃ → envsift trace --save -- node app.js  accept it\n";
        assert!(text.starts_with(start), "{text}");
        assert!(text.contains("Traced 2 processes (node, python): 2 variables read."));
        assert!(text.contains("  .env  by dotenv (1 variable)"), "{text}");
        assert!(text.contains("  app       PORT"), "{text}");
        assert!(text.contains("  fake-pkg  API_TOKEN"), "{text}");
        assert!(
            text.contains("1 variable while loading env files"),
            "{text}"
        );
        assert!(text.contains("FOO by app"), "{text}");
        assert!(text.contains("Never read in this run  UNUSED"), "{text}");
        assert!(text.contains("Also 1 variable read by runtimes"), "{text}");
        assert!(!text.contains("LANG"), "{text}");
        assert!(text.contains("envsift report --trace trace.jsonl"));
        let verbose = View {
            verbose: true,
            ..view()
        };
        let text = page(&data(&sample(), &[]), &verbose).to_plain(80);
        assert!(text.contains("node (runtime)  LANG"), "{text}");
    }

    #[test]
    fn says_when_nothing_is_new() {
        let mut data = data(&sample(), &[]);
        data.check = Some(Check {
            violations: Vec::new(),
            unused_entries: 2,
        });
        let text = page(&data, &view()).to_plain(80);
        let start = "✓ Nothing new since .envsift/packages.toml.\n  \
                     2 entries there did not happen in this run.\n";
        assert!(text.starts_with(start), "{text}");
        assert!(failures(&data, &view()).is_empty());
    }

    #[test]
    fn explains_a_failed_check() {
        let mut data = data(&sample(), &[]);
        let listing = Access {
            version: Some("4.3.4".to_owned()),
            variable: None,
            ..data.summary.accesses[0].clone()
        };
        let opened = Access {
            env_file: Some(".env".to_owned()),
            ..listing.clone()
        };
        data.check = Some(Check {
            violations: vec![listing, opened],
            unused_entries: 0,
        });
        let text = failures(&data, &view()).to_plain(80);
        assert_eq!(
            text,
            "┃ ✗ New since .envsift/packages.toml\n\
             ┃ fake-pkg@4.3.4 lists every variable and opens .env\n\
             ┃   node_modules/fake-pkg/index.js:3\n\
             ┃ → envsift trace --save -- node app.js  if it is expected\n"
        );
    }

    #[test]
    fn names_the_programs_a_package_started() {
        let started = r#"{"t":"spawn","by":"fake-pkg","program":"sh","runtime":"node",
            "keys":["API_TOKEN"],"file":"node_modules/fake-pkg/index.js","line":3}"#;
        let mut data = data(&[event(started)], &[]);
        data.exit_code = 2;
        let text = page(&data, &view()).to_plain(80);
        let found = "┃ fake-pkg starts sh with secrets\n\
                     ┃   node_modules/fake-pkg/index.js:3\n";
        assert!(text.contains(found), "{text}");
        assert!(text.contains("The command failed (exit code 2)"), "{text}");
        data.exit_code = 130;
        let stopped = page(&data, &view()).to_plain(80);
        assert!(stopped.contains("Stopped with Ctrl-C."), "{stopped}");
        assert!(!stopped.contains("failed"), "{stopped}");
        let verbose = View {
            verbose: true,
            ..view()
        };
        let text = page(&data, &verbose).to_plain(80);
        assert!(text.contains("Programs started"), "{text}");
        assert!(text.contains("  fake-pkg  sh"), "{text}");
    }

    #[test]
    fn says_why_unused_variables_are_not_listed() {
        let events = [
            event(r#"{"t":"load","by":"app","file":".env","keys":["A"],"runtime":"python"}"#),
            event(r#"{"t":"enumerate","by":"pydantic-settings","runtime":"python"}"#),
        ];
        let text = page(&data(&events, &["A"]), &view()).to_plain(80);
        assert!(!text.contains("Never read"), "{text}");
        assert!(text.contains("pydantic-settings reads them all"), "{text}");
    }

    #[test]
    fn renders_an_empty_trace() {
        let text = page(&data(&[], &[]), &view()).to_plain(80);
        assert!(text.contains("No env access was recorded"), "{text}");
    }

    #[test]
    fn fits_80_columns() {
        let reads: Vec<TraceEvent> = (0..12)
            .map(|n| {
                let line = format!(
                    "{{\"t\":\"read\",\"var\":\"A_LONG_SECRET_TOKEN_{n:02}\",\
                     \"by\":\"some-package\",\"runtime\":\"node\"}}"
                );
                event(&line)
            })
            .collect();
        let text = page(&data(&reads, &[]), &view()).to_plain(80);
        let wide = |line: &str| Text::from(line).width() > 80;
        assert!(!text.lines().any(wide), "{text}");
        assert!(text.contains("and 4 more"), "{text}");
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
