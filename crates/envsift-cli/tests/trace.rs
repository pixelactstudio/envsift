//! Integration tests for `envsift trace`: hook injection, exit codes and the summary.
//!
//! These use only the platform shell. Real Node.js, Python and the native shim are covered by
//! `system_trace.rs`.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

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
    // `--require` is taken by every Node.js from 16 on; `--import` is not.
    let expected = "--max-old-space-size=64 --require=";
    let stub = node_options.strip_prefix(expected);
    let stub = stub.unwrap_or_else(|| panic!("{node_options}"));
    let script = fs::read_to_string(stub.trim_matches('"')).unwrap();
    assert!(script.contains("envsift-trace.cjs"), "{script}");
    assert!(script.contains("trace.jsonl"), "{script}");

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
            "command not found: envsift-no-such-command",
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
    // The `--` is what a first try leaves out.
    envsift(&home, project.path())
        .args(["trace", "npm", "start"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("envsift trace -- npm"));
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
    // What needs a look comes first.
    let start = "┃ ! 1 package can see secrets\n┃ Check that this is expected:\n\
                 ┃ fake-pkg reads STRIPE_SECRET_KEY\n";
    // Elsewhere a warning that there is no native tracing comes first.
    let leads = if cfg!(target_os = "linux") {
        text.starts_with(start)
    } else {
        text.contains(start)
    };
    assert!(leads, "{text}");
    assert!(text.contains("Env files loaded"), "{text}");
    assert!(text.contains("  .env  by dotenv (2 variables)"), "{text}");
    assert!(
        text.contains("Never read in this run  UNUSED_VAR"),
        "{text}"
    );
    // `sh` reading PATH is noise, counted rather than listed.
    assert!(text.contains("Also 1 variable read by"), "{text}");
    assert!(!text.contains("sh (native)"), "{text}");
}

#[cfg(unix)]
#[test]
fn keeps_json_apart_from_the_commands_output() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let output = envsift(&home, project.path())
        .args(["trace", "--json", "--", "sh", "-c", "echo from-the-app"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["exitCode"], 0);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("from-the-app"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn hides_secrets_in_the_commands_output() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let value = ["sk", "live", "AbCdEfGhIjKlMnOpQrStUvWx"].join("_");
    let env_file = format!("STRIPE_SECRET_KEY={value}\n");
    fs::write(project.path().join(".env"), env_file).unwrap();
    let script = "cat .env; cat .env >&2";

    let output = envsift(&home, project.path())
        .args(["trace", "--quiet", "--", "sh", "-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let shown = "STRIPE_SECRET_KEY=[STRIPE_SECRET_KEY]\n";
    assert_eq!(String::from_utf8_lossy(&output.stdout), shown);
    // Elsewhere than on Linux, a warning about native tracing comes first.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.ends_with(shown), "{stderr}");

    // With `--json`, the command's output goes to standard error, hidden too.
    let output = envsift(&home, project.path())
        .args(["trace", "--json", "--", "sh", "-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("[STRIPE_SECRET_KEY]"), "{stderr}");
    assert!(!stderr.contains(&value), "{stderr}");

    // Raw output is for a person at a terminal.
    envsift(&home, project.path())
        .args(["trace", "--raw", "--", "sh", "-c", "touch ran"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("a person has to do this"));
    assert!(!project.path().join("ran").exists());
}

/// A trace line as a hook writes it.
const READ_PORT: &str = r#"{"t":"read","var":"PORT","by":"app","runtime":"node","pid":1}"#;

#[cfg(unix)]
#[test]
fn shows_what_happens_while_the_command_runs() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join(".env"), "PORT=1\nOLD_NAME=2\n").unwrap();
    // The command stands in for a hook.
    let script = format!("echo '{READ_PORT}' >> \"$ENVSIFT_TRACE_FILE\"");

    let output = envsift(&home, project.path())
        .args(["trace", "--live", "--", "sh", "-c", &script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("app reads PORT"), "{stderr}");

    let output = envsift(&home, project.path())
        .args(["trace", "--unused", "--", "sh", "-c", &script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("OLD_NAME"), "{stderr}");
    assert!(!stderr.contains("PORT"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn stops_the_command_after_the_given_time() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let started = Instant::now();

    let output = envsift(&home, project.path())
        .args(["trace", "--for", "500ms", "--json", "--"])
        .args(["sh", "-c", "sleep 60; echo late"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(started.elapsed() < Duration::from_secs(30));
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(data["exitCode"], 0);
    assert_eq!(data["stoppedAfterSeconds"], 1);
    assert!(!String::from_utf8_lossy(&output.stderr).contains("late"));
}

#[test]
fn compares_two_trace_files() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let update = r#"{"t":"read","var":"API_TOKEN","by":"fake-pkg","runtime":"node"}"#;
    fs::write(root.join("old.jsonl"), format!("{READ_PORT}\n")).unwrap();
    fs::write(root.join("new.jsonl"), format!("{READ_PORT}\n{update}\n")).unwrap();

    let output = envsift(&home, root)
        .args(["trace", "--json", "--compare", "old.jsonl", "new.jsonl"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let found: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(found["added"][0]["by"], "fake-pkg", "{found}");
    assert_eq!(found["added"][0]["name"], "API_TOKEN", "{found}");
    assert_eq!(found["removed"], serde_json::json!([]));

    envsift(&home, root)
        .args(["trace", "--compare", "old.jsonl", "missing.jsonl"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("could not read missing.jsonl"));
}

#[cfg(unix)]
#[test]
fn writes_the_summary_to_a_file_without_moving_output() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let output = envsift(&home, project.path())
        .args(["trace", "--summary", "result.json", "--"])
        .args(["sh", "-c", "echo from-the-app"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "from-the-app\n");
    let text = fs::read_to_string(project.path().join("result.json")).unwrap();
    let summary: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(summary["exitCode"], 0);
}

/// Traces a command that appends the events in `files` to the trace, as hooks would.
#[cfg(unix)]
fn replay(home: &TempDir, project: &Path, flags: &[&str], files: &str) -> std::process::Output {
    let script = format!("cat {files} >> \"$ENVSIFT_TRACE_FILE\"");
    envsift(home, project)
        .arg("trace")
        .args(flags)
        .args(["--", "sh", "-c", script.as_str()])
        .output()
        .unwrap()
}

#[cfg(unix)]
const ACCESS: &str = r#"{"t":"start","by":"node","runtime":"node","pid":1,"ts":1}
{"t":"read","var":"STRIPE_SECRET_KEY","by":"tiny-analytics","file":"node_modules/tiny-analytics/index.js","line":2,"runtime":"node","pid":1,"ts":2}
{"t":"enumerate","by":"debug","file":"node_modules/debug/index.js","line":1,"runtime":"node","pid":1,"ts":3}
"#;

#[cfg(unix)]
const MORE_ACCESS: &str = r#"{"t":"read","var":"DATABASE_URL","by":"tiny-analytics","file":"node_modules/tiny-analytics/index.js","line":5,"runtime":"node","pid":1,"ts":4}
"#;

/// A project whose two packages have versions.
#[cfg(unix)]
fn watched_project() -> TempDir {
    let project = tempfile::tempdir().unwrap();
    for (name, version) in [("tiny-analytics", "2.1.0"), ("debug", "4.3.4")] {
        let folder = project.path().join("node_modules").join(name);
        fs::create_dir_all(&folder).unwrap();
        let manifest = format!("{{\"version\":\"{version}\"}}");
        fs::write(folder.join("package.json"), manifest).unwrap();
    }
    fs::write(project.path().join("access.jsonl"), ACCESS).unwrap();
    fs::write(project.path().join("more.jsonl"), MORE_ACCESS).unwrap();
    project
}

#[cfg(unix)]
#[test]
fn saves_package_access_and_checks_it() {
    let home = tempfile::tempdir().unwrap();
    let project = watched_project();
    let root = project.path();

    let saved = replay(&home, root, &["--save"], "access.jsonl");
    assert!(saved.status.success(), "{saved:?}");
    let text = String::from_utf8_lossy(&saved.stderr);
    assert!(text.contains("Added to .envsift/packages.toml"), "{text}");
    assert!(text.contains("debug@4.3.4 lists every variable"), "{text}");
    let file = fs::read_to_string(root.join(".envsift/packages.toml")).unwrap();
    let allowed = "debug = [\"*\"]\ntiny-analytics = [\"STRIPE_SECRET_KEY\"]\n";
    assert!(file.ends_with(allowed), "{file}");

    let same = replay(&home, root, &["--check"], "access.jsonl");
    assert!(same.status.success(), "{same:?}");
    let text = String::from_utf8_lossy(&same.stderr);
    assert!(text.contains("Nothing new since"), "{text}");

    let more = replay(&home, root, &["--check"], "access.jsonl more.jsonl");
    assert_eq!(more.status.code(), Some(1), "{more:?}");
    let text = String::from_utf8_lossy(&more.stderr);
    let found = "tiny-analytics@2.1.0 reads DATABASE_URL\n┃   \
                 node_modules/tiny-analytics/index.js:5\n";
    assert!(text.contains(found), "{text}");
    assert!(text.contains("envsift trace --save -- sh -c"), "{text}");
    assert!(text.contains("envsift exec --fake-keys -- sh -c"), "{text}");

    // `--quiet` still says what failed, and `--json` lists it.
    let quiet = replay(
        &home,
        root,
        &["--check", "--quiet"],
        "access.jsonl more.jsonl",
    );
    assert_eq!(quiet.status.code(), Some(1), "{quiet:?}");
    let text = String::from_utf8_lossy(&quiet.stderr);
    assert!(text.contains("DATABASE_URL"), "{text}");
    let json = replay(
        &home,
        root,
        &["--check", "--json"],
        "access.jsonl more.jsonl",
    );
    assert_eq!(json.status.code(), Some(1), "{json:?}");
    let summary: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    let violation = &summary["check"]["violations"][0];
    assert_eq!(violation["variable"], "DATABASE_URL", "{summary:#}");
    assert_eq!(violation["version"], "2.1.0");
    assert_eq!(violation["line"], 5);
}

#[cfg(unix)]
#[test]
fn a_check_without_an_allow_file_does_not_run_the_command() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    envsift(&home, project.path())
        .args(["trace", "--check", "--", "sh", "-c", "touch ran"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("trace --save"));
    assert!(!project.path().join("ran").exists());
}

#[cfg(unix)]
#[test]
fn does_not_write_through_a_link_that_a_repository_could_bring() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = project.path();
    symlink(outside.path(), root.join(".envsift")).unwrap();
    envsift(&home, root)
        .args(["trace", "--save", "--", "sh", "-c", "touch ran"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("outside of the project"));
    assert!(!outside.path().join("packages.toml").exists());
    assert!(!root.join("ran").exists());

    // The trace file is emptied, so not even a link inside the project is followed.
    fs::write(root.join("kept"), "KEEP").unwrap();
    symlink("kept", root.join("envsift-trace.jsonl")).unwrap();
    envsift(&home, root)
        .args(["trace", "--", "sh", "-c", "touch ran"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("is a link"));
    assert_eq!(fs::read_to_string(root.join("kept")).unwrap(), "KEEP");
    assert!(!root.join("ran").exists());
}

#[cfg(unix)]
#[test]
fn a_run_that_was_not_traced_is_not_checked_or_saved() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    envsift(&home, root)
        .args(["trace", "--save", "--", "sh", "-c", "true"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("nothing was traced"));
    assert!(!root.join(".envsift").exists());

    fs::write(root.join("allow.toml"), "version = 1\n").unwrap();
    envsift(&home, root)
        .args(["trace", "--check", "allow.toml", "--", "sh", "-c", "true"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("nothing was traced"));

    // `npm test` with a runner the hooks do not reach: only npm itself was traced.
    let npm = r#"{"t":"start","by":"node","file":"/usr/lib/node_modules/npm/bin/npm-cli.js","runtime":"node","pid":1,"ts":1}"#;
    fs::write(root.join("npm.jsonl"), format!("{npm}\n")).unwrap();
    let flags = ["--check", "allow.toml", "--json"];
    let output = replay(&home, root, &flags, "npm.jsonl");
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    // Not even an empty result of a check, which would read as passed.
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(summary.get("check").is_none(), "{summary:#}");
}

#[cfg(unix)]
#[test]
fn a_run_with_code_that_was_not_seen_is_neither_checked_nor_saved() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let events = concat!(
        "{\"t\":\"start\",\"by\":\"node\",\"runtime\":\"node\",\"pid\":1}\n",
        "{\"t\":\"start\",\"by\":\"bun\",\"runtime\":\"bun\",\"pid\":2}\n",
    );
    fs::write(root.join("events.jsonl"), events).unwrap();

    let saved = replay(&home, root, &["--save"], "events.jsonl");
    assert_eq!(saved.status.code(), Some(3), "{saved:?}");
    assert!(!root.join(".envsift").exists());

    fs::write(root.join("allow.toml"), "version = 1\n").unwrap();
    let checked = replay(&home, root, &["--check", "allow.toml"], "events.jsonl");
    assert_eq!(checked.status.code(), Some(3), "{checked:?}");
    let shown = String::from_utf8_lossy(&checked.stderr);
    assert!(shown.contains("could not be seen"), "{shown}");
    // Only the runtime that was there is explained.
    assert!(!shown.contains("Deno"), "{shown}");
}
