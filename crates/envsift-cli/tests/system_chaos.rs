//! `envsift chaos` against a real app: a shell script that needs `REQUIRED_X` and serves HTTP
//! on `$PORT` with Python. Needs `sh` and `python3`, so it runs on Unix only.

mod opsb_common;

#[cfg(windows)]
#[test]
fn chaos_needs_unix() {
    println!("skipped: the chaos system tests start the app with sh and python3");
}

#[cfg(unix)]
mod unix {
    use std::net::TcpListener;

    use serde_json::{Value, json};

    use super::opsb_common::{Project, output, stdout};

    const APP: &str = "\
if [ -z \"$REQUIRED_X\" ]; then
  echo \"Error: REQUIRED_X is not set\" >&2
  exit 1
fi
exec python3 -m http.server \"$PORT\" --bind 127.0.0.1
";

    /// A port nothing listens on right now.
    fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    fn app() -> (Project, u16) {
        let project = Project::empty();
        let port = free_port();
        project.write("app.sh", APP);
        project.write(
            ".env",
            &format!("REQUIRED_X=present-value\nOPTIONAL_Y=whatever\nPORT={port}\n"),
        );
        (project, port)
    }

    fn results(report: &Value) -> Vec<(String, String)> {
        report["variables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variable| {
                (
                    variable["name"].as_str().unwrap().to_owned(),
                    variable["result"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn classifies_variables() {
        let (project, port) = app();
        let url = format!("http://127.0.0.1:{port}/");
        let out = stdout(
            project.envsift().args([
                "chaos",
                "--check",
                url.as_str(),
                "--timeout",
                "15s",
                "--json",
                "--",
                "sh",
                "app.sh",
            ]),
            0,
        );
        let report: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            results(&report),
            [
                ("REQUIRED_X".to_owned(), "required".to_owned()),
                ("OPTIONAL_Y".to_owned(), "optional".to_owned()),
                ("PORT".to_owned(), "required".to_owned()),
            ]
        );
        assert_eq!(report["required"], json!(["REQUIRED_X", "PORT"]));
        assert_eq!(
            report["variables"][0]["error"],
            json!("Error: REQUIRED_X is not set")
        );
        assert!(!out.contains("present-value"), "{out}");
    }

    #[test]
    fn runs_in_parallel_with_port_offsets_and_prints_a_schema() {
        let (project, port) = app();
        let url = format!("http://127.0.0.1:{port}/");
        let out = stdout(
            project.envsift().args([
                "chaos",
                "--check",
                url.as_str(),
                "--port-env",
                "PORT",
                "--jobs",
                "2",
                "--schema",
                "zod",
                "--",
                "sh",
                "app.sh",
            ]),
            0,
        );
        assert!(out.starts_with("import { z } from \"zod\";"), "{out}");
        assert!(out.contains("  REQUIRED_X: z.string().min(1),\n"), "{out}");
        assert!(out.contains("  PORT: z.coerce.number(),\n"), "{out}");
        assert!(!out.contains("OPTIONAL_Y"), "{out}");
    }

    #[test]
    fn checks_with_a_command() {
        let (project, _port) = app();
        let out = stdout(
            project.envsift().args([
                "chaos",
                "--check",
                "python3 -c \"import os, urllib.request; \
                 urllib.request.urlopen('http://127.0.0.1:' + os.environ['PORT'] + '/')\"",
                "--json",
                "--",
                "sh",
                "app.sh",
            ]),
            0,
        );
        let report: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(report["required"], json!(["REQUIRED_X", "PORT"]));
    }

    #[test]
    fn stops_when_the_baseline_fails() {
        let (project, port) = app();
        let url = format!("http://127.0.0.1:{port}/");
        project.write(".env", &format!("OPTIONAL_Y=whatever\nPORT={port}\n"));
        let out = output(
            project.envsift().args([
                "chaos",
                "--check",
                url.as_str(),
                "--",
                "sh",
                "app.sh",
            ]),
            3,
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("the app exited with an error"), "{stderr}");
        assert!(stderr.contains("REQUIRED_X is not set"), "{stderr}");
    }
}
