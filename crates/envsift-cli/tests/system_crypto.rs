//! System test: envsift payloads interoperate with the real `age` CLI and keys made by
//! `ssh-keygen`. Skips with a message when either tool is missing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::{envsift, mock_user, stdout_of};

const ENV_TEXT: &str = "API_URL=https://api.example.test\nTOKEN=not-a-real-token\n";

fn installed(tool: &str, arg: &str) -> bool {
    Command::new(tool).arg(arg).output().is_ok()
}

fn tools_or_skip() -> bool {
    let missing: Vec<&str> = [("age", "--version"), ("ssh-keygen", "-?")]
        .into_iter()
        .filter(|(tool, arg)| !installed(tool, arg))
        .map(|(tool, _)| tool)
        .collect();
    if missing.is_empty() {
        return true;
    }
    eprintln!("skipping: {} not installed", missing.join(", "));
    false
}

/// `ssh-keygen -t ed25519` without a passphrase. Returns the public key line without comment.
fn ssh_keygen(dir: &Path) -> String {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "envsift-test", "-f"])
        .arg(dir.join("id_ed25519"))
        .status()
        .unwrap();
    assert!(status.success());
    let public = fs::read_to_string(dir.join("id_ed25519.pub")).unwrap();
    public
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn envsift_send_decrypts_with_age() {
    if !tools_or_skip() {
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let keys = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let public = ssh_keygen(keys.path());
    let mut server = mockito::Server::new();
    let _mocks = mock_user(&mut server, "bob", &[&public]);
    fs::write(work.path().join(".env"), ENV_TEXT).unwrap();

    stdout_of(
        envsift(config.path(), &server.url())
            .args(["send", "--to", "bob", "--out", "values.age"])
            .current_dir(work.path()),
    );
    let output = Command::new("age")
        .arg("-d")
        .arg("-i")
        .arg(keys.path().join("id_ed25519"))
        .arg(work.path().join("values.age"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), ENV_TEXT);
}

#[test]
fn age_encrypted_file_opens_with_envsift() {
    if !tools_or_skip() {
        return;
    }
    let config = tempfile::tempdir().unwrap();
    let keys = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    ssh_keygen(keys.path());
    fs::write(work.path().join("plain.env"), ENV_TEXT).unwrap();

    let status = Command::new("age")
        .arg("-R")
        .arg(keys.path().join("id_ed25519.pub"))
        .arg("-o")
        .arg(work.path().join("values.age"))
        .arg(work.path().join("plain.env"))
        .status()
        .unwrap();
    assert!(status.success());

    let server = mockito::Server::new();
    let opened = stdout_of(
        envsift(config.path(), &server.url())
            .args(["open", "values.age", "-i"])
            .arg(keys.path().join("id_ed25519"))
            .current_dir(work.path()),
    );
    assert!(opened.contains("TOKEN=not-a-real-token"), "{opened}");
    assert!(
        opened.contains("API_URL=https://api.example.test"),
        "{opened}"
    );
}
