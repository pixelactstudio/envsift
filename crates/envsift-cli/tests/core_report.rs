//! `envsift report` exports against the fixture projects. Serving is covered by
//! `system_report.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use std::fmt::Write as _;
use std::fs;

use core_common::{assert_no_values, describe, envsift, fixture, stdout};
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
    assert_eq!(report["schemaVersion"], 1);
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
    assert_eq!(report["score"]["grade"], "F");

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
    let test = &stripe["perFile"][".env.local"]["fingerprint"];
    assert_ne!(test, &stripe["perFile"][".env.production"]["fingerprint"]);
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

#[test]
fn adds_the_machine_section_and_notes_the_missing_trace() {
    let project = fixture("node-express");
    let path = project.outside("report.json");
    let home = project.outside("home");
    fs::create_dir_all(&home).unwrap();
    let output = envsift(&project)
        .env("ENVSIFT_HOME", &home)
        .args(["report", "--machine", "--trace", "trace.jsonl"])
        .arg("--json-file")
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", describe(&output));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--trace is not available yet"), "{stderr}");
    assert!(!stderr.contains("--machine is not available yet"), "{stderr}");
    let text = fs::read_to_string(&path).unwrap();
    assert_no_values(&text);
    let report: Value = serde_json::from_str(&text).unwrap();
    assert!(report["machine"]["findings"].is_array(), "{text}");
    assert_eq!(report.get("trace"), None);
}
