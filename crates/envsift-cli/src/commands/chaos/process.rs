//! Starting the app and its health check, and stopping their whole process tree.
//!
//! On Unix every run gets its own process group, so killing the group also stops children the
//! command started (`npm run dev` → `node`). On Windows `taskkill /T` stops the tree.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// Environment changes for one run, on top of envsift's own environment.
#[derive(Clone, Default)]
pub struct EnvPlan {
    /// Variables to set.
    pub set: Vec<(String, String)>,
    /// Variables to remove.
    pub remove: Vec<String>,
}

impl EnvPlan {
    /// Applies the plan to a command.
    pub fn apply(&self, command: &mut Command) {
        for name in &self.remove {
            command.env_remove(name);
        }
        for (name, value) in &self.set {
            command.env(name, value);
        }
    }
}

/// A started process with its stderr being watched for the first error line.
pub struct Running {
    child: Child,
    errors: Option<Receiver<String>>,
}

/// Starts `program args` in `root` in its own process group. Stdout is discarded; stderr is
/// read on a background thread when `watch_stderr` is set.
pub fn spawn(
    program: &str,
    args: &[String],
    root: &Path,
    plan: &EnvPlan,
    watch_stderr: bool,
) -> std::io::Result<Running> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if watch_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    plan.apply(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let errors = child.stderr.take().map(|stderr| {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut sent = false;
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else {
                    break;
                };
                if !sent && is_error_line(&line) {
                    sent = sender.send(line).is_ok();
                }
            }
        });
        receiver
    });
    Ok(Running { child, errors })
}

/// A shell command: `sh -c` on Unix, `cmd /C` on Windows.
pub fn spawn_shell(script: &str, root: &Path, plan: &EnvPlan) -> std::io::Result<Running> {
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    spawn(
        shell,
        &[flag.to_owned(), script.to_owned()],
        root,
        plan,
        false,
    )
}

impl Running {
    /// The exit status, when the process has exited.
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Waits up to `limit` for the process to exit. Kills it when it does not.
    pub fn wait_for(&mut self, limit: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.kill_tree();
                    return Some(status);
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                _ => {
                    self.kill_tree();
                    return None;
                }
            }
        }
    }

    /// Stops the process and everything it started, then reaps it.
    pub fn kill_tree(&mut self) {
        terminate(&mut self.child);
    }

    /// The first error-looking stderr line, waiting at most `limit` for it.
    pub fn error_line(&self, limit: Duration) -> Option<String> {
        self.errors.as_ref()?.recv_timeout(limit).ok()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            terminate(&mut self.child);
        }
    }
}

#[cfg(unix)]
fn terminate(child: &mut Child) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    if let Ok(pid) = i32::try_from(child.id()) {
        let group = Pid::from_raw(pid);
        // The group may already be gone; both calls are best effort.
        let _term = killpg(group, Signal::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && group_alive(group) {
            // Reap the leader so a zombie does not keep the group alive.
            let _reaped = child.try_wait();
            thread::sleep(Duration::from_millis(25));
        }
        let _kill = killpg(group, Signal::SIGKILL);
    }
    let _killed = child.kill();
    let _status = child.wait();
}

/// Whether any process of the group still exists (signal 0 checks without sending).
#[cfg(unix)]
fn group_alive(group: nix::unistd::Pid) -> bool {
    nix::sys::signal::killpg(group, None).is_ok()
}

#[cfg(windows)]
fn terminate(child: &mut Child) {
    let _tree = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &child.id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _killed = child.kill();
    let _status = child.wait();
}

#[cfg(not(any(unix, windows)))]
fn terminate(child: &mut Child) {
    let _killed = child.kill();
    let _status = child.wait();
}

/// Longest error line shown.
const MAX_ERROR_CHARS: usize = 200;

/// Words that mark a stderr line as an error.
const ERROR_WORDS: &[&str] = &[
    "error",
    "exception",
    "fatal",
    "panic",
    "missing",
    "required",
    "not set",
    "not defined",
    "undefined",
    "invalid",
    "traceback",
    "cannot",
    "failed",
];

/// Whether a stderr line looks like an error.
pub fn is_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    !line.trim().is_empty() && ERROR_WORDS.iter().any(|word| lower.contains(word))
}

/// Replaces every value (4 characters or longer) in `line` with `[NAME]` and shortens it.
pub fn redact(line: &str, values: &[(String, String)]) -> String {
    let mut text = line.trim().to_owned();
    let mut ordered: Vec<&(String, String)> = values
        .iter()
        .filter(|(_, value)| value.len() >= 4)
        .collect();
    ordered.sort_by_key(|(_, value)| std::cmp::Reverse(value.len()));
    for (name, value) in ordered {
        if text.contains(value.as_str()) {
            text = text.replace(value.as_str(), &format!("[{name}]"));
        }
    }
    if text.chars().count() > MAX_ERROR_CHARS {
        let short: String = text.chars().take(MAX_ERROR_CHARS).collect();
        return format!("{short}…");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_error_lines() {
        assert!(is_error_line("Error: DATABASE_URL is not set"));
        assert!(is_error_line("KeyError: 'API_KEY'"));
        assert!(is_error_line("thread 'main' panicked at src/main.rs"));
        assert!(!is_error_line("Listening on :3000"));
        assert!(!is_error_line("   "));
    }

    #[test]
    fn redacts_values() {
        let values = vec![
            ("TOKEN".to_owned(), "abcd1234".to_owned()),
            ("SHORT".to_owned(), "ab".to_owned()),
            ("PREFIX".to_owned(), "abcd".to_owned()),
        ];
        assert_eq!(
            redact("  invalid token abcd1234 for ab  ", &values),
            "invalid token [TOKEN] for ab"
        );
        let long = "x".repeat(300);
        assert_eq!(redact(&long, &values).chars().count(), 201);
    }

    #[cfg(unix)]
    #[test]
    fn kills_the_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!(
            "sleep 30 & echo $! > '{}'; echo 'fatal: stopping' >&2; wait",
            pid_file.display()
        );
        let mut running = spawn(
            "sh",
            &["-c".to_owned(), script],
            dir.path(),
            &EnvPlan::default(),
            true,
        )
        .unwrap();
        let line = running.error_line(Duration::from_secs(5));
        assert_eq!(line.as_deref(), Some("fatal: stopping"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let grandchild: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        running.kill_tree();
        let pid = nix::unistd::Pid::from_raw(grandchild);
        let deadline = Instant::now() + Duration::from_secs(5);
        while nix::sys::signal::kill(pid, None).is_ok() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            nix::sys::signal::kill(pid, None).is_err(),
            "grandchild survived"
        );
    }
}
