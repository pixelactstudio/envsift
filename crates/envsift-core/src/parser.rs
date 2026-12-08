//! `.env` parser types.
//!
//! The parser mirrors the TypeScript engine in `packages/core` (quotes, multiline values,
//! `export` prefixes, comments, duplicates and `${VAR}` references). Both implementations must
//! pass the shared cases in `fixtures/env`.

use serde::{Deserialize, Serialize};

/// One `KEY=value` assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Variable name.
    pub key: String,
    /// Decoded value.
    pub value: String,
    /// 1-based line where the assignment starts.
    pub line: usize,
}

/// How serious a parser issue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The line is not a valid assignment.
    Error,
    /// The line is valid but probably not what the author meant.
    Warning,
}

/// A problem found while parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// How serious the issue is.
    pub severity: Severity,
    /// 1-based line of the issue.
    pub line: usize,
    /// Variable name, when the line has a valid one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Human readable explanation.
    pub message: String,
}

/// Result of parsing one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    /// Assignments in file order, duplicates included.
    pub entries: Vec<Entry>,
    /// Problems in the order they were found.
    pub issues: Vec<Issue>,
    /// Keys assigned more than once, in first-seen order.
    pub duplicate_keys: Vec<String>,
}
