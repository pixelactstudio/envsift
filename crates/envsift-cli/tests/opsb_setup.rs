//! `envsift setup` without a terminal: what it writes, what it leaves and what it says. The
//! questions are covered by the unit tests of `setup::session` and by `system_setup.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod opsb_common;

use std::fmt::Write as _;

use opsb_common::{Project, describe, output, stdout};
use serde_json::{Value, json};

fn env_value(text: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    text.lines()
        .rev()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(|value| value.trim_matches('"').to_owned())
}

fn report(project: &Project, args: &[&str], code: i32) -> Value {
    let out = stdout(
        project.envsift().arg("setup").args(args).arg("--json"),
        code,
    );
    serde_json::from_str(&out).unwrap()
}

fn names(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().or(item.as_str()).unwrap())
        .collect()
}

/// An example file in the style of a large app: no decorators, and a blank variable for every
/// feature. Only the code says which ones matter.
fn large_project() -> Project {
    let project = Project::empty();
    let mut example = String::from(
        "# - DATABASE ************************************\n\
         DATABASE_URL=\"postgresql://postgres:@localhost:5450/app\"\n\
         INSIGHTS_DATABASE_URL=\n\
         # ***********************************************\n\n\
         #   - AUTH\n\
         # @see: https://auth.example/docs\n\
         # You can use: `openssl rand -base64 32` to generate one\n\
         AUTH_SECRET=\n\n\
         # Turns credential sync on. Generate with: openssl rand -hex 32\n\
         SYNC_SECRET=\n\n\
         # Get your key here: https://mail.example/keys\n\
         MAIL_KEY=\n\n\
         # Stripe\nSTRIPE_KEY=\nSTRIPE_CLIENT=\n\n",
    );
    for number in 0..12 {
        writeln!(example, "FEATURE_{number}=").unwrap();
    }
    project.write(".env.example", &example);
    project.write(
        "docker-compose.yml",
        "services:\n  database:\n    image: postgres\n    environment:\n      \
         - POSTGRES_USER=unicorn\n      - POSTGRES_PASSWORD=magical-words\n    \
         ports: ['5432:5432']\n",
    );
    project.write(
        "apps/web/next.config.ts",
        "if (!process.env.AUTH_SECRET) throw new Error('Please set AUTH_SECRET');\n\
         if (!process.env.MAIL_KEY) throw new Error('Please set MAIL_KEY');\n",
    );
    project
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
    let report = report(&project, &["--yes"], 0);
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
fn writes_what_it_can_and_lists_the_rest() {
    let project = Project::empty();
    project.write(
        ".env.example",
        "# @docs https://example.com/keys\nPAYMENT_API_KEY=\n# @type=port\nPORT=8080\n",
    );
    let out = stdout(project.envsift().args(["setup", "--yes"]), 1);
    assert!(out.contains("Wrote 1 value to .env"), "{out}");
    assert!(out.contains("Still needed  1 value"), "{out}");
    assert!(out.contains("PAYMENT_API_KEY"), "{out}");
    assert!(out.contains("https://example.com/keys"), "{out}");
    assert_eq!(project.read(".env"), "PORT=8080\n");

    // Once a person has added it, there is nothing left to do.
    project.write(".env", "PORT=8080\nPAYMENT_API_KEY=abc\n");
    let out = stdout(project.envsift().arg("setup"), 0);
    assert!(out.contains(".env has every value the app needs"), "{out}");
}

#[test]
fn large_examples_only_need_what_the_code_needs() {
    let project = large_project();
    let report = report(&project, &["--yes"], 1);
    assert_eq!(
        report["filled"],
        json!([
            { "name": "DATABASE_URL", "source": "default" },
            { "name": "AUTH_SECRET", "source": "generated" },
        ])
    );
    assert_eq!(
        report["missing"],
        json!([{
            "name": "MAIL_KEY",
            "reason": "apps/web/next.config.ts:2 stops without it",
            "section": "AUTH",
            "docs": "https://mail.example/keys",
        }])
    );
    let skipped = names(&report["skipped"]);
    assert_eq!(skipped.len(), 16);
    // A guess would point at the wrong database or switch a feature on.
    assert!(skipped.contains(&"INSIGHTS_DATABASE_URL"));
    assert!(skipped.contains(&"SYNC_SECRET"));

    let env = project.read(".env");
    assert_eq!(
        env_value(&env, "DATABASE_URL").as_deref(),
        Some("postgresql://postgres:@localhost:5450/app"),
        "the example wins over a guess from the compose file"
    );
    let secret = env_value(&env, "AUTH_SECRET").unwrap();
    assert_eq!(secret.len(), 44, "openssl rand -base64 32");
}

#[test]
fn starts_from_the_code_without_an_example_file() {
    let project = Project::empty();
    project.write(
        "src/server.js",
        "if (!process.env.DATABASE_URL) throw new Error('Set DATABASE_URL');\n\
         start(process.env.PORT || 3000, process.env.MAIL_KEY, process.env.NODE_ENV);\n",
    );
    project.write("src/server.test.js", "start(process.env.TEST_KEY);\n");
    let missing = report(&project, &["--dry-run"], 0);
    assert_eq!(missing["example"], Value::Null);
    assert_eq!(missing["file"], json!(".env"));
    assert_eq!(names(&missing["missing"]), ["DATABASE_URL", "MAIL_KEY"]);
    let reason = |at: usize| missing["missing"][at]["reason"].as_str().unwrap();
    assert_eq!(reason(0), "src/server.js:1 stops without it");
    assert_eq!(reason(1), "src/server.js:2 reads it");
    assert_eq!(missing["skipped"], json!([]), "PORT has a default");
    assert_eq!(missing["unlisted"], json!(["DATABASE_URL", "MAIL_KEY"]));

    // The next person gets the names from an example file.
    let run = output(project.envsift().args(["setup", "--yes"]), 1);
    let stderr = String::from_utf8(run.stderr).unwrap();
    assert!(stderr.contains("There is no example file"), "{stderr}");
    assert!(stderr.contains("envsift fix --only example"), "{stderr}");
    output(
        project
            .envsift()
            .args(["fix", "--only", "example", "--yes"]),
        0,
    );
    assert!(project.read(".env.example").contains("\nMAIL_KEY=\n"));
    let listed = report(&project, &["--dry-run"], 0);
    assert_eq!(listed["example"], json!(".env.example"));
    assert_eq!(listed["unlisted"], json!([]));

    let nothing = Project::empty();
    let run = output(nothing.envsift().args(["setup", "--yes"]), 2);
    let printed = describe(&run);
    assert!(printed.contains("reads no variables"), "{printed}");

    // Of many names, nothing says which ones the app needs.
    let many: String = (0..12).fold(String::new(), |mut text, at| {
        writeln!(text, "use(process.env.FEATURE_{at});").unwrap();
        text
    });
    nothing.write("features.js", &many);
    let run = output(nothing.envsift().args(["setup", "--yes"]), 0);
    let printed = describe(&run);
    assert!(printed.contains("Nothing to write to .env."), "{printed}");
    assert!(printed.contains("Left blank  12 values"), "{printed}");
    assert!(!nothing.root.join(".env").exists());
}

#[test]
fn what_a_person_emptied_stays_empty() {
    let project = Project::empty();
    project.write(
        ".env.example",
        "PORT=3000\nTRACKING=on\nMAIL_KEY=\nAUTH_URL=http://localhost:3000\nSESSION_SECRET=\n",
    );
    project.write(
        "server.js",
        "if (!process.env.AUTH_URL) throw new Error('AUTH_URL');\n\
         start(process.env.PORT, process.env.TRACKING, process.env.MAIL_KEY);\n\
         sign(process.env.SESSION_SECRET);\n",
    );
    let emptied = "PORT=4000\nTRACKING=\nMAIL_KEY=\n";
    project.write(".env", &format!("{emptied}AUTH_URL=\nSESSION_SECRET=\n"));
    let left = report(&project, &["--yes"], 0);
    // The app stops without the first one, and a copy of the example has no secret yet.
    assert_eq!(names(&left["filled"]), ["AUTH_URL", "SESSION_SECRET"]);
    assert_eq!(left["skipped"], json!(["TRACKING", "MAIL_KEY"]));
    assert_eq!(left["missing"], json!([]));
    let env = project.read(".env");
    let kept = format!("{emptied}AUTH_URL=http://localhost:3000\n");
    assert!(env.starts_with(&kept), "{env}");
    // Whoever names it wants the value.
    report(&project, &["--yes", "--only", "TRACKING"], 0);
    assert!(project.read(".env").contains("\nTRACKING=on\n"));
}

#[test]
fn asks_for_what_the_example_forgot() {
    let project = Project::empty();
    project.write(".env.example", "PORT=3000\n");
    project.write("mail.js", "send(process.env.MAIL_KEY, process.env.PORT);\n");
    // Without anybody to ask, that alone does not make it a value that is missing, and a dry run
    // says what `--yes` says.
    for flag in ["--dry-run", "--yes"] {
        let small = report(&project, &[flag], 0);
        assert_eq!(small["missing"], json!([]), "{flag}");
        assert_eq!(small["unlisted"], json!(["MAIL_KEY"]), "{flag}");
    }

    // Of many names it only asks for the ones that the app needs.
    let project = large_project();
    project.write("mail.js", "send(process.env.MAIL_NAME);\n");
    let check = "if (!process.env.MAIL_HOOK) throw new Error('MAIL_HOOK');\n";
    project.write("apps/web/config.js", check);
    let large = report(&project, &["--dry-run"], 0);
    assert_eq!(names(&large["missing"]), ["MAIL_KEY", "MAIL_HOOK"]);
    assert_eq!(large["unlisted"], json!(["MAIL_HOOK", "MAIL_NAME"]));
    assert!(!names(&large["skipped"]).contains(&"MAIL_NAME"));
    // Whoever names it gets asked.
    let named = report(&project, &["--dry-run", "--only", "MAIL_NAME"], 0);
    assert_eq!(names(&named["skipped"]), ["MAIL_NAME"]);
}

#[test]
fn lists_values_that_only_stand_in_for_a_key() {
    let project = Project::empty();
    project.write(".env.example", "PORT=3000\nRESEND_API_KEY=resend-api-key\n");
    // It only hands the value on, so that says nothing about it.
    project.write(
        "compose.yaml",
        "services:\n  app:\n    environment:\n      RESEND_API_KEY: ${RESEND_API_KEY:-}\n",
    );
    let run = output(project.envsift().args(["setup", "--yes"]), 0);
    let printed = describe(&run);
    assert!(printed.contains("Stand-ins  1 value"), "{printed}");
    assert!(printed.contains("asks for your own keys"), "{printed}");
    assert_eq!(
        project.read(".env"),
        "PORT=3000\nRESEND_API_KEY=resend-api-key\n"
    );

    let later = report(&project, &["--yes"], 0);
    assert_eq!(later["standIns"], json!(["RESEND_API_KEY"]));
    assert_eq!(later["kept"], json!(["PORT", "RESEND_API_KEY"]));
    project.write(".env", "PORT=3000\nRESEND_API_KEY=mine\n");
    let later = report(&project, &["--yes"], 0);
    assert_eq!(later["standIns"], json!([]));
}

#[test]
fn a_dry_run_shows_the_plan_and_writes_nothing() {
    let project = large_project();
    let run = output(project.envsift().args(["setup", "--dry-run"]), 0);
    let out = String::from_utf8(run.stdout).unwrap();
    assert!(out.contains("Would write to .env  2 values"), "{out}");
    assert!(out.contains("postgresql://localhost:5450/app"), "{out}");
    assert!(out.contains("random"), "{out}");
    assert!(out.contains("MAIL_KEY"), "{out}");
    assert!(out.contains("Stripe 2"), "{out}");
    let stderr = String::from_utf8(run.stderr).unwrap();
    assert!(
        !stderr.contains("decorator"),
        "`@see` is no mistake: {stderr}"
    );
    assert!(!project.root.join(".env").exists());
    assert!(!project.root.join(".gitignore").exists());

    let report = report(&project, &["--dry-run"], 0);
    assert_eq!(report["dryRun"], json!(true));
    assert_eq!(report["written"], json!(false));
    assert_eq!(names(&report["filled"]), ["DATABASE_URL", "AUTH_SECRET"]);
}

#[test]
fn a_long_dry_run_is_counted_and_shows_no_secret() {
    let project = Project::empty();
    let mut example = String::from("REDIS_AUTH=myredissecret\nE2E_QA_PASSWORD=password\n");
    project.write(".env.example", &example);
    let short = stdout(project.envsift().args(["setup", "--dry-run"]), 0);
    assert!(short.contains("REDIS_AUTH"), "{short}");
    assert!(!short.contains("myredissecret"), "{short}");

    for number in 0..40 {
        writeln!(example, "PORT_{number}=30{number}").unwrap();
    }
    project.write(".env.example", &example);
    let long = stdout(project.envsift().args(["setup", "--dry-run"]), 0);
    assert!(long.contains("from the example file"), "{long}");
    assert!(long.contains("and 39 more"), "{long}");
    assert!(long.lines().count() < 20, "{long}");

    // A password that everybody knows gets the app started, and is named to be replaced.
    let dry = report(&project, &["--dry-run"], 0);
    let written = report(&project, &["--yes"], 0);
    for list in ["filled", "missing", "skipped", "standIns"] {
        assert_eq!(dry[list], written[list]);
    }
    assert_eq!(written["missing"], json!([]));
    assert_eq!(written["standIns"], json!(["E2E_QA_PASSWORD"]));
    assert!(project.read(".env").contains("E2E_QA_PASSWORD=password"));
}

#[cfg(unix)]
#[test]
fn does_not_write_through_a_link_that_came_with_the_repository() {
    use std::os::unix::fs::symlink;

    let project = Project::empty();
    project.write(".env.example", "PORT=3000\n");
    let elsewhere = project.outside("elsewhere");
    std::fs::write(&elsewhere, "A=1\n").unwrap();
    symlink(&elsewhere, project.root.join(".env")).unwrap();
    let run = output(project.envsift().args(["setup", "--yes"]), 3);
    let printed = opsb_common::describe(&run);
    assert!(printed.contains("elsewhere"), "{printed}");
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "A=1\n");

    // Whoever names the file means it.
    output(
        project.envsift().args(["setup", "--yes", "--out", ".env"]),
        0,
    );
    let text = std::fs::read_to_string(&elsewhere).unwrap();
    assert_eq!(text, "A=1\nPORT=3000\n");
}

#[cfg(unix)]
#[test]
fn a_project_behind_a_link_is_the_same_project() {
    let project = Project::empty();
    project.write(".env.example", "PORT=3000\n");
    let linked = project.outside("linked");
    std::os::unix::fs::symlink(&project.root, &linked).unwrap();
    let out = linked.join(".env.new");
    let written = report(&project, &["--yes", "--out", out.to_str().unwrap()], 0);
    assert_eq!(written["file"], json!(".env.new"));
    assert_eq!(project.read(".env.new"), "PORT=3000\n");
    assert!(project.read(".gitignore").contains("/.env.new\n"));

    let there = report(&project, &["--yes", "-C", linked.to_str().unwrap()], 0);
    assert_eq!(there["file"], json!(".env"));
    assert!(project.read(".gitignore").contains("/.env\n"));
}

#[test]
fn never_prints_a_password() {
    let project = Project::empty();
    project.write(".env.example", "DATABASE_DIRECT_URL=\nPOSTGRES_PASSWORD=\n");
    project.write(
        "compose.yaml",
        "services:\n  db:\n    image: postgres\n    environment:\n      \
         POSTGRES_PASSWORD: magical-words\n    ports: ['5433:5432']\n",
    );
    for flag in ["--dry-run", "--yes"] {
        let run = output(project.envsift().args(["setup", flag]), 0);
        let printed = opsb_common::describe(&run);
        assert!(!printed.contains("magical-words"), "{printed}");
    }
    let dry = Project::empty();
    dry.write(".env.example", "DATABASE_DIRECT_URL=\n");
    dry.write("compose.yaml", &project.read("compose.yaml"));
    let out = stdout(dry.envsift().args(["setup", "--dry-run"]), 0);
    assert!(
        out.contains("postgres://••••@localhost:5433/postgres"),
        "{out}"
    );
    assert!(project.read(".env").contains("magical-words"));
}

#[test]
fn takes_values_from_another_file() {
    let project = Project::empty();
    project.write(".env.example", "A_TOKEN=\nB_TOKEN=\nPORT=3000\n");
    project.write("../old/.env", "A_TOKEN=from-old\nPORT=4000\nOTHER=1\n");
    let report = report(&project, &["--yes", "--from", "../old/.env"], 1);
    assert_eq!(
        report["filled"],
        json!([
            { "name": "A_TOKEN", "source": "file:../old/.env" },
            { "name": "PORT", "source": "file:../old/.env" },
        ])
    );
    assert_eq!(names(&report["missing"]), ["B_TOKEN"]);
    assert_eq!(project.read(".env"), "A_TOKEN=from-old\nPORT=4000\n");

    let missing = output(
        project
            .envsift()
            .args(["setup", "--yes", "--from", "nope.env"]),
        3,
    );
    assert!(String::from_utf8_lossy(&missing.stderr).contains("nope.env"));
}

/// An app that takes all but one of its values from two files.
fn with_values_in_two_files() -> Project {
    let project = Project::empty();
    project.write(
        "package.json",
        r#"{ "dependencies": { "next": "16.0.0" } }"#,
    );
    project.write(".env.example", "API_URL=\nAPP_TOKEN=\nREGION=\n");
    project.write("mail.js", "send(process.env.MAIL_KEY);\n");
    project.write(".env.local", "API_URL=http://localhost:1\nMAIL_KEY=m\n");
    project.write(".env", "API_URL=http://localhost:2\nREGION=eu\n");
    project
}

#[test]
fn a_named_file_gets_no_copy_that_nobody_asked_for() {
    let project = with_values_in_two_files();
    project.write(
        ".env.local",
        "API_URL=http://localhost:1\nAPP_TOKEN=t\nREGION=us\n",
    );
    let args = ["--yes", "--out", "new.env"];
    let nothing = report(&project, &args, 0);
    assert_eq!(nothing["file"], json!("new.env"));
    assert_eq!(nothing["written"], json!(false));
    assert_eq!(nothing["filled"], json!([]));
    assert_eq!(nothing["keptIn"], json!([".env.local"]));
    let run = output(project.envsift().arg("setup").args(args), 0);
    let printed = describe(&run);
    let expected = "Nothing written to new.env: .env.local has every value the app needs.";
    assert!(printed.contains(expected), "{printed}");
    let copy = "envsift setup --out new.env --from .env.local";
    assert!(printed.contains(copy), "{printed}");
    assert!(!project.root.join("new.env").exists());

    // The file that `setup` writes comes first.
    let own = report(&project, &["--yes"], 0);
    assert_eq!(own["keptIn"], json!([".env", ".env.local"]));
}

#[test]
fn a_named_file_says_where_the_rest_is() {
    let project = with_values_in_two_files();
    let args = ["--yes", "--out", "new.env"];
    let missing = report(&project, &args, 1);
    assert_eq!(names(&missing["missing"]), ["APP_TOKEN"]);
    assert_eq!(missing["written"], json!(false));
    assert_eq!(missing["keptIn"], json!([".env.local", ".env"]));
    let run = output(project.envsift().arg("setup").args(args), 1);
    let printed = describe(&run);
    let expected = "Nothing written to new.env: .env.local and .env have 2 of the values.";
    assert!(printed.contains(expected), "{printed}");
    assert!(!project.root.join("new.env").exists());

    // The command that it names, with the file that wins first.
    let copy = "envsift setup --out new.env --from .env.local --from .env";
    assert!(printed.contains(copy), "{printed}");
    let mut command = project.envsift();
    command.args(copy.split(' ').skip(1)).arg("--yes");
    let run = output(&mut command, 1);
    assert!(!describe(&run).contains("of the values"), "{run:?}");
    let expected = "API_URL=http://localhost:1\nREGION=eu\nMAIL_KEY=m\n";
    assert_eq!(project.read("new.env"), expected);
    assert!(project.read(".gitignore").contains("/new.env\n"));
}

#[test]
fn only_limits_the_run_to_some_variables() {
    let project = Project::empty();
    project.write(".env.example", "APP_PORT=1\nAPP_HOST=0.0.0.0\nOTHER=2\n");
    let report = report(&project, &["--yes", "--only", "APP_*"], 0);
    assert_eq!(names(&report["filled"]), ["APP_PORT", "APP_HOST"]);

    let typo = output(
        project
            .envsift()
            .args(["setup", "--yes", "--only", "APP_PROT"]),
        2,
    );
    let stderr = String::from_utf8_lossy(&typo.stderr);
    assert!(stderr.contains("did you mean `APP_PORT`"), "{stderr}");
}

#[test]
fn values_in_env_local_count() {
    let project = Project::empty();
    project.write(".env.example", "A_TOKEN=\nPORT=3000\n");
    project.write(".env.local", "A_TOKEN=mine\nPORT=4000\n");
    let report = report(&project, &["--yes"], 0);
    assert_eq!(report["kept"], json!(["A_TOKEN", "PORT"]));
    assert!(!project.root.join(".env").exists());
}

#[test]
fn fills_in_other_example_files() {
    let project = Project::empty();
    project.write(".env.appStore.example", "PORT=3000\n");

    // Without the usual example file, the error has the commands for the others.
    let run = output(project.envsift().args(["setup", "--yes"]), 2);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("envsift setup .env.appStore.example --out .env"),
        "{stderr}"
    );

    let first = report(&project, &[".env.appStore.example", "--yes"], 0);
    assert_eq!(first["file"], json!(".env.appStore"));
    assert_eq!(project.read(".env.appStore"), "PORT=3000\n");
    // The only example file for an app needs no name.
    project.write("apps/api/.env.example", "PORT=5555\n");
    let only = report(&project, &["--dry-run"], 0);
    assert_eq!(only["file"], json!("apps/api/.env"));
    let second = report(&project, &["apps/api/.env.example", "--yes"], 0);
    assert_eq!(second["file"], json!("apps/api/.env"));
    assert_eq!(project.read("apps/api/.env"), "PORT=5555\n");
    assert!(project.read(".gitignore").contains("/apps/api/.env"));

    // What to run next is the same command again.
    project.write("web/.env.example", "A_TOKEN=\n");
    let args = ["-C", "web", "setup", "--yes", "--out", ".env.local"];
    let run = output(project.envsift().args(args), 1);
    assert!(
        describe(&run).contains("envsift -C web setup --out .env.local"),
        "{}",
        describe(&run)
    );

    let args = [".env.appStore.example", "--yes", "--out", ".env.example"];
    let refused = output(project.envsift().arg("setup").args(args), 2);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("people commit"));
}

/// A limit on the size of files makes a write stop in the middle, like a full disk does.
#[cfg(unix)]
#[test]
fn a_failed_write_leaves_the_old_file() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let project = Project::empty();
    let app = project.root.join("app");
    project.write(
        "app/.env.example",
        &format!("LONG={}\n", "word-".repeat(800)),
    );
    project.write("app/.gitignore", ".env\n");
    project.write("app/.env", "KEEP=1\n");
    // The second time nothing can be created next to the file, so it is written in place.
    for mode in [0o755, 0o555] {
        fs::set_permissions(&app, fs::Permissions::from_mode(mode)).unwrap();
        let envsift = project.envsift();
        let mut shell = std::process::Command::new("sh");
        shell
            .args(["-c", "trap '' XFSZ; ulimit -f 1; exec \"$0\" setup --yes"])
            .arg(envsift.get_program())
            .current_dir(&app);
        for (name, value) in envsift.get_envs() {
            match value {
                Some(value) => shell.env(name, value),
                None => shell.env_remove(name),
            };
        }
        let run = output(&mut shell, 3);
        fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(stderr.contains("could not write .env"), "{stderr}");
        assert_eq!(project.read("app/.env"), "KEEP=1\n");
        assert_eq!(fs::read_dir(&app).unwrap().count(), 3);
    }
}

/// A project with a `.env` in git, which has only one of the values.
fn with_env_in_git(package: &str) -> Project {
    let project = Project::empty();
    project.write("package.json", package);
    project.write(".env", "PORT=4000\n");
    project.write(".env.example", "PORT=3000\nREGION=eu\n");
    project.init_git();
    project
}

#[test]
fn a_private_file_gets_the_values_when_git_has_the_other_one() {
    let project = with_env_in_git(r#"{ "dependencies": { "next": "16" } }"#);
    let run = output(project.envsift().args(["setup", "--yes"]), 0);
    let stderr = String::from_utf8_lossy(&run.stderr);
    let why = "New values go to .env.local, because .env is in git.";
    assert!(stderr.contains(why), "{stderr}");
    assert_eq!(project.read(".env"), "PORT=4000\n");
    assert_eq!(project.read(".env.local"), "REGION=eu\n");
    assert!(project.read(".gitignore").contains("/.env.local\n"));

    let again = report(&project, &["--yes"], 0);
    assert_eq!(again["file"], json!(".env.local"));
    assert_eq!(again["kept"], json!(["PORT", "REGION"]));
    // Git still has a file that is only gone here.
    std::fs::remove_file(project.root.join(".env.local")).unwrap();
    std::fs::remove_file(project.root.join(".env")).unwrap();
    output(project.envsift().args(["setup", "--yes"]), 1);
    assert!(!project.root.join(".env").exists());
}

#[test]
fn a_file_in_git_gets_no_values() {
    let project = with_env_in_git("{}");
    let run = output(project.envsift().args(["setup", "--yes"]), 1);
    let printed = describe(&run);
    let what = ".env is in git, so nothing was written";
    assert!(printed.contains(what), "{printed}");
    assert!(printed.contains("`--out`"), "{printed}");
    assert!(!printed.contains("envsift setup"), "one step: {printed}");
    assert_eq!(project.read(".env"), "PORT=4000\n");
    assert!(!project.root.join(".gitignore").exists());

    let refused = report(&project, &["--yes"], 1);
    assert_eq!(refused["error"]["kind"], json!("in_git"));
    assert_eq!(refused["written"], json!(false));
    assert_eq!(names(&refused["missing"]), ["REGION"]);
    let dry = output(project.envsift().args(["setup", "--dry-run"]), 0);
    let printed = describe(&dry);
    assert!(printed.contains(".env is in git"), "{printed}");

    // Whoever names the file means it.
    let run = output(
        project.envsift().args(["setup", "--yes", "--out", ".env"]),
        0,
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains(".env is tracked by git"), "{stderr}");
    assert_eq!(project.read(".env"), "PORT=4000\nREGION=eu\n");
    assert!(!project.root.join(".gitignore").exists());
    // With nothing to write there is nothing to refuse.
    report(&project, &["--yes"], 0);
}

#[test]
fn asks_for_yes_without_a_terminal() {
    let project = Project::fixture("setup-stack");
    output(project.envsift().arg("setup"), 2);
    assert!(!project.root.join(".env").exists());
}

/// Two apps: only `web` has an example file.
fn with_an_example_for_web(code_of_api: &str) -> Project {
    let project = Project::empty();
    project.write("package.json", r#"{"workspaces":["apps/*"]}"#);
    project.write("apps/api/package.json", r#"{"name":"api"}"#);
    project.write("apps/api/server.js", code_of_api);
    project.write("apps/web/package.json", r#"{"name":"web"}"#);
    project.write("apps/web/.env.example", "PORT=3000\n");
    project
}

#[test]
fn in_the_folder_of_an_app_it_sets_up_that_app() {
    let code = "if (!process.env.DATABASE_URL) throw new Error('Set DATABASE_URL');\n";
    let project = with_an_example_for_web(code);
    project.write("apps/api/src/index.js", "require('../server');\n");
    for folder in ["apps/api", "apps/api/src"] {
        let mut command = project.envsift();
        command.current_dir(project.root.join(folder));
        let out = stdout(command.args(["setup", "--dry-run", "--json"]), 0);
        let report: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(names(&report["missing"]), ["DATABASE_URL"], "{folder}");
    }
}

#[test]
fn an_app_that_needs_nothing_gets_nothing() {
    let project = with_an_example_for_web("module.exports = {};\n");
    let mut command = project.envsift();
    command.current_dir(project.root.join("apps/api"));
    let out = output(command.args(["setup", "--yes"]), 2);
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("api has no example file"), "{text}");
    assert!(!project.root.join("apps/web/.env").exists());
}

#[test]
fn named_example_that_does_not_exist_exits_2() {
    let project = Project::empty();
    output(
        project
            .envsift()
            .args(["setup", ".env.missing.example", "--yes"]),
        2,
    );
}
