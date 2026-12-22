//! The GitHub-flavored markdown `check` posts, and the annotations it prints in GitHub Actions.
//! Names only, never values.

use std::fmt::Write as _;

use super::{CheckOutcome, TURBO};
use crate::ui::plural;

/// Marks the sticky pull request comment, so that later runs update it. Checks of one app have a
/// marker of their own and leave the comments of other apps alone.
pub fn marker(app: Option<&str>) -> String {
    match app {
        // `--` would end the HTML comment early.
        Some(app) => format!("<!-- envsift-check:{} -->", app.replace("--", "- -")),
        None => "<!-- envsift-check -->".to_owned(),
    }
}

/// Annotations that GitHub shows next to the changed lines.
pub fn annotations(outcome: &CheckOutcome) -> Vec<String> {
    let mut lines = Vec::new();
    for variable in outcome.missing() {
        let example = variable.example.as_ref().unwrap_or(&outcome.example);
        let message = format!("{} is not in {example}", variable.name);
        let title = "Undocumented variable";
        let (file, line) = (&variable.file, variable.line);
        lines.push(annotation("error", file, line, title, &message));
    }
    for variable in outcome.not_in_turbo() {
        let message = format!("turbo.json does not list {}", variable.name);
        let (file, line) = (&variable.file, variable.line);
        lines.push(annotation("warning", file, line, "Turborepo", &message));
    }
    for stale in &outcome.stale {
        let message = format!("Nothing reads {} any more", stale.name);
        let (file, line) = (&stale.place.file, stale.place.line);
        lines.push(annotation("warning", file, line, "Unused name", &message));
    }
    lines
}

/// A workflow command. File names come from the pull request, so they are encoded.
fn annotation(level: &str, file: &str, line: usize, title: &str, message: &str) -> String {
    let encode = |text: &str| {
        let text = text.replace('%', "%25");
        text.replace('\r', "%0D").replace('\n', "%0A")
    };
    let file = encode(file).replace(':', "%3A").replace(',', "%2C");
    let message = encode(message);
    format!("::{level} file={file},line={line},title={title}::{message}")
}

fn code_list(names: &[String]) -> String {
    if names.is_empty() {
        return "-".to_owned();
    }
    let names = names.iter().map(|name| code(name));
    names.collect::<Vec<_>>().join(", ")
}

/// Text as code, for a table cell. File names come from the pull request, so nothing in them may
/// end the code or the cell.
fn code(text: &str) -> String {
    let text = text.replace('`', "'").replace(['\n', '\r'], " ");
    format!("`{}`", cell(&text))
}

/// Escapes text for a table cell.
fn cell(text: &str) -> String {
    text.replace('|', "\\|")
}

/// Renders the comment body.
pub fn render(outcome: &CheckOutcome) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "{}", marker(outcome.app.as_deref()));
    let _ = match &outcome.app {
        Some(app) => writeln!(text, "## EnvSift check: {}\n", code(app)),
        None => writeln!(text, "## EnvSift check\n"),
    };
    render_variables(&mut text, outcome);
    render_turbo(&mut text, outcome);
    render_stale(&mut text, outcome);
    render_drift(&mut text, outcome);
    for file in &outcome.unreadable {
        let (name, reason) = (code(&file.file), cell(&file.reason));
        let _ = writeln!(
            text,
            "\n! {name} could not be read ({reason}), so variables in it are missing."
        );
    }
    let files = plural(outcome.changed_files, "file");
    let _ = writeln!(
        text,
        "\n<sub>Compared {files} with `{}`. Names only, no values. \
         [EnvSift](https://envsift.damnlabs.com)</sub>",
        outcome.base
    );
    text
}

fn render_variables(text: &mut String, outcome: &CheckOutcome) {
    let missing = outcome.missing();
    let others = outcome.variables.iter();
    let others = others.filter(|it| it.documented || it.optional);
    let others: Vec<String> = others.map(|variable| variable.name.clone()).collect();
    if missing.is_empty() {
        let _ = writeln!(text, "✓ No new variable is missing in an example file.");
    } else {
        let title = match missing.len() {
            1 => "✗ 1 new variable is in no example file:".to_owned(),
            count => format!("✗ {count} new variables are in no example file:"),
        };
        let _ = writeln!(text, "{title}\n");
        let _ = writeln!(text, "| Variable | Add to | First use | Runs on |");
        let _ = writeln!(text, "| --- | --- | --- | --- |");
        for variable in &missing {
            let example = variable.example.as_ref().unwrap_or(&outcome.example);
            let place = format!("{}:{}", variable.file, variable.line);
            let needed = if variable.required {
                ", needed to start"
            } else {
                ""
            };
            let _ = writeln!(
                text,
                "| {} | {} | {} | {}{needed} |",
                code(&variable.name),
                code(example),
                code(&place),
                variable.context
            );
        }
        let _ = writeln!(
            text,
            "\nAdd them with a safe placeholder, so that the next person knows to set them."
        );
    }
    if !others.is_empty() {
        let _ = writeln!(
            text,
            "\n<details><summary>New variables already documented, or optional ({})\
             </summary>\n\n{}\n\n\
             </details>",
            others.len(),
            code_list(&others)
        );
    }
}

fn render_turbo(text: &mut String, outcome: &CheckOutcome) {
    let variables = outcome.not_in_turbo();
    if variables.is_empty() {
        return;
    }
    let _ = writeln!(
        text,
        "\n! `turbo.json` does not list these new variables. {TURBO}\n"
    );
    for variable in variables {
        let apps = code_list(&variable.not_in_turbo);
        let _ = writeln!(text, "- {}, read by {apps}", code(&variable.name));
    }
}

fn render_stale(text: &mut String, outcome: &CheckOutcome) {
    if outcome.stale.is_empty() {
        return;
    }
    let _ = writeln!(
        text,
        "\n! Nothing reads these names in example files any more. Remove them if nothing outside \
         the project needs them:\n"
    );
    for stale in &outcome.stale {
        let place = format!("{}:{}", stale.place.file, stale.place.line);
        let _ = writeln!(text, "- {} in {}", code(&stale.name), code(&place));
    }
}

fn render_drift(text: &mut String, outcome: &CheckOutcome) {
    if outcome.drift.is_empty() && outcome.drift_errors.is_empty() {
        return;
    }
    let _ = writeln!(text, "\n### Platforms\n");
    if !outcome.drift.is_empty() {
        let _ = writeln!(
            text,
            "| Platform | Missing on platform | Only on platform |"
        );
        let _ = writeln!(text, "| --- | --- | --- |");
        for drift in &outcome.drift {
            let label = if drift.has_drift() {
                format!("✗ {}", drift.label())
            } else {
                format!("✓ {}", drift.label())
            };
            let _ = writeln!(
                text,
                "| {} | {} | {} |",
                cell(&label),
                code_list(&drift.missing),
                code_list(&drift.extra)
            );
        }
    }
    for error in &outcome.drift_errors {
        let _ = writeln!(text, "\n! {}", cell(error));
    }
    for note in &outcome.drift_notes {
        let _ = writeln!(text, "\nNote: {}", cell(note));
    }
}

#[cfg(test)]
mod tests {
    use envsift_core::inventory::Place;
    use envsift_core::scanner::Unreadable;

    use super::super::{NewVariable, StaleName};
    use super::*;
    use crate::commands::drift::Drift;

    fn variable(name: &str, documented: bool) -> NewVariable {
        NewVariable {
            name: name.to_owned(),
            file: "src/pay.ts".to_owned(),
            line: 12,
            context: "server",
            apps: vec![".".to_owned()],
            documented,
            optional: false,
            example: Some(".env.example".to_owned()),
            required: false,
            not_in_turbo: vec![],
        }
    }

    fn outcome(variables: Vec<NewVariable>) -> CheckOutcome {
        CheckOutcome {
            base: "abc1234".into(),
            example: ".env.example".into(),
            changed_files: 3,
            variables,
            ..CheckOutcome::default()
        }
    }

    #[test]
    fn renders_a_passing_check() {
        let text = render(&outcome(vec![variable("PORT", true)]));
        assert_eq!(
            text,
            "<!-- envsift-check -->\n## EnvSift check\n\n\
             ✓ No new variable is missing in an example file.\n\n\
             <details><summary>New variables already documented, or optional (1)</summary>\
             \n\n`PORT`\n\n\
             </details>\n\n\
             <sub>Compared 3 files with `abc1234`. Names only, no values. \
             [EnvSift](https://envsift.damnlabs.com)</sub>\n"
        );
        assert!(outcome(vec![]).passed());
    }

    #[test]
    fn renders_missing_variables_and_drift() {
        let mut result = outcome(vec![variable("STRIPE_KEY", false), variable("PORT", true)]);
        result.variables[0].example = Some("apps/api/.env.example".into());
        result.variables[0].required = true;
        result.drift.push(Drift {
            provider: "vercel",
            target: "shop".into(),
            environment: Some("production".into()),
            names: 2,
            missing: vec!["STRIPE_KEY".into()],
            app: ".".into(),
            ..Drift::default()
        });
        result.drift_errors.push("fly: set FLY_API_TOKEN".into());
        assert!(!result.passed());
        let text = render(&result);
        assert!(text.starts_with("<!-- envsift-check -->\n"));
        assert!(text.contains("✗ 1 new variable is in no example file:"));
        let row = "| `STRIPE_KEY` | `apps/api/.env.example` | `src/pay.ts:12` | server, needed \
                   to start |";
        assert!(text.contains(row), "{text}");
        assert!(text.contains("| ✗ vercel (production) | `STRIPE_KEY` | - |"));
        assert!(text.contains("\n! fly: set FLY_API_TOKEN\n"));
        assert!(text.contains("already documented, or optional (1)"));
    }

    #[test]
    fn a_platform_without_an_answer_does_not_fail_the_check() {
        let mut result = outcome(vec![]);
        result.drift.push(Drift {
            provider: "vercel",
            app: ".".into(),
            ..Drift::default()
        });
        result.drift_errors.push("fly: HTTP 500".into());
        let note = "Vercel has no variables for preview, so nothing is compared there";
        result.drift_notes.push(note.into());
        assert!(result.passed());
        let text = render(&result);
        assert!(text.contains("\n! fly: HTTP 500\n"), "{text}");
        assert!(text.contains(&format!("\nNote: {note}\n")), "{text}");
    }

    #[test]
    fn warns_about_turbo_and_unreadable_files() {
        let mut result = outcome(vec![variable("API_KEY", true)]);
        result.variables[0].not_in_turbo = vec!["apps/api".into(), "apps/web".into()];
        result.unreadable.push(Unreadable {
            file: "src/data.js".into(),
            reason: "larger than 1024 KB".into(),
        });
        assert!(result.passed());
        let text = render(&result);
        let line = "- `API_KEY`, read by `apps/api`, `apps/web`\n";
        assert!(text.contains(line), "{text}");
        let line = "\n! `src/data.js` could not be read (larger than 1024 KB)";
        assert!(text.contains(line), "{text}");
        let expected = "::warning file=src/pay.ts,line=12,title=Turborepo::\
                        turbo.json does not list API_KEY";
        assert_eq!(annotations(&result), [expected]);
    }

    #[test]
    fn stale_names_do_not_fail_the_check() {
        let mut result = outcome(vec![]);
        result.stale.push(StaleName {
            name: "OLD_KEY".into(),
            place: Place {
                file: ".env.example".into(),
                line: 4,
            },
        });
        assert!(result.passed());
        let text = render(&result);
        assert!(text.contains("- `OLD_KEY` in `.env.example:4`"), "{text}");
        let expected = "::warning file=.env.example,line=4,title=Unused name::\
                        Nothing reads OLD_KEY any more";
        assert_eq!(annotations(&result), [expected]);
    }

    #[test]
    fn each_app_has_its_own_comment() {
        assert_eq!(marker(None), "<!-- envsift-check -->");
        let web = marker(Some("apps/web"));
        assert_eq!(web, "<!-- envsift-check:apps/web -->");
        assert!(!web.contains(&marker(None)));
        let mut result = outcome(vec![]);
        result.app = Some("apps/web".into());
        let text = render(&result);
        assert!(text.starts_with(&web));
        assert!(text.contains("## EnvSift check: `apps/web`\n"), "{text}");
    }

    #[test]
    fn file_names_cannot_add_markup_or_commands() {
        let mut result = outcome(vec![variable("KEY", false)]);
        result.variables[0].file = "a`|[x](y)\n::notice::,b.ts".into();
        let text = render(&result);
        assert!(text.contains(r"`a'\|[x](y) ::notice::,b.ts:12`"), "{text}");
        let expected = "::error file=a`|[x](y)%0A%3A%3Anotice%3A%3A%2Cb.ts,line=12,\
                        title=Undocumented variable::KEY is not in .env.example";
        assert_eq!(annotations(&result), [expected]);
    }
}
