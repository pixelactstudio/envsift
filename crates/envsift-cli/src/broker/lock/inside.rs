//! What runs inside a lock: the first program of every lock, which checks that the lock holds
//! before the command starts, and how `envsift exec` and `envsift mcp` reach the broker.
//!
//! Nothing in here has any right that the command does not have.

use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustix::process::{ioctl_tiocsctty, setsid};
use rustix::thread::capabilities;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

use super::INSIDE_VARIABLE;
use super::find::{Identity, identity};
use super::folder::Folder;
use super::namespace::during;
use super::protocol::{Flag, Reply, Request, Run, Work, read_reply, send};
use crate::commands::Context;
use crate::error::{CliError, ExitStatus};
use crate::share::failed;

/// How often signals are passed on while a command runs.
const POLL: Duration = Duration::from_millis(20);

/// Hands `work` to the broker when this runs inside a lock. `None` outside.
pub fn pass_on(ctx: &Context, work: Work) -> Option<Result<ExitStatus, CliError>> {
    let folder = Folder::around()?;
    Some(ask(ctx, &folder, work))
}

fn ask(ctx: &Context, folder: &Folder, work: Work) -> Result<ExitStatus, CliError> {
    let unreachable = |error: io::Error| {
        let message = format!("the lock around this program does not answer: {error}");
        failed("lock_broker", message)
            .next_step("start the agent again with `envsift agent run -- <command>`")
    };
    let mut flags = Vec::new();
    for (is_set, flag) in [
        (ctx.output.is_json(), Flag::Json),
        (ctx.output.is_quiet(), Flag::Quiet),
        (ctx.output.is_verbose(), Flag::Verbose),
    ] {
        if is_set {
            flags.push(flag);
        }
    }
    let variables = env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let request = Request::Run(Run {
        work,
        folder: fs::canonicalize(&ctx.root)
            .map_err(|error| CliError::io(format!("opening {}", ctx.root.display()), error))?,
        flags,
        variables,
    });
    let mut signals = Vec::new();
    for number in [SIGINT, SIGQUIT, SIGTERM, SIGHUP] {
        let flag = Arc::new(AtomicBool::new(false));
        signal_hook::flag::register(number, Arc::clone(&flag))
            .map_err(|error| CliError::io("watching for signals", error))?;
        signals.push((number, flag));
    }

    let mut stream = UnixStream::connect(folder.socket()).map_err(unreachable)?;
    let (input, output, errors) = (io::stdin(), io::stdout(), io::stderr());
    send(
        &mut stream,
        &request,
        &[input.as_fd(), output.as_fd(), errors.as_fd()],
    )
    .map_err(unreachable)?;
    stream.set_read_timeout(Some(POLL)).map_err(unreachable)?;
    let pass_signals = || -> io::Result<()> {
        for (number, flag) in &signals {
            if flag.swap(false, Ordering::SeqCst) {
                (&stream).write_all(&[u8::try_from(*number).unwrap_or_default()])?;
            }
        }
        Ok(())
    };
    match read_reply(&stream, pass_signals).map_err(unreachable)? {
        Reply::Exit { code } => Ok(ExitStatus::Code(code)),
        Reply::Refused { reason } => Err(failed("lock_refused", reason)),
        Reply::Hidden { .. } | Reply::Done => Err(unreachable(io::ErrorKind::InvalidData.into())),
    }
}

/// The first program in a lock. Asks the broker to hide the files, checks that they are hidden
/// and stay so, and becomes the command. Without a command it stops after the checks.
pub fn enter(folder: &Folder, command: &[OsString]) -> io::Result<()> {
    let real = hidden_files(folder).map_err(during("hiding the env files"))?;
    if let Some(open) = still_open(&real) {
        let message = format!("{} would still be readable", open.display());
        return Err(io::Error::other(message));
    }
    if let Some(name) = given_open(&real) {
        let message = format!("the {name} of the command is a folder or an env file");
        return Err(io::Error::other(message));
    }
    if !capabilities(None)?.permitted.is_empty() {
        return Err(io::Error::other("the lock could be opened from inside"));
    }

    let Some((program, arguments)) = command.split_first() else {
        return Ok(());
    };
    // Its own session: nothing in here can type into the terminal that envsift was started in.
    let _session = setsid();
    let input = io::stdin();
    if input.is_terminal() {
        // Works for the terminal that was made for this lock. Any other one belongs to somebody.
        let _owned = ioctl_tiocsctty(&input);
    }
    let error = Command::new(program)
        .args(arguments)
        .env_clear()
        .envs(variables())
        .exec();
    let program = program.to_string_lossy();
    let message = if error.kind() == io::ErrorKind::NotFound {
        format!("command not found: {program}")
    } else {
        format!("starting {program}: {error}")
    };
    Err(io::Error::new(error.kind(), message))
}

/// Waits until the broker has hidden everything. Returns every hidden path, and what must not be
/// found there.
fn hidden_files(folder: &Folder) -> io::Result<Vec<(PathBuf, Identity)>> {
    let mut stream =
        UnixStream::connect(folder.socket()).map_err(during("reaching envsift outside"))?;
    send(&mut stream, &Request::Enter, &[]).map_err(during("asking envsift outside"))?;
    match read_reply(&stream, || Ok(())).map_err(during("waiting for envsift outside"))? {
        Reply::Hidden { real } => Ok(real),
        Reply::Refused { reason } => Err(io::Error::other(reason)),
        Reply::Done | Reply::Exit { .. } => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// The first path that leads to the real file or folder and can be opened.
fn still_open(real: &[(PathBuf, Identity)]) -> Option<&PathBuf> {
    let leads_there = |path: &PathBuf, real: Identity| {
        let opened = File::open(path).and_then(|file| file.metadata());
        opened.is_ok_and(|found| identity(&found) == real)
    };
    let mut open = real.iter().filter(|(path, real)| leads_there(path, *real));
    open.next().map(|(path, _)| path)
}

/// The standard input or output that leads out of the lock: whoever starts a command with
/// `< .env` hands that file over, open.
fn given_open(real: &[(PathBuf, Identity)]) -> Option<&'static str> {
    let names = ["input", "output", "error output"];
    names.into_iter().enumerate().find_map(|(number, name)| {
        let given = fs::metadata(format!("/proc/self/fd/{number}")).ok()?;
        let is_real = real.iter().any(|(_, real)| *real == identity(&given));
        (given.is_dir() || is_real).then_some(name)
    })
}

/// The variables for the command. They come with a prefix, so that a variable such as
/// `LD_PRELOAD` has no effect on the programs that set up the lock.
fn variables() -> impl Iterator<Item = (OsString, OsString)> {
    env::vars_os().filter_map(|(name, value)| {
        let name = name.into_vec();
        let name = name.strip_prefix(INSIDE_VARIABLE.as_bytes())?;
        Some((OsString::from_vec(name.to_vec()), value))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_what_is_still_open() {
        let dir = tempfile::tempdir().unwrap();
        let (real, copy) = (dir.path().join("real"), dir.path().join("copy"));
        fs::write(&real, "A=1\n").unwrap();
        fs::write(&copy, "").unwrap();
        let id = |path: &PathBuf| identity(&fs::metadata(path).unwrap());
        let hidden = (copy.clone(), id(&real));
        assert_eq!(still_open(std::slice::from_ref(&hidden)), None);
        let missing = (dir.path().join("missing"), id(&real));
        let open = [hidden, missing, (real.clone(), id(&real))];
        assert_eq!(still_open(&open), Some(&real));
    }
}
