//! Machines where nobody is there to ask: CI jobs, containers and servers.
//!
//! A command says so with [`UNATTENDED_ENV`] or the variable of its CI service. Any program can
//! set a variable, an agent too, so something else has to agree that an ordinary program of this
//! user cannot arrange for itself:
//!
//! - a CI runner started the command, on a machine of the CI service or as a system service;
//! - the container was started with the variable, so its first process has it;
//! - a system service was started with it (systemd);
//! - or a person switched it on for this machine with `envsift agent unattended on`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use envsift_core::time::{iso_from_unix, now_unix};
use serde::{Deserialize, Serialize};

use super::caller::{Person, Process, program_name, variables};
use super::seal::Seal;
use crate::error::CliError;

/// Says that nobody is there. Set on servers and in containers.
pub const UNATTENDED_ENV: &str = "ENVSIFT_UNATTENDED";

/// Variables that CI services set.
const CI_VARIABLES: &[&str] = &[
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "BUILDKITE",
    "CIRCLECI",
    "TF_BUILD",
    "JENKINS_URL",
    "TEAMCITY_VERSION",
    "BITBUCKET_BUILD_NUMBER",
];
/// Programs that run the jobs of CI services, in lower case.
const CI_RUNNERS: &[&str] = &[
    "runner.worker",
    "agent.worker",
    "buildkite-agent",
    "gitlab-runner",
];
/// Accounts on the machines that GitHub Actions and Azure Pipelines rent out, in lower case.
const CI_ACCOUNTS: &[&str] = &["runner", "runneradmin", "vsts", "vssadministrator"];
/// Starts of the names of system services that run whatever a user gives them.
const USER_COMMAND_SERVICES: &[&str] = &["cron", "atd", "ssh"];

/// File name and kind of the sealed record.
const RECORD: &str = "unattended";

/// What the system says about where envsift runs. Empty where it does not tell.
#[derive(Debug, Default)]
pub(super) struct Place {
    /// The first process of the system or container, and its name.
    first: Process,
    first_name: String,
    /// `/proc/self/cgroup`: the service or session this belongs to.
    control_group: String,
    /// `/proc/self/uid_map`: which users the container or sandbox has.
    user_map: String,
    /// Name of the user, in lower case.
    account: String,
    /// Whether a person allowed it for this machine.
    switched_on: bool,
}

impl Place {
    /// Reads where this process runs. `state` is the state directory.
    pub(super) fn here(state: &Path) -> Self {
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let first = fs::read("/proc/1/environ").unwrap_or_default();
        Self {
            first: Process {
                environment: variables(&first),
                ..Process::default()
            },
            first_name: read("/proc/1/comm"),
            control_group: read("/proc/self/cgroup"),
            user_map: read("/proc/self/uid_map"),
            account: if is_requested() {
                account()
            } else {
                String::new()
            },
            switched_on: is_on(state),
        }
    }

    /// Every user can start a sandbox with a first process of their own. It has a single user,
    /// while containers have many.
    fn is_sandbox(&self) -> bool {
        let mut maps = self.user_map.lines();
        let users = maps.next().and_then(|map| map.split_whitespace().nth(2));
        users == Some("1") && maps.next().is_none()
    }

    /// Whether this is part of a system service, which only an administrator can set up.
    /// Everything that a person starts belongs to their session instead. Containers can be
    /// services too, but there [`Place::first`] tells how they were started.
    fn is_service(&self) -> bool {
        self.first_name.trim_end() == "systemd"
            && self
                .groups()
                .any(|group| service_of(group).is_some_and(runs_one_program))
    }

    /// Whether this is a machine that a CI service rents out for one job.
    fn is_hosted(&self) -> bool {
        let in_session = self.groups().any(|group| group.starts_with("/user.slice/"));
        !in_session && CI_ACCOUNTS.contains(&self.account.as_str())
    }

    fn groups(&self) -> impl Iterator<Item = &str> {
        // `0::/system.slice/shop.service`
        let lines = self.control_group.lines();
        lines.filter_map(|line| line.splitn(3, ':').nth(2))
    }

    /// What a job on a machine of GitHub Actions sees.
    #[cfg(test)]
    pub(super) fn of_ci_job() -> Self {
        Self {
            account: "runner".to_owned(),
            ..Self::default()
        }
    }
}

/// The system service of a control group: `shop` for `/system.slice/shop.service`.
fn service_of(group: &str) -> Option<&str> {
    let mut parts = group.strip_prefix("/system.slice/")?.split('/');
    parts.find_map(|part| part.strip_suffix(".service"))
}

fn runs_one_program(service: &str) -> bool {
    let mut others = USER_COMMAND_SERVICES.iter();
    !others.any(|start| service.starts_with(start))
}

/// Whether nobody is there to ask.
pub(super) fn is_unattended(own: &Process, ancestors: &[Process], place: &Place) -> bool {
    if !says_so(own) {
        return false;
    }
    // What the service manager started. The variable has to come from there, not from a command
    // further down.
    let top = ancestors.iter().rfind(|process| process.pid != 1);
    let service = place.is_service() && says_so(top.unwrap_or(own));
    let container = !place.is_sandbox() && says_so(&place.first);
    // Anybody can give a program the name of a runner, so the place has to fit too.
    let job = ancestors.iter().any(is_ci_runner) && (place.is_service() || place.is_hosted());
    place.switched_on || service || container || job
}

/// Name of the user in lower case. Asks the system, because variables can say anything.
fn account() -> String {
    let (program, arguments): (&str, &[&str]) = if cfg!(windows) {
        (r"C:\Windows\System32\whoami.exe", &[])
    } else {
        ("/usr/bin/id", &["-un"])
    };
    let Ok(output) = Command::new(program).args(arguments).output() else {
        return String::new();
    };
    let name = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    // Windows puts the name of the computer in front.
    let name = name.trim().rsplit('\\').next();
    name.unwrap_or_default().to_owned()
}

/// Whether this process was told that nobody is there, whether or not that counts.
pub fn is_requested() -> bool {
    says_so(&Process::own())
}

fn says_so(process: &Process) -> bool {
    process.has(UNATTENDED_ENV) || CI_VARIABLES.iter().any(|name| process.has(name))
}

fn is_ci_runner(process: &Process) -> bool {
    // The first argument can be anything, also without a file of that name. Executables of other
    // users cannot be read; this user cannot start those either.
    let program = process.executable.as_ref().or(process.arguments.first());
    program.is_some_and(|path| CI_RUNNERS.contains(&program_name(path).as_str()))
}

/// The sealed record of `envsift agent unattended on`.
#[derive(Debug, Serialize, Deserialize)]
struct SwitchedOn {
    since: String,
}

fn record(state: &Path) -> PathBuf {
    state.join(RECORD)
}

/// Whether a person switched unattended runs on for this machine.
pub fn is_on(state: &Path) -> bool {
    let path = record(state);
    path.is_file()
        && Seal::open(state).is_ok_and(|seal| seal.read::<SwitchedOn>(&path, RECORD).is_some())
}

/// Lets commands that say so run unattended on this machine. Only a person can do this.
pub fn switch_on(_person: &Person, state: &Path) -> Result<(), CliError> {
    let since = iso_from_unix(now_unix());
    Seal::open(state)?.write(&record(state), RECORD, &SwitchedOn { since })
}

/// Undoes [`switch_on`].
pub fn switch_off(state: &Path) -> Result<(), CliError> {
    let path = record(state);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(CliError::io(format!("removing {}", path.display()), error))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "0::/user.slice/user-1000.slice/session-2.scope\n";
    const SERVICE: &str = "0::/system.slice/shop.service\n";
    const EVERY_USER: &str = "         0          0 4294967295\n";
    const ONE_USER: &str = "      1000       1000          1\n";

    fn process(pid: u32, program: &str, variable: Option<&str>) -> Process {
        Process {
            pid,
            executable: None,
            arguments: vec![program.to_owned()],
            environment: variable
                .iter()
                .map(|name| ((*name).to_owned(), "true".to_owned()))
                .collect(),
        }
    }

    fn place(control_group: &str, user_map: &str, first: Option<&str>) -> Place {
        Place {
            first: process(1, "", first),
            first_name: "systemd\n".to_owned(),
            control_group: control_group.to_owned(),
            user_map: user_map.to_owned(),
            account: "me".to_owned(),
            switched_on: false,
        }
    }

    #[test]
    fn a_variable_does_not_count_where_people_work() {
        let init = || process(1, "/sbin/init", None);
        for variable in [UNATTENDED_ENV, "GITHUB_ACTIONS"] {
            let own = process(90, "envsift", Some(variable));
            let trees = [
                // Set for one command, or exported in the shell.
                vec![process(80, "sh", None), init()],
                vec![process(80, "sh", Some(variable)), init()],
                // Detached from what started it.
                vec![init()],
            ];
            for tree in trees {
                let desk = place(SESSION, EVERY_USER, None);
                assert!(!is_unattended(&own, &tree, &desk), "{tree:?}");
                // Other systems do not tell where a process runs.
                assert!(!is_unattended(&own, &tree, &Place::default()), "{tree:?}");
            }
            // A sandbox with a first process of its own.
            let sandbox = place("0::/\n", ONE_USER, Some(variable));
            assert!(!is_unattended(&own, &[], &sandbox));
        }
    }

    #[test]
    fn ci_jobs_count() {
        let own = process(90, "envsift", Some("GITHUB_ACTIONS"));
        let runner = "/home/runner/2.330.0/bin/Runner.Worker";
        let job = [process(80, "bash", None), process(70, runner, None)];
        let service = place(SERVICE, EVERY_USER, None);
        for machine in [&service, &Place::of_ci_job()] {
            assert!(is_unattended(&own, &job, machine));
            assert!(!is_unattended(&process(90, "envsift", None), &job, machine));
            // A shell that only calls itself a runner.
            let mut pretender = process(70, "Runner.Worker", None);
            pretender.executable = Some("/usr/bin/bash".into());
            assert!(!is_unattended(&own, &[pretender], machine));
        }
        // A program with the name of a runner on somebody's computer.
        let desk = place(SESSION, EVERY_USER, None);
        assert!(!is_unattended(&own, &job, &desk));
        let named_runner = Place {
            account: "runner".to_owned(),
            ..desk
        };
        assert!(!is_unattended(&own, &job, &named_runner));
        assert!(!is_unattended(&own, &job, &Place::default()));
    }

    #[test]
    fn knows_the_account() {
        let name = account();
        assert!(!name.is_empty() && !name.contains(['\\', '\n']), "{name}");
    }

    #[test]
    fn containers_count_when_they_were_started_with_the_variable() {
        let own = process(90, "envsift", Some(UNATTENDED_ENV));
        let entry = [process(80, "sh", None)];
        let rootless = "0 1000 1\n1 100000 65536\n";
        for users in [EVERY_USER, rootless] {
            let started_with = place("0::/\n", users, Some(UNATTENDED_ENV));
            assert!(is_unattended(&own, &entry, &started_with));
            let started_without = place("0::/\n", users, None);
            assert!(!is_unattended(&own, &entry, &started_without));
        }
        let docker = place("0::/system.slice/docker-0f8e7d.scope\n", EVERY_USER, None);
        assert!(!is_unattended(&own, &[], &docker));
    }

    #[test]
    fn services_count_when_they_were_started_with_the_variable() {
        let own = process(90, "envsift", Some(UNATTENDED_ENV));
        let init = || process(1, "/sbin/init", None);
        let service = place(SERVICE, EVERY_USER, None);
        assert!(is_unattended(&own, &[init()], &service));
        let script = |variable| [process(80, "sh", None), process(70, "sh", variable)];
        assert!(is_unattended(&own, &script(Some(UNATTENDED_ENV)), &service));
        assert!(!is_unattended(&own, &script(None), &service));
        let old = "12:cpu:/\n1:name=systemd:/system.slice/shop.service\n";
        assert!(is_unattended(&own, &[init()], &place(old, "", None)));
        let container = Place {
            first_name: "sh\n".to_owned(),
            ..place(SERVICE, EVERY_USER, None)
        };
        assert!(!is_unattended(&own, &[init()], &container));
        for shared in ["cron", "crond", "cronie", "atd", "ssh", "sshd"] {
            let group = format!("0::/system.slice/{shared}.service\n");
            let shared = place(&group, EVERY_USER, None);
            assert!(!is_unattended(&own, &[init()], &shared), "{group}");
        }
    }

    #[test]
    fn a_person_can_switch_it_on() {
        let state = tempfile::tempdir().unwrap();
        let state = state.path();
        switch_off(state).unwrap();
        assert!(!is_on(state));
        fs::write(record(state), "{\"since\":\"2026-01-01T00:00:00Z\"}").unwrap();
        assert!(!is_on(state), "a record written by hand counts");
        switch_on(&Person::for_tests(), state).unwrap();
        assert!(is_on(state));

        let desk = Place {
            switched_on: true,
            ..place(SESSION, EVERY_USER, None)
        };
        let own = process(90, "envsift", Some(UNATTENDED_ENV));
        assert!(is_unattended(&own, &[], &desk));
        assert!(!is_unattended(&process(90, "envsift", None), &[], &desk));
        switch_off(state).unwrap();
        assert!(!is_on(state));
    }
}
