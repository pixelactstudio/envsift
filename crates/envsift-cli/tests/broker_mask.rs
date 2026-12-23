//! `envsift mask` on temporary projects. The commands run through `sh`, so these tests are
//! Unix only.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod broker_common;

use broker_common::{Project, assert_hidden, run_expecting, secret};

#[test]
fn mask_hides_env_file_and_process_values() {
    let project = Project::empty();
    let file_secret = secret("file", 30);
    let local_secret = secret("local", 30);
    let shell_secret = secret("shell", 30);
    project.write(".env", &format!("API_TOKEN={file_secret}\n"));
    project.write(".env.local", &format!("WEBHOOK_SECRET={local_secret}\n"));
    project.write(".env.example", "EXAMPLE_ONLY=placeholder-text\n");
    let script = format!(
        "echo {file_secret}; echo {local_secret} >&2; echo \"$DEPLOY_API_TOKEN\"; \
         echo \"$GREETING_TEXT\"; echo placeholder-text"
    );
    let (stdout, stderr) = run_expecting(
        project
            .envsift()
            .env("DEPLOY_API_TOKEN", &shell_secret)
            .env("GREETING_TEXT", "plainly-visible-words")
            .args(["mask", "--", "sh", "-c", &script]),
        0,
    );
    assert_eq!(
        stdout,
        "[API_TOKEN]\n[DEPLOY_API_TOKEN]\nplainly-visible-words\nplaceholder-text\n"
    );
    assert_eq!(stderr, "[WEBHOOK_SECRET]\n");
    assert_hidden(
        &format!("{stdout}{stderr}"),
        &[&file_secret, &local_secret, &shell_secret],
    );
}

#[test]
fn mask_keeps_configuration_readable() {
    let project = Project::empty();
    project.write(
        ".env",
        "NODE_ENV=development\nREGION=us-east-1\nAPP_URL=http://localhost:3000\n\
         DATABASE_URL=postgres://postgres:postgres@localhost:5432/app\n",
    );
    let line = "development us-east-1 http://localhost:3000 connecting to postgres";
    let (stdout, _) = run_expecting(project.envsift().args(["mask", "--", "echo", line]), 0);
    assert_eq!(stdout.trim_end(), line);
}

#[test]
fn mask_preserves_the_exit_code() {
    let project = Project::empty();
    let token = secret("exit", 24);
    project.write(".env", &format!("API_TOKEN={token}\n"));
    let script = format!("echo {token}; exit 42");
    let (stdout, _) = run_expecting(
        project.envsift().args(["mask", "--", "sh", "-c", &script]),
        42,
    );
    assert_eq!(stdout, "[API_TOKEN]\n");
    run_expecting(project.envsift().args(["mask", "--", "true"]), 0);
}

#[test]
fn mask_reports_a_missing_program() {
    let project = Project::empty();
    let (_, stderr) = run_expecting(
        project
            .envsift()
            .args(["mask", "--", "envsift-no-such-program"]),
        3,
    );
    assert!(stderr.contains("envsift-no-such-program"), "{stderr}");
}

#[test]
fn says_which_env_file_it_could_not_read() {
    let project = Project::empty();
    let env = std::fs::File::create(project.root.join(".env")).unwrap();
    env.set_len(8 * 1024 * 1024 + 1).unwrap();
    for (command, effect) in [("mask", "hidden"), ("exec", "used")] {
        let (stdout, stderr) =
            run_expecting(project.envsift().args([command, "--", "echo", "done"]), 0);
        assert_eq!(stdout, "done\n");
        let warning =
            format!(".env was not read (larger than 8 MB), so its values are not {effect}");
        assert!(stderr.contains(&warning), "{stderr}");
    }
}
