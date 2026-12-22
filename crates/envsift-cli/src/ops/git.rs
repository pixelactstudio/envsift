//! Running `git` and reading its output.
//!
//! Every call goes through the `git` binary so it honours the user's config, worktrees and the
//! index a hook runs against (`GIT_INDEX_FILE`). Output that holds paths is read with `-z`.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;

use crate::error::CliError;
use crate::share::failed;

/// Runs git commands in one directory.
#[derive(Debug, Clone)]
pub struct Git {
    dir: PathBuf,
}

impl Git {
    /// Git commands that run in `dir`.
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    /// The top directory of the work tree that contains `dir`.
    pub fn toplevel(dir: &Path) -> Result<Self, CliError> {
        let git = Self::new(dir);
        let Some(top) = git.optional(&["rev-parse", "--show-toplevel"]) else {
            return Err(CliError::Usage(format!(
                "{} is not inside a git repository",
                dir.display()
            )));
        };
        Ok(Self::new(Path::new(top.trim())))
    }

    /// The directory the commands run in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Stdout of a successful command. A non-zero exit is an error with git's message.
    pub fn bytes(&self, args: &[&str]) -> Result<Vec<u8>, CliError> {
        let output = self
            .command(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| CliError::io("could not run git", error))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        Err(failure(args, &output.stderr))
    }

    /// Stdout of a command that is given `input`.
    pub fn fed(&self, args: &[&str], input: &[u8]) -> Result<Vec<u8>, CliError> {
        let not_run = |error| CliError::io("could not run git", error);
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(not_run)?;
        let stdin = child.stdin.take();
        let output = thread::scope(|scope| {
            // Written from a second thread: git answers while it still reads. When it stops
            // early, the write fails and its status says why.
            scope.spawn(move || stdin.map(|mut stdin| stdin.write_all(input)));
            child.wait_with_output()
        });
        let output = output.map_err(not_run)?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        Err(failure(args, &output.stderr))
    }

    /// Stdout of a command that lists files, and the folders git says it could not open.
    pub fn listing(&self, args: &[&str]) -> Result<(Vec<u8>, Vec<String>), CliError> {
        let output = self
            .command(args)
            // The warnings are read below, so they must not be translated.
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(|error| CliError::io("could not run git", error))?;
        if !output.status.success() {
            return Err(failure(args, &output.stderr));
        }
        let warnings = String::from_utf8_lossy(&output.stderr);
        let unopened = warnings.lines().filter_map(|line| {
            let rest = line.strip_prefix("warning: could not open directory '")?;
            rest.rsplit_once("': ").map(|(folder, _)| folder.to_owned())
        });
        let unopened = unopened.collect();
        Ok((output.stdout, unopened))
    }

    /// Hands the stdout of a command to `read` as it comes, for output too large to hold.
    pub fn stream<T>(
        &self,
        args: &[&str],
        read: impl FnOnce(BufReader<ChildStdout>) -> io::Result<T>,
    ) -> Result<T, CliError> {
        let unread = |error| CliError::io("could not read the output of git", error);
        let mut child = self
            .command(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| CliError::io("could not run git", error))?;
        let result = match child.stdout.take() {
            Some(stdout) => read(BufReader::new(stdout)),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        };
        let output = child.wait_with_output().map_err(unread)?;
        if output.status.success() {
            return result.map_err(unread);
        }
        Err(failure(args, &output.stderr))
    }

    /// Starts reading blobs: one process for any number of them.
    pub fn blobs(&self) -> Result<Blobs, CliError> {
        let started = |error| CliError::io("could not run git", error);
        let mut child = self
            .command(&["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(started)?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(started(io::ErrorKind::BrokenPipe.into()));
        };
        Ok(Blobs {
            child,
            input,
            output: BufReader::new(output),
        })
    }

    /// Stdout of a successful command as text.
    pub fn text(&self, args: &[&str]) -> Result<String, CliError> {
        let bytes = self.bytes(args)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Stdout of a command, or `None` when it fails (for example an unset config key).
    pub fn optional(&self, args: &[&str]) -> Option<String> {
        self.text(args).ok()
    }

    /// Stdout of the command `to`, fed with what the command `from` prints.
    pub fn piped(&self, from: &[&str], to: &[&str]) -> Result<Vec<u8>, CliError> {
        let not_run = |error| CliError::io("could not run git", error);
        let mut first = self
            .command(from)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(not_run)?;
        let input = first.stdout.take().map_or_else(Stdio::null, Stdio::from);
        let second = self.command(to).stdin(input).output();
        let first = first.wait_with_output().map_err(not_run)?;
        let second = second.map_err(not_run)?;
        // A second command that failed also breaks the pipe of the first: report it first.
        for (args, output) in [(to, &second), (from, &first)] {
            if !output.status.success() {
                return Err(failure(args, &output.stderr));
            }
        }
        Ok(second.stdout)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            // A command that the config of the repository names, which must not run here.
            .args(["-c", "core.fsmonitor=false"])
            .arg("-C")
            .arg(&self.dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            // A partial clone would fetch what it lacks from a remote that its config names,
            // and start the program that talks to it.
            .env("GIT_ALLOW_PROTOCOL", "none")
            // It would override the `-U0` that says which lines a commit adds.
            .env_remove("GIT_DIFF_OPTS")
            .stderr(Stdio::piped());
        command
    }
}

fn failure(args: &[&str], stderr: &[u8]) -> CliError {
    let stderr = String::from_utf8_lossy(stderr);
    let reason = stderr.lines().next().unwrap_or("no message").trim();
    let command = args.first().copied().unwrap_or("git");
    failed("git", format!("git {command} failed: {reason}"))
}

/// A running `git cat-file --batch`.
pub struct Blobs {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Blobs {
    /// The content of the blob `id`, or `None` when it is larger than `limit` bytes.
    pub fn read(&mut self, id: &str, limit: u64) -> Result<Option<Vec<u8>>, CliError> {
        self.request(id, limit)
            .map_err(|error| CliError::io("could not read a file from git", error))
    }

    fn request(&mut self, id: &str, limit: u64) -> io::Result<Option<Vec<u8>>> {
        writeln!(self.input, "{id}")?;
        self.input.flush()?;
        // `<id> blob <size>`, then the content and a newline.
        let mut header = String::new();
        self.output.read_line(&mut header)?;
        let size = header.split_whitespace().nth(2);
        let size: u64 = size
            .and_then(|size| size.parse().ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut body = (&mut self.output).take(size);
        let content = if size <= limit {
            let mut content = Vec::new();
            body.read_to_end(&mut content)?;
            Some(content)
        } else {
            io::copy(&mut body, &mut io::sink())?;
            None
        };
        self.output.read_exact(&mut [0])?;
        Ok(content)
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        // It only reads, so there is nothing to let it finish.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Splits `-z` output into its non-empty fields.
pub fn nul_fields(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8_lossy(field).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_nul_separated_output() {
        let fields = nul_fields(b"a\0b c\0\0d\n\0");
        assert_eq!(fields, vec!["a", "b c", "d\n"]);
        assert_eq!(nul_fields(b""), Vec::<String>::new());
    }
}
