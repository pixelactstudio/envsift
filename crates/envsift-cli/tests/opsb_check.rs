//! `envsift check` in temporary git repositories, with a mocked GitHub API for the comment.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod opsb_common;

use mockito::{Matcher, Server};
use opsb_common::{Project, fake_token, output, stdout};
use serde_json::{Value, json};

/// A repository on `main` with one documented variable, and a `feature` branch that starts
/// reading three more.
fn repository() -> Project {
    let project = Project::empty();
    project.write(".env.example", "DATABASE_URL=\n");
    project.write("src/app.js", "const db = process.env.DATABASE_URL;\n");
    project.init_git();
    project.git(&["checkout", "--quiet", "-b", "feature"]);
    project.write(
        "src/app.js",
        "const db = process.env.DATABASE_URL;\nconst stripe = process.env.STRIPE_KEY;\n",
    );
    project.write(
        "src/billing.js",
        "const url = process.env.PAYMENTS_URL;\nconst db = process.env.DATABASE_URL;\n",
    );
    project.commit_all("add billing");
    project
}

fn names(report: &Value) -> Vec<(String, bool)> {
    report["variables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variable| {
            (
                variable["name"].as_str().unwrap().to_owned(),
                variable["documented"].as_bool().unwrap(),
            )
        })
        .collect()
}

#[test]
fn finds_new_undocumented_variables() {
    let project = repository();
    let out = stdout(
        project
            .envsift()
            .args(["check", "--base", "main", "--json"]),
        1,
    );
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["passed"], json!(false));
    assert_eq!(report["changedFiles"], json!(2));
    assert_eq!(
        names(&report),
        [
            ("DATABASE_URL".to_owned(), true),
            ("PAYMENTS_URL".to_owned(), false),
            ("STRIPE_KEY".to_owned(), false),
        ]
    );
    let stripe = &report["variables"][2];
    assert_eq!(stripe["file"], json!("src/app.js"));
    assert_eq!(stripe["line"], json!(2));
}

#[test]
fn prints_markdown() {
    let project = repository();
    let out = stdout(project.envsift().args(["check", "--base", "main"]), 1);
    assert!(
        out.starts_with("<!-- envsift-check -->\n## EnvSift check\n"),
        "{out}"
    );
    assert!(
        out.contains("✗ 2 new environment variable(s) are not in `.env.example`"),
        "{out}"
    );
    assert!(out.contains("| `STRIPE_KEY` | `src/app.js:2` |"), "{out}");
    assert!(
        out.contains("| `PAYMENTS_URL` | `src/billing.js:1` |"),
        "{out}"
    );
}

#[test]
fn passes_once_the_example_lists_them() {
    let project = repository();
    project.write(
        ".env.example",
        "DATABASE_URL=\nSTRIPE_KEY=\nPAYMENTS_URL=\n",
    );
    let out = stdout(project.envsift().args(["check", "--base", "main"]), 0);
    assert!(
        out.contains("✓ No new environment variables missing from `.env.example`."),
        "{out}"
    );
}

#[test]
fn ignores_variables_the_base_already_read() {
    let project = Project::empty();
    project.write(".env.example", "\n");
    project.write("src/app.js", "const db = process.env.LEGACY_URL;\n");
    project.init_git();
    project.git(&["checkout", "--quiet", "-b", "feature"]);
    project.write(
        "src/app.js",
        "// refactor\nconst db = process.env.LEGACY_URL;\n",
    );
    project.commit_all("refactor");
    let out = stdout(
        project
            .envsift()
            .args(["check", "--base", "main", "--json"]),
        0,
    );
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["variables"], json!([]));
}

/// Runs `check --github-comment` against `server` for pull request 7.
fn check_with_comment(project: &Project, server: &Server) -> String {
    let event = project.outside("event.json");
    std::fs::write(&event, r#"{ "pull_request": { "number": 7 } }"#).unwrap();
    let out = output(
        project
            .envsift()
            .args(["check", "--base", "main", "--github-comment"])
            .env("GITHUB_TOKEN", fake_token("gh_test_"))
            .env("GITHUB_REPOSITORY", "acme/shop")
            .env("GITHUB_EVENT_PATH", &event)
            .env("GITHUB_API_URL", server.url()),
        1,
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn first_page() -> Matcher {
    Matcher::AllOf(vec![
        Matcher::UrlEncoded("per_page".into(), "100".into()),
        Matcher::UrlEncoded("page".into(), "1".into()),
    ])
}

#[test]
fn creates_the_comment() {
    let project = repository();
    let mut server = Server::new();
    let list = server
        .mock("GET", "/repos/acme/shop/issues/7/comments")
        .match_query(first_page())
        .with_status(200)
        .with_body(r#"[{ "id": 1, "body": "Looks good" }]"#)
        .create();
    let create = server
        .mock("POST", "/repos/acme/shop/issues/7/comments")
        .match_header("authorization", Matcher::Regex("^Bearer gh_test_".into()))
        .match_body(Matcher::Regex("envsift-check.*STRIPE_KEY".into()))
        .with_status(201)
        .with_body(r#"{ "id": 2 }"#)
        .create();
    let stderr = check_with_comment(&project, &server);
    list.assert();
    create.assert();
    assert!(
        stderr.contains("Created the pull request comment."),
        "{stderr}"
    );
}

#[test]
fn updates_the_existing_comment() {
    let project = repository();
    let mut server = Server::new();
    let list = server
        .mock("GET", "/repos/acme/shop/issues/7/comments")
        .match_query(first_page())
        .with_status(200)
        .with_body(
            json!([
                { "id": 1, "body": "Looks good" },
                { "id": 42, "body": "<!-- envsift-check -->\n## EnvSift check\nold" },
            ])
            .to_string(),
        )
        .create();
    let update = server
        .mock("PATCH", "/repos/acme/shop/issues/comments/42")
        .match_body(Matcher::Regex("PAYMENTS_URL".into()))
        .with_status(200)
        .with_body(r#"{ "id": 42 }"#)
        .create();
    let create = server
        .mock("POST", "/repos/acme/shop/issues/7/comments")
        .expect(0)
        .create();
    let stderr = check_with_comment(&project, &server);
    list.assert();
    update.assert();
    create.assert();
    assert!(
        stderr.contains("Updated the pull request comment."),
        "{stderr}"
    );
}

#[test]
fn warns_instead_of_failing_when_the_comment_cannot_be_posted() {
    let project = repository();
    let mut server = Server::new();
    let _list = server.mock("GET", Matcher::Any).with_status(500).create();
    let stderr = check_with_comment(&project, &server);
    assert!(
        stderr.contains("could not post the pull request comment"),
        "{stderr}"
    );
}
