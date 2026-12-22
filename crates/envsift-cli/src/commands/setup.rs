//! `envsift setup`: fill in `.env` from `.env.example`.
//!
//! The example file and the code say which variables the app needs. Values that are known (the
//! example's defaults, team mode, compose services, random secrets) are written after one
//! question, a person is only asked for what is left, and every answer is saved right away. The
//! rest is optional and offered by group. Values are never printed.
//!
//! [`plan`] decides, [`session`] asks and saves, [`ask`] is the terminal, [`print`] the output
//! and [`probe`] the `--check` flag.

mod ask;
mod plan;
mod print;
mod probe;
mod session;
mod template;

use std::path::PathBuf;

use clap::Args;

use self::ask::Terminal;
use self::plan::State;
use self::print::SetupReport;
use self::session::Session;
pub(crate) use self::plan::random_for;
pub use self::template::{EXAMPLE_FILES, read_schema};
use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::share::gitignore;
use crate::ui::{Spinner, prompt};

/// Arguments for `envsift setup`.
#[derive(Debug, Clone, Default, Args)]
pub struct SetupArgs {
    /// Example file to fill in, such as `.env.dev.example` (default: `.env.example`).
    #[arg(value_name = "EXAMPLE")]
    pub example: Option<PathBuf>,

    /// File to write (default: `.env`, or the name of EXAMPLE without `.example`).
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

/// Runs `envsift setup`.
pub fn run(ctx: &Context, args: &SetupArgs) -> CommandResult {
    let plan = plan::collect(ctx, args)?;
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
    if !args.dry_run {
        if gitignore::is_tracked(&ctx.root, &plan.file) {
            ctx.output.warn(&format!(
                "{} is tracked by git, so new values would be committed; write to another file \
                 with --out .env.local",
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

    let checks = if args.check {
        let _spinner = Spinner::start(ctx.output, "Checking the services");
        Some(probe::check(&plan)?)
    } else {
        None
    };
    let report = SetupReport::new(&session, &plan, checks, args.dry_run);
    if ctx.output.is_json() {
        ctx.output.json(&report)?;
    } else {
        ctx.output.page(&report.page(&plan, &session));
        report.print_notes(ctx.output, &plan, &session);
    }
    Ok(if report.has_problems() {
        ExitStatus::Findings
    } else {
        ExitStatus::Success
    })
}
