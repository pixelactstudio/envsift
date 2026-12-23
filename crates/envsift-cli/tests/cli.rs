//! Integration tests for the `envsift` binary.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::process::Command;

use assert_cmd::prelude::*;
use predicates::prelude::*;
use tempfile::TempDir;

/// The binary with an isolated config dir, telemetry off and no colors.
fn envsift(config: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_envsift"));
    command
        .env("ENVSIFT_CONFIG_DIR", config.path())
        .env("ENVSIFT_STATE_DIR", config.path().join("state"))
        .env("ENVSIFT_TELEMETRY", "0")
        .env("NO_COLOR", "1");
    command
}

fn json_stdout(command: &mut Command) -> serde_json::Value {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn help_lists_commands() {
    let config = tempfile::tempdir().unwrap();
    envsift(&config)
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage: envsift"))
        .stdout(predicate::str::contains("telemetry"))
        .stdout(predicate::str::contains("completions"));
}

#[test]
fn prints_the_version() {
    let config = tempfile::tempdir().unwrap();
    let expected = concat!("envsift ", env!("CARGO_PKG_VERSION"));
    envsift(&config)
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(expected));
}

#[test]
fn says_what_to_do_with_the_files_of_team_mode() {
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let mut command = envsift(&config);
        command.current_dir(project.path()).args(args).assert()
    };
    let way_out = predicate::str::contains("`npx @envsift/cli@0.4.1 team pull`");
    for args in [&["team"][..], &["team", "add", "octocat", "--env", "a"]] {
        run(args).code(2).stderr(way_out.clone());
    }

    let folder = project.path().join(".envsift");
    fs::create_dir(&folder).unwrap();
    fs::write(project.path().join(".env.example"), "PORT=3000\n").unwrap();
    fs::write(folder.join("staging.env"), "PORT=3000\n").unwrap();
    let commands = [
        &["exec", "--", "git", "--version"][..],
        &["mask", "--", "git", "--version"],
        &["setup", "--dry-run"],
    ];
    for args in commands {
        run(args).success().stderr(way_out.clone().not());
    }
    let encrypted = "# envsift:v1 env=staging\nPORT=enc:v1:x\n";
    fs::write(folder.join("staging.env"), encrypted).unwrap();
    for args in commands {
        run(args).success().stderr(way_out.clone());
    }
}

#[test]
fn usage_errors_exit_with_2() {
    let config = tempfile::tempdir().unwrap();
    envsift(&config).assert().code(2);
    envsift(&config)
        .args(["scan", "--no-such-flag"])
        .assert()
        .code(2);
    envsift(&config)
        .args(["run", "--env", "dev"])
        .assert()
        .code(2);
}

#[test]
fn telemetry_status_disable_and_enable() {
    let config = tempfile::tempdir().unwrap();

    let status = json_stdout(envsift(&config).args(["telemetry", "status", "--json"]));
    assert_eq!(status["enabled"], false);
    assert_eq!(status["reason"], "env");
    assert_eq!(status["preference"], "enabled");

    envsift(&config)
        .args(["telemetry", "disable"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Telemetry disabled"));
    assert!(config.path().join("telemetry.json").is_file());
    let status = json_stdout(envsift(&config).args(["telemetry", "status", "--json"]));
    assert_eq!(status["preference"], "disabled");

    envsift(&config)
        .args(["telemetry", "enable"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Telemetry enabled"));
    let status = json_stdout(envsift(&config).args(["telemetry", "status", "--json"]));
    assert_eq!(status["preference"], "enabled");
    assert!(status["installId"].is_string());
}

#[test]
fn telemetry_status_prints_text() {
    let config = tempfile::tempdir().unwrap();
    envsift(&config)
        .args(["telemetry", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Telemetry: disabled"));
}

#[test]
fn prints_shell_completions() {
    let config = tempfile::tempdir().unwrap();
    envsift(&config)
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("_envsift"));
    envsift(&config)
        .args(["completions", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("#compdef envsift"));
}
