//! `envsift send`: encrypt an env file to GitHub users' SSH keys.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift send`.
#[derive(Debug, Clone, Args)]
pub struct SendArgs {
    /// File to send, or `-` for stdin (default: `.env`).
    #[arg(value_name = "FILE|-")]
    pub input: Option<String>,

    /// GitHub username of a recipient. Repeat for more recipients.
    #[arg(long = "to", value_name = "USER", required = true)]
    pub recipients: Vec<String>,

    /// Sign the payload with your SSH key.
    #[arg(long)]
    pub sign: bool,

    /// SSH key used for `--sign` (default: ~/.ssh/id_ed25519).
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Write the encrypted payload to FILE.
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,

    /// Print the link even when writing a file.
    #[arg(long)]
    pub print_link: bool,
}

/// Runs `envsift send`.
pub fn run(_ctx: &Context, _args: &SendArgs) -> CommandResult {
    not_implemented("send")
}
