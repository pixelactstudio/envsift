//! `envsift exec` and `envsift agent grant|approve|trust|revoke|log` on temporary projects. The
//! tests with a person in a terminal use `script`, so they only run on Linux.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

#[cfg(target_os = "linux")]
use broker_common::shell_line;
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
    assert!(
        entry["commandLine"]
            .as_str()
            .unwrap()
            .starts_with("sh -c 'echo ")
    );
    assert_eq!(entry["approval"], "policy");
    assert_eq!(entry["hidden"], 3);
    assert_eq!(entry["outcome"], "ran");
    assert_eq!(entry["exitCode"], 0);
    assert_eq!(
        entry["variables"],
        serde_json::json!(["API_TOKEN", "DB_PASSWORD", "PORT"])
    );
}

#[cfg(unix)]
#[test]
fn local_passwords_that_repeat_a_word_stay_readable() {
    let project = Project::empty();
    let url = "http://clickhouse:8123";
    project.write(
        ".env",
        &format!("CLICKHOUSE_PASSWORD=clickhouse\nCLICKHOUSE_URL={url}\n"),
    );
    let run = || {
        let script = "echo \"connecting to $CLICKHOUSE_URL\"";
        let args = ["exec", "--", "sh", "-c", script];
        run_expecting(project.envsift().args(args), 0).0
    };
    assert_eq!(run(), format!("connecting to {url}\n"));
    // Somebody else's database has the same one.
    project.write(".env.production", "CLICKHOUSE_PASSWORD=clickhouse\n");
    assert_eq!(run(), "connecting to http://[CLICKHOUSE_PASSWORD]:8123\n");

    // The file next to it says that the database is not here.
    let project = Project::empty();
    project.write(".env", "CLICKHOUSE_PASSWORD=clickhouse\n");
    let mask = |expected: &str| {
        let args = ["mask", "--", "echo", "clickhouse"];
        assert_eq!(run_expecting(project.envsift().args(args), 0).0, expected);
    };
    mask("clickhouse\n");
    project.write(".env.local", "CLICKHOUSE_HOST=ch.example.com\n");
    mask("[CLICKHOUSE_PASSWORD]\n");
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

/// Prints `API_TOKEN` with the production values.
#[cfg(unix)]
const PRODUCTION: [&str; 7] = [
    "exec",
    "--env",
    "production",
    "--",
    "sh",
    "-c",
    "echo $API_TOKEN",
];

#[cfg(unix)]
#[test]
fn production_needs_approval() {
    let project = Project::empty();
    let token = secret("live", 40);
    project.write(".env.production", &format!("API_TOKEN={token}\n"));
    let (stdout, stderr) = run_expecting(project.envsift().args(PRODUCTION), 3);
    assert!(stderr.contains("envsift agent approve"), "{stderr}");
    assert_eq!(stdout, "");
    assert_hidden(&stderr, &[&token]);
    let entry = last_audit_entry(&project);
    assert_eq!(entry["outcome"], "not-granted");
    assert_eq!(entry["caller"], "an unknown program");

    let (waiting, _) = run_expecting(project.envsift().args(["agent", "approve", "--json"]), 0);
    let waiting: serde_json::Value = serde_json::from_str(&waiting).unwrap();
    assert_eq!(waiting[0]["command"], "sh -c 'echo $API_TOKEN'");
    assert_eq!(waiting[0]["env"], "production");
}

#[cfg(target_os = "linux")]
#[test]
fn nobody_is_asked_for_a_program_that_has_ended() {
    let project = Project::empty();
    let token = secret("live", 40);
    project.write(".env.production", &format!("API_TOKEN={token}\n"));
    let line = [&[env!("CARGO_BIN_EXE_envsift")][..], &PRODUCTION].concat();
    let script = shell_line(&line) + "; exit $?";
    let mut shell = project.command("sh");
    let (_, stderr) = run_expecting(shell.args(["-c", &script]), 3);
    let (waiting, _) = run_expecting(project.envsift().args(["agent", "approve"]), 0);
    assert!(waiting.contains("Nothing is waiting"), "{waiting}");

    // A question of a program that is still there.
    run_expecting(project.envsift().args(PRODUCTION), 3);
    let (waiting, _) = run_expecting(project.envsift().args(["agent", "approve", "--json"]), 0);
    let waiting: serde_json::Value = serde_json::from_str(&waiting).unwrap();
    assert_eq!(waiting.as_array().unwrap().len(), 1, "{waiting}");

    // What the first one was told to say still works.
    let id = stderr.split("envsift agent approve ").nth(1).unwrap();
    let (code, shown) = project.in_terminal(&["agent", "approve", &id[..5]], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    let (stdout, _) = run_expecting(project.envsift().args(PRODUCTION), 0);
    assert_eq!(stdout, "[API_TOKEN]\n");
}

#[cfg(target_os = "linux")]
#[test]
fn trusting_a_local_host_warns_about_https() {
    let project = Project::empty();
    let rule = "[variables.ACME_API_KEY]\nhosts = [\"127.0.0.1:48400\"]\n";
    project.write(".envsift/agent.toml", rule);
    let (code, shown) = project.in_terminal(&["agent", "trust"], "n\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("`http://127.0.0.1:48400`"), "{shown}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_person_opens_production_for_some_minutes() {
    let project = Project::empty();
    let token = secret("live", 40);
    project.write(".env.production", &format!("API_TOKEN={token}\n"));
    let grant = ["agent", "grant", "production", "--minutes", "5"];
    let (code, shown) = project.in_terminal(&grant, "n\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(project.grant_file("production").is_none(), "{shown}");
    let (code, shown) = project.in_terminal(&grant, "y\n");
    assert_eq!(code, Some(0), "{shown}");
    let answer = "Agents can use production for 5 minutes.";
    assert!(shown.contains(answer), "{shown}");

    for mut agent in [project.envsift(), project.agent()] {
        let (stdout, stderr) = run_expecting(agent.args(PRODUCTION), 0);
        assert_eq!(stdout, "[API_TOKEN]\n");
        assert_hidden(&stderr, &[&token]);
    }
    assert_eq!(last_audit_entry(&project)["approval"], "grant");

    // An agent may give access back.
    let (revoked, _) = run_expecting(project.agent().args(["agent", "revoke", "production"]), 0);
    assert!(revoked.contains("Revoked: production."), "{revoked}");
    run_expecting(project.envsift().args(PRODUCTION), 3);
}

#[cfg(target_os = "linux")]
#[test]
fn a_person_is_asked_right_away() {
    let project = Project::empty();
    let token = secret("live", 40);
    project.write(".env.production", &format!("API_TOKEN={token}\n"));
    let (code, shown) = project.in_terminal(&PRODUCTION, "\n");
    assert_eq!(code, Some(3), "{shown}");
    assert!(shown.contains("did not approve"), "{shown}");
    let (code, shown) = project.in_terminal(&PRODUCTION, "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        shown.contains("with the production values (1 variable)"),
        "{shown}"
    );
    assert!(shown.contains("[API_TOKEN]"), "{shown}");
    assert_hidden(&shown, &[&token]);
    assert_eq!(last_audit_entry(&project)["caller"], "a person");
    // Once means once.
    run_expecting(project.envsift().args(PRODUCTION), 3);

    let (code, shown) = project.in_terminal(&PRODUCTION, "t\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("[t] everything in production"), "{shown}");
    assert_eq!(last_audit_entry(&project)["approval"], "person-for-minutes");
    run_expecting(project.envsift().args(PRODUCTION), 0);
    assert_eq!(last_audit_entry(&project)["approval"], "grant");
}

#[cfg(target_os = "linux")]
#[test]
fn people_can_ask_for_raw_output() {
    let project = Project::empty();
    let token = secret("token", 40);
    project.write(".env", &format!("API_TOKEN={token}\n"));
    let raw = [
        "exec",
        "--raw",
        "--",
        "sh",
        "-c",
        "test -t 1 && echo $API_TOKEN",
    ];
    let (code, shown) = project.in_terminal(&raw, "");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains(&token), "the output is not raw");
    let (stdout, stderr) = run_expecting(project.envsift().args(raw), 3);
    assert!(stderr.contains("a person has to do this"), "{stderr}");
    assert_eq!(stdout, "");
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_sees_a_terminal_where_a_person_does() {
    let project = Project::empty();
    let token = secret("token", 32);
    project.write(".env", &format!("API_TOKEN={token}\n"));
    project.write(
        "look.sh",
        "for n in 0 1 2; do test -t $n && echo \"$n is a terminal\" >&2; done\n\
         echo \"token=$API_TOKEN\"\n",
    );
    let line = format!("'{}' exec -- sh look.sh", env!("CARGO_BIN_EXE_envsift"));
    for (rest, terminals) in [
        ("", "012"),
        ("| cat", "02"),
        ("2> errors; cat errors", "01"),
    ] {
        let (_, shown) = project.shell_in_terminal(&format!("{line} {rest}"), "", |_| {});
        for n in ["0", "1", "2"] {
            let is_there = shown.contains(&format!("{n} is a terminal"));
            assert_eq!(is_there, terminals.contains(n), "{rest}: {shown}");
        }
        assert!(shown.contains("token=[API_TOKEN]"), "{rest}: {shown}");
        assert_hidden(&shown, &[&token]);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_ends_when_envsift_is_killed() {
    let project = Project::empty();
    project.write(".env", "GREETING=hello\n");
    // It gives envsift the time to start what ends it. The shell goes on after a write that fails.
    project.write(
        "server.sh",
        "echo $$ > pid; sleep 1; kill -KILL $PPID; while :; do echo line; sleep 0.1; done\n",
    );
    let line = format!(
        "'{}' exec -- sh server.sh; sleep 2; \
         grep -qs 'State:.[RSD]' /proc/$(cat pid)/status && echo still there; echo looked",
        env!("CARGO_BIN_EXE_envsift")
    );
    let (_, shown) = project.shell_in_terminal(&line, "", |_| {});
    assert!(shown.contains("looked"), "{shown}");
    assert!(!shown.contains("still there"), "{shown}");
}

#[cfg(target_os = "linux")]
#[test]
fn looser_rules_count_after_a_person_trusts_them() {
    let project = Project::empty();
    project.write(".env.production", "API_TOKEN=production-token-value\n");
    project.write(
        ".envsift/agent.toml",
        "[environments.production]\nallow = \"auto\"\n",
    );
    let (_, stderr) = run_expecting(project.envsift().args(PRODUCTION), 3);
    assert!(stderr.contains("envsift agent trust"), "{stderr}");
    assert!(stderr.contains("production: grant → auto"), "{stderr}");
    run_expecting(project.envsift().args(["agent", "trust"]), 3);

    let (code, shown) = project.in_terminal(&["agent", "trust"], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("production: grant → auto"), "{shown}");
    let (stdout, _) = run_expecting(project.envsift().args(PRODUCTION), 0);
    assert_eq!(stdout, "[API_TOKEN]\n");
}

#[test]
fn the_policy_file_can_deny_everything() {
    let project = Project::empty();
    project.write(".env", "API_TOKEN=development-token-value\n");
    project.write(
        ".envsift/agent.toml",
        "[environments.development]\nallow = \"deny\"\n",
    );
    let exec = ["exec", "--", "envsift-never-runs"];
    let (_, stderr) = run_expecting(project.envsift().args(exec), 3);
    assert!(
        stderr.contains("does not allow the use of development values"),
        "{stderr}"
    );
    assert!(project.audit_log().contains("\"outcome\":\"denied\""));
    let grant = ["agent", "grant", "development"];
    run_expecting(project.envsift().args(grant), 2);
}

/// An app can load the env file of another one. The rules next to that file count too.
#[cfg(unix)]
#[test]
fn the_policy_beside_a_shared_file_counts() {
    let project = Project::empty();
    project.write(
        "package.json",
        "{\"private\":true,\"workspaces\":[\"api\",\"jobs\",\"web\"]}",
    );
    for app in ["api", "jobs", "web"] {
        let manifest = format!("{{\"name\":\"{app}\"}}");
        project.write(&format!("{app}/package.json"), &manifest);
    }
    project.write("api/.env", "API_TOKEN=development-token-value\n");
    project.write(
        "web/compose.yaml",
        "services:\n  web:\n    image: web\n    env_file: ../api/.env\n",
    );
    std::os::unix::fs::symlink("../api/.env", project.root.join("jobs/.env")).unwrap();

    let exec = ["exec", "--", "sh", "-c", "echo $API_TOKEN"];
    let run = |app: &str, code: i32| {
        let mut agent = project.agent();
        agent.current_dir(project.root.join(app));
        run_expecting(agent.args(exec), code)
    };
    for app in ["jobs", "web"] {
        assert_eq!(run(app, 0).0, "[API_TOKEN]\n", "{app}");
    }

    let policy = "api/.envsift/agent.toml";
    project.write(policy, "[variables.API_TOKEN]\ncommands = [\"true\"]\n");
    for app in ["jobs", "web"] {
        let (_, stderr) = run(app, 0);
        assert!(stderr.contains("Left out: API_TOKEN."), "{app}: {stderr}");
    }

    project.write(policy, "[environments.development]\nallow = \"deny\"\n");
    let refused = "does not allow the use of development values";
    let status = |app: &str| -> serde_json::Value {
        let mut status = project.envsift();
        status.current_dir(project.root.join(app));
        let (stdout, _) = run_expecting(status.args(["agent", "status", "--json"]), 0);
        serde_json::from_str(&stdout).unwrap()
    };
    for app in ["jobs", "web"] {
        let (_, stderr) = run(app, 3);
        assert!(stderr.contains(refused), "{app}: {stderr}");
        let status = status(app);
        assert_eq!(status["environments"][0]["name"], "development");
        assert_eq!(status["environments"][0]["allow"], "deny", "{app}");
        assert_eq!(status["real"], serde_json::json!([]), "{app}");
        let describe = ("env_describe", serde_json::json!({ "app": app }));
        let (results, _) = project.mcp(&[describe]);
        let text = results[0]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(refused), "{app}: {text}");
    }
}

#[test]
fn giving_access_needs_a_terminal() {
    let project = Project::empty();
    let grant = ["agent", "grant", "production"];
    let (_, stderr) = run_expecting(project.envsift().args(grant), 3);
    assert!(stderr.contains("there is no terminal here"), "{stderr}");
    assert!(project.grant_file("production").is_none());
    run_expecting(project.envsift().args(["agent", "grant", "../x"]), 2);
    run_expecting(project.envsift().args(["agent", "unattended", "on"]), 3);
    run_expecting(project.envsift().args(["agent", "approve", "nope"]), 2);
    let (stdout, _) = run_expecting(project.envsift().args(["agent", "approve"]), 0);
    assert!(stdout.contains("Nothing is waiting"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn ci_jobs_run_without_a_person() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("skipping: this is not a CI job");
        return;
    }
    let project = Project::empty();
    project.write(".env.production", "API_TOKEN=production-token-value\n");
    let mut job = project.envsift();
    job.env("GITHUB_ACTIONS", "true").args(PRODUCTION);
    assert_eq!(run_expecting(&mut job, 0).0, "[API_TOKEN]\n");
    assert_eq!(last_audit_entry(&project)["approval"], "unattended");
    let mut agent = project.agent();
    agent.env("GITHUB_ACTIONS", "true").args(PRODUCTION);
    run_expecting(&mut agent, 3);
}

#[cfg(unix)]
#[test]
fn a_missing_environment_does_not_fall_back() {
    let project = Project::empty();
    project.write(".env", "API_TOKEN=development-token-value\n");
    let (stdout, stderr) = run_expecting(project.envsift().args(PRODUCTION), 2);
    assert!(stderr.contains("no production environment"), "{stderr}");
    assert!(stderr.contains("found: development"), "{stderr}");
    assert_eq!(stdout, "");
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
    assert!(!text.contains("API_TOKEN"), "{text}");
    assert_hidden(&text, &["log-test-token-value"]);

    let first = text.split("  ").next().unwrap();
    assert!(first == "just now" || first.ends_with(" ago"), "{text}");
    // Details say the exact time, and no line is longer than people can read.
    let line = |n: i32| format!("LONG_VARIABLE_NAME_{n}=x\n");
    let lines: Vec<String> = (10..50).map(line).collect();
    project.write(".env", &lines.concat());
    run_expecting(project.envsift().args(["exec", "--", "true"]), 0);
    let verbose = ["agent", "log", "--limit", "1", "--verbose"];
    let (_, details) = run_expecting(project.envsift().args(verbose), 0);
    let words: Vec<&str> = details.split_whitespace().collect();
    let words = words.join(" ");
    for part in [" UTC, exec in ", ", 40 variables LONG_", "_NAME_49"] {
        assert!(words.contains(part), "{part}: {details}");
    }
    let mut lines = details.lines();
    assert!(lines.all(|line| line.len() <= 100), "{details}");

    let command = ["login", "--password", "typed-into-the-command"];
    let line = [&["exec", "--", "echo"][..], &command].concat();
    run_expecting(project.envsift().args(line), 0);
    let (text, _) = run_expecting(project.envsift().args(["agent", "log"]), 0);
    assert!(text.contains("echo login --password [hidden]"), "{text}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_variable_can_be_for_some_commands_only() {
    let project = Project::empty();
    let token = secret("token", 40);
    project.write(".env", &format!("API_TOKEN={token}\nPORT=3000\n"));
    project.write("print.sh", "echo \"$PORT:$API_TOKEN\"\n");
    project.write(
        ".envsift/agent.toml",
        "[variables.\"API_*\"]\ncommands = [\"sh print.sh\"]\n",
    );
    // A rule that takes something away needs nobody.
    let (stdout, _) = run_expecting(project.agent().args(["exec", "--", "sh", "print.sh"]), 0);
    assert_eq!(stdout, "3000:[API_TOKEN]\n");
    let others = [
        &["sh", "./print.sh"][..],
        &["sh", "-c", "sh print.sh"],
        &["env", "sh", "print.sh"],
    ];
    for other in others {
        let mut agent = project.agent();
        let (stdout, stderr) = run_expecting(agent.args(["exec", "--"]).args(other), 0);
        assert_eq!(stdout, "3000:\n", "{other:?}");
        assert!(stderr.contains("Left out: API_TOKEN."), "{stderr}");
        assert_eq!(
            last_audit_entry(&project)["variables"],
            serde_json::json!(["PORT"])
        );
    }
}

#[cfg(unix)]
#[test]
fn a_secret_of_the_shell_keeps_its_name_in_the_log() {
    let project = Project::empty();
    project.write("package.json", r#"{"dependencies": {"next": "16"}}"#);
    let token = secret("shell", 40);
    for value in [
        "${SHELL_TOKEN}",
        "see <${SHELL_TOKEN}>",
        "${ENVSIFT_NOT_SET:-$SHELL_TOKEN}",
    ] {
        project.write(".env", &format!("NOTE={value}\n"));
        let mut agent = project.agent();
        agent.env("SHELL_TOKEN", &token);
        let line = ["exec", "--", "sh", "-c", "echo \"$NOTE\""];
        let (stdout, _) = run_expecting(agent.args(line), 0);
        assert_hidden(&stdout, &[&token]);
        let logged = &last_audit_entry(&project)["variables"];
        let label = "NOTE (from SHELL_TOKEN)";
        assert_eq!(*logged, serde_json::json!([label]), "{value}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_person_can_pause_all_agents() {
    let project = Project::empty();
    project.write(".env", "GREETING=hello\n");
    let print = ["exec", "--", "sh", "-c", "echo $GREETING"];
    for mut command in [project.envsift(), project.agent()] {
        run_expecting(command.args(["agent", "pause"]), 3);
    }
    let (code, shown) = project.in_terminal(&["agent", "pause"], "");
    assert_eq!(code, Some(0), "{shown}");

    for mut command in [project.envsift(), project.agent()] {
        let (stdout, stderr) = run_expecting(command.args(print), 3);
        assert_eq!(stdout, "");
        assert!(
            stderr.contains("a person has paused all agents"),
            "{stderr}"
        );
    }
    let entry = last_audit_entry(&project);
    assert_eq!(entry["outcome"], "denied");
    assert_eq!(entry["caller"], "Claude Code");
    let call = ("env_describe", serde_json::json!({}));
    let (results, _) = project.mcp(&[call]);
    assert_eq!(results[0]["isError"], true, "{results:?}");
    // The person goes on working.
    let (code, shown) = project.in_terminal(&print, "");
    assert_eq!(code, Some(0), "{shown}");

    run_expecting(project.agent().args(["agent", "resume"]), 3);
    let (_, shown) = project.in_terminal(&["agent", "resume"], "n\n");
    assert!(shown.contains("Agents stay paused."), "{shown}");
    run_expecting(project.agent().args(print), 3);
    let (_, shown) = project.in_terminal(&["agent", "resume"], "y\n");
    assert!(shown.contains("Agents can work again."), "{shown}");
    let (stdout, _) = run_expecting(project.agent().args(print), 0);
    assert_eq!(stdout, "hello\n");
}

#[cfg(target_os = "linux")]
#[test]
fn status_says_what_is_open() {
    let project = Project::empty();
    let token = secret("token", 40);
    project.write(".env", &format!("API_TOKEN={token}\nPORT=3000\n"));
    project.write(".env.production", "PORT=80\n");
    let agent = "#!/bin/sh\n";
    project.write("bin/codex", agent);
    let status = |project: &Project| -> serde_json::Value {
        let mut command = project.envsift();
        command.env(
            "PATH",
            format!("{}/bin:/usr/bin:/bin", project.root.display()),
        );
        let (json, _) = run_expecting(command.args(["agent", "status", "--json"]), 0);
        assert_hidden(&json, &[&token]);
        serde_json::from_str(&json).unwrap()
    };
    let before = status(&project);
    assert_eq!(before["secretFiles"], serde_json::json!([".env"]));
    assert_eq!(before["real"], serde_json::json!(["API_TOKEN"]));
    assert_eq!(before["runs"]["total"], 0);
    let names = |status: &serde_json::Value| -> Vec<String> {
        let environments = status["environments"].as_array().unwrap().iter();
        let name = |environment: &serde_json::Value| {
            let (name, allow) = (&environment["name"], &environment["allow"]);
            format!("{}: {}", name.as_str().unwrap(), allow.as_str().unwrap())
        };
        environments.map(name).collect()
    };
    assert_eq!(names(&before), ["development: auto", "production: grant"]);
    let commands = |status: &serde_json::Value| status["gaps"].to_string();
    assert!(commands(&before).contains("envsift agent init"), "{before}");

    run_expecting(project.envsift().args(["agent", "init", "--yes"]), 0);
    run_expecting(project.agent().args(["exec", "--", "true"]), 0);
    let after = status(&project);
    assert!(!commands(&after).contains("envsift agent init"), "{after}");
    assert_eq!(
        after["runs"],
        serde_json::json!({ "total": 1, "locked": 0 })
    );

    let (page, _) = run_expecting(project.envsift().args(["agent", "status"]), 0);
    assert!(page.contains("1 env file with secrets"), "{page}");
    assert_hidden(&page, &[&token]);
}

#[cfg(windows)]
#[test]
fn starts_cmd_files_by_their_name() {
    let project = Project::empty();
    project.write("bin/hello", "#!/bin/sh\n");
    let script = "@echo off\r\necho first=%~1\r\necho second=%2\r\n";
    project.write("bin/hello.cmd", script);
    let mut path = vec![project.root.join("bin")];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let path = std::env::join_paths(path).unwrap();
    for command in ["exec", "run", "mask", "trace"] {
        let arguments = [command, "--", "hello", "two words", "a&b"];
        let mut envsift = project.envsift();
        let (stdout, _) = run_expecting(envsift.args(arguments).env("PATH", &path), 0);
        assert!(stdout.contains("first=two words"), "{command}: {stdout}");
        assert!(stdout.contains("second=\"a&b\""), "{command}: {stdout}");
    }
}
