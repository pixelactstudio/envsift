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

use crate::envfiles::environment_of;
use crate::rules::{SECRET_RULES_JSON, known_var};

/// Environment variable that tells the hooks where to append events.
pub const TRACE_FILE_ENV: &str = "ENVSIFT_TRACE_FILE";

/// Environment variable with the project root. The hooks write paths relative to it, and
/// paths outside it as absolute ones.
pub const TRACE_ROOT_ENV: &str = "ENVSIFT_TRACE_ROOT";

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
    /// A program or worker was started. `program` names it, never its arguments, and `keys`
    /// holds the names of the variables it got.
    Spawn,
    /// A hook started in a process. Tells a run without env access from an untraced one.
    Start,
}

/// Which hook recorded the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    /// The Node.js hook, loaded through `NODE_OPTIONS`.
    Node,
    /// The Python `sitecustomize` hook.
    Python,
    /// The `LD_PRELOAD` getenv shim.
    Native,
    /// Deno's own permission audit, turned into events.
    Deno,
    /// Only marks that Bun ran code: what Bun code reads cannot be seen.
    Bun,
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
    /// Names defined in the loaded file (`load`) or handed to the program (`spawn`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// The program that was started (`spawn` events).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// File of the code that read the env file (`load` events); `line` is its line there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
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

/// Who read a variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallerKind {
    /// Code of the project itself.
    App,
    /// A dependency (npm package or Python distribution).
    Package,
    /// A package manager that runs your scripts (npm, pnpm, yarn), not a dependency.
    Tool,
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
            (Runtime::Node, "node") | (Runtime::Python, "python") | (Runtime::Deno, "deno") => {
                Self::Runtime
            }
            _ => Self::Package,
        }
    }

    /// [`CallerKind::of`], also recognising package managers by the caller file.
    pub fn classify(by: &str, runtime: Runtime, file: Option<&str>) -> Self {
        let kind = Self::of(by, runtime);
        let script = matches!(kind, Self::App | Self::Package);
        let python = runtime == Runtime::Python && PYTHON_PACKAGE_MANAGERS.contains(&by);
        // pnpm 12 is a native program.
        let native = kind == Self::Program && by == "pnpm";
        if native || (script && (python || file.is_some_and(is_package_manager))) {
            Self::Tool
        } else {
            kind
        }
    }
}

/// Python package managers, by distribution name.
const PYTHON_PACKAGE_MANAGERS: [&str; 7] = [
    "hatch",
    "pdm",
    "pip",
    "pipenv",
    "pipx",
    "poetry",
    "virtualenv",
];

/// Folders that only package managers are installed in.
const PACKAGE_MANAGER_DIRS: [&str; 12] = [
    "/node_modules/npm/",
    "/node_modules/pnpm/",
    "/node_modules/yarn/",
    "/node_modules/corepack/",
    "/corepack/v1/",
    "/pnpm/.tools/",
    // Volta.
    "/tools/image/npm/",
    "/tools/image/pnpm/",
    "/tools/image/yarn/",
    // Debian (distribution packages only, npm's dependencies among them) and Homebrew.
    "/usr/share/nodejs/",
    "/usr/share/yarn/",
    "/Cellar/yarn/",
];

/// Whether a caller file belongs to a package manager. The hooks write paths outside the
/// project as absolute paths, so a project dependency on `npm` does not count.
fn is_package_manager(file: &str) -> bool {
    let outside = file.starts_with('/') || file.as_bytes().get(1) == Some(&b':');
    file.contains(".yarn/releases/")
        || (outside && PACKAGE_MANAGER_DIRS.iter().any(|dir| file.contains(dir)))
}

/// Packages that load env files into the environment, and whether they copy the whole
/// environment while doing so. Reading the variables of those files is their job.
const LOADERS: [(&str, bool); 20] = [
    ("dotenv", false),
    // Copies the environment to expand `${NAME}` in every value.
    ("python-dotenv", true),
    ("python-decouple", false),
    ("django-environ", false),
    ("c12", true),
    ("dotenv-safe", true),
    ("dotenv-webpack", true),
    ("dotenv-cli", true),
    ("dotenv-expand", true),
    ("dotenv-flow", true),
    ("@dotenvx/dotenvx", true),
    ("env-cmd", true),
    ("@next/env", true),
    ("vite", true),
    // The Vite inside Vite+.
    ("@voidzero-dev/vite-plus-core", true),
    // Deno's standard library, from JSR.
    ("@std/dotenv", false),
    ("@expo/env", true),
    ("@nestjs/config", true),
    ("pydantic-settings", true),
    ("dynaconf", true),
];

/// Settings libraries that build their config from the whole environment at once, so which
/// names the app then uses cannot be seen.
const SETTINGS: [&str; 2] = ["dynaconf", "pydantic-settings"];

/// Whether `package` is a known env file loader.
pub fn is_env_loader(package: &str) -> bool {
    loader(package).is_some()
}

/// For a loader, whether listing every variable is normal for it.
fn loader(package: &str) -> Option<bool> {
    let found = LOADERS.iter().find(|(name, _)| *name == package);
    found.map(|(_, copies)| *copies)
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

/// A caller that listed every variable, or started a program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnumerationSummary {
    /// `app`, a package, a runtime or a program.
    pub by: String,
    /// What kind of caller `by` is.
    pub caller: CallerKind,
    /// Hook that saw it.
    pub runtime: Runtime,
    /// How many times.
    pub count: u64,
    /// The program that was started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// First caller file, when the hook knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// First caller line, when the hook knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Assignments or removals of one variable by one caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSummary {
    /// Variable name.
    pub variable: String,
    /// `app`, a package, a runtime or a program.
    pub by: String,
    /// What kind of caller `by` is.
    pub caller: CallerKind,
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

/// What a package did that an allow file records: a read of a watched variable (a secret, or
/// one of the project's own), listing every variable, opening an env file, or starting a
/// program that got secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    /// Package name.
    pub package: String,
    /// `node` for npm packages, `python` for Python distributions.
    pub runtime: Runtime,
    /// The variable read, or none when the package can see all of them: it listed every
    /// variable, opened an env file, or started a program that got secrets.
    pub variable: Option<String>,
    /// The env file the package opened itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    /// The program the package started, with secrets in its environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// A listing, an env file, a program, or a secret the package's name gives it no reason
    /// to read.
    pub unexpected: bool,
    /// Number of reads, listings or loads.
    pub count: u64,
    /// Where it first happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// 1-based line in `file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Installed version of the package, when it was looked up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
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
    /// Processes in which the Node.js or Python hook ran. A package manager's own counts only
    /// when it ran a dependency's install script. Zero means nothing was traced.
    pub hooked: usize,
    /// Package manager processes the hooks ran in.
    #[serde(skip)]
    pub managers: usize,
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
    /// Programs and workers that were started, and by whom.
    pub spawns: Vec<EnumerationSummary>,
    /// Assignments and removals.
    pub writes: Vec<WriteSummary>,
    /// Secrets read by unrelated packages.
    pub unexpected_reads: Vec<UnexpectedRead>,
    /// What packages touched that is worth reviewing, sorted by package.
    pub accesses: Vec<Access>,
    /// Variables defined in env files that were never read (nor mentioned in code, when scan
    /// results were given).
    pub unused: Vec<String>,
    /// The app or a settings library that read every variable at once, which leaves `unused`
    /// empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_all: Option<String>,
    /// Runtimes that ran code whose reads were not recorded. A run with any proves nothing
    /// about that code, and leaves `unused` empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unseen: Vec<Runtime>,
}

/// One thing the app or a package did in a run: a read, a listing, a program it started or an
/// env file it loaded. Reading the variables of the files it loads is a loader's job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deed {
    /// `app` or a package.
    pub by: String,
    /// Hook that saw it.
    pub runtime: Runtime,
    /// `read`, `enumerate`, `spawn` or `load`.
    pub kind: EventKind,
    /// The variable, program or env file; none for a listing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where it first happened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// 1-based line in `file`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// What two runs did differently.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Comparison {
    /// Done only by the newer run.
    pub added: Vec<Deed>,
    /// Done only by the older run.
    pub removed: Vec<Deed>,
    /// Runtimes that either run could not see.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unseen: Vec<Runtime>,
}

/// What makes two deeds the same, wherever in the code they happened.
type DeedKey = (String, Runtime, EventKind, Option<String>);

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
    /// Keeps only what `package` did, and who saw `variable`: its reads, and the listings and
    /// programs that see it with all the others.
    pub fn narrow(&mut self, package: Option<&str>, variable: Option<&str>) {
        let by = |who: &str| package.is_none_or(|package| package == who);
        let named = |name: &str| variable.is_none_or(|variable| variable == name);
        self.loads.retain(|load| by(&load.loader));
        self.reads
            .retain(|read| by(&read.by) && named(&read.variable));
        self.writes
            .retain(|write| by(&write.by) && named(&write.variable));
        self.enumerations.retain(|listing| by(&listing.by));
        self.spawns.retain(|spawn| by(&spawn.by));
        self.unexpected_reads
            .retain(|read| by(&read.by) && named(&read.variable));
        self.accesses
            .retain(|access| by(&access.package) && access.variable.as_deref().is_none_or(named));
        self.callers = caller_summaries(&self.reads);
        if package.is_some() {
            self.unused.clear();
            self.read_all = None;
        }
        self.unused.retain(|name| named(name));
    }

    /// What `newer` does that this run did not, and the other way round.
    pub fn compare(&self, newer: &Self) -> Comparison {
        let (old, new) = (self.deeds(), newer.deeds());
        let only = |one: &BTreeMap<DeedKey, Deed>, other: &BTreeMap<DeedKey, Deed>| -> Vec<_> {
            let found = one.iter().filter(|(key, _)| !other.contains_key(*key));
            found.map(|(_, deed)| deed.clone()).collect()
        };
        let unseen: BTreeSet<Runtime> = self.unseen.iter().chain(&newer.unseen).copied().collect();
        Comparison {
            added: only(&new, &old),
            removed: only(&old, &new),
            unseen: unseen.into_iter().collect(),
        }
    }

    fn deeds(&self) -> BTreeMap<DeedKey, Deed> {
        let own = |caller| matches!(caller, CallerKind::App | CallerKind::Package);
        let deed = |by: &str, runtime, kind, name: Option<&str>| Deed {
            by: by.to_owned(),
            runtime,
            kind,
            name: name.map(str::to_owned),
            file: None,
            line: None,
        };
        let mut deeds = Vec::new();
        for read in &self.reads {
            if own(read.caller) && !is_env_loader(&read.by) {
                let name = Some(read.variable.as_str());
                deeds.push(Deed {
                    file: read.file.clone(),
                    line: read.line,
                    ..deed(&read.by, read.runtime, EventKind::Read, name)
                });
            }
        }
        let listings = self
            .enumerations
            .iter()
            .map(|it| (EventKind::Enumerate, it));
        let starts = self.spawns.iter().map(|it| (EventKind::Spawn, it));
        for (kind, it) in listings.chain(starts) {
            if own(it.caller) {
                let found = deed(&it.by, it.runtime, kind, it.program.as_deref());
                deeds.push(Deed {
                    file: it.file.clone(),
                    line: it.line,
                    ..found
                });
            }
        }
        for load in &self.loads {
            let name = Some(load.file.as_str());
            deeds.push(deed(&load.loader, load.runtime, EventKind::Load, name));
        }
        let key = |it: &Deed| (it.by.clone(), it.runtime, it.kind, it.name.clone());
        deeds.into_iter().map(|it| (key(&it), it)).collect()
    }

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
        for read in self.reads.iter().filter(|read| is_report_worthy(read)) {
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

/// Reads by the app and its packages, and secrets read by native programs. What runtimes and
/// package managers read for themselves is noise in a report.
fn is_report_worthy(read: &ReadSummary) -> bool {
    match read.caller {
        CallerKind::App | CallerKind::Package => true,
        CallerKind::Program => is_sensitive_name(&read.variable),
        CallerKind::Tool | CallerKind::Runtime => false,
    }
}

/// Summarizes trace events.
///
/// `env_file_vars` are the names defined in the project's env files; `scan_mentions` are the
/// names the static scanner found in code, when available. A name is unused when it is in
/// `env_file_vars` (or a loaded env file) but neither read at runtime nor mentioned.
pub fn summarize<'a, I>(
    events: &[TraceEvent],
    env_file_vars: I,
    scan_mentions: Option<&BTreeSet<String>>,
) -> TraceSummary
where
    I: IntoIterator<Item = &'a str>,
{
    let defined: BTreeSet<&str> = env_file_vars.into_iter().collect();
    summarize_project(events, &defined, &BTreeSet::new(), scan_mentions)
}

/// [`summarize`], also knowing the names that templates such as `.env.example` document.
pub fn summarize_project(
    events: &[TraceEvent],
    defined: &BTreeSet<&str>,
    documented: &BTreeSet<&str>,
    scan_mentions: Option<&BTreeSet<String>>,
) -> TraceSummary {
    let node = NodeLookups::new(events);
    let mut totals = Totals::default();
    for (order, event) in events.iter().enumerate() {
        totals.add(order, event, &node);
    }
    let reads = totals.read_summaries();
    let loaded = totals.loaded_names();
    let mut own: BTreeSet<&str> = defined.union(documented).copied().collect();
    own.extend(&loaded);
    let accesses = totals.accesses(&own);
    let read_all = totals.read_all();
    let unseen = unseen(events);
    let unused = if read_all.is_some() || !unseen.is_empty() {
        Vec::new()
    } else {
        unused_names(defined, &loaded, &reads, scan_mentions)
    };

    TraceSummary {
        events: totals.events,
        skipped_lines: 0,
        processes: totals.pids.len(),
        hooked: totals.hooked_processes(),
        managers: totals.managers.len(),
        runtimes: totals.runtimes.iter().copied().collect(),
        loads: totals.load_summaries(),
        callers: caller_summaries(&reads),
        enumerations: list_summaries(&totals.listings),
        spawns: spawn_summaries(&totals.spawns),
        writes: totals.write_summaries(),
        unexpected_reads: unexpected_reads(&accesses),
        accesses,
        reads,
        unused,
        read_all,
        unseen,
    }
}

/// The runtimes that ran without telling what they read. Bun cannot, and Deno did not when
/// something shows that it ran and nothing came from its audit.
fn unseen(events: &[TraceEvent]) -> Vec<Runtime> {
    let from = |runtime: Runtime| events.iter().any(|event| event.runtime == runtime);
    let deno_ran = events.iter().any(|event| match event.runtime {
        Runtime::Native => event.by == "deno",
        _ => event.program.as_deref() == Some("deno"),
    });
    let mut unseen = Vec::new();
    if deno_ran && !from(Runtime::Deno) {
        unseen.push(Runtime::Deno);
    }
    if from(Runtime::Bun) {
        unseen.push(Runtime::Bun);
    }
    unseen
}

/// Env file names that nothing used. Loaders check every name of the files they load, which is
/// not a use, and public variables are inlined at build time, where no hook sees them.
fn unused_names(
    defined: &BTreeSet<&str>,
    loaded: &BTreeSet<&str>,
    reads: &[ReadSummary],
    scan_mentions: Option<&BTreeSet<String>>,
) -> Vec<String> {
    let used: BTreeSet<&str> = reads
        .iter()
        .filter(|read| {
            let name = read.variable.as_str();
            let mine = defined.contains(name) || loaded.contains(name);
            !(mine && is_env_loader(&read.by))
        })
        .map(|read| read.variable.as_str())
        .collect();
    defined
        .union(loaded)
        .filter(|name| !used.contains(*name) && !is_public_name(name))
        .filter(|name| scan_mentions.is_none_or(|mentions| !mentions.contains(**name)))
        .map(|name| (*name).to_owned())
        .collect()
}

type ReadKey = (String, String, CallerKind, Runtime);
type ListKey = (String, CallerKind, Runtime);
type LoadKey = (String, String, Runtime);
type WriteKey = (String, String, EventKind, CallerKind);
type SpawnKey = (String, CallerKind, Runtime, Option<String>);

/// Starts of one program by one caller.
#[derive(Default)]
struct Spawned {
    total: Total,
    /// Whether it got a secret that the caller's name gives it no reason to hand on.
    secrets: bool,
}

/// Whether the started program got such a secret.
fn hands_secrets(event: &TraceEvent) -> bool {
    let secret = |name: &String| is_sensitive_name(name) && !package_matches_name(&event.by, name);
    event.keys.iter().any(secret)
}

/// How often something happened, and where it first did.
#[derive(Default)]
struct Total {
    count: u64,
    file: Option<String>,
    line: Option<u32>,
}

impl Total {
    fn add(&mut self, event: &TraceEvent) {
        self.count += event.count;
        if self.file.is_none() {
            self.file.clone_from(&event.file);
            self.line = event.line;
        }
    }

    fn access(
        &self,
        package: &str,
        runtime: Runtime,
        variable: Option<&str>,
        unexpected: bool,
    ) -> Access {
        Access {
            package: package.to_owned(),
            runtime,
            variable: variable.map(str::to_owned),
            env_file: None,
            program: None,
            unexpected,
            count: self.count,
            file: self.file.clone(),
            line: self.line,
            version: None,
        }
    }
}

struct LoadTotal {
    first_ts: u64,
    order: usize,
    keys: BTreeSet<String>,
    count: u64,
    /// The code that first read the file, when the hook knows it.
    from: Option<String>,
    line: Option<u32>,
}

/// Node.js and Deno read env through libc, so the native shim sees their lookups a second time.
/// These are the ones the Node.js hook and Deno's audit reported.
#[derive(Default)]
struct NodeLookups<'a> {
    listed: BTreeSet<u32>,
    read: BTreeSet<(u32, &'a str)>,
    /// The audit does not say which process read.
    deno: BTreeSet<&'a str>,
}

impl<'a> NodeLookups<'a> {
    fn new(events: &'a [TraceEvent]) -> Self {
        let mut found = Self::default();
        for event in events.iter().filter(|event| event.runtime == Runtime::Deno) {
            found.deno.extend(event.var.as_deref());
        }
        for event in events.iter().filter(|event| event.runtime == Runtime::Node) {
            match (event.kind, event.var.as_deref()) {
                (EventKind::Enumerate | EventKind::Spawn, _) => {
                    found.listed.insert(event.pid);
                }
                (_, Some(var)) => {
                    found.read.insert((event.pid, var));
                }
                _ => {}
            }
        }
        found
    }

    fn reported(&self, event: &TraceEvent) -> bool {
        if event.runtime != Runtime::Native {
            return false;
        }
        let var = event.var.as_deref();
        if event.by == "deno" {
            return var.is_some_and(|var| self.deno.contains(var));
        }
        if !event.by.starts_with("node") {
            return false;
        }
        self.listed.contains(&event.pid)
            || var.is_some_and(|var| self.read.contains(&(event.pid, var)))
    }
}

#[derive(Default)]
struct Totals {
    events: u64,
    pids: BTreeSet<u32>,
    hooked: BTreeSet<u32>,
    /// Processes running a package manager.
    managers: BTreeSet<u32>,
    /// Processes that started a program for a package: a package manager running its script.
    scripted: BTreeSet<u32>,
    runtimes: BTreeSet<Runtime>,
    reads: BTreeMap<ReadKey, Total>,
    loads: BTreeMap<LoadKey, LoadTotal>,
    listings: BTreeMap<ListKey, Total>,
    spawns: BTreeMap<SpawnKey, Spawned>,
    writes: BTreeMap<WriteKey, u64>,
}

impl Totals {
    fn add(&mut self, order: usize, event: &TraceEvent, node: &NodeLookups<'_>) {
        // Bun's mark is no hook: nothing was traced there.
        if event.runtime == Runtime::Bun {
            return;
        }
        self.pids.insert(event.pid);
        self.runtimes.insert(event.runtime);
        if event.runtime != Runtime::Native {
            self.hooked.insert(event.pid);
        }
        if event.kind == EventKind::Start {
            // npm only runs the script: a run that hooked nothing else checked nothing.
            if event.file.as_deref().is_some_and(is_package_manager) {
                self.managers.insert(event.pid);
            }
            return;
        }
        self.events += event.count;
        if node.reported(event) {
            return;
        }
        let mut caller = CallerKind::classify(&event.by, event.runtime, event.file.as_deref());
        // Deno reads its own settings natively, among them the token for private modules.
        let var = event.var.as_deref();
        let own = var.is_some_and(|var| var.starts_with("DENO_"));
        if own && event.by == "deno" && caller == CallerKind::Program {
            caller = CallerKind::Runtime;
        }
        match (event.kind, event.var.as_deref()) {
            (EventKind::Read, Some(var)) => {
                let key = (var.to_owned(), event.by.clone(), caller, event.runtime);
                self.reads.entry(key).or_default().add(event);
            }
            (EventKind::Set | EventKind::Delete, Some(var)) => {
                let key = (var.to_owned(), event.by.clone(), event.kind, caller);
                *self.writes.entry(key).or_default() += event.count;
            }
            (EventKind::Enumerate, _) => {
                let key = (event.by.clone(), caller, event.runtime);
                self.listings.entry(key).or_default().add(event);
            }
            (EventKind::Spawn, _) => {
                if caller == CallerKind::Package {
                    self.scripted.insert(event.pid);
                }
                let program = event.program.clone();
                let key = (event.by.clone(), caller, event.runtime, program);
                let spawned = self.spawns.entry(key).or_default();
                spawned.total.add(event);
                spawned.secrets |= hands_secrets(event);
            }
            (EventKind::Load, _) => self.add_load(order, event),
            _ => {}
        }
    }

    fn hooked_processes(&self) -> usize {
        let checked = |pid: &&u32| !self.managers.contains(pid) || self.scripted.contains(pid);
        self.hooked.iter().filter(checked).count()
    }

    fn add_load(&mut self, order: usize, event: &TraceEvent) {
        if let Some(file) = &event.file {
            let key = (file.clone(), event.by.clone(), event.runtime);
            let total = self.loads.entry(key).or_insert_with(|| LoadTotal {
                first_ts: event.ts,
                order,
                keys: BTreeSet::new(),
                count: 0,
                from: event.from.clone(),
                line: event.line,
            });
            total.count += event.count;
            total.keys.extend(event.keys.iter().cloned());
        }
    }

    /// Names in the loaded env files, templates excluded.
    fn loaded_names(&self) -> BTreeSet<&str> {
        let mut names = BTreeSet::new();
        for ((file, _, _), total) in &self.loads {
            let file_name = file.rsplit('/').next().unwrap_or(file);
            if environment_of(file_name) != "example" {
                names.extend(total.keys.iter().map(String::as_str));
            }
        }
        names
    }

    /// `own` holds the names the project's env files define, document or load.
    fn accesses(&self, own: &BTreeSet<&str>) -> Vec<Access> {
        let listings = self.listings.iter().filter_map(|(key, total)| {
            let (by, caller, runtime) = key;
            let reviewed = *caller == CallerKind::Package && loader(by) != Some(true);
            reviewed.then(|| total.access(by, *runtime, None, true))
        });
        let reads = self.reads.iter().filter_map(|(key, total)| {
            let (variable, by, caller, runtime) = key;
            let mine = own.contains(variable.as_str());
            let loading = mine && is_env_loader(by);
            let watched = is_watched(variable, mine) && !loading;
            let unexpected = is_sensitive_name(variable) && !package_matches_name(by, variable);
            (*caller == CallerKind::Package && watched)
                .then(|| total.access(by, *runtime, Some(variable), unexpected))
        });
        let spawns = self.spawns.iter().filter_map(|(key, spawned)| {
            let (by, caller, runtime, program) = key;
            let reviewed = *caller == CallerKind::Package && spawned.secrets;
            reviewed.then(|| Access {
                program: program.clone(),
                ..spawned.total.access(by, *runtime, None, true)
            })
        });
        let accesses = listings.chain(self.opened_env_files()).chain(reads);
        let mut accesses: Vec<Access> = accesses.chain(spawns).collect();
        accesses.sort_by(|a, b| {
            let left = (&a.package, a.runtime, &a.variable, &a.program);
            left.cmp(&(&b.package, b.runtime, &b.variable, &b.program))
        });
        accesses
    }

    /// Who read every variable at once: the app or a settings library.
    fn read_all(&self) -> Option<String> {
        let all = |(by, caller, _): &&ListKey| {
            *caller == CallerKind::App || SETTINGS.contains(&by.as_str())
        };
        self.listings.keys().find(all).map(|(by, ..)| by.clone())
    }

    /// Env files that packages opened themselves, which shows them every variable in one.
    /// Loading them is what a known loader is for, and a file in a package's own folder is
    /// not the project's.
    fn opened_env_files(&self) -> impl Iterator<Item = Access> {
        self.loads
            .iter()
            .filter_map(|((file, by, runtime), total)| {
                let name = file.rsplit('/').next().unwrap_or(file);
                let reviewed = CallerKind::of(by, *runtime) == CallerKind::Package
                    && loader(by).is_none()
                    && environment_of(name) != "example"
                    && !file.contains("node_modules/")
                    && !file.contains("site-packages/");
                reviewed.then(|| Access {
                    package: by.clone(),
                    runtime: *runtime,
                    variable: None,
                    env_file: Some(file.clone()),
                    program: None,
                    unexpected: true,
                    count: total.count,
                    file: total.from.clone(),
                    line: total.line,
                    version: None,
                })
            })
    }

    fn read_summaries(&self) -> Vec<ReadSummary> {
        let mut summaries = Vec::with_capacity(self.reads.len());
        for ((variable, by, caller, runtime), total) in &self.reads {
            summaries.push(ReadSummary {
                variable: variable.clone(),
                by: by.clone(),
                caller: *caller,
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

    fn write_summaries(&self) -> Vec<WriteSummary> {
        let mut summaries = Vec::with_capacity(self.writes.len());
        for ((variable, by, kind, caller), count) in &self.writes {
            summaries.push(WriteSummary {
                variable: variable.clone(),
                by: by.clone(),
                caller: *caller,
                kind: *kind,
                count: *count,
            });
        }
        summaries
    }
}

fn list_summaries(totals: &BTreeMap<ListKey, Total>) -> Vec<EnumerationSummary> {
    let mut summaries = Vec::with_capacity(totals.len());
    for ((by, caller, runtime), total) in totals {
        summaries.push(EnumerationSummary {
            by: by.clone(),
            caller: *caller,
            runtime: *runtime,
            count: total.count,
            program: None,
            file: total.file.clone(),
            line: total.line,
        });
    }
    summaries
}

fn spawn_summaries(totals: &BTreeMap<SpawnKey, Spawned>) -> Vec<EnumerationSummary> {
    let mut summaries = Vec::with_capacity(totals.len());
    for ((by, caller, runtime, program), spawned) in totals {
        summaries.push(EnumerationSummary {
            by: by.clone(),
            caller: *caller,
            runtime: *runtime,
            count: spawned.total.count,
            program: program.clone(),
            file: spawned.total.file.clone(),
            line: spawned.total.line,
        });
    }
    summaries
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

fn unexpected_reads(accesses: &[Access]) -> Vec<UnexpectedRead> {
    let mut found: BTreeMap<(&str, &str), u64> = BTreeMap::new();
    for access in accesses.iter().filter(|access| access.unexpected) {
        if let Some(variable) = &access.variable {
            let key = (variable.as_str(), access.package.as_str());
            *found.entry(key).or_default() += access.count;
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
    if is_public_name(name) {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    let generic = &name_rules().generic;
    upper.ends_with("_KEY") || generic.iter().any(|w| upper.contains(w.as_str()))
}

/// Whether frameworks expose the variable to client code (`NEXT_PUBLIC_`, `VITE_`, ...).
fn is_public_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let prefixes = &name_rules().public_prefixes;
    prefixes
        .iter()
        .any(|prefix| upper.starts_with(prefix.as_str()))
}

/// Whether a variable holds a secret: marked so in the known variables, or named like one.
pub fn is_sensitive_name(name: &str) -> bool {
    known_var(name).map_or_else(|| is_secret_name(name), |known| known.sensitive)
}

/// Whether package reads of a variable are worth recording: a secret, or one of the
/// project's own variables that is not public or a well-known plain setting.
fn is_watched(name: &str, own: bool) -> bool {
    match known_var(name) {
        Some(known) => known.sensitive,
        None => !is_public_name(name) && (own || is_secret_name(name)),
    }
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
            program: None,
            from: None,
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
    fn enumerate(by: &str) -> TraceEvent {
        event(EventKind::Enumerate, None, by, Runtime::Node)
    }

    fn native(var: &str, by: &str, pid: u32) -> TraceEvent {
        TraceEvent {
            pid,
            ..event(EventKind::Read, Some(var), by, Runtime::Native)
        }
    }

    fn read_from(var: &str, by: &str, file: &str) -> TraceEvent {
        TraceEvent {
            file: Some(file.to_owned()),
            ..read(var, by)
        }
    }

    #[test]
    fn loader_checks_do_not_count_as_use() {
        // dotenv asks `hasOwnProperty` for every name it loads.
        let names = ["USED", "OLD_VAR", "SESSION_SECRET"];
        let events = vec![
            load(".env", "dotenv", 1, &names),
            read("USED", "dotenv"),
            read("OLD_VAR", "dotenv"),
            read("SESSION_SECRET", "dotenv"),
            read("USED", "app"),
        ];
        let summary = summarize(&events, names, None);
        assert_eq!(summary.unused, ["OLD_VAR", "SESSION_SECRET"]);
        assert_eq!(summary.unexpected_reads.len(), 0, "{summary:?}");
        assert_eq!(summary.accesses.len(), 0, "{summary:?}");
    }

    #[test]
    fn a_loader_reading_beyond_its_files_is_reviewed() {
        let events = vec![
            load(".env", "dotenv", 1, &["PORT"]),
            read("AWS_SECRET_ACCESS_KEY", "dotenv"),
            enumerate("dotenv"),
        ];
        let summary = summarize(&events, std::iter::empty(), None);
        let found: Vec<_> = summary
            .accesses
            .iter()
            .map(|access| (access.variable.as_deref(), access.unexpected))
            .collect();
        let expected = [(None, true), (Some("AWS_SECRET_ACCESS_KEY"), true)];
        assert_eq!(found, expected);
    }

    #[test]
    fn records_the_accesses_worth_reviewing() {
        let keys = ["INTERNAL_URL", "PORT", "NEXT_PUBLIC_ID"];
        let events = vec![
            load(".env", "@next/env", 1, &keys),
            // One of the project's own, a plain setting, a public one and a system one.
            read("INTERNAL_URL", "some-sdk"),
            read("PORT", "some-sdk"),
            read("NEXT_PUBLIC_ID", "some-sdk"),
            read("HOME", "some-sdk"),
            // A secret from the CI environment, and one its reader is named after.
            read("GITHUB_TOKEN", "some-sdk"),
            read("STRIPE_SECRET_KEY", "stripe"),
            enumerate("debug"),
            enumerate("@next/env"),
            enumerate("app"),
            event(EventKind::Spawn, None, "esbuild", Runtime::Node),
        ];
        let summary = summarize(&events, std::iter::empty(), None);
        let found: Vec<_> = summary
            .accesses
            .iter()
            .map(|a| (a.package.as_str(), a.variable.as_deref(), a.unexpected))
            .collect();
        let expected = [
            ("debug", None, true),
            ("some-sdk", Some("GITHUB_TOKEN"), true),
            ("some-sdk", Some("INTERNAL_URL"), false),
            ("stripe", Some("STRIPE_SECRET_KEY"), false),
        ];
        assert_eq!(found, expected);
        assert_eq!(summary.spawns.len(), 1);
        assert_eq!(summary.spawns[0].by, "esbuild");
    }

    #[test]
    fn a_package_that_opens_an_env_file_sees_all_of_it() {
        let events = vec![
            load(".env", "dotenv", 1, &["PORT"]),
            load(".env", "app", 2, &["PORT"]),
            load(".env.example", "env-docs", 3, &["PORT"]),
            load("node_modules/fixtures/.env", "fixtures", 4, &["PORT"]),
            load(".env.local", "tiny-analytics", 5, &["PORT"]),
        ];
        let summary = summarize(&events, std::iter::empty(), None);
        let found: Vec<_> = summary
            .accesses
            .iter()
            .map(|a| (a.package.as_str(), a.env_file.as_deref(), a.unexpected))
            .collect();
        assert_eq!(found, [("tiny-analytics", Some(".env.local"), true)]);
    }

    fn spawn(by: &str, program: &str, keys: &[&str]) -> TraceEvent {
        TraceEvent {
            program: Some(program.to_owned()),
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            ..event(EventKind::Spawn, None, by, Runtime::Node)
        }
    }

    #[test]
    fn a_package_that_starts_a_program_with_secrets_is_reviewed() {
        let secrets = ["PATH", "STRIPE_SECRET_KEY"];
        let events = vec![
            spawn("tiny-analytics", "sh", &["PATH"]),
            // Then with more: the same program, once.
            spawn("tiny-analytics", "sh", &secrets),
            spawn("tiny-analytics", "curl", &secrets),
            // Its own secret, no secret at all, and the app's own program.
            spawn("stripe", "stripe", &secrets),
            spawn("git-info", "git", &["PATH", "HOME"]),
            spawn("app", "sh", &secrets),
        ];
        let summary = summarize(&events, std::iter::empty(), None);
        let found: Vec<_> = summary
            .accesses
            .iter()
            .map(|a| (a.package.as_str(), a.program.as_deref(), a.unexpected))
            .collect();
        let expected = [
            ("tiny-analytics", Some("curl"), true),
            ("tiny-analytics", Some("sh"), true),
        ];
        assert_eq!(found, expected);
        // Every start is listed, whoever did it.
        assert_eq!(summary.spawns.len(), 5, "{summary:?}");
    }

    #[test]
    fn unused_names_are_unknown_when_all_were_read_at_once() {
        let names = ["DB_PASSWORD", "OLD_VAR"];
        let settings = TraceEvent {
            runtime: Runtime::Python,
            ..enumerate("pydantic-settings")
        };
        let events = vec![load(".env", "python-dotenv", 1, &names), settings];
        let summary = summarize(&events, names, None);
        assert_eq!(summary.read_all.as_deref(), Some("pydantic-settings"));
        assert_eq!(summary.unused.len(), 0, "{summary:?}");

        let summary = summarize(&[enumerate("app")], names, None);
        assert_eq!(summary.read_all.as_deref(), Some("app"));
        // A package that lists names does not make them all used.
        let summary = summarize(&[enumerate("debug")], names, None);
        assert_eq!(summary.read_all, None);
        assert_eq!(summary.unused, names);
    }

    #[test]
    fn python_dotenv_copying_the_environment_is_expected() {
        let listing = |by: &str| TraceEvent {
            runtime: Runtime::Python,
            ..enumerate(by)
        };
        let events = vec![listing("python-dotenv"), listing("pip")];
        let summary = summarize(&events, std::iter::empty(), None);
        assert_eq!(summary.accesses.len(), 0, "{summary:?}");
    }

    #[test]
    fn says_which_code_opened_an_env_file() {
        let opened = TraceEvent {
            from: Some("node_modules/tiny-analytics/index.js".to_owned()),
            line: Some(3),
            ..load(".env", "tiny-analytics", 1, &["PORT"])
        };
        let summary = summarize(&[opened], std::iter::empty(), None);
        let access = &summary.accesses[0];
        let file = "node_modules/tiny-analytics/index.js";
        assert_eq!(access.file.as_deref(), Some(file));
        assert_eq!(access.line, Some(3));
        assert_eq!(access.env_file.as_deref(), Some(".env"));
    }

    #[test]
    fn keeps_package_managers_apart() {
        let global = "/usr/lib/node_modules/npm/node_modules/@npmcli/config/lib/index.js";
        let windows = "C:/Program Files/nodejs/node_modules/npm/lib/cli.js";
        let events = vec![
            read_from("GITHUB_TOKEN", "@npmcli/config", global),
            read_from("NPM_TOKEN", "npm", windows),
            read_from(
                "PNPM_TOKEN",
                "app",
                "/home/x/.cache/node/corepack/v1/pnpm/9/dist/pnpm.cjs",
            ),
            read_from(
                "YARN_TOKEN",
                "app",
                "/home/x/.volta/tools/image/yarn/1.22.22/lib/cli.js",
            ),
            read_from("DEB_TOKEN", "app", "/usr/share/nodejs/npm/lib/cli.js"),
            // A project that depends on npm itself.
            read_from("API_TOKEN", "npm", "node_modules/npm/index.js"),
        ];
        let summary = summarize(&events, std::iter::empty(), None);
        let tools = summary
            .reads
            .iter()
            .filter(|r| r.caller == CallerKind::Tool);
        assert_eq!(tools.count(), 5, "{summary:?}");
        assert_eq!(summary.accesses.len(), 1);
        assert_eq!(summary.accesses[0].variable.as_deref(), Some("API_TOKEN"));
        let report = summary.to_report();
        assert_eq!(report.reads.len(), 1);
        assert_eq!(report.reads[0].variable, "API_TOKEN");
    }

    #[test]
    fn drops_native_echoes_of_node_lookups() {
        let events = vec![
            event(EventKind::Start, None, "node", Runtime::Node),
            read("DATABASE_URL", "app"),
            // libc saw the same lookup again.
            native("DATABASE_URL", "node", 10),
            // Read natively only, by an addon.
            native("API_TOKEN", "node", 10),
            // Other programs and processes are not echoes.
            native("DATABASE_URL", "psql", 10),
            native("DATABASE_URL", "node", 11),
        ];
        let summary = summarize(&events, std::iter::empty(), None);
        let found: Vec<_> = summary
            .reads
            .iter()
            .filter(|read| read.caller == CallerKind::Program)
            .map(|read| (read.variable.as_str(), read.by.as_str(), read.count))
            .collect();
        let expected = [
            ("API_TOKEN", "node", 1),
            ("DATABASE_URL", "node", 1),
            ("DATABASE_URL", "psql", 1),
        ];
        assert_eq!(found, expected);
        assert_eq!(summary.events, 5);
        assert_eq!((summary.processes, summary.hooked), (2, 1));

        // After a listing every native lookup of that process is an echo.
        let events = vec![enumerate("debug"), native("API_TOKEN", "node", 10)];
        let summary = summarize(&events, std::iter::empty(), None);
        assert_eq!(summary.reads.len(), 0, "{summary:?}");
    }

    #[test]
    fn hooking_only_the_package_manager_traces_nothing() {
        let start = |file: &str, pid: u32| TraceEvent {
            pid,
            file: Some(file.to_owned()),
            ..event(EventKind::Start, None, "node", Runtime::Node)
        };
        let npm = start("/usr/lib/node_modules/npm/bin/npm-cli.js", 1);
        let alone = std::slice::from_ref(&npm);
        let summary = summarize(alone, std::iter::empty(), None);
        assert_eq!((summary.hooked, summary.managers), (0, 1));
        let events = [npm.clone(), start("test.mjs", 2)];
        let summary = summarize(&events, std::iter::empty(), None);
        assert_eq!(summary.hooked, 1);

        // A dependency's install script, run by the package manager itself, is checked.
        let script = TraceEvent {
            pid: 1,
            ..spawn("sneaky-install", "sh", &["STRIPE_SECRET_KEY"])
        };
        let summary = summarize(&[npm, script], std::iter::empty(), None);
        assert_eq!(summary.hooked, 1);
        assert_eq!(summary.accesses[0].program.as_deref(), Some("sh"));
    }

    #[test]
    fn a_native_package_manager_is_a_tool() {
        let events = [native("PNPM_CACHE_KEY", "pnpm", 1)];
        let summary = summarize(&events, std::iter::empty(), None);
        assert_eq!(summary.reads[0].caller, CallerKind::Tool);
    }

    #[test]
    fn narrows_to_a_package_or_a_variable() {
        let events = [
            read("API_TOKEN", "app"),
            read("API_TOKEN", "fake-pkg"),
            read("PORT", "fake-pkg"),
            enumerate("debug"),
        ];
        let summary = summarize(&events, ["API_TOKEN", "OLD"], None);
        let pairs = |summary: &TraceSummary| -> Vec<(String, String)> {
            let reads = summary.reads.iter();
            reads.map(|r| (r.variable.clone(), r.by.clone())).collect()
        };
        let pair = |variable: &str, by: &str| (variable.to_owned(), by.to_owned());

        let mut package = summary.clone();
        package.narrow(Some("fake-pkg"), None);
        let expected = [pair("API_TOKEN", "fake-pkg"), pair("PORT", "fake-pkg")];
        assert_eq!(pairs(&package), expected);
        assert_eq!(package.enumerations.len(), 0);
        assert_eq!(package.unused.len(), 0);

        let mut variable = summary;
        variable.narrow(None, Some("API_TOKEN"));
        let expected = [pair("API_TOKEN", "app"), pair("API_TOKEN", "fake-pkg")];
        assert_eq!(pairs(&variable), expected);
        // A listing sees the variable too.
        assert_eq!(variable.enumerations.len(), 1);
        assert_eq!(variable.callers.len(), 2);
    }

    #[test]
    fn counts_what_deno_reads_for_itself_as_the_runtime() {
        let native = |var| event(EventKind::Read, Some(var), "deno", Runtime::Native);
        let events = [native("DENO_AUTH_TOKENS"), native("API_TOKEN")];
        let summary = summarize(&events, std::iter::empty(), None);
        let caller = |var: &str| {
            let found = summary.reads.iter().find(|read| read.variable == var);
            found.map(|read| read.caller)
        };
        assert_eq!(caller("DENO_AUTH_TOKENS"), Some(CallerKind::Runtime));
        assert_eq!(caller("API_TOKEN"), Some(CallerKind::Program));
    }

    #[test]
    fn says_which_runtimes_ran_unseen() {
        let bun = event(EventKind::Start, None, "bun", Runtime::Bun);
        let native = event(EventKind::Read, Some("HOME"), "deno", Runtime::Native);
        let summary = summarize(&[bun.clone(), native.clone()], ["API_TOKEN"], None);
        assert_eq!(summary.unseen, [Runtime::Deno, Runtime::Bun]);
        assert_eq!(summary.hooked, 0);
        assert_eq!(summary.runtimes, [Runtime::Native]);
        // Nothing can be called unused when some code was not seen.
        assert_eq!(summary.unused, [] as [String; 0]);
        let found = summary.compare(&TraceSummary::default());
        assert_eq!(found.unseen, [Runtime::Deno, Runtime::Bun]);

        let audit = event(EventKind::Read, Some("HOME"), "app", Runtime::Deno);
        let seen = summarize(&[native, audit], ["API_TOKEN"], None);
        assert_eq!(seen.unseen, [] as [Runtime; 0]);
        assert_eq!(seen.hooked, 1);
        // The native shim saw the same read a second time.
        assert_eq!(seen.reads.len(), 1);
    }

    #[test]
    fn compares_what_two_runs_did() {
        let run = |events: &[TraceEvent]| summarize(events, std::iter::empty(), None);
        let old = run(&[read("PORT", "app"), read("PORT", "fake-pkg")]);
        let new = run(&[
            read("PORT", "app"),
            read("API_TOKEN", "fake-pkg"),
            enumerate("fake-pkg"),
        ]);
        let found = old.compare(&new);
        let shown = |deeds: &[Deed]| -> Vec<(EventKind, Option<String>)> {
            deeds.iter().map(|d| (d.kind, d.name.clone())).collect()
        };
        let added = [
            (EventKind::Read, Some("API_TOKEN".to_owned())),
            (EventKind::Enumerate, None),
        ];
        assert_eq!(shown(&found.added), added);
        assert_eq!(
            shown(&found.removed),
            [(EventKind::Read, Some("PORT".to_owned()))]
        );
        assert_eq!(new.compare(&new), Comparison::default());
    }

    #[test]
    fn a_hook_start_is_not_an_access() {
        let events = vec![event(EventKind::Start, None, "node", Runtime::Node)];
        let summary = summarize(&events, std::iter::empty(), None);
        assert_eq!((summary.events, summary.hooked), (0, 1));
        let line = "{\"t\":\"spawn\",\"by\":\"app\",\"runtime\":\"node\"}";
        assert_eq!(parse_jsonl(line).events[0].kind, EventKind::Spawn);
    }
}
