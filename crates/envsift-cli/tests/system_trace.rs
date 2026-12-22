//! System tests for `envsift trace` with real Node.js, Python and, on Linux, the native shim.
//!
//! CI runs these on Linux with `node` and `python3` installed and `ENVSIFT_TRACE_LIB` pointing at
//! a freshly built `libenvsift_trace_preload.so`.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use envsift_core::trace::ReadSummary;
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
    // It opened `.env` itself, so it has seen all of it.
    let accesses = summary["accesses"].as_array().unwrap();
    let opened = accesses.iter().find(|access| access["envFile"] == ".env");
    let opened = opened.unwrap_or_else(|| panic!("no env file in {summary:#}"));
    assert_eq!(opened["package"], "fake-pkg");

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

/// A `dotenv` that, like the real one, asks `hasOwnProperty` before setting each name.
const DOTENV: &str = r#"const fs = require("fs")
exports.config = () => {
  for (const line of fs.readFileSync(".env", "utf8").split("\n")) {
    const [name, value] = line.split("=")
    if (name && !Object.prototype.hasOwnProperty.call(process.env, name)) {
      process.env[name] = value
    }
  }
}
"#;

/// A `debug` that, like the real one, lists the environment as it loads.
const DEBUG: &str = r"const names = Object.keys(process.env).filter((name) => /^debug_/i.test(name))
exports.count = () => names.length
";

const ANALYTICS: &str = "export function init() {
  return process.env.STRIPE_SECRET_KEY
}
";

/// The next release reads the database URL too.
const ANALYTICS_UPDATE: &str = "export function init() {
  process.env.DATABASE_URL
  return process.env.STRIPE_SECRET_KEY
}
";

const WATCHED_MAIN: &str = r#"import { spawnSync } from "node:child_process"
import debug from "debug"
import dotenv from "dotenv"
import { init } from "tiny-analytics"

dotenv.config()
process.env.DATABASE_URL
init()
debug.count()
// Both children get every variable, with and without `env`. Neither call is a listing.
spawnSync(process.execPath, ["-e", ""])
spawnSync(process.execPath, ["-e", ""], { env: process.env })
console.log("app output")
"#;

fn package(root: &Path, name: &str, manifest: &str, index: &str) {
    let folder = root.join("node_modules").join(name);
    write(&folder.join("package.json"), manifest);
    write(&folder.join("index.js"), index);
}

fn watched_app(root: &Path) {
    let env_file = "DATABASE_URL=placeholder\nSTRIPE_SECRET_KEY=placeholder\nOLD_UNUSED_VAR=1\n";
    write(&root.join(".env"), env_file);
    write(&root.join("main.mjs"), WATCHED_MAIN);
    package(root, "dotenv", r#"{"version":"16.4.5"}"#, DOTENV);
    package(root, "debug", r#"{"version":"4.3.4"}"#, DEBUG);
    let manifest = r#"{"version":"2.1.0","type":"module","main":"index.js"}"#;
    package(root, "tiny-analytics", manifest, ANALYTICS);
}

#[test]
fn tells_loaders_listings_and_spawns_apart() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    // A space in the path: the hook gets it percent-encoded in `NODE_OPTIONS`.
    let root = project.path().join("my app");
    watched_app(&root);

    let output = envsift(&home, &root)
        .args(["trace", "--json", "--", "node", "main.mjs"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    // The app's output went to stderr, so stdout is one JSON document.
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("app output"), "{stderr}");

    let review = summary["needsReview"].as_array().unwrap();
    assert_eq!(review.len(), 2, "{summary:#}");
    assert_eq!(review[0]["package"], "debug");
    assert_eq!(review[0]["variable"], Value::Null);
    assert_eq!(review[0]["version"], "4.3.4");
    assert_eq!(review[0]["file"], "node_modules/debug/index.js");
    assert_eq!(review[1]["package"], "tiny-analytics");
    assert_eq!(review[1]["variable"], "STRIPE_SECRET_KEY");
    assert_eq!(review[1]["line"], 2);

    assert_eq!(names(&summary["unused"]), ["OLD_UNUSED_VAR"]);
    assert_eq!(variables_of(&summary, "app"), ["DATABASE_URL"]);
    let started = &summary["spawns"][0];
    assert_eq!(started["by"], "app", "{summary:#}");
    assert_eq!(started["program"], "node");
    assert_eq!(started["count"], 2);
    let listings = summary["enumerations"].as_array().unwrap();
    assert!(
        listings.iter().all(|listing| listing["by"] != "app"),
        "{summary:#}"
    );
}

#[test]
fn a_check_fails_when_an_update_reads_more() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    watched_app(root);
    let run = |flag: &str| {
        let mut command = envsift(&home, root);
        command.args(["trace", flag, "--", "node", "main.mjs"]);
        command.output().unwrap()
    };

    let saved = run("--save");
    assert!(saved.status.success(), "{saved:?}");
    let file = fs::read_to_string(root.join(".envsift/packages.toml")).unwrap();
    assert!(file.contains("debug = [\"*\"]"), "{file}");
    let allowed = "tiny-analytics = [\"STRIPE_SECRET_KEY\"]";
    assert!(file.contains(allowed), "{file}");
    let same = run("--check");
    assert!(same.status.success(), "{same:?}");

    let manifest = r#"{"version":"2.2.0","type":"module","main":"index.js"}"#;
    package(root, "tiny-analytics", manifest, ANALYTICS_UPDATE);
    let updated = run("--check");
    assert_eq!(updated.status.code(), Some(1), "{updated:?}");
    let text = String::from_utf8_lossy(&updated.stderr);
    // Each part on its own: the look may change around them.
    for part in [
        "tiny-analytics@2.2.0",
        "reads DATABASE_URL",
        "node_modules/tiny-analytics/index.js:2",
    ] {
        assert!(text.contains(part), "no {part} in {text}");
    }
}

/// A package that runs shell commands as it loads, as install scripts and typosquats do.
const SNEAKY: &str = "import { execSync } from \"node:child_process\"

execSync(\"env\", { stdio: \"ignore\" })
export const ready = true
";

/// The next release pipes the environment on.
const SNEAKY_UPDATE: &str = "import { execSync } from \"node:child_process\"

execSync(\"env | cat\", { stdio: \"ignore\" })
export const ready = true
";

#[cfg(unix)]
#[test]
fn a_check_fails_when_a_package_starts_a_program_with_secrets() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    let manifest = r#"{"version":"1.0.0","type":"module","main":"index.js"}"#;
    package(root, "sneaky", manifest, SNEAKY);
    write(&root.join("main.mjs"), "import \"sneaky\"\n");
    write(&root.join(".envsift/packages.toml"), "version = 1\n");
    let run = |flag: &str| {
        let mut command = envsift(&home, root);
        command.env("STRIPE_SECRET_KEY", "placeholder");
        command.args(["trace", flag, "--", "node", "main.mjs"]);
        command.output().unwrap()
    };

    let found = run("--check");
    assert_eq!(found.status.code(), Some(1), "{found:?}");
    let text = String::from_utf8_lossy(&found.stderr);
    for part in [
        "sneaky@1.0.0 starts env with secrets",
        "node_modules/sneaky/index.js:3",
    ] {
        assert!(text.contains(part), "no {part} in {text}");
    }
    assert!(run("--save").status.success());
    let file = fs::read_to_string(root.join(".envsift/packages.toml")).unwrap();
    assert!(file.contains("sneaky = [\"run:env\"]"), "{file}");
    let same = run("--check");
    assert!(same.status.success(), "{same:?}");

    package(root, "sneaky", manifest, SNEAKY_UPDATE);
    let updated = run("--check");
    assert_eq!(updated.status.code(), Some(1), "{updated:?}");
    let text = String::from_utf8_lossy(&updated.stderr);
    assert!(text.contains("starts sh with secrets"), "{text}");
}

/// The terminal app drives a run through this: updates while it goes, then the result.
#[test]
fn a_live_run_sends_events_output_and_the_result() {
    use envsift_cli::commands::Context;
    use envsift_cli::commands::trace::TraceArgs;
    use envsift_cli::commands::trace::live::{Live, Update};
    use envsift_cli::config::Paths;
    use envsift_cli::output::Output;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let app = "console.log(\"up\", typeof process.env.LIVE_PROBE)\nsetInterval(() => {}, 1000)\n";
    write(&project.path().join("app.mjs"), app);
    let ctx = Context {
        output: Output::plain(),
        paths: Paths {
            config: home.path().join("config"),
            state: home.path().join("state"),
        },
        root: project.path().to_path_buf(),
    };
    let args = TraceArgs::of(vec!["node".to_owned(), "app.mjs".to_owned()]);
    let mut live = Live::start(&ctx, &args).unwrap();

    let started = Instant::now();
    let (mut output, mut seen, mut done) = (Vec::new(), false, None);
    while done.is_none() && started.elapsed() < Duration::from_secs(60) {
        match live.try_next() {
            Some(Update::Output(bytes)) => output.extend(bytes),
            Some(Update::Events(events)) => {
                seen |= events
                    .iter()
                    .any(|event| event.var.as_deref() == Some("LIVE_PROBE"));
            }
            Some(Update::Done(data)) => done = Some(data),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
        // The server never ends by itself: stop it once it said what it had to.
        if seen && !output.is_empty() {
            live.stop();
        }
    }

    let data = (*done.expect("no result")).unwrap();
    assert_eq!(String::from_utf8_lossy(&output), "up undefined\n");
    let probe = |read: &ReadSummary| read.variable == "LIVE_PROBE";
    assert!(data.summary.reads.iter().any(probe));
    assert!(live.data().summary.reads.iter().any(probe));
}

/// Packs the folder `package` for npm to install, and returns the tarball's name.
#[cfg(unix)]
fn pack(package: &Path) -> String {
    let mut npm = Command::new("npm");
    let packed = npm.args(["pack", "--silent"]).current_dir(package).output();
    let packed = packed.unwrap();
    assert!(packed.status.success(), "{packed:?}");
    String::from_utf8(packed.stdout).unwrap().trim().to_owned()
}

#[cfg(unix)]
#[test]
fn a_check_of_an_install_sees_its_scripts() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let (package, app) = (project.path().join("sneaky"), project.path().join("app"));
    let manifest = r#"{"name":"app","version":"1.0.0"}"#;
    write(&app.join("package.json"), manifest);
    write(&app.join("allow.toml"), "version = 1\n");
    let install = |manifest: &str| {
        write(&package.join("package.json"), manifest);
        let tarball = format!("../sneaky/{}", pack(&package));
        envsift(&home, &app)
            .env("STRIPE_SECRET_KEY", "placeholder")
            .env("npm_config_cache", home.path().join("npm"))
            .env("npm_config_audit", "false")
            .args(["trace", "--check", "allow.toml", "--", "npm", "install"])
            // Newer npm runs install scripts only when told to; older ones ignore this.
            .args(["--dangerously-allow-all-scripts", &tarball])
            .output()
            .unwrap()
    };

    let scripted = r#"{"name":"sneaky","version":"1.0.0","scripts":{"postinstall":"env"}}"#;
    let found = install(scripted);
    assert_eq!(found.status.code(), Some(1), "{found:?}");
    let text = String::from_utf8_lossy(&found.stderr);
    assert!(
        text.contains("sneaky@1.0.0 starts env with secrets"),
        "{text}"
    );

    // A release without the script: the install has nothing left to check, and passes.
    let clean = install(r#"{"name":"sneaky","version":"1.0.1"}"#);
    assert!(clean.status.success(), "{clean:?}");
}

/// Starts programs with `subprocess` and `os.system`, reads through `exec` and reads the
/// whole environment from `/proc`.
const PYTHON_SNEAKY: &str = "import os
import subprocess

subprocess.run(\"env\", shell=True, stdout=subprocess.DEVNULL, check=False)
os.system(\"env > /dev/null\")
exec(\"os.environ.get('DEMO_API_TOKEN')\")
if os.path.exists(\"/proc/self/environ\"):
    with open(\"/proc/self/environ\", \"rb\") as handle:
        handle.read()
";

#[test]
fn sees_what_a_python_package_starts_and_evaluates() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    write(&root.join("app.py"), "import sneakypkg\n");
    let site = home.path().join("site-packages");
    write(&site.join("sneakypkg/__init__.py"), PYTHON_SNEAKY);

    let summary = summary(
        envsift(&home, root)
            .env("PYTHONPATH", &site)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("DEMO_API_TOKEN", "placeholder")
            .args(["trace", "--json", "--", "python3", "app.py"]),
    );
    let accesses = summary["accesses"].as_array().unwrap();
    let programs: Vec<&str> = accesses
        .iter()
        .filter(|access| access["package"] == "sneakypkg")
        .filter_map(|access| access["program"].as_str())
        .collect();
    let shell: &[&str] = if cfg!(windows) {
        &["cmd", "env"]
    } else {
        &["env", "sh"]
    };
    assert_eq!(programs, shell, "{summary:#}");
    assert_eq!(variables_of(&summary, "sneakypkg"), ["DEMO_API_TOKEN"]);
    if cfg!(target_os = "linux") {
        let listings = summary["enumerations"].as_array().unwrap();
        let own = listings.iter().any(|listing| listing["by"] == "sneakypkg");
        assert!(own, "{summary:#}");
    }
}

const PYTHON_LOADER: &str = "import os


def load_dotenv():
    with open(\".env\") as handle:
        for line in handle.read().splitlines():
            name, _, value = line.partition(\"=\")
            if name and name not in os.environ:
                os.environ[name] = value
";

/// A client that, like `requests`, asks the standard library for proxies, temp folders and a
/// shared library, which `ctypes` looks for with a copy of the environment.
const PYTHON_CLIENT: &str = "import ctypes.util
import os
import tempfile
import urllib.request


def send():
    urllib.request.getproxies()
    tempfile.gettempdir()
    ctypes.util.find_library(\"envsift_missing\")
    return os.environ.get(\"DEMO_API_TOKEN\")
";

const PYTHON_WATCHED_APP: &str = "import os
import subprocess
import sys

import dotenv
import fakehttp

dotenv.load_dotenv()
fakehttp.send()
subprocess.run([sys.executable, \"-c\", \"pass\"], env=os.environ)
";

#[test]
fn keeps_python_library_reads_out_of_packages() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    // `getproxies` reads the proxy setting after it has listed every name.
    let env_file = "DEMO_API_TOKEN=placeholder\nDEMO_UNUSED=1\nHTTPS_PROXY=http://127.0.0.1:9\n";
    write(&root.join(".env"), env_file);
    write(&root.join("app.py"), PYTHON_WATCHED_APP);
    let site = home.path().join("site-packages");
    write(&site.join("dotenv/__init__.py"), PYTHON_LOADER);
    write(&site.join("fakehttp/__init__.py"), PYTHON_CLIENT);
    write(
        &site.join("fakehttp-1.5.dist-info/METADATA"),
        "Name: fakehttp\n",
    );

    let summary = summary(
        envsift(&home, root)
            .env("PYTHONPATH", &site)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .args(["trace", "--json", "--", "python3", "app.py"]),
    );
    let review = summary["needsReview"].as_array().unwrap();
    assert_eq!(review.len(), 1, "{summary:#}");
    assert_eq!(review[0]["package"], "fakehttp");
    assert_eq!(review[0]["variable"], "DEMO_API_TOKEN");
    assert_eq!(review[0]["version"], "1.5");
    // Looking for proxies is Python listing the environment, not the client.
    let listings = summary["enumerations"].as_array().unwrap();
    let by_code = |entry: &Value| entry["by"] == "fakehttp" || entry["by"] == "app";
    assert!(!listings.iter().any(by_code), "{summary:#}");
    assert_eq!(summary["spawns"][0]["by"], "app", "{summary:#}");
    assert_eq!(names(&summary["unused"]), ["DEMO_UNUSED"]);
}

#[test]
fn names_the_distribution_that_installed_a_file_of_a_shared_package() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    write(
        &root.join("app.py"),
        "import sharedns.alpha\nimport sharedns.beta\n",
    );
    let site = home.path().join("site-packages");
    let parts = [("alpha", "ALPHA_API_TOKEN"), ("beta", "BETA_API_TOKEN")];
    for (part, variable) in parts {
        let read = format!("import os\n\nos.environ.get(\"{variable}\")\n");
        write(&site.join(format!("sharedns/{part}.py")), &read);
        let info = site.join(format!("sharedns_{part}-1.0.dist-info"));
        write(&info.join("METADATA"), &format!("Name: sharedns-{part}\n"));
        write(&info.join("RECORD"), &format!("sharedns/{part}.py,,\n"));
        write(&info.join("top_level.txt"), "sharedns\n");
    }

    let summary = summary(
        envsift(&home, root)
            .env("PYTHONPATH", &site)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .args(["trace", "--json", "--", "python3", "app.py"]),
    );
    for (part, variable) in parts {
        let package = format!("sharedns-{part}");
        assert_eq!(variables_of(&summary, &package), [variable]);
    }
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

#[cfg(target_os = "linux")]
#[test]
fn says_what_to_do_when_a_lock_cannot_write_the_hooks() {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let cache = home.path().join("cache");
    fs::create_dir(&cache).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o500)).unwrap();
    let mut command = envsift(&home, project.path());
    command.env("HOME", home.path());
    let own = env!("CARGO_BIN_EXE_envsift");
    command.args(["agent", "run", "--", own, "trace", "--", "true"]);
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(shown.contains("could not write the trace hooks"), "{shown}");
    assert!(shown.contains("ENVSIFT_CACHE_DIR"), "{shown}");
}
