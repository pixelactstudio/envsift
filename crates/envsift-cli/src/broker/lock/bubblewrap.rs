//! The command line of `bwrap`.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustix::process::{getgid, getuid};

use super::folder::Folder;
use super::{HELPER, Launch, Spec, own_program};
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
    usual.chain(in_path).find(|bwrap| bwrap.is_file()).ok_or_else(|| {
        failed("lock_unavailable", "the lock needs bubblewrap, which is not installed").next_step(
            "install `bubblewrap` with your package manager, for example \
             `sudo apt install bubblewrap`",
        )
    })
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
    bwrap
        .env_clear()
        // Root of its own small world. The first program inside makes another one below it.
        .args(["--unshare-user", "--uid", "0", "--gid", "0"])
        .args(["--cap-drop", "ALL", "--cap-add", "CAP_SETFCAP"])
        // Its own process list: no other process can be looked into, and nothing stays behind.
        .args(["--unshare-pid", "--die-with-parent"])
        .args(["--dev-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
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
        on(
            "--ro-bind",
            folder.ssh().as_ref(),
            SSH_SETTINGS.as_ref(),
        );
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
        .arg(folder.path())
        .arg(getuid().as_raw().to_string())
        .arg(getgid().as_raw().to_string());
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
    let error = failed("lock_unavailable", "this system does not let envsift lock programs in")
        .why(line.to_owned());
    if !line.starts_with("bwrap:") {
        return error;
    }
    error.next_step(
        "allow bubblewrap to make user namespaces, see \"When the lock cannot start\" in \
         `docs/agents.md`",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_to_do_when_the_system_refuses() {
        let error = explain("bwrap: setting up uid map: Permission denied\n");
        assert_eq!(error.kind(), "lock_unavailable");
        let advice = error.advice();
        let why = advice.why.unwrap_or_default();
        assert_eq!(why, "bwrap: setting up uid map: Permission denied");
        assert!(advice.next.unwrap_or_default().contains("docs/agents.md"));

        // The lock starts, but does not hold.
        let error = explain("envsift: /repo/.env would still be readable\n");
        assert_eq!(error.advice().next, None);
    }
}
