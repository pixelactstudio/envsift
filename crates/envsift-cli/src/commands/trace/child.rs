//! Runs the traced command, forwards termination signals to it and maps its exit status.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus};

/// Runs `program` in `cwd` with `vars` added to the environment and waits for it. With
/// `stdout_to_stderr`, its standard output goes to ours' standard error, so that standard
/// output is left for one JSON document.
pub fn run(
    program: &[String],
    cwd: &Path,
    vars: &[(OsString, OsString)],
    stdout_to_stderr: bool,
) -> io::Result<ExitStatus> {
    let Some((name, args)) = program.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no command given",
        ));
    };
    let mut command = Command::new(name);
    command.args(args).current_dir(cwd);
    for (key, value) in vars {
        command.env(key, value);
    }
    if stdout_to_stderr {
        command.stdout(io::stderr());
    }
    let mut child = command.spawn()?;
    let forwarder = signals::Forwarder::start(child.id());
    let status = child.wait();
    if let Some(forwarder) = forwarder {
        forwarder.stop();
    }
    status
}

/// The exit code envsift passes on: the child's code, or 128 + the signal that ended it.
pub fn exit_code(status: ExitStatus) -> u8 {
    match status.code() {
        Some(code) => u8::try_from(code).unwrap_or(1),
        None => signal_exit_code(status),
    }
}

#[cfg(unix)]
fn signal_exit_code(status: ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;

    status
        .signal()
        .and_then(|signal| u8::try_from(128 + signal).ok())
        .unwrap_or(1)
}

#[cfg(not(unix))]
fn signal_exit_code(_status: ExitStatus) -> u8 {
    1
}

#[cfg(unix)]
mod signals {
    use std::io::IsTerminal;
    use std::thread::JoinHandle;

    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    use signal_hook::iterator::{Handle, Signals};

    /// Passes termination signals sent to envsift on to the child while it runs, and keeps
    /// envsift alive so it can print the summary afterwards.
    pub struct Forwarder {
        handle: Handle,
        thread: JoinHandle<()>,
    }

    impl Forwarder {
        pub fn start(child: u32) -> Option<Self> {
            let pid = Pid::from_raw(i32::try_from(child).ok()?);
            // In a terminal, Ctrl-C and Ctrl-\ already reach the whole foreground process
            // group, child included. Forwarding them again would deliver them twice.
            let interactive = std::io::stdin().is_terminal();
            let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP, SIGQUIT]).ok()?;
            let handle = signals.handle();
            let thread = std::thread::spawn(move || {
                for number in signals.forever() {
                    if interactive && (number == SIGINT || number == SIGQUIT) {
                        continue;
                    }
                    if let Ok(signal) = Signal::try_from(number) {
                        let _ = kill(pid, signal);
                    }
                }
            });
            Some(Self { handle, thread })
        }

        pub fn stop(self) {
            self.handle.close();
            let _ = self.thread.join();
        }
    }
}

#[cfg(not(unix))]
mod signals {
    /// On Windows, Ctrl-C reaches every process attached to the console, child included.
    /// envsift only has to survive it to print the summary.
    pub struct Forwarder;

    impl Forwarder {
        pub fn start(_child: u32) -> Option<Self> {
            #[cfg(windows)]
            let _ = ctrlc::set_handler(|| {});
            Some(Self)
        }

        pub fn stop(self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn shell(script: &str) -> Vec<String> {
        vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]
    }

    #[cfg(unix)]
    #[test]
    fn passes_exit_codes_and_env_through() {
        let dir = tempfile::tempdir().unwrap();
        let name = OsString::from("ENVSIFT_CHILD_TEST");
        let vars = [(name, OsString::from("7"))];
        let script = shell("exit $ENVSIFT_CHILD_TEST");
        let status = run(&script, dir.path(), &vars, false).unwrap();
        assert_eq!(exit_code(status), 7);
        let status = run(&shell("kill -TERM $$"), dir.path(), &[], false).unwrap();
        assert_eq!(exit_code(status), 128 + 15);
    }

    #[test]
    fn reports_missing_programs() {
        let dir = tempfile::tempdir().unwrap();
        let program = ["envsift-no-such-program".to_owned()];
        assert!(run(&program, dir.path(), &[], false).is_err());
        assert!(run(&[], dir.path(), &[], false).is_err());
    }
}
