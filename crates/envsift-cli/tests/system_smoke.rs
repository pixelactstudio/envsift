//! System smoke test: runs the built binary end to end next to the external tools CI installs
//! (`age`, `git`, `node`, `python3`). Run with `cargo nextest run -E 'binary(/^system_/)'`.

#![allow(clippy::unwrap_used)]

use std::process::Command;

use assert_cmd::prelude::*;
use predicates::prelude::*;

const EXTERNAL_TOOLS: [&str; 4] = ["age", "git", "node", "python3"];

#[test]
fn external_tools_are_installed() {
    for tool in EXTERNAL_TOOLS {
        let status = Command::new(tool).arg("--version").status();
        assert!(
            status.is_ok_and(|status| status.success()),
            "{tool} is missing"
        );
    }
}

#[test]
fn binary_runs_end_to_end() {
    let config = tempfile::tempdir().unwrap();
    let binary = env!("CARGO_BIN_EXE_envsift");

    let output = Command::new(binary)
        .env("ENVSIFT_CONFIG_DIR", config.path())
        .env("ENVSIFT_TELEMETRY", "0")
        .args(["telemetry", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["enabled"], false);

    Command::new(binary)
        .env("ENVSIFT_CONFIG_DIR", config.path())
        .env("ENVSIFT_TELEMETRY", "0")
        .args(["completions", "fish"])
        .assert()
        .success()
        .stdout(predicate::str::contains("envsift"));
}
