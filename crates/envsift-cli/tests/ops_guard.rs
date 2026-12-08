//! `envsift guard`: installing hooks next to existing ones, and the pre-commit and post-merge
//! checks against temporary git repositories.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod ops_common;

use std::fs;
use std::path::Path;

use ops_common::{Sandbox, run, stripe_live, stripe_test, write};

const BEGIN: &str = "# >>> envsift guard >>>";

fn guard(sandbox: &Sandbox, repo: &Path, args: &[&str], code: i32) -> (String, String) {
    let mut command = sandbox.envsift(repo);
    command.arg("guard").args(args);
    run(&mut command, code)
}

#[test]
fn chains_an_existing_hook_and_uninstalls_only_its_block() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let hooks = repo.join(".git").join("hooks");
    let existing = "#!/bin/sh\necho existing hook\nexit 0\n";
    write(&hooks.join("pre-commit"), existing);

    let (stdout, _) = guard(&sandbox, &repo, &["install"], 0);
    assert!(stdout.contains("added to the existing"), "{stdout}");
    let chained = fs::read_to_string(hooks.join("pre-commit")).unwrap();
    let head = format!("#!/bin/sh\n{BEGIN}\n");
    assert!(chained.starts_with(&head), "{chained}");
    assert!(chained.contains("envsift guard run pre-commit || exit $?"));
    assert!(chained.ends_with("echo existing hook\nexit 0\n"));
    let merge = fs::read_to_string(hooks.join("post-merge")).unwrap();
    assert!(merge.contains("envsift guard run post-merge"));

    let (again, _) = guard(&sandbox, &repo, &["install"], 0);
    assert!(again.contains("already installed"), "{again}");
    let unchanged = fs::read_to_string(hooks.join("pre-commit")).unwrap();
    assert_eq!(unchanged, chained);

    guard(&sandbox, &repo, &["uninstall"], 0);
    let restored = fs::read_to_string(hooks.join("pre-commit")).unwrap();
    assert_eq!(restored, existing);
    assert!(!hooks.join("post-merge").exists());
    assert!(!hooks.join("post-checkout").exists());
}

#[test]
fn installs_into_husky_hooks() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("web");
    write(&repo.join(".husky").join("pre-commit"), "npx lint-staged\n");
    sandbox.git(&repo, &["config", "core.hooksPath", ".husky/_"]);

    let (stdout, _) = guard(&sandbox, &repo, &["install"], 0);
    assert!(stdout.contains(".husky/pre-commit"), "{stdout}");
    let husky = repo.join(".husky");
    let hook = fs::read_to_string(husky.join("pre-commit")).unwrap();
    assert!(hook.starts_with(BEGIN), "{hook}");
    assert!(hook.ends_with("npx lint-staged\n"));
    assert!(husky.join("post-merge").exists());
    assert!(!repo.join(".git").join("hooks").join("pre-commit").exists());
}

#[test]
fn prints_lefthook_config_instead_of_writing_files() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("api");
    write(&repo.join("lefthook.yml"), "pre-push:\n  commands: {}\n");
    let (stdout, stderr) = guard(&sandbox, &repo, &["install"], 0);
    assert!(stderr.contains("lefthook"), "{stderr}");
    let expected = "run: envsift guard run pre-commit";
    assert!(stdout.contains(expected), "{stdout}");
    assert!(!repo.join(".git").join("hooks").join("pre-commit").exists());
}

#[test]
fn pre_commit_blocks_a_staged_env_file() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join(".env"), "DATABASE_URL=postgres://db/app\n");
    sandbox.git(&repo, &["add", ".env"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    let expected = ".env: env file with real values";
    assert!(stderr.contains(expected), "{stderr}");
    assert!(stderr.contains("git commit --no-verify"), "{stderr}");
}

#[test]
fn pre_commit_blocks_a_staged_live_secret() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let key = stripe_live();
    let source = format!("const key = \"{key}\";\n");
    write(&repo.join("src").join("pay.ts"), &source);
    sandbox.git(&repo, &["add", "src/pay.ts"]);
    let (stdout, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    let expected = "src/pay.ts:1: Stripe live secret key";
    assert!(stderr.contains(expected), "{stderr}");
    assert!(!stderr.contains(&key) && !stdout.contains(&key));
}

#[test]
fn pre_commit_checks_the_staged_version() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let file = repo.join("config.js");
    write(&file, "module.exports = {};\n");
    sandbox.git(&repo, &["add", "config.js"]);
    // The secret is only in the working tree, not in what would be committed.
    let leaked = format!("module.exports = \"{}\";\n", stripe_live());
    write(&file, &leaked);
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);
}

#[test]
fn pre_commit_allows_templates_and_test_keys() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join(".env.example"), "STRIPE_SECRET_KEY=\n");
    let test_key = format!("STRIPE_SECRET_KEY={}\n", stripe_test());
    let team = repo.join(".envsift").join("development.env");
    write(&team, "A=enc:v1:x\n");
    write(&repo.join("test").join("fixture.env.txt"), &test_key);
    sandbox.git(&repo, &["add", "-A"]);
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);
}

#[test]
fn post_merge_lists_variables_missing_locally() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join(".env.example"), "DATABASE_URL=\nREDIS_URL=\n");
    write(&repo.join(".env"), "DATABASE_URL=postgres://db/app\n");
    let (_, stderr) = guard(&sandbox, &repo, &["run", "post-merge"], 0);
    assert!(stderr.contains("not set locally: REDIS_URL"), "{stderr}");

    let args = ["run", "post-checkout", "abc", "def", "0"];
    let (_, quiet) = guard(&sandbox, &repo, &args, 0);
    assert_eq!(quiet, "");
}
