//! Runtime trace: the JSON lines written by the `envsift trace` hooks, and their summary.
//!
//! The Node.js, Python and native (`LD_PRELOAD`) hooks append one JSON object per line to the
//! file named by `ENVSIFT_TRACE_FILE`. Events carry variable names, callers and file paths,
//! never values. [`read_jsonl`] reads such a file and skips lines it cannot parse (a process
//! that crashed mid-write, or output from a newer hook). [`summarize`] turns the events into a
//! [`TraceSummary`], and [`TraceSummary::to_report`] into the report's `trace` section.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::rules::SECRET_RULES_JSON;

/// Environment variable that tells the hooks where to append events.
pub const TRACE_FILE_ENV: &str = "ENVSIFT_TRACE_FILE";

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    /// A variable was read, or checked for presence.
    Read,
    /// All variable names were listed (spread, `Object.keys`, iteration).
    Enumerate,
    /// A variable was assigned.
    Set,
    /// A variable was removed.
    Delete,
    /// An env file was read from disk.
    Load,
}

/// Which hook recorded the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    /// The Node.js `--import` hook.
    Node,
    /// The Python `sitecustomize` hook.
    Python,
    /// The `LD_PRELOAD` getenv shim.
    Native,
}

/// One line of a trace file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEvent {
    /// What happened.
    #[serde(rename = "t")]
    pub kind: EventKind,
    /// Variable name (absent for `enumerate` and `load`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub var: Option<String>,
    /// `app`, a package or module name, or a program name for native events.
    pub by: String,
    /// Caller file, or the loaded file for `load` events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// 1-based caller line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Which hook wrote the event.
    pub runtime: Runtime,
    /// Process id.
    #[serde(default)]
    pub pid: u32,
    /// Milliseconds since the Unix epoch.
    #[serde(default)]
    pub ts: u64,
    /// How many times the hook saw this event since it last wrote it. Hooks dedupe repeated
    /// reads and flush counters, so the total is the sum over all lines.
    #[serde(default = "one", rename = "n", skip_serializing_if = "is_one")]
    pub count: u64,
    /// Names defined in the loaded file (`load` events only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
}

fn one() -> u64 {
    1
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference.
fn is_one(count: &u64) -> bool {
    *count == 1
}

/// Events read from a trace file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceLog {
    /// Events in file order.
    pub events: Vec<TraceEvent>,
    /// Lines that were not valid events.
    pub skipped: usize,
}

/// Parses trace lines. Invalid lines are counted in [`TraceLog::skipped`], never an error.
pub fn parse_jsonl(text: &str) -> TraceLog {
    let mut log = TraceLog::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<TraceEvent>(line) {
            Ok(event) => log.events.push(event),
            Err(_) => log.skipped += 1,
        }
    }
    log
}

/// Reads a trace file. Invalid UTF-8 and invalid lines are tolerated.
pub fn read_jsonl(path: &Path) -> io::Result<TraceLog> {
    let bytes = std::fs::read(path)?;
    Ok(parse_jsonl(&String::from_utf8_lossy(&bytes)))
}

/// Names assigned in an env file, in file order, without duplicates. Values are skipped,
/// including multi-line quoted values.
pub fn env_file_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    let mut open_quote: Option<char> = None;
    for line in text.lines() {
        if let Some(quote) = open_quote {
            if line.contains(quote) {
                open_quote = None;
            }
            continue;
        }
        if let Some((name, value)) = split_assignment(line) {
            if seen.insert(name.to_owned()) {
                names.push(name.to_owned());
            }
            open_quote = unclosed_quote(value);
        }
    }
    names
}

/// Splits `[export ]NAME=value` into the name and the raw value.
fn split_assignment(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
    let (name, value) = line.split_once('=')?;
    let name = name.trim_end();
    let mut chars = name.chars();
    let first = chars.next()?;
    let valid_first = first.is_ascii_alphabetic() || first == '_';
    (valid_first && chars.all(is_name_char)).then_some((name, value))
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// The quote character of a quoted value that continues on the next line.
fn unclosed_quote(value: &str) -> Option<char> {
    let value = value.trim_start();
    let quote = value.chars().next()?;
    if !matches!(quote, '"' | '\'' | '`') {
        return None;
    }
    let rest = &value[quote.len_utf8()..];
    (!rest.contains(quote)).then_some(quote)
}

/// Who read a variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallerKind {
    /// Code of the project itself.
    App,
    /// A dependency (npm package or Python distribution).
    Package,
    /// The language runtime itself (Node.js internals, the Python standard library).
    Runtime,
    /// A native program, seen by the `LD_PRELOAD` shim.
    Program,
}

impl CallerKind {
    /// Classifies the `by` field of an event.
    pub fn of(by: &str, runtime: Runtime) -> Self {
        match (runtime, by) {
            (Runtime::Native, _) => Self::Program,
            (_, "app") => Self::App,
            (Runtime::Node, "node") | (Runtime::Python, "python") => Self::Runtime,
            _ => Self::Package,
        }
    }
}

/// An env file read during the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadSummary {
    /// Path as the hook saw it (relative to the working directory when possible).
    pub file: String,
    /// Package that read the file (`dotenv`, `@next/env`, `vite`, ...) or `app`.
    pub loader: String,
    /// Hook that saw the load.
    pub runtime: Runtime,
    /// Number of names defined in the file.
    pub variables: usize,
    /// Names this file defines that an earlier loaded file defined too.
    pub overrides: Vec<String>,
    /// How many times the file was read.
    pub count: u64,
}

/// Reads of one variable by one caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadSummary {
    /// Variable name.
    pub variable: String,
    /// `app`, a package, a runtime or a program.
    pub by: String,
    /// What kind of caller `by` is.
    pub caller: CallerKind,
    /// Hook that saw the reads.
    pub runtime: Runtime,
    /// Number of reads.
    pub count: u64,
    /// First caller file, when the hook knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// First caller line, when the hook knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Everything one caller read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallerSummary {
    /// `app`, a package, a runtime or a program.
    pub by: String,
    /// What kind of caller `by` is.
    pub caller: CallerKind,
    /// Hook that saw the reads.
    pub runtime: Runtime,
    /// Distinct variables read, sorted.
    pub variables: Vec<String>,
    /// Total reads.
    pub count: u64,
}

/// A caller that listed every variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnumerationSummary {
    /// `app`, a package, a runtime or a program.
    pub by: String,
    /// Hook that saw the enumeration.
    pub runtime: Runtime,
    /// How many times.
    pub count: u64,
}

/// Assignments or removals of one variable by one caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSummary {
    /// Variable name.
    pub variable: String,
    /// `app`, a package, a runtime or a program.
    pub by: String,
    /// `set` or `delete`.
    pub kind: EventKind,
    /// How many times.
    pub count: u64,
}

/// A secret-looking variable read by a package that does not seem related to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnexpectedRead {
    /// Variable name.
    pub variable: String,
    /// Package name.
    pub by: String,
    /// Number of reads.
    pub count: u64,
}

/// What a traced run did with its environment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceSummary {
    /// Total events, counting deduplicated repeats.
    pub events: u64,
    /// Lines of the trace file that were not valid events (set by the caller).
    pub skipped_lines: usize,
    /// Distinct process ids.
    pub processes: usize,
    /// Hooks that wrote at least one event.
    pub runtimes: Vec<Runtime>,
    /// Env files read, in the order they were first read.
    pub loads: Vec<LoadSummary>,
    /// Reads per variable and caller, sorted by variable.
    pub reads: Vec<ReadSummary>,
    /// Reads grouped by caller: the app first, then packages, runtimes and programs.
    pub callers: Vec<CallerSummary>,
    /// Callers that listed every variable.
    pub enumerations: Vec<EnumerationSummary>,
    /// Assignments and removals.
    pub writes: Vec<WriteSummary>,
    /// Secret-looking variables read by unrelated packages.
    pub unexpected_reads: Vec<UnexpectedRead>,
    /// Variables defined in env files that were never read (nor mentioned in code, when scan
    /// results were given).
    pub unused: Vec<String>,
}

/// One env file load in the report's `trace` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTraceLoad {
    /// Loaded file.
    pub file: String,
    /// Package that read it, or `app`.
    pub loader: String,
    /// Number of names defined in the file.
    pub variables: usize,
    /// Names this file defines that an earlier loaded file defined too.
    pub overrides: Vec<String>,
}

/// Reads of one variable by one caller in the report's `trace` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTraceRead {
    /// Variable name.
    pub variable: String,
    /// `app` or a package (or program) name.
    pub by: String,
    /// Number of reads.
    pub count: u64,
}

/// The report's `trace` section (`Report.trace` in `packages/rules/report.schema.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTrace {
    /// Env files read during the run.
    pub loads: Vec<ReportTraceLoad>,
    /// Reads per variable and caller.
    pub reads: Vec<ReportTraceRead>,
}

impl TraceSummary {
    /// Converts the summary into the report's `trace` section. Reads of the same variable by
    /// the same caller in different runtimes are added up.
    pub fn to_report(&self) -> ReportTrace {
        let loads = self
            .loads
            .iter()
            .map(|load| ReportTraceLoad {
                file: load.file.clone(),
                loader: load.loader.clone(),
                variables: load.variables,
                overrides: load.overrides.clone(),
            })
            .collect();
        let mut counts: BTreeMap<(&str, &str), u64> = BTreeMap::new();
        for read in &self.reads {
            let key = (read.variable.as_str(), read.by.as_str());
            *counts.entry(key).or_default() += read.count;
        }
        let reads = counts
            .into_iter()
            .map(|((variable, by), count)| ReportTraceRead {
                variable: variable.to_owned(),
                by: by.to_owned(),
                count,
            })
            .collect();
        ReportTrace { loads, reads }
    }
}

/// Summarizes trace events.
///
/// `env_file_vars` are the names defined in the project's env files; `scan_mentions` are the
/// names the static scanner found in code, when available. A name is unused when it is in
/// `env_file_vars` but neither read at runtime nor mentioned.
pub fn summarize<'a, I>(
    events: &[TraceEvent],
    env_file_vars: I,
    scan_mentions: Option<&BTreeSet<String>>,
) -> TraceSummary
where
    I: IntoIterator<Item = &'a str>,
{
    let mut totals = Totals::default();
    for (order, event) in events.iter().enumerate() {
        totals.add(order, event);
    }
    let reads = totals.read_summaries();
    let read_names: BTreeSet<&str> = reads.iter().map(|read| read.variable.as_str()).collect();
    let mut unused: Vec<String> = env_file_vars
        .into_iter()
        .filter(|name| !read_names.contains(name))
        .filter(|name| scan_mentions.is_none_or(|mentions| !mentions.contains(*name)))
        .map(str::to_owned)
        .collect();
    unused.sort();
    unused.dedup();

    TraceSummary {
        events: totals.events,
        skipped_lines: 0,
        processes: totals.pids.len(),
        runtimes: totals.runtimes.iter().copied().collect(),
        loads: totals.load_summaries(),
        callers: caller_summaries(&reads),
        enumerations: totals.enumeration_summaries(),
        writes: totals.write_summaries(),
        unexpected_reads: unexpected_reads(&reads),
        reads,
        unused,
    }
}

type ReadKey = (String, String, Runtime);
type LoadKey = (String, String, Runtime);
type WriteKey = (String, String, EventKind);

#[derive(Default)]
struct ReadTotal {
    count: u64,
    file: Option<String>,
    line: Option<u32>,
}

struct LoadTotal {
    first_ts: u64,
    order: usize,
    keys: BTreeSet<String>,
    count: u64,
}

#[derive(Default)]
struct Totals {
    events: u64,
    pids: BTreeSet<u32>,
    runtimes: BTreeSet<Runtime>,
    reads: BTreeMap<ReadKey, ReadTotal>,
    loads: BTreeMap<LoadKey, LoadTotal>,
    enumerations: BTreeMap<(String, Runtime), u64>,
    writes: BTreeMap<WriteKey, u64>,
}

impl Totals {
    fn add(&mut self, order: usize, event: &TraceEvent) {
        self.events += event.count;
        self.pids.insert(event.pid);
        self.runtimes.insert(event.runtime);
        match (event.kind, event.var.as_deref()) {
            (EventKind::Read, Some(var)) => {
                let key = (var.to_owned(), event.by.clone(), event.runtime);
                let total = self.reads.entry(key).or_default();
                total.count += event.count;
                if total.file.is_none() {
                    total.file.clone_from(&event.file);
                    total.line = event.line;
                }
            }
            (EventKind::Set | EventKind::Delete, Some(var)) => {
                let key = (var.to_owned(), event.by.clone(), event.kind);
                *self.writes.entry(key).or_default() += event.count;
            }
            (EventKind::Enumerate, _) => {
                let key = (event.by.clone(), event.runtime);
                *self.enumerations.entry(key).or_default() += event.count;
            }
            (EventKind::Load, _) => self.add_load(order, event),
            _ => {}
        }
    }

    fn add_load(&mut self, order: usize, event: &TraceEvent) {
        if let Some(file) = &event.file {
            let key = (file.clone(), event.by.clone(), event.runtime);
            let total = self.loads.entry(key).or_insert_with(|| LoadTotal {
                first_ts: event.ts,
                order,
                keys: BTreeSet::new(),
                count: 0,
            });
            total.count += event.count;
            total.keys.extend(event.keys.iter().cloned());
        }
    }

    fn read_summaries(&self) -> Vec<ReadSummary> {
        let mut summaries = Vec::with_capacity(self.reads.len());
        for ((variable, by, runtime), total) in &self.reads {
            summaries.push(ReadSummary {
                variable: variable.clone(),
                by: by.clone(),
                caller: CallerKind::of(by, *runtime),
                runtime: *runtime,
                count: total.count,
                file: total.file.clone(),
                line: total.line,
            });
        }
        summaries
    }

    fn load_summaries(&self) -> Vec<LoadSummary> {
        let mut ordered: Vec<_> = self.loads.iter().collect();
        ordered.sort_by_key(|(_, total)| (total.first_ts, total.order));
        let mut defined: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut summaries = Vec::with_capacity(ordered.len());
        for ((file, loader, runtime), total) in ordered {
            let mut overrides = Vec::new();
            for key in &total.keys {
                if defined_elsewhere(&defined, key, file) {
                    overrides.push(key.clone());
                }
            }
            for key in &total.keys {
                defined.entry(key).or_default().insert(file);
            }
            summaries.push(LoadSummary {
                file: file.clone(),
                loader: loader.clone(),
                runtime: *runtime,
                variables: total.keys.len(),
                overrides,
                count: total.count,
            });
        }
        summaries
    }

    fn enumeration_summaries(&self) -> Vec<EnumerationSummary> {
        let mut summaries = Vec::with_capacity(self.enumerations.len());
        for ((by, runtime), count) in &self.enumerations {
            summaries.push(EnumerationSummary {
                by: by.clone(),
                runtime: *runtime,
                count: *count,
            });
        }
        summaries
    }

    fn write_summaries(&self) -> Vec<WriteSummary> {
        let mut summaries = Vec::with_capacity(self.writes.len());
        for ((variable, by, kind), count) in &self.writes {
            summaries.push(WriteSummary {
                variable: variable.clone(),
                by: by.clone(),
                kind: *kind,
                count: *count,
            });
        }
        summaries
    }
}

fn defined_elsewhere(defined: &BTreeMap<&str, BTreeSet<&str>>, key: &str, file: &str) -> bool {
    defined
        .get(key)
        .is_some_and(|files| files.iter().any(|other| *other != file))
}

#[derive(Default)]
struct CallerTotal<'a> {
    variables: BTreeSet<&'a str>,
    count: u64,
}

fn caller_summaries(reads: &[ReadSummary]) -> Vec<CallerSummary> {
    let mut callers: BTreeMap<(CallerKind, &str, Runtime), CallerTotal<'_>> = BTreeMap::new();
    for read in reads {
        let key = (read.caller, read.by.as_str(), read.runtime);
        let total = callers.entry(key).or_default();
        total.variables.insert(read.variable.as_str());
        total.count += read.count;
    }
    let mut summaries = Vec::with_capacity(callers.len());
    for ((caller, by, runtime), total) in callers {
        summaries.push(CallerSummary {
            by: by.to_owned(),
            caller,
            runtime,
            variables: total.variables.into_iter().map(str::to_owned).collect(),
            count: total.count,
        });
    }
    summaries
}

fn unexpected_reads(reads: &[ReadSummary]) -> Vec<UnexpectedRead> {
    let mut found: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    for read in reads {
        if read.caller == CallerKind::Package
            && is_secret_name(&read.variable)
            && !package_matches_name(&read.by, &read.variable)
        {
            let key = (read.variable.as_str(), read.by.as_str());
            *found.entry(key).or_default() += read.count;
        }
    }
    let mut unexpected = Vec::with_capacity(found.len());
    for ((variable, by), count) in found {
        unexpected.push(UnexpectedRead {
            variable: variable.to_owned(),
            by: by.to_owned(),
            count,
        });
    }
    unexpected
}

struct NameRules {
    generic: Vec<String>,
    public_prefixes: Vec<String>,
}

const FALLBACK_GENERIC_NAMES: [&str; 7] = [
    "SECRET",
    "TOKEN",
    "PASSWORD",
    "PRIVATE_KEY",
    "API_KEY",
    "ACCESS_KEY",
    "CREDENTIALS",
];

fn name_rules() -> &'static NameRules {
    static RULES: OnceLock<NameRules> = OnceLock::new();
    RULES.get_or_init(|| {
        let parsed = serde_json::from_str::<serde_json::Value>(SECRET_RULES_JSON);
        let parsed = parsed.unwrap_or_default();
        let mut generic = rule_words(&parsed, "genericNames", None);
        if generic.is_empty() {
            generic = Vec::from(FALLBACK_GENERIC_NAMES.map(str::to_owned));
        }
        NameRules {
            generic,
            public_prefixes: rule_words(&parsed, "publicPrefixes", Some("prefix")),
        }
    })
}

/// Upper-cased strings from a list in the secret rules, or from one field of its objects.
fn rule_words(rules: &serde_json::Value, list: &str, field: Option<&str>) -> Vec<String> {
    let mut words = Vec::new();
    for item in rules[list].as_array().into_iter().flatten() {
        let value = match field {
            Some(field) => &item[field],
            None => item,
        };
        if let Some(text) = value.as_str() {
            words.push(text.to_ascii_uppercase());
        }
    }
    words
}

/// Whether a variable name looks like it holds a secret: it contains one of the generic
/// secret names from the shared rules (`SECRET`, `TOKEN`, `PASSWORD`, ...) or ends in `_KEY`,
/// and has no public prefix such as `NEXT_PUBLIC_`.
pub fn is_secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let rules = name_rules();
    for prefix in &rules.public_prefixes {
        if upper.starts_with(prefix.as_str()) {
            return false;
        }
    }
    if upper.ends_with("_KEY") {
        return true;
    }
    rules.generic.iter().any(|w| upper.contains(w.as_str()))
}

/// Package name parts too generic to tie a package to a variable.
const GENERIC_WORDS: [&str; 8] = ["API", "CLIENT", "CORE", "LIB", "NODE", "SDK", "JS", "PY"];

fn is_specific_word(word: &str) -> bool {
    word.len() >= 3 && !GENERIC_WORDS.contains(&word)
}

/// Whether a package name shares a word with a variable name, for example `stripe` and
/// `STRIPE_SECRET_KEY` or `@aws-sdk/client-s3` and `AWS_SECRET_ACCESS_KEY`.
pub fn package_matches_name(package: &str, variable: &str) -> bool {
    let variable = variable.to_ascii_uppercase();
    let variable_words: BTreeSet<&str> = variable.split('_').collect();
    package
        .split(['@', '/', '-', '_', '.'])
        .map(str::to_ascii_uppercase)
        .filter(|word| is_specific_word(word))
        .any(|word| variable_words.contains(word.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: EventKind, var: Option<&str>, by: &str, runtime: Runtime) -> TraceEvent {
        TraceEvent {
            kind,
            var: var.map(str::to_owned),
            by: by.to_owned(),
            file: None,
            line: None,
            runtime,
            pid: 10,
            ts: 1_000,
            count: 1,
            keys: Vec::new(),
        }
    }

    fn read(var: &str, by: &str) -> TraceEvent {
        event(EventKind::Read, Some(var), by, Runtime::Node)
    }

    fn load(file: &str, by: &str, ts: u64, keys: &[&str]) -> TraceEvent {
        TraceEvent {
            file: Some(file.to_owned()),
            ts,
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            ..event(EventKind::Load, None, by, Runtime::Node)
        }
    }

    #[test]
    fn parses_lines_and_skips_garbage() {
        let text = concat!(
            "{\"t\":\"read\",\"var\":\"PORT\",\"by\":\"app\",\"runtime\":\"node\",",
            "\"pid\":1,\"ts\":5,\"n\":3,\"file\":\"src/a.js\",\"line\":4}\n",
            "not json\n",
            "\n",
            "{\"t\":\"enumerate\",\"by\":\"dotenv\",\"runtime\":\"node\"}\n",
            "{\"t\":\"exec\",\"by\":\"app\",\"runtime\":\"node\"}\n",
            "{\"t\":\"read\",\"var\":\"HO",
        );
        let log = parse_jsonl(text);
        assert_eq!(log.events.len(), 2);
        assert_eq!(log.skipped, 3);
        let first = &log.events[0];
        assert_eq!(first.kind, EventKind::Read);
        assert_eq!(first.var.as_deref(), Some("PORT"));
        assert_eq!(first.count, 3);
        assert_eq!(first.line, Some(4));
        assert_eq!(log.events[1].count, 1);
        assert_eq!(log.events[1].var, None);
    }

    #[test]
    fn reads_files_with_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trace.jsonl");
        let mut bytes = b"\xff\xfe\n".to_vec();
        let line = b"{\"t\":\"read\",\"var\":\"A\",\"by\":\"sh\",\"runtime\":\"native\"}";
        bytes.extend_from_slice(line);
        std::fs::write(&path, bytes).unwrap();
        let log = read_jsonl(&path).unwrap();
        assert_eq!(log.events.len(), 1);
        assert_eq!(log.skipped, 1);
        assert_eq!(log.events[0].runtime, Runtime::Native);
        assert!(read_jsonl(&dir.path().join("missing.jsonl")).is_err());
    }

    #[test]
    fn serializes_events_compactly() {
        let line = serde_json::to_string(&read("PORT", "app")).unwrap();
        let prefix = "{\"t\":\"read\",\"var\":\"PORT\",\"by\":\"app\"";
        assert!(line.starts_with(prefix));
        assert!(!line.contains("\"n\":"));
        assert!(!line.contains("\"file\":"));
        assert!(!line.contains("\"keys\":"));
    }

    #[test]
    fn extracts_env_file_names() {
        let text = "# comment\nexport A=1\nB = \"multi\nC=not a key\n\"\n1BAD=x\nD='x'\nA=2\n";
        assert_eq!(env_file_names(text), ["A", "B", "D"]);
    }

    #[test]
    fn summarizes_reads_by_caller() {
        let mut repeated = read("PORT", "app");
        repeated.count = 4;
        repeated.file = Some("src/server.js".to_owned());
        repeated.line = Some(3);
        let events = vec![
            repeated,
            read("PORT", "app"),
            read("DATABASE_URL", "app"),
            read("STRIPE_SECRET_KEY", "fake-pkg"),
            read("STRIPE_SECRET_KEY", "stripe"),
            read("NODE_ENV", "node"),
            event(EventKind::Read, Some("HOME"), "bash", Runtime::Native),
            event(EventKind::Enumerate, None, "dotenv", Runtime::Node),
            event(EventKind::Set, Some("FOO"), "dotenv", Runtime::Node),
            event(EventKind::Delete, Some("FOO"), "app", Runtime::Python),
        ];
        let summary = summarize(&events, ["PORT", "UNUSED", "MENTIONED"], None);

        assert_eq!(summary.events, 13);
        assert_eq!(summary.processes, 1);
        let runtimes = [Runtime::Node, Runtime::Python, Runtime::Native];
        assert_eq!(summary.runtimes, runtimes);
        let port = summary
            .reads
            .iter()
            .find(|read| read.variable == "PORT")
            .unwrap();
        assert_eq!(port.count, 5);
        assert_eq!(port.caller, CallerKind::App);
        assert_eq!(port.file.as_deref(), Some("src/server.js"));
        assert_eq!(port.line, Some(3));

        let kinds: Vec<_> = summary.callers.iter().map(|c| c.caller).collect();
        let expected = [
            CallerKind::App,
            CallerKind::Package,
            CallerKind::Package,
            CallerKind::Runtime,
            CallerKind::Program,
        ];
        assert_eq!(kinds, expected);
        assert_eq!(summary.callers[0].variables, ["DATABASE_URL", "PORT"]);
        assert_eq!(summary.callers[0].count, 6);

        assert_eq!(summary.unexpected_reads.len(), 1);
        assert_eq!(summary.unexpected_reads[0].by, "fake-pkg");
        assert_eq!(summary.unexpected_reads[0].variable, "STRIPE_SECRET_KEY");

        assert_eq!(summary.enumerations.len(), 1);
        assert_eq!(summary.enumerations[0].by, "dotenv");
        assert_eq!(summary.writes.len(), 2);
        assert_eq!(summary.unused, ["MENTIONED", "UNUSED"]);

        let mentions: BTreeSet<String> = ["MENTIONED".to_owned()].into();
        let summary = summarize(&events, ["PORT", "UNUSED", "MENTIONED"], Some(&mentions));
        assert_eq!(summary.unused, ["UNUSED"]);
    }

    #[test]
    fn summarizes_loads_in_order_with_overrides() {
        let events = vec![
            load(".env.local", "@next/env", 20, &["API_URL", "LOCAL_ONLY"]),
            load(".env", "@next/env", 10, &["API_URL", "PORT"]),
            load(".env", "@next/env", 30, &["API_URL", "PORT"]),
            load(".env", "dotenv", 40, &["PORT"]),
        ];
        let summary = summarize(&events, std::iter::empty(), None);
        let files: Vec<_> = summary
            .loads
            .iter()
            .map(|load| (load.file.as_str(), load.loader.as_str()))
            .collect();
        let expected = [
            (".env", "@next/env"),
            (".env.local", "@next/env"),
            (".env", "dotenv"),
        ];
        assert_eq!(files, expected);
        assert_eq!(summary.loads[0].count, 2);
        assert_eq!(summary.loads[0].variables, 2);
        assert_eq!(summary.loads[0].overrides, Vec::<String>::new());
        assert_eq!(summary.loads[1].overrides, ["API_URL"]);
        assert_eq!(summary.loads[2].overrides, Vec::<String>::new());
    }

    #[test]
    fn converts_to_the_report_section() {
        let events = vec![
            read("PORT", "app"),
            event(EventKind::Read, Some("PORT"), "app", Runtime::Python),
            read("TOKEN", "fake-pkg"),
            load(".env", "dotenv", 1, &["PORT"]),
        ];
        let report = summarize(&events, std::iter::empty(), None).to_report();
        assert_eq!(report.loads.len(), 1);
        assert_eq!(report.loads[0].loader, "dotenv");
        assert_eq!(report.loads[0].variables, 1);
        assert_eq!(report.reads.len(), 2);
        assert_eq!(report.reads[0].variable, "PORT");
        assert_eq!(report.reads[0].count, 2);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["reads"][1]["by"], "fake-pkg");
        assert_eq!(json["loads"][0]["overrides"], serde_json::json!([]));
    }

    #[test]
    fn classifies_secret_names() {
        assert!(is_secret_name("STRIPE_SECRET_KEY"));
        assert!(is_secret_name("github_token"));
        assert!(is_secret_name("SIGNING_KEY"));
        assert!(is_secret_name("DB_PASSWORD"));
        assert!(!is_secret_name("NEXT_PUBLIC_API_KEY"));
        assert!(!is_secret_name("PORT"));
        assert!(!is_secret_name("KEYBOARD"));
    }

    #[test]
    fn matches_packages_to_names() {
        let matches = package_matches_name;
        assert!(matches("stripe", "STRIPE_SECRET_KEY"));
        assert!(matches("@aws-sdk/client-s3", "AWS_SECRET_ACCESS_KEY"));
        assert!(matches("openai", "OPENAI_API_KEY"));
        assert!(!matches("fake-pkg", "STRIPE_SECRET_KEY"));
        assert!(!matches("@scope/api-client", "API_KEY"));
    }

    #[test]
    fn classifies_callers() {
        let of = CallerKind::of;
        assert_eq!(of("app", Runtime::Node), CallerKind::App);
        assert_eq!(of("node", Runtime::Node), CallerKind::Runtime);
        assert_eq!(of("python", Runtime::Python), CallerKind::Runtime);
        assert_eq!(of("requests", Runtime::Python), CallerKind::Package);
        assert_eq!(of("app", Runtime::Native), CallerKind::Program);
    }
}
