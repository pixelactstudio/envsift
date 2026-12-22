//! The questions of `envsift send`, `envsift open` and `envsift key` in a real terminal, and that
//! an agent gets no answer from the commands that handle a private key.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod terminal;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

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
    let sure = "Nobody signed this. Replace your value of DB_URL?";
    let merge = [("Merge into .env?", "\r"), (sure, "\r")];
    let (code, screen) = open(&setup, &[link, "--merge"], &merge);
    assert_eq!(code, Some(0), "{screen}");
    assert!(setup.read(".env").starts_with("DB_URL=old # mine\n"));
    let merge = [("Merge into .env?", "\r"), (sure, "y\r")];
    let (code, screen) = open(&setup, &[link, "--merge"], &merge);
    assert_eq!(code, Some(0), "{screen}");
    assert!(setup.read(".env").starts_with("DB_URL=new # mine\n"));

    setup.write("other.env", old);
    let choose = [
        ("Merge into other.env?", "Choose\r"),
        ("space: pick", "DB_URL"),
        ("DB_URL", " \r"),
        (sure, "y\r"),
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
    let mut git = Command::new("git");
    let git = git.args(["add", ".env"]).current_dir(setup.work.path());
    assert!(git.status().unwrap().success());
    let question = "TOKEN would be committed. Write there anyway?";
    let (code, screen) = open(&setup, &[link, "--merge"], &[(question, "\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains("Nothing written."), "{screen}");
    assert_eq!(setup.read(".env"), "TOKEN=old\n");
    let yes = [
        (question, "y\r"),
        ("Merge into .env?", "\r"),
        ("Replace your value of TOKEN?", "y\r"),
    ];
    let (code, screen) = open(&setup, &[link, "--merge"], &yes);
    assert_eq!(code, Some(0), "{screen}");
    assert_eq!(setup.read(".env"), "TOKEN=not-a-real-token\n");

    // A link to a file of the person.
    let shared = setup.config.path().join("shared.env");
    fs::write(&shared, "").unwrap();
    fs::remove_file(&env).unwrap();
    let mut git = Command::new("git");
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

/// A command that gets another one as its last arguments, with the same surroundings.
fn around(inner: &Command, words: &[&str]) -> Command {
    let mut outer = Command::new(words[0]);
    outer
        .args(&words[1..])
        .arg(inner.get_program())
        .args(inner.get_args())
        .current_dir(inner.get_current_dir().unwrap());
    for (name, value) in inner.get_envs() {
        match value {
            Some(value) => outer.env(name, value),
            None => outer.env_remove(name),
        };
    }
    outer
}

#[test]
fn the_terminal_is_normal_after_the_question_for_a_link() {
    let setup = Setup::new();
    setup.write(".env", VALUES);
    let link = setup.send(&[])["link"].as_str().unwrap().to_owned();
    let key = setup.bob.private.to_str().unwrap();
    let open = setup.command(&["open", "-i", key, "--write", "written.env"]);
    let script = "\"$0\" \"$@\" > log; echo \"code $?\"; stty -a";
    let run = |typed: &str| {
        let shell = around(&open, &["sh", "-c", script]);
        let run = terminal::in_terminal(&shell, &[("Paste the link", typed)]);
        let screen = stdout(&run);
        assert!(screen.contains(" icanon"), "{screen}");
        assert!(!screen.contains("-echo "), "{screen}");
        assert!(screen.contains("\u{1b}[?2004l"), "{screen}");
        screen
    };
    // Ctrl-Z does nothing, as in every other question. Ctrl-C stops.
    let stopped = run("\u{1a}\u{3}");
    assert!(stopped.contains("code 3"), "{stopped}");
    assert!(!setup.work.path().join("written.env").exists());
    let written = run(&format!("{link}\r"));
    assert!(written.contains("code 0"), "{written}");
    assert_eq!(setup.read("written.env"), VALUES);
    assert!(setup.read("log").contains("written.env"));
}

/// An env file that makes a link longer than a line that a terminal reads itself.
fn long_values() -> String {
    let mut state = 7_u64;
    let mut word = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        format!("{state:016x}")
    };
    let lines = (0..200).map(|at| format!("V{at}={}{}{}\n", word(), word(), word()));
    lines.collect()
}

#[test]
fn a_long_link_becomes_a_file_or_is_pasted() {
    let setup = Setup::new();
    setup.write(".env", &long_values());
    let args = ["send", "--to", "bob"];
    let all = ("Which variables do you want to send?", "\r");
    let question = "too many for some chats";
    let (code, screen) = in_terminal(&setup, &args, &[all, (question, "\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(!screen.contains("/o#v2."), "{screen}");
    let opened = setup.open(&["env.envsift"]);
    assert_eq!(stdout(&opened), long_values());

    let link = setup.send(&[])["link"].as_str().unwrap().to_owned();
    assert!(link.len() > 5000, "{}", link.len());
    let place = "What do you want to do with 200 variables?";
    let paste = format!("\u{1b}[200~{link}\n\u{1b}[201~");
    let shown = format!("{} characters", link.len() + 1);
    let steps = [
        ("Paste the link", paste.as_str()),
        (shown.as_str(), "\r"),
        (place, "Show\r"),
    ];
    let (code, screen) = open(&setup, &[], &steps);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains("V199="), "{screen}");
    assert!(
        !screen.contains("/o#v2."),
        "the link stays hidden: {screen}"
    );

    // What is typed shows up, also after a correction.
    let steps = [
        ("Paste the link", "env.envsifz"),
        ("env.envsifz", "\u{7f}t"),
        ("env.envsift", "\r"),
        (place, "Stop\r"),
    ];
    let (code, screen) = open(&setup, &[], &steps);
    assert_eq!(code, Some(0), "{screen}");

    // A terminal that does not mark a paste, and a chat that broke the link.
    let (start, end) = link.split_at(3000);
    let typed = format!("{start}\r{end}\r");
    let steps = [("Paste the link", typed.as_str()), (place, "Stop\r")];
    let (code, screen) = open(&setup, &[], &steps);
    assert_eq!(code, Some(0), "{screen}");
    let (code, screen) = open(&setup, &[], &[("Paste the link", "\u{3}")]);
    assert_eq!(code, Some(3), "{screen}");
}

#[test]
fn the_ssh_agent_signs() {
    let mut setup = Setup::new();
    setup.write(".env", VALUES);
    let alice = common::ed25519_key(1, setup.config.path(), "alice");
    fs::set_permissions(&alice.private, fs::Permissions::from_mode(0o600)).unwrap();
    let _alice = common::mock_user(&mut setup.server, "alice", &[&alice.public]);
    let command = setup.command(&["send", "--to", "bob", "--json", "--from", "alice"]);
    // The agent ends with the command that it starts.
    let script = "ssh-add -q \"$0\" && exec \"$@\"";
    let key = alice.private.to_str().unwrap();
    let mut agent = around(&command, &["ssh-agent", "sh", "-c", script, key]);
    let sent = agent.output().unwrap();
    assert!(sent.status.success(), "{}", stderr(&sent));
    let report: serde_json::Value = serde_json::from_slice(&sent.stdout).unwrap();
    assert_eq!(report["signed"], true, "{}", stderr(&sent));
    let opened = setup.open(&[report["link"].as_str().unwrap()]);
    assert!(stderr(&opened).contains("Signed by alice"));
}

#[test]
fn a_first_key_is_only_made_for_those_who_need_it() {
    let setup = Setup::new();
    let identity = setup.config.path().join("identity.txt");
    fs::create_dir(setup.config.path().join(".ssh")).unwrap();
    common::ed25519_key(1, &setup.config.path().join(".ssh"), "id_ed25519");
    let question = "Make a separate key for secrets anyway?";
    let (code, screen) = in_terminal(&setup, &["key"], &[(question, "\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(screen.contains("envsift key check"), "{screen}");
    assert!(!identity.exists());
    let (code, screen) = in_terminal(&setup, &["key"], &[(question, "y\r")]);
    assert_eq!(code, Some(0), "{screen}");
    assert!(identity.exists());
    // Now there is nothing left to ask.
    let (code, screen) = in_terminal(&setup, &["key"], &[]);
    assert_eq!(code, Some(0), "{screen}");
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
