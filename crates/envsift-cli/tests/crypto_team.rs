//! `envsift team` and `envsift run` on a temp git repository with a mock GitHub API.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::Path;

use common::{ed25519_key, envsift, git_repo, mock_user, stdout_of};
use serde_json::Value;

const ENV_TEXT: &str = "DATABASE_URL=postgres://localhost/dev\nSTRIPE_SECRET_KEY=not-a-real-key\n";

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// Asserts that `args` fail with exit code `code` and returns stderr.
fn fails_with(command: &mut std::process::Command, code: i32) -> String {
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    stderr
}

#[test]
fn team_init_add_pull_set_remove() {
    let config = tempfile::tempdir().unwrap();
    let repo = git_repo();
    let root = repo.path();
    let mut server = mockito::Server::new();
    let api = server.url();
    let alice = ed25519_key(11, config.path(), "alice");
    let bob = ed25519_key(12, config.path(), "bob");
    let _alice = mock_user(&mut server, "alice", &[&alice.public]);
    let _bob = mock_user(&mut server, "bob", &[&bob.public]);
    fs::write(root.join(".env"), ENV_TEXT).unwrap();
    let team = |key: &Path| {
        let mut command = envsift(config.path(), &api);
        command.current_dir(root).arg("team").arg("-i").arg(key);
        command
    };

    // init: imports .env, encrypts it and ignores the plaintext file.
    stdout_of(team(&alice.private).args(["init", "--user", "alice"]));
    let env_file = read(&root.join(".envsift/development.env"));
    assert!(
        env_file.starts_with("# envsift:v1 env=development"),
        "{env_file}"
    );
    assert!(env_file.contains("# envsift:key alice "), "{env_file}");
    assert!(env_file.contains("STRIPE_SECRET_KEY=enc:v1:"), "{env_file}");
    assert!(!env_file.contains("not-a-real-key"), "{env_file}");
    assert!(read(&root.join(".envsift/team.toml")).contains("alice"));
    assert!(read(&root.join(".envsift/keys.lock")).contains("ssh-ed25519"));
    assert!(read(&root.join(".gitignore")).contains("/.env"));
    fails_with(team(&alice.private).args(["init", "--user", "alice"]), 2);

    // bob cannot read before he is added.
    fs::remove_file(root.join(".env")).unwrap();
    fails_with(team(&bob.private).arg("pull"), 3);

    // add bob, then bob pulls.
    stdout_of(team(&alice.private).args(["add", "bob", "--env", "development", "--yes"]));
    let env_file = read(&root.join(".envsift/development.env"));
    assert!(env_file.contains("# envsift:key bob "), "{env_file}");
    stdout_of(team(&bob.private).arg("pull"));
    let pulled = read(&root.join(".env"));
    assert!(
        pulled.contains("STRIPE_SECRET_KEY=not-a-real-key"),
        "{pulled}"
    );
    assert!(pulled.contains("envsift team pull"), "{pulled}");

    let members = stdout_of(team(&bob.private).args(["list", "--json"]));
    let members: serde_json::Value = serde_json::from_str(&members).unwrap();
    let names: Vec<&str> = members
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["alice", "bob"]);

    // set (value from stdin) and unset.
    let mut set = assert_cmd::Command::from_std(team(&bob.private));
    set.args(["set", "API_TOKEN"])
        .write_stdin("not-a-real-api-token\n")
        .assert()
        .success();
    let env_file = read(&root.join(".envsift/development.env"));
    assert!(env_file.contains("API_TOKEN=enc:v1:"), "{env_file}");
    assert!(!env_file.contains("not-a-real-api-token"), "{env_file}");
    stdout_of(team(&alice.private).args(["pull", "--yes"]));
    assert!(read(&root.join(".env")).contains("API_TOKEN=not-a-real-api-token"));
    stdout_of(team(&alice.private).args(["unset", "DATABASE_URL"]));
    assert!(!read(&root.join(".envsift/development.env")).contains("DATABASE_URL"));
    fails_with(team(&alice.private).args(["unset", "DATABASE_URL"]), 2);

    // status: pinned keys match GitHub.
    stdout_of(team(&alice.private).arg("status"));

    // remove bob: new data key, offboarding list, bob is locked out.
    let removed = stdout_of(team(&alice.private).args(["remove", "bob", "--yes"]));
    assert!(removed.contains("STRIPE_SECRET_KEY"), "{removed}");
    assert!(removed.contains("API_TOKEN"), "{removed}");
    let env_file = read(&root.join(".envsift/development.env"));
    assert!(!env_file.contains("# envsift:key bob "), "{env_file}");
    assert!(!read(&root.join(".envsift/keys.lock")).contains("member = \"bob\""));
    fails_with(team(&bob.private).args(["pull", "--yes"]), 3);
    stdout_of(team(&alice.private).args(["pull", "--yes"]));

    // The last reader cannot be removed.
    fails_with(team(&alice.private).args(["remove", "alice", "--yes"]), 3);
}

#[test]
fn status_warns_when_github_keys_change() {
    let config = tempfile::tempdir().unwrap();
    let repo = git_repo();
    let root = repo.path();
    let mut server = mockito::Server::new();
    let api = server.url();
    let alice = ed25519_key(21, config.path(), "alice");
    let rotated = ed25519_key(22, config.path(), "rotated");
    let mocks = mock_user(&mut server, "alice", &[&alice.public]);
    fs::write(root.join(".env"), ENV_TEXT).unwrap();

    stdout_of(
        envsift(config.path(), &api)
            .current_dir(root)
            .args(["team", "init", "--user", "alice", "-i"])
            .arg(&alice.private),
    );
    for mock in &mocks {
        mock.remove();
    }
    let _changed = mock_user(&mut server, "alice", &[&rotated.public]);

    let output = envsift(config.path(), &api)
        .current_dir(root)
        .args(["team", "status"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no longer on GitHub"), "{stderr}");
    assert!(stderr.contains("is not pinned"), "{stderr}");
}

#[test]
fn run_passes_values_and_exit_code() {
    let config = tempfile::tempdir().unwrap();
    let repo = git_repo();
    let root = repo.path();
    let mut server = mockito::Server::new();
    let api = server.url();
    let alice = ed25519_key(31, config.path(), "alice");
    let _mocks = mock_user(&mut server, "alice", &[&alice.public]);
    fs::write(root.join(".env"), ENV_TEXT).unwrap();
    stdout_of(
        envsift(config.path(), &api)
            .current_dir(root)
            .args(["team", "init", "--user", "alice", "-i"])
            .arg(&alice.private),
    );
    fs::remove_file(root.join(".env")).unwrap();

    let run = |script: &[&str]| {
        let mut command = envsift(config.path(), &api);
        command
            .current_dir(root)
            .arg("run")
            .arg("-i")
            .arg(&alice.private)
            .arg("--")
            .args(script);
        command
    };
    #[cfg(unix)]
    let (print, exit) = (
        ["sh", "-c", "printf %s \"$STRIPE_SECRET_KEY\""],
        ["sh", "-c", "exit 7"],
    );
    #[cfg(windows)]
    let (print, exit) = (
        ["cmd", "/C", "echo %STRIPE_SECRET_KEY%"],
        ["cmd", "/C", "exit 7"],
    );

    let printed = stdout_of(&mut run(&print[..]));
    assert_eq!(printed.trim(), "[STRIPE_SECRET_KEY]");
    fails_with(&mut run(&exit[..]), 7);
    // Nothing was written to disk.
    assert!(!root.join(".env").exists());
}

#[test]
fn team_set_unset_emit_json() {
    let config = tempfile::tempdir().unwrap();
    let repo = git_repo();
    let root = repo.path();
    let mut server = mockito::Server::new();
    let api = server.url();
    let alice = ed25519_key(50, config.path(), "alice");
    let _alice = mock_user(&mut server, "alice", &[&alice.public]);
    fs::write(root.join(".env"), ENV_TEXT).unwrap();
    let team = |key: &std::path::Path| {
        let mut command = envsift(config.path(), &api);
        command.current_dir(root).arg("team").arg("-i").arg(key);
        command
    };
    stdout_of(team(&alice.private).args(["init", "--user", "alice"]));

    // set --json
    let out = {
        let mut set = assert_cmd::Command::from_std(team(&alice.private));
        set.args(["set", "CACHE_URL", "--json"])
            .write_stdin("redis://localhost\n");
        String::from_utf8(set.assert().success().get_output().stdout.clone()).unwrap()
    };
    let set_json: Value = serde_json::from_str(&out).expect("valid JSON from team set");
    assert_eq!(set_json["action"], "set");
    assert_eq!(set_json["variable"], "CACHE_URL");

    // unset --json
    let out = stdout_of(team(&alice.private).args(["unset", "CACHE_URL", "--json"]));
    let unset_json: Value = serde_json::from_str(&out).expect("valid JSON from team unset");
    assert_eq!(unset_json["action"], "unset");
    assert_eq!(unset_json["variable"], "CACHE_URL");
}

#[test]
fn team_pull_without_team_files_exits_2() {
    let config = tempfile::tempdir().unwrap();
    let repo = git_repo();
    let root = repo.path();
    let key = ed25519_key(99, config.path(), "tester");
    let api = "http://127.0.0.1:1";
    fails_with(
        envsift(config.path(), api)
            .current_dir(root)
            .arg("team")
            .arg("-i")
            .arg(&key.private)
            .arg("pull"),
        2,
    );
}
