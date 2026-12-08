//! Human-readable trace summary.

use std::fmt::Write as _;

use envsift_core::trace::{CallerKind, CallerSummary, TraceSummary};

/// Names shown per list before "and N more".
const MAX_NAMES: usize = 8;

/// Shown when the hooks recorded nothing.
const NOTHING_RECORDED: &str = "No env access was recorded. envsift traces Node.js, Python \
                                and, on Linux, native programs.";

/// Renders the summary as lines of plain text.
pub fn render(summary: &TraceSummary, trace_file: &str) -> Vec<String> {
    let mut lines = Vec::new();
    if summary.events == 0 {
        lines.push(NOTHING_RECORDED.to_owned());
    } else {
        lines.push(headline(summary));
        loads(summary, &mut lines);
        reads(summary, &mut lines);
        listings_and_writes(summary, &mut lines);
        unexpected(summary, &mut lines);
        if !summary.unused.is_empty() {
            let names = names(&summary.unused);
            lines.push(format!("Defined in env files but never read: {names}"));
        }
    }
    if summary.skipped_lines > 0 {
        let skipped = summary.skipped_lines;
        lines.push(format!("Skipped {skipped} unreadable trace lines."));
    }
    lines.push(format!("Trace saved to {trace_file}."));
    lines.push(format!(
        "Add it to a report: envsift report --trace {trace_file}"
    ));
    lines
}

fn headline(summary: &TraceSummary) -> String {
    let runtimes: Vec<String> = summary
        .runtimes
        .iter()
        .map(|runtime| format!("{runtime:?}").to_ascii_lowercase())
        .collect();
    let processes = plural(summary.processes, "process", "processes");
    let variables = plural(distinct_reads(summary), "variable", "variables");
    let runtimes = runtimes.join(", ");
    format!("Traced {processes} ({runtimes}): {variables} read.")
}

fn distinct_reads(summary: &TraceSummary) -> usize {
    let mut seen: Vec<&str> = summary.reads.iter().map(|r| r.variable.as_str()).collect();
    seen.sort_unstable();
    seen.dedup();
    seen.len()
}

fn loads(summary: &TraceSummary, lines: &mut Vec<String>) {
    if summary.loads.is_empty() {
        return;
    }
    lines.push("Env files loaded:".to_owned());
    for load in &summary.loads {
        let file = &load.file;
        let loader = &load.loader;
        let variables = plural(load.variables, "variable", "variables");
        let mut line = format!("  {file} by {loader} ({variables}");
        if !load.overrides.is_empty() {
            let overrides = names(&load.overrides);
            let _ = write!(line, ", overrides {overrides}");
        }
        line.push(')');
        lines.push(line);
    }
}

fn reads(summary: &TraceSummary, lines: &mut Vec<String>) {
    if summary.callers.is_empty() {
        return;
    }
    lines.push("Reads:".to_owned());
    for caller in &summary.callers {
        let label = caller_label(caller);
        let count = plural(caller.variables.len(), "variable", "variables");
        let variables = names(&caller.variables);
        lines.push(format!("  {label}: {count}: {variables}"));
    }
}

fn caller_label(caller: &CallerSummary) -> String {
    let by = &caller.by;
    match caller.caller {
        CallerKind::App => "app".to_owned(),
        CallerKind::Package => format!("{by} (package)"),
        CallerKind::Runtime => format!("{by} (runtime)"),
        CallerKind::Program => format!("{by} (native)"),
    }
}

fn listings_and_writes(summary: &TraceSummary, lines: &mut Vec<String>) {
    if !summary.enumerations.is_empty() {
        let callers: Vec<String> = summary.enumerations.iter().map(|e| e.by.clone()).collect();
        let callers = names(&callers);
        lines.push(format!("Listed every variable: {callers}"));
    }
    if !summary.writes.is_empty() {
        let changed: Vec<String> = summary
            .writes
            .iter()
            .map(|write| format!("{} by {}", write.variable, write.by))
            .collect();
        let changed = names(&changed);
        lines.push(format!("Set or deleted: {changed}"));
    }
}

fn unexpected(summary: &TraceSummary, lines: &mut Vec<String>) {
    if summary.unexpected_reads.is_empty() {
        return;
    }
    lines.push("! Secret-looking variables read by packages:".to_owned());
    for read in &summary.unexpected_reads {
        let variable = &read.variable;
        let by = &read.by;
        lines.push(format!("  {variable} by {by}"));
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    let word = if count == 1 { one } else { many };
    format!("{count} {word}")
}

fn names(list: &[String]) -> String {
    let shown = &list[..list.len().min(MAX_NAMES)];
    let mut text = shown.join(", ");
    if list.len() > MAX_NAMES {
        let more = list.len() - MAX_NAMES;
        let _ = write!(text, " and {more} more");
    }
    text
}

#[cfg(test)]
mod tests {
    use envsift_core::trace::{TraceEvent, summarize};

    use super::*;

    fn event(line: &str) -> TraceEvent {
        serde_json::from_str(line).unwrap()
    }

    #[test]
    fn renders_a_summary() {
        let events = [
            event(r#"{"t":"read","var":"PORT","by":"app","runtime":"node"}"#),
            event(r#"{"t":"read","var":"API_TOKEN","by":"fake-pkg","runtime":"node"}"#),
            event(r#"{"t":"load","by":"dotenv","file":".env","keys":["PORT"],"runtime":"node"}"#),
            event(r#"{"t":"enumerate","by":"dotenv","runtime":"node"}"#),
            event(r#"{"t":"set","var":"FOO","by":"app","runtime":"python","pid":2}"#),
        ];
        let summary = summarize(&events, ["PORT", "UNUSED"], None);
        let text = render(&summary, "trace.jsonl").join("\n");
        assert!(text.contains("Traced 2 processes (node, python): 2 variables read."));
        assert!(text.contains("  .env by dotenv (1 variable)"));
        assert!(text.contains("  app: 1 variable: PORT"));
        assert!(text.contains("  fake-pkg (package): 1 variable: API_TOKEN"));
        assert!(text.contains("Listed every variable: dotenv"));
        assert!(text.contains("Set or deleted: FOO by app"));
        assert!(text.contains("  API_TOKEN by fake-pkg"));
        assert!(text.contains("never read: UNUSED"));
        assert!(text.contains("envsift report --trace trace.jsonl"));
    }

    #[test]
    fn renders_an_empty_trace() {
        let text = render(&TraceSummary::default(), "t.jsonl");
        assert_eq!(text[0], NOTHING_RECORDED);
    }

    #[test]
    fn shortens_long_lists() {
        let list: Vec<String> = (0..10).map(|n| format!("V{n}")).collect();
        assert_eq!(names(&list), "V0, V1, V2, V3, V4, V5, V6, V7 and 2 more");
        assert_eq!(plural(1, "file", "files"), "1 file");
    }
}
