//! Changing what a running lock shows, from outside.
//!
//! A program inside sees a file system of its own (a mount namespace). To hide a file there, a
//! short-lived envsift process enters that namespace and puts the copy over the file. bubblewrap
//! can only do this at the start, but env files appear and get replaced later.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use rustix::io::Errno;
use rustix::mount::mount_bind;
use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};

use super::find::{Identity, identity};
use super::owner::owner_of;
use super::{HELPER, own_program};

/// A copy, and the path inside that it covers.
pub type Cover = (PathBuf, PathBuf);

/// Puts the step that failed in front of an error: "Permission denied" alone helps nobody.
pub fn during<E: Into<io::Error>>(step: &'static str) -> impl FnOnce(E) -> io::Error {
    move |error| io::Error::other(format!("{step}: {}", error.into()))
}

/// A lock with something running in it.
#[derive(Debug)]
pub struct Entered {
    /// The process that all others in the lock descend from.
    top: u32,
    /// Its first command.
    first: u32,
    /// What its view of the files belongs to. The programs inside are in a user namespace below
    /// this one, so that they have no rights over the view.
    owner: File,
    mount: File,
}

impl Entered {
    /// The lock that `pid` runs in, before it starts the command.
    pub fn of(pid: u32) -> io::Result<Self> {
        let mount = File::open(format!("/proc/{pid}/ns/mnt"))
            .map_err(during("opening the mount namespace from outside"))?;
        Ok(Self {
            top: parent_of(pid).ok_or(io::ErrorKind::NotFound)?,
            first: pid,
            owner: owner_of(&mount).map_err(during("finding the owner of the mount namespace"))?,
            mount,
        })
    }

    /// Whether the command still runs. Open namespaces would keep the mounts of a lock alive.
    pub fn is_running(&self) -> bool {
        namespace_of(self.first).is_some()
    }

    /// Ends everything in the lock at once: the kernel stops all that descends from its first
    /// process.
    pub fn stop(&self) {
        let top = i32::try_from(self.top).map(Pid::from_raw);
        // It can have ended by now.
        let _stopped = top.map(|top| kill(top, Signal::SIGKILL));
    }

    /// Whether a program in the lock has a file open in a way that shows what is written to it
    /// later, whatever its path shows.
    pub fn has_open(&self, file: Identity) -> bool {
        let mut processes = descendants(self.top);
        processes.push(self.top);
        processes.into_iter().any(|pid| has_open(pid, file))
    }

    /// Covers files for the command and what shares its view.
    pub fn cover(&self, covers: &[Cover]) -> io::Result<()> {
        cover_in(&self.owner, &self.mount, covers)
    }

    /// Covers files for programs that made a view of their own meanwhile, for example a sandbox
    /// of the agent.
    pub fn cover_nested(&self, covers: &[Cover]) -> io::Result<()> {
        let own = self.mount.metadata()?.ino();
        let mut nested: BTreeMap<u64, u32> = BTreeMap::new();
        for pid in descendants(self.top) {
            if let Some(found) = namespace_of(pid).filter(|found| *found != own) {
                nested.entry(found).or_insert(pid);
            }
        }
        for pid in nested.into_values() {
            // It can be gone by now.
            if let Ok(mount) = File::open(format!("/proc/{pid}/ns/mnt")) {
                cover_in(&self.owner, &mount, covers)?;
            }
        }
        Ok(())
    }
}

fn has_open(pid: u32, file: Identity) -> bool {
    let process = PathBuf::from(format!("/proc/{pid}"));
    let entries = |folder: PathBuf| fs::read_dir(folder).into_iter().flatten().flatten();
    // A thread can have a table of open files of its own.
    let is_open = entries(process.join("task")).any(|thread| {
        entries(thread.path().join("fd")).any(|open| {
            let info = thread.path().join("fdinfo").join(open.file_name());
            let is_it = fs::metadata(open.path()).is_ok_and(|open| identity(&open) == file);
            is_it || holds_files(&fs::read_to_string(info).unwrap_or_default())
        })
    });
    // Mapped into memory, where it stays without being open.
    let maps = fs::read_to_string(process.join("maps")).unwrap_or_default();
    is_open || maps.lines().any(|line| mapped_file(line) == Some(file.1))
}

/// Whether a socket has open files in it that nobody has received yet, from `/proc/<pid>/fdinfo`.
fn holds_files(info: &str) -> bool {
    let count = info.lines().find_map(|line| line.strip_prefix("scm_fds:"));
    count.is_some_and(|count| count.trim() != "0")
}

/// The inode in a line of `/proc/<pid>/maps`.
fn mapped_file(line: &str) -> Option<u64> {
    line.split_whitespace().nth(4)?.parse().ok()
}

/// Which mount namespace a process has. `None` when it is gone.
fn namespace_of(pid: u32) -> Option<u64> {
    let namespace = fs::metadata(format!("/proc/{pid}/ns/mnt")).ok()?;
    Some(namespace.ino())
}

fn cover_in(owner: &File, mount: &File, covers: &[Cover]) -> io::Result<()> {
    if covers.is_empty() {
        return Ok(());
    }
    let open_here = |file: &File| format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd());
    let mut child = Command::new(own_program()?)
        .args([HELPER, "cover"])
        .args([open_here(owner), open_here(mount)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(during("starting envsift"))?;
    // When the helper stops before it has read everything, its own error says more.
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |input| serde_json::to_writer(input, covers));
    let output = child.wait_with_output()?;
    if output.status.success() {
        written?;
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    let reason = reason.trim().trim_start_matches("envsift: ");
    Err(io::Error::other(reason.to_owned()))
}

/// The helper process of [`cover_in`]: enters the namespaces and covers the files listed on
/// stdin.
pub fn cover(owner: &Path, mount: &Path) -> io::Result<()> {
    let covers: Vec<Cover> = serde_json::from_reader(io::stdin().lock())?;
    let open = |path: &Path| File::open(path).map_err(during("opening the namespaces"));
    let (owner, mount) = (open(owner)?, open(mount)?);
    move_into_link_name_space(owner.as_fd(), Some(LinkNameSpaceType::User))
        .map_err(during("entering the user namespace"))?;
    move_into_link_name_space(mount.as_fd(), Some(LinkNameSpaceType::Mount))
        .map_err(during("entering the mount namespace"))?;
    for (copy, path) in &covers {
        match mount_bind(copy, path) {
            // Deleted meanwhile, or not there in this view.
            Ok(()) | Err(Errno::NOENT | Errno::NOTDIR) => {}
            Err(error) => {
                let message = format!("hiding {}: {error}", path.display());
                return Err(io::Error::other(message));
            }
        }
    }
    Ok(())
}

/// The command in the lock that the bubblewrap process `lock` made: the process below the one
/// below it. bubblewrap does not pass signals on, so they have to go to the command.
pub fn command_in(lock: u32) -> Option<u32> {
    descendants(lock)
        .into_iter()
        .find(|found| parent_of(*found).and_then(parent_of) == Some(lock))
}

/// The parent of a process, from `/proc/<pid>/stat`.
fn parent_of(pid: u32) -> Option<u32> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    // `<pid> (<name>) <state> <parent> ...`; the name can hold spaces and parentheses.
    let after_name = stat.rsplit_once(')')?.1;
    after_name.split_whitespace().nth(1)?.parse().ok()
}

/// Every process below `top`.
fn descendants(top: u32) -> Vec<u32> {
    let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
    let parents: HashMap<u32, u32> = processes
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter_map(|pid| Some((pid, parent_of(pid)?)))
        .collect();
    let is_below = |pid: &&u32| {
        let mut above = parents.get(*pid);
        while let Some(parent) = above {
            if *parent == top {
                return true;
            }
            above = parents.get(parent);
        }
        false
    };
    parents.keys().filter(is_below).copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_processes_below_another() {
        // The shell waits, so that it stays between this test and `sleep`.
        let mut shell = Command::new("sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let output = shell.stdout.take().unwrap();
        io::BufRead::read_line(&mut io::BufReader::new(output), &mut line).unwrap();
        let sleep: u32 = line.trim().parse().unwrap();

        assert_eq!(parent_of(sleep), Some(shell.id()));
        assert!(descendants(shell.id()).contains(&sleep));
        assert!(descendants(std::process::id()).contains(&sleep));
        assert!(!descendants(sleep).contains(&shell.id()));
        assert_eq!(namespace_of(sleep), namespace_of(std::process::id()));

        assert_eq!(command_in(shell.id()), None);

        let open = File::open("/dev/null").unwrap();
        let file = identity(&open.metadata().unwrap());
        assert!(has_open(std::process::id(), file));
        assert!(has_open(
            shell.id(),
            identity(&fs::metadata("/bin/sh").unwrap())
        ));
        assert!(!has_open(shell.id(), identity(&fs::metadata("/").unwrap())));
        assert!(holds_files("pos:\t0\nscm_fds:\t1\n") && !holds_files("scm_fds:\t0\n"));

        let mut kill = Command::new("kill");
        assert!(kill.arg(sleep.to_string()).status().unwrap().success());
        shell.wait().unwrap();
    }
}
