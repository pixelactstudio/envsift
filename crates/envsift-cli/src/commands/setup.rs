//! `envsift setup`: fill in `.env` from `.env.example`.
//!
//! The example file and the code say which variables the app needs. Values that are known (the
//! example's defaults, team mode, compose services, random secrets) are written after one
//! question, a person is only asked for what is left, and every answer is saved right away. The
//! rest is optional and offered by group. Values are never printed.
//!
//! [`apps`] picks the files, [`plan`] decides about the values, [`session`] asks and saves,
//! [`ask`] is the terminal, [`print`] the output and [`probe`] the `--check` flag. [`files`] says
//! where `envsift open` puts the values for an app.

mod apps;
mod ask;
mod files;
mod plan;
mod print;
mod probe;
mod session;
mod template;

use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::json;

use self::apps::{Job, Picked};
use self::ask::Terminal;
pub use self::files::{AppFiles, Place};
use self::plan::State;
pub(crate) use self::plan::random_value;
use self::print::SetupReport;
use self::session::Session;
pub use self::template::{EXAMPLE_FILE, example_file, read_schema};
use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::share::files::{check_link, is_inside, relative};
use crate::share::gitignore;
use crate::ui::{Page, Spinner, dim, prompt, strong};

/// Arguments for `envsift setup`.
#[derive(Debug, Clone, Default, Args)]
pub struct SetupArgs {
    /// Example file to fill in, such as `.env.dev.example` (default: `.env.example`).
    #[arg(value_name = "EXAMPLE")]
    pub example: Option<PathBuf>,

    /// Set up this app of a monorepo: its name or its folder. Repeat for more apps.
    #[arg(long, value_name = "NAME", value_delimiter = ',', conflicts_with_all = ["example", "all"])]
    pub app: Vec<String>,

    /// Set up every app that has an example file.
    #[arg(long, conflicts_with = "example")]
    pub all: bool,

    /// File to write (default: the one the app loads, or EXAMPLE without `.example`).
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,

    /// Write every value that needs no answer, and list the ones that are still needed.
    #[arg(short, long)]
    pub yes: bool,

    /// Show what would be written and what is still needed, and change nothing.
    #[arg(long, conflicts_with = "yes")]
    pub dry_run: bool,

    /// Only these variables, also when they have a value. `*` matches any text (`STRIPE_*`).
    #[arg(long, value_name = "NAME", value_delimiter = ',')]
    pub only: Vec<String>,

    /// Take values from another env file on this machine. Repeat for more files.
    #[arg(long, value_name = "FILE")]
    pub from: Vec<PathBuf>,

    /// Check that the local databases and services in the file answer.
    #[arg(long)]
    pub check: bool,

    /// Team environment to take values from (default: development).
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    /// SSH key or envsift identity that opens team values.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,
}

/// Most apps named in the hint about the other ones.
const MAX_NAMED: usize = 3;

/// Runs `envsift setup`.
pub fn run(ctx: &Context, args: &SetupArgs) -> CommandResult {
    let Picked { jobs, more } = apps::pick(ctx, args)?;
    let mut reports = Vec::new();
    for job in &jobs {
        if jobs.len() > 1 {
            ctx.output.note("");
            let mut heading = Page::new();
            heading.line(strong(job.apps.join(", ")) + dim(format!("  {}", job.file())));
            ctx.output.aside(&heading);
        }
        let (report, stopped) = set_up(ctx, args, job)?;
        reports.push(report);
        if stopped {
            break;
        }
    }
    if !more.is_empty() {
        let names = more[..more.len().min(MAX_NAMED)].join(", ");
        let rest = more.len().saturating_sub(MAX_NAMED);
        let rest = (rest > 0).then(|| format!(" and {rest} more"));
        let what = format!("sets up {names}{} too", rest.unwrap_or_default());
        if let Some(command) = apps::all_command(ctx) {
            ctx.output.next_step(&command, &what);
        }
    }
    if ctx.output.is_json() {
        // The shape follows from the flags, not from what is in the repository.
        if args.all || args.app.len() > 1 || reports.len() > 1 {
            ctx.output.json(&json!({ "files": reports }))?;
        } else if let Some(report) = reports.first() {
            ctx.output.json(report)?;
        }
    }
    Ok(if reports.iter().any(SetupReport::has_problems) {
        ExitStatus::Findings
    } else {
        ExitStatus::Success
    })
}

/// Fills in one env file. Also returns whether the person stopped.
fn set_up(ctx: &Context, args: &SetupArgs, job: &Job) -> Result<(SetupReport, bool), CliError> {
    let plan = plan::collect(ctx, args, job)?;
    let to_do = plan.positions(|entry| matches!(entry.state, State::Ready(_) | State::Needed(_)));
    let interactive = !args.yes && !args.dry_run && prompt::interactive();
    if !args.yes && !args.dry_run && !interactive && !to_do.is_empty() {
        return Err(
            CliError::Usage("there is no terminal to ask questions in".into()).next_step(
                "pass `--yes` to write what needs no answer, or `--dry-run` to look first",
            ),
        );
    }
    for warning in &plan.warnings {
        ctx.output.warn(warning);
    }

    let mut session = Session::new(ctx, &plan);
    let has_blank = plan
        .entries
        .iter()
        .any(|entry| !matches!(entry.state, State::Set(_)));
    if !args.dry_run && has_blank && args.out.is_none() {
        // Whoever names an example file also picked the folder that it is in.
        let folder = plan.target.parent().unwrap_or(&plan.repository);
        let is_inside = is_inside(&plan.repository, &plan.target);
        let root: &Path = if is_inside { &plan.repository } else { folder };
        check_link(root, &plan.target, interactive)?;
    }
    if !args.dry_run {
        let name = relative(&plan.repository, &plan.target);
        if gitignore::is_tracked(&plan.repository, &name) {
            ctx.output.warn(&format!(
                "{} is tracked by git, so new values would be committed; write to another file \
                 with --out",
                plan.file
            ));
        }
        if interactive {
            let mut terminal = Terminal::new(ctx.output);
            session.run(&mut terminal, !args.only.is_empty())?;
        } else {
            session.write_ready()?;
        }
        if plan.target.is_file() {
            session.keep_out_of_git()?;
        }
    }

    let can_ask = interactive && !session.stopped && !session.filled.is_empty();
    let question = "Check that the databases and services on this machine answer?";
    let wants_check = args.check
        || (can_ask
            && probe::has_local(&plan)?
            && prompt::confirm(question, true).unwrap_or(false));
    let checks = if wants_check {
        let _spinner = Spinner::start(ctx.output, "Checking the services");
        Some(probe::check(&plan)?)
    } else {
        None
    };
    let report = SetupReport::new(&session, &plan, checks, args.dry_run);
    if !ctx.output.is_json() {
        ctx.output.page(&report.page(&plan, &session));
        report.print_notes(ctx.output, &plan, &session);
    }
    Ok((report, session.stopped))
}
