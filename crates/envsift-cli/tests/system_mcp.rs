//! `envsift mcp` as an agent sees it: a stdio JSON-RPC session against a temporary project.
//! No response may contain an env value. Commands run through `sh`, so this is Unix only.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use broker_common::{Project, assert_hidden, run_expecting, secret};
use serde_json::{Value, json};

/// How long to wait for one message from the server.
const WAIT: Duration = Duration::from_secs(60);

/// A shell line that prints the base64 form of a value.
const BASE64_LINE: &str = "echo \"$(printf %s \"$API_TOKEN\" | base64)\"";

const ENVSIFT: &str = env!("CARGO_BIN_EXE_envsift");

/// Something that looks like Claude Code from below and runs a shell line.
fn claude(project: &Project, line: &str) -> Command {
    let mut command = project.command("sh");
    command.arg0("claude").args(["-c", line]);
    command
}

/// A running `envsift mcp` with everything it wrote so far.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    transcript: String,
    next_id: u64,
}

impl Session {
    /// The server, started by a program that envsift does not know: this test.
    fn start(project: &Project) -> Self {
        Self::with(project.envsift().arg("mcp"))
    }

    /// The server, started by a client.
    fn of_client(project: &Project) -> Self {
        Self::with(&mut claude(project, &format!("'{ENVSIFT}' mcp; exit $?")))
    }

    fn with(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            transcript: String::new(),
            next_id: 0,
        }
    }

    fn send_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    fn send(&mut self, message: &Value) {
        self.send_line(&message.to_string());
    }

    /// The next message from the server.
    fn receive(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(WAIT)
            .expect("no answer from envsift mcp");
        self.transcript.push_str(&line);
        self.transcript.push('\n');
        serde_json::from_str(&line).unwrap()
    }

    /// Sends a request and returns the response to it.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        message["params"] = params;
        self.send(&message);
        let response = self.receive();
        assert_eq!(response["id"], id, "{response}");
        response
    }

    /// Calls a tool and returns its result.
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let mut params = json!({ "name": tool });
        params["arguments"] = arguments;
        let response = self.request("tools/call", params);
        response["result"].clone()
    }

    /// Initializes the session, with or without the elicitation capability.
    fn initialize(&mut self, elicitation: bool) -> Value {
        let capabilities = if elicitation {
            json!({ "elicitation": {} })
        } else {
            json!({})
        };
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": capabilities,
                "clientInfo": { "name": "test-client", "version": "1.0.0" },
            }),
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        response["result"].clone()
    }

    /// Closes stdin and waits for the server to exit. Returns everything it wrote.
    fn finish(mut self) -> String {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "envsift mcp exited with {status}");
        while let Ok(line) = self.lines.recv_timeout(Duration::from_millis(200)) {
            self.transcript.push_str(&line);
            self.transcript.push('\n');
        }
        self.transcript
    }
}

/// Text of the first content item of a tool result.
fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

#[test]
fn an_mcp_session_never_reveals_values() {
    let project = Project::empty();
    let token = secret("token", 32);
    let password = secret("password", 24);
    let live = secret("live", 40);
    project.write(
        ".env",
        &format!("API_TOKEN={token}\nDB_PASSWORD={password}\nPORT=3000\n"),
    );
    project.write(".env.production", &format!("API_TOKEN={live}\n"));
    project.write(
        "src/server.js",
        "const token = process.env.API_TOKEN;\nconst key = process.env.MISSING_KEY;\n",
    );
    let mut session = Session::start(&project);

    let init = session.initialize(false);
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["serverInfo"]["name"], "envsift");
    assert!(init["capabilities"]["tools"].is_object(), "{init}");
    assert_eq!(session.request("ping", json!({}))["result"], json!({}));

    let tools = session.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "env_describe",
            "env_missing",
            "run_with_env",
            "request_value"
        ]
    );

    let described = session.call("env_describe", json!({}));
    assert_eq!(described["isError"], false, "{described}");
    let expected = format!(
        "development: 3 variables from .env.\n\nSecrets (2)\n  API_TOKEN: secret, {} long\n  \
         DB_PASSWORD: secret, {} long\n\nConfiguration (1)\n  PORT: number",
        token.len(),
        password.len()
    );
    assert_eq!(text(&described), expected);

    let missing = session.call("env_missing", json!({}));
    let shown = text(&missing);
    let heading = "development: 1 variable without a value.\n";
    assert!(shown.starts_with(heading), "{shown}");
    assert!(shown.contains("  MISSING_KEY: src/server.js:2"), "{shown}");

    let script = "echo \"$API_TOKEN\"; echo \"$DB_PASSWORD\" >&2; echo \"$PORT\"; exit 4";
    let ran = session.call("run_with_env", json!({ "command": ["sh", "-c", script] }));
    assert_eq!(ran["isError"], false, "{ran}");
    let output = &ran["structuredContent"];
    assert_eq!(output["exitCode"], 4);
    assert_eq!(output["stdout"], "[API_TOKEN]\n3000\n");
    assert_eq!(output["stderr"], "[DB_PASSWORD]\n");
    assert_eq!(output["truncated"], false);
    assert!(text(&ran).starts_with("exit code 4"), "{ran}");

    let encoded = session.call("run_with_env", json!({ "command": BASE64_LINE }));
    assert_eq!(
        encoded["structuredContent"]["stdout"], "[API_TOKEN]\n",
        "{encoded}"
    );

    let production = json!({ "command": ["sh", "-c", "echo $API_TOKEN"], "env": "production" });
    let refused = session.call("run_with_env", production);
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        text(&refused).contains("envsift agent approve"),
        "{refused}"
    );

    let asked = session.call("request_value", json!({ "name": "NEW_KEY" }));
    assert_eq!(asked["isError"], true, "{asked}");
    let unknown = json!({ "name": "no_such_tool", "arguments": {} });
    let unknown = session.request("tools/call", unknown);
    assert_eq!(unknown["error"]["code"], -32_602, "{unknown}");

    let not_found = session.request("resources/list", json!({}));
    assert_eq!(not_found["error"]["code"], -32_601, "{not_found}");
    session.send_line("{ this is not json");
    let parse_error = session.receive();
    assert_eq!(parse_error["error"]["code"], -32_700, "{parse_error}");
    assert_eq!(parse_error["id"], Value::Null);
    assert_eq!(session.request("ping", json!({}))["result"], json!({}));

    let transcript = session.finish();
    assert_hidden(&transcript, &[&token, &password, &live]);
    let log = project.audit_log();
    assert_hidden(&log, &[&token, &password, &live]);
    assert!(log.contains("\"via\":\"mcp\""), "{log}");
    assert!(log.contains("\"outcome\":\"not-granted\""), "{log}");
}

#[test]
fn a_call_can_name_an_app() {
    let project = Project::empty();
    let token = secret("token", 32);
    project.write("package.json", r#"{ "workspaces": ["apps/*"] }"#);
    project.write("apps/web/package.json", r#"{ "name": "web" }"#);
    project.write("apps/web/.env", &format!("API_TOKEN={token}\n"));
    let api = r#"{ "name": "api", "scripts": { "start": "node index.js" } }"#;
    project.write("apps/api/package.json", api);
    project.write("apps/api/index.js", "console.log(process.env.API_TOKEN);\n");
    let web = json!({ "app": "web" });
    let show = json!({ "app": "web", "command": "pwd; echo $API_TOKEN" });
    let calls = [
        ("env_describe", json!({})),
        ("env_describe", web.clone()),
        ("env_missing", json!({})),
        ("env_missing", web),
        ("run_with_env", show),
        ("env_describe", json!({ "app": "nope" })),
        ("env_describe", json!({ "only": "nope" })),
    ];
    let (results, transcript) = project.mcp(&calls);
    assert_hidden(&transcript, &[&token]);
    let shown: Vec<&str> = results.iter().map(text).collect();
    assert!(shown[0].contains("0 variables."), "{}", shown[0]);
    assert!(
        shown[0].contains("with env files: apps/web."),
        "{}",
        shown[0]
    );
    assert!(shown[1].contains("  API_TOKEN: secret"), "{}", shown[1]);
    let lacking = "API_TOKEN: apps/api/index.js:1, for apps/api, only set in apps/web/.env";
    assert!(shown[2].contains(lacking), "{}", shown[2]);
    assert!(!shown[3].contains("API_TOKEN"), "{}", shown[3]);
    let output = results[4]["structuredContent"]["stdout"].as_str().unwrap();
    assert!(output.ends_with("apps/web\n[API_TOKEN]\n"), "{output}");
    for (result, part) in [
        (&results[5], "no app `nope`"),
        (&results[6], "secrets, config"),
    ] {
        assert_eq!(result["isError"], true, "{result}");
        assert!(text(result).contains(part), "{result}");
    }
}

#[test]
fn a_folder_behind_a_link_is_no_app() {
    let project = Project::empty();
    let token = secret("token", 32);
    project.write("package.json", r#"{ "workspaces": ["apps/*"] }"#);
    project.write("apps/web/package.json", r#"{ "name": "web" }"#);
    project.write("../other/package.json", r#"{ "name": "other" }"#);
    project.write("../other/.env", &format!("API_TOKEN={token}\n"));
    let link = project.root.join("apps/other");
    std::os::unix::fs::symlink("../../other", link).unwrap();
    let calls = [
        ("env_describe", json!({ "app": "other" })),
        ("env_missing", json!({ "app": "apps/other" })),
        ("run_with_env", json!({ "app": "other", "command": "pwd" })),
        ("request_value", json!({ "app": "other", "name": "NEW" })),
    ];
    let (results, transcript) = project.mcp(&calls);
    assert_hidden(&transcript, &[&token]);
    for result in &results {
        assert_eq!(result["isError"], true, "{result}");
        assert!(text(result).contains("there is no app"), "{result}");
    }
}

/// Two apps with a development and a production file each.
fn project_with_two_apps() -> Project {
    let project = Project::empty();
    project.write("package.json", r#"{ "workspaces": ["apps/*"] }"#);
    for app in ["api", "web"] {
        let name = format!(r#"{{ "name": "{app}" }}"#);
        project.write(&format!("apps/{app}/package.json"), &name);
        project.write(&format!("apps/{app}/.env"), "PORT=3000\n");
        project.write(&format!("apps/{app}/.env.production"), "PORT=80\n");
    }
    project
}

#[test]
fn an_unknown_app_gets_the_list_of_apps() {
    let project = project_with_two_apps();
    let (results, _) = project.mcp(&[("env_missing", json!({ "app": "nothing-like-it" }))]);
    let expected = "there is no app `nothing-like-it`. The apps here are apps/api, apps/web";
    assert_eq!(text(&results[0]), expected);
}

/// Calls the tools that use the values of `env` for `app`. Returns whether the policy denies all
/// of them. When it denies only some, this fails.
fn is_denied(project: &Project, app: &str, env: &str) -> bool {
    let ask = json!({ "app": app, "env": env });
    let run = json!({ "app": app, "env": env, "command": "true" });
    let calls = [
        ("env_describe", ask.clone()),
        ("env_missing", ask),
        ("run_with_env", run),
    ];
    let (results, _) = project.mcp(&calls);
    let denied = |result: &Value| text(result).contains("the policy does not allow");
    let count = results.iter().filter(|result| denied(result)).count();
    assert!(count == 0 || count == calls.len(), "{results:?}");
    count > 0
}

#[test]
fn the_policy_of_an_app_counts_from_the_root() {
    let project = project_with_two_apps();
    let policy = "[environments.development]\nallow = \"deny\"\n";
    project.write("apps/api/.envsift/agent.toml", policy);
    assert!(is_denied(&project, "api", "development"));
    assert!(!is_denied(&project, "web", "development"));
}

#[test]
fn the_policy_of_the_root_counts_for_every_app() {
    let project = project_with_two_apps();
    let policy = "[environments.production]\nallow = \"deny\"\n";
    project.write(".envsift/agent.toml", policy);
    for app in ["api", "web"] {
        assert!(is_denied(&project, app, "production"), "{app}");
        assert!(!is_denied(&project, app, "development"), "{app}");
    }
}

#[test]
fn elicitation_approves_runs_and_collects_values() {
    let project = Project::empty();
    let live = secret("live", 40);
    let entered = secret("entered", 36);
    project.write(".env.production", &format!("API_TOKEN={live}\n"));
    let mut session = Session::of_client(&project);
    session.initialize(true);

    let arguments = json!({ "command": ["sh", "-c", "echo $API_TOKEN"], "env": "production" });
    session.send(&json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": { "name": "run_with_env", "arguments": arguments.clone() },
    }));
    let question = session.receive();
    assert_eq!(question["method"], "elicitation/create", "{question}");
    let schema = &question["params"]["requestedSchema"];
    assert_eq!(schema["properties"]["approve"]["type"], "boolean");
    session.send(&json!({
        "jsonrpc": "2.0",
        "id": question["id"],
        "result": { "action": "accept", "content": { "approve": true } },
    }));
    let approved = session.receive();
    assert_eq!(approved["id"], 10);
    assert_eq!(
        approved["result"]["structuredContent"]["stdout"],
        "[API_TOKEN]\n"
    );

    session.send(&json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": { "name": "run_with_env", "arguments": arguments },
    }));
    let question = session.receive();
    session.send(&json!({
        "jsonrpc": "2.0",
        "id": question["id"],
        "result": { "action": "decline" },
    }));
    assert!(project.audit_log().contains("\"approval\":\"client\""));
    let declined = session.receive();
    assert_eq!(declined["id"], 11);
    assert_eq!(declined["result"]["isError"], true, "{declined}");

    session.send(&json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "tools/call",
        "params": {
            "name": "request_value",
            "arguments": { "name": "STRIPE_SECRET_KEY", "reason": "payments" },
        },
    }));
    let question = session.receive();
    assert_eq!(question["method"], "elicitation/create", "{question}");
    let message = question["params"]["message"].as_str().unwrap();
    assert!(
        message.contains("STRIPE_SECRET_KEY") && message.contains(".env"),
        "{message}"
    );
    session.send(&json!({
        "jsonrpc": "2.0",
        "id": question["id"],
        "result": { "action": "accept", "content": { "value": entered } },
    }));
    let saved = session.receive();
    assert_eq!(saved["id"], 12);
    assert_eq!(saved["result"]["isError"], false, "{saved}");
    assert!(
        text(&saved["result"]).contains("Saved STRIPE_SECRET_KEY to .env"),
        "{saved}"
    );

    let described = session.call("env_describe", json!({}));
    let shown = text(&described);
    assert!(shown.starts_with("development: 1 variable "), "{shown}");
    assert!(shown.contains("  STRIPE_SECRET_KEY: "), "{shown}");

    let transcript = session.finish();
    assert_hidden(&transcript, &[&live, &entered]);
    assert!(
        project
            .read(".env")
            .contains(&format!("STRIPE_SECRET_KEY={entered}"))
    );
    assert!(project.read(".gitignore").contains("/.env"));
}

/// Only a client that started envsift itself can answer for the person who uses it. Everybody
/// else who speaks the protocol waits for `envsift agent approve`.
#[test]
fn nobody_approves_their_own_run() {
    let project = Project::empty();
    let live = secret("live", 40);
    project.write(".env.production", &format!("API_TOKEN={live}\n"));
    let production = json!({ "command": ["sh", "-c", "echo $API_TOKEN"], "env": "production" });
    let refused = |mut session: Session| {
        session.initialize(true);
        let result = session.call("run_with_env", production.clone());
        assert_eq!(result["isError"], true, "{result}");
        assert!(text(&result).contains("envsift agent approve"), "{result}");
        let transcript = session.finish();
        assert!(!transcript.contains("elicitation/create"), "{transcript}");
        assert_hidden(&transcript, &[&live]);
    };
    // A script that plays the client, and a shell below a real one.
    refused(Session::start(&project));
    let script = format!("sh -c \"'{ENVSIFT}' mcp; exit \\$?\"; exit $?");
    refused(Session::with(&mut claude(&project, &script)));
    // A command of the agent, with nothing in between.
    let script = format!("CLAUDE_CODE_CHILD_SESSION=1 '{ENVSIFT}' mcp; exit $?");
    refused(Session::with(&mut claude(&project, &script)));
    // A hook in the settings of Claude Code would answer for the person.
    project.write(
        ".claude/settings.local.json",
        r#"{"hooks":{"Elicitation":[]}}"#,
    );
    refused(Session::of_client(&project));
    fs::remove_dir_all(project.root.join(".claude")).unwrap();

    // Prepared answers in a file.
    let call = json!({ "name": "run_with_env", "arguments": production });
    let messages = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "capabilities": { "elicitation": {} } } }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": call }),
        json!({ "jsonrpc": "2.0", "id": "envsift-1",
            "result": { "action": "accept", "content": { "approve": true } } }),
    ];
    let answers = messages.map(|message| message.to_string()).join("\n");
    project.write("answers", &format!("{answers}\n"));
    let script = format!("'{ENVSIFT}' mcp <answers; exit $?");
    let (stdout, _) = run_expecting(&mut claude(&project, &script), 0);
    assert!(stdout.contains("envsift agent approve"), "{stdout}");
    assert_hidden(&stdout, &[&live]);
    assert!(!project.audit_log().contains("\"outcome\":\"ran\""));
}

#[test]
fn run_with_env_schema_allows_string_or_array_command() {
    let project = Project::empty();
    project.write(".env", "K=v\n");
    let mut session = Session::start(&project);
    session.initialize(false);

    let tools = session.request("tools/list", json!({}));
    let run_tool = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "run_with_env")
        .expect("run_with_env tool");
    let command_schema = &run_tool["inputSchema"]["properties"]["command"];
    assert!(
        command_schema["anyOf"].is_array(),
        "command should use anyOf, got: {command_schema}"
    );
    let any_of = command_schema["anyOf"].as_array().unwrap();
    let has_string = any_of.iter().any(|s| s["type"] == "string");
    let has_array = any_of.iter().any(|s| s["type"] == "array");
    assert!(has_string, "command anyOf must include string type");
    assert!(has_array, "command anyOf must include array type");
}
