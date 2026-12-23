//! The page of `envsift agent status`.

use envsift_core::time::now_unix;

use crate::broker::grants::minutes_left;
use crate::broker::pause;
use crate::broker::policy::Allow;
use crate::broker::status::{Agent, AsksIn, Environment, Status};
use crate::commands::{CommandResult, Context};
use crate::error::ExitStatus;
use crate::ui::{
    Callout, Page, Pairs, Spinner, Text, Tone, dim, good, mark, marked, plural, strong, warn,
};

/// Runs `envsift agent status`.
pub fn run(ctx: &Context) -> CommandResult {
    let spinner = Spinner::start(ctx.output, "Looking at the project");
    let status = crate::broker::status::collect(ctx)?;
    drop(spinner);
    if ctx.output.is_json() {
        ctx.output.json(&status)?;
    } else {
        ctx.output.page(&page(&status));
    }
    Ok(ExitStatus::Success)
}

/// The page, also for the terminal app.
pub fn page(status: &Status) -> Page {
    let mut page = Page::new();
    let (tone, headline) = headline(status);
    page.line(mark(tone) + " " + strong(headline));
    if status.inside_lock {
        page.line(marked(
            "Commands get values through `envsift exec -- <command>`.",
        ));
        return page;
    }

    if status.outside_project {
        page.line("Run this in a project to see what agents can do there.");
        add_gaps(&mut page, status);
        return page;
    }

    page.section("Agents", "");
    let mut agents = Pairs::new();
    for agent in status.agents.iter().filter(|agent| agent.found) {
        agents.row(&agent.name, told(agent));
    }
    if agents.is_empty() {
        agents.row("found", dim("none that EnvSift knows on this machine"));
    }
    agents.row("lock", locked(status));
    page.add(agents);

    page.section("Values", "");
    let mut values = Pairs::new();
    for environment in &status.environments {
        values.row(&environment.name, allowed(environment));
    }
    if !status.fake.is_empty() {
        let text = if status.fake.len() == 1 {
            " only goes into requests to its service, commands get a fake"
        } else {
            " only go into requests to their service, commands get fakes"
        };
        values.row("keys", status.fake.join(", ") + text);
    }
    if !status.real.is_empty() {
        let verb = if status.real.len() == 1 { "is" } else { "are" };
        let text = format!(" {verb} real for every command an agent may run");
        values.row("secrets", status.real.join(", ") + &text);
    }
    for host in &status.hosts {
        values.row("agreed", format!("commands may {}", host.text()));
    }
    if values.is_empty() {
        let none = if status.not_read_env_files.is_empty() {
            "no env files"
        } else {
            "no env file that could be read"
        };
        values.row("found", dim(none));
    }
    page.add(values);
    if !status.not_read_env_files.is_empty() {
        let mut callout = Callout::new(Tone::Warn, "Not every env file could be read")
            .detail("Nobody knows whether they have secrets in them:");
        for file in &status.not_read_env_files {
            callout = callout.detail(format!("{}: {}", file.file, file.reason));
        }
        page.add(callout);
    }
    add_gaps(&mut page, status);
    page
}

fn add_gaps(page: &mut Page, status: &Status) {
    if status.gaps.is_empty() {
        return;
    }
    page.section("Next", "");
    let mut next = Pairs::new();
    for gap in &status.gaps {
        next.entry(strong(&gap.command), Text::from(&gap.what));
    }
    page.add(next);
}

/// The one thing to know.
fn headline(status: &Status) -> (Tone, String) {
    if status.inside_lock {
        let text = "This is inside a lock: env files show names only.";
        return (Tone::Good, text.to_owned());
    }
    if let Some(since) = &status.paused {
        let text = pause::text(since) + " They get no values.";
        return (Tone::Warn, text);
    }
    if status.outside_project {
        return (Tone::Dim, "This folder is not a project.".to_owned());
    }
    let files = match status.secret_files.len() {
        0 if status.not_read_env_files.is_empty() => {
            return (
                Tone::Good,
                "No env file here has a secret in it.".to_owned(),
            );
        }
        0 => {
            let count = plural(status.not_read_env_files.len(), "env file");
            let text = format!("{count} could not be read, so there may be secrets.");
            return (Tone::Warn, text);
        }
        count => plural(count, "env file"),
    };
    if status.runs.are_locked() {
        let text =
            format!("Agents here work in a lock. They cannot open the {files} with secrets.");
        return (Tone::Good, text);
    }
    let text = format!("An agent that runs without a lock can open {files} with secrets.");
    (Tone::Warn, text)
}

fn told(agent: &Agent) -> Text {
    if agent.gaps.is_empty() {
        return good("asked to leave env files alone and to use EnvSift");
    }
    let gaps: Vec<&str> = agent.gaps.iter().map(|gap| gap.what.as_str()).collect();
    warn(gaps.join(", "))
}

fn locked(status: &Status) -> Text {
    let runs = &status.runs;
    if let Some(why) = &status.lock.why {
        let next = status.lock.next.as_ref();
        let next = next.map_or_else(Text::new, |next| {
            marked(&format!(". To change that: {next}"))
        });
        return warn(why) + next;
    }
    match (runs.total, runs.locked) {
        (0, _) => dim("works here, no agent ran anything in the last 7 days"),
        (total, locked) if total == locked => good(format!(
            "used for {} in the last 7 days",
            plural(total, "run")
        )),
        (total, locked) => warn(format!(
            "used for {locked} of {} in the last 7 days",
            plural(total, "run")
        )),
    }
}

fn allowed(environment: &Environment) -> Text {
    let because = if environment.because.is_empty() {
        String::new()
    } else {
        format!(", because of {}", environment.because.join(" and "))
    };
    match (environment.allow, &environment.granted_until) {
        (Allow::Deny, _) => good(format!("never for agents{because}")),
        (Allow::Auto, _) => {
            let except = except(&environment.asks_in);
            Text::from(format!("commands of agents use it without asking{except}"))
        }
        (Allow::Grant, Some(until)) => {
            let minutes = minutes_left(until, now_unix());
            warn(format!("open for agents, {minutes} min left"))
        }
        (Allow::Grant, None) => good(format!("you are asked before every command{because}")),
    }
}

/// The other apps where commands have to ask.
fn except(apps: &[AsksIn]) -> String {
    let name = |app: &AsksIn| match app.folder.as_str() {
        "." => "the root folder".to_owned(),
        folder => folder.to_owned(),
    };
    match apps {
        [] => String::new(),
        [app] if app.because.is_empty() => format!(", except in {}", name(app)),
        [app] => format!(", except in {}: {}", name(app), app.because.join(" and ")),
        [first, second] => format!(", except in {} and {}", name(first), name(second)),
        [first, second, others @ ..] => {
            let count = others.len();
            format!(
                ", except in {}, {} and {count} more",
                name(first),
                name(second)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use envsift_core::time::iso_from_unix;

    use super::*;
    use crate::broker::agreed::Destination;
    use crate::broker::status::{Gap, Lock, Runs};

    fn status() -> Status {
        let gap = |what: &str, command: &str| Gap {
            what: what.into(),
            command: command.into(),
        };
        let agent = |name: &str, found: bool, gaps: Vec<Gap>| Agent {
            name: name.into(),
            program: name.to_lowercase(),
            found,
            gaps,
        };
        Status {
            project: "/work/shop".into(),
            lock: Lock {
                available: true,
                ..Lock::default()
            },
            secret_files: vec![".env".into(), "apps/web/.env.local".into()],
            agents: vec![
                agent("Claude Code", true, Vec::new()),
                agent(
                    "Codex",
                    true,
                    vec![gap("was not told to use EnvSift", "envsift agent init")],
                ),
                agent("OpenCode", false, Vec::new()),
            ],
            environments: vec![
                Environment::new("development", Allow::Auto),
                Environment::new("production", Allow::Grant),
            ],
            fake: vec!["OPENAI_API_KEY".into(), "STRIPE_SECRET_KEY".into()],
            real: vec!["DATABASE_URL".into()],
            hosts: vec![Destination {
                key: Some("SUPABASE_SECRET_KEY".into()),
                host: "abcdefghij.supabase.co".into(),
                from: "SUPABASE_URL".into(),
                other: None,
            }],
            runs: Runs {
                total: 14,
                locked: 3,
            },
            gaps: vec![
                gap(
                    "an agent without a lock can open 2 env files with secrets",
                    "envsift agent run -- claude",
                ),
                gap("not set up yet: Codex", "envsift agent init"),
            ],
            ..Status::default()
        }
    }

    #[test]
    fn says_what_is_open_and_what_to_do() {
        let shown = page(&status()).to_plain(80);
        for part in [
            "! An agent that runs without a lock can open 2 env files with secrets.",
            "asked to leave env files alone",
            "was not told to use EnvSift",
            "used for 3 of 14 runs",
            "you are asked before every command",
            "OPENAI_API_KEY, STRIPE_SECRET_KEY",
            "DATABASE_URL is real",
            "abcdefghij.supabase.co",
            "envsift agent run -- claude",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(!shown.contains("OpenCode"), "{shown}");
        assert!(
            shown.lines().all(|line| line.chars().count() <= 80),
            "{shown}"
        );
    }

    #[test]
    fn says_why_an_open_environment_asks() {
        let mut status = status();
        status.environments[0].allow = Allow::Grant;
        status.environments[0].because = vec!["a live key: STRIPE_PRIVATE_KEY".into()];
        let shown = page(&status).to_plain(120);
        let line = "before every command, because of a live key: STRIPE_PRIVATE_KEY";
        assert!(shown.contains(line), "{shown}");
        assert!(!shown.contains("without asking"), "{shown}");
    }

    #[test]
    fn names_other_apps_that_ask() {
        let mut status = status();
        for (folders, expected) in [
            (vec![], "without asking\n"),
            (
                vec!["apps/web"],
                "without asking, except in apps/web: a live key: STRIPE_PRIVATE_KEY\n",
            ),
            (
                vec![".", "apps/web"],
                "without asking, except in the root folder and apps/web\n",
            ),
            (
                vec!["apps/api", "apps/web", "apps/a", "apps/b"],
                "without asking, except in apps/api, apps/web and 2 more\n",
            ),
        ] {
            let apps = folders.into_iter().map(|folder| AsksIn {
                folder: folder.into(),
                because: vec!["a live key: STRIPE_PRIVATE_KEY".into()],
            });
            status.environments[0].asks_in = apps.collect();
            let shown = page(&status).to_plain(160);
            assert!(shown.contains(expected), "{expected}: {shown}");
        }
    }

    #[test]
    fn names_every_secret() {
        let mut status = status();
        status.real = (0..30).map(|n| format!("SECRET_{n:02}")).collect();
        let shown = page(&status).to_plain(80);
        assert!(shown.contains("SECRET_29"), "{shown}");
    }

    #[test]
    fn a_lock_and_a_pause_are_the_headline() {
        let first = |status: &Status| {
            let shown = page(status).to_plain(120);
            shown.lines().next().unwrap_or_default().to_owned()
        };
        let mut status = status();
        status.runs.locked = 14;
        assert!(first(&status).contains("Agents here work in a lock"));
        for (since, expected) in [
            (
                iso_from_unix(now_unix() - 130),
                "paused all agents 2 min ago. They",
            ),
            // The file is there, but nobody can read it.
            (String::new(), "paused all agents. They"),
        ] {
            status.paused = Some(since);
            assert!(first(&status).contains(expected), "{}", first(&status));
        }
        status.inside_lock = true;
        assert!(first(&status).contains("inside a lock"));
    }

    #[test]
    fn outside_a_project_nothing_is_said_about_env_files() {
        let status = Status {
            outside_project: true,
            ..Status::default()
        };
        let shown = page(&status).to_plain(80);
        assert!(shown.contains("This folder is not a project"), "{shown}");
        assert!(!shown.contains("env file"), "{shown}");
    }

    #[test]
    fn says_why_there_is_no_lock() {
        let mut status = status();
        status.lock = Lock {
            available: false,
            why: Some("the lock needs bubblewrap".into()),
            next: Some("install `bubblewrap`".into()),
        };
        let shown = page(&status).to_plain(120);
        let line = "the lock needs bubblewrap. To change that: install `bubblewrap`";
        assert!(shown.contains(line), "{shown}");
    }
}
