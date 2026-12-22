//! What `envsift drift` prints.

use std::collections::BTreeSet;

use super::providers::Provider;
use super::{Drift, Report};
use crate::ui::{
    Callout, Column, Page, Table, Text, Tone, bad, dim, mark, marked, more, next_step, plural,
    strong,
};

/// Commands and names that are listed before the rest is counted.
const LISTED: usize = 8;

/// The page for people.
pub fn page(report: &Report) -> Page {
    let mut page = Page::new();
    let is_same =
        |a: &Drift, b: &Drift| (a.provider, &a.app, &a.target) == (b.provider, &b.app, &b.target);
    for environments in report.providers.chunk_by(is_same) {
        platform(environments, report.has_example, &mut page);
    }
    page.end_section();
    for note in &report.notes {
        page.line(mark(Tone::Info) + " " + dim(note));
    }
    if !report.not_checked.is_empty() {
        page.section("Not checked", "");
        for it in &report.not_checked {
            let mut line = strong(it.provider.title());
            if it.app != "." {
                line += format!(" for {}", it.app);
            }
            if let Some(file) = &it.found_in {
                line += dim(format!(" ({file})"));
            }
            page.line(line + ": " + marked(&it.reason));
        }
    }
    page.end_section();
    if !report.drift && report.errors.is_empty() {
        let title = "Every platform matches the project";
        page.add(Callout::new(Tone::Good, title));
    }
    page
}

/// One app on one platform, with all of its environments.
fn platform(environments: &[Drift], has_example: bool, page: &mut Page) {
    let Some(first) = environments.first() else {
        return;
    };
    let mut all = Provider::ALL.into_iter();
    let provider = all.find(|provider| provider.as_str() == first.provider);
    let title = provider.map_or(first.provider, Provider::title);
    let title = if first.app == "." {
        title.to_owned()
    } else {
        format!("{} on {title}", first.app)
    };
    page.section(&title, &format!("{} · {}", first.target, first.found_in));

    let missing: BTreeSet<&str> = names(environments, |it| &it.missing);
    if missing.is_empty() {
        let count = environments.iter().map(|it| it.names).max();
        let count = plural(count.unwrap_or(0), "name");
        let labels = environments.iter().map(label);
        let place = labels.collect::<Vec<_>>().join(", ");
        let text = format!(" Nothing is missing. {count} in {place}");
        page.line(mark(Tone::Good) + text);
    } else {
        let urgent = names(environments, |it| &it.needed_to_start);
        page.add(matrix(environments, &missing, &urgent));
        if !urgent.is_empty() {
            let text = mark(Tone::Bad) + " The app does not start without ";
            page.add(text + listed(&urgent));
        }
        let named = names(environments, |it| &it.named_in_code);
        if !named.is_empty() {
            let text = " Named in the code, not read in a way EnvSift knows: ";
            page.add(mark(Tone::Info) + text + listed(&named));
        }
        commands(environments, &missing, &urgent, page);
        let is_from_example = has_example && first.provider != Provider::Github.as_str();
        if is_from_example && missing.len() > urgent.len() {
            let hint = "Not needed? Write `# optional` above the name in the example file.";
            page.add(mark(Tone::Info) + " " + marked(hint));
        }
    }
    let extra = names(environments, |it| &it.extra);
    if !extra.is_empty() {
        let line = mark(Tone::Warn) + " Only there: " + listed(&extra);
        page.add(line + dim("  nothing in the project mentions these"));
    }
    let optional = names(environments, |it| &it.optional);
    if !optional.is_empty() {
        let count = plural(optional.len(), "optional name");
        let text = format!(" {count} not there either (add --json)");
        page.add(mark(Tone::Info) + dim(text));
    }
}

/// The first names, and how many there are besides them.
fn listed(names: &BTreeSet<&str>) -> Text {
    let first: Vec<&str> = names.iter().take(LISTED).copied().collect();
    let mut text = Text::from(first.join(", "));
    if names.len() > LISTED {
        text += " ";
        text += more(names.len() - LISTED, "add --json");
    }
    text
}

fn names<'a>(
    environments: &'a [Drift],
    list: impl Fn(&'a Drift) -> &'a Vec<String>,
) -> BTreeSet<&'a str> {
    let names = environments.iter().flat_map(list);
    names.map(String::as_str).collect()
}

/// The environment as a column title. A Worker without an environment is the top level of its
/// config.
fn label(drift: &Drift) -> &str {
    drift.environment.as_deref().unwrap_or("top level")
}

/// One row per missing name and one column per environment. What the app does not start without
/// comes first.
fn matrix(environments: &[Drift], missing: &BTreeSet<&str>, urgent: &BTreeSet<&str>) -> Table {
    let mut columns = vec![Column::new("Missing")];
    let is_single = environments.len() == 1 && environments[0].environment.is_none();
    if !is_single {
        columns.extend(environments.iter().map(|it| Column::new(label(it))));
    }
    let mut table = Table::new(columns);
    for name in urgent.iter().chain(missing.difference(urgent)) {
        let mut row = vec![strong(name)];
        if !is_single {
            row.extend(environments.iter().map(|it| {
                if it.missing.iter().any(|missing| missing == name) {
                    bad("✗ missing")
                } else {
                    mark(Tone::Good)
                }
            }));
        }
        table.row(row);
    }
    table
}

/// The commands that add the names, in the order of the table and without repeats.
fn commands(
    environments: &[Drift],
    missing: &BTreeSet<&str>,
    urgent: &BTreeSet<&str>,
    page: &mut Page,
) {
    let mut commands: Vec<&str> = Vec::new();
    for command in environments.iter().flat_map(|it| &it.commands) {
        if !commands.contains(&command.as_str()) {
            commands.push(command);
        }
    }
    if commands.is_empty() {
        return;
    }
    commands.sort_by_key(|command| !urgent.iter().any(|name| command.contains(name)));
    // Vercel asks for the environments, so the command does not name them.
    let is_asking = environments[0].provider == Provider::Vercel.as_str();
    let mut all = environments.iter();
    let is_everywhere = all.all(|it| it.missing.len() == missing.len());
    let what = if is_asking && !is_everywhere {
        "asks for the environments"
    } else {
        ""
    };
    page.line("Add them with:");
    for command in commands.iter().take(LISTED) {
        page.line(next_step(command, what));
    }
    if commands.len() > LISTED {
        page.line(more(commands.len() - LISTED, "add --json"));
    }
    if commands.iter().any(|command| command.contains("<value>")) {
        let note = "A value that you write into a command stays in the history of your shell.";
        page.line(dim(note));
    }
}

#[cfg(test)]
mod tests {
    use super::super::NotChecked;
    use super::*;

    fn drift(environment: &str, missing: &[&str], extra: &[&str]) -> Drift {
        let list = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        Drift {
            provider: "vercel",
            app: "apps/web".to_owned(),
            target: "shop".to_owned(),
            found_in: "apps/web/.vercel/project.json".to_owned(),
            environment: Some(environment.to_owned()),
            names: 12,
            missing: list(missing),
            needed_to_start: Vec::new(),
            named_in_code: Vec::new(),
            optional: Vec::new(),
            extra: list(extra),
            commands: missing
                .iter()
                .map(|name| format!("vercel env add {name} --cwd apps/web"))
                .collect(),
        }
    }

    #[test]
    fn shows_what_is_missing_where() {
        let mut production = drift("production", &["API_KEY"], &["OLD_FLAG"]);
        production.named_in_code = vec!["API_KEY".to_owned()];
        let mut preview = drift("preview", &["API_KEY", "STRIPE_KEY"], &[]);
        preview.needed_to_start = vec!["STRIPE_KEY".to_owned()];
        preview.optional = vec!["LOG_LEVEL".to_owned(), "SENTRY_DSN".to_owned()];
        let report = Report {
            drift: true,
            providers: vec![production, preview],
            not_checked: vec![NotChecked {
                provider: Provider::Fly,
                app: "apps/api".to_owned(),
                found_in: Some("apps/api/fly.toml".to_owned()),
                reason: "set FLY_API_TOKEN".to_owned(),
            }],
            has_example: true,
            ..Report::default()
        };
        let expected = "\
apps/web on Vercel  shop · apps/web/.vercel/project.json
  Missing     production  preview
  STRIPE_KEY  ✓           ✗ missing
  API_KEY     ✗ missing   ✗ missing

  ✗ The app does not start without STRIPE_KEY

  • Named in the code, not read in a way EnvSift knows: API_KEY

  Add them with:
  → vercel env add STRIPE_KEY --cwd apps/web  asks for the environments
  → vercel env add API_KEY --cwd apps/web  asks for the environments

  • Not needed? Write `# optional` above the name in the example file.

  ! Only there: OLD_FLAG  nothing in the project mentions these

  • 2 optional names not there either (add --json)

Not checked
  Fly.io for apps/api (apps/api/fly.toml): set FLY_API_TOKEN
";
        assert_eq!(page(&report).to_plain(80), expected);
    }

    #[test]
    fn warns_about_values_in_commands() {
        let mut live = drift("production", &["API_KEY"], &[]);
        let note = "A value that you write into a command stays in the history of your shell.";
        let report = |live: &Drift| {
            let providers = vec![live.clone()];
            let drift = true;
            let report = Report {
                drift,
                providers,
                ..Report::default()
            };
            page(&report).to_plain(80)
        };
        assert!(!report(&live).contains(note));
        // There is no example file to write it in.
        assert!(!report(&live).contains("# optional"));
        live.commands = vec!["fly secrets set API_KEY=<value>".to_owned()];
        assert!(report(&live).contains(note));
    }

    #[test]
    fn says_that_everything_is_there() {
        let mut live = drift("", &[], &[]);
        live.environment = None;
        live.app = ".".to_owned();
        live.provider = "fly";
        live.found_in = "fly.toml".to_owned();
        let report = Report {
            providers: vec![live],
            notes: vec!["A note".to_owned()],
            ..Report::default()
        };
        let text = page(&report).to_plain(80);
        for part in [
            "✓ Nothing is missing. 12 names",
            "• A note",
            "✓ Every platform matches the project",
        ] {
            assert!(text.contains(part), "{text}");
        }
    }
}
