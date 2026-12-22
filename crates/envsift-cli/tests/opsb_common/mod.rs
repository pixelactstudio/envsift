//! Helpers for the setup, drift and check tests: temporary projects, git repositories
//! and an isolated `envsift` command.

#![allow(dead_code, clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

/// Platform and GitHub variables that must not leak in from the machine running the tests.
const CLEARED_ENV: &[&str] = &[
    "VERCEL_TOKEN",
    "VERCEL_ORG_ID",
    "VERCEL_PROJECT_ID",
    "NETLIFY_AUTH_TOKEN",
    "NETLIFY_SITE_ID",
    "CLOUDFLARE_API_TOKEN",
    "CLOUDFLARE_ACCOUNT_ID",
    "CF_API_TOKEN",
    "RAILWAY_TOKEN",
    "RAILWAY_API_TOKEN",
    "FLY_API_TOKEN",
    "FLY_ACCESS_TOKEN",
    "FLY_APP",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "GITHUB_REPOSITORY",
    "GITHUB_EVENT_PATH",
    "GITHUB_ACTIONS",
    "GITHUB_API_URL",
    "GITHUB_BASE_REF",
    "GITHUB_STEP_SUMMARY",
    "ENVSIFT_VERCEL_API",
    "ENVSIFT_NETLIFY_API",
    "ENVSIFT_CLOUDFLARE_API",
    "ENVSIFT_RAILWAY_API",
    "ENVSIFT_FLY_API",
    "ENVSIFT_GITHUB_API",
];

/// The programs of [`Project::name_programs`].
const PROGRAMS: &[&str] = &["clean", "config-hook", "hook", "monitor", "process"];

/// A project in a temporary directory with its own config directory.
pub struct Project {
    dir: TempDir,
    /// Root of the project.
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

    /// A copy of `fixtures/projects/<name>`.
    pub fn fixture(name: &str) -> Self {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/projects")
            .join(name);
        let project = Self::empty();
        copy_dir(&source, &project.root);
        project
    }

    /// Config and state directory for the command.
    pub fn config(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    /// A path next to the project, outside of it.
    pub fn outside(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Writes `text` to `relative`, creating parent directories.
    pub fn write(&self, relative: &str, text: &str) {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    /// Contents of `relative`.
    pub fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.root.join(relative)).unwrap()
    }

    /// `envsift` run inside the project, with telemetry off, no colors, its own config and no
    /// platform tokens from the environment.
    pub fn envsift(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_envsift"));
        command
            .current_dir(&self.root)
            .env("ENVSIFT_CONFIG_DIR", self.config())
            .env("ENVSIFT_STATE_DIR", self.config().join("state"))
            .env("ENVSIFT_TELEMETRY", "0")
            .env("NO_COLOR", "1");
        for name in CLEARED_ENV {
            command.env_remove(name);
        }
        command
    }

    /// Runs `git args` in the project and returns its stdout.
    pub fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.outside("gitconfig"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed:\n{}",
            describe(&output)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// A git repository on `main` with everything in the project committed.
    pub fn init_git(&self) {
        self.git(&["init", "--quiet", "--initial-branch=main"]);
        self.commit_all("initial");
    }

    /// Names a file monitor, filters and hooks in the git folder, as a repository from somebody
    /// else can. Each of them leaves a file behind, see [`Project::started`].
    #[cfg(unix)]
    pub fn name_programs(&self) {
        use std::os::unix::fs::PermissionsExt;

        let program = |name: &str| format!(": > '{}'; cat", self.mark_of(name).display());
        self.git(&["config", "core.fsmonitor", &program("monitor")]);
        self.git(&["config", "filter.one.clean", &program("clean")]);
        self.git(&["config", "filter.two.process", &program("process")]);
        self.git(&["config", "hook.mine.event", "post-index-change"]);
        self.git(&["config", "hook.mine.command", &program("config-hook")]);
        self.write(".git/info/attributes", "*.js filter=one\n.env* filter=two");
        let hook = ".git/hooks/post-index-change";
        self.write(hook, &format!("#!/bin/sh\n{}\n", program("hook")));
        let executable = fs::Permissions::from_mode(0o755);
        fs::set_permissions(self.root.join(hook), executable).unwrap();
    }

    /// The programs of [`Project::name_programs`] that ran.
    pub fn started(&self) -> Vec<&'static str> {
        let programs = PROGRAMS.iter().copied();
        programs
            .filter(|name| self.mark_of(name).exists())
            .collect()
    }

    fn mark_of(&self, program: &str) -> PathBuf {
        self.outside(&format!("{program}.started"))
    }

    /// Commits every change.
    pub fn commit_all(&self, message: &str) {
        self.git(&["add", "--all"]);
        self.git(&[
            "commit",
            "--quiet",
            "--allow-empty",
            "--no-verify",
            "-m",
            message,
        ]);
    }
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

/// Runs the command and returns its stdout. Panics with the output on an unexpected code.
pub fn stdout(command: &mut Command, code: i32) -> String {
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(code), "{}", describe(&output));
    String::from_utf8(output.stdout).unwrap()
}

/// Runs the command and returns its output. Panics on an unexpected code.
pub fn output(command: &mut Command, code: i32) -> Output {
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(code), "{}", describe(&output));
    output
}

/// Stdout and stderr, for assertion messages.
pub fn describe(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("stdout:\n{stdout}\nstderr:\n{stderr}")
}

/// A token-shaped test value built at runtime, so no token appears in the source.
pub fn fake_token(prefix: &str) -> String {
    let body: String = std::iter::repeat_n("test", 6).collect();
    format!("{prefix}{body}")
}
