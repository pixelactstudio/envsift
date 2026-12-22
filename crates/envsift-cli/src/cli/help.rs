//! `envsift --help`: commands grouped by what they are for, with examples.
//!
//! Descriptions come from the command tree. A command that is in none of the [`GROUPS`] is
//! listed under "More", and names without a command are skipped, so adding or removing a
//! command never breaks the help.

use clap::builder::Styles;
use clap::error::ErrorKind;
use clap::{Command, CommandFactory};

use crate::cli::Cli;
use crate::error::CliError;
use crate::ui::{self, Page, Pairs, Theme, Tone, accent, dim, strong};

/// Commands by purpose, in the order people need them.
const GROUPS: &[(&str, &[&str])] = &[
    (
        "Understand",
        &["scan", "why", "report", "check", "drift", "fix", "trace"],
    ),
    ("Share", &["send", "open", "key", "init", "team"]),
    ("AI agents", &["agent", "exec", "run", "mask", "mcp"]),
    ("Protect", &["exposed", "guard", "panic"]),
    ("Set up", &["setup", "completions", "telemetry"]),
];

/// Examples shown by `envsift --help`.
const START: &[Example] = &[
    ("envsift why DATABASE_URL", "where a value comes from"),
    ("envsift send --to octocat", "encrypt .env to a teammate"),
    ("envsift exec -- npm test", "let an agent use secrets unseen"),
];

/// A command line and what it does.
type Example = (&'static str, &'static str);

/// Examples shown by `envsift <command> --help`.
const EXAMPLES: &[(&str, &[Example])] = &[
    (
        "scan",
        &[
            ("envsift scan", "every variable the project reads"),
            ("envsift scan --details", "every place that reads them"),
        ],
    ),
    (
        "why",
        &[
            ("envsift why DATABASE_URL", "in development"),
            (
                "envsift why DATABASE_URL --mode production",
                "in a production build",
            ),
        ],
    ),
    (
        "report",
        &[
            ("envsift report", "open it in the browser"),
            ("envsift report --html report.html", "one file to share"),
        ],
    ),
    (
        "check",
        &[("envsift check --base main", "what this branch adds")],
    ),
    (
        "drift",
        &[
            ("envsift drift", "every platform with a token"),
            (
                "envsift drift --vercel --env production",
                "one environment",
            ),
        ],
    ),
    (
        "trace",
        &[("envsift trace -- npm run dev", "who reads what at runtime")],
    ),
    (
        "send",
        &[
            ("envsift send --to octocat", "a link to your .env"),
            (
                "envsift send .env.staging --to octocat --out staging.age",
                "a file instead of a link",
            ),
        ],
    ),
    (
        "open",
        &[(
            "envsift open staging.age --merge .env",
            "preview, then merge into .env",
        )],
    ),
    (
        "agent",
        &[
            ("envsift agent init", "protect this project from agents"),
            ("envsift agent log", "what agents ran"),
        ],
    ),
    (
        "exec",
        &[(
            "envsift exec -- npm test",
            "values go in, their output is hidden",
        )],
    ),
    (
        "mask",
        &[("envsift mask -- npm run dev", "hide secrets in the logs")],
    ),
    (
        "exposed",
        &[
            ("envsift exposed", "the usual places on this machine"),
            ("envsift exposed --roots work", "only env files in `work`"),
        ],
    ),
    (
        "guard",
        &[("envsift guard install", "check every commit from now on")],
    ),
    (
        "panic",
        &[
            ("envsift panic", "find committed env files"),
            ("envsift panic --file .env", "only this file"),
        ],
    ),
    (
        "setup",
        &[
            ("envsift setup", "ask for what is missing"),
            ("envsift setup --yes", "take suggested values, for scripts"),
        ],
    ),
];

/// The command tree with the EnvSift look.
pub fn command() -> Command {
    // Clap strips colors again when it prints to a stream without them.
    let theme = if Theme::stdout().has_color() {
        Theme::stdout()
    } else {
        Theme::stderr()
    };
    let width = ui::stdout_width();
    let command = Cli::command();
    let overview = overview(&command).render(theme, width);
    command
        .styles(styles(theme))
        .override_help(overview)
        .mut_subcommands(|command| match examples(command.get_name()) {
            Some(page) => command.after_help(page.render(theme, width)),
            None => command,
        })
}

/// What a usage error says, for `--json`.
pub fn usage_error(error: &clap::Error) -> CliError {
    let help = "run it again with `--help`";
    if matches!(
        error.kind(),
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand | ErrorKind::MissingSubcommand
    ) {
        return CliError::Usage("a command is missing".to_owned()).next_step(help);
    }
    // `error: <message>`, tips and usage, with blank lines between them.
    let text = error.render().to_string();
    let message = text.split("\n\n").next().unwrap_or_default();
    let message: Vec<&str> = message.lines().map(str::trim).collect();
    let message = message.join(" ");
    let message = message.strip_prefix("error: ").unwrap_or(&message);
    let mut lines = text.lines().map(str::trim);
    let tip = lines.find_map(|line| line.strip_prefix("tip: "));
    CliError::Usage(message.to_owned()).next_step(tip.unwrap_or(help))
}

fn styles(theme: Theme) -> Styles {
    Styles::plain()
        .header(theme.style(Tone::Accent))
        .usage(theme.style(Tone::Accent))
        .literal(theme.style(Tone::Strong))
        .placeholder(theme.style(Tone::Dim))
        .context(theme.style(Tone::Dim))
        .valid(theme.style(Tone::Good))
        .invalid(theme.style(Tone::Warn))
        .error(theme.style(Tone::Bad).bold())
}

fn examples(name: &str) -> Option<Page> {
    let (_, examples) = EXAMPLES.iter().find(|(command, _)| *command == name)?;
    let mut page = Page::new();
    page.section("Examples:", "");
    page.add(example_list(examples));
    Some(page)
}

fn example_list(examples: &[Example]) -> Pairs {
    let mut pairs = Pairs::new();
    for (line, what) in examples {
        pairs.entry(strong(line), dim(what));
    }
    pairs
}

/// The page `envsift --help` shows.
fn overview(command: &Command) -> Page {
    let mut page = Page::new();
    page.line(accent("envsift") + dim(format!(" {}", env!("CARGO_PKG_VERSION"))));
    if let Some(about) = command.get_about() {
        page.line(about.to_string());
    }
    page.add(accent("Usage:") + " " + strong("envsift") + " <command> [options]");

    let known: Vec<&Command> = command
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .collect();
    let widest = known.iter().map(|command| command.get_name().len()).max();
    let widest = widest.unwrap_or_default();
    let list = |commands: Vec<&Command>| {
        let mut pairs = Pairs::new();
        for command in commands {
            let name = format!("{:<widest$}", command.get_name());
            let about = command.get_about().map(ToString::to_string);
            pairs.entry(strong(name), ui::marked(&about.unwrap_or_default()));
        }
        pairs
    };
    let mut grouped = Vec::new();
    for (title, names) in GROUPS {
        let find = |name: &&str| known.iter().find(|known| known.get_name() == *name);
        let commands: Vec<&Command> = names.iter().filter_map(find).copied().collect();
        if commands.is_empty() {
            continue;
        }
        grouped.extend(commands.iter().map(|command| command.get_name()));
        page.section(title, "");
        page.add(list(commands));
    }
    let rest = known.iter().copied();
    let rest: Vec<&Command> = rest
        .filter(|command| !grouped.contains(&command.get_name()))
        .collect();
    if !rest.is_empty() {
        page.section("More", "");
        page.add(list(rest));
    }

    page.section("Options for every command", "");
    page.add(options(command));
    page.section("Examples", "");
    page.add(example_list(START));
    page.end_section();
    page.add(ui::next_step(
        "envsift help <command>",
        "options and examples of one command",
    ));
    page
}

fn options(command: &Command) -> Pairs {
    let mut pairs = Pairs::new();
    for option in command.get_arguments().filter(|option| !option.is_hide_set()) {
        let short = option.get_short().map(|short| format!("-{short}"));
        let long = option.get_long().map(|long| format!("--{long}"));
        let names: Vec<String> = short.into_iter().chain(long).collect();
        let mut key = strong(names.join(", "));
        if option.get_action().takes_values() {
            for name in option.get_value_names().unwrap_or_default() {
                key += dim(format!(" <{name}>"));
            }
        }
        let help = option.get_help().map(ToString::to_string);
        pairs.entry(key, help.unwrap_or_default());
    }
    pairs.entry(strong("-h, --help"), "Print help");
    pairs.entry(strong("-V, --version"), "Print the version");
    pairs
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn styled_command_tree_is_valid() {
        command().debug_assert();
    }

    #[test]
    fn lists_every_command_once() {
        let command = Cli::command();
        let help = overview(&command).to_plain(80);
        let shown = command.get_subcommands().filter(|it| !it.is_hide_set());
        for command in shown {
            let row = format!("\n  {} ", command.get_name());
            assert_eq!(help.matches(&row).count(), 1, "{row}{help}");
        }
    }

    #[test]
    fn fits_the_terminal() {
        for width in [60, 80, 120] {
            let help = overview(&Cli::command()).to_plain(width);
            for line in help.lines() {
                assert!(line.chars().count() <= width, "{width}: {line}");
            }
        }
    }

    #[test]
    fn examples_are_valid() {
        let examples = EXAMPLES.iter().flat_map(|(_, examples)| *examples);
        for (line, _) in examples.chain(START) {
            let parsed = Cli::try_parse_from(line.split(' '));
            assert!(parsed.is_ok(), "{line}: {:?}", parsed.err());
        }
    }

    #[test]
    fn explains_usage_errors() {
        let error_of = |line: &str| {
            let error = command().try_get_matches_from(line.split(' ')).unwrap_err();
            usage_error(&error).to_json()["error"].clone()
        };
        let unknown = error_of("envsift scan --detials");
        assert_eq!(unknown["message"], "unexpected argument '--detials' found");
        assert_eq!(unknown["next"], "a similar argument exists: '--details'");
        assert_eq!(unknown["exitCode"], 2);
        let missing = error_of("envsift why");
        let expected = "the following required arguments were not provided: <VAR>";
        assert_eq!(missing["message"], expected);
        assert_eq!(missing["next"], "run it again with `--help`");
        assert_eq!(error_of("envsift")["message"], "a command is missing");
    }
}
