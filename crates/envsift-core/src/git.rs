//! How EnvSift starts git when it only wants to read.
//!
//! The config in a `.git` folder can name programs and remotes, and the folder may come from
//! somebody else, for example in an archive. [`command`] keeps git from starting or loading them.

use std::path::Path;
use std::process::Command;

/// `git -C <folder>`, for commands that only read. Git starts no monitor for the file system,
/// loads nothing from a remote and writes nothing on the side.
///
/// Commands that compare or show files, such as `status` and `diff`, can still run the filters
/// and diff tools that the config names. Give those the flags that turn them off.
pub fn command(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(folder)
        // A list of protocols. There is none with this name, so git refuses all of them.
        .env("GIT_ALLOW_PROTOCOL", "none")
        .env("GIT_OPTIONAL_LOCKS", "0");
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let mut git = Command::new("git");
        let status = git.arg("-C").arg(dir.path()).args(["init", "-q"]).status();
        assert!(status.unwrap().success());
        dir
    }

    #[test]
    fn reads_without_a_remote() {
        let dir = repository();
        let run = |args: &[&str]| command(dir.path()).args(args).output().unwrap();
        assert!(run(&["ls-files"]).status.success());
        // A repository on the same disk is a remote too.
        let refused = run(&["ls-remote", "."]);
        assert!(!refused.status.success());
        let errors = String::from_utf8_lossy(&refused.stderr);
        assert!(errors.contains("'file' not allowed"), "{errors}");
    }

    #[cfg(unix)]
    #[test]
    fn does_not_start_the_monitor_of_the_config() {
        use std::os::unix::fs::PermissionsExt;

        let dir = repository();
        let started = dir.path().join("started");
        let monitor = dir.path().join("monitor.sh");
        let script = format!("#!/bin/sh\ntouch '{}'\n", started.display());
        std::fs::write(&monitor, script).unwrap();
        std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755)).unwrap();
        let set = ["config", "core.fsmonitor", monitor.to_str().unwrap()];
        assert!(command(dir.path()).args(set).status().unwrap().success());
        let others = ["ls-files", "--others"];
        assert!(command(dir.path()).args(others).status().unwrap().success());
        assert!(!started.exists());
    }
}
