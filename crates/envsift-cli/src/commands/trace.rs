//! `envsift trace`: record env file loads and variable reads at runtime, and check what
//! packages read against an allow file.
//!
//! Writes the Node.js and Python hooks to a cache directory, runs the command with
//! `NODE_OPTIONS`, `PYTHONPATH`, `LD_PRELOAD` (Linux, when the native shim is found) and
//! `ENVSIFT_TRACE_FILE` set, passes its exit code on and summarizes the trace. The command's
//! output is scrubbed like `envsift exec`'s. The trace holds names, callers and file paths,
//! never values.

mod allow;
mod hooks;
mod print;
mod versions;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Args;
use envsift_core::envfiles;
use envsift_core::trace::{self, Access, TraceSummary};
use serde::Serialize;

use self::allow::{AllowFile, DEFAULT_ALLOW_FILE};
use self::hooks::Native;

use super::{CommandResult, Context};

use crate::broker::caller::Person;
use crate::broker::{process, values};
use crate::error::{CliError, ExitStatus};
use crate::output::Output;
use crate::share::child;

const NATIVE_DISABLED: &str = "Native tracing is off (ENVSIFT_TRACE_LIB is empty).";
const NATIVE_UNSUPPORTED: &str = "Native tracing needs Linux; tracing Node.js and Python only.";

/// A check or a save of a run without a hooked process would say nothing is wrong.
const NOTHING_TRACED: &str = "nothing was traced, so no package could be checked";
const NOTHING_TRACED_WHY: &str = "The hooks need a Node.js or Python process besides the package \
                                  manager, and some task runners drop PYTHONPATH.";
const NOTHING_TRACED_NEXT: &str = "trace the command that starts your app, such as `node app.js`";

/// Arguments for `envsift trace`.
#[derive(Debug, Clone, Args)]
pub struct TraceArgs {
    /// Where to write the trace (JSON lines).
    #[arg(long, value_name = "FILE", default_value = "envsift-trace.jsonl")]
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

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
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
    let data = collect(ctx, args)?;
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
    let allow_path = ctx.root.join(allow_name(args));
    let mut allow = read_allow_file(ctx, args, &allow_path)?;

    let trace_file = absolute(&ctx.root.join(&args.out))?;
    if let Err(error) = fs::write(&trace_file, b"") {
        return Err(CliError::io("could not create the trace file", error));
    }
    let exit_code = trace_command(ctx, args, &trace_file)?;

    let log = match trace::read_jsonl(&trace_file) {
        Ok(log) => log,
        Err(error) => return Err(CliError::io("could not read the trace file", error)),
    };
    let names = env_names(&ctx.root);
    let defined = names.defined.iter().map(String::as_str).collect();
    let documented = names.documented.iter().map(String::as_str).collect();
    let mut summary = trace::summarize_project(&log.events, &defined, &documented, None);
    summary.skipped_lines = log.skipped;
    keep_expanded(&mut summary.unused, &names.expands);
    for access in &mut summary.accesses {
        access.version = versions::find(&ctx.root, access);
    }

    // A run that was not hooked proves nothing, so it is neither checked nor saved.
    let traced = summary.hooked > 0 || (summary.managers > 0 && installs(&args.command));
    let allow_file = allow
        .is_some()
        .then(|| allow_name(args).display().to_string());
    let check = allow
        .as_ref()
        .filter(|_| args.check.is_some() && traced)
        .map(|allow| {
            let denied = summary.accesses.iter().filter(|a| !allow.allows(a));
            Check {
                violations: denied.cloned().collect(),
                unused_entries: allow.unused_entries(&summary.accesses),
            }
        });
    let saved = match &mut allow {
        Some(allow) if args.save.is_some() && traced => {
            Some(save(allow, &allow_path, &summary.accesses)?)
        }
        _ => None,
    };
    let needs_review = summary
        .accesses
        .iter()
        .filter(|access| access.unexpected)
        .filter(|access| !allow.as_ref().is_some_and(|file| file.allows(access)))
        .cloned()
        .collect();

    Ok(TraceData {
        trace_file: trace_file.display().to_string(),
        exit_code,
        needs_review,
        check,
        saved,
        allow_file,
        traced,
        summary,
    })
}

/// Runs the command with the hooks in its environment and returns its exit code.
fn trace_command(ctx: &Context, args: &TraceArgs, trace_file: &Path) -> Result<u8, CliError> {
    let output = ctx.output;
    let lookup = process_env;
    let cache = hooks::cache_dir(&ctx.paths.state, &lookup);
    let root = absolute(&ctx.root)?;
    let installed = match hooks::install(&cache, trace_file, &root) {
        Ok(installed) => installed,
        Err(error) => return Err(CliError::io("could not write the trace hooks", error)),
    };
    output.detail(&format!("Node.js hook: {}", installed.node.display()));
    output.detail(&format!("Python hook: {}", installed.python_dir.display()));
    let exe = std::env::current_exe().ok();
    let native = hooks::find_native(&lookup, exe.as_deref());
    note_native(output, &native);
    let vars = hooks::child_env(&installed, trace_file, &root, &native, &lookup);

    let Some((program, rest)) = args.command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    let mut command = Command::new(program);
    command.args(rest).current_dir(&ctx.root).envs(vars);
    if args.raw {
        if output.is_json() {
            command.stdout(io::stderr());
        }
        return child::run(&mut command, program);
    }
    // The command reads the project's secrets itself, so they are hidden like `exec` does.
    let scrubber = values::scrub_set(ctx, None, None, &[])?;
    let finished = if output.is_json() {
        process::run_streaming_to(&mut command, program, &scrubber, io::stderr())?
    } else {
        process::run_streaming(&mut command, program, &scrubber)?
    };
    Ok(finished.exit_code)
}

/// The allow file as named by `--check` or `--save`, or the default one.
fn allow_name(args: &TraceArgs) -> &Path {
    let chosen = args.check.as_deref().or(args.save.as_deref());
    chosen.unwrap_or(Path::new(DEFAULT_ALLOW_FILE))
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
    let view = print::View {
        root: ctx.root.clone(),
        trace_file: args.out.display().to_string(),
        allow_file: allow_name(args).display().to_string(),
        save: suggest(ctx, args, "--save"),
        check: suggest(ctx, args, "--check"),
        verbose: output.is_verbose(),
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

/// The command's exit code wins; then a run that could not be checked, then violations.
fn status(args: &TraceArgs, data: &TraceData) -> CommandResult {
    if data.exit_code != 0 {
        return Ok(ExitStatus::Code(data.exit_code));
    }
    if nothing_to_check(args, data) {
        let error = CliError::failed("trace_empty", NOTHING_TRACED);
        let error = error.why(NOTHING_TRACED_WHY);
        return Err(error.next_step(NOTHING_TRACED_NEXT));
    }
    let failed = |check: &Check| !check.violations.is_empty();
    if data.check.as_ref().is_some_and(failed) {
        Ok(ExitStatus::Findings)
    } else {
        Ok(ExitStatus::Success)
    }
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
            expands.extend(expanded(&entry.value).map(str::to_owned));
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
    fn resolves_paths() {
        let path = absolute(&std::env::temp_dir().join("trace.jsonl")).unwrap();
        assert!(path.is_absolute());
        assert!(path.ends_with("trace.jsonl"));
    }
}
