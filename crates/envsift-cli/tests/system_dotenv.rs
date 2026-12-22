//! Compares the env parser with the `util.parseEnv` of the installed Node.js, on the shared
//! parser cases and on whole env files.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use envsift_core::parser::parse;
use serde_json::Value;

type Variables = BTreeMap<String, String>;

/// Reads a JSON list of env texts on stdin and prints a list of parsed objects.
const PARSE_ALL: &str = r"
const { parseEnv } = require('node:util')
const texts = JSON.parse(require('node:fs').readFileSync(0, 'utf8'))
process.stdout.write(JSON.stringify(texts.map((text) => parseEnv(text))))
";

fn node_reads(texts: &[&str]) -> Vec<Variables> {
    let mut child = Command::new("node")
        .args(["-e", PARSE_ALL])
        .env("NODE_NO_WARNINGS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::to_vec(texts).unwrap();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn we_read(text: &str) -> Variables {
    parse(text)
        .into_pairs()
        .into_iter()
        .map(|(name, value)| (name, value.as_str().to_owned()))
        .collect()
}

fn files(folder: &str, extension: &str) -> Vec<(PathBuf, String)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(folder);
    let mut files: Vec<(PathBuf, String)> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|found| found == extension))
        .map(|path| (path.clone(), fs::read_to_string(path).unwrap()))
        .collect();
    files.sort();
    files
}

#[test]
fn whole_files_read_like_node() {
    let files = files("env-corpus", "env");
    assert!(files.len() >= 2);
    let texts: Vec<&str> = files.iter().map(|(_, text)| text.as_str()).collect();
    for ((path, text), node) in files.iter().zip(node_reads(&texts)) {
        assert_eq!(we_read(text), node, "{}", path.display());
    }
}

#[test]
fn cases_differ_from_node_only_where_they_say_so() {
    let cases: Vec<(PathBuf, Value)> = files("env", "json")
        .into_iter()
        .map(|(path, text)| (path, serde_json::from_str(&text).unwrap()))
        .collect();
    let texts: Vec<&str> = cases
        .iter()
        .map(|(_, case)| case["input"].as_str().unwrap())
        .collect();
    for (((path, case), text), node) in cases.iter().zip(&texts).zip(node_reads(&texts)) {
        let mut expected = we_read(text);
        for (name, value) in case["node"].as_object().into_iter().flatten() {
            match value.as_str() {
                Some(value) => expected.insert(name.clone(), value.to_owned()),
                None => expected.remove(name),
            };
        }
        assert_eq!(expected, node, "{}", path.display());
    }
}
