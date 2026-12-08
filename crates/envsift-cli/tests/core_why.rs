//! `envsift why` against the fixture projects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use core_common::{assert_no_values, envsift, fixture, stdout};
use serde_json::Value;

/// `file status` for every env file in `why --json` output.
fn statuses(explanation: &Value) -> Vec<String> {
    explanation["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            let name = file["file"].as_str().unwrap();
            let status = file["status"].as_str().unwrap();
            format!("{name} {status}")
        })
        .collect()
}

fn why_json(project: &str, args: &[&str], code: i32) -> Value {
    let project = fixture(project);
    let mut command = envsift(&project);
    command
        .env_remove(args[0])
        .arg("why")
        .args(args)
        .arg("--json");
    let text = stdout(&mut command, code);
    assert_no_values(&text);
    serde_json::from_str(&text).unwrap()
}

#[test]
fn explains_where_a_value_comes_from() {
    let project = fixture("next-app");
    let mut command = envsift(&project);
    command
        .env_remove("STRIPE_SECRET_KEY")
        .args(["why", "STRIPE_SECRET_KEY"]);
    let text = stdout(&mut command, 0);
    assert_no_values(&text);
    insta::assert_snapshot!("stripe_secret_key", text.trim_end());
}

#[test]
fn follows_the_load_order_of_each_mode() {
    let development = why_json("next-app", &["STRIPE_SECRET_KEY"], 0);
    assert_eq!(development["source"], ".env.local");
    assert_eq!(development["framework"], "next");
    assert_eq!(development["mode"], "development");
    let expected = [
        ".env.development.local missing",
        ".env.local wins",
        ".env.development missing",
        ".env overridden",
        ".env.production not-loaded",
    ];
    assert_eq!(statuses(&development), expected);
    assert_eq!(development["secretLike"], true);

    let test = why_json("next-app", &["STRIPE_SECRET_KEY", "--mode", "test"], 0);
    assert_eq!(test["source"], ".env");
    let expected = [
        ".env.test.local missing",
        ".env.local skipped",
        ".env.test missing",
        ".env wins",
        ".env.production not-loaded",
    ];
    assert_eq!(statuses(&test), expected);
}

#[test]
fn the_shell_wins_over_env_files() {
    let project = fixture("next-app");
    let mut command = envsift(&project);
    command
        .env("STRIPE_SECRET_KEY", "shell-value-for-the-why-test")
        .args(["why", "STRIPE_SECRET_KEY", "--json"]);
    let text = stdout(&mut command, 0);
    assert!(!text.contains("shell-value-for-the-why-test"), "{text}");
    let explanation: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(explanation["source"], "shell");
    assert_eq!(explanation["shell"]["wins"], true);
    assert_eq!(statuses(&explanation)[1], ".env.local overridden");
}

#[test]
fn suggests_names_for_a_typo() {
    let project = fixture("next-app");
    let mut command = envsift(&project);
    command
        .env_remove("STRIPE_SECRET_KY")
        .args(["why", "STRIPE_SECRET_KY"]);
    let text = stdout(&mut command, 1);
    assert!(text.starts_with("✗ STRIPE_SECRET_KY is not set"), "{text}");
    assert!(text.contains("? Did you mean STRIPE_SECRET_KEY?"), "{text}");
    assert!(text.contains("Add STRIPE_SECRET_KY= to .env"), "{text}");
}

#[test]
fn points_to_files_of_other_modes() {
    let explanation = why_json("next-app", &["NEXT_PUBLIC_ADMIN_SECRET"], 1);
    assert_eq!(explanation["defined"], false);
    assert_eq!(explanation["publicPrefix"], "NEXT_PUBLIC_");
    let hints: Vec<&str> = explanation["hints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hint| hint.as_str().unwrap())
        .collect();
    let elsewhere = "It is set in .env.production, which Next.js does not load in mode \
                     development.";
    let has = |prefix: &str| hints.iter().any(|hint| hint.starts_with(prefix));
    assert!(has(elsewhere), "{hints:?}");
    let bundled = "NEXT_PUBLIC_ADMIN_SECRET is bundled into client code";
    assert!(has(bundled), "{hints:?}");
}

#[test]
fn uses_the_primary_framework_of_each_project() {
    let cases = [
        ("vite-app", "VITE_API_URL", "vite", ".env.development"),
        ("laravel-app", "APP_KEY", "laravel", ".env"),
        ("python-django", "DJANGO_DEBUG", "django", ".env"),
        ("node-express", "REDIS_URL", "node-dotenv", ".env"),
        ("go-service", "LISTEN_ADDR", "go-godotenv", ".env"),
        ("compose-stack", "WEB_PORT", "docker-compose", ".env"),
    ];
    for (project, variable, framework, source) in cases {
        let explanation = why_json(project, &[variable], 0);
        assert_eq!(explanation["framework"], framework, "{project}");
        assert_eq!(explanation["source"], source, "{project}");
    }
}
