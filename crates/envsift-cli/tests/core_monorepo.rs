//! `envsift scan` and `envsift why` in a repository with several apps.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use core_common::{Project, assert_no_values, envsift, project, stdout};
use serde_json::{Value, json};

/// `apps/web` loads the env file at the root through its Next.js config, `apps/api` has one of its
/// own, and both use `packages/db`.
fn monorepo() -> Project {
    project(&[
        (
            "package.json",
            r#"{ "name": "acme", "private": true, "workspaces": ["apps/*", "packages/*"] }"#,
        ),
        (
            ".env",
            "DATABASE_URL=postgres://app:app@localhost:5432/app\nWEB_ORIGIN=http://localhost\n",
        ),
        (".env.example", "DATABASE_URL=\nWEB_ORIGIN=\n"),
        (
            "apps/web/package.json",
            r#"{ "name": "@acme/web", "scripts": { "start": "next start" },
                "dependencies": { "next": "15", "@acme/db": "*", "dotenv": "16" } }"#,
        ),
        (
            "apps/web/next.config.ts",
            "import { config } from \"dotenv\";\n\nconfig({ path: \"../../.env\" });\n",
        ),
        (
            "apps/web/lib/origin.ts",
            "export const origin = process.env.WEB_ORIGIN;\n",
        ),
        (
            "apps/api/package.json",
            r#"{ "name": "@acme/api", "scripts": { "start": "node src/main.js" },
                "dependencies": { "@acme/db": "*", "dotenv": "16" } }"#,
        ),
        (
            "apps/api/src/main.js",
            "import \"dotenv/config\";\nconst db = process.env.DATABASE_URL;\n\
             const port = process.env.API_PORT;\n",
        ),
        ("apps/api/.env", "API_PORT=4000\n"),
        ("packages/db/package.json", r#"{ "name": "@acme/db" }"#),
        (
            "packages/db/index.ts",
            "export const url = process.env.DATABASE_URL;\n",
        ),
    ])
}

fn json_of(project: &Project, args: &[&str], code: i32) -> Value {
    let mut command = envsift(project);
    command.env_remove("DATABASE_URL").args(args).arg("--json");
    let text = stdout(&mut command, code);
    assert_no_values(&text);
    serde_json::from_str(&text).unwrap()
}

#[test]
fn scan_groups_variables_by_app() {
    let project = monorepo();
    let text = stdout(envsift(&project).arg("scan"), 0);
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let titles = lines.iter().filter(|line| line.contains(" · "));
    let titles: Vec<&str> = titles.copied().collect();
    assert!(titles[0].starts_with("apps/api  "), "{text}");
    assert_eq!(titles[1], "apps/web  Next.js · 1 variable");
    let several = "Several apps  1 variable, 1 not set";
    assert!(lines.contains(&several), "{text}");
    let shared = lines.iter().find(|line| line.starts_with("DATABASE_URL"));
    let shared = shared.unwrap();
    assert!(shared.contains("not in apps/api"), "{shared}");
    assert!(shared.contains("apps/api, apps/web"), "{shared}");
}

#[test]
fn scan_says_which_file_each_app_gets_a_variable_from() {
    let project = monorepo();
    let scan = json_of(&project, &["scan", "DATABASE_URL"], 0);
    let database = &scan["variables"][0];
    assert_eq!(database["status"], "partly");
    let apps = json!([
        { "app": "apps/api", "direct": true, "source": null },
        { "app": "apps/web", "direct": false, "source": { "file": ".env", "line": 1 } },
    ]);
    assert_eq!(database["apps"], apps);
    assert_eq!(database["usages"].as_array().unwrap().len(), 2);
}

#[test]
fn app_limits_scan_to_what_one_app_runs() {
    let project = monorepo();
    let names = |scan: &Value| -> Vec<String> {
        let variables = scan["variables"].as_array().unwrap().iter();
        variables
            .map(|variable| variable["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let web = json_of(&project, &["scan", "--app", "web"], 0);
    assert_eq!(names(&web), ["DATABASE_URL", "WEB_ORIGIN"]);
    let api = json_of(&project, &["scan", "--app", "apps/api"], 0);
    assert_eq!(names(&api), ["API_PORT", "DATABASE_URL"]);

    // The current folder counts like `--app`.
    let mut command = envsift(&project);
    command.current_dir(project.root.join("apps/api/src"));
    let text = stdout(command.args(["scan", "--json"]), 0);
    let here: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(names(&here), ["API_PORT", "DATABASE_URL"]);
}

#[test]
fn why_answers_for_every_app_that_reads_a_variable() {
    let project = monorepo();
    let mut command = envsift(&project);
    command
        .env_remove("DATABASE_URL")
        .args(["why", "DATABASE_URL"]);
    let text = stdout(&mut command, 1);
    assert_no_values(&text);
    let title = "! DATABASE_URL is set for 1 of 2 apps that read it\n";
    assert!(text.starts_with(title), "{text}");
    let row = |app: &str| {
        let mut lines = text.lines().map(str::trim);
        lines.find(|line| line.starts_with(app)).unwrap()
    };
    assert!(row("apps/api").ends_with("not set"), "{text}");
    assert!(row("apps/web").contains(".env:1"), "{text}");
}

#[test]
fn why_says_which_other_app_has_the_value() {
    let project = monorepo();
    let args = ["why", "DATABASE_URL", "--app", "api"];
    let mut command = envsift(&project);
    let text = stdout(command.env_remove("DATABASE_URL").args(args), 1);
    assert!(text.contains("DATABASE_URL is not set"), "{text}");
    let step = "`apps/web` gets it from `.env`. This app does not load that file: add it to \
                `apps/api/.env` too.";
    assert!(text.contains(step), "{text}");

    let why = json_of(&project, &args, 1);
    let answer = &why["variables"][0];
    let others = json!([{ "app": "apps/web", "file": ".env", "line": 1 }]);
    assert_eq!(answer["otherApps"], others);
    assert_eq!(answer["apps"][0]["source"], Value::Null);
    let files = answer["apps"][0]["files"].as_array().unwrap();
    assert_eq!(files[0]["status"], "unset");
    assert_eq!(files[1]["status"], "other-app");
    assert_eq!(files[1]["apps"], json!(["apps/web"]));
}

#[test]
fn an_unknown_app_is_a_usage_error() {
    let project = monorepo();
    for (app, help) in [
        ("apps/wbe", "did you mean `apps/web`?"),
        ("mobile", "the apps here are apps/api, apps/web"),
    ] {
        let output = envsift(&project)
            .args(["scan", "--app", app])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{app}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(help), "{stderr}");
    }
}

#[test]
fn why_says_when_turbo_drops_a_variable_of_the_shell() {
    let project = monorepo();
    let answer = |config: &str| {
        project.write("turbo.json", config);
        let mut command = envsift(&project);
        command.env("API_PORT", "4001");
        stdout(command.args(["why", "API_PORT", "--app", "api"]), 0)
    };
    let hint = "`turbo.json` does not list API_PORT, so tasks that Turborepo runs do not get it.";
    let text = answer(r#"{ "tasks": { "dev": {} } }"#);
    assert!(text.contains(hint), "{text}");
    for config in [
        r#"{ "tasks": { "dev": { "env": ["API_PORT"] } } }"#,
        r#"{ "envMode": "loose", "tasks": { "dev": {} } }"#,
    ] {
        let text = answer(config);
        assert!(!text.contains("turbo.json"), "{text}");
    }
}

#[test]
fn why_names_the_file_that_setup_writes() {
    let project = monorepo();
    std::fs::remove_file(project.root.join(".env")).unwrap();
    let mut command = envsift(&project);
    command.env_remove("WEB_ORIGIN").args(["why", "WEB_ORIGIN"]);
    let text = stdout(&mut command, 1);
    // `apps/web` loads the one at the root, so nothing reads `apps/web/.env.local` first.
    assert!(text.contains("Add `WEB_ORIGIN=` to `.env`,"), "{text}");
    let mut command = envsift(&project);
    let output = command
        .args(["setup", "--app", "web", "--dry-run"])
        .output();
    let text = String::from_utf8(output.unwrap().stdout).unwrap();
    assert!(text.contains(".env"), "{text}");
    assert!(!text.contains("apps/web/.env"), "{text}");
}

#[test]
fn a_library_gets_no_env_file() {
    let project = monorepo();
    project.write("packages/jobs/package.json", r#"{ "name": "@acme/jobs" }"#);
    let code = "const queue = process.env.JOBS_QUEUE;\n";
    project.write("packages/jobs/index.js", code);
    let ask = || {
        let mut command = envsift(&project);
        command.env_remove("JOBS_QUEUE").args(["why", "JOBS_QUEUE"]);
        stdout(&mut command, 1)
    };
    let text = ask();
    let line = "`packages/jobs` is a library, and no app here is known to use it.";
    assert!(text.contains(line), "{text}");
    assert!(!text.contains("Add `"), "{text}");

    // The import is enough, also when no manifest names the package.
    let code = "import { jobs } from \"@acme/jobs\";\n";
    project.write("apps/web/lib/jobs.ts", code);
    let text = ask();
    assert!(text.contains("Add `JOBS_QUEUE=` to `.env`"), "{text}");
    let mut command = envsift(&project);
    let args = ["why", "JOBS_QUEUE", "--app", "packages/jobs"];
    let text = stdout(command.env_remove("JOBS_QUEUE").args(args), 1);
    let line = "so the apps that use it have to set the variable: `apps/web`.";
    assert!(text.contains(line), "{text}");
}

#[test]
fn a_library_is_not_an_app_without_a_value() {
    let project = monorepo();
    // No app depends on it, so nothing says who runs its code.
    project.write("packages/jobs/package.json", r#"{ "name": "@acme/jobs" }"#);
    let code = "const origin = process.env.WEB_ORIGIN;\n";
    project.write("packages/jobs/index.js", code);
    let mut command = envsift(&project);
    command.env_remove("WEB_ORIGIN").args(["why", "WEB_ORIGIN"]);
    let text = stdout(&mut command, 0);
    assert!(text.starts_with("✓ WEB_ORIGIN comes from .env:2"), "{text}");
    let scan = json_of(&project, &["scan", "WEB_ORIGIN"], 0);
    assert_eq!(scan["variables"][0]["status"], "set");
}
