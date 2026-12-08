//! Static scanner types: where env vars are mentioned in code and config.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where a usage runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageContext {
    Server,
    Client,
    Build,
    Config,
    Unknown,
}

/// One mention of an env var.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Variable name.
    pub variable: String,
    /// File relative to the project root.
    pub file: PathBuf,
    /// 1-based line.
    pub line: usize,
    /// Language or file kind, for example `typescript` or `dockerfile`.
    pub language: String,
    /// Where the code runs.
    pub context: UsageContext,
}

/// Files larger than this are skipped by the scanner.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
