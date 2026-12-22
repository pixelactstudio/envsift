//! The report as a short page: the score, what it lost points for, and the apps.

use envsift_core::findings::Finding;
use envsift_core::report::{AppSummary, Report, Setup};
use envsift_core::rules::Severity;

use crate::commands::exposed::not_checked;
use crate::commands::scan::not_read;
use crate::ui::{
    self, Callout, Column, Page, Table, Text, Tone, dim, good, marked, more, plural, strong, warn,
};

/// Findings without a command that are written out.
const FINDINGS: usize = 6;

/// Env files named for each app.
const LOADED: usize = 2;

/// The page for a report.
pub fn page(report: &Report) -> Page {
    let mut page = Page::new();
    let score = &report.score;
    let grade = strong(format!("  {}", score.grade.as_str()));
    page.line(strong("Score  ") + ui::score(score.value) + grade);
    let variables = plural(report.variables.len(), "variable");
    let files = plural(report.env_files.len(), "env file");
    let name = &report.project.name;
    page.line(dim(format!("{name} · {variables} · {files}")));
    if report.setup == Some(Setup::NotSetUp) {
        page.add(not_set_up(report));
    }
    let machine = report.machine.as_ref();
    let not_checked = machine.and_then(|machine| not_checked(machine.skipped?));
    if score.losses.is_empty() && not_checked.is_some() {
        page.line("Nothing to complain about in what could be read.");
    } else if score.losses.is_empty() {
        page.line(good("Nothing to complain about."));
    } else {
        page.section("Lost points", "");
        page.add(losses(report));
        page.end_section();
    }
    add_manual_work(report, &mut page);
    if report.apps.len() > 1 {
        let count = report.apps.iter().filter(|app| app.is_app).count();
        let note = match report.apps.len() - count {
            0 => plural(count, "app"),
            others => format!(
                "{}, {}",
                plural(count, "app"),
                plural(others, "other package")
            ),
        };
        page.section("Apps", &note);
        page.add(apps(&report.apps));
        page.end_section();
    }
    if !report.unreadable.is_empty() {
        page.add(not_read(&report.unreadable));
    }
    if let Some(line) = not_checked {
        let title = " This machine was not searched completely. ";
        page.line(ui::mark(Tone::Warn) + title + line);
    }
    if let Some(ignored) = machine.and_then(|machine| machine.ignored) {
        let secrets = plural(ignored, "ignored secret");
        page.line(dim(format!("Left out of the machine search: {secrets}.")));
    }
    page
}

/// A fresh clone: the score is about what is in the repository.
fn not_set_up(report: &Report) -> Callout {
    let callout = Callout::new(Tone::Info, "Not set up yet");
    let has_template = report.env_files.iter().any(|file| file.example);
    if has_template {
        let detail = "No app has its env file yet, so the report cannot say what is missing.";
        let step = "makes one and asks for what the code needs";
        callout.detail(detail).next_step("envsift setup", step)
    } else {
        let detail = "There is no env file, and no example file that says what to set.";
        let step = "writes the example file";
        let command = "envsift fix --only example";
        callout.detail(detail).next_step(command, step)
    }
}

/// One row per kind of problem, with the command that solves it.
fn losses(report: &Report) -> Table {
    let mut table = Table::new([
        Column::new("Problem"),
        Column::new("Points").right(),
        Column::new("Fix it with"),
    ]);
    for loss in &report.score.losses {
        let points = format!("-{}", loss.points);
        let points = match loss.severity {
            Severity::Critical | Severity::High => ui::bad(points),
            _ => warn(points),
        };
        let command = match &loss.command {
            Some(command) => Text::from(command),
            None => dim("see below"),
        };
        table.row([Text::from(&loss.title), points, command]);
    }
    table
}

/// Findings that cost points and that no command solves.
fn add_manual_work(report: &Report, page: &mut Page) {
    let losses = report.score.losses.iter();
    let manual = losses.filter(|loss| loss.command.is_none());
    let ids: Vec<&String> = manual.flat_map(|loss| &loss.findings).collect();
    let findings = report.findings.iter();
    let findings: Vec<&Finding> = findings.filter(|it| ids.contains(&&it.id)).collect();
    if findings.is_empty() {
        return;
    }
    page.section("Only you can fix", "");
    for finding in findings.iter().take(FINDINGS) {
        let tone = if finding.severity <= Severity::High {
            Tone::Bad
        } else {
            Tone::Warn
        };
        page.line(ui::mark(tone) + " " + Text::from(&finding.title));
        if let Some(fix) = &finding.fix {
            page.line(Text::from("  ") + marked(fix));
        }
        if let Some(command) = &finding.command {
            page.line(Text::from("  ") + ui::next_step(command, ""));
        }
    }
    let left = findings.len().saturating_sub(FINDINGS);
    if left > 0 {
        page.line(more(left, "in the report"));
    }
    page.end_section();
}

fn apps(apps: &[AppSummary]) -> Table {
    let mut table = Table::new([
        Column::new("App"),
        Column::new("Score").right(),
        Column::new("Variables").right().optional(),
        Column::new("Without a value").right(),
        Column::new("Loads").path().optional(),
    ]);
    for app in apps {
        let is_waiting = app.setup == Setup::NotSetUp;
        let files = if is_waiting {
            dim("no env file yet")
        } else {
            let files = app.env_files.iter().take(LOADED).map(Text::from);
            let shown = Text::join(files, ", ");
            match app.env_files.len().saturating_sub(LOADED) {
                0 => shown,
                left => shown + dim(format!(" +{left}")),
            }
        };
        let without_value = match app.without_value {
            0 => dim("-"),
            _ if is_waiting => dim("all of them"),
            count => Text::from(count),
        };
        let name = if app.app == "." { &app.name } else { &app.app };
        let grade = app.score.grade.as_str();
        table.row([
            strong(name),
            Text::from(format!("{} {grade}", app.score.value)),
            Text::from(app.variables),
            without_value,
            files,
        ]);
    }
    table
}

#[cfg(test)]
mod tests {
    use envsift_core::findings::{FindingKind, Totals, score};
    use envsift_core::inventory::Inventory;
    use envsift_core::report::{Machine, ReportBuilder, Skipped};

    use super::*;

    fn report() -> Report {
        let dir = tempfile::tempdir().unwrap();
        let inventory = Inventory::read(dir.path()).unwrap();
        let mut report = ReportBuilder::new(&inventory).build().unwrap();
        "acme".clone_into(&mut report.project.name);
        report
    }

    #[test]
    fn says_what_the_points_were_lost_for() {
        let mut report = report();
        let kind = FindingKind::CommittedEnvFile;
        let title = ".env is in git with 2 secrets".to_owned();
        let committed = Finding::new(kind, Severity::Critical, title, String::new());
        let committed = committed.file(".env").command("envsift fix --only git");
        let title = "API_TOKEN is a secret with a public prefix".to_owned();
        let kind = FindingKind::PublicSecret;
        let public = Finding::new(kind, Severity::High, title, String::new());
        report.findings = vec![committed, public.fix("Drop `NEXT_PUBLIC_`.")];
        report.score = score(&report.findings, Totals::default());
        let text = page(&report).to_plain(80);
        let expected = "\
Score  █████████░░░░░░░░░░░ 45/100  F
acme · 0 variables · 0 env files

Lost points
  Problem                         Points  Fix it with
  1 env file with secrets in git     -40  envsift fix --only git
  1 secret with a public prefix      -15  see below

Only you can fix
  ✗ API_TOKEN is a secret with a public prefix
    Drop `NEXT_PUBLIC_`.";
        assert_eq!(text.trim_end(), expected);
    }

    #[test]
    fn a_search_with_gaps_is_not_clean() {
        let mut report = report();
        let mut skipped = Skipped::default();
        let shown = |report: &mut Report, skipped| {
            let findings = Vec::new();
            report.machine = Some(Machine {
                findings,
                skipped,
                ignored: None,
            });
            page(report).to_plain(100)
        };
        for skipped in [None, Some(skipped)] {
            let text = shown(&mut report, skipped);
            assert!(text.contains("Nothing to complain about."), "{text}");
            assert!(!text.contains("Not checked"), "{text}");
        }
        skipped.too_large = 1;
        let text = shown(&mut report, Some(skipped));
        assert!(!text.contains("Nothing to complain about."), "{text}");
        let left = "Not checked: 1 file over the size limit.";
        assert!(text.contains(left), "{text}");

        let machine = Machine {
            ignored: Some(2),
            ..Machine::default()
        };
        report.machine = Some(machine);
        let text = page(&report).to_plain(100);
        let left = "Left out of the machine search: 2 ignored secrets.";
        assert!(text.contains(left), "{text}");
    }

    #[test]
    fn a_fresh_clone_has_a_next_step() {
        let mut report = report();
        report.setup = Some(Setup::NotSetUp);
        let text = page(&report).to_plain(80);
        assert!(text.contains("Not set up yet"), "{text}");
        assert!(text.contains("envsift fix --only example"), "{text}");
    }
}
