//! System tests for `envsift trace` with real Node.js, Python and, on Linux, the native shim.
//!
//! CI runs these on Linux with `node` and `python3` installed and `ENVSIFT_TRACE_LIB` pointing at
//! a freshly built `libenvsift_trace_preload.so`.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

/// The binary with isolated dirs and telemetry off; native tracing off unless a test turns it on.
fn envsift(home: &TempDir, project: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_envsift"));
    command
        .current_dir(project)
        .env("ENVSIFT_CONFIG_DIR", home.path().join("config"))
        .env("ENVSIFT_STATE_DIR", home.path().join("state"))
        .env("ENVSIFT_CACHE_DIR", home.path().join("cache"))
        .env("ENVSIFT_TELEMETRY", "0")
        .env("ENVSIFT_TRACE_LIB", "")
        .env("NO_COLOR", "1")
        .env_remove("NODE_OPTIONS")
        .env_remove("PYTHONPATH")
        .env_remove("LD_PRELOAD");
    command
}

fn summary(command: &mut Command) -> Value {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The `callers` entry for `by`.
fn caller<'a>(summary: &'a Value, by: &str) -> &'a Value {
    let callers = summary["callers"].as_array().unwrap();
    let found = callers.iter().find(|caller| caller["by"] == by);
    found.unwrap_or_else(|| panic!("no caller {by} in {summary:#}"))
}

/// Variables `by` read, as listed in `callers`.
fn variables_of(summary: &Value, by: &str) -> Vec<String> {
    let list = caller(summary, by)["variables"].as_array().unwrap();
    list.iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect()
}

/// Reads of `variable` by `by`, from `reads`.
fn read_count(summary: &Value, variable: &str, by: &str) -> u64 {
    let reads = summary["reads"].as_array().unwrap();
    let found = reads
        .iter()
        .find(|read| read["variable"] == variable && read["by"] == by);
    let read = found.unwrap_or_else(|| panic!("no read of {variable} by {by} in {summary:#}"));
    read["count"].as_u64().unwrap()
}

fn names(value: &Value) -> Vec<String> {
    let list = value.as_array().unwrap();
    list.iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect()
}

const NODE_PACKAGE_JSON: &str = r#"{ "name": "fake-pkg", "type": "module", "main": "index.js" }
"#;

const NODE_PACKAGE: &str = r#"import fs from "node:fs"

export function boot() {
  fs.readFileSync(".env", "utf8")
  return process.env.STRIPE_SECRET_KEY
}
"#;

const NODE_MAIN: &str = r#"import { boot } from "fake-pkg"

boot()
const first = process.env.APP_VAR
const second = process.env.APP_VAR
if (first !== second) {
  process.exitCode = 1
}
"#;

#[test]
fn traces_node() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let env_file = "STRIPE_SECRET_KEY=placeholder\nAPP_VAR=1\nNEVER_READ_VAR=1\n";
    write(&root.join(".env"), env_file);
    write(&root.join("main.mjs"), NODE_MAIN);
    let package = root.join("node_modules/fake-pkg");
    write(&package.join("package.json"), NODE_PACKAGE_JSON);
    write(&package.join("index.js"), NODE_PACKAGE);

    let summary = summary(
        envsift(&home, root)
            .env("APP_VAR", "1")
            .args(["trace", "--json", "--", "node", "main.mjs"]),
    );
    assert_eq!(summary["exitCode"], 0, "{summary:#}");
    assert!(names(&summary["runtimes"]).contains(&"node".to_owned()));

    assert_eq!(variables_of(&summary, "app"), ["APP_VAR"]);
    assert_eq!(read_count(&summary, "APP_VAR", "app"), 2);
    let package_reads = variables_of(&summary, "fake-pkg");
    assert!(package_reads.iter().any(|name| name == "STRIPE_SECRET_KEY"));
    assert_eq!(caller(&summary, "fake-pkg")["caller"], "package");

    let unexpected = &summary["unexpectedReads"][0];
    assert_eq!(unexpected["variable"], "STRIPE_SECRET_KEY", "{summary:#}");
    assert_eq!(unexpected["by"], "fake-pkg");

    let load = &summary["loads"][0];
    assert_eq!(load["file"], ".env", "{summary:#}");
    assert_eq!(load["loader"], "fake-pkg");
    assert_eq!(load["variables"], 3);
    assert_eq!(names(&summary["unused"]), ["NEVER_READ_VAR"]);

    let trace = fs::read_to_string(root.join("envsift-trace.jsonl")).unwrap();
    assert!(!trace.contains("placeholder"), "values leaked");
}

const PYTHON_PACKAGE: &str = "import os


def boot():
    return os.environ.get(\"DEMO_API_TOKEN\")
";

const PYTHON_APP: &str = "import os

import fakepkg

os.environ.get(\"DEMO_PORT\")
os.getenv(\"DEMO_DEBUG\")
\"DEMO_FLAG\" in os.environ
with open(\".env\") as handle:
    handle.read()
fakepkg.boot()
";

#[test]
fn traces_python() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let env_file = "DEMO_PORT=1\nDEMO_API_TOKEN=placeholder\nDEMO_UNUSED=1\n";
    write(&root.join(".env"), env_file);
    write(&root.join("app.py"), PYTHON_APP);
    let site = home.path().join("site-packages");
    write(&site.join("fakepkg/__init__.py"), PYTHON_PACKAGE);

    // A sitecustomize the user already had must still run.
    let extra = home.path().join("extra");
    let marker = home.path().join("chained.txt");
    let marker_text = marker.to_str().unwrap();
    let chained = format!("with open({marker_text:?}, \"w\") as out:\n    out.write(\"ran\")\n");
    write(&extra.join("sitecustomize.py"), &chained);
    let python_path = std::env::join_paths([&site, &extra]).unwrap();

    let summary = summary(
        envsift(&home, root)
            .env("PYTHONPATH", python_path)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .args(["trace", "--json", "--", "python3", "app.py"]),
    );
    assert_eq!(summary["exitCode"], 0, "{summary:#}");
    assert!(names(&summary["runtimes"]).contains(&"python".to_owned()));
    assert_eq!(fs::read_to_string(&marker).unwrap(), "ran");

    let app = variables_of(&summary, "app");
    assert_eq!(app, ["DEMO_DEBUG", "DEMO_FLAG", "DEMO_PORT"]);
    assert_eq!(caller(&summary, "fakepkg")["caller"], "package");
    assert_eq!(variables_of(&summary, "fakepkg"), ["DEMO_API_TOKEN"]);

    let unexpected = &summary["unexpectedReads"][0];
    assert_eq!(unexpected["variable"], "DEMO_API_TOKEN", "{summary:#}");
    assert_eq!(unexpected["by"], "fakepkg");

    let load = &summary["loads"][0];
    assert_eq!(load["file"], ".env", "{summary:#}");
    assert_eq!(load["loader"], "app");
    assert_eq!(load["variables"], 3);
    assert_eq!(names(&summary["unused"]), ["DEMO_UNUSED"]);
}

#[cfg(target_os = "linux")]
fn is_native_probe(read: &Value) -> bool {
    read["variable"] == "NATIVE_PROBE_VAR" && read["runtime"] == "native"
}

#[cfg(target_os = "linux")]
#[test]
fn traces_native_getenv() {
    let Some(library) = std::env::var_os("ENVSIFT_TRACE_LIB") else {
        eprintln!("ENVSIFT_TRACE_LIB is not set; skipping the native shim test");
        return;
    };
    assert!(Path::new(&library).is_file(), "missing {library:?}");
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let probe = "import ctypes; ctypes.CDLL(None).getenv(b'NATIVE_PROBE_VAR')";

    let summary = summary(
        envsift(&home, project.path())
            .env("ENVSIFT_TRACE_LIB", &library)
            .env("NATIVE_PROBE_VAR", "1")
            .args(["trace", "--json", "--", "python3", "-c", probe]),
    );
    assert!(names(&summary["runtimes"]).contains(&"native".to_owned()));
    let reads = summary["reads"].as_array().unwrap();
    let native = reads.iter().find(|read| is_native_probe(read));
    let native = native.unwrap_or_else(|| panic!("no native read in {summary:#}"));
    assert_eq!(native["caller"], "program");
    let by = native["by"].as_str().unwrap();
    assert!(by.starts_with("python"), "{by}");
}
