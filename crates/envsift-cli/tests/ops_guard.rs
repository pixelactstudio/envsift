//! `envsift guard`: installing hooks next to existing ones, and the pre-commit and post-merge
//! checks against temporary git repositories.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod ops_common;

use std::fs;
use std::path::Path;

use envsift_crypto::encoding::b64url_encode;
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

/// Made up, and nothing a provider rule knows.
fn generated() -> String {
    ["q7Rk2mXw", "9PzL4vNs", "T6hYb3Jd"].concat()
}

#[test]
fn pre_commit_blocks_secrets_without_a_provider_format() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let secret = generated();
    let google = format!("AIza{}", "Sy7a9".repeat(7));
    let header = b64url_encode(br#"{"alg":"HS256"}"#);
    let payload = b64url_encode(br#"{"sub":"42"}"#);
    let token = format!("{header}.{payload}.c2lnbmF0dXJlMDAw");
    let url = format!("postgres://app:{secret}@db.acme.io/app");
    let files = [
        ("src/db.ts", format!("export const url = \"{url}\";\n")),
        ("src/maps.ts", format!("export const key = \"{google}\";\n")),
        ("src/auth.ts", format!("export const s = \"{token}\";\n")),
        ("deploy/prod.yaml", format!("API_SECRET: {secret}\n")),
    ];
    for (path, text) in &files {
        write(&repo.join(path), text);
    }
    sandbox.git(&repo, &["add", "-A"]);
    let (stdout, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    for (path, _) in &files {
        let at = format!("{path}:1:");
        assert!(stderr.contains(&at), "{at}: {stderr}");
    }
    for value in [&secret, &google, &token] {
        assert!(!stderr.contains(value) && !stdout.contains(value));
    }
}

#[test]
fn pre_commit_blocks_a_value_pasted_from_a_local_env_file() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let password = ["Vd8!pLq2", "+xWm5rTz"].concat();
    write(&repo.join(".gitignore"), ".env\n");
    write(&repo.join(".env"), &format!("DB_PASSWORD={password}\n"));
    let code = format!("connect(\"{password}\");\n");
    write(&repo.join("src").join("db.ts"), &code);
    sandbox.git(&repo, &["add", "-A"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    assert!(stderr.contains("src/db.ts:1:"), "{stderr}");
    assert!(stderr.contains("copy of DB_PASSWORD in .env"), "{stderr}");
    assert!(!stderr.contains(&password));
}

#[test]
fn pre_commit_warns_about_what_it_is_not_sure_of() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let compose = "services:\n  db:\n    environment:\n      \
                   POSTGRES_PASSWORD: Winter2024pass\n";
    write(&repo.join("docker-compose.yml"), compose);
    sandbox.git(&repo, &["add", "-A"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 0);
    assert!(stderr.contains("Worth a look"), "{stderr}");
    assert!(stderr.contains("docker-compose.yml:4:"), "{stderr}");
    assert!(!stderr.contains("Winter2024pass"), "{stderr}");
}

#[test]
fn pre_commit_looks_only_at_added_lines() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let line = format!("const a = \"{}\";\n", stripe_live());
    let file = repo.join("config.js");
    write(&file, &line);
    sandbox.git(&repo, &["add", "config.js"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "old"]);
    write(&file, &format!("{line}const b = 1;\n"));
    sandbox.git(&repo, &["add", "config.js"]);
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);
}

#[test]
fn fake_keys_from_the_proxy_are_not_leaks() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let fake = envsift_proxy::fake_for(None, &stripe_live()).unwrap();
    let env = format!("STRIPE_SECRET_KEY={fake}\n");
    write(&repo.join("docs").join("setup.sh"), &env);
    sandbox.git(&repo, &["add", "-A"]);
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);
    guard(&sandbox, &repo, &["scan"], 0);
}

#[test]
fn scan_checks_every_file_git_would_keep() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let (stdout, _) = guard(&sandbox, &repo, &["scan"], 0);
    assert!(stdout.contains("No secrets found"), "{stdout}");

    let key = stripe_live();
    let source = format!("const key = \"{key}\";\n");
    write(&repo.join("src").join("pay.ts"), &source);
    sandbox.git(&repo, &["add", "-A"]);
    sandbox.git(&repo, &["commit", "-q", "-m", "pay"]);
    write(&repo.join(".gitignore"), "ignored/\n");
    write(&repo.join("ignored").join("pay.ts"), &source);
    let (stdout, _) = guard(&sandbox, &repo, &["scan", "--json"], 1);
    assert!(!stdout.contains(&key), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let blocked = report["blocked"].as_array().unwrap();
    assert_eq!(blocked.len(), 1, "{stdout}");
    assert_eq!(blocked[0]["path"], "src/pay.ts");
    assert_eq!(blocked[0]["line"], 1);

    guard(&sandbox, &repo, &["scan", "src/pay.ts"], 1);
}
