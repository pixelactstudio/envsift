//! `envsift scan` against the fixture projects.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use std::collections::BTreeSet;
use std::fmt::Write as _;

use core_common::{Project, assert_no_values, envsift, fixture, project, stdout};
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
fn hides_names_that_only_tests_scripts_and_ci_use() {
    let project = fixture("next-app");
    let workflow = "jobs:\n  test:\n    steps:\n      - run: npm publish\n        env:\n          \
                    REGISTRY_TOKEN: ${{ secrets.REGISTRY_TOKEN }}\n";
    project.write(".github/workflows/release.yml", workflow);
    project.write("lib/db.test.ts", "const url = process.env.TEST_DB_URL;\n");
    project.write("scripts/seed.ts", "const rows = process.env.SEED_ROWS;\n");

    let text = stdout(envsift(&project).arg("scan"), 0);
    assert!(!text.contains("REGISTRY_TOKEN"), "{text}");
    assert!(!text.contains("TEST_DB_URL"), "{text}");
    assert!(!text.contains("SEED_ROWS"), "{text}");
    let hidden = "3 only in tests, scripts or CI";
    assert!(text.contains(hidden), "{text}");
    let json = stdout(envsift(&project).args(["scan", "--json"]), 0);
    let output: Value = serde_json::from_str(&json).unwrap();
    let hidden = json!({ "scripts": 1, "tests": 1, "ci": 1, "optional": 0, "unclear": 0 });
    assert_eq!(output["hidden"], hidden);
    // Those in the env files count too.
    assert_eq!(output["total"], 8);

    let text = stdout(envsift(&project).args(["scan", "--all"]), 0);
    assert!(text.contains("\nScripts  1 variable\n"), "{text}");
    assert!(text.contains("\nTests  1 variable\n"), "{text}");
    assert!(text.contains("\nCI  1 variable\n"), "{text}");
}

#[test]
fn filters_by_name_and_by_what_is_wrong() {
    let project = fixture("next-app");
    let check = "if (!process.env.START_KEY) throw new Error(\"START_KEY\");\n";
    project.write("lib/start.ts", check);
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
    // Nothing says that the code needs `BUILD_ID`.
    assert_eq!(names(&["--missing"]), ["START_KEY"]);
    let undocumented = ["BUILD_ID", "JWT_SIGNING_KEY", "START_KEY"];
    assert_eq!(names(&["--undocumented"]), undocumented);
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
fn many_variables_get_a_summary() {
    let project = fixture("next-app");
    let mut code = String::new();
    let mut example = String::new();
    for number in 10..60 {
        let _ = writeln!(code, "if (!process.env.KEY_{number}) throw new Error();");
        let _ = writeln!(example, "OLD_{number}=");
    }
    project.write("lib/many.ts", &code);
    project.write(".env.staging.example", &example);
    let read = |args: &[&str]| {
        let mut command = envsift(&project);
        stdout(command.arg("scan").args(args).env("COLUMNS", "80"), 0)
    };
    let text = read(&[]);
    assert!(text.lines().count() < 60, "{text}");
    for expected in [
        "Apps  1 app\n",
        "Missing  50, the code stops without it\n",
        "and 40 more (envsift scan --missing)",
        "In no example file  52, ",
        "and 42 more (envsift scan --undocumented)",
        "Unused  51, ",
        "and 41 more (envsift scan --unused)",
        "108 variables, 51 of them not in the code of an app",
        "→ envsift scan --all  every variable",
    ] {
        assert!(text.contains(expected), "{expected} is not in {text}");
    }
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "{line}");
    }
    // Whoever asks for something gets all of it.
    for args in [&["--all"][..], &["--missing"], &["key"], &["--details"]] {
        let text = read(args);
        assert!(text.contains("KEY_59"), "{args:?}: {text}");
    }
}

#[test]
fn says_which_package_may_read_a_name() {
    let project = project(&[
        ("package.json", r#"{ "dependencies": { "stripe": "20" } }"#),
        ("app.js", "process.env.A;\n"),
        (".env.example", "A=\nSTRIPE_OLD_PRICE=\n"),
    ]);
    let text = stdout(envsift(&project).args(["scan", "--unused"]), 0);
    let line = ".env.example:2  maybe read by stripe";
    assert!(text.contains(line), "{text}");

    // Without much room the file stays, not the package.
    let package = r#"{ "dependencies": { "@stripe/react-stripe-js": "5" } }"#;
    project.write("package.json", package);
    let example = "A=\nNEXT_PUBLIC_STRIPE_PREMIUM_NEW_PLAN_PRICE=\n";
    project.write(".env.example", example);
    let mut command = envsift(&project);
    command.args(["scan", "--unused"]).env("COLUMNS", "80");
    let text = stdout(&mut command, 0);
    assert!(text.contains(".env.example:2  maybe read by"), "{text}");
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

/// Two apps that depend on a package which reads `DB_URL`. Only `api` has a value.
fn apps_around_a_package(code_of_web: &str) -> Project {
    project(&[
        ("package.json", r#"{"workspaces":["apps/*","packages/*"]}"#),
        ("packages/db/package.json", r#"{"name":"db"}"#),
        ("packages/db/index.js", "connect(process.env.DB_URL);\n"),
        (
            "apps/api/package.json",
            r#"{"name":"api","dependencies":{"db":"*"}}"#,
        ),
        (
            "apps/web/package.json",
            r#"{"name":"web","dependencies":{"db":"*"}}"#,
        ),
        ("apps/api/index.js", "require('db');\n"),
        ("apps/api/.env", "DB_URL=postgres://localhost/api\n"),
        ("apps/web/index.js", code_of_web),
    ])
}

/// What `scan` and `why` say about `DB_URL`.
fn verdicts(project: &Project) -> [Value; 2] {
    let scan = stdout(envsift(project).args(["scan", "--all", "--json"]), 0);
    let scan: Value = serde_json::from_str(&scan).unwrap();
    let variables = scan["variables"].as_array().unwrap();
    let variable = variables.iter().find(|it| it["name"] == "DB_URL");
    let why = envsift(project)
        .args(["why", "DB_URL", "--json"])
        .output()
        .unwrap();
    let why: Value = serde_json::from_slice(&why.stdout).unwrap();
    [
        variable.unwrap()["status"].clone(),
        why["variables"][0]["verdict"].clone(),
    ]
}

#[test]
fn an_app_that_only_depends_on_the_package_needs_no_value() {
    let project = apps_around_a_package("require('db');\n");
    assert_eq!(verdicts(&project), ["set", "set"]);
}

#[test]
fn an_app_that_reads_it_and_gets_no_value_makes_it_partly_set() {
    let project = apps_around_a_package("connect(process.env.DB_URL);\n");
    assert_eq!(verdicts(&project), ["partly", "partly"]);
}

#[test]
fn says_which_env_files_it_could_not_read() {
    let project = project(&[("index.js", "start(process.env.API_URL);\n")]);
    let env = std::fs::File::create(project.root.join(".env")).unwrap();
    env.set_len(8 * 1024 * 1024 + 1).unwrap();
    let unreadable = json!([{ "file": ".env", "reason": "larger than 8 MB" }]);
    let text = stdout(envsift(&project).args(["scan", "--json"]), 0);
    let output: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(output["unreadable"], unreadable);
    let text = stdout(envsift(&project).args(["why", "API_URL"]), 1);
    assert_eq!(text.matches("larger than 8 MB").count(), 1, "{text}");
}
