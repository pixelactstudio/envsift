//! Helpers shared by the integration tests: fixture projects in temporary directories and an
//! isolated `envsift` command.

#![allow(dead_code, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

/// Values from the fixture env files. None of them may show up in any output.
pub const FIXTURE_VALUES: &[&str] = &[
    "FAKE0000000000000000",
    "fixture-shared-signing-key-0001",
    "fixture-admin-secret",
    "postgres://app:app@localhost",
    "changeme",
];

/// A copy of a fixture project with its own config directory.
pub struct Project {
    dir: TempDir,
    /// Root of the copied project.
    pub root: PathBuf,
}

impl Project {
    /// Config and state directory for the command.
    pub fn config(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    /// A path next to the project, outside of it.
    pub fn outside(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Writes `text` to `path` in the project, with the folders it needs.
    pub fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

/// Copies `fixtures/projects/<name>` into a new temporary directory.
pub fn fixture(name: &str) -> Project {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/projects")
        .join(name);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(name);
    copy_dir(&source, &root);
    Project { dir, root }
}

/// A new project with these files, as (path, text).
pub fn project(files: &[(&str, &str)]) -> Project {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    fs::create_dir_all(&root).unwrap();
    let project = Project { dir, root };
    for (path, text) in files {
        project.write(path, text);
    }
    project
}

fn copy_dir(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&path, &destination);
        } else {
            fs::copy(&path, &destination).unwrap();
        }
    }
}

/// `envsift` run inside the project, with telemetry off, no colors and its own config.
pub fn envsift(project: &Project) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_envsift"));
    command
        .current_dir(&project.root)
        .env("ENVSIFT_CONFIG_DIR", project.config())
        .env("ENVSIFT_STATE_DIR", project.config().join("state"))
        .env("ENVSIFT_TELEMETRY", "0")
        .env("NO_COLOR", "1");
    command
}

/// Runs the command and returns its stdout. Panics with the output on an unexpected code.
pub fn stdout(command: &mut Command, code: i32) -> String {
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(code), "{}", describe(&output));
    String::from_utf8(output.stdout).unwrap()
}

/// Stdout and stderr, for assertion messages.
pub fn describe(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("stdout:\n{stdout}\nstderr:\n{stderr}")
}

/// Fails when a fixture value shows up in `text`.
pub fn assert_no_values(text: &str) {
    for value in FIXTURE_VALUES {
        assert!(!text.contains(value), "{value} leaked into:\n{text}");
    }
}
