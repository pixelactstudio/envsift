//! Real programs with a fake key and the settings of the proxy: curl, git, Node.js and Python.
//!
//! None of them is told about the proxy or its certificate in any other way.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::env;
use std::fs;
use std::process::{Command, Output};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use envsift_proxy::{Action, Places, Reason};
use support::{HOST, Lab, OTHER, header};

/// Runs `program` as `envsift exec` would, with nothing but the settings and the fake key.
fn run(lab: &Lab, program: &str, args: &[&str]) -> Output {
    let output = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", env::temp_dir())
        .env("PROVIDER_KEY", &lab.fake)
        .envs(lab.proxy.child_env(&|_| None))
        .output()
        .unwrap_or_else(|error| panic!("{program}: {error}"));
    let shown = format!("{output:?}");
    assert!(!shown.contains(&lab.real), "{program} saw the real key");
    output
}

/// Runs a script that must succeed and returns what it printed.
fn script(lab: &Lab, program: &str, args: &[&str]) -> String {
    let output = run(lab, program, args);
    assert!(output.status.success(), "{program}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn authorization(request: &str) -> String {
    header(request, "authorization").unwrap()
}

#[test]
fn curl_works() {
    let lab = Lab::new();
    let url = format!("https://{HOST}/echo");
    let line = format!("curl -sS --fail {url} -H \"Authorization: Bearer $PROVIDER_KEY\"");
    let printed = script(&lab, "sh", &["-c", &line]);
    assert!(printed.contains(&lab.fake), "{printed}");
    let bearer = format!("Bearer {}", lab.real);
    assert_eq!(authorization(&lab.server.request()), bearer);

    // Inside base64, where only the decoded form can be recognized.
    let line = format!("curl -sS --fail {url} -u \"$PROVIDER_KEY:\"");
    script(&lab, "sh", &["-c", &line]);
    let basic = authorization(&lab.server.requests()[1]);
    let decoded = STANDARD.decode(basic.strip_prefix("Basic ").unwrap());
    assert_eq!(decoded.unwrap(), format!("{}:", lab.real).into_bytes());

    // To another host.
    let line = format!("curl -sS --fail https://{OTHER}/echo -H \"X-Key: $PROVIDER_KEY\"");
    script(&lab, "sh", &["-c", &line]);
    let seen = &lab.server.requests()[2];
    assert_eq!(header(seen, "x-key"), Some(lab.fake.clone()));
    lab.event(Action::KeptFake, Some(Reason::WrongHost));
}

#[test]
fn curl_uploads_large_files() {
    let lab = Lab::new();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("upload");
    let content = "0123456789abcdef".repeat(256 * 1024);
    fs::write(&file, &content).unwrap();
    let data = format!("@{}", file.display());
    let url = format!("https://{HOST}/echo");
    let args = [
        "-sS",
        "--fail",
        &url,
        "--data-binary",
        &data,
        "-o",
        "/dev/null",
    ];
    script(&lab, "curl", &args);
    assert!(lab.server.request().ends_with(&content));
}

#[test]
fn curl_does_not_wait_for_the_next_event() {
    let lab = Lab::new();
    // Stops after two seconds, before the server goes on.
    let url = format!("https://{HOST}/events");
    let output = run(&lab, "curl", &["-sSN", "--max-time", "2", &url]);
    assert_eq!(output.stdout, b"first s", "{output:?}");
}

#[test]
fn git_works() {
    let lab = Lab::new();
    let line = format!(
        "git -c http.extraHeader=\"Authorization: Bearer $PROVIDER_KEY\" \
         ls-remote https://{HOST}/repo"
    );
    // The server is no git server, so git gives up after it has asked.
    let output = run(&lab, "sh", &["-c", &line]);
    let requests = lab.server.requests();
    assert!(!requests.is_empty(), "{output:?}");
    assert!(requests[0].starts_with("GET /repo/info/refs?service="));
    assert_eq!(authorization(&requests[0]), format!("Bearer {}", lab.real));
}

#[test]
fn node_works() {
    let lab = Lab::new();
    let code = format!(
        "const https = require('node:https');
         const key = process.env.PROVIDER_KEY;
         const headers = {{ authorization: `Bearer ${{key}}` }};
         (async () => {{
           for (const path of ['/echo', '/chunked']) {{
             const answer = await fetch('https://{HOST}' + path, {{
               method: 'POST', headers, body: JSON.stringify({{ key }}),
             }});
             const text = await answer.text();
             if (!text.includes(`Bearer ${{key}}`)) throw new Error(text);
           }}
           const text = await new Promise((resolve, reject) => {{
             https.get('https://{HOST}/echo', {{ headers }}, (answer) => {{
               let text = '';
               answer.on('data', (piece) => {{ text += piece; }});
               answer.on('end', () => resolve(text));
             }}).on('error', reject);
           }});
           if (!text.includes(`Bearer ${{key}}`)) throw new Error(text);
           console.log('done');
         }})();"
    );
    assert_eq!(script(&lab, "node", &["-e", &code]), "done\n");
    let requests = lab.server.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(authorization(request), format!("Bearer {}", lab.real));
    }
    // The key in the JSON body is content, not a credential.
    assert!(requests[0].contains(&format!("{{\"key\":\"{}\"}}", lab.fake)));
}

#[test]
fn node_websockets_work() {
    let lab = Lab::with(Places::from_rule(&["message:token".to_owned()]), None, true);
    let code = format!(
        "const key = process.env.PROVIDER_KEY;
         const socket = new WebSocket('wss://{HOST}/socket');
         socket.onopen = () => socket.send(JSON.stringify({{ op: 2, d: {{ token: key }} }}));
         socket.onmessage = ({{ data }}) => {{
           console.log(JSON.parse(data).d.token === key);
           process.exit();
         }};
         socket.onerror = (event) => {{
           console.error(event.message);
           process.exit(1);
         }};"
    );
    assert_eq!(script(&lab, "node", &["-e", &code]), "true\n");
    assert!(lab.server.requests()[1].contains(&lab.real));
}

#[test]
fn node_websockets_that_open_their_own_connection_work() {
    let lab = Lab::new();
    // What the `ws` package does.
    let code = format!(
        "const https = require('node:https');
         const tls = require('node:tls');
         const request = https.request({{
           host: '{HOST}', port: 443, path: '/socket',
           createConnection: (options) => tls.connect({{ ...options, servername: '{HOST}' }}),
           headers: {{
             Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Version': 13,
             'Sec-WebSocket-Key': require('node:crypto').randomBytes(16).toString('base64'),
             authorization: `Bearer ${{process.env.PROVIDER_KEY}}`,
           }},
         }});
         request.on('upgrade', (answer) => {{
           console.log(answer.statusCode);
           process.exit();
         }});
         request.end();"
    );
    assert_eq!(script(&lab, "node", &["-e", &code]), "101\n");
    let bearer = format!("Bearer {}", lab.real);
    assert_eq!(authorization(&lab.server.request()), bearer);
}

#[test]
fn next_js_starts_with_another_preloaded_file() {
    let lab = Lab::new();
    let folder = tempfile::tempdir().unwrap();
    let other = folder.path().join("other.cjs");
    fs::write(&other, "").unwrap();
    // Stands in for the program of Next.js, which passes the variable on to its processes.
    let next = folder.path().join("next");
    fs::write(&next, "console.log(process.env.NODE_OPTIONS)").unwrap();
    let options = |before: Option<String>| {
        let output = Command::new("node")
            .arg(&next)
            .envs(lab.proxy.child_env(&|_| before.clone()))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let alone = options(None);
    assert!(alone.starts_with("--require="), "{alone}");
    // Next.js 15 would join two of the same option into one path.
    let both = options(Some(format!("--require {}", other.display())));
    assert_eq!(both.matches("--require").count(), 1, "{both}");
    assert!(both.contains("--import=file:"), "{both}");
}

#[test]
fn python_works() {
    let lab = Lab::new();
    let code = format!(
        "import os, urllib.request
key = os.environ['PROVIDER_KEY']
for path in ('/echo', '/chunked', '/close'):
    request = urllib.request.Request('https://{HOST}' + path)
    request.add_header('Authorization', 'Bearer ' + key)
    text = urllib.request.urlopen(request, timeout=20).read().decode()
    assert 'Bearer ' + key in text, text
print('done')"
    );
    assert_eq!(script(&lab, "python3", &["-c", &code]), "done\n");
    let requests = lab.server.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(authorization(request), format!("Bearer {}", lab.real));
    }
}
