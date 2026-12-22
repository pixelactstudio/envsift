//! `envsift scan` against the fixture projects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use std::collections::BTreeSet;

use core_common::{assert_no_values, envsift, fixture, stdout};
use serde_json::Value;

/// Variable names in `scan --json` output.
fn scanned_names(project: &str) -> BTreeSet<String> {
    let project = fixture(project);
    let text = stdout(envsift(&project).args(["scan", "--json"]), 0);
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
    insta::assert_snapshot!("vite_app_json", text.trim_end());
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
