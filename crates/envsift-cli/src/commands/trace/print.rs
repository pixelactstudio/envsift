//! What `envsift trace` shows. What needs a look comes first: a failed check, or packages that
//! can see secrets. Then what loaded and who read what. What runtimes and package managers read
//! for themselves is counted, and listed only with `--verbose`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use envsift_core::quote::quote;
use envsift_core::trace::{
    Access, CallerKind, CallerSummary, Comparison, Deed, EventKind, Runtime, TraceEvent,
    TraceSummary, is_env_loader, is_sensitive_name, package_matches_name,
};

use super::{Check, Saved, TraceArgs, TraceData};
use crate::output::Output;
use crate::ui::{
    Callout, Column, Page, Pairs, Table, Text, Tone, dim, location, mark, next_step, strong,
};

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
    /// The command that runs this with fake API keys.
    pub fake: String,
    /// Whether to list what is otherwise only counted.
    pub verbose: bool,
    /// Whether `--package` or `--var` left out the rest.
    pub narrowed: bool,
}

/// `envsift trace <flag> [FILE] -- <command>`, ready to paste.
pub fn command_line(flag: &str, root: &Path, file: Option<&Path>, command: &[String]) -> String {
    let file = file.map(|file| quote(&file.display().to_string()));
    let mut words = vec!["trace", flag];
    words.extend(file.as_deref());
    envsift_line(root, &words, command)
}

/// `envsift <words> -- <command>`, ready to paste.
pub fn envsift_line(root: &Path, words: &[&str], command: &[String]) -> String {
    let mut line = vec!["envsift".to_owned()];
    if root != Path::new(".") {
        line.push("-C".to_owned());
        line.push(quote(&root.display().to_string()));
    }
    line.extend(words.iter().copied().map(str::to_owned));
    line.push("--".to_owned());
    line.extend(command.iter().map(|word| quote(word)));
    line.join(" ")
}

/// The whole result.
pub fn page(data: &TraceData, view: &View) -> Page {
    let summary = &data.summary;
    let mut page = Page::new();
    let found = [summary.reads.len(), summary.writes.len()];
    let started = [summary.enumerations.len(), summary.spawns.len()];
    // Before anything that could read as a clean result.
    unseen(&summary.unseen, &mut page);
    if view.narrowed && found == [0, 0] && started == [0, 0] {
        page.add(Callout::new(Tone::Dim, "Nothing in this run matched"));
    } else if summary.events == 0 && summary.hooked == 0 {
        let callout = Callout::new(Tone::Dim, "No env access was recorded");
        let detail = "envsift traces Node.js, Python, Deno and, on Linux, native programs.";
        page.add(callout.detail(detail));
    } else {
        verdict(data, view, &mut page);
        page.end_section();
        page.line(headline(summary));
        ending(data, &mut page);
        loads(summary, &mut page);
        reads(summary, &mut page);
        if view.narrowed {
            first_reads(summary, &view.root, &mut page);
        }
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

/// What a runtime did that was not watched, and why.
pub fn why_unseen(runtime: Runtime) -> (&'static str, &'static str) {
    match runtime {
        Runtime::Bun => (
            "Bun ran code that envsift cannot see",
            "`Bun.env` cannot be watched. Run that code with Node.js to trace it.",
        ),
        _ => (
            "Deno ran and told nothing about what it read",
            "Deno 2.5 or later records it, except on Windows.",
        ),
    }
}

/// Code that ran without being watched.
fn unseen(runtimes: &[Runtime], page: &mut Page) {
    for runtime in runtimes {
        let (title, why) = why_unseen(*runtime);
        let callout = Callout::new(Tone::Warn, title);
        let callout = callout.detail("Nothing here shows what it did with your secrets.");
        page.add(callout.detail(why));
    }
}

/// How the command ended, when that changes what the result means.
fn ending(data: &TraceData, page: &mut Page) {
    if let Some(seconds) = data.stopped_after_seconds {
        page.line(dim(format!("Stopped after {seconds} s, as --for asked.")));
    } else if data.exit_code == 130 {
        // 128 + SIGINT: someone stopped a server, which is how those end.
        page.line(dim("Stopped with Ctrl-C."));
    } else if data.exit_code != 0 {
        let code = data.exit_code;
        let text = format!(" The command failed (exit code {code}): parts may not have run.");
        page.line(mark(Tone::Warn) + text);
    }
}

/// Where each read of a narrowed view happened first.
fn first_reads(summary: &TraceSummary, root: &Path, page: &mut Page) {
    let mut table = Table::new([
        Column::new("Variable"),
        Column::new("Read by"),
        Column::new("First at").path(),
    ]);
    for read in &summary.reads {
        let own = matches!(read.caller, CallerKind::App | CallerKind::Package);
        if let Some(file) = read.file.as_deref().filter(|_| own) {
            table.row([
                strong(&read.variable),
                Text::from(read.by.as_str()),
                place(root, file, read.line),
            ]);
        }
    }
    if !table.is_empty() {
        page.section("Where", "");
        page.add(table);
    }
}

/// `file:line`, a file of a dependency named from its `node_modules` or `site-packages`:
/// workspaces and pnpm bury those deep.
fn place(root: &Path, file: &str, line: Option<u32>) -> Text {
    let folders = ["node_modules/", "site-packages/"];
    let start = folders.iter().filter_map(|folder| file.rfind(folder)).max();
    let (above, shown) = file.split_at(start.unwrap_or(0));
    match line {
        Some(line) => location(&root.join(above), shown, line as usize),
        None => Text::from(shown),
    }
}

/// Every variable of the env files that nothing read, for `--unused`.
pub fn unused(data: &TraceData) -> Page {
    let summary = &data.summary;
    let mut page = Page::new();
    if !data.traced {
        let text = " Nothing was traced, so no variable can be called unused.";
        page.line(mark(Tone::Warn) + text);
    } else if !summary.unseen.is_empty() {
        let text = " Part of the run was not seen, so no variable can be called unused.";
        page.line(mark(Tone::Warn) + text);
    } else if let Some(by) = &summary.read_all {
        page.line(reads_all(by));
    } else if summary.unused.is_empty() {
        let text = " Every variable of your env files was read.";
        page.line(mark(Tone::Good) + text);
    } else {
        let count = plural(summary.unused.len(), "variable", "variables");
        page.section("Never read in this run", &count);
        for name in &summary.unused {
            page.line(name.as_str());
        }
    }
    page
}

fn reads_all(by: &str) -> String {
    let by = if by == "app" { "your code" } else { by };
    format!("Which variables go unused cannot be seen: {by} reads them all at once.")
}

/// What `--compare` found.
pub fn compared(found: &Comparison, root: &Path) -> Page {
    let mut page = Page::new();
    unseen(&found.unseen, &mut page);
    if found.added.is_empty() && found.removed.is_empty() {
        if found.unseen.is_empty() {
            page.line(mark(Tone::Good) + " Both traces did the same.");
        } else {
            page.line("What could be seen did not change.");
        }
        return page;
    }
    let sides = [
        ("New in the second trace", &found.added),
        ("Only in the first trace", &found.removed),
    ];
    for (title, deeds) in sides {
        if deeds.is_empty() {
            continue;
        }
        let mut table = Table::new([
            Column::new("By"),
            Column::new("Did"),
            Column::new("First at").path().optional(),
        ]);
        for deed in deeds {
            let file = deed.file.as_deref();
            let at = file.map_or_else(|| Text::from(""), |file| place(root, file, deed.line));
            table.row([strong(&deed.by), Text::from(did(deed)), at]);
        }
        page.section(title, "");
        page.add(table);
    }
    page
}

fn did(deed: &Deed) -> String {
    let name = deed.name.as_deref().unwrap_or_default();
    match deed.kind {
        EventKind::Enumerate => "lists every variable".to_owned(),
        EventKind::Spawn => format!("starts {name}"),
        EventKind::Load => format!("loads {name}"),
        _ => format!("reads {name}"),
    }
}

/// What `--live` prints: each env file loaded, and each read, listing and started program of
/// the app and its packages, the first time.
pub struct Feed {
    root: PathBuf,
    package: Option<String>,
    variable: Option<String>,
    /// The names in the env files.
    own: BTreeSet<String>,
    told: BTreeSet<String>,
    listed: BTreeSet<String>,
}

impl Feed {
    pub fn new(root: &Path, args: &TraceArgs, own: BTreeSet<String>) -> Self {
        Self {
            root: root.to_path_buf(),
            package: args.package.clone(),
            variable: args.var.clone(),
            own,
            told: BTreeSet::new(),
            listed: BTreeSet::new(),
        }
    }

    /// Prints what is new in `events`, to standard error. A line that the command left `open`
    /// gets its end first.
    pub fn tell(&mut self, output: Output, events: &[TraceEvent], open: &AtomicBool) {
        let page = self.news(events);
        if !page.is_empty() {
            if open.swap(false, Ordering::SeqCst) {
                output.note("");
            }
            output.aside(&page);
        }
    }

    fn news(&mut self, events: &[TraceEvent]) -> Page {
        let mut page = Page::new();
        for event in events {
            if let Some(line) = self.line(event) {
                page.line(line);
            }
        }
        page
    }

    fn line(&mut self, event: &TraceEvent) -> Option<Text> {
        if event.runtime == Runtime::Bun {
            let line = dim("envsift ") + mark(Tone::Warn) + " " + strong("bun");
            let first = self.told.insert("bun".to_owned());
            return first.then(|| line + " runs code that envsift cannot see");
        }
        let by = event.by.as_str();
        let caller = CallerKind::classify(by, event.runtime, event.file.as_deref());
        let left_out = self.package.as_deref().is_some_and(|package| package != by);
        if left_out || !matches!(caller, CallerKind::App | CallerKind::Package) {
            return None;
        }
        let package = caller == CallerKind::Package;
        let (said, warn) = match event.kind {
            EventKind::Load => (format!("loads {}", event.file.as_deref()?), false),
            EventKind::Read => {
                let name = event.var.as_deref()?;
                let secret = is_sensitive_name(name);
                let asked = self.variable.as_deref().is_none_or(|wanted| wanted == name);
                let expected = is_env_loader(by) || self.listed.contains(by);
                if !asked || expected || !(secret || self.own.contains(name)) {
                    return None;
                }
                let odd = secret && !package_matches_name(by, name);
                (format!("reads {name}"), package && odd)
            }
            EventKind::Enumerate => {
                self.listed.insert(by.to_owned());
                let warn = package && !is_env_loader(by);
                ("lists every variable".to_owned(), warn)
            }
            EventKind::Spawn => {
                let program = event.program.as_deref()?;
                let secret =
                    |key: &String| is_sensitive_name(key) && !package_matches_name(by, key);
                let warn = package && event.keys.iter().any(secret);
                (format!("starts {program}"), warn)
            }
            _ => return None,
        };
        if !self.told.insert(format!("{by} {said}")) {
            return None;
        }
        let tone = if warn { Tone::Warn } else { Tone::Dim };
        let mut line = dim("envsift ") + mark(tone) + " " + strong(by) + format!(" {said}");
        // The file of a load is the env file; `from` is the code that read it.
        let file = match event.kind {
            EventKind::Load => event.from.as_deref(),
            _ => event.file.as_deref(),
        };
        if let Some(file) = file {
            line += "  ";
            line += place(&self.root, file, event.line);
        }
        Some(line)
    }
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
    // A run with a part that was not seen cannot be called fine.
    let seen = data.summary.unseen.is_empty();
    if let Some(check) = &data.check {
        if seen || !check.violations.is_empty() {
            checked(check, view, page);
        }
    } else if let Some(saved) = &data.saved {
        added(saved, view, page);
    } else if data.needs_review.is_empty() {
        if !seen {
            return;
        }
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
    callout = callout.next_step(&view.save, "if it is expected");
    // A package that opens an env file reads the real keys there, whatever its environment has.
    if check.violations.iter().all(|it| it.env_file.is_none()) {
        callout = callout.next_step(&view.fake, "if not: .env API keys become fakes");
    }
    page.add(callout);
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
            entry += place(root, file, line);
        }
        entries.push(entry);
    }
    entries
}

/// What a package's accesses add up to. Listing and opening an env file cover every read.
pub fn deeds(group: &[Access]) -> String {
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
        page.line(reads_all(by));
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
            stopped_after_seconds: None,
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
            fake: "envsift exec --fake-keys -- node app.js".to_owned(),
            verbose: false,
            narrowed: false,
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
            violations: vec![listing.clone(), opened],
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
        // Without the env file in its hands, fake keys are the way to keep them from it.
        data.check = Some(Check {
            violations: vec![listing],
            unused_entries: 0,
        });
        let text = failures(&data, &view()).to_plain(80);
        let step =
            "→ envsift exec --fake-keys -- node app.js  if not: .env API keys become fakes\n";
        assert!(text.ends_with(step), "{text}");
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
    fn tells_each_fact_once_while_running() {
        let own = BTreeSet::from(["PORT".to_owned()]);
        let mut feed = Feed::new(Path::new("."), &TraceArgs::of(Vec::new()), own);
        let events = [
            r#"{"t":"load","by":"dotenv","file":".env","keys":["PORT"],"runtime":"node"}"#,
            r#"{"t":"read","var":"PORT","by":"dotenv","runtime":"node"}"#,
            r#"{"t":"read","var":"PORT","by":"app","runtime":"node"}"#,
            r#"{"t":"read","var":"PORT","by":"app","runtime":"node"}"#,
            r#"{"t":"read","var":"LANG","by":"app","runtime":"node"}"#,
            r#"{"t":"read","var":"API_TOKEN","by":"fake-pkg","runtime":"node",
                "file":"node_modules/fake-pkg/index.js","line":3}"#,
            r#"{"t":"enumerate","by":"debug","runtime":"node"}"#,
            r#"{"t":"read","var":"API_TOKEN","by":"debug","runtime":"node"}"#,
        ];
        let text = feed.news(&events.map(event)).to_plain(120);
        let expected = "envsift • dotenv loads .env\n\
                        envsift • app reads PORT\n\
                        envsift ! fake-pkg reads API_TOKEN  node_modules/fake-pkg/index.js:3\n\
                        envsift ! debug lists every variable\n";
        assert_eq!(text, expected);
        assert!(feed.news(&events.map(event)).is_empty());
    }

    #[test]
    fn never_calls_a_run_with_unseen_code_clean() {
        let events = [
            r#"{"t":"read","var":"PORT","by":"app","runtime":"node","pid":1}"#,
            r#"{"t":"start","by":"bun","runtime":"bun","pid":2}"#,
        ];
        let data = data(&events.map(event), &["API_TOKEN"]);
        let text = page(&data, &view()).to_plain(80);
        assert!(text.contains("Bun ran code"), "{text}");
        assert!(!text.contains("No package read a secret"), "{text}");
        let never = unused(&data).to_plain(80);
        assert!(never.contains("Part of the run was not seen"), "{never}");
    }

    #[test]
    fn names_a_dependency_from_its_node_modules() {
        let file = "/repo/node_modules/.pnpm/a@1/node_modules/a/index.js";
        let mut page = Page::new();
        page.line(place(Path::new("/repo/web"), file, Some(2)));
        let text = page.to_plain(120);
        assert!(text.contains("node_modules/a/index.js:2"), "{text}");
        assert!(!text.contains(".pnpm"), "{text}");
    }

    #[test]
    fn narrows_the_page_to_where_reads_happened() {
        let mut data = data(&sample(), &[]);
        data.summary.narrow(Some("fake-pkg"), None);
        let narrowed = View {
            narrowed: true,
            ..view()
        };
        let text = page(&data, &narrowed).to_plain(80);
        assert!(text.contains("Where"), "{text}");
        assert!(text.contains("node_modules/fake-pkg/index.js:3"), "{text}");
        data.summary.narrow(Some("nobody"), None);
        let text = page(&data, &narrowed).to_plain(80);
        assert!(text.contains("Nothing in this run matched"), "{text}");
    }

    #[test]
    fn lists_every_unused_variable() {
        let text = unused(&data(&sample(), &["PORT", "OLD_ONE"])).to_plain(80);
        assert!(text.contains("Never read in this run"), "{text}");
        assert!(text.contains("OLD_ONE"), "{text}");
        assert!(!text.contains("PORT"), "{text}");
        let text = unused(&data(&sample(), &["PORT"])).to_plain(80);
        assert!(text.contains("Every variable"), "{text}");
    }

    #[test]
    fn shows_what_a_second_trace_does_anew() {
        let old = data(&sample()[..1], &[]).summary;
        let new = data(&sample(), &[]).summary;
        let text = compared(&old.compare(&new), Path::new(".")).to_plain(100);
        assert!(text.contains("New in the second trace"), "{text}");
        assert!(text.contains("reads API_TOKEN"), "{text}");
        assert!(!text.contains("Only in the first trace"), "{text}");
        let text = compared(&new.compare(&new), Path::new(".")).to_plain(100);
        assert!(text.contains("Both traces did the same."), "{text}");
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
