//! `envsift trace`: record env file loads and variable reads at runtime, and check what
//! packages read against an allow file.
//!
//! Writes the Node.js and Python hooks to a cache directory, runs the command with
//! `NODE_OPTIONS`, `PYTHONPATH`, `LD_PRELOAD` (Linux, when the native shim is found) and
//! `ENVSIFT_TRACE_FILE` set, passes its exit code on and summarizes the trace. Deno records its
//! reads itself (`deno`); Bun is only marked as run, since its reads cannot be seen. The
//! command's output is scrubbed like `envsift exec`'s. The trace holds names, callers and file
//! paths, never values. [`live`] follows a run while it goes.

mod allow;
#[cfg_attr(not(unix), allow(dead_code))]
mod deno;
mod hooks;
pub mod live;
mod print;
mod versions;

pub(crate) use hooks::cache_dir;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::Args;
use envsift_core::envfiles;
use envsift_core::trace::{self, Access, Runtime, TraceEvent, TraceSummary};
use serde::Serialize;

use self::allow::AllowFile;
pub use self::allow::DEFAULT_ALLOW_FILE;
use self::hooks::{InstalledHooks, Native};
pub use self::print::{deeds, why_unseen};

use super::{CommandResult, Context};

use crate::broker::caller::Person;
use crate::broker::lock::{self, Launch};
use crate::broker::{process, project_base, values};
use crate::error::{CliError, ExitStatus};
use crate::output::Output;
use crate::share::files::check_link;
use crate::share::{child, prompt};

const DEFAULT_OUT: &str = "envsift-trace.jsonl";

const NATIVE_DISABLED: &str = "Native tracing is off (ENVSIFT_TRACE_LIB is empty).";
const NATIVE_UNSUPPORTED: &str = "Native tracing needs Linux; tracing Node.js and Python only.";

/// A check or a save of a run without a hooked process would say nothing is wrong.
const NOTHING_TRACED: &str = "nothing was traced, so no package could be checked";
const NOTHING_TRACED_WHY: &str = "The hooks need a Node.js, Python or Deno process besides the \
                                  package manager, and some task runners drop PYTHONPATH.";
const NOTHING_TRACED_NEXT: &str = "trace the command that starts your app, such as `node app.js`";
/// The same for a run with code that was not watched: why, and what to do.
const UNSEEN_BUN: [&str; 2] = [
    "Bun code cannot be traced: `Bun.env` cannot be watched.",
    "run that part with Node.js, or trace the rest on its own",
];
const UNSEEN_DENO: [&str; 2] = [
    "Deno records what it reads only from version 2.5 on, not on Windows.",
    "use Deno 2.5 or newer on Linux or macOS, or trace the rest on its own",
];

/// Its ` -- ` is how `envsift trace npm start` gets told where the command belongs.
const USAGE: &str = "envsift trace [OPTIONS] -- <COMMAND>...\n       \
                     envsift trace --compare <OLD> <NEW>";

/// Arguments for `envsift trace`.
#[derive(Debug, Clone, Args)]
#[command(override_usage = USAGE)]
pub struct TraceArgs {
    /// Where to write the trace (JSON lines).
    #[arg(long, value_name = "FILE", default_value = DEFAULT_OUT)]
    pub out: PathBuf,

    /// Also write the result as JSON to FILE, leaving the command's output where it is.
    #[arg(long, value_name = "FILE")]
    pub summary: Option<PathBuf>,

    /// Add what packages read to the allow file, .envsift/packages.toml unless FILE is given.
    #[arg(
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = DEFAULT_ALLOW_FILE,
        conflicts_with = "check"
    )]
    pub save: Option<PathBuf>,

    /// For CI: fail when a package reads anything the allow file does not list.
    #[arg(
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = DEFAULT_ALLOW_FILE
    )]
    pub check: Option<PathBuf>,

    /// Do not hide secrets in the output, and connect the command to your terminal. Only for
    /// people: agents cannot use it.
    #[arg(long)]
    pub raw: bool,

    /// Show each variable, file and program as it happens, while the command runs.
    #[arg(long)]
    pub live: bool,

    /// Stop the command after this long, such as 10s or 2m, and show what it did. The command
    /// gets no input.
    #[arg(long = "for", value_name = "TIME", value_parser = parse_time, conflicts_with = "raw")]
    pub time_limit: Option<Duration>,

    /// Only show what this package did (`app` for your own code).
    #[arg(long, value_name = "NAME", conflicts_with_all = ["save", "check"])]
    pub package: Option<String>,

    /// Only show who read this variable.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["save", "check"])]
    pub var: Option<String>,

    /// Only list the variables of your env files that nothing read.
    #[arg(long, conflicts_with_all = ["save", "check", "package"])]
    pub unused: bool,

    /// Show what a second trace file does that a first one did not, without running anything.
    #[arg(
        long,
        num_args = 2,
        value_names = ["OLD", "NEW"],
        conflicts_with_all = [
            "command", "save", "check", "raw", "live", "time_limit", "summary", "unused",
            "package", "var",
        ]
    )]
    pub compare: Option<Vec<PathBuf>>,

    /// Command to run, after `--`.
    #[arg(
        last = true,
        required_unless_present = "compare",
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

impl TraceArgs {
    /// `command`, with every option at its default.
    pub fn of(command: Vec<String>) -> Self {
        Self {
            out: PathBuf::from(DEFAULT_OUT),
            summary: None,
            save: None,
            check: None,
            raw: false,
            live: false,
            time_limit: None,
            package: None,
            var: None,
            unused: false,
            compare: None,
            command,
        }
    }
}

/// What `envsift trace` found. `--json` prints it, and `--summary` writes it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceData {
    /// Absolute path of the trace file.
    pub trace_file: String,
    /// Exit code of the traced command.
    pub exit_code: u8,
    /// Secrets and listings by packages that the allow file does not cover.
    pub needs_review: Vec<Access>,
    /// The result of `--check`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
    /// The result of `--save`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved: Option<Saved>,
    /// The allow file that was read, if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_file: Option<String>,
    /// Whether the run could be checked: a hook saw the program, or an install ran no script.
    #[serde(skip)]
    pub traced: bool,
    /// Set when `--for` stopped the command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_after_seconds: Option<u64>,
    /// What the run did.
    #[serde(flatten)]
    pub summary: TraceSummary,
}

/// How a run compares with the allow file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    /// What packages did that the file does not allow.
    pub violations: Vec<Access>,
    /// Entries of the file that nothing in this run used.
    pub unused_entries: usize,
}

/// What `--save` added.
#[derive(Debug, Serialize)]
pub struct Saved {
    /// Accesses that were not in the file before.
    pub added: Vec<Access>,
}

/// Runs `envsift trace`.
pub fn run(ctx: &Context, args: &TraceArgs) -> CommandResult {
    if let Some(files) = &args.compare {
        return compare(ctx, files);
    }
    let mut data = collect(ctx, args)?;
    if args.package.is_some() || args.var.is_some() {
        let (package, variable) = (args.package.as_deref(), args.var.as_deref());
        data.summary.narrow(package, variable);
        let kept = &data.summary.accesses;
        data.needs_review.retain(|access| kept.contains(access));
    }
    if let Some(file) = &args.summary {
        write_summary(&ctx.root.join(file), &data)?;
    }
    show(ctx, args, &data)?;
    status(args, &data)
}

/// Runs the command under the hooks and sums up what it did, applying the allow file. The
/// command's output passes through, scrubbed unless `--raw`; with `--json` its standard output
/// goes to standard error.
pub fn collect(ctx: &Context, args: &TraceArgs) -> Result<TraceData, CliError> {
    if args.raw {
        Person::at_terminal()?;
    }
    let run = Run::prepare(ctx, args, prompt::interactive())?;
    let (exit_code, timed_out) = trace_command(ctx, &run)?;
    run.finished(exit_code, timed_out)
}

/// A run: where it writes, and what it is held against.
struct Run {
    root: PathBuf,
    args: TraceArgs,
    trace_file: PathBuf,
    allow_path: PathBuf,
    allow: Option<AllowFile>,
    /// The names in the env files when the command started.
    names: EnvNames,
}

impl Run {
    /// Reads the allow file and empties the trace file, before the command runs. With `can_ask`
    /// a person can say that a link out of the project is theirs.
    fn prepare(ctx: &Context, args: &TraceArgs, can_ask: bool) -> Result<Self, CliError> {
        let allow_path = ctx.root.join(allow_name(args));
        let trace_file = absolute(&ctx.root.join(&args.out))?;
        check_links(ctx, args, &allow_path, &trace_file, can_ask)?;
        let allow = read_allow_file(ctx, args, &allow_path)?;
        if let Err(error) = fs::write(&trace_file, b"") {
            return Err(CliError::io("could not create the trace file", error));
        }
        Ok(Self {
            root: ctx.root.clone(),
            args: args.clone(),
            trace_file,
            allow_path,
            allow,
            names: env_names(&ctx.root),
        })
    }

    /// Sums up what the hooks wrote and holds it against the allow file.
    fn data(&self, events: &[TraceEvent], exit_code: u8, names: &EnvNames) -> TraceData {
        let defined = names.defined.iter().map(String::as_str).collect();
        let documented = names.documented.iter().map(String::as_str).collect();
        let mut summary = trace::summarize_project(events, &defined, &documented, None);
        keep_expanded(&mut summary.unused, &names.expands);
        // The native shim shows that Deno ran, but only Linux has it.
        let told = summary.runtimes.contains(&Runtime::Deno);
        let known = summary.unseen.contains(&Runtime::Deno);
        if starts_deno(&self.args.command) && !told && !known {
            summary.unseen.insert(0, Runtime::Deno);
            summary.unused.clear();
        }
        for access in &mut summary.accesses {
            access.version = versions::find(&self.root, access);
        }

        // A run that was not hooked proves nothing, so it is neither checked nor saved.
        let args = &self.args;
        let traced = summary.hooked > 0 || (summary.managers > 0 && installs(&args.command));
        let allow = self.allow.as_ref();
        let checked = allow.filter(|_| args.check.is_some() && traced);
        let check = checked.map(|allow| {
            let denied = summary.accesses.iter().filter(|a| !allow.allows(a));
            Check {
                violations: denied.cloned().collect(),
                unused_entries: allow.unused_entries(&summary.accesses),
            }
        });
        let needs_review = summary
            .accesses
            .iter()
            .filter(|access| access.unexpected)
            .filter(|access| !allow.is_some_and(|file| file.allows(access)))
            .cloned()
            .collect();

        TraceData {
            trace_file: self.trace_file.display().to_string(),
            exit_code,
            needs_review,
            check,
            saved: None,
            allow_file: allow.map(|_| allow_name(args).display().to_string()),
            traced,
            stopped_after_seconds: None,
            summary,
        }
    }

    /// The data of a run that ended, saved to the allow file for `--save`.
    fn finished(&self, exit_code: u8, timed_out: bool) -> Result<TraceData, CliError> {
        // Being stopped by `--for` is how such a run is meant to end.
        let exit_code = if timed_out { 0 } else { exit_code };
        let log = match trace::read_jsonl(&self.trace_file) {
            Ok(log) => log,
            Err(error) => return Err(CliError::io("could not read the trace file", error)),
        };
        // Env files that the command made count too.
        let mut data = self.data(&log.events, exit_code, &env_names(&self.root));
        data.summary.skipped_lines = log.skipped;
        if timed_out {
            let limit = self.args.time_limit;
            data.stopped_after_seconds = limit.map(|limit| limit.as_secs().max(1));
        }
        if self.args.save.is_some() && data.traced && data.summary.unseen.is_empty() {
            let mut allow = self.allow.clone().unwrap_or_default();
            data.saved = Some(save(&mut allow, &self.allow_path, &data.summary.accesses)?);
            data.needs_review.retain(|access| !allow.allows(access));
        }
        Ok(data)
    }
}

/// The command with the hooks in its environment, the hooks, the native shim, and Deno's record
/// of the run, which is collected until it is dropped.
fn hooked_command(
    ctx: &Context,
    args: &TraceArgs,
    trace_file: &Path,
) -> Result<(Command, InstalledHooks, Native, Option<deno::Audit>), CliError> {
    let lookup = process_env;
    let cache = hooks::cache_dir(&ctx.paths.state, &lookup);
    let root = absolute(&ctx.root)?;
    let installed = match hooks::install(&cache, trace_file, &root) {
        Ok(installed) => installed,
        Err(error) => return Err(no_hooks(&cache, error)),
    };
    let exe = std::env::current_exe().ok();
    let native = hooks::find_native(&lookup, exe.as_deref());
    let vars = hooks::child_env(&installed, trace_file, &root, &native, &lookup);

    let Some((program, rest)) = args.command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    let mut command = Command::new(child::program(program, &ctx.root));
    command.args(rest).current_dir(&ctx.root).envs(vars);
    // Without the pipe a Deno run is reported as not seen.
    let folder = installed.node.parent().unwrap_or(&cache);
    let audit = deno::Audit::start(folder, trace_file, &root).unwrap_or_default();
    if let Some(audit) = &audit {
        command.envs(audit.env());
    }
    Ok((command, installed, native, audit))
}

fn no_hooks(cache: &Path, error: io::Error) -> CliError {
    let context = format!("could not write the trace hooks to {}", cache.display());
    let failed = CliError::io(context, error);
    if !lock::is_inside() {
        return failed;
    }
    // A lock may keep the cache read-only: a hook changed in there would run outside later.
    failed.next_step(
        "in `envsift agent run` the cache folder may be read-only: set \
         `ENVSIFT_CACHE_DIR=\"$(mktemp -d)\"` for this run, or trace outside the agent",
    )
}

/// Runs the command under the hooks. Returns its exit code, and whether `--for` stopped it.
fn trace_command(ctx: &Context, run: &Run) -> Result<(u8, bool), CliError> {
    let args = &run.args;
    let output = ctx.output;
    let (mut command, installed, native, audit) = hooked_command(ctx, args, &run.trace_file)?;
    output.detail(&format!("Node.js hook: {}", installed.node.display()));
    output.detail(&format!("Python hook: {}", installed.python_dir.display()));
    note_native(output, &native);

    let program = args.command.first().map_or("", String::as_str);
    if args.raw {
        if output.is_json() {
            command.stdout(io::stderr());
        }
        let exit_code = follow_live(run, output, |_| {
            // Dropped with the closure, so Deno's last reads are in before the last look.
            let _audit = audit;
            child::run(&mut command, program)
        })?;
        return Ok((exit_code, false));
    }
    // The command reads the project's secrets itself, so they are hidden like `exec` does.
    let (scrubber, _) = values::scrub_set(ctx, None, None, None)?;
    let mut launch = Launch::from(command);
    let stdout: Box<dyn Write + Send> = if output.is_json() {
        Box::new(io::stderr())
    } else {
        Box::new(io::stdout())
    };
    let stop = args.time_limit.map(|limit| live::Stop::after(Some(limit)));
    if let Some(stop) = &stop {
        stop.on_signals()?;
    }
    follow_live(run, output, |open| -> Result<(u8, bool), CliError> {
        let _audit = audit;
        let out = live::Lines {
            to: stdout,
            open: Arc::clone(&open),
        };
        let errors = live::Lines {
            to: io::stderr(),
            open,
        };
        let Some(stop) = &stop else {
            let finished =
                process::run_streaming_into(&mut launch, program, &scrubber, out, errors, |_| {})?;
            return Ok((finished.exit_code, false));
        };
        let (finished, timed_out) =
            live::run_stoppable(&mut launch, program, &scrubber, out, errors, stop)?;
        Ok((finished.exit_code, timed_out))
    })
}

/// Runs the command, printing with `--live` what it does while it does it. The command gets the
/// flag that says whether its output stands in the middle of a line.
fn follow_live<T>(run: &Run, output: Output, command: impl FnOnce(Arc<AtomicBool>) -> T) -> T {
    let open = Arc::new(AtomicBool::new(false));
    if !run.args.live || output.is_quiet() {
        return command(open);
    }
    let mut feed = print::Feed::new(&run.root, &run.args, run.names.defined.clone());
    let watched = Arc::clone(&open);
    let each = move |events: Vec<TraceEvent>| {
        live::line_end(&watched);
        feed.tell(output, &events, &watched);
    };
    live::follow(run.trace_file.clone(), each, || command(open))
}

/// Shows what the second trace file does that the first did not, and the other way round.
fn compare(ctx: &Context, files: &[PathBuf]) -> CommandResult {
    let [old, new] = files else {
        return Err(CliError::Usage("--compare takes two trace files".into()));
    };
    let names = env_names(&ctx.root);
    let read = |file: &Path| -> Result<TraceSummary, CliError> {
        let log = trace::read_jsonl(&ctx.root.join(file))
            .map_err(|error| CliError::io(format!("could not read {}", file.display()), error))?;
        let defined = names.defined.iter().map(String::as_str).collect();
        let documented = names.documented.iter().map(String::as_str).collect();
        Ok(trace::summarize_project(
            &log.events,
            &defined,
            &documented,
            None,
        ))
    };
    let found = read(old)?.compare(&read(new)?);
    if ctx.output.is_json() {
        ctx.output.json(&found)?;
    } else {
        ctx.output.page(&print::compared(&found, &ctx.root));
    }
    Ok(ExitStatus::Success)
}

/// The allow file as named by `--check` or `--save`, or the default one.
fn allow_name(args: &TraceArgs) -> &Path {
    let chosen = args.check.as_deref().or(args.save.as_deref());
    chosen.unwrap_or(Path::new(DEFAULT_ALLOW_FILE))
}

/// A cloned repository can bring links at the paths that trace writes on its own. A path that a
/// person typed is theirs.
fn check_links(
    ctx: &Context,
    args: &TraceArgs,
    allow_path: &Path,
    trace_file: &Path,
    can_ask: bool,
) -> Result<(), CliError> {
    // This file is emptied before every run, so no link is followed, also not one that stays in
    // the project: it could lead to an env file.
    if args.out == Path::new(DEFAULT_OUT) && trace_file.is_symlink() {
        let message = format!("{DEFAULT_OUT} is a link, and trace empties that file");
        let error = CliError::failed("trace_link", message);
        return Err(error.next_step("delete the link, or name the file with `--out`"));
    }
    // A link to another file of the project fails when that file is read as an allow file.
    if args.save.is_some() && allow_name(args) == Path::new(DEFAULT_ALLOW_FILE) {
        // The folder while there is no file, so that the message shows where the link leads.
        // What is not there yet is made inside the project.
        let folder = allow_path.parent().unwrap_or(&ctx.root);
        let there = |path: &&Path| path.exists() || path.is_symlink();
        if let Some(path) = [allow_path, folder].into_iter().find(there) {
            check_link(&project_base(&ctx.root), path, can_ask)?;
        }
    }
    Ok(())
}

/// Reads the allow file before the command runs, so a missing or broken one fails fast. A
/// plain run only uses the file to leave out what was accepted, and warns when it cannot.
fn read_allow_file(
    ctx: &Context,
    args: &TraceArgs,
    path: &Path,
) -> Result<Option<AllowFile>, CliError> {
    let found = AllowFile::read(path);
    if args.check.is_some() {
        if let Some(file) = found? {
            return Ok(Some(file));
        }
        let file = allow_name(args).display();
        let message = format!("there is no {file} to check against");
        let create = format!("create it with `{}`", suggest(ctx, args, "--save"));
        return Err(CliError::Usage(message).next_step(create));
    }
    if args.save.is_some() {
        return Ok(Some(found?.unwrap_or_default()));
    }
    match found {
        Ok(file) => Ok(file),
        Err(error) => {
            ctx.output.warn(&error.to_string());
            Ok(None)
        }
    }
}

/// Adds what packages did in a run in `root` to the default allow file, as `--save` does.
pub fn accept(root: &Path, accesses: &[Access]) -> Result<Saved, CliError> {
    let path = root.join(DEFAULT_ALLOW_FILE);
    let mut allow = AllowFile::read(&path)?.unwrap_or_default();
    save(&mut allow, &path, accesses)
}

/// Adds what the run did to the allow file, and writes it when that changed something.
fn save(allow: &mut AllowFile, path: &Path, accesses: &[Access]) -> Result<Saved, CliError> {
    let added: Vec<Access> = accesses
        .iter()
        .filter(|access| !allow.allows(access))
        .cloned()
        .collect();
    for access in &added {
        allow.add(access);
    }
    if !added.is_empty() || !path.exists() {
        allow.write(path)?;
    }
    Ok(Saved { added })
}

/// Prints the result: JSON on stdout, or a page on stderr, which leaves stdout to the command.
/// `--quiet` still says what failed a check.
fn show(ctx: &Context, args: &TraceArgs, data: &TraceData) -> Result<(), CliError> {
    let output = ctx.output;
    if output.is_json() {
        return output.json(data);
    }
    // The error that follows says it all.
    if nothing_to_check(args, data) {
        return Ok(());
    }
    if args.unused {
        output.aside(&print::unused(data));
        return Ok(());
    }
    let view = print::View {
        root: ctx.root.clone(),
        trace_file: args.out.display().to_string(),
        allow_file: allow_name(args).display().to_string(),
        save: suggest(ctx, args, "--save"),
        check: suggest(ctx, args, "--check"),
        fake: print::envsift_line(&ctx.root, &["exec", "--fake-keys"], &args.command),
        verbose: output.is_verbose(),
        narrowed: args.package.is_some() || args.var.is_some(),
    };
    if output.is_quiet() {
        Output::plain().aside(&print::failures(data, &view));
    } else {
        output.aside(&print::page(data, &view));
    }
    Ok(())
}

/// The command that runs this again with `flag`.
fn suggest(ctx: &Context, args: &TraceArgs, flag: &str) -> String {
    let file = args.check.as_deref().or(args.save.as_deref());
    let file = file.filter(|file| *file != Path::new(DEFAULT_ALLOW_FILE));
    print::command_line(flag, &ctx.root, file, &args.command)
}

/// Whether the run was to be checked or saved, and nothing in it was traced.
fn nothing_to_check(args: &TraceArgs, data: &TraceData) -> bool {
    let must_trace = args.check.is_some() || args.save.is_some();
    data.exit_code == 0 && must_trace && !data.traced
}

/// Whether `command` only installs packages. Their install scripts are all there is to check,
/// and a run of the package manager that started none is clean.
fn installs(command: &[String]) -> bool {
    let mut words = command.iter().map(String::as_str);
    let program = Path::new(words.next().unwrap_or_default()).file_stem();
    let verb = words.find(|word| !word.starts_with('-'));
    match program.and_then(OsStr::to_str).unwrap_or_default() {
        "npm" => matches!(
            verb,
            Some("install" | "i" | "ci" | "add" | "rebuild" | "update")
        ),
        "pnpm" => matches!(verb, Some("install" | "i" | "add" | "rebuild" | "update")),
        "yarn" => matches!(verb, None | Some("install" | "add" | "rebuild" | "up")),
        _ => false,
    }
}

/// Whether the command is Deno itself.
fn starts_deno(command: &[String]) -> bool {
    let program = command.first().map(Path::new);
    program.and_then(Path::file_stem) == Some(OsStr::new("deno"))
}

/// `10s`, `500ms`, `2m` or a number of seconds.
fn parse_time(text: &str) -> Result<Duration, String> {
    let digits = text.find(|c: char| !c.is_ascii_digit());
    let (number, unit) = text.split_at(digits.unwrap_or(text.len()));
    let millis = match unit {
        "" | "s" => 1000,
        "ms" => 1,
        "m" => 60_000,
        _ => return Err("use ms, s or m, as in `10s`".into()),
    };
    match number.parse::<u64>() {
        Ok(number) if number > 0 => Ok(Duration::from_millis(number.saturating_mul(millis))),
        _ => Err("give a time above zero, as in `10s`".into()),
    }
}

/// The command's exit code wins; then a run that could not be checked, then violations.
fn status(args: &TraceArgs, data: &TraceData) -> CommandResult {
    if data.exit_code != 0 {
        return Ok(ExitStatus::Code(data.exit_code));
    }
    let failed = |check: &Check| !check.violations.is_empty();
    if data.check.as_ref().is_some_and(failed) {
        return Ok(ExitStatus::Findings);
    }
    let must_check = args.check.is_some() || args.save.is_some();
    if must_check && !data.summary.unseen.is_empty() {
        let done = if args.save.is_some() {
            "saved"
        } else {
            "checked"
        };
        let message = format!("part of the run could not be seen, so it was not {done}");
        let bun = data.summary.unseen.contains(&Runtime::Bun);
        let [why, next] = if bun { UNSEEN_BUN } else { UNSEEN_DENO };
        let error = CliError::failed("trace_unseen", message).why(why);
        return Err(error.next_step(next));
    }
    if nothing_to_check(args, data) {
        let error = CliError::failed("trace_empty", NOTHING_TRACED);
        let error = error.why(NOTHING_TRACED_WHY);
        return Err(error.next_step(NOTHING_TRACED_NEXT));
    }
    Ok(ExitStatus::Success)
}

fn write_summary(path: &Path, data: &TraceData) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(data)?;
    let context = format!("could not write {}", path.display());
    fs::write(path, text).map_err(|error| CliError::io(context, error))
}

fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn absolute(path: &Path) -> Result<PathBuf, CliError> {
    match std::path::absolute(path) {
        Ok(path) => Ok(path),
        Err(error) => Err(CliError::io("could not resolve a path", error)),
    }
}

fn note_native(output: Output, native: &Native) {
    match native {
        Native::Library(path) => {
            let shown = path.display();
            output.detail(&format!("Native shim: {shown}"));
        }
        Native::Disabled => output.detail(NATIVE_DISABLED),
        Native::Missing(note) => output.warn(&format!("Native tracing is off: {note}")),
        Native::Unsupported => output.warn(NATIVE_UNSUPPORTED),
    }
}

/// What the project's env files say about names.
#[derive(Debug, Default)]
struct EnvNames {
    /// Defined in an env file.
    defined: BTreeSet<String>,
    /// Documented in a template such as `.env.example`.
    documented: BTreeSet<String>,
    /// The names that a defined name's value expands, as in `URL=postgres://${DB_USER}@db`.
    expands: BTreeMap<String, BTreeSet<String>>,
}

fn env_names(root: &Path) -> EnvNames {
    let mut names = EnvNames::default();
    for file in envfiles::discover(root).unwrap_or_default() {
        if file.is_example() {
            let keys = file.document.keys().into_iter().map(str::to_owned);
            names.documented.extend(keys);
            continue;
        }
        for entry in &file.document.entries {
            names.defined.insert(entry.key.clone());
            let expands = names.expands.entry(entry.key.clone()).or_default();
            let names = entry.readings().flat_map(expanded);
            expands.extend(names.map(str::to_owned));
        }
    }
    names
}

/// The names a value expands: `$NAME` and `${NAME}`, those in defaults included.
fn expanded(value: &str) -> impl Iterator<Item = &str> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    value.split('$').skip(1).filter_map(move |rest| {
        let rest = rest.strip_prefix('{').unwrap_or(rest);
        let name = rest.split(|c| !word(c)).next().unwrap_or_default();
        (!name.is_empty()).then_some(name)
    })
}

/// Takes out of `unused` the names that a used variable's value expands: code that reads the
/// whole URL needs the parts it is built from.
fn keep_expanded(unused: &mut Vec<String>, expands: &BTreeMap<String, BTreeSet<String>>) {
    let needed = |unused: &[String]| {
        unused.iter().position(|name| {
            let mut users = expands.iter().filter(|(_, names)| names.contains(name));
            users.any(|(user, _)| !unused.contains(user))
        })
    };
    while let Some(index) = needed(unused) {
        unused.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set<const N: usize>(names: [&str; N]) -> BTreeSet<String> {
        names.map(str::to_owned).into()
    }

    #[test]
    fn finds_names_in_env_files_at_any_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("apps/web")).unwrap();
        fs::write(root.join(".env"), "A=1\nB=2\n").unwrap();
        fs::write(root.join("apps/web/.env.local"), "C=3\n").unwrap();
        fs::write(root.join(".env.example"), "EXAMPLE=\n").unwrap();
        fs::write(root.join(".envrc"), "export D=4\n").unwrap();
        let names = env_names(root);
        assert_eq!(names.defined, set(["A", "B", "C"]));
        assert_eq!(names.documented, set(["EXAMPLE"]));
        let missing = env_names(&root.join("missing"));
        assert_eq!(missing.defined, set([]));
    }

    #[test]
    fn keeps_the_parts_of_a_used_value() {
        let dir = tempfile::tempdir().unwrap();
        let env = "DB_USER=a\nDB_HOST=b\nOLD=$DB_USER\n\
                   DB_URL=postgres://${DB_USER}@${HOST:-$DB_HOST}\n";
        fs::write(dir.path().join(".env"), env).unwrap();
        let mut unused = ["DB_HOST", "DB_USER", "OLD"].map(str::to_owned).to_vec();
        keep_expanded(&mut unused, &env_names(dir.path()).expands);
        assert_eq!(unused, ["OLD"]);
    }

    #[test]
    fn knows_deno_by_the_name_of_its_program() {
        let command = |program: &str| [program.to_owned(), "run".to_owned()];
        assert!(starts_deno(&command("deno")));
        assert!(starts_deno(&command("/usr/local/bin/deno")));
        assert!(!starts_deno(&command("node")));
        assert!(!starts_deno(&[]));
    }

    #[test]
    fn knows_commands_that_only_install() {
        let command = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let install = ["npm ci", "npm i x.tgz", "pnpm add x", "yarn"];
        for line in install {
            assert!(installs(&command(line)), "{line}");
        }
        let other = ["npm test", "npm run build", "pnpm dev", "node i.js"];
        for line in other {
            assert!(!installs(&command(line)), "{line}");
        }
    }

    #[test]
    fn reads_time_limits() {
        assert_eq!(parse_time("10s"), Ok(Duration::from_secs(10)));
        assert_eq!(parse_time("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_time("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_time("2m"), Ok(Duration::from_secs(120)));
        for wrong in ["0s", "ten", "1h", ""] {
            assert!(parse_time(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn resolves_paths() {
        let path = absolute(&std::env::temp_dir().join("trace.jsonl")).unwrap();
        assert!(path.is_absolute());
        assert!(path.ends_with("trace.jsonl"));
    }
}
