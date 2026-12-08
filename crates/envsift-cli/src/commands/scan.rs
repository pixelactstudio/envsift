//! `envsift scan`: static scan of every env var mention in code and config.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;

use clap::Args;
use envsift_core::envfiles::EnvFilesError;
use envsift_core::report::ReportError;
use envsift_core::scanner::{ScanError, ScanOptions, ScanResult, Usage, UsageContext, scan};
use serde::Serialize;

use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};

/// Arguments for `envsift scan`.
#[derive(Debug, Clone, Args)]
pub struct ScanArgs {
    /// List every usage under its variable.
    #[arg(long)]
    pub details: bool,
}

/// One variable in `--json` output.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScannedVariable<'a> {
    name: &'a str,
    contexts: Vec<UsageContext>,
    usages: Vec<&'a Usage>,
}

/// `--json` output.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanOutput<'a> {
    files_scanned: usize,
    variables: Vec<ScannedVariable<'a>>,
}

/// Runs `envsift scan`.
pub fn run(ctx: &Context, args: &ScanArgs) -> CommandResult {
    let result = scan(&ctx.root, &ScanOptions::default()).map_err(scan_error)?;
    let variables = group(&result);
    if ctx.output.is_json() {
        let output = ScanOutput {
            files_scanned: result.files_scanned,
            variables,
        };
        ctx.output.json(&output)?;
    } else {
        ctx.output.line(&render(&result, &variables, args.details));
    }
    Ok(ExitStatus::Success)
}

/// Usages grouped by variable, sorted by name.
fn group(result: &ScanResult) -> Vec<ScannedVariable<'_>> {
    let mut by_name: BTreeMap<&str, Vec<&Usage>> = BTreeMap::new();
    for usage in &result.usages {
        by_name.entry(&usage.variable).or_default().push(usage);
    }
    by_name
        .into_iter()
        .map(|(name, usages)| {
            let mut contexts: Vec<_> = usages.iter().map(|usage| usage.context).collect();
            contexts.sort_unstable();
            contexts.dedup();
            ScannedVariable {
                name,
                contexts,
                usages,
            }
        })
        .collect()
}

fn render(result: &ScanResult, variables: &[ScannedVariable<'_>], details: bool) -> String {
    let files = plural(result.files_scanned, "file");
    if variables.is_empty() {
        return format!("No env var mentions found in {files}.");
    }
    let rows: Vec<[String; 4]> = variables
        .iter()
        .map(|variable| {
            let contexts: Vec<&str> = variable
                .contexts
                .iter()
                .copied()
                .map(UsageContext::as_str)
                .collect();
            let first = variable.usages[0];
            [
                variable.name.to_owned(),
                variable.usages.len().to_string(),
                contexts.join(","),
                format!("{}:{}", first.file, first.line),
            ]
        })
        .collect();
    let header = [
        "VARIABLE".to_owned(),
        "USES".to_owned(),
        "CONTEXT".to_owned(),
        "FIRST SEEN".to_owned(),
    ];
    let mut lines = vec![header];
    lines.extend(rows);
    let mut text = columns(&lines);
    if details {
        for variable in variables {
            let _ = write!(text, "\n{}\n", variable.name);
            for usage in &variable.usages {
                let location = format!("{}:{}", usage.file, usage.line);
                let context = usage.context.as_str();
                let _ = writeln!(text, "  {location}  {context}  {}", usage.language);
            }
        }
    }
    let client = count_context(variables, UsageContext::Client);
    let server = count_context(variables, UsageContext::Server);
    let mentions = plural(result.usages.len(), "mention");
    let names = plural(variables.len(), "variable");
    let _ = write!(
        text,
        "\n{names}, {mentions} in {files} ({client} read on the client, {server} on the server)"
    );
    text
}

fn count_context(variables: &[ScannedVariable<'_>], context: UsageContext) -> usize {
    variables
        .iter()
        .filter(|variable| variable.contexts.contains(&context))
        .count()
}

/// `1 file`, `2 files`.
pub(crate) fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Left-aligned columns separated by two spaces, the last column unpadded.
pub(crate) fn columns<const N: usize>(rows: &[[String; N]]) -> String {
    let mut widths = [0; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut text = String::new();
    for row in rows {
        let mut line = String::new();
        for (index, cell) in row.iter().enumerate() {
            line.push_str(cell);
            if index + 1 < N {
                let padding = widths[index] - cell.chars().count() + 2;
                line.push_str(&" ".repeat(padding));
            }
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// A core error as a CLI error: a bad root is a usage error, the rest are runtime errors.
// Takes the error by value to serve as a `map_err` callback.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn scan_error(error: ScanError) -> CliError {
    match error {
        ScanError::NotADirectory(_) => CliError::Usage(error.to_string()),
    }
}

/// Env file errors as CLI errors.
// Takes the error by value to serve as a `map_err` callback.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn env_files_error(error: EnvFilesError) -> CliError {
    match error {
        EnvFilesError::NotADirectory(_) => CliError::Usage(error.to_string()),
    }
}

/// Report errors as CLI errors.
pub(crate) fn report_error(error: ReportError) -> CliError {
    match error {
        ReportError::EnvFiles(error) => env_files_error(error),
        ReportError::Scan(error) => scan_error(error),
        ReportError::Fingerprint(error) => {
            let source = io::Error::other(error);
            CliError::io("could not create a fingerprint salt", source)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pluralises() {
        assert_eq!(plural(1, "file"), "1 file");
        assert_eq!(plural(0, "file"), "0 files");
    }

    #[test]
    fn aligns_columns() {
        let rows = [
            ["A".to_owned(), "LONGER".to_owned()],
            ["value".to_owned(), String::new()],
        ];
        assert_eq!(columns(&rows), "A      LONGER\nvalue\n");
    }
}
