//! System test: `envsift report` serves the report on 127.0.0.1 and answers over plain HTTP.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod core_common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Stdio};
use std::time::Duration;

use core_common::{assert_no_values, envsift, fixture};
use serde_json::Value;

const REPORT_ELEMENT: &str = r#"<script type="application/json" id="envsift-report">"#;

/// Kills the server when the test ends, even when it fails.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Sends one request and returns the status line and the body.
fn get(address: &str, path: &str, host: &str) -> (String, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    let timeout = Some(Duration::from_secs(10));
    stream.set_read_timeout(timeout).unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n");
    let request = format!("{request}Connection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.lines().next().unwrap().to_owned();
    (status, body.to_owned())
}

#[test]
fn serves_the_report_locally() {
    let project = fixture("next-app");
    let child = envsift(&project)
        .args(["report", "--no-open"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut server = Server(child);
    let output = server.0.stdout.take().unwrap();
    let mut lines = BufReader::new(output).lines();
    let url = lines
        .by_ref()
        .map(Result::unwrap)
        .find_map(|line| {
            let start = line.find("http://")?;
            let rest = &line[start..];
            Some(rest.split_whitespace().next()?.to_owned())
        })
        .expect("the server prints its URL");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    let address = url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_owned();

    let (status, page) = get(&address, "/", &address);
    assert!(status.contains(" 200"), "{status}");
    let start = page.rfind(REPORT_ELEMENT).unwrap() + REPORT_ELEMENT.len();
    let end = start + page[start..].find("</script>").unwrap();
    assert_no_values(&page[start..end]);
    let embedded: Value = serde_json::from_str(&page[start..end]).unwrap();
    assert_eq!(embedded["project"]["name"], "next-app");

    let (status, json) = get(&address, "/report.json", &address);
    assert!(status.contains(" 200"), "{status}");
    assert_no_values(&json);
    let report: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["schemaVersion"], 1);

    let (status, _) = get(&address, "/missing", &address);
    assert!(status.contains(" 404"), "{status}");
    let (status, _) = get(&address, "/", "attacker.example");
    assert!(status.contains(" 403"), "{status}");
}
