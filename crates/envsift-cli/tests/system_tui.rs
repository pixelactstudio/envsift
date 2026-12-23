//! The terminal app in a real terminal: it opens, does its work, and gives the terminal back in
//! every case.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use broker_common::{Project, assert_hidden, mark_as_agent, secret, shell_line, texts};

const ENVSIFT: &str = env!("CARGO_BIN_EXE_envsift");
/// How long something may take to appear.
const PATIENCE: Duration = Duration::from_secs(30);
/// Opens and leaves the alternate screen, where the app draws.
const ENTER: &str = "\x1b[?1049h";
const LEAVE: &str = "\x1b[?1049l";

/// Starts the app and writes its process id down.
const WITH_PID: [&str; 4] = ["sh", "-c", "echo $$ > ../pid; exec \"$0\"", ENVSIFT];

/// Runs what comes after it, then says whether the terminal is as it was before.
const CHECKED: &str = "stty cols 80 rows 24; before=$(stty -g); \"$@\"; code=$?; \
                       [ \"$before\" = \"$(stty -g)\" ] && echo terminal is back; exit $code";

/// Size of the terminal, as in [`CHECKED`].
const COLUMNS: usize = 80;
const ROWS: usize = 24;

/// A program in a terminal of its own.
struct Session {
    child: Child,
    keyboard: ChildStdin,
    shown: Arc<Mutex<Vec<u8>>>,
}

impl Session {
    fn start(project: &Project, words: &[&str], prepare: impl FnOnce(&mut Command)) -> Self {
        let mut line = vec!["sh", "-c", CHECKED, "sh"];
        line.extend(words);
        // `env` has options for what a program starts with.
        let mut command = project.command("env");
        prepare(&mut command);
        command
            .args(["script", "-qec", &shell_line(&line), "/dev/null"])
            .env("TERM", "xterm-256color")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let keyboard = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let shown = Arc::new(Mutex::new(Vec::new()));
        let copy = Arc::clone(&shown);
        thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(count @ 1..) = output.read(&mut bytes) {
                copy.lock().unwrap().extend_from_slice(&bytes[..count]);
            }
        });
        Self {
            child,
            keyboard,
            shown,
        }
    }

    /// Everything the program wrote.
    fn output(&self) -> String {
        String::from_utf8_lossy(&self.shown.lock().unwrap()).into_owned()
    }

    /// Waits until `text` is on the screen.
    fn expect(&self, text: &str) {
        let start = Instant::now();
        loop {
            let screen = screen(&self.output());
            if screen.contains(text) {
                return;
            }
            assert!(start.elapsed() < PATIENCE, "no `{text}` on:\n{screen}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Presses keys and waits until `text` is on the screen.
    fn press(&mut self, keys: &str, text: &str) {
        self.keyboard.write_all(keys.as_bytes()).unwrap();
        self.keyboard.flush().unwrap();
        self.expect(text);
    }

    /// Waits for the end. Returns the exit code and everything that was written.
    fn end(mut self) -> (Option<i32>, String) {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > PATIENCE {
                self.child.kill().unwrap();
                panic!("still running:\n{}", screen(&self.output()));
            }
            thread::sleep(Duration::from_millis(20));
        };
        // The last bytes may still be on their way.
        thread::sleep(Duration::from_millis(200));
        (status.code(), self.output())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // After a failed check the app would stay. Without its terminal it ends.
        let _killed = self.child.kill();
        let _ended = self.child.wait();
    }
}

/// What a terminal shows after `output`: enough of one for this app, which moves the cursor to
/// every place that changes.
fn screen(output: &str) -> String {
    let empty = vec![vec![' '; COLUMNS]; ROWS];
    let mut cells = empty.clone();
    let (mut row, mut column) = (0, 0);
    // The app draws on a second screen. The first one comes back with its text and its cursor.
    let mut other = (empty.clone(), 0, 0);
    let mut chars = output.chars();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    let mut code = String::new();
                    let last = chars.find(|c| {
                        let is_last = ('@'..='~').contains(c);
                        if !is_last {
                            code.push(*c);
                        }
                        is_last
                    });
                    if last == Some('H') {
                        let mut place = code.split(';').map(|it| it.parse().unwrap_or(1) - 1);
                        row = place.next().unwrap_or(0);
                        column = place.next().unwrap_or(0);
                    } else if last == Some('J') {
                        cells.clone_from(&empty);
                    } else if code == "?1049" {
                        let this = (cells, row, column);
                        (cells, row, column) = std::mem::replace(&mut other, this);
                        if last == Some('h') {
                            cells.clone_from(&empty);
                        }
                    }
                }
                // The title of the window.
                Some(']') => drop(chars.find(|c| *c == '\x07')),
                _ => {}
            },
            '\r' => column = 0,
            '\n' if row + 1 == ROWS => {
                cells.remove(0);
                cells.push(vec![' '; COLUMNS]);
            }
            '\n' => row += 1,
            '\x07' => {}
            c => {
                if let Some(cell) = cells.get_mut(row).and_then(|row| row.get_mut(column)) {
                    *cell = c;
                }
                column += 1;
            }
        }
    }
    let rows = cells.into_iter().map(|row| row.into_iter().collect());
    rows.collect::<Vec<String>>().join("\n")
}

fn wait_until(is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < PATIENCE, "nothing happened");
        thread::sleep(Duration::from_millis(50));
    }
}

fn project() -> (Project, String) {
    let project = Project::empty();
    let token = secret("token", 32);
    project.write(".env", &format!("API_TOKEN={token}\nPORT=3000\n"));
    project.write(".env.example", "API_TOKEN=\n");
    project.write(
        "src/app.js",
        "start(process.env.API_TOKEN, process.env.PORT)\n",
    );
    (project, token)
}

fn assert_restored(shown: &str) {
    assert!(shown.contains("terminal is back"), "{shown}");
    let (_, after) = shown.rsplit_once(LEAVE).expect(shown);
    // Mouse, paste and focus reports are off, and nothing is drawn any more.
    for on in ["\x1b[?1000h", "\x1b[?1004h", "\x1b[?2004h", ENTER] {
        assert!(!after.contains(on), "{shown}");
    }
}

#[test]
fn opens_without_a_command_and_quits() {
    let (project, token) = project();
    let mut session = Session::start(&project, &[ENVSIFT], |_| {});
    session.expect("Needs attention");
    session.expect("not in .env.example");
    session.press("2", "2 names");
    session.press("/port\r", "1 of 2");
    session.press("\x1b", "2 names");
    session.press("/api\r", "1 of 2");
    // Only the value that was asked for, and only when it was.
    assert_hidden(&session.output(), &[&token]);
    session.press("r", &token);
    session.keyboard.write_all(b"q").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert_restored(&shown);
}

#[test]
fn shows_a_change_before_it_makes_it() {
    let (project, token) = project();
    let mut session = Session::start(&project, &[ENVSIFT], |_| {});
    // The lines are known a moment after the problem.
    session.expect("add ↵");
    session.press("\r", "↵ change it");
    session.expect("Add 1 name to .env.example");
    assert_eq!(project.read(".env.example"), "API_TOKEN=\n");
    session.press("\r", "Done: Add 1 name");
    let written = project.read(".env.example");
    assert!(written.starts_with("API_TOKEN=\n"), "{written}");
    assert!(written.ends_with("\nPORT=\n"), "{written}");
    session.keyboard.write_all(b"q").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert_hidden(&shown, &[&token]);
}

#[test]
fn writes_a_value_and_sees_changes_on_disk() {
    let (project, token) = project();
    let mut session = Session::start(&project, &[ENVSIFT, "ui"], |_| {});
    session.press("2", "2 names");
    session.press("/port\r", "1 of 2");
    // The value it has now, to change it.
    session.press("e", "3000");
    session.press("\x154000\r", "Saved `PORT` in .env");
    let written = project.read(".env");
    assert_eq!(written, format!("API_TOKEN={token}\nPORT=4000\n"));
    project.write(".env.local", "FROM_OUTSIDE=1\n");
    session.press("\x1b", "FROM_OUTSIDE");
    session.keyboard.write_all(b"\x03").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert_hidden(&shown, &[&token]);
    assert_restored(&shown);
}

#[test]
fn gives_the_terminal_back_when_it_is_told_to_stop() {
    for signal in ["TERM", "HUP", "INT"] {
        let (project, _) = project();
        let session = Session::start(&project, &WITH_PID, |_| {});
        session.expect("Needs attention");
        let pid = fs::read_to_string(project.root.join("../pid")).unwrap();
        let killed = Command::new("kill")
            .args(["-s", signal, pid.trim()])
            .status();
        assert!(killed.unwrap().success());
        let (_, shown) = session.end();
        assert_restored(&shown);
    }
}

#[test]
fn ends_when_the_terminal_is_gone() {
    ends_without_a_terminal(|_| {});
    // The shell that started the app lives on, and then no signal comes.
    ends_without_a_terminal(|command| {
        command.arg("--ignore-signal=HUP");
    });
}

fn ends_without_a_terminal(prepare: impl FnOnce(&mut Command)) {
    let (project, _) = project();
    let mut session = Session::start(&project, &WITH_PID, prepare);
    session.expect("Needs attention");
    let pid = fs::read_to_string(project.root.join("../pid")).unwrap();
    let process = Path::new("/proc").join(pid.trim());
    assert!(process.exists());
    session.child.kill().unwrap();
    session.child.wait().unwrap();
    // A process that ended stays in the list until somebody asks for its result.
    let is_running = || {
        let state = fs::read_to_string(process.join("stat")).unwrap_or_default();
        state
            .rsplit_once(") ")
            .is_some_and(|(_, state)| !state.starts_with('Z'))
    };
    wait_until(|| !is_running());
}

#[test]
fn goes_into_the_background_and_comes_back() {
    let (project, _) = project();
    let mut session = Session::start(&project, &["bash", "--norc", "-i"], |_| {});
    session.expect("$");
    session.press(&format!("'{ENVSIFT}'\r"), "Needs attention");
    session.press("\x1a", "Stopped");
    // The shell has the terminal until `fg`.
    assert_eq!(session.output().matches(ENTER).count(), 1);
    session.press("echo in the $((1 + 1))nd shell\r", "in the 2nd shell");
    session.press("fg\r", "Needs attention");
    session.press("2", "2 names");
    session.keyboard.write_all(b"q").unwrap();
    // Leaving the app a second time.
    wait_until(|| session.output().matches(LEAVE).count() == 2);
    session.keyboard.write_all(b"exit\r").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("terminal is back"), "{shown}");
}

#[test]
fn opens_the_editor_at_the_line() {
    let (project, _) = project();
    // Named like an editor that takes the line as `+2`.
    let editor = project.root.join("../vi");
    fs::write(&editor, "#!/bin/sh\necho \"$@\" > ../opened\n").unwrap();
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o755)).unwrap();
    let mut session = Session::start(&project, &[ENVSIFT], |command| {
        command.env_remove("VISUAL").env("EDITOR", &editor);
    });
    session.expect("Needs attention");
    session.press("2", "2 names");
    session.press("/port\r", "1 of 2");
    session.keyboard.write_all(b"o").unwrap();
    let opened = project.root.join("../opened");
    let read = || fs::read_to_string(&opened).unwrap_or_default();
    wait_until(|| read().ends_with('\n'));
    assert!(read().starts_with("+2 /"), "{}", read());
    assert!(read().ends_with("/project/.env\n"), "{}", read());
    session.expect("1 of 2");
    session.keyboard.write_all(b"q").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert_restored(&shown);
}

#[test]
fn traces_a_command_and_ends_it_when_the_app_quits() {
    let (project, _) = project();
    // Goes on like a server, and does not care about Ctrl-C.
    let server = "require('fs').writeFileSync('../server', String(process.pid))\n\
                  process.on('SIGINT', () => {})\n\
                  console.log('port', process.env.SHOP_PORT || 'unknown')\n\
                  setInterval(() => {}, 1000)\n";
    project.write("server.js", server);
    let mut session = Session::start(&project, &[ENVSIFT], |_| {});
    session.expect("Needs attention");
    session.press("4\r", "Trace a command");
    session.press("node server.js\r", "running");
    session.expect("SHOP_PORT");
    session.expect("your code");
    session.expect("port unknown");
    let pid = fs::read_to_string(project.root.join("../server")).unwrap();
    let server = Path::new("/proc").join(pid.trim());
    assert!(server.exists());
    session.keyboard.write_all(b"q").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert_restored(&shown);
    wait_until(|| !server.exists());
    // The trace stays out of the repository.
    assert!(!project.root.join("envsift-trace.jsonl").exists());
}

#[test]
fn finds_leaks_without_showing_them() {
    let (project, token) = project();
    let key = format!("sk_{}_{}", "live", &token[token.len() - 24..]);
    project.write("../.bash_history", &format!("export STRIPE_KEY={key}\n"));
    let mut session = Session::start(&project, &[ENVSIFT], |_| {});
    session.expect("Needs attention");
    session.press("5", "look for them");
    session.press("\r", "Stripe live secret key");
    session.press("\r", ".bash_history:1");
    session.keyboard.write_all(b"q").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert_hidden(&shown, &[&key]);
}

#[test]
fn does_not_open_for_an_agent_or_without_a_terminal() {
    let (project, token) = project();
    let session = Session::start(&project, &[ENVSIFT], mark_as_agent);
    let (code, shown) = session.end();
    assert_eq!(code, Some(3), "{shown}");
    assert!(shown.contains("started by Claude Code"), "{shown}");
    assert!(!shown.contains(LEAVE), "{shown}");
    assert_hidden(&shown, &[&token]);

    let output = project.envsift().output().unwrap();
    let (_, help) = texts(&output);
    assert_eq!(output.status.code(), Some(2), "{help}");
    assert!(help.contains("Usage:"), "{help}");
    let output = project.envsift().arg("ui").output().unwrap();
    let (_, error) = texts(&output);
    assert_eq!(output.status.code(), Some(2), "{error}");
    assert!(error.contains("needs a terminal"), "{error}");
}

/// Starts a command with the production values as an agent, which waits for a person.
fn ask_as_agent(project: &Project, script: &str) -> Child {
    project
        .agent()
        .env("ENVSIFT_APPROVAL_WAIT", "60")
        .args(["exec", "--env", "production", "--"])
        .args(["sh", "-c", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn a_person_answers_agents_in_the_app() {
    let (project, _) = project();
    let live = secret("production", 32);
    project.write(".env.production", &format!("API_TOKEN={live}\n"));
    let mut session = Session::start(&project, &[ENVSIFT], |_| {});
    session.expect("Needs attention");

    let agent = ask_as_agent(&project, "echo it ran");
    session.expect("needs your answer");
    session.press("3", "Allow this?");
    session.expect("echo it ran");
    // A question has to be on the screen for a moment.
    thread::sleep(Duration::from_secs(1));
    session.press("y", "Allowed once");
    let output = agent.wait_with_output().unwrap();
    let (stdout, stderr) = texts(&output);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(stdout, "it ran\n");

    let agent = ask_as_agent(&project, "echo it ran");
    session.expect("Allow this?");
    thread::sleep(Duration::from_secs(1));
    session.press("n", "Not allowed");
    let output = agent.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{}", texts(&output).1);

    let agent = ask_as_agent(&project, "echo more");
    session.expect("echo more");
    thread::sleep(Duration::from_secs(1));
    session.press("t", "for 15 minutes");
    let output = agent.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", texts(&output).1);
    let log = project.audit_log();
    let last = log.lines().last().unwrap();
    assert!(last.contains("person-for-minutes"), "{last}");

    session.keyboard.write_all(b"q").unwrap();
    let (code, shown) = session.end();
    assert_eq!(code, Some(0), "{shown}");
    assert_hidden(&shown, &[&live]);
    assert_restored(&shown);
}
