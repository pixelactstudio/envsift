//! Helpers shared by the crypto integration tests. Every key is generated at runtime from a
//! seeded RNG; no key material is checked in.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::{RngCore, SeedableRng};
use serde_json::Value;
use ssh_key::LineEnding;
use ssh_key::private::Ed25519Keypair;

/// A generated SSH key written to disk.
pub struct TestKey {
    /// Private key file (OpenSSH format, no passphrase).
    pub private: PathBuf,
    /// `ssh-ed25519 AAAA...` line.
    pub public: String,
}

/// Generates an ed25519 key from `seed` and writes `<dir>/<name>` and `<dir>/<name>.pub`.
pub fn ed25519_key(seed: u64, dir: &Path, name: &str) -> TestKey {
    let mut bytes = [0u8; 32];
    ChaCha20Rng::seed_from_u64(seed).fill_bytes(&mut bytes);
    let private = ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&bytes));
    let path = dir.join(name);
    fs::write(
        &path,
        private.to_openssh(LineEnding::LF).unwrap().as_bytes(),
    )
    .unwrap();
    let public = private.public_key().to_openssh().unwrap();
    fs::write(dir.join(format!("{name}.pub")), format!("{public}\n")).unwrap();
    TestKey {
        private: path,
        public,
    }
}

/// Serves `/users/<user>/keys` with `keys` and an empty gist list.
pub fn mock_user(
    server: &mut mockito::ServerGuard,
    user: &str,
    keys: &[&str],
) -> Vec<mockito::Mock> {
    let entries: Vec<serde_json::Value> = keys
        .iter()
        .enumerate()
        .map(|(id, key)| serde_json::json!({ "id": id + 1, "key": key }))
        .collect();
    let keys_mock = server
        .mock("GET", format!("/users/{user}/keys").as_str())
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(serde_json::to_string(&entries).unwrap())
        .create();
    let gists_mock = server
        .mock("GET", format!("/users/{user}/gists").as_str())
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body("[]")
        .create();
    vec![keys_mock, gists_mock]
}

/// The binary with an isolated config dir, telemetry off, no colors and GitHub pointed at
/// `api`. The GitHub CLI and the ssh agent of the person who runs the tests are out of reach.
pub fn envsift(config: &Path, api: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_envsift"));
    command
        .env("ENVSIFT_CONFIG_DIR", config)
        .env("ENVSIFT_STATE_DIR", config.join("state"))
        .env("ENVSIFT_TELEMETRY", "0")
        .env("ENVSIFT_GITHUB_API", api)
        .env("NO_COLOR", "1")
        .env("HOME", config)
        .env("USERPROFILE", config)
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .env_remove("GH_CONFIG_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("SSH_AUTH_SOCK")
        .env_remove("ENVSIFT_IDENTITY")
        .env_remove("ENVSIFT_GITHUB_USER")
        .env_remove("ENVSIFT_SSH_PASSPHRASE");
    command
}

/// Runs `command`, asserts success and returns stdout.
pub fn stdout_of(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "status {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// A git repository in a new temp dir.
pub fn git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    dir
}

/// Bob, his key on a mock GitHub, and a git repository to send from and to open in.
pub struct Setup {
    /// Home and config folder.
    pub config: tempfile::TempDir,
    /// The repository.
    pub work: tempfile::TempDir,
    /// The mock GitHub.
    pub server: mockito::ServerGuard,
    /// The key that `open` uses.
    pub bob: TestKey,
    _mocks: Vec<mockito::Mock>,
}

impl Setup {
    /// An empty repository and a key for bob.
    pub fn new() -> Self {
        let config = tempfile::tempdir().unwrap();
        let mut server = mockito::Server::new();
        let bob = ed25519_key(2, config.path(), "bob");
        Self {
            _mocks: mock_user(&mut server, "bob", &[&bob.public]),
            work: git_repo(),
            config,
            server,
            bob,
        }
    }

    /// Writes a file of the repository.
    pub fn write(&self, name: &str, text: &str) {
        let path = self.work.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Reads a file of the repository.
    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.work.path().join(name)).unwrap()
    }

    /// `envsift` in the repository.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = envsift(self.config.path(), &self.server.url());
        command.args(args).current_dir(self.work.path());
        command
    }

    /// Runs [`Setup::command`].
    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// `envsift send --to bob` with more arguments. Returns the JSON report.
    pub fn send(&self, args: &[&str]) -> Value {
        let output = self.run(&[&["send", "--to", "bob", "--json"][..], args].concat());
        assert!(output.status.success(), "{}", stderr(&output));
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// `envsift open` with the key of bob.
    pub fn open(&self, args: &[&str]) -> Output {
        let key = self.bob.private.to_str().unwrap();
        self.run(&[&["open", "-i", key][..], args].concat())
    }
}

/// What a command wrote to stderr.
pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// What a command wrote to stdout.
pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}
