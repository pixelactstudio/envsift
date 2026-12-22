//! A terminal for tests, so that commands ask their questions. Python's `pty` module makes it.

#![allow(clippy::unwrap_used)]

use std::process::{Command, Output};

/// Runs the words of `argv[1]` in a pseudo terminal. The other arguments are pairs: text to wait
/// for, and what to type then. Prints everything the terminal showed and exits like the command.
const DRIVER: &str = r#"
import fcntl, json, os, pty, select, struct, sys, termios, time

command, steps = json.loads(sys.argv[1]), sys.argv[2:]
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

/// Runs `command` in a terminal of 100 columns. `steps` are pairs: text to wait for on the screen,
/// and what to type then. Stdout is everything the terminal showed. The exit code is the one of
/// the command, or 99 when it ended before the last step.
pub fn in_terminal(command: &Command, steps: &[(&str, &str)]) -> Output {
    let words: Vec<&str> = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|word| word.to_str().unwrap())
        .collect();
    let mut python = Command::new("python3");
    python
        .args(["-c", DRIVER, &serde_json::to_string(&words).unwrap()])
        .env("TERM", "xterm-256color");
    if let Some(folder) = command.get_current_dir() {
        python.current_dir(folder);
    }
    for (name, value) in command.get_envs() {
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
