//! `envsift chaos`: remove one variable at a time to learn which ones the app needs.
//!
//! Every run starts the app with the project's `.env` values on top of envsift's environment,
//! changes one variable and waits for the health check. Values stay on this machine and are
//! redacted from the error lines shown.

mod process;
mod schema;

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use envsift_core::shape::{ShapeKind, shape};
use envsift_crypto::dotenv;
use serde::Serialize;
use serde_json::{Value, json};

use self::process::{EnvPlan, Running};
use super::{CommandResult, Context};
use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::share::files::read_optional;
use crate::share::{failed, note};

/// File the variables come from.
const ENV_FILE: &str = ".env";

/// Pause between health checks.
const POLL: Duration = Duration::from_millis(250);

/// Longest a single command check may run.
const CHECK_LIMIT: Duration = Duration::from_secs(10);

/// Timeout of a single HTTP check.
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);

/// Schema format written by `--schema`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SchemaFormat {
    /// A zod object.
    Zod,
    /// A JSON Schema document.
    Json,
}

/// Arguments for `envsift chaos`.
#[derive(Debug, Clone, Args)]
pub struct ChaosArgs {
    /// Health check: an HTTP URL that must return 2xx, or a command that must exit 0.
    #[arg(long, value_name = "URL|CMD")]
    pub check: String,

    /// How long to wait for the health check, e.g. `20s`, `500ms` or `2m`.
    #[arg(
        long,
        value_name = "DURATION",
        default_value = "20s",
        value_parser = parse_duration
    )]
    pub timeout: Duration,

    /// Runs in parallel (needs `--port-env`).
    #[arg(long, value_name = "N", default_value_t = 1)]
    pub jobs: usize,

    /// Also try an invalid value for each variable.
    #[arg(long = "break")]
    pub break_values: bool,

    /// Variable that holds the port, offset for parallel runs.
    #[arg(long, value_name = "VAR")]
    pub port_env: Option<String>,

    /// Print a schema of the required variables.
    #[arg(long, value_enum)]
    pub schema: Option<SchemaFormat>,

    /// Command that starts the app, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Parses `20s`, `500ms`, `2m` or a plain number of seconds.
fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let (number, unit) = text
        .find(|c: char| !c.is_ascii_digit())
        .map_or((text, ""), |at| text.split_at(at));
    let value: u64 = number
        .parse()
        .map_err(|_| format!("invalid duration `{text}`"))?;
    let duration = match unit.trim() {
        "" | "s" => Duration::from_secs(value),
        "ms" => Duration::from_millis(value),
        "m" => Duration::from_secs(value.saturating_mul(60)),
        _ => return Err(format!("invalid duration `{text}`: use ms, s or m")),
    };
    if duration.is_zero() {
        return Err("the timeout must be longer than zero".into());
    }
    Ok(duration)
}

/// What a run changes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    /// Nothing: the baseline.
    Keep,
    /// The variable is removed.
    Remove(String),
    /// The variable gets an invalid value.
    Break(String, &'static str),
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The health check passed.
    Passed,
    /// The app exited with an error.
    Failed,
    /// The app exited with 0 before the check passed.
    ExitedCleanly,
    /// The check did not pass in time.
    TimedOut,
    /// Ctrl-C.
    Interrupted,
}

/// Result of one run.
#[derive(Debug, Clone)]
struct Trial {
    outcome: Outcome,
    /// First error line on stderr, redacted.
    error: Option<String>,
}

/// What removing a variable tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Required,
    Optional,
    Unknown,
}

impl Verdict {
    fn from_outcome(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Passed => Self::Optional,
            Outcome::Failed => Self::Required,
            _ => Self::Unknown,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
            Self::Unknown => "unknown",
        }
    }
}

/// What an invalid value tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum BreakVerdict {
    /// The app started anyway.
    Accepted,
    /// The app refused to start.
    Rejected,
    Unknown,
}

impl BreakVerdict {
    fn from_outcome(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Passed => Self::Accepted,
            Outcome::Failed => Self::Rejected,
            _ => Self::Unknown,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }
}

/// Result for one variable.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Finding {
    name: String,
    kind: ShapeKind,
    result: Verdict,
    #[serde(rename = "break", skip_serializing_if = "Option::is_none")]
    broken: Option<BreakVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Health check.
enum Check {
    Url(String),
    Command(String),
}

/// Port variable and its value in `.env`.
struct Port {
    name: String,
    base: u16,
}

/// Everything a run needs.
struct Setup<'a> {
    root: &'a Path,
    program: &'a str,
    args: &'a [String],
    check: Check,
    timeout: Duration,
    base: EnvPlan,
    port: Option<Port>,
    secrets: Vec<(String, String)>,
    interrupted: &'a AtomicBool,
    http: ureq::Agent,
}

impl Setup<'_> {
    /// The environment of a run in `slot` with `change` applied, and the port of the run.
    fn plan(&self, slot: usize, change: &Change) -> (EnvPlan, Option<u16>) {
        let mut plan = self.base.clone();
        let port = self.port.as_ref().and_then(|port| {
            let value = u16::try_from(slot)
                .ok()
                .and_then(|slot| port.base.checked_add(slot))?;
            plan.set.push((port.name.clone(), value.to_string()));
            Some(value)
        });
        match change {
            Change::Keep => {}
            Change::Remove(name) => {
                plan.set.retain(|(key, _)| key != name);
                plan.remove.push(name.clone());
            }
            Change::Break(name, value) => plan.set.push((name.clone(), (*value).to_owned())),
        }
        (plan, port)
    }

    /// The check URL for a run on `port`.
    fn url_for(&self, url: &str, port: Option<u16>) -> String {
        match (&self.port, port) {
            (Some(base), Some(port)) if base.base != port => {
                url.replace(&format!(":{}", base.base), &format!(":{port}"))
            }
            _ => url.to_owned(),
        }
    }

    /// Whether the health check passes now.
    fn check_passes(&self, plan: &EnvPlan, port: Option<u16>, deadline: Instant) -> bool {
        match &self.check {
            Check::Url(url) => {
                let url = self.url_for(url, port);
                self.http
                    .get(url.as_str())
                    .call()
                    .is_ok_and(|response| (200..300).contains(&response.status().as_u16()))
            }
            Check::Command(script) => {
                let Ok(mut check) = process::spawn_shell(script, self.root, plan) else {
                    return false;
                };
                let left = deadline
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(100));
                check
                    .wait_for(left.min(CHECK_LIMIT))
                    .is_some_and(|status| status.success())
            }
        }
    }
}

/// Runs `envsift chaos`.
pub fn run(ctx: &Context, args: &ChaosArgs) -> CommandResult {
    let Some((program, program_args)) = args.command.split_first() else {
        return Err(CliError::Usage(
            "pass the command that starts the app after --".into(),
        ));
    };
    let variables = load_variables(&ctx.root)?;
    if variables.is_empty() {
        return Err(CliError::Usage(
            "no variables in .env to try; chaos removes them one at a time".into(),
        ));
    }
    let interrupted = Arc::new(AtomicBool::new(false));
    watch_interrupts(&interrupted)?;
    let setup = Setup {
        root: &ctx.root,
        program,
        args: program_args,
        check: if args.check.starts_with("http://") || args.check.starts_with("https://") {
            Check::Url(args.check.clone())
        } else {
            Check::Command(args.check.clone())
        },
        timeout: args.timeout,
        base: EnvPlan {
            set: variables.clone(),
            remove: Vec::new(),
        },
        port: port_of(args, &variables)?,
        secrets: variables.clone(),
        interrupted: &interrupted,
        http: ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into(),
    };

    note(ctx.output, "Starting the app with every variable set…");
    let baseline = trial(&setup, 0, &Change::Keep)?;
    if baseline.outcome != Outcome::Passed {
        return Err(baseline_error(&baseline, setup.timeout));
    }
    let tasks = tasks(&variables, args.break_values);
    let jobs = job_count(ctx, args);
    note(
        ctx.output,
        &format!(
            "Baseline passed. Trying {} runs, {jobs} at a time…",
            tasks.len()
        ),
    );
    let trials = run_all(&setup, &tasks, jobs)?;
    if interrupted.load(Ordering::SeqCst) {
        return Err(failed("interrupted", "chaos was interrupted"));
    }
    let findings = collect(&variables, &tasks, &trials, args.break_values);
    report(ctx, args, &findings)
}

/// Name and effective value of every variable in `.env`, in file order. A value in envsift's
/// own environment wins, as it would for the app.
fn load_variables(root: &Path) -> Result<Vec<(String, String)>, CliError> {
    let path = root.join(ENV_FILE);
    let Some(text) = read_optional(&path)? else {
        return Ok(Vec::new());
    };
    let text = zeroize::Zeroizing::new(text);
    let mut variables: Vec<(String, String)> = Vec::new();
    for (name, value) in dotenv::to_pairs(dotenv::parse(&text)) {
        let value = process_env(&name).unwrap_or_else(|| value.as_str().to_owned());
        variables.retain(|(key, _)| *key != name);
        variables.push((name, value));
    }
    Ok(variables)
}

/// The `--port-env` variable and its base port.
fn port_of(args: &ChaosArgs, variables: &[(String, String)]) -> Result<Option<Port>, CliError> {
    let Some(name) = &args.port_env else {
        return Ok(None);
    };
    let value = variables
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
        .or_else(|| process_env(name));
    let base = value
        .and_then(|value| value.trim().parse::<u16>().ok())
        .ok_or_else(|| {
            CliError::Usage(format!(
                "--port-env {name} needs {name} set to a port number in .env"
            ))
        })?;
    Ok(Some(Port {
        name: name.clone(),
        base,
    }))
}

/// Number of parallel runs.
fn job_count(ctx: &Context, args: &ChaosArgs) -> usize {
    let jobs = args.jobs.max(1);
    if jobs > 1 && args.port_env.is_none() {
        ctx.output
            .warn("running one at a time: parallel runs need --port-env for their own ports");
        return 1;
    }
    jobs
}

/// One removal per variable, plus one invalid value each with `--break`.
fn tasks(variables: &[(String, String)], break_values: bool) -> Vec<(usize, Change)> {
    let mut tasks = Vec::new();
    for (index, (name, value)) in variables.iter().enumerate() {
        tasks.push((index, Change::Remove(name.clone())));
        let broken = schema::broken_value(shape(name, value).kind).filter(|_| break_values);
        if let Some(broken) = broken {
            tasks.push((index, Change::Break(name.clone(), broken)));
        }
    }
    tasks
}

/// Runs every task on `jobs` workers. Worker `slot` uses port base + slot.
fn run_all(
    setup: &Setup<'_>,
    tasks: &[(usize, Change)],
    jobs: usize,
) -> Result<Vec<Trial>, CliError> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, Result<Trial, CliError>)>> = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for slot in 0..jobs {
            let next = &next;
            let results = &results;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some((_, change)) = tasks.get(index) else {
                        break;
                    };
                    if setup.interrupted.load(Ordering::SeqCst) {
                        break;
                    }
                    let result = trial(setup, slot, change);
                    if let Ok(mut results) = results.lock() {
                        results.push((index, result));
                    }
                }
            });
        }
    });
    let mut results = results
        .into_inner()
        .map_err(|_| failed("chaos", "a worker stopped unexpectedly"))?;
    if results.len() != tasks.len() && !setup.interrupted.load(Ordering::SeqCst) {
        return Err(failed("chaos", "a worker stopped unexpectedly"));
    }
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// Starts the app with `change`, waits for the check and stops the app.
fn trial(setup: &Setup<'_>, slot: usize, change: &Change) -> Result<Trial, CliError> {
    let (plan, port) = setup.plan(slot, change);
    let mut app =
        process::spawn(setup.program, setup.args, setup.root, &plan, true).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                failed("spawn", format!("command not found: {}", setup.program))
            } else {
                CliError::io(format!("starting {}", setup.program), error)
            }
        })?;
    let outcome = watch(setup, &mut app, &plan, port);
    app.kill_tree();
    let error = if outcome == Outcome::Passed {
        None
    } else {
        app.error_line(Duration::from_millis(300))
            .map(|line| process::redact(&line, &setup.secrets))
    };
    Ok(Trial { outcome, error })
}

/// Polls the app and the check until one decides or time runs out.
fn watch(setup: &Setup<'_>, app: &mut Running, plan: &EnvPlan, port: Option<u16>) -> Outcome {
    let deadline = Instant::now() + setup.timeout;
    loop {
        if setup.interrupted.load(Ordering::SeqCst) {
            return Outcome::Interrupted;
        }
        match app.try_wait() {
            Ok(Some(status)) if status.success() => return Outcome::ExitedCleanly,
            Ok(Some(_)) | Err(_) => return Outcome::Failed,
            Ok(None) => {}
        }
        if setup.check_passes(plan, port, deadline) {
            return Outcome::Passed;
        }
        if Instant::now() >= deadline {
            return Outcome::TimedOut;
        }
        thread::sleep(POLL);
    }
}

/// Why the baseline run failed.
fn baseline_error(trial: &Trial, timeout: Duration) -> CliError {
    let reason = match trial.outcome {
        Outcome::Interrupted => return failed("interrupted", "chaos was interrupted"),
        Outcome::Failed => "the app exited with an error".to_owned(),
        Outcome::ExitedCleanly => "the app exited before the check passed".to_owned(),
        Outcome::TimedOut | Outcome::Passed => {
            format!("the check did not pass within {timeout:?}")
        }
    };
    let detail = trial
        .error
        .as_ref()
        .map(|line| format!(" ({line})"))
        .unwrap_or_default();
    failed(
        "chaos_baseline",
        format!("{reason} with every variable set{detail}; fix that first"),
    )
}

/// One finding per variable, in `.env` order.
fn collect(
    variables: &[(String, String)],
    tasks: &[(usize, Change)],
    trials: &[Trial],
    break_values: bool,
) -> Vec<Finding> {
    let mut findings: Vec<Finding> = variables
        .iter()
        .map(|(name, value)| Finding {
            name: name.clone(),
            kind: shape(name, value).kind,
            result: Verdict::Unknown,
            broken: break_values.then_some(BreakVerdict::Unknown),
            error: None,
        })
        .collect();
    for ((index, change), trial) in tasks.iter().zip(trials) {
        let Some(finding) = findings.get_mut(*index) else {
            continue;
        };
        match change {
            Change::Remove(_) => {
                finding.result = Verdict::from_outcome(trial.outcome);
                if trial.error.is_some() {
                    finding.error.clone_from(&trial.error);
                }
            }
            Change::Break(..) => {
                finding.broken = Some(BreakVerdict::from_outcome(trial.outcome));
                if finding.error.is_none() {
                    finding.error.clone_from(&trial.error);
                }
            }
            Change::Keep => {}
        }
    }
    findings
}

/// Prints the table and the schema, or JSON.
fn report(ctx: &Context, args: &ChaosArgs, findings: &[Finding]) -> CommandResult {
    let required: Vec<(String, ShapeKind)> = findings
        .iter()
        .filter(|finding| finding.result == Verdict::Required)
        .map(|finding| (finding.name.clone(), finding.kind))
        .collect();
    if ctx.output.is_json() {
        let schema = match args.schema {
            Some(SchemaFormat::Zod) => Value::String(schema::zod(&required)),
            Some(SchemaFormat::Json) => schema::json_schema(&required),
            None => Value::Null,
        };
        let names: Vec<&str> = required.iter().map(|(name, _)| name.as_str()).collect();
        ctx.output.json(&json!({
            "baseline": "passed",
            "variables": findings,
            "required": names,
            "schema": schema,
        }))?;
        return Ok(ExitStatus::Success);
    }

    let table = render_table(findings, args.break_values);
    let summary = summary(findings);
    if let Some(format) = args.schema {
        // The schema alone goes to stdout so it can be redirected to a file.
        note(ctx.output, &table);
        note(ctx.output, &summary);
        let text = match format {
            SchemaFormat::Zod => schema::zod(&required),
            SchemaFormat::Json => serde_json::to_string_pretty(&schema::json_schema(&required))?,
        };
        ctx.output.line(text.trim_end());
    } else {
        ctx.output.line(table.trim_end());
        ctx.output.line("");
        ctx.output.line(&summary);
    }
    Ok(ExitStatus::Success)
}

/// `2 required, 1 optional, 0 unknown`.
fn summary(findings: &[Finding]) -> String {
    let count = |verdict: Verdict| {
        findings
            .iter()
            .filter(|finding| finding.result == verdict)
            .count()
    };
    format!(
        "{} required, {} optional, {} unknown",
        count(Verdict::Required),
        count(Verdict::Optional),
        count(Verdict::Unknown)
    )
}

/// Aligned table: VARIABLE RESULT [BREAK] FIRST ERROR.
fn render_table(findings: &[Finding], with_break: bool) -> String {
    let mut header = vec!["VARIABLE".to_owned(), "RESULT".to_owned()];
    if with_break {
        header.push("BREAK".to_owned());
    }
    header.push("FIRST ERROR".to_owned());
    let mut rows = vec![header];
    for finding in findings {
        let mut row = vec![finding.name.clone(), finding.result.as_str().to_owned()];
        if with_break {
            let broken = finding.broken.map_or("-", BreakVerdict::as_str);
            row.push(broken.to_owned());
        }
        row.push(finding.error.clone().unwrap_or_else(|| "-".to_owned()));
        rows.push(row);
    }
    let mut widths: Vec<usize> = Vec::new();
    for row in &rows {
        for (column, cell) in row.iter().enumerate() {
            let length = cell.chars().count();
            match widths.get_mut(column) {
                Some(width) => *width = (*width).max(length),
                None => widths.push(length),
            }
        }
    }
    let mut text = String::new();
    for row in &rows {
        let mut line = String::new();
        for (column, cell) in row.iter().enumerate() {
            if column + 1 == row.len() {
                line.push_str(cell);
            } else {
                let width = widths.get(column).copied().unwrap_or_default();
                let _ = write!(line, "{cell:<width$}  ");
            }
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// Sets `flag` on Ctrl-C, SIGTERM and SIGHUP so runs stop and their apps are killed.
#[cfg(unix)]
fn watch_interrupts(flag: &Arc<AtomicBool>) -> Result<(), CliError> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register(signal, Arc::clone(flag))
            .map_err(|error| CliError::io("watching for Ctrl-C", error))?;
    }
    Ok(())
}

/// Sets `flag` on Ctrl-C so runs stop and their apps are killed.
#[cfg(windows)]
fn watch_interrupts(flag: &Arc<AtomicBool>) -> Result<(), CliError> {
    let flag = Arc::clone(flag);
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|error| failed("chaos", format!("watching for Ctrl-C: {error}")))
}

#[cfg(not(any(unix, windows)))]
fn watch_interrupts(_flag: &Arc<AtomicBool>) -> Result<(), CliError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(name: &str, result: Verdict, error: Option<&str>) -> Finding {
        Finding {
            name: name.to_owned(),
            kind: ShapeKind::Text,
            result,
            broken: None,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("20s"), Ok(Duration::from_secs(20)));
        assert_eq!(parse_duration("20"), Ok(Duration::from_secs(20)));
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("ten").is_err());
        assert!(parse_duration("5h").is_err());
    }

    #[test]
    fn classifies_outcomes() {
        assert_eq!(Verdict::from_outcome(Outcome::Passed), Verdict::Optional);
        assert_eq!(Verdict::from_outcome(Outcome::Failed), Verdict::Required);
        assert_eq!(Verdict::from_outcome(Outcome::TimedOut), Verdict::Unknown);
        assert_eq!(
            Verdict::from_outcome(Outcome::ExitedCleanly),
            Verdict::Unknown
        );
        assert_eq!(
            BreakVerdict::from_outcome(Outcome::Passed),
            BreakVerdict::Accepted
        );
        assert_eq!(
            BreakVerdict::from_outcome(Outcome::Failed),
            BreakVerdict::Rejected
        );
    }

    #[test]
    fn renders_the_table() {
        let findings = vec![
            finding(
                "DATABASE_URL",
                Verdict::Required,
                Some("Error: [DATABASE_URL] missing"),
            ),
            finding("LOG_LEVEL", Verdict::Optional, None),
        ];
        assert_eq!(
            render_table(&findings, false),
            "VARIABLE      RESULT    FIRST ERROR\n\
             DATABASE_URL  required  Error: [DATABASE_URL] missing\n\
             LOG_LEVEL     optional  -\n"
        );
        assert_eq!(summary(&findings), "1 required, 1 optional, 0 unknown");
    }

    #[test]
    fn collects_break_results() {
        let variables = vec![("PORT".to_owned(), "3000".to_owned())];
        let tasks = tasks(&variables, true);
        assert_eq!(
            tasks,
            vec![
                (0, Change::Remove("PORT".to_owned())),
                (0, Change::Break("PORT".to_owned(), "not-a-number")),
            ]
        );
        let trials = vec![
            Trial {
                outcome: Outcome::Failed,
                error: None,
            },
            Trial {
                outcome: Outcome::Failed,
                error: Some("invalid port".to_owned()),
            },
        ];
        let findings = collect(&variables, &tasks, &trials, true);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].result, Verdict::Required);
        assert_eq!(findings[0].broken, Some(BreakVerdict::Rejected));
        assert_eq!(findings[0].error.as_deref(), Some("invalid port"));
    }
}
