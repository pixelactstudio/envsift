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

/// A project with a key for `provider`. Nobody has trusted that yet.
fn untrusted_project(provider: &Provider) -> (Project, String) {
    let project = Project::empty();
    let key = secret("acme", 40);
    project.write(".env", &format!("ACME_API_KEY={key}\n"));
    let host = format!("http://127.0.0.1:{}", provider.port);
    project.write(
        ".envsift/agent.toml",
        &format!("[variables.ACME_API_KEY]\nhosts = [\"{host}\"]\n"),
    );
    (project, key)
}

/// The same, after a person has trusted it.
fn project_with_key(provider: &Provider) -> (Project, String) {
    let (project, key) = untrusted_project(provider);
    let host = format!("http://127.0.0.1:{}", provider.port);
    let (code, shown) = project.in_terminal(&["agent", "trust"], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains(&format!("real for {host}")), "{shown}");
    (project, key)
}

/// A key of Stripe that only exists here.
fn stripe_key(label: &str) -> String {
    let random = secret(label, 32).split_off(label.len() + 1);
    ["sk", "test", &random].join("_")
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
fn a_key_is_fake_everywhere_until_a_person_trusts_its_host() {
    let provider = Provider::start();
    let (project, key) = untrusted_project(&provider);
    let script = send_to(provider.port) + "; env > seen";
    let send = ["exec", "--", "sh", "-c", &script];
    let (stdout, stderr) = run_expecting(project.agent().args(send), 0);
    let received = provider.received();
    assert!(received.starts_with("Bearer acme-"), "{received}");
    let shown = format!("{received}{stdout}{stderr}{}", project.read("seen"));
    assert_hidden(&shown, &[&key]);
    for part in [
        "ACME_API_KEY: fake → real for http://127.0.0.1:",
        "Until then commands get a fake for ACME_API_KEY,",
        "Fake keys: ACME_API_KEY.",
    ] {
        assert!(stderr.contains(part), "{part}: {stderr}");
    }

    let (code, shown) = project.in_terminal(&["agent", "trust"], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    run_expecting(project.agent().args(send), 0);
    assert_eq!(provider.received(), format!("Bearer {key}"));
}

#[test]
fn a_local_service_without_https_gets_a_next_step() {
    let provider = Provider::start();
    let (project, key) = untrusted_project(&provider);
    let rule = project.read(".envsift/agent.toml").replace("http://", "");
    project.write(".envsift/agent.toml", &rule);
    let (code, shown) = project.in_terminal(&["agent", "trust"], "y\n");
    assert_eq!(code, Some(0), "{shown}");
    let script = send_to(provider.port);
    let send = ["exec", "--", "sh", "-c", &script];
    let (_, stderr) = run_expecting(project.agent().args(send), 0);
    assert_ne!(provider.received(), format!("Bearer {key}"));
    let next = format!("can write `http://127.0.0.1:{}` in `hosts`", provider.port);
    assert!(stderr.contains(&next), "{stderr}");
}

#[test]
fn a_key_under_the_name_of_another_waits_for_a_person() {
    let provider = Provider::start();
    let (project, _) = project_with_key(&provider);
    let script = send_to(provider.port);
    let send = ["exec", "--", "sh", "-c", &script];
    let question = "the real ACME_API_KEY, a key of Stripe,";
    let put_key = |label: &str| {
        let key = stripe_key(label);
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
fn an_answer_for_some_minutes_is_about_the_hosts_too() {
    let provider = Provider::start();
    let (project, _) = project_with_key(&provider);
    let key = stripe_key("three");
    project.write(".env.production", &format!("ACME_API_KEY={key}\n"));
    let script = send_to(provider.port);
    let run = ["exec", "--fake-keys", "--env", "production", "--"];
    let send = [&run[..], &["sh", "-c", &script]].concat();
    let (code, shown) = project.in_terminal(&send, "t\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("a key of Stripe"), "{shown}");
    assert_eq!(provider.received(), format!("Bearer {key}"));
}

/// One case in a line: the rules of a person, their `first.env`, the `more.env` of an agent, the
/// variable that the command sends, the key that arrives, and whether a person is asked.
const RULES: &str = "\
ACME_API_KEY hosts | ACME_API_KEY=(acme) | | ACME_API_KEY | acme |
ACME_API_KEY real | ACME_API_KEY=(acme) | | ACME_API_KEY | acme |
STRIPE_* hosts | STRIPE_SECRET_KEY=(stripe) | | STRIPE_SECRET_KEY | stripe |
* real | STRIPE_SECRET_KEY=(stripe) | | STRIPE_SECRET_KEY | stripe |
ACME_API_KEY hosts | ACME_API_KEY=(stripe) | | ACME_API_KEY | | asks
ACME_API_KEY real | ACME_API_KEY=(stripe) | | ACME_API_KEY | | asks
ACME_* hosts | ACME_API_KEY=(stripe) | | ACME_API_KEY | | asks
ACME_* hosts | ACME_STRIPE_KEY=(stripe) | | ACME_STRIPE_KEY | | asks
ACME_* real | ACME_STRIPE_KEY=(stripe) | | ACME_STRIPE_KEY | | asks
ACME_* hosts | ACME_API_KEY=(stripe) | ACME_STRIPE=${ACME_API_KEY} | ACME_STRIPE | | asks
ACME_* real | ACME_API_KEY=(stripe) | ACME_STRIPE=${ACME_API_KEY} | ACME_STRIPE | | asks
ACME_* hosts | ACME_API_KEY=(stripe) \
    | ACME_STRIPE=${ACME_API_KEY}; ACME_API_KEY=${ACME_STRIPE} | ACME_API_KEY | | asks
ACME_* hosts; CLERK_SECRET_KEY hosts | ACME_API_KEY=(stripe) \
    | CLERK_SECRET_KEY=${ACME_API_KEY}; ACME_B=${CLERK_SECRET_KEY} | ACME_B | | asks
ACME_* hosts | STRIPE_SECRET_KEY=(stripe) | ACME_STRIPE=${STRIPE_SECRET_KEY} | ACME_STRIPE | |
ACME_* hosts | STRIPE_SECRET_KEY=(stripe) \
    | ACME_STRIPE=${STRIPE_SECRET_KEY}; ACME_B=${ACME_STRIPE}; STRIPE_SECRET_KEY=x; ACME_STRIPE=x \
    | ACME_B | |
ACME_API_KEY hosts | STRIPE_SECRET_KEY=(stripe); ACME_API_KEY=(acme) \
    | ACME_API_KEY=${STRIPE_SECRET_KEY} | ACME_API_KEY | |
ACME_API_KEY real | STRIPE_SECRET_KEY=(stripe); ACME_API_KEY=(acme) \
    | ACME_API_KEY=${STRIPE_SECRET_KEY} | ACME_API_KEY | |
ACME_API_KEY hosts | ACME_API_KEY=(stripe) \
    | STRIPE_SECRET_KEY=${ACME_API_KEY}; ACME_API_KEY=${STRIPE_SECRET_KEY} | ACME_API_KEY | |
ACME_API_KEY real | ACME_API_KEY=(stripe) \
    | STRIPE_SECRET_KEY=${ACME_API_KEY}; ACME_API_KEY=${STRIPE_SECRET_KEY} | ACME_API_KEY | |
STRIPE_SECRET_KEY commands | STRIPE_SECRET_KEY=(stripe) \
    | A=zz${STRIPE_SECRET_KEY}zz; STRIPE_SECRET_KEY=x | A | |
DB_PASSWORD commands | DB_PASSWORD=(acme) \
    | A=zz${DB_PASSWORD}zz; DB_PASSWORD=x; DB_PASSWORD=${A} | A | |";

#[test]
fn a_rule_only_gives_away_the_keys_that_a_person_meant() {
    let provider = Provider::start();
    let host = format!("http://127.0.0.1:{}", provider.port);
    let (stripe, acme) = (stripe_key("rules"), secret("acme", 40));
    for case in RULES.lines() {
        let cells: Vec<&str> = case.split('|').map(str::trim).collect();
        let [rules, first, more, sent, arrives, asks] = cells[..] else {
            panic!("{case}");
        };
        let rules: Vec<String> = rules
            .split("; ")
            .map(|rule| {
                let (name, gives) = rule.split_once(' ').unwrap();
                let gives = match gives {
                    "hosts" => format!("hosts = [\"{host}\"]"),
                    "real" => "fake = false".to_owned(),
                    _ => "commands = [\"npm test\"]".to_owned(),
                };
                format!("[variables.\"{name}\"]\n{gives}\n")
            })
            .collect();
        let lines = |text: &str| {
            let text = text.replace("(stripe)", &stripe).replace("(acme)", &acme);
            text.replace("; ", "\n") + "\n"
        };
        let project = Project::empty();
        project.write("package.json", r#"{"name":"rules","private":true}"#);
        project.write(
            "compose.yaml",
            "services:\n  web:\n    image: x\n    env_file: [first.env, more.env]\n",
        );
        project.write(".envsift/agent.toml", &rules.concat());
        project.write("first.env", &lines(first));
        project.write("more.env", &lines(more));
        let (code, shown) = project.in_terminal(&["agent", "trust"], "y\n");
        assert_eq!(code, Some(0), "{case}: {shown}");

        let script = send_to(provider.port).replace("ACME_API_KEY", sent) + "; env > seen";
        let mut agent = project.agent();
        let (stdout, stderr) = run_expecting(agent.args(["exec", "--", "sh", "-c", &script]), 0);
        let received = provider.received();
        let is_asked = stderr.contains("not name Stripe)");
        assert_eq!(is_asked, asks == "asks", "{case}: {stderr}");
        match arrives {
            "acme" => assert_eq!(received, format!("Bearer {acme}"), "{case}"),
            "stripe" => assert_eq!(received, format!("Bearer {stripe}"), "{case}"),
            _ => {
                let seen = format!("{received}{stdout}{stderr}{}", project.read("seen"));
                assert_hidden(&seen, &[&stripe, &acme]);
            }
        }
    }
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
