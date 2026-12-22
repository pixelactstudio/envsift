//! Running a child process and passing its exit code through.
//!
//! While the child runs, envsift ignores Ctrl-C (the terminal already delivers it to the child,
//! which is in the same process group) and forwards SIGTERM and SIGHUP to the child on Unix.
//! When envsift is not attached to a terminal, SIGINT and SIGQUIT are forwarded too.

use std::process::{Child, Command, ExitStatus};

#[cfg(unix)]
use crate::broker::lock;
use crate::error::CliError;

/// Spawns `command`, waits for it and returns its exit code (128 + signal when it was killed by
/// a signal on Unix).
pub fn run(command: &mut Command, program: &str) -> Result<u8, CliError> {
    let mut child = spawn(command, program)?;
    wait_for(&mut child, program, false)
}

/// Spawns `command` with a clear error when the program does not exist.
pub fn spawn(command: &mut Command, program: &str) -> Result<Child, CliError> {
    command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            super::failed("spawn", format!("command not found: {program}"))
        } else {
            CliError::io(format!("starting {program}"), error)
        }
    })
}

/// Waits for a spawned child while forwarding signals and returns its exit code. `is_locked` says
/// that the child is a lock with the program inside: no terminal delivers a signal there.
pub fn wait_for(child: &mut Child, program: &str, is_locked: bool) -> Result<u8, CliError> {
    let status = wait(child, is_locked)
        .map_err(|error| CliError::io(format!("waiting for {program}"), error))?;
    Ok(exit_code(status))
}

/// Sends a signal to the program in a lock and to what it runs in the foreground.
#[cfg(unix)]
pub fn signal_locked(child: &Child, signal: nix::sys::signal::Signal) {
    use nix::sys::signal::{kill, killpg};
    use nix::unistd::Pid;

    let id = |pid: u32| i32::try_from(pid).ok().map(Pid::from_raw);
    // The program may have exited in the meantime; nothing to do then.
    let _sent = match lock::command_in(child.id()).and_then(id) {
        Some(program) => killpg(program, signal),
        None => id(child.id()).map_or(Ok(()), |pid| kill(pid, signal)),
    };
}

#[cfg(unix)]
fn wait(child: &mut Child, is_locked: bool) -> std::io::Result<ExitStatus> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

    let on_terminal = !is_locked && super::prompt::interactive();
    let signals = [
        (SIGINT, Signal::SIGINT, !on_terminal),
        (SIGQUIT, Signal::SIGQUIT, !on_terminal),
        (SIGTERM, Signal::SIGTERM, true),
        (SIGHUP, Signal::SIGHUP, true),
    ];
    let mut flags = Vec::with_capacity(signals.len());
    for (number, signal, forward) in signals {
        let flag = Arc::new(AtomicBool::new(false));
        signal_hook::flag::register(number, Arc::clone(&flag))?;
        flags.push((flag, signal, forward));
    }
    let pid = i32::try_from(child.id()).ok().map(Pid::from_raw);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        for (flag, signal, forward) in &flags {
            if flag.swap(false, Ordering::SeqCst) && *forward {
                if is_locked {
                    signal_locked(child, *signal);
                } else if let Some(pid) = pid {
                    // The child may have exited in the meantime; nothing to do then.
                    let _sent = kill(pid, *signal);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
fn wait(child: &mut Child, _is_locked: bool) -> std::io::Result<ExitStatus> {
    // Ctrl-C reaches every process on the console; envsift only has to survive it.
    let _handler = ctrlc::set_handler(|| {});
    child.wait()
}

#[cfg(not(any(unix, windows)))]
fn wait(child: &mut Child, _is_locked: bool) -> std::io::Result<ExitStatus> {
    child.wait()
}

/// Exit code of a finished child: its code, 128 + signal when a signal killed it on Unix, else 1.
pub fn exit_code(status: ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return u8::try_from(code).unwrap_or(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return u8::try_from(128 + signal).unwrap_or(1);
        }
    }
    1
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn passes_exit_codes_through() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 7"]);
        assert_eq!(run(&mut command, "sh").unwrap(), 7);
    }

    #[test]
    fn reports_signals_as_128_plus_signal() {
        let mut command = Command::new("sh");
        command.args(["-c", "kill -TERM $$"]);
        assert_eq!(run(&mut command, "sh").unwrap(), 128 + 15);
    }

    #[test]
    fn missing_programs_are_a_clear_error() {
        let mut command = Command::new("envsift-no-such-program");
        let error = run(&mut command, "envsift-no-such-program").unwrap_err();
        assert!(error.to_string().contains("command not found"));
    }
}
