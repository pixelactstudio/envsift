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
    let env = format!("DB_PASSWORD={}\n", password());
    write(&repo.join(".env"), &env);
    sandbox.git(&repo, &["add", ".env"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    let expected = ".env: env file with real values";
    assert!(stderr.contains(expected), "{stderr}");
    assert!(stderr.contains("git commit --no-verify"), "{stderr}");
    assert!(!stderr.contains(&password()), "{stderr}");
}

/// Env files are judged by what they hold: settings and encrypted values may be committed.
#[test]
fn pre_commit_lets_env_files_without_secrets_through() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(
        &repo.join(".env"),
        "PORT=3000\nDATABASE_URL=postgres://db/app\n",
    );
    let locked = "DOTENV_PUBLIC_KEY_PRODUCTION=03a1\nAPI_SECRET=encrypted:BDqDBJiC4iuf\n";
    write(&repo.join(".env.production"), locked);
    sandbox.git(&repo, &["add", "-A"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 0);
    assert!(stderr.contains(".env: env file, check"), "{stderr}");
    assert!(!stderr.contains(".env.production"), "{stderr}");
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
fn password() -> String {
    ["Vd8!pLq2", "+xWm5rTz"].concat()
}

/// The paths of the findings in a JSON list, sorted.
fn paths(findings: &serde_json::Value) -> Vec<&str> {
    let findings = findings.as_array().unwrap();
    let mut paths: Vec<&str> = findings
        .iter()
        .map(|finding| finding["path"].as_str().unwrap())
        .collect();
    paths.sort_unstable();
    paths
}

fn commit_all(sandbox: &Sandbox, repo: &Path, message: &str) {
    sandbox.git(repo, &["add", "-A"]);
    sandbox.git(repo, &["commit", "-q", "-m", message]);
}

/// Sets what an agent sets for the commands it runs.
fn mark_as_agent(command: &mut std::process::Command) {
    command
        .env("CLAUDECODE", "1")
        .env("CLAUDE_CODE_CHILD_SESSION", "1");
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
    // A generated value behind a secret-looking name is only a warning.
    let (stdout, _) = guard(&sandbox, &repo, &["scan", "--json"], 1);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        paths(&report["blocked"]),
        ["src/auth.ts", "src/db.ts", "src/maps.ts"]
    );
    assert_eq!(paths(&report["warnings"]), ["deploy/prod.yaml"]);
}

#[test]
fn pre_commit_blocks_a_value_pasted_from_a_local_env_file() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let password = password();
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

/// A provider key in a test only warns, unless it is the real one from an env file.
#[test]
fn pre_commit_blocks_a_local_key_copied_into_a_test() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let key = stripe_live();
    let env = format!("STRIPE_SECRET_KEY={key}\n");
    let code = format!("const key = \"{key}\";\n");
    write(&repo.join(".gitignore"), ".env\n");
    write(&repo.join(".env"), &env);
    write(&repo.join("test").join("pay.ts"), &code);
    sandbox.git(&repo, &["add", "-A"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    assert!(stderr.contains("test/pay.ts:1:"), "{stderr}");
    assert!(
        stderr.contains("copy of STRIPE_SECRET_KEY in .env"),
        "{stderr}"
    );
    assert!(!stderr.contains(&key), "{stderr}");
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

#[test]
fn settings_of_env_files_are_not_secrets() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let model = "claude-3-5-sonnet-20241022";
    let env = format!("ANTHROPIC_MODEL={model}\nCACHE_KEY=acme-shop-v1\n");
    write(&repo.join(".gitignore"), ".env\n");
    write(&repo.join(".env"), &env);
    let code = format!("const model = \"{model}\";\nconst key = \"acme-shop-v1\";\n");
    write(&repo.join("src").join("ai.ts"), &code);
    sandbox.git(&repo, &["add", "-A"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 0);
    assert_eq!(stderr, "");
}

#[test]
fn pre_commit_follows_renames() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let line = format!("const a = \"{}\";\n", stripe_live());
    let text = format!("{line}const b = 1;\nconst c = 2;\n");
    write(&repo.join("old.js"), &text);
    commit_all(&sandbox, &repo, "old");
    // Moved as it is: nothing in it is new.
    sandbox.git(&repo, &["mv", "old.js", "new.js"]);
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);
    // Moved and edited: only the added line counts.
    write(&repo.join("new.js"), &format!("{text}{line}"));
    sandbox.git(&repo, &["add", "new.js"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    assert!(stderr.contains("new.js:4:"), "{stderr}");
    assert!(!stderr.contains("new.js:1:"), "{stderr}");
}

#[test]
fn pre_commit_reads_the_diff_whatever_git_is_set_to() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join("app.js"), "const a = 1;\nconst b = 2;\n");
    write(&repo.join("dep.js"), "const c = 3;\n");
    commit_all(&sandbox, &repo, "base");
    let settings = [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.renames", "copies"),
        ("diff.submodule", "log"),
        ("diff.interHunkContext", "8"),
        ("core.quotePath", "true"),
    ];
    for (name, value) in settings {
        sandbox.git(&repo, &["config", name, value]);
    }
    let line = format!("const key = \"{}\";\n", stripe_live());
    write(
        &repo.join("app.js"),
        &format!("const a = 1;\nconst b = 2;\n{line}"),
    );
    write(&repo.join("café.js"), &line);
    write(&repo.join("empty.js"), "");
    sandbox.git(&repo, &["add", "-A"]);
    write(&repo.join("later.js"), &line);
    sandbox.git(&repo, &["add", "-N", "later.js"]);
    // A submodule that is added, and a file that becomes one, without cloning any.
    let gitlink = "160000,0123456789012345678901234567890123456789";
    let added = format!("{gitlink},vendor");
    sandbox.git(&repo, &["update-index", "--add", "--cacheinfo", &added]);
    sandbox.git(&repo, &["rm", "-q", "--cached", "dep.js"]);
    let replaced = format!("{gitlink},dep.js");
    sandbox.git(&repo, &["update-index", "--add", "--cacheinfo", &replaced]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    assert!(stderr.contains("app.js:3:"), "{stderr}");
    assert!(stderr.contains("café.js:1:"), "{stderr}");
    assert!(!stderr.contains("later.js"), "{stderr}");
}

#[test]
fn pre_commit_is_not_widened_by_the_environment() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let line = format!("const a = \"{}\";\n", stripe_live());
    write(&repo.join("config.js"), &line);
    commit_all(&sandbox, &repo, "old");
    write(&repo.join("config.js"), &format!("{line}const b = 1;\n"));
    sandbox.git(&repo, &["add", "config.js"]);
    let mut command = sandbox.envsift(&repo);
    command
        .args(["guard", "run", "pre-commit"])
        .env("GIT_DIFF_OPTS", "--unified=3");
    run(&mut command, 0);
}

/// Commits through the installed hook, which finds `envsift` on PATH.
#[cfg(unix)]
fn commit_with_hook(sandbox: &Sandbox, repo: &Path, args: &[&str]) -> (bool, String) {
    let envsift = Path::new(env!("CARGO_BIN_EXE_envsift"));
    let folder = envsift.parent().unwrap().display();
    let path = format!("{folder}:{}", std::env::var("PATH").unwrap());
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(["-c", "user.name=Test Author"])
        .args(["-c", "user.email=author@example.com"])
        .args(["-c", "commit.gpgsign=false", "commit", "-m", "change"])
        .args(args)
        .env("PATH", path)
        .env("HOME", &sandbox.home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ENVSIFT_HOME", &sandbox.home)
        .env("ENVSIFT_CONFIG_DIR", sandbox.config())
        .env("ENVSIFT_STATE_DIR", sandbox.config().join("state"))
        .env("ENVSIFT_TELEMETRY", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.success(), stderr)
}

#[cfg(unix)]
#[test]
fn the_hook_checks_what_commit_a_and_commit_path_commit() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join("app.js"), "const a = 1;\n");
    commit_all(&sandbox, &repo, "base");
    guard(&sandbox, &repo, &["install"], 0);
    let changed = format!("const a = 1;\nconst key = \"{}\";\n", stripe_live());
    write(&repo.join("app.js"), &changed);
    // Nothing is staged: git gives the hook an index of its own.
    for args in [["-a"], ["app.js"]] {
        let (committed, stderr) = commit_with_hook(&sandbox, &repo, &args);
        assert!(!committed, "{stderr}");
        assert!(stderr.contains("app.js:2:"), "{stderr}");
    }
}

#[test]
fn pre_commit_stops_a_commit_it_cannot_check() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join("app.js"), "const a = 1;\n");
    sandbox.git(&repo, &["add", "app.js"]);
    sandbox.git(&repo, &["config", "diff.algorithm", "none such"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 3);
    assert!(stderr.contains("git commit --no-verify"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn pre_commit_checks_a_link_that_became_a_file() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let link = repo.join("link.js");
    write(&repo.join("real.js"), "const a = 1;\n");
    std::os::unix::fs::symlink("real.js", &link).unwrap();
    commit_all(&sandbox, &repo, "link");
    fs::remove_file(&link).unwrap();
    write(&link, &format!("const key = \"{}\";\n", stripe_live()));
    sandbox.git(&repo, &["add", "link.js"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    assert!(stderr.contains("link.js:1:"), "{stderr}");
}

#[test]
fn a_merge_reports_only_what_it_adds() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let app = repo.join("app.js");
    write(&app, "const a = 1;\n");
    commit_all(&sandbox, &repo, "base");
    sandbox.git(&repo, &["checkout", "-q", "-b", "other"]);
    let leak = format!("const key = \"{}\";\n", stripe_live());
    write(&repo.join("leak.js"), &leak);
    commit_all(&sandbox, &repo, "leak");
    sandbox.git(&repo, &["checkout", "-q", "-"]);
    write(&app, "const a = 2;\n");
    commit_all(&sandbox, &repo, "change");
    sandbox.git(&repo, &["merge", "-q", "--no-commit", "--no-ff", "other"]);
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);

    write(&app, &format!("const a = 2;\n{leak}"));
    sandbox.git(&repo, &["add", "app.js"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    assert!(stderr.contains("app.js:2:"), "{stderr}");
    assert!(!stderr.contains("leak.js"), "{stderr}");
}

#[test]
fn a_linked_worktree_reads_the_env_file_of_the_main_one() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    write(&repo.join(".gitignore"), ".env\n");
    commit_all(&sandbox, &repo, "base");
    let env = format!("DB_PASSWORD={}\n", password());
    write(&repo.join(".env"), &env);
    let linked = sandbox.work.join("linked");
    let path = linked.to_str().unwrap();
    sandbox.git(&repo, &["worktree", "add", "-q", "-b", "feature", path]);
    let code = format!("connect(\"{}\");\n", password());
    write(&linked.join("db.ts"), &code);
    sandbox.git(&linked, &["add", "db.ts"]);
    let (_, stderr) = guard(&sandbox, &linked, &["run", "pre-commit"], 1);
    assert!(stderr.contains("copy of DB_PASSWORD in "), "{stderr}");
    assert!(!stderr.contains(&password()), "{stderr}");
}

#[test]
fn reads_utf16_and_names_files_it_does_not_check() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let script = format!("$env:STRIPE_KEY = \"{}\"\r\n", stripe_live());
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(script.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(repo.join("deploy.ps1"), bytes).unwrap();
    fs::write(repo.join("dump.sql"), vec![b'a'; 11 * 1024 * 1024]).unwrap();
    sandbox.git(&repo, &["add", "-A"]);
    let (_, stderr) = guard(&sandbox, &repo, &["run", "pre-commit"], 1);
    assert!(stderr.contains("deploy.ps1:1:"), "{stderr}");
    assert!(stderr.contains("dump.sql"), "{stderr}");
    let (stdout, _) = guard(&sandbox, &repo, &["scan", "--json"], 1);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["skipped"][0], "dump.sql", "{stdout}");
    assert_eq!(report["filesChecked"], 1, "{stdout}");
    // Nothing found in the rest is not the same as nothing found.
    fs::remove_file(repo.join("deploy.ps1")).unwrap();
    let (stdout, _) = guard(&sandbox, &repo, &["scan"], 0);
    let title = "No secrets found in what could be read";
    assert!(stdout.contains(title), "{stdout}");
}

#[cfg(unix)]
#[test]
fn scan_names_the_folders_it_may_not_open() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let locked = repo.join("locked");
    write(&locked.join("app.js"), "const a = 1;\n");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Root opens it all the same.
    let open = fs::read_dir(&locked).is_ok();
    let report = (!open).then(|| guard(&sandbox, &repo, &["scan", "--json"], 0).0);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if let Some(stdout) = report {
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(report["skipped"][0], "locked/", "{stdout}");
    }
}

#[cfg(unix)]
#[test]
fn runs_no_command_that_the_config_of_the_repository_names() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let env = format!("STRIPE_SECRET_KEY={}\n", stripe_live());
    write(&repo.join(".env"), &env);
    commit_all(&sandbox, &repo, "config");
    write(&repo.join("app.js"), "const a = 1;\n");
    sandbox.git(&repo, &["add", "app.js"]);
    let ran = sandbox.work.join("ran");
    let monitor = sandbox.work.join("monitor.sh");
    let script = format!("#!/bin/sh\ntouch '{}'\n", ran.display());
    write(&monitor, &script);
    fs::set_permissions(&monitor, fs::Permissions::from_mode(0o755)).unwrap();
    let monitor = monitor.display().to_string();
    sandbox.git(&repo, &["config", "core.fsmonitor", &monitor]);
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);
    guard(&sandbox, &repo, &["scan"], 1);
    let mut command = sandbox.envsift(&repo);
    command.args(["panic", "--yes"]);
    run(&mut command, 1);
    // 1 when they find something, which is not what is asked here.
    for args in [&["exposed"][..], &["check", "--base", "HEAD"][..]] {
        let output = sandbox.envsift(&repo).args(args).output().unwrap();
        assert!(matches!(output.status.code(), Some(0 | 1)), "{output:?}");
    }
    assert!(!ran.exists());
}

#[test]
fn allow_lets_one_value_through_and_only_that_one() {
    let sandbox = Sandbox::new();
    let repo = sandbox.repo("app");
    let pay = repo.join("src").join("pay.ts");
    write(&pay, &format!("const key = \"{}\";\n", stripe_live()));
    sandbox.git(&repo, &["add", "-A"]);

    let mut command = sandbox.envsift(&repo);
    command.args(["guard", "allow", "src/pay.ts"]);
    mark_as_agent(&mut command);
    let (_, stderr) = run(&mut command, 3);
    assert!(stderr.contains("a person has to do this"), "{stderr}");
    assert!(!repo.join(".guard-allow").exists());
    let mut command = sandbox.envsift(&repo);
    command.args(["guard", "run", "pre-commit"]);
    mark_as_agent(&mut command);
    let (_, stderr) = run(&mut command, 1);
    assert!(!stderr.contains("--no-verify"), "{stderr}");

    let args = ["allow", "src/pay.ts:1", "--reason", "a key for the demo"];
    guard(&sandbox, &repo, &args, 0);
    let list = fs::read_to_string(repo.join(".guard-allow")).unwrap();
    assert!(list.contains("src/pay.ts\tstripe-live-secret\t"), "{list}");
    assert!(!list.contains(&stripe_live()), "{list}");
    guard(&sandbox, &repo, &["run", "pre-commit"], 0);
    let (stdout, _) = guard(&sandbox, &repo, &["scan"], 0);
    assert!(stdout.contains("1 finding let through"), "{stdout}");

    // Another value in the same place is reported again.
    write(&pay, &format!("const key = \"{}x\";\n", stripe_live()));
    guard(&sandbox, &repo, &["scan"], 1);
    guard(&sandbox, &repo, &["allow", "missing.ts"], 2);
}
