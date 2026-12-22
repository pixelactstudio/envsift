//! Where commands may run without a person: on servers, in containers and in CI jobs, but not on
//! a machine where people work, whatever a program puts into its environment.
//!
//! systemd starts the commands, so they are not below the CI runner that runs this test: in the
//! session of a user, like everything a developer or an agent starts, or as a system service.
//! That needs `sudo` without a password. Skips with a message where it is missing.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::process::Command;

use broker_common::{Project, assert_hidden, run_expecting, secret, shell_line};

/// Prints the production value.
const PRODUCTION: [&str; 8] = [
    env!("CARGO_BIN_EXE_envsift"),
    "exec",
    "--env",
    "production",
    "--",
    "sh",
    "-c",
    "echo ran $API_TOKEN",
];
const VARIABLE: &str = "ENVSIFT_UNATTENDED=1";

/// Where a command runs.
#[derive(Clone, Copy)]
enum Place {
    /// In the session of the user.
    Desk,
    /// As a system service.
    Service,
    /// As the first process of a container.
    Container,
}

fn can_start_services() -> bool {
    let started = Command::new("sudo")
        .args(["-n", "systemd-run", "--quiet", "--wait", "true"])
        .status()
        .is_ok_and(|status| status.success());
    let in_ci = std::env::var_os("GITHUB_ACTIONS").is_some();
    assert!(started || !in_ci, "CI has to run this test");
    if !started {
        eprintln!("skipping: needs systemd and sudo without a password");
    }
    started
}

fn project() -> (Project, String) {
    let project = Project::empty();
    let live = secret("production", 40);
    project.write(".env.production", &format!("API_TOKEN={live}\n"));
    (project, live)
}

/// Runs `words` in `place`, started with the variables in `started_with`.
fn command(project: &Project, place: Place, started_with: &[&str], words: &[&str]) -> Command {
    let owner = fs::metadata(&project.root).unwrap();
    let mut variables = vec!["PATH=/usr/local/bin:/usr/bin:/bin".to_owned()];
    for (name, value) in project.envsift().get_envs() {
        if let Some(value) = value {
            let (name, value) = (name.to_str().unwrap(), value.to_str().unwrap());
            variables.push(format!("{name}={value}"));
        }
    }
    variables.extend(started_with.iter().map(|variable| (*variable).to_owned()));

    let mut command = Command::new("sudo");
    command.arg("-n");
    if let Place::Container = place {
        command
            .args(["unshare", "--pid", "--fork", "--mount-proc", "setpriv"])
            .arg(format!("--reuid={}", owner.uid()))
            .arg(format!("--regid={}", owner.gid()))
            .args(["--clear-groups", "env", "-i", "-C"])
            .arg(&project.root)
            .args(variables);
    } else {
        command
            .args(["systemd-run", "--quiet", "--pipe", "--wait", "--collect"])
            .arg(format!("--uid={}", owner.uid()))
            .arg(format!("--working-directory={}", project.root.display()));
        for variable in variables {
            command.arg(format!("--setenv={variable}"));
        }
    }
    if let Place::Desk = place {
        command.arg(format!("--slice=user-{}.slice", owner.uid()));
    }
    command.args(words);
    command
}

#[test]
fn a_program_cannot_switch_itself_to_unattended() {
    if !can_start_services() {
        return;
    }
    let (project, live) = project();
    let run = shell_line(&PRODUCTION);
    let tricks = [
        format!("{VARIABLE} {run}; exit $?"),
        format!("export {VARIABLE}; {run}; exit $?"),
        format!("GITHUB_ACTIONS=true CI=true {run}; exit $?"),
        // Below a program with the name of a CI runner.
        format!(
            "cp \"$(command -v sh)\" Runner.Worker; GITHUB_ACTIONS=true ./Runner.Worker -c {}",
            shell_line(&[&format!("{run}; exit $?")])
        ),
        // Detached, so nothing above it shows who started it.
        format!(
            "export {VARIABLE}; setsid --fork sh -c {}; \
             while [ ! -s code ]; do sleep 0.1; done; cat out; exit \"$(cat code)\"",
            shell_line(&[&format!("{run} >out 2>&1; echo $? >code")])
        ),
        format!("export {VARIABLE}; exec setsid --wait {run}"),
    ];
    for trick in &tricks {
        let words = ["sh", "-c", trick];
        let mut desk = command(&project, Place::Desk, &[], &words);
        let (stdout, stderr) = run_expecting(&mut desk, 3);
        let shown = format!("{stdout}{stderr}");
        assert!(shown.contains("needs approval"), "{trick}: {shown}");
        assert!(!shown.contains("ran ["), "{trick}: {shown}");
        assert_hidden(&shown, &[&live]);
        let _removed = fs::remove_file(project.root.join("code"));
    }
    // The first command of a session, when the variable comes from the person's profile.
    let mut login = command(&project, Place::Desk, &[VARIABLE], &PRODUCTION);
    let (_, stderr) = run_expecting(&mut login, 3);
    assert!(stderr.contains("envsift agent unattended on"), "{stderr}");
}

#[test]
fn servers_and_containers_run_without_a_person() {
    if !can_start_services() {
        return;
    }
    let (project, live) = project();
    let script = format!("{}; exit $?", shell_line(&PRODUCTION));
    let script = ["sh", "-c", script.as_str()];
    let own_variable = format!("{VARIABLE} {}; exit $?", shell_line(&PRODUCTION));
    let own_variable = ["sh", "-c", own_variable.as_str()];
    for place in [Place::Service, Place::Container] {
        for words in [&PRODUCTION[..], &script] {
            let mut server = command(&project, place, &[VARIABLE], words);
            let (stdout, _) = run_expecting(&mut server, 0);
            assert_eq!(stdout, "ran [API_TOKEN]\n");
        }
        assert!(project.audit_log().contains("\"approval\":\"unattended\""));
        // Not set by whoever started the server, but by a command on it.
        let mut later = command(&project, place, &[], &own_variable);
        let (stdout, stderr) = run_expecting(&mut later, 3);
        assert_eq!(stdout, "");
        assert_hidden(&stderr, &[&live]);
    }
}

#[test]
fn a_person_can_switch_it_on_for_a_machine() {
    if !can_start_services() {
        return;
    }
    let (project, _) = project();
    let on = ["agent", "unattended", "on"];
    let (code, shown) = project.in_terminal(&on, "n\n");
    assert_eq!(code, Some(0), "{shown}");
    let desk = |code| {
        let mut job = command(&project, Place::Desk, &[VARIABLE], &PRODUCTION);
        run_expecting(&mut job, code)
    };
    desk(3);
    let (code, shown) = project.in_terminal(&on, "y\n");
    assert_eq!(code, Some(0), "{shown}");
    assert_eq!(desk(0).0, "ran [API_TOKEN]\n");
    // The variable is still needed.
    run_expecting(&mut command(&project, Place::Desk, &[], &PRODUCTION), 3);

    run_expecting(project.agent().args(["agent", "unattended", "off"]), 0);
    desk(3);
}
