//! A terminal for the output of a command.
//!
//! Many programs show colors and progress only when they write to a terminal. Their output has to
//! go through the scrubber first, so they get a new terminal, and envsift reads it. Only output
//! goes there: the command keeps the real terminal as its input, with the keys, Ctrl-C and Ctrl-Z.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use rustix::fs::{Access, Mode, OFlags, access, fchmod, fstat};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{Signal, kill_process_group};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{
    OptionalActions, OutputModes, tcgetattr, tcgetpgrp, tcgetwinsize, tcsetattr, tcsetwinsize,
};

/// How often to look at the size of the real terminal.
const TICK: Duration = Duration::from_millis(100);

/// See the [module docs](self).
pub struct Screen {
    /// The end that envsift reads.
    inner: File,
    /// The terminal that it stands for.
    real: OwnedFd,
}

impl Screen {
    /// Lets `command` write to a new terminal where envsift itself writes to one. `None` when it
    /// does not, or when the system has no terminal to give.
    pub fn attach(command: &mut Command) -> Option<Self> {
        let (output, errors) = (io::stdout(), io::stderr());
        let shows_output = output.is_terminal();
        // Errors can go to a terminal of their own.
        let device = |file: &dyn AsFd| fstat(file.as_fd()).ok().map(|file| file.st_rdev);
        let shows_errors =
            errors.is_terminal() && (!shows_output || device(&output) == device(&errors));
        let real = if shows_output {
            output.as_fd()
        } else if shows_errors {
            errors.as_fd()
        } else {
            return None;
        };
        let real = real.try_clone_to_owned().ok()?;
        Self::attach_to(command, real, shows_output, shows_errors).ok()
    }

    /// The same for `real` in the place of envsift's own terminal.
    pub fn attach_to(
        command: &mut Command,
        real: OwnedFd,
        shows_output: bool,
        shows_errors: bool,
    ) -> io::Result<Self> {
        let mut settings = tcgetattr(&real)?;
        // The real terminal changes the ends of lines when they get there.
        settings.output_modes.remove(OutputModes::OPOST);
        let (inner, user) = open()?;
        tcsetattr(&user, OptionalActions::Now, &settings)?;
        tcsetwinsize(&inner, tcgetwinsize(&real)?)?;
        // `less` reads the keys from the terminal of the errors, which it opens by name, and no key
        // ever comes to this one. When it cannot open that, it takes the real terminal. Root can
        // open everything, so the errors go through a pipe there.
        fchmod(&user, Mode::WUSR)?;
        let can_read = access(ptsname(&inner, Vec::new())?, Access::READ_OK).is_ok();
        let shows_errors = shows_errors && !can_read;
        let copy = user.try_clone()?;
        if shows_output {
            command.stdout(user);
        }
        if shows_errors {
            command.stderr(copy);
        }
        Ok(Self {
            inner: inner.into(),
            real,
        })
    }

    /// What the command writes. It ends when no program has the terminal any more.
    pub fn output(&self) -> &File {
        &self.inner
    }

    /// Keeps the size of the real terminal, and an eye on the command `pid`, until `ended` closes.
    pub fn follow(&self, pid: u32, ended: &Receiver<()>) {
        let watcher = watch(pid);
        while ended.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
            let Ok(size) = tcgetwinsize(&self.real) else {
                continue;
            };
            if tcgetwinsize(&self.inner) == Ok(size) {
                continue;
            }
            // The programs heard about the new size before it was here.
            let _told = tcsetwinsize(&self.inner, size)
                .and_then(|()| tcgetpgrp(&self.real))
                .and_then(|group| kill_process_group(group, Signal::WINCH));
        }
        if let Ok(mut watcher) = watcher {
            let _killed = watcher.kill();
            let _status = watcher.wait();
        }
    }
}

/// Ends the command `pid` when envsift gets killed. A write to a pipe that nobody reads would end
/// it, but a write to a terminal that is gone only fails, and many programs ignore that.
fn watch(pid: u32) -> io::Result<Child> {
    // After Ctrl-Z a command only hears about the first signal when it goes on.
    let line = "read -r end; kill -HUP \"$1\"; kill -CONT \"$1\"";
    Command::new("/bin/sh")
        .args(["-c", line, "sh"])
        .arg(pid.to_string())
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Ctrl-C is for the command.
        .process_group(0)
        .spawn()
}

/// A new terminal: the end for envsift, and the end for the command.
pub fn open() -> io::Result<(OwnedFd, File)> {
    let inner = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    // macOS cannot do this in the same step.
    fcntl_setfd(&inner, FdFlags::CLOEXEC)?;
    grantpt(&inner)?;
    unlockpt(&inner)?;
    let path = ptsname(&inner, Vec::new())?;
    let user = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(i32::try_from(OFlags::NOCTTY.bits()).unwrap_or_default())
        .open(OsStr::from_bytes(path.to_bytes()))?;
    Ok((inner, user))
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    use nix::unistd::Pid;

    use super::*;

    #[test]
    fn a_stopped_command_ends_with_envsift_too() {
        let mut shell = Command::new("sh");
        let mut command = shell
            .args(["-c", "kill -STOP $$; sleep 60"])
            .spawn()
            .unwrap();
        let pid = Pid::from_raw(i32::try_from(command.id()).unwrap());
        let status = waitpid(pid, Some(WaitPidFlag::WUNTRACED)).unwrap();
        assert!(matches!(status, WaitStatus::Stopped(..)), "{status:?}");

        let mut watcher = watch(command.id()).unwrap();
        // The pipe closes when envsift is gone.
        drop(watcher.stdin.take());
        assert_eq!(command.wait().unwrap().signal(), Some(1));
        watcher.wait().unwrap();
    }
}
