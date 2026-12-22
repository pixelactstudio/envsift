//! `envsift exposed --redact` and `--restore` in a real terminal, against a fake home.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod ops_common;
mod terminal;

use std::fs;

use ops_common::{Sandbox, describe, run, stripe_live};
use serde_json::Value;

#[test]
fn takes_a_secret_out_of_ai_chats_and_puts_it_back() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    let line = serde_json::json!({
        "type": "user", "timestamp": "2026-11-03T10:00:00.000Z", "cwd": "/w/shop",
        "message": {"role": "user", "content": format!("charge with {key}")}
    });
    let chat = sandbox.home_file(".claude/projects/-w-shop/a.jsonl", &format!("{line}\n"));
    let original = fs::read_to_string(&chat).unwrap();
    let mut command = sandbox.envsift(&sandbox.work);
    let (stdout, _) = run(command.args(["exposed", "--ai", "--json"]), 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    let id = result["exposures"][0]["id"].as_str().unwrap();
    let mut redact = sandbox.envsift(&sandbox.work);
    redact.args(["exposed", "--redact", id]);
    let question = "Take the secrets out of 1 file?";

    // Saying no changes nothing.
    let declined = terminal::in_terminal(&redact, &[(question, "n\r")]);
    assert_eq!(declined.status.code(), Some(1), "{}", describe(&declined));
    assert_eq!(fs::read_to_string(&chat).unwrap(), original);

    let taken = terminal::in_terminal(&redact, &[(question, "y\r")]);
    let screen = String::from_utf8_lossy(&taken.stdout);
    assert_eq!(taken.status.code(), Some(0), "{}", describe(&taken));
    assert!(screen.contains("Rotate it first"), "{screen}");
    assert!(!screen.contains(&key), "{screen}");
    let redacted = fs::read_to_string(&chat).unwrap();
    assert!(!redacted.contains(&key), "{redacted}");
    assert_eq!(redacted.len(), original.len());
    serde_json::from_str::<Value>(&redacted).unwrap();

    // The copies hold the secret, so the next search lists them.
    let mut command = sandbox.envsift(&sandbox.work);
    let (stdout, _) = run(command.args(["exposed", "--ai"]), 1);
    assert!(
        stdout.contains("Copies that envsift kept, from"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("No secrets found in your AI tools"),
        "{stdout}"
    );

    let copies = sandbox.config().join("state/redacted");
    let folder = fs::read_dir(copies).unwrap().next().unwrap().unwrap();
    let mut restore = sandbox.envsift(&sandbox.work);
    restore.args(["exposed", "--restore"]).arg(folder.path());
    let restored = terminal::in_terminal(&restore, &[("Put them back?", "y\r")]);
    assert_eq!(restored.status.code(), Some(0), "{}", describe(&restored));
    assert_eq!(fs::read_to_string(&chat).unwrap(), original);
}
