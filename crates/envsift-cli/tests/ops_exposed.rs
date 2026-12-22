//! `envsift exposed` against a fake home directory.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod ops_common;

use std::fs;

use envsift_core::redact::mask;
use ops_common::{Sandbox, github_token, run, stripe_live, unencrypted_ssh_key};
use serde_json::Value;

fn exposed(sandbox: &Sandbox, args: &[&str], code: i32) -> (String, String) {
    let mut command = sandbox.envsift(&sandbox.work);
    command.arg("exposed").args(args);
    run(&mut command, code)
}

fn sources(exposure: &Value) -> Vec<String> {
    exposure["locations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|location| location["source"].as_str().unwrap().to_owned())
        .collect()
}

#[cfg(unix)]
#[test]
fn says_what_it_could_not_look_at() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new();
    sandbox.home_file(".npmrc", &"#".repeat(3 * 1024 * 1024));
    let history = sandbox.home_file(".zsh_history", "ls\n");
    fs::set_permissions(&history, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads it all the same.
    if fs::File::open(&history).is_ok() {
        return;
    }
    let (stdout, _) = exposed(&sandbox, &["--json"], 0);
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["skipped"]["tooLarge"], 1, "{stdout}");
    assert_eq!(report["skipped"]["unreadable"], 1, "{stdout}");
    let (stdout, _) = exposed(&sandbox, &[], 0);
    let title = "No exposed secrets found in what could be read";
    assert!(stdout.contains(title), "{stdout}");
    let left = "Not checked: 1 file over the size limit, 1 path that cannot be read.";
    assert!(stdout.contains(left), "{stdout}");
    assert!(!stdout.contains(".zsh_history"), "{stdout}");
    let (stdout, _) = exposed(&sandbox, &["--verbose"], 0);
    for path in ["~/.npmrc", "~/.zsh_history"] {
        assert!(stdout.contains(path), "{stdout}");
    }
    assert_eq!(report["skippedPaths"][0], "~/.npmrc", "{report}");
}

#[test]
fn dedupes_the_same_secret_and_masks_it() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    let line = format!("STRIPE_SECRET_KEY={key}\n");
    sandbox.home_file("code/shop/.env", &line);
    let local = format!("PORT=3000\nSTRIPE_KEY=\"{key}\"\n");
    sandbox.home_file("projects/admin/.env.local", &local);
    sandbox.home_file("code/shop/.env.example", &line);

    let (stdout, stderr) = exposed(&sandbox, &["--json"], 1);
    assert!(!stdout.contains(&key) && !stderr.contains(&key));
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let exposures = result["exposures"].as_array().unwrap();
    assert_eq!(exposures.len(), 1, "{stdout}");
    let exposure = &exposures[0];
    assert_eq!(exposure["masked"], mask(&key));
    assert_eq!(exposure["provider"], "Stripe");
    assert_eq!(exposure["severity"], "critical");
    let paths: Vec<&str> = exposure["locations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|location| location["path"].as_str().unwrap())
        .collect();
    let expected = vec!["~/code/shop/.env", "~/projects/admin/.env.local"];
    assert_eq!(paths, expected);
    assert!(result["score"]["value"].as_u64().unwrap() < 100);

    let (text, _) = exposed(&sandbox, &[], 1);
    assert!(text.contains("found in 2 places"), "{text}");
    assert!(text.contains(&mask(&key)), "{text}");
    assert!(!text.contains(&key));
}

#[test]
fn checks_every_kind_of_source() {
    let sandbox = Sandbox::new();
    let token = github_token();
    let key = stripe_live();
    sandbox.home_file(".ssh/id_ed25519", &unencrypted_ssh_key());
    sandbox.home_file(".ssh/id_ed25519.pub", "ssh-ed25519 AAAA test\n");
    let history = format!(": 1:0;export STRIPE_KEY={key}\n");
    sandbox.home_file(".zsh_history", &history);
    let npmrc = format!("//npm.pkg.github.com/:_authToken={token}\n");
    sandbox.home_file(".npmrc", &npmrc);
    let remote = format!("[remote \"origin\"]\n\turl = https://{token}@github.com/a/b.git\n");
    sandbox.home_file("code/app/.git/config", &remote);
    let material = ["fake", "material", "123"].join("-");
    let service = format!(r#"{{"type": "service_account", "private_key": "{material}"}}"#);
    sandbox.home_file("Downloads/project-123.json", &service);

    let (stdout, _) = exposed(&sandbox, &["--json"], 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let exposures = result["exposures"].as_array().unwrap();
    let mut found: Vec<String> = exposures.iter().flat_map(sources).collect();
    found.sort();
    let expected = [
        "config-file",
        "git-remote",
        "service-account",
        "shell-history",
        "ssh-key",
    ];
    assert_eq!(found, expected, "{stdout}");
    assert!(!stdout.contains(&token) && !stdout.contains(&key));
    assert!(!stdout.contains(&material));
    let ssh = exposures
        .iter()
        .find(|exposure| sources(exposure) == ["ssh-key"])
        .unwrap();
    assert_eq!(ssh["masked"], "(private key)");
    let token_places = exposures
        .iter()
        .find(|exposure| sources(exposure).len() == 2)
        .unwrap();
    assert_eq!(token_places["provider"], "GitHub");
}

#[test]
fn skips_history_when_asked_and_reports_a_clean_home() {
    let sandbox = Sandbox::new();
    let history = format!("export STRIPE_KEY={}\n", stripe_live());
    sandbox.home_file(".bash_history", &history);
    let (stdout, _) = exposed(&sandbox, &["--no-history"], 0);
    assert!(stdout.contains("No exposed secrets found"), "{stdout}");

    let (stdout, _) = exposed(&sandbox, &[], 1);
    assert!(stdout.contains("~/.bash_history:1"), "{stdout}");
}

#[test]
fn searches_only_the_given_roots() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    sandbox.home_file("code/app/.env", &format!("STRIPE_SECRET_KEY={key}\n"));
    let elsewhere = sandbox.work.join("other");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut command = sandbox.envsift(&sandbox.work);
    command.args(["exposed", "--no-history", "--roots"]);
    command.arg(&elsewhere);
    let (stdout, _) = run(&mut command, 0);
    assert!(stdout.contains("No exposed secrets found"), "{stdout}");
}

#[test]
fn says_what_ai_tools_have_seen() {
    let sandbox = Sandbox::new();
    let password = ["Vd8!pLq2", "+xWm5rTz"].concat();
    let env = format!("DB_PASSWORD={password}\n");
    sandbox.home_file("code/shop/.env", &env);
    let line = serde_json::json!({
        "type": "user", "timestamp": "2026-11-03T10:00:00.000Z", "cwd": "/w/shop",
        "message": {"role": "user", "content": format!("connect with {password}")}
    });
    let chat = ".claude/projects/-w-shop/a.jsonl";
    sandbox.home_file(chat, &format!("{line}\n"));

    let (stdout, stderr) = exposed(&sandbox, &["--ai", "--json"], 1);
    assert!(!stdout.contains(&password) && !stderr.contains(&password));
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let exposure = &result["exposures"][0];
    let used = "DB_PASSWORD in ~/code/shop/.env";
    assert_eq!(exposure["inUse"][0], used, "{stdout}");
    let location = &exposure["locations"][0];
    assert_eq!(location["source"], "ai-chat", "{stdout}");
    assert_eq!(location["tool"], "claude-code");
    assert_eq!(location["how"], "typed");
    assert_eq!(location["date"], "2026-11-03");

    let (text, _) = exposed(&sandbox, &["--ai"], 1);
    assert!(text.contains("Your AI tools have seen 1 secret"), "{text}");
    assert!(
        text.contains("Claude Code in shop: you typed or pasted it"),
        "{text}"
    );
    assert!(!text.contains(&password));
}

#[test]
fn reads_profiles_and_stored_logins() {
    let sandbox = Sandbox::new();
    let token = github_token();
    sandbox.home_file(".zshrc", &format!("export GH_TOKEN={token}\n"));
    sandbox.home_file(".pgpass", "db.acme.io:5432:app:me:pw12\n");
    let auth = envsift_crypto::encoding::b64_encode_no_pad(b"me:hunter2");
    let docker = format!(r#"{{"auths":{{"ghcr.io":{{"auth":"{auth}"}}}}}}"#);
    sandbox.home_file(".docker/config.json", &docker);

    let (stdout, _) = exposed(&sandbox, &["--json"], 1);
    assert!(!stdout.contains(&token) && !stdout.contains("hunter2"));
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let exposures = result["exposures"].as_array().unwrap();
    let mut found: Vec<String> = exposures.iter().flat_map(sources).collect();
    found.sort();
    let expected = ["database-login", "docker-config", "shell-profile"];
    assert_eq!(found, expected, "{stdout}");
}

#[test]
fn an_agent_gets_counts_and_no_places() {
    let sandbox = Sandbox::new();
    let history = format!("export STRIPE_KEY={}\n", stripe_live());
    sandbox.home_file(".bash_history", &history);
    let mut command = sandbox.envsift(&sandbox.work);
    command.args(["exposed", "--json"]);
    command
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
    let (stdout, stderr) = run(&mut command, 1);
    assert!(!stdout.contains("bash_history") && !stderr.contains("bash_history"));
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["secrets"], 1, "{stdout}");
    assert_eq!(result["places"]["shell-history"], 1, "{stdout}");
}

#[test]
fn vs_code_local_history_is_no_ai_chat() {
    let sandbox = Sandbox::new();
    let copy = format!("KEY={}\n", stripe_live());
    sandbox.home_file(".config/Code/User/History/1a/b.env", &copy);
    let (stdout, _) = exposed(&sandbox, &["--json"], 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let location = &result["exposures"][0]["locations"][0];
    assert_eq!(location["source"], "editor-history", "{stdout}");
    assert!(location["tool"].is_null(), "{stdout}");
    let (stdout, _) = exposed(&sandbox, &["--ai"], 0);
    assert!(stdout.contains("No AI tool files found"), "{stdout}");
}

#[test]
fn only_and_since_narrow_what_is_reported() {
    let sandbox = Sandbox::new();
    let token = github_token();
    sandbox.home_file(".zshrc", &format!("export GH_TOKEN={token}\n"));
    sandbox.home_file(".bash_history", &format!("echo {}\n", stripe_live()));

    let (stdout, _) = exposed(&sandbox, &["--only", "shell-profile", "--json"], 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let exposures = result["exposures"].as_array().unwrap();
    let found: Vec<String> = exposures.iter().flat_map(sources).collect();
    assert_eq!(found, ["shell-profile"], "{stdout}");

    let (stdout, _) = exposed(&sandbox, &["--since", "1d"], 1);
    assert!(stdout.contains("2 secrets"), "{stdout}");
    let (stdout, _) = exposed(&sandbox, &["--since", "2999-01-01"], 0);
    let title = "Nothing found in what you asked for";
    assert!(stdout.contains(title), "{stdout}");
    assert!(stdout.contains("since 2999-01-01"), "{stdout}");
    exposed(&sandbox, &["--since", "last week"], 2);
}

#[test]
fn ignored_secrets_stay_out() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    sandbox.home_file(".bash_history", &format!("echo {key}\n"));
    let report = |args: &[&str], code: i32| -> Value {
        let (stdout, _) = exposed(&sandbox, args, code);
        assert!(!stdout.contains(&key), "{stdout}");
        serde_json::from_str(&stdout).unwrap()
    };
    let first = report(&["--json"], 1);
    let id = first["exposures"][0]["id"].as_str().unwrap();
    assert_eq!(report(&["--json"], 1)["exposures"][0]["id"], id);
    exposed(&sandbox, &["--ignore", "00000000"], 2);

    let mut command = sandbox.envsift(&sandbox.work);
    command.args(["exposed", "--ignore", id]);
    command
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
    run(&mut command, 3);

    let (stdout, _) = exposed(&sandbox, &["--ignore", id], 0);
    assert!(stdout.contains("Left out from now on"), "{stdout}");
    let after = report(&["--json"], 0);
    assert_eq!(after["ignored"], 1, "{after}");
    assert_eq!(report(&["--json", "--no-ignore"], 1)["ignored"], 0);
}

#[test]
fn an_ignored_secret_is_back_when_an_ai_gets_it_again() {
    let sandbox = Sandbox::new();
    let password = ["Vd8!pLq2", "+xWm5rTz"].concat();
    sandbox.home_file("code/shop/.env", &format!("DB_PASSWORD={password}\n"));
    let chat = |name: &str, day: &str| {
        let line = serde_json::json!({
            "type": "user", "timestamp": format!("{day}T10:00:00.000Z"), "cwd": "/w/shop",
            "message": {"role": "user", "content": format!("connect with {password}")}
        });
        let file = format!(".claude/projects/-w-shop/{name}.jsonl");
        sandbox.home_file(&file, &format!("{line}\n"));
    };
    chat("old", "2026-11-03");
    let (stdout, _) = exposed(&sandbox, &["--ai", "--json"], 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let id = result["exposures"][0]["id"].as_str().unwrap();
    exposed(&sandbox, &["--ai", "--ignore", id], 0);
    exposed(&sandbox, &["--ai"], 0);

    chat("new", "2999-01-01");
    let (stdout, _) = exposed(&sandbox, &["--ai"], 1);
    assert!(stdout.contains("seen again on 2999-01-01"), "{stdout}");
    assert!(!stdout.contains(&password), "{stdout}");
}

#[test]
fn redacting_is_only_for_a_person_at_a_terminal() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    let line = serde_json::json!({ "display": format!("charge with {key}") });
    let chat = sandbox.home_file(".claude/history.jsonl", &format!("{line}\n"));
    let (stdout, _) = exposed(&sandbox, &["--ai", "--json"], 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let id = result["exposures"][0]["id"].as_str().unwrap();

    let (_, stderr) = exposed(&sandbox, &["--redact", id], 2);
    assert!(stderr.contains("no terminal"), "{stderr}");
    let mut command = sandbox.envsift(&sandbox.work);
    command.args(["exposed", "--redact", id]);
    command
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
    run(&mut command, 3);
    assert!(fs::read_to_string(&chat).unwrap().contains(&key));
}

#[test]
fn kept_copies_are_listed_until_they_are_deleted() {
    let sandbox = Sandbox::new();
    // Nothing that any search would know: the folder alone says that it holds secrets.
    let folder = sandbox.config().join("state/redacted/run");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("0.txt"), "what was taken out\n").unwrap();
    let (stdout, _) = exposed(&sandbox, &["--ai", "--json"], 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(sources(&result["exposures"][0]), ["kept-copy"], "{stdout}");
    let (stdout, _) = exposed(&sandbox, &["--ai"], 1);
    assert!(stdout.contains("Delete the folder"), "{stdout}");
    assert!(
        !stdout.contains("No secrets found in your AI tools"),
        "{stdout}"
    );
    exposed(&sandbox, &["--only", "ai-chat"], 0);

    fs::remove_dir_all(&folder).unwrap();
    exposed(&sandbox, &["--ai"], 0);
}

#[test]
fn says_the_same_advice_once() {
    let sandbox = Sandbox::new();
    let (key, token) = (stripe_live(), github_token());
    let env = format!("STRIPE_KEY={key}\nGH_TOKEN={token}\n");
    sandbox.home_file("code/shop/.env", &env);
    let count = |advice: &str| {
        let (stdout, _) = exposed(&sandbox, &[], 1);
        // Without the line breaks.
        let words: Vec<&str> = stdout.split_whitespace().collect();
        words.join(" ").matches(advice).count()
    };
    // It is no stale copy when there is only one.
    assert_eq!(count("Delete stale copies"), 0);
    assert_eq!(count("where it belongs"), 1);
    sandbox.home_file("code/old/.env", &env);
    assert_eq!(count("Delete stale copies"), 1);
    assert_eq!(count("where it belongs"), 0);
}

#[cfg(unix)]
#[test]
fn a_link_to_an_env_file_is_no_copy() {
    let sandbox = Sandbox::new();
    let env = format!("STRIPE_KEY={}\n", stripe_live());
    sandbox.home_file("code/shop/.env", &env);
    let folder = sandbox.home.join("code/shop/a/prisma");
    fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink("../../.env", folder.join(".env")).unwrap();
    let (stdout, _) = exposed(&sandbox, &["--json"], 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let locations = result["exposures"][0]["locations"].as_array().unwrap();
    assert_eq!(locations.len(), 1, "{stdout}");
    assert_eq!(locations[0]["path"], "~/code/shop/.env", "{stdout}");
}
