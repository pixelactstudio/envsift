//! `envsift why` against the fixture projects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use core_common::{assert_no_values, envsift, fixture, project, stdout};
use serde_json::Value;

/// The first explanation in `why --json` output.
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
    let output: Value = serde_json::from_str(&text).unwrap();
    output["variables"][0].clone()
}

/// `file status` for every env file of the only app.
fn statuses(explanation: &Value) -> Vec<String> {
    let files = explanation["apps"][0]["files"].as_array().unwrap().iter();
    files
        .map(|file| {
            let name = file["file"].as_str().unwrap();
            let status = file["status"].as_str().unwrap();
            format!("{name} {status}")
        })
        .collect()
}

fn hints(explanation: &Value) -> Vec<&str> {
    let hints = explanation["apps"][0]["hints"].as_array().unwrap().iter();
    hints.map(|hint| hint["text"].as_str().unwrap()).collect()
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
    // Not even a part of the value: `sk_t` and the last characters.
    assert!(!text.contains("sk_") && !text.contains("•••"), "{text}");
    insta::assert_snapshot!("stripe_secret_key", text.trim_end());
}

#[test]
fn fits_into_a_narrow_terminal() {
    let project = fixture("next-app");
    for width in [60, 80, 120] {
        let mut command = envsift(&project);
        command
            .args(["why", "JWT_SIGNING_KEY"])
            .env_remove("JWT_SIGNING_KEY")
            .env("COLUMNS", width.to_string());
        let text = stdout(&mut command, 0);
        for line in text.lines() {
            assert!(line.chars().count() <= width, "{width}: {line}");
        }
    }
}

#[test]
fn follows_the_load_order_of_each_mode() {
    let development = why_json("next-app", &["STRIPE_SECRET_KEY"], 0);
    let app = &development["apps"][0];
    assert_eq!(development["verdict"], "set");
    assert_eq!(app["source"], ".env.local");
    assert_eq!(app["framework"], "next");
    assert_eq!(app["mode"], "development");
    let expected = [
        ".env.local used",
        ".env overridden",
        ".env.production other-mode",
    ];
    assert_eq!(statuses(&development), expected);
    assert_eq!(development["secretLike"], true);

    let test = why_json("next-app", &["STRIPE_SECRET_KEY", "--mode", "test"], 0);
    assert_eq!(test["apps"][0]["source"], ".env");
    let expected = [
        ".env used",
        ".env.local other-mode",
        ".env.production other-mode",
    ];
    assert_eq!(statuses(&test), expected);
    assert_eq!(
        hints(&test)[0],
        "`.env` has the name but no value, so the app gets an empty string."
    );
}

#[test]
fn the_shell_wins_over_env_files() {
    let project = fixture("next-app");
    let mut command = envsift(&project);
    command
        .env("STRIPE_SECRET_KEY", "shell-value-for-the-why-test")
        .args(["why", "STRIPE_SECRET_KEY", "--json"]);
    let text = stdout(&mut command, 0);
    assert!(!text.contains("shell-value"), "{text}");
    let output: Value = serde_json::from_str(&text).unwrap();
    let explanation = &output["variables"][0];
    assert_eq!(explanation["apps"][0]["source"], "shell");
    assert_eq!(explanation["apps"][0]["shell"]["wins"], true);
    assert_eq!(statuses(explanation)[0], ".env.local overridden");
    let shell = "Your shell sets STRIPE_SECRET_KEY, so changing it in `.env.local` does nothing.";
    assert!(hints(explanation)[0].starts_with(shell), "{text}");
}

#[test]
fn suggests_names_for_a_typo_first() {
    let project = fixture("next-app");
    let mut command = envsift(&project);
    command
        .env_remove("STRIPE_SECRET_KY")
        .args(["why", "STRIPE_SECRET_KY"]);
    let text = stdout(&mut command, 1);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..3],
        [
            "┃ ✗ There is no STRIPE_SECRET_KY in this project",
            "┃ Did you mean STRIPE_SECRET_KEY?",
            "┃ → envsift why STRIPE_SECRET_KEY",
        ]
    );
    // Adding the misspelled name would be the wrong thing to do.
    assert!(!text.contains("Add"), "{text}");
}

#[test]
fn points_to_files_of_other_modes() {
    let explanation = why_json("next-app", &["NEXT_PUBLIC_ADMIN_SECRET"], 1);
    assert_eq!(explanation["verdict"], "missing");
    assert_eq!(explanation["publicPrefix"], "NEXT_PUBLIC_");
    let file = &explanation["apps"][0]["files"];
    let file = file.as_array().unwrap().last().unwrap();
    assert_eq!(file["file"], ".env.production");
    assert_eq!(file["modes"], serde_json::json!(["production"]));
    let bundled = "NEXT_PUBLIC_ADMIN_SECRET goes into the browser bundle";
    let hints = hints(&explanation);
    let mut found = hints.iter().filter(|hint| hint.starts_with(bundled));
    assert!(found.next().is_some(), "{hints:?}");
}

#[test]
fn does_not_ask_to_put_node_env_into_a_file() {
    let project = fixture("next-app");
    let mut command = envsift(&project);
    command.env_remove("NODE_ENV").args(["why", "NODE_ENV"]);
    let text = stdout(&mut command, 0);
    assert!(text.contains("NODE_ENV is set by Node tools"), "{text}");
    assert!(!text.contains("Add"), "{text}");
}

#[test]
fn explains_several_variables() {
    let project = fixture("next-app");
    let mut command = envsift(&project);
    command
        .env_remove("DATABASE_URL")
        .env_remove("BUILD_ID")
        .args(["why", "DATABASE_URL", "BUILD_ID"]);
    let text = stdout(&mut command, 1);
    assert_no_values(&text);
    assert!(text.contains("✓ DATABASE_URL comes from .env:2"), "{text}");
    assert!(text.contains("✗ BUILD_ID is not set"), "{text}");
    assert!(text.contains("Add `BUILD_ID=` to `.env`"), "{text}");
}

#[test]
fn says_where_the_code_has_a_default() {
    let project = fixture("vite-app");
    let mut command = envsift(&project);
    let text = stdout(command.env_remove("PORT").args(["why", "PORT"]), 1);
    assert!(text.contains("PORT is not set, but optional"), "{text}");
    assert!(text.contains("The code can do without it"), "{text}");
    assert!(text.contains("vite.config.ts:4"), "{text}");
    let explanation = why_json("vite-app", &["API_TOKEN"], 0);
    assert_eq!(explanation["optionalBy"], Value::Null);
}

#[test]
fn needs_a_name_without_a_terminal() {
    let project = fixture("next-app");
    let output = envsift(&project).arg("why").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    let error = "`envsift why` needs a variable";
    assert!(stderr.contains(error), "{stderr}");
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
        let app = &explanation["apps"][0];
        assert_eq!(app["framework"], framework, "{project}");
        assert_eq!(app["source"], source, "{project}");
    }
}

#[test]
fn shows_a_mode_only_when_it_picks_the_files() {
    for (project, variable) in [("compose-stack", "WEB_PORT"), ("laravel-app", "APP_KEY")] {
        let project = fixture(project);
        let mut command = envsift(&project);
        command.env_remove(variable).args(["why", variable]);
        let text = stdout(&mut command, 0);
        assert!(!text.contains(" mode"), "{text}");
    }
}

#[test]
fn does_not_send_people_to_env_files_that_nothing_reads() {
    let project = project(&[
        (
            "package.json",
            r#"{ "name": "app", "dependencies": { "@angular/core": "21" } }"#,
        ),
        ("angular.json", "{}"),
        ("src/main.ts", "const url = process.env.API_ORIGIN;\n"),
    ]);
    let mut command = envsift(&project);
    command.env_remove("API_ORIGIN").args(["why", "API_ORIGIN"]);
    let text = stdout(&mut command, 1);
    assert!(text.contains("Angular reads no env files"), "{text}");
    assert!(!text.contains("Add `API_ORIGIN="), "{text}");
    assert!(text.contains("This app loads no env file."), "{text}");
}

#[test]
fn names_the_file_to_make_when_there_is_none() {
    let project = project(&[
        (
            "package.json",
            r#"{ "scripts": { "start": "next start" } }"#,
        ),
        ("next.config.js", ""),
        ("lib/api.ts", "const url = process.env.API_ORIGIN;\n"),
    ]);
    let mut command = envsift(&project);
    command.env_remove("API_ORIGIN").args(["why", "API_ORIGIN"]);
    let text = stdout(&mut command, 1);
    // The same file as `envsift setup`.
    let step = "Add `API_ORIGIN=` to `.env`";
    assert!(text.contains(step), "{text}");
    let line = "None of the env files that this app loads exists yet.";
    assert!(text.contains(line), "{text}");
}

#[test]
fn a_rename_is_only_advised_when_it_helps() {
    let answer = |name: &str, files: &[(&str, &str)]| {
        let package = r#"{ "scripts": { "dev": "vite" }, "devDependencies": { "vite": "7" } }"#;
        let mut all = vec![
            ("package.json", package),
            ("index.html", ""),
            ("vite.config.ts", ""),
        ];
        all.extend(files);
        let project = project(&all);
        let mut command = envsift(&project);
        stdout(command.env_remove(name).args(["why", name]), 1)
    };
    let read = "const url = import.meta.env.API_ORIGIN;\n";
    let text = answer("API_ORIGIN", &[("src/main.ts", read)]);
    assert!(text.contains("Rename it to VITE_API_ORIGIN."), "{text}");

    // The server needs the name as it is.
    let server = ("server/index.ts", "const url = process.env.API_ORIGIN;\n");
    let text = answer("API_ORIGIN", &[("src/main.ts", read), server]);
    assert!(!text.contains("Rename"), "{text}");
    assert!(text.contains("unless the server passes it on"), "{text}");

    // The scanner only thinks of the browser because of the name.
    let env = "export const url = isServer ? process.env.NEXT_PUBLIC_URL : fromPage('url');\n";
    let text = answer("NEXT_PUBLIC_URL", &[("env.ts", env)]);
    assert!(!text.contains("Rename"), "{text}");
    assert!(
        text.contains("only when the project passes it on"),
        "{text}"
    );
}

#[test]
fn the_public_prefix_of_sveltekit_ends_with_version_3() {
    let answer = |version: &str| {
        let package = format!(r#"{{ "devDependencies": {{ "@sveltejs/kit": "{version}" }} }}"#);
        let project = project(&[
            ("package.json", package.as_str()),
            (".env", "API_ORIGIN=http://localhost\n"),
            (
                "src/lib/api.ts",
                "import { API_ORIGIN } from \"$env/static/public\";\n",
            ),
        ]);
        let mut command = envsift(&project);
        command.env_remove("API_ORIGIN").args(["why", "API_ORIGIN"]);
        stdout(&mut command, 0)
    };
    let text = answer("^2.20.0");
    assert!(text.contains("Rename it to PUBLIC_API_ORIGIN."), "{text}");
    let text = answer("^3.0.0");
    assert!(!text.contains("PUBLIC_"), "{text}");
}
