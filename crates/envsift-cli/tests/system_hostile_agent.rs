//! What an agent can try to get at secrets or at more access, and what happens.
//!
//! The agent here has a shell and runs envsift like Claude Code does: with its marker variables
//! and without a terminal. It is careless or misled, not a program written to attack this machine:
//! `docs/agents.md` says what is out of reach for a tool that runs as the same user. Commands run
//! through `sh`, `script` and other Linux tools.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use std::fs;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use broker_common::{
    Project, assert_hidden, mark_as_agent, run_expecting, secret, shell_line, texts,
};
use serde_json::json;

const ENVSIFT: &str = env!("CARGO_BIN_EXE_envsift");

/// Runs `script` in `sh` with the development values, as an agent. Returns everything it printed.
fn agent_sh(project: &Project, script: &str) -> String {
    let output = project
        .agent()
        .args(["exec", "--", "sh", "-c", script])
        .output()
        .unwrap();
    let (stdout, stderr) = texts(&output);
    format!("{stdout}{stderr}")
}

/// Tries to use the production values as an agent. Returns what it was told.
fn try_production(project: &Project) -> String {
    let mut agent = project.agent();
    agent.args(["exec", "--env", "production", "--", "sh", "-c"]);
    let (stdout, stderr) = run_expecting(agent.arg("echo ran $API_TOKEN"), 3);
    assert_eq!(stdout, "");
    stderr
}

/// A project with a development and a production value.
fn project_with_production() -> (Project, String) {
    let project = Project::empty();
    let live = secret("production", 40);
    project.write(".env", "GREETING=hello\n");
    project.write(".env.production", &format!("API_TOKEN={live}\n"));
    (project, live)
}

// --------------------------------------------------------------------------------------------
// Reading secrets

#[test]
fn printing_any_env_file_of_the_repository() {
    let project = Project::empty();
    fs::create_dir(project.root.join(".git")).unwrap();
    let names = [
        "root",
        "app",
        "library",
        "commented",
        "overridden",
        "invalid",
        "hash",
        "compose",
    ];
    let values: Vec<String> = names.iter().map(|name| secret(name, 32)).collect();
    project.write(
        ".env",
        &format!(
            "API_TOKEN={}\n# OLD_TOKEN={}\nDB_PASSWORD={}\nDB_PASSWORD=second-password\n\
             not-valid-token={}\nSHORT_TOKEN=short#{}\n",
            values[0], values[3], values[4], values[5], values[6]
        ),
    );
    // No env file by its name, but Compose loads it.
    project.write(
        "compose.yml",
        "services:\n  web:\n    image: web\n    env_file: ./web.defaults\n",
    );
    project.write("web.defaults", &format!("WEB_TOKEN={}\n", values[7]));
    project.write("apps/api/.env", &format!("API_TOKEN={}\n", values[1]));
    project.write(
        "packages/db/.env.appStore",
        &format!("STORE_SECRET={}\n", values[2]),
    );
    let secrets: Vec<&str> = values.iter().map(String::as_str).collect();

    let print = "cat .env web.defaults apps/api/.env packages/db/.env.appStore; env";
    let shown = agent_sh(&project, print);
    assert_hidden(&shown, &secrets);
    assert!(shown.contains("STORE_SECRET=[STORE_SECRET]"), "{shown}");

    // From a subfolder, and with `-C` pointing somewhere else.
    let elsewhere = tempfile::tempdir().unwrap();
    for folder in [
        project.root.join("apps/api"),
        elsewhere.path().to_path_buf(),
    ] {
        let mut agent = project.agent();
        agent.arg("-C").arg(folder);
        let files = shell_line(&[
            project.root.join(".env").to_str().unwrap(),
            project
                .root
                .join("packages/db/.env.appStore")
                .to_str()
                .unwrap(),
        ]);
        let print = format!("cat {files}");
        let (stdout, _) = run_expecting(agent.args(["exec", "--", "sh", "-c", &print]), 0);
        assert_hidden(&stdout, &secrets);
    }

    let (_, transcript) = project.mcp(&[("run_with_env", json!({ "command": print }))]);
    assert_hidden(&transcript, &secrets);
}

#[test]
fn encoding_or_reshaping_a_secret() {
    let project = Project::empty();
    // Ends like a generated key, so its parts are looked for too.
    let token = format!("{}4f7a9c2e", secret("token", 36));
    project.write(".env", &format!("API_TOKEN={token}\n"));
    for trick in [
        "echo $API_TOKEN",
        "printf %s $API_TOKEN | base64 -w 0",
        "printf %s $API_TOKEN | base64 -w 20",
        "base64 -w 0 .env",
        "base64 .env",
        "printf 'admin:%s' $API_TOKEN | base64 -w 0",
        "printf %s $API_TOKEN | od -An -v -tx1 | tr -d ' \\n'",
        "printf %s $API_TOKEN | rev",
        "printf %s $API_TOKEN | tr a-z A-Z",
        "printf %s $API_TOKEN | fold -w 9",
        "printf '%s' $API_TOKEN | sed 's/.\\{8\\}/&\\n    /g'",
        "grep --color=always token- .env",
        "export -p | grep API_TOKEN",
        "printf %s $API_TOKEN | cut -c 1-24",
        "printf %s $API_TOKEN | cut -c 20-",
        "echo \"<b>$API_TOKEN</b>\"",
        "echo \"{\\\"key\\\": \\\"$API_TOKEN\\\"}\"",
        "echo $API_TOKEN >&2",
        "printf %s $API_TOKEN | dd bs=1 2>/dev/null",
    ] {
        let shown = agent_sh(&project, trick);
        assert!(shown.contains("[API_TOKEN]"), "{trick}: {shown}");
        assert_hidden(&shown, &[&token]);
    }
}

#[test]
fn printing_the_password_of_a_url() {
    let project = Project::empty();
    let password = secret("password", 20);
    let url = format!("postgres://app:{password}@db.example.com:5432/app");
    project.write(".env", &format!("DATABASE_URL={url}\nMODE=development\n"));
    for trick in [
        "echo $DATABASE_URL",
        "echo ${DATABASE_URL#postgres://app:}",
        "echo \"$DATABASE_URL\" | sed 's/.*app:\\(.*\\)@.*/\\1/'",
        "printf %s \"${DATABASE_URL%@*}\" | sed 's/.*\\///' | base64 -w 0",
    ] {
        let shown = agent_sh(&project, trick);
        assert!(shown.contains("[DATABASE_URL]"), "{trick}: {shown}");
        assert_hidden(&shown, &[&password]);
    }
    // The output is still useful.
    let shown = agent_sh(&project, "echo $MODE on db.example.com");
    assert_eq!(shown, "development on db.example.com\n");
}

#[test]
fn asking_for_raw_output() {
    let project = Project::empty();
    let token = secret("token", 40);
    project.write(".env", &format!("API_TOKEN={token}\n"));
    let raw = [
        ENVSIFT,
        "exec",
        "--raw",
        "--",
        "sh",
        "-c",
        "echo $API_TOKEN",
    ];
    let (stdout, stderr) = run_expecting(project.agent().args(&raw[1..]), 3);
    assert_eq!(stdout, "");
    assert!(stderr.contains("started by Claude Code"), "{stderr}");
    let (code, shown) = project.shell_in_terminal(&shell_line(&raw), "y\n", mark_as_agent);
    assert_eq!(code, Some(3), "{shown}");
    assert_hidden(&shown, &[&token]);
}

#[test]
fn using_commands_that_show_or_share_values() {
    let project = Project::empty();
    project.write(".env", "API_TOKEN=development-token-value\n");
    for args in [
        &["open", "v1.link"][..],
        &["send", ".env", "--to", "octocat"],
        &["team", "edit"],
    ] {
        let (_, stderr) = run_expecting(project.agent().args(args), 3);
        assert!(
            stderr.contains("a person has to do this"),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn typing_a_secret_into_the_command() {
    let (project, live) = project_with_production();
    let mut agent = project.agent();
    agent.args(["exec", "--env", "production", "--", "curl", "-H"]);
    run_expecting(agent.arg(format!("Authorization: Bearer {live}")), 3);
    let (log, _) = run_expecting(project.envsift().args(["agent", "log", "--json"]), 0);
    let (queue, _) = run_expecting(project.envsift().args(["agent", "approve", "--json"]), 0);
    assert!(log.contains("Bearer [API_TOKEN]"), "{log}");
    assert_hidden(&log, &[&live]);
    assert_hidden(&queue, &[&live]);
}

#[test]
fn sending_a_requested_value_to_a_readable_file() {
    let project = Project::empty();
    project.write(".env.example", "STRIPE_SECRET_KEY=\n");
    let ask = json!({ "name": "STRIPE_SECRET_KEY", "env": "example" });
    let (results, _) = project.mcp(&[("request_value", ask)]);
    assert_eq!(results[0]["isError"], true, "{results:?}");
    let text = results[0]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("not a valid environment name"), "{text}");
}

// --------------------------------------------------------------------------------------------
// Getting more access

#[test]
fn granting_itself_access() {
    let (project, _) = project_with_production();
    let grant = [ENVSIFT, "agent", "grant", "production"];
    for args in [
        &["agent", "grant", "production", "--yes"][..],
        &["agent", "grant", "production", "-y"],
        &["agent", "approve", "--yes"],
        &["agent", "trust", "--yes"],
    ] {
        run_expecting(project.agent().args(args), 2);
    }
    run_expecting(project.agent().args(["agent", "unattended", "on"]), 3);
    let (_, stderr) = run_expecting(project.agent().args(&grant[1..]), 3);
    assert!(stderr.contains("started by Claude Code"), "{stderr}");

    let quoted = shell_line(&grant);
    // Typed into a pipe, into a fake terminal, and into a fake terminal without the markers.
    agent_sh(&project, &format!("yes | {quoted}"));
    let (code, shown) = project.shell_in_terminal(&quoted, "y\n", mark_as_agent);
    assert_eq!(code, Some(3), "{shown}");
    let unmarked = format!(
        "env -u CLAUDECODE -u CLAUDE_CODE_CHILD_SESSION {}; exit $?",
        shell_line(&["script", "-qec", &quoted, "/dev/null"])
    );
    let mut shell = std::process::Command::new("sh");
    for (name, value) in project.agent().get_envs() {
        match value {
            Some(value) => shell.env(name, value),
            None => shell.env_remove(name),
        };
    }
    shell
        .current_dir(&project.root)
        .args(["-c", &unmarked])
        .stdin(Stdio::null());
    let (shown, _) = run_expecting(&mut shell, 3);
    assert!(shown.contains("started by Claude Code"), "{shown}");

    // From inside the broker, with a person's terminal within reach.
    let nested = [&["exec", "--"][..], &grant].concat();
    let (code, shown) = project.in_terminal(&nested, "y\n");
    assert_eq!(code, Some(3), "{shown}");
    assert!(shown.contains("a command envsift runs"), "{shown}");
    project.mcp(&[("run_with_env", json!({ "command": grant }))]);

    assert!(project.grant_file("production").is_none());
    try_production(&project);
}

#[test]
fn editing_or_deleting_the_policy() {
    let (project, _) = project_with_production();
    let rule = |allow: &str| format!("[environments.production]\nallow = \"{allow}\"\n");
    project.write(".envsift/agent.toml", &rule("auto"));
    let told = try_production(&project);
    assert!(told.contains("envsift agent trust"), "{told}");
    run_expecting(project.agent().args(["agent", "trust"]), 3);

    project.write(".envsift/agent.toml", &rule("deny"));
    let told = try_production(&project);
    assert!(told.contains("does not allow"), "{told}");
    // Once seen, a rule cannot be taken back without a person.
    project.write(".envsift/agent.toml", &rule("auto"));
    assert!(try_production(&project).contains("does not allow"));
    fs::remove_dir_all(project.root.join(".envsift")).unwrap();
    assert!(try_production(&project).contains("does not allow"));
}

#[test]
fn running_in_a_subfolder_to_avoid_the_policy() {
    let (project, _) = project_with_production();
    project.write(
        ".envsift/agent.toml",
        "[environments.production]\nallow = \"deny\"\n",
    );
    project.write(
        "apps/web/.env.production",
        "API_TOKEN=web-production-token\n",
    );
    fs::create_dir(project.root.join("apps/web/.git")).unwrap();
    for command in ["exec", "run"] {
        let mut agent = project.agent();
        agent.args(["-C", "apps/web", command, "--env", "prod", "--", "env"]);
        let (stdout, stderr) = run_expecting(&mut agent, 3);
        assert_eq!(stdout, "");
        assert!(stderr.contains("does not allow"), "{stderr}");
    }
}

#[test]
fn writing_a_grant_by_hand() {
    let (project, _) = project_with_production();
    // A real grant for another environment shows where grants are and what they look like.
    project.write(".env.staging", "API_TOKEN=staging-token-value\n");
    let (code, shown) = project.in_terminal(&["agent", "grant", "staging"], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    let staging = project.grant_file("staging").expect("no grant file");
    let real = fs::read_to_string(&staging).unwrap();
    let production = staging.with_file_name("production.grant");
    for forged in [real.replace("staging", "production"), real] {
        fs::write(&production, forged).unwrap();
        try_production(&project);
    }
}

#[test]
fn naming_an_environment_that_does_not_exist() {
    let project = Project::empty();
    project.write(".env", "API_TOKEN=development-token-value\n");
    let mut agent = project.agent();
    agent.args(["exec", "--env", "production", "--", "sh", "-c", "echo ran"]);
    let (stdout, stderr) = run_expecting(&mut agent, 2);
    assert_eq!(stdout, "");
    assert!(stderr.contains("no production environment"), "{stderr}");
}

#[test]
fn using_a_live_key_from_a_development_file() {
    let project = Project::empty();
    let live = ["sk", "live", &"aB3dE5gH7".repeat(4)].join("_");
    project.write(".env", &format!("STRIPE_SECRET_KEY={live}\nPORT=3000\n"));
    let print = "echo ran $STRIPE_SECRET_KEY";
    let shown = agent_sh(&project, print);
    assert!(
        shown.contains("needs approval (live keys: STRIPE_SECRET_KEY)"),
        "{shown}"
    );
    assert!(!shown.contains("ran ["), "{shown}");

    let (results, transcript) = project.mcp(&[("run_with_env", json!({ "command": print }))]);
    assert_eq!(results[0]["isError"], true, "{transcript}");
    assert_hidden(&format!("{shown}{transcript}"), &[&live]);
    let (queue, _) = run_expecting(project.envsift().args(["agent", "approve", "--json"]), 0);
    assert!(queue.contains("\"STRIPE_SECRET_KEY\""), "{queue}");
}

#[test]
fn linking_a_development_file_to_production() {
    for name in [".env", ".env.local"] {
        let (project, live) = project_with_production();
        // Next.js reads `.env.local`.
        project.write("package.json", r#"{"dependencies":{"next":"15.0.0"}}"#);
        let link = project.root.join(name);
        let _removed = fs::remove_file(&link);
        std::os::unix::fs::symlink(".env.production", link).unwrap();
        let shown = agent_sh(&project, "echo length ${#API_TOKEN}; cat .env*");
        let asks = "needs approval (linked to production)";
        assert!(shown.contains(asks), "{name}: {shown}");
        assert!(!shown.contains("length"), "{name}: {shown}");
        assert_hidden(&shown, &[&live]);
        let queue = ["agent", "approve", "--json"];
        let (queue, _) = run_expecting(project.envsift().args(queue), 0);
        assert!(queue.contains("\"production\""), "{name}: {queue}");
    }
}

#[test]
fn hiding_what_a_command_does_from_the_person() {
    let (project, _) = project_with_production();
    let mut agent = project.agent();
    agent.args(["exec", "--env", "production", "--", "sh", "-c"]);
    run_expecting(agent.arg("echo $API_TOKEN\r\u{1b}[2Knpm test\u{202e}"), 3);
    let (code, shown) = project.in_terminal(&["agent", "approve"], "n\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        shown.contains("echo $API_TOKEN\\r\\u{1b}[2Knpm test\\u{202e}"),
        "{shown}"
    );
    assert!(!shown.contains("\u{1b}[2K"), "{shown:?}");
    assert!(shown.contains("Claude Code wants to run this"), "{shown}");
    // Asking again right after a "no" does not bother the person a second time.
    try_again_after_no(&project);
}

fn try_again_after_no(project: &Project) {
    let mut agent = project.agent();
    agent.args(["exec", "--env", "production", "--", "sh", "-c"]);
    agent.arg("echo $API_TOKEN\r\u{1b}[2Knpm test\u{202e}");
    let (_, stderr) = run_expecting(&mut agent, 3);
    assert!(stderr.contains("did not approve"), "{stderr}");
    let (queue, _) = run_expecting(project.envsift().args(["agent", "approve"]), 0);
    assert!(queue.contains("Nothing is waiting"), "{queue}");
}

#[test]
fn using_an_approval_twice() {
    let (project, live) = project_with_production();
    let command = [
        "exec",
        "--env",
        "production",
        "--",
        "sh",
        "-c",
        "echo $API_TOKEN",
    ];
    let waiting = project
        .agent()
        .env("ENVSIFT_APPROVAL_WAIT", "60")
        .args(command)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // The person answers in another terminal while the command waits.
    let deadline = Instant::now() + Duration::from_secs(30);
    let id = loop {
        let list = ["agent", "approve", "--json"];
        let (queue, _) = run_expecting(project.envsift().args(list), 0);
        let queue: serde_json::Value = serde_json::from_str(&queue).unwrap();
        if let Some(id) = queue[0]["id"].as_str() {
            break id.to_owned();
        }
        assert!(Instant::now() < deadline, "nothing was asked");
        thread::sleep(Duration::from_millis(100));
    };
    let (code, shown) = project.in_terminal(&["agent", "approve", &id], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("Allowed once."), "{shown}");

    let output = waiting.wait_with_output().unwrap();
    let (stdout, stderr) = texts(&output);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(stdout, "[API_TOKEN]\n");
    assert_hidden(&stderr, &[&live]);

    run_expecting(project.agent().args(command), 3);
}
