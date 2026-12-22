//! `envsift report`: build the report, say what it lost points for, and serve it locally or
//! export it.
//!
//! The report holds names, shapes and salted fingerprints, never values. The local server
//! listens on 127.0.0.1 only and answers only requests addressed to that host.

mod page;

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use clap::Args;
use envsift_core::findings::Finding;
use envsift_core::fingerprint::Fingerprinter;
use envsift_core::report::{Machine, Report, ReportBuilder, Trace, TraceLoad, TraceRead};
use envsift_core::trace;
use tiny_http::{Header, Request, Response, Server};

use super::exposed::{new_fingerprinter, scan_options};
use super::project::{AppArg, Project};
use super::{CommandResult, Context};
use crate::broker::caller::refuse_agents;
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::ops;
use crate::report_page::REPORT_HTML;

/// Opening tag of the element that carries the report JSON.
const REPORT_ELEMENT: &str = r#"<script type="application/json" id="envsift-report">"#;

/// Closing tag of a script element.
const SCRIPT_END: &str = "</script>";

/// Headers sent with every response.
const COMMON_HEADERS: &[&str] = &[
    "Cache-Control: no-store",
    "X-Content-Type-Options: nosniff",
    "Referrer-Policy: no-referrer",
];

/// Arguments for `envsift report`.
#[derive(Debug, Clone, Args)]
pub struct ReportArgs {
    /// Write a self-contained HTML report to FILE instead of serving it.
    #[arg(long, value_name = "FILE")]
    pub html: Option<PathBuf>,

    /// Write the report JSON to FILE instead of serving it.
    #[arg(long = "json-file", value_name = "FILE")]
    pub json_file: Option<PathBuf>,

    /// Serve the report without opening a browser.
    #[arg(long)]
    pub no_open: bool,

    /// Port for the local report server (default: random).
    #[arg(long, value_name = "N")]
    pub port: Option<u16>,

    /// Include secrets exposed on this machine.
    #[arg(long)]
    pub machine: bool,

    /// Merge a runtime trace recorded with `envsift trace`.
    #[arg(long, value_name = "FILE")]
    pub trace: Option<PathBuf>,

    #[command(flatten)]
    pub app: AppArg,
}

/// What goes into a report besides the project.
#[derive(Debug, Default)]
pub struct Options {
    /// Makes the fingerprints. Without one they only compare within this report.
    pub fingerprinter: Option<Fingerprinter>,
    /// What a program loaded and read.
    pub trace: Option<Trace>,
    /// Secrets found on this machine, with the findings about them.
    pub machine: Option<(Machine, Vec<Finding>)>,
}

/// Runs `envsift report`.
pub fn run(ctx: &Context, args: &ReportArgs) -> CommandResult {
    let project = Project::read(ctx, &args.app)?;
    let mut options = Options::default();
    if args.machine {
        // The report names every place a secret lies on this machine.
        refuse_agents("add the secrets of this machine to a report")?;
        // One salt for the project and the machine scan, so equal values get equal fingerprints.
        let fingerprinter = new_fingerprinter()?;
        let places = scan_options(&ctx.root, &[], None, true)?;
        let exposed = ops::exposed::scan(&places, &fingerprinter);
        options.machine = Some((exposed.machine(), exposed.findings()));
        options.fingerprinter = Some(fingerprinter);
    }
    if let Some(file) = &args.trace {
        options.trace = Some(load_trace(&ctx.root, file)?);
    }
    let report = collect(&project, options)?;
    let json = serde_json::to_string_pretty(&report)?;

    let mut exported = false;
    if let Some(path) = &args.json_file {
        write_file(path, &json)?;
        let message = format!("Wrote the report JSON to {}", path.display());
        ctx.output.success(&message);
        exported = true;
    }
    if let Some(path) = &args.html {
        write_file(path, &inject(REPORT_HTML, &json))?;
        let message = format!("Wrote the HTML report to {}", path.display());
        ctx.output.success(&message);
        exported = true;
    }
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
        return Ok(ExitStatus::Success);
    }
    ctx.output.page(&page::page(&report));
    if exported {
        return Ok(ExitStatus::Success);
    }
    serve(ctx, args, &json)
}

/// Builds the report about the project, or about the app the user looks at.
pub fn collect(project: &Project, options: Options) -> Result<Report, CliError> {
    let in_shell = |name: &str| process_env(name).is_some();
    let mut builder = ReportBuilder::new(&project.inventory)
        .app(project.app())
        .in_shell(&in_shell);
    if let Some(fingerprinter) = options.fingerprinter {
        builder = builder.fingerprinter(fingerprinter);
    }
    if let Some(trace) = options.trace {
        builder = builder.trace(trace);
    }
    if let Some((machine, findings)) = options.machine {
        builder = builder.machine(machine).findings(findings);
    }
    builder.build().map_err(|error| {
        let source = io::Error::other(error);
        CliError::io("could not create a fingerprint salt", source)
    })
}

/// The report's `trace` section from a file recorded with `envsift trace`. Relative paths are
/// relative to the project root, as in `envsift trace --out`.
fn load_trace(root: &Path, file: &Path) -> Result<Trace, CliError> {
    let log = match trace::read_jsonl(&root.join(file)) {
        Ok(log) => log,
        Err(error) => return Err(CliError::io("could not read the trace file", error)),
    };
    let summary = trace::summarize(&log.events, std::iter::empty::<&str>(), None);
    let section = summary.to_report();
    let loads = section
        .loads
        .into_iter()
        .map(|load| TraceLoad {
            file: load.file,
            loader: load.loader,
            variables: load.variables,
            overrides: load.overrides,
        })
        .collect();
    let reads = section
        .reads
        .into_iter()
        .map(|read| TraceRead {
            variable: read.variable,
            by: read.by,
            count: usize::try_from(read.count).unwrap_or(usize::MAX),
        })
        .collect();
    Ok(Trace { loads, reads })
}

fn write_file(path: &Path, contents: &str) -> Result<(), CliError> {
    let context = format!("could not write {}", path.display());
    fs::write(path, contents).map_err(|error| CliError::io(context, error))
}

/// Puts the report JSON into the page, just before `</body>` (or `</head>`).
///
/// The page is never searched for an existing report element: the bundled UI's inlined
/// JavaScript contains the element's opening tag as text.
pub fn inject(page: &str, json: &str) -> String {
    // `<` only appears inside JSON strings, where `\u003c` means the same. This keeps
    // `</script>` in a value from closing the element.
    let data = json.replace('<', "\\u003c");
    let element = format!("{REPORT_ELEMENT}{data}{SCRIPT_END}\n");
    let body = page.rfind("</body>");
    let at = body.or_else(|| page.rfind("</head>"));
    if let Some(at) = at {
        return format!("{}{element}{}", &page[..at], &page[at..]);
    }
    format!("{page}\n{element}")
}

fn serve(ctx: &Context, args: &ReportArgs, json: &str) -> CommandResult {
    let address = ("127.0.0.1", args.port.unwrap_or(0));
    let server = Server::http(address).map_err(start_error)?;
    let Some(local) = server.server_addr().to_ip() else {
        return Err(start_error("the server has no IP address"));
    };
    let url = format!("http://{local}/");
    ctx.output
        .success(&format!("Report at {url} (press Ctrl-C to stop)"));
    if !args.no_open {
        open_browser(ctx, &url);
    }
    let page = inject(REPORT_HTML, json);
    for request in server.incoming_requests() {
        respond(request, &page, json, local.port());
    }
    Ok(ExitStatus::Success)
}

fn start_error<E>(error: E) -> CliError
where
    E: Into<Box<dyn Error + Send + Sync>>,
{
    let source = io::Error::other(error);
    CliError::io("could not start the report server", source)
}

/// The command that opens a URL in the default browser.
pub(crate) fn browser(url: &str) -> Command {
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", ""]);
        command
    } else {
        Command::new("xdg-open")
    };
    command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Opens the URL in the default browser without blocking the server.
fn open_browser(ctx: &Context, url: &str) {
    let mut command = browser(url);
    let output = ctx.output;
    let url = url.to_owned();
    thread::spawn(move || {
        let opened = command.status().is_ok_and(|status| status.success());
        if !opened {
            output.warn(&format!("Could not open a browser. Open {url} yourself."));
        }
    });
}

fn respond(request: Request, page: &str, json: &str, port: u16) {
    let host_ok = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Host"))
        .is_none_or(|header| is_local_host(header.value.as_str(), port));
    let path = request.url().split('?').next().unwrap_or("/");
    let (status, body, content_type): (u16, &str, &str) = match path {
        _ if !host_ok => (403, "Forbidden", "text/plain; charset=utf-8"),
        "/" | "/index.html" => (200, page, "text/html; charset=utf-8"),
        "/report.json" => (200, json, "application/json"),
        _ => (404, "Not found", "text/plain; charset=utf-8"),
    };
    // The body is already in memory, so send its length rather than chunks: tiny_http
    // chunks bodies of 32 KiB or more by default.
    let mut response = Response::from_string(body)
        .with_status_code(status)
        .with_chunked_threshold(usize::MAX);
    let content_type = format!("Content-Type: {content_type}");
    for line in COMMON_HEADERS
        .iter()
        .copied()
        .chain([content_type.as_str()])
    {
        if let Ok(header) = line.parse::<Header>() {
            response.add_header(header);
        }
    }
    // A client that hung up is not an error worth reporting.
    let _ = request.respond(response);
}

/// Whether a `Host` header names this server, which blocks DNS rebinding.
fn is_local_host(host: &str, port: u16) -> bool {
    let host = host.trim();
    let (name, host_port) = match host.rsplit_once(':') {
        Some((name, host_port)) if !name.ends_with(':') => (name, Some(host_port)),
        _ => (host, None),
    };
    let local = matches!(name, "127.0.0.1" | "localhost" | "[::1]");
    let port = port.to_string();
    local && host_port.is_none_or(|value| value == port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_before_the_end_of_the_body() {
        let script = format!("<script>const tag = '{REPORT_ELEMENT}';</script>");
        let page = format!("<head>{script}</head><body><p>x</p></body>");
        let injected = inject(&page, r#"{"a":"</script>"}"#);
        let data = r#"{"a":"\u003c/script>"}"#;
        let element = format!("{REPORT_ELEMENT}{data}</script>\n");
        let expected = format!("<head>{script}</head><body><p>x</p>{element}</body>");
        assert_eq!(injected, expected);
    }

    #[test]
    fn falls_back_to_the_head_or_the_end() {
        let injected = inject("<head></head><p>x</p>", "{}");
        let expected = format!("<head>{REPORT_ELEMENT}{{}}</script>\n</head><p>x</p>");
        assert_eq!(injected, expected);
        let bare = inject("<p>x</p>", "{}");
        assert_eq!(bare, format!("<p>x</p>\n{REPORT_ELEMENT}{{}}</script>\n"));
    }

    #[test]
    fn accepts_only_local_hosts() {
        assert!(is_local_host("127.0.0.1:8080", 8080));
        assert!(is_local_host("localhost:8080", 8080));
        assert!(is_local_host("localhost", 8080));
        assert!(!is_local_host("127.0.0.1:9090", 8080));
        assert!(!is_local_host("evil.example:8080", 8080));
    }

    #[test]
    fn embedded_page_gets_the_element_at_the_end() {
        let page = inject(REPORT_HTML, "{}");
        let element = page.rfind(REPORT_ELEMENT);
        assert!(element.is_some());
        assert!(element < page.rfind("</body>"));
    }
}
