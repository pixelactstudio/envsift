//! `envsift key` and its old name `envsift init`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Output, Stdio};

use common::{ed25519_key, envsift, git_repo, mock_user, stdout_of};
use serde_json::Value;

fn key(config: &Path, args: &[&str]) -> Value {
    let mut command = envsift(config, "http://127.0.0.1:1");
    serde_json::from_str(&stdout_of(command.args(args).arg("--json"))).unwrap()
}

#[test]
fn creates_shows_and_replaces_the_key() {
    let config = tempfile::tempdir().unwrap();
    let none = envsift(config.path(), "http://127.0.0.1:1")
        .args(["key", "show"])
        .output()
        .unwrap();
    assert_eq!(none.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&none.stderr).contains("run `envsift key`"));

    let first = key(config.path(), &["key"]);
    assert_eq!(first["created"], true);
    let public = first["publicKey"].as_str().unwrap();
    assert!(public.starts_with("age1"), "{public}");
    assert_eq!(key(config.path(), &["key"])["created"], false);

    let mut show = envsift(config.path(), "http://127.0.0.1:1");
    assert_eq!(stdout_of(show.args(["key", "show"])).trim(), public);

    // The old key opens what was sent before, so it is never deleted.
    let old_file = fs::read_to_string(config.path().join("identity.txt")).unwrap();
    let second = key(config.path(), &["key", "--force"]);
    assert_ne!(second["publicKey"], first["publicKey"]);
    let previous = second["previous"].as_str().unwrap();
    assert_eq!(fs::read_to_string(previous).unwrap(), old_file);
    let third = key(config.path(), &["key", "--force"]);
    assert_ne!(third["previous"], second["previous"]);
    assert_eq!(fs::read_to_string(previous).unwrap(), old_file);
}

/// Runs `envsift key` with a passphrase on stdin.
fn with_passphrase(config: &Path, args: &[&str], passphrase: &str) -> Output {
    let mut child = envsift(config, "http://127.0.0.1:1")
        .arg("key")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // A command that needs no passphrase is gone before it reads one.
    let _unread = stdin.write_all(passphrase.as_bytes());
    drop(stdin);
    child.wait_with_output().unwrap()
}

#[test]
fn a_backup_brings_the_key_to_another_machine() {
    let old = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    let public = key(old.path(), &["key"])["publicKey"].clone();
    let file = old.path().join("backup.age");
    let file = file.to_str().unwrap();
    let passphrase = "correct horse battery\n";

    let short = with_passphrase(old.path(), &["backup", file], "short\n");
    assert_eq!(short.status.code(), Some(2));
    let made = with_passphrase(old.path(), &["backup", file], passphrase);
    assert!(made.status.success(), "{made:?}");
    let text = fs::read_to_string(file).unwrap();
    assert!(text.starts_with("-----BEGIN AGE ENCRYPTED FILE-----"));
    assert!(!text.contains("AGE-SECRET-KEY"));
    let again = with_passphrase(old.path(), &["backup", file], passphrase);
    assert_eq!(
        again.status.code(),
        Some(2),
        "a backup is never overwritten"
    );

    let wrong = with_passphrase(new.path(), &["restore", file], "another passphrase");
    assert_eq!(wrong.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("wrong passphrase"));
    assert!(!new.path().join("identity.txt").exists());

    // The key that is there already is kept.
    let replaced = key(new.path(), &["key"])["publicKey"].clone();
    let restored = with_passphrase(new.path(), &["restore", file, "--json"], passphrase);
    let report: Value = serde_json::from_slice(&restored.stdout).unwrap();
    assert_eq!(report["publicKey"], public);
    let previous = fs::read_to_string(report["previous"].as_str().unwrap()).unwrap();
    assert!(previous.contains(replaced.as_str().unwrap()));
    assert_eq!(key(new.path(), &["key"])["publicKey"], public);

    // A copy of the key file works too, and the second time there is nothing to do.
    let copy = old.path().join("identity.txt");
    let report = key(new.path(), &["key", "restore", copy.to_str().unwrap()]);
    assert_eq!(report["created"], false);
    assert_eq!(report["previous"], Value::Null);
    let other = old.path().join("notes.txt");
    fs::write(&other, "nothing here").unwrap();
    let refused = with_passphrase(new.path(), &["restore", other.to_str().unwrap()], "");
    assert_eq!(refused.status.code(), Some(3));
}

#[test]
fn a_backup_stays_out_of_git_and_never_follows_a_link() {
    let config = tempfile::tempdir().unwrap();
    let work = git_repo();
    key(config.path(), &["key"]);
    let backup = |name: &str| {
        let file = work.path().join(name);
        let made = with_passphrase(
            config.path(),
            &["backup", file.to_str().unwrap()],
            "correct horse battery",
        );
        let stderr = String::from_utf8_lossy(&made.stderr).into_owned();
        (made.status.code(), stderr)
    };
    let (code, stderr) = backup("key.age");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stderr.contains("Do not commit it"), "{stderr}");
    fs::write(work.path().join(".gitignore"), "*.age\n").unwrap();
    let (code, stderr) = backup("ignored.age");
    assert_eq!(code, Some(0), "{stderr}");
    assert!(!stderr.contains("Do not commit it"), "{stderr}");

    #[cfg(unix)]
    {
        let elsewhere = config.path().join("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, work.path().join("link.age")).unwrap();
        let (code, stderr) = backup("link.age");
        assert_eq!(code, Some(2), "{stderr}");
        assert!(stderr.contains("exists already"), "{stderr}");
        assert!(!elsewhere.exists());
    }
}

// Windows names the home folder itself, so a test cannot give it other SSH keys.
#[cfg(unix)]
#[test]
fn check_says_which_of_your_keys_are_here() {
    let config = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();
    fs::create_dir(config.path().join(".ssh")).unwrap();
    let here = ed25519_key(41, &config.path().join(".ssh"), "id_ed25519");
    let elsewhere = ed25519_key(42, config.path(), "elsewhere");
    let keys = [here.public.as_str(), elsewhere.public.as_str()];
    let _mocks = mock_user(&mut server, "erin", &keys);
    // GitHub does not care about upper and lower case.
    let _same = mock_user(&mut server, "Erin", &keys);

    let unnamed = envsift(config.path(), &server.url())
        .args(["key", "check"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert_eq!(unnamed.status.code(), Some(2));

    let mut check = envsift(config.path(), &server.url());
    let check = check
        .args(["key", "check", "--json"])
        .env("ENVSIFT_GITHUB_USER", "erin");
    let report: Value = serde_json::from_str(&stdout_of(check)).unwrap();
    assert_eq!(report["keys"][0]["onThisMachine"], true);
    assert_eq!(report["keys"][1]["onThisMachine"], false);

    fs::remove_file(config.path().join(".ssh/id_ed25519")).unwrap();
    let none = envsift(config.path(), &server.url())
        .args(["key", "check"])
        .env("ENVSIFT_GITHUB_USER", "Erin")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&none.stderr);
    assert!(stderr.contains("envsift key restore"), "{stderr}");
}

#[test]
fn init_still_works_and_points_at_setup() {
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join(".env.example"), "PORT=3000\n").unwrap();
    let output = envsift(config.path(), "http://127.0.0.1:1")
        .arg("init")
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Public key   age1"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("envsift setup"), "{stderr}");
    assert!(!project.path().join(".env").exists());

    // Scripts still get one JSON document, and the hints stay out of it.
    let json = envsift(config.path(), "http://127.0.0.1:1")
        .args(["init", "--json"])
        .current_dir(project.path())
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["created"], false);
    let stderr = String::from_utf8_lossy(&json.stderr);
    for hint in ["now called `envsift key`", "envsift setup"] {
        assert_eq!(stderr.matches(hint).count(), 1, "{stderr}");
    }
}

#[test]
fn check_lists_the_keys_of_a_user() {
    let config = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new();
    let bob = ed25519_key(31, config.path(), "bob");
    let _bob = mock_user(&mut server, "bob", &[&bob.public]);
    let _nobody = mock_user(&mut server, "nobody", &[]);

    let mut check = envsift(config.path(), &server.url());
    let report = stdout_of(check.args(["key", "check", "@bob", "--json"]));
    let report: Value = serde_json::from_str(&report).unwrap();
    assert_eq!(report["keys"][0]["type"], "ssh-ed25519");
    assert_eq!(report["keys"][0]["source"], "github");

    let missing = envsift(config.path(), &server.url())
        .args(["key", "check", "nobody"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("envsift key publish"), "{stderr}");
}

/// A `gh` that knows its user and keeps what it is asked to publish.
#[cfg(unix)]
fn fake_gh(folder: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let script = "#!/bin/sh\n\
                  if [ \"$1\" = api ]; then echo carol; exit 0; fi\n\
                  cat > \"$(dirname \"$0\")/published\"\n\
                  echo \"$@\" > \"$(dirname \"$0\")/arguments\"\n\
                  echo https://gist.example/carol/1\n";
    let path = folder.join("gh");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn publish_uses_the_github_cli_once() {
    let config = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    fake_gh(tools.path());
    let path = format!("{}:/usr/bin:/bin", tools.path().display());
    let mut server = mockito::Server::new();
    let _carol = mock_user(&mut server, "carol", &[]);

    // Publishing needs a yes.
    let asked = envsift(config.path(), &server.url())
        .args(["key", "publish"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert_eq!(asked.status.code(), Some(2));
    assert!(!tools.path().join("published").exists());

    let mut publish = envsift(config.path(), &server.url());
    let report = publish
        .args(["key", "publish", "--yes", "--json"])
        .env("PATH", &path);
    let report: Value = serde_json::from_str(&stdout_of(report)).unwrap();
    assert_eq!(report["user"], "carol");
    assert_eq!(report["url"], "https://gist.example/carol/1");
    let public = report["publicKey"].as_str().unwrap();
    let published = fs::read_to_string(tools.path().join("published")).unwrap();
    assert_eq!(published.trim(), public);
    let arguments = fs::read_to_string(tools.path().join("arguments")).unwrap();
    assert!(arguments.contains("--filename envsift.pub"), "{arguments}");
}

#[cfg(unix)]
#[test]
fn publish_without_the_github_cli_says_what_to_do() {
    let config = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    let output = envsift(config.path(), "http://127.0.0.1:1")
        .args(["key", "publish", "--yes"])
        .env("PATH", empty.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("https://cli.github.com"), "{stderr}");
    assert!(stderr.contains("age1"), "{stderr}");
}
