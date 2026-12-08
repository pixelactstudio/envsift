//! `envsift exec` and `envsift agent grant|revoke|log` on temporary projects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use std::fs;

use broker_common::{Project, run_expecting};
#[cfg(unix)]
use broker_common::{assert_hidden, secret};

/// The last line of the audit log as JSON.
#[cfg(unix)]
fn last_audit_entry(project: &Project) -> serde_json::Value {
    let log = project.audit_log();
    let line = log.lines().last().expect("the audit log is empty");
    serde_json::from_str(line).unwrap()
}

#[cfg(unix)]
#[test]
fn exec_scrubs_output_and_writes_an_audit_line() {
    let project = Project::empty();
    let token = secret("token", 32);
    let password = secret("password", 24);
    project.write(
        ".env",
        &format!("API_TOKEN={token}\nDB_PASSWORD={password}\nPORT=3000\n"),
    );
    let script = concat!(
        "echo \"token=$API_TOKEN\"; ",
        "printf %s \"$DB_PASSWORD\" | od -An -tx1 | tr -d ' \\n'; echo; ",
        "echo \"port=$PORT\"; ",
        "echo \"password=$DB_PASSWORD\" >&2",
    );
    let (stdout, stderr) = run_expecting(
        project.envsift().args(["exec", "--", "sh", "-c", script]),
        0,
    );
    assert_eq!(stdout, "token=[API_TOKEN]\n[DB_PASSWORD]\nport=3000\n");
    assert_eq!(stderr, "password=[DB_PASSWORD]\n");

    let log = project.audit_log();
    assert_hidden(&log, &[&token, &password]);
    let entry = last_audit_entry(&project);
    assert_eq!(entry["via"], "exec");
    assert_eq!(entry["env"], "development");
    assert_eq!(entry["command"], "sh");
    assert_eq!(entry["outcome"], "ran");
    assert_eq!(entry["exitCode"], 0);
    assert_eq!(
        entry["variables"],
        serde_json::json!(["API_TOKEN", "DB_PASSWORD", "PORT"])
    );
}

#[cfg(unix)]
#[test]
fn exec_passes_the_exit_code_through() {
    let project = Project::empty();
    project.write(".env", "GREETING=hello-world\n");
    run_expecting(
        project.envsift().args(["exec", "--", "sh", "-c", "exit 7"]),
        7,
    );
    assert_eq!(last_audit_entry(&project)["exitCode"], 7);
}

#[cfg(unix)]
#[test]
fn production_needs_a_grant() {
    let project = Project::empty();
    let token = secret("live", 40);
    project.write(".env.production", &format!("API_TOKEN={token}\n"));
    let exec = [
        "exec",
        "--env",
        "production",
        "--",
        "sh",
        "-c",
        "echo $API_TOKEN",
    ];

    let (stdout, stderr) = run_expecting(project.envsift().args(exec), 3);
    assert!(
        stderr.contains("envsift agent grant production"),
        "{stderr}"
    );
    assert_eq!(stdout, "");
    assert_eq!(last_audit_entry(&project)["outcome"], "not-granted");

    let grant = ["agent", "grant", "production", "--minutes", "5", "--yes"];
    let (granted, _) = run_expecting(project.envsift().args(grant), 0);
    assert!(
        granted.contains("Agents can use production until"),
        "{granted}"
    );
    let (stdout, stderr) = run_expecting(project.envsift().args(exec), 0);
    assert_eq!(stdout, "[API_TOKEN]\n");
    assert_hidden(&format!("{stdout}{stderr}"), &[&token]);

    let (revoked, _) = run_expecting(project.envsift().args(["agent", "revoke", "production"]), 0);
    assert!(revoked.contains("Revoked: production."), "{revoked}");
    run_expecting(project.envsift().args(exec), 3);
}

#[test]
fn expired_and_broken_grants_do_not_count() {
    let project = Project::empty();
    project.write(".env.production", "API_TOKEN=not-a-real-token-value\n");
    let exec = ["exec", "--env", "production", "--", "envsift-never-runs"];
    let grant = ["agent", "grant", "production", "--yes"];
    run_expecting(project.envsift().args(grant), 0);
    let file = project.grant_file("production").expect("no grant file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let text = fs::read_to_string(&file).unwrap();
    let mut stored: serde_json::Value = serde_json::from_str(&text).unwrap();
    stored["expiresAt"] = serde_json::json!("2001-01-01T00:00:00Z");
    fs::write(&file, stored.to_string()).unwrap();
    let (_, stderr) = run_expecting(project.envsift().args(exec), 3);
    assert!(stderr.contains("needs a grant"), "{stderr}");

    fs::write(&file, "{ not json").unwrap();
    run_expecting(project.envsift().args(exec), 3);
}

#[test]
fn grants_need_confirmation_without_a_terminal() {
    let project = Project::empty();
    let (_, stderr) = run_expecting(project.envsift().args(["agent", "grant", "production"]), 2);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(project.grant_file("production").is_none());
    run_expecting(
        project.envsift().args(["agent", "grant", "../x", "--yes"]),
        2,
    );
}

#[cfg(unix)]
#[test]
fn the_policy_file_overrides_the_defaults() {
    let project = Project::empty();
    project.write(".env", "API_TOKEN=development-token-value\n");
    project.write(".env.production", "API_TOKEN=production-token-value\n");
    project.write(
        ".envsift/agent.toml",
        "[environments.development]\nallow = \"deny\"\n\n\
         [environments.production]\nallow = \"auto\"\n",
    );
    let (_, stderr) = run_expecting(project.envsift().args(["exec", "--", "true"]), 3);
    assert!(
        stderr.contains("does not let agents use the development environment"),
        "{stderr}"
    );
    assert_eq!(last_audit_entry(&project)["outcome"], "denied");
    let (stdout, _) = run_expecting(
        project.envsift().args([
            "exec",
            "--env",
            "production",
            "--",
            "sh",
            "-c",
            "echo $API_TOKEN",
        ]),
        0,
    );
    assert_eq!(stdout, "[API_TOKEN]\n");
    run_expecting(
        project
            .envsift()
            .args(["agent", "grant", "development", "--yes"]),
        2,
    );
}

#[cfg(unix)]
#[test]
fn agent_log_lists_runs() {
    let project = Project::empty();
    project.write(".env", "API_TOKEN=log-test-token-value\n");
    let (empty, _) = run_expecting(project.envsift().args(["agent", "log"]), 0);
    assert_eq!(empty, "No agent runs yet.\n");
    run_expecting(project.envsift().args(["exec", "--", "true"]), 0);
    run_expecting(project.envsift().args(["exec", "--", "false"]), 1);

    let (json, _) = run_expecting(project.envsift().args(["agent", "log", "--json"]), 0);
    let entries: serde_json::Value = serde_json::from_str(&json).unwrap();
    let codes: Vec<i64> = entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["exitCode"].as_i64().unwrap())
        .collect();
    assert_eq!(codes, [0, 1]);
    let (text, _) = run_expecting(project.envsift().args(["agent", "log", "--limit", "1"]), 0);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("exit 1") && text.contains("false"), "{text}");
    assert_hidden(&text, &["log-test-token-value"]);
}
