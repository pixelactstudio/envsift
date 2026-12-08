//! The secret broker: agents use env values without reading them.
//!
//! - [`values`]: values from team mode or the project's `.env*` files.
//! - [`policy`] and [`grants`]: which environments agents may use, and time-limited grants.
//! - [`process`]: child processes whose output goes through the scrubber.
//! - [`audit`]: the JSONL log of agent runs (names only).
//! - [`mcp`]: the MCP server behind `envsift mcp`.
//! - [`setup`], [`json`] and [`diff`]: the files `envsift agent init` writes, and their preview.

pub mod audit;
pub mod diff;
pub mod grants;
pub mod json;
pub mod mcp;
pub mod policy;
pub mod process;
pub mod setup;
pub mod values;

use crate::commands::Context;

/// Appends an entry to the audit log. A log that cannot be written is reported on stderr but
/// does not fail the command.
pub fn log_run(ctx: &Context, entry: &audit::Entry) {
    if let Err(error) = audit::append(&ctx.paths.state, entry) {
        ctx.output
            .warn(&format!("could not write the agent log: {error}"));
    }
}
