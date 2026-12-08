//! The GitHub-flavored markdown `check` prints and posts. Names only, never values.

use std::fmt::Write as _;

use serde::Serialize;

use crate::commands::drift::Drift;

/// Marks the sticky pull request comment so later runs update it.
pub const MARKER: &str = "<!-- envsift-check -->";

/// A variable the change starts reading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewVariable {
    /// Variable name.
    pub name: String,
    /// File of the first new usage.
    pub file: String,
    /// Line of the first new usage.
    pub line: usize,
    /// Where the code runs (`server`, `client`, ...).
    pub context: &'static str,
    /// Whether `.env.example` or the team files list it.
    pub documented: bool,
}

/// Everything `check` found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckOutcome {
    /// Short hash of the base commit.
    pub base: String,
    /// Example file the variables should be in.
    pub example: String,
    /// Number of changed files.
    pub changed_files: usize,
    /// Variables the change starts reading.
    pub variables: Vec<NewVariable>,
    /// Platform drift, when platform tokens are set.
    pub drift: Vec<Drift>,
    /// Platforms that could not be checked.
    pub drift_errors: Vec<String>,
}

impl CheckOutcome {
    /// New variables that are not documented.
    pub fn missing(&self) -> Vec<&NewVariable> {
        self.variables
            .iter()
            .filter(|variable| !variable.documented)
            .collect()
    }

    /// Whether the check passes.
    pub fn passed(&self) -> bool {
        self.missing().is_empty() && !self.drift.iter().any(Drift::has_drift)
    }
}

fn code_list(names: &[String]) -> String {
    if names.is_empty() {
        return "-".to_owned();
    }
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Escapes text for a table cell.
fn cell(text: &str) -> String {
    text.replace('|', "\\|")
}

/// Renders the comment body.
pub fn render(outcome: &CheckOutcome) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "{MARKER}");
    let _ = writeln!(text, "## EnvSift check\n");
    let missing = outcome.missing();
    let example = &outcome.example;
    if missing.is_empty() {
        let _ = writeln!(
            text,
            "✓ No new environment variables missing from `{example}`."
        );
    } else {
        let _ = writeln!(
            text,
            "✗ {} new environment variable(s) are not in `{example}`:\n",
            missing.len()
        );
        let _ = writeln!(text, "| Variable | First use | Runs on |");
        let _ = writeln!(text, "| --- | --- | --- |");
        for variable in &missing {
            let _ = writeln!(
                text,
                "| `{}` | `{}:{}` | {} |",
                variable.name,
                cell(&variable.file),
                variable.line,
                variable.context
            );
        }
        let _ = writeln!(
            text,
            "\nAdd them to `{example}` with a safe placeholder so the next person knows to set \
             them, or run `envsift setup` locally."
        );
    }
    let documented: Vec<String> = outcome
        .variables
        .iter()
        .filter(|variable| variable.documented)
        .map(|variable| variable.name.clone())
        .collect();
    if !documented.is_empty() {
        let _ = writeln!(
            text,
            "\n<details><summary>New variables already documented ({})</summary>\n\n{}\n\n</details>",
            documented.len(),
            code_list(&documented)
        );
    }
    render_drift(&mut text, outcome);
    let _ = writeln!(
        text,
        "\n<sub>Compared {} file(s) with `{}`. Names only, no values. \
         [EnvSift](https://envsift.damnlabs.com)</sub>",
        outcome.changed_files, outcome.base
    );
    text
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variable(name: &str, documented: bool) -> NewVariable {
        NewVariable {
            name: name.to_owned(),
            file: "src/pay.ts".to_owned(),
            line: 12,
            context: "server",
            documented,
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
             ✓ No new environment variables missing from `.env.example`.\n\n\
             <details><summary>New variables already documented (1)</summary>\n\n`PORT`\n\n\
             </details>\n\n\
             <sub>Compared 3 file(s) with `abc1234`. Names only, no values. \
             [EnvSift](https://envsift.damnlabs.com)</sub>\n"
        );
        assert!(outcome(vec![]).passed());
    }

    #[test]
    fn renders_missing_variables_and_drift() {
        let mut result = outcome(vec![variable("STRIPE_KEY", false), variable("PORT", true)]);
        result.drift.push(Drift {
            provider: "vercel",
            target: "shop".into(),
            environment: Some("production".into()),
            names: 2,
            missing: vec!["STRIPE_KEY".into()],
            extra: vec![],
        });
        result.drift_errors.push("fly: set FLY_API_TOKEN".into());
        assert!(!result.passed());
        let text = render(&result);
        assert!(text.starts_with(MARKER));
        assert!(text.contains("✗ 1 new environment variable(s) are not in `.env.example`:"));
        assert!(text.contains("| `STRIPE_KEY` | `src/pay.ts:12` | server |"));
        assert!(text.contains("| ✗ vercel (production) | `STRIPE_KEY` | - |"));
        assert!(text.contains("\n! fly: set FLY_API_TOKEN\n"));
        assert!(text.contains("New variables already documented (1)"));
    }
}
