//! `envsift open`: decrypt a link or file sent with `envsift send`.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift open`.
#[derive(Debug, Clone, Args)]
pub struct OpenArgs {
    /// Link, `.envsift` file or `.age` file.
    #[arg(value_name = "LINK|FILE")]
    pub input: String,

    /// SSH key or envsift identity used to decrypt.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Print the decrypted text to stdout.
    #[arg(long, conflicts_with_all = ["write", "merge"])]
    pub print: bool,

    /// Write the decrypted text to FILE.
    #[arg(long, value_name = "FILE", conflicts_with = "merge")]
    pub write: Option<PathBuf>,

    /// Preview and merge the decrypted values into FILE.
    #[arg(long, value_name = "FILE")]
    pub merge: Option<PathBuf>,
}

/// Runs `envsift open`.
pub fn run(_ctx: &Context, _args: &OpenArgs) -> CommandResult {
    not_implemented("open")
}
