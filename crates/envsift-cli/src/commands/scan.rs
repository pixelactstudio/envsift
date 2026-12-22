//! `envsift scan`: static scan of every env var mention in code and config.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use clap::Args;
use envsift_core::envfiles::EnvFilesError;
use envsift_core::report::ReportError;
use envsift_core::scanner::{ScanError, ScanOptions, Usage, UsageContext, scan};
use serde::Serialize;

use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
pub(crate) use crate::ui::plural;
use crate::ui::{
    Callout, Column, Page, Spinner, Table, Text, Tone, dim, info, location, strong,
};

/// Arguments for `envsift scan`.
#[derive(Debug, Clone, Args)]
pub struct ScanArgs {
    /// List every usage under its variable.
    #[arg(long)]
    pub details: bool,
}

/// Every variable the project mentions. This is the `--json` output.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scan {
    /// How many files were read.
    pub files_scanned: usize,
    /// Variables sorted by name.
    pub variables: Vec<ScannedVariable>,
}

/// One variable and where it is mentioned.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedVariable {
    /// Variable name.
    pub name: String,
    /// Where the code that mentions it runs, without repeats.
    pub contexts: Vec<UsageContext>,
    /// Every mention, never empty.
    pub usages: Vec<Usage>,
}

/// Runs `envsift scan`.
pub fn run(ctx: &Context, args: &ScanArgs) -> CommandResult {
    let spinner = Spinner::start(ctx.output, "Reading the project");
    let scan = collect(&ctx.root)?;
    drop(spinner);
    if ctx.output.is_json() {
        ctx.output.json(&scan)?;
        return Ok(ExitStatus::Success);
    }
    ctx.output.page(&page(&scan, &ctx.root, args.details));
    let most_used = scan.variables.iter().max_by_key(|variable| variable.usages.len());
    if let Some(variable) = most_used {
        let command = format!("envsift why {}", variable.name);
        ctx.output.next_step(&command, "see where a value comes from");
    }
    Ok(ExitStatus::Success)
}

/// Scans the project under `root`.
pub fn collect(root: &Path) -> Result<Scan, CliError> {
    let result = scan(root, &ScanOptions::default()).map_err(scan_error)?;
    let mut by_name: BTreeMap<String, Vec<Usage>> = BTreeMap::new();
    for usage in result.usages {
        let usages = by_name.entry(usage.variable.clone()).or_default();
        usages.push(usage);
    }
    let variables = by_name.into_iter().map(|(name, usages)| {
        let mut contexts: Vec<_> = usages.iter().map(|usage| usage.context).collect();
        contexts.sort_unstable();
        contexts.dedup();
        ScannedVariable {
            name,
            contexts,
            usages,
        }
    });
    Ok(Scan {
        files_scanned: result.files_scanned,
        variables: variables.collect(),
    })
}

fn page(scan: &Scan, root: &Path, details: bool) -> Page {
    let mut page = Page::new();
    let files = plural(scan.files_scanned, "file");
    if scan.variables.is_empty() {
        let detail = format!(
            "Looked at {files}. Dependencies, build folders and ignored files are skipped."
        );
        page.add(Callout::new(Tone::Dim, "No env variables found").detail(detail));
        return page;
    }
    if details {
        for variable in &scan.variables {
            let uses = plural(variable.usages.len(), "use");
            page.section(&variable.name, &uses);
            page.add(usages(variable, root));
        }
        page.end_section();
    } else {
        page.add(overview(scan, root));
    }
    let mentions = scan.variables.iter().map(|variable| variable.usages.len());
    let mentions = plural(mentions.sum(), "mention");
    let client = count(scan, UsageContext::Client);
    let server = count(scan, UsageContext::Server);
    page.add(
        strong(plural(scan.variables.len(), "variable"))
            + format!(", {mentions} in {files}")
            + dim(format!(
                " · {client} read on the client, {server} on the server"
            )),
    );
    page
}

/// One row per variable.
fn overview(scan: &Scan, root: &Path) -> Table {
    let mut table = Table::new([
        Column::new("Variable"),
        Column::new("Where").optional(),
        Column::new("Uses").right().optional(),
        Column::new("First seen").path(),
    ]);
    for variable in &scan.variables {
        let contexts = variable.contexts.iter().copied().map(context);
        let first = &variable.usages[0];
        table.row([
            strong(&variable.name),
            Text::join(contexts, ", "),
            Text::from(variable.usages.len()),
            location(root, &first.file, first.line),
        ]);
    }
    table
}

/// One row per usage of a variable.
fn usages(variable: &ScannedVariable, root: &Path) -> Table {
    let mut table = Table::new([
        Column::new("").path(),
        Column::new(""),
        Column::new("").optional(),
    ]);
    for usage in &variable.usages {
        table.row([
            location(root, &usage.file, usage.line),
            context(usage.context),
            dim(&usage.language),
        ]);
    }
    table
}

/// Where code runs. Code on the client stands out: everyone can read what it reads.
fn context(context: UsageContext) -> Text {
    match context {
        UsageContext::Client => info(context.as_str()),
        UsageContext::Unknown => dim(context.as_str()),
        _ => Text::from(context.as_str()),
    }
}

fn count(scan: &Scan, context: UsageContext) -> usize {
    let variables = scan.variables.iter();
    variables
        .filter(|variable| variable.contexts.contains(&context))
        .count()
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

    fn usage(file: &str, line: usize, context: UsageContext) -> Usage {
        Usage {
            variable: "STRIPE_SECRET_KEY".to_owned(),
            file: file.to_owned(),
            line,
            language: "typescript".to_owned(),
            context,
        }
    }

    fn sample() -> Scan {
        let long = "packages/app-store/stripepayment/lib/server.ts";
        Scan {
            files_scanned: 2,
            variables: vec![ScannedVariable {
                name: "STRIPE_SECRET_KEY".to_owned(),
                contexts: vec![UsageContext::Server, UsageContext::Client],
                usages: vec![
                    usage(long, 31, UsageContext::Server),
                    usage("app/pay.tsx", 4, UsageContext::Client),
                ],
            }],
        }
    }

    fn lines(scan: &Scan, details: bool, width: usize) -> Vec<String> {
        let text = page(scan, Path::new("."), details).to_plain(width);
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn fits_the_table_into_the_terminal() {
        let summary = "1 variable, 2 mentions in 2 files · 1 read on the client, 1 on the server";
        assert_eq!(
            lines(&sample(), false, 80),
            [
                "Variable           Where           Uses  First seen",
                "STRIPE_SECRET_KEY  server, client     2  packages/…/lib/server.ts:31",
                "",
                summary,
            ]
        );
        assert_eq!(
            lines(&sample(), false, 60)[..2],
            [
                "Variable           Where           Uses  First seen",
                "STRIPE_SECRET_KEY  server, client     2  …/lib/server.ts:31",
            ]
        );
    }

    #[test]
    fn lists_usages_under_their_variable() {
        assert_eq!(
            lines(&sample(), true, 80)[..3],
            [
                "STRIPE_SECRET_KEY  2 uses",
                "  packages/app-store/stripepayment/lib/server.ts:31  server  typescript",
                "  app/pay.tsx:4                                      client  typescript",
            ]
        );
    }

    #[test]
    fn says_what_was_searched_when_nothing_is_found() {
        let empty = Scan {
            files_scanned: 0,
            variables: Vec::new(),
        };
        let text = lines(&empty, false, 120).join("\n");
        assert!(text.starts_with("┃ No env variables found\n┃ Looked at 0 files."));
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
