//! `envsift setup` in a repository with several apps: which env file it fills in, what the apps
//! share, and what it says when it is not clear which one is meant.

#![allow(clippy::unwrap_used)]

mod opsb_common;

use opsb_common::{Project, output, stdout};
use serde_json::{Value, json};

/// `web` loads the `.env` of the root, `docs` only its own, `api` has its own example file.
fn monorepo() -> Project {
    let project = Project::empty();
    project.write(
        "package.json",
        r#"{ "workspaces": ["apps/*", "packages/*"] }"#,
    );
    project.write(
        ".env.example",
        "DATABASE_URL=postgres://localhost:5432/shop\n\
         # openssl rand -hex 32\nAUTH_SECRET=changeme\n\
         DOCS_URL=http://localhost:3002\n",
    );
    project.write(
        "apps/web/package.json",
        r#"{ "name": "@shop/web", "scripts": { "dev": "next dev" },
            "dependencies": { "next": "16", "@shop/db": "workspace:*" } }"#,
    );
    project.write(
        "apps/web/next.config.js",
        "require('dotenv').config({ path: '../../.env' });\n",
    );
    project.write(
        "apps/docs/package.json",
        r#"{ "name": "@shop/docs", "scripts": { "dev": "next dev" }, "dependencies": { "next": "16" } }"#,
    );
    project.write(
        "apps/docs/app/page.tsx",
        "export const url = process.env.DOCS_URL;\n",
    );
    project.write(
        "apps/api/package.json",
        r#"{ "name": "@shop/api", "scripts": { "start": "node server.js" } }"#,
    );
    project.write(
        "apps/api/.env.example",
        "PORT=4000\n# @generate hex:32\nAUTH_SECRET=\nPARTNER_KEY=\n",
    );
    project.write("packages/db/package.json", r#"{ "name": "@shop/db" }"#);
    project.write(
        "packages/db/index.ts",
        "if (!process.env.DATABASE_URL) throw new Error('DATABASE_URL');\n",
    );
    project.write("e2e/.env.example", "BASE_URL=http://localhost:3000\n");
    project
}

fn report(project: &Project, args: &[&str], code: i32) -> Value {
    let out = stdout(project.envsift().args(args).arg("--json"), code);
    serde_json::from_str(&out).unwrap()
}

fn errors(project: &Project, args: &[&str], code: i32) -> String {
    let run = output(project.envsift().args(args), code);
    String::from_utf8(run.stderr).unwrap()
}

#[test]
fn an_app_gets_the_file_it_loads() {
    let project = monorepo();
    let web = report(&project, &["setup", "--app", "web", "--yes"], 0);
    assert_eq!(web["app"], json!("web"));
    assert_eq!(web["file"], json!(".env"));
    let env = project.read(".env");
    assert!(env.starts_with("DATABASE_URL=postgres://"), "{env}");
    assert!(!env.contains("changeme"), "{env}");
    assert!(!project.root.join("apps/web/.env").exists());

    // The same from the folder of the app.
    let here = report(&project, &["-C", "apps/web", "setup"], 0);
    assert_eq!(here["file"], json!("../../.env"));
    assert_eq!(here["example"], json!("../../.env.example"));
    assert_eq!(here["kept"].as_array().unwrap().len(), 3);
    assert!(project.read(".gitignore").contains("/.env\n"));
}

#[test]
fn an_app_with_its_own_file_only_gets_what_it_reads() {
    let project = monorepo();
    let docs = report(&project, &["setup", "--app", "docs", "--yes"], 0);
    assert_eq!(docs["file"], json!("apps/docs/.env"));
    assert_eq!(
        project.read("apps/docs/.env"),
        "DOCS_URL=http://localhost:3002\n"
    );
    assert!(project.read(".gitignore").contains("/apps/docs/.env\n"));
}

#[test]
fn sets_up_every_app_with_the_same_secrets() {
    let project = monorepo();
    let all = report(&project, &["setup", "--all", "--yes"], 1);
    let files = all["files"].as_array().unwrap();
    let names: Vec<&Value> = files.iter().map(|file| &file["file"]).collect();
    assert_eq!(names, [&json!(".env"), &json!("apps/api/.env")]);
    assert_eq!(
        files[1]["filled"],
        json!([
            { "name": "PORT", "source": "default" },
            { "name": "AUTH_SECRET", "source": "file:.env" },
        ])
    );
    assert_eq!(files[1]["missing"][0]["name"], json!("PARTNER_KEY"));
    let secret = |file: &str| {
        let text = project.read(file);
        let line = text.lines().find(|line| line.starts_with("AUTH_SECRET="));
        line.unwrap().to_owned()
    };
    assert_eq!(secret(".env").len(), "AUTH_SECRET=".len() + 64);
    assert_eq!(secret(".env"), secret("apps/api/.env"));

    let stderr = errors(&project, &["setup", "--all", "--yes"], 1);
    assert!(
        stderr.contains("envsift setup --app api"),
        "the next step names the app: {stderr}"
    );
}

#[test]
fn an_app_takes_the_secret_of_its_neighbor_over_the_one_in_the_example() {
    let project = monorepo();
    project.write("apps/api/.env.example", "AUTH_SECRET=a1b2c3d4e5f6\n");
    // Alone it is good enough.
    let api = report(&project, &["setup", "--app", "api", "--dry-run"], 0);
    assert_eq!(api["filled"][0]["source"], json!("default"));

    project.write(".env", "AUTH_SECRET=0f9e8d7c6b5a\n");
    report(&project, &["setup", "--app", "api", "--yes"], 0);
    assert_eq!(project.read("apps/api/.env"), "AUTH_SECRET=0f9e8d7c6b5a\n");
}

#[test]
fn code_of_an_app_with_its_own_example_does_not_count_for_the_root() {
    let project = monorepo();
    let blank: Vec<String> = (0..12).map(|number| format!("FLAG_{number}=")).collect();
    let url = "DATABASE_URL=postgres://localhost:5432/shop";
    let example = format!("SYNC_TOKEN=\n{url}\n{}\n", blank.join("\n"));
    project.write(".env.example", &example);
    let check = "if (!process.env.SYNC_TOKEN) throw new Error('SYNC_TOKEN');\n";
    project.write("apps/api/config.js", check);
    let root = report(&project, &["setup", "--dry-run"], 0);
    assert_eq!(root["missing"], json!([]));

    project.write("apps/web/config.js", check);
    let root = report(&project, &["setup", "--dry-run"], 0);
    let reason = "apps/web/config.js:1 stops without it";
    assert_eq!(root["missing"][0]["reason"], json!(reason));
}

#[test]
fn apps_that_share_a_file_are_set_up_once() {
    let project = monorepo();
    project.write(
        "apps/worker/package.json",
        r#"{ "name": "@shop/worker", "scripts": { "start": "node --env-file=../../.env main.js" } }"#,
    );
    let both = report(&project, &["setup", "--app", "web,worker", "--dry-run"], 0);
    let files = both["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{both}");
    assert_eq!(files[0]["app"], json!("web, worker"));
    assert_eq!(files[0]["file"], json!(".env"));
}

#[test]
fn values_go_into_the_file_that_the_code_names() {
    let project = Project::empty();
    project.write("package.json", r#"{ "workspaces": ["apps/*"] }"#);
    project.write(
        "apps/api/package.json",
        r#"{ "name": "api", "dependencies": { "dotenv": "17" } }"#,
    );
    project.write(
        "apps/api/server.js",
        "require('dotenv').config({ path: '../../.env' });\n\
         if (!process.env.API_TOKEN) throw new Error('API_TOKEN');\n",
    );
    let file = || report(&project, &["setup", "--app", "api", "--dry-run"], 0)["file"].clone();
    // There is no env file yet, and nothing would read one in the folder of the app.
    assert_eq!(file(), json!(".env"));
    project.write("apps/api/.env.example", "API_TOKEN=\n");
    assert_eq!(file(), json!(".env"));

    project.write("apps/api/main.js", "require('dotenv').config();\n");
    assert_eq!(file(), json!("apps/api/.env"));
}

#[test]
fn says_what_there_is_to_pick_from() {
    let project = monorepo();
    let stderr = errors(&project, &["setup", "--yes"], 0);
    assert!(stderr.contains("envsift setup --all"), "{stderr}");
    assert!(stderr.contains("api"), "{stderr}");

    std::fs::rename(
        project.root.join(".env.example"),
        project.root.join("apps/web/.env.example"),
    )
    .unwrap();
    let stderr = errors(&project, &["setup", "--yes"], 2);
    for command in ["--all", "--app web", "--app api"] {
        let command = format!("envsift setup {command}");
        assert!(stderr.contains(&command), "{stderr}");
    }
    assert!(!stderr.contains("e2e"), "{stderr}");

    let stderr = errors(&project, &["setup", "--app", "wep"], 2);
    assert!(stderr.contains("did you mean `web`"), "{stderr}");
    let several = ["setup", "--all", "--yes", "--out", ".env.local"];
    let stderr = errors(&project, &several, 2);
    assert!(stderr.contains("--out"), "{stderr}");
}

#[test]
fn an_app_without_an_example_file_is_set_up_from_its_code() {
    let project = monorepo();
    std::fs::rename(
        project.root.join(".env.example"),
        project.root.join("apps/web/.env.example"),
    )
    .unwrap();
    let docs = report(&project, &["setup", "--app", "docs", "--dry-run"], 0);
    assert_eq!(docs["example"], Value::Null);
    assert_eq!(docs["file"], json!("apps/docs/.env"));
    assert_eq!(docs["missing"][0]["name"], json!("DOCS_URL"));
    let reason = "apps/docs/app/page.tsx:1 reads it";
    assert_eq!(docs["missing"][0]["reason"], json!(reason));
    let stderr = errors(&project, &["setup", "--app", "docs", "--yes"], 1);
    let command = "envsift fix --only example --app apps/docs";
    assert!(stderr.contains(command), "{stderr}");

    for app in ["apps/api", "apps/web", "e2e"] {
        std::fs::remove_file(project.root.join(app).join(".env.example")).unwrap();
    }
    let stderr = errors(&project, &["setup", "--yes"], 2);
    for app in ["docs", "web"] {
        let command = format!("envsift setup --app {app}");
        assert!(stderr.contains(&command), "{stderr}");
    }
    assert!(!stderr.contains("--app api"), "it reads nothing: {stderr}");
    let all = report(&project, &["setup", "--all", "--dry-run"], 0);
    assert_eq!(all["files"].as_array().unwrap().len(), 2, "{all}");
}
