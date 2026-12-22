//! `envsift check` in temporary git repositories, with a mocked GitHub API for the comment.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod opsb_common;

#[cfg(unix)]
use std::fs;

#[cfg(unix)]
use envsift_cli::commands::check::git;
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
            ("PAYMENTS_URL".to_owned(), false),
            ("STRIPE_KEY".to_owned(), false),
        ]
    );
    let stripe = &report["variables"][1];
    assert_eq!(stripe["file"], json!("src/app.js"));
    assert_eq!(stripe["line"], json!(2));
    assert_eq!(stripe["example"], json!(".env.example"));
}

#[test]
fn prints_a_page() {
    let project = repository();
    let out = stdout(project.envsift().args(["check", "--base", "main"]), 1);
    let title = "┃ ✗ 2 new variables are in no example file\n";
    assert!(out.starts_with(title), "{out}");
    let rows = "PAYMENTS_URL  .env.example  src/billing.js:1  server\n\
                STRIPE_KEY    .env.example  src/app.js:2      server\n";
    assert!(out.contains(rows), "{out}");
    let compared = "Compared 2 changed files with main (";
    assert!(out.contains(compared), "{out}");
}

#[test]
fn prints_markdown() {
    let project = repository();
    let args = ["check", "--base", "main", "--markdown"];
    let out = stdout(project.envsift().args(args), 1);
    assert!(
        out.starts_with("<!-- envsift-check -->\n## EnvSift check\n"),
        "{out}"
    );
    assert!(
        out.contains("✗ 2 new variables are in no example file:"),
        "{out}"
    );
    let row = "| `STRIPE_KEY` | `.env.example` | `src/app.js:2` | server |";
    assert!(out.contains(row), "{out}");
    let row = "| `PAYMENTS_URL` | `.env.example` | `src/billing.js:1` | server |";
    assert!(out.contains(row), "{out}");
}

#[test]
fn annotates_the_lines_in_github_actions() {
    let project = repository();
    let mut command = project.envsift();
    command.env("GITHUB_ACTIONS", "true");
    let out = stdout(command.args(["check", "--base", "main"]), 1);
    let line = "\n::error file=src/app.js,line=2,title=Undocumented variable::\
                STRIPE_KEY is not in .env.example\n";
    assert!(out.contains(line), "{out}");
}

#[test]
fn passes_once_the_example_lists_them() {
    let project = repository();
    project.write(
        ".env.example",
        "DATABASE_URL=\nSTRIPE_KEY=\nPAYMENTS_URL=\n",
    );
    let out = stdout(project.envsift().args(["check", "--base", "main"]), 0);
    let title = "✓ 2 new variables, none is missing";
    assert!(out.contains(title), "{out}");
}

#[test]
fn a_variable_with_a_default_can_stay_out_of_the_example() {
    let project = repository();
    project.git(&["checkout", "--quiet", "main"]);
    let schema = "export const env = z.object({\n  LIMIT: z.string().default(\"5\"),\n})\n\
                  .parse(process.env);\nuse(process.env.LIMIT);\n";
    project.write("src/env.ts", schema);
    project.git(&["add", "."]);
    let args = ["check", "--base", "main", "--json"];
    let out = stdout(project.envsift().args(args), 0);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(names(&report), [("LIMIT".to_owned(), false)]);
    let limit = &report["variables"][0];
    assert_eq!(limit["optional"], json!(true));
    assert_eq!(limit["required"], json!(false));
}

#[test]
fn knows_the_functions_of_the_project_that_read_the_env() {
    let project = Project::empty();
    project.write(".env.example", "DATABASE_URL=\n");
    let helper = "export const need = (name) => process.env[name] ?? fail(name);\n";
    project.write("src/env.js", helper);
    let app = "import { need } from './env.js';\nneed('DATABASE_URL');\nneed('OLD_NAME');\n";
    project.write("src/app.js", app);
    project.init_git();
    project.git(&["checkout", "--quiet", "-b", "feature"]);
    project.write("src/app.js", &format!("{app}need('NEW_NAME');\n"));
    project.commit_all("read one more");
    let mut check = project.envsift();
    let out = stdout(check.args(["check", "--base", "main", "--json"]), 1);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(names(&report), [("NEW_NAME".to_owned(), false)]);
}

#[test]
fn moving_code_to_another_file_adds_nothing() {
    let project = repository();
    project.git(&["checkout", "--quiet", "main"]);
    project.git(&["checkout", "--quiet", "-b", "move"]);
    project.write(".env.example", "\n");
    project.git(&["mv", "src/app.js", "src/db.js"]);
    project.commit_all("move");
    let args = ["check", "--base", "main", "--json"];
    let out = stdout(project.envsift().args(args), 0);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["variables"], json!([]));
}

#[test]
fn warns_about_example_lines_without_a_reader() {
    let project = repository();
    project.git(&["checkout", "--quiet", "main"]);
    project.git(&["checkout", "--quiet", "-b", "cleanup"]);
    // Nothing read `LEGACY_KEY` before either, but this change is not the reason.
    project.write(".env.example", "DATABASE_URL=\nLEGACY_KEY=\n");
    project.commit_all("example");
    project.git(&["branch", "--quiet", "--force", "main"]);
    project.write("src/app.js", "export {};\n");
    let args = ["check", "--base", "main", "--json"];
    let out = stdout(project.envsift().args(args), 0);
    let report: Value = serde_json::from_str(&out).unwrap();
    let stale = json!([{ "name": "DATABASE_URL", "file": ".env.example", "line": 1 }]);
    assert_eq!(report["stale"], stale);
    let out = stdout(project.envsift().args(["check", "--base", "main"]), 0);
    let title = "! 1 name in an example file without a reader";
    assert!(out.contains(title), "{out}");
}

/// Two apps with an example file each. The branch adds a variable to the API.
fn two_apps() -> Project {
    let project = Project::empty();
    let root = r#"{ "name": "acme", "private": true, "workspaces": ["apps/*"] }"#;
    project.write("package.json", root);
    for app in ["api", "web"] {
        let package = format!(r#"{{ "name": "{app}", "scripts": {{ "start": "node ." }} }}"#);
        project.write(&format!("apps/{app}/package.json"), &package);
        project.write(&format!("apps/{app}/.env.example"), "PORT=\n");
        let code = "const port = process.env.PORT;\n";
        project.write(&format!("apps/{app}/index.js"), code);
    }
    project.init_git();
    project.git(&["checkout", "--quiet", "-b", "feature"]);
    let code = "const port = process.env.PORT;\nconst key = process.env.API_KEY;\n";
    project.write("apps/api/index.js", code);
    project.commit_all("add a key");
    project
}

#[test]
fn checks_one_app_against_its_own_example() {
    let project = two_apps();
    let check = |name: &str, code: i32| {
        let args = ["check", "--base", "main", "--markdown", "--app", name];
        stdout(project.envsift().args(args), code)
    };
    let api = check("api", 1);
    let marker = "<!-- envsift-check:apps/api -->\n## EnvSift check: `apps/api`\n";
    assert!(api.starts_with(marker), "{api}");
    let row = "| `API_KEY` | `apps/api/.env.example` | `apps/api/index.js:2` | server |";
    assert!(api.contains(row), "{api}");

    let web = check("web", 0);
    let marker = "<!-- envsift-check:apps/web -->\n";
    assert!(web.starts_with(marker), "{web}");
    assert!(!web.contains("API_KEY"), "{web}");
}

#[test]
fn warns_about_new_variables_that_turbo_does_not_list() {
    let project = two_apps();
    let config = r#"{ "tasks": { "build": { "env": ["PORT"] } } }"#;
    project.write("turbo.json", config);
    project.write("apps/api/.env.example", "PORT=\nAPI_KEY=\n");
    let args = ["check", "--base", "main", "--json"];
    let out = stdout(project.envsift().args(args), 0);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["variables"][0]["notInTurbo"], json!(["apps/api"]));
    let out = stdout(project.envsift().args(["check", "--base", "main"]), 0);
    let title = "! 1 new variable missing in turbo.json";
    assert!(out.contains(title), "{out}");
}

#[test]
fn needs_a_git_repository() {
    let project = Project::empty();
    let out = output(project.envsift().arg("check"), 2);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not inside a git repository"), "{stderr}");
}

/// Whoever sends a repository has also written its git config.
#[cfg(unix)]
#[test]
fn starts_no_program_that_the_repository_names() {
    use std::os::unix::fs::PermissionsExt;

    let project = repository();
    let started = |name: &str| project.outside(&format!("{name}.started"));
    let program = |name: &str| format!(": > '{}'; cat", started(name).display());
    project.git(&["config", "core.fsmonitor", &program("monitor")]);
    project.git(&["config", "filter.one.clean", &program("clean")]);
    project.git(&["config", "filter.two.process", &program("process")]);
    project.git(&["config", "hook.mine.event", "post-index-change"]);
    project.git(&["config", "hook.mine.command", &program("config-hook")]);
    project.write(".git/info/attributes", "*.js filter=one\n.env* filter=two");
    let hook = ".git/hooks/post-index-change";
    project.write(hook, &format!("#!/bin/sh\n{}\n", program("hook")));
    let hook = project.root.join(hook);
    fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    // A file with a new date and the same text makes git read it and write its index.
    project.write(".env.example", "DATABASE_URL=\n");
    project.write("src/billing.js", "const url = process.env.INVOICES_URL;\n");

    let out = stdout(
        project
            .envsift()
            .args(["check", "--base", "main", "--json"]),
        1,
    );
    let report: Value = serde_json::from_str(&out).unwrap();
    let expected = ["INVOICES_URL", "STRIPE_KEY"].map(|name| (name.to_owned(), false));
    assert_eq!(names(&report), expected);
    // What `envsift fix` runs to take a file out of git.
    git::quiet(&project.root, &["rm", "--cached", ".env.example"]).unwrap();
    for name in ["monitor", "clean", "process", "hook", "config-hook"] {
        assert!(!started(name).exists(), "{name}");
    }
    // git alone does start them.
    project.git(&["add", ".env.example", "src"]);
    for name in ["monitor", "clean", "process"] {
        assert!(started(name).exists(), "{name}");
    }
}

/// A clone of the repository without the files that only older commits have.
#[cfg(unix)]
fn partial_clone(project: &Project) -> String {
    project.git(&["config", "uploadpack.allowFilter", "true"]);
    let from = format!("file://{}", project.root.display());
    let clone = project.outside("clone").to_str().unwrap().to_owned();
    project.git(&["clone", "--quiet", "--filter=blob:none", &from, &clone]);
    clone
}

/// Without the old files every name would look new.
#[cfg(unix)]
#[test]
fn a_partial_clone_is_an_error() {
    let project = repository();
    let clone = partial_clone(&project);
    let check = |code| -> Value {
        let mut command = project.envsift();
        command.args(["check", "--base", "origin/main", "--json"]);
        let text = stdout(command.current_dir(&clone), code);
        serde_json::from_str(&text).unwrap()
    };
    let next = &check(3)["error"]["next"];
    assert_eq!(next, "run `git fetch --refetch --no-filter`");

    project.git(&["-C", &clone, "fetch", "--refetch", "--no-filter"]);
    let expected = ["PAYMENTS_URL", "STRIPE_KEY"].map(|name| (name.to_owned(), false));
    assert_eq!(names(&check(1)), expected);
}

#[cfg(unix)]
#[test]
fn a_ci_job_may_load_the_rest_of_a_partial_clone() {
    let project = repository();
    let clone = partial_clone(&project);
    let mut command = project.envsift();
    command
        .args(["check", "--base", "origin/main", "--json"])
        .env("GITHUB_ACTIONS", "true");
    let text = stdout(command.current_dir(&clone), 1);
    let report: Value = serde_json::from_str(&text).unwrap();
    let expected = ["PAYMENTS_URL", "STRIPE_KEY"].map(|name| (name.to_owned(), false));
    assert_eq!(names(&report), expected);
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
fn leaves_the_comment_of_another_app_alone() {
    let project = repository();
    let mut server = Server::new();
    let other = json!([{ "id": 42, "body": "<!-- envsift-check:apps/web -->\nold" }]);
    let _list = server
        .mock("GET", "/repos/acme/shop/issues/7/comments")
        .match_query(first_page())
        .with_status(200)
        .with_body(other.to_string())
        .create();
    let create = server
        .mock("POST", "/repos/acme/shop/issues/7/comments")
        .with_status(201)
        .with_body(r#"{ "id": 43 }"#)
        .create();
    let stderr = check_with_comment(&project, &server);
    create.assert();
    assert!(stderr.contains("Created"), "{stderr}");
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
