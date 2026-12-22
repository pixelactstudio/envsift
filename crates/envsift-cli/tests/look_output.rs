//! What every command shares: help, colors, errors and closed pipes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use core_common::{Project, describe, envsift, fixture, stdout};
use serde_json::Value;

/// Runs `envsift` with a modern terminal's variables and colors forced on.
fn colored(project: &Project, args: &[&str]) -> String {
    let mut command = envsift(project);
    command
        .args(args)
        .env_remove("NO_COLOR")
        .env_remove("COLORFGBG")
        .env("CLICOLOR_FORCE", "1")
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor");
    stdout(&mut command, 0)
}

/// Runs `envsift`, expects `code` and returns the JSON error with the text on stderr.
fn json_error(project: &Project, args: &[&str], code: i32) -> (Value, String) {
    let output = envsift(project).args(args).output().unwrap();
    assert_eq!(output.status.code(), Some(code), "{}", describe(&output));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let error = document["error"].clone();
    assert_eq!(error["exitCode"], code);
    (error, String::from_utf8(output.stderr).unwrap())
}

#[test]
fn help_is_grouped_and_has_examples() {
    let project = fixture("next-app");
    let help = stdout(envsift(&project).arg("--help"), 0);
    let mut rest = help.as_str();
    for title in [
        "\nUnderstand\n  scan ",
        "\nShare\n  send ",
        "\nAI agents\n  agent ",
        "\nProtect\n  exposed ",
        "\nSet up\n  setup ",
        "\nExamples\n  envsift why DATABASE_URL",
    ] {
        let (_, after) = rest.split_once(title).expect(&help);
        rest = after;
    }
    let why = stdout(envsift(&project).args(["why", "--help"]), 0);
    let example = "\nExamples:\n  envsift why DATABASE_URL ";
    assert!(why.contains(example), "{why}");
    let options = "\nOptions for every command:\n";
    assert!(why.contains(options), "{why}");
}

#[test]
fn colors_follow_the_environment_and_the_flag() {
    let project = fixture("next-app");
    let green = "\x1b[1m\x1b[38;2;34;160;107m";
    assert!(colored(&project, &["--help"]).contains(green));
    assert!(colored(&project, &["why", "--help"]).contains(green));
    assert!(colored(&project, &["scan"]).contains("\x1b[1mDATABASE_URL\x1b[0m"));
    for args in [
        &["--no-color", "--help"][..],
        &["why", "--help", "--no-color"],
        &["scan", "--no-color"],
        &["scan", "--json"],
    ] {
        let text = colored(&project, args);
        assert!(!text.contains('\x1b'), "{args:?}: {text}");
    }
    // The other test helpers set NO_COLOR.
    let mut command = envsift(&project);
    command.arg("scan").env("CLICOLOR_FORCE", "1");
    assert!(!stdout(&mut command, 0).contains('\x1b'));
}

#[test]
fn errors_are_json_with_the_json_flag() {
    let project = fixture("next-app");
    let missing = project.outside("missing");
    let missing = missing.to_str().unwrap();

    let (error, stderr) = json_error(&project, &["scan", "--json", "-C", missing], 2);
    assert_eq!(error["kind"], "usage");
    assert_eq!(error["why"], "`-C` points to a folder that does not exist");
    assert_says_the_same(&error, &stderr);

    let (error, stderr) = json_error(&project, &["scan", "--detials", "--json"], 2);
    assert_eq!(error["next"], "did you mean `--details`?");
    assert_eq!(error["usage"], "envsift scan [OPTIONS] [NAME]...");
    assert_says_the_same(&error, &stderr);

    let (error, stderr) = json_error(&project, &["--json"], 2);
    assert_eq!(error["message"], "`envsift` needs a command");
    assert_says_the_same(&error, &stderr);

    let (error, stderr) = json_error(&project, &["open", "no-such-file", "--json"], 3);
    assert_eq!(error["kind"], "io");
    let message = error["message"].as_str().unwrap();
    assert!(message.starts_with("could not read "), "{message}");
    assert!(error["why"].is_string(), "{error}");
    assert_says_the_same(&error, &stderr);
}

/// The text on stderr has the same parts as the JSON on stdout.
fn assert_says_the_same(error: &Value, stderr: &str) {
    let message = error["message"].as_str().unwrap();
    assert!(stderr.starts_with(&format!("✗ {message}\n")), "{stderr}");
    let mut rows = stderr.lines().skip(1);
    for label in ["why", "next", "usage"] {
        if let Some(text) = error[label].as_str() {
            let row = rows.next().unwrap_or_default().trim_start();
            let value = row.strip_prefix(label).unwrap_or_default().trim_start();
            assert_eq!(value, text, "{stderr}");
        }
    }
    assert_eq!(rows.next(), None, "{stderr}");
}

#[test]
fn a_mistyped_command_is_explained() {
    let project = fixture("next-app");
    let output = envsift(&project).arg("scn").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let expected = "\
✗ there is no command `scn`
  next   did you mean `envsift scan` or `envsift send`?
  usage  envsift <command> [options]
";
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
}

#[test]
fn names_from_a_repository_cannot_control_the_terminal() {
    let project = fixture("next-app");
    // Windows does not allow such file names, and there the variable name is enough.
    let file = if cfg!(windows) {
        "hostile.js"
    } else {
        "\u{1b}[2J\u{202e}\u{200b}hostile.js"
    };
    let source = "process.env.HOSTILE; process.env[\"\u{1b}]0;x\u{7}\"];\n";
    std::fs::write(project.root.join(file), source).unwrap();
    for args in [&["scan"][..], &["scan", "--details"], &["why", "HOSTILE"]] {
        let output = envsift(&project).args(args).output().unwrap();
        let shown = describe(&output);
        assert!(shown.contains("HOSTILE"), "{args:?}: {shown}");
        for hidden in ['\u{1b}', '\u{7}', '\u{202e}', '\u{200b}'] {
            assert!(!shown.contains(hidden), "{args:?}: {shown:?}");
        }
    }
}

#[test]
fn errors_stay_off_stdout_without_the_json_flag() {
    let project = fixture("next-app");
    let missing = project.outside("missing");
    let mut command = envsift(&project);
    command.arg("scan").arg("-C").arg(&missing);
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
    assert_eq!(output.stdout.len(), 0, "{}", describe(&output));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.starts_with("✗ "), "{stderr}");
}

#[cfg(unix)]
mod pipes {
    use std::process::{Command, Stdio};

    use super::*;

    /// A pipe whose reader is gone, as after `| head` has seen enough.
    fn closed_pipe() -> Stdio {
        let mut reader = Command::new("true").stdin(Stdio::piped()).spawn().unwrap();
        let writer = reader.stdin.take().unwrap();
        reader.wait().unwrap();
        Stdio::from(writer)
    }

    #[test]
    fn a_closed_pipe_is_not_an_error() {
        let project = fixture("next-app");
        for args in [
            &["completions", "bash"][..],
            &["--help"],
            &["scan"],
            &["scan", "--json"],
            &["why", "DATABASE_URL"],
            &["report", "--json"],
            &["telemetry", "status"],
        ] {
            let mut command = envsift(&project);
            let output = command
                .args(args)
                .stdout(closed_pipe())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
                .wait_with_output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
            assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
        }
    }

    #[test]
    fn a_closed_stderr_does_not_change_the_exit_code() {
        let project = fixture("next-app");
        let cases: [(&[&str], i32); 3] = [
            (&["scan"], 0),
            (&["scan", "--no-such-flag"], 2),
            (&["scan", "-C", "no-such-folder"], 2),
        ];
        for (args, code) in cases {
            let mut command = envsift(&project);
            command.args(args).stdout(Stdio::null());
            let status = command.stderr(closed_pipe()).status().unwrap();
            assert_eq!(status.code(), Some(code), "{args:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_is_an_error() {
        let project = fixture("next-app");
        for args in [
            &["scan"][..],
            &["scan", "--json"],
            &["completions", "zsh"],
            &["--help"],
            &["--version"],
        ] {
            let full = std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap();
            let mut command = envsift(&project);
            let output = command
                .args(args)
                .stdout(full)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
                .wait_with_output()
                .unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(3), "{args:?}: {stderr}");
            assert!(stderr.contains("could not write the output"), "{stderr}");
        }
    }
}
