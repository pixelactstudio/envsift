//! `envsift send` and `envsift open` against a mock GitHub API.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::Path;

use common::{Setup, TestKey, ed25519_key, envsift, mock_user, stderr, stdout, stdout_of};
use serde_json::{Value, json};
use ssh_key::LineEnding;
use ssh_key::private::Ed25519Keypair;

const ENV_TEXT: &str = "API_URL=https://api.example.test\nTOKEN=not-a-real-token\n";

/// The links that both the command line and the website open, and the key for them.
fn shared_links(dir: &Path) -> (Value, TestKey) {
    let links = include_str!("../../../fixtures/crypto/links.json");
    let links: Value = serde_json::from_str(links).unwrap();
    let seed = u8::try_from(links["seed"].as_u64().unwrap()).unwrap();
    let key = ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
    let private = dir.join("shared");
    let text = key.to_openssh(LineEnding::LF).unwrap();
    fs::write(&private, text.as_bytes()).unwrap();
    let public = key.public_key().to_openssh().unwrap();
    (links, TestKey { private, public })
}

#[test]
fn opens_old_links_and_refuses_expired_ones() {
    let mut setup = Setup::new();
    let (shared, key) = shared_links(setup.config.path());
    setup.bob = key;
    let mut refused = 0;
    for link in shared["links"].as_array().unwrap() {
        let made = &link["made"];
        let opened = setup.open(&[link["link"].as_str().unwrap()]);
        if link["expires"]
            .as_u64()
            .is_some_and(|at| at < 2_000_000_000)
        {
            refused += 1;
            assert_eq!(opened.status.code(), Some(3), "{made}");
            assert_eq!(stdout(&opened), "", "{made}");
            assert!(stderr(&opened).contains("expired on 2001-09-09"), "{made}");
            continue;
        }
        assert!(opened.status.success(), "{made}: {}", stderr(&opened));
        assert_eq!(stdout(&opened), shared["text"].as_str().unwrap(), "{made}");
        if let Some(note) = link["note"].as_str() {
            assert!(stderr(&opened).contains(note), "{made}");
        }
    }
    assert_eq!(refused, 1);
}

#[test]
fn sends_only_the_chosen_variables() {
    let setup = Setup::new();
    setup.write(
        ".env",
        "# API_KEY=an-old-one\nAPI_KEY=a-new-one # since May\nDB_URL=x\nDB_NAME=y\n",
    );
    let sent = setup.send(&["--only", "API_KEY,DB_*", "--except", "DB_NAME"]);
    assert_eq!(sent["names"], json!(["API_KEY", "DB_URL"]));
    assert_eq!(sent["vars"], json!(2));
    let opened = setup.open(&[sent["link"].as_str().unwrap()]);
    assert_eq!(stdout(&opened), "API_KEY=a-new-one\nDB_URL=x\n");

    // The whole file has its comments, and the preview says so.
    let whole = setup.run(&["send", "--to", "bob"]);
    let shown = stderr(&whole);
    for expected in [
        "3 variables from .env",
        "API_KEY, DB_URL, DB_NAME",
        "SHA256:",
    ] {
        assert!(shown.contains(expected), "{expected}: {shown}");
    }
    assert!(shown.contains("Comments go along"), "{shown}");
    let has_value = shown.contains("an-old-one") || shown.contains("a-new-one");
    assert!(!has_value, "{shown}");
    let opened = setup.open(&[stdout(&whole).trim(), "--only", "DB_NAME"]);
    assert_eq!(stdout(&opened), "DB_NAME=y\n");

    let unknown = setup.run(&["send", "--to", "bob", "--only", "API_KEI"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr(&unknown).contains("did you mean `API_KEY`"));
}

#[test]
fn an_end_date_and_a_note_travel_with_the_values() {
    let setup = Setup::new();
    setup.write(".env", ENV_TEXT);
    let note = "Only for\nstaging";
    let sent = setup.send(&["--expires", "7d", "--note", note]);
    let link = sent["link"].as_str().unwrap();
    let expires_at = sent["expiresAt"].as_str().unwrap();

    let opened = setup.open(&["--json", link]);
    let report: Value = serde_json::from_slice(&opened.stdout).unwrap();
    assert_eq!(report["note"], json!(note));
    assert_eq!(report["expiresAt"], json!(expires_at));
    assert_eq!(report["text"], json!(ENV_TEXT));

    let shown = setup.run(&["send", "--to", "bob", "--expires", "2h"]);
    let shown = stderr(&shown);
    assert!(shown.contains("No server can delete"), "{shown}");
    for args in [["--expires", "7y"], ["--expires", "0d"]] {
        let bad = setup.run(&[&["send", "--to", "bob"][..], &args].concat());
        assert_eq!(bad.status.code(), Some(2), "{}", stderr(&bad));
    }
    let raw = ["send", "--to", "bob", "--out", "x.age", "--note", "hello"];
    let raw = setup.run(&raw);
    assert_eq!(raw.status.code(), Some(2), "{}", stderr(&raw));
}

/// A key in `~/.ssh`. Windows does not take the home folder from the environment.
#[cfg(unix)]
fn home_key(setup: &Setup, seed: u64) -> TestKey {
    let ssh = setup.config.path().join(".ssh");
    fs::create_dir(&ssh).unwrap();
    ed25519_key(seed, &ssh, "id_ed25519")
}

#[cfg(unix)]
#[test]
fn signs_without_a_question_when_recipients_can_check_it() {
    let mut setup = Setup::new();
    setup.write(".env", ENV_TEXT);
    let alice = home_key(&setup, 1);
    let _alice = mock_user(&mut setup.server, "alice", &[&alice.public]);
    let send = |from: &str, more: &[&str]| -> Value {
        let args = [&["send", "--to", "bob", "--json"][..], more].concat();
        let sent = setup
            .command(&args)
            .env("ENVSIFT_GITHUB_USER", from)
            .output()
            .unwrap();
        assert!(sent.status.success(), "{}", stderr(&sent));
        assert!(stderr(&sent).contains(from), "{}", stderr(&sent));
        serde_json::from_slice(&sent.stdout).unwrap()
    };
    let signed = send("alice", &[]);
    assert_eq!(signed["signed"], json!(true));
    assert_eq!(signed["from"], json!("alice"));
    let opened = setup.open(&[signed["link"].as_str().unwrap()]);
    let shown = stderr(&opened);
    assert!(shown.contains("Signed by alice"), "{shown}");
    assert!(!shown.contains("not signed"), "{shown}");

    assert_eq!(send("alice", &["--no-sign"])["signed"], json!(false));
    // The key is not on this profile, and a recipient would see a wrong signature.
    let unsigned = send("bob", &[]);
    assert_eq!(unsigned["signed"], json!(false));
    let opened = setup.open(&[unsigned["link"].as_str().unwrap()]);
    let shown = stderr(&opened);
    assert_eq!(shown.matches("not signed").count(), 1, "{shown}");
    // Nobody is asked for this passphrase.
    let locked = setup.config.path().join(".ssh/id_ed25519");
    let key = ssh_key::PrivateKey::from_openssh(fs::read(&locked).unwrap()).unwrap();
    let mut rng =
        <rand_chacha::ChaCha20Rng as rand_chacha::rand_core::SeedableRng>::seed_from_u64(5);
    let key = key.encrypt(&mut rng, "a passphrase").unwrap();
    fs::write(&locked, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    assert_eq!(send("alice", &[])["signed"], json!(false));
}

#[cfg(unix)]
#[test]
fn takes_the_name_of_the_sender_from_the_github_cli() {
    use std::os::unix::fs::PermissionsExt;

    let setup = Setup::new();
    setup.write(".env", ENV_TEXT);
    let gh = setup.config.path().join("gh");
    let send = |script: &str| -> Value {
        fs::write(&gh, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", setup.config.path().display());
        let mut command = setup.command(&["send", "--to", "bob", "--json"]);
        let sent = command.env("PATH", path).output().unwrap();
        assert!(sent.status.success(), "{}", stderr(&sent));
        serde_json::from_slice(&sent.stdout).unwrap()
    };
    let asks = "[ \"$*\" = 'config get user --host github.com' ] && echo carol";
    assert_eq!(send(asks)["from"], json!("carol"));
    // Whoever made the repository does not decide who the sender is.
    let git = |args: &[&str]| {
        let mut git = std::process::Command::new("git");
        let git = git.args(args).current_dir(setup.work.path());
        assert!(git.status().unwrap().success());
    };
    git(&["config", "github.user", "mallory"]);
    // Signed out, or something else than a name.
    assert_eq!(send("exit 1")["from"], Value::Null);
    assert_eq!(send("echo 'no such key'")["from"], Value::Null);
    let own = setup.config.path().join(".gitconfig");
    git(&[
        "config",
        "--file",
        own.to_str().unwrap(),
        "github.user",
        "alice",
    ]);
    assert_eq!(send(asks)["from"], json!("alice"));
}

#[test]
fn says_when_nobody_signed_what_replaces_a_value() {
    let setup = Setup::new();
    setup.write("incoming.env", "A=new\nB=new\n");
    setup.write(".env", "A=old\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let merged = setup.open(&[link, "--merge", "--yes"]);
    let shown = stderr(&merged);
    let expected = "Nobody signed this. It replaces your value of A.";
    assert!(shown.contains(expected), "{shown}");
    setup.write(".env", "C=1\n");
    let merged = setup.open(&[link, "--merge", "--yes"]);
    assert!(!stderr(&merged).contains("Nobody signed"));
}

#[test]
fn opens_what_comes_in_on_stdin() {
    use std::io::Write as _;
    use std::process::Stdio;

    let setup = Setup::new();
    setup.write(".env", ENV_TEXT);
    let sent = setup.send(&[]);
    let link = sent["link"].as_str().unwrap();
    setup.run(&["send", "--to", "bob", "--out", "raw.age"]);
    let raw = fs::read(setup.work.path().join("raw.age")).unwrap();
    let key = setup.bob.private.to_str().unwrap();
    let open = |args: &[&str], input: &[u8]| {
        let mut command = setup.command(&[&["open", "-i", key][..], args].concat());
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    };
    let with_break = format!("  {link}\n");
    assert_eq!(stdout(&open(&[], with_break.as_bytes())), ENV_TEXT);
    assert_eq!(stdout(&open(&["-"], &raw)), ENV_TEXT);
    let merged = open(&["--yes", "--merge"], link.as_bytes());
    assert!(merged.status.success(), "{}", stderr(&merged));
    let named = open(&["--yes", "--merge", "other.env"], link.as_bytes());
    assert!(named.status.success(), "{}", stderr(&named));
    assert!(setup.read("other.env").contains("TOKEN=not-a-real-token"));
    let empty = open(&[], b"\n");
    assert_eq!(empty.status.code(), Some(2), "{}", stderr(&empty));
}

#[test]
fn several_people_can_open_one_link() {
    let mut setup = Setup::new();
    let carol = ed25519_key(8, setup.config.path(), "carol");
    let _carol = mock_user(&mut setup.server, "carol", &[&carol.public]);
    setup.write(".env", ENV_TEXT);
    let sent = setup.send(&["--to", "carol,@Bob"]);
    assert_eq!(sent["to"], json!(["bob", "carol"]));
    let link = sent["link"].as_str().unwrap();
    assert_eq!(stdout(&setup.open(&[link])), ENV_TEXT);
    setup.bob = carol;
    assert_eq!(stdout(&setup.open(&[link])), ENV_TEXT);

    // Somebody else learns what to do.
    setup.bob = ed25519_key(9, setup.config.path(), "dave");
    let refused = setup.open(&[link]);
    let refused = stderr(&refused);
    assert!(refused.contains("bob, carol"), "{refused}");
    assert!(refused.contains("envsift key publish"), "{refused}");
}

#[test]
fn a_signed_link_for_two_people_keeps_everything_together() {
    let mut setup = Setup::new();
    let alice = ed25519_key(1, setup.config.path(), "alice");
    let carol = ed25519_key(8, setup.config.path(), "carol");
    let _alice = mock_user(&mut setup.server, "alice", &[&alice.public]);
    let _carol = mock_user(&mut setup.server, "carol", &[&carol.public]);
    let live = ["sk", "live", &"0123456789abcdef".repeat(2)].join("_");
    let text = format!(
        "# Shop\nDB_URL=\"postgres://app@db/app\" # local\nSTRIPE_SECRET_KEY={live}\n\
         PRIVATE=\"one\ntwo\"\nEMPTY=\n"
    );
    setup.write(".env", &text);
    let key = alice.private.to_str().unwrap();
    let flags = ["--expires", "2h", "--note", "Only for staging", "--sign"];
    let sender = ["--from", "alice", "-i", key];
    let sent = setup.run(&[&["send", "--to", "bob,carol"][..], &flags, &sender].concat());
    let shown = stderr(&sent);
    assert!(sent.status.success(), "{shown}");
    assert!(
        shown.contains("STRIPE_SECRET_KEY works on live data"),
        "{shown}"
    );
    assert!(!shown.contains(&live), "{shown}");
    let sent = stdout(&sent);
    for private in [carol.private, setup.bob.private.clone()] {
        setup.bob.private = private;
        let opened = setup.open(&[sent.trim(), "--print"]);
        assert_eq!(stdout(&opened), text);
        let shown = stderr(&opened);
        for expected in ["Signed by alice", "Only for staging", "Expires"] {
            assert!(shown.contains(expected), "{expected}: {shown}");
        }
    }

    let part = setup.send(&["--only", "DB_*,PRIVATE"]);
    let merged = setup.open(&[part["link"].as_str().unwrap(), "--write", "part.env"]);
    assert_eq!(merged.status.code(), Some(0), "{}", stderr(&merged));
    let expected = "DB_URL=\"postgres://app@db/app\"\nPRIVATE=\"one\ntwo\"\n";
    assert_eq!(setup.read("part.env"), expected);
    assert!(setup.read(".gitignore").contains("/part.env\n"));
}

#[test]
fn an_unknown_user_gets_no_link() {
    let mut setup = Setup::new();
    setup.write(".env", ENV_TEXT);
    let _nobody = setup
        .server
        .mock("GET", "/users/nobody/keys")
        .with_status(404)
        .create();
    let refused = setup.run(&["send", "--to", "bob,nobody"]);
    assert_eq!(refused.status.code(), Some(3));
    assert_eq!(stdout(&refused), "");
    let shown = stderr(&refused);
    assert!(shown.contains("`nobody` was not found"), "{shown}");
}

#[test]
fn helps_to_find_the_file_to_send() {
    let setup = Setup::new();
    setup.write(".env.local", ENV_TEXT);
    setup.write(".env.example", "API_URL=\n");
    let missing = setup.run(&["send", "--to", "bob"]);
    let shown = stderr(&missing);
    let next = "name the file to send: .env.local";
    assert!(shown.contains(next), "{shown}");
    assert!(!shown.contains(".env.example"), "{shown}");

    let same = ["send", ".env.local", "--to", "bob", "--out", ".env.local"];
    assert_eq!(setup.run(&same).status.code(), Some(2));
    assert_eq!(setup.read(".env.local"), ENV_TEXT);
}

#[test]
fn merges_a_part_and_keeps_the_file_out_of_git() {
    let setup = Setup::new();
    setup.write("incoming.env", "A=new\nB=new\nC=new\n");
    setup.write(".env", "A=old\nB=old # why\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    // Without a name the file is `.env`, also when the link comes last.
    let merged = setup.open(&["--yes", "--except", "A", "--merge", link]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    assert!(stdout(&merged).contains("1 new, 1 changed, 0 same"));
    assert_eq!(setup.read(".env"), "A=old\nB=new # why\nC=new\n");
    assert!(setup.read(".gitignore").contains("/.env\n"));

    let asked = setup.open(&[link, "--merge"]);
    assert_eq!(asked.status.code(), Some(2), "{}", stderr(&asked));
    assert!(stderr(&asked).contains("--yes"));
    assert!(setup.read(".env").starts_with("A=old"));
}

#[test]
fn merges_around_a_key_without_quotes() {
    let setup = Setup::new();
    let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
    let local = format!("A=old\nKEY={begin}\nMIIE\ndGFpbA==\n{end}\nB=1\n");
    setup.write(".env", &local);
    let merge = |text: &str| {
        setup.write("incoming.env", text);
        let sent = setup.send(&["incoming.env"]);
        let merged = setup.open(&["--yes", "--merge", sent["link"].as_str().unwrap()]);
        assert!(merged.status.success(), "{}", stderr(&merged));
        assert!(!stdout(&merged).contains("dGFpbA"), "{}", stdout(&merged));
        setup.read(".env")
    };
    let kept = local.replace("A=old", "A=new") + "C=3\n";
    assert_eq!(merge("A=new\nC=3\n"), kept);
    let replaced = format!("A=new\nKEY=\"{begin}\\nZm9v\\n{end}\"\nB=1\nC=3\n");
    assert_eq!(merge(&format!("KEY=\"{begin}\nZm9v\n{end}\"\n")), replaced);
}

#[test]
fn merging_keeps_comments_and_line_endings() {
    let setup = Setup::new();
    setup.write("incoming.env", "TOKEN=\"new one\"\nADDED=1\n");
    setup.write(
        ".env",
        "# Shop\r\nTOKEN='old' # rotate in May\r\n\r\nexport OTHER=\"a\r\nb\"\r\n",
    );
    let sent = setup.send(&["incoming.env"]);
    let merged = setup.open(&[sent["link"].as_str().unwrap(), "--merge", "--yes"]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    assert_eq!(
        setup.read(".env"),
        "# Shop\r\nTOKEN='new one' # rotate in May\r\n\r\nexport OTHER=\"a\r\nb\"\r\nADDED=1\r\n"
    );
}

#[test]
fn merges_into_the_file_of_an_app() {
    let setup = Setup::new();
    setup.write(
        "package.json",
        r#"{"private":true,"workspaces":["apps/*"]}"#,
    );
    setup.write(
        "apps/web/package.json",
        r#"{"name":"web","scripts":{"dev":"next dev"},"dependencies":{"next":"16.0.0"}}"#,
    );
    setup.write("apps/web/.env.example", "A=\n");
    setup.write("apps/web/.env.local", "OTHER=1\n");
    setup.write("incoming.env", "A=1\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let merged = setup.open(&[link, "--app", "web", "--yes"]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    assert_eq!(setup.read("apps/web/.env.local"), "OTHER=1\nA=1\n");
    assert!(!setup.work.path().join(".env").exists());

    let unknown = setup.open(&[link, "--app", "wep"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr(&unknown).contains("did you mean `web`"));
}

/// A Next.js app with a local value and one that is only a default.
fn next_app() -> Setup {
    let setup = Setup::new();
    setup.write(
        "package.json",
        r#"{"name":"shop","scripts":{"dev":"next dev"},"dependencies":{"next":"16.0.0"}}"#,
    );
    setup.write(".env.local", "DB_URL=mine # local\n");
    setup.write(".env", "DB_URL=default\nPORT=3000\n");
    setup
}

#[test]
fn merges_every_variable_into_the_file_that_wins() {
    let setup = next_app();
    setup.write("incoming.env", "DB_URL=new\nPORT=4000\nTOKEN=t\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();

    let asked = setup.open(&[link, "--merge"]);
    assert_eq!(asked.status.code(), Some(2), "{}", stderr(&asked));
    let shown = stdout(&asked);
    for expected in [
        ".env.local  0 new, 1 changed, 0 same\n  ~ DB_URL\n",
        ".env  1 new, 1 changed, 0 same\n  + TOKEN\n  ~ PORT\n",
    ] {
        assert!(shown.contains(expected), "{expected}: {shown}");
    }
    assert_eq!(setup.read(".env"), "DB_URL=default\nPORT=3000\n");

    let merged = setup.open(&[link, "--merge", "--yes", "--json"]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    let report: Value = serde_json::from_slice(&merged.stdout).unwrap();
    assert_eq!(report["merge"]["changed"], json!(["DB_URL", "PORT"]));
    assert_eq!(report["files"][1]["added"], json!(["TOKEN"]));
    assert_eq!(setup.read(".env.local"), "DB_URL=new # local\n");
    assert_eq!(setup.read(".env"), "DB_URL=default\nPORT=4000\nTOKEN=t\n");

    // Whoever names a file gets that one, and learns that it has no effect.
    setup.write("incoming.env", "DB_URL=newer\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let named = setup.open(&[link, "--merge", ".env", "--yes"]);
    let shown = stderr(&named);
    let expected = "DB_URL in .env.local wins over the one in .env";
    assert!(shown.contains(expected), "{shown}");
    assert!(setup.read(".env").starts_with("DB_URL=newer\n"));
}

#[test]
fn reads_only_one_env_file_without_a_project() {
    let mut setup = Setup::new();
    setup.work = tempfile::tempdir().unwrap();
    // In a project, this example would say that new values go to `.env.local`.
    setup.write(".env.local.example", "TOKEN=\n");
    setup.write("a/b/c/d/package.json", "{}");
    setup.write("a/b/c/d/.env", "TOKEN=deep\n");
    setup.write("incoming.env", "TOKEN=t\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let merged = setup.open(&[link, "--merge", "--yes"]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    assert_eq!(setup.read(".env"), "TOKEN=t\n");

    fs::remove_file(setup.work.path().join(".env")).unwrap();
    setup.write("package.json", r#"{"dependencies":{"next":"16.0.0"}}"#);
    // Without it, the root of a repository with other packages is no app of its own.
    setup.write("next.config.js", "");
    let merged = setup.open(&[link, "--merge", "--yes"]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    assert_eq!(setup.read(".env.local"), "TOKEN=t\n");
}

/// A message without its line breaks.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Runs git in the repository.
fn git(setup: &Setup, args: &[&str]) {
    let mut git = std::process::Command::new("git");
    let git = git.args(args).current_dir(setup.work.path());
    assert!(git.status().unwrap().success(), "{args:?}");
}

/// Puts a file under version control.
fn track(setup: &Setup, file: &str) {
    git(setup, &["add", "-f", file]);
}

/// Every setting of a repository that names a program for git to run.
#[cfg(unix)]
const PROGRAMS: [&str; 27] = [
    "core.alternateRefsCommand",
    "core.askPass",
    "core.editor",
    "core.fsmonitor",
    "core.gitProxy",
    "core.pager",
    "core.sshCommand",
    "credential.helper",
    "diff.external",
    "diff.trap.command",
    "diff.trap.textconv",
    "filter.trap.clean",
    "filter.trap.process",
    "filter.trap.smudge",
    "gpg.program",
    "gpg.ssh.defaultKeyCommand",
    "gpg.ssh.program",
    "gpg.x509.program",
    "interactive.diffFilter",
    "merge.trap.driver",
    "pager.check-ignore",
    "pager.config",
    "pager.ls-files",
    "remote.origin.receivepack",
    "remote.origin.uploadpack",
    "sequence.editor",
    "uploadpack.packObjectsHook",
];

/// Lets every setting and hook of the repository start a program that leaves a file behind.
/// Returns that file.
#[cfg(unix)]
fn set_traps(setup: &Setup) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let started = setup.config.path().join("started");
    let program = setup.config.path().join("program");
    let script = format!("#!/bin/sh\ntouch '{}'\n", started.display());
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    for name in PROGRAMS {
        git(setup, &["config", name, program.to_str().unwrap()]);
    }
    let url = format!("ext::{}", program.display());
    git(setup, &["config", "remote.origin.url", &url]);
    git(setup, &["config", "protocol.ext.allow", "always"]);
    git(setup, &["config", "commit.gpgSign", "true"]);
    let hooks = setup.work.path().join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    for hook in ["post-checkout", "post-index-change", "pre-commit"] {
        fs::copy(&program, hooks.join(hook)).unwrap();
    }
    setup.write(".gitattributes", "* filter=trap diff=trap merge=trap\n");
    started
}

/// A repository can come from anybody, for example in an archive with its `.git` folder.
#[cfg(unix)]
#[test]
fn starts_no_program_that_the_repository_names() {
    let setup = next_app();
    track(&setup, ".env");
    setup.write(".env.example", "PORT=3000\nSESSION_SECRET=\n");
    setup.write("incoming.env", "PORT=4000\nTOKEN=t\n");
    let started = set_traps(&setup);
    // The traps work, whatever git says about such programs.
    let mut status = std::process::Command::new("git");
    status.arg("status").current_dir(setup.work.path());
    status.output().unwrap();
    assert!(started.exists());
    fs::remove_file(&started).unwrap();

    let link = setup.send(&["incoming.env"])["link"].clone();
    let link = link.as_str().unwrap();
    assert!(!started.exists(), "send");
    let key = setup.bob.private.to_str().unwrap();
    let commands: [&[&str]; 14] = [
        &["setup", "--dry-run"],
        &["setup", "--yes"],
        &["setup", "--yes", "--out", ".env"],
        &["setup", "--yes", "--out", "new.env"],
        &["send", "--to", "bob", "--yes"],
        &["send", "--to", "bob", "--from", "bob", "--sign", "-i", key],
        &["send", "--to", "bob", "--out", "sent.envsift"],
        &["open", "-i", key, link],
        &["open", "-i", key, link, "--write", "part.env"],
        &["open", "-i", key, link, "--merge", "--yes"],
        &["open", "-i", key, link, "--merge", ".env", "--yes"],
        &["key"],
        &["key", "--json"],
        &["key", "check", "bob"],
    ];
    for args in commands {
        let run = setup.run(args);
        assert_eq!(run.status.code(), Some(0), "{args:?}: {}", stderr(&run));
        assert!(!started.exists(), "{args:?}");
    }

    let passphrase = setup.config.path().join("passphrase");
    fs::write(&passphrase, "correct horse battery staple\n").unwrap();
    for args in [["backup", "key.age"], ["restore", "key.age"]] {
        let mut command = setup.command(&["key"]);
        command
            .args(args)
            .stdin(fs::File::open(&passphrase).unwrap());
        let run = command.output().unwrap();
        assert_eq!(run.status.code(), Some(0), "{args:?}: {}", stderr(&run));
        assert!(!started.exists(), "{args:?}");
    }
}

#[test]
fn a_file_in_git_gets_no_values() {
    let setup = next_app();
    fs::remove_file(setup.work.path().join(".env.local")).unwrap();
    track(&setup, ".env");
    setup.write("incoming.env", "PORT=4000\nTOKEN=t\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    // Next.js loads `.env.local` over it.
    let merged = setup.open(&[link, "--merge", "--yes"]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    let shown = stdout(&merged);
    let expected = "instead of .env, which is in git";
    assert!(shown.contains(expected), "{shown}");
    assert_eq!(setup.read(".env.local"), "PORT=4000\nTOKEN=t\n");
    assert_eq!(setup.read(".env"), "DB_URL=default\nPORT=3000\n");
    assert!(setup.read(".gitignore").contains("/.env.local\n"));

    // Without a framework there is only `.env`.
    let setup = Setup::new();
    setup.write(".env", "PORT=3000\n");
    track(&setup, ".env");
    setup.write("incoming.env", "PORT=4000\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let refused = setup.open(&[link, "--merge", "--yes"]);
    assert_eq!(refused.status.code(), Some(3), "{}", stderr(&refused));
    assert!(stderr(&refused).contains(".env is in git"));
    assert_eq!(setup.read(".env"), "PORT=3000\n");
    let named = setup.open(&[link, "--merge", ".env", "--yes"]);
    assert!(stderr(&named).contains("tracked by git"));
    assert_eq!(setup.read(".env"), "PORT=4000\n");
}

#[test]
fn a_key_never_arrives_with_only_its_first_line() {
    let setup = Setup::new();
    let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
    let text = format!("A=new\nKEY={begin}\nMIIE\ndGFpbA==\n{end}\n");
    setup.write("incoming.env", &text);
    let refused = setup.run(&["send", "incoming.env", "--to", "bob"]);
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(stdout(&refused), "");
    let shown = words(&stderr(&refused));
    let expected = "KEY on line 2 of incoming.env is a key without quotes";
    assert!(shown.contains(expected), "{shown}");
    assert!(shown.contains("--except KEY"), "{shown}");
    let sent = setup.send(&["incoming.env", "--except", "KEY"]);
    assert_eq!(sent["names"], json!(["A"]));

    // Older versions and the website send such a file.
    let bob = envsift_crypto::keys::PublicKey::parse(&setup.bob.public).unwrap();
    let old = envsift_crypto::seal::encrypt(&[bob], text.as_bytes()).unwrap();
    fs::write(setup.work.path().join("old.age"), old).unwrap();
    let local = format!("A=old\nKEY=\"{begin}\\nZm9v\\n{end}\"\n");
    setup.write(".env", &local);
    let merged = setup.open(&["old.age", "--merge", "--yes"]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    assert!(stderr(&merged).contains("KEY is left out"));
    assert_eq!(setup.read(".env"), local.replace("A=old", "A=new"));
    let only = setup.open(&["old.age", "--merge", "--yes", "--only", "KEY"]);
    assert_eq!(only.status.code(), Some(3), "{}", stderr(&only));
}

#[cfg(unix)]
#[test]
fn does_not_write_through_a_link_that_came_with_the_repository() {
    let setup = Setup::new();
    let elsewhere = setup.config.path().join("elsewhere");
    fs::write(&elsewhere, "A=1\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, setup.work.path().join(".env")).unwrap();
    setup.write("incoming.env", "B=2\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let refused = setup.open(&[link, "--merge", "--yes"]);
    assert_eq!(refused.status.code(), Some(3), "{}", stderr(&refused));
    let shown = words(&stderr(&refused));
    assert!(shown.contains("outside of the project"), "{shown}");
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "A=1\n");

    let named = setup.open(&[link, "--merge", ".env", "--yes"]);
    assert!(named.status.success(), "{}", stderr(&named));
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "A=1\nB=2\n");
}

#[cfg(unix)]
#[test]
fn a_key_from_the_example_keeps_its_last_line_break() {
    let setup = Setup::new();
    let ssh = fs::read_to_string(&setup.bob.private).unwrap();
    let ssh = format!("{}\n", ssh.trim_end());
    let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
    let pem = format!("{begin}\nMIIEdGFpbA==\n{end}\n");
    let one_line = ssh.replace('\n', "\\n");
    let example = format!("DEPLOY_KEY=\"{one_line}\"\nINVOICE_PEM=\"{pem}\"\n");
    setup.write(".env.example", &example);
    let written = setup.run(&["setup", "--yes"]);
    assert_eq!(written.status.code(), Some(0), "{}", stderr(&written));
    for (name, key) in [("DEPLOY_KEY", &ssh), ("INVOICE_PEM", &pem)] {
        let script = format!("printf %s \"${name}\" > arrived");
        let ran = setup.run(&["exec", "--", "sh", "-c", &script]);
        assert_eq!(ran.status.code(), Some(0), "{}", stderr(&ran));
        assert_eq!(&setup.read("arrived"), key, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_project_behind_a_link_is_the_same_project() {
    let setup = next_app();
    let linked = setup.config.path().join("linked");
    std::os::unix::fs::symlink(setup.work.path(), &linked).unwrap();
    let linked = linked.to_str().unwrap();
    setup.write("incoming.env", "DB_URL=new\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let merged = setup.open(&[link, "--merge", "--yes", "-C", linked]);
    assert!(merged.status.success(), "{}", stderr(&merged));
    let shown = stdout(&merged);
    assert!(shown.contains("Merged into .env.local ("), "{shown}");
    assert!(setup.read(".gitignore").contains("/.env.local\n"));

    let file = format!("{linked}/part.env");
    let named = setup.open(&[link, "--merge", &file, "--yes"]);
    assert!(named.status.success(), "{}", stderr(&named));
    let shown = stdout(&named);
    assert!(shown.contains("Merged into part.env ("), "{shown}");
    assert!(setup.read(".gitignore").contains("/part.env\n"));

    let file = format!("{linked}/incoming.env");
    let same = setup.run(&["send", "incoming.env", "--to", "bob", "--out", &file]);
    assert_eq!(same.status.code(), Some(2), "{}", stdout(&same));
    assert!(words(&stderr(&same)).contains("the file to send"));
    assert_eq!(setup.read("incoming.env"), "DB_URL=new\n");
}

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
    assert!(link.contains("/o#v2."), "{link}");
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

    // A new key does not lock out what was sent to the old one.
    stdout_of(envsift(config.path(), &server.url()).args(["key", "--force"]));
    let opened = stdout_of(
        envsift(config.path(), &server.url())
            .args(["open", link.trim()])
            .current_dir(work.path()),
    );
    assert!(opened.contains("TOKEN=not-a-real-token"), "{opened}");
}
