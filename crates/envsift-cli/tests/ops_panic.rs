//! `envsift panic` against temporary git repositories.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod ops_common;
#[cfg(unix)]
mod terminal;

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

use ops_common::{Sandbox, run, stripe_live, write};
use serde_json::{Value, json};

fn panic_json(sandbox: &Sandbox, repo: &Path, code: i32) -> (Value, String) {
    let mut command = sandbox.envsift(repo);
    command.args(["panic", "--json"]);
    let (stdout, _) = run(&mut command, code);
    (serde_json::from_str(&stdout).unwrap(), stdout)
}

/// A repository whose `main` never had `.env`, and a `leak` branch that added it and then
/// deleted it again.
fn leaked_on_a_branch(sandbox: &Sandbox, key: &str) -> PathBuf {
    let repo = sandbox.repo("app");
    write(&repo.join("README.md"), "# app\n");
    sandbox.git(&repo, &["add", "README.md"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "initial commit"]);
    sandbox.git(&repo, &["checkout", "-q", "-b", "leak"]);
    let env = format!("PORT=3000\nSTRIPE_SECRET_KEY={key}\n");
    write(&repo.join(".env"), &env);
    write(&repo.join(".env.example"), "PORT=\nSTRIPE_SECRET_KEY=\n");
    sandbox.git(&repo, &["add", ".env", ".env.example"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "add config"]);
    sandbox.git(&repo, &["rm", "-q", "--cached", ".env"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "remove env"]);
    sandbox.git(&repo, &["checkout", "-q", "main"]);
    repo
}

#[test]
fn finds_an_env_file_deleted_on_another_branch() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    let repo = leaked_on_a_branch(&sandbox, &key);

    let (report, stdout) = panic_json(&sandbox, &repo, 1);
    assert!(!stdout.contains(&key), "{stdout}");
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{stdout}");
    let file = &files[0];
    assert_eq!(file["path"], ".env");
    assert_eq!(file["tracked"], false);
    let changes: Vec<&str> = file["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["change"].as_str().unwrap())
        .collect();
    assert_eq!(changes, vec!["deleted", "added"]);
    assert_eq!(file["commits"][1]["author"], "Test Author");
    assert_eq!(file["commits"][1]["subject"], "add config");
    let leak = &file["leaks"][0];
    assert_eq!(leak["variable"], "STRIPE_SECRET_KEY");
    assert_eq!(leak["provider"], "Stripe");
    assert_eq!(leak["revokeUrl"], "https://dashboard.stripe.com/apikeys");

    let command = report["commands"][1].as_str().unwrap();
    let rewrite = "filter-repo --force --invert-paths --path .env";
    assert!(command.ends_with(rewrite), "{command}");
    let state_path = repo.join(".envsift").join("panic-state.json");
    let state = fs::read_to_string(state_path).unwrap();
    assert!(state.contains("STRIPE_SECRET_KEY"));
    assert!(!state.contains(&key));
    let ignore = fs::read_to_string(repo.join(".gitignore")).unwrap();
    assert!(ignore.contains(".envsift/panic-state.json"));
}

#[test]
fn finds_env_files_that_only_a_merged_branch_or_a_stash_holds() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let git = |args: &[&str]| sandbox.git(&repo, args);
    let env = format!("STRIPE_SECRET_KEY={}\n", stripe_live());
    let commit = |name: &str| {
        // Not the bare name, which `git checkout` could not tell from a branch.
        write(&repo.join(format!("{name}.txt")), "x\n");
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", name]);
    };
    commit("base");

    // A branch that added an env file and removed it again before it was merged and deleted.
    git(&["checkout", "-q", "-b", "side"]);
    write(&repo.join(".env"), &env);
    git(&["add", ".env"]);
    git(&["commit", "-q", "-m", "add config"]);
    git(&["rm", "-q", ".env"]);
    git(&["commit", "-q", "-m", "remove config"]);
    git(&["checkout", "-q", "main"]);
    commit("main");
    git(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    git(&["branch", "-q", "-d", "side"]);

    // Two stashes, of which `--all` only has the newer one.
    write(&repo.join(".env.local"), &env);
    git(&["stash", "push", "-q", "--include-untracked"]);
    write(&repo.join("config.env"), "PORT=1\n");
    git(&["add", "config.env"]);
    git(&["commit", "-q", "-m", "settings"]);
    write(&repo.join("config.env"), &env);
    git(&["stash", "push", "-q"]);

    // A merge that adds an env file itself.
    git(&["checkout", "-q", "-b", "other"]);
    commit("other");
    git(&["checkout", "-q", "main"]);
    git(&["merge", "-q", "--no-ff", "--no-commit", "other"]);
    write(&repo.join(".env.production"), &env);
    git(&["add", ".env.production"]);
    git(&["commit", "-q", "-m", "merge other"]);

    let (report, stdout) = panic_json(&sandbox, &repo, 1);
    assert!(!stdout.contains(&stripe_live()), "{stdout}");
    let files = report["files"].as_array().unwrap();
    let paths: Vec<&str> = files
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    let expected = [".env", ".env.local", ".env.production", "config.env"];
    assert_eq!(paths, expected, "{stdout}");
    for file in files {
        assert_eq!(
            file["leaks"][0]["variable"], "STRIPE_SECRET_KEY",
            "{stdout}"
        );
    }
    // The clean-up after BFG would delete the stashes, so that is said first.
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    let (_, stderr) = run(&mut command, 1);
    assert!(stderr.contains("This repository has stashes."), "{stderr}");
}

#[cfg(unix)]
#[test]
fn quotes_a_file_name_that_a_shell_would_act_on() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let env = format!("STRIPE_SECRET_KEY={}\n", stripe_live());
    write(&repo.join("a;b $(c).env"), &env);
    sandbox.git(&repo, &["add", "-A"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "config"]);
    let purge = "filter-repo --force --invert-paths --path 'a;b $(c).env'";
    let (report, stdout) = panic_json(&sandbox, &repo, 1);
    let command = report["commands"][1].as_str().unwrap();
    assert!(command.ends_with(purge), "{stdout}");
    let mut recover = sandbox.envsift(&repo);
    recover.args(["panic", "--yes"]);
    let (stdout, _) = run(&mut recover, 1);
    for command in [purge, "bfg --delete-files 'a;b $(c).env'"] {
        assert!(stdout.contains(command), "{stdout}");
    }
}

#[test]
fn names_a_file_that_was_never_committed() {
    let sandbox = Sandbox::new();
    let repo = leaked_on_a_branch(&sandbox, &stripe_live());
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--file", ".env.prod"]);
    let (stdout, _) = run(&mut command, 0);
    let expected = ".env.prod is in no commit of any branch or stash.";
    assert!(stdout.contains(expected), "{stdout}");
}

#[cfg(unix)]
#[test]
fn says_what_a_partial_clone_lacks() {
    let sandbox = Sandbox::new();
    let repo = leaked_on_a_branch(&sandbox, &stripe_live());
    sandbox.git(&repo, &["config", "uploadpack.allowFilter", "true"]);
    let from = format!("file://{}", repo.display());
    let args = ["clone", "-q", "--filter=blob:none", &from, "partial"];
    sandbox.git(&sandbox.work, &args);
    let clone = sandbox.work.join("partial");
    // Reading it would fetch it from the remote.
    let (report, stdout) = panic_json(&sandbox, &clone, 1);
    assert_eq!(report["files"][0]["unread"], 1, "{stdout}");
    let mut command = sandbox.envsift(&clone);
    command.args(["panic", "--yes"]);
    let (stdout, stderr) = run(&mut command, 1);
    assert!(stdout.contains("Not read: 1 version"), "{stdout}");
    let fetch = "git fetch --refetch --no-filter";
    assert!(stderr.contains(fetch), "{stderr}");
}

#[test]
fn says_when_a_shallow_clone_hides_history() {
    let sandbox = Sandbox::new();
    let repo = leaked_on_a_branch(&sandbox, &stripe_live());
    write(&repo.join("README.md"), "# app, again\n");
    sandbox.git(&repo, &["commit", "-q", "-a", "-m", "second commit"]);
    let from = repo.display().to_string();
    let args = ["clone", "-q", "--no-local", "--depth=1", &from, "shallow"];
    sandbox.git(&sandbox.work, &args);
    let clone = sandbox.work.join("shallow");
    let (report, stdout) = panic_json(&sandbox, &clone, 0);
    assert_eq!(report["shallow"], true, "{stdout}");
    let mut command = sandbox.envsift(&clone);
    command.arg("panic");
    let (_, stderr) = run(&mut command, 0);
    assert!(stderr.contains("git fetch --unshallow"), "{stderr}");
}

#[test]
fn says_where_a_leaked_value_still_is() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    // `.env` stays behind as an untracked file, with the same key.
    let repo = leaked_on_a_branch(&sandbox, &key);
    sandbox.git(&repo, &["tag", "v1", "leak~1"]);
    sandbox.git(&repo, &["update-ref", "refs/remotes/origin/leak", "leak"]);

    let (report, stdout) = panic_json(&sandbox, &repo, 1);
    assert!(!stdout.contains(&key), "{stdout}");
    let file = &report["files"][0];
    assert_eq!(file["leaks"][0]["inUse"], ".env", "{stdout}");
    let reach = json!({
        "pushed": ["origin/leak"],
        "tags": ["v1"],
        "local": ["leak"],
        "holding": ["v1"],
    });
    assert_eq!(file["reach"], reach, "{stdout}");

    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    let (stdout, _) = run(&mut command, 1);
    assert!(stdout.contains("still used in .env"), "{stdout}");
    let pushed = "Pushed, so others can have it: origin/leak.";
    assert!(stdout.contains(pushed), "{stdout}");
    assert_eq!(
        stdout.matches("as of your last fetch").count(),
        1,
        "{stdout}"
    );
}

#[test]
fn ticks_rotated_secrets_off_the_checklist() {
    let sandbox = Sandbox::new();
    let repo = leaked_on_a_branch(&sandbox, &stripe_live());
    let recover = |args: &[&str], code: i32| {
        let mut command = sandbox.envsift(&repo);
        command.arg("panic").args(args);
        run(&mut command, code)
    };
    let (_, stderr) = recover(&["done", "STRIPE_SECRET_KEY"], 2);
    assert!(stderr.contains("no rotation checklist"), "{stderr}");
    recover(&["--yes"], 1);
    recover(&["done", "NOT_THERE"], 2);
    let (stdout, stderr) = recover(&["done", "STRIPE_SECRET_KEY"], 0);
    assert!(stdout.contains("[x] STRIPE_SECRET_KEY in .env"), "{stdout}");
    // The `.env` that stayed behind has no new value yet.
    assert!(stderr.contains(".env still holds"), "{stderr}");

    let mut agent = sandbox.envsift(&repo);
    agent
        .args(["panic", "done", "STRIPE_SECRET_KEY"])
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
    run(&mut agent, 3);
}

#[test]
fn prints_purge_steps_and_the_checklist() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    let repo = leaked_on_a_branch(&sandbox, &key);
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    let (stdout, stderr) = run(&mut command, 1);
    assert!(!stdout.contains(&key) && !stderr.contains(&key));
    let purge = "filter-repo --force --invert-paths --path .env";
    assert!(stdout.contains(purge), "{stdout}");
    assert!(stderr.contains("re-clone"), "{stderr}");
    let item = "[ ] STRIPE_SECRET_KEY in .env (Stripe)";
    assert!(stdout.contains(item), "{stdout}");
}

#[test]
fn searches_one_file_with_file() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    let repo = leaked_on_a_branch(&sandbox, &key);
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--json", "--file", ".env.example"]);
    let (stdout, _) = run(&mut command, 1);
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["files"][0]["path"], ".env.example");
    assert_eq!(report["files"][0]["leaks"], Value::Array(Vec::new()));
}

#[test]
fn reports_a_clean_history() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("clean");
    write(&repo.join(".env.example"), "PORT=\n");
    sandbox.git(&repo, &["add", ".env.example"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "template"]);
    let (report, _) = panic_json(&sandbox, &repo, 0);
    assert_eq!(report["files"], Value::Array(Vec::new()));
    assert!(!repo.join(".envsift").exists());
}

#[test]
fn finds_env_files_with_other_names() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let env = format!("STRIPE_SECRET_KEY={}\n", stripe_live());
    write(&repo.join("docker.env"), &env);
    write(&repo.join("worker").join(".dev.vars"), &env);
    sandbox.git(&repo, &["add", "-A"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "config"]);
    let (report, stdout) = panic_json(&sandbox, &repo, 1);
    let paths: Vec<&str> = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["docker.env", "worker/.dev.vars"], "{stdout}");
}

/// Runs the printed commands in a shell. CI has no `git filter-repo`, so `git filter-branch`
/// stands in for that one line: what counts is what the lines around it do.
#[cfg(unix)]
fn follow(sandbox: &Sandbox, repo: &Path) {
    let (report, _) = panic_json(sandbox, repo, 1);
    let branch = "filter-branch --force --tag-name-filter cat \
                  --index-filter 'git rm -q --cached --ignore-unmatch .env' -- --all";
    for command in report["commands"].as_array().unwrap() {
        let command = command.as_str().unwrap();
        let command = command.replace("filter-repo --force --invert-paths --path .env", branch);
        let mut shell = Command::new("sh");
        shell
            .args(["-c", &command])
            .current_dir(repo)
            .env("HOME", &sandbox.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_COMMITTER_NAME", "Test Author")
            .env("GIT_COMMITTER_EMAIL", "author@example.com")
            .env("FILTER_BRANCH_SQUELCH_WARNING", "1");
        run(&mut shell, 0);
    }
}

/// A repository with `.env` in its current commit, and work that is not committed.
#[cfg(unix)]
fn leaked_and_changed(sandbox: &Sandbox) -> PathBuf {
    let repo = sandbox.repo("shop");
    write(&repo.join("app.ts"), "one\n");
    let env = format!("STRIPE_SECRET_KEY={}\n", stripe_live());
    write(&repo.join(".env"), &env);
    sandbox.git(&repo, &["add", "-A"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "first"]);
    sandbox.git(&repo, &["tag", "v1"]);
    write(&repo.join("app.ts"), "one\nnot committed\n");
    write(&repo.join(".env"), "STRIPE_SECRET_KEY=rotated\n");
    repo
}

#[cfg(unix)]
fn kept_and_cleaned(sandbox: &Sandbox, repo: &Path, history: &Path) {
    let env = fs::read_to_string(repo.join(".env")).unwrap();
    assert_eq!(env, "STRIPE_SECRET_KEY=rotated\n");
    let work = fs::read_to_string(repo.join("app.ts")).unwrap();
    assert_eq!(work, "one\nnot committed\n");
    let left = sandbox.git(history, &["log", "--oneline", "--all", "--", ".env"]);
    assert_eq!(left, "");
}

#[cfg(unix)]
#[test]
fn the_steps_for_what_was_not_pushed_keep_the_files_of_the_folder() {
    let sandbox = Sandbox::new();
    let repo = leaked_and_changed(&sandbox);
    follow(&sandbox, &repo);
    kept_and_cleaned(&sandbox, &repo, &repo);
}

#[cfg(unix)]
#[test]
fn the_steps_for_what_was_pushed_clean_the_remote() {
    let sandbox = Sandbox::new();
    let repo = leaked_and_changed(&sandbox);
    let remote = sandbox.work.join("remote.git");
    sandbox.git(&sandbox.work, &["init", "-q", "--bare", "remote.git"]);
    sandbox.git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    sandbox.git(&repo, &["push", "-q", "origin", "main", "v1"]);
    follow(&sandbox, &repo);
    kept_and_cleaned(&sandbox, &repo, &remote);
}

/// Each remote is cleaned from its own clone, so that their branches stay their own.
#[cfg(unix)]
#[test]
fn the_steps_clean_every_remote_that_has_the_files() {
    let sandbox = Sandbox::new();
    let repo = leaked_and_changed(&sandbox);
    for name in ["origin", "fork"] {
        let bare = format!("{name}.git");
        sandbox.git(&sandbox.work, &["init", "-q", "--bare", &bare]);
        let url = sandbox.work.join(&bare);
        sandbox.git(&repo, &["remote", "add", name, url.to_str().unwrap()]);
        sandbox.git(&repo, &["push", "-q", name, "main", "v1"]);
    }
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    let (_, stderr) = run(&mut command, 1);
    assert!(stderr.contains("nobody may push"), "{stderr}");
    assert!(stderr.contains("the files (origin, fork)"), "{stderr}");
    follow(&sandbox, &repo);
    for bare in ["origin.git", "fork.git"] {
        kept_and_cleaned(&sandbox, &repo, &sandbox.work.join(bare));
    }
}

#[test]
fn names_the_other_worktrees_that_the_steps_leave_to_reset() {
    let sandbox = Sandbox::new();
    let key = stripe_live();
    let repo = leaked_on_a_branch(&sandbox, &key);
    let side = sandbox.work.join("side");
    let side = side.to_str().unwrap();
    sandbox.git(&repo, &["worktree", "add", "-q", side, "leak"]);
    // `main` never had the file, so the steps do not touch a branch made from it.
    let apart = sandbox.work.join("apart");
    let apart = apart.to_str().unwrap();
    sandbox.git(
        &repo,
        &["worktree", "add", "-q", "-b", "other", apart, "main"],
    );
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    let (stdout, _) = run(&mut command, 1);
    let line = stdout
        .lines()
        .find(|line| line.starts_with("Run `git reset` in "));
    let line = line.expect("a line about the other worktree");
    assert!(line.contains("side") && !line.contains("apart"), "{line}");
}

/// No branch of a remote says which has the tag, and rewriting one that never had it changes
/// its commit ids for nothing.
#[cfg(unix)]
#[test]
fn rewrites_only_origin_when_only_a_tag_leads_to_the_files() {
    let sandbox = Sandbox::new();
    let repo = leaked_and_changed(&sandbox);
    for name in ["upstream", "origin"] {
        let bare = format!("{name}.git");
        sandbox.git(&sandbox.work, &["init", "-q", "--bare", &bare]);
        let url = sandbox.work.join(&bare);
        sandbox.git(&repo, &["remote", "add", name, url.to_str().unwrap()]);
    }
    sandbox.git(&repo, &["push", "-q", "origin", "v1"]);
    let (report, _) = panic_json(&sandbox, &repo, 1);
    let commands = report["commands"].to_string();
    assert!(commands.contains("get-url origin"), "{commands}");
    assert!(!commands.contains("get-url upstream"), "{commands}");
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    let (_, stderr) = run(&mut command, 1);
    assert!(stderr.contains("upstream may have the tag"), "{stderr}");
}

#[test]
fn judges_committed_env_files_by_what_they_hold() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join("gh.env"), "# only a comment\n");
    let settings = "NEXT_PUBLIC_WEBAPP_URL=http://localhost:3000\n";
    write(&repo.join("test").join(".env.test"), settings);
    #[cfg(unix)]
    std::os::unix::fs::symlink("gh.env", repo.join(".env")).unwrap();
    sandbox.git(&repo, &["add", "-A"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "settings"]);
    let (report, stdout) = panic_json(&sandbox, &repo, 0);
    assert_eq!(report["files"], json!([]), "{stdout}");
    assert_eq!(report["commands"], json!([]), "{stdout}");
    let harmless = json!(["gh.env", "test/.env.test"]);
    assert_eq!(report["harmless"], harmless, "{stdout}");
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    let (stdout, stderr) = run(&mut command, 0);
    assert!(stdout.contains("No env files with real values"), "{stdout}");
    assert!(
        stderr.contains("no secret found in any version: gh.env, test/.env.test."),
        "{stderr}"
    );
    assert!(!stderr.contains("rotate"), "{stderr}");
    assert!(!repo.join(".gitignore").exists());

    // One that has a secret is the only one to purge, also without a provider's format.
    write(&repo.join("db.env"), "DB_PASS=correct-horse-7\n");
    sandbox.git(&repo, &["add", "-A"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "database"]);
    let (report, stdout) = panic_json(&sandbox, &repo, 1);
    assert_eq!(report["files"].as_array().unwrap().len(), 1, "{stdout}");
    assert_eq!(report["files"][0]["leaks"][0]["variable"], "DB_PASS");
}

#[test]
fn says_what_it_changes_and_asks_for_no_rotation_without_a_secret() {
    let sandbox = Sandbox::new();
    let repo = leaked_on_a_branch(&sandbox, &stripe_live());
    let recover = |args: &[&str]| {
        let mut command = sandbox.envsift(&repo);
        command.args(["panic", "--yes"]).args(args);
        run(&mut command, 1).1
    };
    let stderr = recover(&["--file", ".env.example"]);
    assert!(!stderr.contains("every secret below"), "{stderr}");
    let added = "Added .envsift/panic-state.json to .gitignore.";
    assert!(stderr.contains(added), "{stderr}");
    let stderr = recover(&[]);
    assert!(stderr.contains("rotate every secret below"), "{stderr}");
    assert!(!stderr.contains(added), "{stderr}");
}

#[cfg(unix)]
#[test]
fn an_agent_in_a_terminal_is_not_asked_what_is_rotated() {
    let sandbox = Sandbox::new();
    let repo = leaked_on_a_branch(&sandbox, &stripe_live());
    let mut agent = sandbox.envsift(&repo);
    agent
        .arg("panic")
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
    let output = terminal::in_terminal(&agent, &[]);
    let screen = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{screen}");
    assert!(!screen.contains("Rotated?"), "{screen}");
    let note = "Only the person who rotated a secret can tick it off.";
    assert!(screen.contains(note), "{screen}");
    assert!(screen.contains("[ ] STRIPE_SECRET_KEY"), "{screen}");
}
