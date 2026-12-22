//! Private keys that nobody put in quotes: every command that lists names knows that the lines
//! of a key are none, and nothing shows them.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;
mod opsb_common;

use std::process::Command;

use broker_common::{assert_hidden, run_expecting, secret, texts};
use mockito::{Matcher, Server};
use opsb_common::{Project, fake_token};
use serde_json::{Value, json};

/// A made-up private key.
struct Key {
    begin: String,
    end: String,
    /// The lines between the markers. The last one reads like `name==`.
    lines: [String; 3],
}

impl Key {
    fn new(label: &str) -> Self {
        let text = secret(label, 134);
        let text = &text[label.len() + 1..];
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        Self {
            begin,
            end,
            lines: [
                text[..64].to_owned(),
                text[64..128].to_owned(),
                format!("{}==", &text[128..]),
            ],
        }
    }

    fn text(&self) -> String {
        format!("{}\n{}\n{}", self.begin, self.lines.join("\n"), self.end)
    }

    /// What must not show up, also not as a name.
    fn secrets(&self) -> Vec<&str> {
        let lines = self.lines.iter();
        lines.map(|line| line.trim_end_matches('=')).collect()
    }
}

/// Stdout of a command that must not show the keys anywhere. Checks may fail, so any code is fine.
fn hidden(command: &mut Command, keys: &[&Key]) -> String {
    let (stdout, stderr) = texts(&command.output().unwrap());
    for key in keys {
        assert_hidden(&format!("{stdout}{stderr}"), &key.secrets());
    }
    assert!(!stdout.is_empty() || !stderr.is_empty());
    stdout
}

#[test]
fn no_command_lists_the_lines_of_a_key() {
    let project = Project::empty();
    let [key, old, sample] = ["key", "old", "sample"].map(Key::new);
    let keys = [&key, &old, &sample];
    project.write(".gitignore", ".env\n");
    project.write(
        ".env.example",
        &format!("PORT=3000\n# {}\nAPP_NAME=\n", sample.text()),
    );
    project.init_git();
    project.git(&["checkout", "--quiet", "-b", "feature"]);
    let env = format!(
        "A=1\nTLS_KEY={}\n# OLD_KEY={}\nB=2\n",
        key.text(),
        old.text()
    );
    project.write(".env", &env);
    project.write(
        "src/app.js",
        "listen(process.env.PORT, process.env.TLS_KEY, process.env.APP_NAME);\n",
    );
    project.commit_all("read the key");

    let run = |args: &[&str]| hidden(project.envsift().args(args), &keys);
    run(&["scan"]);
    run(&["check", "--base", "main"]);
    let check = run(&["check", "--base", "main", "--json"]);
    assert!(check.contains("TLS_KEY"), "{check}");
    assert!(run(&["why", "TLS_KEY"]).contains(".env"));
    run(&["why", "TLS_KEY", "--json"]);
    let report = run(&["report", "--json"]);
    assert!(report.contains("TLS_KEY in .env is a key without quotes"));

    let scan: Value = serde_json::from_str(&run(&["scan", "--all", "--json"])).unwrap();
    let variables = scan["variables"].as_array().unwrap().iter();
    let names: Vec<&str> = variables.map(|it| it["name"].as_str().unwrap()).collect();
    let real = ["A", "APP_NAME", "B", "PORT", "TLS_KEY"];
    assert!(names.contains(&"TLS_KEY"), "{names:?}");
    assert!(names.iter().all(|name| real.contains(name)), "{names:?}");

    // What is written into the file leaves the key alone.
    run(&["setup", "--yes", "--json"]);
    let after = project.read(".env");
    assert!(after.starts_with(&env), "{after}");
    assert!(after.contains("PORT=3000"), "{after}");
}

#[test]
fn drift_compares_real_names() {
    let project = Project::empty();
    let key = Key::new("sample");
    let example = format!("PORT=\nTLS_KEY={}\nAPP_NAME=\n", key.text());
    project.write(".env.example", &example);
    let settings = r#"{ "projectId": "prj_shop", "orgId": "team_shop" }"#;
    project.write(".vercel/project.json", settings);
    let mut server = Server::new();
    let _mock = server
        .mock("GET", "/v10/projects/prj_shop/env")
        .match_query(Matcher::Any)
        .with_body(json!({ "envs": [{ "key": "PORT", "target": ["production"] }] }).to_string())
        .create();
    let mut command = project.envsift();
    command
        .args(["drift", "--vercel", "--json"])
        .env("VERCEL_TOKEN", fake_token("vercel_"))
        .env("ENVSIFT_VERCEL_API", server.url());
    let report: Value = serde_json::from_str(&hidden(&mut command, &[&key])).unwrap();
    let missing = &report["providers"][0]["missing"];
    assert_eq!(*missing, json!(["APP_NAME", "TLS_KEY"]));
}

#[test]
fn agents_see_neither_names_nor_text_of_a_key() {
    let project = broker_common::Project::empty();
    let [key, old, account] = ["key", "old", "account"].map(Key::new);
    let keys = [&key, &old, &account];
    // The last one as Google writes it, with `\n` for the line breaks.
    let json = format!(
        "{{\n  \"key\": \"{}\",\n}}",
        account.text().replace('\n', "\\n")
    );
    let (tls, commented) = (key.text(), old.text());
    let env = format!("A=1\nTLS_KEY={tls}\n# {commented}\nB=2\nJSON={json}\n");
    project.write(".env", &env);
    let shown = "A=1\nTLS_KEY=[TLS_KEY]\n# [SECRET]\nB=2\nJSON={\n  \"key\": \"[SECRET]\",\n}\n";
    let (stdout, _) = run_expecting(project.envsift().args(["mask", "--", "cat", ".env"]), 0);
    assert_eq!(stdout, shown);

    // Line by line, with something in front.
    let script = "while IFS= read -r line; do echo \"> $line\"; done < .env; \
                  sed 's/.*n\\([^n]*==\\)/\\1/' .env";
    let mut command = project.envsift();
    let (stdout, _) = run_expecting(command.args(["mask", "--", "sh", "-c", script]), 0);
    for key in keys {
        assert_hidden(&stdout, &key.secrets());
    }
    let one_by_one = "> TLS_KEY=[TLS_KEY]\n> [TLS_KEY]\n> [TLS_KEY]\n> [TLS_KEY]\n> -----END";
    assert!(stdout.contains(one_by_one), "{stdout}");

    let calls = [
        ("env_describe", json!({})),
        ("run_with_env", json!({ "command": ["cat", ".env"] })),
    ];
    let (results, transcript) = project.mcp(&calls);
    for key in keys {
        assert_hidden(&transcript, &key.secrets());
    }
    let described = results[0]["content"][0]["text"].as_str().unwrap();
    for name in ["A", "B", "JSON", "TLS_KEY"] {
        assert!(described.contains(&format!("\n  {name}: ")), "{described}");
    }
    assert!(described.contains(" 4 variables "), "{described}");
    assert_eq!(results[1]["structuredContent"]["stdout"], shown);
}
