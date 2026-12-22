//! `envsift setup` in a real terminal: answer, stop, resume, go back. Python's `pty` module is
//! the terminal.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod opsb_common;

use std::process::Output;

use opsb_common::{Project, describe};

/// Runs `argv[1]` in a pseudo terminal. The other arguments are pairs: text to wait for, and
/// what to type then. Prints everything the terminal showed and exits like the command.
const DRIVER: &str = r#"
import fcntl, os, pty, select, struct, sys, termios, time

command, steps = sys.argv[1].split(), sys.argv[2:]
pid, fd = pty.fork()
if pid == 0:
    os.execvp(command[0], command)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 100, 0, 0))
shown, seen, deadline = b"", 0, time.time() + 40
while time.time() < deadline:
    if steps and steps[0].encode() in shown[seen:]:
        seen = len(shown)
        time.sleep(0.2)
        os.write(fd, steps[1].encode())
        steps = steps[2:]
    if select.select([fd], [], [], 0.05)[0]:
        try:
            data = os.read(fd, 65536)
        except OSError:
            break
        if not data:
            break
        shown += data
else:
    os.kill(pid, 9)
sys.stdout.buffer.write(shown)
sys.stdout.flush()
sys.exit(os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) if not steps else 99)
"#;

fn in_terminal(project: &Project, args: &str, steps: &[(&str, &str)]) -> Output {
    let envsift = project.envsift();
    let mut python = std::process::Command::new("python3");
    python
        .args(["-c", DRIVER])
        .arg(format!("{} {args}", env!("CARGO_BIN_EXE_envsift")))
        .current_dir(&project.root)
        .env("TERM", "xterm-256color");
    for (name, value) in envsift.get_envs() {
        match value {
            Some(value) => python.env(name, value),
            None => python.env_remove(name),
        };
    }
    for (wait, send) in steps {
        python.args([wait, send]);
    }
    python.output().unwrap()
}

#[test]
fn asks_which_app_when_there_are_several() {
    let project = Project::empty();
    project.write("package.json", r#"{ "workspaces": ["apps/*"] }"#);
    for (app, port) in [("api", "4000"), ("web", "3000")] {
        let manifest = format!(r#"{{ "name": "{app}", "scripts": {{ "dev": "vite" }} }}"#);
        project.write(&format!("apps/{app}/package.json"), &manifest);
        project.write(
            &format!("apps/{app}/.env.example"),
            &format!("PORT={port}\n"),
        );
    }
    let run = in_terminal(
        &project,
        "setup",
        &[
            ("Which ones do you want to set up?", "web"),
            ("apps/web/.env", " \r"),
            ("Write these to apps/web/.env?", "\r"),
        ],
    );
    let screen = String::from_utf8_lossy(&run.stdout);
    assert_eq!(run.status.code(), Some(0), "{}", describe(&run));
    assert!(screen.contains("1 variable, not set up yet"), "{screen}");
    assert_eq!(project.read("apps/web/.env"), "PORT=3000\n");
    assert!(!project.root.join("apps/api/.env").exists());
}

#[test]
fn answers_are_saved_and_the_next_run_goes_on() {
    let project = Project::empty();
    project.write(
        ".env.example",
        "PORT=3000\n\n# Get it at https://pay.example/keys\nPAY_TOKEN=\nMAIL_TOKEN=\n",
    );

    // Stopping at the first question writes nothing, and says so.
    let stopped = in_terminal(&project, "setup", &[("Write these to .env?", "\u{3}")]);
    let screen = String::from_utf8_lossy(&stopped.stdout);
    assert_eq!(stopped.status.code(), Some(1), "{}", describe(&stopped));
    assert!(screen.contains("Nothing written to .env."), "{screen}");
    assert!(!project.root.join(".env").exists());

    let first = in_terminal(
        &project,
        "setup",
        &[
            ("Write these to .env?", "\r"),
            ("[1/2] PAY_TOKEN", "PAY_TOKEN=typed-by-hand\r"),
            ("[2/2] MAIL_TOKEN", "\u{3}"),
        ],
    );
    let screen = String::from_utf8_lossy(&first.stdout).into_owned();
    assert_eq!(first.status.code(), Some(1), "{}", describe(&first));
    assert!(screen.contains("https://pay.example/keys"), "{screen}");
    assert!(screen.contains("MAIL_TOKEN"), "{screen}");
    assert!(!screen.contains("typed-by-hand"), "{screen}");
    assert_eq!(project.read(".env"), "PORT=3000\nPAY_TOKEN=typed-by-hand\n");

    let second = in_terminal(
        &project,
        "setup --only *_TOKEN",
        &[
            ("[1/2] MAIL_TOKEN", "gen\r"),
            ("[2/2] PAY_TOKEN", "<\r"),
            ("[1/2] MAIL_TOKEN", "\r"),
            ("[2/2] PAY_TOKEN", "\u{1b}"),
        ],
    );
    assert_eq!(second.status.code(), Some(0), "{}", describe(&second));
    let env = project.read(".env");
    assert!(
        env.starts_with("PORT=3000\nPAY_TOKEN=typed-by-hand\nMAIL_TOKEN="),
        "{env}"
    );
    assert_eq!(env.lines().last().unwrap().len(), "MAIL_TOKEN=".len() + 64);
}
