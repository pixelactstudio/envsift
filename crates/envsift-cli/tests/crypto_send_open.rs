//! `envsift send` and `envsift open` against a mock GitHub API.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use common::{ed25519_key, envsift, mock_user, stdout_of};

const ENV_TEXT: &str = "API_URL=https://api.example.test\nTOKEN=not-a-real-token\n";

#[test]
fn send_then_open_round_trip() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();
    let bob = ed25519_key(2, config.path(), "bob");
    let other = ed25519_key(3, config.path(), "other");
    let _mocks = mock_user(&mut server, "bob", &[&bob.public]);
    fs::write(work.path().join(".env"), ENV_TEXT).unwrap();

    let link = stdout_of(
        envsift(config.path(), &server.url())
            .args(["send", "--to", "bob"])
            .current_dir(work.path()),
    );
    let link = link.trim();
    assert!(link.contains("v1."), "{link}");
    assert!(!link.contains("not-a-real-token"));

    let opened = stdout_of(
        envsift(config.path(), &server.url())
            .args(["open", link, "-i"])
            .arg(&bob.private)
            .current_dir(work.path()),
    );
    assert!(opened.contains("TOKEN=not-a-real-token"), "{opened}");
    assert!(
        opened.contains("API_URL=https://api.example.test"),
        "{opened}"
    );

    let wrong = envsift(config.path(), &server.url())
        .args(["open", link, "-i"])
        .arg(&other.private)
        .current_dir(work.path())
        .output()
        .unwrap();
    assert_eq!(wrong.status.code(), Some(3));
    assert!(!String::from_utf8_lossy(&wrong.stdout).contains("not-a-real-token"));
}

#[test]
fn age_file_output_opens() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();
    let bob = ed25519_key(5, config.path(), "bob");
    let _mocks = mock_user(&mut server, "bob", &[&bob.public]);
    fs::write(work.path().join("values.env"), ENV_TEXT).unwrap();

    stdout_of(
        envsift(config.path(), &server.url())
            .args(["send", "values.env", "--to", "bob", "--out", "values.age"])
            .current_dir(work.path()),
    );
    let bytes = fs::read(work.path().join("values.age")).unwrap();
    assert!(bytes.starts_with(b"age-encryption.org/v1\n"));

    let opened = stdout_of(
        envsift(config.path(), &server.url())
            .args(["open", "values.age", "-i"])
            .arg(&bob.private)
            .current_dir(work.path()),
    );
    assert!(opened.contains("TOKEN=not-a-real-token"), "{opened}");
}

#[test]
fn signed_send_is_verified() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();
    let alice = ed25519_key(1, config.path(), "alice");
    let bob = ed25519_key(2, config.path(), "bob");
    let _alice = mock_user(&mut server, "alice", &[&alice.public]);
    let _bob = mock_user(&mut server, "bob", &[&bob.public]);
    fs::write(work.path().join(".env"), ENV_TEXT).unwrap();

    let link = stdout_of(
        envsift(config.path(), &server.url())
            .args(["send", "--to", "bob", "--sign", "--from", "alice", "-i"])
            .arg(&alice.private)
            .current_dir(work.path()),
    );
    let output = envsift(config.path(), &server.url())
        .args(["open", link.trim(), "-i"])
        .arg(&bob.private)
        .current_dir(work.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("Signed by alice"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("TOKEN=not-a-real-token"));
}

#[test]
fn signature_from_another_key_is_rejected() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();
    let alice = ed25519_key(1, config.path(), "alice");
    let mallory = ed25519_key(4, config.path(), "mallory");
    let bob = ed25519_key(2, config.path(), "bob");
    let _alice = mock_user(&mut server, "alice", &[&alice.public]);
    let _bob = mock_user(&mut server, "bob", &[&bob.public]);
    fs::write(work.path().join(".env"), ENV_TEXT).unwrap();

    let link = stdout_of(
        envsift(config.path(), &server.url())
            .args(["send", "--to", "bob", "--sign", "--from", "alice", "-i"])
            .arg(&mallory.private)
            .current_dir(work.path()),
    );
    let output = envsift(config.path(), &server.url())
        .args(["open", link.trim(), "-i"])
        .arg(&bob.private)
        .current_dir(work.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not match"), "{stderr}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("not-a-real-token"));
}

#[test]
fn open_merge_keeps_local_values() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();
    let bob = ed25519_key(6, config.path(), "bob");
    let _mocks = mock_user(&mut server, "bob", &[&bob.public]);
    fs::write(
        work.path().join("incoming.env"),
        "SAME=1\nCHANGED=new\nADDED=4\n",
    )
    .unwrap();
    fs::write(
        work.path().join(".env"),
        "SAME=1\nCHANGED=old\nLOCAL=keep\n",
    )
    .unwrap();

    let link = stdout_of(
        envsift(config.path(), &server.url())
            .args(["send", "incoming.env", "--to", "bob"])
            .current_dir(work.path()),
    );
    let preview = stdout_of(
        envsift(config.path(), &server.url())
            .args(["open", link.trim(), "--merge", ".env", "--yes", "-i"])
            .arg(&bob.private)
            .current_dir(work.path()),
    );
    assert!(preview.contains("+ ADDED"), "{preview}");
    assert!(preview.contains("~ CHANGED"), "{preview}");

    let merged = fs::read_to_string(work.path().join(".env")).unwrap();
    assert!(merged.contains("SAME=1"), "{merged}");
    assert!(merged.contains("CHANGED=new"), "{merged}");
    assert!(merged.contains("ADDED=4"), "{merged}");
    assert!(merged.contains("LOCAL=keep"), "{merged}");
    assert!(!merged.contains("CHANGED=old"), "{merged}");
}

#[test]
fn init_creates_an_age_identity_that_opens_payloads() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();

    let report = stdout_of(envsift(config.path(), &server.url()).args(["init", "--json"]));
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    let public = report["publicKey"].as_str().unwrap().to_owned();
    assert!(public.starts_with("age1"), "{public}");

    // A second init keeps the identity.
    let again = stdout_of(envsift(config.path(), &server.url()).args(["init", "--json"]));
    let again: serde_json::Value = serde_json::from_str(&again).unwrap();
    assert_eq!(again["publicKey"], public.as_str());

    fs::write(work.path().join(".env"), ENV_TEXT).unwrap();
    let gist_raw = format!("{}/raw/envsift.pub", server.url());
    let _keys = server
        .mock("GET", "/users/carol/keys")
        .with_status(200)
        .with_body("[]")
        .create();
    let _gists = server
        .mock("GET", "/users/carol/gists")
        .with_status(200)
        .with_body(
            serde_json::json!([{ "files": { "envsift.pub": { "raw_url": gist_raw } } }])
                .to_string(),
        )
        .create();
    let _raw = server
        .mock("GET", "/raw/envsift.pub")
        .with_status(200)
        .with_body(format!("{public}\n"))
        .create();

    let link = stdout_of(
        envsift(config.path(), &server.url())
            .args(["send", "--to", "carol"])
            .current_dir(work.path()),
    );
    // No -i: the envsift identity in the config dir is a default identity.
    let opened = stdout_of(
        envsift(config.path(), &server.url())
            .args(["open", link.trim()])
            .current_dir(work.path()),
    );
    assert!(opened.contains("TOKEN=not-a-real-token"), "{opened}");
}
