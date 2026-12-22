//! The questions of `envsift send`, `envsift open` and `envsift key` in a real terminal, and that
//! an agent gets no answer from the commands that handle a private key.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod terminal;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use common::{Setup, stderr, stdout};

const VALUES: &str = "API_URL=https://api.example.test\nDB_URL=postgres://localhost/app\n\
                      TOKEN=not-a-real-token\n";

/// Runs `envsift` in a terminal. Returns the exit code and what the screen showed.
fn in_terminal(setup: &Setup, args: &[&str], steps: &[(&str, &str)]) -> (Option<i32>, String) {
    let run = terminal::in_terminal(&setup.command(args), steps);
    (run.status.code(), stdout(&run))
}

/// The same for `envsift open` with the key of bob.
fn open(setup: &Setup, args: &[&str], steps: &[(&str, &str)]) -> (Option<i32>, String) {
    let key = setup.bob.private.to_str().unwrap();
    in_terminal(setup, &[&["open", "-i", key][..], args].concat(), steps)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn send_asks_which_variables_go_out() {
    let setup = Setup::new();
    setup.write(".env", VALUES);
    let question = "Which variables do you want to send?";
    let args = ["send", "--to", "bob"];
    let sent = |steps: &[(&str, &str)]| {
        let (code, screen) = in_terminal(&setup, &args, steps);
        assert_eq!(code, Some(0), "{screen}");
        assert!(!screen.contains("not-a-real-token"), "{screen}");
        assert!(screen.contains("API_URL, DB_URL, TOKEN"), "{screen}");
        // The question before it ends with codes that show the cursor again. A code or a line
        // break inside the link would keep it from opening.
        let start = screen.find("https://envsift.damnlabs.com/o#v2.")?;
        let link = screen[start..].split_whitespace().next()?;
        Some(stdout(&setup.open(&[link, "--print"])))
    };
    let whole = sent(&[(question, "\r")]);
    assert_eq!(whole.as_deref(), Some(VALUES));
    let picked = sent(&[
        (question, "Choose\r"),
        ("space: pick", "DB_URL"),
        ("DB_URL", " \r"),
    ]);
    assert_eq!(picked.as_deref(), Some("DB_URL=postgres://localhost/app\n"));
    assert_eq!(sent(&[(question, "Stop\r")]), None);
}

#[test]
fn open_asks_where_the_values_go() {
    let setup = Setup::new();
    setup.write("incoming.env", "DB_URL=new\nTOKEN=not-a-real-token\n");
    let old = "DB_URL=old # mine\nLOCAL=1\n";
    setup.write(".env", old);
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let question = "What do you want to do with 2 variables?";

    let (code, screen) = open(&setup, &[link], &[(question, "Show\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains("TOKEN=not-a-real-token"), "{screen}");
    let (code, screen) = open(&setup, &[link], &[(question, "Stop\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains("Nothing written."), "{screen}");
    let stop = [(question, "\r"), ("Merge into .env?", "Stop\r")];
    let (code, screen) = open(&setup, &[link], &stop);
    assert_eq!(code, Some(0), "{screen}");
    assert_eq!(setup.read(".env"), old);

    let only_new = [(question, "\r"), ("Merge into .env?", "Only\r")];
    let (code, screen) = open(&setup, &[link], &only_new);
    assert_eq!(code, Some(0), "{screen}");
    for expected in ["1 new, 1 changed, 0 same", "+ TOKEN", "~ DB_URL"] {
        assert!(screen.contains(expected), "{expected}: {screen}");
    }
    assert!(!screen.contains("not-a-real-token"), "{screen}");
    assert_eq!(setup.read(".env"), format!("{old}TOKEN=not-a-real-token\n"));
    assert_eq!(mode(&setup.work.path().join(".env")), 0o600);
    assert!(setup.read(".gitignore").contains("/.env\n"));

    // What is left is one change, and `--merge` goes straight to it.
    let merge = [("Merge into .env?", "\r")];
    let (code, screen) = open(&setup, &[link, "--merge"], &merge);
    assert_eq!(code, Some(0), "{screen}");
    assert!(setup.read(".env").starts_with("DB_URL=new # mine\n"));

    setup.write("other.env", old);
    let choose = [
        ("Merge into other.env?", "Choose\r"),
        ("space: pick", "DB_URL"),
        ("DB_URL", " \r"),
    ];
    let (code, screen) = open(&setup, &[link, "--merge", "other.env"], &choose);
    assert_eq!(code, Some(0), "{screen}");
    assert_eq!(setup.read("other.env"), "DB_URL=new # mine\nLOCAL=1\n");
}

#[test]
fn open_asks_before_it_writes_where_others_can_read_or_choose() {
    let setup = Setup::new();
    setup.write("incoming.env", "TOKEN=not-a-real-token\n");
    let sent = setup.send(&["incoming.env"]);
    let link = sent["link"].as_str().unwrap();
    let env = setup.work.path().join(".env");

    // A file in git.
    setup.write(".env", "TOKEN=old\n");
    let mut git = std::process::Command::new("git");
    let git = git.args(["add", ".env"]).current_dir(setup.work.path());
    assert!(git.status().unwrap().success());
    let question = "TOKEN would be committed. Write there anyway?";
    let (code, screen) = open(&setup, &[link, "--merge"], &[(question, "\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains("Nothing written."), "{screen}");
    assert_eq!(setup.read(".env"), "TOKEN=old\n");
    let yes = [(question, "y\r"), ("Merge into .env?", "\r")];
    let (code, screen) = open(&setup, &[link, "--merge"], &yes);
    assert_eq!(code, Some(0), "{screen}");
    assert_eq!(setup.read(".env"), "TOKEN=not-a-real-token\n");

    // A link to a file of the person.
    let shared = setup.config.path().join("shared.env");
    fs::write(&shared, "").unwrap();
    fs::remove_file(&env).unwrap();
    let mut git = std::process::Command::new("git");
    let git = git.args(["rm", "-qf", "--cached", ".env"]);
    assert!(
        git.current_dir(setup.work.path())
            .status()
            .unwrap()
            .success()
    );
    std::os::unix::fs::symlink(&shared, &env).unwrap();
    let (merge, question) = ("Merge into .env?", "make that link?");
    let no = [(merge, "\r"), (question, "\r")];
    let (code, screen) = open(&setup, &[link, "--merge"], &no);
    assert_eq!(code, Some(3), "{screen}");
    assert_eq!(fs::read_to_string(&shared).unwrap(), "");
    let yes = [(merge, "\r"), (question, "y\r")];
    let (code, screen) = open(&setup, &[link, "--merge"], &yes);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains("shared.env"), "{screen}");
    let text = fs::read_to_string(&shared).unwrap();
    assert_eq!(text, "TOKEN=not-a-real-token\n");
}

#[test]
fn a_backup_needs_the_same_passphrase_twice() {
    let old = Setup::new();
    let new = Setup::new();
    let public = stdout(&old.run(&["key", "--json"]));
    let public: serde_json::Value = serde_json::from_str(&public).unwrap();
    let public = public["publicKey"].as_str().unwrap();
    let file = old.work.path().join("key.age");
    let backup = ["key", "backup", "key.age"];
    let (first, second) = ("Passphrase for the backup", "The same passphrase again");

    let typo = [
        (first, "correct horse battery\r"),
        (second, "correct horse\r"),
    ];
    let (code, screen) = in_terminal(&old, &backup, &typo);
    assert_eq!(code, Some(2), "{screen}");
    assert!(
        screen.contains("the passphrases are not the same"),
        "{screen}"
    );
    assert!(!file.exists());

    let same = [
        (first, "correct horse battery\r"),
        (second, "correct horse battery\r"),
    ];
    let (code, screen) = in_terminal(&old, &backup, &same);
    assert_eq!(code, Some(0), "{screen}");
    assert!(!screen.contains("correct horse"), "{screen}");
    assert_eq!(mode(&file), 0o600);
    // No question for a file that is there already.
    let (code, screen) = in_terminal(&old, &backup, &[]);
    assert_eq!(code, Some(2), "{screen}");
    assert!(screen.contains("key.age exists already"), "{screen}");

    let restore = ["key", "restore", file.to_str().unwrap()];
    let identity = new.config.path().join("identity.txt");
    let ask = "Passphrase of the backup:";
    let (code, screen) = in_terminal(&new, &restore, &[(ask, "correct horse\r")]);
    assert_eq!(code, Some(3), "{screen}");
    assert!(screen.contains("wrong passphrase"), "{screen}");
    assert!(!identity.exists());
    let (code, screen) = in_terminal(&new, &restore, &[(ask, "correct horse battery\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains(public), "{screen}");
    assert!(!screen.contains("correct horse"), "{screen}");
    assert_eq!(mode(&identity), 0o600);
}

#[test]
fn a_passphrase_that_envsift_makes_opens_the_backup() {
    let old = Setup::new();
    let new = Setup::new();
    old.run(&["key"]);
    let backup = ["key", "backup", "key.age"];
    let (code, screen) = in_terminal(&old, &backup, &[("Enter: make one", "\r")]);
    assert_eq!(code, Some(0), "{screen}");
    let passphrase = screen
        .split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
        .find(|word| word.len() == 39 && word.matches('-').count() == 7)
        .expect("a passphrase on the screen");

    let file = old.work.path().join("key.age");
    let restore = ["key", "restore", file.to_str().unwrap()];
    let typed = format!("{passphrase}\r");
    let steps = [("Passphrase of the backup:", typed.as_str())];
    let (code, screen) = in_terminal(&new, &restore, &steps);
    assert_eq!(code, Some(0), "{screen}");
    let key = |setup: &Setup| fs::read_to_string(setup.config.path().join("identity.txt")).unwrap();
    assert_eq!(key(&old), key(&new));
}

/// Runs a command as an agent does, with and without a terminal, and checks that it is refused.
fn refuses_agents(setup: &Setup, args: &[&str]) {
    let mut command = setup.command(args);
    command
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
    let piped = command.output().unwrap();
    let shown = terminal::in_terminal(&command, &[]);
    for (run, text) in [(&piped, stderr(&piped)), (&shown, stdout(&shown))] {
        assert_eq!(run.status.code(), Some(3), "{args:?}: {text}");
        assert!(text.contains("a person has to do this"), "{args:?}: {text}");
    }
    // There is no flag that answers for the person.
    let yes = command.arg("--yes").output().unwrap();
    assert_ne!(yes.status.code(), Some(0), "{args:?}: {}", stderr(&yes));
}

#[test]
fn agents_can_not_back_up_the_key() {
    let setup = Setup::new();
    setup.run(&["key"]);
    refuses_agents(&setup, &["key", "backup", "key.age"]);
    assert!(!setup.work.path().join("key.age").exists());
}

#[test]
fn agents_can_not_restore_a_key() {
    let setup = Setup::new();
    let other = Setup::new();
    for each in [&setup, &other] {
        each.run(&["key"]);
    }
    let identity = setup.config.path().join("identity.txt");
    let before = fs::read_to_string(&identity).unwrap();
    let theirs = other.config.path().join("identity.txt");
    refuses_agents(&setup, &["key", "restore", theirs.to_str().unwrap()]);
    assert_eq!(fs::read_to_string(&identity).unwrap(), before);
}

#[test]
fn agents_can_neither_send_nor_open() {
    let setup = Setup::new();
    setup.write(".env", VALUES);
    let sent = setup.send(&[]);
    refuses_agents(&setup, &["send", "--to", "bob"]);
    let key = setup.bob.private.to_str().unwrap();
    let link = sent["link"].as_str().unwrap();
    refuses_agents(&setup, &["open", "-i", key, link]);
}
