//! `envsift scan` against the fixture projects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use std::collections::BTreeSet;

use core_common::{assert_no_values, envsift, fixture, stdout};
use serde_json::{Value, json};

/// Variable names in `scan --json` output.
fn scanned_names(project: &str) -> BTreeSet<String> {
    let project = fixture(project);
    let text = stdout(envsift(&project).args(["scan", "--all", "--json"]), 0);
    let output: Value = serde_json::from_str(&text).unwrap();
    output["variables"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variable| variable["name"].as_str().unwrap().to_owned())
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn prints_a_table_for_the_next_app() {
    let project = fixture("next-app");
    let text = stdout(envsift(&project).arg("scan"), 0);
    assert_no_values(&text);
    insta::assert_snapshot!("next_app_table", text.trim_end());
}

#[test]
fn fits_the_table_into_a_narrow_terminal() {
    let project = fixture("next-app");
    for width in [60, 80, 120] {
        let mut command = envsift(&project);
        command.arg("scan").env("COLUMNS", width.to_string());
        let text = stdout(&mut command, 0);
        for line in text.lines() {
            assert!(line.chars().count() <= width, "{width}: {line}");
        }
    }
}

#[test]
fn suggests_what_to_run_next_on_stderr() {
    let project = fixture("next-app");
    let output = envsift(&project).arg("scan").output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("envsift why STRIPE_SECRET_KEY"), "{stderr}");
    let quiet = envsift(&project).args(["scan", "-q"]).output().unwrap();
    assert_eq!((quiet.stdout.len(), quiet.stderr.len()), (0, 0));
}

#[test]
fn prints_json_for_the_vite_app() {
    let project = fixture("vite-app");
    let text = stdout(envsift(&project).args(["scan", "--json"]), 0);
    assert_no_values(&text);
    let mut output: Value = serde_json::from_str(&text).unwrap();
    let token = &output["variables"][0];
    assert_eq!(token["name"], "API_TOKEN");
    assert_eq!(token["status"], "set");
    let source = json!([
        { "app": ".", "direct": true, "source": { "file": ".env", "line": 4 } },
    ]);
    assert_eq!(token["apps"], source);
    let example = json!([{ "file": ".env.example", "line": 4 }]);
    assert_eq!(token["documentedIn"], example);
    assert_eq!(token["optional"], false);
    // `process.env.PORT ?? 5173`
    assert_eq!(output["variables"][2]["status"], "missing");
    assert_eq!(output["variables"][2]["optional"], true);
    let app = json!([
        { "app": ".", "name": "vite-app", "framework": "Vite", "isApp": true },
    ]);
    assert_eq!(output["apps"], app);

    // Names, contexts and usages, as they were before there were apps.
    let old = ["name", "contexts", "usages"];
    for variable in output["variables"].as_array_mut().unwrap() {
        let fields = variable.as_object_mut().unwrap();
        fields.retain(|name, _| old.contains(&name.as_str()));
    }
    let fields = output.as_object_mut().unwrap();
    fields.retain(|name, _| ["filesScanned", "variables"].contains(&name.as_str()));
    let pretty = serde_json::to_string_pretty(&output).unwrap();
    insta::assert_snapshot!("vite_app_json", pretty);
}

#[test]
fn lists_every_usage_with_details() {
    let project = fixture("next-app");
    let text = stdout(envsift(&project).args(["scan", "--details"]), 0);
    let expected = "\nSTRIPE_SECRET_KEY  2 uses\n  \
                    app/api/checkout/route.ts:3       server  typescript\n  \
                    components/checkout-button.tsx:4  client  typescript\n";
    assert!(text.contains(expected), "{text}");
}

#[test]
fn finds_variables_in_every_fixture() {
    let cases: &[(&str, &[&str])] = &[
        ("node-express", &["LOG_LEVEL", "PORT", "REDIS_URL"]),
        (
            "python-django",
            &[
                "ALLOWED_HOSTS",
                "DATABASE_URL",
                "DJANGO_DEBUG",
                "DJANGO_SECRET_KEY",
                "DJANGO_SETTINGS_MODULE",
            ],
        ),
        ("go-service", &["API_TOKEN", "LISTEN_ADDR"]),
        (
            "laravel-app",
            &["APP_ENV", "APP_KEY", "APP_NAME", "VITE_APP_NAME"],
        ),
        (
            "rails-app",
            &["ADMIN_EMAIL", "APP_HOST", "STRIPE_SECRET_KEY"],
        ),
        (
            "compose-stack",
            &[
                "APP_HOME",
                "DATABASE_URL",
                "DEPLOY_ENV",
                "DEPLOY_TOKEN",
                "LOG_LEVEL",
                "NODE_VERSION",
                "POSTGRES_PASSWORD",
                "WEB_PORT",
            ],
        ),
        (
            "t3-env-app",
            &["AUTH_SECRET", "DATABASE_URL", "NEXT_PUBLIC_SITE_URL"],
        ),
    ];
    for (project, expected) in cases {
        assert_eq!(scanned_names(project), set(expected), "{project}");
    }
}

#[test]
fn hides_names_that_only_tests_and_ci_use() {
    let project = fixture("next-app");
    let workflow = "jobs:\n  test:\n    steps:\n      - run: npm publish\n        env:\n          \
                    REGISTRY_TOKEN: ${{ secrets.REGISTRY_TOKEN }}\n";
    project.write(".github/workflows/release.yml", workflow);
    project.write("lib/db.test.ts", "const url = process.env.TEST_DB_URL;\n");

    let text = stdout(envsift(&project).arg("scan"), 0);
    assert!(!text.contains("REGISTRY_TOKEN"), "{text}");
    assert!(!text.contains("TEST_DB_URL"), "{text}");
    let hidden = "2 only in tests or CI";
    assert!(text.contains(hidden), "{text}");
    let json = stdout(envsift(&project).args(["scan", "--json"]), 0);
    let output: Value = serde_json::from_str(&json).unwrap();
    let hidden = json!({ "tests": 1, "ci": 1, "optional": 0 });
    assert_eq!(output["hidden"], hidden);

    let text = stdout(envsift(&project).args(["scan", "--all"]), 0);
    assert!(text.contains("\nTests  1 variable\n"), "{text}");
    assert!(text.contains("\nCI  1 variable\n"), "{text}");
}

#[test]
fn filters_by_name_and_by_what_is_wrong() {
    let project = fixture("next-app");
    let names = |args: &[&str]| -> Vec<String> {
        let json = stdout(envsift(&project).arg("scan").args(args).arg("--json"), 0);
        let output: Value = serde_json::from_str(&json).unwrap();
        let variables = output["variables"].as_array().unwrap().iter();
        variables
            .map(|variable| variable["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let stripe = ["NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY", "STRIPE_SECRET_KEY"];
    assert_eq!(names(&["stripe"]), stripe);
    assert_eq!(names(&["STRIPE_*"]), ["STRIPE_SECRET_KEY"]);
    let client = ["NEXT_PUBLIC_API_URL", stripe[0], stripe[1]];
    assert_eq!(names(&["--client"]), client);
    assert_eq!(names(&["--missing"]), ["BUILD_ID"]);
    assert_eq!(names(&["--undocumented"]), ["BUILD_ID", "JWT_SIGNING_KEY"]);
    assert_eq!(names(&["--unused"]), ["NEXT_PUBLIC_ADMIN_SECRET"]);
    assert_eq!(names(&["STRIPE_*", "--missing"]), [""; 0]);
}

#[test]
fn a_default_in_the_code_is_enough() {
    let project = fixture("vite-app");
    let mut command = envsift(&project);
    let text = stdout(command.env_remove("PORT").args(["scan", "PORT"]), 0);
    assert!(text.contains("not set, optional"), "{text}");
    let mut command = envsift(&project);
    command.env_remove("PORT").args(["scan", "--undocumented"]);
    let text = stdout(command.arg("--missing"), 0);
    assert!(!text.contains("PORT"), "{text}");
    let mut command = envsift(&project);
    let text = stdout(command.env_remove("PORT").args(["scan", "--missing"]), 0);
    let rest = "Not shown: 1 variable, not set but optional";
    assert!(text.contains(rest), "{text}");
}

#[test]
fn says_so_when_a_filter_leaves_nothing() {
    let project = fixture("next-app");
    let text = stdout(envsift(&project).args(["scan", "STRIPE_SECERT_KEY"]), 0);
    let title = "No variable matches `STRIPE_SECERT_KEY`";
    assert!(text.contains(title), "{text}");
    assert!(text.contains("STRIPE_SECRET_KEY"), "{text}");
}

#[test]
fn says_which_files_it_could_not_read() {
    let project = fixture("next-app");
    project.write("lib/data.js", &" ".repeat(1024 * 1024 + 1));
    let text = stdout(envsift(&project).arg("scan"), 0);
    assert!(text.contains("! Not every file could be read"), "{text}");
    let line = "lib/data.js  larger than 1024 KB";
    assert!(text.contains(line), "{text}");
    let json = stdout(envsift(&project).args(["scan", "--json"]), 0);
    let output: Value = serde_json::from_str(&json).unwrap();
    let file = json!([{ "file": "lib/data.js", "reason": "larger than 1024 KB" }]);
    assert_eq!(output["unreadable"], file);
}

#[test]
fn reports_an_empty_project() {
    let project = fixture("next-app");
    let empty = project.outside("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let mut command = envsift(&project);
    command.arg("-C").arg(&empty).arg("scan");
    let text = stdout(&mut command, 0);
    assert!(text.contains("No env variables found"), "{text}");
    assert!(text.contains("Looked at 0 files."), "{text}");
}

#[test]
fn rejects_a_missing_directory() {
    let project = fixture("next-app");
    let missing = project.outside("missing");
    let output = envsift(&project)
        .arg("-C")
        .arg(&missing)
        .arg("scan")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}
