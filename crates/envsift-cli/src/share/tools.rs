//! What other programs on this machine know: the GitHub name in `gh`, and the keys in the ssh
//! agent. None of them has to be there. One that is missing, fails or takes too long has no
//! answer, and that is never an error.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use envsift_crypto::github::validate_username;
use envsift_crypto::keys::{PublicKey, parse_keys};
use envsift_crypto::sign::{self, NAMESPACE};

/// How long a program may take to say what it knows.
const PATIENCE: Duration = Duration::from_secs(2);

/// How long the ssh agent may take to sign. Some ask the person first.
const SIGNING_PATIENCE: Duration = Duration::from_secs(20);

/// After this long people wonder whether anything still happens.
const MOMENT: Duration = Duration::from_secs(1);

/// The account that `gh` uses for github.com. It reads this from its own settings, without the
/// network.
pub fn gh_user() -> Option<String> {
    let mut gh = Command::new("gh");
    gh.args(["config", "get", "user", "--host", "github.com"]);
    let user = ask(&mut gh, &[], PATIENCE, || ())?.trim().to_owned();
    validate_username(&user).is_ok().then_some(user)
}

/// The public keys in the ssh agent that can sign for envsift.
pub fn agent_keys() -> Vec<PublicKey> {
    let lines = ask(Command::new("ssh-add").arg("-L"), &[], PATIENCE, || ());
    parse_keys(lines.unwrap_or_default().lines()).keys
}

/// Signs with the private half of `key`, which only the ssh agent has. Calls `on_wait` when that
/// takes a moment.
pub fn agent_signature(
    key: &PublicKey,
    message: &[u8],
    on_wait: impl FnOnce(),
) -> Option<String> {
    // Given a public key, `ssh-keygen` lets the agent sign.
    let mut file = tempfile::NamedTempFile::new().ok()?;
    writeln!(file, "{}", key.text()).ok()?;
    let mut keygen = Command::new("ssh-keygen");
    keygen
        .args(["-Y", "sign", "-n", NAMESPACE, "-f"])
        .arg(file.path());
    let armored = ask(&mut keygen, message, SIGNING_PATIENCE, on_wait)?;
    let found = sign::verify(&armored, message, std::slice::from_ref(key));
    matches!(found, Ok(Some(_))).then_some(armored)
}

/// What a program prints when it gets `input` and succeeds in time.
fn ask(
    command: &mut Command,
    input: &[u8],
    patience: Duration,
    on_wait: impl FnOnce(),
) -> Option<String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let input = input.to_vec();
    // The program may end without reading, or without closing its output.
    thread::spawn(move || stdin.map(|mut stdin| stdin.write_all(&input)));
    let (done, answer) = mpsc::channel();
    thread::spawn(move || {
        let mut text = String::new();
        let read = stdout.map(|mut stdout| stdout.read_to_string(&mut text));
        let _sent = done.send(matches!(read, Some(Ok(_))).then_some(text));
    });
    let moment = MOMENT.min(patience);
    let text = answer.recv_timeout(moment).or_else(|_| {
        on_wait();
        answer.recv_timeout(patience.saturating_sub(moment))
    });
    let text = text.ok().flatten();
    if text.is_none() {
        let _killed = child.kill();
    }
    let status = child.wait().ok()?;
    text.filter(|_| status.success())
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Instant;

    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_program_has_an_answer_or_none() {
        let second = Duration::from_secs(1);
        let answer = ask(&mut shell("cat; echo b"), b"a\n", second, || ());
        assert_eq!(answer.as_deref(), Some("a\nb\n"));
        assert_eq!(ask(&mut shell("echo a; exit 1"), &[], second, || ()), None);
        let mut missing = Command::new("envsift-no-such-program");
        assert_eq!(ask(&mut missing, &[], second, || ()), None);
        // Nobody reads this input, which is more than a pipe holds.
        let large = vec![b'a'; 200_000];
        let answer = ask(&mut shell("echo done"), &large, second, || ());
        assert_eq!(answer.as_deref(), Some("done\n"));
    }

    #[test]
    fn a_slow_program_has_no_answer() {
        let start = Instant::now();
        let mut waited = false;
        let patience = Duration::from_millis(100);
        let slow = ask(&mut shell("exec sleep 30"), &[], patience, || waited = true);
        assert_eq!(slow, None);
        assert!(waited);
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
