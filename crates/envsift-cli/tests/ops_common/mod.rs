//! Helpers for the `exposed`, `guard` and `panic` tests: a temporary home directory, temporary
//! git repositories and fake secrets generated at runtime (none are checked in).

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::new_without_default
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ssh_key::LineEnding;
use ssh_key::private::Ed25519Keypair;
use tempfile::TempDir;

/// A temporary home directory, a work folder and a config folder.
pub struct Sandbox {
    dir: TempDir,
    /// Fake home directory (`ENVSIFT_HOME` and `HOME` for git).
    pub home: PathBuf,
    /// Folder the command runs in.
    pub work: PathBuf,
}

impl Sandbox {
    /// A new sandbox with empty `home` and `work` folders.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Resolve /var -> /private/var on macOS. Windows keeps the plain path: canonical paths
        // there use the `\\?\` prefix, which not every tool accepts as a working directory.
        let base = if cfg!(windows) {
            dir.path().to_path_buf()
        } else {
            fs::canonicalize(dir.path()).unwrap()
        };
        let home = base.join("home");
        let work = base.join("work");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&work).unwrap();
        Self { dir, home, work }
    }

    /// Config and state folder for envsift.
    pub fn config(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    /// `envsift` running in `cwd`, with telemetry off, no colors, the fake home and its own
    /// config.
    pub fn envsift(&self, cwd: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_envsift"));
        command
            .current_dir(cwd)
            .env("ENVSIFT_HOME", &self.home)
            .env("ENVSIFT_CONFIG_DIR", self.config())
            .env("ENVSIFT_STATE_DIR", self.config().join("state"))
            .env("ENVSIFT_TELEMETRY", "0")
            .env("NO_COLOR", "1");
        isolate_git(&mut command, &self.home);
        command
    }

    /// Runs git in `dir` with a fixed identity and no user config. Panics when it fails.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test Author"])
            .args(["-c", "user.email=author@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args);
        isolate_git(&mut command, &self.home);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}\n{}",
            describe(&output)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// A new git repository at `work/<name>`.
    pub fn repo(&self, name: &str) -> PathBuf {
        let path = self.work.join(name);
        fs::create_dir_all(&path).unwrap();
        self.git(&path, &["init", "-q"]);
        path
    }

    /// Writes `text` to `home/<relative>`, creating folders.
    pub fn home_file(&self, relative: &str, text: &str) -> PathBuf {
        write(&self.home.join(relative), text)
    }
}

/// Keeps git away from the user's and the runner's config.
fn isolate_git(command: &mut Command, home: &Path) {
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE");
}

/// Writes a file, creating its folders.
pub fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

/// A fake Stripe live secret key that matches the secret rules.
pub fn stripe_live() -> String {
    format!("sk_{}_{}", "live", "51FakeKeyForEnvsiftTests9F2")
}

/// A fake Stripe test key (allowed by `guard`).
pub fn stripe_test() -> String {
    format!("sk_{}_{}", "test", "51FakeKeyForEnvsiftTests9F2")
}

/// A fake GitHub classic token.
pub fn github_token() -> String {
    format!("ghp_{}", "FakeTokenForEnvsiftTests0123456789ab")
}

/// An OpenSSH ed25519 private key without a passphrase, generated from a fixed seed.
pub fn unencrypted_ssh_key() -> String {
    let keypair = Ed25519Keypair::from_seed(&[7; 32]);
    let key = ssh_key::PrivateKey::from(keypair);
    key.to_openssh(LineEnding::LF).unwrap().as_str().to_owned()
}

/// Stdout and stderr, for assertion messages.
pub fn describe(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("stdout:\n{stdout}\nstderr:\n{stderr}")
}

/// Runs the command, checks its exit code and returns stdout and stderr.
pub fn run(command: &mut Command, code: i32) -> (String, String) {
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(code), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (stdout, stderr)
}
