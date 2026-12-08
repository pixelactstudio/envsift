//! `envsift setup --yes` on a project with decorators and a compose file.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod opsb_common;

use opsb_common::{Project, output, stdout};
use serde_json::{Value, json};

fn env_value(text: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    text.lines()
        .rev()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(|value| value.trim_matches('"').to_owned())
}

#[test]
fn fills_values_from_compose_generators_and_defaults() {
    let project = Project::fixture("setup-stack");
    let out = stdout(project.envsift().args(["setup", "--yes", "--json"]), 0);
    let report: Value = serde_json::from_str(&out).unwrap();

    assert_eq!(
        report["filled"],
        json!([
            { "name": "DATABASE_URL", "source": "compose:db" },
            { "name": "REDIS_URL", "source": "compose:cache" },
            { "name": "SESSION_SECRET", "source": "generated" },
            { "name": "PORT", "source": "default" },
            { "name": "SMTP_PORT", "source": "compose:mail" },
        ])
    );
    assert_eq!(
        report["skipped"],
        json!(["SENTRY_DSN", "STRIPE_SECRET_KEY"])
    );
    assert_eq!(report["written"], json!(true));

    let env = project.read(".env");
    assert_eq!(
        env_value(&env, "DATABASE_URL").as_deref(),
        Some("postgres://app:local-dev-only@localhost:5433/app")
    );
    assert_eq!(
        env_value(&env, "REDIS_URL").as_deref(),
        Some("redis://localhost:6380")
    );
    assert_eq!(env_value(&env, "PORT").as_deref(), Some("3000"));
    assert_eq!(env_value(&env, "SMTP_PORT").as_deref(), Some("1025"));
    let secret = env_value(&env, "SESSION_SECRET").unwrap();
    assert_eq!(secret.len(), 64);
    assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));

    // Names only on stdout: no value may show up.
    assert!(!out.contains(&secret));
    assert!(!out.contains("local-dev-only"));

    let gitignore = project.read(".gitignore");
    assert!(
        gitignore
            .lines()
            .any(|line| matches!(line.trim(), ".env" | "/.env")),
        "{gitignore}"
    );
}

#[test]
fn keeps_existing_values_and_the_rest_of_the_file() {
    let project = Project::fixture("setup-stack");
    project.write(
        ".env",
        "# my notes\nDATABASE_URL=postgres://me@localhost/mine\nEXTRA=1\nSESSION_SECRET=\n",
    );
    let out = stdout(project.envsift().args(["setup", "--yes", "--json"]), 0);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["kept"], json!(["DATABASE_URL"]));

    let env = project.read(".env");
    assert!(env.starts_with("# my notes\nDATABASE_URL=postgres://me@localhost/mine\nEXTRA=1\n"));
    assert_eq!(
        env_value(&env, "SESSION_SECRET").as_deref().map(str::len),
        Some(64)
    );
    assert_eq!(env.matches("DATABASE_URL=").count(), 1);
}

#[test]
fn fails_without_writing_when_a_required_value_is_unknown() {
    let project = Project::empty();
    project.write(
        ".env.example",
        "# @docs https://example.com/keys\nPAYMENT_API_KEY=\n# @type=port\nPORT=8080\n",
    );
    let out = output(project.envsift().args(["setup", "--yes"]), 3);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("PAYMENT_API_KEY (see https://example.com/keys)"),
        "{stderr}"
    );
    assert!(!project.root.join(".env").exists());
}

#[test]
fn asks_for_yes_without_a_terminal() {
    let project = Project::fixture("setup-stack");
    output(project.envsift().arg("setup"), 2);
    assert!(!project.root.join(".env").exists());
}
