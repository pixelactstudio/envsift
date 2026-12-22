//! Helpers shared by the secret broker tests (`broker_*.rs`, `system_mcp.rs`): an isolated
//! `envsift` command, temporary projects and secrets generated at run time.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{RngCore, SeedableRng};
use tempfile::TempDir;

/// A temporary project with its own config and state directories.
pub struct Project {
    dir: TempDir,
    /// Project root.
    pub root: PathBuf,
}

impl Project {
    /// An empty project.
    pub fn empty() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir_all(&root).unwrap();
        Self { dir, root }
    }

    /// Writes a file in the project, creating folders.
    pub fn write(&self, path: &str, text: &str) {
        let full = self.root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    /// Reads a file of the project.
    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap()
    }

    /// Config directory (outside the project).
    pub fn config(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    /// State directory (outside the project): grants and the audit log.
    pub fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    /// The audit log text, empty when there is none.
    pub fn audit_log(&self) -> String {
        fs::read_to_string(self.state().join("agent-log.jsonl")).unwrap_or_default()
    }

    /// The grant file of `env`, found under `<state>/grants/<project>/`.
    pub fn grant_file(&self, env: &str) -> Option<PathBuf> {
        let grants = self.state().join("grants");
        fs::read_dir(grants)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path().join(format!("{env}.grant")))
            .find(|path| path.is_file())
    }

    /// `envsift` running in the project with isolated directories, telemetry off and no colors.
    /// It has no terminal, no sign of an agent and does not wait for approvals.
    pub fn envsift(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_envsift"))
    }

    /// Any program, with the same environment.
    pub fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        self.isolate(&mut command);
        command
    }

    /// `envsift` as an agent runs it.
    pub fn agent(&self) -> Command {
        let mut command = self.envsift();
        mark_as_agent(&mut command);
        command
    }

    /// `envsift` in a terminal of its own, with `input` typed into it. Returns the exit code and
    /// everything the terminal showed.
    #[cfg(target_os = "linux")]
    pub fn in_terminal(&self, args: &[&str], input: &str) -> (Option<i32>, String) {
        let mut words = vec![env!("CARGO_BIN_EXE_envsift")];
        words.extend(args);
        self.shell_in_terminal(&shell_line(&words), input, |_| {})
    }

    /// Runs a shell line in a terminal of its own. `prepare` can change the environment.
    #[cfg(target_os = "linux")]
    pub fn shell_in_terminal(
        &self,
        line: &str,
        input: &str,
        prepare: impl FnOnce(&mut Command),
    ) -> (Option<i32>, String) {
        let mut command = self.command("script");
        command
            .args(["-qec", line, "/dev/null"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        prepare(&mut command);
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let shown = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), shown)
    }

    /// Runs `envsift mcp` as an agent with these tool calls, one after the other. Returns the
    /// result of each call and everything the server wrote.
    pub fn mcp(&self, calls: &[(&str, serde_json::Value)]) -> (Vec<serde_json::Value>, String) {
        let mut lines = vec![serde_json::json!({
            "jsonrpc": "2.0", "id": "init", "method": "initialize",
            "params": { "capabilities": {} },
        })];
        for (id, (tool, arguments)) in calls.iter().enumerate() {
            let params = serde_json::json!({ "name": tool, "arguments": arguments });
            lines.push(serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params,
            }));
        }
        let mut child = self
            .agent()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for line in &lines {
            writeln!(stdin, "{line}").unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let results: Vec<serde_json::Value> = text
            .lines()
            .skip(1)
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["result"].clone())
            .collect();
        assert_eq!(results.len(), calls.len(), "{text}");
        (results, text)
    }

    /// Moves `command` into the project and away from the real user and CI environment.
    fn isolate(&self, command: &mut Command) {
        command
            .current_dir(&self.root)
            .env("ENVSIFT_CONFIG_DIR", self.config())
            .env("ENVSIFT_STATE_DIR", self.state())
            .env("ENVSIFT_TELEMETRY", "0")
            .env("NO_COLOR", "1")
            .env("HOME", self.dir.path())
            .env("USERPROFILE", self.dir.path())
            .env("ENVSIFT_APPROVAL_WAIT", "0")
            .env_remove("ENVSIFT_IDENTITY")
            .env_remove("ENVSIFT_SSH_PASSPHRASE")
            .env_remove("ENVSIFT_UNATTENDED")
            // Otherwise the tests would run as a CI job, where nobody is asked.
            .env_remove("GITHUB_ACTIONS")
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_CHILD_SESSION");
    }
}

/// Sets what Claude Code sets for the commands it runs.
pub fn mark_as_agent(command: &mut Command) {
    command
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
}

/// Words quoted for `sh`.
pub fn shell_line(words: &[&str]) -> String {
    words
        .iter()
        .map(|word| format!("'{}'", word.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Letters and digits that are easy to tell apart.
const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";

/// A random secret of `length` letters and digits, behind a recognisable prefix. Long enough
/// that it never shows up in output by accident.
pub fn secret(label: &str, length: usize) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let seed = u64::try_from(nanos % u128::from(u64::MAX)).unwrap_or(7);
    let seed = label
        .bytes()
        .fold(seed, |seed, byte| seed.rotate_left(5) ^ u64::from(byte));
    let mut rng = ChaCha20Rng::seed_from_u64(seed);
    let mut text = format!("{label}-");
    for _ in 0..length {
        let index = usize::try_from(rng.next_u32()).unwrap() % ALPHABET.len();
        text.push(char::from(ALPHABET[index]));
    }
    text
}

/// Text of stdout and stderr.
pub fn texts(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Runs `command` and asserts its exit code. Returns stdout and stderr.
pub fn run_expecting(command: &mut Command, code: i32) -> (String, String) {
    let output = command.output().unwrap();
    let (stdout, stderr) = texts(&output);
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    (stdout, stderr)
}

/// Asserts that none of `secrets` appears in `text`.
pub fn assert_hidden(text: &str, secrets: &[&str]) {
    for secret in secrets {
        assert!(!text.contains(secret), "a secret leaked into: {text}");
    }
}
