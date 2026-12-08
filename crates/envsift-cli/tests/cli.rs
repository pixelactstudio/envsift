//! Integration tests for the `envsift` binary.

#![allow(clippy::unwrap_used)]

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
fn unimplemented_commands_exit_with_3() {
    let config = tempfile::tempdir().unwrap();
    let message = "`envsift scan` is not implemented yet";
    envsift(&config)
        .arg("scan")
        .assert()
        .code(3)
        .stderr(predicate::str::contains(message));
    envsift(&config)
        .args(["team", "add", "octocat"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("`envsift team add`"));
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
