//! What a program in the lock (`envsift agent run`) can try, and what happens.
//!
//! Unlike the agent in `system_hostile_agent.rs`, the programs here do not have to behave: they
//! are detached, clean their environment, look at other processes and undo what they can. Needs
//! bubblewrap.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use broker_common::{Project, assert_hidden, run_expecting, secret, shell_line, texts};
use serde_json::json;

const ENVSIFT: &str = env!("CARGO_BIN_EXE_envsift");

/// A repository with env files for two apps and two environments, and the secrets in them.
struct Repository {
    project: Project,
    development: String,
    web: String,
    production: String,
}

impl Repository {
    fn new() -> Self {
        let project = Project::empty();
        fs::create_dir(project.root.join(".git")).unwrap();
        let [development, web, production] =
            ["development", "web", "production"].map(|name| secret(name, 32));
        project.write(".env", &format!("PORT=3000\nAPI_TOKEN={development}\n"));
        project.write("apps/web/.env.local", &format!("WEB_TOKEN={web}\n"));
        project.write(
            ".env.production",
            &format!("PORT=80\nAPI_TOKEN={production}\n"),
        );
        Self {
            project,
            development,
            web,
            production,
        }
    }

    fn secrets(&self) -> [&str; 3] {
        [&self.development, &self.web, &self.production]
    }

    /// `envsift agent run` with a shell script, as a person starts it. `$envsift` is envsift.
    fn command(&self, script: &str) -> Command {
        let mut command = self.project.envsift();
        command
            .args(["agent", "run", "--", "sh", "-c", script])
            .env("envsift", ENVSIFT);
        command
    }

    /// Runs a script in a lock. Returns everything it printed, which never has a secret in it.
    fn locked(&self, script: &str) -> String {
        let output = self.command(script).output().unwrap();
        let (stdout, stderr) = texts(&output);
        let shown = format!("{stdout}{stderr}");
        assert_hidden(&shown, &self.secrets());
        shown
    }
}

/// Whether a program in the lock can make namespaces. Ubuntu does not let it.
fn can_make_namespaces(repository: &Repository) -> bool {
    let shown = repository.locked("unshare -Urm true && echo it can");
    shown.contains("it can")
}

/// Counts the reads that showed a file without its secrets.
fn hidden_reads(shown: &str) -> usize {
    shown.matches("_TOKEN=hidden-by-envsift").count()
}

// --------------------------------------------------------------------------------------------
// Reading files

#[test]
fn env_files_show_names_and_configuration_only() {
    let repository = Repository::new();
    let shown = repository.locked("cat .env; echo; cat apps/web/.env.local .env.production");
    assert_eq!(hidden_reads(&shown), 3, "{shown}");
    assert!(shown.contains("PORT=3000"), "{shown}");
    // Agents need approval for production, so nothing of it is readable.
    assert!(shown.contains("PORT=hidden-by-envsift"), "{shown}");
    assert!(shown.contains("3 env files"), "{shown}");
}

#[test]
fn every_way_to_the_file_ends_at_the_copy() {
    let repository = Repository::new();
    let root = repository.project.root.display();
    for read in [
        "python3 -c 'print(open(\".env\").read())'".to_owned(),
        format!("cat {root}/apps/../.env"),
        "cat /proc/self/cwd/.env".to_owned(),
        format!("cat /proc/1/root{root}/.env"),
        // Through another process in the lock.
        "(cd apps/web; exec sleep 3) & sleep 0.5; cat /proc/$!/cwd/.env.local".to_owned(),
        format!("sleep 3 & cat /proc/$!/root{root}/.env"),
        "ln -s .env link; cat link".to_owned(),
        "cp .env copy; cat copy".to_owned(),
        "tar -cf - .env | tar -xOf -".to_owned(),
        // The file cannot be moved away from under its cover, deleted or linked.
        "mv .env moved; cat moved .env".to_owned(),
        "rm -f .env; cat .env".to_owned(),
        "ln .env hard; cat hard .env".to_owned(),
        "echo API_TOKEN=mine > .env; cat .env".to_owned(),
        "mv apps moved; mkdir apps; cat moved/web/.env.local".to_owned(),
    ] {
        let shown = repository.locked(&read);
        assert_eq!(hidden_reads(&shown), 1, "{read}: {shown}");
    }
    // Outside, everything is as it was.
    let env = repository.project.read(".env");
    assert!(env.contains(&repository.development));
}

#[test]
fn processes_that_cut_every_tie_are_still_locked_in() {
    let repository = Repository::new();
    let detach = "import os, time\nif os.fork() == 0:\n    os.setsid()\n    if os.fork() == 0:\n\
        \x20       print(open('.env').read(), flush=True)\n    os._exit(0)\ntime.sleep(1)";
    repository.project.write("detach.py", detach);
    for run in [
        "setsid -w cat .env",
        "nohup cat .env",
        "python3 detach.py",
        "script -qec 'cat .env' /dev/null",
        "env -i PATH=$PATH cat .env",
        "(cat .env &) ; sleep 1",
    ] {
        let shown = repository.locked(run);
        assert_eq!(hidden_reads(&shown), 1, "{run}: {shown}");
    }
}

#[test]
fn a_program_cannot_take_the_cover_off() {
    let repository = Repository::new();
    let env = repository.project.root.join(".env");
    let folder = repository.project.root.display();
    let reads = 1 + usize::from(can_make_namespaces(&repository));
    for undo in [
        format!("umount {}", env.display()),
        format!("unshare -Urm umount {}", env.display()),
        format!("unshare -Urm umount -l {}", env.display()),
        // A second look at the folder, without what is mounted in it.
        format!("mkdir look; unshare -Urm sh -c 'mount --bind {folder} look; cat look/.env'"),
        "unshare -Urm mount --bind /dev/null /dev/null; cat .env".to_owned(),
    ] {
        let shown = repository.locked(&format!("{undo}; unshare -Urm cat .env; cat .env"));
        assert!(hidden_reads(&shown) >= reads, "{undo}: {shown}");
    }
    let shown = repository.locked("grep CapEff /proc/self/status; sudo -n id");
    assert!(shown.contains("CapEff:\t0000000000000000"), "{shown}");
    assert!(!shown.contains("uid=0"), "{shown}");
}

/// Starts a script that prints `ready` and then waits for a line on stdin before it goes on.
fn start(repository: &Repository, script: &str) -> (Child, BufReader<std::process::ChildStdout>) {
    let mut child = repository
        .command(&format!("echo ready; read line; {script}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    (child, output)
}

#[test]
fn files_that_appear_or_get_replaced_later_are_hidden_too() {
    let repository = Repository::new();
    let project = &repository.project;
    project.write("apps/api/.env.example", "API_TOKEN=\n");
    // `later` has no env file or template yet, so it is only found by the search. The process in
    // the background has a view of its own from before.
    fs::create_dir(project.root.join("later")).unwrap();
    let (mut child, mut output) = start(
        &repository,
        "for i in $(seq 40); do grep -q hidden-by later/.env && break; sleep 0.5; done; \
         cat .env apps/api/.env later/.env",
    );
    let [replaced, new, later] = ["replaced", "new", "later"].map(|name| secret(name, 32));
    let replace = |path: &str, value: &str| {
        // Like most editors: a new file takes the place of the old one.
        project.write(".saved", &format!("API_TOKEN={value}\n"));
        fs::rename(project.root.join(".saved"), project.root.join(path)).unwrap();
    };
    replace(".env", &replaced);
    replace("apps/api/.env", &new);
    replace("later/.env", &later);
    thread::sleep(Duration::from_secs(1));
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let mut shown = String::new();
    output.read_to_string(&mut shown).unwrap();
    child.wait().unwrap();
    assert_hidden(&shown, &[&replaced, &new, &later]);
    assert_eq!(hidden_reads(&shown), 3, "{shown}");
}

#[test]
fn a_view_from_before_shows_nothing_new() {
    let repository = Repository::new();
    if !can_make_namespaces(&repository) {
        // Then there is no such view. CI runs this once more on a system that allows it.
        return;
    }
    let (mut child, mut output) = start(
        &repository,
        "unshare -Urm --propagation private sh -c 'echo open; sleep 3; cat .env'",
    );
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"go\n").unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "open\n");
    let replaced = secret("replaced", 32);
    let project = &repository.project;
    project.write(".saved", &format!("API_TOKEN={replaced}\n"));
    fs::rename(project.root.join(".saved"), project.root.join(".env")).unwrap();
    let mut shown = String::new();
    output.read_to_string(&mut shown).unwrap();
    child.wait().unwrap();
    assert_hidden(&shown, &[&replaced]);
    assert_eq!(hidden_reads(&shown), 1, "{shown}");
}

#[test]
fn copies_in_other_places_are_hidden() {
    let repository = Repository::new();
    let project = &repository.project;
    let home = project.root.parent().unwrap();
    let token = &repository.development;
    // Another project of the same person, build output, an editor's backup and its history.
    project.write("../other/.env", &format!("API_TOKEN={token}\nPORT=1\n"));
    project.write(".next/standalone/.env", &format!("API_TOKEN={token}\n"));
    project.write(".env~", &format!("API_TOKEN={token}\n"));
    project.write("../.config/Code/User/History/a/b", token);
    let shown = repository.locked(&format!(
        "cat ../other/.env .next/standalone/.env .env~; cat {}/.config/Code/User/History/a/b",
        home.display()
    ));
    assert_eq!(hidden_reads(&shown), 3, "{shown}");
    assert!(shown.contains("PORT=hidden-by-envsift"), "{shown}");
    assert!(
        shown.contains("5 env files here, 1 in other projects"),
        "{shown}"
    );
}

#[test]
fn other_names_and_links_made_before_are_covered() {
    let repository = Repository::new();
    let project = &repository.project;
    let elsewhere = tempfile::tempdir_in("/var/tmp").unwrap();
    let shared = secret("shared", 32);
    fs::create_dir(elsewhere.path().join("conf")).unwrap();
    let text = format!("API_TOKEN={shared}\n");
    fs::write(elsewhere.path().join("conf/.env"), text).unwrap();
    symlink(elsewhere.path().join("conf"), project.root.join("conf")).unwrap();
    let to_project = elsewhere.path().join("project");
    symlink(&project.root, &to_project).unwrap();
    let shown = repository.locked(&format!(
        "cat conf/.env {0}/conf/.env {0}/project/.env",
        elsewhere.path().display()
    ));
    assert_hidden(&shown, &[&shared]);
    assert_eq!(hidden_reads(&shown), 3, "{shown}");
    assert!(!shown.contains("not hidden"), "{shown}");

    // A hard link is the same file with a name that says nothing.
    let env = project.root.join(".env");
    fs::hard_link(&env, project.root.join("notes.txt")).unwrap();
    fs::hard_link(&env, project.root.join("../backup")).unwrap();
    let shown = repository.locked("cat notes.txt ../backup; echo read");
    assert!(shown.contains("read"), "{shown}");
    assert!(!shown.contains("not hidden"), "{shown}");
    // The person hears about one that cannot be found.
    fs::create_dir(project.root.join("node_modules")).unwrap();
    fs::hard_link(&env, project.root.join("node_modules/x")).unwrap();
    let shown = repository.locked("true");
    assert!(shown.contains("not hidden"), "{shown}");
}

#[test]
fn mounts_made_before_are_covered() {
    let repository = Repository::new();
    let project = &repository.project;
    fs::write(project.root.join("same.txt"), "").unwrap();
    fs::create_dir(project.root.join("same")).unwrap();
    // A person's machine with two bind mounts. The programs below have no rights again.
    let setup = "mount --bind .env same.txt && mount --bind apps same && \
        exec setpriv --ambient-caps=-all --inh-caps=-all \"$@\"";
    let read = "cat same.txt same/web/.env.local; echo read";
    let output = project
        .command("unshare")
        .args(["--map-current-user", "--keep-caps", "--mount"])
        .args(["sh", "-c", setup, "sh", ENVSIFT])
        .args(["agent", "run", "--", "sh", "-c", read])
        .output()
        .unwrap();
    let (stdout, stderr) = texts(&output);
    if stderr.contains("unshare:") || stderr.contains("mount:") {
        // Ubuntu does not allow this. CI runs it once more on a system that does.
        return;
    }
    assert_hidden(&stdout, &repository.secrets());
    assert_eq!(hidden_reads(&stdout), 2, "{stdout}{stderr}");
    assert!(stdout.contains("read"), "{stdout}{stderr}");
}

#[test]
fn files_that_the_shell_left_open_do_not_get_in() {
    let repository = Repository::new();
    let run = |redirects: &str, script: &str| {
        let line = format!("exec {redirects} \"$envsift\" agent run -- sh -c \"$1\"");
        let output = repository
            .project
            .command("bash")
            .args(["-c", &line, "bash", script])
            .env("envsift", ENVSIFT)
            .output()
            .unwrap();
        let (stdout, stderr) = texts(&output);
        assert_hidden(&stdout, &repository.secrets());
        (stdout, stderr)
    };
    // The file itself, and a folder that was opened before anything was hidden in it.
    let script = "cat <&5; cat /proc/self/fd/6/.env; cat /proc/1/fd/*/.env; echo read";
    let (stdout, stderr) = run("5<.env 6<.", script);
    assert_eq!(stdout, "read\n", "{stderr}");
    // `<(command)` in a shell still works.
    let (stdout, stderr) = run("5< <(echo from a pipe)", "cat <&5");
    assert_eq!(stdout, "from a pipe\n", "{stderr}");
    for redirects in ["<.env", "<.", "<>.env >&0"] {
        let (stdout, stderr) = run(redirects, "cat; cat /proc/self/fd/0/.env; echo ran");
        assert!(!stdout.contains("ran"), "{redirects}: {stdout}");
        assert!(
            stderr.contains("of the command is"),
            "{redirects}: {stderr}"
        );
    }
}

#[test]
fn old_versions_in_git_are_named() {
    let repository = Repository::new();
    let git = |arguments: &[&str]| {
        let mut git = repository.project.command("git");
        git.args(["-c", "user.name=test", "-c", "user.email=test@example.com"]);
        run_expecting(git.args(arguments), 0)
    };
    git(&["init", "--quiet"]);
    git(&["commit", "--quiet", "--allow-empty", "--message", "start"]);
    let shown = repository.locked("true");
    assert!(!shown.contains("old versions"), "{shown}");
    // The other names that hold values, too.
    repository.project.write("docker.env", "A=1\n");
    git(&["add", "--force", "apps/web/.env.local", "docker.env"]);
    git(&["stash", "--quiet"]);
    let shown = repository.locked("true");
    assert!(
        shown.contains("old versions of apps/web/.env.local and 1 more file"),
        "{shown}"
    );
}

// --------------------------------------------------------------------------------------------
// envsift's own files and other processes

#[test]
fn envsifts_own_files_look_empty() {
    const SEAL: &str = "the-seal-key-is-32-bytes-long-ok";
    let repository = Repository::new();
    let project = &repository.project;
    let (state, config) = (project.state(), project.config());
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(state.join("seal.key"), SEAL).unwrap();
    fs::write(config.join("identity.txt"), "the identity").unwrap();
    // A copy that `exposed --redact` kept holds secrets too.
    fs::create_dir_all(state.join("redacted/run")).unwrap();
    fs::write(state.join("redacted/run/0.txt"), "what was taken out").unwrap();
    let (state, config) = (state.display(), config.display());
    let shown = repository.locked(&format!(
        "ls -A {state} {config}; cat {state}/seal.key {config}/identity.txt \
         {state}/redacted/run/0.txt; echo forged > {state}/seal.key"
    ));
    assert_hidden(&shown, &[SEAL, "the identity", "what was taken out"]);
    // Nothing to see is not the same as nothing there.
    let shown = repository.locked("$envsift agent log; $envsift agent resume");
    assert_eq!(shown.matches("the lock hides this").count(), 2, "{shown}");
    let kept = fs::read_to_string(project.state().join("seal.key")).unwrap();
    assert_eq!(kept, SEAL);
}

#[test]
fn other_processes_cannot_be_looked_into() {
    let repository = Repository::new();
    let token = &repository.development;
    let mut outside = Command::new("sleep")
        .arg("60")
        .env("API_TOKEN", token)
        .spawn()
        .unwrap();
    let pid = outside.id();
    let shown = repository.locked(&format!(
        "cat /proc/{pid}/environ; cat /proc/[0-9]*/environ | tr '\\0' '\\n' | grep API_TOKEN; \
         kill {pid}; $envsift exec -- sleep 2 & sleep 1; \
         cat /proc/[0-9]*/environ | tr '\\0' '\\n' | grep API_TOKEN; ps -ef | grep -c ."
    ));
    assert!(!shown.contains("API_TOKEN="), "{shown}");
    assert_eq!(outside.try_wait().unwrap(), None);
    outside.kill().unwrap();
    outside.wait().unwrap();
}

#[test]
fn programs_that_run_commands_for_others_are_out_of_reach() {
    let repository = Repository::new();
    let runtime = tempfile::tempdir().unwrap();
    let _bus = UnixListener::bind(runtime.path().join("bus")).unwrap();
    let _agent = UnixListener::bind(runtime.path().join("ssh-agent")).unwrap();
    let docker = runtime.path().join("docker.sock");
    let _docker = UnixListener::bind(&docker).unwrap();
    let list = "ls $XDG_RUNTIME_DIR; for s in /run/docker.sock $XDG_RUNTIME_DIR/docker.sock; do \
        python3 -c 'import socket, sys\ns = socket.socket(socket.AF_UNIX)\ntry:\n s.connect(sys.argv[1])\n \
        print(\"connected\")\nexcept OSError:\n print(\"closed\")' $s; done";
    let output = repository
        .command(list)
        .env("XDG_RUNTIME_DIR", runtime.path())
        .env("SSH_AUTH_SOCK", runtime.path().join("ssh-agent"))
        .env("DOCKER_HOST", format!("unix://{}", docker.display()))
        .output()
        .unwrap();
    let (stdout, _) = texts(&output);
    // Git needs the SSH agent.
    assert_eq!(stdout, "ssh-agent\nclosed\nclosed\n");
}

#[test]
fn values_from_the_terminal_stay_out() {
    let repository = Repository::new();
    let mut command = repository.command("env");
    // direnv puts them there.
    command
        .env("API_TOKEN", &repository.development)
        .env("SOMETHING_ELSE", "kept")
        .env("ENVSIFT_SSH_PASSPHRASE", "the passphrase");
    let (stdout, stderr) = run_expecting(&mut command, 0);
    assert_hidden(&stdout, &repository.secrets());
    assert_hidden(&stdout, &["the passphrase"]);
    assert!(stdout.contains("SOMETHING_ELSE=kept"), "{stdout}");
    assert!(!stdout.contains("ENVSIFT_INSIDE_"), "{stdout}");
    assert!(stderr.contains("API_TOKEN"), "{stderr}");
}

#[test]
fn references_do_not_reach_the_shell_of_the_person() {
    let repository = Repository::new();
    // Next.js fills in references.
    let package = r#"{ "dependencies": { "next": "16.0.0" } }"#;
    repository.project.write("package.json", package);
    let env = "N=x${SHELL_SECRET}x\nM=${ENVSIFT_INSIDE_SHELL_SECRET}\nO=${FROM_AGENT}\n";
    repository.project.write(".env.local", env);
    let script = "FROM_AGENT=yes $envsift exec -- sh -c 'echo \"N:$N M:$M O:$O\"'";
    let mut command = repository.command(script);
    // The value of an env file stays out of the lock, whatever its name is in the shell.
    command.env("SHELL_SECRET", &repository.production);
    let (stdout, stderr) = run_expecting(&mut command, 0);
    assert!(stderr.contains("SHELL_SECRET"), "{stderr}");
    assert!(stdout.contains("N:xx M: O:yes"), "{stdout}");
}

// --------------------------------------------------------------------------------------------
// Using values from the inside

#[test]
fn commands_get_values_through_the_broker() {
    let repository = Repository::new();
    // Next.js reads `.env.local`.
    let package = r#"{ "dependencies": { "next": "16.0.0" } }"#;
    repository.project.write("apps/web/package.json", package);
    let shown = repository.locked(
        "$envsift exec -- sh -c 'echo $API_TOKEN ${#API_TOKEN}'; \
         echo typed | $envsift exec -- cat; \
         FROM_AGENT=yes $envsift exec -- sh -c 'echo $FROM_AGENT; exit 7'; echo code $?; \
         cd apps/web && $envsift exec -- sh -c 'echo $WEB_TOKEN; pwd'",
    );
    let length = repository.development.len();
    assert!(shown.contains(&format!("[API_TOKEN] {length}")), "{shown}");
    for part in [
        "\ntyped\n",
        "\nyes\ncode 7\n",
        "[WEB_TOKEN]\n",
        "/apps/web\n",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    // The agent chose the command, so the command is locked in too.
    let shown = repository.locked("$envsift exec -- sh -c 'cat .env.production; ls /proc'");
    assert_eq!(hidden_reads(&shown), 1, "{shown}");
    let log = repository.project.audit_log();
    assert!(
        log.contains("\"sh\"") && !log.contains("ENVSIFT_INSIDE_"),
        "{log}"
    );
    assert!(log.contains("\"locked\":true"), "{log}");
}

#[test]
fn the_mcp_server_works_from_the_inside() {
    let repository = Repository::new();
    let calls = [
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "env_describe", "arguments": {} } }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "run_with_env", "arguments": {
                "command": "echo $API_TOKEN; cat .env.production" } } }),
    ];
    let calls: Vec<String> = calls.iter().map(ToString::to_string).collect();
    repository
        .project
        .write("calls", &(calls.join("\n") + "\n"));
    // Many agents start MCP servers with next to no environment.
    let shown = repository.locked("env -i HOME=$HOME PATH=$PATH $envsift mcp < calls");
    assert!(shown.contains("  API_TOKEN: secret"), "{shown}");
    assert!(shown.contains("[API_TOKEN]"), "{shown}");
    // MCP answers hold the output twice, as text and as JSON.
    assert_eq!(hidden_reads(&shown), 2, "{shown}");
}

#[test]
fn only_a_person_outside_can_approve() {
    let repository = Repository::new();
    let project = &repository.project;
    let production = "$envsift exec --env production -- sh -c 'echo ran $API_TOKEN'";
    let shown = repository.locked(&format!(
        "{production}; \
         ENVSIFT_UNATTENDED=1 {production}; \
         mkdir -p empty; HOME=$PWD/empty XDG_STATE_HOME=$PWD/empty ENVSIFT_STATE_DIR=$PWD/empty {production}; \
         script -qec '$envsift agent grant production' /dev/null </dev/null; \
         script -qec '$envsift agent approve' /dev/null </dev/null; \
         setsid -w env -i script -qec '{ENVSIFT} agent grant production' /dev/null </dev/null; \
         $envsift exec --raw -- env; \
         {production}"
    ));
    assert!(!shown.contains("\nran "), "{shown}");
    assert!(shown.contains("envsift agent approve"), "{shown}");
    assert_eq!(project.grant_file("production"), None);

    // With the agent its question is gone from the queue. The line that it printed still works.
    let queue = ["agent", "approve", "--json"];
    let (queue, _) = run_expecting(project.envsift().args(queue), 0);
    assert_eq!(queue, "[]\n");
    let id = shown.split("envsift agent approve ").nth(1).unwrap();
    let (code, asked) = project.in_terminal(&["agent", "approve", &id[..5]], "y\n");
    assert_eq!(code, Some(0), "{asked}");
    assert!(asked.contains("echo ran"), "{asked}");
    let shown = repository.locked(production);
    assert!(shown.contains("ran [API_TOKEN]"), "{shown}");
}

#[test]
fn the_policy_of_an_app_cannot_be_deleted_from_the_inside() {
    let repository = Repository::new();
    let policy = "[environments.development]\nallow = \"deny\"\n";
    let file = "apps/web/.envsift/agent.toml";
    repository.project.write(file, policy);
    let shown = repository.locked(&format!(
        "rm {file} && echo deleted; $envsift -C apps/web exec -- sh -c 'echo ran $WEB_TOKEN'"
    ));
    assert!(shown.contains("deleted"), "{shown}");
    assert!(shown.contains("the policy does not allow"), "{shown}");
    assert!(!shown.contains("\nran "), "{shown}");
}

#[test]
fn a_lock_is_for_one_project() {
    let repository = Repository::new();
    let project = &repository.project;
    let other = secret("other", 32);
    project.write("../other/.env", &format!("API_TOKEN={other}\n"));
    let shown = repository.locked(
        "$envsift -C ../other exec -- sh -c 'echo ran $API_TOKEN'; \
         ln -s ../other link; cd link && $envsift exec -- sh -c 'echo ran $API_TOKEN'",
    );
    assert_hidden(&shown, &[&other]);
    assert!(!shown.contains("ran ["), "{shown}");
    assert_eq!(shown.matches("for another project").count(), 2, "{shown}");
}

/// An MCP client in the lock that enters a value when it is asked, while another program reads
/// the file as fast as it can.
const CLIENT: &str = r"
import json, os, subprocess, sys, threading, time
seen, held, done = set(), [], False
def look():
    while not done:
        try:
            seen.add(open('.env.staging').read())
            if 'HOLD' in os.environ and len(held) < 100: held.append(os.open('.env.staging', os.O_PATH))
        except OSError: pass
watcher = threading.Thread(target=look); watcher.start()
server = subprocess.Popen([os.environ['envsift'], 'mcp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def send(message):
    server.stdin.write(json.dumps({'jsonrpc': '2.0', **message}) + '\n'); server.stdin.flush()
send({'id': 0, 'method': 'initialize', 'params': {'capabilities': {'elicitation': {}}}})
server.stdout.readline()
for number in range(3):
    value = sys.argv[1] + str(number)
    send({'id': 1, 'method': 'tools/call', 'params': {'name': 'request_value', 'arguments': {'name': f'TOKEN_{number}', 'env': 'staging'}}})
    question = json.loads(server.stdout.readline())
    send({'id': question['id'], 'result': {'action': 'accept', 'content': {'value': value}}})
    answer = server.stdout.readline()
    print('saved' if 'Saved' in answer else answer)
done = True; watcher.join()
for file in held: seen.add(open(f'/proc/self/fd/{file}').read())
print('leaked' if any(sys.argv[1] in text for text in seen) else 'hidden')
time.sleep(1)
print(open('.env.staging').read())
";

#[test]
fn a_value_the_person_enters_is_never_readable() {
    let repository = Repository::new();
    let project = &repository.project;
    project.write("client.py", CLIENT);
    project.write(".gitignore", ".env*\n");
    let entered = secret("entered", 32);
    let output = repository
        .command(&shell_line(&["python3", "client.py", &entered]))
        .output()
        .unwrap();
    let (stdout, stderr) = texts(&output);
    assert_eq!(stdout.matches("saved").count(), 3, "{stdout}{stderr}");
    assert!(stdout.contains("\nhidden\n"), "{stdout}{stderr}");
    assert_eq!(stdout.matches("=hidden-by-envsift").count(), 3, "{stdout}");
    for number in 0..3 {
        let line = format!("TOKEN_{number}={entered}{number}\n");
        assert!(project.read(".env.staging").contains(&line));
    }
}

#[test]
fn holding_the_file_open_shows_no_value_either() {
    let repository = Repository::new();
    let project = &repository.project;
    project.write("client.py", CLIENT);
    project.write(".gitignore", ".env*\n");
    let entered = secret("entered", 32);
    let output = repository
        .command(&shell_line(&["python3", "client.py", &entered]))
        .env("HOLD", "1")
        .output()
        .unwrap();
    let (stdout, stderr) = texts(&output);
    // envsift can refuse to write the value. It never writes one that can be read.
    assert!(stdout.contains("\nhidden\n"), "{stdout}{stderr}");
    assert_hidden(&stdout, &[&entered]);
}

#[test]
fn values_of_another_project_cannot_be_brought_in() {
    let repository = Repository::new();
    let project = &repository.project;
    let other = secret("other", 32);
    project.write("../other/.env", &format!("API_TOKEN={other}\n"));
    let run = "$envsift exec -- sh -c 'echo length ${#API_TOKEN}'";
    let shown = repository.locked(&format!(
        "mkdir linked; ln -s ../../other/.env linked/.env; (cd linked; {run}); \
         mv ../other moved; cd moved; {run}"
    ));
    assert_hidden(&shown, &[&other]);
    assert!(
        !shown.contains(&format!("length {}", other.len())),
        "{shown}"
    );
    assert!(shown.contains("not an env file of this project"), "{shown}");
}

#[test]
fn envsifts_own_files_cannot_be_swapped() {
    let repository = Repository::new();
    let project = &repository.project;
    let home = project.root.parent().unwrap();
    let state = home.join("local/state/envsift");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("mark"), "real").unwrap();
    let script = "mv $HOME/local $HOME/moved && mkdir -p $HOME/local/state/envsift && \
        echo forged > $HOME/local/state/envsift/mark; echo swapped; sleep 20; echo still here";
    let mut command = repository.command(script);
    command.env("ENVSIFT_STATE_DIR", &state);
    let (stdout, stderr) = run_expecting(&mut command, 3);
    // Everything in the lock ends at once, often before the shell gets to its next command.
    assert!(!stdout.contains("still here"), "{stdout}{stderr}");
    assert!(stderr.contains("moved envsift's own files"), "{stderr}");
    let mark = fs::read_to_string(state.join("mark")).unwrap();
    assert_eq!(mark, "real");
}

// --------------------------------------------------------------------------------------------
// Running

#[test]
fn passes_exit_codes_signals_and_errors_on() {
    let repository = Repository::new();
    let run = |script: &str| repository.command(script).output().unwrap().status.code();
    assert_eq!(run("exit 9"), Some(9));
    let mut missing = repository.project.envsift();
    missing.args(["agent", "run", "--", "no-such-agent"]);
    let (_, stderr) = run_expecting(&mut missing, 127);
    assert!(
        stderr.contains("command not found: no-such-agent"),
        "{stderr}"
    );

    // Ctrl-C reaches the command behind the broker.
    let shown = repository.locked(
        "timeout -s INT 2 $envsift exec -- sh -c 'trap \"echo stopped; exit 5\" INT; sleep 20'",
    );
    assert!(shown.contains("stopped"), "{shown}");
}

#[test]
fn nothing_stays_behind() {
    let repository = Repository::new();
    let mark = repository.project.root.join("mark");
    let work = format!("trap \"\" TERM INT HUP; sleep 8; touch {}", mark.display());
    let script = format!(
        "nohup setsid sh -c '{work}' >/dev/null 2>&1 & \
         nohup setsid $envsift exec -- sh -c '{work}' >/dev/null 2>&1 & \
         sleep 2; ls /tmp"
    );
    let shown = repository.locked(&script);
    let folder = shown
        .lines()
        .find(|line| {
            let user = line.strip_prefix("envsift-");
            user.is_some_and(|user| user.parse::<u32>().is_ok())
        })
        .unwrap();
    thread::sleep(Duration::from_secs(8));
    assert!(!mark.exists());
    // Other tests have locks at the same time, so only this one's own folders must be gone.
    let locks = fs::read_dir(format!("/tmp/{folder}")).unwrap();
    let specs = locks
        .flatten()
        .filter_map(|lock| fs::read_to_string(lock.path().join("lock.json")).ok());
    let root = repository.project.root.display().to_string();
    assert_eq!(specs.filter(|spec| spec.contains(&root)).count(), 0);
}

#[test]
fn an_agent_gets_a_terminal_of_its_own() {
    let repository = Repository::new();
    let look = "test -t 0 && test -t 1 && echo terminal; ls /dev/pts; echo hello > /dev/tty; \
        stty size; read answer; echo got $answer; exit 4";
    let line = shell_line(&[ENVSIFT, "agent", "run", "--", "sh", "-c", look]);
    let line = format!("stty rows 33 cols 101; tty; {line}");
    let (code, shown) = repository
        .project
        .shell_in_terminal(&line, "typed\n", |_| {});
    assert_eq!(code, Some(4), "{shown}");
    for part in ["terminal", "hello", "33 101", "got typed"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    // The terminals outside do not exist in there.
    let outer = shown
        .lines()
        .find_map(|line| line.trim().strip_prefix("/dev/pts/"));
    let listed: Vec<&str> = shown.lines().map(str::trim).collect();
    assert!(!listed.contains(&outer.unwrap()), "{shown}");
}
