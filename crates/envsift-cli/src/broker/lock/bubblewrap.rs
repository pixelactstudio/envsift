//! The command line of `bwrap`.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::folder::Folder;
use super::{HELPER, Launch, Spec, own_program};
use crate::broker::GUIDE;
use crate::error::CliError;
use crate::share::failed;

/// Where to look first: a folder in `PATH` could belong to somebody else.
const USUAL_PLACES: &[&str] = &[
    "/usr/bin/bwrap",
    "/bin/bwrap",
    "/usr/local/bin/bwrap",
    "/run/current-system/sw/bin/bwrap",
];
/// Devices that programs use for graphics and virtual machines. The lock has its own `/dev`
/// otherwise, with none of the terminals from outside.
const DEVICES: &[&str] = &["/dev/dri", "/dev/kvm"];
const SSH_SETTINGS: &str = "/etc/ssh/ssh_config.d";

/// Finds bubblewrap.
pub fn find() -> Result<PathBuf, CliError> {
    let usual = USUAL_PLACES.iter().map(PathBuf::from);
    let path = env::var_os("PATH").unwrap_or_default();
    let in_path = env::split_paths(&path).map(|folder| folder.join("bwrap"));
    usual
        .chain(in_path)
        .find(|bwrap| bwrap.is_file())
        .ok_or_else(|| {
            failed(
                "lock_unavailable",
                "the lock needs bubblewrap, which is not installed",
            )
            .next_step(
                "install `bubblewrap` with your package manager, for example \
             `sudo apt install bubblewrap`",
            )
        })
}

/// What makes a lock.
const LOCK: &[&str] = &[
    // What is mounted belongs to a user namespace that nothing in the lock is in. bubblewrap makes
    // two for that when it also makes `/dev`.
    "--unshare-user",
    "--cap-drop",
    "ALL",
    // Its own process list: no other process can be looked into, and nothing stays behind.
    "--unshare-pid",
    "--die-with-parent",
    "--dev-bind",
    "/",
    "/",
    "--dev",
    "/dev",
    "--proc",
    "/proc",
];

/// Whether this system lets bubblewrap make a lock. Nothing is hidden for that.
pub fn check() -> Result<(), CliError> {
    let own = own_program().map_err(|error| CliError::io("finding envsift", error))?;
    let output = Command::new(find()?)
        .args(LOCK)
        .arg("--")
        .arg(own)
        .arg("--version")
        .output()
        .map_err(|error| CliError::io("starting bubblewrap", error))?;
    if output.status.success() {
        return Ok(());
    }
    Err(explain(&String::from_utf8_lossy(&output.stderr)))
}

/// `program` in a new lock. The spec says what is hidden; the env files are covered when the
/// first program inside asks the broker for it.
pub fn launch(
    folder: &Folder,
    spec: &Spec,
    command: Option<(&str, &[String])>,
    start_in: &Path,
) -> Result<Launch, CliError> {
    let start_in = fs::canonicalize(start_in)
        .map_err(|error| CliError::io(format!("opening {}", start_in.display()), error))?;
    let own = own_program().map_err(|error| CliError::io("finding envsift", error))?;
    let mut bwrap = Command::new(find()?);
    bwrap.env_clear().args(LOCK);
    let mut on = |option: &str, from: &OsStr, to: &OsStr| {
        bwrap.arg(option).arg(from).arg(to);
    };
    for device in DEVICES {
        on("--dev-bind-try", device.as_ref(), device.as_ref());
    }
    for path in &spec.closed {
        on("--ro-bind", "/dev/null".as_ref(), path.as_ref());
    }
    if spec.has_ssh_settings {
        on("--ro-bind", folder.ssh().as_ref(), SSH_SETTINGS.as_ref());
    }
    for emptied in spec.emptied.iter().chain([&Folder::parent()]) {
        // tmux and others refuse a folder that is open to everybody.
        bwrap.args(["--perms", "0700", "--tmpfs"]).arg(emptied);
    }
    for path in spec.kept.iter().chain([&folder.shared()]) {
        bwrap.arg("--ro-bind-try").arg(path).arg(path);
    }
    bwrap
        .arg("--chdir")
        .arg(start_in)
        .arg("--")
        .arg(own)
        .args([HELPER, "enter"])
        .arg(folder.path());
    if let Some((program, arguments)) = command {
        bwrap.arg("--").arg(program).args(arguments);
    }
    Ok(Launch {
        command: bwrap,
        is_locked: true,
    })
}

/// Copies the system's SSH settings to `folder`. Inside the lock files of root have an unknown
/// owner, and SSH refuses settings of somebody else. Returns whether there are any.
pub fn copy_ssh_settings(folder: &Path) -> bool {
    let Ok(settings) = fs::read_dir(SSH_SETTINGS) else {
        return false;
    };
    for setting in settings.flatten() {
        if let Ok(text) = fs::read(setting.path()) {
            // SSH works without it, too.
            let _copied = fs::write(folder.join(setting.file_name()), text);
        }
    }
    true
}

/// Why the test run of the lock failed, and what to do about it.
pub fn explain(stderr: &str) -> CliError {
    let line = stderr.lines().rfind(|line| !line.trim().is_empty());
    let line = line.unwrap_or("bubblewrap failed without a message").trim();
    let line = line.trim_start_matches("envsift: ");
    failed(
        "lock_unavailable",
        "this system does not let envsift lock programs in",
    )
    .why(line.to_owned())
    .next_step(format!("see {GUIDE}#when-the-lock-cannot-start"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_failed_and_where_to_read_on() {
        let cases = [
            (
                "bwrap: setting up uid map: Permission denied\n",
                "bwrap: setting up uid map: Permission denied",
            ),
            (
                "noise\nenvsift: hiding the env files: entering the mount namespace: no\n\n",
                "hiding the env files: entering the mount namespace: no",
            ),
            ("", "bubblewrap failed without a message"),
        ];
        for (stderr, why) in cases {
            let error = explain(stderr);
            assert_eq!(error.kind(), "lock_unavailable");
            let advice = error.advice();
            assert_eq!(advice.why.as_deref(), Some(why));
            assert!(advice.next.unwrap_or_default().contains(GUIDE));
        }
    }
}
