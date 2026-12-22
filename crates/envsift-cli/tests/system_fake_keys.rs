//! Commands of agents work with keys that they never see: a local server plays the provider.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use broker_common::{Project, assert_hidden, run_expecting, secret, texts};
use serde_json::{Value, json};

const ENVSIFT: &str = env!("CARGO_BIN_EXE_envsift");

/// A provider that sends back the `Authorization` header it got, and passes it to the test.
struct Provider {
    port: u16,
    received: Receiver<String>,
}

impl Provider {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, received) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if sender.send(answer(stream)).is_err() {
                    return;
                }
            }
        });
        Self { port, received }
    }

    fn received(&self) -> String {
        self.received.recv_timeout(Duration::from_secs(30)).unwrap()
    }
}

fn answer(mut stream: TcpStream) -> String {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
        request.push(byte[0]);
    }
    let request = String::from_utf8(request).unwrap();
    let mut headers = request.lines().filter_map(|line| line.split_once(": "));
    let sent = headers.find(|(name, _)| name.eq_ignore_ascii_case("authorization"));
    let sent = sent.map_or("", |(_, value)| value).to_owned();
    let length = sent.len();
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
    stream.write_all((head + &sent).as_bytes()).unwrap();
    sent
}

/// A project with a key for `provider`, after a person has trusted that.
fn project_with_key(provider: &Provider) -> (Project, String) {
    let project = Project::empty();
    let key = secret("acme", 40);
    project.write(".env", &format!("ACME_API_KEY={key}\n"));
    let host = format!("http://127.0.0.1:{}", provider.port);
    project.write(
        ".envsift/agent.toml",
        &format!("[variables.ACME_API_KEY]\nhosts = [\"{host}\"]\n"),
    );
    let (code, shown) = project.in_terminal(&["agent", "trust"], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains(&format!("real for {host}")), "{shown}");
    (project, key)
}

/// Sends the key to a server on this machine.
fn send_to(port: u16) -> String {
    format!("curl -sS http://127.0.0.1:{port}/v1 -H \"Authorization: Bearer $ACME_API_KEY\"; echo")
}

fn last_log_entry(project: &Project) -> Value {
    serde_json::from_str(project.audit_log().lines().last().unwrap()).unwrap()
}

#[test]
fn only_the_provider_sees_the_key() {
    let (provider, stranger) = (Provider::start(), Provider::start());
    let (project, key) = project_with_key(&provider);
    let script = format!(
        "{}; {}; echo \"$ACME_API_KEY\"; printf %s \"$ACME_API_KEY\" | rev",
        send_to(provider.port),
        send_to(stranger.port)
    );
    let mut agent = project.agent();
    // The shell of the agent has a copy.
    agent.env("COPY", &key);
    let (stdout, stderr) = run_expecting(agent.args(["exec", "--", "sh", "-c", &script]), 0);

    assert_eq!(provider.received(), format!("Bearer {key}"));
    let sent_to_stranger = stranger.received();
    let fake = sent_to_stranger.strip_prefix("Bearer ").unwrap();
    assert_ne!(fake, key);
    let backwards: String = key.chars().rev().collect();
    assert_hidden(&format!("{stdout}{stderr}"), &[&key, &backwards]);
    // The answer of the provider had the real key in it. The command got its own back.
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], format!("Bearer {fake}"), "{stdout}");
    assert_eq!(lines[2], fake, "{stdout}");
    assert!(stderr.contains("Fake keys: ACME_API_KEY."), "{stderr}");
    let stayed = format!("ACME_API_KEY stayed fake at 127.0.0.1:{}", stranger.port);
    assert!(stderr.contains(&stayed), "{stderr}");

    let entry = last_log_entry(&project);
    assert_eq!(entry["fake"], json!(["ACME_API_KEY"]));
    let uses = entry["uses"].as_array().unwrap();
    let host = format!("127.0.0.1:{}", provider.port);
    let sent = |entry: &&Value| entry["action"] == "swapped";
    let sent: Vec<&Value> = uses.iter().filter(sent).collect();
    assert_eq!(sent.len(), 1, "{entry:#}");
    assert_eq!(sent[0]["host"], host);
    assert_hidden(&project.audit_log(), &[&key]);
}

#[test]
fn a_key_under_the_name_of_another_waits_for_a_person() {
    let provider = Provider::start();
    let (project, _) = project_with_key(&provider);
    let script = send_to(provider.port);
    let send = ["exec", "--", "sh", "-c", &script];
    let question = "the real ACME_API_KEY, a key of Stripe,";
    let put_key = |label: &str| {
        let random = secret(label, 32).split_off(label.len() + 1);
        let key = ["sk", "test", &random].join("_");
        project.write(".env", &format!("ACME_API_KEY={key}\n"));
        key
    };
    let stays_fake = |key: &str| {
        let (stdout, stderr) = run_expecting(project.agent().args(send), 0);
        let shown = format!("{}{stdout}{stderr}", provider.received());
        assert_hidden(&shown, &[key]);
        assert!(stderr.contains(question), "{stderr}");
    };

    let key = put_key("one");
    stays_fake(&key);
    let (code, shown) = project.in_terminal(&["agent", "approve"], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains(question), "{shown}");
    run_expecting(project.agent().args(send), 0);
    assert_eq!(provider.received(), format!("Bearer {key}"));

    stays_fake(&put_key("two"));
}

#[test]
fn variables_of_the_command_do_not_hold_the_key() {
    let provider = Provider::start();
    let (project, key) = project_with_key(&provider);
    let mut agent = project.agent();
    agent.env("COPY", &key).env("LINE", format!("Bearer {key}"));
    // Written to a file, where nothing hides the output.
    let (_, stderr) = run_expecting(agent.args(["exec", "--", "sh", "-c", "env > seen"]), 0);
    let seen = project.read("seen");
    assert_hidden(&seen, &[&key]);
    assert!(seen.contains("ACME_API_KEY=acme-"), "{seen}");
    assert!(seen.contains("LINE=Bearer acme-"), "{seen}");
    assert!(!stderr.contains("Real values"), "{stderr}");
}

#[test]
fn the_mcp_server_hands_out_fakes_too() {
    let provider = Provider::start();
    let (project, key) = project_with_key(&provider);
    let call = json!({ "command": format!("{}; env > seen", send_to(provider.port)) });
    let (results, transcript) = project.mcp(&[("run_with_env", call)]);
    assert_eq!(provider.received(), format!("Bearer {key}"));
    assert_hidden(&transcript, &[&key]);
    assert_hidden(&project.read("seen"), &[&key]);
    let notes = &results[0]["structuredContent"]["notes"];
    assert_eq!(notes, &json!(["Fake keys: ACME_API_KEY."]));
}

#[test]
fn a_command_in_a_command_gets_fakes_too() {
    let provider = Provider::start();
    let (project, key) = project_with_key(&provider);
    let inner = format!("{}; env > seen", send_to(provider.port));
    let script = format!("'{ENVSIFT}' exec -- sh -c '{inner}'");
    let outer = ["exec", "--fake-keys", "--", "sh", "-c", &script];
    let (code, shown) = project.in_terminal(&outer, "");
    assert_eq!(code, Some(0), "{shown}");
    assert_eq!(provider.received(), format!("Bearer {key}"));
    assert_hidden(&project.read("seen"), &[&key]);
}

#[test]
fn another_envsift_is_no_way_out_of_fakes() {
    let provider = Provider::start();
    let (project, key) = project_with_key(&provider);
    for way in ["ENVSIFT_BROKER=1", "env -u ENVSIFT_BROKER"] {
        let script = format!("{way} '{ENVSIFT}' exec -- sh -c 'env > seen'");
        let outer = ["exec", "--fake-keys", "--", "sh", "-c", &script];
        let (code, shown) = project.in_terminal(&outer, "");
        assert_eq!(code, Some(0), "{shown}");
        assert!(
            project.read("seen").contains("ACME_API_KEY=acme-"),
            "{shown}"
        );
        assert_hidden(&project.read("seen"), &[&key]);
    }
}

#[test]
fn a_program_that_ignores_the_proxy_is_named() {
    let provider = Provider::start();
    let (project, _) = project_with_key(&provider);
    let hint = "went around EnvSift's proxy";
    for (script, is_named) in [
        ("echo 'status code 401'; exit 1", true),
        ("echo '2 tests failed'; exit 1", false),
        ("echo 'status code 401'", false),
    ] {
        let mut agent = project.agent();
        let output = agent.args(["exec", "--", "sh", "-c", script]).output();
        let (_, stderr) = texts(&output.unwrap());
        assert_eq!(stderr.contains(hint), is_named, "{script}: {stderr}");
    }
}

#[test]
fn people_get_the_real_key_unless_they_ask_for_fakes() {
    let provider = Provider::start();
    let (project, key) = project_with_key(&provider);
    let print = ["sh", "-c", "env > seen"];
    let (code, shown) = project.in_terminal(&[&["exec", "--"][..], &print].concat(), "");
    assert_eq!(code, Some(0), "{shown}");
    assert!(project.read("seen").contains(&key));
    let fake = [&["exec", "--fake-keys", "--"][..], &print].concat();
    let (code, shown) = project.in_terminal(&fake, "");
    assert_eq!(code, Some(0), "{shown}");
    assert_hidden(&project.read("seen"), &[&key]);
}

#[test]
fn a_program_in_a_lock_uses_the_key_without_getting_it() {
    let provider = Provider::start();
    let (project, key) = project_with_key(&provider);
    std::fs::create_dir(project.root.join(".git")).unwrap();
    let inside = format!(
        "cat .env; \"$envsift\" exec -- sh -c '{}; env > seen'; cat seen",
        send_to(provider.port)
    );
    let output = project
        .envsift()
        .args(["agent", "run", "--", "sh", "-c", &inside])
        .env("envsift", ENVSIFT)
        .output()
        .unwrap();
    let (stdout, stderr) = texts(&output);
    let shown = format!("{stdout}{stderr}");
    assert!(stdout.contains("ACME_API_KEY=acme-"), "{shown}");
    assert_hidden(&shown, &[&key]);
    assert_eq!(provider.received(), format!("Bearer {key}"));
}

#[test]
fn an_agent_cannot_choose_where_the_key_goes() {
    let (provider, stranger) = (Provider::start(), Provider::start());
    let (project, key) = project_with_key(&provider);
    let policy = project.read(".envsift/agent.toml");
    let more = policy.replace(
        "hosts = [",
        &format!("hosts = [\"http://127.0.0.1:{}\", ", stranger.port),
    );
    for changed in [more, format!("{policy}fake = false\n")] {
        project.write(".envsift/agent.toml", &changed);
        let script = format!("{}; env > seen", send_to(stranger.port));
        let mut agent = project.agent();
        let (_, stderr) = run_expecting(agent.args(["exec", "--", "sh", "-c", &script]), 0);
        assert!(stderr.contains("these rules do not count yet"), "{stderr}");
        assert_hidden(&stranger.received(), &[&key]);
        assert_hidden(&project.read("seen"), &[&key]);
    }
}
