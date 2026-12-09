//! Integration tests for `envsift trace`: hook injection, exit codes and the summary.
//!
//! These use only the platform shell. Real Node.js, Python and the native shim are covered by
//! `system_trace.rs`.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::prelude::*;
use predicates::prelude::*;
use tempfile::TempDir;

/// The binary with isolated config, state and cache dirs, telemetry off and native tracing off.
fn envsift(home: &TempDir, project: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_envsift"));
    command
        .current_dir(project)
        .env("ENVSIFT_CONFIG_DIR", home.path().join("config"))
        .env("ENVSIFT_STATE_DIR", home.path().join("state"))
        .env("ENVSIFT_CACHE_DIR", home.path().join("cache"))
        .env("ENVSIFT_TELEMETRY", "0")
        .env("ENVSIFT_TRACE_LIB", "")
        .env("NO_COLOR", "1")
        .env_remove("NODE_OPTIONS")
        .env_remove("PYTHONPATH")
        .env_remove("LD_PRELOAD");
    command
}

/// A command that writes its environment to `file`, one `NAME=value` per line.
fn dump_env(file: &Path) -> Vec<String> {
    let script: &[&str] = if cfg!(windows) {
        &["cmd", "/C", "set", ">"]
    } else {
        &["sh", "-c", "env > \"$1\"", "sh"]
    };
    let mut command: Vec<String> = script.iter().map(|part| (*part).to_owned()).collect();
    command.push(file.display().to_string());
    command
}

/// A command that exits with `code`.
fn exit_with(code: u8) -> Vec<String> {
    let shell = if cfg!(windows) {
        ["cmd", "/C"]
    } else {
        ["sh", "-c"]
    };
    let [program, flag] = shell.map(str::to_owned);
    vec![program, flag, format!("exit {code}")]
}

fn read_env(file: &Path) -> BTreeMap<String, String> {
    let text = fs::read_to_string(file).unwrap();
    let mut env = BTreeMap::new();
    for line in text.lines() {
        if let Some((name, value)) = line.split_once('=') {
            env.insert(name.to_owned(), value.to_owned());
        }
    }
    env
}

#[test]
fn injects_the_hooks_into_the_command() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let env_file = project.path().join("env.txt");
    let existing_python = home.path().join("existing");
    let fake_shim = home.path().join("libenvsift_trace.so");
    fs::write(&fake_shim, b"").unwrap();

    let output = envsift(&home, project.path())
        .env("NODE_OPTIONS", "--max-old-space-size=64")
        .env("PYTHONPATH", &existing_python)
        .env("ENVSIFT_TRACE_LIB", &fake_shim)
        .args(["trace", "--json", "--out", "trace.jsonl", "--"])
        .args(dump_env(&env_file))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["exitCode"], 0);
    assert_eq!(summary["events"], 0);
    let shown = summary["traceFile"].as_str().unwrap();
    assert!(shown.ends_with("trace.jsonl"), "{shown}");

    let env = read_env(&env_file);
    let trace_file = PathBuf::from(&env["ENVSIFT_TRACE_FILE"]);
    assert!(trace_file.is_absolute());
    assert!(trace_file.ends_with("trace.jsonl"));
    assert!(trace_file.is_file());

    let node_options = &env["NODE_OPTIONS"];
    let expected = "--max-old-space-size=64 --import file://";
    assert!(node_options.starts_with(expected), "{node_options}");
    let hook = "/envsift-trace.mjs";
    assert!(node_options.ends_with(hook), "{node_options}");

    let python_path: Vec<PathBuf> = std::env::split_paths(&env["PYTHONPATH"]).collect();
    assert_eq!(python_path.len(), 2, "{python_path:?}");
    assert!(python_path[0].join("sitecustomize.py").is_file());
    assert_eq!(python_path[1], existing_python);

    if cfg!(target_os = "linux") {
        let preload = &env["LD_PRELOAD"];
        let shim = fake_shim.to_str().unwrap();
        assert!(preload.starts_with(shim), "{preload}");
    } else {
        assert!(!env.contains_key("LD_PRELOAD"));
    }
}

#[test]
fn passes_the_exit_code_on() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    envsift(&home, project.path())
        .args(["trace", "--quiet", "--"])
        .args(exit_with(7))
        .assert()
        .code(7);
    assert!(project.path().join("envsift-trace.jsonl").is_file());
}

#[test]
fn fails_when_the_command_is_missing() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    envsift(&home, project.path())
        .args(["trace", "--", "envsift-no-such-command"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains(
            "could not run `envsift-no-such-command`",
        ));
}

#[test]
fn requires_a_command() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    envsift(&home, project.path())
        .args(["trace", "--out", "x.jsonl"])
        .assert()
        .code(2);
}

/// Lines a hook would write, plus one broken line.
#[cfg(unix)]
const EVENTS: &str = r#"{"t":"read","var":"PORT","by":"app","runtime":"node","pid":1,"ts":1}
{"t":"read","var":"PORT","by":"app","runtime":"node","pid":1,"ts":2,"n":3}
{"t":"read","var":"STRIPE_SECRET_KEY","by":"fake-pkg","runtime":"node","pid":1,"ts":3}
{"t":"load","by":"dotenv","file":".env","keys":["PORT","UNUSED_VAR"],"runtime":"node","pid":1,"ts":4}
{"t":"read","var":"PATH","by":"sh","runtime":"native","pid":2,"ts":5}
{"t":"read","var":"BROK
"#;

#[cfg(unix)]
#[test]
fn summarizes_the_trace() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join(".env"), "PORT=1\nUNUSED_VAR=2\n").unwrap();
    fs::write(project.path().join("events.jsonl"), EVENTS).unwrap();
    let script = "cat events.jsonl >> \"$ENVSIFT_TRACE_FILE\"";

    let output = envsift(&home, project.path())
        .args(["trace", "--json", "--", "sh", "-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["events"], 7);
    assert_eq!(summary["processes"], 2);
    assert_eq!(summary["skippedLines"], 1);
    assert_eq!(summary["runtimes"], serde_json::json!(["node", "native"]));
    assert_eq!(summary["unused"], serde_json::json!(["UNUSED_VAR"]));
    assert_eq!(summary["loads"][0]["loader"], "dotenv");
    assert_eq!(summary["loads"][0]["variables"], 2);
    let unexpected = &summary["unexpectedReads"][0];
    assert_eq!(unexpected["variable"], "STRIPE_SECRET_KEY");
    assert_eq!(unexpected["by"], "fake-pkg");
    let app = &summary["callers"][0];
    assert_eq!(app["by"], "app");
    assert_eq!(app["count"], 4);

    let output = envsift(&home, project.path())
        .args(["trace", "--", "sh", "-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("Env files loaded:"), "{text}");
    assert!(text.contains("  .env by dotenv (2 variables)"), "{text}");
    assert!(text.contains("  STRIPE_SECRET_KEY by fake-pkg"), "{text}");
    assert!(text.contains("never read: UNUSED_VAR"), "{text}");
    assert!(text.contains("  sh (native): 1 variable: PATH"), "{text}");
}
