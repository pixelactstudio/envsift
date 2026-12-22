//! Runs the real env file loaders on the cases in `fixtures/loaders`, and compares what they read
//! with what the cases say and with what `envsift exec` gives to a command.
//!
//! `fixtures/loaders/install.sh` puts them into the folder in `ENVSIFT_TEST_LOADERS`.

#![allow(clippy::unwrap_used)]

mod broker_common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use broker_common::{Project, run_expecting};
use serde::Deserialize;

type Variables = BTreeMap<String, String>;
/// By loader: the variables after each case, or nothing when it refused the files.
type Readings = BTreeMap<String, Vec<Option<Variables>>>;

#[derive(Debug, Deserialize)]
struct Case {
    files: Variables,
    /// By variable and value: the loaders that read it.
    values: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/loaders")
}

fn loaders() -> PathBuf {
    std::env::var_os("ENVSIFT_TEST_LOADERS").unwrap().into()
}

/// Asks the loaders behind one of the scripts.
fn read(command: &mut Command) -> Readings {
    let output = command.arg(fixtures().join("cases.json")).output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn script(program: impl AsRef<std::ffi::OsStr>, name: &str) -> Command {
    let mut command = Command::new(program);
    command.arg(fixtures().join(name));
    command
}

/// The cases say what the loaders in `readings` read, no more and no less.
fn check(readings: &Readings) {
    let text = fs::read_to_string(fixtures().join("cases.json")).unwrap();
    let cases: Vec<Case> = serde_json::from_str(&text).unwrap();
    let mut wrong = Vec::new();
    for (loader, results) in readings {
        assert_eq!(results.len(), cases.len(), "{loader}");
        for (case, result) in cases.iter().zip(results) {
            // Nuxt reads only `.env`.
            if loader == "nuxt" && case.files.len() > 1 {
                continue;
            }
            for (name, values) in &case.values {
                let mut known = values.iter();
                let expected = known.find(|(_, loaders)| loaders.contains(loader));
                let expected = expected.map(|(value, _)| value);
                let found = result.as_ref().and_then(|variables| variables.get(name));
                if found != expected {
                    let files = &case.files;
                    wrong.push(format!(
                        "{loader} reads {name}={found:?}, not {expected:?}: {files:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn javascript_loaders_read_what_the_cases_say() {
    let found = read(script("node", "read.mjs").env("LOADERS", loaders().join("js")));
    assert_eq!(found.len(), 7);
    check(&found);
}

#[test]
fn python_and_compose_read_what_the_cases_say() {
    let python = loaders().join("py/bin/python");
    let found = read(&mut script(python, "read.py"));
    assert_eq!(found.len(), 2);
    check(&found);
}

#[test]
fn ruby_reads_what_the_cases_say() {
    let found = read(script("ruby", "read.rb").env("GEM_HOME", loaders().join("gems")));
    check(&found);
}

#[test]
fn php_loaders_read_what_the_cases_say() {
    let found = read(script("php", "read.php").env("LOADERS", loaders().join("php")));
    assert_eq!(found.len(), 2);
    check(&found);
}

#[test]
fn go_reads_what_the_cases_say() {
    let found = read(&mut Command::new(loaders().join("go/read")));
    check(&found);
}

const ENV: &str = "DB_HOST=db\nDB_PASS=abc#def\nDB_URL=pg://u:${DB_PASS}@${DB_HOST}/x\n\
    BARE=$DB_HOST/y\nLITERAL='$DB_HOST'\nQUOTED=\"a\\\"b\"\nLATER=${LAST:-none}\nLAST=1\n";

const NAMES: [&str; 7] = [
    "DB_PASS", "DB_URL", "BARE", "LITERAL", "QUOTED", "LATER", "LAST",
];

/// A project with this manifest and the env file.
fn project(manifest: &str, text: &str, env_file: &str) -> Project {
    let project = Project::empty();
    project.write(manifest, text);
    project.write(env_file, ENV);
    project
}

/// Node itself, because what is called `node` can be a script that looks into the home folder.
fn node() -> String {
    let (path, _) = run_expecting(Command::new("node").args(["-p", "process.execPath"]), 0);
    path.trim().to_owned()
}

/// What a command started by `envsift exec` in the project gets.
fn exec_gives(project: &Project) -> Variables {
    let script = "require('fs').writeFileSync('out.json', JSON.stringify(process.env))";
    let node = node();
    let exec = ["exec", "--", &node, "-e", script];
    run_expecting(project.envsift().args(exec), 0);
    own(serde_json::from_str(&project.read("out.json")).unwrap())
}

fn printed(command: &mut Command) -> Variables {
    let (output, _) = run_expecting(command, 0);
    own(serde_json::from_str(&output).unwrap())
}

/// Only the variables of the env file.
fn own(mut variables: Variables) -> Variables {
    variables.retain(|name, _| NAMES.contains(&name.as_str()));
    assert_eq!(variables.len(), NAMES.len());
    variables
}

#[test]
fn exec_gives_what_next_loads() {
    let package = r#"{ "dependencies": { "next": "16.0.0" } }"#;
    let project = project("package.json", package, ".env");
    let load = "const log = { info() {}, error: console.error }; \
        require('@next/env').loadEnvConfig(process.argv[1], true, log); \
        console.log(JSON.stringify(process.env))";
    let mut node = project.command(&node());
    node.args(["-e", load]).arg(&project.root);
    let loaded = printed(node.current_dir(loaders().join("js")));
    assert_eq!(exec_gives(&project), loaded);
}

#[test]
fn exec_gives_what_python_dotenv_loads() {
    let project = project("requirements.txt", "python-dotenv==1.2.4\n", ".env");
    let load = "import dotenv, json; print(json.dumps(dotenv.dotenv_values('.env')))";
    let python = loaders().join("py/bin/python");
    let mut python = project.command(python.to_str().unwrap());
    let loaded = printed(python.args(["-c", load]));
    assert_eq!(exec_gives(&project), loaded);
}

#[test]
fn exec_gives_what_compose_loads() {
    let compose = "services:\n  web:\n    image: x\n    env_file: app.env\n";
    let project = project("compose.yaml", compose, "app.env");
    let mut docker = project.command("docker");
    let (config, _) = run_expecting(docker.args(["compose", "config", "--format", "json"]), 0);
    let config: serde_json::Value = serde_json::from_str(&config).unwrap();
    let loaded = config["services"]["web"]["environment"].clone();
    let loaded: Variables = serde_json::from_value(loaded).unwrap();
    let plain = loaded.into_iter();
    let plain = plain.map(|(name, value)| (name, value.replace("$$", "$")));
    assert_eq!(exec_gives(&project), own(plain.collect()));
}
