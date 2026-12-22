//! `envsift report` exports against the fixture projects. Serving is covered by
//! `system_report.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use std::fmt::Write as _;
use std::fs;
use std::process::Command;

use core_common::{Project, assert_no_values, describe, envsift, fixture, project, stdout};
use envsift_core::report::REPORT_SCHEMA_JSON;
use serde_json::Value;

const REPORT_ELEMENT: &str = r#"<script type="application/json" id="envsift-report">"#;

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

/// A stable text view of the parts of a report that do not depend on time or salt.
fn projection(report: &Value) -> String {
    let mut text = String::new();
    let project = &report["project"];
    let name = project["name"].as_str().unwrap();
    let _ = writeln!(text, "project: {name}");
    let frameworks = strings(&project["frameworks"]).join(", ");
    let _ = writeln!(text, "frameworks: {frameworks}");
    let managers = strings(&project["packageManagers"]).join(", ");
    let _ = writeln!(text, "packageManagers: {managers}");
    let _ = writeln!(text, "envFiles:");
    for file in report["envFiles"].as_array().unwrap() {
        let path = file["path"].as_str().unwrap();
        let environment = file["environment"].as_str().unwrap();
        let _ = writeln!(text, "  {path} {environment} {}", file["variables"]);
    }
    let _ = writeln!(text, "variables:");
    for variable in report["variables"].as_array().unwrap() {
        let name = variable["name"].as_str().unwrap();
        let uses = variable["usages"].as_array().unwrap().len();
        let present: Vec<&str> = variable["perFile"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, file)| file["present"] == true)
            .map(|(path, _)| path.as_str())
            .collect();
        let files = if present.is_empty() {
            "-".to_owned()
        } else {
            present.join(",")
        };
        let public = if variable["public"] == true {
            " public"
        } else {
            ""
        };
        let _ = writeln!(text, "  {name} uses={uses} files={files}{public}");
    }
    text
}

/// `kind variable` for every finding.
fn findings(report: &Value) -> Vec<String> {
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            let kind = finding["kind"].as_str().unwrap();
            let variable = finding["variable"].as_str().unwrap_or("-");
            format!("{kind} {variable}")
        })
        .collect()
}

#[test]
fn prints_the_report_as_json() {
    let project = fixture("next-app");
    let text = stdout(envsift(&project).args(["report", "--json"]), 0);
    assert_no_values(&text);
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["schemaVersion"], 2);
    assert_eq!(report["tool"]["name"], "envsift");
    assert_eq!(report["project"]["root"], ".");
    insta::assert_snapshot!("next_app_projection", projection(&report).trim_end());

    let found = findings(&report);
    for expected in [
        "public-secret NEXT_PUBLIC_ADMIN_SECRET",
        "same-secret-across-envs JWT_SIGNING_KEY",
        "weak-value SESSION_SECRET",
        "missing-in-example JWT_SIGNING_KEY",
        "unused NEXT_PUBLIC_ADMIN_SECRET",
    ] {
        assert!(found.iter().any(|finding| finding == expected), "{found:?}");
    }
    let live = found
        .iter()
        .any(|finding| finding.starts_with("live-key-in-dev"));
    assert!(!live, "{found:?}");
    assert_eq!(found[0], "public-secret NEXT_PUBLIC_ADMIN_SECRET");
    // Two secrets that somebody has to replace, and small things.
    assert_eq!(report["score"]["grade"], "D");
    let losses = report["score"]["losses"].as_array().unwrap();
    let points = losses.iter().map(|loss| loss["points"].as_u64().unwrap());
    let value = report["score"]["value"].as_u64().unwrap();
    assert_eq!(value + points.sum::<u64>(), 100);
    let ids = losses.iter().flat_map(|loss| strings(&loss["findings"]));
    let ids: Vec<&str> = ids.collect();
    let public = "public-secret:.env.production:NEXT_PUBLIC_ADMIN_SECRET:2";
    assert!(ids.contains(&public), "{ids:?}");

    let stripe = report["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variable| variable["name"] == "STRIPE_SECRET_KEY")
        .unwrap();
    assert_eq!(stripe["secretLike"], true);
    let local = &stripe["perFile"][".env.local"];
    assert_eq!(local["shape"]["kind"], "secret");
    assert_eq!(local["shape"]["provider"], "Stripe");
    assert_eq!(local["shape"]["mode"], "test");
    let fingerprint = local["fingerprint"].as_str().unwrap();
    assert!(fingerprint.len() >= 8, "{fingerprint}");
}

#[test]
fn equal_values_share_a_fingerprint() {
    let project = fixture("next-app");
    let text = stdout(envsift(&project).args(["report", "--json"]), 0);
    let report: Value = serde_json::from_str(&text).unwrap();
    let variable = |name: &str| {
        report["variables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|variable| variable["name"] == name)
            .unwrap()
            .clone()
    };
    let jwt = variable("JWT_SIGNING_KEY");
    let local = &jwt["perFile"][".env.local"]["fingerprint"];
    assert!(local.is_string());
    assert_eq!(local, &jwt["perFile"][".env.production"]["fingerprint"]);
    let stripe = variable("STRIPE_SECRET_KEY");
    let local_key = &stripe["perFile"][".env.local"]["fingerprint"];
    assert_ne!(
        local_key,
        &stripe["perFile"][".env.production"]["fingerprint"]
    );
    assert_eq!(stripe["perFile"][".env"]["fingerprint"], Value::Null);
}

#[test]
fn writes_a_json_file() {
    let project = fixture("next-app");
    let path = project.outside("report.json");
    let output = envsift(&project)
        .arg("report")
        .arg("--json-file")
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Wrote the report JSON to"), "{stdout}");
    assert!(stdout.contains("Score "), "{stdout}");
    assert!(stdout.contains("Lost points"), "{stdout}");
    assert!(stdout.contains("envsift fix --only example"), "{stdout}");
    assert_no_values(&stdout);
    let text = fs::read_to_string(&path).unwrap();
    assert_no_values(&text);
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["project"]["name"], "next-app");
}

#[test]
fn writes_a_self_contained_html_file() {
    let project = fixture("next-app");
    let path = project.outside("report.html");
    let output = envsift(&project)
        .arg("report")
        .arg("--html")
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    let page = fs::read_to_string(&path).unwrap();
    let start = page.rfind(REPORT_ELEMENT).unwrap() + REPORT_ELEMENT.len();
    let end = start + page[start..].find("</script>").unwrap();
    let data = &page[start..end];
    assert_no_values(data);
    let report: Value = serde_json::from_str(data).unwrap();
    assert_eq!(report["project"]["name"], "next-app");
    assert!(page[end..].starts_with("</script>\n</body>"));
}

/// Trace lines as `envsift trace` records them.
const TRACE_EVENTS: &str = r#"{"t":"read","var":"PORT","by":"app","runtime":"node","pid":1,"ts":1,"n":2}
{"t":"read","var":"PORT","by":"app","runtime":"python","pid":2,"ts":2}
{"t":"load","by":"dotenv","file":".env","keys":["PORT"],"runtime":"node","pid":1,"ts":3}
not a trace line
"#;

#[test]
fn adds_the_machine_and_trace_sections() {
    let project = fixture("node-express");
    let path = project.outside("report.json");
    let home = project.outside("home");
    let trace = project.outside("trace.jsonl");
    fs::create_dir_all(&home).unwrap();
    fs::write(&trace, TRACE_EVENTS).unwrap();
    fs::write(home.join(".npmrc"), "#".repeat(3 * 1024 * 1024)).unwrap();
    let output = envsift(&project)
        .env("ENVSIFT_HOME", &home)
        .args(["report", "--machine", "--trace"])
        .arg(&trace)
        .arg("--json-file")
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("not available yet"), "{stderr}");
    let text = fs::read_to_string(&path).unwrap();
    assert_no_values(&text);
    let report: Value = serde_json::from_str(&text).unwrap();
    assert!(report["machine"]["findings"].is_array(), "{text}");
    assert_eq!(report["machine"]["skipped"]["tooLarge"], 1, "{text}");
    assert!(!text.contains(".npmrc"), "{text}");
    assert_eq!(errors_in(&report), [""; 0]);
    let reads = report["trace"]["reads"].as_array().unwrap();
    assert_eq!(reads.len(), 1, "{text}");
    assert_eq!(reads[0]["variable"], "PORT");
    assert_eq!(reads[0]["by"], "app");
    assert_eq!(reads[0]["count"], 3);
    let loads = report["trace"]["loads"].as_array().unwrap();
    assert_eq!(loads.len(), 1, "{text}");
    assert_eq!(loads[0]["file"], ".env");
    assert_eq!(loads[0]["loader"], "dotenv");
}

#[test]
fn fails_on_a_missing_trace_file() {
    let project = fixture("node-express");
    let path = project.outside("report.json");
    let missing = project.outside("missing.jsonl");
    let output = envsift(&project)
        .args(["report", "--trace"])
        .arg(&missing)
        .arg("--json-file")
        .arg(&path)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{}", describe(&output));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("could not read the trace file"), "{stderr}");
    assert!(!path.exists());
}

/// What a value that does not fit the schema looks like. Knows the parts of JSON Schema that
/// `report.schema.json` uses, and also complains about fields that the schema does not have.
fn schema_errors(root: &Value, schema: &Value, value: &Value, path: &str) -> Vec<String> {
    if let Some(name) = schema["$ref"].as_str() {
        let name = name.strip_prefix("#/$defs/").unwrap();
        return schema_errors(root, &root["$defs"][name], value, path);
    }
    let mut errors = Vec::new();
    let mut check = |is_fine: bool, what: String| {
        if !is_fine {
            errors.push(format!("{path}: {what}, not {value}"));
        }
    };
    let is_a = |kind: &Value| match kind.as_str().unwrap() {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_u64(),
        "number" => value.is_number(),
        "null" => value.is_null(),
        other => panic!("{path}: {other}"),
    };
    match &schema["type"] {
        Value::Null => {}
        Value::Array(kinds) => check(kinds.iter().any(is_a), schema["type"].to_string()),
        kind => check(is_a(kind), kind.to_string()),
    }
    if let Some(choices) = schema["enum"].as_array() {
        check(choices.contains(value), schema["enum"].to_string());
    }
    if let Some(only) = schema.get("const") {
        check(only == value, only.to_string());
    }
    if let Some(least) = schema["minimum"].as_f64() {
        let is_fine = value.as_f64().is_none_or(|value| value >= least);
        check(is_fine, format!("at least {least}"));
    }
    if schema["pattern"] == "^[0-9a-f]{16}$" {
        let is_fine = envsift_core::fingerprint::is_fingerprint(value.as_str().unwrap());
        check(is_fine, "a fingerprint".to_owned());
    }
    for (index, item) in value.as_array().into_iter().flatten().enumerate() {
        let path = format!("{path}[{index}]");
        errors.extend(schema_errors(root, &schema["items"], item, &path));
    }
    let Some(fields) = value.as_object() else {
        return errors;
    };
    for name in schema["required"].as_array().into_iter().flatten() {
        if !fields.contains_key(name.as_str().unwrap()) {
            errors.push(format!("{path}: no {name}"));
        }
    }
    for (name, field) in fields {
        let known = schema["properties"].get(name);
        let path = format!("{path}.{name}");
        match known.or_else(|| schema.get("additionalProperties")) {
            Some(schema) => errors.extend(schema_errors(root, schema, field, &path)),
            None => errors.push(format!("{path}: not in the schema")),
        }
    }
    errors
}

fn errors_in(report: &Value) -> Vec<String> {
    let schema: Value = serde_json::from_str(REPORT_SCHEMA_JSON).unwrap();
    schema_errors(&schema, &schema, report, "report")
}

/// The samples that the website is tested with are reports, the old one too.
#[test]
fn the_samples_fit_the_schema() {
    for sample in [
        include_str!("../../../fixtures/reports/sample.json"),
        include_str!("../../../fixtures/reports/sample-v2.json"),
    ] {
        let mut report: Value = serde_json::from_str(sample).unwrap();
        assert_eq!(errors_in(&report), [""; 0]);
        // The check itself works.
        report["envFiles"][0]["tracked"] = Value::Null;
        report["score"]["points"] = Value::from(1);
        let errors = errors_in(&report);
        assert_eq!(errors.len(), 2, "{errors:?}");
    }
}

/// Two apps and a package they share. The API has no env file yet, and one name has a typo.
fn monorepo() -> Project {
    project(&[
        (
            "package.json",
            r#"{ "name": "acme", "private": true, "workspaces": ["apps/*", "packages/*"] }"#,
        ),
        ("turbo.json", r#"{ "globalEnv": ["DATABASE_URL"] }"#),
        (
            "apps/web/package.json",
            r#"{ "name": "@acme/web", "scripts": { "start": "next start" },
                "dependencies": { "next": "15", "@acme/db": "*" } }"#,
        ),
        (
            "apps/web/.env",
            "DATABASE_URL=postgres://app:app@localhost:5432/app\nWEB_ORGIN=changeme\n",
        ),
        ("apps/web/.env.example", "DATABASE_URL=\nOLD_KEY=\n"),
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
            "import \"dotenv/config\";\nconst port = process.env.API_PORT;\n",
        ),
        ("packages/db/package.json", r#"{ "name": "@acme/db" }"#),
        (
            "packages/db/index.ts",
            "export const url = process.env.DATABASE_URL;\n",
        ),
    ])
}

/// `envsift report` with these arguments and without the variables of the test project.
fn report_of(project: &Project, args: &[&str]) -> Command {
    let mut command = envsift(project);
    for name in ["DATABASE_URL", "WEB_ORIGIN", "API_PORT"] {
        command.env_remove(name);
    }
    command.arg("report").args(args);
    command
}

#[test]
fn a_report_of_a_monorepo_fits_the_schema() {
    let project = monorepo();
    let text = stdout(&mut report_of(&project, &["--json"]), 0);
    assert_no_values(&text);
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(errors_in(&report), [""; 0]);

    let apps = report["apps"].as_array().unwrap();
    let setup = |app: &Value| format!("{} {}", app["app"], app["setup"]);
    let apps: Vec<String> = apps.iter().map(setup).collect();
    let expected = [r#""apps/api" "not-set-up""#, r#""apps/web" "ready""#];
    assert_eq!(apps, expected);
    assert_eq!(report["setup"], "ready");
    let found = report["findings"].as_array().unwrap();
    let misspelled = found.iter().find(|it| it["kind"] == "misspelled").unwrap();
    let names = strings(&misspelled["variables"]);
    assert_eq!(names, ["WEB_ORGIN", "WEB_ORIGIN"]);
    assert_eq!(strings(&misspelled["apps"]), ["apps/web"]);
}

#[test]
fn the_page_says_what_to_do_for_each_app() {
    let project = monorepo();
    let path = project.outside("report.json");
    let args = ["--json-file", path.to_str().unwrap()];
    let mut command = report_of(&project, &args);
    let text = stdout(command.env("COLUMNS", "80"), 0);
    assert_no_values(&text);
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "{line}");
    }
    for expected in [
        "1 name with a probable typo",
        "envsift fix --only rename",
        "apps/web",
        "no env file yet",
    ] {
        assert!(text.contains(expected), "{expected} is not in {text}");
    }

    let args = ["--app", "web", "--json-file", path.to_str().unwrap()];
    let text = stdout(&mut report_of(&project, &args), 0);
    assert!(!text.contains("apps/api"), "{text}");
    let report: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(report["project"]["name"], "@acme/web");
}

#[test]
fn a_fresh_clone_is_not_a_list_of_problems() {
    let project = project(&[
        (".env.example", "API_KEY=\n"),
        ("src/app.js", "const key = process.env.API_KEY;\n"),
    ]);
    let path = project.outside("report.json");
    let args = ["--json-file", path.to_str().unwrap()];
    let mut command = report_of(&project, &args);
    let text = stdout(command.env_remove("API_KEY"), 0);
    assert!(text.contains("Not set up yet"), "{text}");
    assert!(text.contains("envsift setup"), "{text}");
    assert!(text.contains("100/100"), "{text}");
}
