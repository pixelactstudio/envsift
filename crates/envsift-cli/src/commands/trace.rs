//! `envsift trace`: record env file loads and variable reads at runtime.
//!
//! Writes the Node.js and Python hooks to a cache directory, runs the command with
//! `NODE_OPTIONS`, `PYTHONPATH`, `LD_PRELOAD` (Linux, when the native shim is found) and
//! `ENVSIFT_TRACE_FILE` set, passes its exit code on and summarizes the trace. The trace holds
//! names, callers and file paths, never values.

mod child;
mod hooks;
mod print;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anstream::eprintln;
use clap::Args;
use envsift_core::trace::{self, TraceSummary};
use serde::Serialize;

use self::hooks::Native;

use super::{CommandResult, Context};

use crate::error::{CliError, ExitStatus};
use crate::output::Output;

const NATIVE_DISABLED: &str = "Native tracing is off (ENVSIFT_TRACE_LIB is empty).";
const NATIVE_UNSUPPORTED: &str = "Native tracing needs Linux; tracing Node.js and Python only.";

/// Env files whose names end like this are templates, not values.
const EXAMPLE_SUFFIXES: [&str; 5] = [".example", ".sample", ".template", ".dist", ".defaults"];

/// Arguments for `envsift trace`.
#[derive(Debug, Clone, Args)]
pub struct TraceArgs {
    /// Where to write the trace (JSON lines).
    #[arg(long, value_name = "FILE", default_value = "envsift-trace.jsonl")]
    pub out: PathBuf,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// What `envsift trace --json` prints.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TraceOutput<'a> {
    /// Absolute path of the trace file.
    trace_file: String,
    /// Exit code of the traced command.
    exit_code: u8,
    /// The summary.
    #[serde(flatten)]
    summary: &'a TraceSummary,
}

/// Runs `envsift trace`.
pub fn run(ctx: &Context, args: &TraceArgs) -> CommandResult {
    let output = ctx.output;
    let lookup = process_env;
    let trace_file = trace_file_path(&ctx.root, &args.out)?;
    if let Err(error) = fs::write(&trace_file, b"") {
        return Err(CliError::io("could not create the trace file", error));
    }

    let cache = hooks::cache_dir(&ctx.paths.state, &lookup);
    let installed = match hooks::install(&cache) {
        Ok(installed) => installed,
        Err(error) => return Err(CliError::io("could not write the trace hooks", error)),
    };
    output.detail(&format!("Node.js hook: {}", installed.node.display()));
    output.detail(&format!("Python hook: {}", installed.python_dir.display()));
    let exe = std::env::current_exe().ok();
    let native = hooks::find_native(&lookup, exe.as_deref());
    note_native(output, &native);
    let vars = hooks::child_env(&installed, &trace_file, &native, &lookup);

    let program = args.command.first().map_or("", String::as_str);
    let status = match child::run(&args.command, &ctx.root, &vars) {
        Ok(status) => status,
        Err(error) => return Err(CliError::io(format!("could not run `{program}`"), error)),
    };
    let exit_code = child::exit_code(status);

    let log = match trace::read_jsonl(&trace_file) {
        Ok(log) => log,
        Err(error) => return Err(CliError::io("could not read the trace file", error)),
    };
    let defined = env_file_names(&ctx.root);
    let mut summary = trace::summarize(&log.events, defined.iter().map(String::as_str), None);
    summary.skipped_lines = log.skipped;

    if output.is_json() {
        let report = TraceOutput {
            trace_file: trace_file.display().to_string(),
            exit_code,
            summary: &summary,
        };
        output.json(&report)?;
    } else if !output.is_quiet() {
        let shown = args.out.display().to_string();
        for line in print::render(&summary, &shown) {
            eprintln!("{line}");
        }
    }

    if exit_code == 0 {
        Ok(ExitStatus::Success)
    } else {
        Ok(ExitStatus::Code(exit_code))
    }
}

fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// The trace file as an absolute path, relative paths being relative to the project root.
fn trace_file_path(root: &Path, out: &Path) -> Result<PathBuf, CliError> {
    match std::path::absolute(root.join(out)) {
        Ok(path) => Ok(path),
        Err(error) => Err(CliError::io("could not resolve the trace file path", error)),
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

/// Names defined in the project's env files (`.env`, `.env.local`, ...), templates excluded.
fn env_file_names(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_env_file(path))
        .collect();
    files.sort();
    let mut names = Vec::new();
    for file in files {
        if let Ok(text) = fs::read_to_string(&file) {
            names.extend(trace::env_file_names(&text));
        }
    }
    names
}

fn is_env_file(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.to_string_lossy();
    let env_name = name == ".env" || name.starts_with(".env.");
    let example = EXAMPLE_SUFFIXES.iter().any(|s| name.ends_with(*s));
    env_name && !example && path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_names_in_env_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "A=1\nB=2\n").unwrap();
        fs::write(dir.path().join(".env.local"), "C=3\n").unwrap();
        fs::write(dir.path().join(".env.example"), "EXAMPLE=\n").unwrap();
        fs::write(dir.path().join(".envrc"), "export D=4\n").unwrap();
        fs::create_dir(dir.path().join(".env.d")).unwrap();
        assert_eq!(env_file_names(dir.path()), ["A", "B", "C"]);
        assert_eq!(
            env_file_names(&dir.path().join("missing")),
            Vec::<String>::new()
        );
    }

    #[test]
    fn resolves_the_trace_file() {
        let root = std::env::temp_dir();
        let path = trace_file_path(&root, Path::new("trace.jsonl")).unwrap();
        assert!(path.is_absolute());
        assert!(path.ends_with("trace.jsonl"));
    }
}
