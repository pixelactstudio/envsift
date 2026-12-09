//! System test: hooks installed by `envsift guard install` make a real `git commit` fail when a
//! live secret is staged, and let a clean commit through.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod ops_common;

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use ops_common::{Sandbox, describe, run, stripe_live, write};

/// `PATH` with the folder of the built `envsift` binary first, so hooks find it.
fn path_with_envsift() -> std::ffi::OsString {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_envsift"));
    let mut paths = vec![binary.parent().unwrap().to_path_buf()];
    if let Some(existing) = env::var_os("PATH") {
        paths.extend(env::split_paths(&existing));
    }
    env::join_paths(paths).unwrap()
}

/// `git commit` with the hooks enabled and envsift on `PATH`.
fn commit(sandbox: &Sandbox, repo: &Path, message: &str) -> std::process::Output {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=Test Author"])
        .args(["-c", "user.email=author@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["commit", "-q", "-m", message])
        .env("PATH", path_with_envsift())
        .env("HOME", &sandbox.home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ENVSIFT_TELEMETRY", "0")
        .env("ENVSIFT_CONFIG_DIR", sandbox.config())
        .env("ENVSIFT_STATE_DIR", sandbox.config().join("state"))
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
}

#[test]
fn git_commit_rejects_a_staged_secret() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    run(sandbox.envsift(&repo).args(["guard", "install"]), 0);

    let key = stripe_live();
    let source = format!("export const stripe = \"{key}\";\n");
    write(&repo.join("src").join("stripe.ts"), &source);
    sandbox.git(&repo, &["add", "src/stripe.ts"]);
    let rejected = commit(&sandbox, &repo, "add payments");
    assert!(!rejected.status.success(), "{}", describe(&rejected));
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    let blocked = "envsift guard blocked this commit";
    assert!(stderr.contains(blocked), "{stderr}");
    assert!(!stderr.contains(&key));
    let log = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-list", "--all", "--count"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "0");

    sandbox.git(&repo, &["rm", "-q", "--cached", "src/stripe.ts"]);
    write(&repo.join(".env.example"), "STRIPE_SECRET_KEY=\n");
    sandbox.git(&repo, &["add", ".env.example"]);
    let accepted = commit(&sandbox, &repo, "add env template");
    assert!(accepted.status.success(), "{}", describe(&accepted));
}
