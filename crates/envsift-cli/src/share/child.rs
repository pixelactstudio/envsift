//! Running a child process and passing its exit code through.
//!
//! While the child runs, envsift ignores Ctrl-C (the terminal already delivers it to the child,
//! which is in the same process group) and forwards SIGTERM and SIGHUP to the child on Unix.
//! When envsift is not attached to a terminal, SIGINT and SIGQUIT are forwarded too.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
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

/// What to start for `name` in `folder`. Windows itself only finds `.exe` files, and tools such as
/// `npm` are `.cmd` files, so there it is the full path of the file that a shell would take.
/// [`Command`] starts those safely when it gets the full path.
pub fn program(name: &str, folder: &Path) -> OsString {
    let found = cfg!(windows).then(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let folders: Vec<PathBuf> = std::env::split_paths(&path).collect();
        let endings = std::env::var("PATHEXT").ok();
        let endings = endings.filter(|endings| !endings.is_empty());
        let endings = endings.as_deref().unwrap_or(".COM;.EXE;.BAT;.CMD");
        find_program(name, folder, &folders, endings)
    });
    found.flatten().map_or_else(|| name.into(), Into::into)
}

/// The file that a Windows shell runs for `name`. Never one without an ending: next to `npm.cmd`
/// lies a script `npm` for other systems. Unlike a shell it does not look for a bare name in
/// `folder`, where a repository could put one.
fn find_program(name: &str, folder: &Path, folders: &[PathBuf], endings: &str) -> Option<PathBuf> {
    let endings: Vec<&str> = endings.split(';').filter(|it| !it.is_empty()).collect();
    let lower = name.to_ascii_lowercase();
    let mut known = endings.iter();
    let endings = if known.any(|ending| lower.ends_with(&ending.to_ascii_lowercase())) {
        vec![""]
    } else {
        endings
    };
    let places = if name.contains(['/', '\\']) {
        vec![folder.join(name)]
    } else {
        let folders = folders.iter().filter(|folder| folder.is_absolute());
        folders.map(|folder| folder.join(name)).collect()
    };
    let mut files = places.iter().flat_map(|place| {
        endings.iter().map(move |ending| {
            let mut file = place.clone().into_os_string();
            file.push(ending);
            PathBuf::from(file)
        })
    });
    files.find(|file| file.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_programs_like_a_windows_shell() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        let bin = dir.path().join("bin");
        for folder in [&first, &second, &bin] {
            std::fs::create_dir(folder).unwrap();
        }
        let files = [
            first.join("npm"),
            first.join("npm.cmd"),
            second.join("npm.exe"),
            second.join("tool.bat"),
            second.join("tool.exe"),
            bin.join("tsc"),
            bin.join("tsc.cmd"),
            dir.path().join("planted.cmd"),
        ];
        for file in &files {
            std::fs::write(file, "").unwrap();
        }
        let folders = [PathBuf::from("."), PathBuf::new(), first, second];
        let find = |name| {
            let found = find_program(name, dir.path(), &folders, ".COM;.exe;.bat;;.cmd")?;
            Some(files.iter().position(|file| *file == found).unwrap())
        };
        assert_eq!(find("npm"), Some(1));
        assert_eq!(find("tool"), Some(4));
        assert_eq!(find("tool.bat"), Some(3));
        assert_eq!(find("bin/tsc"), Some(6));
        assert_eq!(find("bin/tsc.cmd"), Some(6));
        assert_eq!(find("planted"), None);
        assert_eq!(find("none"), None);
    }

    #[cfg(unix)]
    #[test]
    fn passes_exit_codes_through() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 7"]);
        assert_eq!(run(&mut command, "sh").unwrap(), 7);
    }

    #[cfg(unix)]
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
