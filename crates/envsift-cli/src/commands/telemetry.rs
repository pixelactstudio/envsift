//! `envsift telemetry`: show or change anonymous usage telemetry.

use clap::{Args, Subcommand};
use serde::Serialize;

use crate::config::process_env;
use crate::error::{CliError, ExitStatus};
use crate::telemetry::{self, Decision, Endpoint, State};

use super::{CommandResult, Context};

/// Arguments for `envsift telemetry`.
#[derive(Debug, Clone, Args)]
pub struct TelemetryArgs {
    #[command(subcommand)]
    pub command: TelemetryCommand,
}

/// `envsift telemetry` subcommands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum TelemetryCommand {
    /// Send anonymous usage stats.
    Enable,
    /// Stop sending usage stats.
    Disable,
    /// Show whether usage stats are sent, and why.
    Status,
}

impl TelemetryCommand {
    /// Full command name, for example `telemetry status`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Enable => "telemetry enable",
            Self::Disable => "telemetry disable",
            Self::Status => "telemetry status",
        }
    }
}

/// Runs `envsift telemetry`.
pub fn run(ctx: &Context, args: &TelemetryArgs) -> CommandResult {
    match args.command {
        TelemetryCommand::Enable => save_preference(ctx, true),
        TelemetryCommand::Disable => save_preference(ctx, false),
        TelemetryCommand::Status => status(ctx),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusReport {
    enabled: bool,
    preference: &'static str,
    reason: Option<&'static str>,
    install_id: Option<String>,
    config_file: String,
}

fn preference_name(enabled: bool) -> &'static str {
    if enabled { "enabled" } else { "disabled" }
}

const ENABLED_MESSAGE: &str = "Telemetry enabled. Thanks for helping improve envsift.";
const DISABLED_MESSAGE: &str = "Telemetry disabled. envsift will not send usage stats.";

fn save_preference(ctx: &Context, enabled: bool) -> CommandResult {
    let config_dir = &ctx.paths.config;
    let saved = telemetry::read_state(config_dir);
    let mut state = saved.unwrap_or_else(State::generate);
    state.enabled = enabled;
    if let Err(source) = telemetry::write_state(config_dir, &state) {
        return Err(CliError::io("could not save telemetry settings", source));
    }

    if ctx.output.is_json() {
        let value = serde_json::json!({ "preference": preference_name(enabled) });
        ctx.output.json(&value)?;
    } else if enabled {
        ctx.output.success(ENABLED_MESSAGE);
    } else {
        ctx.output.success(DISABLED_MESSAGE);
    }
    Ok(ExitStatus::Success)
}

fn status(ctx: &Context) -> CommandResult {
    let config_dir = &ctx.paths.config;
    let state = telemetry::read_state(config_dir);
    let env = telemetry::env_opt_out(&process_env);
    let decision = telemetry::decide(Endpoint::built_in().key, env, state.as_ref());
    let reason = match decision {
        Decision::Enabled => None,
        Decision::Disabled(reason) => Some(reason),
    };
    let report = StatusReport {
        enabled: reason.is_none(),
        preference: preference_name(state.as_ref().is_none_or(|state| state.enabled)),
        reason: reason.map(telemetry::DisabledReason::code),
        install_id: state.map(|state| state.install_id),
        config_file: telemetry::state_path(config_dir).display().to_string(),
    };

    if ctx.output.is_json() {
        ctx.output.json(&report)?;
        return Ok(ExitStatus::Success);
    }
    let summary = match reason {
        None => "enabled".to_owned(),
        Some(reason) => format!("disabled ({})", reason.describe()),
    };
    let lines = [
        format!("Telemetry: {summary}"),
        format!("Saved preference: {}", report.preference),
        format!("Settings file: {}", report.config_file),
    ];
    for line in &lines {
        ctx.output.line(line);
    }
    Ok(ExitStatus::Success)
}
